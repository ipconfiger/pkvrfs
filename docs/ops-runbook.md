# Operations runbook (RB-1 … RB-6)

See docs/install-deploy.md for installation/deployment/configuration and docs/config-reference.md for field-level rules.
The items below are operational failure modes and switches.

- RB-1 RustFS down or hung: breaker probe uses ListObjectsV2 on the bucket (prefix kv/, max-keys=1, 200=reachable); 5xx/timeout re-opens, 403 means IAM is missing s3:ListBucket. Confirm breaker opened (MISS + writes skipped); use instance
  flags or local /run/kvs3/disable if needed; repair RustFS; watch half-open probe
  (HEAD _ns/<ns>.json) close the breaker.
- RB-2 Link saturation: lower read_policy.gamma or raise min_load_tokens;
  inspect kvcat shares/Jain index; plan NIC expansion. Note read_demand is now reported as
  io.link_bytes_per_s (not EMA-limited b_share) to avoid grant collapse.
- RB-3 Capacity: GC runs every 5 s; at EW (92%) writes stop, reads continue; retire old
  namespaces via POST /v1/admin/ns/{ns}/retire.
- RB-4 Suspected bad KV: request-level kv_load_tiers: [], max_load_tokens: 0 or
  kvs3.class=never; run namespace canary; bump epoch / switch tenant_partition.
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
  tombstoned objects are not re-adopted, and only 404 HEAD results are isolated/deleted.
  absent/corrupt reports from instances are queued and verified by HEAD/GET before tombstone.
- Port conflicts: node_exporter may occupy 9100 (use 19100 for mocks3); choose free kvcat port
  (7070 default binds 127.0.0.1; use explicit 0.0.0.0 + auth_token_file in multi-host setups).
  kvcat requires auth_token_file (0600) unless insecure=true (tests only); engine sends
  catalog_token_file as Bearer. Current HTTP client does not support https:// endpoints.
