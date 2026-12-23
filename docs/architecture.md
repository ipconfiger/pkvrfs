# Architecture

See docs/install-deploy.md for deployment/configuration and docs/config-reference.md for full schema.

vLLM keeps GPU↔CPU DMA, the CPU primary tier and promotion/cascade orchestration. kvs3 adds:

1. **RustFSKVTier** (Python) — synchronous lookup over a local presence filter, read/write
   admission, job bookkeeping and mapping to vLLM JobResult. Constructor is pure (zero I/O);
   background initialization connects to kvcat/RustFS with exponential backoff.
2. **kvs3 engine** (Rust, in EngineCore) — HTTP/SigV4 data path, per-request K=8 prefetch,
   SRPT + aging across requests, deadline partial-success with cancellation ordering,
   slot-bounds safety, breaker, write token bucket, kvcat delta/heartbeat/report loops.
   Write-side L3/L4 closure/dedup uses pending-write visibility so concurrent async PUT jobs
   do not drop tail chunks; stale pooled HTTP connections are retried on a fresh connection.
3. **kvcat** (Rust) — existence snapshots/deltas, claims, publish, front-line frontier counts,
   weighted max-min bandwidth shares (heartbeat read_demand = configured link_bytes_per_s),
   DWPD token bucket, leaf-first LRU GC with tombstones and grace period, descriptor
   registration, epoch fences and instance flags. Startup loads persisted namespaces and
   reconciles via LIST kv/ discovery.
4. **mocks3** — tier-1 S3 subset with SigV4, key-name validation, metadata echo, fixed-length
   bodies, fault rules and admin API.

**Transport:** all control traffic and all PUTs use HTTP/1.1 over TCP. GET defaults to
HTTP/1.1 with direct-to-slot streaming xxh3 (one kernel socket-to-user copy). An optional GET-only
RDMA path (`rdma.enabled`, default off) is implemented in `crates/kvs3-engine/src/rdma.rs`:
it dynamically loads the NIXL C API (`libnixl_capi.so`), creates a NIXL agent with the UCX backend,
registers the slot region as DRAM, and sends `x-rustfs-nixl-agent`/`-metadata`/`-buffer` headers on
signed S3 GET requests. RustFS (built `--features nixl`, `RUSTFS_NIXL_ENABLE=true`) writes the
object directly into the advertised slot and replies `x-amz-rdma-reply: 200/206` +
`x-amz-rdma-bytes-transferred` with an empty HTTP body; the engine verifies metadata, bytes and
xxh3/MAC on the slot, declines/ignores fall back to normal HTTP GET, and uncertain RDMA failures
use `release_token`/`deferred_release`/`await_releases` (bounded by
`RUSTFS_NIXL_TRANSFER_TIMEOUT_SECS` + margin). PUT never uses RDMA. If the NIXL library or UCX
plugin is unavailable the engine logs a warning and stays on HTTP (unless `rdma.require=true`).
The local presence filter now stores compact inline raw offload keys instead of heap Strings.

Data layout: one chunk = one row = one S3 object, key
kv/<ns_id>/<h0h1>/<h2h3>/<hash>-g<group>.kv. Metadata is
x-amz-meta-kv-* (fmt/ns/key/len/xxh3/pos/parent/writer/class, optional mac).
Object size = tokens_per_chunk * KV bytes/token: measured Qwen1.5B test config uses
64-token chunks * 28,672 B/token = 1,835,008 B; deployed large-model templates use ~16–20 MiB
rows (for example 70B: 64 tokens * 327,680 B/token ≈ 20 MiB).

Read succeeds only if status 200, fixed Content-Length == row_bytes (non-chunked), ns/key/parent
match and body xxh3 matches. Bytes are written to the slot only after all checks pass.
