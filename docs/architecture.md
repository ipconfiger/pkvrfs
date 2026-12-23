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

**Transport / unimplemented features:** all data and control traffic is HTTP/1.1 over TCP
(S3 data path + kvcat control path). The RDMA data path (ST-4) is **not implemented**;
`crates/kvs3-engine/src/rdma.rs` is an unused placeholder, completions carry
`release_token: 0`, and `await_releases` is a no-op. Python tier code already consumes
deferred-release events so a future transport can be added without changing the lookup/store
contract, but no RDMA/NIXL transport is shipped today. GET currently performs exactly one
kernel socket-to-user copy per body (plus zero-copy streaming xxh3); io_uring would not remove
that kernel copy.

Data layout: one chunk = one row = one S3 object, key
kv/<ns_id>/<h0h1>/<h2h3>/<hash>-g<group>.kv. Metadata is
x-amz-meta-kv-* (fmt/ns/key/len/xxh3/pos/parent/writer/class, optional mac).
Object size = tokens_per_chunk * KV bytes/token: measured Qwen1.5B test config uses
64-token chunks * 28,672 B/token = 1,835,008 B; deployed large-model templates use ~16–20 MiB
rows (for example 70B: 64 tokens * 327,680 B/token ≈ 20 MiB).

Read succeeds only if status 200, fixed Content-Length == row_bytes (non-chunked), ns/key/parent
match and body xxh3 matches. Bytes are written to the slot only after all checks pass.
