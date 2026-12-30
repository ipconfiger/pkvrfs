# Reviewer R03 — Engine PUT and write accounting

**Overall:** The core PUT flow is structurally coherent and many invariants (guard-based refunds, advisory reconciliation, stale-ns orphan accounting, RDMA uncertain handling) are implemented, but there are concrete gaps: least-privilege IAM/keyspace policies omit permissions required by implemented RDMA-abort and segment-PUT/Delete paths; DP-14 claim TTL is not tied to the expandable job deadline; advisory mode is not converted to sync under write_partial_grant; DP-14 hole/batch semantics and busy/unclaimed/claim_retries metrics are absent; and there are budget edge bugs (exact-overdraft job skipped, prepaid token leak on drain/close race, doubled deadline bytes, congestion can raise the PUT gate).

**Scope:** Engine PUT/write accounting at HEAD c207e92: crates/kvs3-engine/src/put.rs (single/segment/RDMA uploads, claim/publish/release flow, partial grant, budget guards, cleanup), write-related paths in crates/kvs3-engine/src/lib.rs (submit_put_items, deadlines, fail_queued_puts/expire_queued, publish/release loops, permit/congestion/probe/write breaker), breaker.rs, budget.rs write token/refund logic, PUT tests, and keyspace/IAM/deploy files that govern PUT/Abort/Delete permissions.

## Checks performed
- Read crates/kvs3-engine/src/put.rs in full (lines 1-1928) and checked cited line numbers with nl
- Read crates/kvs3-engine/src/budget.rs, breaker.rs, relevant lib.rs sections (classify/complete/note_put, submit_put_items, publish/release queues, drain/close/fail_queued_puts, probe/congestion, is_write_ready)
- Cross-checked DP-14/DP-02/DP-11/CS-08 design text in dev-docs/review_r5/design/data-plane.md and docs/config-reference.md, docs/architecture.md, deploy/README.md, deploy/iam/*
- Inspected ci/keyspace.toml, ci/gen_iam.py, tests/iam/matrix.json, deploy/iam/instance-policy.json, deploy/rustfs/iam-init.sh and deploy/rustfs/bucket-init.sh for PUT/Abort/Delete permissions
- Inspected PUT/RDMA/segment tests in crates/kvs3-engine/src/tests/mod.rs and tests/read_exec.rs, plus ci/test-manifest/rust-test.txt
- Inspected kvcat claim expiry/publish conflict logic in crates/kvs3-kvcat/src/claims.rs and crates/kvs3-kvcat/src/state.rs to verify claim TTL and publish-skip behavior
- Inspected crates/kvs3-common/src/s3/http1.rs multipart/abort/put and crates/kvs3-common/src/key.rs object/segment key construction

## Findings

### R03-F1: Instance IAM policy omits s3:AbortMultipartUpload required by the RDMA PUT abort path

- **Severity:** medium
- **Category:** security/compatibility
- **Confidence:** high
- **Claim:** Every RDMA multipart abort calls DELETE ?uploadId (s3:AbortMultipartUpload), but ci/keyspace.toml and deploy/iam/instance-policy.json grant no AbortMultipartUpload permission to the instance account.
- **Evidence:** crates/kvs3-engine/src/put.rs:569-580 (abort_best_effort calls s3.abort_multipart with 1s timeout), called at put.rs:669,699,716,725,750,764,779; crates/kvs3-common/src/s3/http1.rs:2388-2399 sends DELETE with uploadId; ci/keyspace.toml:9-14 row family engine=[Get,Put]; deploy/iam/instance-policy.json:25-35 only allows GetObject/PutObject on kv/*; ci/gen_iam.py:31-32 defines Abort but no family lists it; tests/iam/matrix.json:36-41 asserts engine Abort allowed=false/expected=false for row; deploy/iam/README.md:33 documents seg not granted; deploy/README.md:43 relies on 1-day AbortIncompleteMultipartUpload lifecycle cleanup.
- **Impact:** In least-privilege deployments with RDMA PUT enabled, any UploadPart decline/uncertain/4xx or CompleteMultipartUpload 4xx/timeout issues an abort that returns 403 and is silently ignored. Incomplete multipart uploads/parts remain stored until the 1-day lifecycle rule, so the documented 'Abort + HTTP fallback' safety path is nonfunctional and storage leaks. Mock tests accept any DELETE status and do not enforce IAM.
- **Recommended fix:** Add s3:AbortMultipartUpload to the engine row/multipart key grant in ci/keyspace.toml and regenerate deploy policies and tests/iam/matrix.json (or explicitly restrict/disable RDMA multipart when the permission is absent). Have abort_best_effort log/count non-2xx responses.
- **Verification:** Render instance-policy.json from keyspace, run an RDMA UploadPart-declined/uncertain case against RustFS 1.0.7/1.1.0 with that account, and assert DELETE abort returns 2xx and no incomplete multipart upload remains (or lifecycle only).

### R03-F2: Segment v1 PUT/delete permissions are absent from keyspace/IAM and 403 is hidden as fallback

- **Severity:** medium
- **Category:** compatibility/deploy
- **Confidence:** high
- **Claim:** The engine writes and best-effort deletes seg/... objects for segment packing, while ci/keyspace.toml sets seg-v1 engine=[]/kvcat=[] and the generated instance policy grants nothing for seg/*; segment 4xx failures are converted to per-key fallback without recording a config error.
- **Evidence:** crates/kvs3-engine/src/put.rs:366-373 builds seg/{ns}/... key via segment_object_key, put.rs:447-452 PUTs to that key, put.rs:530-536 counts orphan bytes, best-effort deletes it, and falls back on failure; put.rs:459-473 handles 401/403 in the segment loop but never calls record_config_error (contrast single-key path put.rs:1077-1079); ci/keyspace.toml:146-152 seg-v1 engine=[] kvcat=[]; deploy/iam/instance-policy.json:1-47 has no seg/* Allow (and no DeleteObject at all); deploy/iam/README.md:32-33 says seg/* not granted; docs/install-deploy.md:352 instructs enabling segment via io.segment_max_chunks>=2 + segment_v1_unsafe without mentioning IAM changes.
- **Impact:** With the documented opt-in (segment_max_chunks>=2 and segment_v1_unsafe=true) under shipped least-privilege IAM, every segment PUT gets 403, every job silently falls back to per-key PUTs, put_attempt_bytes/put_physical_wa double, put_orphan_bytes is charged for a segment that was never created, best-effort segment deletes also 403, and config_error_count stays 0 so misconfiguration is hidden. EN-09's zero-403 claim only holds because segment/RDMA are off by default.
- **Recommended fix:** Either grant the instance account PutObject/DeleteObject on seg/* when segment_v1_unsafe is enabled (regenerate policy/matrix and document the opt-in permission), or reject/disable segment writes when the permission/feature handshake is not present; call record_config_error on segment 4xx/403 responses.
- **Verification:** Run an engine PUT with segment_max_chunks=2/segment_v1_unsafe=true using the rendered instance policy against RustFS: assert segment PUT returns 200, delete of a failed segment can return 2xx, and a forced 403 increments config_errors and is not counted as orphan bytes.

### R03-F3: Claim TTL is derived from put_timeout_ms, not the expandable DP-14 job deadline

- **Severity:** medium
- **Category:** data-integrity/concurrency
- **Confidence:** high
- **Claim:** claim_ttl_s is fixed at max(CLAIM_TTL_S, put_timeout_ms/1000+10), so with default put_timeout_ms=20000 it is 60s even when write_partial_grant sets a job deadline up to 120s, violating DP-14's ttl_s=clamp(D+10,60,600).
- **Evidence:** crates/kvs3-engine/src/put.rs:1375 claim_ttl_s = CLAIM_TTL_S.max(inner.cfg.io.put_timeout_ms / 1000 + 10); config.rs:13 CLAIM_TTL_S=60; crates/kvs3-engine/src/lib.rs:5569-5584 deadline = clamp(3*(ahead+job_bytes)/rate,20s,120s) when write_partial_grant; put.rs:1689/1706 and 1466/1492 send this ttl_s; dev-docs/review_r5/design/data-plane.md:1563 requires ttl_s=clamp(D+10,60,600); crates/kvs3-kvcat/src/claims.rs:74 exp_ms=now+ttl_ms, 243-251 expires claims and allows re-claim; crates/kvs3-kvcat/src/state.rs:2860-2869 publish rejects a row when another owner holds an active conflicting claim (conflict_owner in claims.rs:551-556).
- **Impact:** A large DP-14 job whose deadline is 120s and whose upload takes >60s loses its kvcat claim while still uploading. Another instance can claim the same keys and hold/win them; when the first instance eventually publishes, conflict_owner makes kvcat skip the publish, and the engine still reports FAIL_OK/bytes_put and adds own_write locally, so the object exists in S3 but is absent from the catalog until re-upload/reconcile. It also causes duplicate uploads and claim churn.
- **Recommended fix:** Compute claim TTL from the actual job deadline (remaining duration D) as clamp(D+10,60,600), or pass the deadline duration into run_put_job_inner rather than using put_timeout_ms; add a test asserting the claim request ttl_s for a 120s partial-grant job is 130.
- **Verification:** Engine test with write_partial_grant=true and a job whose deadline is ~120s: capture kvcat /claim request and assert ttl_s>=120; or simulate clock past 60s and verify a second owner cannot claim while first upload is still in flight.

### R03-F4: Advisory claim mode is not converted to sync under write_partial_grant; a single 1s claim timeout discards the whole prefix

- **Severity:** medium
- **Category:** implementation-vs-design
- **Confidence:** high
- **Claim:** When write_partial_grant=true and claim_mode=advisory, run_put_job_inner still takes the advisory branch, which makes only one claim attempt with a 1000ms timeout and, with allow_unclaimed_writes=false, discards all already-uploaded rows and marks the entire job FAIL_SKIPPED; DP-14 specifies advisory runs as sync in this path and that transient claim timeouts are retried.
- **Evidence:** crates/kvs3-engine/src/put.rs:1465 opens the advisory branch independent of write_partial_grant; put.rs:1478-1501 spawns one claim with claim_wait=min(deadline-now,1000ms) and maps Ok(Err/len-mismatch) to None without retry; put.rs:1553-1568 overwrites outcomes to FAIL_SKIPPED, clears publish/success, and releases all key_ids; put.rs:1620-1631 cleans up uploads as orphans; dev-docs/review_r5/design/data-plane.md:1553 says claim_mode=advisory runs as sync in the DP-14 path; DP-14 claim_retry (design 1565-1575) retries once after timeout/5xx.
- **Impact:** For the documented combination write_partial_grant=true + claim_mode=advisory, a transient claim RPC >1s or a 5xx causes the engine to throw away the entire budget-granted prefix after already spending upload bandwidth; this directly defeats DP-14's 'claim timeout must not drop the job' goal.
- **Recommended fix:** In run_put_job_inner, when feat.write_partial_grant is enabled, route advisory to the sync claim/retry path (with the one-time warning required by design), or implement the same claim_retry for the advisory task before discarding uploads; add DP14-E2-style tests for both modes.
- **Verification:** Engine test with claim_mode=advisory, write_partial_grant=true, claim server delaying 1.5s: assert claim is retried and rows are written/published rather than all FAIL_SKIPPED with orphan bytes.

### R03-F5: DP-14 prefix-hole semantics are not implemented: rows after a failed/busy/tombstoned row are still uploaded and published

- **Severity:** medium
- **Category:** implementation-vs-design
- **Confidence:** high
- **Claim:** The sync path has no hole tracking or batching: a mid-prefix Busy/Tombstoned claim or upload failure does not stop later granted keys from being uploaded and published, whereas DP-14 requires batching and stopping after a hole.
- **Evidence:** crates/kvs3-engine/src/put.rs:1781-1837 scans all n keys, pushes every Granted index into upload_indices, and just sets FAIL_SKIPPED for Busy/Tombstoned/Unknown without recording a hole; put.rs:1188-1245 builds all upload tasks and perform_uploads keeps launching the next window regardless of prior failures; dev-docs/review_r5/design/data-plane.md:1529-1551 defines stepped batches with `if hole { break; }`, 1550 says tombstoned and final upload failure are holes, and DP14-E4 expects uploads to stop after the failing row; tests/read_exec.rs:1082-1140 and ci/test-manifest cover only a happy-path prefix write.
- **Impact:** Any mid-prefix claim conflict or upload failure still writes and publishes later parentless chunks: unnecessary S3/HTTP traffic, catalog entries that vLLM L3 will not consume, extra orphan/GC load; also no store_truncated cause=hole event exists for operators. With write_partial_grant enabled this is a behavioral regression against DP-14 acceptance criteria.
- **Recommended fix:** Implement the stepped/batched loop (including stopping at first hole for tombstoned/failed rows), or at minimum track a hole flag while constructing upload_indices/upload tasks and skip rows after it; emit store_truncated with cause=hole; add DP14-E4 engine test with an upload failure in the middle of a prefix.
- **Verification:** Unit/engine test: rows 0..48 with row 40 failing (or claim Tombstoned at row 40); assert no PUT attempts or publishes for rows >40 and budget refund equals unwritten rows.

### R03-F6: A job accepted at the exact overdraft boundary can have all uploads skipped because write_ready uses strict >

- **Severity:** medium
- **Category:** correctness/edge
- **Confidence:** high
- **Claim:** try_take_write accepts a job when tokens-b == -overdraft, leaving write_tokens exactly -overdraft; write_ready requires write_tokens > -overdraft, and upload_one/upload_segment_group re-check is_write_ready, so an accepted job can be skipped with FAIL_SKIPPED before any PUT when no refill has occurred.
- **Evidence:** crates/kvs3-engine/src/budget.rs:433-447 try_take_write accepts equality (tokens - b >= -overdraft) without the epsilon clamp that take_rows adds at budget.rs:363-371 ('already-granted job's in-flight uploads still observe write_ready=true'); budget.rs:450-458 write_ready uses strict >; put.rs:1431 calls try_take_write_bytes, then put.rs:815-821 and put.rs:328-330 return FAIL_SKIPPED if !inner.is_write_ready(); refill_write only advances when now_ms > last_write_ms (budget.rs:415-421), so same-millisecond checks get no refill. Trigger is deterministic for allow_unclaimed_writes=true with no kvcat: budget path consumes tokens, immediately proceeds to perform_uploads and upload_one in the same ms.
- **Impact:** A job that the write budget explicitly admitted (the HEAD-equivalent boundary case DP-14-U1 says must be granted) performs no S3 PUT, returns every row FAIL_SKIPPED, and refunds its tokens; with allow_unclaimed/fast claim this can silently drop writes until the next job/retry. It is timing dependent when a claim RPC takes >0ms, which makes it a latent flaky failure in production and tests.
- **Recommended fix:** Apply the same sub-row epsilon clamp in Budget::try_take_write as take_rows, or pass a granted/prepaid indicator so upload tasks for a job that already passed budget reservation do not fail on the write_ready re-check.
- **Verification:** Unit test: budget with burst=8, static_rate=1, job_bytes=16, allow_unclaimed_writes=true, no kvcat, 2 rows; assert upload_one/run_put_job still attempts PUTs and succeeds rather than returning FAIL_SKIPPED.

### R03-F7: Prepaid partial-grant tokens leak when the inner job exits early on closed/draining

- **Severity:** low
- **Category:** resource/lifecycle
- **Confidence:** high
- **Claim:** In the write_partial_grant path, take_rows deducts k*row bytes, but run_put_job_inner checks closed/draining in its early return before constructing WriteBudgetGuard, so a drain/close racing between the outer readiness check and the inner check permanently loses those tokens.
- **Evidence:** crates/kvs3-engine/src/put.rs:1280-1293 outer ready check then take_rows; put.rs:1337-1342 truncates and calls run_put_job_inner with Some(k*row); put.rs:1387-1420 early closed/draining branch returns before put.rs:1427-1430 creates WriteBudgetGuard (whose Drop at put.rs:73-87 is the only refund path). The same gap exists for panics before guard creation.
- **Impact:** Drain is a routine weight-switch operation; if a partial-grant job enters inner early while draining/closing, its prepaid tokens are not refunded and write_budget_refunded_bytes is not incremented. Subsequent jobs have a smaller write budget than the configured bucket until refill, violating DP14-E5's requirement that budget returns to zero accounting after repeated drain/close.
- **Recommended fix:** Create the WriteBudgetGuard (or an explicit refund) around take_rows in run_put_job before invoking run_put_job_inner, or move the closed/draining check after guard creation; ensure the early path settles/refunds prepaid tokens.
- **Verification:** Deterministic engine test factoring/injecting drain after take_rows and before inner early check: assert available_write returns to the pre-job token level and write_budget_refunded_bytes equals k*row.

### R03-F8: DP-14 shrinkable deadline double-counts the current job's bytes

- **Severity:** low
- **Category:** correctness/implementation-vs-design
- **Confidence:** high
- **Claim:** submit_put_items adds job_bytes to inflight_write_bytes before computing the deadline, then computes 3*(inflight_write_bytes + job_bytes)/rate, adding the current job twice relative to design D=clamp(3*(ahead+job_bytes)/rate,20s,120s).
- **Evidence:** crates/kvs3-engine/src/lib.rs:5565 increments b.inflight_write_bytes by job_bytes; lib.rs:5572-5583 then reads b.inflight_write_bytes as `ahead` and evaluates 3.0*(ahead.saturating_add(job_bytes) as f64)/rate; design data-plane.md:1524 defines D from bytes ahead plus this job's bytes. For a single 128x20MiB job at 125MB/s this yields ~120s (cap) instead of ~61-64s.
- **Impact:** Deadlines are up to ~2x the designed value for single large jobs, holding inflight/pending slots and pooled connections longer than intended and weakening the DP-14 deadline bound; jobs that should expire/fail around D can run to 120s, increasing memory pressure from vLLM primary slots (design explicitly notes slot occupancy risk).
- **Recommended fix:** Compute ahead from inflight_write_bytes minus this job's bytes (or compute the deadline before incrementing inflight_write_bytes), then use ahead + job_bytes.
- **Verification:** Unit test with a single job of known row_bytes and rate asserting deadline-now equals clamp(3*job_bytes/rate,20,120), not clamp(6*job_bytes/rate,...).

### R03-F9: note_put_congestion can increase the PUT permit limit from 1 to 2

- **Severity:** low
- **Category:** concurrency/flow-control
- **Confidence:** high
- **Claim:** On 503/429, note_put_congestion computes next=max(floor(cur*0.7), min(2,local)); when the current effective permit limit is 1 and local>=2, this raises the limit to 2 instead of shrinking it.
- **Evidence:** crates/kvs3-engine/src/lib.rs:1448-1465: cur = put_gate.limit().min(local); next = ((cur as f64 * 0.7).floor() as u32).max(2.min(local)); put_gate.set_limit(next). With cur=1, local>=2: floor(0.7)=0, max(0,2)=2. Called from put.rs:1022 and put.rs:480 on 503/429.
- **Impact:** An instance already throttled to one PUT permit (e.g., kvcat put_permits=1 under fleet congestion) doubles its permit allocation on the very 503/429 response that should back it off, potentially exceeding the fleet PUT cap and worsening overload; it also violates AV-11's 'shrinks the effective PUT permit limit' behavior.
- **Recommended fix:** Cap the result at cur: let next = ((cur*7)/10).max(2.min(local)).min(cur) (or if cur<=floor, keep cur), and add a unit test with limit=1/local=2.
- **Verification:** Engine test: set put_gate limit 1 (local max_inflight_puts=2), call note_put_congestion and assert limit remains 1; with limit 4 assert it becomes at least 2 and <4.

### R03-F10: DP-14 busy/unclaimed/claim_retries/put_rate metrics and store_truncated log are not implemented

- **Severity:** medium
- **Category:** observability/implementation-vs-design
- **Confidence:** high
- **Claim:** EngineMetrics defines write_rows_busy and write_rows_unclaimed but no code ever increments them; claim_retries, put_rate_bytes_per_s and event=store_truncated similarly do not exist, although handoff-r5 claims DP-14 implemented and design requires these signals.
- **Evidence:** crates/kvs3-engine/src/metrics.rs:56-57 fields exist and 292-303 have match arms for 'busy'/'unclaimed'; crates/kvs3-engine/src/put.rs:1802-1815 and 1608-1614 handle Busy/Tombstoned/Unknown/None with no write_rows call; put.rs:1738-1768 and 1553-1568 claim-failure/allow_unclaimed paths do not call write_rows('unclaimed'); grep over crates shows zero occurrences of claim_retries, put_rate_bytes_per_s, store_truncated; design data-plane.md:1603-1604 requires write_rows budget/busy/exists/unclaimed, counters claim_retries/put_rate_bytes_per_s, and store_truncated log.
- **Impact:** Operators cannot observe claim contention or retries (busy/unclaimed gauges are always 0), cannot distinguish claim failure from budget truncation, and DP-14 acceptance/KPI evidence is incomplete; the handoff 'DP-14 implemented' claim is stronger than the code.
- **Recommended fix:** Increment write_rows('busy') for Busy/Tombstoned/Unknown claim statuses and write_rows('unclaimed') on claim-failure fallback paths, add claim_retries and put_rate_bytes_per_s counters, and emit structured event=store_truncated logs for budget/hole/deadline/unclaimed truncation; add assertions in tests.
- **Verification:** Run engine tests returning claim statuses busy/tombstoned and a claim timeout with allow_unclaimed_writes; assert write_rows_snapshot busy/unclaimed are nonzero and stats_map contains claim_retries/put_rate_bytes_per_s.

### R03-F11: Sync claim retry ignores Retry-After and retries non-retryable errors with fixed backoff

- **Severity:** low
- **Category:** protocol/implementation-vs-design
- **Confidence:** high
- **Claim:** The claim retry loop sleeps a fixed 200ms and retries on any error including 4xx/connect, and kvcat_client still returns String errors, so DP-14/CP-07's error classification and 503 Retry-After wait are not implemented.
- **Evidence:** crates/kvs3-engine/src/put.rs:1691-1729 loops [(1000ms,Some(200)),(2000,None)] and matches Ok(Err(_))|Err(_) uniformly, sleeping 200ms regardless of status; put.rs:1691 comment cites DP-14; crates/kvs3-engine/src/kvcat_client.rs:862-894 claim_with_trace returns Result<Vec<ClaimStatus>,String> and discards status details into format!('claim status {status}'); no Retry-After/KvcatError symbol exists (grep empty); dev-docs/review_r5/design/data-plane.md:1531-1557 specifies KvcatError variants and optional Retry-After pause 200-2000ms; DP14-E2 expects 0.8-1.2s spacing for 503 Retry-After:1.
- **Impact:** On 400/403 claim misconfiguration the engine wastes ~200ms and a duplicate claim request per job, and on 503 overload it retries too early instead of honoring Retry-After, increasing load on an already overloaded kvcat; no test covers DP14-E2.
- **Recommended fix:** Introduce the typed KvcatError (or at least surface status/Retry-After), break immediately on Connect/4xx, and sleep Retry-After (clamped 200-2000ms, jittered) on 503; add DP14-E2 test.
- **Verification:** Engine test with claim server returning 503 + Retry-After: 1 then granted: assert two claim requests are separated by ~0.8-1.2s; test 400 returns after one attempt with no 200ms retry.

### R03-F12: Partial-grant suffix reports invalid keys as FAIL_SKIPPED instead of FAIL_LOCAL

- **Severity:** low
- **Category:** protocol/API
- **Confidence:** high
- **Claim:** When write_partial_grant truncates k>0 rows, all suffix rows are appended as FAIL_SKIPPED even if a suffix offload key is unparseable, unlike the k==0 and non-partial budget-denied paths that map invalid keys to FAIL_LOCAL.
- **Evidence:** crates/kvs3-engine/src/put.rs:1343-1345 extend comp.ok/failures with FAIL_SKIPPED for n-k rows without checking key_id_string; compare put.rs:1312-1319 (k==0 maps invalid keys to FAIL_LOCAL) and put.rs:1432-1437 (non-partial budget denial maps invalid to FAIL_LOCAL); submit_put_typed also documents invalid keys must report FAIL_LOCAL (lib.rs:809-811).
- **Impact:** Callers and metrics see invalid keys as budget-skips rather than local/protocol errors, and the suffix FAIL_LOCAL rows are never counted in write_rows_error; inconsistent completion semantics depending on budget grant size.
- **Recommended fix:** Before extending failures, inspect job.keys[k..] and map key_id_string(key).is_none() to FAIL_LOCAL, matching the k==0 and non-partial paths; add a partial-grant test containing an invalid key after the truncation boundary.
- **Verification:** Engine test with partial grant k=2 of 4 keys where key index 3 is b'bad': expect failures [..., FAIL_LOCAL] for that index and write_rows_error incremented accordingly.

### R03-F13: DP-14 test coverage is happy-path only, letting the above defects pass CI green

- **Severity:** low
- **Category:** test-quality
- **Confidence:** high
- **Claim:** The only engine DP-14 test asserts a happy-path 100-row prefix; there are no engine tests for DP14-E1/E2/E4/E5 (claim retry/Retry-After, hole stop, budget refund after partial grant, drain/close accounting), and no assertions for busy/unclaimed metrics or claim TTL.
- **Evidence:** crates/kvs3-engine/src/tests/read_exec.rs:1082-1140 dp14_u2_partial_grant_writes_longest_prefix only checks failures[..100]==OK, suffix SKIPPED, bytes=800, PUT count=100; ci/test-manifest/rust-test.txt:287 lists only that DP14 test; design data-plane.md:1617-1623 defines DP14-E1..E5; grep finds no tests for write_rows_busy/unclaimed or claim_retries.
- **Impact:** CI cannot detect the token leak on drain, advisory+partial prefix discard, hole-continuation, deadline preflight, congested permit increase, or missing metrics; the handoff's 'all P1-P3 implemented and checked by local gates' overstates DP-14 coverage.
- **Recommended fix:** Add deterministic engine tests for DP14-E1 (partial grant + refund + suffix pending cleanup), E2 (claim timeout/503 Retry-After), E4 (mid-prefix failure stops later uploads), E5 (drain/close budget/inflight/pending return to zero), plus advisory+partial path and busy/unclaimed metric assertions.
- **Verification:** Run cargo test -p kvs3-engine with the added tests; each should fail on current HEAD as described in the corresponding findings above.

## Rejected / uncertain
- crates/kvs3-engine/src/breaker.rs:196-202 treats any record() during HalfOpen as a probe completion without checking allow_probe(), so an in-flight PUT finishing after open_until could close/reopen the breaker before the loop probe; however tests/breaker.rs:87-91 explicitly codify record_success closing HalfOpen, so this may be an intentional simplification rather than an unintended defect.
- try_rdma_put treats CompleteMultipartUpload HTTP 200 as success without parsing the response XML for an embedded <Error> body (put.rs:739-743, http1.rs:2360-2386); S3-compatible stores can return 200 with an error body, but RustFS 1.0.7 behavior was not verified here and mock tests only do status checks.
- Single-key ObjMeta.mac is published as empty while the S3 object carries x-amz-meta-kv-mac (put.rs:874-878 vs 1069); tests/mod.rs:5847 asserts empty mac and GET verifies the S3 header via GetSpec, so this appears intentional for legacy single-key objects, though it means kvcat-stored row metadata lacks MAC for those rows.
- Rust engine default durability_by_class maps auto/session to temp (config.rs:106-112) while Python default is all-durable (python/kvs3/config.py:55 and generated schema); Python likely serializes its resolved map into engine JSON, and docs/config-reference.md:170 still documents temp defaults, so runtime impact is unproven and outside the focused PUT-path review.
- The segment fallback path reuses the original S3Store handle for per-key fallback after credential refresh (put.rs:536 uses s3 rather than current_s3); only affects the rare case where refresh succeeded and the retried segment still failed, so impact is low and not reported as a standalone finding.
- RDMA CompleteMultipartUpload 4xx path aborts then falls back; if the complete actually succeeded but returned a retriable-looking 4xx due to a proxy, the fallback overwrites with identical HTTP PUT content (content-addressed idempotent), so no data corruption was found there.
