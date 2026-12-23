# Operations runbook (RB-1 … RB-6)

See docs/install-deploy.md for installation/deployment/configuration and docs/config-reference.md for field-level rules.
The items below are operational failure modes and switches.

- RB-1 RustFS down or hung: breaker probe uses ListObjectsV2 on the bucket (prefix kv/, max-keys=1, 200=reachable); 5xx/timeout re-opens, 403 means IAM is missing unconditional s3:ListBucket on the bucket. Confirm breaker opened (MISS + writes skipped); use instance
  flags or local /run/kvs3/disable if needed; repair RustFS; watch the next ListObjectsV2 half-open probe close the breaker.
- Transport switch (HTTP/RDMA): set `rdma.mode = "http" | "get" | "rdma"` in the tier config or
  override per deployment with `KVS3_TRANSPORT_MODE=http|get|rdma` (aliases off/on/all); the env
  var wins and invalid values fail startup. `http` forces all data traffic over HTTP; `get`
  uses RDMA GET only; `rdma` enables RDMA GET + safe multipart RDMA PUT (automatic HTTP fallback
  on any decline/ignore/mismatch). To roll back a suspected RDMA/UCX/NIC issue immediately, set
  `KVS3_TRANSPORT_MODE=http` and restart; inspect `vllm:kv_offload_rustfs_rdma_*` metrics
  (`rdma_mode`, `rdma_get_*`, `rdma_put_*`, fallbacks/declines/uncertain/pending_releases).
- RB-2 Link saturation: lower read_policy.gamma or raise min_load_tokens;
  inspect kvcat shares/Jain index; plan NIC expansion. Note read_demand is now reported as
  io.link_bytes_per_s (not EMA-limited b_share) to avoid grant collapse.
- RB-3 Capacity: GC runs every 5 s; at EW (92%) writes stop, reads continue; retire old
  namespaces via `POST /v1/admin/ns/{ns}/retire` with the admin token:
  `curl -fsS -X POST -H "Authorization: Bearer $(cat /etc/kvs3/kvcat-admin.token)" http://<kvcat-host>:7070/v1/admin/ns/{ns}/retire`.
  Large-namespace retire: a ~1M-object retire merges removals into one delta (~70MB JSON)
  that exceeds the engine's 64MiB response-body limit. kvcat now caps merged delta keys
  (`delta_resync_max_keys`, default 100000, 0 disables): `GET /v1/ns/{ns}/delta` returns
  410 too_far_behind before serializing huge deltas, and engines automatically reload the
  binary snapshot (3.2MB at 1M keys). Ensure the binary snapshot itself stays under 64MiB
  (limit reached around ~22M keys/ns); prefer retiring huge namespaces in batches. Note that
  retire still holds the namespace write lock while tombstoning all present keys and the
  GC purge backlog drains at `gc_max_purges_per_tick` per tick (default 2000/5s).
- High-QPS access reports: the engine buffers successful-GET access reports per second
  (cap 16,384) and exposes `vllm:kv_offload_rustfs_report_access_dropped` /
  `report_buf_access_len`. A nonzero drop counter means kvcat LRU/access tracking is missing
  hot keys; reduce per-instance GET rate, or plan the ring/packed-report follow-up.
- GC backlog / delete failures: kvcat exports `kvs3_kvcat_gc_due_backlog`,
  `kvs3_kvcat_gc_delete_batches_total`, `kvs3_kvcat_gc_delete_batch_errors_total`,
  `kvs3_kvcat_gc_delete_key_errors_total`, `kvs3_kvcat_gc_delete_errors_total`,
  `kvs3_kvcat_gc_purged_total`, `kvs3_kvcat_gc_poisoned_total` and
  `kvs3_kvcat_gc_delete_seconds_{count,sum}`. Failed deletes are retried with exponential
  backoff (5s..300s) without monopolizing the per-tick head; after 10 failures a key is
  quarantined (counted in `gc_poisoned_total`, recovered by re-publish or kvcat restart).
  GC purge batches run concurrently (`gc_delete_concurrency` default 4, `gc_delete_batch_keys`
  default 500) outside the namespace write lock, and the GC loop shortens its wait to 500ms
  while `gc_due_backlog`/`purged`/`delete_errors` are non-zero (idle cadence remains 5s).
  Large `gc_due_backlog` with stable `gc_purged_total` indicates S3 delete throughput is the
  bottleneck: inspect batch latency/errors and consider the independent purge-worker follow-up.
- RB-4 Suspected bad KV: request-level kv_load_tiers: [], max_load_tokens: 0 or
  kvs3.class=never; run namespace canary; bump epoch / switch tenant_partition.
  `POST /v1/admin/epoch/bump` requires the admin Bearer token (same header as above).
- RB-5 Upgrade: vLLM upgrade changes vllm_minor → new ns_id; canary with fixed probe
  prompt before reusing old data. RustFS upgrade requires P0 benchmark gates and fresh MS-06 samples.
  Deploy kvcat and kvs3 wheel together (read_demand/pending_writes fixes affect cross-component behavior).
- RB-6 Rollback drill: request-level (seconds), instance flags / local switch (<=5 s), config
  removal (restart <=15 min), namespace/epoch switch (restart). Record timings.

Four-level switches: request-level, instance-level (read_enabled/write_enabled or
/run/kvs3/disable), config-level, data-level.

## Additional deployment-related incidents (tested)

- Idle forwarded connection closes after ~10 s: pooled stale connection is retried on a fresh socket; ShortBody/Chunked/4xx/5xx are classified transient (not tombstoned). Historical verify_fail{reason=len}/tombstone incident:
  ensure relay client clears socket timeout (settimeout(None)) and engine includes stale pooled
  connection retry/clear-pool fix.
- Prompt > ~32 chunks loses tail chunks on slow writes: ensure pending_writes/maybe_present_for_write
  fix is deployed (write-side L3/L4 sees in-flight PUT parent keys).
- kvcat unavailable at vLLM start: startup_probe=warn allows start; logs show background init
  failed / lookup not_ready / L0 drop; requests recompute; after kvcat recovery delta/snapshot sync resumes.
- kvcat restart loads persisted epoch/state then reconciles in the background (LIST kv/);
  reconcile does not re-adopt Tomb objects (skips Present/Tomb states), and only 404 HEAD
  results are isolated/deleted. absent/corrupt reports from instances are queued and
  verified by HEAD/GET before tombstone.
- Port conflicts: node_exporter may occupy 9100 (use 19100 for mocks3); choose free kvcat port
  (7070 default binds 127.0.0.1; use explicit 0.0.0.0 in multi-host setups).
  kvcat requires auth_token_file and admin_token_file (both 0600, separate tokens; generate with
  `umask 077`; insecure=true is tests only); engine sends catalog_token_file as Bearer.
  healthz/metrics are unauthenticated; all snapshot/delta/claim/publish/report/register/epoch and
  admin routes require Bearer. Current HTTP client does not support https:// endpoints.
- kvcat WAL recovery/corruption: incremental persistence writes
  `kvcat-meta/<s3_bucket>/<ns>/wal-latest.zst` every `persist_interval_s` (default 30s, RPO ~30s)
  and full `state-latest.zst` + snapshot every `persist_full_interval_s` (default 300s; 0 disables
  periodic full, shutdown still flushes full). Startup loads state-latest, then validates/replays
  the WAL; logs such as `WAL decode/parse for ns ... failed; ignoring WAL`,
  `WAL get for ns ... failed/status/timeout; ignoring WAL`, or
  `ignoring WAL for ns ...: wal base_seq ... != state seq ...` means the WAL was skipped and the
  base state remains authoritative (engine startup reconcile via LIST kv/ still runs). Check meta
  bucket IAM/write errors (`wal put status`, `persist error:`) and S3 timeouts; a later full
  persist rewrites state-latest and clears the WAL. Do not manually delete state-latest to "fix"
  a WAL warning.
- Prefetch metrics/tuning: `vllm:kv_offload_rustfs_prefetch_requests` (submitted items),
  `prefetch_hits` (GETs served from scratch cache), `prefetch_drops` (expired/evicted/cleared/
  failed validation, and stale-ns discards). The cache is scratch-only (not a vLLM primary slot):
  TTL 10s, max 64 entries / 256 MiB, plain-HTTP prefetch. High drops with low hits can mean the
  cache is too small/slow for the workload or requests switch namespace/close before GET; check
  GET latency/engine logs. `prefetch_window=0` disables it; older engines without
  `submit_prefetch` safely skip hints. Prefetch hits copy once into the slot and do not increment
  `zero_copy_*`.
- RDMA degraded/adaptive fallback: when `rdma_degraded`=1 (stats/log
  `RDMA adaptive fallback degraded after N consecutive failures for Xms; using HTTP`), both RDMA
  GET and multipart RDMA PUT are temporarily routed over HTTP after repeated real declines/
  fallbacks/uncertain/header-generation failures. After `fallback_cooldown_ms` (default 30000) a
  half-open probe runs; success logs `RDMA adaptive fallback recovered; RDMA re-enabled` and
  clears `rdma_degraded`, failure re-enters cooldown. Tune `decline_threshold` (default 5) /
  `fallback_cooldown_ms`, or disable with `adaptive_fallback=false`; for immediate rollback set
  `KVS3_TRANSPORT_MODE=http` and restart. The safety wait for uncertain GET/PUT outcomes still
  uses the full `transfer_timeout_ms + release_margin_ms` and is not shortened by fallback.
- Temp durability / disposable KV: durability is resolved per key from
  `write_policy.durability_by_class` (default `auto/session→temp`, `shared→durable`; unknown or
  empty class falls back to `write_policy.durability`). Temp keys route PUTs to
  `write_policy.temp_bucket` when configured (otherwise main bucket), add `kv-durability`
  metadata and make `write_durability_temp=1` whenever `durability=temp` or any class maps to
  temp (default map => 1); watch `put_temp_objects`/`put_durable_objects` for per-class success
  counts. GET falls back to temp_bucket only on 404 `NoSuchKey` (never on
  NoSuchBucket/AccessDenied/5xx/timeout). kvcat expires Temp objects
  after `temp_ttl_s` (default 300s, 0=off), purges Temp tombstones after `temp_grace_s`
  (default 5s) from the object's physical bucket, and verify/reconcile use both buckets
  (`reconcile` never deletes temp-bucket orphans). **Operational prerequisite:** create the
  temp bucket in RustFS with single-replica/no-EC, no file-sync/replication and a short
  lifecycle; KVS3 does not change server-side storage policy. If temp_bucket is misconfigured
  or lacks that policy, disable immediately by setting `durability_by_class={}`,
  `durability=durable`, `temp_bucket=null` and redeploy (explicit `{}` disables class routing;
  existing Temp objects still age out via TTL/GC; reconcile/verify continue to select buckets by
  stored durability). Note: after a kvcat restart/WAL replay, an object's
  `t_store` may be reset to load time by WAL replay semantics, so temp TTL may effectively start
  at restart for WAL-replayed entries; monitor `kvs3_kvcat_gc_due_backlog`/`gc_purged_total`.
- Segment packing (W10): default off (`io.segment_max_chunks=0` or 1; enabled at >=2 and
  only when `rdma.mode=http`). When enabled, the Python tier coalesces single-chunk cascade
  store jobs per class in a ~50ms window (bounded by `segment_max_chunks`) before submitting
  one synthetic multi-key PUT job; store completion for them can lag by up to ~50ms. With
  segment disabled or RDMA transport modes (`rdma.mode=get|rdma`) no Python-side coalescing
  occurs. Watch `vllm:kv_offload_rustfs_put_seg_objects` /
  `put_seg_chunks` / `put_seg_fallbacks` and `get_seg_requests` / `get_seg_chunks` /
  `get_seg_range_ignored` / `get_seg_map_fail`. Increasing `put_seg_fallbacks` means segment
  PUTs are failing (status/timeout/auth) and falling back to per-key PUTs; check S3/RustFS logs
  and PUT latency. kvcat segmap outage/timeout is visible as `get_seg_map_fail` and whole GET
  jobs returning `FAIL_TRANSIENT` with no S3 request — restore kvcat (segmap route) or disable
  segment. `get_seg_range_ignored` counts 200 responses from a server/proxy ignoring Range:
  reads still succeed but each span transfers the whole segment object (bandwidth amplification),
  so fix Range support or disable segment. Segment PUT timeout/500 now records the abandoned
  segment total bytes in `put_orphan_bytes`, best-effort deletes the unique segment key before
  per-key fallback (1s timeout), and advisory-discarded segments are deleted only when no
  retained key shares them; delete failure/late writes or publish-side drops can still leave
  orphan `seg/...` objects for kvcat reconcile (older than 1 hour). Watch `put_attempts` /
  `put_attempt_bytes` / `put_orphan_bytes` / `put_physical_wa` alongside `bytes_put`: physical WA
  = `put_attempt_bytes / max(bytes_put,1)` (0 if no successful bytes), covering HTTP retries,
  RDMA->HTTP fallback, and segment fallback duplicate writes; high WA with low `bytes_put` often
  means retries or failed uploads, while rising `put_orphan_bytes` means abandoned segments,
  advisory-discarded uploads, or publish queue-full/stale-ns drops. **Rollback:**
  set `io.segment_max_chunks=0` and restart engines (no data migration; legacy GET for
  already-segment-published keys requires `segmap`/segment reads or kvcat/GC to expire those
  chunks, so roll back reads only after planning; do not mix old engines that cannot read
  segmap entries — they would see legacy key 404/mark absent). Keep kvcat upgraded before
  enabling; old kvcat without `/segmap` makes new-engine GET jobs `FAIL_TRANSIENT`.
- `KVS3_OFF_THREAD_POLLING` rollback: `KVS3_OFF_THREAD_POLLING=1|true|on` sets
  `RustFSKVTier.tolerates_off_thread_polling` for real vLLM measurement/off-thread polling
  (default off; other values off). If enabling it causes stalls/races, unset or set `0` in the
  vLLM environment and restart vLLM; no config JSON change is needed.
- jemalloc / CPU baseline build rollback: engine wheel is built by default without the optional
  `jemalloc` feature. If a jemalloc-enabled build causes memory/allocator issues, rebuild the
  wheel without `--features jemalloc` and redeploy it. If a wheel built with
  `RUSTFLAGS="-C target-cpu=x86-64-v3"` hits `SIGILL`/illegal instruction on an older CPU,
  rebuild with `x86-64-v2` or no target-cpu override (do not use `native` when build/release
  hosts differ).
