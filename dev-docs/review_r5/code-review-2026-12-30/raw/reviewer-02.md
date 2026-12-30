# Reviewer R02 — Engine legacy GET and S3 HTTP/RDMA read path

**Overall:** The legacy GET path is well structured around header validation before body writes and streaming xxh3, and the legacy slot-clear guard was added correctly, but several read-path guarantees are broken or only implemented on one branch: RDMA uncertainty/retry classification is over-broad and can race native writes, endpoint failover is effectively unreachable on timeouts, recovery probes mishandle normal 404 bodies, segment reads omit slot clearing and fail open on missing MACs, and legacy error classification diverges from the R5 completion/breaker contract. Several of these are explicitly called out as defects to fix in the R5 design/issue documents and are still present at HEAD.

**Scope:** HEAD c207e92: crates/kvs3-engine/src/get.rs legacy GET and segment read paths; crates/kvs3-common/src/s3/http1.rs read/RDMA/range/probe/retry paths; crates/kvs3-common/src/s3/mod.rs; related engine/HTTP tests and dev-docs/review_r5 design docs.

## Checks performed
- Read full crates/kvs3-engine/src/get.rs (1790 lines) and traced fetch_one_inner, prefetch_one, segment span, job completion/release-token paths.
- Read crates/kvs3-common/src/s3/http1.rs read paths: request_into_parts_rdma, perform_into, perform_range, read_head/read_response, classify_rdma_outcome, get_into_rdma/get_range_into, probe_endpoint, send_raw_opts.
- Inspected supporting code: lib.rs (refresh_s3_credentials, s3_http_config, build_s3, complete, RDMA release), endpoints.rs (pick/on_idle/recovery/probe), rdma.rs, read_exec.rs error mapping, verify.rs, slots.rs.
- Cross-checked tests in crates/kvs3-engine/src/tests/{get.rs,mod.rs,read_exec.rs} and crates/kvs3-common/src/tests/{s3_http1.rs,dp_common.rs} for false-green cases and locked-in semantics.
- Compared against dev-docs/review_r5/design/data-plane.md, R5_DEV_PLAN.md, R5_ISSUES.md, docs/protocol.md, docs/install-deploy.md.

## Findings

### R02-F1: Stale pooled-connection retry reissues RDMA GET into the same slot while a prior native transfer may still be pending

- **Severity:** high
- **Category:** concurrency/data-integrity
- **Confidence:** high
- **Claim:** request_into_parts_rdma retries the entire request on a pooled connection after any HttpError::Io or ShortBody{got:0}, including when rdma_requested was true and the first RDMA request may already have triggered a native write into dst.
- **Evidence:** crates/kvs3-common/src/s3/http1.rs:414-445 (retry loop), 417-428 (write_request/read_head/perform_into), 564-566 (retryable_stale_error includes Io(_) and ShortBody{got:0}); design data-plane.md:685 already names this exact defect ('同一规则也作用于带 RDMA 头的请求，会在前一次原生写未决时再次写同一槽位').
- **Impact:** A pooled RDMA connection that is reset or EOFs after the request was sent causes a second RDMA request to be sent on a fresh connection to the same dst address; the first server/NIC transfer may still be writing the slot, producing concurrent native writes/slot corruption and hiding the uncertain outcome from the deferred-release machinery.
- **Recommended fix:** For rdma_requested, never transparently retry after write_request may have sent the request on a pooled connection; return the error/outcome as uncertain (or track bytes-written and only retry pre-send failures). For plain HTTP reads, restrict stale retry to failures before any response byte was written.
- **Verification:** Add a unit test with a pooled connection where the server reads the RDMA GET request, writes probe bytes into the advertised slot, and closes without a reply. Assert only one request is ever sent (or outcome.uncertain==true and engine emits release_token); current code sends a second request into the same dst.

### R02-F2: RDMA connect failures before any request is sent are marked uncertain, block endpoint failover, and quarantine slots for T+margin

- **Severity:** high
- **Category:** error-classification/availability
- **Confidence:** high
- **Claim:** classify_rdma_outcome treats every error when RDMA headers were attached, including TCP connect refusal/timeout before request headers were sent, as uncertain=true; get_into_rdma then returns immediately without trying other endpoints, and the engine registers an RDMA release token.
- **Evidence:** crates/kvs3-common/src/s3/http1.rs:1502-1515 (uncertain = rdma_attempted && !VerifyHeader/LengthMismatch), 2057-2076 (return outcome immediately on uncertain), 235-246 (connect errors); crates/kvs3-engine/src/get.rs:698-712, 743-753, 1646-1650, 1768-1772; docs/protocol.md:17 says uncertain applies 'after headers were sent'; test crates/kvs3-engine/src/tests/mod.rs:3125-3142 explicitly expects a release_token for a closed port with no request sent.
- **Impact:** With endpoints [dead, healthy], an RDMA GET to the dead first endpoint is classified uncertain, is not failed over to the healthy endpoint, and fails the key; a never-sent request still quarantines its slot and job keys for rdma.transfer_timeout_ms + release_margin_ms (default 65 s) and increments rdma_uncertain. This defeats DP-06 failover and inflates pending releases under connection-refused outages.
- **Recommended fix:** Track whether the request was actually written/sent (e.g., return it in GetIntoOutcome or distinguish Connect/connect-timeout errors in classify_rdma_outcome). Pre-send connect failures must be certain failures and eligible for endpoint failover without a release token; only post-send timeout/reset/5xx should be uncertain.
- **Verification:** Two-endpoint test where endpoint 1 refuses connections and endpoint 2 serves a valid RDMA/HTTP response: expect success on endpoint 2 and release_token==0. Also assert a single unreachable endpoint yields FAIL_TRANSIENT with rdma_uncertain==0 and no release token (current tests assert the opposite).

### R02-F3: Plain S3 501/error decline without x-amz-rdma-reply is classified uncertain and never retried over plain HTTP

- **Severity:** medium
- **Category:** protocol/RDMA-fallback
- **Confidence:** high
- **Claim:** rdma_declined is set only when a non-200 response carries an x-amz-rdma-reply header; an HTTP 501 Not Implemented / S3 error response to an RDMA-headed GET without that header becomes uncertain (status>=500) and is not retried plain HTTP.
- **Evidence:** crates/kvs3-common/src/s3/http1.rs:864-875 (rdma_declined = rdma_requested && rdma_reply_raw.is_some()), 1492-1499 (status>=500 && !rdma_declined => uncertain), 2072-2076; crates/kvs3-engine/src/get.rs:597-605 only retries plain HTTP when r.rdma_declined; docs/protocol.md:16 and docs/install-deploy.md:364 say an S3 error/501 decline is retried once over plain HTTP.
- **Impact:** Servers/proxies that reject unknown x-rustfs-nixl-* headers with a generic 501/NotImplemented S3 error (no rdma-reply header) never get the documented plain-HTTP retry; the GET fails transient, issues a release token, and counts an uncertain RDMA outcome even though no RDMA transfer occurred.
- **Recommended fix:** Treat explicit decline responses (at least HTTP 501/NotImplemented/S3 decline codes, keeping HTTP 500 without a reply conservative if required) as rdma_declined/fallback and retry once over plain HTTP without uncertainty; add the status/code mapping explicitly to perform_into.
- **Verification:** Mock an RDMA-headed GET returning HTTP 501 with S3 XML (no x-amz-rdma-reply) followed by a valid plain HTTP GET. Expect two requests, FAIL_OK, no release token; current code sends one request and returns FAIL_TRANSIENT with uncertain release.

### R02-F4: read_response applies max_body to error responses, so recovery GET probe cannot see a normal 404 body (TooLarge -> NoReply)

- **Severity:** high
- **Category:** endpoint-recovery/compatibility
- **Confidence:** high
- **Claim:** read_response rejects any Content-Length > max_body before considering status; probe_endpoint passes max_body=64 for recovery GET and expects Ok(status==404) to trigger PUT-then-GET. A normal S3/mocks3 404 XML body (~210 bytes) becomes HttpError::TooLarge, mapped to ProbeErr::NoReply, so the PUT probe is never performed.
- **Evidence:** crates/kvs3-common/src/s3/http1.rs:1348-1353 (expected > max_body -> TooLarge), 1770-1778 (probe GET max_body=64; Err(_) -> NoReply), 1780-1812 (404 path); crates/kvs3-mocks3/src/rustfs_rules.rs:144 SAMPLE_404_BODY is >64 bytes; crates/kvs3-common/src/s3/endpoints.rs:480-499,726-732 recovery accepts only 200 for GET probes.
- **Impact:** Engine recovery probes for a missing/deleted probe object fail as 'no reply' instead of writing the probe object and recovering; endpoints stay ejected or flap, and any caller using a small max_body (probe/conditional ops) loses the real HTTP status and S3 error code on 4xx/5xx responses with larger XML bodies.
- **Recommended fix:** Do not fail read_response with TooLarge for non-2xx responses: either raise/cap error-body reading separately from successful-body limits (e.g., read up to min(CL,64KiB) and return status), or give probe_endpoint a larger max_body while still bounding error bodies. Keep TooLarge behavior for successful bodies.
- **Verification:** Serve GET 404 with SAMPLE_404_BODY (CL > 64) then 200 16-byte body after PUT; call probe_endpoint(authority, true) and assert Ok(200) with a PUT observed. Current code returns Err(NoReply) and never sends PUT.

### R02-F5: Recovery GET probe accepts HTTP 200 with any body length as alive despite requiring a 16-byte body

- **Severity:** medium
- **Category:** endpoint-recovery
- **Confidence:** high
- **Claim:** Both recovery-GET return paths return Ok(r.status) when status==200 but body.len()!=16, and recovery_code_ok treats any 200 as recovered, so a 200 with empty/wrong body marks the endpoint healthy.
- **Evidence:** crates/kvs3-common/src/s3/http1.rs:1803-1806 and 1813-1816; crates/kvs3-common/src/s3/endpoints.rs:480-495,726-732 (recovery_code_ok(get=true) only checks code==200); comment at http1.rs:1737-1738 states GET recovery must return 200 with a 16-byte body.
- **Impact:** A proxy/captive error page or an endpoint whose data path returns empty 200s (but not the probe object) is accepted as recovered; the endpoint is re-enabled only to fail real reads, and the explicit 16-byte verification in probe_endpoint is ineffective.
- **Recommended fix:** Return Err(ProbeErr::NoReply) or a distinct failure for status==200 with body length !=16 in both branches (or have recovery_code_ok distinguish probe result from HTTP status); only Ok(200) should mean alive.
- **Verification:** Mock probe GET returning 404, PUT 200, then GET 200 with Content-Length 0/body empty. Assert probe_endpoint returns Err and endpoint remains Ejected; current returns Ok(200) and recovers.

### R02-F6: Segment GET path never clears destination slots on validation failure, timeout, cancellation, or deadline expiry

- **Severity:** medium
- **Category:** data-integrity/slot-lifecycle
- **Confidence:** high
- **Claim:** fetch_segment_span takes slot_mut slices directly into RangeRowTarget and perform_range writes them before per-row xxh3/MAC/len verification; every failure/cancel path (including per-row FAIL_CORRUPT and deadline expiry after body receipt) leaves the slot bytes in place. Only legacy fetch_one_inner and read_exec fetch_row use SlotClearOnFailure.
- **Evidence:** crates/kvs3-engine/src/get.rs:1011-1018 (slot_mut into targets), 1175-1259 (validation loop; failed rows not cleared), 1261-1310 (error/deadline returns), 579-583/892-903 (legacy SlotClearOnFailure), crates/kvs3-engine/src/read_exec.rs:1394 (v2 uses guard); no SlotClearOnFailure usage in segment code.
- **Impact:** After commit 0c7f031 the legacy path guarantees failed GET slots are zeroed, but segment reads (segment_max_chunks>=2) violate the same invariant: an unverified/partially-written or even fully validated-but-cancelled row remains in the vLLM primary slot while its completion reports failure/cancellation.
- **Recommended fix:** Guard every segment target dst (e.g., per-row SlotClearOnFailure or explicit zeroing on all non-OK outcomes including drop/cancellation), setting keep=true only for rows returned FAIL_OK. Ensure timeout/future drop zeroes rows delivered to perform_range.
- **Verification:** Segment test with sentinel-filled slots and range responses that (a) mismatch row 1 xxh3 and (b) time out mid/after body; assert failed rows are all zero, not sentinel or response bytes. Current code leaves response bytes in the slot.

### R02-F7: Legacy error classification contradicts the R5 contract: MAC mismatch becomes CORRUPT + corrupt report and non-5xx/connect errors feed the read breaker

- **Severity:** medium
- **Category:** error-classification
- **Confidence:** high
- **Claim:** Legacy fetch_one_inner maps VerifyHeader("mac") to FAIL_CORRUPT and mark_absent_raw_key(..., corrupt=true), while the R5 contract and v2 read_exec map MAC failures to LOCAL with per-key cooldown and no corrupt report. Legacy also calls breaker.record_error for connection errors, timeouts, 403/404 config errors, protocol/length errors and all non-200 statuses, whereas DP-06 restricts breaker samples to final 5xx/408/429.
- **Evidence:** crates/kvs3-engine/src/get.rs:714-753, 756-843 (breaker.record_error and VerifyHeader generic branch); crates/kvs3-engine/src/read_exec.rs:1342-1359 (mac => RowOut::local); R5_DEV_PLAN.md:427-436 (code 5 LOCAL: MAC class no corrupt report; code 6 CONFIG 403/bucket no breaker); design/data-plane.md:956-958 (breaker samples only final 5xx/408/429; connect/404/verify/403 not counted).
- **Impact:** MAC key rotation/misconfiguration (or a mismatch on one object) reports healthy objects as corrupt to kvcat and can trigger verify/tombstone workflows; connection failures, blackholed endpoints or a misconfigured bucket/expired token can supply 20+ breaker errors and open the read breaker for 30 s, turning local/transport failures into a global read outage.
- **Recommended fix:** Share the v2 row outcome classification with the legacy path: add a dedicated "mac" branch returning FAIL_LOCAL + key cooldown + no corrupt report; only record breaker errors for final 5xx/408/429 responses (and matching the DP-06 retry-complete rule), not connect/timeout/403/404/verify/protocol outcomes.
- **Verification:** Tests with configured mac_key and bad/missing MAC asserting failures==[FAIL_LOCAL] and report_buf.corrupt empty; tests injecting 20+ connect failures or 403/404 responses and asserting read breaker window errors/state remain Closed. Current code fails both.

### R02-F8: Legacy/range endpoint failover on timeout is preempted by an identical outer deadline, and HTTP 5xx statuses never fail over

- **Severity:** medium
- **Category:** endpoint-retry
- **Confidence:** medium
- **Claim:** Engine S3Store uses read_timeout=get_timeout_ms with total_timeout=None, while legacy fetch_one sets fetch_deadline=min(job.deadline, now+get_timeout_ms) and wraps all of get_into_rdma in timeout_at. The inner read timeout starts only after connect/write, so the outer timeout always fires first and drops get_into_rdma before it can set avoid and try the next endpoint. Similarly fetch_segment_span passes the same timeout to both the outer timeout and get_range_into. Additionally, get_into_rdma returns immediately for any Ok(IntoResponse) including HTTP 5xx/408/429.
- **Evidence:** crates/kvs3-engine/src/lib.rs:2752-2758 (read_timeout=get_ms, total_timeout=None); crates/kvs3-engine/src/get.rs:584-596 and 90-101 (outer timeout_at), 1164-1167 (segment outer timeout same value); crates/kvs3-common/src/s3/http1.rs:2057-2080 (await_http(None), outcome.result.is_ok() returns without failover), 2146-2176 (range per-attempt timeout equals outer); docs design/data-plane.md:964-965 requires GET/HEAD/LIST endpoint switching on failures.
- **Impact:** With two endpoints where the first accepts TCP and then blackholes, a legacy GET or ranged GET always fails at the object timeout without ever contacting the healthy endpoint (KPI-43/44 failover not achieved); 5xx/408/429 responses also return immediately instead of trying another endpoint or using get_retries, so a server-erroring endpoint truncates jobs until endpoint ejection/breaker.
- **Recommended fix:** Make per-attempt/read timeout strictly smaller than the remaining object deadline (or let get_into_rdma/get_range_into enforce the deadline internally so a timed-out attempt returns and fails over), and treat retryable HTTP statuses (408/429/5xx per DP-05/DP-06) as endpoint-retryable on the legacy read path.
- **Verification:** Two-endpoint test with endpoint 1 silent (accepts, never replies) and endpoint 2 valid: assert endpoint 2 receives the request before get_timeout_ms and GET succeeds. Current test/behavior times out on endpoint 1 with one request, and status-500 test confirms no second endpoint request.

### R02-F9: 401/403 credential refresh rebuilds a new S3Store/HttpClient/EndpointSet per failing key with no single-flight, discarding pools/health and leaking old recovery tasks

- **Severity:** medium
- **Category:** resource/lifecycle
- **Confidence:** high
- **Claim:** refresh_s3_credentials calls build_s3 (new S3Store, HttpClient pool, EndpointSet with its own prober) and replaces ctrl.s3 for every concurrent 401/403; there is no single-flight or 5 s throttle. Old EndpointSet recovery tasks are never shutdown, and the temp-bucket retry after a main-bucket 401/404 uses the stale pre-refresh s3 Arc.
- **Evidence:** crates/kvs3-engine/src/get.rs:616-633 (refresh + retry), 643-693 (temp retry uses captured s3 at 646/662, then refresh again at 675-690); crates/kvs3-engine/src/lib.rs:2764-2806 (build_s3 + replace; install_endpoint_health at 2780; no shutdown); crates/kvs3-common/src/s3/endpoints.rs:456-499 (recovery_loop holds Arc<EndpointSet> and spawns until stop flag, with Weak prober); design/data-plane.md:963 requires long-lived S3Store/EndpointSet/pool and single-flight credential refresh with 5 s minimum interval.
- **Impact:** On an auth outage or IAM misconfiguration, 32 concurrent GET keys each read the credential file, install a new store/pool/EndpointSet (losing endpoint ejection state and clearing warm connections), and potentially spawn duplicate recovery probes; old EndpointSet recovery loops for an ejected endpoint never get stop_recovery and keep failing Weak upgrade/NoReply on the live runtime. The temp retry with old credentials causes an extra failed round trip and a second reload.
- **Recommended fix:** Keep S3Store/EndpointSet/pool long-lived and replace only an Arc<CredState{creds,gen,sign_key}> inside it, with single-flight + >=5 s throttle. Pass the refreshed store into the temp-bucket retry, and call endpoint_set().shutdown() when a store/set is retired.
- **Verification:** Fire 32 concurrent 401/403 GETs and assert one credential reload/new generation while the existing pool is reused; check endpoint_health=on old recovery task exits after refresh (or add a test counting spawned tasks). Current code shows N reloads and new stores; temp retry with old store is visible as a second 401.

### R02-F10: Segment read fails open when row.mac is empty even with mac_key configured (and trusts unvalidated seg placement)

- **Severity:** high
- **Category:** security/header-validation
- **Confidence:** high
- **Claim:** In fetch_segment_span, MAC verification is skipped whenever row.mac is empty (or mac_key is None), even if mac_key is Some; legacy validate_kv_headers is fail-closed for a configured key. The segment row's seg/offset/xxh3/mac all come from the kvcat segmap response without verifying seg belongs to the current namespace.
- **Evidence:** crates/kvs3-engine/src/get.rs:1210-1218 (if let Some(mk) ... if !row.mac.is_empty() { verify }), 1134-1141, 1203-1209, 1284-1290; contrast crates/kvs3-common/src/s3/http1.rs:768-779 (missing/mismatched MAC rejected when mac_key Some); R5_ISSUES.md:871-876 RC-94 documents this exact unsigned-placement/empty-MAC substitution.
- **Impact:** With segment reads enabled (segment_max_chunks>=2), a data-token holder can publish a row whose seg points at arbitrary bytes with an empty MAC and self-consistent xxh3; the reader returns FAIL_OK and loads attacker-chosen bytes into a vLLM slot instead of the requested KV row, bypassing MAC authentication. Cross-namespace seg references are also accepted.
- **Recommended fix:** Fail closed when mac_key is configured and row.mac is empty (dedicated reason, local cooldown/count, not corrupt report), validate row.mac over canonical fields, and validate seg prefix/namespace and offset bounds before issuing Range GETs. Prefer a self-describing segment index so placement is authenticated.
- **Verification:** Segment unit test with mac_key configured and segmap entry mac="": assert row is not FAIL_OK and slot is not treated as valid; current code returns FAIL_OK and copies the chosen bytes. Also test seg pointing outside seg/{ns}/.

### R02-F11: Legacy prefetch Ready hit performs full-row memcpy while holding the global prefetch mutex; prefetch path remains despite DP-17 removal

- **Severity:** low
- **Category:** performance/lock-hold
- **Confidence:** high
- **Claim:** The match scrutinee `inner.prefetch.lock()...take_ready(...)` keeps the MutexGuard alive through the entire match expression, so dst.copy_from_slice(&data) copies a full row (e.g. 20 MiB) under the global prefetch lock; all normal GETs also lock that mutex when consulting prefetch. The engine still exposes submit_prefetch/prefetch cache although Python rejects nonzero prefetch_window and the design lists the engine prefetch code for deletion.
- **Evidence:** crates/kvs3-engine/src/get.rs:439-456 (lock guard in match scrutinee, copy in arm), crates/kvs3-engine/src/lib.rs:5644-5701, 6383-6425; python/kvs3/config.py:522-526; dev-docs/review_r5/design/tier-policy.md:1703-1706 deletion list; R5_ISSUES.md:277-281 RC-21 describes this exact lock-held memcpy.
- **Impact:** A prefetch hit can block every GET in the engine on the prefetch mutex for a full row copy, serializing read throughput; when prefetch_window is disabled by Python the dead path/FFI still exists and can be invoked directly, creating a latent budget-bypassing download path.
- **Recommended fix:** Drop the MutexGuard before copying (extract Arc<Vec<u8>> into a local, then release lock), or remove the scratch prefetch path entirely per DP-17 and remove submit_prefetch from the FFI surface.
- **Verification:** Code inspection of temporary lifetime confirms guard held; add a timing/concurrency test or explicit drop guard before copy. Current tests do not assert lock release before memcpy.

## Rejected / uncertain
- Segment path also marks every 404 (including NoSuchBucket/AccessDenied) as absent because perform_range discards the error body and returns StoreError::Status{404,code:""} (get.rs:1284-1290). This is the known RC-67 issue; left under the segment/kvcat reviewer rather than duplicated as a new finding, but it is still present at HEAD.
- I did not report the legacy/segment stale namespace capture on in-flight jobs (run_get_job_segment captures ns at 1358 but fetch_segment_span re-reads current_ns at 1132; legacy mark_absent/cooldown also lacks the v2 ns_current guard), because whether a namespace switch can overlap active legacy reads depends on drain/fence ordering and Python call sequencing not fully closed in this pass.
- I did not report read_response/perform_into silently discarding bytes read beyond Content-Length and still pooling (read_response ~1356-1359) or leaving bytes arriving later on the socket, since it requires a malformed/non-conforming server and RustFS sends exact Content-Length.
- I did not report the duplicated EndpointSet instances (S3Store endpoint_set vs ReadExec.endpoints at read_exec.rs:567 and lib.rs:2780) as a standalone finding; it causes endpoint_state metrics to reflect only exec.endpoints on the legacy path and duplicate probes, but it is partly an observability/architecture split that may be intentional during read_exec=v1/v2 transition.
- I did not report PUT/POST stale-pool retry resending request bodies (request_parts_inner retry applies to any method), because that is in the write-path reviewer's focus; it is real for multipart/conditional writes if a pooled connection resets after body delivery.
- The RDMA 5xx-without-reply uncertain behavior is explicitly locked in by tests (tests/mod.rs:3109-3124) and docs protocol.md:17 mentions 5xx after headers; I reported only the clearly contradictory pre-send connect-failure and plain-501 cases.
