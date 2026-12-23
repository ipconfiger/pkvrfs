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
