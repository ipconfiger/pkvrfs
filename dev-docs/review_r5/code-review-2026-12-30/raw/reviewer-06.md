# Reviewer R06 — Common S3/auth/HTTP transport/endpoint health

**Overall:** The core SigV4 sign/verify path looks consistent for production ASCII inputs (AWS GET vector and non-ASCII/+ regression tests pass by inspection), and the HTTP/1 response parser has good fuzz-facing unit coverage. However, endpoint health is not actually functional in the production engine read path: it uses an incompatible TcpProber in a second EndpointSet, all endpoint timing arithmetic mixes three independent monotonic clocks, and the S3 recovery probe's 64-byte body cap makes the 404->PUT fallback unreachable for real S3/RustFS error bodies. Conditional PUT cleanup and AV-04 presigned delete expiry are also unimplemented despite design/handoff claims. Several retry/failover semantics diverge from DP-06 #7. No repository files were modified.

**Scope:** HEAD c207e92 (main, clean): crates/kvs3-common/src/s3/{sigv4,http1,endpoints,memory}.rs and related callers/tests (mod.rs, row_get.rs, engine read_exec/lib/get/put, kvcat main/state/features/lease, mocks3 API/RustFS rules). Focus: SigV4 parse/canonicalization, conditional PUT semantics, response parsing, connection pooling/SO_RCVLOWAT, endpoint health/ejection/recovery, retries/timeouts, RustFS compatibility, error mapping.

## Checks performed
- Read crates/kvs3-common/src/s3/sigv4.rs, sigv4_verify.rs, http1.rs, endpoints.rs, memory.rs, mod.rs, row_get.rs
- Inspected tests crates/kvs3-common/src/tests/{s3_sigv4.rs,s3_http1.rs,s3_memory.rs,dp_common.rs}, kvs3-kvcat/src/tests/lease.rs, mocks3 api.rs/rustfs_rules.rs
- Traced engine callers crates/kvs3-engine/src/{lib.rs,read_exec.rs,get.rs,put.rs} and kvcat callers crates/kvs3-kvcat/src/{main.rs,state.rs,snapshot.rs,features.rs,lease.rs}
- Traced endpoint health/prober wiring, pool-clear hooks, credential refresh paths, conditional-put fallbacks, and CallOpts.sign_window usage via grep/nl
- Compared current code against dev-docs/review_r5/design/data-plane.md (DP-06, DP-12), fleet.md (AV-02, AV-04), R5_DEV_PLAN.md, docs/handoff-r5.md, docs/config-reference.md

## Findings

### R06-F1: Recovery GET probe 64-byte body cap rejects 404 XML, making missing-probe PUT fallback unreachable

- **Severity:** high
- **Category:** endpoint-health / response-parsing / RustFS compatibility
- **Confidence:** high
- **Claim:** S3Store::probe_endpoint sends GET probes with max_body=64; read_response returns HttpError::TooLarge whenever Content-Length exceeds max_body regardless of status, and get_once converts all non-StoreError::Http errors (TooLarge/Chunked) to ProbeErr::NoReply. A 404 from RustFS or mocks3 has an XML error body larger than 64 bytes, so the `if r.status == 404` PUT-then-GET branch is never reached and a missing probe object can never be recreated on recovery.
- **Evidence:** crates/kvs3-common/src/s3/http1.rs:1770-1779 (request_parts_inner(..., false, 64) and `Err(_) => ProbeErr::NoReply`), 1780-1811 (404 PUT fallback), 1348-1352 (`if expected > max_body { return Err(HttpError::TooLarge(expected)) }`); crates/kvs3-mocks3/src/rustfs_rules.rs:50-58 (error XML >64 B); design dev-docs/review_r5/design/data-plane.md:904 requires 404 -> PUT -> GET.
- **Impact:** When the startup background probe PUT fails or the probe object is deleted, an ejected engine endpoint's signed GET recovery probe returns NoReply forever; the 404 fallback that is supposed to create the 16-byte probe object never executes. Recovery is permanently broken (violates DP-06 <=5 s recovery and DP06-E3/E11). PUT error responses >64 B are also misclassified as NoReply rather than a connect/probe refusal.
- **Recommended fix:** Pass an error-body cap such as 64 KiB (or the probe's small expected body cap only for 200 bodies) to probe_endpoint's GET/PUT requests, and map status-bearing responses rather than body-size errors. Add tests using realistic S3 404 XML.
- **Verification:** Unit test S3Store::probe_endpoint against a stub server that returns HTTP 404 with a ~150-byte `<Error><Code>NoSuchKey</Code>...</Error>` body on GET, then 200 on PUT and 200+16 bytes on GET. Current code returns Err(NoReply) and sends no PUT; after the fix it returns Ok(200).

### R06-F2: Engine v2 read path uses TcpProber GET / in a separate EndpointSet; ejected read endpoints never recover and pool ejection is not hooked

- **Severity:** high
- **Category:** endpoint-health / engine integration
- **Confidence:** high
- **Claim:** ReadExec::new builds its own EndpointSet::new(cfg.endpoints, ...) with TcpProber, and row_get leases come from this set. EndpointSet::new defaults recovery_get=true, so recovery sends TcpProber's unsigned `GET /` and accepts only HTTP 200 (recovery_code_ok). RustFS returns 403 for unauthenticated GET / and mocks3 has no `/` route (404), so any endpoint ejected by the v2 read path can never become Healthy. The ReadExec hook also ignores EpEvent::Ejected, so it never clears that endpoint's pooled HTTP connections, and the S3Store's separately installed EndpointSet/S3Prober is not shared, contrary to design line 82.
- **Evidence:** crates/kvs3-engine/src/read_exec.rs:564-580 (TcpProber, EndpointSet::new, hook ignores Ejected), 1167-1184 (row_get leases from inner.exec.endpoints); crates/kvs3-common/src/s3/endpoints.rs:201-204 (recovery_get=true), 726-733 (GET requires code==200), 788-816 (TcpProber sends `GET /` with no auth), 476-495 (recovery_loop); crates/kvs3-common/src/s3/http1.rs:1611-1623 (S3Prober) and 1739 (probe_endpoint); crates/kvs3-engine/src/lib.rs:2764-2788 installs a second set; design dev-docs/review_r5/design/data-plane.md:82,904.
- **Impact:** DP06-E3/E11 recovery within 5 s is not met for the default v2 read executor: once an endpoint is ejected by no-first-byte/500/timeout, all v2 GETs avoid it forever until restart. Two EndpointSets diverge (an endpoint ejected by writes is still selected for reads and vice versa), and read-path ejection does not clear stale pooled sockets.
- **Recommended fix:** Use one shared EndpointSet (and connection pool) for old/new paths, or give the read path a Prober that performs the signed probe-key GET/HEAD (S3Prober/probe_endpoint semantics), and attach the clear_pool hook to ejection in both paths.
- **Verification:** Integration test with two mocks3 endpoints and endpoint_health=on: eject one endpoint via stalled GET, restore it, and assert the v2 read path leases it again within 5 s. Current TcpProber receives 404 from mocks3 (and RustFS would return 403), so recovery never happens. Unit test Prober against mocks3/HEAD/GET root shows non-200.

### R06-F3: Three independent OnceLock clocks are mixed in EndpointSet timestamps, making idle-probe silence always zero

- **Severity:** high
- **Category:** concurrency/lifecycle / timing
- **Confidence:** high
- **Claim:** endpoints.rs, http1.rs and row_get.rs each define a separate private now_ms() with a separate OnceLock<Instant>. EndpointSet stores caller-supplied timestamps from these different bases (last_rx_ms, first_sent, last_probe_ms, start) while run_idle_probe computes silent() using endpoints.rs's own now_ms(). Because the endpoints.rs clock initializes later (first ejection or first idle probe), now_ms() is smaller than timestamps already stored by http1/row_get, so saturating_sub yields 0; a failed (NoReply) idle probe therefore never reaches dead_after_ms, takes the `else` branch and restores Healthy, and never emits Congested.
- **Evidence:** crates/kvs3-common/src/s3/endpoints.rs:741-747 (own now_ms), 595-598 (`now_ms().saturating_sub(last_rx.max(start))`), 601-618 (silent/congested/eject logic), 546-566 (on_idle compares caller now with last_rx/last_probe), 418-423 (eject uses endpoints clock for next_recovery_ms), 468-471; crates/kvs3-common/src/s3/http1.rs:1584-1588 and 1593/1925/2063-2065; crates/kvs3-common/src/s3/row_get.rs:809-813 and 508/530/774/802.
- **Impact:** The primary DP-06 silent-blackhole ejection path and Congested event are broken once clocks diverge: a hung established connection's NoReply probe is treated as silence 0 and the endpoint is marked Healthy again instead of ejected, violating <=0.5 s eject. If the offsets are reversed, timestamps appear future/old enough to suppress probes for long periods or allow probe storms and premature connect-failure/NoFirstByte ejections.
- **Recommended fix:** Use one shared monotonic clock function across endpoints.rs, http1.rs, row_get.rs and engine (or have EndpointSet own all timestamps and accept relative durations), and never mix timestamps captured from different OnceLock clocks.
- **Verification:** In a tokio runtime test, construct EndpointSet with a prober returning Err(NoReply), call on_idle(0, start=10_000, now=10_000, urgent=true), and wait > dead_after_ms. Current code leaves the endpoint Healthy because endpoints::now_ms() (sub-second since its first call) minus 10_000 saturates to 0; with a shared clock it ejects.

### R06-F4: Observe mode skips would_eject and Congested for silent/idle probe failures

- **Severity:** medium
- **Category:** endpoint-health / observability / test-quality
- **Confidence:** high
- **Claim:** run_idle_probe wraps its entire probe-result handling in `if self.mode == Mode::On`; in Mode::Observe it increments probe_total (on_idle:567) but never evaluates the probe result, never calls eject (so would_eject is not incremented), and never emits Congested. on_idle also only sets Suspect under Mode::On. Design DP-06 #8 requires observe mode to compute states/metrics and count every would-be ejection in would_eject.
- **Evidence:** crates/kvs3-common/src/s3/endpoints.rs:567-570 (probe_total and On-only Suspect), 599-622 (On-only match, no Observe handling), 392-403 (eject's Observe branch increments would_eject but is unreachable from run_idle_probe); design dev-docs/review_r5/design/data-plane.md:966.
- **Impact:** The observe-mode validation gate (GN-03/GN-06: would_eject only in injected scenarios) is blind to stalled-connection/silent-probe blackholes: would_eject stays 0 and Congested is not counted, giving a false-green signal before flipping endpoint_health to on in R5.1.
- **Recommended fix:** Evaluate probe outcomes in Observe mode enough to update would_eject/congested metrics and (if desired) state without ejecting or excluding endpoints, or make eject's state-independent Observe counting available to run_idle_probe; preserve On-only actual ejection.
- **Verification:** Unit test EndpointSet with Mode::Observe and a prober returning Err(NoReply): call on_idle with a real runtime/timing, let probe fail, assert would_eject==1 and Congested counted. Current code leaves both 0.

### R06-F5: on_status never resets connect_fails, so non-consecutive connect failures can eject an endpoint

- **Severity:** medium
- **Category:** endpoint-health / state-machine
- **Confidence:** high
- **Claim:** EndpointSet::on_status updates last_rx_ms and resets server_errs on non-5xx but does not reset connect_fails. S3Store::send_raw_opts records every response (including 200 for HEAD/LIST/PUT) via on_status, not on_success/on_rx, and only on_rx/on_success reset connect_fails. Thus two silent connect timeouts followed by a successful response then one more timeout reach connect_fail_limit=3 and eject, even though the connect failures were not consecutive.
- **Evidence:** crates/kvs3-common/src/s3/endpoints.rs:674-692 (on_status resets server_errs only), 535 (on_rx resets connect_fails), 702 (on_success resets counts); crates/kvs3-common/src/s3/http1.rs:1924-1925 (send_raw_opts calls on_status for any status), 2060-2066 (get_into_rdma calls on_success only for status<500), 2178-2179 (get_range_into calls on_status for success).
- **Impact:** An intermittent endpoint with failed connects interleaved with healthy HEAD/LIST/PUT responses is ejected too early, causing unnecessary read outages and AllDown events; the design defines connect_fails as consecutive connection failures.
- **Recommended fix:** Reset connect_fails on any received HTTP response in on_status (and consider routing response liveness through on_rx/on_success consistently).
- **Verification:** Unit sequence: set on_rx(0,1000); on_connect_fail(0,1500,false) twice; on_status(0,200,1600); on_connect_fail(0,2100,false) once; assert Healthy/connect_fails==1. Current code ejects because connect_fails reaches 3.

### R06-F6: put_conditional still exists with a silent default and weak fallback, contrary to AV-02

- **Severity:** medium
- **Category:** conditional-put / design gap / data-integrity
- **Confidence:** high
- **Claim:** ObjectStore::put_conditional still has a default implementation that discards if_match and performs a normal put, with stale documentation promising fallback to unconditional PUT; S3Store and MemoryStore still implement it. S3Store::put_conditional ignores if_absent (no If-None-Match) and CallOpts, and kvcat state.rs's conditional_put_epoch falls back to put_conditional on Unsupported; when the original call was put_if_absent (if_match=None), that fallback sends an unconditional PUT.
- **Evidence:** crates/kvs3-common/src/s3/mod.rs:262-269 (contradictory docs), 295-305 (default put_conditional ignoring if_match); crates/kvs3-common/src/s3/http1.rs:2592-2620 (S3Store impl); crates/kvs3-common/src/s3/memory.rs:333-353 (read then re-lock via put, non-atomic); crates/kvs3-kvcat/src/state.rs:3853-3862 (Unsupported fallback); design dev-docs/review_r5/design/fleet.md:511-560 requires deleting put_conditional and never silently degrading.
- **Impact:** On any store returning Unsupported (including RustFS 1.0.7 conditional semantics if unsupported), epoch creation can silently overwrite an existing epoch file instead of returning Unsupported/degraded. MemoryStore's put_conditional has a check/write race, and the default is a trap for future ObjectStore implementations; the remaining legacy test still exercises the weak API.
- **Recommended fix:** Delete put_conditional and its default; migrate state.rs fallback to treat Unsupported as degraded/error (no unconditional PUT); remove/replace legacy MemoryStore test and make put_if_match/put_if_absent mandatory.
- **Verification:** Use a fake ObjectStore returning StoreError::Unsupported for put_if_absent and observe state.rs fallback: current code calls put_conditional(None) which S3Store turns into an unconditional PUT; after fix state provisioning returns degraded/error and sends no PUT. Also run concurrent put_conditional test against old implementation to show multiple winners.

### R06-F7: AV-04 presigned delete expiry is unimplemented: sign_window is unused, no presign_query, delete_objects takes no CallOpts

- **Severity:** high
- **Category:** SigV4 / design gap / data-integrity
- **Confidence:** high
- **Claim:** CallOpts::sign_window exists but no production code reads it; sigv4.rs has no query-string presigner/verifier (no X-Amz-Expires/X-Amz-Signature query auth), ObjectStore::delete_objects has no CallOpts parameter, and S3Store::delete_objects always uses header-signed call_bucket_fast. Thus the AV-04 (7) 10-second expiring presigned delete window cannot be set or verified, and MemoryStore/mocks3 do not check it either.
- **Evidence:** crates/kvs3-common/src/s3/mod.rs:19-20 (field), 307-311 (delete_objects signature; grep shows sign_window only definitions/None); crates/kvs3-common/src/s3/http1.rs:2659-2693 (delete uses call_bucket_fast, header signing); crates/kvs3-common/src/s3/sigv4.rs:613+ verify_request only parses Authorization header; design dev-docs/review_r5/design/fleet.md:811,839 explicitly requires presign_query/delete_objects opts/mocks3 expiry.
- **Impact:** If the old kvcat primary pauses between lease check and delete and resumes after the 20 s takeover quarantine, its DELETE/POST has no signature expiry bound and can delete objects rewritten by the new primary, violating KPI-42/AV-04's safety model. Handoff's claim that AV-04 is implemented is not true for these required files.
- **Recommended fix:** Implement SigV4 query presigning/verification with expiry, add CallOpts to delete_objects (and LeasedStore), enforce expiry in mocks3 and MemoryStore, and pass sign_window from LeasedStore::delete_objects as designed.
- **Verification:** grep for sign_window/presign_query/X-Amz-Expires shows none used. Add unit tests signing a presigned POST ?delete with 10 s window, verifying valid request passes, expired request returns 403 and does not delete.

### R06-F8: request_parts_inner retries PUT/POST after request bytes may already have been written on a stale pooled connection

- **Severity:** medium
- **Category:** retries / protocol / conditional-write
- **Confidence:** high
- **Claim:** HttpClient::request_parts_inner retries once on a fresh connection whenever a pooled attempt returns HttpError::Io or ShortBody{got:0}. The write path writes the entire head and body before reading, and no phase is tracked, so a PUT/POST whose request bytes were already written and whose response read failed is re-sent. This contradicts DP-06 #7 ('PUT 与 POST 只在请求尚未写出时重发，其余交给调用方').
- **Evidence:** crates/kvs3-common/src/s3/http1.rs:320-351 (retry loop after write_request+read_response), 324-333 (write then read in one future), 564-566 (retryable_stale_error matches any Io), 609-618 (write_all_timeout returns Io); design dev-docs/review_r5/design/data-plane.md:964.
- **Impact:** Conditional create/increment and multipart control requests can be executed twice: a put_if_absent retry after an applied first PUT returns 412 Conflict instead of Written (or a conditional If-Match retry returns Conflict for the caller's own write); create_multipart POST can create duplicate uploads, and complete/delete POST can be duplicated. For ordinary kv/ row PUTs same bytes make retry harmless, but the generic transport rule is applied to all PUT/POST.
- **Recommended fix:** Track whether any request bytes were written; only auto-retry stale pooled connections for idempotent GET/HEAD (and before-write failures for PUT/POST), leaving post-write uncertainty to callers. Alternatively gate retry by method/phase.
- **Verification:** Stub server on first pooled connection reads the full PUT request then closes without a response; second connection counts requests. Current client re-sends (2 requests); per design it should surface the uncertainty after 1 request.

### R06-F9: Multi-endpoint failover skips HTTP error statuses for HEAD/LIST/PUT and legacy get_into

- **Severity:** medium
- **Category:** retries / error-mapping / design gap
- **Confidence:** high
- **Claim:** send_raw_opts returns Ok(resp) immediately for any HTTP status, so its loop only fails over on transport errors; get_into_rdma likewise returns when outcome.result.is_ok(), which is true for perform_into's non-200 IntoResponse statuses (404/500 etc.) when RDMA is not uncertain. Design DP-06 #7 says GET, HEAD and LIST may switch endpoints after any failure; only ranged GET (perform_range returns HttpStatus error) currently does.
- **Evidence:** crates/kvs3-common/src/s3/http1.rs:1904-1938 (loop, Ok(resp) return at 1932), 2072-2083 (get_into_rdma returns on result.is_ok at 2078), 1487-1516 (classify_rdma_outcome), 1228-1240 (perform_range returns HttpError::HttpStatus for non-200/206); design dev-docs/review_r5/design/data-plane.md:964.
- **Impact:** With two configured endpoints where one returns 500/404/403 and is not yet ejected, HEAD/LIST/PUT and legacy get_into requests to that endpoint return the error response without ever trying the healthy endpoint; behavior is inconsistent with ranged GET and with the stated failover contract. This also increases time-to-error and can surface avoidable 404/5xx to kvcat/legacy readers.
- **Recommended fix:** Fail over on retryable HTTP statuses for GET/HEAD/LIST (and legacy get_into non-200 when not RDMA-uncertain), with per-call status rules; avoid changing conditional PUT/delete semantics silently.
- **Verification:** Run send_raw_opts/HEAD and get_into with two local stub endpoints: first returns 500 or 404, second returns 200. Current code sends only to the first endpoint; after fix the second endpoint is used.

### R06-F10: probe_endpoint accepts a 200 response with a non-16-byte body as successful recovery

- **Severity:** medium
- **Category:** endpoint-health / protocol verification
- **Confidence:** high
- **Claim:** probe_endpoint's final check returns Ok(r.status) even when r.status==200 and r.body.len()!=16; after the PUT-then-GET path it also returns Ok(r2.status) when r2.status==200 but the body length is wrong. recovery_code_ok(get=true, code) accepts any 200, so recovery succeeds despite failing the documented 16-byte probe-body requirement.
- **Evidence:** crates/kvs3-common/src/s3/http1.rs:1737-1738 (doc: 200 with 16-byte body), 1803-1806, 1813-1816; crates/kvs3-common/src/s3/endpoints.rs:726-733 (GET only checks code==200); design dev-docs/review_r5/design/data-plane.md:904 (GET must be 200 with 16-byte body).
- **Impact:** If the probe object exists with stale/empty/wrong length content (e.g. an interrupted PUT), an endpoint whose data path is not actually validated can be marked Healthy and returned to service; the 16-byte check is currently ineffective for recovery decisions.
- **Recommended fix:** Return Err(ProbeErr::NoReply) or a non-200 probe result when status==200 and body.len()!=16; apply the same length check after the PUT-then-GET path.
- **Verification:** Stub server returns HTTP 200 with Content-Length 0 or 5 for probe GET; current probe_endpoint returns Ok(200) and recovery_loop recovers; after fix it returns an error/non-recovery status and backs off.

### R06-F11: Credential refresh rebuilds S3Store, dropping EndpointSet and connection pool; no single-flight/cooldown

- **Severity:** medium
- **Category:** lifecycle / credentials / endpoint-health
- **Confidence:** high
- **Claim:** S3Store stores Credentials directly with no set_credentials/CredState and its comment says credential reload builds a new store; engine refresh_s3_credentials always calls build_s3, creating a new S3Store with a fresh HttpClient pool, fresh EndpointSet/probe target (all endpoints Healthy), and no single-flight or >=5 s cooldown. Every 401/403 call site invokes refresh_s3_credentials directly.
- **Evidence:** crates/kvs3-common/src/s3/http1.rs:1626-1638 (immutable creds/comment), 1633-1635; crates/kvs3-engine/src/lib.rs:2764-2788 (build_s3 installs fresh probes/set), 2795-2805 (refresh creates fresh store unconditionally); crates/kvs3-engine/src/get.rs:623,675; crates/kvs3-engine/src/put.rs:465,1007; crates/kvs3-engine/src/read_exec.rs:1265; design dev-docs/review_r5/design/data-plane.md:963,1009-1010.
- **Impact:** A burst of 403s (e.g. 100 concurrent requests) triggers many independent credential file reads and S3Store rebuilds, each resetting endpoint ejection state and discarding all pooled connections; this violates DP06-E7 (one reread, pool preserved) and the long-lived S3Store/#7 design, and can amplify an auth/signature incident into connection churn and failed healthy-endpoint state.
- **Recommended fix:** Implement long-lived S3Store with Arc<CredState>/set_credentials and generation, rotate sign_key with credentials, and make engine refresh single-flight with >=5 s cooldown; preserve EndpointSet and pool across credential changes.
- **Verification:** Engine test simulating 100 concurrent 403 responses (stub S3 returning 403 once) should observe one credential reload/store rebuild and endpoint/pool state preserved; current code builds a fresh S3Store per caller (no gate).

### R06-F12: kvcat never installs DP-06 endpoint health and its feature registry lacks endpoint_health

- **Severity:** medium
- **Category:** endpoint-health / design gap / kvcat
- **Confidence:** high
- **Claim:** kvcat constructs S3Store in main.rs but never calls install_endpoint_health or set_probe_target, and crates/kvs3-kvcat/src/features.rs has no endpoint_health feature entry. Therefore the S3Store used by kvcat (snapshots, WAL, GC, API) runs with endpoint_set=None, selects endpoints only by round-robin and has no ejection/recovery despite design DP-06 #9 and R5_DEV_PLAN listing endpoint_health for kvcat.
- **Evidence:** crates/kvs3-kvcat/src/main.rs:199-207 (S3Store::with_http_config only), grep shows no install_endpoint_health/EndpointSet in kvcat; crates/kvs3-kvcat/src/features.rs:48-260 (SPECS without endpoint_health); crates/kvs3-common/src/s3/http1.rs:1675-1699 (install API); design dev-docs/review_r5/design/data-plane.md:968, R5_DEV_PLAN.md:504; DP06-C1 in design requires blackholed kvcat endpoint requests return within ~1 ms.
- **Impact:** DP06-C1 is not implemented: when a kvcat S3 endpoint is blackholed, each request still waits the full s3_timeout (default multi-second) instead of failing immediately after ejection; kvcat also cannot react to endpoint failure with the shared health mechanism.
- **Recommended fix:** Add endpoint_health to kvcat feature specs/config, call set_probe_target (kv/_kvs3_probe/inst16) and install_endpoint_health with recovery_get=false (HEAD-only), and add DP06-C1 test.
- **Verification:** Start kvcat with a blackhole S3 endpoint; current request latency stays at s3_timeout; after installing EndpointSet it should eject and fail fast. Grep main.rs/features.rs confirms the missing wiring.

### R06-F13: classify_rdma_outcome marks pre-send connect failures as uncertain

- **Severity:** medium
- **Category:** error-mapping / RDMA / retries
- **Confidence:** high
- **Claim:** classify_rdma_outcome sets uncertain=true for any RDMA-attempted error except VerifyHeader/LengthMismatch. A TCP connect failure/timeout from HttpClient::acquire maps to StoreError::Http('connect failed: ...') and is therefore reported as uncertain (RDMA headers 'were sent and server/NIC may still write into dst'), even though no request bytes were sent. This also blocks multi-endpoint failover in get_into_rdma for connect failures when rdma is Some.
- **Evidence:** crates/kvs3-common/src/s3/http1.rs:1487-1516 (classify_rdma_outcome), 2057-2077 (get_into_rdma returns uncertain immediately), 270-? acquire/connect mapping; crates/kvs3-common/src/s3/mod.rs:144-158 (GetIntoOutcome uncertain doc: headers sent/server may still write); crates/kvs3-common/src/s3/http1.rs:556? http_err_to_store maps HttpError::Connect to StoreError::Http; design DP-20 Settle::NotSent => Done (dev-docs/review_r5/design/data-plane.md:2145+).
- **Impact:** When RDMA is enabled and the chosen endpoint refuses TCP or connect times out, engine fetch_one treats the slot as uncertain and applies deferred slot isolation/uncertain metrics instead of immediately failing over to another endpoint; slots are withheld longer and an available healthy endpoint is not tried until the next retry.
- **Recommended fix:** Distinguish pre-send connection errors (Connect) from post-send errors in StoreError/classification and return uncertain=false (or NotSent/Done) for connect failures; allow failover for NotSent.
- **Verification:** Start get_into_rdma with rdma=Some and a refused port; current GetIntoOutcome.uncertain==true and no second endpoint attempt. After fix uncertain==false and failover/isolation behavior matches design.

### R06-F14: SO_RCVLOWAT reset result and lowat state are untracked; pool guard is passed a literal 1

- **Severity:** low
- **Category:** connection-pooling / SO_RCVLOWAT
- **Confidence:** medium
- **Claim:** SocketHint for TcpStream ignores setsockopt(SO_RCVLOWAT) return values, and callers always invoke return_pooled_lowat(authority, stream, 1) with a literal 1 rather than tracking the connection's actual lowat. DP-12 requires lowat state in Conn, closing connections whose lowat was not reset, plus lowat_leak/rx_wakeups metrics; none of that state/metric is present, so a failed reset still pools the socket.
- **Evidence:** crates/kvs3-common/src/s3/row_get.rs:217-238 (setsockopt errors ignored), 391-393 (reset call), 675,798 (return_pooled_lowat(...,1)); crates/kvs3-common/src/s3/http1.rs:190-216 (return_pooled_lowat checks only passed argument); grep shows no lowat_leak/rx_wakeups metrics; design dev-docs/review_r5/design/data-plane.md:1134-1260 (DP-12).
- **Impact:** If resetting SO_RCVLOWAT to 1 fails (or a future caller forgets to reset), a connection with 512 KiB read low-water mark is returned to the pool; the next small response on that reused socket may not become readable until timeout, and the configured lowat_leak metric cannot detect it. Current Linux setsockopt normally succeeds, so trigger probability is low.
- **Recommended fix:** Make set_rcv_lowat return Result, track actual lowat per connection, refuse to pool on reset failure, and expose lowat_leak/rx_wakeups metrics as designed.
- **Verification:** Mock SocketHint failing the reset-to-1 call or inspect pool after recv_body error/cancellation; current return_pooled_lowat receives hardcoded 1 and pools anyway. Test setsockopt failure path with an invalid fd/path and assert no pooling/metric increment.

### R06-F15: Memory conditional-write concurrency test is false-green

- **Severity:** low
- **Category:** test-quality / conditional-put
- **Confidence:** high
- **Claim:** The test named memory_conditional_writes_are_atomic is a single join_all polled on one task for one round, not 64 concurrent tasks x 1000 rounds; put_if_match executes synchronously with no yield, so even a non-atomic check-then-write implementation would pass. Design AV02-U1 explicitly requires 64 tasks x 1000 rounds and that the old HEAD put_conditional produce multiple winners.
- **Evidence:** crates/kvs3-kvcat/src/tests/lease.rs:5-48 (64 futures in one join_all, one round), crates/kvs3-common/src/tests/s3_memory.rs:97-115 (still tests legacy put_conditional); design dev-docs/review_r5/design/fleet.md:572 (AV02-U1).
- **Impact:** The test gives false confidence in conditional-put atomicity and does not exercise the race it claims to protect against; regressions in MemoryStore::put_sync_if locking or a future move to async check/write would not be caught.
- **Recommended fix:** Spawn real concurrent tasks on a multi-thread tokio runtime for many rounds, assert exactly one Written per round for both put_if_match and put_if_absent, and add the negative control proving old put_conditional has multiple winners.
- **Verification:** Temporarily replace put_sync_if with a yield/check-then-write implementation and run the current test (should pass falsely); new test should fail it.

## Rejected / uncertain
- SigV4 core sign/verify parsing/canonicalization: inspected parse_amz_date/percent_decode byte-safe fixes and canonical_uri/query behavior; AWS GET vector and non-ASCII/plus tests are consistent. verify_request does not require host or x-amz-content-sha256 to be listed in SignedHeaders and does not validate session_token, but verify_request is only reachable from mocks3, so there is no confirmed production impact; not reported as a production defect.
- EndpointSet recovery/recovering micro-race: recover() sets state Healthy before clearing recovering/emitting events; a concurrent new ejection in that tiny window could skip ensure_recovery_task and remain Ejected. Real but very narrow; not elevated to a finding.
- EndpointLease::lease increments inflight before reading eject_gen, so an ejection racing between pick() state check and lease creation can produce a lease whose gone() is false. Low-probability race; not elevated.
- read_response pools a connection even when the first read buffer contains bytes beyond Content-Length (it slices expected bytes and discards the rest), unlike perform_into/perform_range which mark extra bytes non-poolable. Only matters for a protocol-violating/pipelining server; not observed with RustFS/mocks3.
- on_idle without a tokio runtime sets endpoint state Suspect at line 569 before Handle::try_current fails, contradicting its comment at lines 579-581; test-only/no-runtime path, not production.
- normalize_authority only strips http:// and trailing slashes and mishandles https:// or pathological 'http://'; config validation rejects https and deploy uses http endpoints, so no current deployment impact.
- MemoryStore::headers_from_obj prefixes x-amz-meta- unconditionally whereas S3Store tolerates already-prefixed meta keys; internal callers use unprefixed keys, so no current mismatch observed.
- TcpProber maps all non-refused connect errors to Refused (including DNS/other), which may trigger immediate ejection on transient resolver errors; design allows network-unreachable as Refused, so left uncertain rather than reported.
- parse_amz_date accepts impossible calendar dates (e.g. Feb 31) and normalizes them via days_from_civil; signatures still fail for attackers without the secret and skew is checked on normalized time; low impact.
- S3Store::cached_sign_key uses lock().unwrap() instead of poison-safe handling used by other locks; no panic path found inside the critical section, so low priority.
- External evidence gaps from handoff (real RustFS 1.1.0/1.0.7 fixtures, nightly fuzz/sanitizers, GPU/RoCE measurements) were treated as stated evidence gaps rather than code defects.
