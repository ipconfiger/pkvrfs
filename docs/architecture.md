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
   every 30 s → RPO ~30 s) and a full state-latest + snapshot loop (default every 300 s; 0 disables <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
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
fetches them over plain HTTP into an internal scratch cache (TTL 10 s, bounded to 64 entries / <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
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
PUTs resolve durability per key from `write_policy.durability_by_class[PutJob.meta[i].class]`
(default map `auto→temp`, `session→temp`, `shared→durable`; unknown/empty class falls back to
`write_policy.durability`, and explicit `{}` disables class routing). The resolved durability
drives the bucket (`temp_bucket` for temp when configured, else main), `kv-durability:` header,
and published `ObjMeta.durability` (empty/`durable` is the legacy default; old JSON/deltas remain
compatible). GET checks the main bucket first and falls back
to `temp_bucket` only on 404 `NoSuchKey` (same GetSpec/RDMA headers; NoSuchBucket/AccessDenied/
5xx/timeout do not fall back), still enforcing all header/xxh3/MAC/parent/len checks. kvcat
stores `Obj.durability` (persisted/WAL-replayed), indexes Present Temp objects by `t_store`
(`temp_index`) for bounded per-tick TTL expiry (`temp_ttl_s`), purges Temp tombstones after
`temp_grace_s` (durable keeps `grace_s`), groups DeleteObjects batches by physical bucket,
selects the bucket in verify HEAD/GET, and reconciles both main and temp buckets (temp-bucket
orphans are adopted, not deleted). `write_durability_temp` gauge is 1 when `durability=temp`
or any `durability_by_class` value is temp (the default map contains temp, so it is 1 by
default). `put_temp_objects`/`put_durable_objects` count successful PUT keys/objects by
resolved durability (a successful segment adds its key count to the group durability; a
single HTTP/RDMA object adds 1). Without `temp_bucket`, temp objects stay in the main bucket and
only TTL/grace differ; rollback is `durability_by_class={}`, `durability=durable` and
`temp_bucket=null` (temp objects still expire via TTL).

**Write amplification and orphan accounting:** `put_attempts`/`put_attempt_bytes` count every
actual PUT data attempt independently from `bytes_put` (successful logical bytes): every HTTP
PUT call and retry counts `body.len()`; every segment PUT call/retry counts `total_bytes`; every
RDMA PUT counts one `row_bytes` attempt when multipart Create succeeded and UploadPart is
attempted (Create failure is metadata only and not counted). A fallback after RDMA decline or a
segment failure therefore accumulates both attempts. `put_physical_wa` in `stats_map` is
`put_attempt_bytes / max(bytes_put, 1)` (0 when `bytes_put == 0`). `put_orphan_bytes` counts
uploaded/attempted logical bytes that were never published or were abandoned: failed segment
PUT bytes before per-key fallback; successful uploads discarded by advisory claim failure
(`allow_unclaimed_writes=false`) or by Exists/Busy/Tombstoned/Unknown/None reconciliation; and
publish ObjMeta dropped by bounded-queue overflow or stale namespace (enqueue, flush/requeue,
select batch, put stale-ns drop). Normal successful HTTP fallbacks and failed single HTTP PUTs
are not orphans. Segment fallback best-effort deletes the unique un-published segment key with
`delete_objects` under a 1s timeout; advisory-discarded segments are deleted only when no <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
retained key shares them (legacy single-key objects are never deleted as they may overwrite an
existing same-key object). Publish-side segment drops cannot be deleted safely and are only
counted; kvcat reconcile still cleans residual orphan segments after 1 hour.

**Segment packing (W10; default off):** with `io.segment_max_chunks >= 2` and resolved
transport `http`, consecutive PUT rows of the same resolved durability class (preserving
request order, bounded by `segment_max_chunks` and `segment_max_bytes`, default 256 MiB; groups
break wherever durability changes) are copied once on the PUT side into one segment object;
single-row groups stay on the legacy per-key PUT path. The segment key is
`seg/{ns}/{h0h1}/{h2h3}/{ms}-{inst16}-{job_id}-{n}.seg` (uniquely parseable by
`parse_segment_object_key`), the bucket and `kv-durability` follow the group's resolved
durability/temp_bucket routing, and the PUT carries
`kv-seg/kv-ns/kv-writer/kv-row/kv-chunks/kv-durability` headers (signed as
`x-amz-meta-*`). Each row publishes `ObjMeta{seg, seg_off, xxh3, mac, durability}` where
`seg_off` is the row offset, `xxh3` is the row digest and `mac` is
`kv_mac_hex_with_key(mac_key, ns, kid, xxh3)` when a MAC key is configured. Segment PUT uses
401/403 credential reload and 503 retry; any non-200/timeout/error that ends in per-key
fallback records the abandoned segment bytes as `put_orphan_bytes`, best-effort deletes the
unique segment key with a 1s `delete_objects` timeout, and falls back to the existing per-key <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
HTTP PUT path for every key in the group (after releasing the segment permit), so a successful
segment is never rewritten (`put_seg_fallbacks` counts groups; cancelled deadline paths,
delete failures or late writes can still leave an orphan segment object that reconcile cleans
after 1 hour). Segment PUT never uses RDMA (direct or
multipart). Advisory claim reconciliation that discards uploaded keys counts their logical bytes
as orphans and deletes segments not shared with any retained key, while retained keys keep
their segment. On the vLLM side, when segment packing is enabled
(`io.segment_max_chunks>=2` with `rdma.mode=http`), single-chunk cascade store jobs are
coalesced per class in the Python tier over a short (~50ms) window, bounded by <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
`segment_max_chunks`, into one synthetic multi-key PUT job so the engine can group them into
segments; store completion/finalization for those jobs may be delayed by up to about 50ms. <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
With segment packing disabled or non-HTTP transport modes the Python tier submits each store
job immediately as before.

On GET, segment mode performs one batched kvcat `POST /v1/ns/{ns}/segmap` lookup before legacy
scheduling. A lookup failure/timeout fails the whole job as `FAIL_TRANSIENT` without any S3
request (`get_seg_map_fail`); there is no legacy fallback. Only Present chunks with a non-empty
`seg` become segment rows; all other valid keys still use the legacy `fetch_one` path. Rows are
grouped by `seg`, sorted by `seg_off`, validated (alignment to row_bytes, no duplicates/overlap,
u64 range), and split into spans when the gap exceeds `segment_gap_max_rows` or is not row
aligned; each span issues one HTTP `Range: bytes=start-end` request through the engine's
existing S3 client/connection pool and budget while holding one `get_sem` permit. Range 206
validates Content-Range/Length; a server that ignores Range with 200 is streamed from offset 0
while skipping gaps with a fixed buffer (`get_seg_range_ignored`, bandwidth amplification on that
span). The S3 range primitive streams each row directly into its own vLLM slot via
`RangeRowTarget` and computes per-row xxh3; there is no whole-span user-space buffer and
`zero_copy_objects/zero_copy_bytes` are counted per row. Each row is verified against <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
`entry.xxh3` and the optional `entry.mac` (computed with the live namespace and canonical kid);
a corrupt row is marked absent/corrupt (`verify_fail("seg_xxh3"|"seg_mac")`, `FAIL_CORRUPT`)
without blocking other rows in the same span, while 404 marks absent not-found and 416/5xx/timeout
are `FAIL_TRANSIENT` without absent/cooldown. Legacy single-key tasks and span tasks share the
existing bounded FuturesUnordered window and R2-35 fail-fast ordering (first non-OK stops
dispatching new tasks); segment tasks use plain HTTP only, so RDMA modes and `segment_max_chunks<2`
keep the unchanged legacy path. Budget reserves the span range length (q_max is raised to at least
the span size) and settles only the successful row bytes on `finish_success`, releasing inflight
bytes on error/cancel. kvcat tracks segment object refcounts from published `ObjMeta.seg` (GC
keeps a segment while any chunk references it, deletes it when the last chunk is collected, and
reconcile removes orphan segment objects older than 1 hour); `mocks3` supports Range 206/416 for
tier-1 testing.

Data layout: legacy one chunk = one row = one S3 object, key
kv/<ns_id>/<h0h1>/<h2h3>/<hash>-g<group>.kv; segment mode packs multiple rows per
seg/<ns_id>/<h0h1>/<h2h3>/<ms>-<inst16>-<job_id>-<n>.seg object as above. Legacy metadata is
x-amz-meta-kv-* (fmt/ns/key/len/xxh3/pos/parent/writer/class, durability, optional mac); segment
metadata is carried per chunk in `ObjMeta` (`seg/seg_off/mac`) served through kvcat segmap.
Object size = tokens_per_chunk * KV bytes/token: measured Qwen1.5B test config uses
64-token chunks * 28,672 B/token = 1,835,008 B; deployed large-model templates use ~16–20 MiB <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
rows (for example 70B: 64 tokens * 327,680 B/token ≈ 20 MiB). <!-- no-claim: 配置默认值/机制说明，非性能结论 -->

Read succeeds only if status 200 (legacy) or 206/200 range with per-row verification (segment),
fixed Content-Length == row_bytes (non-chunked), ns/key/parent or segmap xxh3/mac checks match
and body xxh3 matches. Bytes are written to the slot only after all checks pass.
