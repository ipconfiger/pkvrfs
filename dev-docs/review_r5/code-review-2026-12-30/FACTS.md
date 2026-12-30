# 对抗性事实审核明细（FACTS）
- 审核对象：`/home/alex/Projects/KVS3`，HEAD `c207e92`，日期 2026-12-30。
- 输入：20 份独立 review 报告，336 条原始 finding；一阶段归并 321 条；全局去重后 270 条 claims。
- 方法：18 个独立 @oracle 批次并行逐条尝试反驳（每批 15 条；个别 provider stream 错误拆成 5 条/1 条批次重试）；审核者独立阅读当前 HEAD 源码/测试，不信任原报告行号。只读静态审查 + 少量定向命令，未运行全量测试，未修改仓库。

## 总览

| 状态 | 数量 |
|---|---:|
| CONFIRMED | 235 |
| PARTIAL | 34 |
| REJECTED | 1 |

- 原始严重度：{'high': 102, 'medium': 126, 'low': 36, 'critical': 6}
- 审核后严重度：{'high': 44, 'medium': 145, 'low': 81}
- 跨批归并：46 组，折叠 51 条重复 claim；最终 270 条根因级 claims。
- 原始报告和中间归并文件保留在 `raw/`、`dedupe/`；本文件是逐条判定与证据记录。

## 逐条判定

### C001 [CONFIRMED] [high] Single 503 sets 1 s congestion flag and may_retry denies retry of that 503
- **原始/归并来源**：claims B1a-C01；raw findings R01-F1
- **原始 claim**：A 503/429 emits EpEvent::Congested; the ReadExec hook records congested_ms, overloaded(now) stays true for 1000 ms, and may_retry then denies retry of that same 503 even when get_retries>0. With default endpoint_health=observe, one injected 503 causes FAIL_TRANSIENT and halts the job, defeating DP-05 retry criteria.
- **审核事实**：on_status (endpoints.rs:674-694) emits Congested for 503/429 in On/Observe (Off returns early). ReadExec hook (read_exec.rs:574-577) stores congested_ms; overloaded() (921-925) is true for 1000 ms; may_retry (944-970) denies when overloaded, so the same 503 is never retried even with get_retries>0; falls to FAIL_TRANSIENT (1329-1340) and RowLease::drop halts the job (1038-1041). Default endpoint_health=observe (config.rs:408-414). Blast radius: all retries engine-wide denied for 1 s after any 503/429.
- **更正/准确表述**：A single 503/429 (observe/on) emits Congested, closes the retry gate for 1 s, and the row ends FAIL_TRANSIENT, halting the job; contradicts DP-05 §3/§5 and DP05-E3 (retries expected before gate closes).
- **核实证据**：endpoints.rs:674-694 (emit at 688-691); read_exec.rs:574-577, 921-925, 944-970 (deny 961-965), 1295-1312, 1329-1340, 1028-1047; config.rs:408-414; design data-plane.md:724,755,791
- **审核备注**：Static trace; no test run (binaries predate HEAD). Existing dp05 test uses endpoint_health=off so never hits this. dp_common.rs:279-299 asserts 503->congested_total==1, confirming emission is intentional at set level.
- **影响**：Default observe/on plus one 503 fails the row and halts the job, so DP-05 503 injection and retry acceptance cannot pass; existing resume test uses endpoint_health=off and hides it.
- **建议修复**：Decouple per-response 503/429 congested signals from the overload gate, or require the documented burst/ratio without counting the initiating 503; add observe-mode single-503 retry test.
- **初检方式**：Test endpoint_health=observe, get_retries=1, server returns 503 then 200: current code yields FAIL_TRANSIENT via retry_denied; expected one retry and FAIL_OK.

### C002 [CONFIRMED] [medium] One congestion event repeatedly shrinks ReadWindow up to five times over 1 s
- **原始/归并来源**：claims B1a-C02；raw findings R01-F2
- **原始 claim**：tick_window calls ReadWindow::congested whenever the ticker passes congested or overloaded(now) is true. overloaded(now) remains true for 1000 ms after one Congested event, while window debounce is only 200 ms, so a single event multiplies the window by 0.7 up to five times.
- **审核事实**：tick_window (read_exec.rs:972-985) calls w.congested(now) when `congested || overloaded(now)`; overloaded stays true for 1000 ms after one Congested (921-925); ReadWindow::congested (539-544) only debounces 200 ms. Ticker calls it every ~20 ms (1520-1527), so one 503 yields 5-6 cuts: 32 -> 22.4 -> 15.7 -> 11.0 -> 7.7 -> 5.4 (->3.8 if a tick lands <=1000 ms). Gate limit follows (984). Design intends one cut per signal.
- **更正/准确表述**：One Congested event is re-applied via the 1 s overloaded() window, cutting the window by 0.7 every 200 ms (5-6 times) instead of once; GET permits drop 32 -> ~5 for >1 s.
- **核实证据**：read_exec.rs:972-985, 921-925, 539-544, 1520-1527; config.rs:469-470 (default 32 lanes); gate.rs:60-67 set_limit; design data-plane.md:941-946
- **审核备注**：Arithmetic: 32*0.7^5=5.38. Ticks only run while jobs are live (1447-1455), but any job arriving within 1 s still gets cut.
- **影响**：One 503 can collapse the GET permit limit from 32 to about 5 within 1 s, throttling throughput and returning permits unnecessarily; recovery takes longer, breaking DP-06/KPI-44 expectations.
- **建议修复**：Pass only a fresh per-tick congestion event into tick_window or guard each event so it causes at most one 0.7 cut; do not reuse the 1 s overload window for repeated cuts.
- **初检方式**：Unit test ReadWindow/ticker with one Congested event across 1 s of ticks: current code cuts about five times; expected one 0.7 cut.

### C003 [PARTIAL] [high] v2 ReadExec uses private TcpProber endpoint set disconnected from S3Store auth probe and pool clearing
- **原始/归并来源**：claims B1a-C03, B2-C16；raw findings R01-F3, R06-F2
- **原始 claim**：ReadExec constructs its own EndpointSet with TcpProber and hook that only updates ep_down/congested. TcpProber sends unauthenticated GET / while recovery requires 200, and it never uses S3Store's signed S3Prober or clears HttpClient pool on Ejected, so ejected endpoints cannot recover and stale connections persist. ALSO: ReadExec::new builds its own EndpointSet with TcpProber and leases from it; default recovery_get=true makes recovery send unsigned `GET /` and accept only 200, which RustFS (403) and mocks3 (404) reject, so endpoints ejected by v2 reads never become Healthy; ReadExec hook ignores Ejected and never clears pooled connections, while S3Store installs a second separate EndpointSet.
- **审核事实**：ReadExec::new (read_exec.rs:564-580) builds a private EndpointSet with TcpProber and a hook handling only AllDown/Usable/Congested; v2 leases from it (1167). EndpointSet::new sets recovery_get=true (endpoints.rs:201-204); recovery requires code==200 (726-731) while TcpProber sends unsigned `GET /` (788-816). mocks3 has no root route (api.rs:118-134) -> 404, so recovery never succeeds. RustFS 403 not verified here. S3Store installs a separate signed set (http1.rs:1675-1699; lib.rs:2764-2788); no clear_pool on ReadExec ejection. Overstated: ejection/recovery only matter with endpoint_health=on (default observe never ejects), and no-first-byte ejection is unreachable in v2.
- **更正/准确表述**：With endpoint_health=on, v2 reads use a private TcpProber EndpointSet whose unsigned GET / recovery cannot succeed against mocks3 (404; RustFS likely 403), so endpoints ejected via 10x500/502/504 or connect failures are never re-admitted; its hook ignores Ejected so idle pooled sockets are not cleared; S3Store keeps a second, divergent set.
- **核实证据**：read_exec.rs:564-580, 1167; endpoints.rs:201-204, 480-494, 726-731, 788-816; http1.rs:1675-1699, 1706-1716; lib.rs:2764-2788; mocks3 api.rs:118-134
- **审核备注**：grep: TcpProber used only by read_exec.rs:564; S3Store::endpoint_set() has no callers outside http1.rs. RustFS root-GET status not tested.
- **影响**：Authenticated RustFS endpoints return 403/404 to unsigned GET / and never recover within 5 s, and stale pooled connections to ejected endpoints remain cached up to max_conn_age. | Default v2 read executor permanently avoids any endpoint ejected by no-first-byte/500/timeout until restart; two EndpointSets diverge (write-ejected endpoint still read-selected and vice versa); read-path ejection leaves stale pooled sockets.
- **建议修复**：Share the S3Store EndpointSet/S3Prober with ReadExec and clear the HttpClient pool for endpoints ejected on the data-path set; test signed recovery. | Use one shared EndpointSet and pool for old/new paths, or give read path signed probe-key GET/HEAD Prober (S3Prober/probe_endpoint semantics), and attach clear_pool hook to ejection in both paths.
- **初检方式**：Mock server returns 403 to unsigned GET / and 200 to signed probe: eject then wait; current never recovers. Assert pool removal on Ejected. | Integration test with two mocks3 endpoints and endpoint_health=on: eject via stalled GET, restore, assert v2 read path leases again within 5s; current TcpProber gets 404/403 so recovery never happens.
- **归并原因**：ReadExec builds separate EndpointSet with TcpProber and no S3Store recovery/pool hook.

### C004 [CONFIRMED] [high] No per-endpoint first-byte signal or header watchdog; blackhole GETs never eject endpoint in v2
- **原始/归并来源**：claims B1a-C04；raw findings R01-F4
- **原始 claim**：Ticker never calls endpoints.on_no_first_byte on NoFirstByte, stopped, or deadline job ends, and ReadJob lacks per-endpoint first-send tracking. get_row's header wait is a single timeout with no Watch on_tick calls, making Watch::Header unreachable, so blackholed header waits produce no endpoint-health signal before job abort.
- **审核事实**：Engine never calls on_no_first_byte (grep: only row_get.rs:315,530). Ticker's first-byte budget (read_exec.rs:1583-1592) ends the job NoFirstByte hard (<=500 ms) without any endpoint signal; fetch_row's select (1398-1402) then drops get_object. get_row's header wait is a single timeout (row_get.rs:518-532); Watch ticks run only in recv_body (355-371); set_phase is only ever called with Body (769), so the Header branch (312-316) is dead. Thus blackholed header waits yield no on_idle/on_no_first_byte before abort.
- **更正/准确表述**：Blackholed v2 GETs (accept, no response) produce no endpoint-health signal: the job is aborted by the <=500 ms first-byte budget before the 5 s header timeout, and the ticker never calls on_no_first_byte as DP-04 §5/DP-06 require, so no ejection occurs. Other eject paths (10x5xx, connect fails) still work.
- **核实证据**：read_exec.rs:1583-1592, 1398-1402, 1610-1634; row_get.rs:289-322, 355-371, 518-532, 769; http1.rs:642-673 read_head
- **审核备注**：Existing test dp04_e2_blackhole_ends_with_no_first_byte uses endpoint_health=off and asserts no ejection.
- **影响**：Default get_timeout_ms=5000 aborts and drops get_row before its on_no_first_byte line; endpoints never accumulate no-first-byte counters or eject from v2 GETs, failing DP-06 KPI-43.
- **建议修复**：Add header/connect Watch ticks and per-job endpoint plus first-send tracking; call on_no_first_byte once per endpoint on NoFirstByte/Stopped/Deadline end paths.
- **初检方式**：Listener accepts and sleeps with endpoint_health=on, get_timeout_ms=5000: after NoFirstByte job end assert nofb counters and ejection; current leaves Healthy.

### C005 [CONFIRMED] [high] Rate meter is fed row-completion bytes instead of received bytes, distorting B and gap
- **原始/归并来源**：claims B1a-C05；raw findings R01-F5
- **原始 claim**：RateMeter consumes deltas of ReadExec.rx_total, which increments only by full row_bytes on successful completion, while per-chunk bytes only update per-job rx in RowSink::on_bytes. Large rows create sparse multi-megabyte deltas, overestimating B and making gap reflect completion ticks rather than byte arrivals.
- **审核事实**：Ticker feeds the meter from deltas of exec.rx_total (read_exec.rs:1455-1460), which increments only by full row_bytes on success (1219). Per-chunk receipts update only the per-job j.rx (1143-1152). RateMeter::rate (206-231) divides by non-empty cells only, so sparse row completions overestimate B; last_rx_ms (gap) tracks completions, not byte arrivals. Design (data-plane.md:570) requires per-cell received bytes.
- **更正/准确表述**：RateMeter sees only whole-row completions, not received bytes; on slow links/large rows B is overestimated and gap reflects completion cadence, distorting decide/feasibility/Abort.
- **核实证据**：read_exec.rs:1455-1460, 1219, 1143-1152, 206-231; data-plane.md:570
- **审核备注**：Example: 1 row/100 ms at 200 MB/s -> B computed ~1 GB/s. Only RateMeter itself is unit-tested (tests/read_exec.rs:74-107).
- **影响**：On slow links or large rows, B and gap used by decide, feasibility, and Abort/Halt are wrong, so KPI-08 stop behavior and row-fit admission fail; unit test only exercises RateMeter directly.
- **建议修复**：Feed RateMeter from an atomic or per-chunk counter updated by on_bytes, tracking last actual byte receipt for gap; keep row completion counters separate.
- **初检方式**：Throttled server at 0.3 GB/s with 20 MiB rows: compare ticker B to actual bytes/s; current B is about 3x. Assert slow-link stop timing.

### C006 [CONFIRMED] [medium] Retry budget charges resumed bytes as duplicates and omits row<bad and time checks
- **原始/归并来源**：claims B1a-C06；raw findings R01-F6
- **原始 claim**：get_object sets dup=sink.filled() for Reset/Stalled retries even though the next request is a Range resume with zero duplicate bytes, inflating retry_bytes. may_retry also lacks the row<bad and remaining-time>=bytes/B conditions from DP-05 section 5.
- **审核事实**：get_object sets dup=sink.filled() for Reset/Stalled retries (read_exec.rs:1295-1300) although the next request is a Range resume (row_get.rs:494-499) that re-downloads nothing when 206 is returned; may_retry (944-970) checks only byte/count budgets, overload, and end/abort, with no row<bad or remaining-time>=bytes/B condition. Design (data-plane.md:754-756) says resume duplicates are 0 and lists all three conditions.
- **更正/准确表述**：Resumed (206) retries are charged sink.filled() as duplicate bytes against the max(2 rows, 2% job) budget, and may_retry omits the row<bad and remaining-time conditions of DP-05 §5.
- **核实证据**：read_exec.rs:1295-1312, 944-970; row_get.rs:494-499, 707-716; data-plane.md:754-756
- **审核备注**：Small jobs (budget=2 rows) exhaust after 2-3 resumed retries despite zero duplication.
- **影响**：Large resumed rows exhaust the 2% job-byte budget and get retry_denied despite zero duplication; rows after the first bad row or with too little remaining time still retry, wasting capacity.
- **建议修复**：Charge duplicates only when bytes are really re-downloaded (non-resume), charge zero for 206 resumes, and pass row index plus remaining deadline/B to may_retry.
- **初检方式**：Receive 19 MiB then reset, next response 206: assert retry_bytes==0 (currently 19 MiB); assert row after bad and near-deadline denied.

### C007 [CONFIRMED] [medium] submit accepts jobs while EXEC_BREAKER/EXEC_EP_DOWN are set; AllDown not set under core lock
- **原始/归并来源**：claims B1a-C07；raw findings R01-F7
- **原始 claim**：submit refuses only when CLOSED, DRAIN, or FAILED bits are set, omitting EXEC_BREAKER and EXEC_EP_DOWN. Ticker ends jobs only on live-snapshot bit transitions, while AllDown stores only an atomic hook flag. Jobs submitted while breaker open or all endpoints down are accepted, never dispatched, and never ended by transition handling.
- **审核事实**：submit refuses only on EXEC_CLOSED|EXEC_DRAIN|EXEC_FAILED (read_exec.rs:689-691); EXEC_BREAKER/EXEC_EP_DOWN omitted, while next_row refuses to issue under NO_ISSUE (729-731). Ticker ends jobs only on bit transitions using a live snapshot taken earlier (1458, 1478-1497); AllDown hook only stores an atomic flag (572). Such jobs sit until feasibility/deadline. Mitigation: is_read_ready gates the Python path (lib.rs:2121-2131), so exposure is the race window plus direct callers. Design requires refusal on any bit and AllDown under core lock.
- **更正/准确表述**：Jobs submitted while EXEC_BREAKER/EXEC_EP_DOWN are already set are accepted, hold slots, are never dispatched, and end only by Infeasible/deadline (QueueExpired); read_ready gating limits this mostly to a race window.
- **核实证据**：read_exec.rs:689-691, 729-731, 1458, 1478-1497, 572-573; lib.rs:5467-5473, 2121-2131; data-plane.md:361-363, 917
- **审核备注**：Downgraded from high: vLLM-side read_ready prevents the common case.
- **影响**：Such jobs hold SlotGuard bits and active count, receive no GET, and end by Infeasible or deadline with timeout outcomes instead of immediate cancellation/unhealthy, blocking vLLM slots.
- **建议修复**：Refuse submit for any exec bit, and have AllDown/Usable events set/clear EXEC_EP_DOWN under the core lock while atomically snapshotting and ending live jobs.
- **初检方式**：Simulate breaker open or AllDown then submit: current accepts and holds slots until deadline; expected immediate FAIL_CANCELLED with no slot held.

### C008 [CONFIRMED] [low] first_get_ms misused as no-GET-sent proxy; pre-GET Abort classified Stopped and no submit-time feasibility check
- **原始/归并来源**：claims B1a-C08；raw findings R01-F8
- **原始 claim**：Ticker treats first_get_ms==0 as no GET issued, but first_get is set before endpoint pick/get_row and after key/presence/lock prep, so it can be set without a request and still be zero after issue. Undispatched jobs aborted by decide end as Stopped, and feasibility runs only in ticker, not at submit as DP-04 requires.
- **审核事实**：first_get_ms is set in get_object before pick/get_row (read_exec.rs:1134-1138 vs 1167-1184), not at socket write as DP-04 §5 says; ticker uses it as the no-GET proxy (1583-1608). Stop-rule Halt/Abort before any GET ends as Stopped (1625-1633), not Infeasible; feasibility trim only checks rows_fit (1610-1620). submit (654-707) has no feasibility check. Impact overstated: the pre-store race is microseconds, and pick->None yields RowFailed, not Deadline.
- **更正/准确表述**：first_get_ms is recorded before endpoint pick; undispatched jobs Halt/Abort-ed by decide end Stopped instead of Infeasible; no submit-time feasibility check. Practical impact is mostly outcome mislabeling.
- **核实证据**：read_exec.rs:1134-1138, 1167-1184, 1583-1608, 1610-1634, 654-707; data-plane.md:621-627
- **审核备注**：Race-dependent impacts are narrow; ticker trims infeasible jobs within one tick anyway.
- **影响**：Queued undispatched jobs can report stopped instead of infeasible; a just-issued row can be halted as infeasible below min_rows, and no-GET jobs can map Deadline to transfer_timeout instead of queue_expired.
- **建议修复**：Record first_get at actual socket write and use JobState next/inflight for issue state; classify pre-first-GET Abort as Infeasible; check feasibility at submit too.
- **初检方式**：Submit infeasible job with lanes busy: assert End=Infeasible and no GET (currently Stopped). Add slow-prepare race test below min_rows.

### C009 [CONFIRMED] [medium] Remaining-byte accounting counts cancelled unissued rows of halted jobs, inflating ahead and demand
- **原始/归并来源**：claims B1a-C09；raw findings R01-F9
- **原始 claim**：Remaining bytes are computed as len-done in prio, ticker ahead, bytes_ahead, and demand. After halt, unissued rows keep FAIL_CANCELLED and never settle, so done never counts them; halted or ended jobs keep reporting nearly full remaining bytes while in-flight rows drain, though DP-04 counts only in-flight bytes for stopped jobs.
- **审核事实**：Remaining bytes use len-done in prio (read_exec.rs:388-391), bytes_ahead (874-885), demand (890-900) and ticker ahead accumulation (1579,1591,1606,1632,1637). done counts only settled rows (job_state.rs:94-116); unissued rows after halt keep FAIL_CANCELLED and never settle, so a halted job draining in-flight rows still reports nearly full bytes. Design says ahead for halted jobs counts only in-flight bytes (data-plane.md:595). decide() handles halted correctly, but the ahead it receives does not.
- **更正/准确表述**：Between halt and final settle, halted jobs contribute len-done bytes (not in-flight bytes) to prio, ahead, bytes_ahead and demand, inflating lower-priority decisions and heartbeat demand.
- **核实证据**：read_exec.rs:388-391, 874-885, 890-900, 1579-1637; job_state.rs:94-116; data-plane.md:595
- **审核备注**：Window bounded by in-flight drain time (can be seconds for large rows on slow links).
- **影响**：Heartbeat demand and admission bytes_ahead report megabytes that will never be fetched, distorting kvcat permit/backlog allocation and inflating ahead for lower-priority jobs, potentially causing spurious Halt/Abort.
- **建议修复**：Use (stop-done)*row or in-flight bytes for remaining scheduling/ahead/demand; ended or hard-aborted jobs contribute zero and halted jobs only in-flight bytes.
- **初检方式**：Fail row 0 of 2048-row job with one row in flight: assert demand and bytes_ahead exclude post-stop rows and another job's decide is unaffected.

### C010 [CONFIRMED] [medium] DP-07 50 ms fallback permanently pins fleet_limit to 2 during catalog outage
- **原始/归并来源**：claims B1a-C10；raw findings R01-F10
- **原始 claim**：read_pending_since_ms is cleared only on heartbeat Ok; Err neither updates last_permit_ms nor clears pending. The ticker 50 ms fallback condition stays true forever after a failure, and for readers<=28 sets fleet_limit=min(2,lanes).max(1) every 20 ms, overwriting the intended 5 s degraded clamp.
- **审核事实**：read_pending_since_ms and last_permit_ms are updated only on heartbeat Ok (lib.rs:4336-4337); the Err path (4484-4511) sets the degraded clamp but leaves pending set. A submit sets pending (5473-5478). Ticker's 50 ms fallback (read_exec.rs:1503-1519) then stays true and, for readers<=28, overwrites fleet_limit with min(2,lanes) every 20 ms, beating the clamp(56/readers,2,max_inflight_reads) set in the Err path.
- **更正/准确表述**：After any submit followed by heartbeat failures, the 50 ms fallback condition stays true for the whole outage and pins fleet_limit to 2 for readers<=28, overriding the 5 s degraded clamp.
- **核实证据**：lib.rs:4336-4337, 4484-4511, 5473-5478; read_exec.rs:1503-1519
- **审核备注**：Applies while jobs are live (ticker idles otherwise).
- **影响**：During a >5 s kvcat outage on small fleets, the degraded limit clamp(56/readers,2,max_inflight_reads) is replaced by 2 permits every tick, throttling reads for the whole outage.
- **建议修复**：On heartbeat Err clear or advance pending and last_permit_ms, or gate the 50 ms fallback on no-reply/unreachable state so the degraded clamp persists; add Err-path test.
- **初检方式**：Simulate kvcat Err with readers=1 and max_inflight_reads=32; after 5 s assert fleet limit is 32; current is 2.

### C011 [PARTIAL] [medium] DP-08 BwEstimator samples always rejected on HEAD kvcat because offer=None never falls back to grant
- **原始/归并来源**：claims B1a-C11；raw findings R01-F11
- **原始 claim**：finish passes Sample offer from b.offer, which stays 0 on HEAD/legacy kvcat replies lacking read_offer_bytes_per_s. BwEstimator::observe rejects offer below 0.9*link, though design requires using grant>=0.9*link when HEAD kvcat supplies no offer, so no sample is ever valid and cap never adapts.
- **审核事实**：finish passes offer=b.offer (read_exec.rs:806); observe() rejects offer<0.9*link (budget.rs:42-50) with no grant fallback; b.offer is set only when kvcat supplies read_offer_bytes_per_s (budget.rs:285-300), else stays 0.0 (160). So legacy kvcat without the field yields zero valid samples. However, kvcat at HEAD does send read_offer_bytes_per_s: Some(arb.read_offer) (kvs3-kvcat state.rs:3651), so 'always rejected on HEAD kvcat' is false; multi-reader offers <0.9*link are rejected by design.
- **更正/准确表述**：With a legacy kvcat that omits read_offer_bytes_per_s (offer=None), Sample.offer=0 and every BwEstimator sample is rejected; the design's grant>=0.9*link fallback is missing. Not triggered by HEAD-to-HEAD kvcat.
- **核实证据**：read_exec.rs:794-817 (806); budget.rs:42-50, 160, 285-300; kvcat_client.rs:187,1069; kvs3-kvcat/src/state.rs:3651; data-plane.md:1059-1070
- **审核备注**：grep read_offer_bytes_per_s confirms kvcat populates it at HEAD.
- **影响**：With admission_bw=v2 and HEAD/legacy kvcat, BwEstimator.cap remains at link and cannot recover after slow links, overestimating bandwidth and failing DP-08 KPI-07/90 s recovery.
- **建议修复**：Use fresh b.offer when present, otherwise fall back to b.grant for sample validity, reject stale offers, and test HEAD kvcat with grant>=0.9*link.
- **初检方式**：With offer=None and grant>=0.9*link, 8+ valid rows: current ignores sample; expected cap changes.

### C012 [PARTIAL] [medium] DP-08 Sample.blocked hardcoded 0 and rate timed from row issue, admitting throttled samples
- **原始/归并来源**：claims B1a-C12, B5c-C16；raw findings R01-F12, R20-F16
- **原始 claim**：finish sets blocked=0.0 and secs from first row issue, computing rate as j.rx/secs where rx includes failed/reset attempt bytes. Design defines blocked as fraction of job time limited below max_inflight_reads and rate from first body byte to end, rejecting blocked>=0.05; throttled jobs therefore lower the cap. ALSO: ReadExec::finish always builds Sample with blocked: 0.0 and computes rate as rx/elapsed from first-row dispatch time, so permit/retry/abort waits lower the rate; budget.rs gates validity on blocked<0.05 but never sees nonzero; cap() grows exploration only after 40s, not 30s.
- **审核事实**：finish builds Sample with blocked:0.0 and rate=rx/secs where secs runs from `started` (first row issue) to finish (read_exec.rs:794-817); observe() rejects blocked>=0.05 but never sees nonzero (budget.rs:42-50). Design requires measured blocked fraction and rate from first body byte (data-plane.md:1056-1057). The sub-claim that cap() should grow after 30 s is wrong: design code uses valid_ms+40_000 and text says raises at 40..80 s (data-plane.md:1046-1048); only the doc comment says 30 s.
- **更正/准确表述**：Sample.blocked is hardcoded 0.0 and rate is timed from first row dispatch (includes permit waits), so throttled jobs produce low-rate 'valid' samples that lower cap; the 40 s raise schedule matches design and is not a defect.
- **核实证据**：read_exec.rs:794-817; budget.rs:42-50, 52-66; data-plane.md:1046-1048, 1056-1057
- **审核备注**：Also: rows>=8 ok_rows qualifies partial/aborted jobs (no all-ok check).
- **影响**：Jobs throttled by shrunk congestion window or fleet permits report low rate with blocked=0 and lower BwEstimator.cap to 1.15x throttle rate, causing overly conservative admission for 40-90 s. | Congestion-stalled jobs produce low-rate 'valid' samples that shrink cap_est for 40-50s and suppress cold admission; partial/aborted jobs with >=8 ok rows count, contradicting ADR-04 validity rules.
- **建议修复**：Track per-job blocked-time ratio and first-byte time; compute rate from bytes between first body byte and finish; reject samples when blocked>=0.05. | Measure blocked/queue time and bytes over service-active time; exclude jobs blocked >=5% or aborted before completion; raise at valid_ms+30_000; add tests for blocked samples and growth.
- **初检方式**：max_inflight_reads=4 with kvcat permit=2, 8+ rows: assert cap does not drop; current drops it. Also test 100 ms first-byte delay. | Test BwEstimator ignores blocked>=0.05 samples; verify cap changes after 30s; integration test draining permits does not lower cap.
- **归并原因**：Same BwEstimator sample construction: blocked hardcoded zero and elapsed timed from row issue.

### C013 [CONFIRMED] [medium] row_get/http1 stale pooled-connection defects: no liveness peek, resume retry blocked, dead ident check
- **原始/归并来源**：claims B1a-C13；raw findings R01-F13
- **原始 claim**：pop_pooled omits the MSG_PEEK/FIONREAD liveness probe. get_row allows transparent fresh-connection retry only when sink.filled==0, so a resumed GET on a stale pooled connection fails and consumes retry budget. On 200-ignore-Range, sink.reset clears ident before comparing it, making Changed detection unreachable.
- **审核事实**：pop_pooled checks only idle age (http1.rs:167-186); no MSG_PEEK/FIONREAD anywhere in crates. get_row retries transparently on a fresh connection only when `from_pool && attempt==0 && sink.filled==0` (row_get.rs:510,522), so a resumed GET (filled>0) on a stale pooled socket returns an error and consumes retry budget (or fails with get_retries=0). In the 200 branch sink.reset clears ident (733-734) before the ident comparison (735-739), so Changed is unreachable there. Design requires peek liveness and transparent resend before any response byte.
- **更正/准确表述**：No pooled-connection liveness peek; transparent fresh-connection resend is limited to filled==0 so resumes on stale sockets fail; 200-ignore-Range path resets ident before comparison, making Changed detection dead.
- **核实证据**：http1.rs:167-186; row_get.rs:494-499, 505-532, 728-740; data-plane.md:764-766
- **审核备注**：grep MSG_PEEK|FIONREAD returns nothing.
- **影响**：Stale pooled connections are used without liveness filtering; with get_retries=0 a resumed row fails on a healthy endpoint, and changed ETags on 200 responses are silently accepted instead of returning Changed.
- **建议修复**：Probe pooled streams with nonblocking MSG_PEEK/FIONREAD; allow one fresh retry when no response bytes arrived regardless of filled; compare ident before resetting sink in 200 branch.
- **初检方式**：Stale pool plus resume with get_retries=0 must transparently reconnect and hit 206; 200 with changed ETag after filled>0 must return Changed (DP05-U2).

### C014 [CONFIRMED] [low] Lane drops PermitGate guard before RowLease settles, reversing documented order
- **原始/归并来源**：claims B1a-C14；raw findings R01-F14
- **原始 claim**：The lane explicitly drops the PermitGate guard before the RowLease, which is declared after permit and destroyed at loop end. RowLease::drop stores row code, sets bad/halt, settles JobState, and calls finish, so the permit is released before settlement, violating DP-03's settle-first then release-permit ordering.
- **审核事实**：lane acquires permit, builds RowLease, then explicitly `drop(permit)` (read_exec.rs:1428) before the lease is dropped at loop end; RowLease::drop (1028-1047) stores the row code, sets bad/halt, settles JobState and may finish. Design declares permit before lease so reverse drop order settles first ('先结算，后还许可', data-plane.md:409-415). Window is microseconds; no memory-safety issue.
- **更正/准确表述**：Permit is released before RowLease settles, reversing the documented order; a woken lane can briefly issue a row before the failed row's halt is visible.
- **核实证据**：read_exec.rs:1396-1429 (1428), 1028-1047; data-plane.md:409-415
- **审核备注**：Static reading; impact is a tiny ordering race.
- **影响**：Another lane can acquire the freed permit and issue a row before the failed row's halt/settle is visible, temporarily exceeding gate concurrency and issuing after a failure. No memory-safety issue because slots stay held.
- **建议修复**：Ensure RowLease drops before GateGuard, for example by scoping the lease before permit or explicitly dropping lease first; remove the premature drop(permit).
- **初检方式**：Instrumented multi-thread test with lanes=1/2: pause between lease.out and drop; assert next_row cannot observe un-halted job or exceed limit.

### C015 [CONFIRMED] [medium] read_exec engine tests are false-green and far below DP-04/DP-05 matrix
- **原始/归并来源**：claims B1a-C15；raw findings R01-F15
- **原始 claim**：dp05_resume_after_reset never resumes: the first request returns HTTP 500 with an empty body, so filled stays 0 and no Range/If-Match/206 path runs. dp04_decide_table ends with unasserted decide call. Many DP03/04/05 matrix tests are absent, while docs/handoff-r5.md claims local gates cover all code-level P1-P3 items.
- **审核事实**：row_server_handler's truncate branch returns status 500 with empty body (tests/read_exec.rs:399-410), so dp05_resume_after_reset (610-629) never receives bytes, never sends Range/If-Match, and only asserts FAIL_OK and retries==1; it uses endpoint_health=off. dp04_decide_table ends with unasserted `let _ = decide(&p, &v3)` (139-155). No DP04-E*/DP05-E*/DP06-E* engine integration tests exist (only unit tests plus a handful of v2 tests). docs/handoff-r5.md:3 claims all code-level P1-P3 items are checked by local gates.
- **更正/准确表述**：The resume test is false-green (500/empty body, endpoint_health=off), the decide table test lacks a final assertion, DP-04/05/06 matrix tests are absent, and handoff-r5.md overstates gate coverage.
- **核实证据**：crates/kvs3-engine/src/tests/read_exec.rs:399-410, 610-629, 139-155; docs/handoff-r5.md:3; dp_common.rs:257-276
- **审核备注**：grep dp04_/dp05_/dp06_ finds only the listed tests.
- **影响**：High-severity defects in 503 overload, rate metering, resume budget/ident, and no-first-byte accounting pass CI because tests disable endpoint_health, use tiny rows/empty errors, or omit assertions; handoff overstates coverage.
- **建议修复**：Add partial-body truncation handler asserting Range/If-Match and retry_bytes; add DP04 model/stop/feasibility/first-byte, DP05 budget/overload/503, and DP03 cancel/drain tests; assert decide.
- **初检方式**：Run proposed tests against current code: expect failures for observe-mode 503, slow-link meter, resume retry_bytes, and truncated resume.

### C016 [CONFIRMED] [low] finish acquires control lock per successful key instead of one batch
- **原始/归并来源**：claims B1a-C16；raw findings R01-F16
- **原始 claim**：finish loops over FAIL_OK rows and calls queue_access_raw per key, acquiring EngineInner.control for each key. DP-03 specifies one batch report_access(j.ok_keys()) lock for the whole job, so large jobs contend heavily with heartbeat/control before completion publication.
- **审核事实**：ReadExec::finish loops every row and calls inner.queue_access_raw per FAIL_OK key; queue_access_raw takes self.control.lock() on each call. No batched report_access/ok_keys exists in the crate. Design data-plane.md:387 specifies inner.report_access(j.ok_keys()) as one lock per job.
- **更正/准确表述**：finish acquires EngineInner.control once per successful row (N acquisitions for an N-row all-OK job, not N-1) immediately before push_completion; design calls for a single batched lock.
- **核实证据**：crates/kvs3-engine/src/read_exec.rs:771-786 (finish loop at 780-785); crates/kvs3-engine/src/lib.rs:1866-1887 (queue_access_raw locks control at 1872); dev-docs/review_r5/design/data-plane.md:387
- **审核备注**：Verified via sed -n 771,820p read_exec.rs and grep queue_access_raw; grep 'fn report_access' returns no hits. Uncontended lock is ~20ns so cost is microseconds; impact only under control-lock contention. Impact text's '2047' is off by one.
- **影响**：A 2048-row job performs about 2047 control-lock acquisitions immediately before push_completion, contending with control operations and delaying completion publication, inflating tail latency.
- **建议修复**：Collect successful PresKeys in a reusable vector and enqueue them under one control lock, respecting REPORT_ACCESS_CAP with one dropped count update.
- **初检方式**：Instrument control-lock acquisitions in a 2048-row test: current is O(rows); expected one plus completion push.

### C017 [CONFIRMED] [low] Heartbeat get_permits_cap reports local max_inflight_reads, ignoring congestion window
- **原始/归并来源**：claims B1a-C17；raw findings R01-F17
- **原始 claim**：heartbeat_ext reports get_permits_cap as local max_inflight_reads, but fleet design requires min(local cap, DP-06 congestion window w) so kvcat knows the maximum the instance can currently use. ReadWindow is internal to ReadExec and not exposed to the heartbeat.
- **审核事实**：heartbeat_ext sets get_permits_cap=Some(inner.cfg.io.max_inflight_reads) (line 4269). ReadWindow is a private Mutex<ReadWindow> field in ReadExec; only tick_window consumes w.w to set gate.set_limit(min(w, lanes, fleet_limit)); no accessor exposes it. fleet.md:253/1624 and data-plane.md:108 define cap=min(local, floor(cwnd)); permits_cap() named there does not exist.
- **更正/准确表述**：Heartbeat reports get_permits_cap as the fixed local max_inflight_reads; the DP-06 congestion window floor is not reported, so kvcat's need=min(backlog,cap) can over-allocate to a congested instance.
- **核实证据**：crates/kvs3-engine/src/lib.rs:4257,4268-4269; crates/kvs3-engine/src/read_exec.rs:509,522-551,972-985 (tick_window); dev-docs/review_r5/design/fleet.md:253,1624; data-plane.md:108
- **审核备注**：Verified via sed/grep. Caveat: lib.rs:2147-2150 permit_report doc deliberately avoids advertising gate.limit (fleet grant could be 0 and deadlock); this concerns fleet_limit not cwnd (cwnd floor is >=2), so the recommended min(local, cwnd_floor) fix remains compatible. Efficiency-only impact.
- **影响**：When ReadWindow shrinks after 503/429 overload, kvcat still allocates full local permits that the engine gate will not use, reducing permits for other readers and delaying permit rebalancing.
- **建议修复**：Expose the current ReadWindow floor and report get_permits_cap=min(local_get,cwnd_floor), keeping get_permits_held as in_use; do not report fleet-grant-limited gate.limit.
- **初检方式**：Shrink window to 5 with max_inflight_reads=32: assert heartbeat ext get_permits_cap==5; current is 32.

### C018 [CONFIRMED] [high] Stale pooled-connection retry reissues RDMA GET into same slot while prior native transfer may be pending
- **原始/归并来源**：claims B1a-C18, B2-C22；raw findings R02-F1, R06-F8
- **原始 claim**：request_into_parts_rdma transparently retries the request on a pooled connection after any HttpError::Io or ShortBody{got:0}, even when RDMA headers were attached and the first request may have triggered a native write into dst. A second RDMA GET can target the same slot concurrently. ALSO: HttpClient::request_parts_inner retries once on fresh connection when pooled attempt returns HttpError::Io or ShortBody{got:0}; write path writes entire head/body before reading with no phase tracking, so PUT/POST whose bytes were written and response read failed is re-sent, contradicting DP-06 #7.
- **审核事实**：request_into_parts_rdma (loop 414-445) and request_parts_inner (320-351) retry once when from_pool && retryable_stale_error, which matches any HttpError::Io or ShortBody{got:0}; no check on rdma_requested or write phase. read_head/read_response return ShortBody{got:0} on EOF before any response byte; write errors map to Io. Design data-plane.md:685 and DP-06 #7 (:964) and DP-20 name both as defects.
- **更正/准确表述**：Both retry paths re-send after the request was fully written: a pooled-connection EOF/reset after an RDMA-headed GET re-sends into the same dst with no quarantine (second success is reported certain), and PUT/POST (cond_put, create_multipart) are re-sent after bytes were written, with no phase tracking.
- **核实证据**：crates/kvs3-common/src/s3/http1.rs:320-351, 414-445, 564-566 (retryable_stale_error), 609-617 (write_all_timeout), 652-657 (read_head EOF), 1288-1291; 2407-2444 cond_put via send_raw_opts->request_parts_inner; data-plane.md:685,964,2140-2149
- **审核备注**：Verified via sed/grep. Nuance: common idle-close stale case is benign (server never processed request); harm requires server-side break after processing. A successful second RDMA attempt bypasses classify_rdma_outcome quarantine (uncertain=false), defeating DP-20 slot isolation. No test covers RDMA stale retry.
- **影响**：A reset or EOF after sending an RDMA request causes a second request to the same dst while the first may still write, risking concurrent native writes, slot corruption, and hiding uncertainty from deferred release. | Conditional create/increment and multipart control requests can execute twice: put_if_absent retry after applied PUT returns 412 Conflict, If-Match retry conflicts with caller's own write, create_multipart can duplicate uploads, complete/delete POST duplicated; harmless for same-byte kv PUTs but generic rule applied to all.
- **建议修复**：Never transparently retry rdma_requested after the request may have been sent; return uncertain or retry only pre-send failures. Restrict plain stale retry to before any response bytes. | Track whether any request bytes written; auto-retry stale pooled connections only for idempotent GET/HEAD (and pre-write PUT/POST failures), leaving post-write uncertainty to callers or gate by method/phase.
- **初检方式**：Pooled server reads RDMA GET, writes into advertised slot, closes without reply: assert one request only or uncertain with release token; current sends a second GET. | Stub server first pooled connection reads full PUT then closes without response; second counts requests: current re-sends (2), per design should surface uncertainty after 1.
- **归并原因**：Same pooled-connection retry re-sends after request bytes or RDMA transfer may have started.

### C019 [CONFIRMED] [medium] RDMA pre-send connect failures marked uncertain, blocking endpoint failover and quarantining slots
- **原始/归并来源**：claims B1a-C19, B2-C27；raw findings R02-F2, R06-F13
- **原始 claim**：classify_rdma_outcome marks every error with RDMA headers attached uncertain, including TCP connect refusal or timeout before request headers were sent. get_into_rdma returns immediately without trying other endpoints, and the engine adds an RDMA release token, quarantining the slot for T+margin. ALSO: classify_rdma_outcome sets uncertain=true for any RDMA-attempted error except VerifyHeader/LengthMismatch; a TCP connect failure/timeout from HttpClient::acquire maps to StoreError::Http('connect failed: ...') and is reported uncertain even though no request bytes were sent, blocking multi-endpoint failover in get_into_rdma when rdma is Some.
- **审核事实**：classify_rdma_outcome Err branch sets uncertain = rdma_attempted && !(VerifyHeader|LengthMismatch); HttpError::Connect -> http_err_to_store falls to StoreError::Http, so pre-send connect refusal/timeout is uncertain. get_into_rdma returns on outcome.uncertain before trying other endpoints. Engine then registers a release token (transfer_timeout_ms 60s + release_margin_ms 5s) and counts rdma_uncertain. Test subcase 3 asserts a token for a refused (never-sent) connection.
- **更正/准确表述**：With RDMA headers attached, a pre-send connect failure is classified uncertain: no endpoint failover, FAIL_TRANSIENT, release token quarantining the slot ~65s. Connect error text is 'timeout connecting to ..'/'Connection refused', not 'connect failed:'.
- **核实证据**：crates/kvs3-common/src/s3/http1.rs:225-246 (connect/acquire), 1468-1485 (http_err_to_store fallback), 1487-1516 (classify), 2057-2077 (get_into_rdma); crates/kvs3-engine/src/get.rs:128-137, 743-753, 1646-1650; lib.rs:1798-1811; tests/mod.rs:3125-3142; docs/protocol.md:17; data-plane.md:2149
- **审核备注**：Verified via sed/grep. Downgraded from high: EndpointSet marks the endpoint bad (note_store_err), read-exec row retry and adaptive fallback (5 failures -> HTTP degrade) bound blast radius; outcome is transient failure, not data loss. No code change since review; HEAD c207e92 clean.
- **影响**：A dead first endpoint blocks failover to a healthy second endpoint and fails the key; a never-sent request quarantines slots and keys for transfer_timeout plus margin (about 65 s) and inflates rdma_uncertain. | With RDMA enabled and chosen endpoint refusing TCP/connect timeout, engine fetch_one treats slot as uncertain and applies deferred slot isolation/uncertain metrics instead of failing over immediately; slots withheld longer and healthy endpoint not tried until next retry.
- **建议修复**：Track whether the request was actually sent or classify connect failures as certain; pre-send failures must fail over without a release token, reserving uncertain for post-send failures. | Distinguish pre-send Connect errors from post-send in StoreError/classification, return uncertain=false (NotSent/Done) for connect failures, allow failover for NotSent.
- **初检方式**：Two endpoints where first refuses and second serves: expect success on second with release_token==0; single unreachable endpoint should yield uncertain==0 and no token. | get_into_rdma with rdma=Some to refused port: current uncertain==true and no second endpoint attempt; after fix uncertain==false and failover/isolation matches design.
- **归并原因**：Same RDMA classifier marks pre-send connect failures uncertain, blocking failover.

### C020 [CONFIRMED] [medium] Plain S3 501 or error decline without x-amz-rdma-reply is uncertain with no plain-HTTP retry
- **原始/归并来源**：claims B1a-C20；raw findings R02-F3
- **原始 claim**：rdma_declined is set only when a non-200 response includes an x-amz-rdma-reply header. An HTTP 501 or S3 error decline to an RDMA-headed GET without that header becomes uncertain (status>=500) and is not retried once over plain HTTP, contrary to protocol and deploy docs.
- **审核事实**：perform_into sets rdma_declined = rdma_requested && rdma_reply_raw.is_some() (869), so a non-200 without x-amz-rdma-reply yields rdma_declined=false; classify_rdma_outcome then marks status>=500 uncertain (1493) and get_into_rdma returns it. Engine only retries plain HTTP when r.rdma_declined (get.rs:597-605). install-deploy.md:364 says '501/decline -> retry plain HTTP'. Existing test always sends the x-amz-rdma-reply header.
- **更正/准确表述**：A plain 501/S3 error to an RDMA-headed GET lacking x-amz-rdma-reply is classified uncertain (FAIL_TRANSIENT, release token ~65s, rdma_uncertain++) and never retried over plain HTTP, contrary to install-deploy.md:364.
- **核实证据**：crates/kvs3-common/src/s3/http1.rs:864-875, 1487-1499, 2072-2076; crates/kvs3-engine/src/get.rs:597-605, 128-137; crates/kvs3-engine/src/tests/mod.rs:3020-3062 (header always present); docs/install-deploy.md:364; docs/protocol.md:16
- **审核备注**：Verified via sed/grep. protocol.md:16 wording ('x-amz-rdma-reply: 501 or S3 error') is ambiguous, but install-deploy.md:364 is explicit. Requires a non-conforming intermediary; adaptive fallback (decline_threshold=5) degrades to HTTP after 5 consecutive uncertain outcomes but re-probes every 30s, so failures and 65s slot quarantines persist cyclically.
- **影响**：Servers or proxies rejecting unknown RDMA headers with generic 501 fail transient, issue a release token, and count an uncertain RDMA outcome despite no transfer occurring, without documented fallback.
- **建议修复**：Treat explicit decline responses such as 501/NotImplemented/S3 decline codes as rdma_declined and retry once plain HTTP without uncertainty; map status/code explicitly.
- **初检方式**：RDMA GET receives 501 S3 XML then valid plain GET: expect two requests, FAIL_OK, no release token; current sends one and fails uncertain.

### C021 [CONFIRMED] [medium] read_response applies max_body to error responses, hiding probe 404 body as TooLarge/NoReply
- **原始/归并来源**：claims B1a-C21, B2-C15；raw findings R02-F4, R06-F1
- **原始 claim**：read_response rejects any Content-Length above max_body before checking status. probe_endpoint passes max_body=64 for recovery GET and expects Ok(404) to trigger PUT-then-GET, but a normal S3/mocks3 404 XML body over 64 bytes becomes TooLarge mapped to NoReply, so the PUT probe is never sent. ALSO: probe_endpoint sends GET probes with max_body=64; read_response returns HttpError::TooLarge whenever Content-Length exceeds max_body regardless of status, and get_once maps non-StoreError::Http errors to ProbeErr::NoReply, so a 404 XML body >64B never reaches the `if r.status==404` PUT-then-GET fallback and a missing probe object cannot be recreated.
- **审核事实**：read_response rejects Content-Length>max_body before any status check; TooLarge maps to StoreError::TooLarge and probe_endpoint's catch-all turns it into ProbeErr::NoReply, so a real S3 404 XML body (>64B) never reaches the 404/PUT fallback. Line refs verified accurate.
- **更正/准确表述**：GET recovery probe (max_body=64) turns any 404 with XML body >64B (always true for S3/mocks3, ~190B) into NoReply; the PUT-then-GET fallback in probe_endpoint is unreachable against real S3.
- **核实证据**：crates/kvs3-common/src/s3/http1.rs:1351-1353 (TooLarge before status), :1475 (TooLarge->StoreError::TooLarge), :1770-1779 (probe GET max_body=64, Err(_)->NoReply), :1780 (404 branch unreachable); crates/kvs3-mocks3/src/rustfs_rules.rs:144 SAMPLE_404_BODY (~190B); design data-plane.md:904.
- **审核备注**：Verified by code reading (sed/grep at HEAD c207e92); no test exercises probe_endpoint GET+404. Severity lowered from high: default endpoint_health=observe never ejects (endpoints.rs:400-403), so recovery probes only run with endpoint_health=on; probe object is normally PUT at startup (lib.rs:3647 background_probe_put), so impact is confined to missing-probe-object cases.
- **影响**：Recovery probes for a missing probe object fail as no reply, leaving endpoints ejected or flapping; small max_body callers lose real status and error code on 4xx/5xx XML responses. | When probe PUT fails or probe object deleted, ejected endpoint's signed GET recovery returns NoReply forever; missing-probe PUT fallback never executes, permanently breaking recovery (violates DP-06 <=5s and DP06-E3/E11); PUT error responses >64B also misclassified NoReply.
- **建议修复**：Do not apply TooLarge to non-2xx responses: read bounded error bodies and return status, or give probe_endpoint larger max_body while keeping success-body limit. | Pass larger error-body cap (e.g. 64KiB) or apply small body cap only to 200 bodies, and map status-bearing responses instead of body-size errors; add realistic S3 404 XML tests.
- **初检方式**：GET 404 with SAMPLE_404_BODY then 200 16-byte after PUT; probe_endpoint(authority,true) should return Ok(200) with PUT observed; current returns NoReply. | Stub server returns 404 with ~150B NoSuchKey XML on GET, 200 on PUT, 200+16B on GET: current returns Err(NoReply) without PUT; after fix Ok(200).
- **归并原因**：Same probe 404 body >64B rejected as TooLarge, making PUT fallback unreachable.

### C022 [CONFIRMED] [low] Recovery GET probe accepts HTTP 200 with any body length despite requiring 16 bytes
- **原始/归并来源**：claims B1a-C22, B2-C24；raw findings R02-F5, R06-F10
- **原始 claim**：Both probe_endpoint recovery-GET 200 return paths accept status 200 even when body length is not 16, and recovery_code_ok treats any 200 as recovered. A proxy error page or endpoint returning empty 200s is therefore marked healthy despite the documented 16-byte probe body requirement. ALSO: probe_endpoint returns Ok(r.status) when status==200 regardless of body length, and after PUT-then-GET returns Ok(r2.status) even when r2 body length !=16; recovery_code_ok(get=true,code) accepts any 200, so the documented 16-byte probe-body requirement is not enforced.
- **审核事实**：Both GET paths return Ok(r.status) when status==200 even if body.len()!=16, so the 16-byte check is a no-op; recovery_code_ok(get=true) accepts any 200. Bodies >64B fail as TooLarge/NoReply by accident; bodies 0-15 or 17-64B with 200 recover the endpoint.
- **更正/准确表述**：probe_endpoint's 16-byte body check is ineffective: any HTTP 200 with body <=64B (not just 16B) is returned as Ok(200) and recovery_code_ok marks the endpoint recovered.
- **核实证据**：crates/kvs3-common/src/s3/http1.rs:1803-1806 (if r2.status==200 && len==16 {Ok(200)} else Ok(r2.status)), :1813-1816 (same for r); crates/kvs3-common/src/s3/endpoints.rs:726-732 recovery_code_ok; design data-plane.md:904.
- **审核备注**：Verified by code reading at HEAD. Severity lowered from low-medium to low: requires a misbehaving endpoint/proxy returning 200 with a short non-16B body; real S3 returns the 16B object. Still a clear logic bug (else branch should not yield Ok(200)). No test covers this case.
- **影响**：An endpoint that does not actually serve the probe object can be re-enabled, only to fail real reads; explicit 16-byte verification is ineffective and endpoints may flap. | Probe object with stale/empty/wrong-length content (e.g. interrupted PUT) can mark an endpoint Healthy and return it to service without data-path validation; 16-byte check ineffective for recovery decisions.
- **建议修复**：Return NoReply or a distinct failure for status 200 with body length!=16 in both branches, or make recovery_code_ok distinguish probe success from status; only verified 200 means alive. | Return Err(ProbeErr::NoReply) or non-200 result when status==200 and body.len()!=16; apply same length check after PUT-then-GET path.
- **初检方式**：Probe GET 404, PUT 200, GET 200 with empty body: assert probe_endpoint Err and endpoint remains Ejected; current returns Ok(200). | Stub returns HTTP 200 with Content-Length 0 or 5 for probe GET: current probe returns Ok(200) and recovers; after fix error/non-recovery and backs off.
- **归并原因**：Same recovery probe accepts any 200 body length instead of 16 bytes.

### C023 [CONFIRMED] [low] Segment GET path never clears destination slots on validation failure, timeout, cancellation, or deadline
- **原始/归并来源**：claims B1a-C23, B1b-C22；raw findings R02-F6, R04-F9
- **原始 claim**：fetch_segment_span passes slot_mut slices directly into RangeRowTarget and perform_range writes them before per-row xxh3/MAC/length verification. Failure, cancellation, or deadline paths leave those bytes in the slot; only legacy fetch_one_inner and v2 fetch_row use SlotClearOnFailure. ALSO: fetch_segment_span streams into raw slot slices via get_range_into and on timeout/error/non-200 or per-row length/xxh3/mac failure returns failure without zeroing target slots; SlotClearOnFailure was added only to fetch_one and fetch_row.
- **审核事实**：fetch_segment_span passes raw slot_mut slices into RangeRowTarget; perform_range streams directly into row.dst before engine-side xxh3/MAC checks. No SlotClearOnFailure guard exists in the segment path; FAIL_CORRUPT/FAIL_TRANSIENT/FAIL_CANCELLED rows and dropped (cancelled) futures leave bytes in slots.
- **更正/准确表述**：Segment GET (fetch_segment_span) never zeroes destination slots after bytes were written, on xxh3/MAC mismatch, non-200/206, timeout, deadline or cancellation; SlotClearOnFailure is used only in legacy fetch_one_inner and v2 fetch_row.
- **核实证据**：crates/kvs3-engine/src/get.rs:1012-1017 (slot_mut->RangeRowTarget), :1165-1167 (get_range_into), :1184-1191 (post-OK deadline), :1194-1222 (per-row FAIL_CORRUPT, no clear), :1256-1310 (non-OK/timeout); crates/kvs3-common/src/s3/http1.rs:1228-1233 (read_into row.dst); SlotClearOnFailure only at get.rs:579 and read_exec.rs:1394.
- **审核备注**：Verified by grep for SlotClearOnFailure/fill(0)/slot_mut at HEAD. Scope note: segment reads are opt-in; segment_reads_enabled requires io.segment_max_chunks>=2 (get.rs:905-907), default is 0 (config.rs:68). Pre-write failure paths write nothing; only post-write paths are affected.
- **影响**：Segment reads violate the failed-GET slot-zeroing invariant: partially written, corrupt, or even validated-but-cancelled rows remain in vLLM primary slots while completion reports failure/cancellation. | A failed/corrupt GET can leave attacker-controlled/partial bytes in the vLLM primary slot even when the row is not reported OK, violating the zeroed-on-failure invariant and risking stale data on reuse/inspection.
- **建议修复**：Guard every segment target with SlotClearOnFailure or explicit zeroing on all non-OK outcomes including drop/cancellation, keeping only FAIL_OK rows intact. | Clear every target row's slot unless verified OK, using per-row clear guards or zeroing all targets on every failure/timeout/cancellation; add partial-body/timeout and xxh3/mac mismatch tests.
- **初检方式**：Sentinel-filled slots with segment responses that mismatch xxh3 or time out: assert failed rows are zero; current leaves response bytes. | With segment_max_chunks>=2 inject a timeout after partial range body and a bad xxh3 row; assert failures returned and all target slot buffers are zero.
- **归并原因**：Same segment GET failure paths leave unvalidated bytes in destination slots.

### C024 [PARTIAL] [medium] Legacy error classification contradicts R5: MAC mismatch reported corrupt and non-5xx errors feed breaker
- **原始/归并来源**：claims B1a-C24；raw findings R02-F7
- **原始 claim**：Legacy fetch_one_inner maps VerifyHeader(mac) to FAIL_CORRUPT and reports absent key as corrupt, while R5 and v2 map MAC failures to LOCAL with per-key cooldown and no corrupt report. Legacy also records breaker errors for connect, timeout, 403/404, protocol, length, and all non-200 statuses, not only final 5xx/408/429.
- **审核事实**：Core is true: legacy maps VerifyHeader(mac) to FAIL_CORRUPT and queue_corrupt, and records breaker errors for timeout, connect/other Err, protocol/length errors, 401/403 and every non-200 status. Two details are overstated: 404 NoSuchKey does NOT record a breaker error (only non-NoSuchKey 404s), and v2 applies no per-key cooldown for 'mac' (only 'parent').
- **更正/准确表述**：Legacy fetch_one_inner treats MAC mismatch as CORRUPT with corrupt report and feeds the breaker with timeout/connect/protocol/401/403/non-NoSuchKey-404/other non-200 errors; v2 maps 'mac' to LOCAL without corrupt report (no cooldown), and records breaker errors only for 408/429/5xx.
- **核实证据**：crates/kvs3-engine/src/get.rs:700-753 (Err arms, VerifyHeader->mark_absent_raw_key(corrupt=true)+FAIL_CORRUPT at 733-741), :756-768 (NoSuchKey 404 -> FAIL_NOT_FOUND, no breaker), :774,795,810,824,840 (record_error); read_exec.rs:1325-1334 (v2 breaker only 408|429|5xx), :1341-1353 ('mac'->local, no cooldown); lib.rs:1940-1962 queue_corrupt; data-plane.md:956-958; R5_DEV_PLAN.md:427-436.
- **审核备注**：Verified by sed/grep at HEAD. Breaker opens at >=20 samples and >5% error rate for 30s (breaker.rs:170-190, config.rs:85-87). Legacy is the default read path (features.read_exec default 'v1', python/kvs3/features.py:103), so severity medium stands.
- **影响**：MAC rotation or mismatch can report healthy objects as corrupt and trigger verify/tombstone workflows; local transport or config failures can supply enough breaker errors to open the read breaker for 30 s, causing global read outage.
- **建议修复**：Share v2 row outcome classification: MAC failures return FAIL_LOCAL with key cooldown and no corrupt report; record breaker errors only for final 5xx/408/429 per DP-06.
- **初检方式**：Bad MAC yields FAIL_LOCAL and empty corrupt report; 20+ connect or 403/404 failures leave read breaker Closed. Current fails both.

### C025 [CONFIRMED] [medium] 401/403 credential refresh rebuilds S3Store/HttpClient/EndpointSet per key without single-flight
- **原始/归并来源**：claims B1a-C26, B2-C25；raw findings R02-F9, R06-F11
- **原始 claim**：refresh_s3_credentials calls build_s3, creating a new S3Store, HttpClient pool, and EndpointSet with prober, and replaces ctrl.s3 for every concurrent 401/403 with no single-flight or 5 s throttle. Old recovery tasks are not shut down, and the temp-bucket retry uses the stale pre-refresh s3 Arc. ALSO: S3Store stores immutable Credentials with no set_credentials/CredState; engine refresh_s3_credentials always calls build_s3, creating a new S3Store with fresh HttpClient pool and fresh EndpointSet (all endpoints Healthy) with no single-flight or >=5s cooldown, and every 401/403 call site invokes refresh directly.
- **审核事实**：S3Store holds immutable Credentials; refresh_s3_credentials unconditionally calls build_s3, which creates a new HttpClient pool, a new EndpointSet (all Healthy) with prober, and replaces ctrl.s3. Each 401/403 call site invokes it directly with only a per-request flag; no single-flight or 5s throttle. Legacy temp-bucket retry uses the pre-refresh s3 Arc. Shutdown is never called on the retired store's EndpointSet.
- **更正/准确表述**：Every 401/403 (GET legacy/v2, PUT) triggers a full S3Store/HttpClient/EndpointSet rebuild with credentials file reread, no coalescing; ejection state and pooled connections are discarded; a retired store's recovery task is never stopped (leaks only if an endpoint was Ejected at refresh time); legacy temp-bucket retry uses stale store.
- **核实证据**：crates/kvs3-engine/src/lib.rs:2764-2788 (build_s3 -> S3Store::with_http_config + install_endpoint_health), :2795-2805 (refresh, unconditional); crates/kvs3-common/src/s3/http1.rs:1626-1638 (creds immutable, comment 'credential reload builds a new store'), :1651-1660 (new HttpClient); call sites get.rs:623,675; put.rs:465,1007; read_exec.rs:1265; get.rs:647-660 (temp retry uses stale s3); endpoints.rs:275-278 shutdown has no caller for S3Store sets (only exec set at lib.rs:6854); data-plane.md:963, DP06-E7.
- **审核备注**：Verified by grep of refresh_s3_credentials callers and EndpointSet::shutdown callers at HEAD. No test covers DP06-E7/E10. Design explicitly requires single-flight with >=5s spacing and long-lived pool (data-plane.md:963). Severity medium: default-path behavior on every auth blip; churn plus loss of ejection state in endpoint_health=on mode.
- **影响**：On auth outages, concurrent keys reload credentials, replace pools, lose ejection state, and spawn duplicate or leaked recovery tasks; temp-bucket retry with old credentials adds a failed round trip and second refresh. | 403 burst triggers many independent credential file reads and S3Store rebuilds, resetting endpoint ejection state and discarding pooled connections; violates DP06-E7 (one reread, pool preserved) and amplifies auth incident into connection churn/failed healthy-endpoint state.
- **建议修复**：Keep S3Store/EndpointSet/pool long-lived and swap only an Arc<CredState> with single-flight and >=5 s throttle; pass refreshed store to temp retry; shutdown retired endpoint sets. | Implement long-lived S3Store with Arc<CredState>/set_credentials and generation, rotate sign_key with credentials, make engine refresh single-flight with >=5s cooldown, preserve EndpointSet/pool across credential changes.
- **初检方式**：Fire 32 concurrent 401/403 GETs: assert one credential reload, reused pool, and old recovery task exits; current shows N new stores. Temp retry uses old store. | Engine test with 100 concurrent 403 responses (stub returns 403 once) should observe one credential reload/rebuild and preserved endpoint/pool state; current rebuilds per caller.
- **归并原因**：Same credential refresh rebuilds S3Store, pool, and EndpointSet without single-flight.

### C026 [CONFIRMED] [high] Segment read fails open on empty row.mac with mac_key configured and trusts unvalidated seg placement
- **原始/归并来源**：claims B1a-C27；raw findings R02-F10
- **原始 claim**：fetch_segment_span skips MAC verification whenever row.mac is empty or mac_key is None, even if mac_key is configured; legacy validate_kv_headers is fail-closed. Segment row seg, offset, xxh3, and mac come from kvcat segmap without verifying seg belongs to the current namespace.
- **审核事实**：Verified at HEAD c207e92 by code reading. get.rs:1210-1218: mac_ok defaults true; with mac_key Some and row.mac empty the MAC block is skipped and the row gets FAIL_OK. Legacy validate_kv_headers (http1.rs:768-779) requires an exact MAC when mac_key is configured. get.rs builds SegRow directly from segmap entry seg/seg_off/xxh3/mac/durability; no seg-prefix or namespace check exists anywhere in get.rs. No test covers empty mac with key configured.
- **更正/准确表述**：fetch_segment_span skips MAC verification when row.mac is empty even if mac_key is configured, returning FAIL_OK; legacy validate_kv_headers is fail-closed. Segment rows take seg, seg_off, xxh3, mac and durability verbatim from kvcat /segmap with no check that seg lies under seg/{ns}/; only offset alignment/overlap are validated. Path reachable only when segment reads are enabled (segment_max_chunks>=2, http mode; default off).
- **核实证据**：crates/kvs3-engine/src/get.rs:1210-1218 fetch_segment_span mac block; get.rs:1500-1512 SegRow from SegMapEntry; get.rs:1385-1390 only e.seg.is_empty() check; get.rs:1166-1168 span.seg used as S3 key; crates/kvs3-common/src/s3/http1.rs:768-779 validate_kv_headers; crates/kvs3-kvcat/src/state.rs:2861 publish (no mac/prefix validation); get.rs:905-907 segment_reads_enabled; config.rs:68 default 0.
- **审核备注**：Cited line numbers accurate at HEAD; RC-94's own refs (get.rs:1042/1254, http1.rs:727) are stale. Nit: 'mac_key is None' skip is not fail-open since nothing is verifiable. Impact preconditions: segment reads on (non-default), mac_key configured (non-default), kvcat segment_v1_unsafe on, attacker holds data token. Not executed; tests/mod.rs:6282-6367 cover bad-mac/bad-xxh3 only, none assert empty-mac behavior.
- **影响**：A data-token holder can publish a segment row with empty MAC pointing at arbitrary bytes plus self-consistent xxh3; reader returns FAIL_OK and loads attacker-chosen bytes into a vLLM slot, bypassing MAC auth. Cross-namespace seg accepted.
- **建议修复**：Fail closed when mac_key is configured and row.mac is empty with local cooldown/count and no corrupt report; verify MAC over canonical fields and validate seg namespace prefix and offset bounds.
- **初检方式**：Segment test with configured mac_key and segmap mac="": assert row not FAIL_OK and slot invalid; current returns FAIL_OK. Also test seg outside seg/{ns}/.

### C027 [CONFIRMED] [low] Instance IAM omits s3:AbortMultipartUpload for RDMA PUT abort path
- **原始/归并来源**：claims B1b-C01；raw findings R03-F1
- **原始 claim**：RDMA multipart abort calls DELETE ?uploadId (s3:AbortMultipartUpload), but ci/keyspace.toml and deploy/iam/instance-policy.json grant no abort permission to the instance account.
- **审核事实**：Verified at HEAD c207e92: every cited file/line matches. policy_allows(instance-policy, s3:AbortMultipartUpload, row ARN) returns False; only GetObject/PutObject/ListBucket are granted. The engine passes the same instance-account S3Store to abort and HTTP fallback. mocks3 and LP-08 both expect 403 for engine abort. Only nuance: data-path safety is unaffected; impact is orphan uploads and unlogged 403s, bounded by the 1-day lifecycle rule.
- **更正/准确表述**：When rdma.mode=rdma, RDMA PUT decline/uncertain/complete-failure paths issue DELETE ?uploadId (s3:AbortMultipartUpload), but the generated instance policy (ci/keyspace.toml engine=[Get,Put] -> deploy/iam/instance-policy.json) omits that action, so under the least-privilege deployment every abort returns 403 and is silently discarded; orphaned uploads persist until the 1-day lifecycle rule. HTTP fallback correctness is unaffected.
- **核实证据**：put.rs:569-580 abort_best_effort -> s3.abort_multipart (577); call sites 669,699,716,725,750,764,779; same store passed at put.rs:945-947. http1.rs:2388-2399 DELETE ?uploadId. ci/keyspace.toml:13,23 engine=[Get,Put]. deploy/iam/instance-policy.json:25-35 Get/PutObject only. tests/iam/matrix.json:36-41 Abort=false. deploy/rustfs/iam-init.sh:364-371 attaches only this policy. bucket-init.sh:215 1-day rule. mocks3 api.rs:950-961 enforces s3:AbortMultipartUpload.
- **审核备注**：Line refs accurate; 5 of 7 abort call sites listed (also 725, 764). Impact overstated: abort result is discarded by design and the key is only created by CompleteMultipartUpload, so HTTP fallback stays safe; real cost is silent 403s (no log/metric) and orphan parts until lifecycle. RDMA is opt-in (config.rs:253). RustFS 1.1.0 policy crate defines s3:AbortMultipartUpload as a distinct action; exact HTTP authz path not traced. LP-08 asserts 403 but no passing artifact exists in proof/red. Severity: low, not medium.
- **影响**：Least-privilege RDMA upload declines/uncertain/4xx aborts return 403 and are ignored; incomplete uploads persist until 1-day lifecycle cleanup, defeating the documented abort+fallback safety path and leaking storage.
- **建议修复**：Grant s3:AbortMultipartUpload on engine/multipart keys in keyspace and regenerate policies/matrix, or disable RDMA multipart without permission; log/count non-2xx aborts.
- **初检方式**：Render instance policy, run an RDMA UploadPart decline/uncertain case against RustFS, assert abort DELETE returns 2xx and no incomplete multipart upload remains.

### C028 [CONFIRMED] [medium] Segment v1 PUT/delete permissions absent and 403 hidden as silent fallback
- **原始/归并来源**：claims B1b-C02；raw findings R03-F2
- **原始 claim**：Engine writes and best-effort deletes seg/... objects for segment packing, but seg-v1 grants no engine/kvcat permissions; segment 401/403 failures silently fall back to per-key PUTs without record_config_error.
- **审核事实**：All core assertions verified at HEAD c207e92. Engine PUTs seg/ objects (put.rs:450) and best-effort DeleteObjects (put.rs:535); seg-v1 has engine=[] (ci/keyspace.toml:151), rendered instance-policy.json has no seg/* or DeleteObject and tests/iam/matrix.json locks engine Put/Delete on seg-v1 as expected:false. Segment 401/403 arm (put.rs:459-473) never calls record_config_error (only per-key path put.rs:1078/1137). Fallback accounts orphan bytes unconditionally (put.rs:534). Nuance: 'silently' is slightly overstated: a log_raw line (put.rs:531) and put_seg_fallbacks metric exist; only config_error_count stays 0.
- **更正/准确表述**：Engine writes seg/* and issues best-effort DeleteObjects when segment packing is enabled, but seg-v1 grants no engine permissions (keyspace.toml engine=[]; rendered instance-policy.json lacks seg/* PutObject and any DeleteObject, and tests/iam/matrix.json asserts this). On segment 401/403 the engine logs and increments put_seg_fallbacks, counts orphan bytes for a never-created object, then falls back to per-key PUTs without record_config_error; startup probe (kv/_kvs3_probe) cannot detect it.
- **核实证据**：crates/kvs3-engine/src/put.rs:367 segment_object_key; :447 add_put_attempt; :450 current_s3.put(seg_key); :459-473 401/403 arm (no record_config_error); :531 log_raw; :533 inc_put_seg_fallback; :534 add_put_orphan_bytes(total_bytes); :535 delete_object_best_effort -> s3.delete_objects (:253-262); :1078/:1137 record_config_error (per-key only). ci/keyspace.toml:146-153 seg-v1 engine=[]/kvcat=[]. deploy/iam/instance-policy.json (47 lines, no seg/*, no DeleteObject); deploy/rustfs/iam-init.sh:8,138 default template. tests/iam/matrix.json engine Put/Delete seg-v1 expected:false. docs/install-deploy.md:291 ('不授权 seg/*'), :352 (segment opt-in, no IAM note). crates/kvs3-engine/src/lib.rs:3650-3662 probe PUT only kv/_kvs3_probe. crates/kvs3-engine/src/tests/mod.rs:5788 put_segment_500_falls_back_to_per_key_puts asserts put_attempts=3, attempt_bytes=32, put_physical_wa=2.0, orphan_bytes=16.
- **审核备注**：Non-grant is deliberate and documented (deploy/iam/README.md:33, deploy/README.md:22) yet inconsistent with shipped write path; fix must change ci/keyspace.toml and regenerate via ci/gen_iam.py plus matrix.json. No test covers segment 401/403 or config_error_count after fallback (only 500/timeout at mod.rs:5788/5852). Docs gap: install-deploy.md:352 omits features.segment_v1_unsafe=true required by python/kvs3/config.py:694-698. In production, credential refresh makes 2 segment attempts before fallback (attempt bytes ~3x). Severity medium: opt-in unsafe flag, lossless fallback, but feature is 100% ineffective under shipped least-privilege policy and invisible to config_error_count.
- **影响**：With documented opt-in, segment PUTs 403 and every job silently falls back; attempt/physical bytes double, orphan bytes are charged for a segment never created, and config_error_count stays 0, hiding misconfiguration.
- **建议修复**：Grant PutObject/DeleteObject on seg/* when segment_v1_unsafe is enabled and regenerate policies/matrix; call record_config_error on segment 4xx/403.
- **初检方式**：Run segment PUT with max_chunks=2 and unsafe flag under rendered policy; assert segment PUT 200, failed-segment delete 2xx, forced 403 increments config_errors and is not counted as orphan bytes.

### C029 [CONFIRMED] [medium] Claim TTL derives from put_timeout_ms, not expandable DP-14 job deadline
- **原始/归并来源**：claims B1b-C03；raw findings R03-F3
- **原始 claim**：Claim TTL is fixed to max(CLAIM_TTL_S, put_timeout_ms/1000+10), so default 20s timeout yields 60s even when write_partial_grant sets a job deadline up to 120s, violating DP-14 ttl_s=clamp(D+10,60,600).
- **审核事实**：Tried to refute via TTL refresh/extension, deadline-derived TTL, or alternate claim paths; none exist. claim_ttl_s at put.rs:1375 ignores job_deadline (captured 1367, used only for timeouts). Default put_timeout_ms=20000 yields max(60,30)=60. Partial-grant deadline clamps to [20,120]s. kvcat expires at now+ttl and frees keys for re-claim; publish skips on foreign live claim. DP-14 spec mandates ttl_s=clamp(D+10,60,600). All reviewer line refs accurate (lib.rs block ends 5585).
- **更正/准确表述**：Claim TTL is hard-derived as max(60, put_timeout_ms/1000+10) (=60s by default), not from the DP-14 job deadline D; when write_partial_grant is enabled and D>50s, ttl_s < D+10 as DP-14 requires. Rows still uploading past 60s can lose their claim to a competing writer whose claim then causes publish skip (state.rs:2868), while engine reports FAIL_OK/bytes_put and own_write. No test covers TTL-from-deadline.
- **核实证据**：put.rs:1375 claim_ttl_s; put.rs:1367 job_deadline (unused for TTL); put.rs:1487-1494,1701-1712 send claim_ttl_s; config.rs:13 CLAIM_TTL_S=60; config.rs:482 put_timeout_ms=20000; lib.rs:5569-5585 deadline clamp(20,120); data-plane.md:1563 ttl_s=clamp(D+10,60,600); claims.rs:74 exp_ms; claims.rs:243-257 expire-then-reclaim; claims.rs:551-557 conflict_owner; state.rs:2868 publish skip; put.rs:1589-1597,1640 FAIL_OK/own_write.
- **审核备注**：Gated: write_partial_grant defaults false (config.rs:425, features.py:112); claim_mode default sync (config.rs:97). Impact requires D>50s, actual upload >60s (window=max_inflight_puts, put.rs:1215), AND a competing writer claiming the same key after expiry; own expired claim does not block publish. Default sync mode publishes rows as they finish (put.rs:1226), so only late rows at risk. grep finds no claim extend/renew/heartbeat path in engine or kvcat.
- **影响**：Long partial-grant uploads lose the kvcat claim after 60s; another instance can claim the keys, the first publish is skipped due to conflict_owner, yet engine reports FAIL_OK/bytes_put and local own_write, leaving the S3 object uncatalogued until re-upload/reconcile.
- **建议修复**：Derive ttl_s from actual job deadline duration D as clamp(D+10,60,600), or pass deadline into run_put_job_inner; test a 120s partial-grant job sends ttl_s=130.
- **初检方式**：Engine test with write_partial_grant=true and ~120s deadline captures /claim ttl_s>=120; or simulate >60s and verify a second owner cannot claim during upload.

### C030 [CONFIRMED] [medium] Advisory claim mode not converted to sync under write_partial_grant; 1s timeout discards prefix
- **原始/归并来源**：claims B1b-C04；raw findings R03-F4
- **原始 claim**：With write_partial_grant=true and claim_mode=advisory, run_put_job_inner still takes the advisory branch: one 1s claim attempt, no retry, and with allow_unclaimed_writes=false discards uploaded rows and marks the whole job FAIL_SKIPPED, contrary to DP-14.
- **审核事实**：Verified at HEAD c207e92. run_put_job routes partial-grant jobs into run_put_job_inner with prepaid_budget, but the advisory branch is gated solely on claim_mode=="advisory" (put.rs:1465); no advisory-to-sync conversion or warn-once exists anywhere in the engine. The advisory claim is a single tokio::spawn with timeout min(remaining,1000ms) (put.rs:1479-1501) calling kvcat_client.rs:862 claim_with_trace, which issues one HTTP request with no internal retry. On None with allow_unclaimed_writes=false (default, config.rs:172) all rows become FAIL_SKIPPED/ok=false (put.rs:1542-1567) and cleanup_discarded_uploads deletes them counting put_orphan_bytes (put.rs:1620-1630). The sync path alone has DP-14 retry (put.rs:1692). data-plane.md:1553 requires advisory to run as sync under this path; DP14-E2 (data-plane.md:1615) has no test in either mode; the only partial-grant test (read_exec.rs:1082) uses sync.
- **更正/准确表述**：With write_partial_grant=true and claim_mode=advisory, run_put_job_inner takes the advisory branch (put.rs:1465) regardless of prepaid budget: one claim attempt capped at 1s with no retry (put.rs:1479-1501); with allow_unclaimed_writes=false (default) every row is marked FAIL_SKIPPED and uploaded objects are deleted as orphans (put.rs:1542-1567, 1620-1630). DP-14 (data-plane.md:1553) says advisory must execute as sync with a one-time warning under this path; this is unimplemented and untested.
- **核实证据**：crates/kvs3-engine/src/put.rs:1465 (advisory gate), :1479-1501 (single 1s claim), :1542-1567 (FAIL_SKIPPED/release all), :1620-1630 (cleanup_discarded_uploads), :1692 (sync-only retry); crates/kvs3-engine/src/kvcat_client.rs:862-897 (claim_with_trace, one request); crates/kvs3-engine/src/config.rs:96-98,172 (defaults sync/false); dev-docs/review_r5/design/data-plane.md:1553,1565-1575,1615 (DP-14, DP14-E2); crates/kvs3-engine/src/tests/read_exec.rs:1082 (partial-grant test uses sync).
- **审核备注**：Reviewer line numbers are accurate except orphan cleanup is at 1620-1630 (cited 1620-1631). Existing test mod.rs:3761 advisory_claim_failure_aborts_uploads_and_releases codifies the no-retry abort for advisory without partial grant; adding retry would not break it (server returns 500 on every attempt). Latent under defaults (claim_mode=sync, write_partial_grant=false; features.toml flip=R5.2), so medium severity is appropriate: real job loss on a transient >1s claim or 5xx, but only when an operator enables advisory mode together with the feature.
- **影响**：A transient >1s claim RPC or 5xx causes the engine to discard the entire budget-granted prefix after spending upload bandwidth, defeating DP-14's requirement that claim timeout must not drop the job.
- **建议修复**：Route advisory to the sync claim/retry path when write_partial_grant is enabled (with design warning), or add claim_retry before discarding uploads; add DP14-E2 tests for both modes.
- **初检方式**：Test claim_mode=advisory, write_partial_grant=true, 1.5s claim delay; assert claim retried and rows written/published instead of all FAIL_SKIPPED with orphan bytes.

### C031 [PARTIAL] [medium] DP-14 prefix-hole semantics missing: rows after busy/tombstoned/failed row still uploaded
- **原始/归并来源**：claims B1b-C05；raw findings R03-F5
- **原始 claim**：The sync partial-grant path lacks DP-14 hole tracking/batching: a Busy/Tombstoned claim fails without recording a hole and later granted keys, and later windows after a mid-prefix upload failure, still upload and publish contrary to stepped batches stopping at the first hole.
- **审核事实**：Sync path (put.rs:1802-1815) maps Busy/Tombstoned/Unknown to FAIL_SKIPPED and keeps pushing later Granted indices; perform_uploads (put.rs:1207-1245) launches every window regardless of earlier failures; no hole flag or store_truncated event exists. However DP-14 (data-plane.md:1543) explicitly says busy is NOT a hole (code 7, refund); only tombstoned and final upload failure are holes.
- **更正/准确表述**：With write_partial_grant=true, the sync path lacks DP-14 hole semantics: rows after a Tombstoned claim or a failed upload still upload and publish (design requires stopping at the first tombstoned/failed row, finishing already-started uploads). Busy correctly does not stop later rows. No store_truncated cause=hole event is emitted.
- **核实证据**：put.rs:1802-1815 (Busy|Tombstoned|Unknown => FAIL_SKIPPED, continue), :1834 upload_indices.push; perform_uploads put.rs:1207-1245 window refill; data-plane.md:1541-1543 (busy 不算洞; tombstoned/失败算洞), DP14-E4 at :1616 (claim cites 1529-1551/1550, wrong lines).
- **审核备注**：grep store_truncated: only python/kvs3/obslog.py:19,51 schema. Feature write_partial_grant default false (config.rs:425).
- **影响**：Later parentless chunks still consume S3/HTTP and create unconsumable catalog entries, adding orphan/GC load; no store_truncated cause=hole event; behavioral regression against DP-14 when partial grant is enabled.
- **建议修复**：Implement a stepped/batched loop or hole flag when building upload_indices/tasks, skip rows after the first hole (including tombstoned/failed uploads), emit store_truncated cause=hole, and add a DP14-E4 test.
- **初检方式**：Test rows 0..48 with row 40 failing or Tombstoned; assert no PUT/publish for rows >40 and refund equals unwritten rows.

### C032 [CONFIRMED] [low] Exact-overdraft job can skip all uploads because write_ready uses strict >
- **原始/归并来源**：claims B1b-C06；raw findings R03-F6
- **原始 claim**：try_take_write accepts jobs leaving write_tokens exactly -overdraft, while write_ready requires strict > -overdraft; upload_one/upload_segment_group recheck readiness, so an admitted job can skip all PUTs and return FAIL_SKIPPED.
- **审核事实**：try_take_write accepts when write_tokens-b >= -overdraft (budget.rs:440) leaving tokens == -overdraft; write_ready requires strict > (budget.rs:456) and write_ok_at also strict > (:468), so hot_ready path waits >=1ms too. upload_one/upload_segment_group recheck is_write_ready and return FAIL_SKIPPED; budget guard then refunds. Existing unit test already shows an admitted job at the boundary leaves write_ready false.
- **更正/准确表述**：A job admitted exactly at the overdraft boundary (float equality) performs no PUTs and returns FAIL_SKIPPED if the per-upload recheck runs within the same millisecond (no kvcat / fast claim); any elapsed ms refills tokens and hides it.
- **核实证据**：budget.rs:433-447 try_take_write (>=), :450-458 write_ready (>), :463-476 write_ok_at; put.rs:1431 take, :815-821 and :328-330 FAIL_SKIPPED; tests/budget.rs:102-105 `try_take_write(1000)` ok then `!write_ready(0)`.
- **审核备注**：Verified by reading; premise proven by existing test write_bucket_limits_and_allows_job_overdraft. Reachable only with write_partial_grant=false (default) and exact boundary; severity low.
- **影响**：A job explicitly admitted at the overdraft boundary performs no S3 PUT, returns all rows FAIL_SKIPPED and refunds tokens; timing-dependent with allow_unclaimed/fast claim, silently dropping writes.
- **建议修复**：Apply the same sub-row epsilon clamp in try_take_write as take_rows, or mark admitted jobs prepaid so upload rechecks cannot fail write_ready.
- **初检方式**：Unit test burst=8, static_rate=1, job_bytes=16, allow_unclaimed_writes=true, no kvcat, 2 rows; assert PUTs attempted and succeed, not FAIL_SKIPPED.

### C033 [CONFIRMED] [low] Prepaid partial-grant tokens leak when inner job exits early on closed/draining
- **原始/归并来源**：claims B1b-C07；raw findings R03-F7
- **原始 claim**：In write_partial_grant, take_rows prepays k*row bytes, but run_put_job_inner checks closed/draining and returns before constructing WriteBudgetGuard, leaking prepaid tokens when drain/close races in or panic precedes guard creation.
- **审核事实**：run_put_job checks closed/draining/is_write_ready, then take_rows prepays k*row tokens (put.rs:1293) and calls run_put_job_inner with Some(k*row). The inner early-return for closed/draining (put.rs:1388-1424) runs before WriteBudgetGuard::new (put.rs:1429-1431); only the WriteBytesGuard drops, so the prepaid tokens are never refunded. Nothing resets write_tokens on drain/close.
- **更正/准确表述**：If drain/close flips between the outer readiness check and the inner early check, k*row prepaid tokens taken by take_rows are never refunded (recovered only by time-based refill); no EXEC/accounting path returns them.
- **核实证据**：put.rs:1279-1293 outer check + take_rows; :1337-1343 truncation and Some(k*row); :1388-1424 early FAIL_CANCELLED return; :1427-1431 guard creation; WriteBudgetGuard Drop put.rs:73-87.
- **审核备注**：Code inspection; window is microseconds. Impact is temporary (refill restores) but accounting gap is real.
- **影响**：Routine drain weight-switch racing a partial-grant job permanently loses prepaid tokens, leaving a smaller write budget until refill and violating DP14-E5 zero accounting after drain/close.
- **建议修复**：Create WriteBudgetGuard or explicit refund around take_rows before calling run_put_job_inner, or move the closed/draining check after guard creation so early exit settles prepaid tokens.
- **初检方式**：Inject drain after take_rows before inner early check; assert available_write returns to pre-job level and write_budget_refunded_bytes equals k*row.

### C034 [CONFIRMED] [low] DP-14 shrinkable deadline double-counts current job's bytes
- **原始/归并来源**：claims B1b-C08；raw findings R03-F8
- **原始 claim**：submit_put_items increments inflight_write_bytes by job_bytes before computing the deadline, then computes 3*(inflight_write_bytes+job_bytes)/rate, double-counting current job bytes relative to design ahead+job_bytes.
- **审核事实**：submit_put_items adds job_bytes to inflight_write_bytes (lib.rs:5565) and then reads inflight_write_bytes as `ahead` and adds job_bytes again (lib.rs:5574-5583), so a lone job gets 3*(2*job)/rate: 128x20MiB at 125MB/s -> ~129s clamped to 120s instead of ~64s. Rate is the grant/write_rate floor 50MB/s (no PutMeter), as the claim implies.
- **更正/准确表述**：DP-14 deadline double-counts the submitting job's bytes (ahead already includes this job), yielding up to 2x the designed D for single large jobs.
- **核实证据**：lib.rs:5565 inflight_write_bytes.saturating_add(job_bytes); lib.rs:5572-5583 `(b.inflight_write_bytes, rate)` and `3.0*(ahead+job_bytes)/rate` clamp(20,120); design data-plane.md:1524-1532.
- **审核备注**：Only active when feat.write_partial_grant=true (default false). Arithmetic verified.
- **影响**：Deadlines are up to ~2x designed for single large jobs, holding inflight/pending slots and pooled connections longer, weakening DP-14 bound and increasing vLLM primary slot memory pressure.
- **建议修复**：Compute ahead as inflight_write_bytes minus this job's bytes, or compute the deadline before incrementing, then use ahead+job_bytes.
- **初检方式**：Unit test with single known job/rate asserts deadline-now equals clamp(3*job_bytes/rate,20,120), not 6*job_bytes/rate.

### C035 [CONFIRMED] [low] note_put_congestion can increase PUT permit limit from 1 to 2
- **原始/归并来源**：claims B1b-C09；raw findings R03-F9
- **原始 claim**：On 503/429, note_put_congestion computes next=max(floor(cur*0.7), min(2,local)); with current permit limit 1 and local>=2 this rises to 2 instead of shrinking.
- **审核事实**：note_put_congestion computes cur=put_gate.limit().min(local) and next=floor(cur*0.7).max(min(2,local)); with cur=1 and local>=2 next=2 and set_limit(2) raises the cap on a 503/429. The gate limit can legitimately be 1 because heartbeat sets it to server put_permits.min(local) (lib.rs:4332).
- **更正/准确表述**：On 503/429 with a server-granted PUT permit of 1, note_put_congestion raises the permit limit to 2 instead of shrinking (floor of 2 is not clamped to cur).
- **核实证据**：lib.rs:1448-1465 (cur at :1458, next :1459, set_limit :1464); put_gate.set_limit(p.min(local_put)) lib.rs:4331-4335; callers put.rs:480, :1022.
- **审核备注**：Pure arithmetic verification: floor(1*0.7)=0 -> max(2)=2.
- **影响**：An instance throttled to one PUT permit doubles permits on the 503/429 that should back off, potentially exceeding fleet PUT cap and worsening overload; violates AV-11 shrink behavior.
- **建议修复**：Cap result at cur, e.g. ((cur*7)/10).max(2.min(local)).min(cur); add unit test limit=1/local=2.
- **初检方式**：Test put_gate limit 1/local=2: note_put_congestion leaves limit 1; limit 4 yields >=2 and <4.

### C036 [CONFIRMED] [medium] DP-14 busy/unclaimed/claim_retries/put_rate metrics and store_truncated logs missing
- **原始/归并来源**：claims B1b-C10；raw findings R03-F10
- **原始 claim**：EngineMetrics defines write_rows_busy/write_rows_unclaimed with match arms, but no code increments them; claim_retries, put_rate_bytes_per_s and store_truncated logs are absent despite DP-14 requiring them.
- **审核事实**：EngineMetrics defines write_rows_busy/unclaimed with match arms, but every call site passes only "budget" or "exists"; Busy/Tombstoned/Unknown and claim-failed paths never label rows busy/unclaimed. grep finds no claim_retries or put_rate_bytes_per_s anywhere, and store_truncated appears only in python/kvs3/obslog.py's event schema, never emitted.
- **更正/准确表述**：write_rows_total{busy,unclaimed} are never incremented, claim_retries/put_rate_bytes_per_s counters do not exist, and no store_truncated event is emitted, contrary to DP-14 metrics/log spec.
- **核实证据**：metrics.rs:56-57 fields, :297-298 arms; write_rows call sites: lib.rs:643 (note_put result labels), :5561; put.rs:1320,1347,1439 (budget), :1524,1606,1799,1830 (exists); put.rs:1802-1815 and :1733-1766 no busy/unclaimed label; obslog.py:19,51.
- **审核备注**：grep -rn 'claim_retries\|put_rate_bytes_per_s\|store_truncated' crates python deploy ci -> only obslog.py schema + metrics.rs fields + a test asserting busy==0.
- **影响**：Operators cannot observe claim contention/retries or distinguish claim failure from budget truncation; gauges always 0 and DP-14 KPI evidence incomplete.
- **建议修复**：Increment write_rows busy/unclaimed on those paths, add claim_retries and put_rate_bytes_per_s counters, emit event=store_truncated logs, and add metric assertions in tests.
- **初检方式**：Engine tests returning busy/tombstoned and a claim timeout with allow_unclaimed_writes assert nonzero busy/unclaimed and stats contain claim_retries/put_rate_bytes_per_s.

### C037 [CONFIRMED] [low] Sync claim retry ignores Retry-After and retries non-retryable errors with fixed backoff
- **原始/归并来源**：claims B1b-C11；raw findings R03-F11
- **原始 claim**：The sync claim retry loop sleeps fixed 200ms and retries any error including 4xx/connect; kvcat_client still returns String errors, so DP-14/CP-07 error classification and 503 Retry-After waits are not implemented.
- **审核事实**：Sync claim loop iterates [(1000ms,Some(200ms)),(2000ms,None)] and handles Ok(Err(_))|Err(_) identically: sleep fixed 200ms and retry, so 4xx/connect errors are retried and 503 Retry-After is ignored. kvcat_client::claim_with_trace returns Result<_, String> (status folded into a string), so classification is impossible.
- **更正/准确表述**：Sync claim retry uses a fixed 200ms backoff for every error type (including 4xx/connect) and ignores Retry-After; KvcatError from DP-14 is not implemented.
- **核实证据**：put.rs:1692-1730 loop (:1721 Ok(Err(_))|Err(_) arm); kvcat_client.rs:862-894 -> Result<Vec<ClaimStatus>,String>, `claim status {status}` string; design data-plane.md:1531-1557 claim_retry, DP14-E2 :1614.
- **审核备注**：Code inspection.
- **影响**：400/403 misconfiguration wastes a duplicate claim and 200ms per job; 503 overload retries too early instead of honoring Retry-After, adding load; no DP14-E2 test.
- **建议修复**：Introduce typed KvcatError or surface status/Retry-After; break immediately on connect/4xx; clamp/jitter 503 Retry-After 200-2000ms; add DP14-E2 test.
- **初检方式**：Claim server returns 503 Retry-After:1 then granted: assert ~0.8-1.2s spacing between attempts; 400 returns after one attempt with no retry.

### C038 [CONFIRMED] [low] Partial-grant suffix reports invalid keys as FAIL_SKIPPED instead of FAIL_LOCAL
- **原始/归并来源**：claims B1b-C12；raw findings R03-F12
- **原始 claim**：When write_partial_grant truncates k>0 rows, suffix rows are all emitted as FAIL_SKIPPED even if their offload key is unparseable, unlike k==0 and non-partial budget-denied paths mapping invalid keys to FAIL_LOCAL.
- **审核事实**：In the k>0 partial-grant path the suffix is extended with FAIL_SKIPPED unconditionally (put.rs:1344-1345) with no key validity check, whereas the k==0 path (put.rs:1313-1318) and the non-partial budget-denied/early paths (put.rs:1432-1436, :1397-1401) map unparseable keys to FAIL_LOCAL.
- **更正/准确表述**：Partial-grant suffix rows (k..n) are always reported FAIL_SKIPPED even when their offload key is invalid; other budget-denied paths report FAIL_LOCAL for such keys.
- **核实证据**：put.rs:1343-1346 repeat_n(FAIL_SKIPPED, n-k); put.rs:1312-1319 key_id_string None => FAIL_LOCAL; put.rs:1431-1437; lib.rs:809-811 typed_put_meta_item contract.
- **审核备注**：Code inspection; requires write_partial_grant=true plus a job mixing valid and invalid keys.
- **影响**：Callers/metrics see invalid keys as budget skips not local/protocol errors; suffix FAIL_LOCAL rows never counted in write_rows_error; completion semantics depend on grant size.
- **建议修复**：Inspect job.keys[k..] and map key_id_string None to FAIL_LOCAL before extending failures, matching k==0/non-partial paths; add invalid-key suffix test.
- **初检方式**：Partial grant k=2 of 4 keys where index 3 is invalid; assert failures include FAIL_LOCAL and write_rows_error incremented.

### C039 [PARTIAL] [low] DP-14 test coverage is happy-path only, letting defects pass CI green
- **原始/归并来源**：claims B1b-C13；raw findings R03-F13
- **原始 claim**：The only DP-14 engine test covers a happy-path 100-row prefix; there are no engine tests for DP14-E1/E2/E4/E5 (retry/Retry-After, hole stop, refund, drain/close accounting) or busy/unclaimed/claim TTL assertions.
- **审核事实**：Only one engine test enables write_partial_grant (read_exec.rs:1112): 128 rows, 100 written as a prefix, rest SKIPPED. That is the DP14-E1 scenario despite being named dp14_u2. No tests cover E2 (claim retry/Retry-After), E4 (hole stop), E5 (drain/close accounting) or sync-path busy. However busy/tombstoned/unclaimed behaviour is tested in advisory mode (mod.rs:990, 3877, 7090, 7171, 3970).
- **更正/准确表述**：DP-14 coverage under write_partial_grant is happy-path only (E1 scenario, misnamed dp14_u2); E2/E4/E5 and sync-path busy/hole/refund are untested. Busy/unclaimed mapping is tested only for the advisory claim mode.
- **核实证据**：tests/read_exec.rs:1082-1136 dp14_u2_partial_grant_writes_longest_prefix; ci/test-manifest/rust-test.txt:287; advisory tests tests/mod.rs:3871-3880, :7082-7100, :3966-3970.
- **审核备注**：grep write_partial_grant in tests -> single hit; grep '"busy"' in tests -> advisory-mode tests only.
- **影响**：CI cannot detect token leak, advisory+partial discard, hole continuation, deadline preflight, congested permit increase or missing metrics; handoff coverage claim overstated.
- **建议修复**：Add deterministic tests for DP14-E1 partial grant/refund/suffix cleanup, E2 claim timeout/503 Retry-After, E4 hole stop, E5 drain/close zero accounting, advisory+partial and metric assertions.
- **初检方式**：Run cargo test -p kvs3-engine with added tests; each should fail on current HEAD per corresponding findings.

### C040 [CONFIRMED] [medium] Readiness bitmap race in set_block_bit and direct block-bit writers bypass hot bits
- **原始/归并来源**：claims B1b-C14；raw findings R04-F1
- **原始 claim**：With hot_ready=true, concurrent set_block_bit calls do fetch_or/and on block then separately update HOT_MISS_ONLY, allowing interleaving to leave block!=0 while hot reports readable; direct block/write_block writers bypass hot bits.
- **审核事实**：set_block_bit updates block via fetch_or/and and then separately updates HOT_MISS_ONLY based on its own stale view (lib.rs:1564-1579); a clear of the last bit interleaved with a set of another bit can leave block!=0 with MISS_ONLY cleared, and is_read_ready (hot path) then reports ready. Direct writers (register/409/temp-bucket paths) touch block/write_block without updating hot; only the 1s timer_loop refresh_hot repairs them. Only relevant when hot_ready=true (default false).
- **更正/准确表述**：With hot_ready=true, set_block_bit's two-step atomic update can leave block!=0 while hot lacks MISS_ONLY, and direct block/write_block writers bypass hot bits; design requires a single small lock.
- **核实证据**：lib.rs:1564-1579 set_block_bit; is_read_ready hot path :2161-2166; direct writers lib.rs:2997-3000, :3047, :3015-3028, :3134-3136, :3153-3156; timer_loop refresh_hot :4942; design data-plane.md:1638-1643; test tests/read_exec.rs:867-946 single-threaded with refresh_hot each step.
- **审核备注**：Code inspection; race is the exact interleaving the design warns about. Severity limited by feature flag default off.
- **影响**：is_read_ready/is_write_ready and admission_probe can report ready while a block reason is set (fingerprint/weights mismatch, fenced, descriptor rejection), serving blocked state; cleared refresh can stay MISS-only until timer tick.
- **建议修复**：Serialize block+hot updates under a small lock (or single authoritative lock as designed), route all writers through set_block_bit, update HOT bits atomically; add DP15-L2 loom including no-lock negative.
- **初检方式**：Loom/TSan test concurrently clearing one block bit and setting another with hot_ready=true asserts !is_read_ready when block!=0; hot_ready test register paths without refresh_hot.

### C041 [CONFIRMED] [medium] Poisoned locks never enter FAILED and AV-06 test asserts opposite
- **原始/归并来源**：claims B1b-C15；raw findings R04-F2
- **原始 claim**：All engine lock poison sites call note_poison() then continue with the inner value, but none call EngineInner::fail()/set EXEC_FAILED; the test asserts read_ready remains true after poisoning control.
- **审核事实**：note_poison only increments POISONED_TOTAL (lock.rs:14-16) and every engine poison site continues with into_inner(); EngineInner::fail() is called only from the FFI guard (lib.rs:5384, 5403) and supervise give_up (lib.rs:3545). The AV-06 test asserts read_ready() stays true after poisoning the control lock (read_exec.rs:833-841), contrary to the design requiring FAILED.
- **更正/准确表述**：Lock poisoning never enters EXEC_FAILED; the engine keeps serving with possibly half-updated state, and the AV-06 test codifies the wrong behaviour.
- **核实证据**：kvs3-sync/src/lock.rs:14-27 note_poison/lock_or_recover; lib.rs:1268-1272 fail(); callers lib.rs:5384,5403,3545; POISONED_TOTAL only read in stats lib.rs:2579; tests/read_exec.rs:832-841 assert!(engine2.read_ready()); design data-plane.md:1391-1393.
- **审核备注**：grep POISONED_TOTAL/fail callers. Severity: FFI-thread panics still reach FAILED via guard; only background-task panics leave poison without FAILED.
- **影响**：A panic holding a mutex can leave multi-step control/queue/presence/budget state half-updated while the engine keeps serving instead of degrading MISS-only, violating AV-06/KPI-47 and risking corrupt state; test codifies wrong behavior.
- **建议修复**：On poison recovery mark engine FAILED (EXEC_FAILED, ready=false, engine_failed log, refresh hot) or use a poison type invoking fail; count get_mut/into_inner consistently; update av06 test to assert !read_ready/EXEC_FAILED.
- **初检方式**：Poison control/queue/budget then call read_ready/write_ready/submit_get; assert EXEC_FAILED set, ready=false, no Python exception, MISS/LOCAL completion.

### C042 [CONFIRMED] [high] Default v1 submit paths ignore closed/draining/FAILED; post-close submits hang, FAILED code wrong
- **原始/归并来源**：claims B1b-C16；raw findings R04-F3
- **原始 claim**：Default v1 enqueue_get/submit_put_items never check closed/draining/EXEC_FAILED, and dispatcher gates reads only on read_breaker_closed: post-panic jobs execute, post-close/drain jobs are stranded without completion, and v2 FAILED maps to FAIL_CANCELLED(4) not FAIL_LOCAL(5).
- **审核事实**：enqueue_get (v1 queue) and submit_put_items never check closed/draining/EXEC_FAILED; CompletionDebt is paid on enqueue, so a job never dispatched yields no completion. Dispatcher gates reads only on read_breaker_closed, so queued v1 reads still execute after EXEC_FAILED (get.rs checks closed/draining/breaker only). Reproduced: after close(), v1 GET/PUT and v2 PUT return Ok with no completion after 1s; v2 GET completes with code 4 (design says 5).
- **更正/准确表述**：Default v1 submits after close are stranded with no completion; after EXEC_FAILED queued v1 reads still execute; v2 maps CLOSED/DRAIN/FAILED to FAIL_CANCELLED(4) rather than the designed FAIL_LOCAL(5).
- **核实证据**：lib.rs:5429-5520 enqueue_get, :5526-5637 submit_put_items (no state check); CompletionDebt Drop lib.rs:597-620; dispatcher_loop lib.rs:5147-5196 + select_next_job :5092-5120; read_exec.rs:689-692 FAIL_CANCELLED; get.rs:315-322.
- **审核备注**：Ran Python against dist/r5 wheel (commit 7888cbd; submit/dispatch code unchanged at HEAD): post-close submit -> poll() == [] for v1 GET/PUT and v2 PUT; v2 GET -> failures [4].
- **影响**：After FFI panic default v1 reads still write slots/succeed; after close or drain submit returns Ok with no completion, causing vLLM timeout; writes leave pending marks; v1/v2 contract inconsistent.
- **建议修复**：Add an admission check at the top of enqueue_get/submit_put_items for closed/draining/EXEC, push one contract completion without touching budget/queue; honor EXEC_FAILED/readiness in dispatcher/v1; include queued jobs in drain; map EXEC_FAILED to FAIL_LOCAL.
- **初检方式**：Set EXEC_FAILED via guard panic, submit v1/v2 GET/PUT assert one completion codes 5/7 and no slot writes; close/drain then submit asserts immediate completion; drain(false) with queued v1.

### C043 [CONFIRMED] [high] start/close lifecycle lock held across allow_threads: GIL deadlock and start/close race
- **原始/归并来源**：claims B1b-C17；raw findings R04-F4
- **原始 claim**：start/close acquire the lifecycle mutex while holding the GIL then call py.allow_threads, so concurrent start/close deadlocks; start's closed check precedes the lock, allowing start on a closed engine, and duplicate start ignores region conflicts.
- **审核事实**：start() and close() acquire the lifecycle Mutex while holding the GIL and keep it across py.allow_threads; the thread finishing allow_threads must re-acquire the GIL while the other thread holds the GIL and blocks on the mutex. Reproduced: concurrent start/close on one Engine deadlocks (both threads stuck >8s), while 50 sequential start/close cycles finish in 0.01s. Duplicate start with a different region/rows returns Ok.
- **更正/准确表述**：Holding the lifecycle mutex across py.allow_threads in start/close deadlocks against any concurrent start/close call holding the GIL; the closed check precedes the lock, and duplicate start ignores region/rows mismatches.
- **核实证据**：lib.rs:5819-5821 closed check, :5833-5837 lifecycle.lock, :5838 allow_threads, :5839-5841 duplicate-start Ok, :5951-5955; close :6757-6765 lock then allow_threads, closed.swap :6766; drop(lifecycle) :6777/:5857.
- **审核备注**：Python repro via dist/r5 wheel (built at 7888cbd; start/close unchanged at HEAD per git diff): threads blocked in eng.start()/eng.close(), faulthandler timeout at 8s; sequential 50 cycles OK; eng.start(buf2, 8) after start(buf,16) returned without error.
- **影响**：Concurrent start/close or start/start can hard-deadlock; close racing start can be ignored, leaking runtime/threads and returning Ok on a closed engine; different-region duplicate start is accepted with inconsistent layout.
- **建议修复**：Use a lifecycle state machine under a mutex acquired inside allow_threads, revalidate closed/started, reject region conflicts with ValueError, make close transition once with complete cleanup; add AV06-E4 stress test.
- **初检方式**：Python multi-thread alternating start/close with slow startup asserts no hang and stable thread/fd counts; start twice with different region_len asserts ValueError.

### C044 [CONFIRMED] [medium] Engine has no Drop implementation; prefault/RDMA lifetime unbounded on destruction
- **原始/归并来源**：claims B1b-C18；raw findings R04-F5
- **原始 claim**：Engine has no Drop impl; dropping a live Engine without close detaches the prefault std::thread and drops the tokio Runtime without bounded shutdown/RDMA isolation, while prefault holds Arc<SlotRegion> with a raw vLLM pointer.
- **审核事实**：Engine has no Drop impl (only CompletionDebt/RowLease do). Dropping a started Engine without close() drops the tokio runtime (IO threads vanish) but leaves the kvs3-prefault std::thread running with its Arc<SlotRegion> raw pointer: observed still alive 2.5s after drop; prefault_stop is only set in close(). Design mandates a bounded Drop for Engine.
- **更正/准确表述**：Engine lacks the designed Drop: direct destruction leaves the prefault thread alive on the vLLM buffer and tears down the runtime without the specified bounded shutdown/RDMA isolation handling.
- **核实证据**：lib.rs:5363-5370 struct Engine (no impl Drop anywhere in lib.rs/slots.rs/read_exec.rs); prefault_handle lib.rs:1254, spawn :5912-5929; stop/join only in close lib.rs:6840-6851; slots.rs:27-47 SlotRegion base *mut u8, :356-371 spawn_prefault; design data-plane.md:1468.
- **审核备注**：Python repro (wheel from 7888cbd, unchanged code): after `del eng`, drop took 3ms, kvs3-io threads 0, kvs3-prefault threads still 1 after 2.5s. prefault feature default false; python shutdown() calls close(), hence medium.
- **影响**：Direct destruction (GC, shutdown exception, test teardown) leaves the prefault thread using a vLLM buffer after primary release (use-after-free/crash) and drops the runtime without waiting for IO threads touching slots.
- **建议修复**：Implement Engine Drop: mark closed, stop/join prefault, end active jobs, wait/leak RDMA isolation as required, clear slots, bounded runtime shutdown_timeout; never shutdown_background for live IO; add ASan tests.
- **初检方式**：Under ASan with prefault+RDMA, drop Engine during active reads and release the view; assert bounded return, no sanitizer report, prefault exits.

### C045 [CONFIRMED] [medium] start() failure path leaks prefault/executor state and can panic uncaught
- **原始/归并来源**：claims B1b-C19；raw findings R04-F6
- **原始 claim**：When start's startup_probe='fail' initial_init fails after spawning prefault/executor/dispatcher, error path clears slot_region/rdma/rt_handle and calls shutdown_background() but never stops/joins prefault_handle or resets exec/slots; retry overwrites handle; spawn_prefault uses expect inside unguarded start.
- **审核事实**：With startup_probe='fail', start spawns executor/prefault/dispatcher before initial_init; on failure it clears rt_handle/slot_region/rdma and shutdown_background() but never sets prefault_stop or joins prefault_handle. Reproduced: each failed start (prefault=true) leaves another live kvs3-prefault thread (1, 2, 3 after three attempts) until close(). spawn_prefault uses .expect and start() is not wrapped in guard().
- **更正/准确表述**：A failed start() leaks the prefault thread (and leaves exec/executor state) and a retry spawns another; only close() stops them.
- **核实证据**：lib.rs:5912-5929 spawn executor/prefault/dispatcher; :5931-5946 failure path (no prefault_stop/join); :5926 prefault_handle overwritten on retry; slots.rs:361-370 `.expect("spawn prefault thread")`; design data-plane.md:1434-1436 (undo) / AV06-E5 :1502.
- **审核备注**：Python repro with dist/r5 wheel (start unchanged at HEAD): startup_probe='fail', features.prefault=true; three failed starts -> prefault thread count 1,2,3; close() -> 0. Lane-overlap part of the claim is speculative (shutdown_background drops tasks).
- **影响**：A failed start leaves prefault live on the old raw region; freeing the view or retrying start causes use-after-free and a second prefault thread; abandoned old-runtime lanes/dispatcher can overlap the retry's executor.
- **建议修复**：Implement start undo: stop/join prefault on any failure (or spawn after init commits), reset exec slots/bits/active and wait for spawned tasks/runtime shutdown, clear fields, guard FFI spawn_prefault failure.
- **初检方式**：Force initial_init failure with prefault=true, release/replace buffer and retry start; assert old prefault joined, only one thread exists, no ASan report.

### C046 [CONFIRMED] [medium] Engine FAILED state incomplete: ready stays 1, hot bits unrefreshed, live jobs not wound up
- **原始/归并来源**：claims B1b-C20；raw findings R04-F7
- **原始 claim**：EngineInner::fail() only logs, counts a panic under 'ffi', sets EXEC_FAILED and increments config_error; it does not set ready=false, refresh the hot bitmap, or end/halt live read jobs, so stats ready stays 1 after FAILED/close.
- **审核事实**：fail() (lib.rs:1268-1272) only note_panic("ffi"), sets EXEC_FAILED, metrics.config_error(), logs engine_failed. No ready.store(false), no refresh_hot(), no exec.end_all(). stats_map 'ready' reads self.ready (2646-2648), stays 1 after FAILED and after close (close never clears ready). hot bitmap is refreshed only by timer_loop every 1s (4887-4942); with features.hot_ready=true read_ready stays true <=1s after FAILED; default false (config.rs:426) so slow path (2120-2131) returns false immediately.
- **更正/准确表述**：EngineInner::fail() sets EXEC_FAILED and logs but does not clear ready, refresh hot, or end live jobs; stats.ready stays 1 after FAILED/close; hot_ready probes stale up to ~1s when features.hot_ready=true (default false).
- **核实证据**：crates/kvs3-engine/src/lib.rs:1268-1272 fail(); 2042-2112 refresh_hot; 2120-2131 is_read_ready_slow; 2162-2166 hot read; 2646-2648 stats ready; 4887-4942 timer_loop; 6754-6884 close(); dev-docs/review_r5/design/data-plane.md:1393.
- **审核备注**：grep refresh_hot: 3334,4942,6674,6702,6727,6864 — 6864 IS inside close(), so close does refresh hot (claim's evidence string wrong there); fail() does not. EXEC_FAILED only stops issuing new rows (read_exec.rs:33,635,689); live jobs run to deadline.
- **影响**：Metrics report ready=1 after a panic or close; hot_ready probes stay true up to ~1s; in-flight v2 jobs continue until their hard deadline (up to 50s).
- **建议修复**：In fail(): store ready=false, set EXEC_FAILED, call exec.end_all per policy and refresh_hot(); close also sets ready=false and refreshes so loops observe FAILED/closed.
- **初检方式**：Trigger guard panic and close with hot_ready true/false; immediately assert read_ready/write_ready false, stats ready==0, active v2 jobs finish promptly.

### C047 [CONFIRMED] [high] In-flight publish/release batches lost on cancellation; close only flushes one batch
- **原始/归并来源**：claims B1b-C21；raw findings R04-F8
- **原始 claim**：flush_pending_publishes removes batches with take_all/load before awaiting publish_ack and lacks a Drop guard to requeue on cancellation; close wraps one bounded flush then shuts the runtime, losing up to 32/500 uploaded objects and release keys.
- **审核事实**：flush_pending_publishes take_all()s pending publishes, keeps unmatched via load(keep), and holds matched objs in a plain Vec while awaiting publish_ack (<=2s) (lib.rs:4667-4703); requeue only on returned failure (4711-4746). Releases use mem::take (4754-4777). No Drop guard: dropping the future loses the taken batch uncounted. close() runs one timeout(1s, flush) (6805-6811) then shutdown_timeout(2s) (6872-6874); leftovers only logged (6812-6826). Design data-plane.md:1461: loop until empty/5s.
- **更正/准确表述**：Taken publish/release batches are not requeued on cancellation; close flushes once with a 1s timeout (< 2s RPC timeout) then shuts the runtime down, so up to 32/500 uploaded-but-unpublished objects plus release keys can be lost silently.
- **核实证据**：crates/kvs3-engine/src/lib.rs:4667-4710 take_all/load + await publish_ack; 4711-4746 requeue on failure only; 4754-4777 releases; 6805-6826 close flush; 6872-6874 shutdown_timeout; constants 260-261.
- **审核备注**：Code reading only (no fault injection run). publish_loop flush in flight at runtime shutdown is likewise dropped mid-RPC.
- **影响**：Uploaded objects acknowledged locally can remain unpublished when close cancels the RPC or the task drops during runtime shutdown, causing invisible cold misses; orphan-byte metrics are not updated for lost batches.
- **建议修复**：Wrap taken batches/release keys in a guard requeueing on Drop unless committed; loop flush_pending_publishes in close until empty or 5s; test cancellation after take_all and close with >batch pending.
- **初检方式**：Enqueue >32 publishes to a slow endpoint, call close, assert all acked or explicitly accounted; cancel after take_all verifies batch requeued.

### C048 [CONFIRMED] [medium] Critical background loops and executor tasks unsupervised; supervise mk() panic escapes
- **原始/归并来源**：claims B1b-C23, B2-C38；raw findings R04-F10, R07-F13
- **原始 claim**：Only seven spawn_loops loops use supervise; dispatcher_loop, background_init, switch retry task, and read_exec lanes/ticker are raw spawned, and supervise::supervised evaluates mk() outside catch_unwind, so panics silently kill critical state instead of restart/FAILED. ALSO: supervised calls Contain::new(AssertUnwindSafe(mk())) before catch_unwind is polled, so a panic from the mk factory closure itself is not caught, does not call note_panic/give_up, and silently terminates the supervised task, contradicting AV-06 which wraps mk() inside the catch_unwind future.
- **审核事实**：spawn_loops supervises 7 loops (delta/heartbeat/report/switch/timer/publish/frontier, lib.rs:3550-3617). dispatcher_loop (5931), background_init (5949), switch retry task (3469), and executor lanes/ticker (read_exec.rs:1654-1659) are raw handle.spawn. supervised() evaluates mk() eagerly in Contain::new(AssertUnwindSafe(mk())) (supervise.rs:140) before catch_unwind is polled, so a mk() panic escapes without note_panic/give_up. Design AV-06 wraps mk() inside the caught future.
- **更正/准确表述**：Same as claim; note mk() escape is latent at HEAD because all supplied mk closures are trivial clone+async-block constructors.
- **核实证据**：crates/kvs3-common/src/supervise.rs:138-142; crates/kvs3-engine/src/lib.rs:3541-3634, 3466-3469, 5931, 5949; crates/kvs3-engine/src/read_exec.rs:1409-1429, 1642-1660; data-plane.md:1395-1410.
- **审核备注**：Live risk is unsupervised dispatcher/ticker/switch panics (switch_in_flight stuck true at 3466). lane() wraps only fetch_row in catch_unwind. No test for mk panic (no supervise test file in kvs3-common/src/tests).
- **影响**：A panicking dispatcher kills scheduling; a lane panic reduces concurrency; a ticker panic removes deadlines; a switch panic leaves switch_in_flight true and permanently fenced; mk/raw panics uncounted by component. | If factory closure panics (state/config bug or future change), background loop disappears without panic metrics/give_up/FAILED transition, optionally without restarting, violating AV-06 'background loops do not silently disappear' invariant.
- **建议修复**：Supervise dispatcher_loop, background_init, switch task, lanes, ticker with catch_unwind and give_up policies; evaluate mk inside catch_unwind; pass component names; add AV06-E3 fault tests. | Wrap factory call inside caught future e.g. Contain::new(AssertUnwindSafe(async { mk().await })).catch_unwind().await, and add test where mk panics asserting note_panic recorded and supervisor restarts or calls give_up.
- **初检方式**：Inject a panic once in delta/dispatcher/ticker/switch and assert restart/progress; three times in 5min in a loop assert Engine FAILED with named panics_total component. | Unit test mk panicking immediately: current spawned task ends with panic/JoinError and panic_total unchanged; after fix panic contained, counted and give_up/restart invoked.
- **归并原因**：Same supervised mk() evaluation outside catch_unwind lets factory panic escape.

### C049 [CONFIRMED] [medium] FFI panic boundary incomplete; CompletionDebt can double-complete on post-accept panic
- **原始/归并来源**：claims B1b-C24；raw findings R04-F11
- **原始 claim**：Several pymethods lack guard/catch_unwind (start, stats, verify_nonehash, packed presence/absorb, prefetch, log_event, new); start has a panicking expect; poll loses drained completions on panic; submit paths pay CompletionDebt only after enqueue so post-accept panic can double-complete.
- **审核事实**：Unguarded pymethods: new (5708), start (5811; slots.rs:370 expect), present_flags_packed/maybe_present_for_write_packed/is_absent_packed (6039-6092), contiguous_present_packed/mark_absent_packed/note_frontier_packed (6164-6210), submit_prefetch (6385), clear_prefetch, log_event, verify_nonehash (6544), stats (6742). poll drains queue inside guard (6522-6529): panic after drain loses items (design says guard restores them). CompletionDebt::pay() runs after exec.submit (5478-5484), so a post-accept panic double-completes.
- **更正/准确表述**：Same as claim; the double-complete window is narrow (between exec.submit and debt.pay) but structurally present.
- **核实证据**：crates/kvs3-engine/src/lib.rs:565-620 CompletionDebt; 5478-5484 pay after submit; 6522-6529 poll; unguarded methods listed above; crates/kvs3-engine/src/slots.rs:370; data-plane.md:1376-1386.
- **审核备注**：PyO3 0.23 (Cargo.toml:45) converts unwrapped panics to PanicException(BaseException). Code reading only.
- **影响**：A Rust panic in an unwrapped pymethod becomes PyO3 PanicException(BaseException) uncatchable by vLLM except Exception, violating EngineCore survival; poll loses completions; duplicate completions break accounting.
- **建议修复**：Wrap every pymethod in guard/guard_checked, restore poll drained items on unwind, make CompletionDebt owned by an insert guard at the exact accept point; add AV06-E1/E2 fault tests.
- **初检方式**：Inject panics in each pymethod and submit acceptance points; assert no PyO3 PanicException, FAILED/MISS, exactly one completion per job.

### C050 [CONFIRMED] [high] CS-05/DP-16 FFI missing and new JSON weights_version_file format incompatible
- **原始/归并来源**：claims B1b-C25, B4b-C02；raw findings R04-F12, R14-F2
- **原始 claim**：CS-05/DP-16 FFI (fence_drain/fp_request/submit_weights_fp, run/stats entries; removing fence/fence_for_epoch) is absent, so Python disables the new state machine; read_weights_version treats the version file as text while the tool writes JSON, preventing confirmation. ALSO: Rust Engine exposes only old fence() APIs (no fence_drain, fp_request, submit_weights_fp), so WeightsVerifier._new_ffi is false and _run_new never runs; vllm_tier uses old Engine.fence(). weights_version writes JSON versions the engine compares as raw text, so versions/acks cannot confirm.
- **审核事实**：No fence_drain/fp_request/submit_weights_fp/fence_tick in crates/; Engine exposes only fence/fence_for_epoch (lib.rs:6691-6730). weights.py:99 _new_ffi=hasattr(fp_request) is False; vllm_tier.py:1292-1296 falls back to fence(). read_weights_version (2954) returns raw trimmed file text; weights_version_confirmed (2961-2984) compares it literally with server version/epoch strings, while python/kvs3/tools/weights_version.py writes JSON payloads (lines 43, 94, 157) so confirmation never succeeds and the engine stays fenced.
- **更正/准确表述**：Same as claim; tool path is python/kvs3/tools/weights_version.py.
- **核实证据**：crates/kvs3-engine/src/lib.rs:2954-2984, 4361-4411 (stays fenced when wv_ok false), 6691-6730; python/kvs3/weights.py:99; python/kvs3/vllm_tier.py:1292-1296; python/kvs3/tools/weights_version.py:43,94,157.
- **审核备注**：grep for CS-05 symbols in crates/ python/ returned only Python getattr/hasattr sites. Built python/kvs3/_native.abi3.so (built 14:42, lib.rs mtime 14:42:18) dir(Engine) lacks the CS-05 methods.
- **影响**：RC-65 fenced-weights defects remain: the new state machine is dead code and old fence is used; a JSON version file never matches server version/epoch, leaving the engine permanently fenced; DP-16 hot-path absent. | CS-05 claimed implemented but fenced deployments cannot confirm versions or collect acks; Python fenced verifier is dead code; rolling updates stay fenced or keep old semantics.
- **建议修复**：Implement CS-05 engine state/FFI (fence_drain, fp_request, submit_weights_fp, fence_tick, JSON version parsing, remove old fence methods) and DP-16 entries, or document/align a legacy path; add real-engine tests. | Implement Rust CS-05 FFI/state machine (fence_drain, fp_request, submit_weights_fp, JSON-aware version parsing, ack state) with engine contract test; until then do not claim complete.
- **初检方式**：Run WeightsVerifier on real Engine with tool JSON file and epoch bump; assert _new_ffi true, fence_drain increments drain_no, fp_request pairs, switch only after matching version/model_fp. | grep Rust for fence_drain/fp_request/submit_weights_fp returns nothing; _native.Engine lacks them; tests only cover legacy path.
- **归并原因**：Same CS-05 FFI/state machine absent and JSON weights file incompatible with raw-text reader.

### C051 [CONFIRMED] [high] Engine cumulative counters re-emitted as fresh increments every get_stats scrape
- **原始/归并来源**：claims B2-C01, B4b-C04；raw findings R05-F1, R14-F4
- **原始 claim**：stats_map returns cumulative engine counter values, but _fill_real_stats forwards every engine counter except verify_fail to increase_counter without differencing, so each 1 Hz get_stats flush adds the full cumulative value again. ALSO: Engine lacks stats_frame, so _get_stats uses stats() fallback; only verify_fail keys are deltad. Other cumulative stats_map counters (load_outcome_total, write_rows_total, register_rejected_total, etc.) pass unchanged to _fill_real_stats, which increases every scrape; duplicate register_rejected_total and register_rejected aliases are both matched, doubling values.
- **审核事实**：stats_map emits cumulative counters (config_error 2484, dropped_publishes 2488, log_dropped_total 2628, load_outcome_total/write_rows_total 2636-2639, get_retries_total 2597, panics/poisoned 2578-2582). vllm_tier._get_stats (1388-1398) deltas only verify_fail:* keys; _fill_real_stats (metrics.py:291-334) increase_counter()s every other cumulative key on each 1 Hz scrape. Rust has no stats_frame/drain_samples. Reproduced: two flushes of {config_error:2, log_dropped_total:3, load_outcome_total:ok:4, write_rows_total:written:5, get_retries_total:timeout:7} gave 4,6,8,10,14.
- **更正/准确表述**：Same as claim.
- **核实证据**：crates/kvs3-engine/src/lib.rs:2227-2650 stats_map; python/kvs3/vllm_tier.py:1388-1408; python/kvs3/metrics.py:278-334.
- **审核备注**：Ran python3 stub-Stats script calling kvs3.metrics._fill_real_stats twice; confirmed doubling. Counters grow O(n^2) in scrapes.
- **影响**：Prometheus counters for engine error/retry/write/publish/log/panic/register events grow multiple times faster than actual events; rate()/increase() and alerts such as Kvs3LogDropped, Kvs3ReadRetries and rollout gates fire spuriously or stay red; load/write outcome dashboards are wrong. | Prometheus counters over-count cumulatively each scrape (O(n^2) growth) and register_rejected doubles; dashboards and alerts on these counts are wrong.
- **建议修复**：Track previous cumulative engine counter value per key (or implement design frame/Emitter subtraction) and pass only deltas; reset baselines on engine generation change; apply same to per-label maps. | Delta every cumulative engine counter by name or implement stats_frame; dedupe register_rejected aliases; add two-scrape test asserting second report is delta/no-change.
- **初检方式**：Unit test calling _get_stats twice with unchanged cumulative stats and asserting zero deltas for every counter (except a real increase), and that one log_dropped_total event yields one increment. | Two-scrape unit test with non-zero stats: current code repeats full values; after fix second report delta only.
- **归并原因**：Same cumulative engine counters are re-added every scrape without differencing.

### C052 [CONFIRMED] [medium] register_rejected_total emitted and counted twice per reason
- **原始/归并来源**：claims B2-C02；raw findings R05-F2
- **原始 claim**：stats_map inserts both register_rejected_total:<reason> and register_rejected:<reason>, and _fill_real_stats maps both prefixes to the same register_rejected_total{reason} counter, doubling the value every scrape.
- **审核事实**：stats_map inserts register_rejected_total:<reason> and register_rejected:<reason> with the same count (lib.rs:2641-2644). _fill_real_stats maps both prefixes to register_rejected_total{reason} (metrics.py:299-309). Reproduced: value 6.0 -> 12.0 after one flush, 24.0 after two.
- **更正/准确表述**：Same as claim.
- **核实证据**：crates/kvs3-engine/src/lib.rs:2640-2644; python/kvs3/metrics.py:299-309.
- **审核备注**：Same python3 stub run as C051.
- **影响**：register_rejected_total{reason} is at least 2x real rejection count even after cumulative delta fix; rejection alerts/ops counts misleading.
- **建议修复**：Remove legacy register_rejected:<reason> key from stats_map (or alias branch from _fill_real_stats) and assert one reason produces exactly one counter update.
- **初检方式**：Feed a single register_rejected reason into _fill_real_stats once and assert increase_counter is called once with exact value.

### C053 [CONFIRMED] [medium] EN-14 descriptor/frame contract unimplemented: engine_metric_descs wrong shape, Emitter dead/broken
- **原始/归并来源**：claims B2-C03, B4b-C10, B5c-C13；raw findings R05-F3, R14-F10, R20-F13
- **原始 claim**：Rust engine_metric_descs returns 9 (name,kind) 2-tuples instead of designed 4-tuples (name,kind,labels,help) and no stats_frame/drain_samples/frame_loop exists; _engine_metric_defs silently discards all descriptors and Emitter throws ValueError on real native descriptors. ALSO: Rust engine_metric_descs returns Vec<(String,String)> (name,kind), while Python _engine_metric_defs unpacks 4-tuples and silently skips every descriptor; Emitter.__init__ unpacks 4-tuples unguarded and raises ValueError (swallowed by vllm_tier). Engine also lacks stats_frame/drain_samples, so EN-14 frame path is nonfunctional. ALSO: Rust engine_metric_descs returns 9 (name,kind) 2-tuples while Python Emitter/_engine_metric_defs unpack 4-tuples; Rust Engine lacks stats_frame and drain_samples, so vllm_tier._get_stats never constructs Emitter in native deployments; tests use a fake Engine masking it.
- **审核事实**：engine_metric_descs returns Vec<(String,String)> with 9 entries (lib.rs:6891-6904); runtime confirmed 9 2-tuples. _engine_metric_defs unpacks 4 values and silently continues on ValueError (metrics.py:219-230) -> []. Emitter.__init__ default descs unpacks 4 unguarded (metrics.py:490-494) -> ValueError (reproduced), swallowed by vllm_tier._get_stats (1378-1385). Engine lacks stats_frame/drain_samples (runtime dir confirmed), so Emitter is never constructed natively. Tests use fake 4-tuples/fake engine (test_r51_tier.py:245-266).
- **更正/准确表述**：Same as claim; severity medium because the stats() fallback still exports metrics (subject to C051) while the EN-14 frame/sample path is dead.
- **核实证据**：crates/kvs3-engine/src/lib.rs:6889-6904, 6916-6925; python/kvs3/metrics.py:216-236, 483-508; python/kvs3/vllm_tier.py:1378-1385; tests/unit/test_r51_tier.py:245-266.
- **审核备注**：Imported built python/kvs3/_native.abi3.so: _engine_metric_defs()==[], Emitter(object, Metrics(), None) raises ValueError 'not enough values to unpack (expected 4, got 2)'. Also prefault_blocks kind drift (Rust counter vs Python gauge, metrics.py:66-67).
- **影响**：EN-14 native frame path, descriptor-driven definition merging and object/control-plane latency samples unreachable; Emitter default construction with real native module throws ValueError; descriptor kind/name drift undetected by gates despite handoff claiming EN-14 implemented. | Engine descriptor metadata never reaches vLLM definitions and Emitter cannot initialize against real module; combined with missing stats_frame, EN-14 sample emission is absent. | New engine metrics/histograms and per-step samples are not exported to vLLM in production (Emitter permanently disabled); EN-14/DP-16 observability is false-green.
- **建议修复**：Either implement designed single-source DESCS/DESC + stats_frame/drain_samples/frame_loop/Ring with 4-tuples from module-level engine_metric_descs, or align Python/docs/tests to actual stats() path and repair/remove Emitter; add arity/length/kind equivalence tests. | Unify descriptor ABI: return 4-tuples from Rust or accept both shapes in Python without silent drops; add test importing real _native.engine_metric_descs(). | Implement stats_frame()/drain_samples() on Engine and return 4-tuples (name, kind, labels, help); add contract test against real _native, not a fake engine.
- **初检方式**：Test calls _native.engine_metric_descs(), constructs Emitter with default descs against stub engine exposing stats_frame, asserts no exception and descriptor name/kind matches vllm_metric_definitions/frame index. | Print _native.engine_metric_descs()[:1] and metrics._engine_metric_defs(); currently 2-tuple and []; Emitter(descs=...) raises ValueError. | In installed-wheel test call _native.engine_metric_descs(), construct Emitter with Engine; assert nonempty descs, stats_frame/drain_samples exist, samples decode.
- **归并原因**：Same EN-14 metric descriptor shape mismatch and missing frame FFI.

### C054 [CONFIRMED] [high] Presence delta batching corrupted by concurrent namespace switch/snapshot and clobbers ctrl.seq
- **原始/归并来源**：claims B2-C04；raw findings R05-F4
- **原始 claim**：apply_delta_batched releases presence write lock between 256-entry chunks without checking applied sequence/namespace/generation, and delta_loop unconditionally sets ctrl.seq=d.seq after the batch without rechecking ns/generation, allowing old-namespace delta entries after reset and overwriting new namespace seq.
- **审核事实**：apply_delta_batched (lib.rs:3938-3986) takes/releases presence.write() per 256-entry chunk with no ns/generation/seq check; apply_add_key/apply_remove_key (presence.rs:226-252) have no seq guard. delta_loop checks ns/generation once before apply (4047-4054), applies (4065), then unconditionally ctrl.seq = d.seq (4070). attempt_switch resets presence, applies snapshot, sets ctrl.seq = snap_seq (3408-3418) from a separately spawned task (3466-3469, called at 4453) on the multi-thread runtime (5845). Design DP15-U4 (data-plane.md:1717) requires discarding remaining entries.
- **更正/准确表述**：Same as claim.
- **核实证据**：crates/kvs3-engine/src/lib.rs:3938-3986, 4047-4070, 3408-3418, 3446-3469, 5845; crates/kvs3-engine/src/presence.rs:226-252.
- **审核备注**：Code reading; no race test executed. Needs >256-entry delta concurrent with switch/snapshot install.
- **影响**：During epoch/namespace switch or snapshot while a large delta (>256 adds/removes) applies, new namespace presence can be polluted with old keys and ctrl.seq regresses/mismatches, causing wrong presence answers, duplicate/missed delta replay and cross-namespace state corruption.
- **建议修复**：Add applied token (namespace id, generation, timeline, starting seq) verified under each presence write lock before applying a chunk; discard remaining chunks on mismatch; recheck ns/generation/expected seq before updating ctrl.seq under same synchronization; serialize snapshot/switch and delta application.
- **初检方式**：Test with >256-entry delta installing newer snapshot or switch_epoch between chunks, asserting no old keys survive and ctrl.seq equals new snapshot seq; add race/loom test for delta vs switch.

### C055 [CONFIRMED] [medium] EN-22 logger is synchronous/blocking with global mutex, log_dropped counts suppression, log_level ignored, kvcat prints bypass it
- **原始/归并来源**：claims B2-C05, B4a-C20；raw findings R05-F5, R05-F13, R07-F5, R13-F6
- **原始 claim**：obs::log_event performs a process-global Mutex<HashMap> rate-limit update, allocations and synchronous eprintln! on the calling thread with no bounded queue/writer thread; LOG_DROPPED_TOTAL is incremented for rate-limit suppression instead of queue-full/write failure; features.log_level is never read; and kvcat retains 102 direct eprintln!/println! production sites bypassing the structured logger. ALSO: features.log_level is registered as consumer 'both' and documented, but no Python or Rust code reads it; FeaturesCfg lacks log_level and obslog.install_logging takes no config.
- **审核事实**：obs::log_event takes a process-global Mutex<HashMap> (obs.rs:86), allocates Strings, and eprintln!s synchronously on the caller (144); no writer thread/queue. LOG_DROPPED_TOTAL is incremented for rate-limit suppression (94) while runbook (docs/ops-runbook.md:291-293) and alert (deploy/monitoring/slo.toml:236) define it as queue-full/write failure. level is emitted but never filters (83,110). features.log_level exists only in features.py:117 and config-reference.md:232; FeaturesCfg (config.rs:360-378) lacks it. kvcat: 102 eprintln!/println! sites, all production (main.rs 53, snapshot.rs 26, boot.rs 15, gc.rs 4, state.rs 4).
- **更正/准确表述**：Same as claim.
- **核实证据**：crates/kvs3-common/src/obs.rs:77-105, 144; crates/kvs3-engine/src/config.rs:360-378; python/kvs3/features.py:117; docs/ops-runbook.md:291-293; deploy/monitoring/slo.toml:236; crates/kvs3-kvcat/src/{main,snapshot,boot,gc,state}.rs.
- **审核备注**：grep counts; kvcat main/boot have no cfg(test) mods, snapshot.rs cfg(test) at 2018 with 0 prints after. R5_DEV_PLAN.md:1059 EN-22 acceptance: production eprintln=0.
- **影响**：Blocked/slow stderr/journal stalls tokio worker or FFI caller threads in write(2), stalling data-plane I/O; error storms serialize threads on global mutex with per-call allocations; ordinary suppressed repeats falsely trigger Kvs3LogDropped while actual blocked writes are never counted; features.log_level has no effect; kvcat messages lack structured/correlated schema and rate limiting. | Setting features.log_level=debug/error is accepted and emitted but silently ignored; EN-22 logging control and registry contract unimplemented.
- **建议修复**：Implement EN-22 bounded non-blocking queue + dedicated writer thread (or equivalent try_send writer), move formatting/rate limiting off caller path, separate suppressed counts from actual dropped-line counts, honor log_level/clamping, convert kvcat prints to typed events, update alert/runbook semantics, and add full-pipe/burst/log_level tests. | Implement log-level resolution in tier obslog and engine/kvcat (and generated FeaturesCfg) or remove/disable feature; add filtering test.
- **初检方式**：Unit test 8 threads x 100k events asserts callers don't block and dropped counts only actual queue-full/write failures; integration with full stderr pipe asserts throughput and drop metric; test log_level='error' suppresses info in Rust/Python; grep confirms no production eprintln/println in kvcat and log_level is read. | grep log_level outside features/ci/docs empty; TierConfig log_level='debug' leaves logger level unchanged.
- **归并原因**：Same registered log_level feature has no consumer in Python or Rust.

### C056 [CONFIRMED] [medium] log_raw collapses engine logs to generic event 'log' empty ctx; req16/S3/job correlation and event catalogue missing
- **原始/归并来源**：claims B2-C06；raw findings R05-F6, R07-F3
- **原始 claim**：log_raw always emits event='log' with LogCtx::default(), making the rate-limit key ('log','') so only one unrelated engine log_raw line per second is emitted; call sites never pass required events or correlation fields (req16/job_id/key16/ep/status/s3_request_id), and submit_get_packed accepts req16 then discards it (`let _ = req16;`) while Python never passes it.
- **审核事实**：log_raw (obs.rs:168-171) uses event 'log' and LogCtx::default(), so the rate key is ('log','') (obs.rs:90): one engine log_raw line per second process-wide; all others suppressed and counted as dropped. 61 log_raw call sites in engine (lib.rs 42, put.rs 14, get.rs 2...); only logging::log_event callers are fail() and Engine::log_event. submit_get_packed declares req16 then `let _ = req16;` (lib.rs:6348); Python omits req16 (vllm_tier.py:887-890). No FailureNote/S3 request-id correlation.
- **更正/准确表述**：Same as claim.
- **核实证据**：crates/kvs3-common/src/obs.rs:90-94, 168-171; crates/kvs3-engine/src/lib.rs:1272, 6161, 6334-6348; python/kvs3/vllm_tier.py:884-890.
- **审核备注**：Rate key excludes msg, so distinct messages share one budget. Observability-only impact -> medium.
- **影响**：During startup/error storms only first log_raw line per second survives and others are silently dropped; independent failures and job/S3 correlation chains cannot be traced (kvs3 logs --req cannot link failed load to engine/S3); documented events (load_done/get_failed/store_failed/report_failed/s3_auth_rejected) never appear; log_dropped_total only gives global count with no per-event breakdown.
- **建议修复**：Replace log_raw sites with event-specific log_event calls carrying typed LogCtx (req16, job_id, key16, ep, status, s3_request_id) and FailureNote capture; pass/retain req16 through Python->Rust submit path; if legacy fallback retained, include stable event/category in rate key; add traceability and two-distinct-message tests.
- **初检方式**：Call log_raw('first') then log_raw('second') within 1s: only first printed. Inject GET 500 and assert line has event=get_failed/load_done, matching req16, job_id and s3_request_id; assert log_dropped_total does not increase for two distinct events in same second.

### C057 [CONFIRMED] [medium] EN-22 Python->Rust log bridge dead: _native.log_event unexported and Engine::log_event discards kv
- **原始/归并来源**：claims B2-C07, B4b-C03；raw findings R05-F7, R07-F2, R14-F3
- **原始 claim**：obslog looks up module-level _native.log_event, but the extension only exposes Engine.log_event (a pymethod requiring &self that does `let _ = kv`) and no module-level log_event in #[pymodule], so install_logging() returns False and Python events fall back to plain logging while factory-monkeypatched tests hide the mismatch. ALSO: obslog._native_log_event and install_logging require module-level _native.log_event, but pyo3 exports only Engine/Completion and functions; log_event is only an Engine method (which discards kv). install_logging(force=False) returns False, so vllm_tier installs no ObsLogHandler/fallback.
- **审核事实**：obslog._native_log_event and install_logging require module-level _native.log_event (obslog.py:141-153, 214-229). #[pymodule] registers only Engine, Completion, __build_id__, __version__, validate_config, engine_metric_descs (lib.rs:6916-6925). log_event exists only as an Engine method that does `let _ = kv;` (6152-6161). Runtime: hasattr(_native,'log_event') False; install_logging() False; vllm_tier.py:215 calls install_logging() without force. Tests monkeypatch a fake _native (test_r53_tools.py:202-219, 259-266).
- **更正/准确表述**：Same as claim.
- **核实证据**：python/kvs3/obslog.py:141-153, 214-229; python/kvs3/vllm_tier.py:215; crates/kvs3-engine/src/lib.rs:6152-6161, 6916-6925; tests/unit/test_r53_tools.py:202-219.
- **审核备注**：Verified against built python/kvs3/_native.abi3.so (dir: Completion, Engine, engine_metric_descs, validate_config).
- **影响**：Python EN-22 events (engine_start, tier_layout, config_note, admission_deny, tentative_timeout, ffi_contract_broken, etc.) never enter shared JSON logger with kv/rate limiting; no handler installed; even Engine.log_event discards kv; tests falsely green. | Python structured events (engine_start, tier_layout, config_note, admission_deny, hints) never reach Rust logger/rate limiter; INFO events may drop via lastResort.
- **建议修复**：Expose real module-level #[pyfunction] log_event(event, level, msg='', req16='', kv=None) serializing kv via kvs3_common::obs, register in _native, fix/remove Engine::log_event kv discard, update obslog to use real API, and test the actual compiled module or assert symbol presence rather than fake monkeypatch. | Add module-level #[pyfunction] log_event mapping kv to Rust obs logger and register it; ensure fallback if EN-22 requires; test real _native, not fake.
- **初检方式**：Rebuild wheel and assert hasattr(kvs3._native,'log_event') True and obslog.install_logging() True; emit and verify JSON line with event/kv/req16; run ObsLogHandler test against real module. | hasattr(_native,'log_event') prints False; Engine has log_event; vllm_tier init attaches no ObsLogHandler.
- **归并原因**：Same missing module-level _native.log_event leaves Python log bridge dead.

### C058 [CONFIRMED] [medium] obs JSON line truncation panics on UTF-8 boundary and emits invalid/oversized JSON
- **原始/归并来源**：claims B2-C08, B5c-C15；raw findings R05-F10, R07-F4, R20-F15
- **原始 claim**：log_event truncates the assembled JSON String at byte 3072 with String::truncate and appends '}', which panics when byte 3072 is not a UTF-8 char boundary and for ASCII yields invalid JSON that can be 3073 bytes despite the <=3072-byte contract. ALSO: PyO3 Engine::log_event ignores its kv argument and calls logging::log_event with an empty kv slice, dropping EN-22 structured fields; obs::log_event truncates at byte 3072 with String::truncate, panicking if that byte is not a UTF-8 char boundary.
- **审核事实**：obs.rs:138-142: if line.len()>3072 then String::truncate(3072) (panics on non-char-boundary) and push('}') if needed. esc() limits chars not bytes (58-72), so multibyte msg/kv can exceed 3072 bytes. Standalone probe linking obs.rs with U+00E9 fields: shifts 0,2,4,6,8 -> panic at obs.rs:139:14; shifts 1,3,5,7 -> 3073-byte line, invalid JSON ('Unterminated string'). Engine::log_event discards kv (lib.rs:6159). Existing test parses neither JSON nor bound (tests/obs.rs:13-29).
- **更正/准确表述**：Same as claim.
- **核实证据**：crates/kvs3-common/src/obs.rs:58-72, 106-144; crates/kvs3-engine/src/lib.rs:6152-6161; crates/kvs3-common/src/tests/obs.rs:13-29.
- **审核备注**：rustc probe compiled from a copy of obs.rs in /tmp/opencode (removed afterwards); panic and 3073-byte invalid line both reproduced.
- **影响**：Any >3072-byte log line can panic inside logging on caller thread (possibly aborting or losing diagnostics on error paths); non-panicking cases produce malformed or >3 KiB lines that JSON log collectors drop/misparse; existing test parses neither JSON nor bound. | admission_deny/tentative_timeout/weights_verdict lose all structured kv fields over the native log bridge; >3KiB JSON lines with multibyte values can panic the logging/background call path.
- **建议修复**：Use byte-budget-aware JSON encoder truncating individual msg/kv fields on char boundaries before assembly, close all JSON constructs, guarantee final length including braces <=3072, never call String::truncate at arbitrary offset; add serde_json parse and byte-length tests with multibyte inputs. | Convert Python dict to bounded (&str,&str) pairs (whitelist/truncate) before obs::log_event; truncate on a char boundary via is_char_boundary.
- **初检方式**：Unit test with 256-char multibyte msg and 12 max-length Unicode kv entries: assert len<=3072, valid JSON via serde_json::from_str, and no panic including UTF-8 boundary crossing byte 3072. | Call _native.log_event with kv dict and capture stderr to assert fields appear; property-test obs::log_event with multibyte strings >3KiB.
- **归并原因**：Same UTF-8 boundary truncation panic in obs JSON logger.

### C059 [CONFIRMED] [low] engine_failed event fields passed in wrong argument order
- **原始/归并来源**：claims B2-C09；raw findings R05-F11
- **原始 claim**：EngineInner::fail calls logging::log_event('engine_failed','error', reason, '', '', '', msg), but logging::log_event parameter 3 is msg and parameter 7 is status, so reason is logged as msg and the panic/error text as status (truncated to 32 chars).
- **审核事实**：logging::log_event signature is (event, level, msg, req16, key16, ep, status) (logging.rs:6-15). fail() calls log_event("engine_failed","error", reason, "", "", "", msg) (lib.rs:1272), so msg=reason ('ffi', 'loop_give_up') and status=panic text or loop name, escaped to 32 chars (obs.rs:120). Callers: guard/guard_checked (5384, 5403) pass what + panic text; give_up closure (3545) passes 'loop_give_up' + name.
- **更正/准确表述**：Same as claim.
- **核实证据**：crates/kvs3-engine/src/logging.rs:6-15; crates/kvs3-engine/src/lib.rs:1268-1272, 3545, 5384, 5403; crates/kvs3-common/src/obs.rs:120,125.
- **审核备注**：Direct code reading.
- **影响**：Failure diagnostics lose panic text after 32 chars and mislabel it as status; msg only contains component name, degrading crash triage and violating structured schema.
- **建议修复**：Call logging::log_event('engine_failed','error', msg, '', '', '', reason) or add typed event with explicit reason/component kv fields.
- **初检方式**：Trigger Engine::guard panic or unit-call fail, parse emitted JSON, assert msg contains panic text and reason/status match schema.

### C060 [CONFIRMED] [medium] R5.1/DP-15 metrics missing or label-mismatched (object_seconds, admit_bandwidth_bytes_per_s, read_permits, control_lock_hot, publish_queue_len)
- **原始/归并来源**：claims B2-C10；raw findings R05-F8
- **原始 claim**：Metrics defined/accepted in the table are never emitted in real paths: object_seconds has no observation, admit_bandwidth_bytes_per_s and read_permits are never set (engine emits read_permits_in_use/read_permits_cwnd), and design-mandated kind labels/control_lock_hot/publish_queue_len are absent.
- **审核事实**：object_seconds appears only in _METRIC_DEFS (metrics.py:37) and _SAMPLE_SERIES (443-448), which requires Engine.drain_samples (absent). admit_bandwidth_bytes_per_s (77) and read_permits (78) are defined but never set in python/ or crates/; engine exports read_permits_in_use/read_permits_cwnd gauges (lib.rs:2585-2586). control_lock_hot and publish_queue_len exist nowhere in code (design data-plane.md:1706). R5_DEV_PLAN.md:575 requires admit_bandwidth_bytes_per_s{kind} and read_permits{kind}; tier-policy.md:1336 lists object_seconds/read_permits for R5.1.
- **更正/准确表述**：Same as claim.
- **核实证据**：python/kvs3/metrics.py:37, 77-78, 443-448; python/kvs3/vllm_tier.py:955-958, 1196-1198; crates/kvs3-engine/src/lib.rs:2585-2586; dev-docs/review_r5/R5_DEV_PLAN.md:575.
- **审核备注**：Repo-wide grep for the metric names; no emission site found.
- **影响**：Dashboards/acceptance checks for these series have no data; read_permits contract split across non-standard names; object/control-plane latency unmeasurable; DP-15 lock/queue diagnostics absent.
- **建议修复**：Emit object_seconds from GET/PUT execution (or finish Ring/Emitter), set admit_bandwidth_bytes_per_s{kind} from probe/grant/offer, expose read_permits{kind=granted|in_use|cwnd} under designed name (or update design/docs/tests), add control_lock_hot/publish_queue_len if DP-15 claimed closed.
- **初检方式**：Drive real engine GET/PUT and probe then assert designed Prometheus series/labels exist; test every R5_DEV_PLAN tier metric has emission path and matching label set.

### C061 [CONFIRMED] [medium] Monitoring alert Kvs3ReadRetries can never evaluate: requests_total{op=get,result=ok} never emitted and labels mismatch
- **原始/归并来源**：claims B2-C11；raw findings R05-F9
- **原始 claim**：requests_total is only emitted for parse-invalid requests, never op=get/result=ok, and the Kvs3ReadRetries alert compares get_retries_total (reason label) with requests_total{op,result} without matching labels, so the expression returns no series and can never fire; check_monitoring only checks that names exist in MetricDefs.
- **审核事实**：Production emits requests_total only at request_state.py:368 with {op:parse,result:invalid}; no op=get/result=ok series exists. get_retries_total is fed from engine stats_map with a `reason` label. The alert compares the two vectors with default one-to-one matching (no sum/ignoring), so label sets (reason vs op,result) never match: empty result, never fires. check_monitoring only verifies that referenced names exist (MetricDef names + engine descs); no promtool test covers Kvs3ReadRetries.
- **更正/准确表述**：requests_total is only emitted for parse-invalid requests; Kvs3ReadRetries compares get_retries_total{reason} with requests_total{op,result} without label matching, so it can never fire, and check_monitoring cannot detect never-emitted series.
- **核实证据**：deploy/monitoring/slo.toml:180; deploy/monitoring/alerts.yml:266; python/kvs3/request_state.py:368; python/kvs3/metrics.py:35,60; ci/check_monitoring.py:19-29 (_tier_metrics); crates/kvs3-engine/src/lib.rs:2589-2597
- **审核备注**：grep requests_total repo-wide: only parse/invalid emission in production code (tests manually inc other labels). promtool not installed; verified by PromQL semantics (binary ops match on all labels).
- **影响**：P2 read-retry alert permanently silent (false green) even if retries explode; rollout gates/runbook rely on it; monitoring checker cannot catch defined-but-never-emitted metrics.
- **建议修复**：Instrument requests_total{op,result} for GET/control ops as designed or change alert to valid emitted denominator with proper vector matching (sum/rate); add promtool rule tests and CI emission-path check.
- **初检方式**：Run promtool test rules with synthetic get_retries and emitted requests_total{op=get,result=ok}, assert alert fires only when intended and real scrape contains both vectors.

### C062 [CONFIRMED] [medium] Metric-registry consistency tests are false-green and miss actual metric defects
- **原始/归并来源**：claims B2-C12；raw findings R05-F12
- **原始 claim**：The consistency test feeds every stats_map key value 1.0 into _fill_real_stats and only asserts at least one call, never checking names/labels, duplicate emission, cumulative deltas or reachability; contract tests assert every definition appears in render_prometheus (which prints zero lines for all definitions), and designed expected_metrics.toml is absent.
- **审核事实**：test_all_engine_stats_keys_are_registered feeds {k:1.0} and only asserts stats.calls truthy (unregistered names do raise via assert in _fill_real_stats, but labels/deltas/duplicates are unchecked). test_ct12 asserts names appear in render_prometheus, which always prints '# TYPE' and '0' lines. expected_metrics.toml is absent. Additionally engine_metric_descs() returns 2-tuples while Python unpacks 4, so _engine_metric_defs()==[] and Emitter init raises; the delta Emitter is dead and the cumulative fallback path (full counters re-added each emit; register_rejected double-counted via two prefixes) is always used.
- **更正/准确表述**：Metric consistency tests only check that stats_map keys do not raise and that names appear in a renderer that prints every definition; deltas/labels/duplicates/emission are untested, expected_metrics.toml is missing, and the native descriptor mismatch (2-tuple vs 4-tuple) and cumulative overcounting go undetected.
- **核实证据**：tests/unit/test_metrics_defs.py:128-164; tests/contract/test_contract_mock.py:242-252; tests/unit/test_r51_tier.py:231; python/kvs3/metrics.py:216-233,278-333,424-437,485-500; crates/kvs3-engine/src/lib.rs:2641-2643,6892-6903; dev-docs/review_r5/design/tier-policy.md:1331-1370
- **审核备注**：PYTHONPATH=python python3.12: _native.engine_metric_descs()[0] is a 2-tuple; metrics._engine_metric_defs() == []; Engine has no stats_frame (module built 2026-12-29, source matches HEAD).
- **影响**：Gate stays green while cumulative counters overcount, register_rejected double-counts, native descriptors are incompatible, and metrics are never emitted; observability regressions not caught before release.
- **建议修复**：Add tests calling _get_stats twice asserting exact deltas/one update per series, asserting unique stats_map key->metric+label mappings, comparing native engine_metric_descs to MetricDef/frame, verifying real emission paths, and adding expected_metrics.toml contract checks.
- **初检方式**：Confirm duplicate register_rejected increments and two-flush cumulative values fail new tests; run native descriptor/frame equivalence and promtool monitoring tests.

### C063 [PARTIAL] [low] identity.py emits unregistered secret_reload_failed_total swallowed by broad except and with unbounded file label
- **原始/归并来源**：claims B2-C13, B4b-C17；raw findings R05-F14, R14-F17
- **原始 claim**：HMAC/gateway secret loaders call metrics.inc('secret_reload_failed_total',{'file': absolute_path}) but the name is not in _METRIC_DEFS; the KeyError is swallowed by try/except so the event is never exported, and the per-path label would create unbounded cardinality. ALSO: SecretFile.reload and TokenFile.reload increment secret_reload_failed_total with file label, but metrics.py defines no such MetricDef; with a production metrics object _fill_real_stats does defs[name]/assert and raises. AV-12's secret_generation{file} gauge is also unimplemented.
- **审核事实**：secret_reload_failed_total is absent from _METRIC_DEFS and is emitted with a per-path `file` label at identity.py:189/293. However Metrics.inc() does not validate names, so no KeyError occurs inside the try/except; with a production Metrics object the KeyError surfaces later in _fill_real_stats (defs[name]) at scrape time, breaking all stats emission. Only tests construct TokenFile/SecretFile and pass no metrics, so this is latent. Paths come from config, so cardinality is small, not unbounded. secret_generation{file} is unimplemented anywhere.
- **更正/准确表述**：identity.py emits unregistered secret_reload_failed_total{file}; the inc succeeds silently and the failure surfaces as a KeyError at the next scrape in _fill_real_stats. Latent (loaders used only in tests without metrics); label cardinality is bounded by configured files; AV-12 secret_generation{file} gauge is unimplemented.
- **核实证据**：python/kvs3/identity.py:177-193,274-296; python/kvs3/metrics.py:34-166 (no secret_* defs),278-285,329-330; python/kvs3/vllm_tier.py:450-457,1395-1406
- **审核备注**：grep secret_reload_failed_total|secret_generation across repo: only identity.py. tests/unit/test_r52_tier.py:179 constructs TokenFile without metrics. The two merged sub-claims contradict each other on mechanism; the _fill_real_stats version is the accurate one.
- **影响**：Identity/secret reload failures have no metric and the bug is hidden; naive registration of file label would violate cardinality discipline. | Latent today (loaders mostly tools/tests), but wiring identity loaders to tier metrics raises on reload failure/scrape and rotation visibility gauge is unavailable.
- **建议修复**：Register bounded metric (or reuse config/secret error counter with fixed reason label), remove per-path label, and test all metrics.inc/set_gauge/observe names exist in _METRIC_DEFS. | Add MetricDef for secret_reload_failed_total and implement secret_generation{file}; consider bounded labels; add test all emitted Python metric names exist.
- **初检方式**：Force secret reload failure and assert metric increments; scan metric names against _METRIC_DEFS. | Call _fill_real_stats with secret_reload_failed_total key and Metrics(): name lookup fails currently.
- **归并原因**：Same unregistered secret_reload_failed_total metric swallowed and never exported.

### C064 [CONFIRMED] [high] Three independent OnceLock clocks mixed in EndpointSet timestamps, making idle-probe silence zero
- **原始/归并来源**：claims B2-C17；raw findings R06-F3
- **原始 claim**：endpoints.rs, http1.rs and row_get.rs each define a separate private now_ms() with separate OnceLock<Instant>; EndpointSet stores caller timestamps from different bases and run_idle_probe computes silent() with endpoints.rs's own clock, so when that clock initializes later now_ms() is smaller than stored timestamps and saturating_sub yields 0, preventing dead_after ejection and Congested detection.
- **审核事实**：Three private clocks exist: endpoints.rs now_ms (OnceLock at 745), http1.rs now_ms_common (1586), row_get.rs now_ms (811). http1/row_get pass their clock values into on_status/on_idle/on_connect_fail/on_success, while run_idle_probe.silent() and eject/recovery use endpoints.rs's clock. That clock is first initialised inside eject/recovery/silent(), long after the first HTTP call, so silent() = now - max(last_rx,start) saturates to 0; a NoReply probe sleeps dead_after then marks Healthy instead of ejecting, and Congested is never detected on this path.
- **更正/准确表述**：EndpointSet mixes three OnceLock clocks; endpoints.rs's clock starts late so silent() under-reports to 0, defeating dead_after ejection and Congested detection from idle probes.
- **核实证据**：crates/kvs3-common/src/s3/endpoints.rs:418,468,504,546-584,586-622 (silent at 594-597),741-747; http1.rs:1584-1588,1910,1925,2045,2063-2065,2165-2200; row_get.rs:294-327,489-530,675,774,798-813
- **审核备注**：Verified by code reading; no test covers run_idle_probe (crates/kvs3-common/src/tests/dp_common.rs covers on_status/connect paths only). eject/recovery timing is self-consistent; only silence computation is broken. now_ms() call sites in endpoints.rs are exactly 418/468/504/596.
- **影响**：Primary DP-06 silent-blackhole ejection path and Congested event broken: hung established connection NoReply probe treated as silence 0 and endpoint marked Healthy instead of ejected (violates <=0.5s eject); reversed offsets can suppress probes long periods or cause probe storms/premature ejections.
- **建议修复**：Use one shared monotonic clock across endpoints.rs/http1.rs/row_get.rs/engine or have EndpointSet own all timestamps/accept relative durations; never mix OnceLock bases.
- **初检方式**：Tokio test with prober Err(NoReply), on_idle(0,start=10_000,now=10_000,urgent=true), wait >dead_after_ms: current stays Healthy because endpoints::now_ms()-10_000 saturates to 0; shared clock ejects.

### C065 [CONFIRMED] [medium] Observe mode skips would_eject and Congested for silent/idle probe failures
- **原始/归并来源**：claims B2-C18；raw findings R06-F4
- **原始 claim**：run_idle_probe wraps probe-result handling in `if self.mode == Mode::On`; in Observe it increments probe_total but never evaluates result, never calls eject (so would_eject stays 0), and never emits Congested; on_idle also only sets Suspect under On.
- **审核事实**：run_idle_probe awaits the probe then wraps the whole result match in `if self.mode == Mode::On`; in Observe nothing is evaluated, so eject() (whose Observe branch increments would_eject) is never reached from probe results and Congested is not counted. on_idle increments probe_total and only transitions Healthy->Suspect under On. Design DP-06 #8 requires observe mode to compute state and metrics as usual and record would_eject.
- **更正/准确表述**：In Observe mode run_idle_probe never evaluates probe outcomes, so silent/idle-probe would_eject and Congested are never recorded.
- **核实证据**：crates/kvs3-common/src/s3/endpoints.rs:392-403,546-584 (567-571),586-622; dev-docs/review_r5/design/data-plane.md:966
- **审核备注**：would_eject remains reachable in Observe via on_status/on_connect_fail/on_no_first_byte (dp_common.rs dp06_observe test), just not via idle probes.
- **影响**：Observe-mode validation gate (GN-03/GN-06) blind to stalled-connection/silent-probe blackholes: would_eject remains 0 and Congested uncounted, false-green before flipping endpoint_health on in R5.1.
- **建议修复**：Evaluate probe outcomes in Observe to update would_eject/congested metrics (and optionally state) without ejecting/excluding, or make eject state-independent Observe counting reachable; keep actual ejection On-only.
- **初检方式**：Unit test Mode::Observe prober Err(NoReply), run idle probe, assert would_eject==1 and Congested counted; current leaves both 0.

### C066 [CONFIRMED] [medium] on_status never resets connect_fails, allowing non-consecutive connect failures to eject
- **原始/归并来源**：claims B2-C19；raw findings R06-F5
- **原始 claim**：EndpointSet::on_status resets server_errs on non-5xx but not connect_fails; S3Store send_raw_opts records every response via on_status not on_rx/on_success, so two connect timeouts + successful response + one timeout reach connect_fail_limit=3 and eject despite non-consecutive failures.
- **审核事实**：on_status stores last_rx_ms and resets server_errs on non-500/502/504 but never touches connect_fails; only on_rx (535) and reset_counts via on_success reset it. send_raw_opts (HEAD/LIST/PUT/POST) reports every response via on_status only, so connect timeouts separated by successful responses accumulate to connect_fail_limit and eject. Design data-plane.md:824 defines connect_fails as consecutive failures.
- **更正/准确表述**：on_status does not reset connect_fails, so non-consecutive connect failures on paths that only report via on_status (send_raw_opts) still eject.
- **核实证据**：crates/kvs3-common/src/s3/endpoints.rs:673-692,533-543,700-711,628-640; crates/kvs3-common/src/s3/http1.rs:1904-1938 (1924-1925),2060-2065,2178-2179
- **审核备注**：Traced: on_rx(1000); 2x on_connect_fail(1500,false); on_status(200,1600); on_connect_fail(2100,false) -> connect_fails=3 -> eject. Connect timeouts only count after >=dead_after silence, which narrows the trigger.
- **影响**：Intermittent endpoint with failed connects interleaved with healthy HEAD/LIST/PUT responses ejected too early, causing unnecessary read outages and AllDown events; design defines connect_fails as consecutive.
- **建议修复**：Reset connect_fails on any received HTTP response in on_status and consider routing response liveness consistently through on_rx/on_success.
- **初检方式**：Sequence on_rx(0,1000); twice on_connect_fail(0,1500,false); on_status(0,200,1600); on_connect_fail(0,2100,false): current eject, fixed Healthy with connect_fails==1.

### C067 [CONFIRMED] [medium] put_conditional still exists with silent default and weak fallback, contrary to AV-02
- **原始/归并来源**：claims B2-C20；raw findings R06-F6
- **原始 claim**：ObjectStore::put_conditional retains a default implementation discarding if_match and doing normal put; S3Store::put_conditional ignores if_absent and CallOpts, MemoryStore's is non-atomic check-then-write, and kvcat conditional_put_epoch falls back to put_conditional on Unsupported, turning put_if_absent into unconditional PUT when if_match=None.
- **审核事实**：ObjectStore::put_conditional still exists with a default that drops if_match and performs an unconditional put (docs above it contradict this). S3Store::put_conditional honours if_match when Some but has no if_absent/CallOpts; MemoryStore::put_conditional is get_sync then put (non-atomic). kvcat state.rs falls back on StoreError::Unsupported from put_if_absent to put_conditional(if_match=None), i.e. an unconditional PUT. Design fleet.md AV-02 requires deleting put_conditional.
- **更正/准确表述**：put_conditional remains with a silent-degradation default and kvcat's Unsupported fallback turns put_if_absent into an unconditional PUT; MemoryStore's version is a non-atomic check-then-write.
- **核实证据**：crates/kvs3-common/src/s3/mod.rs:262-269,295-303; http1.rs:2592-2620; memory.rs:333-353; crates/kvs3-kvcat/src/state.rs:3830-3862; crates/kvs3-kvcat/src/lease.rs:291-302; crates/kvs3-common/src/tests/s3_memory.rs:97-115
- **审核备注**：Latent for known stores (S3/Memory/Leased implement put_if_absent and never return Unsupported); only a new ObjectStore impl would trigger the fallback.
- **影响**：On any store returning Unsupported, epoch creation can silently overwrite existing epoch file instead of Unsupported/degraded; MemoryStore check/write race; default is trap for future ObjectStore impls; legacy test exercises weak API.
- **建议修复**：Delete put_conditional and its default; make state.rs treat Unsupported as degraded/error (no unconditional PUT); remove/replace legacy MemoryStore test; make put_if_match/put_if_absent mandatory.
- **初检方式**：Fake ObjectStore returning Unsupported for put_if_absent shows state.rs fallback calling put_conditional(None) -> unconditional PUT; after fix returns degraded/error and sends no PUT; concurrent test demonstrates multiple winners on old put_conditional.

### C068 [CONFIRMED] [medium] AV-04 presigned delete expiry unimplemented: sign_window unused, no presign_query, delete_objects lacks CallOpts
- **原始/归并来源**：claims B2-C21；raw findings R06-F7
- **原始 claim**：CallOpts::sign_window exists but no production code reads it; sigv4.rs has no query-string presigner/verifier (no X-Amz-Expires/X-Amz-Signature), ObjectStore::delete_objects has no CallOpts parameter, and S3Store::delete_objects always uses header-signed call_bucket_fast, so the AV-04 10-second expiring presigned delete window cannot be set or verified (MemoryStore/mocks3 also unchecked).
- **审核事实**：CallOpts.sign_window is declared and defaulted to None but nothing reads it; sigv4.rs has no query-string presigner/verifier (verify_request requires an Authorization header; no X-Amz-Expires/X-Amz-Signature anywhere). ObjectStore::delete_objects takes no CallOpts and S3Store uses header-signed call_bucket_fast POST ?delete. AV-04 writer_epoch/quarantine exist, but the 10 s presigned-delete expiry (fleet.md (7)) is unimplemented.
- **更正/准确表述**：AV-04 presigned-delete expiry is unimplemented: sign_window unused, no presign_query, delete_objects has no CallOpts and is header-signed.
- **核实证据**：crates/kvs3-common/src/s3/mod.rs:19-28,307-311; http1.rs:2659-2693; sigv4.rs:613-680; dev-docs/review_r5/design/fleet.md:811,839
- **审核备注**：grep sign_window|presign|X-Amz-Expires across crates: only the field definition and `sign_window: None` initialisers. Severity lowered to medium: 20 s takeover quarantine already mitigates the common case; the residual is a >20 s pause between lease check and DELETE.
- **影响**：A paused old kvcat primary resuming after 20s takeover quarantine has no signature expiry bound on DELETE/POST and can delete objects rewritten by new primary, violating KPI-42/AV-04 safety model.
- **建议修复**：Implement SigV4 query presigning/verification with expiry, add CallOpts to delete_objects and LeasedStore, enforce expiry in mocks3 and MemoryStore, pass sign_window from LeasedStore::delete_objects.
- **初检方式**：grep sign_window/presign_query/X-Amz-Expires shows none used; unit test presigned POST ?delete with 10s window: valid passes, expired returns 403 and does not delete.

### C069 [CONFIRMED] [medium] Multi-endpoint failover skips HTTP error statuses for HEAD/LIST/PUT and legacy get_into
- **原始/归并来源**：claims B2-C23, B1a-C25；raw findings R06-F9, R02-F8
- **原始 claim**：send_raw_opts returns Ok(resp) immediately for any HTTP status so its failover loop only fails over on transport errors; get_into_rdma similarly returns when outcome.result.is_ok() (true for non-200 IntoResponse statuses when RDMA not uncertain), whereas DP-06 #7 allows GET/HEAD/LIST to switch endpoints after any failure. ALSO: S3Store read_timeout equals get_timeout_ms with total_timeout=None, while fetch_one sets an outer fetch_deadline of min(job deadline, now+get_timeout_ms) wrapping get_into_rdma. The inner timeout starts after connect/write, so the outer timeout fires first, dropping get_into_rdma before endpoint failover. Segment uses the same outer timeout; Ok responses including 5xx/408/429 return without failover.
- **审核事实**：send_raw_opts returns Ok(resp) for any status and fails over only on transport errors; get_into_rdma returns when result.is_ok() (any status unless RDMA-uncertain); get.rs maps 5xx/408/429 to FAIL_TRANSIENT with no failover or get_retries. Ranged get_range_into does fail over on non-200/206 (HttpError::HttpStatus at http1.rs:1163-1165). Engine sets read_timeout=get_timeout_ms, total_timeout=None; fetch_one wraps get_into_rdma in timeout_at(now+get_timeout_ms) started before connect/write, so an accept-then-blackhole endpoint hits the outer deadline first and the job fails without trying other endpoints.
- **更正/准确表述**：HEAD/LIST/PUT and legacy get_into never fail over on HTTP error statuses; the outer fetch deadline (get_timeout_ms) preempts inner read timeouts so blackholed endpoints are never skipped on get_into (segment path passes the same timeout as inner and outer).
- **核实证据**：crates/kvs3-common/src/s3/http1.rs:1904-1938,2057-2083,1487-1516,1163-1165,2146-2200; crates/kvs3-engine/src/lib.rs:2752-2758; get.rs:90-101,584-596,815-827,1164-1167; data-plane.md:964
- **审核备注**：Reviewer's ref '1228-1240 perform_range' is actually 1163-1165; substance holds. get.rs contains no note_retry/may_retry calls.
- **影响**：With two endpoints where one returns 500/404/403 and is not yet ejected, HEAD/LIST/PUT and legacy get_into return that error without trying healthy endpoint; inconsistent with ranged GET and stated failover contract; increases time-to-error and surfaces avoidable 404/5xx. | A first endpoint that accepts TCP then blackholes always fails the job at the object timeout without contacting a healthy endpoint; 5xx/408/429 responses also never try another endpoint or get_retries, truncating jobs.
- **建议修复**：Fail over on retryable HTTP statuses for GET/HEAD/LIST (and legacy get_into non-200 when not RDMA-uncertain) with per-call status rules; avoid changing conditional PUT/delete semantics silently. | Keep per-attempt/read timeout strictly below remaining object deadline or enforce deadline inside get_into_rdma/get_range_into so timeout returns and fails over; treat 408/429/5xx as endpoint-retryable.
- **初检方式**：Two stub endpoints (first 500/404, second 200): current sends only first; after fix second used. | Endpoint 1 accepts and never replies, endpoint 2 valid: assert endpoint 2 receives request before get_timeout_ms and GET succeeds; current sends one request and times out.
- **归并原因**：Same failover logic returns OK for HTTP error statuses and skips endpoint switch.

### C070 [CONFIRMED] [low] kvcat never installs DP-06 endpoint health and feature registry lacks endpoint_health
- **原始/归并来源**：claims B2-C26；raw findings R06-F12
- **原始 claim**：kvcat constructs S3Store in main.rs but never calls install_endpoint_health or set_probe_target, and kvcat features.rs has no endpoint_health entry, so kvcat's S3Store has endpoint_set=None and uses round-robin with no ejection/recovery despite DP-06 #9.
- **审核事实**：kvcat main.rs builds S3Store::with_http_config with a single endpoint and never calls install_endpoint_health or set_probe_target; no EndpointSet reference exists in kvcat; features.rs SPECS has no endpoint_health entry. The engine does install it (lib.rs:2780). Design data-plane.md DP-06 #9 and R5_DEV_PLAN.md:504 list endpoint_health for kvcat.
- **更正/准确表述**：kvcat never installs EndpointSet (no install_endpoint_health call, no endpoint_health feature), so DP-06 #9 is unimplemented for kvcat.
- **核实证据**：crates/kvs3-kvcat/src/main.rs:199-207; crates/kvs3-kvcat/src/features.rs:47-260 (no endpoint entry); crates/kvs3-engine/src/lib.rs:2775-2780
- **审核备注**：grep install_endpoint_health|EndpointSet in crates/kvs3-kvcat: none. Severity low: kvcat uses one endpoint, so the benefit is fail-fast rather than failover.
- **影响**：DP06-C1 unimplemented: blackholed kvcat S3 endpoint still waits full s3_timeout (default multi-second) per request instead of failing fast after ejection; kvcat cannot react to endpoint failure with shared health mechanism.
- **建议修复**：Add endpoint_health to kvcat feature specs/config, call set_probe_target(kv/_kvs3_probe/inst16) and install_endpoint_health with recovery_get=false (HEAD-only), add DP06-C1 test.
- **初检方式**：Start kvcat with blackhole S3 endpoint: current request latency stays at s3_timeout; after installing EndpointSet ejects and fails fast.

### C071 [CONFIRMED] [low] SO_RCVLOWAT reset result/state untracked; pool guard passed literal 1
- **原始/归并来源**：claims B2-C28；raw findings R06-F14
- **原始 claim**：SocketHint ignores setsockopt(SO_RCVLOWAT) return values and callers always invoke return_pooled_lowat(authority,stream,1) with literal 1 rather than tracking actual lowat; DP-12 Conn lowat state, closing on failed reset and lowat_leak/rx_wakeups metrics are absent so failed reset still pools socket.
- **审核事实**：SocketHint::set_rcv_lowat returns () and ignores the setsockopt result; recv_body resets with s.set_rcv_lowat(1) and callers pass literal 1 to return_pooled_lowat (675, 798), which only checks its argument. No lowat_leak or rx_wakeups metric exists although data-plane.md:1250 requires them.
- **更正/准确表述**：SO_RCVLOWAT reset result is untracked, pooling is gated on a hardcoded 1, and lowat_leak/rx_wakeups metrics are absent.
- **核实证据**：crates/kvs3-common/src/s3/row_get.rs:217-238,339-352,392,675,798; http1.rs:189-216; dev-docs/review_r5/design/data-plane.md:1250
- **审核备注**：grep lowat_leak|rx_wakeups in crates/python/deploy: none. Linux setsockopt(SO_RCVLOWAT) normally succeeds, so trigger probability is low.
- **影响**：If resetting SO_RCVLOWAT to 1 fails (or future caller forgets), connection with 512KiB low-water mark returns to pool; next small response may not become readable until timeout and lowat_leak metric cannot detect it; Linux setsockopt normally succeeds so trigger probability low.
- **建议修复**：Make set_rcv_lowat return Result, track actual lowat per connection, refuse pooling on reset failure, expose lowat_leak/rx_wakeups metrics.
- **初检方式**：Mock SocketHint failing reset-to-1 or inspect pool after recv_body error/cancellation: current return_pooled_lowat gets hardcoded 1 and pools; test invalid fd failure path asserts no pooling/metric increment.

### C072 [CONFIRMED] [low] Memory conditional-write concurrency test is false-green
- **原始/归并来源**：claims B2-C29；raw findings R06-F15
- **原始 claim**：The test memory_conditional_writes_are_atomic is a single join_all polled on one task for one round, not 64 concurrent tasks x 1000 rounds; put_if_match runs synchronously without yielding, so even non-atomic check-then-write passes, contrary to AV02-U1.
- **审核事实**：memory_conditional_writes_are_atomic builds 64 futures over put_if_match and polls them with one join_all on a single #[tokio::test] task for one round; put_if_match runs synchronously (put_sync_if, no await), so exactly-one-winner holds trivially. No put_if_absent contention, no multi-thread runtime, no 64x1000 rounds, no negative control. s3_memory.rs still tests legacy put_conditional.
- **更正/准确表述**：The MemoryStore conditional-write test is a single-round join_all on one task and cannot detect a non-atomic check-then-write, contrary to AV02-U1.
- **核实证据**：crates/kvs3-kvcat/src/tests/lease.rs:4-48; crates/kvs3-common/src/s3/memory.rs:355-368; crates/kvs3-common/src/tests/s3_memory.rs:97-115; dev-docs/review_r5/design/fleet.md:572
- **审核备注**：AV02-U1 requires 64 tasks x 1,000 rounds for both methods plus a red negative control on old put_conditional.
- **影响**：False confidence in conditional-put atomicity; does not exercise claimed race; regressions in MemoryStore::put_sync_if locking or future async check/write not caught.
- **建议修复**：Spawn real concurrent tasks on multi-thread tokio runtime for many rounds, assert exactly one Written per round for both put_if_match/put_if_absent, add negative control proving old put_conditional has multiple winners.
- **初检方式**：Replace put_sync_if with yield/check-then-write: current test falsely passes; new test fails it.

### C073 [CONFIRMED] [medium] CP-05 bf16 snapshot format undecodable by shared decoder and built synchronously on HTTP request path
- **原始/归并来源**：claims B2-C30；raw findings R07-F1
- **原始 claim**：kvcat can emit bf16 snapshot with flags 0b11, timeline and trailing crc32, but kvs3_common::snapfmt::decode_snapshot_bytes rejects any flag bit other than bit0 and only supports fuse16, so filter_bf16 returns 200 bytes no engine using common decoder can decode; bf16 path also builds O(N) synchronously on HTTP handler without snapcache.
- **审核事实**：encode_snapshot_bf16 writes flags 0b11, timeline and trailing crc32; kvs3_common snapfmt::decode_snapshot_bytes rejects any flag besides bit0 ('snapshot unknown flags') and supports only kind fuse16. Engine kvcat_client fetches /snapshot without ?filter and decodes with the common decoder; engine caps omit bf16. kvcat serves ?filter=bf16 only when filter_bf16 is on (default false) and rebuilds the filter synchronously per request without the snapshot cache. kvcat tests/bf16.rs has no encode/decode tests.
- **更正/准确表述**：kvcat's bf16 snapshot encoding cannot be decoded by the shared decoder, and when filter_bf16 is enabled it is built synchronously on the request path; latent at HEAD because the feature defaults to off.
- **核实证据**：crates/kvs3-kvcat/src/bf16.rs:225-253; crates/kvs3-common/src/snapfmt.rs:154-190 (183-185),43-55; crates/kvs3-kvcat/src/api.rs:334-343; state.rs:2456-2472; features.rs:97,309; crates/kvs3-engine/src/lib.rs:4239-4248; kvcat_client.rs:779-790; crates/kvs3-kvcat/src/tests/bf16.rs:1-37
- **审核备注**：Severity lowered from high to medium: filter_bf16 defaults to false (features.rs:309); becomes release-blocking at the documented R5.2 flip.
- **影响**：With filter_bf16=true (documented R5.2 flip), bf16 snapshot cannot be adopted by any engine; every /snapshot rebuilds full filter on request path violating CP-04 99.9%/no-O(N) requirements and risking latency/503s at 5-10M keys; memory cap for v1 snap-latest missing.
- **建议修复**：Implement Bf16/shared Filter enum in kvs3-common, extend snapfmt decoding for bit1/timeline/crc32 (validate crc, reject trailing), expose bf16 capability and request ?filter=bf16 only when negotiated, serve bf16 from cached snapshot pipeline, add encode/decode/truncation/crc/golden/sizing tests.
- **初检方式**：Pass kvcat encode_snapshot_bf16 bytes to common decode_snapshot_bytes: current Err('snapshot unknown flags'); add round-trip test and ensure api filter_bf16 response decodable and cached; measure no rebuild when cache fresh.

### C074 [CONFIRMED] [medium] SE-02 canonical key validation absent: parse_key_id permissive, strict_parse bypass, no KeyId/NsId types
- **原始/归并来源**：claims B2-C31, B3a-C18, B3b-C06；raw findings R07-F6, R08-F18, R10-F6
- **原始 claim**：kvs3-common has no KeyId/NsId strong types; parse_key_id accepts uppercase hex, leading-zero/plus group numbers and short hashes; validate_key_id accepts short hashes; kvcat validate_key_strict returns Ok unconditionally when strict_parse=false and when true only calls parse_key_id without canonical re-encoding, allowing non-canonical key ids into the directory in either mode. ALSO: validate_key_strict returns Ok immediately when strict_parse=false (default); claim/publish/state don't validate key canonicality, row len, class/durability enums or seg/mac; no strict_would_reject_total metric exists. ALSO: validate_key_strict uses permissive parse_key_id instead of canonical KeyId::parse_kid, accepts all keys when strict_parse=false rather than skipping invalid ones, and never emits strict_would_reject_total.
- **审核事实**：parse_key_id uses hex::decode (accepts uppercase) and u32 parse (accepts leading zeros and '+') with any non-empty hash length; validate_key_id re-encodes but key_id does not enforce 32 bytes, so 'ab-g1' passes. validate_key_strict returns Ok unconditionally when strict_parse=false (default) and, when true, only calls parse_key_id, so 'AA-g1'/'ab-g01' are accepted. claim/publish handlers and publish_with_seq validate nothing else (len/class/durability/seg). No strict_would_reject_total metric. A canonical KeyId exists in kvcat kernel.rs but is unused here; NsId does not exist and kvs3-common has neither.
- **更正/准确表述**：Key validation is permissive: parse_key_id/validate_key_id accept uppercase, non-canonical group and short hashes; validate_key_strict is a no-op by default and non-canonical in strict mode; no strict_would_reject_total; publish/claim skip len/enum validation. (KeyId exists in kvcat kernel.rs, unused; none in kvs3-common.)
- **核实证据**：crates/kvs3-common/src/key.rs:63-68,127-143,544-553; crates/kvs3-kvcat/src/api.rs:504-515,542-545,623-629; state.rs:2846-2880; crates/kvs3-kvcat/src/kernel.rs:6-30; features.rs:194,319
- **审核备注**：grep 'struct KeyId|struct NsId|strict_would_reject': only kernel.rs KeyId. Title's 'no KeyId/NsId types' is slightly overstated (kvcat has KeyId, unused; NsId absent). Severity medium: requires an authenticated data-token client.
- **影响**：Data-token client can publish/claim arbitrary key strings (empty key, short hashes like ab-g1, uppercase/leading-zero ids) into kvcat state; strict_parse=false default accepts all, strict_parse=true still accepts non-canonical forms; violates SE-02 invariant, leaves entries engine canonical key ids cannot match/deletable_row_key cannot delete, enabling state pollution/leaks and inconsistent GC/reconcile. | Default config admits arbitrary keys and attacker-controlled len/class/durability into directory; len corrupts present_bytes/tomb_bytes and GC accounting; poisoned entries. | Non-canonical keys such as AA-g1 or ab-g01 enter the catalog even in strict mode; non-strict invalid elements are accepted, violating SE-02/T2.
- **建议修复**：Implement SE-02 KeyId([u8;36])/NsId([u8;8]) and strict parse_kid (64 lowercase hex + '-g' + canonical decimal u32), from_offload requiring exactly 36 bytes; use before locks in kvcat; in non-strict mode skip invalid elements and increment strict_would_reject_total instead of inserting; add malformed-key property/fuzz tests both modes. | Validate all items at state boundary in both modes; strict returns 400 unchanged, non-strict skips invalid and increments strict_would_reject_total; enforce row_bytes/enums/seg/mac. | Enforce 64 lowercase hex plus canonical group; return 400 in strict mode, skip invalid elements and increment strict_would_reject_total otherwise.
- **初检方式**：Unit-test parse_key_id('AB-g01')/validate_key_id('ab-g1') currently Ok; run kvcat claim/publish with 'ab-g1' under strict_parse false/true inspect NsState; grep confirms no KeyId/NsId or strict_would_reject_total. | Default config publish/claim key 'foo', len=u32::MAX, unknown class; assert no entry and metric increments; strict_parse=true returns 400 unchanged. | Claim/publish AA-g1, ab-g01, short-g1 under strict_parse=true should 400; check metric.
- **归并原因**：Same permissive/noncanonical key validation and strict_parse no-op allow bad keys.

### C075 [CONFIRMED] [medium] proto.rs lags §3.4 wire fields and engine drops segmented tentative rows/ETA from kvcat deltas
- **原始/归并来源**：claims B2-C32；raw findings R07-F7
- **原始 claim**：Common proto types omit required §3.4 fields (TentativeKey owner16/eta_ms/rows/last16/last_eta_ms, Delta.timeline, PublishResponse seq/timeline, Heartbeat extension fields, RetireResponse seq/durable, ClaimRequest boot_id/est_ms), while kvcat sends segmented tentative entries when instance supplied and engine deserializes only key/ttl_ms and stores ttl as expiry/ETA, under-reporting tentative rows and returning claim TTL instead of transfer ETA.
- **审核事实**：Common proto types lack the listed fields: TentativeKey{key,ttl_ms}, Delta without timeline, PublishResponse{published,skipped}, HeartbeatRequest/Response without caps/boot_id/hb_seq/timeline/permits/durable_seq/offer, RetireResponse{tombstoned}, ClaimRequest without boot_id/est_ms. kvcat DeltaWire carries timeline and TentativeSeg{key,ttl_ms,owner16,eta_ms,rows,last16,last_eta_ms}; the engine sends its instance id, maps only (key,ttl_ms) into presence (expiry=now+ttl) and returns exp-now as ETA, so rows/eta are dropped.
- **更正/准确表述**：proto.rs lags the kvcat wire: segmented tentative rows/ETA, timeline, seq and extension fields are silently dropped by the engine's serde structs.
- **核实证据**：crates/kvs3-common/src/proto.rs:94-113,121-127,154-158,243-279,294-297; crates/kvs3-kvcat/src/claims.rs:140-151,500-540; state.rs:1534-1546,2666-2720; crates/kvs3-engine/src/lib.rs:3977-3980,4041-4044; presence.rs:503-518,576-584
- **审核备注**：serde ignores unknown fields (no deny_unknown_fields), so extra kvcat fields are discarded without error on the engine side.
- **影响**：For contiguous in-flight write run of N rows kvcat sends one TentativeSeg (key=first, rows=N, eta_ms/last_eta_ms); engine knows only first key (tentative_probe stops after 1 instead of N) and treats claim TTL (up to 60s) as transfer ETA; DP-10 tentative wait/ETA results, peer hints and newer wire tests wrong; other common consumers cannot see seq/timeline/retire/claim extension data.
- **建议修复**：Add all §3.4 optional/default fields to proto.rs and use in engine/kvcat; extend Presence tentative entries with rows/last16/eta_ms and expand segmented entries during delta application; add wire round-trip and segmented tentative_probe tests.
- **初检方式**：Deserialize kvcat TentativeSeg JSON via proto::TentativeKey shows rows/eta_ms/owner16/last16 dropped; Presence entry rows=3 eta_ms=250 tentative_probe over 3 keys returns (1, ttl-derived ETA) instead of (3,250); test Delta/PublishResponse/HeartbeatResponse JSON round-trip.

### C076 [CONFIRMED] [low] describe_key misclassifies canonical epoch and v1-frozen keys
- **原始/归并来源**：claims B2-C33；raw findings R07-F8
- **原始 claim**：describe_key never returns epoch for registry pattern _epoch/{bucket}.json and classifies kvcat-meta/{bucket}/v1-frozen/{ns}/state-latest.zst as meta-state-v1 because generic /state-latest.zst branch runs before v1-frozen.
- **审核事实**：describe_key: the '/_epoch/' arm sits inside the kvcat-meta block (key.rs:210-213) and the legacy check only matches *_epoch.json (215), so '_epoch/kv-tier1.json' returns None. Generic '/state-latest.zst' (193) and '/snap-latest' (190) precede '/v1-frozen/' (208), so v1-frozen keys are classified meta-state-v1/meta-snap-v1. The registry test (read_exec.rs:1438-1465) omits both families.
- **更正/准确表述**：describe_key misclassifies registry epoch and v1-frozen keys, and the engine registry test does not cover them; however describe_key has no production caller (test-only), so impact is latent.
- **核实证据**：crates/kvs3-common/src/key.rs:167-219 (arms 190,193,208,210-213,215); ci/keyspace.toml families epoch/v1-frozen; crates/kvs3-engine/src/tests/read_exec.rs:1438-1465
- **审核备注**：Extracted functions into a rustc harness: describe_key('_epoch/kv-tier1.json')=>None; 'kvcat-meta/kv-x/abc/v1-frozen/ns/state-latest.zst'=>Some("meta-state-v1"). grep: describe_key only referenced from read_exec.rs test; no kvcat/engine production use.
- **影响**：EN-25 family classification/diagnostics disagree with registry: epoch objects unclassified and v1-frozen attributed to meta-state-v1, potentially misreporting key-family metrics/IAM audit results; matching test false-green.
- **建议修复**：Classify '_epoch/{bucket}.json' outside/before kvcat-meta block, restrict epoch-legacy to exact kvcat-meta/_epoch.json key, and test v1-frozen before generic state/snap suffixes (or anchor patterns to ns-level layout); add epoch/epoch-legacy/v1-frozen/meta-probe/wal/snap/state and negative cases to registry test.
- **初检方式**：Call describe_key('_epoch/kv-tier1.json') => None and describe_key('kvcat-meta/kv-x/abc/v1-frozen/ns/state-latest.zst') => Some('meta-state-v1') at HEAD; compare ci/keyspace.toml families.

### C077 [CONFIRMED] [low] deletable_seg_key approves non-canonical segment object keys
- **原始/归并来源**：claims B2-C34；raw findings R07-F9
- **原始 claim**：deletable_seg_key only checks parse_segment_object_key succeeds and p.ns==ns; parse_segment_object_key accepts uppercase shard hex, short/non-hex inst16/job ids and leading-zero timestamps/counters with no canonical re-encoding equality check, so DeletableKey can be constructed for non-canonical seg keys.
- **审核事实**：deletable_seg_key (key.rs:406-415) only requires parse_segment_object_key success and ns match; no canonical re-encode (unlike deletable_row_key 361-373). parse accepts is_ascii_hexdigit shard dirs, u64/u32 parse with leading zeros/'+', arbitrary non-empty inst16/job_id. Live callers: gc.rs:838 and reconcile.rs:397 (segment_v1_unsafe only). No negative tests.
- **更正/准确表述**：deletable_seg_key approves non-canonical segment keys (uppercase shard hex, leading-zero/'+' ts/n, '..'); the cited inst16/job examples are also accepted by the canonical constructor, so they are not canonicality violations.
- **核实证据**：crates/kvs3-common/src/key.rs:406-415, 488-532, 534-542; callers crates/kvs3-kvcat/src/gc.rs:838, crates/kvs3-kvcat/src/reconcile.rs:397
- **审核备注**：rustc harness on extracted functions: seg/ns/AA/BB/1-inst-job-0.seg, seg/ns/aa/bb/1-!-!-0.seg, 0001-inst-job-00, +1-inst-job-0 all => Ok. tests/key.rs:255-283 tests only parse_segment_object_key/segment_object_key. Blast radius limited to seg/{ns}/ prefix and requires segment_v1_unsafe.
- **影响**：CP-01 DeletableKey assertion intended to guarantee kvcat deletes only canonical namespace keys; malicious/buggy reported seg string like seg/ns/AA/BB/1-!-!-0.seg approved for deletion, allowing non-canonical objects under seg/{ns}/ to be removed and contradicting canonical-key invariant.
- **建议修复**：Re-encode parsed parts to canonical segment key (lowercase hex, exact inst16/job_id classes/lengths, canonical decimal ts/n) and require equality before constructing DeletableKey like deletable_row_key; add CP-01-T3 property tests for segment/meta/row/probe constructors.
- **初检方式**：Call deletable_seg_key('ns','seg/ns/AA/BB/1-inst-job-0.seg') and ...'seg/ns/aa/bb/1-!-!-0.seg' both currently Ok; assert canonical re-encoding equality rejects them.

### C078 [CONFIRMED] [low] SlotLease safe API with unsafe Sync allows data races and aliased &mut references from safe code
- **原始/归并来源**：claims B2-C35；raw findings R07-F10
- **原始 claim**：SlotLease wraps cells in UnsafeCell and declares unsafe impl<T: Send> Sync/Send, while write_row/with_row/with_row_mut are safe &self methods dereferencing raw pointers, so safe callers can share Arc<SlotLease<T>> across threads, concurrently mutate same index, or nest callbacks to create conflicting &mut T and &T aliases (UB without unsafe).
- **审核事实**：SlotLease stores rows in UnsafeCell, declares unsafe impl<T: Send> Sync/Send (slot_lease.rs:14-15) and exposes safe &self write_row/with_row/with_row_mut that deref raw pointers (46-67). Nested with_row_mut+with_row aliasing compiles, and cross-thread same-row mutation via Arc loses updates. No callers outside kvs3-sync tests.
- **更正/准确表述**：SlotLease's safe &self mutators plus unsafe Sync are unsound (safe-code data races/aliasing); impact is contained because the type is only exercised by kvs3-sync unit/loom tests.
- **核实证据**：crates/kvs3-sync/src/slot_lease.rs:14-15,46-67; reexport crates/kvs3-sync/src/lib.rs:20; callers only crates/kvs3-sync/src/tests/slot_lease.rs
- **审核备注**：Compiled the real shim.rs+slot_lease.rs via #[path] harness: nested aliasing ran; 4 threads x100k with_row_mut(0,|v|*v+=1) yielded 239201/259707/261615 of 400000. Miri not installed on this toolchain, so no Miri run. planted_early_release cfg (72-75) is intentional.
- **影响**：Though repository callers are tests, crate publicly exports SlotLease; any safe cross-thread or nested access can trigger data races/UB; unsafe impl must not be violable by safe code.
- **建议修复**：Gate SlotLease to cfg(test)/private if only a model, or redesign API so ownership encoded (per-row &mut guard/token, &mut self methods, internal Mutex); never expose safe &self mutation/aliasing on Sync UnsafeCell container; add Miri/TSAN tests including concurrent same-row mutation.
- **初检方式**：Safe test spawning two threads calling Arc<SlotLease>::with_row_mut(0,|v|*v+=1) or nested with_row_mut/with_row under Miri/TSAN observes race/alias UB; static inspection slot_lease.rs:14,46-67.

### C079 [CONFIRMED] [low] xxh3 dispatch fails non-x86 build and safe with_kernel(Avx2) executes AVX2 without CPU check
- **原始/归并来源**：claims B2-C36；raw findings R07-F11
- **原始 claim**：Kernel::Avx2 is an unconditional enum variant but its match arms in do_accumulate/do_scramble are cfg-gated to x86/x86_64, so non-x86 targets (aarch64 Portable=NEON in DP-13 design) fail with non-exhaustive match; on x86_64 safe RowXxh3::with_kernel(len,Kernel::Avx2) calls #[target_feature(enable='avx2')] functions without is_x86_feature_detected!, and dp13_u1 unconditionally tests Avx2 causing SIGILL/UB on SSE2-only hosts.
- **审核事实**：Kernel::Avx2 is unconditional (xxh3.rs:53-57) while its match arms (188-189,196-197) are cfg-gated to x86/x86_64, so non-x86 builds hit E0004. with_kernel (244) is safe/pub and, for len>240, dispatches to #[target_feature(avx2)] fns without is_x86_feature_detected! (only in select_kernel:78). dp_common.rs:186-193 tests both kernels unconditionally.
- **更正/准确表述**：All assertions hold; however no aarch64 target is built in CI/Docker and with_kernel/Avx2 is only reached from tests (production uses runtime-detected select_kernel), so the defect is latent/build- and test-portability only.
- **核实证据**：crates/kvs3-common/src/xxh3.rs:53-57,76-82,186-200,244-262; crates/kvs3-common/src/tests/dp_common.rs:186-193
- **审核备注**：Simulated non-x86 cfg on a minimal match => error[E0004] non-exhaustive patterns. grep: is_x86_feature_detected only at xxh3.rs:78; no aarch64/arm64 in Dockerfile/CI; only x86_64 target installed locally.
- **影响**：Crate cannot build for aarch64 despite design's Portable path; safe API allows UB/illegal instruction on SSE2-only x86_64 and dp13 tests crash/fail; DP-13 SSE2 acceptance unmet and tests host-dependent.
- **建议修复**：Cfg-gate Avx2 variant or add Portable/wildcard arm non-x86; make with_kernel reject/fallback when avx2 unavailable via is_x86_feature_detected! or make forced-kernel construction unsafe; skip/assert portable in dp13 when !avx2; verify aarch64 cargo check and SSE2-forced test.
- **初检方式**：Cfg out x86-only match arm reproduces E0004; run dp13_u1 without AVX2 or with_kernel(1024,Avx2) on non-AVX2 hardware observes SIGILL; grep shows is_x86_feature_detected only in select_kernel.

### C080 [CONFIRMED] [medium] Loom build broken (non-const loom AtomicU64 in static) and gate/publish have no loom models
- **原始/归并来源**：claims B2-C37, B1b-C26；raw findings R07-F12, R04-F13
- **原始 claim**：`RUSTFLAGS='--cfg loom' cargo test -p kvs3-sync --release --lib --locked` fails at crates/kvs3-sync/src/lock.rs:10 because under cfg(loom) shim AtomicU64 is loom::sync::atomic::AtomicU64 whose new() is not const for a static; additionally all gate.rs/publish.rs tests are cfg(not(loom)), so loom covers only job_state/slot_lease, not DP-07 PermitGate or DP-15 PublishQueue models. ALSO: Nightly loom covers only JobState/SlotLease; missing PermitGate DP07-L1, PublishQueue DP15-L1, readiness bitmap DP15-L2 and relaxed-settle DP03-L2 models; missing AV-06 tests for concurrent start/close, poison->FAILED, per-FFI panic, Drop/prefault/RDMA; the test close helper swallows BaseException.
- **审核事实**：Under --cfg loom, shim re-exports loom atomics and lock.rs:10 `static POISONED_TOTAL: AtomicU64 = AtomicU64::new(0)` fails E0015; the exact nightly command does not compile. Only job_state.rs and slot_lease.rs have cfg(loom) tests; gate.rs/publish.rs tests are cfg(not(loom)). No PermitGate/PublishQueue/readiness models or planted settle variant. AV-06 has one test; test_engine.py:15-19 swallows BaseException.
- **更正/准确表述**：Nightly loom job is broken at compile time and, even if fixed, models only JobState/SlotLease; PermitGate, PublishQueue, readiness bitmap and relaxed-settle models plus AV06-E4/E6/E7/U1-style tests are absent, and the python close helper hides close() panics.
- **核实证据**：crates/kvs3-sync/src/lock.rs:7,10; shim.rs:6-11; tests/gate.rs:18,42,71; tests/publish.rs:3,34; tests/job_state.rs:168-170; tests/slot_lease.rs:92-96; .github/workflows/nightly-robust.yml:17-25; tests/engine/test_engine.py:15-19; crates/kvs3-engine/src/tests/read_exec.rs:819-842
- **审核备注**：Ran CARGO_TARGET_DIR=/tmp/opencode/loom-target RUSTFLAGS=--cfg loom cargo test -p kvs3-sync --release --lib --locked: E0015 at lock.rs:10 plus unused-import warnings in tests/gate.rs and tests/publish.rs. grep 'planted_' shows only planted_early_release; no supervise/concurrent start-close tests found.
- **影响**：Loom verification job red at compile time so model-checked concurrency claims never run; even after build fix gate/publish can regress undetected; false verification for DP-03/DP-07/DP-15/AV-06. | Races and lifecycle leaks above pass CI green: single-thread bitmap tests refresh every toggle, no loom exercises gate/publish/readiness, and close panics/leaks are hidden by BaseException swallowing.
- **建议修复**：Use std::sync::atomic::AtomicU64 with std Ordering for process-wide diagnostic counter even under loom (or cfg-gate appropriately) so crate compiles under --cfg loom; add #[cfg(loom)] models/tests for PermitGate acquire/guard-drop/cancel/set_limit and PublishQueue push/pop_batch/requeue; run exact nightly command in CI locally. | Add loom models and planted negative variants for PermitGate, PublishQueue, block/hot readiness and settle; add AV06-E1..E7 engine tests; stop swallowing BaseException in test close helpers.
- **初检方式**：Run loom command at HEAD fails E0015 lock.rs:10; after fix grep gate.rs/publish.rs shows zero cfg(loom) tests. | CI loom runs new models/negative variants and fails on planted defects; lifecycle/fault tests fail on current code.
- **归并原因**：Same loom models missing or build broken for gate/publish coverage.

### C081 [CONFIRMED] [high] GC data deletes bypass delete_checked quarantine/audit
- **原始/归并来源**：claims B3a-C01, B3b-C21, B5c-C03；raw findings R08-F1, R11-F2, R20-F3
- **原始 claim**：gc_tick issues data-bucket DELETEs through delete_on directly (gc.rs:958), bypassing delete_checked's delete_mode=audit guard and deletes_allowed takeover quarantine (deleter.rs:65-86); other callers use delete_checked. ALSO: The main GC tombstone purge batch calls delete_on directly instead of delete_checked, so deletes_allowed() 20 s takeover quarantine and delete_mode=audit are bypassed for data-bucket deletions. ALSO: Main GC purge calls deleter::delete_on directly instead of delete_checked, bypassing delete_mode=audit and deletes_allowed takeover-quarantine guards.
- **审核事实**：gc_tick's tombstone purge calls deleter::delete_on directly (gc.rs:958) with no lock or policy check; the delete_mode=audit and deletes_allowed() quarantine guards exist only in delete_checked (deleter.rs:73-80). gc.rs's only delete_checked call is ns-reclaim meta deletion (360). No gc_tick-level audit/quarantine check or test exists.
- **更正/准确表述**：GC data-bucket purges bypass audit mode and the 20 s takeover quarantine; design delete_round requires deletes_allowed() plus delete_checked.
- **核实证据**：crates/kvs3-kvcat/src/gc.rs:958 (delete_on), 360 (delete_checked); crates/kvs3-kvcat/src/deleter.rs:47-62,65-86; state.rs:1811-1825
- **审核备注**：Static inspection; grep delete_mode/deletes_allowed/in_takeover_quarantine shows no use in gc.rs. Design catalog.md:1393 delete_round checks deletes_allowed() and uses delete_checked. Only audit test is tests/deleter.rs:56 for delete_checked, none for gc_tick.
- **影响**：During 20s post-takeover quarantine GC deletes due tombstones; in audit mode GC physically deletes data objects while other paths suppress deletes, inconsistent with design. | During post-takeover quarantine GC can delete objects re-published by the new primary; audit mode still physically deletes. | Audit mode still deletes physical objects; during 20s AV-04 quarantine bulk deletes can remove objects re-published by the other writer (RC-72/RC-75 data-loss class).
- **建议修复**：Route GC deletes through delete_checked/CP-12 delete_round enforcing deletes_allowed and audit policy across all callers. | Route all GC data-bucket deletes through delete_checked or explicit quarantine/audit guard and add a single guarded entry point. | Route all GC purges through delete_checked or enforce guards inside delete_on; add tests asserting zero S3 deletes in audit/quarantine.
- **初检方式**：MemoryStore test: seed due tombstone, start_takeover_quarantine(now), run gc_tick, assert no delete_objects; repeat for delete_mode=audit. | GC due purges during quarantine or audit mode must issue zero delete_objects calls. | Run gc_tick in audit mode and with quarantine_until_ms future; assert delete_objects not called; grep direct delete_on callers.
- **归并原因**：Same GC purge calls delete_on directly, bypassing delete_checked audit/quarantine guards.

### C082 [CONFIRMED] [high] GC delete planning state/gen-blind; republish during DELETE loses object
- **原始/归并来源**：claims B3a-C02；raw findings R08-F2
- **原始 claim**：gc_tick removes due tombstones and plans deletes, releases lock for async DELETE, and rechecks only ObjState::Tomb afterwards; publish_with_seq accepts a Tomb key and marks Present without claim, so republish can interleave.
- **审核事实**：Due tombstones are removed from the due index under a write lock (gc.rs:677-795), targets resolved under a read lock (806-861), DELETE issued with no lock (958), then only `matches!(obj.state, Tomb{..})` is rechecked before purge (1010-1045). insert_present_impl's Tomb branch (state.rs:923-951) flips any Tomb to Present with no claim or in-flight-delete check. ObjState has only Present/Tomb.
- **更正/准确表述**：GC delete planning is state/gen-blind: a publish landing while a tombstone DELETE is in flight leaves a Present directory entry whose object was just deleted.
- **核实证据**：crates/kvs3-kvcat/src/gc.rs:677-795,806-861,958,1010-1045; crates/kvs3-kvcat/src/state.rs:87-91,682-687,836-951
- **审核备注**：Static trace of gc_tick and insert_present_impl; grep for DEL_INTENT/Deleting/gen fields in state.rs ObjState: none. No test interleaving publish with delayed delete found.
- **影响**：Republish during in-flight DELETE leaves directory Present with object removed; post-delete check skips purge, permanently pointing at missing object (CP-12-T1/RC-72).
- **建议修复**：Implement CP-12 take_due/still_deleting/settle with Deleting state, durable intent, generation recheck, and explicit publish/delete conflict handling.
- **初检方式**：Delay delete_objects; publish same key while tombstone delete in flight; assert object survives and directory never Present after deletion.

### C083 [CONFIRMED] [medium] GC tombstone and delta append use separate locks
- **原始/归并来源**：claims B3a-C03；raw findings R08-F3
- **原始 claim**：Temp-TTL and LRU GC apply tombstones under short write locks, collect removed keys, then reacquire locks to append remove deltas; a publish between scopes appends add then stale remove while state is Present.
- **审核事实**：Temp-TTL tombstones are applied under one write-lock scope (gc.rs:498-542) and LRU eviction under another (547-590), collecting keys in per_ns; a third scope (594-602) reacquires the lock and calls append_delta(vec![], removes), which has no state check (state.rs:501). A publish between scopes appends an add and sets Present, then GC appends a stale remove.
- **更正/准确表述**：Tombstone deltas for TTL/LRU eviction are emitted in a separate lock scope from the state change, so a concurrent publish can yield add followed by a stale remove while the key is Present.
- **核实证据**：crates/kvs3-kvcat/src/gc.rs:492-542,547-590,594-602; crates/kvs3-kvcat/src/state.rs:501-517,682-714,923-951
- **审核备注**：Static inspection of lock scopes in gc_tick; apply_tombstone emits no delta (comment at state.rs:769), confirming removals are only appended at 600.
- **影响**：ChangeLog can show add(N+1) then remove(N+2) while NsState is Present; delta consumers drop healthy keys until snapshot/republish.
- **建议修复**：Emit tombstone deltas under the same write lock as apply_tombstone, or revalidate key/state before appending; add concurrent-publish test.
- **初检方式**：Barrier test: tombstone in lock scope, publish, then delta append; assert no remove follows add and log matches Present.

### C084 [CONFIRMED] [high] Reconcile blind-deletes HEAD-404 and invalid-metadata objects
- **原始/归并来源**：claims B3a-C04；raw findings R08-F4
- **原始 claim**：reconcile_ns adds HEAD-404 Missing and invalid-metadata keys to invalid_keys and after the listing loop physically deletes them via delete_checked/purge with no generation/claim recheck; HEAD 404 is not ignored as CP-13 requires.
- **审核事实**：reconcile_ns pushes HEAD-404 keys (non-temp, non-truncated) into invalid_keys (reconcile.rs:193-199) and invalid-metadata keys into both orphan_keys and invalid_keys (205-212); after the listing loop it physically deletes them via delete_checked with no re-HEAD/generation/claim recheck (250-275). Design CP-13 says 404 must be ignored and invalid metadata becomes Tomb(Orphan).
- **更正/准确表述**：Reconcile blind-deletes objects observed as HEAD-404 or invalid-metadata earlier in the round; the window spans the rest of the round.
- **核实证据**：crates/kvs3-kvcat/src/reconcile.rs:193-212,235-249,250-275; design dev-docs/review_r5/design/catalog.md:1515-1518 (CP-13 table), CP-13-T1
- **审核备注**：Static inspection; delete_checked only adds audit/quarantine guards, not a freshness recheck. Design doc explicitly labels current behavior as baseline mis-deletion (CP-13-T1).
- **影响**：Object rewritten between HEAD and batch DELETE is deleted (RC-75); invalid metadata should enter CP-12 Tomb(Orphan), not immediate blind deletion.
- **建议修复**：Ignore HeadOutcome::Missing; convert invalid metadata to Tomb(Orphan) handled by CP-12; never batch physical deletes from earlier HEAD/list observations.
- **初检方式**：Failpoint HEAD test: overwrite object after HEAD 404/Invalid before delete batch; assert new object survives and no DELETE issued.

### C085 [CONFIRMED] [medium] Truncated reconcile misses Tomb restore and clears truncated after one pass
- **原始/归并来源**：claims B3a-C05；raw findings R08-F5
- **原始 claim**：reconcile_ns treats Present and Tomb as already_known, never HEADs Tomb keys in truncated namespaces to restore objects rewritten later, never checks Present keys absent from LIST, and clears st.truncated after one unsharded pass.
- **审核事实**：already_known treats Present and Tomb identically (reconcile.rs:149-155), so Tomb keys in truncated namespaces are never HEADed to restore later rewrites; there is no reverse present-not-in-LIST check; ListEntry.last_modified (s3/mod.rs:219) is unused here; and st.truncated is cleared after one unsharded pass (296-301).
- **更正/准确表述**：Truncated-namespace reconcile neither restores rewritten Tomb keys nor detects missing Present keys, and clears the truncated marker after a single unsharded pass.
- **核实证据**：crates/kvs3-kvcat/src/reconcile.rs:149-155,296-301; crates/kvs3-common/src/s3/mod.rs:213-220; design catalog.md CP-13 §2
- **审核备注**：grep last_modified in reconcile.rs: no hits. Impact is mostly extra misses/orphan deletion rather than user-data loss, hence medium.
- **影响**：After WAL truncation lost a rewrite, rewritten Tomb object is ignored and later GC-deleted; missing Present keys undetected; CP-13-T2 cannot pass.
- **建议修复**：Implement sharded reconcile with completion bitmap, reverse present-not-in-LIST check, HEAD Tomb keys restoring if LastModified newer, clear truncated after all shards.
- **初检方式**：Truncated ns with Tomb+newer S3 object and Present missing from S3; reconcile should flip states and keep truncated until completion.

### C086 [CONFIRMED] [medium] Verify corrupt report short-circuits on matching HEAD metadata
- **原始/归并来源**：claims B3a-C06；raw findings R08-F6
- **原始 claim**：verify_one returns Some(false) for corrupt reports whenever HEAD length and x-amz-meta-kv-xxh3 match, without GETting body; item.reason is unused, verify_kind dead, and 404 reports skip bucket LIST max-keys=1 check.
- **审核事实**：verify_one (gc.rs:130-183): HEAD 404 => Some(true); non-corrupt with 200 => false; corrupt reports with matching content-length and x-amz-meta-kv-xxh3 => Some(false) without GET. No bucket LIST check for 404. item.reason is never read; verify_kind (verify.rs:48-55) has no production caller. Design CS-03 requires body GET for xxh3, LIST for 404, never for mac.
- **更正/准确表述**：Corrupt-report verification is short-circuited by matching HEAD metadata, so body corruption with intact headers is never confirmed; reason-specific verification (CS-03) is not wired.
- **核实证据**：crates/kvs3-kvcat/src/gc.rs:130-183,213-222; crates/kvs3-kvcat/src/verify.rs:48-55; state.rs:1400-1408 (PendingVerify.reason)
- **审核备注**：Static inspection; grep verify_kind/note_reporter_verdict shows only definitions and tests/verify.rs. Design catalog.md:1580-1584 documents the baseline gap.
- **影响**：Body-corrupted object with matching headers is always rejected, so CS-03-T1 fails; header-only reasons and mac mishandled.
- **建议修复**：Dispatch by reason: xxh3 always GET/recompute body hash; 404 requires HEAD 404 plus LIST max-keys=1; mac never confirms; use verify_kind in production.
- **初检方式**：Matching metadata but flipped body bytes with reason=xxh3 must tombstone; 404 with LIST error must not tombstone.

### C087 [PARTIAL] [medium] Verify verdicts lack generation/reporter isolation
- **原始/归并来源**：claims B3a-C07；raw findings R08-F7
- **原始 claim**：PendingVerify lacks a generation field; verify_pending_tombstones calls tombstone after async checks without gen/state recheck, and production never calls note_reporter_verdict so reporters map is never isolated.
- **审核事实**：PendingVerify (state.rs:1400-1408) has no generation field and note_reporter_verdict (1889) is never called in production while reporter_isolated is consulted (3063-3064), so isolation can never trigger. However tombstone() -> apply_tombstone only acts on Present (state.rs:682-687), and expected len/xxh3 is re-read at verification time (gc.rs:213-222); a stale verdict can only hit a republish landing between the async HEAD/GET and the write lock at gc.rs:251.
- **更正/准确表述**：Verify verdicts carry no generation and are applied without a content/generation recheck (only a Present-state check), so a republish racing the final lock acquisition can be tombstoned; reporter isolation is dead because note_reporter_verdict is never called.
- **核实证据**：crates/kvs3-kvcat/src/state.rs:1400-1408,1878-1894,3063-3064,682-687; crates/kvs3-kvcat/src/gc.rs:213-222,247-259
- **审核备注**：Static inspection; grep note_reporter_verdict: only definition at state.rs:1889. The 'without state recheck' wording is inaccurate; the race window is narrow.
- **影响**：Stale verdict can tombstone a republished Present object (CS-03-T3); bad reporter is never isolated (CS-03-T2).
- **建议修复**：Carry gen/intended state in PendingVerify; recheck under lock; call note_reporter_verdict for each verdict and recheck reporter_isolated.
- **初检方式**：Race verify with republish; assert object remains. Feed 20 rejected verdicts via production path; assert isolation.

### C088 [CONFIRMED] [medium] CP-12 state machine dead; legacy 10-failure poison live
- **原始/归并来源**：claims B3a-C08, B5c-C04；raw findings R08-F8, R20-F4
- **原始 claim**：DeleteEntry/DeleteOutcome/DeleteMode::On have no non-test callers; live ObjState lacks Deleting/reason/flags, claim_full returns tombstoned for all Tomb except quarantine, and gc_record_delete_failure permanently isolates after 10 failures. ALSO: delete.rs DeleteEntry/DeleteState/backoff is never referenced outside its tests; delete_mode only special-cases 'audit', and claim_full treats any Tomb outside quarantine as tombstoned regardless of delete_mode or revivability.
- **审核事实**：delete.rs is referenced only by lib.rs:9 and tests/delete.rs; DeleteMode/DeleteEntry have no live callers. features.delete_mode is checked only for "audit" (deleter.rs:74). claim_full maps any non-quarantine Tomb to "tombstoned" (state.rs:2813-2818). gc_record_delete_failure isolates after GC_RETRY_MAX_FAILURES=10 (state.rs:30,633-642); access reports keep poisoned keys isolated (3036-3045).
- **更正/准确表述**：The CP-12 delete state machine is dead code; delete_mode=on behaves as legacy, and a tombstone whose delete fails 10 times (~20 min of backoff) is never retried until republished. Note: POST /v1/admin/gc/retry clears gc_retry but does not reinsert keys into due indexes, so it does not actually retry them.
- **核实证据**：crates/kvs3-kvcat/src/delete.rs:1-60; crates/kvs3-kvcat/src/lib.rs:9; deleter.rs:74; state.rs:30,619-662,2813-2818,3036-3045; api.rs:971-989
- **审核备注**：grep DeleteEntry/DeleteMode/delete:: outside delete.rs: only lib.rs and tests. Backoff 5s..300s capped; 10 failures ≈ 20 min. No durable intent, so no data-loss path by itself; hence medium.
- **影响**：No durable DEL_INTENT, Deleting state, generation review, X-7 resurrection/backoff; after 10 failures key is never retried and claim returns tombstoned (RC-30/CP-12-T4). | ADR-15 Present->Tomb->Deleting->PURGE durable intent, generation recheck, LRU/TTL revival and parked accounting are inactive; crashes between S3 delete and catalog update replicate RC-72/RC-30; delete_mode=on silently legacy.
- **建议修复**：Wire CP-12 state machine (DEL_INTENT/PURGE, Deleting, generation, reason/flags, backoff/quarantine) into live path or mark unimplemented; remove 10-failure poison. | Wire DeleteEntry state machine into GC/claim/publish/persistence, persist DEL_INTENT before delete, implement revival/tombstone rules per delete_mode, add crash-recovery tests.
- **初检方式**：AccessDenied >30min simulated: assert X-7 claim/backoff retries; delete_mode=on persists DEL_INTENT before DELETE and shows Deleting. | Grep DeleteMode/DeleteEntry usage; claim an LRU/TTL Tomb in delete_mode=on and assert 'exists' and DEL_INTENT persisted before S3 delete.
- **归并原因**：Same CP-12 delete state machine unused and legacy delete behavior remains.

### C089 [CONFIRMED] [medium] publish_with_seq lacks SE-02 ownership/content checks
- **原始/归并来源**：claims B3a-C09, B3b-C08；raw findings R08-F9, R10-F8
- **原始 claim**：publish_with_seq only rejects keys claimed by another owner; insert_present_impl overwrites existing Present with different content metadata and accepts any Tomb without checking reason/unrecoverable/delete_mode or 20s cleared quarantine. ALSO: publish_with_seq only rejects competing claims; insert_present_impl unconditionally replaces differing Present rows and accepts publishing over any Tomb without a claim; Deleting is not distinguished.
- **审核事实**：publish_with_seq (state.rs:2846-2898) only rejects segment_v1 keys and conflict_owner mismatches (claims.rs:551-557). insert_present_impl overwrites a Present row with differing xxh3/len/class/parent (886-922) and accepts any Tomb (923-951) with no claim, reason, delete_mode or quarantine check; there is no Deleting state. The api.rs publish handler adds no ownership check.
- **更正/准确表述**：publish lacks SE-02 ownership: differing Present content is silently replaced and any Tomb is resurrected without a claim or tombstone-reason/quarantine policy.
- **核实证据**：crates/kvs3-kvcat/src/state.rs:2846-2898,836-951; crates/kvs3-kvcat/src/claims.rs:551-557; crates/kvs3-kvcat/src/api.rs:600-642; design catalog.md SE-02 §3 table (line 923-928)
- **审核备注**：Static inspection. Requires a data-token holder to publish mismatched metadata (buggy/malicious client); no data-token bypass found, hence medium.
- **影响**：Token holder can replace published row with mismatched content metadata without claim, causing corrupt/mis-keyed reads; CP-12 needs_claim/deleting/unrecoverable tombstone rules bypassed. | Any data token can overwrite another producer's committed Present object or resurrect missing/corrupt/orphan tombstones without a claim, corrupting cache integrity.
- **建议修复**：Implement SE-02 ownership: reject content changes with conflict, require claim where specified, reject Deleting, enforce tombstone reason/quarantine, emit per-reason metrics. | Apply the ownership table: reject differing Present, require valid claims for missing/corrupt/orphan Tomb, handle Deleting, emit rejection metrics and table tests.
- **初检方式**：Table tests across absent/Present-same/Present-different/Tomb(reason)/Deleting/claim; assert conflict/no change and needs_claim where required. | SE-02-T3: differing xxh3 publish without claim returns conflict via publish_rejected_total and leaves object unchanged.
- **归并原因**：Same publish_with_seq lacks ownership/content checks, overwriting Present and accepting Tomb.

### C090 [CONFIRMED] [medium] Same-content durable-to-temp publish indexed with old t_store
- **原始/归并来源**：claims B3a-C10；raw findings R08-F10
- **原始 claim**：insert_present_impl's same-object branch accepts durable-to-temp conversion, calls temp_index_add with the old durable t_store and leaves t_store unchanged, so GC TTL immediately expires it.
- **审核事实**：In the same-content branch, a durability change to Temp calls temp_index_add(key, old.t_store) (state.rs:879-884) and sets o.durability=Temp (892) while t_store is unchanged. The GC TTL loop (gc.rs:495-535) tombstones temp_index entries with t_store <= cutoff, so the row expires immediately; later deletion targets dur.bucket(), i.e. the temp bucket, while the object resides in the main bucket.
- **更正/准确表述**：Same-content durable-to-temp republish is indexed with the stale durable t_store, making the row immediately TTL-eligible and removing it from the catalog (object orphaned or deleted) instead of being ignored per SE-02.
- **核实证据**：crates/kvs3-kvcat/src/state.rs:871-897 (879-884,892); crates/kvs3-kvcat/src/gc.rs:495-535,848-856; design catalog.md:926
- **审核备注**：Static inspection; requires mixed durability for the same key, so medium.
- **影响**：Durable object receiving same-content temp publish becomes immediately TTL-eligible and is tombstoned/deleted though SE-02 says durable-to-temp is ignored; index/object t_store inconsistent.
- **建议修复**：Ignore durable-to-temp same-content publishes as designed, or update all fields consistently; test durable-to-temp and temp-to-durable.
- **初检方式**：Durable at t_store=100 then later same-content temp publish; assert GC does not expire; temp-to-durable clears temp_index.

### C091 [CONFIRMED] [low] Duplicate claim keys corrupt ClaimTable bitmaps
- **原始/归并来源**：claims B3a-C11；raw findings R08-F11
- **原始 claim**：ClaimTable::grant_full treats duplicate keys in one request as independent indices, marking both; by_key.insert keeps only the last index, so on_published/release clears only that one and leaves the first open bit. API does not deduplicate.
- **审核事实**：ClaimTable::grant_full loops keys by index, marks open bit for every occurrence (by_key is updated only after the loop), then by_key.insert keeps the last (bid,idx). on_published/release remove by_key and clear only that idx; the first bit stays open until TTL expiry. state.rs claim_full and api.rs claim (518-560) do no dedup.
- **更正/准确表述**：Duplicate keys in one claim request produce two open bits but one by_key mapping; publish/release clears only the last index, leaving a stale open bit (inflated open_count, key advertised as tentative, legacy st.claims re-synced) until batch TTL expiry. Bounded, client-triggered.
- **核实证据**：claims.rs:242-288 (mark_granted idx at 281, by_key.insert at 287), on_published 304-313, release 319-343, open_count 620; state.rs:2788-2843 claim_full; api.rs:518-560
- **审核备注**：Read grant_full/on_published/release/expire; grep found no dedup in api.rs/claims.rs; no duplicate-key test in src/tests/claims.rs or api.rs.
- **影响**：Duplicate-key claim returns multiple grants, inflates open_count, advertises published key in tentative segments until expiry, wrong gone_ver/accounting.
- **建议修复**：Deduplicate/normalize keys per request or reject 400; ensure one index/bit/result per unique key; property tests.
- **初检方式**：Test grant_full([k,k]) then on_published(k): open_count==0, no tentative entry; same for release/expire.

### C092 [CONFIRMED] [medium] Delta log ignores delta_log_max_changes and emits per-object seqs
- **原始/归并来源**：claims B3a-C12；raw findings R08-F12
- **原始 claim**：delta_log_max_changes (default 131,072) is parsed but never read outside features.rs; append_delta trims by entry-count capacity (8,000), and publish_with_seq inserts objects one by one, emitting a seq/delta per object.
- **审核事实**：delta_log_max_changes is parsed (features.rs:424-425) and stored (279, default 313) but never read elsewhere. append_delta trims by log_capacity entries (cfg delta_log_capacity=8000). publish_with_seq calls insert_present per object; insert_present_impl emits append_delta (seq+1) per inserted object.
- **更正/准确表述**：delta_log_max_changes is a dead knob even in snapshot_mode=auto (design says it replaces delta_log_capacity there); delta window is 8000 log entries and each published object consumes one seq/delta.
- **核实证据**：features.rs:131-139,279,313,424-425; state.rs:501-517 append_delta, 836-962 insert_present_impl (append_delta at ~924,949,967), 2846-2908 publish_with_seq; config.rs:60-62
- **审核备注**：grep -rn delta_log_max_changes crates/ -> only features.rs. Design catalog.md:510 conditions the knob on snapshot_mode=auto; implementation ignores it in all modes.
- **影响**：Under write traffic delta covers ~8,000 mutations instead of ~131k window; engines reload snapshots via 410 too_far_behind; 4,096-object publish allocates 4,096 seqs (G-2).
- **建议修复**：Implement CP-04 key-change counting consuming delta_log_max_changes and batch a publish into one commit/seq/delta.
- **初检方式**：Test 10,000 key changes still within delta(since=0) cap; 4,096-object publish yields one seq/delta.

### C093 [CONFIRMED] [low] settle_permits returns early when get_total==0, skipping PUT ledger
- **原始/归并来源**：claims B3a-C13；raw findings R08-F13
- **原始 claim**：Arbiter::settle_permits returns immediately when get_total==0 after clearing GET fields, before the PUT ledger block, even though get_permits_total=0 and put_permits_total are independently valid.
- **审核事实**：settle_permits returns when cfg.get_total==0 after resetting GET fields, before the PUT ledger block; output() then yields put_permits=None for put_controlled members since last_put_give is never set. features allow get_permits_total=0 with put_permits_total>0 (independent 0..=1024 ranges). Tests only use get_total=56.
- **更正/准确表述**：With get_permits_total=0 and put_permits_total>0, PUT permit ledger is never computed and put_permits stays None (non-default config edge case).
- **核实证据**：shares.rs:598-606 early return; PUT ledger 697-753; output 760-770; features.rs:381-385; state.rs:1673-1674
- **审核备注**：Read settle_permits/output; grep get_total in src/tests/shares.rs shows only 56. Non-default config required, hence low severity.
- **影响**：With get_total=0 and put_total=28, settle_permits never writes last_put_give; put_permits stays None, silently breaking PUT permit control.
- **建议修复**：Skip only GET computation when get_total==0; continue to PUT ledger; test get_total=0/put_total>0.
- **初检方式**：Arbiter get_total=0/put_total=28, heartbeat put_backlog>0; assert put_permits Some(expected).

### C094 [CONFIRMED] [medium] v2 WAL damage/transient errors mishandled; boot ignores damaged_wal and gap lookahead
- **原始/归并来源**：claims B3a-C14；raw findings R08-F14, R09-F8
- **原始 claim**：read_wal turns any transient GET error into Damaged and only looks one id ahead for gaps; recover_v2 sets damaged_wal, but v2 boot returns truncated None and ignores damaged_wal, marking namespace Ready without CP-11 truncation/ReadOnly rewrite or fork reset.
- **审核事实**：read_wal maps any get_bytes Err to WalEnd::Damaged without retry and probes only id+1 on 404. recover_v2 sets damaged_wal=true but load_ns_boot_once's v2 branch returns truncated:None and never reads damaged_wal. Impact is latent at HEAD because no production code writes v2 WAL segments.
- **更正/准确表述**：Transient S3 GET errors are treated as WAL damage, gap lookahead is 1 id, and v2 boot ignores damaged_wal (no truncation/ReadOnly/fork reset). Latent until v2 WAL writes are wired.
- **核实证据**：persist2/io.rs:249-331 (lookahead 298-299, Err->Damaged 318-326); runtime.rs:601-637 (damaged set, damaged_wal field); snapshot.rs:1869-1882
- **审核备注**：Code read only. No production append_wal caller (see C099), so WAL tail is empty in production today.
- **影响**：Transient GET/timeout discards WAL tail; corrupt WAL boots Ready on forked timeline without truncation; >=2-id gap loses later segments.
- **建议修复**：Retry transient errors; look ahead 64 ids; propagate damaged_wal/reason into truncated, implement ReadOnly rewrite with new timeline/fork_seq=0.
- **初检方式**：Inject transient 500 (expect retry/recover) and corrupt WAL (expect truncated/ReadOnly); gap n,n+1 missing, n+2 present must be detected.

### C095 [CONFIRMED] [medium] apply_record replay lacks seq gates and records incorrect TOMB/FENCE semantics
- **原始/归并来源**：claims B3a-C15；raw findings R08-F15, R09-F9
- **原始 claim**：apply_record gates PUT on incoming payload.mod_seq instead of existing record (dropping WAL-only PUTs, letting stale PUTs overwrite), ignores seq gates for PURGE/RESET/DESCRIPTOR, creates orphan TOMBs for any reason, and FENCE replay does not update writer_epoch/timeline.
- **审核事实**：apply_record REC_PUT gates on payload obj.mod_seq (rec.seq <= obj.mod_seq -> drop) and inserts unconditionally otherwise, ignoring the existing record. PURGE remove and RESET clear have no seq gate; DESCRIPTOR has none; TOMB uses or_insert_with creating orphan tombs for any reason; FENCE only appends history, never updates writer_epoch/timeline.
- **更正/准确表述**：apply_record replay is not idempotent/monotonic: PUT gate uses incoming payload, PURGE/RESET/DESCRIPTOR ignore seq, TOMB creates orphans, FENCE leaves epoch/timeline stale. Latent until production WAL writes exist; existing test masks it (WAL PUT with mod_seq==seq is dropped, checkpoint supplies the record).
- **核实证据**：persist2/runtime.rs:647-658 (PUT gate 649), 660-681 (TOMB or_insert 666), 697-729 (PURGE remove 713), 771-777 (RESET/SEG_NEW), 775-787 (FENCE), 788; tests/persist2_runtime.rs:27-40
- **审核备注**：Code read; existing test v2_wal_checkpoint_manifest_recover_and_export passes because the checkpoint already contains the record.
- **影响**：v2 recovery is not idempotent/monotonic: overlapping WAL/checkpoint replay loses PUTs, resurrects stale metadata or deletes newer objects; fencing/timeline stays stale.
- **建议修复**：Skip records when rec.seq<=existing.mod_seq for all mutations including PURGE/RESET; make RESET a barrier; create TOMB only for orphan reason; update epoch/timeline on FENCE.
- **初检方式**：Checkpoint mod_seq=10 plus WAL PUT seq=5 must not overwrite and PURGE seq=5 must not delete; WAL-only PUT payload.mod_seq=seq must appear; replay twice idempotent.

### C096 [CONFIRMED] [high] persist_v2_ns skips empty shards, resurrecting purged objects
- **原始/归并来源**：claims B3a-C16；raw findings R08-F16, R09-F2
- **原始 claim**：persist_v2_ns skips empty shards without clearing/rewriting their ShardRec; recover_v2 loads whatever old checkpoint MANIFEST still references, restoring purged objects.
- **审核事实**：persist_v2_ns skips shards with no records (continue) so their ShardRec in MANIFEST keeps referencing the old checkpoint; recover_v2 loads every shard with n>0 from MANIFEST. purge() removes objects from st.objs, and no production v2 WAL PURGE exists, so a restart after purge resurrects the deleted keys.
- **更正/准确表述**：In state_format=v2/shadow, once a shard becomes empty its stale checkpoint remains referenced; v2 boot restores purged objects for that shard.
- **核实证据**：snapshot.rs:658-706 (empty-shard skip 692-705); state.rs:739-769 purge; persist2/runtime.rs:563-575 recover loop
- **审核备注**：Code read; confirmed purge removes from objs and recover_v2 trusts manifest.shards entries.
- **影响**：After GC purges last key in a shard/namespace, restart resurrects deleted keys from stale checkpoint; no v2 WAL PURGE exists to undo it.
- **建议修复**：Write empty checkpoints for all 256 shards (n=0, base_seq=current) or encode purges in WAL; add delete-persist-recover test.
- **初检方式**：Publish key in shard, persist, purge, persist, recover_v2; assert key absent and manifest shard entry updated.

### C097 [PARTIAL] [medium] Namespace creation unbounded and bypasses cap/strict_ns
- **原始/归并来源**：claims B3a-C17, B3b-C09；raw findings R08-F17, R10-F9
- **原始 claim**：ensure_ns_rotated inserts new namespaces with no 256 cap; snapshot/delta/claim/publish call it before any cap, while the cap exists only in register. claim/publish/release lack check_strict_ns, and strict_ns=false lets reads create namespaces. ALSO: check_strict_ns is called only by snapshot/delta, while POST claim/release/publish/report/segmap create unknown namespaces; ensure_ns/ensure_ns_rotated have no 256 cap and register_with creates ns_meta before validation.
- **审核事实**：ensure_ns/ensure_ns_rotated have no 256 cap (only register checks len()>=256). check_strict_ns is applied only in snapshot and delta; claim/release/publish call ensure_ns_rotated unconditionally and report calls ensure_ns when access/absent/corrupt non-empty. register_with calls ensure_ns_meta before validation. However segmap does NOT create namespaces (read lock, returns empty).
- **更正/准确表述**：Namespace creation is uncapped outside register; strict_ns is enforced only on GET snapshot/delta, so claim/release/publish/report(non-empty) create unknown namespaces and reads create them when strict_ns=false; segmap is read-only.
- **核实证据**：state.rs:1913-1930 ensure_ns, 1945-1966 ensure_ns_rotated, 3201-3206 cap, 3277-3283 register_with, 3011 report ensure_ns, 2746-2750 segmap; api.rs:295-299,318-322,414-418,547,580,634
- **审核备注**：Read handlers and state fns. PARTIAL because the claim lists segmap as a creator; it is not.
- **影响**：Token-holding client can create unbounded NsState/memory via read/write routes; with strict_ns=true unknown namespaces still created by claim/publish. | strict_ns=true is bypassed by POST routes and GET snapshot/delta can create unlimited ns metadata/locks, bypassing the 256 namespace cap.
- **建议修复**：Centralize namespace creation behind capped registry enforcing 256 limit and strict_ns on all routes; read routes must not create namespaces. | Enforce NsId and 256 cap in one creation path, apply check_strict_ns on all data routes, return 404/empty for unknown ns without creating, and validate before ensure_ns_meta.
- **初检方式**：Flood unknown namespaces via claim/publish/snapshot/delta under default and strict_ns=true; assert bounded count, 404/empty, no read-path inserts. | strict_ns=true POST unknown claim must 404; 1000 GET snapshot must not grow namespaces past 256.
- **归并原因**：Same strict_ns checks absent, allowing uncapped namespaces via data routes.

### C098 [CONFIRMED] [medium] Tests encode legacy behavior and omit new R5 paths
- **原始/归并来源**：claims B3a-C21；raw findings R08-F21
- **原始 claim**：Tests assert legacy behavior and omit new R5 paths: tests/reconcile expects immediate deletion of invalid objects; persist2 test uses old loader; verify tests only Reporter; shares lacks get_total=0/put_total>0; no tests for GC quarantine/republish, verify gen race, truncated restore.
- **审核事实**：tests/reconcile.rs asserts r.deleted==2 and objects gone immediately; persist2_runtime test boots via load_all_persisted_checked (not boot::load_ns_boot_once) and never damages WAL; tests/verify.rs (29 lines) tests Reporter/verify_kind only; shares tests use get_total=56 only; no gc tests for audit/quarantine bypass, republish race, verify generation race or truncated restore (only a takeover-quarantine claim test in state.rs:1372). 173 test attributes counted.
- **更正/准确表述**：Rust test suite encodes current reconcile deletion behavior and lacks coverage for boot v2 path, WAL damage, shares get_total=0, GC audit/republish race, verify gen race and truncated restore.
- **核实证据**：src/tests/reconcile.rs:58-79; src/tests/persist2_runtime.rs:114-163; src/tests/verify.rs:1-29; src/tests/shares.rs:170-180; src/tests/gc.rs (grep audit/race: none)
- **审核备注**：grep across src/tests and tests/ for load_ns_boot_once, quarantine, race, truncated; grep -c test attrs = 173. Did not run suite.
- **影响**：All 173 tests pass despite legacy blind delete, dead verify isolation, broken put permits and v2 defects, masking regressions with misleading green.
- **建议修复**：Replace legacy assertions with design-matching tests, add integration tests through production boot/reconcile/GC and negative tests listed.
- **初检方式**：New tests must fail on c207e92 and pass after fixes, covering audit/quarantine, 404 rewrite race, body corruption, shares, WAL errors.

### C099 [CONFIRMED] [medium] No production v2 WAL/FENCE writes, shadow comparison or promotion
- **原始/归并来源**：claims B3a-C22, B3b-C29；raw findings R09-F1, R11-F10
- **原始 claim**：No production code calls append_wal, flush_journal, or fence_ns; the only v2 write path is persist_v2_ns full-state checkpoints. No mutation emits v2 WAL records and CP-11 shadow digest comparison/promotion is absent. ALSO: fence_ns has no production callers, main only stores fencing_mode without reading it for write/readyz gating, NsIo has no lease field, and append never constructs Append::Unconfirmed despite lease NotWriter errors.
- **审核事实**：append_wal is called only by flush_journal and fence_ns; flush_journal and fence_ns have no production callers. Append::Unconfirmed is matched but never constructed. NsIo has no lease field. fencing_mode is only stored (main.rs:259,263,689,693) and never read for gating or exported (no metrics.rs entry). snapshot_digests/diff_shards exist but no shadow comparison/promotion code.
- **更正/准确表述**：v2 persistence at HEAD consists solely of full checkpoints via persist_v2_ns; no WAL/FENCE emission, no lease-aware Unconfirmed, no shadow digest comparison/promotion, fencing_mode is write-only.
- **核实证据**：persist2/runtime.rs:146,196; fence.rs:108-145 (no callers); io.rs:88-94,140-210; main.rs:254-275,680-699; state.rs:1614,1721; snapshot.rs:658-706
- **审核备注**：grep -rn for append_wal|flush_journal|fence_ns|Append::Unconfirmed|fencing_mode|shadow_mismatch|promote_refused excluding tests.
- **影响**：state_format=shadow/v2 lacks group-commit WAL/RPO, FENCE/timeline and shadow verification; crash after publish loses change; shadow divergence undetectable. | v2 takeover places no per-ns FENCE or manifest epoch CAS; old writers are unfenced, degraded/unknown fencing has no effect, and lease expiry retries instead of returning Unconfirmed.
- **建议修复**：Wire Journal/FENCE emission into Commit path or gate shadow/v2 until wired; call fence_ns on takeover; implement per-shard digest comparison/promotion. | Wire fence_ns into v2 takeover, add lease to NsIo with pre/post checks and Unconfirmed, gate writes/readyz on fencing_mode.
- **初检方式**：Grep call sites; publish under v2, crash before persist_v2_ns, recover_v2: key missing and no v2/wal object. | Two-writer v2 takeover test expects WAL type-11 FENCE and Unconfirmed on lease loss.
- **归并原因**：Same production v2 WAL/FENCE write path absent; fence_ns unused.

### C100 [CONFIRMED] [medium] persist_v2_ns rewrites all shards every cycle with nondeterministic ordering
- **原始/归并来源**：claims B3a-C23, B5c-C05；raw findings R09-F3, R20-F5
- **原始 claim**：persist_incremental_all calls persist_v2_ns even on Skip; persist_v2_ns reopens V2Runtime (full listing of v2/wal/) and checkpoints every non-empty shard, each committing MANIFEST. HashMap-ordered checkpoint encoding causes identical (epoch,base_seq) to conflict after restart. ALSO: persist_incremental_all calls persist_v2_ns every 30s; persist_v2_ns serializes the whole namespace into 256 shards, checkpoint_shard commits MANIFEST per nonempty shard, production never calls append_wal/flush_journal, and row_bytes is hardcoded 128.
- **审核事实**：persist_incremental_all calls persist_v2_ns whenever persist_incremental_ns_locked returns Ok, including IncrementalPlan::Skip. persist_v2_ns opens V2Runtime (lists v2/wal/), rebuilds all 256 shards, checkpoints each non-empty shard (commit_manifest per shard), hardcodes row_bytes=128. Records are ordered by HashMap iteration (objs: HashMap), so same (epoch,base_seq) key can carry different bytes after restart.
- **更正/准确表述**：Every 30s incremental cycle re-checkpoints all non-empty shards of every namespace in shadow/v2 mode with per-shard MANIFEST commits; no dirty check, no WAL; ordering nondeterminism can cause occupied-different-bytes errors on unchanged state after restart.
- **核实证据**：snapshot.rs:658-706 (row_bytes 666, empty skip 692-705), 777-796 (else-if 788); runtime.rs:68-82 open/list, 226-279 checkpoint_shard (commit 278), 301-390 commit_manifest; state.rs:208 objs HashMap; main.rs:561-602
- **审核备注**：Code read; default persist_interval_s=30 (config.rs:111-113). Non-default state_format, so medium.
- **影响**：~256 checkpoint PUT/CAS plus 256 manifest PUTs and copies per ns per 30s idle cycle plus full LIST; after restart repeated key with different HashMap order returns occupied-different-bytes errors. | At state_format=shadow/v2 a 10M-object namespace rewrites ~1.28GB and ~512 metadata PUTs per 30s instead of 4096s shard rotation; crash mid-cycle leaves mixed base_seq with no WAL replay; manifest row_bytes wrong.
- **建议修复**：Persist v2 only when dirty; implement 256-shard rotation cadence; cache V2Runtime; sort records before encoding; skip manifest commit when unchanged. | Implement incremental v2 WAL append plus rotating checkpoint shards within ckpt_round_s, remove full re-checkpoint from incremental path, store actual row_bytes; add crash/restart and write-amplification tests.
- **初检方式**：Idle ns over two ticks: expect 0 PUT/CAS after first; restart v2 ns and verify no checkpoint conflict on unchanged state. | Persist a 100k-object namespace in shadow mode one incremental cycle; count checkpoint objects/MANIFEST PUTs; grep production append_wal/flush_journal callers.
- **归并原因**：Same persist_v2_ns rewrites every shard each cycle instead of incremental/WAL persistence.

### C101 [CONFIRMED] [medium] MANIFEST CAS retry drops pending updates and accepts competing manifest
- **原始/归并来源**：claims B3a-C24, B5c-C07, B3b-C30；raw findings R09-F4, R20-F7, R11-F11
- **原始 claim**：commit_manifest overwrites self.manifest with remote cur on Conflict/Missing, calls commit_manifest_with cloning remote (losing pending shard/role/epoch updates), and returns Ok when cur generation+epoch match without content comparison; the retry loop returns immediately. ALSO: On MANIFEST CAS conflict, commit_manifest replaces self.manifest with the server copy and calls commit_manifest_with, which ignores its _body argument and re-clones self.manifest, discarding the shard entry set by checkpoint_shard before the conflict. ALSO: fence_ns appends FENCE before updating manifest.writer_epoch (old header epoch), and commit_manifest on CAS conflict replaces self.manifest with baseline so commit_manifest_with increments from baseline, dropping new epoch/timeline/history mutations.
- **审核事实**：commit_manifest clones pending state into next; on Conflict/Missing it overwrites self.manifest with cur (dropping pending shard/role/epoch edits), accepts cur when only generation+epoch match (no content check), then calls commit_manifest_with(now_ms,&body2) which ignores _body, re-clones self.manifest and writes once; the for-loop always returns on first iteration. fence_ns appends FENCE before updating writer_epoch so the WAL header carries the old epoch.
- **更正/准确表述**：MANIFEST CAS conflict silently discards pending manifest mutations (e.g. new ShardRec) and returns Ok; competing same-generation manifest is accepted; FENCE segment header uses stale epoch. No production caller triggers conflicts today beyond stale etag.
- **核实证据**：persist2/runtime.rs:301-390 (self.manifest=cur 363,370; return helper 387), 392-443 (_body unused 392, re-clone 395); checkpoint_shard 275; fence.rs:128-133
- **审核备注**：Code read; no conflict-injection test exists in src/tests/persist2_runtime.rs.
- **影响**：CAS conflict loses ShardRec update while returning Ok, so MANIFEST never references new checkpoint and recovery uses old state; competing same-generation write mistaken for ours. | Under concurrent writers or stale ETag, the newly written shard object is not referenced by MANIFEST; subsequent recovery misses its records and the checkpoint key is orphaned. | Once wired, FENCE segments carry stale writer_epoch and concurrent MANIFEST commits can discard epoch/history changes.
- **建议修复**：Preserve pending manifest, re-read cur, verify content, re-apply pending fields, retry bounded with new ETag; never replace self.manifest before preserving updates. | Retry CAS using caller's intended manifest state/body (merge cur generation/etag without dropping pending shard/metadata fields); add conflict-injection test. | CAS MANIFEST to new epoch first with NeedHigherEpoch checks, append FENCE with new epoch, and rebase intended mutations on retry instead of discarding.
- **初检方式**：Conflict-once wrapper test: checkpoint_shard must still update manifest.shards[shard] after retry; same-generation competing manifest must not return Ok. | Inject one CondPut::Conflict with changed server generation; assert committed MANIFEST contains the new shard entry. | Conflict-injection test asserts FENCE header and manifest epoch/history equal new epoch with no lost mutation.
- **归并原因**：Same commit_manifest CAS conflict discards pending manifest/shard updates.

### C102 [CONFIRMED] [high] recover_v2 ignores missing shards; manifest.prev fallback never populated
- **原始/归并来源**：claims B3a-C25, B5c-C06；raw findings R09-F5, R20-F6
- **原始 claim**：For ShardRec n>0 with checkpoint 404, recover_v2 loops over manifest.prev (never populated) and ignores recovered=false, continuing as if shard empty without error or truncated/fork_seq; corrupt checkpoints fail whole namespace. ALSO: On missing shard (404) recover_v2 tries manifest.prev copies, but manifest.prev is never populated anywhere; the recovered result is ignored (`let _ = recovered;`), so boot succeeds with a partial namespace.
- **审核事实**：recover_v2: for shards with n>0 and GET 404 it loops manifest.prev (never populated anywhere) and ignores the recovered flag (let _ = recovered), continuing with an empty shard and Ok. A shard that decodes with error fails the whole namespace via ?. No truncated/fork_seq signal is produced.
- **更正/准确表述**：Missing shard checkpoints are silently treated as empty on v2 boot (partial namespace, Ready); prev-generation fallback is dead code.
- **核实证据**：persist2/runtime.rs:563-599 (prev loop 579, let _ = recovered 598, decode ? 569); format.rs:173,199 prev only initialized; grep .prev -> only runtime.rs:579
- **审核备注**：grep -rn '\.prev\b' crates/kvs3-kvcat/src -> only read site. Production v2 boot path (snapshot.rs:1869).
- **影响**：Missing shard silently drops all its objects with boot Ready partial data; corrupt shard fails entire ns instead of trying prior generations. | A lost/truncated shard (1/256 of keys) is silently omitted and reported absent; boot cannot detect missing shards, violating self-loadable state; documented previous-generation fallback never runs.
- **建议修复**：Maintain manifest.prev (last 4 generations); search retained generations on 404/decode error; if none valid mark shard empty with truncated/fork_seq=0 and trigger rewrite. | Fail closed or restore from recorded previous generation; populate/rotate manifest.prev on manifest commits; add test deleting/corrupting one shard.
- **初检方式**：Delete ckpt for n>0 shard: current recover_v2 Ok missing records and prev empty; seeded previous generation never read. | Create v2 state, delete one ckpt object, run recover_v2 and assert error or complete recovery, not partial BTreeMap.
- **归并原因**：Same recover_v2 ignores missing shards and dead manifest.prev fallback.

### C103 [CONFIRMED] [medium] Manifest::validate accepts empty/default manifests and unknown features
- **原始/归并来源**：claims B3a-C26；raw findings R09-F6
- **原始 claim**：Manifest uses serde(default) and validate checks only format==2 and size; {} or {format:2} validates with empty bucket/ns, shards=[] and features=[]. It rejects no min_reader>1, unknown features, bucket/ns mismatch, shards length, history/prev bounds or role/life.
- **审核事实**：Manifest derives serde(default) with manual Default (format=2, role primary, life active); validate() checks only format==2 and serialized size <=64KiB. No checks for bucket/ns, min_reader, features, role/life, shards length, history/prev bounds. recover_v2 enumerates shards and casts index as u8, so >256 entries wrap.
- **更正/准确表述**：Manifest::validate accepts {} and {format:2} as valid empty manifests and performs no structural validation beyond format and size.
- **核实证据**：format.rs:152-176 (serde(default), struct), 178-203 Default, 207-216 validate; runtime.rs:563-565 shard as u8
- **审核备注**：Code read; serde container-level default fills missing fields from Manifest::default().
- **影响**：Corrupt/partial MANIFEST accepted as empty primary, losing real data; future features/min_reader accepted; arbitrary shard lengths wrap in shard as u8.
- **建议修复**：Narrow defaults; validate bucket/ns, min_reader<=1, supported features, role/life, shards.len()==256, history/prev bounds; reject unknown features via Failed.
- **初检方式**：Test {} deserialization validate; manifest format 2 with future feature and min_reader=2 must Err; 257 shards must not wrap.

### C104 [CONFIRMED] [low] WAL/checkpoint decoders ignore min_reader and unknown record kinds
- **原始/归并来源**：claims B3a-C27；raw findings R09-F7
- **原始 claim**：decode_wal_body and decode_checkpoint check format/features but not min_reader; WalRecord::decode accepts any kind and apply_record's catch-all ignores unknown kinds including reserved type 8.
- **审核事实**：decode_wal_body checks format==1 and features==0 only; decode_checkpoint checks format, rec_size and features; neither inspects min_reader. WalRecord::decode accepts any kind byte and apply_record's catch-all (_ => {}) silently ignores unknown kinds including undefined type 8 (REC_RESET=9).
- **更正/准确表述**：WAL/checkpoint decoders do not enforce min_reader and unknown/reserved WAL record kinds are silently skipped during replay.
- **核实证据**：codec.rs:49-55, 158-164; wal.rs:94-116, 9-19; runtime.rs:788
- **审核备注**：Code read. CRC and count checks still guard corruption, hence low.
- **影响**：Segments requiring newer reader silently parsed; garbled/reserved WAL record types accepted as valid prefix, hiding corruption.
- **建议修复**：Reject min_reader>1 in both codecs; validate known kinds in decode_wal_body rejecting 8/unknown; make apply_record error on unknown kinds.
- **初检方式**：min_reader=2 valid header must Err; kind 8 record must fail decode/apply.

### C105 [CONFIRMED] [medium] ObjRec mapping/export loses segments, MAC, flags and truncates seg_off
- **原始/归并来源**：claims B3a-C28；raw findings R09-F10
- **原始 claim**：obj_to_rec always sets seg_ref=0, gen=0, drops MAC/flags, truncates seg_off to u16 seg_row; rec_to_obj restores empty seg/mac and row as offset; export_v1_json hardcodes seg/seg_off/mac and state_id=1.
- **审核事实**：obj_to_rec sets gen=0, seg_ref=0, seg_off clamped to u16 seg_row, keeps only FLAG_SEG_REF and has no MAC field; rec_to_obj restores seg="", mac="", seg_off=row. export_v1_json hardcodes seg/seg_off/mac empty, hits=0 and state_id=1.
- **更正/准确表述**：v2 ObjRec mapping drops segment reference, MAC, gen and most flags and reduces seg_off to u16 row; v1 export hardcodes empty seg/mac and state_id=1.
- **核实证据**：persist2/runtime.rs:914-961 obj_to_rec, 973-1013 rec_to_obj, 863-900 export_v1_json (seg 873-875, state_id 888)
- **审核备注**：Code read. Note seg_off is clamped (saturating), not wrapped.
- **影响**：v2 recovery/export of segment/MAC objects yields legacy rows with wrong offsets/empty MAC/segment, losing tombstone flags; repeated export state_id=1 collides with v1 incarnation.
- **建议修复**：Define segment table/mapping with u32 offset precision, persist MAC/flags/gen, reconstruct correctly; export with fresh_state_id preserving fields.
- **初检方式**：Round-trip Obj with seg, seg_off=100000, mac: observe lost/truncated; export JSON decode check seg/mac and unique state_id.

### C106 [CONFIRMED] [high] export-v1 CLI lacks lease/confirm/target/readback safety and shadow demotion
- **原始/归并来源**：claims B3a-C29；raw findings R09-F11
- **原始 claim**：export-v1 does not verify LEASE release; --force skips bucket confirmation instead of requiring matching --confirm-bucket; --target is unparsed; no 64MiB head limit, readback verification, MANIFEST demotion to shadow, or dry-run; writes v1 state unconditionally.
- **审核事实**：export-v1 branch (main.rs:910-999) has no LEASE check, no HEAD/size cap (put max_body 1<<30 at :967), no readback, no MANIFEST role=shadow write, ignores dry_run, and PUTs state-latest unconditionally. Bucket confirmation is skipped when --force is set (and also when no --bucket/--confirm-bucket is given at all). --target has no parse arm -> 'unknown argument' exit 2.
- **更正/准确表述**：As stated; additionally confirmation is optional even without --force when no bucket arg is supplied.
- **核实证据**：crates/kvs3-kvcat/src/main.rs:44-92 (arg parser, no --target), :910-916 (force/bucket check), :967 (1<<30), :972-999 (unconditional put); persist2/runtime.rs:841-895 export_v1_json (no size check).
- **审核备注**：Ran target/debug/kvcat --target x -> 'unknown argument: --target' exit 2. Spec catalog.md:1314 requires LEASE/confirm-bucket/--target/64MiB/role=shadow.
- **影响**：Can corrupt online namespace while writer holds lease or with mismatched bucket; after export MANIFEST stays primary so v2 boot ignores exported v1; >64MiB head state; stale v1 WAL.
- **建议修复**：Implement CP-11 §10: enforce LEASE/confirm-bucket, parse --target, size/readback checks, set MANIFEST role=shadow, honor --dry-run, clean v1 WAL.
- **初检方式**：CLI tests: --target exit 2 currently; --force wrong confirm must refuse; active lease must refuse; MANIFEST role changes on success.

### C107 [CONFIRMED] [medium] verify-shadow --all is a no-op and never compares digests
- **原始/归并来源**：claims B3a-C30；raw findings R09-F12
- **原始 claim**：verify-shadow --all sets namespaces=vec![] so loop does nothing and exits 0; named ns only calls recover_v2 printing ok/damaged_wal, never loads v1 or compares shard digests, never exits 70 on mismatch, and exits 0 on damaged WAL.
- **审核事实**：verify-shadow: `--all` yields namespaces=vec![] so the loop body never runs and the fn returns 0. With --ns it only calls recover_v2 and prints seq/ok/damaged_wal; damaged WAL still exits 0; v1 is never loaded; no digest comparison; exit 70 is only reachable in export-v1.
- **更正/准确表述**：As stated.
- **核实证据**：main.rs:872-908 (873-875 `if all { vec![] }`, 898-906 prints damaged_wal, returns 0); persist2/runtime.rs:814 diff_shards and :290 snapshot_digests have callers only in src/tests/persist2_runtime.rs.
- **审核备注**：grep -rn diff_shards/snapshot_digests: only test callers.
- **影响**：Shadow verification reports success while checking nothing or while damaged/diverged; CP-11 shadow-digest gate has no working verifier.
- **建议修复**：Implement --all paginated namespace listing; load v1 and v2 at fixed seq, compute/compare 256 digests, print mismatches, exit 70 on mismatch/damage.
- **初检方式**：verify-shadow --all populated bucket currently no output exit 0; corrupt WAL prints damaged_wal true but exit 0.

### C108 [CONFIRMED] [high] v2 boot marks transient errors Failed and skips seq rotation/truncation handling
- **原始/归并来源**：claims B3a-C31；raw findings R09-F13
- **原始 claim**：v2 boot maps every recover_v2 error except 'no v2 MANIFEST' to BootLoadErr::Failed, including single-attempt transient GET/LIST failures; on success it returns before v1-path seq rotation, reset_log, snapshot clearing and truncated handling.
- **审核事实**：In v2 mode load_ns_boot_once maps every recover_v2 Err except 'no v2 MANIFEST' to BootLoadErr::Failed (transient GET/LIST errors are stringified via `?`). On Ok it returns loaded_to_ns_state immediately with truncated=None, skipping seq rotation/reset_log/snapshot clearing done on the v1 path (~1972-1979). boot.rs treats Failed as Gate::Failed with a 60s retry loop. finish_loaded does not rotate seq either.
- **更正/准确表述**：As stated; one evidence ref is invalid (io.rs has 342 lines; the GET-error->Damaged mapping is io.rs:318-326).
- **核实证据**：snapshot.rs:1868-1891 (v2 branch), :1972-1979 (v1 rotation), persist2/runtime.rs:556 (`?` on load_manifest), format.rs:287-297, boot.rs:262-305, boot.rs:167-176 finish_loaded.
- **审核备注**：Also: WAL GET errors inside recover_v2 become WalEnd::Damaged (io.rs:318-326), not Err.
- **影响**：Transient S3 timeout/5xx marks ns permanently Failed until 60s retry instead of Loading backoff; v2 boots unrotated seq/unreset log; loaded_to_ns_state ignores truncated/life/role.
- **建议修复**：Return structured transient vs corrupt errors; map transient to Loading retries; apply seq rotation/reset on v2 boot; propagate manifest truncated/life/role into NsState gating.
- **初检方式**：Store returning 503 on first manifest GET: current load_ns_boot_once returns Failed; compare v1 vs v2 seq rotation after boot.

### C109 [CONFIRMED] [high] state_format switch/role/life/promotion/v1-freeze guards not implemented
- **原始/归并来源**：claims B3a-C32；raw findings R09-F14
- **原始 claim**：CP-11 §8 matrix absent: boot never checks MANIFEST role/life/truncated; persist_v2_ns unconditionally sets role primary/shadow without digest compare; no v1-frozen freeze/delete; primary manifest under v1/shadow config not Failed; v2-only namespace loads empty under v1.
- **审核事实**：No code reads Manifest.role/life/truncated for gating (only persist_v2_ns sets role). persist_v2_ns sets role=shadow/primary from state_format whenever it differs, with no digest compare. No v1-frozen freeze or promote symbols exist. Under v1/shadow config a primary MANIFEST is ignored (v1 path loads); under v1 a v2-only ns falls to NsState::default() and returns Ok.
- **更正/准确表述**：As stated.
- **核实证据**：snapshot.rs:1868-1893, :683-691 (want_role), :1929-1932 (NsState::default()), persist2/runtime.rs:1015-1035 loaded_to_ns_state; grep for 'v1-frozen|promote|ownership' returns nothing outside tests.
- **审核备注**：Spec catalog.md:1306 (role=primary under v1/shadow -> Failed) and :173 (v1-frozen) are unimplemented.
- **影响**：Stale/unverified shadow can be promoted/served; reverting to v1 serves stale/empty state instead of failing with export-v1 instruction; old binaries can read stale v1 after v2 primary.
- **建议修复**：Implement CP-11 §8 load/compare/CAS role matrix, digest comparison before promotion, v1 freeze to v1-frozen then delete, fail on role=primary under v1/shadow.
- **初检方式**：Shadow manifest booted as v2 serves Ready without promotion check; v1 config with v2-only loads empty NsState.

### C110 [CONFIRMED] [medium] Legacy namespace discovery drops mixed buckets and imports unowned namespaces
- **原始/归并来源**：claims B3a-C33；raw findings R09-F15
- **原始 claim**：list_persisted_namespaces_checked scans legacy layout only when new-format out is empty, suppressing legacy namespaces once any new one exists; otherwise it imports all legacy namespaces without the CP-11 §9 HEAD ownership probe.
- **审核事实**：list_persisted_namespaces_checked lists kvcat-meta/{bucket}/ then scans legacy kvcat-meta/ only inside `if out.is_empty()` (:1339), so legacy namespaces vanish once any new-layout ns exists. Legacy scan has no HEAD ownership probe. foreign_partition_buckets (main.rs:394) only warns about other-bucket partitions and ignores 2-part legacy keys.
- **更正/准确表述**：As stated.
- **核实证据**：snapshot.rs:1339-1370; snapshot.rs:1386-1430 foreign_partition_buckets (3-part keys only); main.rs:394-411 warning only.
- **审核备注**：Spec catalog.md:1313 requires up to 8 HEAD probes per legacy ns and a legacy_ns_unowned report; absent.
- **影响**：Mixed buckets silently drop legacy namespaces; shared meta bucket imports foreign legacy namespaces, causing cross-model contamination (RC-91).
- **建议修复**：Always list both layouts; run up to 8-key HEAD ownership probe per legacy-only candidate and skip/report unowned; remove out.is_empty gate.
- **初检方式**：Test new+legacy layout returns both; foreign legacy state without matching kv/ objects is skipped/reported.

### C111 [CONFIRMED] [medium] Manifest copies unretained/unpaginated; recovery selects stale generation
- **原始/归并来源**：claims B3a-C34；raw findings R09-F16
- **原始 claim**：write_manifest_copy runs on every commit without retention and ignores copy failure; load_latest_manifest_copy lists max 1000 keys once and reverses ascending order, picking ~generation 1000 when >1000 copies exist.
- **审核事实**：commit_manifest and commit_manifest_with call io.write_manifest_copy on every successful commit; no pruning/deletion of manifest/ keys exists. write_manifest_copy swallows put errors (Err(_) => {}, always Ok). load_latest_manifest_copy lists one page of 1000 with no continuation token, sorts ascending and reverses, so with >1000 zero-padded hex keys it returns ~generation 1000. Manifest.prev is never populated.
- **更正/准确表述**：As stated; note each persist_v2_ns cycle commits per non-empty shard (up to 256 copies per cycle), accelerating growth.
- **核实证据**：persist2/runtime.rs:345,436 (copy per commit), :494-535 (single page Some(1000), None; sort_unstable + rev); io.rs:235-245; format.rs:250-256 manifest_copy_key ({:016x}).
- **审核备注**：grep '\.prev\b' in persist2: only read at runtime.rs:579, never written.
- **影响**：Manifest copies grow unbounded; after >1000 copies fallback recovery selects an old generation with stale shard pointers/wal_floor, causing major state loss; swallowed failures break recovery guarantee.
- **建议修复**：Write hourly or prune to newest 4, populate prev, propagate copy errors, paginate listing or query descending latest.
- **初检方式**：1100 copies, delete MANIFEST, load_latest_manifest_copy must select gen 1100 not 1000; count copy puts per commit.

### C112 [PARTIAL] [low] FENCE record codec disagrees with WAL record layout
- **原始/归并来源**：claims B3a-C35；raw findings R09-F17
- **原始 claim**：encode_fence_record sets len=32+holder and places holder at offset 36, but WAL record layout uses payload len=16+holder; decode_fence_record rejects real fence_ns records when holder<16 and drops first 16 holder bytes when len>=32; golden test round-trips the mutually wrong pair.
- **审核事实**：Core defect holds: encode_fence_record sets len=32+holder (holder at offset 36) so WalRecord::decode rejects its output ('payload truncated'); real fence_ns records carry payload len=16+holder, which decode_fence_record rejects with BadLength when holder<16 and otherwise truncates. But it drops the LAST 16 holder bytes (keeps the first len-16), not the first 16. The golden test only round-trips the encoder with its own decoder.
- **更正/准确表述**：FENCE codec disagrees with WAL layout: encode_fence_record output fails WalRecord::decode; decode_fence_record returns BadLength for real fence_ns records with holder<16 bytes and otherwise returns only the first holder_len-16 bytes (drops trailing 16).
- **核实证据**：persist2/fence.rs:27-43 (encode), :45-72 (decode, holder=&bytes[36..4+len]), :116-119 (fence_ns payload epoch+nonce+holder); wal.rs:75-116; tests/persist2_fence.rs:12-21.
- **审核备注**：Standalone rustc replica of both codecs: decode(encode)=Err('WAL record payload truncated'); holder 'stor01/kvcat-a' -> BadLength; 17-byte holder -> '0'. decode_fence_record/fence_ns have no production callers (tests only), hence low severity.
- **影响**：encode output fails WalRecord::decode; decoding fence_ns WAL records yields BadLength/BadUtf8 or truncated holder, breaking fencing/takeover tooling.
- **建议修复**：Emit payload len=16+holder and parse via WalRecord layout/offsets; reject UTF-8 truncation; update golden test and add decode_wal_body round-trip.
- **初检方式**：encode_fence_record then WalRecord::decode fails currently; fence_ns record decoded currently BadLength/truncated.

### C113 [CONFIRMED] [low] V2Runtime open/recover mishandles prev_crc/next_wal and WAL LIST errors
- **原始/归并来源**：claims B3a-C36；raw findings R09-F18
- **原始 claim**：open initializes prev_crc=0 despite existing WAL, sets next_wal=max+1 ignoring higher manifest.wal_floor when max_existing exists, and treats LIST error as None; recover_v2 on Damaged sets next_wal=last_good+1 and prev_crc=0, breaking the prev_crc chain.
- **审核事实**：open() sets prev_crc=0 regardless of existing segments; next_wal=max_existing+1 ignores a higher manifest.wal_floor; list_max_wal_id returns None on LIST error/non-200 (so falls back to wal_floor or 1). read_wal flags any segment with id>floor whose header prev_crc != chained crc as Damaged. recover_v2 on Damaged returns next_wal=last_good+1, prev_crc=0.
- **更正/准确表述**：As stated; impact is currently latent because no production code appends v2 WAL segments (append_wal/flush_journal/fence_ns are test-only; persist_v2_ns only checkpoints shards).
- **核实证据**：persist2/runtime.rs:80-82,122-137 (prev_crc:0 at :136), :460-474 (.ok()?, None), :620-623; io.rs:272-280, :286-294.
- **审核备注**：grep append_wal|flush_journal|fence_ns callers: only persist2 internal + tests.
- **影响**：Reopened namespace appends segments with prev_crc=0 later marked Damaged; transient LIST error picks wal_id=1/floor and collides; damaged recovery cannot resume at max+1.
- **建议修复**：Derive next_wal=max(wal_floor,max_existing+1), read last segment tail crc, return Err on LIST failure, on Damaged use max_seen+1; add reopen-append-recover tests.
- **初检方式**：Open, append seg1, reopen, append seg2: seg2 must not be Damaged; list error must Err not collide at id1.

### C114 [CONFIRMED] [low] Config validation omits CS-04 temp_grace_s and max_objects bounds; docs stale
- **原始/归并来源**：claims B3a-C37；raw findings R09-F19
- **原始 claim**：Config::validate accepts temp_grace_s<60 and does not enforce max_objects>=10000 (parser min 0); docs/config-reference.md still shows 300/5 defaults and omits grace lower bound while code defaults are 3600/60.
- **审核事实**：Config::validate has no temp_grace_s or max_objects check; max_objects parses with min 0. Docs config-reference.md:356-357 list temp_ttl_s=300/temp_grace_s=5 while code defaults are 3600/60; the validation paragraph (:400) mentions no grace bound or max_objects. CHANGELOG says CS-04 landed in R5.2, whose plan requires rejecting temp_grace_s<60 and max_objects>=10,000.
- **更正/准确表述**：As stated.
- **核实证据**：config.rs:448-596 validate (no temp_grace_s/max_objects), :23-28 defaults; features.rs:121-126, :421-422; tests/config.rs:146-152 (temp_grace_s=0 accepted); docs/config-reference.md:356-357,400; tier-policy.md:1470; R5_DEV_PLAN.md:540.
- **审核备注**：target/debug/kvcat --check-config with temp_grace_s=0 and max_objects=1 prints 'config ok' exit 0.
- **影响**：Durability-violating temp grace and below-bound max_objects accepted at startup/--check-config; operators see wrong defaults/validation.
- **建议修复**：Reject temp_grace_s<60 in validate; enforce max_objects>=10000; update config-reference defaults/validation; test 59/60 and bounds.
- **初检方式**：temp_grace_s=59 validate must Err; max_objects below 10000 rejected; docs match code defaults.

### C115 [PARTIAL] [low] Non-boot loader skips v2-only namespaces and ignores WAL errors; test loads v1
- **原始/归并来源**：claims B3a-C38；raw findings R09-F20
- **原始 claim**：load_all_persisted_checked treats absent state-latest/legacy as success/continue and never recovers v2-only namespaces; replay_wal_for_ns silently treats WAL LIST/GET failures as no WAL. The 'v2 boot/list' test passes only because persist_all also wrote v1 state-latest.
- **审核事实**：load_all_persisted_checked returns early on state-latest+legacy 404 (clear_ns_failed; continue) and never calls recover_v2, so v2-only namespaces are skipped. replay_wal_for_ns/load_wal_at turn WAL LIST/GET failures into a no-WAL outcome, but not silently: each failure is logged via eprintln and the behavior is documented as intentional v1 fallback. The test passes via the v1 path because persist_all_locked always writes state-latest.
- **更正/准确表述**：Non-boot loader skips v2-only namespaces; v1 WAL LIST/GET failures are logged and deliberately treated as 'no WAL' (data loss is silent in the API result). Test v2_live_persist_and_load_paths exercises the v1 path since persist_all also writes state-latest.
- **核实证据**：snapshot.rs:1514-1517 (404 -> continue), :1099-1127 (list errors -> wal_present:false with eprintln), :1024-1050 load_wal_at; snapshot.rs:735 persist_state_inner in persist_all_locked; tests/persist2_runtime.rs:113-162.
- **审核备注**：load_all_persisted(_checked) has no production callers (tests only) -> low severity.
- **影响**：Audit/test callers drop v2-only namespaces and silently lose WAL changes on transient errors; test falsely confirms v2 loading.
- **建议修复**：Delegate loader to state_format-aware boot logic or recover v2 for 404-v1 namespaces; propagate transient WAL errors; rewrite test without v1 state-latest.
- **初检方式**：Write only v2 MANIFEST/checkpoint; load_all_persisted_checked must load ns (currently 0); transient WAL list error must surface.

### C116 [CONFIRMED] [medium] takeover_reauthoritative calls persist_state_inner without persist_lock
- **原始/归并来源**：claims B3a-C39；raw findings R09-F21
- **原始 claim**：takeover_reauthoritative calls persist_state_inner without acquiring state.persist_lock despite the documented precondition; main spawns it async on lease acquisition while background persistence may concurrently run persist_all/persist_incremental_all.
- **审核事实**：persist_state_inner is documented 'caller must hold persist_lock' (:578) and takeover_reauthoritative calls it directly (:1454) without taking state.persist_lock. main.rs spawns takeover_reauthoritative on client.took_over while the persistence loop concurrently runs persist_all/persist_incremental_all (which take the lock).
- **更正/准确表述**：As stated.
- **核实证据**：snapshot.rs:578-581, :1432-1458; main.rs:295-307 (spawn), :561-604 (persist loop).
- **审核备注**：Only persist_all/persist_incremental_all acquire persist_lock; takeover path does not.
- **影响**：Concurrent takeover rewrite and periodic persist can interleave state-latest ETag PUTs, inconsistent clean/dirty marking, and WAL cleanup deleting segments in use; takeover may run before boot loads namespaces.
- **建议修复**：Acquire persist_lock in takeover_reauthoritative or use locked helper; coordinate with boot completion; add lease+persistence concurrency test.
- **初检方式**：Grep callers shows takeover lacks lock; paused persist + takeover test shows overlapping state-key PUT/ETag updates.

### C117 [CONFIRMED] [medium] SE-03 admin_listen/tls_cert/tls_key ignored as unknown features
- **原始/归并来源**：claims B3b-C01；raw findings R10-F1
- **原始 claim**：[features] parser looks up SPECS and skips unknown keys before admin_listen/tls_cert/tls_key parse arms; these keys always warn and are ignored, so admin separation and TLS material never activate.
- **审核事实**：features::parse looks up each [features] key in SPECS and warns+continues when absent. SPECS has no admin_listen/tls_cert/tls_key rows, so the parse arms at :451-460 are dead; admin_listen_set stays false and tls paths stay empty. validate() then always rejects control_tls=on.
- **更正/准确表述**：As stated.
- **核实证据**：features.rs:42-231 SPECS (no entries), :368-374 (unknown-key skip), :451-460 (dead arms), :326-331 defaults; config.rs:478-493; main.rs:741-767.
- **审核备注**：target/debug/kvcat --check-config with the three keys: 3 'config_unknown_feature' warnings, exit 0; --strict exit 78; control_tls=on plus existing PEM files -> 'requires tls_cert and tls_key' exit 78.
- **影响**：Operators cannot configure admin listener or TLS; control_tls=on always fails validation for empty cert paths; --strict rejects documented keys.
- **建议修复**：Add SPECS Str entries for the three keys, set admin_listen_set only when configured, and extend specs/parse tests.
- **初检方式**：Run --check-config with all three keys and assert no warning, admin_listen_set=true, TLS paths populated.

### C118 [CONFIRMED] [high] No kvcat TLS listener; control plane serves plaintext HTTP
- **原始/归并来源**：claims B3b-C02；raw findings R10-F2
- **原始 claim**：main.rs always serves a plain TcpListener with axum::serve; Cargo.toml lacks rustls. tls.rs is only a watcher, validate_pair does substring-only PEM checks, and cert_not_after_s is never set.
- **审核事实**：main.rs binds a plain tokio TcpListener (:368) and serves via axum::serve (:801, admin :753). kvcat Cargo.toml has no rustls/axum-server dependency (rustls exists only in the workspace for other crates). tls.rs is a file-watcher: validate_pair only checks substrings 'BEGIN CERTIFICATE'/'PRIVATE KEY'; cert_not_after_s is never assigned; no TLS metrics.
- **更正/准确表述**：As stated; this is unimplemented SE-03 work rather than a regression.
- **核实证据**：main.rs:700-727 (watcher only), :368, :801; crates/kvs3-kvcat/Cargo.toml:15-33; tls.rs:1-3 (module doc), :32-44, :47-62, :12.
- **审核备注**：grep rustls|TlsListener|axum-server in crates/kvs3-kvcat: none. Also unreachable today since tls_cert is never parsed (C117).
- **影响**：SE-03 wire encryption and hot reload are unimplemented; fixing config parsing would still serve plaintext and accept mismatched certs/keys.
- **建议修复**：Implement rustls TlsListener with handshake permits, cert/key pair and expiry validation, metrics, and fail closed when unavailable.
- **初检方式**：Test control_tls=on rejects plaintext, bad reload retains old generation, and TLS metrics exist.

### C119 [CONFIRMED] [medium] Admin routes remain on data router and admin_router is unreachable
- **原始/归并来源**：claims B3b-C03, B5c-C08, B5a-C08；raw findings R10-F3, R20-F8, R16-F9
- **原始 claim**：The main router still registers /v1/admin/*; the separate admin_router only starts when admin_listen_set is true (always false), and admin bind errors are warnings. admin_router also lacks role_mw/metrics_mw/body-limit middleware. ALSO: Main router always mounts /v1/admin/* routes, while the separate admin listener spawns only if admin_listen_set is true; admin_listen defaults to 127.0.0.1:7071 with set=false and deploy/kvcat/kvcat.toml omits it, contradicting fleet.md:1578-1583 404 safety net. ALSO: kvcat.toml template has no [features] admin_listen setting; main.rs binds the separate admin listener only when admin_listen_set is true, so documented kvcat_admin port 7071 is unbound and /v1/admin/* remains on data port 7070.
- **审核事实**：router() mounts /v1/admin/* (:40-46) alongside data routes. admin_router (:54-68) has no role_mw/metrics_mw/DefaultBodyLimit layers and is only bound when admin_listen_set && addr differs (:741-744); admin_listen_set is always false at HEAD, and bind failure is only an eprintln (:765). deploy/kvcat/kvcat.toml has no [features] section; fleet.md:1581-1583 specifies admin_listen=127.0.0.1:7071 and 404 on data-port admin routes.
- **更正/准确表述**：As stated. Note data-port admin routes still require the admin bearer token (check_admin_auth), so exposure is to holders of the admin token, not unauthenticated clients.
- **核实证据**：api.rs:25-51 (router), :54-68 (admin_router); main.rs:741-767; deploy/kvcat/kvcat.toml (no features); ci/keyspace.toml:155-159; design/fleet.md:1578-1583.
- **审核备注**：Verified by code reading; no server started.
- **影响**：Management endpoints stay on the public data listener and fail open if admin bind fails, defeating management/data separation. | Non-loopback-bound kvcat exposes admin endpoints (epoch bump, flags, rules, retire) on the data plane port, and the intended localhost-only admin socket is not started by default. | Shipped deployment leaves 7071 unbound and exposes admin endpoints on data/control port 7070, breaking documented admin access and port separation.
- **建议修复**：Remove admin routes from data router, default admin_listen to loopback, make bind failure fatal, and add admin auth/role/body-limit middleware. | Remove /v1/admin/* from data router (404); always start admin listener from admin_listen when distinct; update default/template; add route-matrix test. | Add [features] admin_listen='127.0.0.1:7071' to template (explicit '' for merged mode), honor default in main.rs, return 404 on data-port admin routes, and test bindings.
- **初检方式**：Assert data-port admin returns 404, admin port 200 with admin token, and bind conflict aborts startup. | Default config: GET /v1/admin/instances on listen returns 404; on admin_listen returns 200/401 as appropriate. | Start kvcat with template and inspect sockets/log; 7071 absent and /v1/admin on 7070 returns auth not 404.
- **归并原因**：Same admin routes stay on public data listener because admin listener is not enabled.

### C120 [CONFIRMED] [high] Instance-token auth returns no Principal and never enforces identity binding
- **原始/归并来源**：claims B3b-C04, B5c-C02；raw findings R10-F4, R20-F2
- **原始 claim**：check_auth verifies only the HMAC over X-KVS3-Instance and returns unit; handlers never compare that instance to request identities (heartbeat/register path, owner, report/delta instance), so no 403 identity_mismatch exists. ALSO: check_auth returns Ok for any matching shared auth_token even when instance_tokens=require (unconditional shared_ok return), and a verified X-KVS3-Instance header identity is never compared to the request owner/path/body instance, so one valid token can act as any instance.
- **审核事实**：check_auth returns Result<(), Response> (no Principal). It verifies the HMAC over the X-KVS3-Instance header but never returns the identity; handlers (delta, claim, release, publish, register, heartbeat, report) use request owner/instance/path id without comparing. In require mode a matching shared token still ends with `if shared_ok { return Ok(()) }` (:236-238). No identity_mismatch/403 exists.
- **更正/准确表述**：As stated.
- **核实证据**：api.rs:190-243 (check_auth; :210 and :236-238 shared_ok returns; :215 header read), handlers :398-470, :518-582, :600-644, :685-749; grep 'x-kvs3-instance|identity_mismatch|Principal' only hits :215.
- **审核备注**：Design fleet.md:1272-1277 requires rejecting shared tokens in Require and 403 identity_mismatch; unimplemented.
- **影响**：A token leaked for instance A can act as, mutate claims of, and report as instance B; AV09-C2 fails. | require mode does not enforce instance tokens while auth_token is set; a compromised engine token can claim/publish/heartbeat/release under another instance id, undermining fleet identity/fencing.
- **建议修复**：Return Principal from check_auth and reject any mismatched request identity with 403 identity_mismatch across handlers and delta query. | Reject shared tokens in require mode; derive expected instance id from request fields/path and compare to authenticated header identity; add negative auth tests.
- **初检方式**：Contracts: token A with heartbeat/path/owner/delta B must return 401/403, not 200. | With require + auth_token, shared token returns 401; token for instance A on owner/path B returns 401/403.
- **归并原因**：Same instance-token auth never binds verified identity to request identity.

### C121 [CONFIRMED] [high] AV-09 duplicate-instance rejection and 5 s replacement rules unimplemented
- **原始/归并来源**：claims B3b-C05, B5c-C18；raw findings R10-F5, R20-F18
- **原始 claim**：Heartbeat revokes claims and overwrites boot_id on any boot change without a 5 s duplicate_instance 409 window; register/register_with accepts duplicate instances and no duplicate_instance path exists. ALSO: KvcatState::authority always returns row_bytes:0 and state_format:"v1" regardless of config; register_with simply overwrites boot_id/caps without 409 duplicate_instance or revoking old-boot claims when the prior boot recently heartbeated.
- **审核事实**：All core facts verified at HEAD c207e92. No `duplicate_instance` string exists anywhere in kvcat; only the engine maps that reason (engine lib.rs:2989). Design AV-09 (fleet.md:1246-1258) requires Admit{New,Same,Replaced,Duplicate} with 409 in a 5 s window.
- **更正/准确表述**：kvcat has no AV-09 admit logic: heartbeat_ext revokes old-boot claims and overwrites boot_id on any boot change with no 5 s duplicate 409 window; register_with blindly overwrites boot_id/caps; authority() hard-codes row_bytes:0 and state_format:"v1" even though features.state_format (v1/shadow/v2) is configurable.
- **核实证据**：crates/kvs3-kvcat/src/state.rs:3138-3148 (authority), 3277-3314 (register_with), 3513-3517 & 3601-3602 (revoke on boot change), 3533-3544 (duplicate_boot = same boot on OTHER instance id, not same-id duplicate); api.rs:685-711,713-750 (no 409 path); design/fleet.md:1246-1258.
- **审核备注**：grep -rn duplicate_instance crates/ → only engine lib.rs:2989. Note: `duplicate_boot` in heartbeat_ext is a different concept (boot_id reused across distinct instance ids) and disables read/write rather than 409.
- **影响**：Restart overlaps or revived partitions alternately overwrite boot_id and revoke each other's claims instead of retrying on 409; stable identity breaks. | Engines cannot learn actual authority row_bytes/state_format (validation gaps); two live processes sharing an instance id alternate boot_id and revoke claims instead of one being rejected, causing churn and duplicate writes.
- **建议修复**：Implement admit/duplicate 409 logic using last_heartbeat_ms and 5 s window in register/heartbeat; revoke only on Replaced. | Populate Authority from cfg/ns metadata; implement duplicate_instance 409 against live heartbeat window and atomically revoke old-boot claims; add tests.
- **初检方式**：Same id new boot within 1 s returns 409 with old claims intact; after 6 s it is Replaced. | Register two boot_ids for same instance within 5s expect 409; inspect authority after state_format=v2/row_bytes; assert old claims revoked only on accepted registration.
- **归并原因**：Same missing duplicate-instance 409 rule; register overwrites boot without replacement window.

### C122 [PARTIAL] [medium] Request validation omits namespace, identity, field, and list limits
- **原始/归并来源**：claims B3b-C07；raw findings R10-F7
- **原始 claim**：Handlers do not validate path namespace, owner/instance charset/length, len/xxh3/enum fields, TTL, or release/segmap/report list caps; ClaimExt/HeartbeatExt decode failures silently fall back to defaults.
- **审核事实**：Owner/instance charset/length, len/xxh3/enum fields, release/segmap/report list caps are indeed unvalidated; ClaimExt/HeartbeatExt use unwrap_or_default. However namespace validation does exist as opt-in `strict_ns` (404 unknown_ns) but only on snapshot/delta (default off); TTL is server-clamped, not unchecked; claim/publish have caps.
- **更正/准确表述**：Validation is partial: no owner/instance charset or length checks, no len/xxh3 validation (Class/Durability silently default), no caps on release/segmap/report lists, and ClaimExt/HeartbeatExt decode failures silently fall back to defaults. Namespace checks exist only via opt-in strict_ns on snapshot/delta; claim TTL is clamped (claims.rs:229).
- **核实证据**：api.rs:295-299,318,414 (check_strict_ns only snapshot/delta), 504-516 (strict_parse opt-in), 534-537 (65,536 key cap), 616-622 (4,096 obj cap), 564-582 release/646-662 segmap/664-682 report (no caps), 535 & 731 unwrap_or_default; state.rs:846-852 Durability::parse; claims.rs:229 clamp.
- **审核备注**：Severity lowered: typed decode errors return 400 and some caps exist. Core gap (owner/identity, report/release list caps, silent ext fallback) remains real.
- **影响**：Callers can create arbitrary namespaces and oversized/unvalidated payloads; invalid enums, seg fields, extensions are silently coerced or ignored.
- **建议修复**：Add typed TryFrom views validating ns, owner/instance, enums, len/xxh3, TTL and list caps; return 400 on decode errors before locks.
- **初检方式**：Malformed ns, long owner, huge ttl, wrong boot_id type, 70k release keys, oversized report must 400.

### C123 [CONFIRMED] [medium] Auth and overload gating occur after JSON body extraction
- **原始/归并来源**：claims B3b-C10；raw findings R10-F10
- **原始 claim**：Handlers extract typed/Value Json before check_auth and admit_lane; only DefaultBodyLimit 8 MiB runs earlier, with no auth/lane middleware before extraction and no spawn_blocking for large bodies.
- **审核事实**：Every protected POST handler declares a `Json<...>`/`Json<Value>` extractor, so axum buffers and parses the body before the handler body runs check_auth/admit_lane. Router layers are only DefaultBodyLimit(8 MiB), role_mw, metrics_mw; no auth middleware; no spawn_blocking anywhere in api.rs/main.rs.
- **更正/准确表述**：Auth and lane admission run inside handlers after axum's Json extractor has fully read and parsed up to 8 MiB of JSON; role_mw (role-based) is the only pre-body gate. No spawn_blocking for large bodies.
- **核实证据**：api.rs:27-50 (router layers), 518-524 claim, 600-606 publish, 646-652 segmap, 666-672 report, 685-691 register, 713-719 heartbeat, 800-805 admin_put_rules; grep spawn_blocking crates/kvs3-kvcat/src → none.
- **审核备注**：Structural: axum extractors run before handler body. Mitigating: 8 MiB limit; default deploy listens on 127.0.0.1. Severity medium is fair for multi-host deployments.
- **影响**：Unauthenticated clients force up to 8 MiB JSON parsing on tokio workers before 401 or overload lanes, enabling cheap CPU/memory DoS.
- **建议修复**：Authenticate and gate lanes in middleware/extractor before body parsing, lower pre-auth body limit, and parse large bodies in spawn_blocking.
- **初检方式**：Unauthenticated malformed large body must return 401 without body-size-dependent work.

### C124 [CONFIRMED] [high] AV-12 secret hot reload and rotation/restore commands are dead or absent
- **原始/归并来源**：claims B3b-C11, B5c-C10；raw findings R10-F11, R20-F10
- **原始 claim**：SecretFile is unused by the server, tokens load once at startup, rotate-token/restore return not available, issue-token is unrecognized, rebuild is a stub, and rollback route and secret_generation metric are absent. ALSO: kvcat loads auth/admin/fleet token files only at startup; kvcat::secret::SecretFile and reload_if_changed are unused; engine loads catalog_token_file only at init; no secret_generation/restore_seconds metrics or secret_reloaded events exist; rotate-token/issue-token subcommands are absent.
- **审核事实**：Verified: SecretFile has no non-test callers; load_token_files runs once in main before serving; engine loads catalog_token once when constructing KvcatClient; rotate-token/restore print 'not available in this build' (exit 78); issue-token is not a recognized subcommand; rebuild prints ok:true without doing work.
- **更正/准确表述**：AV-12 is unimplemented: tokens/fleet keys load once at startup (kvcat config.rs:428-445; engine lib.rs:3246), SecretFile/reload_if_changed are dead code with no 0600/charset checks, no 401 reload+retry, no secret_generation/restore_seconds metrics or secret_reloaded events, rotate-token/restore return 78, issue-token unrecognized, rebuild is a stub, no rollback route.
- **核实证据**：crates/kvs3-kvcat/src/main.rs:35-42 (subcommand match), 850-853 (not available), 854-872 (rebuild stub); config.rs:428-445; secret.rs:6-12,50-74 (no callers outside tests/secret.rs); engine lib.rs:2886-2904, 3246; api.rs:27-45 (no rollback route); grep secret_generation → none.
- **审核备注**：Additionally: TLS is not actually terminated (main.rs:700-724 only watches files; main.rs:753,801 use plain axum::serve), so SE-03 transport is also unmet.
- **影响**：Operators cannot rotate keys without restart, issue instance tokens, restore, rebuild, or roll back namespaces; AV-12 acceptance fails. | Rotating fleet/token keys requires fleet-wide restart and engine 401 does not reload catalog token; rotated files stay stale until restart, recreating RC-86 gap AV-12 targets.
- **建议修复**：Wire a periodically reloaded SecretFile holder with 0600 and key-length validation, implement AV-12 subcommands/rollback route and secret_generation metrics. | Wire SecretFile watchers into kvcat config/auth and engine catalog token (mtime/inode/length poll, retain last good); implement 401 single reload+retry; export secret_generation; add rotate-token/issue-token.
- **初检方式**：rotate-token begin and issue-token succeed; runtime token file change takes effect without restart or 401. | Rewrite token file while kvcat/engine run; verify new token accepted within 2s without restart; check secret_generation metric/event.
- **归并原因**：Same AV-12 hot reload and secret rotation commands/routes absent.

### C125 [CONFIRMED] [medium] Config accepts instance_tokens=require without fleet key and weak non-hex keys
- **原始/归并来源**：claims B3b-C12；raw findings R10-F12
- **原始 claim**：validate() never requires fleet_key_file when instance_tokens is accept/require and read_token_file does not enforce >=64 hex per line; validation also checks only current data vs current admin tokens, allowing prev-token cross-role acceptance.
- **审核事实**：validate() requires data/admin tokens unless insecure but never requires fleet_key_file when instance_tokens != off; read_token_file enforces 0600/regular file/≤2 lines but no hex charset or ≥64 length; cross-role check compares only current data vs current admin tokens.
- **更正/准确表述**：As stated. In require mode without a fleet key, check_auth rejects shared bearers and has no key to verify instance tokens, so all data requests 401 after a passing --check-config.
- **核实证据**：config.rs:448-477 (validate: no fleet_key check, current-only comparison), 599-626 (read_token_file: 0600 + line count only); api.rs:189-234 (check_auth require path uses fleet_key/fleet_key_prev); main.rs:147-155 (load_token_files → validate → 'config ok').
- **审核备注**：Verified by reading; no test in tests/config.rs covers instance_tokens/fleet_key (grep found none).
- **影响**：require-mode config passes validation then 401s all data requests; short/non-hex HMAC keys accepted; rotating one role can expose data token on admin endpoints.
- **建议修复**：Require valid fleet_key_file >=64-hex lines for instance_tokens != off, enforce key charset, and validate current/previous token pair disjointness.
- **初检方式**：check-config must reject require without fleet file and short key; cross-role prev token rejected.

### C126 [PARTIAL] [low] Secret redaction incomplete: Config serializable and Debug leaks tokens
- **原始/归并来源**：claims B3b-C13, B5c-C22；raw findings R10-F13, R20-F22
- **原始 claim**：Config derives Serialize with plaintext token/key Strings and its Debug prints access_key; SecretFile derives Debug exposing current/previous token strings, contrary to SE-03 Secret redaction. ALSO: kvs3_common::s3::sigv4::Credentials derives Debug and prints secret_access_key/session_token in cleartext; SE-03's Secret newtype/redaction across Credentials/kvcat/engine tokens was not implemented (only Kvcat Config has manual Debug redaction).
- **审核事实**：Derives are as claimed: Config derives Serialize with plaintext token Strings; manual Debug redacts auth_token/admin_token/secret_key but prints access_key; SecretFile derives Debug; Credentials derives Debug; no kvs3-common/src/secret.rs exists. However no production call site serializes a populated Config or Debug-prints Credentials/SecretFile was found.
- **更正/准确表述**：SE-03 redaction is unimplemented (no Secret newtype; Credentials and SecretFile derive Debug; Config is Serialize with plaintext tokens; Config Debug exposes access_key). Exposure is latent: the only Config serialization is Config::default() in --describe.
- **核实证据**：crates/kvs3-kvcat/src/config.rs:141 (derive Serialize), 166-171 (token fields), 255-277 (Debug); secret.rs:5-11; crates/kvs3-common/src/s3/sigv4.rs:8-12; main.rs:98-100 (only to_value(&cfg) on default); ls crates/kvs3-common/src → no secret.rs.
- **审核备注**：Downgraded to low: defense-in-depth gap versus design SE-03 §5 (fleet.md:1585-1595), not an active leak path. grep for {:?} of Credentials/SecretFile in production code found none.
- **影响**：Diagnostic serialization, Debug, or panic formatting can leak bearer tokens and S3 credentials; SE03-U1 secret scan fails. | Debug formatting/logging/panic capture of Credentials can leak the S3 secret or session token; SE-03 credential boundary and SE03-U1 assertions unmet.
- **建议修复**：Use Secret(Box<str>) with redacted Debug/expose(), remove Serialize from Config, replace secret fields, add scan tests. | Introduce redacted Secret wrapper (no Display/Serialize, Debug=***, constant-time compare) for Credentials and token/key fields; add test Debug output contains no secret.
- **初检方式**：Assert Debug and serde_json of Config/SecretFile never contain access_key, auth_token, or token values. | Format {:?} of Credentials with known secret and assert absent; grep no raw String secret fields in Credentials.
- **归并原因**：Same SE-03 incomplete secret redaction leaks credentials via Debug/Serialize.

### C127 [CONFIRMED] [medium] Instance flags endpoint in-memory only and 404 for unknown; admin_instances omits fields
- **原始/归并来源**：claims B3b-C14；raw findings R10-F14, R11-F16
- **原始 claim**：POST /v1/admin/instances/{id}/flags mutates only in-memory Instance and returns 404 for unknown ids instead of persisting a flag:{id} rule and 200 prestaged; GET /v1/admin/instances omits build_id, token, peer, seq_lag, claims, last_error.
- **审核事实**：set_flags mutates only the in-memory Instance (read_enabled/write_enabled) and admin.rs maps None to 'unknown instance' → 404. admin_instances JSON lacks build_id, token, peer, seq_lag, claims, last_error vs design AV-10 field list (fleet.md AV-10 §3).
- **更正/准确表述**：As stated. Flags are not persisted as RuleSet flag:{id} rules, unknown ids 404 instead of 200 prestaged, and GET /v1/admin/instances omits six documented fields.
- **核实证据**：crates/kvs3-kvcat/src/admin.rs:5-13; state.rs:3664-3674 (set_flags); api.rs:760-786 (admin_instances json), 887-916 (set_flags handler → 404 not_found).
- **审核备注**：Verified by reading; design ref fleet.md AV-10 lines on 'flag:{id}' and '未知实例不再 404'.
- **影响**：Flags are lost on restart/failover and cannot be pre-provisioned; documented admin instance diagnostics are missing.
- **建议修复**：Convert flags into persisted RuleSet flag:{id} rules, return 200 prestaged for unknown ids, include documented instance fields, and test restart/failover.
- **初检方式**：Unknown-id flags returns 200 and survives reload; admin_instances includes required fields.

### C128 [CONFIRMED] [medium] PUT admin/rules applies in memory and returns 200 when persistence fails; no force guard
- **原始/归并来源**：claims B3b-C15；raw findings R10-F15, R11-F15
- **原始 claim**：RuleSet::store errors or absent store set persisted=false but rules are still swapped in memory with HTTP 200; malformed expect_rev defaults to 0 and no force=true guard rejects rules matching over half active instances.
- **审核事实**：On store error `persisted=false` and rules are still swapped via replace_rules with HTTP 200. expect_rev non-u64 → 0. No force parameter is read anywhere; comment admits 'force guard is advisory'. Nuance: malformed expect_rev only bypasses rev check when cur.rev==0; otherwise 409.
- **更正/准确表述**：PUT /v1/admin/rules returns 200 and applies rules in memory even when persistence fails (persisted:false); malformed/absent expect_rev defaults to 0 (only harmful when current rev is 0); no force=true guard for broad rules.
- **核实证据**：api.rs:812 (expect_rev unwrap_or(0)), 834-875 (store; Err(_) => persisted=false), 876-885 (matched count, advisory only), 887-889 (replace_rules); state.rs:1831-1833 (replace_rules is memory-only); rules.rs:129-135 (validate has no force check).
- **审核备注**：Overstated impact: 'typo expect_rev resets rev' requires cur.rev==0.
- **影响**：Persistence failure appears successful but rules vanish on restart/failover, violating RPO 0; typo expect_rev resets rev and broad rules can isolate most of the fleet unchecked.
- **建议修复**：Persist first, return 503/409 without changing rules on failure, treat non-u64 expect_rev/force as 400, enforce force=true when matched > active/2.
- **初检方式**：Inject store error: expect 503 and unchanged eval/rev; broad rule without force rejected.

### C129 [CONFIRMED] [low] Report uses boot.check_read despite mutating state
- **原始/归并来源**：claims B3b-C16；raw findings R10-F16
- **原始 claim**：POST /v1/ns/{ns}/report takes the write lane but checks boot.check_read, so it is accepted under Gate::ReadOnly/truncated while state.report mutates tombstones, verification queue, access and applied_seq.
- **审核事实**：report handler takes the write lane (admit_lane "write") but calls boot.check_read, which permits Gate::ReadOnly. state.report mutates t_access/hits, tomb at_ms/due indexes, verify queue and instance applied_seq (frontier-only fast path is non-mutating for ns state).
- **更正/准确表述**：As stated; note the applied_seq change is on the Instance record, not namespace seq.
- **核实证据**：api.rs:664-682 (admit_lane write at 675, check_read at 679); boot.rs:114-129 (check_read allows ReadOnly); state.rs:2987-3060 (report mutations).
- **审核备注**：Low severity: ReadOnly namespaces accepting access reports is a consistency smell, not data loss.
- **影响**：Recovery/frozen ReadOnly namespaces still accept mutating reports that enqueue deletions or alter applied_seq/access state.
- **建议修复**：Use check_write for report or explicitly restrict a documented frontier-only fast path; test against Gate::ReadOnly/Failed.
- **初检方式**：With Gate::ReadOnly, corrupt-key report expected 503/read_only, currently 200.

### C130 [CONFIRMED] [low] role_mw predates authentication and leaks leader/holder on 407/421
- **原始/归并来源**：claims B3b-C17；raw findings R10-F17
- **原始 claim**：role_mw is outermost for protected routes and returns 421 with lease_state.addr() and holder() for Standby (and 503 for other states) before check_auth, exposing role and leader identity to unauthenticated clients.
- **审核事实**：role_mw is layered on the router (only metrics_mw is outside it) and returns 421 with lease_state.addr()/holder() for Standby, 503 for Loading/Draining/lease_expired, before any handler's check_auth. healthz/readyz/metrics are exempt.
- **更正/准确表述**：As stated.
- **核实证据**：api.rs:48-50 (layer order), 70-107 role_mw, 89-97 (leader/holder JSON).
- **审核备注**：Information disclosure only (role + leader address/holder string); low.
- **影响**：Unauthenticated data-port clients can distinguish standby/loading/draining and harvest leader address/holder strings.
- **建议修复**：Authenticate before returning role/leader details or redact leader/holder for unauthenticated probes.
- **初检方式**：Standby snapshot without Authorization must return 401 or redacted body, not leader/holder.

### C131 [CONFIRMED] [medium] kvcat API/feature/TLS tests are false-green for SE-02/SE-03/AV-09/AV-12 gaps
- **原始/归并来源**：claims B3b-C18；raw findings R10-F18
- **原始 claim**：Tests never parse admin_listen/tls keys, call admin_router, exercise instance-token binding, test strict_parse or POST strict_ns, use fake PEMs for TLS validation, and mostly construct Config without validate/auth.
- **审核事实**：No test references admin_router, admin_listen, instance_tokens/x-kvs3-instance, fleet_key, strict_parse, or control_tls parsing; strict_ns is tested only via GET snapshot. tls test uses fake 'abc' PEMs and validate_pair only checks substrings. Config in tests is built via Default without validate().
- **更正/准确表述**：As stated. Additionally, tests cannot detect that TLS is never actually terminated: main.rs serves with plain axum::serve on both listeners.
- **核实证据**：tests/api.rs:10-26 (app() builder), 587-606 (GET strict_ns only); tests/tls.rs:9-23 + tls.rs:30-40 (substring check); tests/secret.rs:4-27; tests/features.rs:3-21; tests/config.rs (2 tests, no instance_tokens); main.rs:753,801 (axum::serve).
- **审核备注**：grep -rn 'admin_router|admin_listen|instance_token|x-kvs3-instance|fleet_key|strict_parse|control_tls|tls_cert' crates/kvs3-kvcat/src/tests/ → only strict_ns hits.
- **影响**：Ignored SE-03 keys, plaintext transport, missing identity binding, strict parsing, ns caps, and weak fleet keys pass CI unnoticed.
- **建议修复**：Add contract and negative tests for SE-03 parsing/TLS, admin separation/404, AV-09 binding/409, SE-02 validation/ownership/ns, report gate, fleet keys.
- **初检方式**：New acceptance tests must fail on current HEAD as cited.

### C132 [CONFIRMED] [high] Takeover serves Active before authoritative reload, losing acknowledged writes
- **原始/归并来源**：claims B3b-C20；raw findings R11-F1
- **原始 claim**：Lease takeover sets Role::Active before main spawns asynchronous takeover_reauthoritative; role_mw admits claim/publish/register/report to stale state while snapshot reload later replaces the namespace map and discards concurrent writes.
- **审核事实**：become_active sets Role::Active inside acquire_once (lease.rs:756) before main spawns takeover_reauthoritative. role_mw then admits writes; publish is not gated by takeover quarantine (only tombstone claims/deletes are). takeover_reauthoritative reloads each ns and does map.insert, wholesale replacing NsState, discarding writes accepted in between.
- **更正/准确表述**：As stated. Window is bounded by reload time per namespace, so 'critical' is defensible but I rate it high: acknowledged publishes/claims in the window are lost and reads regress to stale state.
- **核实证据**：lease.rs:748-760; main.rs:289-307 (spawn after acquire); api.rs:80-87 (role_mw admits on Active); snapshot.rs:1432-1457 (map.insert at 1450, persist at 1454); state.rs:1811-1825 & 2803 (quarantine only affects Tomb/deletes).
- **审核备注**：No follow-read/AV-07 exists (grep follow/catch_up in main.rs/lease.rs → none), so standby state is boot-stale.
- **影响**：A standby accepts publishes as Active against stale boot-loaded state; when reload installs NsState, acknowledged publishes disappear and reads regress.
- **建议修复**：Gate all ns ReadOnly/Loading until takeover_reauthoritative completes; set Active only after reload+fence+persist, and fail closed on reload errors.
- **初检方式**：Delay reload in fake-store test: claim/publish after takeover must be rejected/busy and no publish lost.

### C133 [CONFIRMED] [high] Mount-derived write-meter device "major:minor" cannot be parsed, closing write gate
- **原始/归并来源**：claims B3b-C22, B5a-C03；raw findings R11-F3, R16-F3
- **原始 claim**：device_for_volume returns "major:minor", but block_stat_path expects a /dev node path and stats /dev/{name}, so every mount-derived meter source fails; with supplied template write_meter_source uses volumes and no smart_devices. ALSO: deploy/kvcat/kvcat.toml enables smart_log write meter but no [features] smart_devices; dwpd device_for_volume returns major:minor strings that block_stat_path cannot stat, so every meter read errors and the write gate blocks claims.
- **审核事实**：device_for_volume returns "major:minor"; block_stat_path then stats /dev/<name> or the literal string, neither of which exists for e.g. "253:0" (ls /dev | grep -c ':' → 0 here), so every mount-derived source errors → judge Failed after 30 s → WRITE_GATE_METER_WRITE blocks claims/heartbeat write grants. Template sets smart_log with no [features] smart_devices.
- **更正/准确表述**：As stated. Fix path is straightforward: read /sys/dev/block/{major}:{minor}/stat directly for "M:m" strings.
- **核实证据**：dwpd.rs:281-291 (block_stat_path), 302-313 (device_for_volume → "major:minor"), 331-355 (read_write_meter fallback to volumes), 254-266 (judge 30 s); state.rs:3409-3434 (set WRITE_GATE_METER_WRITE on Failed), 3641, api.rs:548-550; deploy/kvcat/kvcat.toml:21-25; kvcat.service:27 PrivateDevices=yes.
- **审核备注**：No unit test covers device_for_volume/read_sysfs_write_bytes (grep in tests/dwpd.rs → none).
- **影响**：Standard deployment meter_tick reaches Failed after 30 s and WRITE_GATE_METER_WRITE blocks all writes (claims busy, write_enabled=false). | Shipped deployment marks meter Failed; after ~30s all put claims and heartbeat write grants are rejected while reads continue (/v1/readyz degraded).
- **建议修复**：Accept major:minor by parsing and reading /sys/dev/block/{major}:{minor}/stat, or return a resolvable device path; add mount-derived unit test. | Configure explicit smart_devices and allow devices in unit (or sysfs lookup), make block_stat_path accept major:minor, and add template config/meter tests.
- **初检方式**：read_sysfs_write_bytes("253:0") returns Ok or test template never sets meter-write gate. | Confirm metadata('/dev/259:0') and read_sysfs_write_bytes fail; run template kvcat and observe claims busy after 30s.
- **归并原因**：Same mount-derived major:minor write-meter path unparseable, making meter fail and gate writes.

### C134 [CONFIRMED] [medium] CP-13 lifecycle state is helper-only; idle namespaces deleted immediately
- **原始/归并来源**：claims B3b-C23, B3a-C20；raw findings R11-F4, R08-F20
- **原始 claim**：lifecycle.rs Life/can_freeze/frozen_expired helpers have no production users; gc::reclaim_namespaces deletes meta keys and removes namespaces directly, restore_ns only clears failure flags, and persisted life/frozen fields are unused. ALSO: lifecycle.rs has only unit-test callers; gc_tick reclaim_namespaces removes empty idle namespaces immediately after deleting only v1 snap-latest/state-latest, with no freeze, 7-day retention, purging state, or v2 MANIFEST/checkpoint/WAL cleanup.
- **审核事实**：Life/can_freeze/frozen_expired/shard_prefix have only test callers; persist2 format life/frozen_at_ms fields are never read/written outside format.rs. reclaim_namespaces deletes only v1 snap_key/state_key then removes the ns from the map (no freeze, no 7-day retention, no v2 MANIFEST/WAL cleanup). restore_ns only clears failure flags/gate. ns_frozen/ns_purged/ns_restored events are never emitted.
- **更正/准确表述**：As stated; 'immediately' means after ns_reclaim_idle_s (default 3600 s) idle with no freeze stage, not instant.
- **核实证据**：lifecycle.rs:1-65; gc.rs:302-391 (reclaim: snap_key/state_key only, map.remove at 373-380), called at gc.rs:1084; api.rs:936-968 (restore_ns); persist2/format.rs:159-160,185-186; grep 'lifecycle::|Life::|can_freeze' → only tests/lifecycle.rs.
- **审核备注**：Severity medium rather than high: reclaimed namespaces are empty (no objects/claims), so no object data is lost; impact is CP-13 non-conformance and orphaned v2 keys that resurrect on restart.
- **影响**：Idle namespaces are permanently purged instead of frozen/restorable for 7 days; WAL/v2 metadata keys are left orphaned and data_routes_registered has no effect. | No freeze/restore window or Purging/Frozen states; v2 reclaim removes in-memory ns but leaves MANIFEST/shards/WAL so restart reloads it.
- **建议修复**：Persist CP-13 active/frozen/purging/orphan state, freeze under write lock, purge all meta keys under persistence lock, wire restore and data routes. | Wire lifecycle into boot/reconcile/GC: freeze empty idle ns, purge all metadata families under persist lock with Frozen fallback, retain 7 days, handle v2 prefix.
- **初检方式**：Contract tests CP-13-T3/T4 for freeze, restore at day 6, purge day 8, delete-failure return to Frozen. | Freeze/restore before/after 7 days; delete AccessDenied -> Frozen; v2 reclaim then restart ns does not reappear.
- **归并原因**：Same CP-13 lifecycle helpers unused and GC reclaim deletes idle namespaces directly.

### C135 [CONFIRMED] [medium] CP-13 sharded rate-limited reconcile and reconcile_pages_per_s unimplemented
- **原始/归并来源**：claims B3b-C24；raw findings R11-F5
- **原始 claim**：reconcile_pages_per_s is parsed but never used; reconcile_ns LISTs the whole kv/{ns}/ prefix sequentially with no 16/256-shard selection or global page token bucket.
- **审核事实**：reconcile_pages_per_s is parsed (features.rs:430-431) and defaulted but never read outside features.rs. reconcile_ns lists the whole kv/{ns}/ prefix (1000/page, loop) with no shard selection; reconcile_all iterates all namespaces sequentially. shard_prefix is only referenced by tests.
- **更正/准确表述**：As stated.
- **核实证据**：features.rs:154,281,315,430-431; reconcile.rs:84-127 (prefix kv/{ns}/ full LIST), 492-537 (reconcile_all); lifecycle.rs:59-61; grep reconcile_pages_per_s crates/ → features.rs only.
- **审核备注**：Verified by grep; pacing setting is a no-op.
- **影响**：Configured pacing is ignored, full-prefix hourly scans block foreground latency, and CP-13 KPI-27/GN-04 cannot be met.
- **建议修复**：Implement shard selection and global paced loop consuming reconcile_pages_per_s and shard cursors, or remove setting and mark CP-13 incomplete.
- **初检方式**：Recording-store test asserts shard prefixes and page timing within configured rate.

### C136 [CONFIRMED] [high] AV-08 multi-bucket config accepted but runtime is single-bucket
- **原始/归并来源**：claims B3b-C25, B5c-C11；raw findings R11-F6, R20-F11
- **原始 claim**：features.buckets is validated but only allowed_bucket consumes it; main creates one LeaseClient for s3_bucket, and state authority/persistence/rules/snapshot/lease keys all use s3_bucket with no BucketRt/BucketSet/anchor_mismatch/per-bucket logic. ALSO: max_objects, delta_log_max_changes, ckpt_round_s, reconcile_pages_per_s, ha, read_focus and rule_bucket appear only in features.rs parsing/defaults with no non-test readers; buckets() is only an allowlist and hier_share has no production caller.
- **审核事实**：features.buckets is validated (config.rs:538-560) but only allowed_bucket (state.rs:1905-1907, used at 3194 as register allowlist) reads it. main.rs:277-285 creates one LeaseClient for cfg.s3_bucket; authority() (state.rs:3138-3148), persist (snapshot.rs:673-680), rules (rules.rs:105) and readyz (boot.rs:530 buckets: None) all use s3_bucket. No BucketRt/BucketSet/anchor_mismatch anywhere. max_objects, delta_log_max_changes, ckpt_round_s, reconcile_pages_per_s, ha, read_focus, rule_bucket exist only in features.rs parsing; hier_share (shares.rs:161) has only test callers.
- **更正/准确表述**：As stated; all sub-assertions verified at HEAD.
- **核实证据**：config.rs:367-380,538-560; state.rs:1905-1907,3194,3138-3148; main.rs:277-285; boot.rs:530; snapshot.rs:673-680; features.rs:121-156,218-256; shares.rs:161 (callers: tests/shares.rs only)
- **审核备注**：grep -rn for each feature name outside features.rs/tests returns nothing; grep BucketRt|BucketSet|anchor_mismatch returns nothing; LeaseClient::new only in main.rs:277 and tests.
- **影响**：Additional buckets are never leased, fenced, written, or reported; another process can write them without coordination, breaking single-writer guarantees. | Configuring CS-04 capacity, CP-04 delta bound, CP-10 pacing, CP-13 reconcile pace, AV-07 HA, DP-18 read_focus, AV-10 rule_bucket and AV-08 multi-bucket allocation has no effect or warning; design guarantees unmet.
- **建议修复**：Implement BucketRt/BucketSet with per-bucket anchored leases, anchor_mismatch, ns routing, shares and readyz, or reject multi-bucket config. | Implement each behavior or reject/flag unsupported with warning/metric; wire buckets()/hier_share into per-bucket allocation and accounting; add behavior tests, not parser-only.
- **初检方式**：buckets=[A,B] test expects leases for both and anchor mismatch handling. | Set each feature to non-default and assert observable behavior (max_objects stops eviction/writes; delta_log_max_changes trims log; buckets allocates shares).
- **归并原因**：Same AV-08 multi-bucket config unsupported; runtime remains single-bucket.

### C137 [CONFIRMED] [medium] Graceful shutdown never calls release_once; lease slot never populated
- **原始/归并来源**：claims B3b-C26；raw findings R11-F7
- **原始 claim**：lease_client_slot is initialized None and only assigned None; the active LeaseClient moves into the lease loop, so shutdown's slot.take() is always None and release_once is unreachable.
- **审核事实**：main.rs:244-245 initializes lease_client_slot=None; the only writes are `*slot.lock().await = None` (main.rs:309) after acquire. The LeaseClient is moved into the spawned loop and never stored in the slot. Shutdown (main.rs:832-835) takes the slot, always None, so release_once (lease.rs:997-1009) is unreachable in production; only tests/lease.rs:152 calls it. Design AV-03(5) requires persist then write state=released.
- **更正/准确表述**：As stated.
- **核实证据**：main.rs:244-245,252,277-285,309,832-835; lease.rs:997-1009
- **审核备注**：grep slot.lock|lease_client_slot|release_once in main.rs and src/.
- **影响**：On SIGTERM LEASE is never marked released; cross-host standbys miss immediate takeover and must wait 6 s for ETag stability.
- **建议修复**：Share/store the active client or signal lease loop shutdown, then call release_once after final persist before exit.
- **初检方式**：Shutdown test with fake store asserts LEASE state=eleased put_if_match occurs.

### C138 [CONFIRMED] [medium] become_active writes flock without holding it and never retries
- **原始/归并来源**：claims B3b-C27；raw findings R11-F8
- **原始 claim**：become_active ignores try_lock failure and writes flock contents unconditionally while the renewal loop never retries the lock; a later process acquiring flock reads the live primary's nonce and takes over immediately.
- **审核事实**：become_active (lease.rs:748-762) does `if !fl.is_held() { let _ = fl.try_lock(); }` then unconditionally `fl.write_contents(nonce, epoch)` via std::fs::write (lease.rs:652-656, truncate+write, not blocked by advisory flock). renew_once (lease.rs:936+) never touches flock; the renew loop in main.rs:312-349 has no retry. acquire_once (lease.rs:870-878) treats held-flock+nonce match as immediate takeover, so a P3 acquiring the lock after P1 exits reads P2's nonce and usurps live P2. Design AV-03(3) requires holding flock and retrying every 200 ms.
- **更正/准确表述**：As stated.
- **核实证据**：lease.rs:652-656,748-762,870-878,936-960; main.rs:312-349
- **审核备注**：FlockFile::try_lock is LOCK_EX|LOCK_NB (lease.rs:620-632); no flock refs in renew_once. Design fleet.md AV-03(3) lines ~640-650.
- **影响**：P3 can falsely take over from live P2 via matching nonce, causing epoch bump and reload window; crash fast path for new primary is lost.
- **建议修复**：Write lock contents only while flock is held, retry every 200 ms until acquired, release on lease loss, and avoid truncating unheld lock files.
- **初检方式**：Three-client test: P3 after P2 ETag takeover and P1 flock release must remain Standby.

### C139 [CONFIRMED] [high] timeline_history never populated; fork_seq always 0 and stale timelines accepted
- **原始/归并来源**：claims B3b-C28, B3a-C19；raw findings R11-F9, R08-F19
- **原始 claim**：record_timeline has no production caller; timeline_history stays empty so safe_seq_for returns 0, heartbeat fork_seq is 0, and timeline_acceptable accepts any client timeline. ALSO: Production lease acquisition sets st.timeline without calling record_timeline, so history stays empty and safe_seq_for=0; register always uses safe_seq_for(0) ignoring RegisterRequest.timeline; delta checks only timeline_acceptable and lacks since>safe_seq check.
- **审核事实**：record_timeline (state.rs:1737) has no production caller (only tests/state.rs:1413-1414); timeline_history stays empty. fence::safe_seq (fence.rs:16-26) returns 0 for empty history, so safe_seq_for is always 0 and heartbeat fork_seq (state.rs:3656) is 0; timeline_acceptable returns `history.is_empty() || ...` (state.rs:1793) so any timeline passes. main.rs:293-294 stores st.timeline without recording. register uses safe_seq_for(0) (state.rs:3271). Delta only checks timeline_acceptable (api.rs:435-443), no since>safe_seq 410. persist2 manifest.history (runtime.rs:778) is never fed into state (history_pairs only in tests).
- **更正/准确表述**：As stated; minor ref: record_timeline test call is tests/state.rs:1413-1414.
- **核实证据**：state.rs:1737-1795,3271,3656; fence.rs:16-26; api.rs:435-443; main.rs:293-294; persist2/runtime.rs:778-786; format.rs:236 (history_pairs, test-only)
- **审核备注**：grep -rn record_timeline|history_pairs crates/ → only definitions and tests.
- **影响**：Every failover heartbeat forces full snapshot resync instead of fork_seq bound, and delta never returns 410 timeline_changed for stale clients; AV-04 timeline safety unimplemented. | After writer-epoch switch register/heartbeat return fork_seq=0 and delta returns 200 instead of 410 timeline_changed when since exceeds safe_seq; CP-11/X-14 contract unenforced.
- **建议修复**：Record timeline transitions and fork_seq on takeover/reload, seed from MANIFEST on boot, and implement delta 410 timeline_changed check. | Call record_timeline on every timeline transition/recovery; use RegisterRequest.timeline for fork_seq; pass client timeline to delta and return 410 when since>safe_seq.
- **初检方式**：Takeover test expects heartbeat fork_seq at fork point and stale delta rejected 410. | With recorded history, delta old timeline since>safe_seq returns 410; register with req.timeline returns matching fork_seq.
- **归并原因**：Same timeline history unpopulated and fork_seq always zero.

### C140 [CONFIRMED] [medium] Empty usage_volumes converted Failed to Ok; WRITE_GATE_METER_USAGE never set
- **原始/归并来源**：claims B3b-C31；raw findings R11-F12
- **原始 claim**：meter_tick returns Failed with u_failed=0 for empty volumes, then the else-if u_failed==0 branch converts it to Ok, clearing or never setting WRITE_GATE_METER_USAGE.
- **审核事实**：meter_tick with empty vols returns (judge(0,0,stale), 0) = (Failed, 0) (state.rs:3366-3377; judge total==0 → Failed at dwpd.rs:255-256). Then `else if u_failed == 0 { MeterState::Ok }` (state.rs:3405-3407) converts it to Ok, and set_write_gate_bit(WRITE_GATE_METER_USAGE, false) (state.rs:3433) clears the gate. Design AV-05 §2/§配置 explicitly says zero sources = Failed and METER_USAGE must stay set when volumes are empty.
- **更正/准确表述**：As stated.
- **核实证据**：state.rs:3366-3377,3401-3408,3433-3434; dwpd.rs:254-266; design fleet.md AV-05 (2) and 配置段落
- **审核备注**：Traced by reading; judge(0,0,_) is Failed by inspection. tests/dwpd.rs:161-167 asserts read_usage with empty volumes returns Ok(0.0), i.e. the old semantics.
- **影响**：With statvfs/accounted and no usage volumes, kvcat clears METER_USAGE and accepts writes with no usage signal; GC sees zero usage so watermark eviction never triggers.
- **建议修复**：Keep empty-volume failure as Failed with nonzero failed count; distinguish accounted intentional Ok explicitly so METER_USAGE stays set.
- **初检方式**：Empty usage_volumes meter_tick must return Failed and METER_USAGE gate set; claims busy.

### C141 [CONFIRMED] [medium] Suspended returns 503 for heartbeat/register; heartbeat ignores lease validity
- **原始/归并来源**：claims B3b-C32；raw findings R11-F13
- **原始 claim**：role_mw treats Suspended as read-only only for snapshot/delta/segmap/epoch and returns 503 lease_expired for heartbeat/register; design requires normal heartbeat/register with write_enabled=false. heartbeat write_enabled also ignores lease validity.
- **审核事实**：role_mw (api.rs:80-107) for Suspended passes only is_read routes (snapshot/delta/segmap/epoch); heartbeat/register fall to gate_error(503, lease_expired). Design fleet.md §1.2 table (lines 50-57) requires Suspended: register/heartbeat 正常 with write_enabled=false. heartbeat_ext write_enabled (state.rs:3633-3639) checks inst/ns/rules/duplicate_boot/write_gate_bits only; WRITE_GATE_LEASE (state.rs:1553) is never set anywhere, so lease validity is not reflected.
- **更正/准确表述**：As stated.
- **核实证据**：api.rs:80-107; state.rs:3633-3639,1553; design fleet.md:54
- **审核备注**：grep WRITE_GATE_LEASE → only the const definition.
- **影响**：During lease expiry engines get 503 instead of write_enabled=false, cannot update grants/views, and if gates were fixed heartbeat would still report write_enabled=true.
- **建议修复**：Allow heartbeat/register in Suspended and reads in Draining, set write_enabled=false when suspended, and include lease validity in write checks.
- **初检方式**：Expired lease heartbeat/register must return 200 write_enabled=false, not 503.

### C142 [CONFIRMED] [medium] RULES not reloaded on takeover; multi-bucket copies unmaintained
- **原始/归并来源**：claims B3b-C33；raw findings R11-F14
- **原始 claim**：load_rules runs only at boot and takeover never reloads RULES; state load_rules and admin PUT touch only cfg.s3_bucket, so post-boot primary rule changes are missing after failover and AV-10 multi-bucket backfill is absent.
- **审核事实**：load_rules has exactly one production caller: boot.rs:346 in run_boot. takeover_reauthoritative (snapshot.rs:1432-1459) reloads namespaces only; main.rs takeover path (289-307) never calls load_rules. state.load_rules (state.rs:1849-1867) and admin PUT (api.rs:836-853) use cfg.s3_bucket only. Rules changed on the primary after a standby's boot are therefore not re-read on takeover.
- **更正/准确表述**：As stated; correct the rules.rs ref: RuleSet::load is rules.rs:140-162, store 164-189, key 103-106 (file is 194 lines; 197-201 does not exist).
- **核实证据**：boot.rs:346; state.rs:1849-1867; api.rs:836-853; snapshot.rs:1432-1459; rules.rs:103-106,140-189
- **审核备注**：grep -rn load_rules → boot.rs:346 and definition only.
- **影响**：Isolation/flag rules created on primary after standby boot vanish after failover, re-enabling isolated instances; other buckets' RULES copies are never written or read.
- **建议修复**：Reload all buckets' RULES choosing max rev and backfill lagging buckets on every takeover before opening writes; make PUT write all buckets.
- **初检方式**：Failover test with modified RULES object asserts eval_rules reflects new write=false rule.

### C143 [CONFIRMED] [medium] DWPD sliding window mishandles cumulative counter resets
- **原始/归并来源**：claims B3b-C34；raw findings R11-F17
- **原始 claim**：DwpdTracker::record stores raw cumulative values and bytes_in_window uses saturating_sub; after a counter reset window delta becomes 0 and calibrate restores base_w_avg instead of counting the new value.
- **审核事实**：DwpdTracker::record (dwpd.rs:118-129) stores raw cumulative values; bytes_in_window (131-149) uses last_cum.saturating_sub(base_cum). After a reset (new value < previous) the window delta saturates to 0, dwpd_24h reads 0, and calibrate (176-193) takes the else branch restoring base_w_avg (full rate) and seven_day_alert is suppressed. Design AV-05(1) requires delta = new value on reset. tests/dwpd.rs:44-95 has no reset sequence.
- **更正/准确表述**：As stated; note the 24h DWPD figure is masked up to 24h and the 7-day alert up to 7 days.
- **核实证据**：dwpd.rs:118-129,131-149,176-193; tests/dwpd.rs:44-95; design fleet.md AV-05 (1) '计数器在重启或换盘后归零'
- **审核备注**：Traced by hand: record(0,1000); record(day,100) → base_cum=1000 → 100.saturating_sub(1000)=0.
- **影响**：After reboot/controller reset, up to 7 days of pre-reset samples mask writes; DWPD reads 0, full write rate restored, alerts suppressed, allowing over-budget writes.
- **建议修复**：Track counter epochs; when new value < previous treat delta as new value or rebase, truncate pre-reset samples, and test reset sequence.
- **初检方式**：record(0,1000) then record(day,100) must yield bytes_24h==100.

### C144 [CONFIRMED] [medium] LeaseMode::Warn still flips role to Standby and returns 421
- **原始/归并来源**：claims B3b-C36；raw findings R11-F19
- **原始 claim**：acquire_once sets Role::Standby when another holder is observed even in LeaseMode::Warn, and role_mw returns 421 for all non-active roles, contradicting warn semantics that only log/count and never block writes.
- **审核事实**：KvcatState::new sets role Active for non-Enforce modes (state.rs:1655-1661), but acquire_once unconditionally calls lease.set_role(Role::Standby) when another holder is observed (lease.rs:933) without checking mode. LeaseState::role (lease.rs:233-241) returns the Standby base for any mode, and role_mw (api.rs:84-98) returns 421 for Standby on every non-health route. Design AV-03 config says warn must not stop writes or exit.
- **更正/准确表述**：As stated.
- **核实证据**：lease.rs:933,233-241; state.rs:1655-1661; api.rs:84-98; main.rs:329,343
- **审核备注**：grep mode in lease.rs: mode only consulted in check() and role() for Enforce/Suspended; acquire_once ignores it.
- **影响**：In R5.2 warn rollout, an observing instance rejects all data/control clients with 421 instead of continuing warn behavior, breaking mixed-version operation.
- **建议修复**：Keep role Active in Warn or make role_mw derive blocking from LeaseMode so only Enforce returns 421; add two-client warn test.
- **初检方式**：Warn mode with existing LEASE must keep data routes allowed, not 421.

### C145 [CONFIRMED] [low] DWPD/capacity calibration uses hardcoded 20x7.68 TB default vs measured statvfs
- **原始/归并来源**：claims B3b-C37；raw findings R11-F20
- **原始 claim**：w_avg defaults to 20*7.68 TB and main calibrates DWPD using cfg.total_capacity_bytes(), while GC effective_total uses min(total_bytes, statvfs); smaller measured capacity is overstated in write budget.
- **审核事实**：Config::total_capacity_bytes() defaults to 20*7.68TB and w_avg() derives from 20*7.68e12 (config.rs:399-410). The DWPD loop (main.rs:629-645) calls calibrate/seven_day_alert with cfg.total_capacity_bytes() and cfg.w_avg(), never the statvfs-measured capacity. gc::effective_total (gc.rs:72-90) uses min(total_bytes, statvfs_total). Design AV-05(4) requires min(statvfs,total_bytes) and w_avg derived from measured capacity.
- **更正/准确表述**：As stated.
- **核实证据**：config.rs:399-410; main.rs:629-645; gc.rs:72-90
- **审核备注**：Only applies when total_bytes/w_avg_bytes_per_s are unset; low severity agrees with reviewer.
- **影响**：On smaller arrays GC and DWPD disagree: DWPD understated and write rate over-allowed; seven-day alert threshold uses wrong capacity.
- **建议修复**：Compute effective capacity once per tick as min(statvfs, total_bytes) and use it for GC, DWPD calibration, and w_avg derivation.
- **初检方式**：With total_bytes=None and smaller fake statvfs, GC and DWPD capacities must match.

### C146 [CONFIRMED] [medium] Lifecycle/fencing/quotas tests false-green for production wiring
- **原始/归并来源**：claims B3b-C38；raw findings R11-F21
- **原始 claim**：Tests cover detached helpers/codecs: lifecycle helpers have no production caller, frontier GEN_CAP swap untested, persist2_fence tests encode/decode only, lease tests skip flock/shutdown, rules tests skip takeover/persist failure, dwpd tests assert old empty-volumes Ok and omit reset.
- **审核事实**：lifecycle.rs helpers (can_freeze, frozen_expired, Life::data_routes_registered, shard_prefix) have no callers outside lifecycle.rs and tests/lifecycle.rs. tests/frontier.rs:16-26 comment admits the GEN_CAP swap (frontier.rs:97) is not exercised. tests/persist2_fence.rs is pure encode/decode; notably persist2::fence::fence_ns (fence.rs:108) has no production caller. tests/lease.rs:103-165 never uses with_flock_path or the shutdown slot. tests/dwpd.rs:161-167 asserts empty-volumes read_usage Ok(0.0). tests/rules.rs:54-95 is a store/load roundtrip only.
- **更正/准确表述**：As stated.
- **核实证据**：lifecycle.rs:41-59 (no callers); frontier.rs:9,97; tests/frontier.rs:16-26; persist2/fence.rs:108; tests/persist2_fence.rs:4-41; tests/lease.rs:103-165; tests/dwpd.rs:161-167; tests/rules.rs:54-95
- **审核备注**：grep -rn can_freeze|frozen_expired|data_routes_registered|shard_prefix and fence_ns outside definitions → none.
- **影响**：CI passes while lifecycle, fence_ns, frontier cap, shutdown release, takeover RULES, and meter fail-closed paths are dead or broken.
- **建议修复**：Add integration/contract tests driving production call paths and failure injection for CP-13, AV02/03/04/08/10, AV05, DP02 boundaries.
- **初检方式**：Mutating production wiring must fail tests; assert record_timeline/fence_ns/delete_checked calls.

### C147 [CONFIRMED] [high] Non-ASCII sig / lone-surrogate hint fields raise instead of rejecting
- **原始/归并来源**：claims B4a-C01, B4b-C01；raw findings R12-F1, R14-F1
- **原始 claim**：verify_hint() passes unchecked Unicode sig to hmac.compare_digest and encodes tenant unguarded; a client hint with non-ASCII sig or JSON surrogate raises out of ReqState.parse/on_new_request instead of returning (False, bad_fields). ALSO: hints._check_common_fields accepts non-ASCII Unicode sig (only control chars <0x20/0x7F rejected); verify_hint calls hmac.compare_digest on str, raising TypeError. ReqState.parse and gateway _accept_client_hints do not catch it.
- **审核事实**：_check_common_fields rejects sig only if non-str/empty/control-char (hints.py:152-154); tenant.encode('utf-8') at hints.py:133 is unguarded. verify_hint calls hmac.compare_digest(sig, expected) on str (hints.py:183,187). Repro at HEAD: sig='é'*64 → TypeError 'comparing strings with non-ASCII characters is not supported'; tenant='\ud800' → UnicodeEncodeError from tenant.encode. Callers request_state.py:353-355 (ReqState.parse) and gateway/plugin.py:49 do not catch. Default trust_client_hints='signed' (config.py:295).
- **更正/准确表述**：As stated.
- **核实证据**：python/kvs3/hints.py:133,152-154,183,187; request_state.py:353-355; gateway/plugin.py:49; config.py:295
- **审核备注**：Ran /tmp/opencode/hint_check.py against python/kvs3: both inputs raise; valid signed hint returns (True,'ok'). json.loads accepts lone-surrogate escapes.
- **影响**：Unauthenticated request can force an unhandled exception on scheduler request creation (or gateway 500), bypassing reject-and-fallback-to-auto. | Any client sending kv_transfer_params.kvs3 triggers an uncaught exception in ReqState.parse/_on_new_request or gateway rewrite, yielding 500; rejection metrics and fallback bypassed.
- **建议修复**：Validate sig as 64 ASCII hex chars and UTF-8 encodability, or catch UnicodeError/TypeError in verify_hint returning bad_fields; add non-ASCII/surrogate tests. | Validate sig as 64 lowercase hex chars or compare ASCII bytes in try/except; return (False,'bad_sig') on Unicode/TypeError; add non-ASCII and wrong-length tests.
- **初检方式**：verify_hint with sig='é'*64 and tenant='\\ud800' should return (False,'bad_fields'), not raise; run request_state and hints security tests. | Call hints.verify_hint with sig='é' and valid fields; currently TypeError, after fix returns (False,'bad_sig' or 'bad_fields').
- **归并原因**：Same unvalidated Unicode hint sig/tenant raises instead of rejecting bad hint.

### C148 [CONFIRMED] [high] Default v1 tentative path suppresses waiting after HIT and allows HITs after RETRY
- **原始/归并来源**：claims B4a-C02；raw findings R12-F2
- **原始 claim**：_lookup_v1 sets v1_hit_or_retry on any HIT, which _v1_tentative treats as already-RETRY returning None (turned into MISS without _try_wait). After a real RETRY, later present keys in the step are not suppressed and return HIT.
- **审核事实**：_lookup_v1 sets st.v1_hit_or_retry=True on every HIT (vllm_tier.py:736-737). _v1_tentative returns None when the flag is set (668-672), converted to MISS at 744-746 without calling _try_wait. After a real RETRY (682) later present keys go through admit → HIT (727-737), no suppression. Repro with default features (admission_bw=v1, read_exec=v1): k1 present + k2 tentative → k1 HIT, k2 MISS, tentative_probe calls=0; k1 RETRY then k2 present → k2 HIT.
- **更正/准确表述**：As stated; correct ref: tests/vllm_contract/test_scan.py is 53 lines; test_scan_a_retry_defers_after_hit is at lines 15-21.
- **核实证据**：vllm_tier.py:668-672,682,727-737,744-746; request_state.py:248; features.py:103,105; tests/vllm_contract/test_scan.py:15-21
- **审核备注**：Reproduced with FakeEngine via /tmp/opencode/c148_repro2.py (no pytest available in env).
- **影响**：With defaults, cold-HIT+tentative requests never evaluate bounded waiting and return MISS; after RETRY extra keys report HIT, breaking DP-10 semantics and scan/HIT counting.
- **建议修复**：Track retry separately from hit; call _try_wait on first tentative even after earlier HITs; after RETRY return MISS for remaining step lookups without caching/FFI; add sequence tests.
- **初检方式**：FakeEngine test k1 present/k2 tentative: expect HIT then RETRY (tentative_probe once); k1 RETRY then k2 present: expect MISS.

### C149 [PARTIAL] [medium] v2 waits after admitting prefix and leaves wait_t0 stale when p.loads blocks _try_wait
- **原始/归并来源**：claims B4a-C03；raw findings R12-F3
- **原始 claim**：_replan's v.ok branch calls _try_wait after admitting prefix [i,hi), setting wait_t0/retry=hi and returning RETRY instead of prefix HIT then MISS. Later p.loads>0 makes _try_wait return hi without clearing wait_t0, so load time accumulates into waited and can trigger premature timeout/wait_over.
- **审核事实**：The stale wait_t0 effect is real: after a prefix-admitted wait (wait_t0 set, retry=hi), _replan returns early for inside keys with p.loads>0 (vllm_tier.py:611-614) or non-inside with p.loads>0 (598) without _end_wait; after the load completes, the next _replan hits _end_wait('hit') at 619-620 or _try_wait (520) and counts the load time as waited. Repro: 2.0s load → tentative_wait_seconds=2.01, wait_over=True. However _try_wait's p.loads early return (510-511) is unreachable from _replan in v2, and HIT-then-RETRY within a step is the DP-10 contract (test_scan.py:15-21), not a defect.
- **更正/准确表述**：In v2, wait_t0 is not cleared when the step boundary or in-flight loads interrupt the wait; the subsequent _replan (v.ok → _end_wait('hit') or _try_wait) counts load/step time into waited, inflating tentative_wait_seconds and setting wait_over prematurely. Prefix HIT followed by RETRY for the tentative key is intended DP-10 behavior.
- **核实证据**：vllm_tier.py:598,611-614,619-620,520; repro /tmp/opencode/c149_trace.py
- **审核备注**：Also observed (unclaimed): with a prefix, p.retry is reset at the next step's _replan and the inside-branch skips re-evaluation, so k2 goes RETRY→MISS after one step.
- **影响**：Prefix-admitted requests are marked RETRY and charged wait budget during load; stale wait_t0 inflates tentative_wait_seconds and can disable later tentative waiting.
- **建议修复**：Do not call _try_wait when hi>i; or finalize/clear wait_t0 whenever _try_wait returns early for p.loads; add prefix-hit+tentative completion test.
- **初检方式**：v2 test k1 present/k2 tentative: lookup(k1), submit_load(k1), advance completion; assert no RETRY/stale wait_t0 and tentative_total behavior matches DP-10.

### C150 [CONFIRMED] [high] sync_chain/prefix_info cache misses same-length position rewrites and main uses id(ctx)
- **原始/归并来源**：claims B4a-C04；raw findings R12-F4
- **原始 claim**：sync_chain returns early when chain_synced and length unchanged, bypassing PrefixChain.sync same-length tail check/_rebuild. prefix_info keys on (id(positions), len), missing in-place same-length rewrites; without _offload_key_positions it uses id(ctx), stale for reused ctx and always-invalidating on main.
- **审核事实**：sync_chain returns early when chain_synced and len(positions) unchanged (request_state.py:309-310), bypassing PrefixChain.sync's same-length tail check/_rebuild (request_state.py:140-150). prefix_info keys its cache on (id(positions), len) or ('ctx', id(ctx)) (264-265,271-274). Repro: positions {k1:4,k2:8}→{k1:4,k3:8} leaves chain [k1,k2], prefix_info stale, index_of(k3)=None; direct PrefixChain.sync correctly yields [k1,k3]. On vLLM main ReqContext is per-call (EN-27), so id(ctx) always differs and the cache never hits.
- **更正/准确表述**：As stated.
- **核实证据**：python/kvs3/request_state.py:264-275,309-310,140-150; repro /tmp/opencode/c150_repro.py; design tier-policy.md EN-27 (ReqContext rebuilt per call on main)
- **审核备注**：Ran repro with mock_vllm ReqContext.
- **影响**：Post-preemption/hash recompute lookups and loads use stale keys, positions, parents; v2 index_of misses new keys and main cache is ineffective.
- **建议修复**：Track source revision or always run cheap sync tail check; invalidate prefix_info on any key/position change; replace id(ctx) with chain/req_id state; add DP16-3 tests via ReqState.
- **初检方式**：Mutate positions same-length via ReqState and assert chain keys/ordered/parents update and lookup(k3) works; add same-length rewrite test.

### C151 [CONFIRMED] [medium] on_request_keys appends unaligned VMain keys to PrefixChain, desyncing indices
- **原始/归并来源**：claims B4a-C05；raw findings R12-F5
- **原始 claim**：on_request_keys uses positions only for truncation, then extends chain with all keys; extend ignores positions and accepts boundary/unaligned/gapped keys while compat.prefix_keys filters aligned keys, so chain and prefix indices diverge. Submit paths infer pos/parent from chain index.
- **审核事实**：on_request_keys (vllm_tier.py:786-815) uses positions only to truncate, then st.chain.extend(keys) (request_state.py:115-134) appends every same-group 36-byte key regardless of alignment/gaps, while compat.prefix_keys (compat.py:86-92) drops unaligned keys. Verified: keys {k1:4,k3:6,k2:8} give chain [k1,k3,k2], index_of(k2)=2 vs prefix index 1; storing chain-contiguous [k1,k3] emits pos 8 instead of 6.
- **更正/准确表述**：Chain built by on_request_keys ignores positions (extend), so chain indices diverge from compat.prefix_keys; submit_get_run/plan_fast infer pos/parent from chain index and send wrong values when unaligned/gapped keys precede aligned ones.
- **核实证据**：python/kvs3/vllm_tier.py:786-815 (extend :807; pos from chain idx :1027-1035; run submit :864-874); python/kvs3/request_state.py:115-134,286-292; python/kvs3/compat.py:76-93
- **审核备注**：Ad-hoc pytest with mock MainReqContext reproduced divergence and wrong pos. Medium: needs unaligned/gapped key before aligned keys (e.g. tokens_per_chunk > block size).
- **影响**：Boundary/non-contiguous main key reports shift chain indices; v2 admission probes start wrong and run FFI sends wrong positions/parents; changed keys may skip truncation.
- **建议修复**：Validate p>0, p%tpc==0, expected offset; filter unaligned keys; rebuild/truncate on gaps/changes using positions; support dict/sequence and clear chain_synced on errors.
- **初检方式**：MainReqContext on_request_keys {k1:4,k3:6,k2:8}: assert chain [k1,k2], index_of(k2)==1, v2 lookup(k2) HIT.

### C152 [PARTIAL] [low] VMain job.positions never used; load/store/cut rely on ctx getter
- **原始/归并来源**：claims B4a-C06；raw findings R12-F6
- **原始 claim**：compat.VMain.job_position reads job.positions but has no callers; _submit_load, _submit_store fallback planning and _on_load_failed use ctx.get_offload_key_position, so main jobs carrying positions only on job lose them or default 0.
- **审核事实**：job_position (compat.py:281,295) has zero callers; load/store/cut paths read ctx.get_offload_key_position (vllm_tier.py:832,838-848,1254; policies.py:301-306) and ignore job.positions. Verified: job.positions {64,128} with ctx {4,8} sends [4,8]; getter returning None gives positions [0,0], parents [b'',b''], failed load sets cut_pos=0. A ctx lacking the getter raises AttributeError at :832 rather than defaulting to 0.
- **更正/准确表述**：VMain.job_position is dead code; load/store/cut derive positions from the ctx getter and ignore job.positions. A None-returning getter yields pos 0/empty parents/cut 0; a ctx without the getter crashes submit_load/_on_load_failed with AttributeError.
- **核实证据**：python/kvs3/compat.py:281-300; python/kvs3/vllm_tier.py:832,838-848,1254-1264; python/kvs3/policies.py:301-306
- **审核备注**：grep job_position: definitions only. Ad-hoc pytest reproduced all three outcomes. Low because mock MainReqContext exposes the getter (positions normally agree); real vLLM main ctx shape not verifiable here.
- **影响**：On main jobs without private ctx getter, load/store positions and parents are wrong; first failed load sets cut=0, disabling later cold reads.
- **建议修复**：Route lookup through compat job_position with ctx fallback in submit_load/_submit_store/_on_load_failed; build parents from job.positions/chain.
- **初检方式**：MainReqContext without getter and job positions {k1:64,k2:128}: submit_load sends [64,128]/parent [b'',k1]; failed k1 yields cut 64.

### C153 [CONFIRMED] [medium] ReadPolicy treats rows==0 as admissible with min_load_tokens=0 in throughput mode
- **原始/归并来源**：claims B4a-C07；raw findings R12-F7
- **原始 claim**：decide() only rejects L<min_load_tokens; with min_load_tokens=0 and throughput mode, rows=0 returns Verdict(True,'eta'). _replan then records admission/hit and first_hit_at for a missing key and bypasses tentative handling. ReadPolicy.admit has same zero-row gap.
- **审核事实**：decide() (policies.py:107-119) only rejects L<min_load_tokens; with min_load_tokens=0 (allowed, config.py:503) rows=0 falls through to the eta check and returns ok in throughput mode. In _replan (vllm_tier.py:604-637) a missing key (run=0) then records read_admission_total{admit,hit}=1 and lookup_decisions_total{hit}=1, sets first_hit_at, and skips the tentative wait; lookup still returns MISS. admit() returns True/'hit' for n=0.
- **更正/准确表述**：With min_load_tokens=0, decide()/admit() treat zero rows as admissible; _replan records admission/hit metrics and first_hit_at for an absent key and bypasses tentative handling.
- **核实证据**：python/kvs3/policies.py:107-119,154-191; python/kvs3/vllm_tier.py:466-477,604-637; python/kvs3/config.py:503; tests/vllm_contract/driver.py:119-121
- **审核备注**：Ad-hoc pytest (admission_bw/read_exec=v2, read_stop, throughput, min_load_tokens=0, probe run=0) reproduced counters and first_hit_at.
- **影响**：Missing/tentative rows are reported as admitted/hit in metrics and first_hit_at SLO; DP-10 wait/frontier branch bypassed; best_rows discovery can mark disc_ok.
- **建议修复**：Return Verdict(False,'absent') when rows==0 before min check; reject n==0 in admit; guard total_rows==0 discovery; add min_load=0 tests.
- **初检方式**：v2 test throughput,min_load_tokens=0 with missing key: assert no admission/hit counter, no first_hit_at.

### C154 [CONFIRMED] [medium] Stored KV events omit exists/skipped-present rows in non-coalesced path
- **原始/归并来源**：claims B4a-C08；raw findings R12-F8
- **原始 claim**：Non-coalesced store events are built from codes==FAIL_OK rather than c.ok; exists/skipped rows have ok=true/failures=7 so are excluded, while coalesced path uses c_ok and emits them, violating D3 (events by ok flags).
- **审核事实**：Non-coalesced store completions derive event keys from codes==FAIL_OK (vllm_tier.py:1213-1217) and emit only when non-empty (:946-947). Engine marks exists rows ok=true, failures=7 (put.rs:1521-1525,1603-1607), so they are excluded; coalesced path uses c.ok (:1204). Verified: Completion(ok=(True,), failures=(7,)) yields no OffloadingEvent; failures=(0,) yields one. Design D3 (tier-policy.md:134) says events follow ok.
- **更正/准确表述**：Non-coalesced stored events omit exists/skipped rows (ok=true, failures=7) because they are built from FAIL_OK codes, unlike the coalesced path.
- **核实证据**：python/kvs3/vllm_tier.py:946-947,1199-1221; crates/kvs3-engine/src/put.rs:1521-1525,1603-1607; dev-docs/review_r5/design/tier-policy.md:134
- **审核备注**：Ad-hoc pytest with _events list populated reproduced missing event for failures=(7,).
- **影响**：With enable_kv_events, already-present rows are absent from event stream, behavior differs by coalescing, downstream consumers miss presence.
- **建议修复**：Build event keys from c_ok (completion.ok) regardless of failure codes; keep failures for result classification; add skipped/exists event test.
- **初检方式**：Test enable_kv_events=True with ok=[True], failures=(7,), outcome='skipped'; assert one stored_event for key.

### C155 [CONFIRMED] [medium] Coalesced store parts over-report transfer_bytes for exists/skipped rows
- **原始/归并来源**：claims B4a-C09；raw findings R12-F9
- **原始 claim**：store_parts computes transfer_bytes as len(part_ok)*row_bytes from completion.ok; exists rows have ok=true/failures=7 but transfer 0 bytes, so coalesced stores report row_bytes per skip to JobResult/bytes_total.
- **审核事实**：Coalesced path computes transfer_bytes=len(part_ok)*row_bytes from c.ok (vllm_tier.py:1204-1210); exists rows have ok=true/failures=7 but transfer 0 bytes (put.rs:1908-1909). Verified: coalesced job ok=(True,True), failures=(0,7), bytes=64 gives both JobResults transfer_bytes=64 and bytes_total=128 (expected 64). Existing coalesce test uses ok=[True,False,False] with failures=(0,7,2), never the real exists shape.
- **更正/准确表述**：Coalesced store parts report row_bytes per exists/skipped row (ok=true, failures=7) to JobResult.transfer_bytes and bytes_total, contrary to engine zero-byte semantics.
- **核实证据**：python/kvs3/vllm_tier.py:948-958,1199-1211; crates/kvs3-engine/src/put.rs:1521-1525,1908-1909; tests/unit/test_segment_coalesce.py:75-86
- **审核备注**：Ad-hoc pytest (segment_max_chunks=2, rdma.mode=http, segment_v1_unsafe) reproduced 128 vs 64.
- **影响**：Coalesced exists/skipped rows report false transferred bytes to vLLM and bytes_total, contrary DP-01-2 zero-byte skip semantics (separate from RC-16 latency duplication).
- **建议修复**：Compute transfer bytes from actually written rows (FAIL_OK/written count) or report 0 per coalesced part; add exists-row coalesced test asserting 0 bytes.
- **初检方式**：test_segment_coalesce with ok=[True,True], failures=(0,7), bytes=row_bytes, outcome='partial': exists part transfer_bytes 0, bytes_total row_bytes.

### C156 [CONFIRMED] [low] WritePolicy.plan emits duplicate keys/slots; test hides via set assertion
- **原始/归并来源**：claims B4a-C10；raw findings R12-F10
- **原始 claim**：L4 dedup checks only present.get(key,False), not keys already added to out/reserved, so duplicate job keys append duplicate Plan keys/chunk_ids/pos. The intended duplicate-key test asserts only set(plan.keys).
- **审核事实**：L4 (policies.py:352-360) checks only present.get(key); keys already appended to out/reserved are not skipped, so job [k2,extra,k2] yields plan keys [k2,k2,extra] with duplicate chunk ids/pos. Verified directly. test_packed_hints_security.py:74-80 intends to exercise duplicate dedupe but asserts only set(plan.keys).
- **更正/准确表述**：WritePolicy.plan does not dedupe keys already admitted within the same job, so duplicate job keys produce duplicate Plan entries; the intended test hides this with a set assertion.
- **核实证据**：python/kvs3/policies.py:331-363; tests/unit/test_packed_hints_security.py:74-80
- **审核备注**：Ad-hoc pytest reproduced [2,2,7]. Low: vLLM rarely submits duplicate keys in one job; effect is redundant PUT/bytes accounting.
- **影响**：Duplicate keys in a job reach engine PUT twice, risking duplicate claims/writes/bytes accounting and confusing completion mapping; tests miss it.
- **建议修复**：Skip keys already in out_key/reserved set; replace set assertion with exact length/order; add plan_fast/generic duplicate equivalence test.
- **初检方式**：make_job([k2,extra,k2]) should yield len(plan.keys)==2; verify engine duplicate handling.

### C157 [CONFIRMED] [low] lookup_decisions_total hit suppressed by admission decision dedup
- **原始/归并来源**：claims B4a-C11；raw findings R12-F11
- **原始 claim**：_count_admission returns early when last_admit/last_reason unchanged, before incrementing both read_admission_total and lookup_decisions_total hit; design only specifies dedup for read_admission_total. Multi-step admissions with same reason only record the first interval.
- **审核事实**：_count_admission (vllm_tier.py:466-477) returns early when (decision,reason) is unchanged, before incrementing lookup_decisions_total{hit}; design (tier-policy.md:1005) dedups only read_admission_total and accumulates hit by admitted rows. Verified (max_load_tokens=8, 3 present rows): two admissions with reason 'hit' give read_admission=1 but lookup hit=2 instead of 3.
- **更正/准确表述**：lookup_decisions_total{hit} is suppressed by the read_admission_total dedup, under-counting multi-interval admissions with the same reason.
- **核实证据**：python/kvs3/vllm_tier.py:466-477,613-637; dev-docs/review_r5/design/tier-policy.md:1005
- **审核备注**：Ad-hoc pytest (admission v2, probe run=3) reproduced. Metrics-only impact.
- **影响**：lookup hit metrics underreport cold-tier hits admitted across multiple intervals, skewing hit-rate KPIs.
- **建议修复**：Deduplicate only read_admission_total; increment lookup hit by newly admitted rows per admission; test two admissions with same reason.
- **初检方式**：max_load_tokens=8, 3 keys, v2: admit 2 then next rows; assert hit total equals admitted rows.

### C158 [PARTIAL] [low] PrefixChain.single_group never returns True after clear/rebuild
- **原始/归并来源**：claims B4a-C12；raw findings R12-F12
- **原始 claim**：single_group is set False on any group mismatch but only __init__ sets it True; _clear() and successful _rebuild/extend never restore it, so fallback/discover mode persists after transient multi-group state.
- **审核事实**：single_group is set True only in __init__ (request_state.py:97) and False in extend/_rebuild (:127,:199); _clear/_rebuild never restore it. Verified it stays False after multi-group then single-group sync/rebuild, so index_of (:289) ignores the chain and VMain.sync_chain (compat.py:292) returns False. But on_request_keys sets chain_synced=True after any successful extend (vllm_tier.py:807-811), so requests do not remain on the discover path.
- **更正/准确表述**：PrefixChain.single_group is never restored after a multi-group mismatch, permanently disabling the chain fast path (index_of falls back to prefix_info; VMain.sync_chain returns False), but the next successful on_request_keys re-sets chain_synced so the request leaves the discover path.
- **核实证据**：python/kvs3/request_state.py:97,99-103,126-128,198-200,206-215,289; python/kvs3/compat.py:291-292; python/kvs3/vllm_tier.py:574-575,807-811
- **审核备注**：Ad-hoc pytest confirmed single_group stays False while extend returns True.
- **影响**：Requests returning to single chain permanently lose chain fast path/index_of and stay on VMain discover path.
- **建议修复**：Reset single_group=True in _clear and when _rebuild validates a single group; add multi->single test.
- **初检方式**：sync({g0:4,g1:4}) then sync({g0:4}); assert single_group True and index_of 0.

### C159 [CONFIRMED] [low] DP-17 prefetch removal incomplete and its test is vacuous
- **原始/归并来源**：claims B4a-C13, B1a-C28；raw findings R12-F13, R02-F11
- **原始 claim**：handoff claims DP-17 done, but Python still registers/docs prefetch_unsafe while engine retains PrefetchCache/submit_prefetch/clear_prefetch/prefetch_fail; test_w8_python uses `or True` on FakeEngine so cannot fail. ALSO: The match scrutinee holds the global prefetch MutexGuard through the Ready arm's dst.copy_from_slice of a full row, blocking all GETs that consult prefetch. submit_prefetch and cache also remain despite DP-17 removal and Python rejecting nonzero prefetch_window, leaving a latent budget-bypassing path.
- **审核事实**：handoff-r5.md:11 lists DP-17 as implemented, yet features.py:98 still registers prefetch_unsafe (ignored with note :180-185), config-reference.md:213 and ci/features.toml:29 document it, and the engine retains PrefetchCache (lib.rs:1053), submit_prefetch_batch (:5648), submit_prefetch (:6385), clear_prefetch (:6420), prefetch_fail (get.rs:140) and the GET-path consultation (get.rs:439-497) whose MutexGuard temporary lives through dst.copy_from_slice (:456). test_w8_python.py:29 asserts `... or True`.
- **更正/准确表述**：DP-17 prefetch removal is incomplete (engine PrefetchCache/FFI submit_prefetch/clear_prefetch, prefetch_unsafe registration and docs remain), handoff claims it done, and the removal test is tautological; the dead prefetch-hit path holds the prefetch lock during a full-row copy.
- **核实证据**：docs/handoff-r5.md:11; python/kvs3/features.py:98,180-185; python/kvs3/config.py:522-527; crates/kvs3-engine/src/lib.rs:1053,5648,6385,6420; crates/kvs3-engine/src/get.rs:140,439-456; tests/unit/test_w8_python.py:29; dev-docs/review_r5/design/tier-policy.md:1685-1706
- **审核备注**：grep confirmed all symbols. Python no longer calls submit_prefetch and rejects prefetch_window!=0, so Ready entries (lock-held copy) are reachable only via direct FFI; low.
- **影响**：Claimed deletion false: dead prefetch paths remain in engine registry/docs and test cannot detect presence/regressions. | A prefetch hit can block every engine GET on the prefetch mutex during a full-row copy, serializing throughput; dead FFI prefetch path can still be invoked directly.
- **建议修复**：Complete DP-17 deletion or correct status; make test assert absence on real _native.Engine without `or True`. | Drop the MutexGuard before copying by extracting the Arc<Vec<u8>>, or delete the scratch prefetch path and FFI submit_prefetch per DP-17.
- **初检方式**：grep symbols in engine/features; real _native.Engine hasattr assertions in test_w8. | Inspect temporary lifetime or add explicit drop before copy; add timing/concurrency test asserting lock release before memcpy.
- **归并原因**：Same unfinished DP-17 prefetch removal retains dead prefetch path and tests.

### C160 [PARTIAL] [low] Vacuous assertions and reduced coverage in tier unit tests
- **原始/归并来源**：claims B4a-C14；raw findings R12-F14
- **原始 claim**：Focus tests contain tautological assertions hiding defects: metric checks `or True`, `lookup==HIT or hi==0` passing on RETRY, `frontier is not None or cut==1<<30`, set-only key test; DP16-4 runs 500 not 100000 iterations and lacks multi-group/frontier-missing cases.
- **审核事实**：Verified tautologies: test_vllm_tier.py:243,:344 (`in counters or True`), test_r51_tier.py:198 (`== HIT or plan.hi == 0`), :209 (`frontier_key is not None or cut == 1<<30`), set-only assertion test_packed_hints_security.py:80. DP16-4 runs 500 iterations (test_r51_tier.py:367) vs design 100,000 (tier-policy.md:1666), single group only, frontier_key always set for auto/second_hit. RETRY-after-HIT exists only as a contract test (tests/vllm_contract/test_scan.py:14-21).
- **更正/准确表述**：Same claim, except the RETRY-after-HIT case is at tests/vllm_contract/test_scan.py:14-21 (file is 53 lines), not :114-121; it is contract-level, with no unit test.
- **核实证据**：tests/unit/test_vllm_tier.py:243,344; tests/unit/test_r51_tier.py:198,209,354-405; tests/unit/test_packed_hints_security.py:80; tests/vllm_contract/test_scan.py:14-21
- **审核备注**：grep/sed only. One evidence line ref was wrong; substantive assertions hold.
- **影响**：Regressions in metrics, tentative/frontier semantics, duplicate keys and DP16 equivalence can pass green; contract and unit expectations diverge.
- **建议修复**：Replace fallbacks/tautologies with exact assertions, add HIT->tentative and RETRY->present cases, exact key lists, expand random coverage or align design.
- **初检方式**：Run focused tests; break each corresponding code path and confirm test failure.

### C161 [PARTIAL] [low] Generated schema validator accepts configs TierConfig.parse rejects
- **原始/归并来源**：claims B4a-C15；raw findings R13-F1
- **原始 claim**：_schema_gen.validate accepts null object sections (io/write_policy/breaker/prefill_cost), partial/empty prefill_cost, and zero for fields parser requires >0, so schema validation is not a faithful gate for TierConfig.parse.
- **审核事实**：Verified: _schema_gen.validate accepts prefill_cost=None/{}/partial, io/write_policy/breaker=null, high_water_s=0, breaker.p99_s=0, ttft_budget_s=0, deadline_beta=0, all rejected by TierConfig.parse (_walk maps None→{} at :159-160; schema min:0). But validate() is only invoked as step one of TierConfig.parse (config.py:356); lint (tools/lint.py:86) and configure (tools/configure.py:1312) call TierConfig.parse, so they are not misled.
- **更正/准确表述**：The generated schema validator is laxer than TierConfig.parse (null sections, partial prefill_cost, zeros for >0 fields) and so is not a faithful gate, but every lint/doctor path runs TierConfig.parse afterwards; the gap affects EN-26 parity goals, not current lint results.
- **核实证据**：python/kvs3/_schema_gen.py:155-196; python/kvs3/config.py:356,391-393,494-495,504-519,528-536; schema/config.json:217-220,447-450,503-506,531-534,568-595; python/kvs3/tools/lint.py:86
- **审核备注**：Ad-hoc pytest differential (validate vs parse) reproduced 10 accepted-by-validate cases.
- **影响**：Validation can accept configs that fail parse (prefill_cost={}, io=null, high_water_s=0), breaking EN-26 parity and misleading lint/doctor callers.
- **建议修复**：Reject null unless nullable, require prefill_cost subkeys/remove default, encode strict bounds in schema, have parse consume validated object, add differential tests.
- **初检方式**：Mutate base config for prefill_cost={}, io=None, write_policy=None, breaker=None, high_water_s=0 etc.; validate succeeds while parse raises.

### C162 [CONFIRMED] [medium] Python accepts https catalog URLs with control_tls=off while engine rejects
- **原始/归并来源**：claims B4a-C16；raw findings R13-F2
- **原始 claim**：TierConfig.parse accepts https:// catalog_url/catalog_urls when control_tls is off/omitted, but Rust EngineConfig::parse rejects https catalogues unless control_tls=on; configure validation only checks endpoints for https.
- **审核事实**：TierConfig.parse accepts https catalog_url/catalog_urls with control_tls off (config.py:418-421; scheme checked only when control_tls=='on' at :748-754) and to_json emits control_tls 'off'. Rust EngineConfig::parse rejects https unless control_tls=on (config.rs:548-579; test src/tests/read_exec.rs:1277-1280). configure.py:1096-1101 flags https only for endpoints. Python also demands a CA when tls=on while Rust accepts absent/empty CA (config.rs:585-591).
- **更正/准确表述**：Python lint/parse and configure accept https catalog URLs with control_tls off, which the engine rejects at startup; CA requirements also diverge.
- **核实证据**：python/kvs3/config.py:418-421,736-759; python/kvs3/tools/configure.py:1096-1101; crates/kvs3-engine/src/config.rs:548-591; crates/kvs3-engine/src/tests/read_exec.rs:1273-1280
- **审核备注**：Ad-hoc pytest: https catalog_url and catalog_urls parse OK with control_tls=off. Engine construction (lib.rs:5709) would fail loudly; hence medium.
- **影响**：lint/configure accept/emit https+control_tls=off that fails engine startup; Python CA requirement also diverges (config.rs:586-590 accepts absent/empty CA).
- **建议修复**：Reject https catalog_url/catalog_urls unless control_tls==on in Python and align CA semantics; add bidirectional parity tests.
- **初检方式**：catalog_url='https://cat:7070' with no features: Python parses and to_json sets control_tls off; EngineConfig::parse fails; same for catalog_urls.

### C163 [PARTIAL] [medium] CS-04 durability_by_class default diverges across schema/Python, Rust, templates and docs
- **原始/归并来源**：claims B4a-C17；raw findings R13-F3
- **原始 claim**：Schema/Python default durability_by_class to all durable, but Rust config.rs defaults auto/session to temp and its tests assert temp; deploy templates omit durability_by_class despite CS-04 requiring explicit all-durable, and docs still show temp.
- **审核事实**：Verified divergence: schema/config.json:711-717 and config.py:55 default all durable; Rust default_durability_by_class (config.rs:106-112) maps auto/session→temp and tests/config.rs:44-50 asserts temp; deploy/vllm/*.json omit the key (llama31-70b.json:72-80); config-reference.md:170,389 still show temp. But TierConfig.to_json always emits write_policy.durability_by_class explicitly (verified all-durable) and the only production EngineConfig::parse callers are the Engine ctor and validate_config.
- **更正/准确表述**：Rust default, its tests, docs and deploy templates diverge from CS-04's all-durable default, but because Python to_json always sends an explicit all-durable map, the engine's temp default applies only to direct EngineConfig construction/validate_config, not to tier-driven or rolling deployments.
- **核实证据**：crates/kvs3-engine/src/config.rs:100-112; crates/kvs3-engine/src/tests/config.rs:42-50; python/kvs3/config.py:55,313-341; schema/config.json:711-717; deploy/vllm/llama31-70b.json:72-80; docs/config-reference.md:170,389
- **审核备注**：grep + pytest of to_json confirmed explicit map. Medium (parity/CS-04 compliance), not high.
- **影响**：Mixed-version/rolling deployments and direct engine construction use temp durability (short TTL, behavior CS-04 meant to remove) while generated configs use durable; templates/docs contradict.
- **建议修复**：Set Rust default all durable or generate from schema, update tests, add explicit durability_by_class to all five templates, update docs, add parity test.
- **初检方式**：grep durability_by_class deploy/vllm/*.json empty; compare schema:713-717 vs config.rs:106-110; cargo config tests.

### C164 [CONFIRMED] [medium] gen_config freshness gate false-green for missing Rust/docs artifacts
- **原始/归并来源**：claims B4a-C18；raw findings R13-F4
- **原始 claim**：ci/gen_config.py calls generator with only --check and returns 0 if tool missing; gen_config --check treats non-existent rust/docs outputs as fresh, render_rust is a stub, and config-reference has no CONFIG SCHEMA marker, so missing/stale EN-26 artifacts pass CI.
- **审核事实**：ci/gen_config.py returns 0 when the tool file is absent (:24-26) and runs it with only --check (:29-30). tools/gen_config.py --check treats non-existent --rust-out/--docs-out as fresh (:343-350), render_rust is a stub (:284-298), render_docs emits a whole file (:301-321) and write mode overwrites (:358-359); docs/config-reference.md has only FEATURES markers (:208,:240); config_gen.rs does not exist; ci.yml:101 calls only the wrapper.
- **更正/准确表述**：The gen_config freshness gate only checks _schema_gen.py; missing/stale Rust and docs artifacts pass CI.
- **核实证据**：ci/gen_config.py:23-31; python/kvs3/tools/gen_config.py:284-321,338-359; docs/config-reference.md:208,240; .github/workflows/ci.yml:98-102
- **审核备注**：Ran `python ci/gen_config.py --check` → rc 0; `--check --rust-out /tmp/opencode/no-such.rs --docs-out /tmp/opencode/no-such.md` → rc 0.
- **影响**：Required Rust config_gen.rs and generated docs table are neither generated nor freshness-checked; schema drift stays green and docs-out would clobber reference.
- **建议修复**：Pass explicit repo outputs, treat missing as stale, implement Rust generation and marker-spliced docs, fail when generator absent, add EN26 tests.
- **初检方式**：ci/gen_config.py --check exits 0 with config_gen.rs absent; --check --rust-out /tmp/no-such --docs-out /tmp/no-such returns 0.

### C165 [CONFIRMED] [medium] Rust engine hand-parses config; validate_config accepts configs Python rejects
- **原始/归并来源**：claims B4a-C19；raw findings R13-F5
- **原始 claim**：_native.validate_config delegates to handwritten EngineConfig::parse using serde(default) without deny_unknown_fields, accepts prefetch_window>0, missing/empty endpoints, and silently normalizes zeros unlike Python; no tests call validate_config and the >=200-case differential suite is missing.
- **审核事实**：EngineConfig derives serde(default) without deny_unknown_fields (config.rs:433-461); parse replaces zeros with defaults (:466-495,633-641) and never rejects prefetch_window>0 (:334,:350). _native.validate_config delegates to it (lib.rs:6881-6887). Verified via the prebuilt extension: validate_config accepts endpoints=[], io.threads=0, prefetch_window=5, unknown key, p99_s=0, ttft_budget_s=0, all rejected by TierConfig.parse. No test calls the FFI; EN26-1 (≥200 cases) is absent; config.py has 27 _get_int(, config.rs 5 serde(default =.
- **更正/准确表述**：validate_config/EngineConfig::parse is handwritten and laxer than TierConfig.parse (unknown keys, zeros, prefetch_window, empty endpoints) and is untested by any differential suite.
- **核实证据**：crates/kvs3-engine/src/config.rs:334,350,433-495,633-641; crates/kvs3-engine/src/lib.rs:6881-6887; python/kvs3/config.py (27 _get_int(); tests/unit/test_r52_tier.py:24-73; dev-docs/review_r5/design/tier-policy.md:2264
- **审核备注**：Ad-hoc pytest through _native.validate_config (built 2026-12-29, consistent with HEAD source). grep: no test calls _native.validate_config.
- **影响**：Validation route used by tests/doctor/differential checks accepts configs Python rejects; EN-26 cross-language parity and zero-handwritten-defaults gate unmet.
- **建议修复**：Generate config_gen.rs or add deny_unknown_fields/generated checks, remove zero-replacement branches, normalize segment_max_bytes=0 in Python, add differential suite and use validate_config in lint/configure/doctor.
- **初检方式**：Call validate_config on endpoints=[], threads=0, prefetch_window=5 (returns Ok) vs TierConfig.parse rejects; grep _get_int (27) and serde(default = (5).

### C166 [CONFIRMED] [medium] check_features.py not wired into CI and test never checks real docs
- **原始/归并来源**：claims B4a-C21；raw findings R13-F7
- **原始 claim**：ci/check_features.py is not invoked by any CI workflow, and test_r50_features checks docs only against a synthetic docs.md built from markdown(), never real config-reference.md, so feature-table drift passes CI.
- **审核事实**：No workflow, gate.toml, gate.py or script invokes ci/check_features.py; the only reference is tests/unit/test_r50_features.py. That test checks registry/lifecycle against the real ci/features.toml but check_docs only against a tmp_path/docs.md generated from features.markdown(); main() is called with --docs pointing at the tampered tmp file. No test reads docs/config-reference.md for the feature table.
- **更正/准确表述**：ci/check_features.py is dead in CI and the only test exercises check_docs against a synthetic tmp docs.md, so feature-table drift in docs/config-reference.md is never detected.
- **核实证据**：.github/workflows/ci.yml:77-104 (no check_features step); grep check_features over *.yml/*.toml/*.sh/scripts -> only tests/unit/test_r50_features.py:245 and ci/check_features.py:195; tests/unit/test_r50_features.py:253-258,277
- **审核备注**：grep -rn check_features .github ci/gate.toml ci/gate.py scripts -> empty; python ci/check_features.py currently exits 0 (no present drift), so the gap is latent.
- **影响**：EN-04 GP-04 consistency gate is dead in CI; REGISTRY/docs drift goes undetected.
- **建议修复**：Add check_features.py to lint workflow and add test calling check_docs on real docs/config-reference.md; keep tamper tests.
- **初检方式**：grep check_features .github/workflows empty; tamper feature table in registry without docs update, pytest test_r50_features still passes.

### C167 [CONFIRMED] [medium] docs/config-reference.md tables contradict implementation
- **原始/归并来源**：claims B4a-C22, B2-C14；raw findings R13-F8, R05-F15
- **原始 claim**：config-reference still documents prefetch_window as supported (>=0), durability_by_class default temp, and prefix_closed active, while Python rejects nonzero prefetch_window, defaults all-durable, and treats prefix_closed as no effect. ALSO: docs/config-reference.md documents prefetch_window as valid and says prefetch_requests/hits/drops are exported as Python gauges, and docs/architecture.md repeats the export claim, while TierConfig rejects nonzero prefetch_window and _METRIC_DEFS no longer defines those metrics.
- **审核事实**：config-reference.md:150 documents prefetch_window '>= 0' and :152 lists prefetch_requests/hits/drops as gauges; architecture.md:63-74 repeats both. config.py:522-527 raises ConfigError for prefetch_window != 0; metrics.py:325-327 skips those keys (test_metrics_defs.py:31-36 asserts absence). Docs :162 say prefix_closed is active and :170/:329-333/:389 default durability_by_class to auto/session=temp, while schema/config.json:644-650 marks prefix_closed consumer none and :711-717 / config.py:55 default all-durable.
- **更正/准确表述**：Docs still describe removed prefetch_window/metrics and stale prefix_closed/durability_by_class defaults that contradict TierConfig, schema and metrics at HEAD.
- **核实证据**：docs/config-reference.md:150,152,162,170,173,329-333,389; docs/architecture.md:63-74; python/kvs3/config.py:55,522-527,593; schema/config.json:558-565,644-650,711-717; python/kvs3/metrics.py:325-327; crates/kvs3-engine/src/lib.rs:2393-2404
- **审核备注**：Verified by sed/grep at HEAD. Only nits: schema file is schema/config.json (not config.schema.json) and architecture.md lines are 63-74, not 73-75; engine config.rs:121 still stores prefix_closed with no consumer.
- **影响**：Operators setting prefetch_window hit startup failure, expect wrong durability/TTL defaults, and rely on nonexistent prefix_closed behavior. | Operators following config-reference configure unsupported feature and expect nonexistent Prometheus series; documentation/contract mismatch with completed DP-17/R5.1 removal.
- **建议修复**：Update read_policy/write_policy tables and example to schema (prefetch_window must be 0, durability all-durable, prefix_closed deprecated), generate sections from schema. | Update config-reference/architecture to mark prefetch removed and list no prefetch metrics (or remove stale stats_map keys), and ensure EN-25 docs match metric/feature registry.
- **初检方式**：Compare docs lines 150,162,170,329-333 with schema/config.json and config.py; regenerate docs and diff. | Compare docs tables/claims against _METRIC_DEFS and TierConfig.parse tests; add docs parity check.
- **归并原因**：Same stale config docs claim prefetch_window supported and metrics exported.

### C168 [CONFIRMED] [low] kvs3-lint credential scan misses access_key/secret_key names
- **原始/归并来源**：claims B4a-C23；raw findings R13-F9
- **原始 claim**：_CRED_KEYS omits access_key and secret_key though docs promise kvs3-lint scans access_key/secret_key/access_key_id/aws_* and rejects credentials in config JSON.
- **审核事实**：_CRED_KEYS = {access_key_id, secret_access_key, session_token, aws_access_key_id, aws_secret_access_key}; _find_credential_keys does exact-key matching (no prefix match), so access_key, secret_key, aws_secret_key, aws_access_key are never flagged. docs/config-reference.md:435 promises lint scans 'access_key_id/secret_key/aws_*'; install-deploy.md:146 promises rejection of plaintext AK/SK.
- **更正/准确表述**：kvs3-lint's credential scan misses access_key/secret_key and any aws_* names other than the two exact aws_access_key_id/aws_secret_access_key keys, contradicting the documented promise.
- **核实证据**：python/kvs3/tools/lint.py:12,15-26,65-66; docs/config-reference.md:435; docs/install-deploy.md:146
- **审核备注**：Ran _find_credential_keys({'a':{'access_key','secret_key','aws_secret_key','aws_access_key','access_key_id','aws_access_key_id'}}) -> only ['a.access_key_id','a.aws_access_key_id']. Severity lowered to low: vllm-config has no documented access_key/secret_key fields, so this is defense-in-depth.
- **影响**：Plaintext credentials under access_key/secret_key/aws_secret_key remain undetected in configs/reports.
- **建议修复**：Add access_key, secret_key, aws_secret_key and variants to _CRED_KEYS or match normalized names; add nested-key test.
- **初检方式**：_find_credential_keys on {'a':{'access_key':...,'secret_key':...}} flags both.

### C169 [CONFIRMED] [low] configure fingerprint OSError escapes as traceback/exit 1 instead of exit 2
- **原始/归并来源**：claims B4a-C24；raw findings R13-F10
- **原始 claim**：build_plan_core and cmd_check catch only FingerprintError around compute_fingerprint; fingerprint helpers raise OSError (PermissionError, missing/disappearing file), so configure.main exits 1 with traceback instead of documented input/IO exit 2.
- **审核事实**：configure.py wraps compute_fingerprint in `except fingerprint.FingerprintError` at both sites and main() catches only ConfigureError. fingerprint._shard_record/_fallback_record call os.path.getsize/os.open and _file_sha opens files without catching OSError; _content_digest re-raises worker exceptions unchanged. Docs promise exit 2 for input/IO errors.
- **更正/准确表述**：An unreadable/disappearing weight shard raises PermissionError/OSError that escapes configure.main as a traceback with exit 1 instead of the documented exit 2.
- **核实证据**：python/kvs3/tools/configure.py:986-992,1285-1290,1447-1459; python/kvs3/tools/fingerprint.py:46-51,156-162,189-191,255-261; docs/model-adaptation.md:45; docs/config-reference.md:507
- **审核备注**：Repro: chmod 000 model.safetensors then compute_fingerprint -> PermissionError [Errno 13]; chmod 644 -> succeeds. Doc line refs are 45/507 not 54/508. Severity low: exit-code/UX mismatch, not data loss.
- **影响**：Automation misclassifies IO errors as validation/config errors and gets uncaught tracebacks.
- **建议修复**：Catch (FingerprintError, OSError) at both sites and wrap as ConfigureError or wrap in fingerprint helpers; add unreadable-shard test.
- **初检方式**：chmod 000 model.safetensors then configure plan raises PermissionError instead of printing configure error and returning 2.

### C170 [CONFIRMED] [medium] configure check ignores stored features.fp_extras; --full-hash is no-op
- **原始/归并来源**：claims B4a-C25；raw findings R13-F11
- **原始 claim**：generate writes non-default fp_extras and computes model_fp from CLI extras, but cmd_check always recomputes expected_fp from CLI defaults, so generated config fails check unless flags repeated; --full-hash is parsed then deleted by compute_fingerprint.
- **审核事实**：cmd_generate computes model_fp from _fp_extras_from_ns(ns) and apply_plan_to_config writes features.fp_extras (configure.py:1025-1028). cmd_check never reads features.fp_extras; it recomputes expected_fp from CLI defaults (1285-1288), so a config generated with non-default --hf-overrides fails check unless the same flags are repeated. --full-hash is accepted (1376) but compute_fingerprint does `del revision, full_hash` and returns only model_fp.
- **更正/准确表述**：configure check ignores stored features.fp_extras and --full-hash is a no-op flag that never produces full hashes.
- **核实证据**：python/kvs3/tools/configure.py:137-157,973,1025-1028,1285-1288,1376; python/kvs3/tools/fingerprint.py:324-333
- **审核备注**：Repro: generate --hf-overrides '{"x":1}' rc 0 and writes fp_extras; check without flags -> E_MODEL_FP_MISMATCH rc 1; check with same --hf-overrides -> rc 0.
- **影响**：generate->check workflow unreliable for custom --hf-overrides; --full-hash silently produces no full hashes.
- **建议修复**：In check read config features.fp_extras or diff/error explicitly; implement full_hash reporting or remove flag; add generate->check roundtrip test.
- **初检方式**：Generate with hf_overrides {x:1}, run check without flags -> E_MODEL_FP_MISMATCH; --full-hash output lacks full_hash.

### C171 [CONFIRMED] [low] configure generate output-path checks omit --kvcat-out collisions
- **原始/归并来源**：claims B4a-C26；raw findings R13-F12
- **原始 claim**：_check_output_paths validates only --out vs --report; --kvcat-out is unchecked against --out, --report, and '-', and written without --force/existing checks, so it can overwrite config or concatenate JSON+TOML on stdout.
- **审核事实**：_check_output_paths(ns.out, ns.report) only guards out vs report. kvcat_text is written afterwards with atomic_write_text(ns.kvcat_out) with no existence/--force check and no collision check against out, report or '-'. Confirmed: --out X --kvcat-out X leaves TOML with rc 0; --out - --kvcat-out - prints JSON then TOML; existing kvcat-out overwritten without --force; --report R --kvcat-out R silently collides (report JSON wins as it is written last).
- **更正/准确表述**：configure generate does not validate --kvcat-out against --out/--report/'-' and overwrites an existing kvcat-out without --force.
- **核实证据**：python/kvs3/tools/configure.py:1171-1175,1191,1220-1234; argparse :1428-1433
- **审核备注**：Reproduced all four cases via `python -m kvs3.tools.configure generate` on a temp base config; rc 0 in each.
- **影响**：--out==--kvcat-out overwrites JSON with TOML while exit 0; both '-' concatenates output; report/<kvcat-out> collisions silently overwrite.
- **建议修复**：Validate kvcat-out against out/report including '-' and apply force/existing policy; add collision CLI tests.
- **初检方式**：generate --out /tmp/x --kvcat-out /tmp/x leaves TOML and exit 0; --out - --kvcat-out - prints JSON then TOML.

### C172 [CONFIRMED] [low] Regex validation accepts trailing newline in bucket/model_fp/catalog_url
- **原始/归并来源**：claims B4a-C27；raw findings R13-F13
- **原始 claim**：Patterns use ^...$ with re.match, so Python $ matches before a final newline; schema validator and TierConfig.parse accept bucket, model_fp, and catalog_url with trailing newline, and engine has no equivalent regex re-check.
- **审核事实**：_BUCKET_RE/_CATALOG_RE/_HEX16_RE use ^...$ with re.match; Python's $ matches before a trailing newline, so 'kv-tier1\n', 'http://127.0.0.1:7070\n' and '<16hex>\n' all pass TierConfig.parse. _schema_gen.py applies the same patterns via re.match. Engine config.rs only checks catalog_url scheme/emptiness; no bucket/model_fp regex exists.
- **更正/准确表述**：Regex validation in config.py and the schema generator accepts a trailing newline in bucket, catalog_url and model_fp; the engine has no equivalent re-check.
- **核实证据**：python/kvs3/config.py:16-20,410,419,432,440; python/kvs3/_schema_gen.py:92,121; crates/kvs3-engine/src/config.rs:545-568
- **审核备注**：Ran TierConfig.parse with each value + '\n' -> all ACCEPTED. Line refs in _schema_gen.py are 92/121 not 121-133.
- **影响**：Malformed values pass validation into namespace identity/S3 paths/HTTP URLs, creating inconsistent acceptance and potential request-line/log injection.
- **建议修复**：Use re.fullmatch/\Z and reject control chars in schema generator and config.py; add newline/control tests for bucket/model_fp/catalog_url/temp_bucket.
- **初检方式**：bucket='kv-tier1\n', model_fp='a1b2...18\n', catalog_url='http://127.0.0.1:7070\n' both validate and parse successfully.

### C173 [PARTIAL] [low] Gateway accepts captured signed client hints without rid/replay check and re-signs
- **原始/归并来源**：claims B4b-C05；raw findings R14-F5
- **原始 claim**：plugin._accept_client_hints verifies client kvs3 via hints.verify_hint(raw,hmac_key,now=now) without req_id/replay, then rewrite re-signs a fresh v2 hint with new rid/nonce/ts. A captured signed hint for the tenant can be replayed on new requests within 60s, bypassing rid binding and ReplayTable.
- **审核事实**：plugin._accept_client_hints (plugin.py:34-50) does verify_hint(raw, key, now=now) without req_id/replay and rewrite (78-103) honors class/persist/max_offload_tokens and re-signs with a fresh rid/nonce/ts; a replayed signed hint is honored when calling plugin.rewrite directly (repro: class never, persist True). However the only production caller, examples/gateway/server.py, calls sanitize_body() first (server.py:56-61,74), which removes kv_transfer_params before plugin.rewrite, so the shipped gateway path ignores client hints (repro: class auto). test_packed_hints_security.py:219-227 asserts the plugin-level acceptance as intended.
- **更正/准确表述**：plugin.rewrite itself accepts any validly signed hint for the tenant without rid/replay/digest binding and re-signs it, but the example gateway strips kv_transfer_params before calling it, so the shipped server is not exploitable; the gap only affects integrators calling plugin.rewrite on unsanitized bodies.
- **核实证据**：python/kvs3/gateway/plugin.py:34-50,63-64,78-103; examples/gateway/server.py:56-61,71-82; python/kvs3/hints.py:160-200; tests/unit/test_packed_hints_security.py:219-227
- **审核备注**：Repro: plugin.rewrite(body with captured signed hint) -> class never/persist True; srv.rewrite_request(same body) -> class auto. No other caller of plugin.rewrite outside tests.
- **影响**：SE-05 goal that a captured hint cannot be reused is violated: attacker can force class/persist/max_offload_tokens on new requests for 60s.
- **建议修复**：Do not honor client kvs3 unless explicitly trusted; verify incoming rid against request, run gateway ReplayTable by nonce, reject rather than re-sign captured hints; add replay-through-rewrite test.
- **初检方式**：Replay a gateway-signed hint through plugin.rewrite with a new prompt; current code accepts and emits new rid; expected rejection.

### C174 [CONFIRMED] [medium] Gateway tenant loader accepts empty API keys and missing secrets
- **原始/归并来源**：claims B4b-C06；raw findings R14-F6
- **原始 claim**：load_tenants derives sha256 of item.get('api_key','') without rejecting empty values and does not validate salt_key/hmac_key/name uniqueness. authenticate accepts 'Authorization: Bearer ' because token.strip() is empty and matches sha256(''); missing salt_key yields b'' and shared predictable cache_salt.
- **审核事实**：load_tenants uses str(item.get('api_key','')) and sha256 of it with no empty/non-string check and no name/key uniqueness validation (duplicate api_key entries silently collapse). authenticate accepts 'Bearer ' because token.strip()=='' matches sha256(b''). Missing salt_key becomes b'' so cache_salt = HMAC(b'', 'kvs3/v1') is shared/predictable; missing hmac_key becomes b'' -> `or None` disables signing. No tests cover load_tenants/authenticate.
- **更正/准确表述**：The example gateway's tenant loader accepts empty/missing api_key and salt_key without validation, so an empty Bearer token authenticates and tenants share a predictable cache salt.
- **核实证据**：examples/gateway/server.py:32-53,78-79; examples/gateway/tenants.example.toml
- **审核备注**：Repro: tenants.toml with api_key omitted -> load_tenants ok, authenticate('Bearer ') returns that tenant; 3 entries incl. duplicate api_key -> 2 tenants. Severity medium: server.py:3 declares the example NOT production-ready and the issue requires a misconfigured tenants.toml.
- **影响**：Empty/omitted api_key allows unauthenticated tenant access via empty Bearer, duplicate keys collide, and omitted salt breaks cache isolation; example is the SE-05 gateway.
- **建议修复**：Reject empty/non-string api_key, salt_key, hmac_key and duplicate names/keys at load; require non-empty salts; constant-time compare; test empty Bearer and missing keys.
- **初检方式**：Tenant TOML omitting api_key/salt_key: authenticate('Bearer ',tenants) returns tenant; after fix load_tenants raises config error.

### C175 [CONFIRMED] [medium] Weights ack boot always empty because KVS3_BOOT_ID is never set or passed
- **原始/归并来源**：claims B4b-C07；raw findings R14-F7
- **原始 claim**：WeightsVerifier._write_ack writes boot from os.environ.get('KVS3_BOOT_ID',''), but no code/deploy sets it. vllm_tier computes self._boot_id=identity.boot_id() but constructs WeightsVerifier without it. weights_version.commit compares begin/commit acks' boot to detect restarts; both empty means the check never triggers.
- **审核事实**：_write_ack writes 'boot': os.environ.get('KVS3_BOOT_ID',''); grep of the whole repo (py/sh/service/env/toml/yml/md, excluding target and review docs) finds KVS3_BOOT_ID only at weights.py:322, so it is never set. vllm_tier computes self._boot_id = identity.boot_id() (vllm_tier.py:198) but constructs WeightsVerifier (302-312) without it. weights_version.begin records ack boot (101) and commit compares (136); both '' -> never differs -> restart check never fires.
- **更正/准确表述**：Ack payloads always carry boot='' because KVS3_BOOT_ID is never set or passed, so weights_version commit's boot-change detection is dead code.
- **核实证据**：python/kvs3/weights.py:313-329 (322); python/kvs3/vllm_tier.py:198,302-312; python/kvs3/tools/weights_version.py:96-106,132-141
- **审核备注**：grep -rn BOOT_ID across repo -> only weights.py:322 and identity.py internals. Severity medium rather than high: a restarted instance still re-verifies its own fingerprint at startup (initial_init), so this is a lost safety net rather than the sole guard.
- **影响**：Commit silently proceeds if an instance restarted mid two-phase update, risking ready publication while an instance has mismatched weights/namespace.
- **建议修复**：Pass boot id into WeightsVerifier and write it in ack payloads; fail closed if boot missing; test differing boots between begin and commit.
- **初检方式**：Inspect ack JSON: currently boot empty; after fix matches identity.boot_id() and commit returns 1 when boot changes.

### C176 [CONFIRMED] [medium] WeightsVerifier._run_new wedges pending pairs after transient failures
- **原始/归并来源**：claims B4b-C08；raw findings R14-F8
- **原始 claim**：If _start_proc finds no model dir or Popen raises OSError, _proc stays None while _pending_pair is already set; _finish_proc returns immediately and fp_request repeats the same pair with the equality guard skipping restart. Same wedge occurs on nonzero fingerprint exit or invalid JSON.
- **审核事实**：In _run_new, when a new pair arrives _pending_pair/_pending_dn/_pending_fn are set and _start_proc is called. If _resolve_dir() is None or Popen raises OSError, _proc stays None; _finish_proc returns immediately on _proc None, and on nonzero exit/invalid JSON it returns before clearing _pending_pair. fp_request keeps returning the same pair and the (dn,fn) != _pending_pair guard skips restart, so nothing ever retries until the pair changes.
- **更正/准确表述**：A transient fingerprint failure (missing dir, spawn error, nonzero exit, bad JSON) leaves _pending_pair set with no process, permanently wedging the verifier for that pair.
- **核实证据**：python/kvs3/weights.py:366-389 (_start_proc),333-350 (_finish_proc),399-428 (_run_new)
- **审核备注**：Simulated with a fake engine: fake fingerprint printing non-JSON -> start calls stayed 1, _pending_pair (1,1) kept, zero submits even after the fake was fixed; _resolve_dir=None case also never retried after the dir appeared.
- **影响**：Transient failure (unready mount, subprocess OOM/nonzero, bad JSON) leaves fenced verifier blocked/miss-only indefinitely until an unrelated version/drain change alters the pair.
- **建议修复**：Track compute failure state; clear/retry _pending_pair with backoff when start or finish fails; do not suppress restart solely on pair equality; test recovery.
- **初检方式**：Fake fp_request constant pair with _resolve_dir=None: _pending_pair stays set and no second start; restoring dir still never recomputes.

### C177 [CONFIRMED] [medium] WeightsVerifier._run_new leaks subprocesses and submits stale fp under new signature
- **原始/归并来源**：claims B4b-C09；raw findings R14-F9
- **原始 claim**：_start_proc overwrites self._proc without terminating the old subprocess, and loading (pair None) does not terminate a running one, contrary to design. _finish_proc computes signature after the old process exits and submits/caches old fp under the new signature; _run_new also reuses a signature cached up to 1s before fp_request.
- **审核事实**：_start_proc assigns self._proc = Popen(...) without terminating a previous process; nothing in weights.py calls terminate/kill (grep empty), and pair None (loading) only skips work. _finish_proc computes sig = _fp_signature() after the old process exits and submits/caches that fp under the new sig (_last_fp_sig). _run_new refreshes sig only every 1.0 s, so fp_request can be bound to a signature up to 1 s old. Design tier-policy.md:2078 requires terminating the subprocess on loading or a new pair.
- **更正/准确表述**：WeightsVerifier never terminates an in-flight fingerprint subprocess when the pair changes or loading occurs, and submits the old result under a signature computed at finish time.
- **核实证据**：python/kvs3/weights.py:351-358,366-389,387-389,399-408; dev-docs/review_r5/design/tier-policy.md:2069,2078
- **审核备注**：Simulation: pair A then B -> two processes alive concurrently, _proc is the newer; pair=None afterwards -> newer process still running. grep -n 'terminate\|kill' weights.py -> none.
- **影响**：Processes leak (possible CPU/IO storm); stale fp may be submitted/cached for a newer file_no/signature, risking wrong weights/namespace identity.
- **建议修复**：Terminate existing _proc before starting and on loading; bind each proc to launch signature and discard mismatched results; recompute signature after new pair; add lifecycle tests.
- **初检方式**：Slow fake subprocess with pair A then B: assert old process terminated and _last_fp not reused across signature change.

### C178 [CONFIRMED] [medium] Weights fingerprint subprocess PYTHONPATH off by one directory
- **原始/归并来源**：claims B4b-C11；raw findings R14-F11
- **原始 claim**：Both weights._compute and _start_proc compute pkg_root with three dirname() calls from python/kvs3/weights.py, yielding repo root, then check os.path.isdir(pkg_root/'kvs3'), false in this layout; PYTHONPATH should point at /repo/python. Subprocess python -m kvs3.tools.fingerprint fails unless kvs3 is installed or PYTHONPATH exported.
- **审核事实**：Both _compute (192-195) and _start_proc (375-378) derive pkg_root with three dirname() calls from python/kvs3/weights.py, which yields the repo root; os.path.isdir(<root>/kvs3) is False in this layout, so PYTHONPATH is never prepended. The child `python -m kvs3.tools.fingerprint` then only works if kvs3 is installed, PYTHONPATH is already exported, or cwd happens to be python/.
- **更正/准确表述**：The PYTHONPATH guard in weights.py points one directory too high (repo root instead of python/), so source-tree runs without an installed kvs3 cannot spawn the fingerprint subprocess.
- **核实证据**：python/kvs3/weights.py:192-195,375-378
- **审核备注**：Computed: 3x dirname -> /home/alex/Projects/KVS3 (isdir .../kvs3 False); 2x -> .../python (True). `cd /tmp/opencode && env -u PYTHONPATH python3 -m kvs3.tools.fingerprint` -> ModuleNotFoundError.
- **影响**：Source-tree runs without installed kvs3 make weights verification always unverifiable; strict/fenced mode blocks instance permanently. Installed deployments mask the bug.
- **建议修复**：Use parent of the kvs3 package directory for PYTHONPATH (two dirname calls) via shared helper; add subprocess test with PYTHONPATH unset in source tree.
- **初检方式**：Check os.path.isdir(dirname(dirname(dirname(weights.py)))/'kvs3') is False while two dirname is True; run fingerprint with PYTHONPATH unset fails.

### C179 [CONFIRMED] [medium] Non-UTF-8 secret/key files raise uncaught UnicodeDecodeError
- **原始/归并来源**：claims B4b-C12；raw findings R14-F12
- **原始 claim**：SecretFile._read, TokenFile.reload and HintKeys._poll_once read utf-8 but catch only OSError; a binary/partially written/non-UTF-8 key file raises UnicodeDecodeError. In constructors this propagates and crashes startup; in background threads it kills the reload thread leaving old keys with no polling or metric.
- **审核事实**：SecretFile._read (identity.py:156-160) opens with encoding='utf-8' inside a try that catches only OSError; TokenFile.reload and HintKeys._poll_once (hints.py:241-246) do the same. A non-UTF-8 key file raises UnicodeDecodeError: in constructors it propagates (identity.py:129, hints.py:224) and in the poll threads it kills the thread (identity.py:202, hints.py:264), leaving stale keys with no further rotation.
- **更正/准确表述**：Non-UTF-8 key/token files raise uncaught UnicodeDecodeError, crashing startup or silently killing the hot-reload thread.
- **核实证据**：python/kvs3/identity.py:145-160,129,202; python/kvs3/hints.py:241-246,225,264
- **审核备注**：Repro: 0600 file with b'\xff\xfe\x00bad' -> SecretFile/TokenFile/HintKeys constructors raise UnicodeDecodeError; valid file then rewritten to b'\xff\xfe' -> both poll threads dead after 2.5 s. Ran with tests/mock_vllm on sys.path.
- **影响**：Malformed/partially rotated key file can crash vLLM tier at startup or silently stop rotation, violating AV-12 retain-old-and-alert behavior.
- **建议修复**：Catch (OSError, UnicodeError) or decode bytes explicitly; treat decode errors as invalid content by keeping last good keys, recording failure metric/log, and keeping thread alive; test invalid UTF-8.
- **初检方式**：Write b'\xff\xfe' 0600 file and construct loaders: current UnicodeDecodeError escapes; after fix keys preserved, failure counted, thread alive.

### C180 [CONFIRMED] [medium] HintKeys secret handling diverges and skips file-permission validation
- **原始/归并来源**：claims B4b-C13；raw findings R14-F13
- **原始 claim**：HintKeys strips env KVS3_GATEWAY_HMAC_KEY while gateway._resolve_hmac_key and request_state._load_hmac_key use raw env bytes, so whitespace keys sign/verify with different bytes causing bad_sig. HintKeys._poll_once also lacks regular-file/0600/owner checks and silently truncates >2 lines (lines[:2]), unlike SecretFile and AV-12.
- **审核事实**：HintKeys.__init__ strips the env key (env.strip().encode()) while plugin._resolve_hmac_key (plugin.py:28-30) and request_state._load_hmac_key (request_state.py:35-37) use raw env bytes; vllm_tier passes HintKeys to ReqState.parse (vllm_tier.py:293,394). Repro: env key 'secret with trailing newline\n' -> gateway-signed hint verifies as bad_sig via HintKeys.current(). _poll_once has no S_ISREG/0600/euid checks (unlike SecretFile identity.py:152-155) and takes lines[:2] instead of rejecting >2 lines (repro: 0644 file with 3 lines loaded as 2 keys).
- **更正/准确表述**：HintKeys normalizes the env HMAC key differently from the gateway and legacy loader, skips file permission/owner validation, and silently truncates key files to two lines.
- **核实证据**：python/kvs3/hints.py:217-220,228-253; python/kvs3/gateway/plugin.py:25-31; python/kvs3/request_state.py:34-37; python/kvs3/vllm_tier.py:293,394; python/kvs3/identity.py:152-155,162
- **审核备注**：Repro output: HintKeys env key b'secret with trailing newline'; verify_hint -> (False,'bad_sig'); 0644 3-line file -> (b'key1', b'key2').
- **影响**：Trailing-newline env secrets cause 100% hint rejection; rotations to world-readable/symlink files accepted; >2-line files silently misread instead of rejected.
- **建议修复**：Normalize secrets consistently (strip once or reject whitespace) so sign/verify bytes match; enforce S_ISREG/0600/owner and reject >2 lines in HintKeys; add tests.
- **初检方式**：Sign with plugin env key containing 'secret\n' and verify via HintKeys.current(): signatures differ; chmod 0644 key loads anyway currently.

### C181 [CONFIRMED] [medium] Gateway X-Session-Id affinity lookup is case-sensitive
- **原始/归并来源**：claims B4b-C14；raw findings R14-F14
- **原始 claim**：server.pick_upstream reads only exact 'X-Session-Id' or 'x-session-id', so common 'X-Session-ID' (used by plugin test) yields None and routes by prompt hash; classify._session_header scans case-insensitively and marks class=session. HTTP header names are case-insensitive.
- **审核事实**：server.py builds a plain case-sensitive dict from request.headers (line 131) and pick_upstream reads only exact 'X-Session-Id' or 'x-session-id' (line 90). plugin.rewrite uses classify._session_header (lower-case compare) so class=session. HTTP header names are case-insensitive, so mixed-case clients get session class but prompt-hash routing.
- **更正/准确表述**：Gateway pick_upstream does a case-sensitive lookup for only two exact spellings of the session header; 'X-Session-ID' clients lose session affinity while still being classified as session.
- **核实证据**：examples/gateway/server.py:90,131,135; python/kvs3/gateway/classify.py:51-57; python/kvs3/gateway/plugin.py:75-76; tests/unit/test_gateway_tools.py:53,90 ('X-Session-ID').
- **审核备注**：Ran pick_upstream with 16 upstreams/8 prompts: 'X-Session-ID' -> 8 distinct upstreams (identical to no header); 'X-Session-Id' -> single upstream. No test imports examples/gateway/server.py.
- **影响**：Mixed-case X-Session-ID clients get session classification but no affinity, defeating KV cache locality across prompts.
- **建议修复**：Reuse classify._session_header or case-insensitive scan in pick_upstream; add mixed-case test asserting same upstream for different prompts.
- **初检方式**：Call pick_upstream(['u1','u2'], {'prompt':'a'}, {'X-Session-ID':'sess'}) and prompt 'b'; ensure same instance after fix.

### C182 [CONFIRMED] [low] Gateway GET /v1/models forwards without upstream Authorization
- **原始/归并来源**：claims B4b-C15；raw findings R14-F15
- **原始 claim**：POST branch builds sanitized headers and upstream Bearer key, but GET branch calls session.get(target) with no headers, so --upstream-key is never sent for /v1/models.
- **审核事实**：GET branch (lines 119-126) builds target and calls state['session'].get(target) with no headers argument; sanitize_headers/upstream_key are only applied in the POST branch (line 133). So --upstream-key is never attached for GET /v1/models (or any whitelisted GET).
- **更正/准确表述**：Gateway GET /v1/models forwards to upstream without any headers, including the configured --upstream-key Bearer token; only POST requests get sanitized headers with upstream Authorization.
- **核实证据**：examples/gateway/server.py:119-126 (GET, no headers), :64-68 (sanitize_headers), :133 (POST applies it).
- **审核备注**：Code read; grep confirms single .get(target) call site at line 123 with no headers kwarg.
- **影响**：Authenticated clients' GET /v1/models receives 401 when upstream requires the configured key, inconsistent with sanitized header contract.
- **建议修复**：Build sanitized headers including upstream Authorization (stripping client Authorization) for GET; add fake-upstream test.
- **初检方式**：Run gateway with --upstream-key k against stub requiring Bearer k; GET /v1/models currently sends no Authorization.

### C183 [PARTIAL] [medium] SE-05/CS-05/EN-22/EN-14 tests are false-green, missing real integration paths
- **原始/归并来源**：claims B4b-C16；raw findings R14-F16
- **原始 claim**：Gates avoid real wire boundaries: obslog test monkeypatches kvs3._native with fake log_event; weights tests use FakeEngine lacking fp_request and test only legacy run(); SE-05 tests omit replay through gateway/rewrite, expiry, polling thread, file permissions; no tests import examples/gateway/server.py; metrics tests use synthetic key=1 values, no two-scrape delta or real descriptor shape.
- **审核事实**：Mostly true: obslog test fakes kvs3._native (test_r53_tools.py:204-209,236,264) and the real module exposes no module-level log_event (only Engine.log_event method, lib.rs:6152); no test references fp_request/submit_weights_fp and FakeEngine lacks them; no test imports examples/gateway/server.py; metrics test uses {k:1.0} (test_metrics_defs.py:163); HintKeys polling thread start() and key-file permissions untested. But hint expiry IS tested (test_r51_tier.py:423 asserts 'expired').
- **更正/准确表述**：Tests bypass real boundaries: obslog test fakes a non-existent module-level _native.log_event; fenced-weights FFI (fp_request/submit_weights_fp) and examples/gateway/server.py have zero tests; metrics tests use synthetic values; HintKeys polling thread and key-file permissions untested. Hint expiry and rid-binding are covered.
- **核实证据**：tests/unit/test_r53_tools.py:204-209; tests/support/fake_engine.py:20 (no fp_request); python/kvs3/weights.py:296-425 untested; tests/unit/test_r51_tier.py:423 (expiry tested), :462-463 (_poll_once only); tests/unit/test_metrics_defs.py:163; crates/kvs3-engine/src/lib.rs:5705-5706,6150-6161 (Engine method only).
- **审核备注**：grep -rn 'fp_request|submit_weights_fp' tests/ -> none; grep 'examples/gateway' tests/ ci/ -> none; dir(kvs3._native) = [Completion, Engine, engine_metric_descs, validate_config].
- **影响**：CI green while production paths for logging, fenced weights, gateway auth/routing, hint replay, and metric deltas are broken or untested; handoff claims lack executable evidence.
- **建议修复**：Add tests against real built _native (or symbol contract), fake engine with fp_request/submit_weights_fp, gateway server auth/session/GET/replay tests, stateful two-scrape metrics, HintKeys rotation/permission/UTF-8; wire into ci/test-manifest.
- **初检方式**：Inspect ci/test-manifest/py-unit.txt and grep tests for fp_request/log_event fakes and gateway server tests; find gaps.

### C184 [PARTIAL] [low] obslog filter_kv drops designed weights_verdict fields content and dir
- **原始/归并来源**：claims B4b-C18；raw findings R14-F18
- **原始 claim**：_EVENT_KV['weights_verdict'] allows only verdict/expected/actual/latency_ms, and _ALL_KV_ALLOWED lacks content and dir, so filter_kv('weights_verdict', {...}) drops content/dir despite EN-22 and weights._publish defining them.
- **审核事实**：filter_kv('weights_verdict', {...}) does drop content and dir (verified by running: only verdict/expected/actual/latency_ms survive). But weights._publish never passes kv through filter_kv: it formats all six fields into the text message and logs via logger.error/warning/info without record.kv, so emitted lines carry content and dir in msg. Design field list is tier-policy.md:710 (not delivery.md EN-22), and EN-22 design says directory paths belong in msg.
- **更正/准确表述**：obslog._EVENT_KV['weights_verdict'] omits content/dir (inconsistent with tier-policy.md:710), but weights._publish writes all fields into the text msg, so no data is lost in emitted logs today; the whitelist gap is latent, not an active data loss.
- **核实证据**：python/kvs3/obslog.py:45,54-64,78-101; python/kvs3/weights.py:237-258 (_publish uses logger.*('%s ...') with no kv); dev-docs/review_r5/design/tier-policy.md:710; delivery.md:697-702 (dir paths go to msg).
- **审核备注**：Ran filter_kv('weights_verdict', {...,'content':'c','dir':'/m'}) -> {'verdict','expected','actual','latency_ms'}; ObsLogHandler.emit on a _publish-style record outputs full msg with content/dir, kv absent.
- **影响**：Structured weights_verdict logs lose content digest and model directory needed to diagnose mismatches; text logger only avoids filter because native bridge is dead.
- **建议修复**：Add content and dir to weights_verdict allowed set with escaping/length limits (consider redacting/truncating dir); add filter_kv test for all designed fields.
- **初检方式**：filter_kv('weights_verdict', {...,'content':'c','dir':'/m',...}) currently omits both fields.

### C185 [CONFIRMED] [low] Docs still document gateway_sig and kvs3.tenant metadata
- **原始/归并来源**：claims B4b-C19；raw findings R14-F19
- **原始 claim**：docs/config-reference.md documents gateway_sig signature field and kvs3.tenant metadata/tenant dimension; docs/migration-r3.md repeats gateway_sig. Code uses `sig` and parses tenant into ReqState but never writes it to metadata/metrics; design flags these as known doc defects.
- **审核事实**：docs/config-reference.md:446 says kvs3.tenant is written to a metadata/tenant dimension and :455 names the signature field gateway_sig; docs/migration-r3.md:63 repeats gateway_sig. Code signs with 'sig' (hints.py:17,62); tenant is parsed into ReqState (request_state.py:365,396) and never written to any metadata or metric (no metadata writes in python/kvs3). Design tier-policy.md:1800 already flags both as doc defects.
- **更正/准确表述**：Docs reference a nonexistent gateway_sig field and claim tenant is written to metadata; code uses 'sig' and tenant is only parsed into request state.
- **核实证据**：docs/config-reference.md:446,455; docs/migration-r3.md:63; python/kvs3/hints.py:16-17,54-63; python/kvs3/request_state.py:365,396; dev-docs/review_r5/design/tier-policy.md:1800.
- **审核备注**：grep -rn gateway_sig python/ crates/ -> no code hits; grep '.tenant' python/kvs3 -> only warmup.py builder; no 'metadata[' writes in python/kvs3/*.py.
- **影响**：Operators/tooling may use nonexistent gateway_sig field and assume tenant metadata/auditing that does not exist, causing misconfigured trust modes and false isolation expectations.
- **建议修复**：Update docs to use `sig`, document v2 fields/rid/ts/nonce and key rotation, and state tenant is only validation/selection unless audit support is added.
- **初检方式**：grep docs for gateway_sig and tenant metadata finds stale lines; code shows tenant assigned only in request_state.py:365.

### C186 [PARTIAL] [low] identity.parse_registration_error mismatches actual kvcat 409 body
- **原始/归并来源**：claims B4b-C20；raw findings R14-F20
- **原始 claim**：parse_registration_error substring-matches duplicate/descriptor/bucket/row_bytes/seg2_read else returns 'conflict'; actual kvcat 409 bodies are {"status":"mismatch","fields":[...]} matching none, so Python returns 'conflict' while Rust register_field_reason maps ns_id/unknown fields to 'descriptor'. Tests use fabricated duplicate_instance body.
- **审核事实**：True that kvcat 409 bodies are {"status":"mismatch","fields":[...]} and parse_registration_error substring-matches text; verified ns_id and ns_limit fields return 'conflict'. But 'bucket' and descriptor field names like row_bytes DO match by substring (claim 'matching none' overstated); Rust maps ns_id -> 'ns_id' not 'descriptor' (lib.rs:2987); and parse_registration_error has no production callers — register_rejected labels come from Rust, so no mislabeled metrics at HEAD.
- **更正/准确表述**：identity.parse_registration_error (test-only, no production callers) does not parse kvcat's JSON 409 body; ns_id/ns_limit and non-whitelisted descriptor fields fall to 'conflict' instead of 'ns_id'/'descriptor', while bucket/row_bytes match by substring. Rust register_field_reason maps ns_id to 'ns_id'.
- **核实证据**：python/kvs3/identity.py:91-105; tests/unit/test_r52_tier.py:141-144 (only callers); crates/kvs3-kvcat/src/api.rs:705-707; crates/kvs3-common/src/proto.rs:229-241; crates/kvs3-engine/src/lib.rs:2985-2992,3046-3051.
- **审核备注**：Ran parse_registration_error(409, fields=[ns_id|ns_limit]) -> 'conflict'; [bucket] -> 'bucket'; [row_bytes] -> 'row_bytes'. grep shows no production use of parse_registration_error.
- **影响**：Python registration helpers misclassify 409 reasons, producing wrong register_rejected labels and obscuring failures; disagrees with Rust engine.
- **建议修复**：Parse JSON status/fields and mirror register_field_reason mapping; add tests with real kvcat response shapes.
- **初检方式**：parse_registration_error(409,'{"status":"mismatch","fields":["ns_id"]}') returns 'conflict'; expected 'descriptor'.

### C187 [CONFIRMED] [low] weights_version _read_acks exposes _begin.json as instance ack
- **原始/归并来源**：claims B4b-C21；raw findings R14-F21
- **原始 claim**：_read_acks lists all non-dot entries under <file>.ack, but begin writes _begin.json there; leading underscore is not filtered, so show reports it as an instance ack and begin/commit iterate it (harmless only because keys differ).
- **审核事实**：_read_acks skips only names starting with '.', so '<file>.ack/_begin.json' (written by begin at lines 103-105) is parsed as a dict and returned with inst16='_begin.json'. show() prints it as an ack. begin ignores it because its nonce differs from the fresh nonce; commit skips it because '_begin.json' is not in recorded instances.
- **更正/准确表述**：weights_version show lists _begin.json as a bogus instance ack; begin/commit are unaffected only because nonce/instance keys differ.
- **核实证据**：python/kvs3/tools/weights_version.py:47-65 (filter line 55), :103-105, :99-101, :134-136, :163.
- **审核备注**：Ran begin (timeout) then wrote _begin.json as begin does; _read_acks returned [{'inst16': '_begin.json', 'nonce': ..., 'instances': {}}, ...].
- **影响**：Operators see a bogus instance ack and may miscount/parse show output or future code counting _read_acks entries.
- **建议修复**：Store _begin.json outside ack dir or filter names starting with '_' in _read_acks; add test asserting show lists only real acks.
- **初检方式**：Run weights_version begin then show; output includes an ack with inst16 '_begin.json'.

### C188 [CONFIRMED] [medium] Doctor conditional-write probe collides with IAM probe key
- **原始/归并来源**：claims B4c-C01；raw findings R15-F1
- **原始 claim**：RealContext IAM probe unconditionally PUTs kv/_kvs3_probe/<sha(ak)[:16]>, then conditional-write probe PUTs If-None-Match:* to the same key; first response is 412, not expected 200. Repeat runs also see the existing key.
- **审核事实**：IAM probe PUTs kv/_kvs3_probe/<sha256(ak)[:16]> unconditionally (line 505) and the conditional probe then PUTs the same key with If-None-Match:* (511-515). With conditional-write support the first response is 412, so check_conditional_write (258) FAILs; without support, second=200 also FAILs. Key persists across runs.
- **更正/准确表述**：Doctor's If-None-Match:* probe reuses the key just created by the IAM probe, so conditional_write deterministically FAILs against a healthy S3.
- **核实证据**：scripts/kvs3_doctor.py:500-507 (IAM PUT 505), :511-518 (conditional PUT same key), :254-262 (expects first=200).
- **审核备注**：Ran RealContext against a fake S3: PUT /kv/_kvs3_probe/7a96... -> 200, then PUT same key INM:* -> 412 (first=412) -> FAIL. Doctor is not a CI/deploy gate, so medium.
- **影响**：Doctor reports conditional_write FAIL and exits 1 against healthy RustFS; repeat runs fail deterministically.
- **建议修复**：Use a distinct per-run key for the conditional probe or run it before the unconditional PUT; handle pre-existing probe keys deterministically.
- **初检方式**：Unit test RealContext._collect against fake S3 recording key/order; assert conditional first PUT differs from prior IAM key.

### C189 [CONFIRMED] [medium] Doctor SigV4 signs bucket paths with trailing slash but sends none
- **原始/归并来源**：claims B4c-C02；raw findings R15-F2
- **原始 claim**：_s3_sign signs f"/{bucket}/{key}" even when key is empty (canonical /bucket/), while the request URL uses /bucket, causing SignatureDoesNotMatch on ListObjectsV2 and HEAD bucket.
- **审核事实**：_s3 signs canonical path f'/{bucket}/{key}' (line 440) even when key is empty, yielding '/bucket/', while the request URL uses '/bucket' (442-443). This affects HEAD bucket (467, clock skew) and ListObjectsV2 (503, iam.list). The project's own Rust client signs bucket-only requests as '/bucket' (http1.rs:1990).
- **更正/准确表述**：Doctor signs bucket-only requests with canonical path '/bucket/' but sends '/bucket', so SigV4 verification fails for HEAD bucket and ListObjectsV2; object-key requests are unaffected.
- **核实证据**：scripts/kvs3_doctor.py:383,440,442-443,467,503; crates/kvs3-common/src/s3/http1.rs:1990 (reference client signs '/{bucket}').
- **审核备注**：Fake S3 with server-side SigV4 recompute: HEAD /kv-tier1 and GET /kv-tier1 sig_ok=False; all key-bearing requests sig_ok=True. Real RustFS not available locally; 403 follows from SigV4 canonical-request mismatch.
- **影响**：Real RustFS returns 403 for IAM list (expected 200), failing check_iam; clock-skew HEAD gets auth error.
- **建议修复**：Use one path string: /bucket when key empty else /bucket/key; add SigV4 tests for bucket LIST/HEAD and key requests.
- **初检方式**：Test captures signed canonical path and request URL; assert match; run signed S3 mock.

### C190 [CONFIRMED] [medium] Doctor kvcat check probes healthz and hardcodes fencing/p99
- **原始/归并来源**：claims B4c-C03；raw findings R15-F3
- **原始 claim**：check_kvcat treats /v1/healthz 200 as ready and sets claim_p99_ms=None and fencing_mode='ok' unconditionally; healthz always returns 200 while readyz is the readiness endpoint.
- **审核事实**：RealContext probes /v1/healthz (lines 476, 525) and sets ready = (status == 200), claim_p99_ms=None and fencing_mode='ok' unconditionally (526). kvcat healthz always returns {"status":"ok"} 200 (api.rs:256-258); readiness is /v1/readyz which returns 503 when not ready (260-268). check_kvcat (239-251) therefore cannot detect unready/degraded kvcat or slow claims.
- **更正/准确表述**：Doctor treats kvcat /v1/healthz (always 200) as readiness and hardcodes claim_p99_ms=None and fencing_mode='ok', so check_kvcat never fails on p99 or warns on degraded fencing.
- **核实证据**：scripts/kvs3_doctor.py:474-482,522-529,239-251; crates/kvs3-kvcat/src/api.rs:27-29,256-268.
- **审核备注**：Code read; api.rs healthz handler is a constant Json{"status":"ok"}; readyz delegates to boot.ready_status.
- **影响**：Unready/degraded kvcat and slow claims reported OK; check_kvcat never fails p99 or warns on fencing.
- **建议修复**：Probe /v1/readyz and require ready; read real claim p99 and fencing data; SKIP when unavailable instead of fabricating ok.
- **初检方式**：Fake HTTP healthz=200/readyz=503 plus degraded fencing asserts FAIL/WARN; test p99 >10ms.

### C191 [CONFIRMED] [medium] Doctor permits check parses nonexistent metrics and cannot sum instances
- **原始/归并来源**：claims B4c-C04；raw findings R15-F4
- **原始 claim**：_parse_permits scans /metrics for get_permits_total/put_permits_total, which kvcat's renderer never exports (names are config specs only), so the permits check is always SKIP; single --kvcat-url prevents summing instances.
- **审核事实**：_parse_permits scans /metrics for lines starting with get_permits_total/put_permits_total (540-545). Those names exist only as config FeatureSpecs (features.rs:65,73); kvcat's prometheus_metrics (state.rs:2045-2141) and metrics.rs export no permit lines, so found stays False and permits is None -> check_permits SKIP. --kvcat-url is single-valued (609), so multi-instance sums are impossible.
- **更正/准确表述**：Doctor's permits check parses metric names kvcat never exports and accepts only one kvcat URL, so it always SKIPs.
- **核实证据**：scripts/kvs3_doctor.py:531-548,217-226,609; crates/kvs3-kvcat/src/features.rs:64-79; crates/kvs3-kvcat/src/state.rs:2045-2141; crates/kvs3-kvcat/src/metrics.rs (no 'permits').
- **审核备注**：grep 'permits' in kvcat metrics.rs -> none; in state.rs prometheus_metrics range -> none.
- **影响**：Permit-cap violations (>56 get or >28 put) undetected; doctor exits 0 with SKIP.
- **建议修复**：Expose/read effective permit totals via kvcat config/ready endpoint or real gauges; accept multiple --kvcat-url and sum; test against real metrics.
- **初检方式**：Feed real kvcat /metrics to parser; assert detection; test two instances whose sum exceeds caps.

### C192 [CONFIRMED] [high] RealContext leaves core check inputs permanently unpopulated
- **原始/归并来源**：claims B4c-C05；raw findings R15-F5
- **原始 claim**：RealContext leaves remote_build/numa/rdma/read_latency/read_throughput as None and main maps default cpu_bytes_to_use=0 to None, so build/numa/rdma/latency/throughput always SKIP and shm always OK by default.
- **审核事实**：RealContext sets remote_build=None (413), numa=None (591), rdma=None (424), read_latency_p99_ms=None (420), read_throughput=None (421) and never reassigns them (grep confirms). main maps --cpu-bytes-to-use default 0 to None (627), so check_shm returns OK whenever /dev/shm is readable (187-195). build/numa/rdma_timeout/read_latency/read_throughput always SKIP in real mode.
- **更正/准确表述**：In real mode the doctor never populates remote_build, numa, rdma, read latency or throughput, so five checks always SKIP; shm defaults to OK because cpu_bytes_to_use defaults to None.
- **核实证据**：scripts/kvs3_doctor.py:413,420-424,591,627; checks at :79-87,149-155,187-195,229-236,265-287.
- **审核备注**：grep for '<attr> =' assignments shows only the None initialisations. Ran check_shm(shm_bytes=1024, cpu_bytes_to_use=None) -> OK. Doctor is manual (not a gate); rated high because most verification never runs.
- **影响**：Real run exits 0 without checking build/NUMA/RDMA/latency/throughput; shm OK despite unset cpu bytes.
- **建议修复**：Populate inputs from build/config/NIC/RDMA/probes; derive cpu_bytes_to_use from config; make missing inputs explicit SKIPs.
- **初检方式**：Fake HTTP/S3 RealContext asserts each check level/value and shm FAIL with config bytes alone.

### C193 [CONFIRMED] [medium] Doctor cfg check returns OK for absent/invalid config and early-returns host checks
- **原始/归并来源**：claims B4c-C06；raw findings R15-F6
- **原始 claim**：check_cfg keys only off cfg_error, which stays None when --config omitted; RealContext only json.loads without TierConfig.parse/schema validation; the credential early return skips _collect_host.
- **审核事实**：check_cfg keys solely off cfg_error (72-76), which stays None when --config is omitted, reporting OK 'parsed'. RealContext only json.loads the config (460) with no TierConfig.parse/schema validation; a schema-invalid file yields cfg OK (verified). When credentials are missing/empty, _collect returns at 463-464 before _collect_host (521) and the kvcat probe, hiding nic/sysctl/shm/cpu/kernel/kvcat.
- **更正/准确表述**：Doctor's cfg check reports OK when --config is absent or merely valid JSON, and missing credentials skip all host and kvcat collection.
- **核实证据**：scripts/kvs3_doctor.py:72-76,411,457-464,521-529.
- **审核备注**：Ran RealContext with config='{"namespace":"not-an-object","bogus":1}' -> cfg OK; without --config -> OK; with missing creds file -> no nic/sysctl/cpu attributes and kvcat None.
- **影响**：Absent or schema-invalid config reports cfg OK; missing credentials hide all local host checks.
- **建议修复**：Validate with TierConfig.parse/lint; return SKIP when --config absent; run host collection before credential early return.
- **初检方式**：Run doctor without --config and with schema-invalid JSON; assert cfg SKIP/FAIL not OK.

### C194 [CONFIRMED] [medium] Doctor kernel check uses unaligned memory and wrong MADV advice
- **原始/归并来源**：claims B4c-C07；raw findings R15-F7
- **原始 claim**：Kernel check calls madvise with advice 22 (MADV_POPULATE_READ) on a ctypes heap pointer that is not page-aligned; Linux returns EINVAL, making madv_populate_write False on healthy kernels. It should use advice 23 (WRITE).
- **审核事实**：Kernel check madvises a ctypes heap buffer (create_string_buffer(4096), line 569) whose address is not page-aligned; madvise requires page alignment and returns EINVAL. On this host (kernel 7.3) the doctor's own _collect_host yields madv_populate_write=False -> check_kernel FAIL; an aligned mmap with advice 22 or 23 returns 0. Advice 22 is MADV_POPULATE_READ; WRITE is 23.
- **更正/准确表述**：Doctor kernel probe calls madvise with MADV_POPULATE_READ (22) on an unaligned heap pointer, producing EINVAL and a false kernel FAIL on kernels >= 5.14; it should use a page-aligned mapping and advice 23.
- **核实证据**：scripts/kvs3_doctor.py:565-572,198-205; /usr/include/bits/mman-linux.h:108,110 (READ=22, WRITE=23) — the claim's mman-common.h:75-76 ref is off on this system.
- **审核备注**：Ran the exact ctypes call: ptr ...7d0 unaligned, rc=-1 errno=22 for advice 22 and 23; aligned mmap: rc=0 for both. Ran RealContext._collect_host -> madv_populate_write=False, check_kernel FAIL.
- **影响**：check_kernel FAILs healthy host ('use kernel >=5.14') and exits 1; wrong advice even if aligned.
- **建议修复**：Use page-aligned mmap mapping and MADV_POPULATE_WRITE (23); check rc and errno/ENOSYS.
- **初检方式**：Run _collect_host on supporting host and assert True; unit test aligned mapping.

### C195 [CONFIRMED] [medium] Doctor sysctl check passes because template is absent from image
- **原始/归并来源**：claims B4c-C08；raw findings R15-F8
- **原始 claim**：_sysctl_template reads <ROOT>/deploy/rustfs/sysctl.conf; inside the image ROOT=/opt/kvs3 and Dockerfile never copies that file, so the template is empty and check_sysctl always returns OK.
- **审核事实**：_sysctl_template reads <ROOT>/deploy/rustfs/sysctl.conf and returns {} on OSError (158-163). The image copies scripts/kvs3_doctor.py to /opt/kvs3/scripts (Dockerfile:51) so ROOT=/opt/kvs3, and no Dockerfile line copies deploy/rustfs/sysctl.conf. With an empty template, check_sysctl (166-184) finds no low values and returns OK regardless of rmem_max/tcp_rmem (verified).
- **更正/准确表述**：Inside the container the sysctl template is absent, so check_sysctl always reports OK; it only works in a repo checkout.
- **核实证据**：scripts/kvs3_doctor.py:32,158-184; deploy/docker/Dockerfile:44-51 (no sysctl.conf copy); deploy/docker/rootfs/usr/local/bin/kvs3:238-247.
- **审核备注**：grep -rn sysctl deploy/docker/ -> no hits. Patched _sysctl_template -> {} and ran check_sysctl with rmem_max=4096 -> OK. Doctor is a manual tool; medium.
- **影响**：Container doctor silently passes sysctl regardless of rmem_max/tcp_rmem, defeating docker run <image> doctor.
- **建议修复**：Embed expected sysctl values or copy deploy/rustfs/sysctl.conf into image; return SKIP/FAIL if template missing.
- **初检方式**：Simulate ROOT=/opt/kvs3 without template and low rmem_max; assert FAIL/WARN after fix.

### C196 [CONFIRMED] [low] Doctor 60s budget excludes RealContext collection and timeout_s is unused
- **原始/归并来源**：claims B4c-C09；raw findings R15-F9
- **原始 claim**：main builds RealContext (sequential HTTP/S3 calls, 5s timeout each) before run() starts the budget; check functions ignore timeout_s, so slow endpoints exceed the 60s EN-13 limit.
- **审核事实**：main() builds RealContext first; its _collect runs up to 10 S3 + 3 kvcat HTTP calls (urlopen timeout=5 each) before run(ctx, budget_s) starts the monotonic budget. All 17 check_* functions accept timeout_s but never read it (grep: signatures only). Verified: with 0.3s-per-call fake urlopen and --budget-s 0.2, main() took 1.20s and made 4 HTTP calls before any check ran (all SKIP).
- **更正/准确表述**：Doctor's --budget-s/60s budget covers only run(); RealContext collection (sequential HTTP, 5s socket timeout each, up to 13 calls) runs before it and timeout_s is unused, so total time can exceed 60s with slow-but-responding endpoints.
- **核实证据**：scripts/kvs3_doctor.py:427-434 (_http timeout=5), 448-529 (_collect), 297-315 (CHECKS), 327-341 (run), 620-633 (main)
- **审核备注**：Direct run with monkeypatched urlopen. A fully hung endpoint aborts each try-block at first failure (~4 calls≈20s), so >60s needs slow-but-responding endpoints or slow-drip responses; hence low.
- **影响**：Violates <=60s doctor requirement; --budget-s misleading; hung endpoint blocks before any output.
- **建议修复**：Thread deadline/remaining budget into _http and checks; skip probes with no time left; enforce per-check timeouts.
- **初检方式**：Fake endpoints sleeping 5s for 12 calls; doctor --budget-s 10 returns promptly with timeout/SKIP.

### C197 [CONFIRMED] [medium] Doctor --role storage implements no storage checks
- **原始/归并来源**：claims B4c-C10；raw findings R15-F10
- **原始 claim**：--role storage is used only to skip /dev/shm statvfs for non-edge; no L0 sampling, disk-health, or RustFS env checks (including RUSTFS_LOCKLESS_CACHE_BUCKETS) exist despite runbook and EN-13.
- **审核事实**：--role appears only in build_parser (choices edge|storage) and _collect_host line 553, where non-edge skips statvfs('/dev/shm'). No L0 sampling, disk-health, or RustFS env (RUSTFS_LOCKLESS_CACHE_BUCKETS) code exists in the script (grep: no l0/disk/lockless). Runbook lines 13-14 and EN-13 (verification.md:1332) document these storage-role checks, so the documented invocation silently omits them.
- **更正/准确表述**：--role storage only skips the /dev/shm statvfs; none of the L0 sampling, disk-health, or RustFS env checks documented in ops-runbook.md:13-14 and EN-13 are implemented.
- **核实证据**：scripts/kvs3_doctor.py:553,611; docs/ops-runbook.md:13-14; dev-docs/review_r5/design/verification.md:1332
- **审核备注**：grep -n role scripts/kvs3_doctor.py → 2 hits only.
- **影响**：Documented storage-role invocation reports only edge/credential findings and never validates storage; false green.
- **建议修复**：Implement storage collectors/checks/options or mark role unsupported and remove from runbook; add role contract tests.
- **初检方式**：role=storage fake context with bad RustFS env/disk health; assert findings appear.

### C198 [CONFIRMED] [high] serve.py vLLM config handling fails injection, validation, and flag forwarding
- **原始/归并来源**：claims B4c-C11；raw findings R15-F11, R15-F12
- **原始 claim**：Neither rootfs kvs3-serve nor package serve.py injects engine_id/instance_id into vLLM config. serve.py load_and_lint runs TierConfig.parse on the whole config (rejecting kv_connector), reads KVS3_CONFIG_FILE not KVS3_VLLM_CONFIG, and with_defaults ignores config for --kv-transfer-config/prefix-caching.
- **审核事实**：rootfs kvs3-serve.rewrite_args appends the config file verbatim to --kv-transfer-config with no engine_id/instance_id injection (grep engine_id in python/kvs3/{vllm_tier,compat,identity,config}.py → none). serve.load_and_lint runs TierConfig.parse on the whole file: verified 'kv_connector: unknown key' → ValueError → prepare_serve 78. It reads KVS3_CONFIG_FILE, not KVS3_VLLM_CONFIG; with only the latter set, code 0 and argv lacks kv-transfer-config/prefix-caching.
- **更正/准确表述**：Neither launcher injects engine_id/instance_id into the vLLM config; package serve.py rejects real vLLM templates (78), ignores KVS3_VLLM_CONFIG, and never emits --kv-transfer-config/--enable-prefix-caching.
- **核实证据**：deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:84-104,127-154; python/kvs3/tools/serve.py:101-109,119-130,143-187 (168 env key); python/kvs3/config.py:23-29,69-75; Dockerfile:87
- **审核备注**：Ran prepare_serve/load_and_lint against deploy/vllm/llama31-70b.json. The 'sweep misses UUID shm files' impact relies on design citation delivery.md:1187; vLLM source not available locally to verify.
- **影响**：Sweep pattern misses random-UUID shm files after kill -9, risking restart failure; package serve cannot replace rootfs script (fails 78 or launches without tier config).
- **建议修复**：Parse full vLLM config; validate secondary tier with TierConfig; inject engine_id/instance_id; build --kv-transfer-config and prefix-caching flags; honor KVS3_VLLM_CONFIG/BIN.
- **初检方式**：Test prepare_serve with real template; assert code 0 and argv JSON contains KVS3_ENGINE_ID and secondary_tiers[0].instance_id; assert /dev/shm filename contains eid.

### C199 [CONFIRMED] [high] Rootfs probe/drain keep old semantics and tier_ready is unwritten
- **原始/归并来源**：claims B4c-C12；raw findings R15-F13
- **原始 claim**：Rootfs probe live returns 0 for any live pid with /health 200 (ignores /health_generate/180s timeout); probe ready returns 0 without deep_ok; probe tier reads unwritten state['tier_ready']; drain only sets draining=true without waiting for counters to zero.
- **审核事实**：Rootfs _cmd_probe: live returns 10 only when pid is dead, otherwise 0 when /health is 200 (no /health_generate, no 180s logic); ready returns 0 on health 200 + alive, ignoring deep_ok; tier reads state['tier_ready'], which rootfs write_state never writes (keys: pid, port, engine_id, freed_bytes, started_at, draining) so it always returns 3. _cmd_drain sets draining=True and returns 0 without polling /metrics.
- **更正/准确表述**：Rootfs probe live/ready omit the deep probe and 180s death logic, tier reads a never-written tier_ready key, and drain only flips a flag without waiting for in-flight requests to reach zero.
- **核实证据**：deploy/docker/rootfs/usr/local/bin/kvs3:158-163,166-198,201-215,146; rootfs opt/kvs3/bin/kvs3-serve:107-116; python/kvs3/tools/serve.py:133-140; tests/contract/test_en28_supervision.py:80-85
- **审核备注**：Code reading; test injects tier_ready at line 83 to pass. Deployed paths (statefulset.yaml, kvs3-vllm-live@.service) use this rootfs probe.
- **影响**：60s watchdog misses hung vLLM; readiness true before deep probe; tier always unknown; stop aborts in-flight requests.
- **建议修复**：Delegate probe/drain to Python modules or port full truth table; populate tier_ready/deep_ok or query metrics; implement drain wait loop.
- **初检方式**：Fake HTTP health 200 plus generate timeout/503/startup timeout/draining state; assert 0/10/unknown and drain waits.

### C200 [CONFIRMED] [low] Rootfs and package state schemas, clocks, and env vars diverge
- **原始/归并来源**：claims B4c-C13；raw findings R15-F14
- **原始 claim**：Rootfs kvs3-serve writes started_at=time.time(), freed_bytes, and no deep_ok/last_probe/tier_ready; package serve/probe expect started_at=time.monotonic(), freed, probe fields, and different env vars (KVS3_SERVE_STATE_DIR vs FILE; package ignores env for state dir).
- **审核事实**：rootfs kvs3-serve writes freed_bytes and started_at=time.time() under KVS3_SERVE_STATE_DIR; rootfs kvs3 reads KVS3_SERVE_STATE_FILE. Package write_serve_state writes freed, started_at=time.monotonic() and deep_ok/deep_first_timeout_at/last_probe_*; serve.py/probe.py never read env for the state dir. Verified: probe_live on rootfs-shaped state with is_listening=False returns 0 (monotonic now minus epoch started_at is hugely negative).
- **更正/准确表述**：The two implementations diverge in state schema (freed_bytes vs freed, wall-clock vs monotonic started_at, missing probe fields) and env vars; on rootfs-written state the package startup timeout never expires.
- **核实证据**：rootfs kvs3-serve:23-24,107-116; rootfs kvs3:146; python/kvs3/tools/serve.py:16,133-140; python/kvs3/tools/probe.py:18,153-158
- **审核备注**：Direct probe_live run. Package probe tolerates missing probe fields via .get(); deployed path pairs rootfs writer with rootfs probe, so impact arises only when mixed.
- **影响**：Mixed implementations make startup timeout meaningless (wall-clock vs monotonic), drop probe cache fields, and make state overrides ineffective on one side.
- **建议修复**：Use one Python state writer/schema, same clock basis, all probe fields, and standardized STATE_DIR/FILE env handling; add round-trip tests.
- **初检方式**：Write rootfs-shaped state and call probe_live with is_listening=False after 1800s monotonic; assert 10 after unification.

### C201 [CONFIRMED] [low] probe_live cache is not single-flight and races on timeout state
- **原始/归并来源**：claims B4c-C15；raw findings R15-F16
- **原始 claim**：probe_live reads state/cache outside the lock and writes last_probe_at only after the deep HTTP probe; concurrent callers all launch /health_generate, and success/timeout updates can race on deep_first_timeout_at; /health timeout is not cached.
- **审核事实**：probe_live read_state()s without the lock (145), checks the 60s cache from that snapshot, runs _deep_probe (180), and only afterward update_state() writes last_probe_at/result (193). Verified: 3 concurrent callers with a 0.4s deep probe → 3 deep probes launched; a sequential pair → 1. upd() sets/clears deep_first_timeout_at without comparing probe start times, so a slow stale result can overwrite a newer one. /health TimeoutError bypasses the cache.
- **更正/准确表述**：probe_live's 60s cache is written after the deep probe rather than reserved under lock at launch, so concurrent callers each launch /health_generate and timeout/success updates can overwrite each other out of order.
- **核实证据**：python/kvs3/tools/probe.py:145-196,199-213; design delivery.md:1296-1298
- **审核备注**：Threaded direct call test. Python probe is not reachable from rootfs `kvs3 probe` in the image, limiting impact.
- **影响**：Multiple simultaneous deep probes after cache expiry; stale timeout/success overwrites cause delayed false death or missed timeout reset.
- **建议修复**：Under state lock reserve probe ownership/last_probe_at before network call; other callers reuse cached result/unknown; update timeout fields atomically.
- **初检方式**：Three concurrent probe_live calls with sleeping fake http_get; assert one deep probe per 60s; interleave ok/timeout updates.

### C202 [CONFIRMED] [low] serve.py drain CLI requires --port despite no-arg documented callers
- **原始/归并来源**：claims B4c-C16；raw findings R15-F17
- **原始 claim**：serve.py drain requires --port and never reads state.json, while K8s preStop, vllm-stop.sh, and design invoke `kvs3 drain` with no arguments.
- **审核事实**：serve.main(['drain',...]) declares --port required; drain() only marks state (draining=True, ready=False) and polls 127.0.0.1:{port}/metrics, never reading the port from state.json. Verified serve.main(['drain']) → SystemExit 2 even with state.json present. statefulset.yaml preStop runs ['kvs3','drain']; vllm-stop.sh runs `timeout 60 kvs3 drain`; design delivery.md:1280 specifies `kvs3 drain`.
- **更正/准确表述**：Package drain requires --port and ignores state.json, whereas manifest, stop script and design invoke `kvs3 drain` with no arguments.
- **核实证据**：python/kvs3/tools/serve.py:199-236; deploy/vllm/k8s/statefulset.yaml:60-63; deploy/vllm/vllm-stop.sh:9-10; delivery.md:1280
- **审核备注**：Latent: the image's `kvs3 drain` is rootfs _cmd_drain (no-arg OK). Becomes breaking only if the Python CLI replaces rootfs as EN-28 intends.
- **影响**：If Python CLI becomes image entrypoint, preStop/drain exits argparse 2 and no drain occurs.
- **建议修复**：Make --port optional, derive it from state (with --state-dir), fail clearly only if neither exists; add no-arg CLI test.
- **初检方式**：serve.main(['drain']) with state port 8123 and fake http_get reads 8123 and waits; current raises SystemExit 2.

### C203 [CONFIRMED] [medium] Hold compatibility mode is unwired and bypasses eid validation
- **原始/归并来源**：claims B4c-C17；raw findings R15-F18
- **原始 claim**：Rootfs kvs3 hold never writes /run/kvs3-serve/hold, yet Dockerfile/entrypoint default to hold; rootfs kvs3-serve rejects missing KVS3_ENGINE_ID instead of hold compat; package hold branch keeps any invalid nonempty eid and still locks/sweeps.
- **审核事实**：Rootfs _cmd_hold never writes /run/kvs3-serve/hold; Dockerfile CMD ['hold'] and the entrypoint default to hold (unchanged since the initial commit), while EN-28 item 7 (delivery.md:1302) says default becomes serve and hold writes a marker. Rootfs kvs3-serve returns 78 for missing KVS3_ENGINE_ID with no compat branch (README:122 docker exec ... kvs3 serve omits it). Package prepare_serve with the marker keeps an invalid nonempty eid: verified 'bad id!' → code 0 and lock 'kvs3-bad id!.lock' created.
- **更正/准确表述**：Hold marker is never written though Dockerfile/entrypoint default to hold; rootfs kvs3-serve has no hold compat branch (78), and the package hold branch skips validation for invalid nonempty eids and still locks/sweeps.
- **核实证据**：rootfs kvs3:108-143,250-251; Dockerfile:97-98; kvs3-entrypoint:3-4; rootfs kvs3-serve:127-129; python/kvs3/tools/serve.py:149-157; delivery.md:1302
- **审核备注**：Ran prepare_serve with hold marker: eid='bad id!' → 0 with lock created; eid='' → 0 with random eid.
- **影响**：Default container idles in hold; legacy hold+serve fails 78; invalid eid bypasses validation for lock paths and cleanup is not skipped.
- **建议修复**：Implement hold marker write/read and compat branch (warn, random valid eid, skip cleanup); always validate eid; default command serve.
- **初检方式**：Test hold creates marker/default serve; test hold marker plus invalid eid replaced/rejected with no sweep.

### C204 [CONFIRMED] [low] describe.py keyspace asset missing from shipped image
- **原始/归并来源**：claims B4c-C18；raw findings R15-F19
- **原始 claim**：describe.py resolves DEFAULT_KEYSPACE via find_repo_root('ci/keyspace.toml'), but the image installs only the wheel and copies no ci/keyspace.toml/schema, so ROOT=/opt/kvs3 and /opt/kvs3/ci/keyspace.toml is absent.
- **审核事实**：describe.py resolves DEFAULT_KEYSPACE via find_repo_root('ci/keyspace.toml'), whose fallback is module parents[2]. Dockerfile copies only rootfs scripts, deploy/vllm/*.json, fixtures, assert_image.sh, kvs3_doctor.py and the maturin wheel (python-source only); no ci/keyspace.toml and no KVS3_REPO_ROOT/KVS3_ROOT env. Simulated image layout (package under <root>/site, cwd elsewhere): `python -m kvs3.tools.describe` → 'No such file or directory: <root>/ci/keyspace.toml', exit 2.
- **更正/准确表述**：The shipped image lacks ci/keyspace.toml, so python -m kvs3.tools.describe resolves a nonexistent /opt/kvs3/ci/keyspace.toml and exits 2.
- **核实证据**：python/kvs3/tools/describe.py:14-15,91-100; python/kvs3/_paths.py:14-31; deploy/docker/Dockerfile:44-51,69,80-94; deploy/docker/scripts/build-artifacts.sh:83-85
- **审核备注**：Simulated copy under /tmp/opencode/f14/site. Works from the repo root (CI), and nothing in-image depends on it, hence low.
- **影响**：python -m kvs3.tools.describe exits 2 in the shipped container despite EN-25/EN-13 referencing it as the self-description source.
- **建议修复**：Bundle ci/keyspace.toml as package resource or copy it to a fixed image path; resolve package data when repo root unavailable.
- **初检方式**：From a directory without ci/keyspace.toml and wheel installed under /opt/kvs3/site, run the module; assert 0 JSON.

### C205 [PARTIAL] [low] CLI integration lacks cli.py, doctor.py, console script, and rootfs commands
- **原始/归并来源**：claims B4c-C19；raw findings R15-F20
- **原始 claim**：pyproject lacks [project.scripts] kvs3 entrypoint and cli.py/doctor.py modules; rootfs kvs3 command table omits logs/describe/issue_token and doctor falls back to a script, violating EN-13/22/25 CLI integration.
- **审核事实**：pyproject.toml has no [project.scripts]; python/kvs3/tools has no cli.py or doctor.py. Rootfs kvs3 dispatch omits logs/describe/issue_token (unknown command → exit 2); doctor tries importing kvs3.tools.doctor then execs /opt/kvs3/scripts/kvs3_doctor.py (Dockerfile:51). But EN-25 specifies only `python -m kvs3.tools.describe` (no CLI entry), issue_token is not documented anywhere, and ops-runbook.md:21-22 explicitly acknowledges the interim script.
- **更正/准确表述**：pyproject lacks [project.scripts] and kvs3.tools.cli/doctor modules, so EN-13 (cli registry, console script, rootfs forwarding to cli) and EN-22 (`kvs3 logs`) are unmet; rootfs `kvs3` returns 2 for logs, while doctor works in-image only via a documented script fallback.
- **核实证据**：pyproject.toml:5-38; python/kvs3/tools/ listing; deploy/docker/rootfs/usr/local/bin/kvs3:218-264 (232-247); Dockerfile:51; docs/ops-runbook.md:21-22; delivery.md:796,1129
- **审核备注**：EN-25 (delivery.md:1129) names only `python -m kvs3.tools.describe`; issue_token appears in no docs. `python3 -m kvs3.tools.logs` works in image via PYTHONPATH.
- **影响**：Documented kvs3 logs/describe/issue_token unavailable in image (exit 2); wheel-only kvs3 doctor unavailable.
- **建议修复**：Add cli delayed-dispatch and doctor module, register [project.scripts], update rootfs command table, add contract tests.
- **初检方式**：Wheel-only venv: kvs3 doctor/logs/describe --help return 0; current fails/absent.

### C206 [CONFIRMED] [medium] Doctor and supervision tests are false-green for real paths
- **原始/归并来源**：claims B4c-C20；raw findings R15-F21
- **原始 claim**：Test suite is false-green: test_doctor uses synthetic SimpleNamespace contexts and never RealContext/sign/parser/_collect_host/main; test_en28_supervision checks literal strings and injects tier_ready; test_r53_tools uses fake http_get and skips injection/concurrency.
- **审核事实**：test_doctor.py only calls doctor.run/render with SimpleNamespace contexts and compares CHECKS ids; no test references RealContext, _s3_sign, build_parser, _collect_host or main (grep: only test_doctor.py mentions kvs3_doctor). test_en28_supervision asserts substrings in unit/manifest files and injects tier_ready (line 83) so tier passes. test_r53_tools uses a fake http_get sequentially; prepare_serve tests assert only --port, with no hold-marker or concurrency case. RealContext never sets read_latency_p99_ms/read_throughput.
- **更正/准确表述**：Doctor/supervision tests exercise only synthetic contexts, substring presence and sequential fakes, leaving RealContext collection, argv injection, rootfs probe/drain semantics and concurrency untested.
- **核实证据**：tests/contract/test_doctor.py:18-53,56-77,95-99; tests/contract/test_en28_supervision.py:17-49,71-85; tests/unit/test_r53_tools.py:45-61,64-161; scripts/kvs3_doctor.py:420-421
- **审核备注**：pytest not installed locally; verified by reading tests and by direct behavioral runs (C196, C198-C210) that these tests do not cover.
- **影响**：All doctor false FAIL/SKIP bugs, missing engine_id injection, rootfs probe/drain mismatch, and image asset failures pass CI.
- **建议修复**：Add RealContext tests with fake S3/kvcat server (signature path, conditional order, readyz, permits, madvise), argv injection assertions, and probe/drain concurrency/CLI tests.
- **初检方式**：Run proposed tests on current code; each fails on specific bugs; pass after fixes.

### C207 [CONFIRMED] [low] describe.py returns 2 for bad keyspace config despite advertising 78
- **原始/归并来源**：claims B4c-C21；raw findings R15-F22
- **原始 claim**：describe.main returns 2 on keyspace OSError/ValueError/TOML decode errors despite its EXIT_CODES map advertising bad_config=78 and delivery's config-parse exit table; the test encodes 2.
- **审核事实**：describe.main catches (OSError, ValueError, tomllib.TOMLDecodeError) and returns 2, while EXIT_CODES (also emitted in describe() output as exit_codes) advertises bad_config=78, and delivery.md:51 defines 78 for config errors (TOML/JSON). EXIT_CODES lacks the delivery table's 3/4 codes. test_r53_tools.py:182-183 asserts a missing keyspace → 2.
- **更正/准确表述**：describe.main returns 2 (usage) for keyspace config errors despite advertising bad_config=78; test encodes the 2.
- **核实证据**：python/kvs3/tools/describe.py:17-24,91-100; delivery.md:46-51; tests/unit/test_r53_tools.py:182-183
- **审核备注**：Code reading; exit 2 also observed in the simulated image run.
- **影响**：Scripts misclassify bad keyspace config as usage error instead of config error; EXIT_CODES also omits delivery 3/4 codes.
- **建议修复**：Return EXIT_CODES['bad_config'] (78) for keyspace parse/OSError and align EXIT_CODES with delivery table; update test.
- **初检方式**：Call describe.main with nonexistent/invalid TOML; assert 78 after fix.

### C208 [CONFIRMED] [low] logs.py main return conditional is dead code and always 0
- **原始/归并来源**：claims B4c-C22；raw findings R15-F23
- **原始 claim**：logs.main ends with `return 0 if count or (args.req is None and args.event is None) else 0`, identical branches, so no-match invocations always exit 0 and the dead conditional signals an unfinished contract.
- **审核事实**：logs.main line 55: `return 0 if count or (args.req is None and args.event is None) else 0` — both branches return 0, so a filter matching nothing exits 0. The only main() test (test_r53_tools.py:255-257) uses a matching --req filter.
- **更正/准确表述**：logs.main's final conditional has identical branches (always 0); the no-match exit code is undefined and untested.
- **核实证据**：python/kvs3/tools/logs.py:47-55; tests/unit/test_r53_tools.py:244-257
- **审核备注**：Literal code; no documented no-match exit code found, so this is a dead/misleading conditional rather than a broken contract.
- **影响**：Intent to signal no matches (grep-like) is broken and untested.
- **建议修复**：Define/document exit codes (e.g. 0 match, 1 no match or always 0), implement and test both cases.
- **初检方式**：Call logs.main(['--event','does_not_exist'], stdin=StringIO(...)); assert intended exit code.

### C209 [CONFIRMED] [low] K8s exec probes omit timeoutSeconds for multi-second probes
- **原始/归并来源**：claims B4c-C23；raw findings R15-F24
- **原始 claim**：StatefulSet probes omit timeoutSeconds (kubelet default 1s), while rootfs probe _health uses 3s urlopen and package probe_ready can take 2s plus a 20s deep probe, so slow responses cause kubelet probe timeouts.
- **审核事实**：statefulset.yaml startup/liveness (sh -c 'kvs3 probe live; [ $? -ne 10 ]') and readiness (kvs3 probe ready) set periodSeconds/failureThreshold but no timeoutSeconds (grep count 0), so kubelet's 1s default applies. Rootfs _health uses urlopen(timeout=3); package probe_ready allows 2s /health plus a deep probe of up to deep_timeout_s+1=21s. Any /health slower than ~1s (minus exec/Python startup) fails the probe.
- **更正/准确表述**：StatefulSet exec probes omit timeoutSeconds (default 1s) while the probe scripts budget 3s (rootfs) to 21s (package) for /health and deep probes.
- **核实证据**：deploy/vllm/k8s/statefulset.yaml:46-59; deploy/docker/rootfs/usr/local/bin/kvs3:158-163; python/kvs3/tools/probe.py:229-249
- **审核备注**：Manifest uses the rootfs probe (3s budget); the 21s package case applies only if the CLI is switched. vLLM /health is normally fast, hence low.
- **影响**：Readiness may never become Ready if first deep probe exceeds 1s; healthy instances can be failed/killed during slow responses.
- **建议修复**：Set timeoutSeconds above probe worst case (e.g. 25s) or shorten probe budgets; add manifest validation test.
- **初检方式**：Simulate /health sleeping 2s with default kubelet 1s timeout; observe failure; after fix passes.

### C210 [CONFIRMED] [low] serve.prepare_serve ELOOP uncaught and --dry-run mutates state/shm
- **原始/归并来源**：claims B4c-C24；raw findings R15-F25
- **原始 claim**：acquire_engine_lock uses O_NOFOLLOW but prepare_serve catches only BlockingIOError/Busy/PermissionError, so a symlink lock triggers ELOOP traceback/exit 1; --dry-run still acquires the lock, sweeps/deletes stale shm, and writes state before printing argv.
- **审核事实**：acquire_engine_lock opens with O_NOFOLLOW; a symlink raises OSError(ELOOP=40), which is neither BlockingIOError nor PermissionError nor Busy, so prepare_serve lets it propagate — verified uncaught OSError errno 40 via prepare_serve and serve.main. Rootfs kvs3-serve:131-138 has the same gap (verified traceback, exit 1; Restart=always exempts only 78). serve.main(['serve','--dry-run']) verified to delete a stale vllm_offload_e.mmap, create kvs3-e.lock and write state.json before printing argv.
- **更正/准确表述**：Symlinked lock files raise uncaught ELOOP (traceback exit 1) in both launchers, and --dry-run performs lock, sweep and state writes.
- **核实证据**：python/kvs3/tools/serve.py:75-83,155-166,241-250; rootfs opt/kvs3/bin/kvs3-serve:131-138; deploy/vllm/kvs3-vllm@.service:22-24
- **审核备注**：Ran under /tmp/opencode/f14; a symlink in /dev/shm was created and removed for the rootfs test.
- **影响**：Symlink in world-writable /dev/shm causes uncaught restart loop (Restart=always exempts only 78); dry-run unexpectedly deletes shm and mutates state.
- **建议修复**：Catch OSError/ELOOP and return 78/75 with a clear message; make dry-run build argv without sweeping files, writing state, or lock mutation.
- **初检方式**：Symlink /dev/shm/kvs3-e.lock -> /tmp/x and run prepare_serve(eid=e); assert controlled error. Dry-run with stale file keeps it.

### C211 [CONFIRMED] [high] Shipped token/credential ownership (root:root 0600) incompatible with non-root runtime users
- **原始/归并来源**：claims B5a-C01, B3b-C19；raw findings R16-F1, R16-F4, R10-F19
- **原始 claim**：Shipped kvcat service/template and Docker/install docs instruct creating auth tokens and creds as root:root 0600, but kvcat.service runs as User=kvs3-kvcat and the image runs as UID 2000:0, so the service/image cannot read tokens or write generated config. ALSO: kvcat.toml instructs 0600 root:root token files while kvcat.service runs as User=kvs3-kvcat and read_token_file requires mode 0600; following the deploy comment makes mandatory token files unreadable at startup.
- **审核事实**：kvcat.service:8-9 runs as kvs3-kvcat; kvcat.toml:7 says tokens are "0600, root:root" and read_token_file (config.rs:599-611) demands exact 0600 then read_to_string, so a root-owned file is EACCES for the service. Dockerfile:96 is USER 2000:0 while docker/README.md:51-58 installs creds/tokens root:root 0600 (its own :171-177 says 2000:0); install-deploy.md:321 uses -o root -g root under a comment saying owner=vLLM user; config.py:784-785 rejects creds not owned by euid. EnvironmentFile= (service:10) is mandatory; kvcat.toml:57 shows the optional '-' form.
- **更正/准确表述**：Shipped kvcat.toml/install-deploy/docker-README instructions create token/cred files as root:root 0600, which the kvs3-kvcat service user and the image's UID 2000 cannot read; the python loader additionally requires creds owned by the running user. Docs are internally inconsistent (README.md:41 and docker README:171-177 state the correct ownership).
- **核实证据**：deploy/kvcat/kvcat.service:8-10; deploy/kvcat/kvcat.toml:7,9-12,57; crates/kvs3-kvcat/src/config.rs:599-611; deploy/docker/Dockerfile:96; deploy/docker/README.md:51-58,173-177; docs/install-deploy.md:161-164,320-321; python/kvs3/config.py:784-785
- **审核备注**：sed -n 599,611p crates/kvs3-kvcat/src/config.rs (mode==0600 check then read); grep -n 'root:root|root -g root|2000:0' deploy/docker/README.md shows contradictory ownership guidance.
- **影响**：Following shipped instructions gives EACCES reading token/cred files and writing /etc/kvs3/vllm-config.json; kvcat exits 2 and restarts forever, and configure generate/vLLM startup fail. | Default install fails startup with Permission denied and Restart=always loops; credential-less configs still require env file.
- **建议修复**：Create token/cred files owned by runtime user (kvs3-kvcat or 2000:0) mode 0600, kvcat.toml 0640 root:kvs3-kvcat, fix README/install-deploy ownership, and add non-root read smoke tests. | Chown token files to kvs3-kvcat or accept group mode consistently, mark EnvironmentFile optional or required in docs, add install smoke test.
- **初检方式**：Run kvcat --check-config as kvs3-kvcat with root-owned 0600 token, or docker run --user 2000:0 cat creds; expect Permission denied. | Run unit user against generated 0600 root:root file fails; chown kvs3-kvcat succeeds.
- **归并原因**：Same root:root 0600 token ownership unreadable by non-root runtime users.

### C212 [PARTIAL] [high] vLLM watchdog and stop scripts invoke host kvs3 against container-private state; drain/port args broken
- **原始/归并来源**：claims B5a-C02, B4c-C14；raw findings R16-F2, R15-F15
- **原始 claim**：kvs3-vllm-live@.service and vllm-stop.sh run host /usr/local/bin/kvs3 against container-private state under --tmpfs /run/kvs3-serve; the host CLI/state are absent and Python kvs3 drain also requires --port, which vllm-stop.sh omits. ALSO: The service mounts /run/kvs3-serve as container tmpfs, but host systemd liveness timer and vllm-stop.sh run host /usr/local/bin/kvs3 probe/drain, so they cannot see container state.json (and host kvs3 may be absent).
- **审核事实**：kvs3-vllm@.service:15 mounts /run/kvs3-serve as container-private tmpfs. kvs3-vllm-live@.service:7 runs host /usr/local/bin/kvs3 probe live; with no host state.json the rootfs CLI returns 3 (never 10), so docker kill never fires. vllm-stop.sh:9-10 silently skips drain when host kvs3 is absent; nothing installs the CLI on the host (Dockerfile:44 is image-only; no install doc for /usr/local/bin/kvs3 or /usr/local/lib/kvs3/vllm-stop.sh). The --port detail is wrong for the invoked binary: rootfs CLI _cmd_drain takes no --port; only python kvs3.tools.serve drain (serve.py:230-231) requires it.
- **更正/准确表述**：Host watchdog and stop scripts invoke host kvs3 against container-private /run/kvs3-serve state (and the CLI is not installed on the host), so probe never returns 10 and drain never runs. The --port requirement applies only to `python -m kvs3.tools.serve drain`, not to the `kvs3 drain` wrapper.
- **核实证据**：deploy/vllm/kvs3-vllm@.service:15,19; deploy/vllm/kvs3-vllm-live@.service:7; deploy/vllm/vllm-stop.sh:6-12; deploy/docker/rootfs/usr/local/bin/kvs3:146-173,201-214; python/kvs3/tools/serve.py:228-234; tests/contract/test_en28_supervision.py:33-37
- **审核备注**：KVS3_SERVE_STATE_FILE=/nonexistent python3 deploy/docker/rootfs/usr/local/bin/kvs3 probe live -> rc 3 (test_en28_supervision.py:76 asserts this). grep for host install of /usr/local/bin/kvs3 finds none.
- **影响**：Wedged vLLM instances are never killed/restarted, and stop never drains requests or clears readiness before docker stop/SIGTERM. | Watchdog never gets 10 for hung instance and never kills; stop drain silently no-ops; tests only check literal strings.
- **建议修复**：Run probe and drain inside the container via docker exec (or share state dir), make vllm-stop.sh handle missing container, align drain argparse, and test with fake docker. | Run probes/drain inside container via docker exec, or bind-mount shared state; add state-visibility test.
- **初检方式**：Run vllm-stop.sh with stub docker and no host kvs3; observe no drain; run drain without --port; exits 2. | Check host /run/kvs3-serve/state.json absent with running container; after fix docker exec sees state and returns 10 for hung fixture.
- **归并原因**：Same host probe/stop scripts access container-private state instead of container state.

### C213 [CONFIRMED] [high] iam-init --rotate leaves old access-key users active
- **原始/归并来源**：claims B5a-C04；raw findings R16-F5
- **原始 claim**：iam-init.sh --rotate generates new INSTANCE_AK/KVCAT_AK keys, writes new creds, and creates/policies only new users; it never disables or deletes the previous access-key users.
- **审核事实**：--rotate sets ROTATE=1 (line 58), so old creds are not read (:279-284); new access keys get a random suffix (:286-293), creds files are overwritten (:295-296), then only add-user/set-user-or-group-policy for the new keys run (:364-371). No delete-user, set-user-status or list-users call exists anywhere in the script; old users remain enabled with their policies.
- **更正/准确表述**：iam-init.sh --rotate creates new access-key users and never disables or deletes the previous ones, so retired keys stay active after rotation.
- **核实证据**：deploy/rustfs/iam-init.sh:58,279-296,348-371
- **审核备注**：grep -n 'delete-user|remove-user|disable|set-user-status|list-users' deploy/rustfs/iam-init.sh -> no matches. Only test is tests/contract/test_deploy_contract.py:139 asserting the flag string exists.
- **影响**：Retired or compromised access keys remain enabled with full least-privilege platform access after rotation.
- **建议修复**：Rotate secret on same accessKey or disable/delete old users after new account/policy succeeds; test old key 403, new key 200 on RustFS 1.1.0.
- **初检方式**：Run iam-init.sh --rotate against RustFS fixture and request with old keys; current script still authorizes.

### C214 [CONFIRMED] [medium] Engine probes unauthorized legacy snapshot key; LP tap/LP-07 masks the 403
- **原始/归并来源**：claims B5a-C05；raw findings R16-F6
- **原始 claim**：Engine fetch_snapshot includes fallback key kvcat-meta/{ns}/snap-latest denied by instance policy, while s3_tap treats any meta-snap-v1 403 as allowed and LP-07 requires that legacy key, masking a permanent unauthorized call.
- **审核事实**：fetch_snapshot falls back to both `kvcat-meta/{bucket}/{ns}/snap-latest` and legacy `kvcat-meta/{ns}/snap-latest` (lib.rs:2836-2839). instance-policy.json only allows the 4-segment key; iam_eval.policy_allows is False for the legacy key, True for the new one. keyspace.py:135-138 classifies both as meta-snap-v1, so s3_tap._check_allowed_403 (:697-706) whitelists the legacy 403 whenever the object is missing, and LP-07 (:738-741) requires both keys in allowed_403.
- **更正/准确表述**：Engine always issues a legacy-key snapshot request that the instance policy denies, and the LP harness/LP-07 whitelist that 403 as allowed, masking a permanently unauthorized call.
- **核实证据**：crates/kvs3-engine/src/lib.rs:2836-2839; deploy/iam/instance-policy.json:5-12; tests/support/keyspace.py:135-138; tests/real/least_privilege/s3_tap.py:697-706,548-562; tests/real/least_privilege/test_least_privilege.py:733-741
- **审核备注**：Ran policy_allows(instance-policy, GetObject, arn) with both keys: legacy False, new True; both classify meta-snap-v1.
- **影响**：S3 fallback always makes a denied legacy-key request; the harness cannot distinguish policy-denied 403 from allowed-missing-snapshot 403, hiding grant regressions.
- **建议修复**：Remove legacy fallback (or explicitly authorize/migrate), classify 403 via actual policy/iam_eval, restrict allowed-403 to new key, and have LP-07 assert legacy key denied.
- **初检方式**：Assert policy_allows(...legacy key) is False and no allowed_403 matches legacy pattern; current LP-07 requires it.

### C215 [CONFIRMED] [medium] iam-init writes new credentials before admin API calls succeed, with no rollback
- **原始/归并来源**：claims B5a-C06；raw findings R16-F7
- **原始 claim**：iam-init.sh writes new /etc/kvs3/creds.json and kvcat.env before RustFS admin user/policy calls succeed, with no backup or rollback on failure.
- **审核事实**：write_instance_creds/write_kvcat_env replace the live files (:252-272, called at :295-296) before any admin request (:364-371). admin_expect exits 78 on 404/405/501 and returns 1 otherwise; with set -euo pipefail the script aborts with the new keys already on disk. No backup/restore/trap exists (only TMP_DIR cleanup at :208). On default (non-rotate) re-runs the same keys are rewritten, so impact is limited to first run and --rotate.
- **更正/准确表述**：iam-init.sh overwrites creds.json and kvcat.env before the RustFS admin user/policy calls, with no backup or rollback on failure (material on first run and --rotate).
- **核实证据**：deploy/rustfs/iam-init.sh:5,208,252-272,295-296,326-341,364-371
- **审核备注**：grep -n 'backup|bak|restore|rollback|trap' deploy/rustfs/iam-init.sh -> only the TMP_DIR cleanup trap at :208.
- **影响**：A failed or partial admin call leaves services using keys unknown to RustFS while old keys remain active, requiring manual recovery.
- **建议修复**：Stage credentials to temp files, complete and verify admin calls, then atomically move with backups and restore on failure.
- **初检方式**：Stub admin endpoint to return 404 after creds exist; current script overwrites /etc/kvs3/creds.json despite failure.

### C216 [PARTIAL] [medium] keyspace registry and Python key mirror diverge; LP-10 under-tests cells and seg2 since is wrong
- **原始/归并来源**：claims B5a-C07；raw findings R16-F8
- **原始 claim**：tests/support/keyspace.py hardcodes a different since table and extra NO_CURRENT_CALLER exemptions than authoritative ci/keyspace.toml; LP-10 uses the Python mirror, exempting allowed cells and marking seg2/v1 since R5.1 instead of R5.5.
- **审核事实**：keyspace.py hardcodes since values that differ from ci/keyspace.toml (meta-v2-state/snap, lease, rules, meta-probe, v1-frozen: toml R5.0 vs python R5.1-R5.3). LP-10 uses the python table plus 4 NO_CURRENT_CALLER exemptions (:866-869); evaluating deploy/iam policies at HEAD shows 17 policy-allowed cells (lease, rules, meta-probe, v1-frozen, meta-v2-*) that LP-10 never requires to be observed. test_keyspace.py:52-63 compares only against iam_eval.py, not the toml. The seg2/seg-v1 'since R5.1' is in the TOML (python says R5.5, matching R5_DEV_PLAN.md:340-341); gen_iam uses toml since to grant per release.
- **更正/准确表述**：keyspace.py and ci/keyspace.toml diverge: LP-10 follows the python table and skips 17 cells the shipped policies already allow; the TOML (not python) marks seg2/seg-v1 since R5.1, so gen_iam --release R5.1+ would grant seg2 before the designed R5.5.
- **核实证据**：tests/support/keyspace.py:67-129; ci/keyspace.toml:83-153; ci/gen_iam.py:158-160; tests/real/least_privilege/test_least_privilege.py:866-869; tests/real/least_privilege/test_keyspace.py:52-63,70-73; dev-docs/review_r5/design/delivery.md:380,401
- **审核备注**：Computed policy-allowed cells via iam_eval.policy_allows over keyspace sample keys: 17 cells allowed by deploy/iam/*.json but absent from all_allowed_object_cells('R5.0'). delivery.md:380 says keyspace.py should read the toml from EN-25.
- **影响**：LP-10 misses regressions for lease/rules/meta-probe/v1-frozen/meta-v2 cells; extra exemptions hide allowed cells; future releases may grant segments earlier than R5.5.
- **建议修复**：Load ci/keyspace.toml in keyspace.py, align since values/exemptions with design, and add contract test comparing toml/Python/policies per release.
- **初检方式**：Compare families_for_release('R5.0') in Python vs gen_iam output; multiple policy families are currently absent from expected cells.

### C217 [CONFIRMED] [low] Dockerfile defaults to hold and lacks HEALTHCHECK despite EN-28 serve/probe design
- **原始/归并来源**：claims B5a-C09；raw findings R16-F10
- **原始 claim**：Dockerfile still defaults CMD to hold, entrypoint defaults to hold with no args, and image has no HEALTHCHECK despite EN-28 design requiring serve default plus probe-live HEALTHCHECK.
- **审核事实**：Dockerfile:98 is CMD ["hold"] with no HEALTHCHECK anywhere in the file; kvs3-entrypoint:3-4 defaults to hold with no args. delivery.md EN-28 states hold becomes an explicit debug mode, the default command becomes serve, and the Dockerfile change is CMD ["serve"] plus a probe-live HEALTHCHECK. No contract test pins CMD hold.
- **更正/准确表述**：Image still defaults to hold and has no HEALTHCHECK, contrary to the EN-28 design (serve default + probe-live HEALTHCHECK).
- **核实证据**：deploy/docker/Dockerfile:96-98; deploy/docker/rootfs/usr/local/bin/kvs3-entrypoint:3-4; dev-docs/review_r5/design/delivery.md:1291,1296,1302,1310
- **审核备注**：grep -n HEALTHCHECK deploy/docker/Dockerfile -> none; grep 'hold' tests/contract/*.py -> no assertion on CMD.
- **影响**：Bare docker run starts an idle hold container instead of serving, and orchestrators get no liveness healthcheck.
- **建议修复**：Set CMD to serve, add HEALTHCHECK using probe-live wrapper, keep hold explicit, and update docs/contract tests.
- **初检方式**：Inspect built image Config.Cmd/Healthcheck; currently Cmd=hold and Healthcheck=null.

### C218 [CONFIRMED] [low] migrate-owner.sh masks RustFS restart failure and aborts with service stopped
- **原始/归并来源**：claims B5a-C10；raw findings R16-F11
- **原始 claim**：migrate-owner.sh runs `systemctl start rustfs.service || true` and always echoes done/exit 0, masking restart failure; exceeding MAX_SECONDS exits 1 with rustfs still stopped.
- **审核事实**：migrate-owner.sh:26 stops rustfs with `|| true`; :46-49 exits 1 on budget overrun after the first disk was chowned, without restarting rustfs; :62 starts rustfs with `|| true`; :64 unconditionally prints done and the script exits 0. Verified with a stub systemctl whose start fails: output 'migrate-owner: done', exit=0, log shows stop then failed start.
- **更正/准确表述**：migrate-owner.sh masks a failed rustfs restart (exit 0, 'done') and leaves rustfs stopped when aborting on the time budget.
- **核实证据**：deploy/rustfs/migrate-owner.sh:26,46-49,62-64
- **审核备注**：Ran script with PATH-stub systemctl (start exits 1) on a temp disk: exit=0 and 'done' printed.
- **影响**：Operator sees success while RustFS is down, or aborted migration leaves storage offline after chowning.
- **建议修复**：Make start failure fatal with status/journal hint; start rustfs or clearly report manual restart on budget abort; test with failing systemctl stub.
- **初检方式**：Use fake systemctl failing start with DRY_RUN=0 on temp disk list; script currently echoes done and exits 0.

### C219 [CONFIRMED] [medium] Release attestation omits SBOM/image-digest evidence and verify-release checks are shallow
- **原始/归并来源**：claims B5a-C11；raw findings R16-F12, R17-F5
- **原始 claim**：attest generates SBOMs only for kvs3-kvcat and kvs3-mocks3 (no wheel), signs only SHA256SUMS (not image digest), MANIFEST lacks image digest/epoch; verify-release.sh checks only build_id presence/existence, not subject digests, and EN30-4 mocks cosign.
- **审核事实**：attest generates SBOMs only for kvs3-kvcat and kvs3-mocks3 (:161-164, none for the wheel), signs only SHA256SUMS (:181-182, no image digest; the image job records none). MANIFEST built in build-artifacts.sh:127-133 has schema/build_id/version/toolchain/files only, no image digest or epoch. verify-release.sh checks build_id presence, file hashes, 'build_id in SBOM text' and provenance build_id equality (:24-50) but no SBOM/provenance subject digests. test_en30_release.py:157-174 uses a fake cosign that only exits 0/1.
- **更正/准确表述**：Release attestation omits wheel SBOM, image-digest signing and MANIFEST digest/epoch; verify-release.sh does not validate SBOM/provenance subject digests and its test mocks cosign.
- **核实证据**：.github/workflows/release.yml:117-135,156-182; deploy/docker/scripts/build-artifacts.sh:110-134; deploy/verify-release.sh:19-52; tests/contract/test_en30_release.py:155-174; dev-docs/review_r5/design/delivery.md:487,1408-1410
- **审核备注**：Read all four files; design delivery.md:1408 requires signing SHA256SUMS and image digest, three SBOMs, MANIFEST with image digest and epoch.
- **影响**：Incomplete release evidence passes verification; KPI-67/EN-30 acceptance cannot be satisfied and broken cosign identity handling is untested.
- **建议修复**：Generate wheel SBOM, capture and sign image digest, add digest/epoch to MANIFEST, validate all SBOM/provenance subject digests in verify-release, and test cosign args/identity.
- **初检方式**：Alter subject hash or remove wheel SBOM keeping build_id; current verify succeeds; audit manifest keys against delivery.md:1409.

### C220 [CONFIRMED] [medium] Build/nightly tooling unpinned: maturin lacks hash lock, actions float, nightly-rustfs lacks permissions/locked builds
- **原始/归并来源**：claims B5a-C12, B5b-C27；raw findings R16-F13, R17-F13, R19-F10
- **原始 claim**：Artifact build scripts install maturin by version only without hash constraints, and nightly-rustfs uses floating action tags, unpinned maturin/pytest, cargo build without --locked, default checkout credentials, and no permissions block. ALSO: nightly-rustfs.yml uses tag-pinned actions, rust-toolchain@stable, unpinned maturin/pytest, and builds cargo/maturin without --locked on a self-hosted runner.
- **审核事实**：build-artifacts.sh:70-73 and ci/build_artifacts.sh:89-93 pip-install maturin==$VERSION without --require-hashes (rustup-init is hash-checked, maturin is not). nightly-rustfs.yml uses actions/checkout@v4, dtolnay/rust-toolchain@stable, setup-python@v5, upload-artifact@v4 (floating tags), pip 'maturin>=1,<2' pytest unpinned (:24), cargo build and maturin build without --locked (:25-26), no persist-credentials:false and no permissions block. All other workflows pin SHAs and declare permissions; design requires hash-constrained maturin and commit-pinned actions.
- **更正/准确表述**：Build scripts pin maturin by version only (no hash), and nightly-rustfs.yml alone uses floating action tags, unpinned maturin/pytest, unlocked cargo/maturin builds and no permissions block.
- **核实证据**：deploy/docker/scripts/build-artifacts.sh:70-73; ci/build_artifacts.sh:89-93; .github/workflows/nightly-rustfs.yml:12-26,54; ci/tool-versions.toml:8,15; dev-docs/review_r5/design/delivery.md:1375; dev-docs/review_r5/design/verification.md:148
- **审核备注**：grep -c 'permissions:' .github/workflows/*.yml -> nightly-rustfs.yml:0; grep 'uses: .*@v[0-9]|@stable' -> only nightly-rustfs.yml.
- **影响**：Builder and nightly tooling can change without repo change, undermining byte-for-byte reproducibility and supply-chain/least-privilege workflow guarantees. | Supply-chain compromise of a tag reaches runner credentials; GN-02 may test wheels with a different toolchain than CI, harming reproducibility.
- **建议修复**：Add hash-locked maturin requirements with --require-hashes, pin actions by SHA, set permissions, use persist-credentials:false and --locked builds. | Pin actions to SHAs, source pinned tool versions/rust-toolchain, install pinned maturin/pytest, add --locked.
- **初检方式**：Inspect pip/action/cargo commands; no hash or commit pinning, and grep shows nightly-rustfs missing permissions. | Read nightly-rustfs.yml:15-26; grep uses in workflows for unpinned actions finds nightly-rustfs.
- **归并原因**：Same unpinned actions/tool versions and unlocked nightly builds.

### C221 [PARTIAL] [low] bucket-init silently skips durability/etag configuration on non-JSON HTTP 200
- **原始/归并来源**：claims B5a-C13；raw findings R16-F14
- **原始 claim**：bucket-init.sh treats HTTP 200 non-JSON durability response as unsupported RustFS, warns, skips durability/etag config for all buckets, and exits 0 despite 1.1.0 requiring admin steps succeed.
- **审核事实**：detect_admin_capability treats HTTP 200 with non-JSON body as 'unsupported' with a WARN (:165-173); the bucket loop then skips durability/etag for every bucket (:207-212) and the script exits 0 (:217). However this exact behavior (404/405/501 or non-JSON -> WARN, skip, exit 0) is documented as intended RustFS 1.0.7 compatibility in docs/migration-r3.md:53-55; deploy/README.md:40 states 1.1.0 requires the admin steps to succeed. Residual issue: auto-detection cannot distinguish old RustFS from a proxy/HTML 200, so on 1.1.0 it can false-green.
- **更正/准确表述**：bucket-init.sh intentionally (per migration-r3.md) skips durability/etag with exit 0 when the admin durability GET returns non-JSON 200; the auto-detect cannot distinguish a 1.0.x server from a misrouted 200 response on 1.1.0, which conflicts with README's '1.1.0 requires admin steps'.
- **核实证据**：deploy/rustfs/bucket-init.sh:158-184,207-212,217; docs/migration-r3.md:49-55; deploy/README.md:40
- **审核备注**：Behavior is documented as intentional compat; not an undocumented defect. Downgraded to low.
- **影响**：A proxy/HTML response or broken admin route silently leaves buckets on default durability/etag while the script reports success.
- **建议修复**：Only skip on explicit 404/405/501 or 1.0.x detection; fail on 200 non-JSON unless compat env set; add curl-stub test.
- **初检方式**：Stub curl returning 200 text/html for durability route; bucket-init exits 0 with WARN and no admin PUT/GET.

### C222 [CONFIRMED] [high] Release publish job has no checkout step and calls missing deploy/verify-release.sh
- **原始/归并来源**：claims B5a-C14；raw findings R17-F1
- **原始 claim**：release.yml publish job has no actions/checkout but runs deploy/verify-release.sh release; the downloaded release-signed artifact contains only release/ tree and not the script.
- **审核事实**：The publish job (:189-216) has no actions/checkout step; its only artifact is release-signed downloaded into ./release (:196-199), which attest uploads from the `release` directory only (:183-187). It then runs deploy/verify-release.sh release (:204), a path that does not exist in the downloaded tree, so the step fails before any gh release call.
- **更正/准确表述**：release.yml publish job runs deploy/verify-release.sh without checking out the repository, so publish always fails with 'No such file or directory'.
- **核实证据**：.github/workflows/release.yml:183-187,189-204
- **审核备注**：Read release.yml; no 'uses: actions/checkout' between lines 189-216.
- **影响**：Publish always fails before upload with No such file or directory; no tag release can ever be published.
- **建议修复**：Add pinned actions/checkout with persist-credentials:false in publish (or ship script in signed artifact) before verify.
- **初检方式**：Inspect publish steps or simulate ls deploy/verify-release.sh after download-artifact; script absent.

### C223 [CONFIRMED] [high] cosign is never installed in release attest/publish jobs
- **原始/归并来源**：claims B5a-C15；raw findings R17-F2
- **原始 claim**：attest and publish steps abort if `command -v cosign` fails, but no workflow installs cosign and the ubuntu-24.04 runner image does not include it.
- **审核事实**：attest (:177-182) and publish (:200-204) abort if `command -v cosign` fails; verify-release.sh:12 also requires cosign. No workflow or composite action installs cosign (only references are the two checks and sign/verify calls). The actions/runner-images Ubuntu2404-Readme.md installed-software list contains no cosign/sigstore.
- **更正/准确表述**：cosign is never installed in the release attest/publish jobs and is absent from the ubuntu-24.04 runner image, so signing and verification always fail.
- **核实证据**：.github/workflows/release.yml:177-182,200-204; deploy/verify-release.sh:12; .github/actions/setup (no cosign)
- **审核备注**：grep -rn cosign .github/ -> only release.yml:180-181,203; fetched https://raw.githubusercontent.com/actions/runner-images/main/images/ubuntu/Ubuntu2404-Readme.md: /cosign/i no match.
- **影响**：Release signing and verification fail on standard hosted runners, blocking every release.
- **建议修复**：Install pinned hash-verified cosign or pinned sigstore/cosign-installer in attest and publish; document tool setup.
- **初检方式**：Check command -v cosign on ubuntu-24.04 image or dry-run release workflow; attest fails at signing.

### C224 [CONFIRMED] [high] Release artifacts uploaded via upload-artifact lose executable bits
- **原始/归并来源**：claims B5a-C16；raw findings R17-F3
- **原始 claim**：release.yml uploads out-a/out-b trees with upload-artifact default archive mode, which strips executable bits (0644), but downstream build-image.sh and verify-release.sh require and execute bin/kvcat and bin/mocks3.
- **审核事实**：build-a/build-b upload out-a/out-b with upload-artifact@v7.0.1 in default (zipped) mode (:67-71, :86-90); the v7 README (Permission Loss, line 464) states files are restored 0644 after download. The image job downloads them (:125-128) and build-image.sh --prebuilt dies at `[ -x "$KVCAT" ]` (:157-158); verify-release.sh:53 executes ./bin/kvcat. No step tars/chmods after download.
- **更正/准确表述**：Release artifacts pass through zipped upload-artifact, stripping executable bits, so build-image.sh -x checks and verify-release.sh's ./bin/kvcat fail on downloaded trees.
- **核实证据**：.github/workflows/release.yml:67-71,86-90,125-135,152-155; deploy/docker/build-image.sh:151-158,229-234; deploy/verify-release.sh:53
- **审核备注**：Fetched actions/upload-artifact v7 README: 'File permissions are not maintained during zipped artifact upload... all files will have 644'. ci/check_prebuilt.py does not restore modes.
- **影响**：Image job fails executable checks after download, and release verification cannot execute kvcat even if the image built.
- **建议修复**：Upload tar with archive:false/bundle preserving modes and extract, or chmod +x expected binaries after download; add roundtrip CI check.
- **初检方式**：Upload/download two 0755 files and inspect modes; run build-image.sh --prebuilt on downloaded tree; expect -x failure.

### C225 [PARTIAL] [high] Publish glob skips nested release assets and publishes without draft/readback verification
- **原始/归并来源**：claims B5a-C17；raw findings R17-F4
- **原始 claim**：publish runs `gh release create "$TAG" release/*`, expanding to top-level directories bin/wheel/config/sbom rather than nested files; readback skips non-regular entries; release is created immediately instead of draft-then-verify.
- **审核事实**：`gh release create "$TAG" release/*` expands the shell glob non-recursively: verified with a stub gh that bin/, config/, sbom/, wheel/ directories are passed and nested files (bin/kvcat, wheel, sbom/*.json) are never enumerated; gh's AssetsFromArgs stats directories without filtering and upload fails reading them. The readback loop skips non-regular entries (:213-214). However current gh (runner has 2.106.0) creates a draft while uploading and deletes it on upload failure (cli/cli create.go:500-565), so 'created immediately instead of draft' is inaccurate; still, the workflow's hash readback runs only after gh has already published, contrary to delivery.md:1406.
- **更正/准确表述**：publish passes top-level directories to gh and never uploads nested assets, so the step fails (gh cleans up its draft); the workflow's readback skips directories and occurs after publication rather than before.
- **核实证据**：.github/workflows/release.yml:205-216 (:211,:213-214); dev-docs/review_r5/design/delivery.md:1406; cli/cli pkg/cmd/release/create/create.go:500-565, pkg/cmd/release/shared/upload.go:36-70
- **审核备注**：Simulated `gh release create v1.0.0 release/*` with stub gh: args included release/bin, release/config, release/sbom, release/wheel. Verified gh source for draft-while-uploading.
- **影响**：Release fails on directory arguments or publishes incomplete assets without all-asset hash readback, potentially leaving failed public releases.
- **建议修复**：Enumerate regular files recursively or upload explicitly; create draft, upload, read back/compare every hash, then publish; align notes.
- **初检方式**：Dry-run publish on temp release tree; nested files absent from asset list and readback incomplete.

### C226 [CONFIRMED] [medium] fetch_artifacts --baseline does not bind artifact to requested commit and fails open on hash file
- **原始/归并来源**：claims B5a-C18；raw findings R17-F6
- **原始 claim**：fetch_artifacts.sh --baseline leaves BUILD_ID empty and sets it from MANIFEST after extraction, so expected_build never matches requested baseline commit; ARTIFACTS.toml is optional and its hash checked only when wanted keys exist.
- **审核事实**：fetch_artifacts.sh --baseline (L51-58) downloads ARTIFACTS.toml only if the release lists it; hash check (L78-93) runs only if the file exists and only fails when a sha256 key was found. BUILD_ID stays empty and is taken from MANIFEST.json (L103-110), so L115-121 compares MANIFEST with itself, never with the requested commit.
- **更正/准确表述**：Baseline fetch never binds the tarball to the requested commit (or to ARTIFACTS.toml build_id); ARTIFACTS.toml and its tarball_sha256 are optional.
- **核实证据**：ci/fetch_artifacts.sh:50-58,78-93,103-110,115-121,165-166; baseline.yml:71-81 (publisher does check MANIFEST build_id==REF and always uploads ARTIFACTS.toml)
- **审核备注**：Mocked gh: tar with MANIFEST build_id=deadbeef…, no ARTIFACTS.toml, --baseline 0123456789ab → exit 0, KVS3_BUILD_ID=deadbeef…. Severity reduced: no workflow calls --baseline (only manual), publisher verifies build_id.
- **影响**：Baseline artifacts from wrong/stale commits or with missing/tampered ARTIFACTS.toml are accepted; ABBA/red comparisons can run against wrong baseline.
- **建议修复**：Require ARTIFACTS.toml and matching tarball_sha256; require MANIFEST build_id match requested baseline commit before use; fail closed if absent.
- **初检方式**：Create baseline asset with mismatched MANIFEST build_id or missing ARTIFACTS.toml and run fetch_artifacts.sh --baseline; current code accepts.

### C227 [CONFIRMED] [medium] Nightly contract/RustFS suites lack gate.py manifests and invocation
- **原始/归并来源**：claims B5a-C19, B5b-C24；raw findings R17-F7, R19-F7
- **原始 claim**：nightly-contract.yml and nightly-rustfs.yml never run ci/gate.py --suite despite design requiring same gate verdict; ci/test-manifest has no gn01-gn05 manifests, so check_suite would fail. ALSO: No nightly workflow invokes gate.py --suite and only four PR manifests exist, so skipped, xfailed or disappeared nightly tests are never gated by manifest equality.
- **审核事实**：Only ci.yml calls gate.py (--check-config/--self-test/--needs-env). nightly-contract.yml and nightly-rustfs.yml run pytest and upload JUnit but never gate.py --suite. ci/test-manifest holds only e2e-smoke/py-integration/py-unit/rust-test; check_suite requires <suite>.txt.
- **更正/准确表述**：Nightly suites are not gated by manifest equality: no workflow invokes gate.py --suite and no gn* manifests exist.
- **核实证据**：.github/workflows/nightly-contract.yml:36-52; nightly-rustfs.yml:35-63; ci/gate.py:292-300 (check_suite), 730-735; ls ci/test-manifest (4 PR manifests); design verification.md:103
- **审核备注**：python3 ci/gate.py --suite gn01 --results <empty> → 'suite gn01: 缺清单 gn01.txt' exit 1; grep gate.py .github → only ci.yml:104,106,415. Nightly jobs still fail on pytest failures; only skip/xfail/dropped-test drift is ungated.
- **影响**：Nightly suites can drop/skip tests or carry unregistered xfails without gate manifest enforcement; GN-01/GN-02 lack promised same-verdict semantics. | Nightly green is weaker than design: strict-xfail hides failures, skipped or removed tests pass pytest exit 0, and RC-03 xfail is indistinguishable from missing.
- **建议修复**：Add gn01/gn02 (and gn03-05 when implemented) manifests, always upload JUnit, invoke gate.py --suite, use gate result in report, validate manifests in check_config. | Add ci/test-manifest/<suite>.txt per nightly suite and run gate.py --suite after pytest; upload JUnit XML.
- **初检方式**：Run `python3 ci/gate.py --suite gn01 --results <empty-dir>`; missing manifest error; grep workflows for gate.py --suite finds none. | grep for gate.py --suite in workflows is empty; ls ci/test-manifest shows no nightly manifests.
- **归并原因**：Same nightly suites bypass gate.py and lack suite manifests.

### C228 [CONFIRMED] [medium] EN-01 gate protection files CODEOWNERS and ci/ruleset-main.json absent
- **原始/归并来源**：claims B5a-C20；raw findings R17-F8
- **原始 claim**：Repository tracks no CODEOWNERS and no ci/ruleset-main.json, although EN-01 requires protecting ci/, .github/, and proof/red/ plus a checked-in code-owner ruleset; PR-checked-out gate.py/manifests can be edited by any PR.
- **审核事实**：git ls-files has no CODEOWNERS or ci/ruleset-main.json. Live branch protection on main exists (classic, not rulesets): required check 'gate', PR required, enforce_admins, no force-push/delete, but required_approving_review_count=0 and require_code_owner_reviews=false. Repo rulesets: [].
- **更正/准确表述**：CODEOWNERS and ci/ruleset-main.json are absent; main has PR+gate branch protection but no code-owner review, so a PR can modify ci/gate.py and manifests and still pass gate.
- **核实证据**：git ls-files | grep -i 'codeowners\|ruleset' → empty; gh api .../branches/main/protection (reviews count 0); design verification.md:326,360,384; verification.md:373 defers approvals until two write accounts
- **审核备注**：gh api repos/{owner}/{repo}/rulesets → []. Design :373 itself sets approval count 0 / no code-owner review for single-maintainer state, so 'high' overstated; files still missing vs design :384.
- **影响**：Unless external branch rules exist, contributor PRs can alter gate code/manifests/skip-allowlist/red index and obtain a green gate, bypassing EN-01.
- **建议修复**：Add CODEOWNERS for ci/, .github/, proof/red/ and checked-in ci/ruleset-main.json (or enforce equivalent rulesets); add existence lint check.
- **初检方式**：Run git ls-files grep codeowners|ruleset-main (empty) and inspect gh rulesets for equivalent protection.

### C229 [PARTIAL] [low] check_claims whole-file exemption hides design-cited performance claims in docs/config-reference.md
- **原始/归并来源**：claims B5a-C21, B5b-C29；raw findings R17-F9, R19-F12
- **原始 claim**：check_claims.py exempts entire docs/config-reference.md path, skipping cited performance claims at :148 and :394 that design EN-10 flags as unregistered. ALSO: check_claims.py exempts all of docs/config-reference.md and accepts any >=2-char no-claim reason, letting measured statements and the blanket handoff completion statement pass.
- **审核事实**：EXEMPT_PATHS skips all of docs/config-reference.md (L25-27,232-233), so :148 ('实测…15–24 GB/s') and :394 are unscanned. But the design itself mandates path exemption of the config table (verification.md:1005). proof/claims.toml does have a target claim 'h2d-large-block' (≥15 GB/s) referenced from model-adaptation.md:146, not from config-reference.md:148; no-claim reason needs ≥2 chars (L254); duplicate-id check exists in validate_claims (L141) but no test asserts it.
- **更正/准确表述**：Config-reference.md is exempt by design, leaving its 实测 line :148 unregistered; the h2d claim is a target registered elsewhere. no-claim reasons are only length-checked and the duplicate-id path is untested.
- **核实证据**：ci/check_claims.py:25-27,141-143,232-233,253-256; docs/config-reference.md:148,394; proof/claims.toml:87-95; docs/model-adaptation.md:146; tests/contract/test_claims.py:152-156; design verification.md:978,1005
- **审核备注**：python3 ci/check_claims.py → ok. Handoff-r5.md:3 passes even without its marker (no number/claim-word hit: 'checked' is not in CLAIM_WORD_RE). Not a checker bug per design :1005.
- **影响**：check_claims reports ok while user-facing performance numbers remain unregistered and untraceable, defeating KPI-63/GP-11 for that page. | KPI-63 no-unregistered-numbers bypassed by an exempt path and boilerplate markers; an overclaiming handoff passes GP-11.
- **建议修复**：Narrow exemption to generated blocks, register claims/markers or remove numbers, and verify check_claims detects the cited lines. | Narrow exemption to generated rows, restrict no-claim reasons, deny on completion claims, add duplicate-id test.
- **初检方式**：Inspect check_claims.py exemption and run check_claims.py; docs/config-reference.md:148,394 are skipped and unregistered. | Run check_claims.py passes with config-reference.md:148; inspect handoff line 3.
- **归并原因**：Same check_claims path/no-claim exemptions hide unregistered claims.

### C230 [CONFIRMED] [medium] EN-10 perf gate, nightly freshness and GP-09 hot-icount are not wired; hot.rs absent
- **原始/归并来源**：claims B5a-C23；raw findings R17-F11
- **原始 claim**：No workflow invokes perf_guard.py --changed-files/--statuses, nightly_freshness.py, or hot_icount.py; gate.py has no perf/patch-id logic; crates/kvs3-bench/src/bin/hot.rs is absent and nightly_perf.py --run returns 78.
- **审核事实**：Workflows only run perf_guard.py --test and nightly_perf.py --check/--run; nothing calls --changed-files/--statuses, nightly_freshness.py or hot_icount.py (only unit tests import them). gate.py has no perf/patch-id logic. crates/kvs3-bench/src/bin has benchpeer/hoststat/nullrecv, no hot.rs. nightly_perf.py --run prints 'not implemented' and returns 78.
- **更正/准确表述**：EN-10 perf-path PR gate, nightly freshness and GP-09 hot-icount are unwired; GN-03/04/05 jobs are declared scaffolding (gated by KVS3_METAL_PERF_ENABLED, exit 78).
- **核实证据**：.github/workflows/ci.yml:84-85; nightly-perf.yml:41-42,44-75; ci/nightly_perf.py:78-87; ls crates/kvs3-bench/src/bin; grep gate.py for perf → none; design verification.md:1052-1063,1071
- **审核备注**：python3 ci/nightly_perf.py --run GN-03 → exit 78. Fails loudly (no false green); gap is unimplemented design items.
- **影响**：EN-10 performance-path PR gate, nightly freshness, and GP-09 hot icount are unenforced; nightly perf cannot run.
- **建议修复**：Wire perf_guard changed-files/statuses and nightly freshness into CI, implement hot.rs and nightly_perf run, and add gate perf enforcement.
- **初检方式**：Grep workflows for scripts (only --test), list bench bin (no hot.rs), and nightly_perf.py --run returns 78.

### C231 [CONFIRMED] [low] Nightly-contract main-lane never fetches artifacts and ignores wheel install failure
- **原始/归并来源**：claims B5a-C24；raw findings R17-F12
- **原始 claim**：nightly-contract.yml main-lane job has no fetch_artifacts step, mounts repo only, ignores pip install failure with `|| true`, sets no KVS3_BIN_DIR/KVS3_ARTIFACTS_DIR, while tests/vllm_contract need built extension/binaries.
- **审核事实**：main-lane job (L117-183) only checks out and runs docker with -v $PWD:/workspace; no fetch_artifacts.sh step, no KVS3_BIN_DIR/KVS3_ARTIFACTS_DIR, no dist/wheel, and pip install of the wheel is masked with '|| true' (L142). tests/vllm_contract requires kvs3 (conftest imports kvs3.vllm_tier) and kvcat/mocks3 binaries.
- **更正/准确表述**：Advisory main-lane never fetches artifacts and masks wheel-install failure, so it runs without the built extension/binaries.
- **核实证据**：.github/workflows/nightly-contract.yml:117-143 (L142 '|| true'); contract job L24-46 for comparison; tests/vllm_contract/conftest.py:65-75; tests/support/harness.py:21-23
- **审核备注**：Job is continue-on-error advisory lane; it will report drift or use whatever kvs3 the image contains. Not a required-gate false green, hence low.
- **影响**：Main-lane tests run without required wheel/binaries/dist and may silently use wrong environment or fail; vLLM 0.35.0 contract unvalidated.
- **建议修复**：Fetch artifacts and set KVS3_BIN_DIR/KVS3_ARTIFACTS_DIR in main-lane, remove `|| true`, and assert wheel install succeeds.
- **初检方式**：Inspect nightly-contract main-lane steps; no fetch/env and pip failure masked.

### C232 [CONFIRMED] [medium] Red-proof registry trusted without archive/build-id/assertion validation
- **原始/归并来源**：claims B5a-C25；raw findings R17-F14
- **原始 claim**：ci/red.py archive never verifies build_id equals HEAD, always writes valid=true, accepts passed=true/nonnumeric actuals and exits 0; gate.py trusts any red entry without checking archive existence/assertion consistency.
- **审核事实**：red.py archive takes --build-id as given (L113; help says 'must be HEAD' but no check), always writes valid=true (L132), records pass=true or pass=null without complaint, returns 0 (L159). gate.py load_red only filters state=='red' and matches by test name; no archive existence or assert consistency check.
- **更正/准确表述**：Red archive records accept any build_id/pass state and gate trusts index.toml entries without validating archives.
- **核实证据**：ci/red.py:97,108-115,132,147,159; ci/gate.py:112-124 (load_red),129-137 (_is_registered_red),242,273-274; design verification.md:89
- **审核备注**：Ran: red.py archive --rc RC-03 --build-id deadbeef… → exit 0, valid True; --actual notanumber → exit 0, pass None (outputs written to /tmp).
- **影响**：Red-proof xfail authorizations can be invalid or unverified, allowing tests to remain permanently excused from the gate.
- **建议修复**：Enforce build_id=HEAD and failed assertion in red.py, fail on invalid inputs, validate archive existence/contents in gate.py, and add tests.
- **初检方式**：Run red.py archive with non-HEAD build-id or passed=true; current code records valid and exit 0.

### C233 [CONFIRMED] [low] Version/dependency pinning parity and pip-audit coverage gaps
- **原始/归并来源**：claims B5a-C26；raw findings R17-F15
- **原始 claim**：gate.py --check-config parity omits KVS3_NIGHTLY_VERSION and KVS3_CARGO_FUZZ_VERSION; dependency-gate hardcodes tool versions and pip-audit audits only contract/bench requirements, while ci.yml installs versions.env tools without hashes; pytest versions disagree.
- **审核事实**：gate.py --check-config mapping (15 keys) omits KVS3_NIGHTLY_VERSION/nightly and KVS3_CARGO_FUZZ_VERSION/cargo_fuzz. dependency-gate.yml hardcodes cargo-deny 0.19.4 and pip-audit 2.9.0 and audits only requirements-contract/bench. ci.yml pip-installs ruff/mypy/pytest/pytest-cov/numpy by version without hashes. pytest is 9.1.1 in requirements-contract.txt vs 9.2.0 in versions.env.
- **更正/准确表述**：Parity check skips two version keys; pip-audit covers only two requirement files; CI tools installed without hashes; contract-image pytest pin differs from versions.env.
- **核实证据**：ci/gate.py:405-420; ci/versions.env:12,15-16; ci/tool-versions.toml:13,16-17; .github/workflows/dependency-gate.yml:43,58,62-65; ci.yml:42,225,233; ci/requirements-contract.txt:3
- **审核备注**：All versions currently consistent between versions.env and tool-versions.toml; the pytest difference is in the vLLM image env. Hygiene-level impact.
- **影响**：Version drift and unaudited/hashless CI tools go undetected, weakening pinning parity and dependency-gate coverage.
- **建议修复**：Include all versions in parity check, reference tool-versions from dependency-gate, audit all installed requirement sets, and align pytest versions.
- **初检方式**：Compare gate.py mapping to versions files; inspect dependency-gate pip-audit scope and pytest pins; mismatches present.

### C234 [PARTIAL] [low] fuzz/Cargo.lock is stale; fuzz builds and --locked metadata checks fail or run unlocked
- **原始/归并来源**：claims B5a-C27；raw findings R17-F16
- **原始 claim**：fuzz/Cargo.lock is stale: cargo metadata --locked --manifest-path fuzz/Cargo.toml exits 101, and lock lists omit current kvs3-common/kvs3-kvcat root dependencies; fuzz CI/nightly commands run without --locked.
- **审核事实**：cargo metadata --locked --manifest-path fuzz/Cargo.toml exits 101 (lock needs update). Lock's root-dependency lists are stale: kvs3-common lacks futures; kvs3-kvcat lacks crc32fast, hmac, sha2. However futures, crc32fast, hmac, sha2, http-body-util and tower all exist as packages in the lock (transitively); http-body-util/tower are not root deps of either crate. fuzz builds in ci.yml and nightly-robust.yml use cargo fuzz run without --locked.
- **更正/准确表述**：fuzz/Cargo.lock is stale (metadata --locked exit 101; root-dep lists miss futures for kvs3-common and crc32fast/hmac/sha2 for kvs3-kvcat) and CI/nightly fuzz builds run unlocked.
- **核实证据**：fuzz/Cargo.lock:487-536; fuzz/Cargo.toml:10-15; .github/workflows/ci.yml:396-397; nightly-robust.yml:94-95; crates/kvs3-common/Cargo.toml, crates/kvs3-kvcat/Cargo.toml
- **审核备注**：cargo metadata --locked --offline → exit 101. Compared manifest deps to lock dep lists with a script. Fuzz smoke only, hence low.
- **影响**：Locked fuzz builds fail or use an uncommitted/outdated lockfile, making fuzz builds non-reproducible.
- **建议修复**：Regenerate and commit fuzz/Cargo.lock, add --locked to fuzz builds in CI/nightly, and verify metadata --locked.
- **初检方式**：Run cargo metadata --locked --manifest-path fuzz/Cargo.toml; currently exits 101.

### C235 [CONFIRMED] [low] Self-test checks are vacuous/false-green (perf_guard --test, loom planted defect)
- **原始/归并来源**：claims B5a-C28；raw findings R17-F17
- **原始 claim**：perf_guard.py --test prints check result but unconditionally returns 0, so its CI validation cannot fail; nightly-robust planted-defect accepts any nonzero cargo test exit and normal loom has no test-count assertion.
- **审核事实**：perf_guard.py --test prints check(...)[0] and returns 0 unconditionally (L119-121); the sample call yields False, so CI 'validation' passes regardless. nightly-robust planted-defect step only tests rc != 0 (compile errors also pass); normal loom step has no test-count assertion, unlike miri/asan steps that grep 'test result: ok. [1-9]'.
- **更正/准确表述**：perf_guard --test, the loom planted-defect check and the normal loom run are vacuous/false-green self-tests.
- **核实证据**：ci/perf_guard.py:119-121; ci.yml:84; .github/workflows/nightly-robust.yml:17-25 vs :42,:64; tests/contract/test_claims.py:208 (check() itself is unit-tested)
- **审核备注**：check() logic is covered by test_en10_6_7_perf_guard in py-unit, so only the CLI self-test and loom assertions are vacuous.
- **影响**：Self-tests are vacuous/false-green; perf_guard regressions, compile errors, or zero-test runs pass as successful validation.
- **建议修复**：Return nonzero when perf_guard checks fail; assert expected planted-defect output/test count and nonzero actual test count in loom/miri style.
- **初检方式**：Run perf_guard.py --test with failing check; exits 0; inspect planted-defect check only tests rc.

### C236 [CONFIRMED] [low] check_prebuilt does not validate MANIFEST files map and accepts empty SHA256SUMS
- **原始/归并来源**：claims B5a-C29；raw findings R17-F18
- **原始 claim**：check_prebuilt.py verifies SHA256SUMS and manifest build_id/version but never checks MANIFEST files map; empty SHA256SUMS skips required-file membership and missing version is allowed.
- **审核事实**：check_prebuilt.py reads MANIFEST only for build_id and version; never uses a files map. With empty SHA256SUMS, entries={} so the 'not listed' check (L59-61) is skipped and no hash is verified. Missing manifest version is accepted (L33 allows None). Required binaries/wheel must still exist.
- **更正/准确表述**：Empty SHA256SUMS disables integrity verification entirely; MANIFEST files map is ignored and missing version accepted.
- **核实证据**：ci/check_prebuilt.py:30-34,35-51,52-61; deploy/docker/build-image.sh:149; .github/workflows/release.yml:134
- **审核备注**：Ran on a dir with empty SHA256SUMS, MANIFEST {build_id,files:{bin/kvcat:deadbeef}} and no version → exit 0. With a garbage hash line → sha256 mismatch + not-listed errors, exit 1.
- **影响**：Prebuilt image builds can accept bundles with missing required files or empty SHA256SUMS and missing manifest version, contrary to EN-30 rejection requirements.
- **建议修复**：Validate MANIFEST files map and require non-empty SHA256SUMS covering all required files and an explicit version; add negative tests.
- **初检方式**：Run check_prebuilt.py on prebuilt dir with empty SHA256SUMS or missing manifest version; current code passes.

### C237 [CONFIRMED] [low] mocks3 error body RequestId hardcoded to mocks3, disagrees with x-amz-request-id header
- **原始/归并来源**：claims B5b-C01；raw findings R18-F1
- **原始 claim**：Every mocks3 error XML hardcodes <RequestId>mocks3</RequestId> while middleware emits a unique x-amz-request-id, violating delivery header/body consistency.
- **审核事实**：add_request_id middleware inserts a unique id into request extensions and sets x-amz-request-id header (api.rs:51-58); the RequestId extension is never read elsewhere. error_xml always emits <RequestId>mocks3</RequestId> (rustfs_rules.rs:57), and SAMPLE_404_BODY/SAMPLE_BAD_NAME_BODY hardcode the same. Fixture recorder normalizes RequestId, so no test compares header vs body.
- **更正/准确表述**：All mocks3 error bodies hardcode RequestId 'mocks3', inconsistent with the unique x-amz-request-id header, contrary to delivery.md:792.
- **核实证据**：crates/kvs3-mocks3/src/api.rs:42-62; crates/kvs3-mocks3/src/rustfs_rules.rs:50-58,144-145; tests/mocks3/record_fixtures.py:26; design delivery.md:667,792
- **审核备注**：grep RequestId in crates → only api.rs:53,62 and rustfs_rules.rs:57,144,145. Fidelity gap; no client logic depends on body id.
- **影响**：Error bodies cannot be correlated to response headers; any test asserting equality fails, and fixtures encode the wrong id.
- **建议修复**：Pass request id into error_xml (or rewrite placeholder) and assert header/body equality in tests.
- **初检方式**：Request a missing key; compare x-amz-request-id header with body RequestId in tests/mocks3.

### C238 [CONFIRMED] [low] DeleteObjects requires s3:ListBucket before per-key s3:DeleteObject
- **原始/归并来源**：claims B5b-C02；raw findings R18-F2
- **原始 claim**：mocks3 rejects DeleteObjects with 403 unless account has s3:ListBucket, before per-key s3:DeleteObject checks, contrary to EN-12 action map and verify->authz->object order.
- **审核事实**：delete_bucket_objects_inner checks can(account,'s3:ListBucket',bucket) and returns 403 before bucket_missing and before per-key s3:DeleteObject. Design action map lists DeleteObjects → per-key s3:DeleteObject only. Both fixture policies (instance, kvcat) grant s3:ListBucket, so the suite cannot detect the extra gate.
- **更正/准确表述**：mocks3 DeleteObjects adds an undocumented bucket-level s3:ListBucket requirement ahead of per-key s3:DeleteObject.
- **核实证据**：crates/kvs3-mocks3/src/api.rs:1050-1052 (ListBucket gate), 1088-1094 (per-key); design verification.md:1209; deploy/iam/instance-policy.json, kvcat-policy.json
- **审核备注**：tests/mocks3/test_semantics.py test_delete_01..08 use INSTANCE/KVCAT creds, both with ListBucket. RustFS/S3 behavior for DeleteObject-only creds not executed here.
- **影响**：Least-privilege DeleteObject-only credentials fail on mocks3 but succeed on RustFS/S3; fixtures grant ListBucket so suite cannot catch it.
- **建议修复**：Remove bucket-level ListBucket gate; rely on bucket existence and per-key s3:DeleteObject; add semantic case.
- **初检方式**：POST ?delete= with only s3:DeleteObject policy on mocks3 and RustFS; expect 200 with Deleted.

### C239 [CONFIRMED] [low] mocks3 fault injection and stats bypassed on DELETE, multipart POST, non-first DeleteObjects keys
- **原始/归并来源**：claims B5b-C03；raw findings R18-F3
- **原始 claim**：Single-object DELETE and multipart POST skip stats guard and fault matching, and DeleteObjects evaluates DELETE rules only against the first key, so faults for other keys never fire.
- **审核事实**：stats.begin/match_rule/apply_action_delay exist only for GET, HEAD, PUT, LIST and DeleteObjects. delete_object_or_abort (single DELETE/abort) and multipart_post have none; delete_bucket_objects matches the DELETE rule only against parsed.objects.first().
- **更正/准确表述**：Single-object DELETE and multipart POST bypass stats and fault rules; DeleteObjects faults apply only to the first key.
- **核实证据**：crates/kvs3-mocks3/src/api.rs:800-828 (multipart_post), 930-984 (delete_object_or_abort), 1065-1074 (first_key); stats/match_rule sites: 460,494,583,612,648,680,1008,1070,1113,1153
- **审核备注**：grep match_rule/stats.begin in api.rs. Feature gap in a test double; affected fault tests would fail loudly rather than pass falsely.
- **影响**：DELETE/multipart fault tests cannot inject failures; faults for later batch keys are silently ignored; _mock/stats omits DELETE/POST activity.
- **建议修复**：Add stats guard and match_rule/delay/status handling to both paths; evaluate DeleteObjects faults per key and test.
- **初检方式**：Set DELETE fault and issue single DELETE; send batch whose second key matches rule; assert status, delay, stats.

### C240 [CONFIRMED] [low] mocks3 does not persist bucket metadata across --data-dir restart
- **原始/归并来源**：claims B5b-C04；raw findings R18-F4
- **原始 claim**：Persistence stores only objects; buckets are rebuilt from objects on load, so empty/strict buckets disappear after restart, and admin create-bucket skips save().
- **审核事实**：with_strict rebuilds the bucket set from snapshot.objects only (store.rs:223-232); persist::save_snapshot writes .meta.json seq and per-object files, nothing about buckets; create_bucket (api.rs:1242-1245) calls create_bucket without save(). Signed PUT bucket and remove_bucket do call save(), but save() cannot persist empty buckets anyway.
- **更正/准确表述**：Bucket set is never persisted; empty buckets vanish after restart with --data-dir under strict_buckets, regardless of save().
- **核实证据**：crates/kvs3-mocks3/src/store.rs:205-233,257-261; crates/kvs3-mocks3/src/persist.rs:38-83; crates/kvs3-mocks3/src/api.rs:1242-1245,1204-1205
- **审核备注**：Read-only inspection. Mocks3 fidelity gap affecting restart tests (would fail loudly with NoSuchBucket), hence low.
- **影响**：Strict-buckets restart before any write returns NoSuchBucket for existing buckets; lifecycle tests false-fail or hide missing persistence.
- **建议修复**：Persist an atomic bucket manifest, load in with_strict, and save on create/delete/admin create under persistence lock.
- **初检方式**：Create bucket via admin/signed PUT with strict_buckets and data_dir, restart, assert HEAD/LIST succeed and unknown bucket 404.

### C241 [CONFIRMED] [medium] mocks3 save_snapshot races concurrent mutations and shares one meta temp file
- **原始/归并来源**：claims B5b-C05；raw findings R18-F5
- **原始 claim**：MockStore::save takes no lock and snapshots separately; delete_one returns without saving while cond_lock held, and concurrent saves share .meta.tmp-<pid>, risking resurrected or deleted files.
- **审核事实**：store.rs:257-260 save() takes no persistence lock. put/put_cond call save under cond_lock, but delete_one (315-335) deletes under the lock and api.rs:979/1107 save after release; delete/reset/import_snapshot/crash_lose_last save unlocked. persist.rs:43 uses one shared .meta.tmp-<pid>. Interleaved saves can remove a just-acked PUT's file (lost on restart) or rewrite a deleted key from a stale snapshot. Object temp files are unique (TMP_SEQ).
- **更正/准确表述**：MockStore::save is unsynchronized; DELETE persists only after releasing cond_lock, so concurrent PUT/DELETE on different keys can diverge disk from memory (lost or resurrected objects on restart) and concurrent saves share one .meta.tmp-<pid>.
- **核实证据**：crates/kvs3-mocks3/src/store.rs:257-260 (save), :315-335 (delete_one), :346-350 (delete); crates/kvs3-mocks3/src/api.rs:977-979, 1097-1107; crates/kvs3-mocks3/src/persist.rs:43, 63-64, 73-82
- **审核备注**：Code reading. Reachable with two concurrent HTTP requests (PUT X + DELETE K) when --data-dir is set; mocks3-only test infrastructure.
- **影响**：Concurrent PUT/DELETE with --data-dir can diverge disk from memory, resurrect deleted objects on restart, or corrupt shared meta temp.
- **建议修复**：Add persistence mutex held over snapshot+write+cleanup, save under cond_lock, and use unique temp names.
- **初检方式**：Stress concurrent PUTs/Deletes with --data-dir, restart, compare loaded objects; run concurrent saves for errors.

### C242 [PARTIAL] [low] mocks3 LIST omits LastModified and delimiter/CommonPrefixes
- **原始/归并来源**：claims B5b-C06；raw findings R18-F6
- **原始 claim**：mocks3 LIST XML emits only Key/Size/ETag, ignores delimiter, and MemoryStore list_sync lacks options/last_modified, violating CP-13 ListOpts requirements.
- **审核事实**：list_xml emits only Key/Size/ETag (rustfs_rules.rs:68-101) and list_bucket_inner never reads delimiter (api.rs:1137-1166). MemoryStore::list sets last_modified: None (memory.rs:416-433); StoredObject has no timestamp, so kvcat WAL cleanup (snapshot.rs:413) treats every segment as expired against mocks3. However CP-13 is a planned, unlanded design item (catalog.md:1522/1545) that schedules ListOpts/common_prefixes/last_modified for mocks3; it is not an in-force requirement at HEAD.
- **更正/准确表述**：mocks3 LIST lacks LastModified and delimiter/CommonPrefixes, and MemoryStore/mocks3 carry no last_modified, so ListEntry.last_modified is None against mocks3 and kvcat's 7-day WAL retention (snapshot.rs:413) is bypassed/untestable there. CP-13 (planned, not yet landed) schedules this fix.
- **核实证据**：crates/kvs3-mocks3/src/rustfs_rules.rs:68-101; crates/kvs3-mocks3/src/api.rs:1137-1166; crates/kvs3-common/src/s3/memory.rs:166-188, 416-433; crates/kvs3-kvcat/src/snapshot.rs:405-420; dev-docs/review_r5/design/catalog.md:1522,1545
- **审核备注**：grep delimiter/CommonPrefixes/LastModified in mocks3: none. MemoryStore is used only by tests, mocks3 and loadgen. Overstated normative framing ('violating CP-13').
- **影响**：Delimiter listings lack CommonPrefixes; kvcat WAL cleanup retention relying on ListEntry.last_modified is untestable against mocks3.
- **建议修复**：Extend store objects/listing with last_modified and delimiter/token; emit CommonPrefixes and LastModified XML; add semantic cases.
- **初检方式**：List with delimiter=/ against mocks3 and RustFS; assert LastModified parsed non-None and CommonPrefixes match.

### C243 [CONFIRMED] [low] mocks3 GET/LIST clone full object bodies despite EN12-6 storage requirement
- **原始/归并来源**：claims B5b-C07；raw findings R18-F7
- **原始 claim**：MemoryStore get_sync/list_sync clone full StoredObject Vec bodies, and GET clones the body again; LIST clones every row body though only size/etag are needed.
- **审核事实**：get_sync clones the whole StoredObject (memory.rs:142-149) and the GET handler clones the body again (api.rs:518) before range slicing. list_sync clones every matching object (memory.rs:179) before truncating to max_keys, so even a max-keys=1 page copies the entire prefix; api.rs:1158-1161 then uses only len/etag. StoredObject.body is Vec<u8> (no Bytes/Arc). verification.md:1253 documents this as the HEAD baseline EN12-6 must fix.
- **更正/准确表述**：mocks3 GET copies each body twice and LIST clones all matching bodies before truncation although only size/etag are used; EN12-6's ≤64 MiB bound is not met at HEAD.
- **核实证据**：crates/kvs3-common/src/s3/memory.rs:142-149, 166-188; crates/kvs3-mocks3/src/api.rs:499, 518, 1158-1161; dev-docs/review_r5/design/verification.md:1160-1172, 1253
- **审核备注**：Code reading. Test-infrastructure performance only; fix already planned in EN12 design item ① (Bytes/Arc).
- **影响**：GET makes two full-body copies; a large LIST page allocates gigabytes transiently, risking OOM and contradicting claimed EN12-6 bound.
- **建议修复**：Use Bytes/Arc bodies and cheap handles in get/list so mocks3 streams without cloning; add memory check.
- **初检方式**：Measure RSS delta for 512 concurrent GETs and 1000-row LIST of large objects against design bound.

### C244 [CONFIRMED] [medium] RustFS fixture recorder records wrong cases and tests never consume recorded fixtures
- **原始/归并来源**：claims B5b-C08；raw findings R18-F8
- **原始 claim**：record_fixtures.py never creates the bucket or precondition object, mislabels wrong-secret signature failure as access_denied, writes to fixtures/recorded, while Rust tests assert hand-written mocks3 fixtures.
- **审核事实**：record_fixtures.py never creates --bucket nor PUTs the If-Match target, so on RustFS the not_found/precondition cases would record NoSuchBucket or 404 NoSuchKey rather than the intended bodies. The 'access_denied' case signs with 'wrong-secret' (line 56), which yields 403 SignatureDoesNotMatch. Output defaults to fixtures/recorded (line 37), which does not exist and nothing reads. rustfs_rules.rs:143-145 consts claim 'collected in T0.4/T0.5' yet carry <RequestId>mocks3</RequestId>; ms06_fidelity_fixtures (187-195) only compares each const to the same hand-written file.
- **更正/准确表述**：RustFS fixture recorder records wrong cases (no bucket/precondition object; wrong-secret mislabeled access_denied) to an unconsumed directory, and Rust fixture tests compare hand-written consts to identical hand-written files.
- **核实证据**：tests/mocks3/record_fixtures.py:37, 46-62; crates/kvs3-mocks3/src/rustfs_rules.rs:143-145, 187-195; tests/contract/test_en12_persistence.py:44-52; tests/mocks3/fixtures/README.md
- **审核备注**：ls tests/mocks3/fixtures shows no recorded/ dir; grep 'recorded' across tests/crates/ci finds only the script's own usage line.
- **影响**：Recorded RustFS path would capture incorrect statuses; current fixture tests are circular (mock output vs mock-authored file), giving false error-body confidence.
- **建议修复**：Create bucket/precondition objects, use a real low-privilege account for AccessDenied, record headers/status/body, wire tests to recorded artifacts.
- **初检方式**：Run recorder against RustFS 1.1.0; assert recorded statuses 412/403-policy/404 and contract test loads them.

### C245 [REJECTED] [low] FakeKvcat returns JSON from /snapshot while engine expects binary KVS3SNP2, making reload test false-green
- **原始/归并来源**：claims B5b-C09；raw findings R18-F9
- **原始 claim**：FakeKvcat /snapshot returns JSON, but the engine decodes KVS3SNP2 binary; the 410 reload test only checks snapshot_calls and read_ready, so it passes though decoding fails.
- **审核事实**：decode_snapshot_bytes (snapfmt.rs:154-181) explicitly falls back to JSON when the body lacks the KVS3SNP2 magic ('JSON backward compatibility', line 1). FakeKvcat returns {ns,seq,keys,filter:null,built_at_ms}, which deserializes into proto::Snapshot; fetch_snapshot's ns check passes (lib.rs:2817-2823) and apply_decoded_snapshot runs (lib.rs:1525-1546). The reload/apply path is therefore exercised. Residual weakness: the test only asserts snapshot_calls and read_ready, not the applied result.
- **更正/准确表述**：FakeKvcat's JSON snapshot is accepted via the engine's JSON fallback, so the 410 reload test does exercise snapshot decoding/apply; it merely fails to assert catalog_down_start/presence after reload (minor test-strength gap, not a decode false-green).
- **核实证据**：crates/kvs3-common/src/snapfmt.rs:1, 154-181; crates/kvs3-common/src/proto.rs:23-30; crates/kvs3-engine/src/kvcat_client.rs:776-789; crates/kvs3-engine/src/lib.rs:1525-1546, 2808-2831
- **审核备注**：Refuted by reading the decoder; raw_timeout performs no content-type check (kvcat_client.rs:703-716). No test run needed.
- **影响**：Snapshot reload/apply path is never exercised; broken decoder or content type still passes and the engine enters catalog-down state invisibly.
- **建议修复**：Make FakeKvcat serve a valid minimal KVS3SNP2 snapshot; assert catalog_down_start cleared and expected presence applied.
- **初检方式**：Serve corrupt snapshot (test must fail), then valid binary snapshot and assert known key present after reload.

### C246 [CONFIRMED] [low] benchpeer BodyStore::write_body double-advances pwrite offset on short writes
- **原始/归并来源**：claims B5b-C10；raw findings R18-F10
- **原始 claim**：write_body passes offset off + (n - left) to pwrite while also incrementing off += r, so a short pwrite writes subsequent data at a double-advanced offset and corrupts the body.
- **审核事实**：In write_body's inner loop pwrite uses offset `off + (n - left)` and then both `left -= r` and `off += r` are updated, so after a short write of r the next offset is written+2r instead of written+r. The buffer pointer is also never advanced (always buf.as_ptr()), so bytes are re-sent from the chunk start. Only triggers on a partial pwrite, which does not occur in practice for ≤64 KiB writes to a memfd.
- **更正/准确表述**：write_body double-advances the offset (and does not advance the buffer) after a short pwrite; latent because memfd writes of ≤64 KiB chunks do not return short.
- **核实证据**：crates/kvs3-bench/src/bodies.rs:118-144 (pwrite at 123-128, `left -= r`/`off += r` at 143-144); memfd_create at :30; CHUNK at :103
- **审核备注**：Code reading; no forced short-write test exists. Practically unreachable, hence low severity.
- **影响**：On partial pwrite, benchmark object has gaps or wrong bytes mismatching advertised xxh3, causing false spot-check failures.
- **建议修复**：Use a single offset variable and add a forced short-write unit test.
- **初检方式**：Force short pwrite returns; assert generated file content equals expected pattern and xxh3.

### C247 [CONFIRMED] [medium] benchpeer parse_query leaves query values percent-encoded, breaking prefix/token semantics
- **原始/归并来源**：claims B5b-C11；raw findings R18-F11
- **原始 claim**：benchpeer decodes query keys but stores values verbatim, so encoded prefix values like prefix=kv%2F... match literally instead of decoded, breaking standard S3 LIST semantics.
- **审核事实**：parse_query percent-decodes keys but keeps values verbatim (server.rs:962). S3Store builds LIST queries via build_query→uri_encode(v, true), so '/' becomes %2F (http1.rs:2702-2712; sigv4.rs:111-121,186-193). benchpeer then filters keys by the literal 'kv%2F…' string and skips the kv/ branch (server.rs:1008), returning an empty page.
- **更正/准确表述**：benchpeer parse_query leaves query values percent-encoded, so standard clients listing any '/'-containing prefix receive an empty page.
- **核实证据**：crates/kvs3-bench/src/server.rs:955-967, 997-1013; crates/kvs3-common/src/s3/http1.rs:2702-2712; crates/kvs3-common/src/s3/sigv4.rs:111-121, 186-193
- **审核备注**：Reproduced with target/debug/benchpeer: PUT a/b/c; prefix=a/b/ → 1 entry; prefix=a%2Fb%2F → empty. Note: even decoded, kv/-prefixed LIST returns empty on benchpeer (no else branch at server.rs:1008).
- **影响**：Standard clients listing prefixes containing '/' get empty or wrong pages; LIST-based audits against benchpeer silently see no keys.
- **建议修复**：Percent-decode query values per RFC3986 (document/test '+' handling) and add a decode test.
- **初检方式**：Run S3Store::list against benchpeer with prefix kv/ns/ and assert entries; unit-test parse_query encoding.

### C248 [CONFIRMED] [medium] benchpeer memory-table conditional PUT is not atomic across locks
- **原始/归并来源**：claims B5b-C12；raw findings R18-F12
- **原始 claim**：Memory-table PUT reads existing under one mutex, checks If-None-Match/If-Match, then inserts under a second lock, allowing concurrent If-None-Match:* writers both to succeed.
- **审核事实**：The memory-table PUT handler takes the memory lock to read `existing` (1142), releases it, evaluates If-None-Match/If-Match (1148-1171), then takes a second lock to insert (1188). Two concurrent If-None-Match:* PUTs can both observe None and both insert, both returning 200.
- **更正/准确表述**：benchpeer memory-table conditional PUT reads existence and inserts under separate lock acquisitions, so concurrent If-None-Match:* writers can all succeed.
- **核实证据**：crates/kvs3-bench/src/server.rs:1142, 1148-1171, 1188
- **审核备注**：Reproduced with target/debug/benchpeer: 40 rounds × 16 concurrent If-None-Match:* PUTs on fresh keys → 62×200 / 578×412 (atomic would be 40×200). benchpeer is bench-only infra; EN12-2 formally targets mocks3.
- **影响**：Violates one-winner conditional write requirement (EN12-2/AV-02); concurrent state or probe writes can both return 200, masking fencing bugs.
- **建议修复**：Hold one memory guard across existence check and insert; add concurrent conditional PUT test.
- **初检方式**：Fire 64 concurrent If-None-Match:* PUTs to same key; assert one 200 and 63 412 responses.

### C249 [CONFIRMED] [medium] benchpeer applies PUT faults after inserting memory-table object
- **原始/归并来源**：claims B5b-C13；raw findings R18-F13
- **原始 claim**：handle_memory_object inserts the MemObj and increments put stats before selecting a PUT fault action, so injected Error/Reset/Truncate still commits the object.
- **审核事实**：Memory-table PUT inserts the MemObj (1188) and counts stats (1189) before select_action("PUT") (1190-1195); send_payload then returns the injected Error/Blackhole/etc. mocks3 by contrast applies PUT faults before storing (api.rs:680-684 precedes put_cond at 721).
- **更正/准确表述**：benchpeer commits memory-table objects before selecting the PUT fault action, so an injected Error still leaves the object persisted.
- **核实证据**：crates/kvs3-bench/src/server.rs:1188-1205 (send_payload error path :651-669); crates/kvs3-mocks3/src/api.rs:680-684, 721
- **审核备注**：Reproduced: POST /_peer/rules with PUT error 503 for prefix mem/; PUT mem/x → 503; GET mem/x → 200 (object committed).
- **影响**：Clients receiving injected PUT failure see a persisted object and retry gets 412, diverging from mocks3/S3 fault semantics.
- **建议修复**：Select fault action before mutation; skip insert for Error/Reset/Blackhole unless explicit apply_then_error.
- **初检方式**：Set PUT error rule, send PUT expect 503, then GET/conditional PUT assert object absent.

### C250 [CONFIRMED] [medium] KVCat harness waits on /v1/healthz instead of /v1/readyz
- **原始/归并来源**：claims B5b-C14；raw findings R18-F14
- **原始 claim**：Harness waits only for /v1/healthz, which returns 200 unconditionally while role middleware returns 503 loading on data routes until ready; design requires waiting on /v1/readyz.
- **审核事实**：KVCat.start waits only on /v1/healthz (harness.py:322), which returns {status:ok} unconditionally (kvcat api.rs:256-258). kvcat binds before background boot (main.rs:366-378) and role_mw returns 503 'loading' for non-health routes while role is Loading (api.rs:77-88). /v1/readyz exists with real ready_status logic (api.rs:260-269; boot.rs:423) but the harness and tests/env/tier1.sh:67 ignore it.
- **更正/准确表述**：KVCat harness waits on /v1/healthz (always 200) instead of the implemented /v1/readyz, so tests may issue data/admin requests while kvcat is still Loading (503).
- **核实证据**：tests/support/harness.py:321-323; crates/kvs3-kvcat/src/api.rs:77-88, 256-269; crates/kvs3-kvcat/src/main.rs:366-378; crates/kvs3-kvcat/src/boot.rs:423-490; dev-docs/review_r5/design/catalog.md:316
- **审核备注**：Code reading. Only tests/real/least_privilege/test_least_privilege.py:113 polls readyz.
- **影响**：Tests start engines or send data requests before kvcat finishes loading, causing speed-dependent 503 loading flakes.
- **建议修复**：Wait for GET /v1/readyz == 200 in KVCat.start and add a test requiring readyz.
- **初检方式**：Delay kvcat state load; assert start blocks until readyz 200 and immediate data request cannot 503 loading.

### C251 [CONFIRMED] [medium] Semantics suite has no RustFS reset and test_list_09 assumes an empty shared bucket
- **原始/归并来源**：claims B5b-C15；raw findings R18-F15
- **原始 claim**：In rustfs mode Backend.reset() no-ops because proc is None while fixture is module-scoped; test_list_09 lists the whole bucket expecting zero keys after earlier tests wrote keys.
- **审核事实**：Backend.reset only acts when proc is set (test_semantics.py:58-62); the rustfs backend is created with proc=None (97-103) under a module-scoped fixture, so nothing is cleaned between tests. test_list_09_empty_bucket lists the whole bucket and asserts KeyCount 0 (480-482), which fails on a shared RustFS bucket after earlier tests PUT keys.
- **更正/准确表述**：In rustfs mode the semantics suite never resets state and test_list_09 assumes an empty shared bucket, making it order-dependent/failing against RustFS.
- **核实证据**：tests/mocks3/test_semantics.py:58-62, 95-103, 111-114, 480-482
- **审核备注**：Code reading; rustfs mode also requires BUCKET to pre-exist (no create_bucket path for rustfs).
- **影响**：RustFS run fails or is order-dependent on whole-bucket emptiness cases, so the two backends do not run equivalent tests.
- **建议修复**：Use unique per-test prefixes and prefix-scoped assertions, or implement RustFS cleanup.
- **初检方式**：Run semantics suite with KVS3_SEMANTICS_BACKEND=rustfs against RustFS and observe test_list_09 ordering.

### C252 [CONFIRMED] [medium] RustFS semantics suite never run in nightly and fault cases return early as passing on rustfs
- **原始/归并来源**：claims B5b-C16；raw findings R18-F16, R19-F6
- **原始 claim**：Nightly never sets KVS3_SEMANTICS_BACKEND=rustfs, no waivers.toml exists, and cond_12/cond_13 plus overload test silently return/pass on rustfs, so GN-02 RustFS parity is unverified.
- **审核事实**：grep KVS3_SEMANTICS across .github/, ci/, scripts/ returns nothing; nightly-rustfs.yml runs only tests/real/least_privilege (line 49). No waivers.toml exists. test_cond_12/13 return immediately when kind != mocks3 (305-306, 321-322) and pass without asserting; the overload test takes no `sem` fixture and always spins its own MockS3 (775+), so RustFS is never exercised for these cases.
- **更正/准确表述**：The RustFS-mode semantics suite is never invoked in CI, has no waivers file, and fault/overload cases pass vacuously (early return or mocks3-only) when the rustfs backend is selected.
- **核实证据**：tests/mocks3/test_semantics.py:97-109, 305-329, 775-783; .github/workflows/nightly-rustfs.yml:35-51
- **审核备注**：grep -rn KVS3_SEMANTICS .github ci scripts → empty; find -name waivers.toml → none. Semantics suite runs in PR CI only against mocks3 (ci.yml:308).
- **影响**：RustFS-vs-mocks3 divergences in errors/IAM/multipart/delete and overload semantics are never validated; two cases pass vacuously if run manually.
- **建议修复**：Wire RustFS backend into nightly-rustfs.yml with accounts; use pytest.skip/xfail with waivers.toml; make overload backend-aware or waive.
- **初检方式**：grep KVS3_SEMANTICS in workflows empty; run cond_12 with rustfs env and observe early return without assertion.

### C253 [CONFIRMED] [medium] loadgen audit hardcodes loadgen/loadgen credentials
- **原始/归并来源**：claims B5b-C17；raw findings R18-F17
- **原始 claim**：kvs3-loadgen audit has no credential options and signs with loadgen/loadgen, receiving 403 and exit 2 against strict mocks3 or RustFS deployments.
- **审核事实**：audit's argument parser (298-315) has no credential flags or env lookup; Credentials are hardcoded to loadgen/loadgen (327-331) and passed to S3Store (339-345). list_all returns AuditError on any non-200 status (201-205), which leads to exit code 2 (365). Any IAM-enforcing backend (strict mocks3 with accounts.json, RustFS) rejects this signature.
- **更正/准确表述**：kvs3-loadgen audit signs with hardcoded loadgen/loadgen credentials and offers no way to supply others, so it fails with 403 → exit 2 against strict mocks3 or RustFS.
- **核实证据**：crates/kvs3-loadgen/src/audit.rs:298-315, 327-331, 339-345, 201-205, 365; dev-docs/review_r5/design/delivery.md:1489
- **审核备注**：grep access_key/secret_key/env::var in crates/kvs3-loadgen: only the hardcoded pair and drive.rs build-id vars.
- **影响**：D-4 rollback audit cannot run against real deployment or strict accounts, blocking EN-07 bidirectional audit evidence.
- **建议修复**：Add credential flags/env resolution and clear 403 error; test against strict mocks3 accounts.
- **初检方式**：Run audit against strict mocks3 with accounts.json; observe 403 before fix and success with credentials.

### C254 [CONFIRMED] [medium] loadgen drive always emits valid:true with hardcoded env/artifact fields and no assertions
- **原始/归并来源**：claims B5b-C18；raw findings R18-F18
- **原始 claim**：kvs3-loadgen drive always emits valid=true, invalid=[], asserts=[], env all zeros, and default artifact_sha256 regardless of whether claims, snapshots, or traffic succeeded.
- **审核事实**：drive's result JSON hardcodes env '0000000000000000', valid:true, invalid:[] and asserts:[] (drive.rs:773-789); build_id/artifact_sha256 default to 'unknown'/zeros from env. Metrics derive from possibly empty vectors and never affect validity (e.g., snap_success 0.0 still yields valid:true). kvs3-loadgen does not use kvs3-bench hostcpu::build_fingerprint/env_id, which hoststat does use.
- **更正/准确表述**：kvs3-loadgen drive always emits valid=true with zeroed env, empty invalid/asserts, and env-defaulted build/artifact fields regardless of run outcome.
- **核实证据**：crates/kvs3-loadgen/src/drive.rs:766-790; crates/kvs3-bench/src/hostcpu.rs:397, 447; consumers ci/check_claims.py:176 and ci/ga_report.py:79 accept valid:true
- **审核备注**：Code reading; kvs3-loadgen Cargo.toml has no dependency on kvs3-bench.
- **影响**：Dead kvcat or zero-traffic run yields schema-valid valid=true evidence for gates; environment attribution and metric ratios are untrustworthy.
- **建议修复**：Populate env from hoststat fingerprint; fail/validate on zero totals or error thresholds; record errors in invalid.
- **初检方式**：Run drive with unreachable kvcat; verify current valid=true/env zeros, then new behavior invalid/non-zero exit.

### C255 [CONFIRMED] [medium] EN-24 coverage ratchet never run in CI, check_coverage skips with exit 0, Python coverage unthresholded
- **原始/归并来源**：claims B5b-C19, B5a-C22；raw findings R19-F1, R17-F10
- **原始 claim**：check_coverage.py returns 0 skipping without --report; no workflow runs cargo llvm-cov or invokes it; baselines are zero; Python --cov output is never checked. ALSO: check_features.py (GP-04) and check_coverage.py (EN-24 ratchet) exist but no workflow invokes them; rust-test runs no llvm-cov/report and py-unit emits coverage.xml without threshold; check_coverage returns 0 when --report absent.
- **审核事实**：No workflow or ci script references llvm-cov, check_coverage or check_features. rust-test runs nextest only (ci.yml:120-143); py-unit emits coverage.xml without --cov-fail-under (246-248); the lint job (61-106) invokes neither script. check_coverage.py returns 0 when --report is absent (130-133), so naive wiring would be green; coverage-baselines.toml has covered/count = 0 (6-24).
- **更正/准确表述**：EN-24 coverage ratchet (check_coverage.py, zero baselines) and GP-04 check_features.py exist but no CI job runs them; Rust coverage is never measured and Python coverage has no threshold; check_coverage exits 0 without --report.
- **核实证据**：.github/workflows/ci.yml:61-106, 120-143, 242-248; ci/check_coverage.py:130-133; ci/coverage-baselines.toml:6-24; dev-docs/review_r5/design/verification.md:1779
- **审核备注**：grep -rn 'llvm-cov|check_coverage|check_features' .github ci scripts → only self-references and unit tests; `python3 ci/check_coverage.py` prints 'skipping' and exits 0.
- **影响**：KPI-65/EN-24 unenforced: Rust coverage can regress arbitrarily and documented Python 100% branch coverage has no gate. | GP-04 feature consistency and the EN-24 coverage ratchet are never enforced in CI, and naive wiring would be false-green.
- **建议修复**：Add cargo llvm-cov and check_coverage --report in CI, error on missing report, seed baselines, enforce Python threshold. | Invoke check_features.py and check_coverage.py in CI, generate/merge coverage reports, make missing --report fail, and wire rust llvm-cov.
- **初检方式**：Run check_coverage.py (exits 0 skipping); grep workflows for llvm-cov/check_coverage returns nothing. | Grep .github for check_features/check_coverage/llvm-cov (none); run check_coverage without --report exits 0.
- **归并原因**：Same coverage gate not wired into CI and returns zero when report absent.

### C256 [CONFIRMED] [medium] EN-24 acceptance unmet in-tree: dead_code exemptions, oversized files, allowlists, no unwrap lint
- **原始/归并来源**：claims B5b-C20；raw findings R19-F2
- **原始 claim**：Crate roots still allow dead_code; four source files exceed 2500 lines under allowlist; unused-pub allowlist has 20 entries; no unwrap lint configured, while handoff claims EN-24 implemented.
- **审核事实**：All four crate roots carry `#![allow(dead_code)]`. Line counts: engine lib.rs 6928, kvcat state.rs 4083, common s3/http1.rs 2930, kvs3-mocks3 api.rs 2569; all four are in ci/file-size-allowlist.toml (expires 2027-03-31). ci/unused-pub-allowlist.toml has exactly 20 entries. No unwrap_used/expect_used anywhere (workspace.lints sets only unexpected_cfgs). check_file_size.py exits 0. Handoff line 13 lists EN-24 implemented; design EN-24 requires removing the exemptions and an empty size allowlist.
- **更正/准确表述**：Crate-level dead_code exemptions, four >2500-line files under a temporary allowlist, a 20-entry unused-pub allowlist and no unwrap/expect lint all remain at HEAD while the handoff lists EN-24 as implemented.
- **核实证据**：crates/kvs3-engine/src/lib.rs:1; crates/kvs3-kvcat/src/lib.rs:1; crates/kvs3-kvcat/src/main.rs:1; crates/kvs3-mocks3/src/main.rs:1; ci/file-size-allowlist.toml:5-22; ci/unused-pub-allowlist.toml; Cargo.toml:19-20; docs/handoff-r5.md:13; design/verification.md:1768-1800
- **审核备注**：grep unwrap_used|expect_used -> none; wc -l; grep -c '^function = ' -> 20; python3 ci/check_file_size.py -> exit 0. Path note: mocks3 files live under crates/kvs3-mocks3/.
- **影响**：Dead code and monoliths remain hidden; the handoff status is factually wrong for a P2 item.
- **建议修复**：Complete splits/removals and delete allowlists, or disclose open EN-24 items in handoff; enable unwrap_used lint.
- **初检方式**：grep allow(dead_code) roots; wc -l four files; grep unwrap_used/expect_used returns no matches.

### C257 [CONFIRMED] [medium] Handoff claims kvs3-sim and EN-20/29/33 implemented; no crate or runners exist
- **原始/归并来源**：claims B5b-C21；raw findings R19-F3
- **原始 claim**：Handoff claims a kvs3-sim dry-run harness and EN-20/29/33 implemented, but no kvs3-sim crate, soak runner/plan, or tamper runners exist; only placeholder stats and not-run tests.
- **审核事实**：Handoff line 16 claims a 'kvs3-sim dry-run harness', line 13 lists EN-29/EN-33, line 10 EN-20. No kvs3-sim crate: Cargo.toml members are common/engine/kvcat/mocks3/bench/loadgen/sync/nixl-stub; `find -iname '*sim*'` outside target is empty. tests/support/soak holds only __init__.py and stats.py (design requires run.py/plan.toml). tamper_cases.toml and fleet-r5.5.toml are status='not-run' TOML placeholders; tests only assert those statuses. No nightly-chaos workflow. Handoff lines 19-21 do disclose soak/chaos as unrun evidence, but still assert the harness exists.
- **更正/准确表述**：Handoff claims a kvs3-sim dry-run harness and EN-20/29/33 implemented, but no kvs3-sim crate, soak runner/plan or tamper runner exists; only placeholder stats and status='not-run' TOML fixtures with tests asserting the placeholders.
- **核实证据**：docs/handoff-r5.md:10,13,16,19-21; Cargo.toml:3-12; tests/support/soak/stats.py; tests/real/conditional/tamper_cases.toml:5; tests/contract/test_en33_conditional.py:16,24,31,37; tests/contract/test_en18_29_handoff.py:88-92
- **审核备注**：find . -iname '*sim*' -not -path './target/*' -> nothing; ls tests/support/soak -> stats.py only; grep kvs3-sim in source -> only a string check in test and a coverage exclusion list.
- **影响**：Readers believe KPI-66 simulation, GN-06/GN-07, CH-18 and tamper coverage exist; the contract test gives false confidence via strings.
- **建议修复**：Correct handoff to mark EN-20/29/33/kvs3-sim unimplemented or implement them; replace substring test with artifact existence.
- **初检方式**：find for *sim* returns nothing; ls tests/soak lacks plan/runner; no nightly-chaos/e2e workflows.

### C258 [CONFIRMED] [medium] Chaos Runner never evaluates scenario checks and no workflow runs chaos
- **原始/归并来源**：claims B5b-C22；raw findings R19-F4
- **原始 claim**：Runner.run records events but never reads scenario.checks; without load_fn results=[] and it returns normally, tests only dry_run and assert checks non-empty, and no workflow runs chaos.
- **审核事实**：Runner.run (runner.py:35-98) iterates scn.steps, records events, calls load_fn if provided (results=[] otherwise), runs undo/cleanup and writes the record; it never references scn.checks. The only reader of `.checks` is test_en18_29_handoff.py:24 (`assert scn.checks`). All three test invocations use dry_run=True. checks.generic_checks exists but is not wired to Runner. grep 'chaos' in .github/workflows returns nothing.
- **更正/准确表述**：Chaos Runner.run never evaluates scenario.checks; without load_fn it returns results=[] normally, tests only dry-run and assert checks non-empty, and no workflow runs chaos.
- **核实证据**：tests/support/chaos/runner.py:35-98; tests/support/chaos/scenarios.py:25,35; tests/contract/test_en18_29_handoff.py:16-31; tests/contract/test_en18_chaos.py:79-107; .github/workflows/ (no chaos job)
- **审核备注**：grep -rn '\.checks' tests/support/chaos tests/contract -> only the test assert; grep -n chaos .github/workflows/*.yml -> empty. pytest unavailable locally; verified by reading code paths.
- **影响**：EN-18/EN-29 chaos can be green with zero request/fault assertions; CH-01..CH-19 cannot fail a gate despite handoff claim.
- **建议修复**：Evaluate scn.checks with pass/fail verdicts and non-zero exit on failure; add nightly-chaos workflow or remove claim.
- **初检方式**：Run Runner without load_fn; results==[] with no failure; grep .checks only in test assert.

### C259 [CONFIRMED] [medium] EN-21 e2e matrix never executed and NIXL stub only substring-checked
- **原始/归并来源**：claims B5b-C23；raw findings R19-F5
- **原始 claim**：Pairwise matrix exists only as JSON validated against its generator; no e2e test consumes cases.json, mocks3 has no rdma_sim/x-rustfs-nixl, and NIXL stub symbols are only string-searched.
- **审核事实**：deploy/e2e/matrix/cases.json is consumed only by scripts/e2e_matrix.py (generator/--check) and tests/contract/test_en21_matrix.py. tests/e2e/ contains only test_e2e_mock_vllm.py (ROW_BYTES=64); no e2e test reads cases.json. kvs3-mocks3/src has no nixl/rdma handling. kvs3-nixl-stub exists as a workspace member, but the only cross-check is a string search (`fn {sym}(` in stub lib.rs); no test builds the stub and dlopens it via engine rdma.rs. tests/real/nixl_stub/README.md still says the stub 'is not implemented' and cites a nonexistent test_en21_nixl_fixture.py.
- **更正/准确表述**：EN-21 matrix exists only as generator-validated JSON with no executing runner; mocks3 lacks RDMA/x-rustfs-nixl simulation; the NIXL stub is never linked against the engine's dlopen path in any test, and its README is stale.
- **核实证据**：tests/contract/test_en21_matrix.py:14-28; scripts/e2e_matrix.py:124-141; tests/e2e/test_e2e_mock_vllm.py (only file); crates/kvs3-mocks3/src/ (grep nixl -> none); tests/contract/test_en18_29_handoff.py:81-85; tests/real/nixl_stub/README.md:3-6; deploy/e2e/matrix/README.md:8-10
- **审核备注**：grep -rn cases.json; grep -rni nixl crates/kvs3-mocks3/src -> none; grep LD_LIBRARY_PATH|libnixl_capi.so in tests/ci/scripts -> README only. Stub's own unit tests run under cargo test, but the engine<->stub FFI path is never executed.
- **影响**：RC-44 unaddressed: production-size e2e matrix and real NIXL RDMA FFI paths never exercised; tests/real/nixl_stub README stale.
- **建议修复**：Add matrix/long runners, mocks3 RDMA simulator, PR subset via e2e-smoke, and integration test building libnixl_capi.so.
- **初检方式**：grep cases.json finds only contract test; grep x-rustfs-nixl empty; ls mocks3 src lacks rdma_sim.

### C260 [CONFIRMED] [low] EN-19 symbol snapshot drift undetected; snapshot contains extra OffloadingConnectorStats symbol
- **原始/归并来源**：claims B5b-C25；raw findings R19-F8
- **原始 claim**：README claims nightly/main-lane compare exports, but nightly only runs pytest; main-lane swallows --compare failure via || echo SYMBOL_DIFF; snapshot has 21 symbols vs 20 in used.toml.
- **审核事实**：README lines 13-15 say nightly-contract and main-lane jobs compare exports against the snapshot. The GN-01 job (lines 36-46) only runs pytest; no --export/--compare. The main-lane job (138-140) exports and compares but `|| echo SYMBOL_DIFF > /out/main-diff.txt` swallows failure; main-diff.txt has no consumer and MAIN_STATUS reflects only pytest. export_snapshot() iterates used.toml (20 symbols); the snapshot has 21, the extra being ...offloading.metrics.OffloadingConnectorStats (imported dynamically at python/kvs3/metrics.py:345, so --write-used misses it). The only snapshot test checks 7 named symbols.
- **更正/准确表述**：Nightly never runs the symbol compare, main-lane swallows compare failure (main-diff.txt unconsumed), and the 21-symbol snapshot cannot be regenerated from the 20-symbol used.toml because OffloadingConnectorStats is imported dynamically and missing from used.toml.
- **核实证据**：tests/vllm_contract/symbols/README.md:13-15; .github/workflows/nightly-contract.yml:36-46,138-140; ci/vllm_symbols.py:209-221; tests/unit/test_r53_tools.py:276-294; python/kvs3/metrics.py:345-347
- **审核备注**：python3 json count -> 21; used.toml [[symbol]] count -> 20; grep main-diff -> writer only. Nuance: the extra symbol reflects a used.toml gap, not a fabricated entry.
- **影响**：EN-19 drift detection is not enforced; snapshot cannot be regenerated from current used.toml and main-lane diff never fails.
- **建议修复**：Run export/compare in nightly and fail on diff; consume diff output; regenerate snapshot or remove stale symbol.
- **初检方式**：grep main-diff for consumers; compare snapshot symbols with used.toml; run export_snapshot and diff.

### C261 [CONFIRMED] [medium] EN-23 monitoring gate whitelists unexported metrics and kvcat --describe advertises them
- **原始/归并来源**：claims B5b-C26；raw findings R19-F9
- **原始 claim**：SLO/alerts PromQL references kvcat metrics absent from tree; check_monitoring accepts them via pending-metrics.toml without expiry, so KPI-69 '6 SLOs computable' is false; --describe lists them.
- **审核事实**：slo.toml references kvs3_kvcat_lease_state (:75), meter_failures_total (:89), delete_audit_mismatch_total (:96,253), wal_flush_seconds_count (:187), gc_parked_keys (:194). None is exported by kvcat source: lease_state/fencing_mode/write_gate/meter_failures_total appear only in the --describe string list (main.rs:103-110); other pending names appear nowhere outside deploy/monitoring. check_monitoring.py accepts them via pending-metrics.toml entries with no expiry; load_pending only errors when a pending metric becomes exported. `python3 ci/check_monitoring.py` -> ok. EN-23 acceptance requires 6 SLOs computed from existing metrics.
- **更正/准确表述**：EN-23 gate whitelists ten unexported kvcat metrics with no expiry, so '6 SLOs computable' is unmet, and `kvcat --describe` advertises several metrics (lease_state, fencing_mode, write_gate, meter_failures_total, rules_rev, gc_deletes_total, writer_epoch, instances_active) that nothing exports.
- **核实证据**：deploy/monitoring/pending-metrics.toml:6-66; ci/check_monitoring.py:60-69,141-147; deploy/monitoring/slo.toml:75,89,96,187,194,253; crates/kvs3-kvcat/src/main.rs:103-110; tests/contract/test_monitoring.py:14-17
- **审核备注**：Per-metric grep over crates/ and python/ (non-test) -> only main.rs describe strings. check_monitoring exits 0.
- **影响**：Production alerts for pending names silently have no series; SLO computability requirement unmet; describe misreports available metrics.
- **建议修复**：Export missing metrics or fail check_monitoring (require expiry); derive --describe from actual registration and test.
- **初检方式**：Grep pending metrics in kvs3-kvcat/src returns absent; run check_monitoring.py exits 0.

### C262 [CONFIRMED] [medium] Contract tests assert absence of future proof/rollout/GA evidence, causing future false-red
- **原始/归并来源**：claims B5b-C28；raw findings R19-F11
- **原始 claim**：Tests assert no status=proven, no proof/ga DECISION.md, no proof/conditional ROLL.json, and not-built status, so they pass only while evidence is absent.
- **审核事实**：test_en18_29_handoff.py:94-95 asserts `'status = "proven"' not in claims` and no proof/ga/*/DECISION.md. test_en33_conditional.py:16,24,31 asserts conditional-matrix, fleet-r5.5.toml and tamper_cases.toml all have status=='not-run', and :37 asserts no proof/conditional/*/ROLL.json. test_en31_rollback_drills.py:79 asserts versions.toml first entry status=='not-built'. All pass because the evidence is absent; adding legitimate GA/rollout/proven evidence will fail them.
- **更正/准确表述**：Contract tests encode absence of proof/rollout/GA evidence as pass conditions, so they will go red when that evidence is legitimately produced and validate nothing about it meanwhile.
- **核实证据**：tests/contract/test_en18_29_handoff.py:88-95; tests/contract/test_en33_conditional.py:10-37; tests/contract/test_en31_rollback_drills.py:77-80; docs/handoff-r5.md:19-24
- **审核备注**：grep for 'not-run', 'not in claims', 'not list((ROOT / "proof"' across tests/contract. Handoff discloses evidence pending, so absence is expected today.
- **影响**：Publishing legitimate GA or rollout evidence turns py-integration CI red; tests reward missing evidence and validate nothing.
- **建议修复**：Replace absence assertions with conditional schema/content validation when artifacts exist, else pending check.
- **初检方式**：Create temp proof/ga DECISION.md or set a claim proven; observe listed tests fail.

### C263 [PARTIAL] [medium] R5 P1-P3 default feature flips absent; default deployment runs pre-R5 paths
- **原始/归并来源**：claims B5c-C01；raw findings R20-F1
- **原始 claim**：Python and kvcat feature registries still default to pre-R5 values (read_exec=v1, read_stop=false, admission_bw=v1, endpoint_health=observe, get_retries=0, write_partial_grant=false, hot_ready=false; snapshot_mode=exact, filter_bf16=false, state_format=v1, delete_mode=legacy, lease=off, instance_tokens=off), and deploy/vllm/*.json lack a features block, so §3.6 default flips are inactive.
- **审核事实**：Defaults confirmed: python read_exec=v1, read_stop=False, admission_bw=v1, endpoint_health=observe, get_retries=0, write_partial_grant=False, hot_ready=False; kvcat lease=off, snapshot_mode=exact, filter_bf16=false, state_format=v1, delete_mode=legacy, instance_tokens=off. deploy/vllm/*.json and deploy/kvcat/kvcat.toml have no features block. However §3.6 schedules these flips for R5.1/R5.2/R5.3 gated on KPI evidence and separate PRs; ci/features.toml declares current='R5.0' and the handoff defers hardware KPIs. One genuine deviation: §3.6/fleet.md introduce `lease` with default `warn`, code has `off`.
- **更正/准确表述**：Feature registries sit at §3.6 'introduced' (R5.0) values and deploy templates carry no features block, so default deployments run pre-flip paths; most flips are design-gated on pending KPI evidence, but `lease` defaults to `off` instead of the §3.6 introduced `warn`, and AV-03/AV-02 protections are inactive by default.
- **核实证据**：python/kvs3/features.py:103-123; crates/kvs3-kvcat/src/features.rs:81-87,98-111; ci/features.toml:2; dev-docs/review_r5/R5_DEV_PLAN.md:495-519; design/fleet.md:677; CHANGELOG.md:8-9; schema/config.json:713-717
- **审核备注**：Compared §3.6 table with both registries; all defaults match 'introduced' values except lease. CS-04 R5.2 durability flip IS applied, so release labelling is inconsistent, but §3.6 flips are evidence-gated by design.
- **影响**：Default deployments use v1 GET/admission/retry/endpoint/partial-write, legacy kvcat state/delete/lease and no instance-token auth; P1-P3 exit criteria and KPIs unmet despite handoff claiming implementation.
- **建议修复**：Apply §3.6 default flips on both sides with rollback-safe feature containers; update deploy templates; add contract test asserting default resolved Feat/kvcat features match §3.6.
- **初检方式**：Load default deploy template into EngineConfig and kvcat Config; assert resolved defaults; grep deploy templates for features.

### C264 [CONFIRMED] [high] kvcat rebuild false success; restore/rotate-token and rollback/none_hash routes missing
- **原始/归并来源**：claims B5c-C09；raw findings R20-F9
- **原始 claim**：`kvcat rebuild` validates only --bucket and prints {"ok":true} returning 0 without rebuilding; restore/rotate-token return 78 not-available; api.rs lacks /v1/admin/ns/{ns}/rollback and /v1/admin/none_hash/reset; drill scripts pass unsupported args (restore --generation, export-v1 --out).
- **审核事实**：`kvcat rebuild` (main.rs:854-872) only checks the --bucket match, prints {"ok":true} and returns 0; no rebuild routine exists (only in-memory rebuild_indexes/rebuild_snapshot). `restore`/`rotate-token` print 'not available in this build' and return 78 (850-853). api.rs router (25-46) has no /v1/admin/ns/{ns}/rollback or /v1/admin/none_hash/reset (designed in fleet.md:1443/1469, tier-policy.md:2092). The CLI parser (44-94) exits 2 on unknown args, yet manifest_restore.sh:36 passes `restore --generation` and export_v1.sh:37 passes `export-v1 --out`. Handoff line 9 claims AV-12 implemented.
- **更正/准确表述**：`kvcat rebuild` is a no-op that reports ok:true/exit 0; restore/rotate-token return 78; the documented rollback and none_hash reset routes are absent; drill scripts pass CLI args the parser rejects. AV-12 is claimed implemented in the handoff.
- **核实证据**：crates/kvs3-kvcat/src/main.rs:44-94,850-872; crates/kvs3-kvcat/src/api.rs:25-46; scripts/drills/manifest_restore.sh:36; scripts/drills/export_v1.sh:37; scripts/drills/rebuild.sh:35; design/fleet.md:1414-1469
- **审核备注**：grep 'fn rebuild|rotate_token' in kvcat src -> none; grep rollback|none_hash in api.rs -> none. rebuild.sh drill therefore 'passes' with no effect.
- **影响**：KPI-28/GR-04 disaster recovery and AV-12 substitutes report success or are unavailable; drills can falsely pass while nothing was rebuilt; documented rollback/none_hash reset APIs return 404.
- **建议修复**：Implement documented commands/routes or return nonzero not-implemented (never ok:true); align drill scripts; add CLI/HTTP integration tests asserting effects.
- **初检方式**：Run `kvcat rebuild --bucket X` on bucket with kv objects and assert no change; request rollback route; run drill scripts without --dry-run.

### C265 [CONFIRMED] [medium] CP-09 compact kernel not integrated; live directory uses legacy String kernel
- **原始/归并来源**：claims B5c-C12；raw findings R20-F12
- **原始 claim**：kernel.rs documents the live directory still uses the legacy String kernel with KeyId/Slab/time-wheel types unused in production; NsState keeps HashMap<String, Obj>, String-keyed BTreeSets and string key tables.
- **审核事实**：kernel.rs:1-3 states 'The live directory still uses the legacy String kernel; these types are available for incremental migration.' No non-test file outside kernel.rs references kernel::, KeyId or Slab (persist2/* included). NsState (state.rs:207-280) keeps objs: HashMap<String, Obj>, child_count/claims/gc_retry HashMap<String,_>, and BTreeSet<String>/BTreeSet<(u64,String)> indexes. Handoff line 9 claims CP-09 implemented; CP-09 acceptance (KPI-26: <=200 B/object, 10M objects <=2.5 GB RSS) is unaddressed.
- **更正/准确表述**：CP-09's compact KeyId/Slab kernel is an unused stub; the live NsState and persist2 paths still use String-keyed maps/sets, so the claimed CP-09 memory target cannot be met at HEAD.
- **核实证据**：crates/kvs3-kvcat/src/kernel.rs:1-3; crates/kvs3-kvcat/src/state.rs:207-280; crates/kvs3-kvcat/src/lib.rs:17; docs/handoff-r5.md:9; dev-docs/review_r5/R5_DEV_PLAN.md:1062
- **审核备注**：grep -rn 'kernel::|KeyId|Slab' crates/kvs3-kvcat/src excluding kernel.rs and tests -> empty. ls persist2 -> codec/fence/format/io/runtime/wal; none import the kernel.
- **影响**：RC-33/KPI-26 (<=200 B/object, 10M objects <=2.5GB RSS) cannot be met; state remains multi-GB with high String churn/persistence size, blocking P2 exit criteria.
- **建议修复**：Migrate NsState/persistence to compact KeyId/Slab kernel (serialization v2) or explicitly mark CP-09 target unimplemented; add RSS/object memory test.
- **初检方式**：Run 1M/10M object memory benchmark; inspect NsState layout/serialized size; check whether KeyId/Slab is used by state.rs.

### C266 [PARTIAL] [low] Real _native.Completion lacks merged field required by §3.3/CS-08
- **原始/归并来源**：claims B5c-C14；raw findings R20-F14
- **原始 claim**：CompletionData/Completion in Rust has no merged field or getter and Python never reads c.merged; §3.3 requires merged: bool default false and 0 bytes reported for merged segment writes, while tests only construct mock Completion with merged=True.
- **审核事实**：Confirmed: CompletionData (lib.rs:472-485) and #[pyclass] Completion (5297-5318) have no `merged` field/getter; 'merged' appears nowhere else in engine source. python/kvs3 never reads `.merged`. The mock Completion (tests/mock_vllm .../tiering/base.py:75-104) carries merged and test_r50_dp01.py:15-29 asserts it on the mock only; no test inspects the real _native.Completion. However CS-08 (P5, W17-W18) is not claimed in the handoff, the engine performs no merged jobs at HEAD, and Python's store_parts coalescing reports per-part bytes (full-job service time only).
- **更正/准确表述**：Real _native.Completion lacks the §3.3 `merged` field and the mock/real contract has drifted (tests only check the mock), but this is unimplemented CS-08 (P5) scope: the engine merges no jobs today and per-part bytes are not amplified.
- **核实证据**：crates/kvs3-engine/src/lib.rs:472-485,5297-5318; tests/mock_vllm/vllm/v1/kv_offload/tiering/base.py:75-104; tests/unit/test_r50_dp01.py:15-29; python/kvs3/vllm_tier.py:939-955,1198-1210; design/data-plane.md:1978,2374
- **审核备注**：grep merged in crates/kvs3-engine/src and python/kvs3 -> none. Mock docstring claims to mirror _native.Completion, so the false-green contract test is real.
- **影响**：Segment/merged store completions report nonzero transfer bytes/time to vLLM backpressure (double counting); FFI contract test is false-green, never inspecting real native Completion.
- **建议修复**：Add merged to CompletionData/Completion with PyO3 getter, set for merged/segment jobs, use in _record_store_result to report 0 bytes, test real _native object.
- **初检方式**：Instantiate real _native.Completion and assert hasattr(c,'merged'); submit coalesced store and assert JobResult transfer bytes/backpressure behavior.

### C267 [CONFIRMED] [high] Fencing degraded mode only metric/log; HA/v2 not blocked when conditional writes fail
- **原始/归并来源**：claims B5c-C17, B3b-C35；raw findings R20-F17, R11-F18
- **原始 claim**：When probe_fencing returns Degraded/Unknown, main only stores fencing_mode and logs; no gate restricts to single instance + flock or forbids ha/state_format=v2, and `ha` is never read, so ADR-12 degradation contract is not enforced on RustFS 1.0.7. ALSO: main records fencing_mode on Degraded/Unknown and proceeds to acquire lease without flock fallback or exit 4; fencing_mode is never read by write paths. Unsupported loops in acquire_once as Standby forever, and probe cleanup bypasses timeout and deleter.
- **审核事实**：main.rs:253-276: with lease != off, probe_fencing runs; Ok->fencing_mode=1, Degraded->fencing_mode=2 + eprintln, Unknown->eprintln only; execution then unconditionally builds LeaseClient and loops acquire_once. With lease=off (default) a probe stores fencing_mode (679-698) but nothing reads it: fencing_mode appears only at its stores and definition; readyz/write paths never read it. No process::exit(4) or flock fallback exists (design fleet.md:662 requires it). `ha` is parsed (features.rs:476-477) but never read; config validation does not enforce its prerequisites. AcquireError::Unsupported -> 'staying standby' loops forever (351-353). Probe cleanup delete (lease.rs:530) runs outside timeout_at and bypasses the deleter.
- **更正/准确表述**：Fencing probe verdicts only set an unread gauge/log; Degraded/Unknown proceed to lease acquisition with no flock-or-exit-4 enforcement, `ha` is never consumed, Unsupported stores loop as Standby forever, and probe cleanup ignores the 2 s budget and deleter.
- **核实证据**：crates/kvs3-kvcat/src/main.rs:253-276,351-353,679-698; crates/kvs3-kvcat/src/lease.rs:384-540; crates/kvs3-kvcat/src/features.rs:476-477; crates/kvs3-kvcat/src/state.rs:1614; design/fleet.md:662; R5_DEV_PLAN.md:1052,1065
- **审核备注**：grep fencing_mode/ha across kvcat src (non-test); grep exit(4) -> none; readyz grep fencing -> none. Both merged findings (R20-F17, R11-F18) verified.
- **影响**：On RustFS 1.0.7 two kvcat writers and/or v2 state can run without fencing even after self-check reports degraded, risking silent catalog overwrite/split-brain; 1.0.7 compatibility promise unmet. | Stores without conditional writes can never become Active or become Active with unverified fencing; probe cleanup can block startup past 2 s and leak objects.
- **建议修复**：After fencing probe enforce degraded mode: require acquired flock for single-instance serving, refuse state_format=v2/HA/lease standby, validate configuration; add degraded-store test. | Handle verdicts: retry Unknown blocking writes, Degraded flock-only or exit 4, Unsupported fail clearly; gate writes/readyz on fencing_mode; put cleanup under timeout and sanitized deleter.
- **初检方式**：Inject Unsupported/501 conditional-write store with state_format=v2 and ha=true; assert startup/readyz refuses; check two-instance behavior on degraded mock. | Mock store ignoring If-Match yields no Active writes; probe cleanup respects timeout.
- **归并原因**：Same fencing degraded/unknown probe verdicts not gating writes/HA/v2.

### C268 [CONFIRMED] [medium] Capability advertisement omits bf16/seg2_read and advertises unimplemented mac_v2
- **原始/归并来源**：claims B5c-C19；raw findings R20-F19
- **原始 claim**：Register sends snap_fuzzy/timeline/permits/publish_replay and heartbeat adds mac_v2; bf16 and seg2_read are never advertised even if configured, mac_v2 is advertised despite no engine MAC v2 implementation, and the engine never requests ?filter=bf16, leaving CP-05 server-side bf16 dead code.
- **审核事实**：RegisterRequest.caps (lib.rs:3085-3090) = snap_fuzzy, timeline, permits, publish_replay; heartbeat chars (4240-4245) add mac_v2 unconditionally. No bf16 or seg2_read/seg2_write cap is ever sent. The engine has no MAC v2 implementation: `mac_v2` occurs only as a config field (config.rs:374) and the heartbeat string. kvcat honours `?filter=bf16` only when filter_bf16=true (api.rs:334-338), but the engine's snapshot GET is plain `/v1/ns/{ns}/snapshot` (kvcat_client.rs:784) and the engine has no bf16 decoder, so the server path is unreachable.
- **更正/准确表述**：Engine advertises a fixed cap set (plus unconditional, unimplemented mac_v2) and never advertises bf16/seg2_read nor requests ?filter=bf16, leaving kvcat's CP-05 bf16 path dead.
- **核实证据**：crates/kvs3-engine/src/lib.rs:3085-3090,4240-4245; crates/kvs3-engine/src/config.rs:374; crates/kvs3-engine/src/kvcat_client.rs:784; crates/kvs3-kvcat/src/api.rs:334-338; design/catalog.md:578
- **审核备注**：grep 'bf16|filter=' in engine src -> no request path; grep mac_v2 in engine -> config field + cap string only.
- **影响**：Capability negotiation wrong both ways: kvcat cannot gate seg2/bf16 on real capability, peers may assume nonexistent MAC v2 support; enabling filter_bf16 has no usable client path.
- **建议修复**：Derive caps from resolved features and actual implementation; advertise only implemented capabilities; implement bf16 snapshot client decode/request if CP-05 claimed; add contract test.
- **初检方式**：Inspect RegisterRequest/HeartbeatRequest caps per feature; request snapshot?filter=bf16 and verify engine decodes it.

### C269 [PARTIAL] [medium] drain_jobs flushes stores then cancels queued PUTs; drain ignores flush_ms/publish queue
- **原始/归并来源**：claims B5c-C20；raw findings R20-F20
- **原始 claim**：Python drain_jobs flushes all _pending_stores via _flush_bucket (submitting PUTs) then calls eng.drain(cancel_queued=True); engine drain immediately fail_queued_puts with FAIL_CANCELLED before waiting, ignores flush_ms and never flushes pending_publishes.
- **审核事实**：Confirmed core: drain_jobs (vllm_tier.py:1271-1275) calls _flush_bucket for every pending class (submit_put_typed pushes to queue.puts) then immediately eng.drain(cancel_queued=True). Engine drain (lib.rs:6629-6644) does `let _ = flush_ms;` and synchronously calls fail_queued_puts (3778-3807), which completes everything still in queue.puts with FAIL_CANCELLED; freshly flushed rows are reported as `skipped`. Design §3.3 flush_ms=2000 semantics are unimplemented. Overstated: pending publishes are flushed by publish_loop every 50 ms and by close() (lib.rs:6810); drain does not wait for them, but they are not stranded.
- **更正/准确表述**：drain_jobs flushes buffered rows into the PUT queue then immediately cancels queued PUTs, and engine drain ignores flush_ms; the publish-queue half of the claim is overstated since publish_loop/close flush pending publishes asynchronously.
- **核实证据**：python/kvs3/vllm_tier.py:960-984,1271-1275; crates/kvs3-engine/src/lib.rs:6629-6644,3778-3807,4814-4866,6754,6810; design/data-plane.md:1980-1988
- **审核备注**：Reviewer ref 4814-4866 is publish_loop, not fail_queued_puts (actual 3778). CS-08 (P5) not claimed in handoff; cancelled rows are explicitly reported as skipped, so not silent loss.
- **影响**：Rows in the Python segment/merge buffer at reset_prefix_cache/weight-switch can be cancelled before upload, and publishes completed just before drain may stay unpublished, recreating RC-74 partial write loss.
- **建议修复**：Don't cancel freshly flushed writes: flush publishes then drain with cancel_queued, or make drain wait for pending_publishes and honor flush_ms; test buffered rows survive drain.
- **初检方式**：Submit single-chunk stores, call drain_jobs immediately, poll completions asserting upload/publish occurred; verify flush_ms waits for pending publishes.

### C270 [CONFIRMED] [low] Duplicate claim reaper/verify loops in production
- **原始/归并来源**：claims B5c-C21；raw findings R20-F21
- **原始 claim**：main.rs spawns 500ms claim_reaper and verify_interval_ms loops while also spawning kvs3_kvcat::runtime::run, which every 500ms calls claim_reaper_tick and verify_pending_tombstones again; verify_interval_ms is ignored by the runtime loop.
- **审核事实**：main.rs spawns a 500 ms claim_reaper loop (463-481) and a verify loop at cfg.verify_interval_ms.max(50) (482-506), and additionally at 728-736 spawns kvs3_kvcat::runtime::run with Env::production() (deterministic=false -> 500 ms tick), which each tick calls claim_reaper_tick and gc::verify_pending_tombstones again (runtime.rs:27-38). runtime.rs:3 says production tasks are spawned by main and run() is for simulation, contradicting main. verify_pending_tombstones (gc.rs:189-212) takes a batch under lock without an in-flight guard, so two callers can exceed verify_concurrency.
- **更正/准确表述**：Production runs duplicate 500 ms claim-reaper and tombstone-verify loops (main.rs plus runtime::run), ignoring verify_interval_ms and allowing concurrency above verify_concurrency.
- **核实证据**：crates/kvs3-kvcat/src/main.rs:463-506,728-736; crates/kvs3-kvcat/src/runtime.rs:3,22-47; crates/kvs3-kvcat/src/env.rs:31-41; crates/kvs3-kvcat/src/gc.rs:189-212
- **审核备注**：grep runtime::run -> only main.rs:734 caller; Env::production sets deterministic:false (env.rs:39).
- **影响**：Claim revocation and tombstone HEAD verification run at double cadence with possible concurrency above verify_concurrency, wasting S3 HEAD traffic and duplicating loop age metrics.
- **建议修复**：Pick one owner: keep main loops and restrict runtime::run to simulation Env, or remove duplicate main loops; respect verify_interval_ms.
- **初检方式**：Instrument claim_reaper/verify counters per second under production config; compare to configured intervals; count duplicate calls.

