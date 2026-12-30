# Reviewer R01 — Engine read executor v2 (DP-03/04/05)

**Overall:** The executor skeleton (job state, lanes, ticker, slot guard, completion publication) is present, but several DP-04/05/06/07/08 integration paths are incorrect or unimplemented in ways that defeat the stated R5 P1 acceptance criteria (notably 503 retry under default endpoint_health, endpoint ejection/recovery from the v2 data path, rate metering from row completions, and retry-budget accounting). Tests are much thinner than the design matrix and at least one "resume" test is false-green. Recommend treating the high findings as blockers for flipping read_exec/read_stop/get_retries/admission_bw defaults.

**Scope:** Engine read executor v2 (DP-03/04/05 focus): crates/kvs3-engine/src/read_exec.rs, tests/read_exec.rs, and interactions with crates/kvs3-engine/src/lib.rs (submit/heartbeat/drain/close/probes), crates/kvs3-common/src/s3/http1.rs and row_get.rs/endpoints.rs, plus DP-03/04/05/06/07/08 design sections at HEAD c207e92.

## Checks performed
- git log --oneline -15 / git show --stat on recent engine commits
- Read full crates/kvs3-engine/src/read_exec.rs and crates/kvs3-engine/src/tests/read_exec.rs
- Inspected lib.rs: complete/classify/Outcome, enqueue_get, drain/close, heartbeat_loop, admission_probe/tentative_probe, queue_access_raw, refresh_hot
- Inspected kvs3-common row_get.rs, endpoints.rs, http1.rs get_row/pool/probe/validate_kv_headers
- Inspected kvs3-sync job_state.rs/gate.rs, engine slots.rs/budget.rs/config.rs/tests/mod.rs
- Compared implementation against dev-docs/review_r5/design/data-plane.md DP-03/04/05/06/08, fleet.md DP-07, and docs/handoff-r5.md
- Static trace of code paths; did not run cargo tests or modify repository files

## Findings

### R01-F1: A single 503 (default endpoint_health=observe) sets the 1 s congestion flag and makes may_retry deny the retry of that same 503

- **Severity:** high
- **Category:** protocol/retry correctness (DP-05/DP-06)
- **Confidence:** high
- **Claim:** Any 503/429 response emits EpEvent::Congested in endpoints.rs; the ReadExec hook records congested_ms; overloaded(now) returns true for the next 1000 ms; get_object then calls may_retry, which returns false on overloaded(now), so the 503 row is never retried even when get_retries>0.
- **Evidence:** crates/kvs3-common/src/s3/endpoints.rs:675-691 (on_status on 503/429 calls emit(EpEvent::Congested)); crates/kvs3-engine/src/read_exec.rs:571-577 (hook stores congested_ms); read_exec.rs:921-925 (overloaded returns true if now-congested_ms<=1000); read_exec.rs:961-965 (may_retry denies with retry_denied); crates/kvs3-common/src/s3/row_get.rs:671 (get_row calls on_status before returning Status error); read_exec.rs:1295-1301. Config default endpoint_health is observe (crates/kvs3-engine/src/config.rs:408-414).
- **Impact:** With default endpoint_health=observe/on, one injected 503 causes FAIL_TRANSIENT on that row and halts the whole job (RowLease sets End::RowFailed). DP-05's 0.1% 503 injection target and DP05-E1/E3 (retry before overload gate) cannot pass; truncation probability returns near the pre-DP-05 level. The test dp05_resume_after_reset uses endpoint_health=off, hiding this path.
- **Recommended fix:** Do not feed the per-response 503/429 Congested hook directly into the overload gate, or make the gate require the documented burst/ratio (>=4 503s and >5% in 1 s) without counting the single initiating 503. Alternatively separate window-congestion signals from overload-gate signals and add a test with endpoint_health=observe, one 503 then 200, get_retries=1.
- **Verification:** Run an engine test with endpoint_health=observe, get_retries=1, server returns 503 once then 200: current code yields FAIL_TRANSIENT (retry_denied increments); expected one retry and FAIL_OK.

### R01-F2: One congestion event shrinks ReadWindow up to 5 times because tick_window passes overloaded(now) for 1 s

- **Severity:** medium
- **Category:** congestion window (DP-06)
- **Confidence:** high
- **Claim:** ticker calls tick_window(..., congested) where tick_window invokes w.congested(now) whenever `congested || overloaded(now)`; overloaded(now) stays true for 1000 ms after a single Congested event, and ReadWindow::congested debounces only 200 ms, so w is multiplied by 0.7 up to five times for one event.
- **Evidence:** crates/kvs3-engine/src/read_exec.rs:972-985 (tick_window), 920-925 (overloaded 1 s window), 539-544 (200 ms debounce), 1520-1527 (ticker passes congested/new-event and overloaded implicitly); endpoints.rs:688-691 emits Congested on one 503.
- **Impact:** A single 503 can collapse the effective GET permit limit from e.g. 32 to ~5 over 1 s (0.7^5), throttling throughput and returning permits to the fleet unnecessarily; recovery then takes +1 per 200 ms. This overreacts relative to one congestion signal and breaks DP-06/KPI-44 throughput expectations.
- **Recommended fix:** Pass only a fresh per-tick congestion event (e.g., compare congested_count/timestamp delta once) into tick_window, and do not reuse the 1 s overload gate window to repeatedly shrink; or track a cut-per-event flag so each event causes at most one cut.
- **Verification:** Unit test ReadWindow/ticker with one Congested event and 1 s of ticks: current w shrinks ~5 times; expected one 0.7 cut.

### R01-F3: v2 ReadExec endpoint set uses TcpProber and is disconnected from S3Store probe target/pool clearing; ejected endpoints cannot pass authenticated recovery

- **Severity:** high
- **Category:** endpoint health/lifecycle (DP-06)
- **Confidence:** high
- **Claim:** ReadExec::new builds its own EndpointSet with TcpProber and a hook that only updates ep_down/congested. EndpointSet::new sets recovery_get=true, TcpProber sends an unauthenticated `GET /` and recovery requires HTTP 200, while the signed S3Prober/probe_target installed on S3Store (lib build_s3) is never used by get_row. The read-exec hook also never calls HttpClient::clear_pool on Ejected.
- **Evidence:** crates/kvs3-engine/src/read_exec.rs:564-580 (TcpProber + independent hook, no pool clear); crates/kvs3-common/src/s3/endpoints.rs:201-204 (EndpointSet::new delegates with recovery_get=true), 726-730 (recovery_code_ok GET requires 200), 783-819 (TcpProber unsigned `GET /`, parses any HTTP code); crates/kvs3-common/src/s3/http1.rs:1675-1699 (S3Store installs separate EndpointSet/hook clearing pool), 1737-1818 (signed S3 probe object); crates/kvs3-engine/src/lib.rs:2780-2788 (installs health on S3Store). No caller uses S3Store::endpoint_set() (grep found none).
- **Impact:** In v2, an ejected endpoint's recovery probes are unauthenticated GET / and require 200; against an authenticated RustFS/S3 endpoint (403/404) recovery never succeeds, violating DP-06 <=5 s recovery. Also stale idle connections to an ejected endpoint are not cleared from the shared HttpClient pool (they remain up to max_conn_age ~55 s), increasing stale-pool failures on reuse.
- **Recommended fix:** Have ReadExec use the same EndpointSet/S3Prober installed on the S3Store (pass the Arc into ReadExec or install health after S3 creation and share it), and clear the HttpClient pool for an endpoint when the set used by the data path ejects it. Add a test where recovery requires SigV4 or a 200 probe object.
- **Verification:** Unit/integration: mock server returns 403 to unsigned GET / but 200 to signed probe key; eject then wait; current code never recovers. Also assert pool removal on Ejected for ReadExec set.

### R01-F4: Ticker never calls on_no_first_byte for jobs ended by no_first_byte/stopped/deadline; header wait has no idle watchdog, so blackhole GETs produce no endpoint-health signal

- **Severity:** high
- **Category:** endpoint ejection/cancellation interaction (DP-04/DP-06)
- **Confidence:** high
- **Claim:** DP-04 §5 requires the ticker to call endpoints.on_no_first_byte once per endpoint used when a job ends by no_first_byte/stopped/deadline. ReadJob has no per-job endpoint-used tracking and ticker end paths call only end_job. In get_row the header wait is a single timeout(first_byte_cap=io.get_timeout_ms, read_head) with no Watch::on_tick calls; Watch's Phase::Header branch is unreachable because Watch is created only after headers and immediately set to Phase::Body.
- **Evidence:** crates/kvs3-engine/src/read_exec.rs:317-338 (ReadJob has no ep_first/per-endpoint first-send field), 1584-1592 / 1545-1637 (end_job without on_no_first_byte); crates/kvs3-common/src/s3/endpoints.rs:644-647 (doc says ticker must call on_no_first_byte), 647-669 (nofb_limit/dead_after_ms ejection logic); crates/kvs3-common/src/s3/row_get.rs:518-532 (outer header timeout only), 761-770 (Watch starts at Body; on_tick header branch at rows 313-316 never used by get_row).
- **Impact:** With default get_timeout_ms=5000 and ticker first-byte budget 100-500 ms, the job is aborted and the get_row future dropped long before line 530's on_no_first_byte; no on_idle probe runs during header wait. A blackholed data path therefore never increments the no-first-byte counters or ejects the endpoint from v2 GETs (DP-06 KPI-43 fails; subsequent loads keep hitting the blackhole), and partial stalls cannot be attributed per endpoint. dp04_e2 uses endpoint_health=off so it does not catch this.
- **Recommended fix:** Add a header-phase watchdog (Watch ticks in Header/Connect phases) and track each row's endpoint + first-send timestamp in ReadJob (ep_first per design DP-06 change list); on NoFirstByte/Stopped(hard)/Deadline end paths, call on_no_first_byte once per endpoint with the first send time.
- **Verification:** Engine test with a listener that accepts and sleeps, endpoint_health=on/observe, get_timeout_ms=5000: after the job ends NoFirstByte, assert endpoint nofb counters/ejection; current code leaves endpoint Healthy and nofb=0.

### R01-F5: Engine rate meter is fed row-completion bytes rather than received bytes, distorting B and gap for large rows/slow links

- **Severity:** high
- **Category:** rate meter/stop rule (DP-04)
- **Confidence:** high
- **Claim:** RateMeter is fed delta of ReadExec.rx_total, but rx_total is incremented only when an entire row succeeds, adding full row_bytes. Actual per-chunk received bytes only increment per-job rx in the RowSink on_bytes callback. Thus a 20 MiB row at 0.3 GB/s produces one 20 MiB delta every ~66 ms; because rate() divides by count(non-empty cells)*20 ms, B is overestimated (~3x here) and gap reflects row-completion ticks, not byte arrivals.
- **Evidence:** crates/kvs3-engine/src/read_exec.rs:1140-1152 (on_bytes increments j.rx), 1207-1219 (rx_total.fetch_add(row_bytes) only on success), 1455-1460 (ticker delta from rx_total into RateMeter), 206-231 (rate/gap formula). Design DP-04 §2 (dev-docs/review_r5/design/data-plane.md:570) requires cells to record bytes received in that 20 ms cell.
- **Impact:** On slow links/large rows, B and gap used by decide(), feasibility rows_fit and Abort/Halt are wrong (B too high, gap spurious), so the DP-04 model's stop point and KPI-08 truncation rate are not achieved; feasibility can admit rows that cannot fit. The unit test dp04_u3 only tests RateMeter::push in isolation, so this integration bug is invisible.
- **Recommended fix:** Feed the engine meter from an atomic incremented by the per-chunk on_bytes callback (e.g., exec.rx_received_total or sum of job rx deltas), not from row-completion accounting; keep row_bytes completion counters for throughput metrics separately. Update gap from the last actual byte receipt.
- **Verification:** Integration test with throttled server (e.g., RowGetOpts/peer 0.3 GB/s) and 20 MiB rows: compare ticker rate_b with actual bytes/sec; current B is ~3x. Also assert dp04_e3-style slow-link job ends stopped within expected time.

### R01-F6: Retry budget charges resumed bytes as duplicate bytes and omits the row<bad and remaining-time>=bytes/B conditions

- **Severity:** medium
- **Category:** retry/resume semantics (DP-05)
- **Confidence:** high
- **Claim:** get_object sets dup = sink.filled() for Reset/Stalled retries and adds it to retry_bytes, although the next request is a Range resume (duplicate bytes should be 0 per design). may_retry also only checks end()/abort and overload/budget, without the row index < bad check or remaining deadline-time >= bytes/B check from DP-05 §5.
- **Evidence:** crates/kvs3-engine/src/read_exec.rs:1295-1306 (dup=filled for Reset/Stalled; added to retry_bytes); 944-970 (may_retry has no row parameter and no time check); design DP-05 §5 dev-docs/review_r5/design/data-plane.md:754-756 (resume counts 0 duplicates; row < bad and remaining time >= bytes/B).
- **Impact:** Jobs whose rows resume after a reset/stall with large filled prefixes exhaust the 2% job-byte budget and get retry_denied even though no bytes were duplicated; rows after the first failed row (bad) or with insufficient remaining time still retry, wasting link capacity and delaying completion. This contradicts DP-05's budget definition and acceptance.
- **Recommended fix:** Charge duplicate bytes only when a retry actually re-downloads already-filled bytes (e.g., 200-ignore-Range reset) or pass a 'will_resume= sink.filled>0 && ident present' flag and charge 0 for 206 resumes; pass row index and remaining deadline / B into may_retry and enforce row<bad and time budget. Consider exposing separate retry_denied reasons as designed.
- **Verification:** Unit/integration: first attempt receives 19 MiB then reset, next returns 206; assert retry_bytes==0 (currently 19 MiB). Also row after bad and near-deadline must be denied.

### R01-F7: submit accepts new read jobs while EXEC_BREAKER/EXEC_EP_DOWN are set; AllDown signal is not set under the core lock

- **Severity:** high
- **Category:** lifecycle/concurrency (DP-03/DP-06)
- **Confidence:** high
- **Claim:** submit refuses only when bits & (EXEC_CLOSED|EXEC_DRAIN|EXEC_FAILED) != 0, omitting EXEC_BREAKER and EXEC_EP_DOWN. Ticker ends jobs only when the bit transitions from 0 to 1, using a live snapshot; the AllDown hook only stores an atomic ep_down flag, not the exec bit under the core lock. Therefore jobs submitted while breaker open or endpoints all down are accepted, never dispatched (NO_ISSUE), and never ended by the transition handler.
- **Evidence:** crates/kvs3-engine/src/read_exec.rs:687-707 (bit check only three bits), 1479-1497 (transition-only end_job loop over prior live snapshot), 571-573 (AllDown sets hook atomic only); 736 (next_row blocks on NO_ISSUE). Design DP-03 §2 pseudocode requires any bits !=0 to refuse (dev-docs/review_r5/design/data-plane.md:363) and DP-06 §3 requires AllDown to set EP_DOWN under core lock then end live snapshot (data-plane.md:917).
- **Impact:** A load submitted during breaker-open or all-endpoints-down is accepted, holds SlotGuard bits and active count, receives no GET, and ends by Infeasible or hard Deadline (up to 50 s cap) with queue_expired/transfer_timeout/stopped rather than immediate FAIL_CANCELLED/Unhealthy; vLLM blocks on those slots and the DP-03 atomicity invariant is broken.
- **Recommended fix:** Refuse submits when any exec bit (including BREAKER/EP_DOWN) is set under the core lock, and have the AllDown/Usable events set/clear EXEC_EP_DOWN through a ReadExec method that holds the core lock and snapshots/ends live jobs atomically (matching the design).
- **Verification:** Engine test: simulate breaker open or AllDown event, then submit a job; current code accepts and holds slots until deadline; expected immediate completion with FAIL_CANCELLED and no slot held.

### R01-F8: Feasibility/stop-rule uses first_get_ms as 'no GET sent' proxy; Abort before first GET is classified Stopped and no submit-time check exists

- **Severity:** medium
- **Category:** stop rule/feasibility (DP-04)
- **Confidence:** medium
- **Claim:** Ticker's feasibility branch and stop rule treat first_get_ms==0 as 'no GET issued' and first_get!=0 as 'GET sent'. first_get_ms is set in get_object before eps.pick/get_row (so can be set with no request sent) and after key/presence/lock prep (so a row already issued can still have first_get==0). An undispatched job that decide() Aborts ends via end_job(End::Stopped), and feasibility is only evaluated in ticker, not at submission as DP-04 §4 requires.
- **Evidence:** crates/kvs3-engine/src/read_exec.rs:1134-1137 (first_get recorded before qloop/eps.pick), 1171-1184 (pick/get_row after first_get), 1583-1608 (ticker feasibility on first_get==0; stop rule runs after), 1610-1634 (Act::Abort always end_job(End::Stopped, true)); design DP-04 §4 data-plane.md:623 (decide Abort before GET => infeasible; check once at submit) and §5 data-plane.md:625 (first_get when GET written to socket).
- **Impact:** Undispatched queued jobs can be reported outcome=stopped instead of infeasible, and no submission-time trim occurs. A job whose row was just issued but before first_get is set can be ended Infeasible and halted after row 1, truncating below min_rows even though it was already transmitting; conversely a job with no endpoint lease still records first_get and maps Deadline to transfer_timeout instead of queue_expired.
- **Recommended fix:** Record first_get at the actual socket write (inside/after get_row starts sending, or from a hook) and use JobState next/inflight to decide 'no GET issued'; classify pre-first-GET Abort as End::Infeasible; run the feasibility check at submit and in ticker.
- **Verification:** Unit/engine test: submit an infeasible job while all lanes busy/no permit and assert End=Infeasible (not Stopped) and no GET; add a race test with a slow prepare holding first_get==0 after issue and assert no Infeasible halt below min_rows.

### R01-F9: Remaining-bytes calculations count cancelled unissued rows of halted/aborted jobs, inflating ahead, bytes_ahead and heartbeat demand

- **Severity:** medium
- **Category:** scheduling/admission accounting (DP-04/DP-08)
- **Confidence:** high
- **Claim:** ReadJob remaining bytes are computed as len - done in prio, ticker ahead, bytes_ahead and demand. Rows that will never be issued after halt() keep codes FAIL_CANCELLED and never call settle(), so done never counts them; a 2048-row job halted after one failure keeps reporting ~2048 rows of remaining bytes while in-flight rows drain. Design DP-04 says ahead counts only in-flight bytes for stopped jobs.
- **Evidence:** crates/kvs3-engine/src/read_exec.rs:882-883 (bytes_ahead rem=len-done), 897-898 (demand rem=len-done), 1579/1591/1606/1632/1637 (ticker ahead adds len-done for jobs just ended or halted; normal loop end adds len-done), 1038-1041 (RowLease failure calls halt so stop=next but unissued rows never settle), job_state.rs:61-74 (settle increments done only for in-flight rows); design DP-04 §3 data-plane.md:595 ('ahead 对已停发的作业只计在途部分').
- **Impact:** While a failed/stopped job drains, heartbeat demand and admission_probe bytes_ahead report megabytes of work that will never be fetched, causing kvcat permit/backlog misallocation and lower admission for new loads; ticker ahead for lower-priority jobs ordered after the halted job is inflated, potentially causing spurious Halt/Abort (stopped outcomes) in the same or subsequent ticks.
- **Recommended fix:** Compute remaining as (w.stop - w.done)*row (or inflight bytes) for scheduling/ahead/demand; for an ended/hard-aborted job contribute 0; exclude or use only in-flight bytes for halted jobs.
- **Verification:** Engine/integration test: fail row 0 of a 2048-row job with one row in flight; assert exec.demand()/bytes_ahead do not include rows after stop and that another job's decide/ahead is not inflated.

### R01-F10: DP-07 50 ms fallback permanently pins fleet_limit to 2 during catalog outage, overriding the 5 s degraded clamp

- **Severity:** medium
- **Category:** permit/heartbeat interaction (DP-07)
- **Confidence:** high
- **Claim:** read_pending_since_ms is cleared only in the heartbeat Ok branch; the Err branch does not update last_permit_ms or clear pending. Ticker's 50 ms fallback condition (pending!=0 && now-pending>=50 && last_permit_ms<pending) therefore stays true forever after a heartbeat failure, and with readers<=28 sets fleet_limit=min(2,lanes).max(1) every 20 ms, immediately overwriting the Err branch's degraded clamp clamp(56/readers,2,max_inflight_reads).
- **Evidence:** crates/kvs3-engine/src/lib.rs:4336-4337 (clear pending/set last_permit on Ok only), 4484-4511 (Err branch sets degraded clamp, no permit timestamp/pending update), 5473-5478 (enqueue_get sets pending); crates/kvs3-engine/src/read_exec.rs:1503-1519 (ticker 50 ms fallback sets fleet_limit 2 whenever readers<=28).
- **Impact:** When kvcat is unreachable for >5 s on a single/8-instance fleet (last readers<=28), the intended degraded limit clamp(56/readers,2,max_inflight_reads) (e.g., 7 for 8 readers or 32 for 1 reader) is replaced by 2 permits every ticker tick, throttling reads for the entire outage.
- **Recommended fix:** On heartbeat Err clear/advance read_pending_since_ms and last_permit_ms (or gate the 50 ms fallback on 'no heartbeat reply yet' / not unreachable), so the 5 s degraded clamp is not overwritten; add an Err-path test.
- **Verification:** Simulate kvcat Err with readers=1 and max_inflight_reads=32; after 5 s assert gate/fleet limit follows clamp (32), current code is 2.

### R01-F11: DP-08 BwEstimator samples are always rejected on HEAD kvcat because offer=None never falls back to grant

- **Severity:** medium
- **Category:** bandwidth estimator/admission (DP-08)
- **Confidence:** high
- **Claim:** finish passes offer = b.offer to Sample; on HEAD kvcat reply.read_offer_bytes_per_s is None so Budget.offer/offer_at_ms remain 0; BwEstimator::observe rejects any sample with offer < 0.9*link. The design requires HEAD kvcat (no offer) to use grant >= 0.9*link for sample validity instead.
- **Evidence:** crates/kvs3-engine/src/read_exec.rs:794-817 (offer: b.offer passed unconditionally; blocked hardcoded 0.0); crates/kvs3-engine/src/budget.rs:285-298 (offer updated only from Some), 42-50 (observe rejects offer < 0.9*link); crates/kvs3-engine/src/kvcat_client.rs:107-110 (offer is Option); crates/kvs3-engine/src/tests/read_exec.rs:1003-1036 shows old/new wire field optional; design DP-08 data-plane.md:1059-1070 (HEAD kvcat uses grant >=0.9*link).
- **Impact:** With admission_bw=v2 and a HEAD/legacy kvcat, no job completion sample is ever valid, so BwEstimator.cap remains at link and cannot adapt after a slow link/sample; admission overestimates bandwidth and DP-08 KPI-07/90 s recovery is not achieved. Also offer staleness is not checked in Sample validity.
- **Recommended fix:** In finish, compute sample offer from fresh b.offer if offer_at_ms fresh, else from b.grant (or pass both grant/offer to observe and evaluate the documented fallback); reject stale offer; add a test for HEAD kvcat with grant>=0.9*link.
- **Verification:** Unit/engine test with offer=None and read_grant>=0.9*link, 8+ rows valid sample: current BwEstimator ignores sample; expected cap changes.

### R01-F12: DP-08 Sample.blocked is hardcoded 0 and rate uses row-issue time rather than first body byte, so throttle-limited samples still lower the cap

- **Severity:** medium
- **Category:** bandwidth estimator (DP-08)
- **Confidence:** medium
- **Claim:** finish builds Sample with blocked: 0.0 and secs = started.elapsed() (time from first row issue), rate = j.rx/secs; j.rx includes bytes received across failed/reset attempts. The design defines blocked as the fraction of time jobs were limited by permits/cwnd below max_inflight_reads and rate from first body byte to end; such throttled samples must be rejected (blocked>=0.05).
- **Evidence:** crates/kvs3-engine/src/read_exec.rs:794-817 (blocked:0.0, secs from started, j.rx/secs); budget.rs:42-50 (observe rejects blocked>=0.05); crates/kvs3-engine/src/budget.rs:1-15 Sample doc; design DP-08 data-plane.md:1055-1068.
- **Impact:** Jobs running under a shrunk congestion window or fleet permit limit (e.g., limit 2) report a low apparent rate with blocked=0 and are accepted, lowering BwEstimator.cap to 1.15x throttle rate and causing overly conservative admission for up to 40-90 s; including queue/first-byte wait and retried bytes also biases rate low. This defeats the DP-08 'one slow sample recovers in 90 s' / validity rules.
- **Recommended fix:** Track per-job blocked time ratio (ready rows while gate limit<lanes) and first-byte timestamp; compute rate from bytes received between first body byte and finish using monotonic timestamps, and reject/skip samples when blocked>=0.05.
- **Verification:** Engine test with max_inflight_reads=4/kvcat permit=2 and 8+ rows: assert BwEstimator does not lower cap; current code lowers it. Also test first-byte delay 100 ms on small job.

### R01-F13: row_get/http1 stale pooled connection handling: no MSG_PEEK liveness check, resume path disables transparent fresh retry, and 200-ignore-Range ident comparison is dead after reset

- **Severity:** medium
- **Category:** HTTP pool/resume protocol (DP-05)
- **Confidence:** high
- **Claim:** pop_pooled returns pooled streams without the MSG_PEEK/FIONREAD liveness probe required by DP-05 §6. In get_row, transparent fresh-connection retry is gated on sink.filled==0, so a resumed GET (filled>0) on a stale pooled connection returns Connect/Reset and consumes engine retry budget instead of retrying fresh once. In the 200-ignore-Range branch, sink.reset() clears ident before the `if let Some(prev)=sink.ident` comparison, making the Changed check unreachable for any 200 response.
- **Evidence:** crates/kvs3-common/src/s3/http1.rs:167-186 (pop_pooled no peek/liveness); row_get.rs:509-515 and 521-527 (`if from_pool && attempt==0 && sink.filled==0` only); row_get.rs:728-742 (reset at 733-735 then dead ident compare at 736-740); design DP-05 §2/§6 data-plane.md:719-730, 763-767; row_get.rs:494-505 sends Range/If-Match based on filled/ident.
- **Impact:** Stale idle connections are not filtered before use; with get_retries=0 (default R5.0) or an exhausted retry budget, a resumed row that hits a stale pooled connection fails/truncates even though the endpoint is healthy. On 200 responses after resume, a different ETag is silently accepted as a new object instead of returning Changed and restarting cleanly, violating the 'ident must be identical on every response' DP-05 rule.
- **Recommended fix:** Perform a nonblocking MSG_PEEK/FIONREAD liveness check in pop_pooled (drop EOF/garbage streams). Allow the one transparent fresh-connection retry when no response bytes have been received on the current attempt, regardless of sink.filled (for GET only). Compare the new ident against the previous ident before resetting sink in the 200 branch.
- **Verification:** Contract/unit tests: stale pool + resume with get_retries=0 must transparently reconnect and hit 206; 200 response with changed ETag after filled>0 must return GetFail::Changed (DP05-U2).

### R01-F14: Lane releases PermitGate guard before RowLease settles, violating the documented settle-before-permit ordering

- **Severity:** low
- **Category:** concurrency/lifecycle (DP-03)
- **Confidence:** high
- **Claim:** lane explicitly calls drop(permit) before the RowLease (declared after permit) is dropped at the end of the loop body. RowLease::drop is what stores the row code, sets bad/halt, settles JobState and calls finish; design DP-03 explicitly requires settling first, then releasing the permit.
- **Evidence:** crates/kvs3-engine/src/read_exec.rs:1413-1429 (permit acquired line 1413, RowLease created 1418-1423, lease.out set 1427, explicit drop(permit) 1428, lease Drop only at end of iteration); design DP-03 lane comment data-plane.md:414 ('逆序释放：先结算，后还许可').
- **Impact:** On a multi-thread runtime, another lane can acquire the freed permit and call next_row/issue a new row before the failed row's code/halt/settle become visible. This can temporarily exceed the gate concurrency limit by one and allows issuing rows after a failed row before halt() takes effect (st.inflight/cwnd invariant violation). No memory-safety issue because slots remain held until finish.
- **Recommended fix:** Ensure RowLease::drop runs before GateGuard::drop (e.g., `drop(lease); drop(permit)` or scope the lease inside a block before dropping permit; avoid explicit drop(permit) while lease is still live).
- **Verification:** Concurrency/loom-style test or instrumented multi-thread run with lanes=1/2: pause between lease.out and drop, assert next_row cannot observe an un-halted job/inflight exceeding limit.

### R01-F15: read_exec engine tests are false-green and far below the DP-04/05 design test matrix

- **Severity:** medium
- **Category:** test quality/evidence gap
- **Confidence:** high
- **Claim:** dp05_resume_after_reset_continues_and_finishes never exercises resume: its server handler returns HTTP 500 with an empty body on the first request (truncate_key path), so sink.filled stays 0, no Range/If-Match/206 is sent, and only a status retry is tested. dp04_decide_table_abort_halt_keep ends with an unasserted `let _ = decide(&p,&v3)`. The design matrices DP04-U1/E1/E3/E4/E5, DP05-U1/U2/U3/E1/E2/E3/E5, DP03-E3..E6 are absent from tests/read_exec.rs, while docs/handoff-r5.md claims all code-level P1-P3 items are checked by local gates (listing only hardware/nightly external gaps).
- **Evidence:** crates/kvs3-engine/src/tests/read_exec.rs:399-410 (first request returns 500 empty body), 610-629 (test asserts only FAIL_OK/retries=1 named resume); tests/read_exec.rs:139-155 (`let _ = decide(&p,&v3)` no assertion); docs/handoff-r5.md:1-30 (closure claims; external gaps list does not mention missing DP04/DP05 engine suites).
- **Impact:** High-severity defects above (503 overload self-deny, completion-fed rate meter, resume budget/ident handling, endpoint no-first-byte) pass CI because tests either disable endpoint_health, use only 8-byte rows/zero-byte errors, or do not assert decide outcomes; the handoff overstates local verification coverage.
- **Recommended fix:** Add a handler that sends headers and a partial body then closes/resets (e.g., truncates at 90% of a >1-row object) and assert Range/If-Match, xxh3 success, retry_bytes/resumed_bytes; add DP04 model/stop/feasibility/first-byte integration tests, DP05 budget/overload/1000x503 tests, and DP03 cancel/drain/panic matrix; fix the unasserted decide test.
- **Verification:** Run new tests against current code: expected red for 503 endpoint_health=observe, rate-meter slow link, resume retry_bytes, and truncated-body resume; confirm coverage matches design matrix.

### R01-F16: finish takes the control lock once per successful key for access reporting instead of one batch

- **Severity:** low
- **Category:** performance/locking (DP-03)
- **Confidence:** high
- **Claim:** finish loops over all rows and calls inner.queue_access_raw per FAIL_OK key, which locks EngineInner.control for each key; design DP-03 specifies report_access(j.ok_keys()) with one lock for the whole job.
- **Evidence:** crates/kvs3-engine/src/read_exec.rs:779-786 (per-key queue_access_raw loop); crates/kvs3-engine/src/lib.rs:1866-1890 (queue_access_raw locks control per call); design DP-03 data-plane.md:387 ('整作业一次加锁').
- **Impact:** A 2048-row job performs 2047 control-lock acquisitions immediately before push_completion, contending with heartbeat/control operations and delaying completion publication/vLLM release; this contradicts the designed batch report path and can inflate tail latency under large loads.
- **Recommended fix:** Collect ok PresKey entries into a reusable Vec and enqueue them under one control lock (respecting REPORT_ACCESS_CAP with one dropped-count update).
- **Verification:** Instrument control lock acquisitions per job in a 2048-row test; current is O(rows), expected 1 plus completion push.

### R01-F17: Heartbeat reports get_permits_cap as local max_inflight_reads, ignoring the congestion window

- **Severity:** low
- **Category:** fleet permit interaction (DP-07/DP-06)
- **Confidence:** medium
- **Claim:** heartbeat_ext sends get_permits_cap: Some(local_get); design fleet.md says cap = min(local cap, DP-06 congestion window w) so kvcat knows the current maximum the instance can use.
- **Evidence:** crates/kvs3-engine/src/lib.rs:4257-4271 (get_permits_cap Some(local_get)); dev-docs/review_r5/design/fleet.md:253 and 1624 (get_permits_cap = min(local cap, cwnd)); read_exec.rs:522-551 ReadWindow w is held internally and not exposed for the heartbeat.
- **Impact:** When ReadWindow shrinks due to 503/429/overload, the engine still tells kvcat it can use full max_inflight_reads; kvcat allocates permits to this instance that its gate (min(cwnd, fleet)) will not use, reducing permits available to other readers and delaying permit rebalancing/first-read latency (DP07-E3).
- **Recommended fix:** Expose the current ReadWindow floor (or gate's cwnd component) and report get_permits_cap = min(local_get, cwnd_floor) while keeping get_permits_held as in_use; do not use the fleet-grant-limited gate.limit (deadlock issue noted in commit 49488ff).
- **Verification:** Engine/heartbeat test: shrink window to e.g. 5 with max_inflight_reads=32 and assert heartbeat ext get_permits_cap==5 (currently 32).

## Rejected / uncertain
- DP-05 §5's phrase '最近 1 s 没有拥塞判定' vs DP-06 §5's '拥塞信号三种：503、429、Congested 事件' is ambiguous; if the design literally intended every single 503 to block retries for 1 s, finding R01-1 would be by-design, but that reading contradicts DP-05's 0.1%-503 retry goal and DP05-E1/E3 acceptance, so the implementation is still inconsistent with the stated acceptance criteria.
- JobPlan.window and RateMeter.started_ms are computed/stored but unused; I did not treat this as a standalone defect because the design text is ambiguous about whether the rate window is per-job or a fixed engine ring (DP-04 §2 vs §3/model).
- queue_access_raw per-key lock and heartbeat get_permits_cap cwnd are lower-impact findings that may overlap other reviewers' DP-07/performance reports.
- I did not inspect the full kvcat/permit allocator or RustFS 1.0.7 source; RustFS If-Match/Range behavior was assessed only from design/handoff claims and row_get logic.
- No cargo test/loom/ASan execution was performed in this read-only review; all conclusions are static traces of current HEAD.
