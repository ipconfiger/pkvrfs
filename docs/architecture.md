# Architecture

See docs/install-deploy.md for deployment/configuration and docs/config-reference.md for full schema.

vLLM keeps GPU↔CPU DMA, the CPU primary tier and promotion/cascade orchestration. kvs3 adds:

1. **RustFSKVTier** (Python) — synchronous lookup over a local presence filter, read/write
   admission, job bookkeeping and mapping to vLLM JobResult. Constructor is pure (zero I/O);
   background initialization connects to kvcat/RustFS with exponential backoff.
2. **kvs3 engine** (Rust, in EngineCore) — HTTP/SigV4 data path, bounded
   `max_inflight_reads` window (default 32),
   SRPT + aging across requests, deadline partial-success with cancellation ordering,
   slot-bounds safety, breaker, write token bucket, kvcat delta/heartbeat/report loops.
   Write-side L3/L4 closure/dedup uses pending-write visibility so concurrent async PUT jobs
   do not drop tail chunks; stale pooled HTTP connections are retried on a fresh connection.
3. **kvcat** (Rust) — existence snapshots/deltas, claims, publish, front-line frontier counts,
   weighted max-min bandwidth shares (heartbeat read_demand = configured link_bytes_per_s),
   DWPD token bucket, leaf-first LRU GC with tombstones and grace period, descriptor
   registration, epoch fences and instance flags. Persistence runs an incremental WAL loop
   (`kvcat-meta/<bucket>/<ns>/wal-latest.zst`, deltas after the state-latest `base_seq`, default
   every 30 s → RPO ~30 s) and a full state-latest + snapshot loop (default every 300 s; 0 disables
   periodic full persists, shutdown still flushes full; the incremental path falls back to full when
   there is no base, the delta log was trimmed, descriptor metadata changed, or the WAL would exceed
   200k ops / 32 MiB). Startup loads state-latest (with legacy key fallback), then validates and
   replays the WAL (`base_seq` must equal the state seq, `base_state_id` must match the state
   incarnation, delta seqs must be contiguous); a corrupt, failed or mismatched WAL is logged and
   ignored so the base state remains authoritative, and startup reconciles via LIST kv/ discovery.
4. **mocks3** — tier-1 S3 subset with SigV4, key-name validation, metadata echo, fixed-length
   bodies, fault rules and admin API.

**Transport:** all control traffic uses HTTP/1.1 over TCP. The data path is switchable at
deployment via `rdma.mode` / `KVS3_TRANSPORT_MODE`: `http` (default, direct-to-slot streaming
xxh3 GET + HTTP PUT), `get` (RDMA GET only), or `rdma` (RDMA GET + safe multipart RDMA PUT,
both with automatic HTTP fallback). RDMA is implemented in `crates/kvs3-engine/src/rdma.rs`:
it dynamically loads the NIXL C API (`libnixl_capi.so`), creates a NIXL agent with the UCX backend,
registers the slot region as DRAM, and sends `x-rustfs-nixl-agent`/`-metadata`/`-buffer` headers on
signed S3 requests. RustFS (built `--features nixl`, `RUSTFS_NIXL_ENABLE=true`) writes GET data
directly into the advertised slot and replies `x-amz-rdma-reply: 200/206` +
`x-amz-rdma-bytes-transferred` with an empty HTTP body; the engine verifies metadata, bytes and
xxh3/MAC on the slot, declines/ignores fall back to normal HTTP GET, and uncertain GET failures
use `release_token`/`deferred_release`/`await_releases` (bounded by
`RUSTFS_NIXL_TRANSFER_TIMEOUT_SECS` + margin). PUT never sends RDMA headers on direct PutObject;
when enabled it stages through CreateMultipartUpload(HTTP) → UploadPart(RDMA NIXL READ from the
slot, empty body) → verify `x-amz-rdma-reply:200`/`bytes-transferred == row_bytes`/ETag →
CompleteMultipartUpload(HTTP), with Abort+HTTP PutObject fallback on decline/ignore/4xx and a
bounded wait for the source-buffer read window before fallback on uncertain UploadPart. If the
NIXL library or UCX plugin is unavailable the engine logs a warning and stays on HTTP (unless
`rdma.require=true` with mode != http). The local presence filter stores compact inline raw
offload keys instead of heap Strings. At runtime the presence filter stays bounded: when the
delta set (adds/removes) grows it is compacted by fetching a fresh snapshot (a `None`
snapshot does not prune local entries).

**RDMA adaptive fallback:** when `rdma.adaptive_fallback` is true and `decline_threshold > 0`
(default 5), consecutive actual RDMA failures (server decline, HTTP fallback, uncertain outcome,
or local RDMA header-generation failure; plain HTTP traffic is not counted) put the engine into a
degraded state: both RDMA GET and multipart RDMA PUT route to HTTP and `rdma_degraded`=1.
After `fallback_cooldown_ms` (default 30000) the engine goes half-open so the next RDMA request
acts as a probe; a success clears the flag and resets the counter, a failure starts a fresh
cooldown. Setting `adaptive_fallback=false` or `decline_threshold=0` disables this path. The
degradation/fallback does not shorten the safety wait for uncertain outcomes: deferred GET release
and uncertain PUT abort still wait the full `transfer_timeout_ms + release_margin_ms` window.

**Prefetch scratch cache:** on a lookup HIT, Python `RustFSKVTier` submits up to
`read_policy.prefetch_window` (default 0 = off) next prefix chunks through the engine's
`submit_prefetch` (older engines without the method safely skip it). The engine validates and
fetches them over plain HTTP into an internal scratch cache (TTL 10 s, bounded to 64 entries /
256 MiB). The normal GET path consults it only after the slot, byte budget and object permit are
secured: a Ready entry is copied once into the slot and counted as a normal get byte
(`prefetch_hits`, not `zero_copy_*`); InFlight falls through to a normal S3 GET without waiting;
stale/expired/wrong-namespace entries are discarded (`prefetch_drops`). This respects the vLLM
tier API limit: lookup runs before vLLM assigns a primary slot and must never write the primary
view/slot, so prefetch only warms scratch memory and cannot pre-reserve or fill a vLLM slot; the
later GET hit is a copy, not zero-copy. Prefetch metrics are exported in `stats_map` as
`prefetch_requests`, `prefetch_hits` and `prefetch_drops`.

**GET hot path and access reports:** the GET path collapses hot-path lock and allocation work:
q_max lookup and budget fit share one budget lock, `ReadGuard` success settles inflight release
and completed-window accounting in one lock, non-RDMA S3 store + MAC key come from one control
lock, object keys are stack-formatted and the namespace id is borrowed instead of cloned, and
successful-GET access reports queue the compact inline `PresKey` raw key with no heap
allocation; the 1 Hz report loop formats `kid` strings in batches. The report buffer is bounded
(16,384) and overflow/failed-report requeue drops are counted by `report_access_dropped` /
`report_buf_access_len`.

**Durability classes:** one-shot KV rows are write-amplified by RustFS EC/file-sync; a
`temp` durability class lets disposable objects avoid that cost when operators configure a
separate RustFS `temp_bucket` with single-replica/no-file-sync/short-lifecycle policy. Engine
PUTs select the bucket from `write_policy.durability` / `temp_bucket`, send
`kv-durability: temp|durable`, and publish `ObjMeta.durability` (empty/`durable` is the legacy
default; old JSON/deltas remain compatible). GET checks the main bucket first and falls back
to `temp_bucket` only on 404 `NoSuchKey` (same GetSpec/RDMA headers; NoSuchBucket/AccessDenied/
5xx/timeout do not fall back), still enforcing all header/xxh3/MAC/parent/len checks. kvcat
stores `Obj.durability` (persisted/WAL-replayed), indexes Present Temp objects by `t_store`
(`temp_index`) for bounded per-tick TTL expiry (`temp_ttl_s`), purges Temp tombstones after
`temp_grace_s` (durable keeps `grace_s`), groups DeleteObjects batches by physical bucket,
selects the bucket in verify HEAD/GET, and reconciles both main and temp buckets (temp-bucket
orphans are adopted, not deleted). `write_durability_temp` gauge exports whether PUTs use temp.
Without `temp_bucket`, temp objects stay in the main bucket and only TTL/grace differ; rollback
is `durability=durable` and `temp_bucket=null` (temp objects still expire via TTL).

Data layout: one chunk = one row = one S3 object, key
kv/<ns_id>/<h0h1>/<h2h3>/<hash>-g<group>.kv. Metadata is
x-amz-meta-kv-* (fmt/ns/key/len/xxh3/pos/parent/writer/class, durability, optional mac).
Object size = tokens_per_chunk * KV bytes/token: measured Qwen1.5B test config uses
64-token chunks * 28,672 B/token = 1,835,008 B; deployed large-model templates use ~16–20 MiB
rows (for example 70B: 64 tokens * 327,680 B/token ≈ 20 MiB).

Read succeeds only if status 200, fixed Content-Length == row_bytes (non-chunked), ns/key/parent
match and body xxh3 matches. Bytes are written to the slot only after all checks pass.
