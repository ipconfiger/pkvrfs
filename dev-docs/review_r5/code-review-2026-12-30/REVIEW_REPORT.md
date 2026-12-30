# KVS3 R5 当前实现代码评审报告（20 个独立子代理 + 对抗性事实审核）

- 评审对象：`/home/alex/Projects/KVS3`，HEAD `c207e92`（main，2026-12-30）；工作区干净。
- 报告日期：2026-12-30。
- 评审流程：20 个独立只读 reviewer 子代理并行 review（覆盖引擎读写/生命周期、common/S3/RDMA、kvcat 状态/持久化/API/舰队、Python tier/配置/gateway/工具、部署/IAM/CI/fuzz、mocks/bench/loadgen、测试/claims 与跨层架构 20 个视角）→ 分领域根因级归并 → 跨批全局归并 → 独立 @oracle 对抗性事实审核（尝试反驳每条 claim）→ 本报告落档。
- 归档说明：20 份原始报告完整保存在 [raw/](raw/)；中间合并、全局映射在 [dedupe/](dedupe/)；逐条事实审核在 [FACTS.md](FACTS.md) 与 [fact_audit/](fact_audit/)；本报告只做归档，不改实现代码。
- 方法局限：review 与事实审核以只读静态检查为主，审核者只做了少量定向 grep/命令，没有重跑完整测试/压测/真机；所有行号基于 HEAD `c207e92`；本次未修复任何条目。联机/外部证据缺口已在条目中单独标注，不能把本报告当作修复完成的证明。

## 0. 结论摘要

### 0.1 数量与审核结果

| 项目 | 数量 |
|---|---:|
| 独立 reviewer 子代理 | 20 |
| 原始 finding | 336 |
| 一阶段归并 claim | 321 |
| 跨批归并组 / 折叠条数 | 46 / 51 |
| 全局去重后根因级 claim | 270 |
| CONFIRMED | 235 |
| PARTIAL | 34 |
| REJECTED | 1 |
| 审核后 high / medium / low / critical | 44 / 145 / 81 / 0 |

原始报告严重度为 critical 6 / high 102 / medium 126 / low 36；@oracle 独立重估后下调了部分 critical/high，最终无 critical、high 44 条。审核确认率 235/270，PARTIAL 34 条、REJECTED 1 条（见 [FACTS.md](FACTS.md)）。

### 0.2 关键判断（经审核交叉确认）

1. **kvcat 是最高风险面，多个 P0/P1 路径会丢数据或把不可信状态当权威。** GC 物理删除绕过 `delete_checked` 的 audit/quarantine 保护（C081），删除计划对状态/代际不敏感，DELETE 期间 re-publish 会被物理删除（C082）；reconcile 仍会盲删 HEAD-404/非法元数据对象（C084）；takeover 在权威 reload 完成前就以 Active 接受写入（C132）。v2 持久化也尚未闭合：没有生产 v2 WAL/FENCE 写入（C099），空 shard 跳过会让 purge 对象重启复活（C096），recover 静默忽略缺失 shard（C102），MANIFEST CAS 冲突会丢弃待提交更新（C101），state_format/role/life/fence 守卫缺失（C108/C109/C267）。
2. **引擎读/写/生命周期存在确定的竞态、死锁与槽位安全问题。** v2 读执行器的端点集与 S3Store 认证探针/连接池清空脱节（C003），缺少首字节/header 看门狗导致黑洞端点不 eject（C004），rate meter 用行完成字节而不是接收字节（C005）；stale pooled connection 会在 RDMA native transfer 可能尚未结束时重发到同一槽位（C018）；segment 读在配置 `mac_key` 时对空 `row.mac` fail-open（C026）；默认 v1 submit 忽略 closed/draining/FAILED 导致 post-close 作业挂起（C042）；start/close 的生命周期锁跨 `allow_threads` 持有，可造成 GIL 死锁（C043）；取消/关闭会丢失在途 publish/release 批次（C047）。另外指标累计值每次 scrape 被再次当增量累加（C051），presence delta 批量应用可被并发 ns switch/snapshot 破坏（C054），EndpointSet 混用三套时钟导致 idle probe 判定恒零（C064）。
3. **Python tier/gateway/tools 有多处会直接影响线上或给出虚假健康结论。** 非 ASCII/孤立代理 `sig`/tenant 触发异常而不是拒绝 hint（C147）；默认 v1 tentative 在 HIT 后抑制等待、却允许 RETRY 后继续 HIT（C148）；`sync_chain`/`prefix_info` 缓存漏掉同长度 position 重写且 main 路径使用 `id(ctx)`（C150）；CS-05/DP-16 所需 FFI 缺失且 weights_version JSON 与 engine 原始文本读取不兼容（C050）；gateway 接受 captured signed hints 且空 API key 可绕过（C173/C174）；doctor 的 RealContext 多项输入永不填充、多个探针与真实协议不符（C188-C192）；容器 rootfs 与 package 的 serve/probe/drain/state 语义互不兼容（C198-C202/C205/C209）。
4. **部署、IAM、发布链路中有“默认即坏”的问题。** 实例 IAM 缺 `AbortMultipartUpload` 与 segment 权限（C027/C028）；`iam-init --rotate` 只建新账号不撤销旧账号（C213）；token/credential 文档要求 root:root 0600 但 kvcat 服务以 `kvs3-kvcat` 非 root 运行（C211），Docker 内容与 rootfs/stop 脚本也存在用户/状态路径不一致（C212）；release workflow 的 publish job 未 checkout 却调用仓库脚本（C222）、未安装 cosign（C223）、artifact zip 下载丢可执行位（C224）；`kvcat rebuild`/restore/rotate-token 是空实现或不可用（C264）。
5. **验证门禁与 handoff 存在明显 false-green / 过度声明。** 覆盖率 ratchet 未进 CI 且无报告时退出 0（C255）；EN-24 验收未达成（C256）；handoff 宣称的 `kvs3-sim`/EN-20/29/33 运行器不存在（C257）；chaos runner 从不评估 scenario checks（C258）；nightly RustFS/contract 未走 gate.py 统一 verdict 与 manifest（C227/C252）；若干测试用假对象/选项掩盖真实缺口（C183/C205/C245 等）。这些不是“已经验证通过”，而是需要补门禁或修正文档声明。
6. **并非全是坏消息：** 20 份报告也确认了既有工程基础（单测数量与 CI graph、s3/http1 流式校验与零拷贝设计、kvcat 状态/WAL/GC 分模块、Python tier 规划器与配置校验分层等）在多个场景工作；但上述经审核的缺陷说明“所有 P1–P3 已闭合且门禁全绿”的结论只能代表当前测试/静态门禁通过，不能代表这些生产路径已正确闭环。

### 0.3 建议修复顺序（基于审核后严重度）

**P0（默认启用、灰度或生产写入前必须关闭）**：kvcat 数据完整性/GC/reconcile/takeover（C081/C082/C084/C132；并联动 C096/C101/C102/C108/C109/C267）；引擎生命周期/竞态/槽位/读重试（C018/C026/C042/C043/C047/C001/C003/C004）；指标与日志正确性（C051/C054）；部署凭据与发布链路（C211/C212/C213/C222/C223/C224）。

**P1（生产化前）**：endpoint health/回路统一与时钟（C064/C133 等）、CS-05/FFI/weights_version（C050）、Python gateway/hints/tier 核心（C147/C148/C150/C173/C174）、kvcat 管理面/TLS/身份绑定（C118/C119/C120/C121/C124/C136/C139）、CI 验证真实化（C227/C252/C255-C260）。

**P2（质量/运维/性能）**：其余 medium/low 条目：性能与资源上限、文档/配置漂移、测试覆盖与工具一致性；逐条见 FACTS.md。

## 1. 审核后高严重度条目（44 条）

### C001 [CONFIRMED] Single 503 sets 1 s congestion flag and may_retry denies retry of that 503
- **审核事实**：on_status (endpoints.rs:674-694) emits Congested for 503/429 in On/Observe (Off returns early). ReadExec hook (read_exec.rs:574-577) stores congested_ms; overloaded() (921-925) is true for 1000 ms; may_retry (944-970) denies when overloaded, so the same 503 is never retried even with get_retries>0; falls to FAIL_TRANSIENT (1329-1340) and RowLease::drop halts the job (1038-1041). Default endpoint_health=observe (config.rs:408-414). Blast radius: all retries engine-wide denied for 1 s after any 503/429.
- **核实证据**：endpoints.rs:674-694 (emit at 688-691); read_exec.rs:574-577, 921-925, 944-970 (deny 961-965), 1295-1312, 1329-1340, 1028-1047; config.rs:408-414; design data-plane.md:724,755,791
- **建议修复**：Decouple per-response 503/429 congested signals from the overload gate, or require the documented burst/ratio without counting the initiating 503; add observe-mode single-503 retry test.
- **来源**：raw R01-F1 / claims B1a-C01

### C003 [PARTIAL] v2 ReadExec uses private TcpProber endpoint set disconnected from S3Store auth probe and pool clearing
- **审核事实**：ReadExec::new (read_exec.rs:564-580) builds a private EndpointSet with TcpProber and a hook handling only AllDown/Usable/Congested; v2 leases from it (1167). EndpointSet::new sets recovery_get=true (endpoints.rs:201-204); recovery requires code==200 (726-731) while TcpProber sends unsigned `GET /` (788-816). mocks3 has no root route (api.rs:118-134) -> 404, so recovery never succeeds. RustFS 403 not verified here. S3Store installs a separate signed set (http1.rs:1675-1699; lib.rs:2764-2788); no clear_pool on ReadExec ejection. Overstated: ejection/recovery only matter with endpoint_health=on (default observe never ejects), and no-first-byte ejection is unreachable in v2.
- **核实证据**：read_exec.rs:564-580, 1167; endpoints.rs:201-204, 480-494, 726-731, 788-816; http1.rs:1675-1699, 1706-1716; lib.rs:2764-2788; mocks3 api.rs:118-134
- **建议修复**：Share the S3Store EndpointSet/S3Prober with ReadExec and clear the HttpClient pool for endpoints ejected on the data-path set; test signed recovery. | Use one shared EndpointSet and pool for old/new paths, or give read path signed probe-key GET/HEAD Prober (S3Prober/probe_endpoint semantics), and attach clear_pool hook to ejection in both paths.
- **更正/准确表述**：With endpoint_health=on, v2 reads use a private TcpProber EndpointSet whose unsigned GET / recovery cannot succeed against mocks3 (404; RustFS likely 403), so endpoints ejected via 10x500/502/504 or connect failures are never re-admitted; its hook ignores Ejected so idle pooled sockets are not cleared; S3Store keeps a second, divergent set.
- **来源**：raw R01-F3, R06-F2 / claims B1a-C03, B2-C16

### C004 [CONFIRMED] No per-endpoint first-byte signal or header watchdog; blackhole GETs never eject endpoint in v2
- **审核事实**：Engine never calls on_no_first_byte (grep: only row_get.rs:315,530). Ticker's first-byte budget (read_exec.rs:1583-1592) ends the job NoFirstByte hard (<=500 ms) without any endpoint signal; fetch_row's select (1398-1402) then drops get_object. get_row's header wait is a single timeout (row_get.rs:518-532); Watch ticks run only in recv_body (355-371); set_phase is only ever called with Body (769), so the Header branch (312-316) is dead. Thus blackholed header waits yield no on_idle/on_no_first_byte before abort.
- **核实证据**：read_exec.rs:1583-1592, 1398-1402, 1610-1634; row_get.rs:289-322, 355-371, 518-532, 769; http1.rs:642-673 read_head
- **建议修复**：Add header/connect Watch ticks and per-job endpoint plus first-send tracking; call on_no_first_byte once per endpoint on NoFirstByte/Stopped/Deadline end paths.
- **来源**：raw R01-F4 / claims B1a-C04

### C005 [CONFIRMED] Rate meter is fed row-completion bytes instead of received bytes, distorting B and gap
- **审核事实**：Ticker feeds the meter from deltas of exec.rx_total (read_exec.rs:1455-1460), which increments only by full row_bytes on success (1219). Per-chunk receipts update only the per-job j.rx (1143-1152). RateMeter::rate (206-231) divides by non-empty cells only, so sparse row completions overestimate B; last_rx_ms (gap) tracks completions, not byte arrivals. Design (data-plane.md:570) requires per-cell received bytes.
- **核实证据**：read_exec.rs:1455-1460, 1219, 1143-1152, 206-231; data-plane.md:570
- **建议修复**：Feed RateMeter from an atomic or per-chunk counter updated by on_bytes, tracking last actual byte receipt for gap; keep row completion counters separate.
- **来源**：raw R01-F5 / claims B1a-C05

### C018 [CONFIRMED] Stale pooled-connection retry reissues RDMA GET into same slot while prior native transfer may be pending
- **审核事实**：request_into_parts_rdma (loop 414-445) and request_parts_inner (320-351) retry once when from_pool && retryable_stale_error, which matches any HttpError::Io or ShortBody{got:0}; no check on rdma_requested or write phase. read_head/read_response return ShortBody{got:0} on EOF before any response byte; write errors map to Io. Design data-plane.md:685 and DP-06 #7 (:964) and DP-20 name both as defects.
- **核实证据**：crates/kvs3-common/src/s3/http1.rs:320-351, 414-445, 564-566 (retryable_stale_error), 609-617 (write_all_timeout), 652-657 (read_head EOF), 1288-1291; 2407-2444 cond_put via send_raw_opts->request_parts_inner; data-plane.md:685,964,2140-2149
- **建议修复**：Never transparently retry rdma_requested after the request may have been sent; return uncertain or retry only pre-send failures. Restrict plain stale retry to before any response bytes. | Track whether any request bytes written; auto-retry stale pooled connections only for idempotent GET/HEAD (and pre-write PUT/POST failures), leaving post-write uncertainty to callers or gate by method/phase.
- **来源**：raw R02-F1, R06-F8 / claims B1a-C18, B2-C22

### C026 [CONFIRMED] Segment read fails open on empty row.mac with mac_key configured and trusts unvalidated seg placement
- **审核事实**：Verified at HEAD c207e92 by code reading. get.rs:1210-1218: mac_ok defaults true; with mac_key Some and row.mac empty the MAC block is skipped and the row gets FAIL_OK. Legacy validate_kv_headers (http1.rs:768-779) requires an exact MAC when mac_key is configured. get.rs builds SegRow directly from segmap entry seg/seg_off/xxh3/mac/durability; no seg-prefix or namespace check exists anywhere in get.rs. No test covers empty mac with key configured.
- **核实证据**：crates/kvs3-engine/src/get.rs:1210-1218 fetch_segment_span mac block; get.rs:1500-1512 SegRow from SegMapEntry; get.rs:1385-1390 only e.seg.is_empty() check; get.rs:1166-1168 span.seg used as S3 key; crates/kvs3-common/src/s3/http1.rs:768-779 validate_kv_headers; crates/kvs3-kvcat/src/state.rs:2861 publish (no mac/prefix validation); get.rs:905-907 segment_reads_enabled; config.rs:68 default 0.
- **建议修复**：Fail closed when mac_key is configured and row.mac is empty with local cooldown/count and no corrupt report; verify MAC over canonical fields and validate seg namespace prefix and offset bounds.
- **来源**：raw R02-F10 / claims B1a-C27

### C042 [CONFIRMED] Default v1 submit paths ignore closed/draining/FAILED; post-close submits hang, FAILED code wrong
- **审核事实**：enqueue_get (v1 queue) and submit_put_items never check closed/draining/EXEC_FAILED; CompletionDebt is paid on enqueue, so a job never dispatched yields no completion. Dispatcher gates reads only on read_breaker_closed, so queued v1 reads still execute after EXEC_FAILED (get.rs checks closed/draining/breaker only). Reproduced: after close(), v1 GET/PUT and v2 PUT return Ok with no completion after 1s; v2 GET completes with code 4 (design says 5).
- **核实证据**：lib.rs:5429-5520 enqueue_get, :5526-5637 submit_put_items (no state check); CompletionDebt Drop lib.rs:597-620; dispatcher_loop lib.rs:5147-5196 + select_next_job :5092-5120; read_exec.rs:689-692 FAIL_CANCELLED; get.rs:315-322.
- **建议修复**：Add an admission check at the top of enqueue_get/submit_put_items for closed/draining/EXEC, push one contract completion without touching budget/queue; honor EXEC_FAILED/readiness in dispatcher/v1; include queued jobs in drain; map EXEC_FAILED to FAIL_LOCAL.
- **来源**：raw R04-F3 / claims B1b-C16

### C043 [CONFIRMED] start/close lifecycle lock held across allow_threads: GIL deadlock and start/close race
- **审核事实**：start() and close() acquire the lifecycle Mutex while holding the GIL and keep it across py.allow_threads; the thread finishing allow_threads must re-acquire the GIL while the other thread holds the GIL and blocks on the mutex. Reproduced: concurrent start/close on one Engine deadlocks (both threads stuck >8s), while 50 sequential start/close cycles finish in 0.01s. Duplicate start with a different region/rows returns Ok.
- **核实证据**：lib.rs:5819-5821 closed check, :5833-5837 lifecycle.lock, :5838 allow_threads, :5839-5841 duplicate-start Ok, :5951-5955; close :6757-6765 lock then allow_threads, closed.swap :6766; drop(lifecycle) :6777/:5857.
- **建议修复**：Use a lifecycle state machine under a mutex acquired inside allow_threads, revalidate closed/started, reject region conflicts with ValueError, make close transition once with complete cleanup; add AV06-E4 stress test.
- **来源**：raw R04-F4 / claims B1b-C17

### C047 [CONFIRMED] In-flight publish/release batches lost on cancellation; close only flushes one batch
- **审核事实**：flush_pending_publishes take_all()s pending publishes, keeps unmatched via load(keep), and holds matched objs in a plain Vec while awaiting publish_ack (<=2s) (lib.rs:4667-4703); requeue only on returned failure (4711-4746). Releases use mem::take (4754-4777). No Drop guard: dropping the future loses the taken batch uncounted. close() runs one timeout(1s, flush) (6805-6811) then shutdown_timeout(2s) (6872-6874); leftovers only logged (6812-6826). Design data-plane.md:1461: loop until empty/5s.
- **核实证据**：crates/kvs3-engine/src/lib.rs:4667-4710 take_all/load + await publish_ack; 4711-4746 requeue on failure only; 4754-4777 releases; 6805-6826 close flush; 6872-6874 shutdown_timeout; constants 260-261.
- **建议修复**：Wrap taken batches/release keys in a guard requeueing on Drop unless committed; loop flush_pending_publishes in close until empty or 5s; test cancellation after take_all and close with >batch pending.
- **来源**：raw R04-F8 / claims B1b-C21

### C050 [CONFIRMED] CS-05/DP-16 FFI missing and new JSON weights_version_file format incompatible
- **审核事实**：No fence_drain/fp_request/submit_weights_fp/fence_tick in crates/; Engine exposes only fence/fence_for_epoch (lib.rs:6691-6730). weights.py:99 _new_ffi=hasattr(fp_request) is False; vllm_tier.py:1292-1296 falls back to fence(). read_weights_version (2954) returns raw trimmed file text; weights_version_confirmed (2961-2984) compares it literally with server version/epoch strings, while python/kvs3/tools/weights_version.py writes JSON payloads (lines 43, 94, 157) so confirmation never succeeds and the engine stays fenced.
- **核实证据**：crates/kvs3-engine/src/lib.rs:2954-2984, 4361-4411 (stays fenced when wv_ok false), 6691-6730; python/kvs3/weights.py:99; python/kvs3/vllm_tier.py:1292-1296; python/kvs3/tools/weights_version.py:43,94,157.
- **建议修复**：Implement CS-05 engine state/FFI (fence_drain, fp_request, submit_weights_fp, fence_tick, JSON version parsing, remove old fence methods) and DP-16 entries, or document/align a legacy path; add real-engine tests. | Implement Rust CS-05 FFI/state machine (fence_drain, fp_request, submit_weights_fp, JSON-aware version parsing, ack state) with engine contract test; until then do not claim complete.
- **来源**：raw R04-F12, R14-F2 / claims B1b-C25, B4b-C02

### C051 [CONFIRMED] Engine cumulative counters re-emitted as fresh increments every get_stats scrape
- **审核事实**：stats_map emits cumulative counters (config_error 2484, dropped_publishes 2488, log_dropped_total 2628, load_outcome_total/write_rows_total 2636-2639, get_retries_total 2597, panics/poisoned 2578-2582). vllm_tier._get_stats (1388-1398) deltas only verify_fail:* keys; _fill_real_stats (metrics.py:291-334) increase_counter()s every other cumulative key on each 1 Hz scrape. Rust has no stats_frame/drain_samples. Reproduced: two flushes of {config_error:2, log_dropped_total:3, load_outcome_total:ok:4, write_rows_total:written:5, get_retries_total:timeout:7} gave 4,6,8,10,14.
- **核实证据**：crates/kvs3-engine/src/lib.rs:2227-2650 stats_map; python/kvs3/vllm_tier.py:1388-1408; python/kvs3/metrics.py:278-334.
- **建议修复**：Track previous cumulative engine counter value per key (or implement design frame/Emitter subtraction) and pass only deltas; reset baselines on engine generation change; apply same to per-label maps. | Delta every cumulative engine counter by name or implement stats_frame; dedupe register_rejected aliases; add two-scrape test asserting second report is delta/no-change.
- **来源**：raw R05-F1, R14-F4 / claims B2-C01, B4b-C04

### C054 [CONFIRMED] Presence delta batching corrupted by concurrent namespace switch/snapshot and clobbers ctrl.seq
- **审核事实**：apply_delta_batched (lib.rs:3938-3986) takes/releases presence.write() per 256-entry chunk with no ns/generation/seq check; apply_add_key/apply_remove_key (presence.rs:226-252) have no seq guard. delta_loop checks ns/generation once before apply (4047-4054), applies (4065), then unconditionally ctrl.seq = d.seq (4070). attempt_switch resets presence, applies snapshot, sets ctrl.seq = snap_seq (3408-3418) from a separately spawned task (3466-3469, called at 4453) on the multi-thread runtime (5845). Design DP15-U4 (data-plane.md:1717) requires discarding remaining entries.
- **核实证据**：crates/kvs3-engine/src/lib.rs:3938-3986, 4047-4070, 3408-3418, 3446-3469, 5845; crates/kvs3-engine/src/presence.rs:226-252.
- **建议修复**：Add applied token (namespace id, generation, timeline, starting seq) verified under each presence write lock before applying a chunk; discard remaining chunks on mismatch; recheck ns/generation/expected seq before updating ctrl.seq under same synchronization; serialize snapshot/switch and delta application.
- **来源**：raw R05-F4 / claims B2-C04

### C064 [CONFIRMED] Three independent OnceLock clocks mixed in EndpointSet timestamps, making idle-probe silence zero
- **审核事实**：Three private clocks exist: endpoints.rs now_ms (OnceLock at 745), http1.rs now_ms_common (1586), row_get.rs now_ms (811). http1/row_get pass their clock values into on_status/on_idle/on_connect_fail/on_success, while run_idle_probe.silent() and eject/recovery use endpoints.rs's clock. That clock is first initialised inside eject/recovery/silent(), long after the first HTTP call, so silent() = now - max(last_rx,start) saturates to 0; a NoReply probe sleeps dead_after then marks Healthy instead of ejecting, and Congested is never detected on this path.
- **核实证据**：crates/kvs3-common/src/s3/endpoints.rs:418,468,504,546-584,586-622 (silent at 594-597),741-747; http1.rs:1584-1588,1910,1925,2045,2063-2065,2165-2200; row_get.rs:294-327,489-530,675,774,798-813
- **建议修复**：Use one shared monotonic clock across endpoints.rs/http1.rs/row_get.rs/engine or have EndpointSet own all timestamps/accept relative durations; never mix OnceLock bases.
- **来源**：raw R06-F3 / claims B2-C17

### C081 [CONFIRMED] GC data deletes bypass delete_checked quarantine/audit
- **审核事实**：gc_tick's tombstone purge calls deleter::delete_on directly (gc.rs:958) with no lock or policy check; the delete_mode=audit and deletes_allowed() quarantine guards exist only in delete_checked (deleter.rs:73-80). gc.rs's only delete_checked call is ns-reclaim meta deletion (360). No gc_tick-level audit/quarantine check or test exists.
- **核实证据**：crates/kvs3-kvcat/src/gc.rs:958 (delete_on), 360 (delete_checked); crates/kvs3-kvcat/src/deleter.rs:47-62,65-86; state.rs:1811-1825
- **建议修复**：Route GC deletes through delete_checked/CP-12 delete_round enforcing deletes_allowed and audit policy across all callers. | Route all GC data-bucket deletes through delete_checked or explicit quarantine/audit guard and add a single guarded entry point. | Route all GC purges through delete_checked or enforce guards inside delete_on; add tests asserting zero S3 deletes in audit/quarantine.
- **来源**：raw R08-F1, R11-F2, R20-F3 / claims B3a-C01, B3b-C21, B5c-C03

### C082 [CONFIRMED] GC delete planning state/gen-blind; republish during DELETE loses object
- **审核事实**：Due tombstones are removed from the due index under a write lock (gc.rs:677-795), targets resolved under a read lock (806-861), DELETE issued with no lock (958), then only `matches!(obj.state, Tomb{..})` is rechecked before purge (1010-1045). insert_present_impl's Tomb branch (state.rs:923-951) flips any Tomb to Present with no claim or in-flight-delete check. ObjState has only Present/Tomb.
- **核实证据**：crates/kvs3-kvcat/src/gc.rs:677-795,806-861,958,1010-1045; crates/kvs3-kvcat/src/state.rs:87-91,682-687,836-951
- **建议修复**：Implement CP-12 take_due/still_deleting/settle with Deleting state, durable intent, generation recheck, and explicit publish/delete conflict handling.
- **来源**：raw R08-F2 / claims B3a-C02

### C084 [CONFIRMED] Reconcile blind-deletes HEAD-404 and invalid-metadata objects
- **审核事实**：reconcile_ns pushes HEAD-404 keys (non-temp, non-truncated) into invalid_keys (reconcile.rs:193-199) and invalid-metadata keys into both orphan_keys and invalid_keys (205-212); after the listing loop it physically deletes them via delete_checked with no re-HEAD/generation/claim recheck (250-275). Design CP-13 says 404 must be ignored and invalid metadata becomes Tomb(Orphan).
- **核实证据**：crates/kvs3-kvcat/src/reconcile.rs:193-212,235-249,250-275; design dev-docs/review_r5/design/catalog.md:1515-1518 (CP-13 table), CP-13-T1
- **建议修复**：Ignore HeadOutcome::Missing; convert invalid metadata to Tomb(Orphan) handled by CP-12; never batch physical deletes from earlier HEAD/list observations.
- **来源**：raw R08-F4 / claims B3a-C04

### C096 [CONFIRMED] persist_v2_ns skips empty shards, resurrecting purged objects
- **审核事实**：persist_v2_ns skips shards with no records (continue) so their ShardRec in MANIFEST keeps referencing the old checkpoint; recover_v2 loads every shard with n>0 from MANIFEST. purge() removes objects from st.objs, and no production v2 WAL PURGE exists, so a restart after purge resurrects the deleted keys.
- **核实证据**：snapshot.rs:658-706 (empty-shard skip 692-705); state.rs:739-769 purge; persist2/runtime.rs:563-575 recover loop
- **建议修复**：Write empty checkpoints for all 256 shards (n=0, base_seq=current) or encode purges in WAL; add delete-persist-recover test.
- **来源**：raw R08-F16, R09-F2 / claims B3a-C16

### C102 [CONFIRMED] recover_v2 ignores missing shards; manifest.prev fallback never populated
- **审核事实**：recover_v2: for shards with n>0 and GET 404 it loops manifest.prev (never populated anywhere) and ignores the recovered flag (let _ = recovered), continuing with an empty shard and Ok. A shard that decodes with error fails the whole namespace via ?. No truncated/fork_seq signal is produced.
- **核实证据**：persist2/runtime.rs:563-599 (prev loop 579, let _ = recovered 598, decode ? 569); format.rs:173,199 prev only initialized; grep .prev -> only runtime.rs:579
- **建议修复**：Maintain manifest.prev (last 4 generations); search retained generations on 404/decode error; if none valid mark shard empty with truncated/fork_seq=0 and trigger rewrite. | Fail closed or restore from recorded previous generation; populate/rotate manifest.prev on manifest commits; add test deleting/corrupting one shard.
- **来源**：raw R09-F5, R20-F6 / claims B3a-C25, B5c-C06

### C106 [CONFIRMED] export-v1 CLI lacks lease/confirm/target/readback safety and shadow demotion
- **审核事实**：export-v1 branch (main.rs:910-999) has no LEASE check, no HEAD/size cap (put max_body 1<<30 at :967), no readback, no MANIFEST role=shadow write, ignores dry_run, and PUTs state-latest unconditionally. Bucket confirmation is skipped when --force is set (and also when no --bucket/--confirm-bucket is given at all). --target has no parse arm -> 'unknown argument' exit 2.
- **核实证据**：crates/kvs3-kvcat/src/main.rs:44-92 (arg parser, no --target), :910-916 (force/bucket check), :967 (1<<30), :972-999 (unconditional put); persist2/runtime.rs:841-895 export_v1_json (no size check).
- **建议修复**：Implement CP-11 §10: enforce LEASE/confirm-bucket, parse --target, size/readback checks, set MANIFEST role=shadow, honor --dry-run, clean v1 WAL.
- **来源**：raw R09-F11 / claims B3a-C29

### C108 [CONFIRMED] v2 boot marks transient errors Failed and skips seq rotation/truncation handling
- **审核事实**：In v2 mode load_ns_boot_once maps every recover_v2 Err except 'no v2 MANIFEST' to BootLoadErr::Failed (transient GET/LIST errors are stringified via `?`). On Ok it returns loaded_to_ns_state immediately with truncated=None, skipping seq rotation/reset_log/snapshot clearing done on the v1 path (~1972-1979). boot.rs treats Failed as Gate::Failed with a 60s retry loop. finish_loaded does not rotate seq either.
- **核实证据**：snapshot.rs:1868-1891 (v2 branch), :1972-1979 (v1 rotation), persist2/runtime.rs:556 (`?` on load_manifest), format.rs:287-297, boot.rs:262-305, boot.rs:167-176 finish_loaded.
- **建议修复**：Return structured transient vs corrupt errors; map transient to Loading retries; apply seq rotation/reset on v2 boot; propagate manifest truncated/life/role into NsState gating.
- **来源**：raw R09-F13 / claims B3a-C31

### C109 [CONFIRMED] state_format switch/role/life/promotion/v1-freeze guards not implemented
- **审核事实**：No code reads Manifest.role/life/truncated for gating (only persist_v2_ns sets role). persist_v2_ns sets role=shadow/primary from state_format whenever it differs, with no digest compare. No v1-frozen freeze or promote symbols exist. Under v1/shadow config a primary MANIFEST is ignored (v1 path loads); under v1 a v2-only ns falls to NsState::default() and returns Ok.
- **核实证据**：snapshot.rs:1868-1893, :683-691 (want_role), :1929-1932 (NsState::default()), persist2/runtime.rs:1015-1035 loaded_to_ns_state; grep for 'v1-frozen|promote|ownership' returns nothing outside tests.
- **建议修复**：Implement CP-11 §8 load/compare/CAS role matrix, digest comparison before promotion, v1 freeze to v1-frozen then delete, fail on role=primary under v1/shadow.
- **来源**：raw R09-F14 / claims B3a-C32

### C118 [CONFIRMED] No kvcat TLS listener; control plane serves plaintext HTTP
- **审核事实**：main.rs binds a plain tokio TcpListener (:368) and serves via axum::serve (:801, admin :753). kvcat Cargo.toml has no rustls/axum-server dependency (rustls exists only in the workspace for other crates). tls.rs is a file-watcher: validate_pair only checks substrings 'BEGIN CERTIFICATE'/'PRIVATE KEY'; cert_not_after_s is never assigned; no TLS metrics.
- **核实证据**：main.rs:700-727 (watcher only), :368, :801; crates/kvs3-kvcat/Cargo.toml:15-33; tls.rs:1-3 (module doc), :32-44, :47-62, :12.
- **建议修复**：Implement rustls TlsListener with handshake permits, cert/key pair and expiry validation, metrics, and fail closed when unavailable.
- **来源**：raw R10-F2 / claims B3b-C02

### C120 [CONFIRMED] Instance-token auth returns no Principal and never enforces identity binding
- **审核事实**：check_auth returns Result<(), Response> (no Principal). It verifies the HMAC over the X-KVS3-Instance header but never returns the identity; handlers (delta, claim, release, publish, register, heartbeat, report) use request owner/instance/path id without comparing. In require mode a matching shared token still ends with `if shared_ok { return Ok(()) }` (:236-238). No identity_mismatch/403 exists.
- **核实证据**：api.rs:190-243 (check_auth; :210 and :236-238 shared_ok returns; :215 header read), handlers :398-470, :518-582, :600-644, :685-749; grep 'x-kvs3-instance|identity_mismatch|Principal' only hits :215.
- **建议修复**：Return Principal from check_auth and reject any mismatched request identity with 403 identity_mismatch across handlers and delta query. | Reject shared tokens in require mode; derive expected instance id from request fields/path and compare to authenticated header identity; add negative auth tests.
- **来源**：raw R10-F4, R20-F2 / claims B3b-C04, B5c-C02

### C121 [CONFIRMED] AV-09 duplicate-instance rejection and 5 s replacement rules unimplemented
- **审核事实**：All core facts verified at HEAD c207e92. No `duplicate_instance` string exists anywhere in kvcat; only the engine maps that reason (engine lib.rs:2989). Design AV-09 (fleet.md:1246-1258) requires Admit{New,Same,Replaced,Duplicate} with 409 in a 5 s window.
- **核实证据**：crates/kvs3-kvcat/src/state.rs:3138-3148 (authority), 3277-3314 (register_with), 3513-3517 & 3601-3602 (revoke on boot change), 3533-3544 (duplicate_boot = same boot on OTHER instance id, not same-id duplicate); api.rs:685-711,713-750 (no 409 path); design/fleet.md:1246-1258.
- **建议修复**：Implement admit/duplicate 409 logic using last_heartbeat_ms and 5 s window in register/heartbeat; revoke only on Replaced. | Populate Authority from cfg/ns metadata; implement duplicate_instance 409 against live heartbeat window and atomically revoke old-boot claims; add tests.
- **来源**：raw R10-F5, R20-F18 / claims B3b-C05, B5c-C18

### C124 [CONFIRMED] AV-12 secret hot reload and rotation/restore commands are dead or absent
- **审核事实**：Verified: SecretFile has no non-test callers; load_token_files runs once in main before serving; engine loads catalog_token once when constructing KvcatClient; rotate-token/restore print 'not available in this build' (exit 78); issue-token is not a recognized subcommand; rebuild prints ok:true without doing work.
- **核实证据**：crates/kvs3-kvcat/src/main.rs:35-42 (subcommand match), 850-853 (not available), 854-872 (rebuild stub); config.rs:428-445; secret.rs:6-12,50-74 (no callers outside tests/secret.rs); engine lib.rs:2886-2904, 3246; api.rs:27-45 (no rollback route); grep secret_generation → none.
- **建议修复**：Wire a periodically reloaded SecretFile holder with 0600 and key-length validation, implement AV-12 subcommands/rollback route and secret_generation metrics. | Wire SecretFile watchers into kvcat config/auth and engine catalog token (mtime/inode/length poll, retain last good); implement 401 single reload+retry; export secret_generation; add rotate-token/issue-token.
- **来源**：raw R10-F11, R20-F10 / claims B3b-C11, B5c-C10

### C132 [CONFIRMED] Takeover serves Active before authoritative reload, losing acknowledged writes
- **审核事实**：become_active sets Role::Active inside acquire_once (lease.rs:756) before main spawns takeover_reauthoritative. role_mw then admits writes; publish is not gated by takeover quarantine (only tombstone claims/deletes are). takeover_reauthoritative reloads each ns and does map.insert, wholesale replacing NsState, discarding writes accepted in between.
- **核实证据**：lease.rs:748-760; main.rs:289-307 (spawn after acquire); api.rs:80-87 (role_mw admits on Active); snapshot.rs:1432-1457 (map.insert at 1450, persist at 1454); state.rs:1811-1825 & 2803 (quarantine only affects Tomb/deletes).
- **建议修复**：Gate all ns ReadOnly/Loading until takeover_reauthoritative completes; set Active only after reload+fence+persist, and fail closed on reload errors.
- **来源**：raw R11-F1 / claims B3b-C20

### C133 [CONFIRMED] Mount-derived write-meter device "major:minor" cannot be parsed, closing write gate
- **审核事实**：device_for_volume returns "major:minor"; block_stat_path then stats /dev/<name> or the literal string, neither of which exists for e.g. "253:0" (ls /dev | grep -c ':' → 0 here), so every mount-derived source errors → judge Failed after 30 s → WRITE_GATE_METER_WRITE blocks claims/heartbeat write grants. Template sets smart_log with no [features] smart_devices.
- **核实证据**：dwpd.rs:281-291 (block_stat_path), 302-313 (device_for_volume → "major:minor"), 331-355 (read_write_meter fallback to volumes), 254-266 (judge 30 s); state.rs:3409-3434 (set WRITE_GATE_METER_WRITE on Failed), 3641, api.rs:548-550; deploy/kvcat/kvcat.toml:21-25; kvcat.service:27 PrivateDevices=yes.
- **建议修复**：Accept major:minor by parsing and reading /sys/dev/block/{major}:{minor}/stat, or return a resolvable device path; add mount-derived unit test. | Configure explicit smart_devices and allow devices in unit (or sysfs lookup), make block_stat_path accept major:minor, and add template config/meter tests.
- **来源**：raw R11-F3, R16-F3 / claims B3b-C22, B5a-C03

### C136 [CONFIRMED] AV-08 multi-bucket config accepted but runtime is single-bucket
- **审核事实**：features.buckets is validated (config.rs:538-560) but only allowed_bucket (state.rs:1905-1907, used at 3194 as register allowlist) reads it. main.rs:277-285 creates one LeaseClient for cfg.s3_bucket; authority() (state.rs:3138-3148), persist (snapshot.rs:673-680), rules (rules.rs:105) and readyz (boot.rs:530 buckets: None) all use s3_bucket. No BucketRt/BucketSet/anchor_mismatch anywhere. max_objects, delta_log_max_changes, ckpt_round_s, reconcile_pages_per_s, ha, read_focus, rule_bucket exist only in features.rs parsing; hier_share (shares.rs:161) has only test callers.
- **核实证据**：config.rs:367-380,538-560; state.rs:1905-1907,3194,3138-3148; main.rs:277-285; boot.rs:530; snapshot.rs:673-680; features.rs:121-156,218-256; shares.rs:161 (callers: tests/shares.rs only)
- **建议修复**：Implement BucketRt/BucketSet with per-bucket anchored leases, anchor_mismatch, ns routing, shares and readyz, or reject multi-bucket config. | Implement each behavior or reject/flag unsupported with warning/metric; wire buckets()/hier_share into per-bucket allocation and accounting; add behavior tests, not parser-only.
- **来源**：raw R11-F6, R20-F11 / claims B3b-C25, B5c-C11

### C139 [CONFIRMED] timeline_history never populated; fork_seq always 0 and stale timelines accepted
- **审核事实**：record_timeline (state.rs:1737) has no production caller (only tests/state.rs:1413-1414); timeline_history stays empty. fence::safe_seq (fence.rs:16-26) returns 0 for empty history, so safe_seq_for is always 0 and heartbeat fork_seq (state.rs:3656) is 0; timeline_acceptable returns `history.is_empty() || ...` (state.rs:1793) so any timeline passes. main.rs:293-294 stores st.timeline without recording. register uses safe_seq_for(0) (state.rs:3271). Delta only checks timeline_acceptable (api.rs:435-443), no since>safe_seq 410. persist2 manifest.history (runtime.rs:778) is never fed into state (history_pairs only in tests).
- **核实证据**：state.rs:1737-1795,3271,3656; fence.rs:16-26; api.rs:435-443; main.rs:293-294; persist2/runtime.rs:778-786; format.rs:236 (history_pairs, test-only)
- **建议修复**：Record timeline transitions and fork_seq on takeover/reload, seed from MANIFEST on boot, and implement delta 410 timeline_changed check. | Call record_timeline on every timeline transition/recovery; use RegisterRequest.timeline for fork_seq; pass client timeline to delta and return 410 when since>safe_seq.
- **来源**：raw R11-F9, R08-F19 / claims B3b-C28, B3a-C19

### C147 [CONFIRMED] Non-ASCII sig / lone-surrogate hint fields raise instead of rejecting
- **审核事实**：_check_common_fields rejects sig only if non-str/empty/control-char (hints.py:152-154); tenant.encode('utf-8') at hints.py:133 is unguarded. verify_hint calls hmac.compare_digest(sig, expected) on str (hints.py:183,187). Repro at HEAD: sig='é'*64 → TypeError 'comparing strings with non-ASCII characters is not supported'; tenant='\ud800' → UnicodeEncodeError from tenant.encode. Callers request_state.py:353-355 (ReqState.parse) and gateway/plugin.py:49 do not catch. Default trust_client_hints='signed' (config.py:295).
- **核实证据**：python/kvs3/hints.py:133,152-154,183,187; request_state.py:353-355; gateway/plugin.py:49; config.py:295
- **建议修复**：Validate sig as 64 ASCII hex chars and UTF-8 encodability, or catch UnicodeError/TypeError in verify_hint returning bad_fields; add non-ASCII/surrogate tests. | Validate sig as 64 lowercase hex chars or compare ASCII bytes in try/except; return (False,'bad_sig') on Unicode/TypeError; add non-ASCII and wrong-length tests.
- **来源**：raw R12-F1, R14-F1 / claims B4a-C01, B4b-C01

### C148 [CONFIRMED] Default v1 tentative path suppresses waiting after HIT and allows HITs after RETRY
- **审核事实**：_lookup_v1 sets st.v1_hit_or_retry=True on every HIT (vllm_tier.py:736-737). _v1_tentative returns None when the flag is set (668-672), converted to MISS at 744-746 without calling _try_wait. After a real RETRY (682) later present keys go through admit → HIT (727-737), no suppression. Repro with default features (admission_bw=v1, read_exec=v1): k1 present + k2 tentative → k1 HIT, k2 MISS, tentative_probe calls=0; k1 RETRY then k2 present → k2 HIT.
- **核实证据**：vllm_tier.py:668-672,682,727-737,744-746; request_state.py:248; features.py:103,105; tests/vllm_contract/test_scan.py:15-21
- **建议修复**：Track retry separately from hit; call _try_wait on first tentative even after earlier HITs; after RETRY return MISS for remaining step lookups without caching/FFI; add sequence tests.
- **来源**：raw R12-F2 / claims B4a-C02

### C150 [CONFIRMED] sync_chain/prefix_info cache misses same-length position rewrites and main uses id(ctx)
- **审核事实**：sync_chain returns early when chain_synced and len(positions) unchanged (request_state.py:309-310), bypassing PrefixChain.sync's same-length tail check/_rebuild (request_state.py:140-150). prefix_info keys its cache on (id(positions), len) or ('ctx', id(ctx)) (264-265,271-274). Repro: positions {k1:4,k2:8}→{k1:4,k3:8} leaves chain [k1,k2], prefix_info stale, index_of(k3)=None; direct PrefixChain.sync correctly yields [k1,k3]. On vLLM main ReqContext is per-call (EN-27), so id(ctx) always differs and the cache never hits.
- **核实证据**：python/kvs3/request_state.py:264-275,309-310,140-150; repro /tmp/opencode/c150_repro.py; design tier-policy.md EN-27 (ReqContext rebuilt per call on main)
- **建议修复**：Track source revision or always run cheap sync tail check; invalidate prefix_info on any key/position change; replace id(ctx) with chain/req_id state; add DP16-3 tests via ReqState.
- **来源**：raw R12-F4 / claims B4a-C04

### C192 [CONFIRMED] RealContext leaves core check inputs permanently unpopulated
- **审核事实**：RealContext sets remote_build=None (413), numa=None (591), rdma=None (424), read_latency_p99_ms=None (420), read_throughput=None (421) and never reassigns them (grep confirms). main maps --cpu-bytes-to-use default 0 to None (627), so check_shm returns OK whenever /dev/shm is readable (187-195). build/numa/rdma_timeout/read_latency/read_throughput always SKIP in real mode.
- **核实证据**：scripts/kvs3_doctor.py:413,420-424,591,627; checks at :79-87,149-155,187-195,229-236,265-287.
- **建议修复**：Populate inputs from build/config/NIC/RDMA/probes; derive cpu_bytes_to_use from config; make missing inputs explicit SKIPs.
- **来源**：raw R15-F5 / claims B4c-C05

### C198 [CONFIRMED] serve.py vLLM config handling fails injection, validation, and flag forwarding
- **审核事实**：rootfs kvs3-serve.rewrite_args appends the config file verbatim to --kv-transfer-config with no engine_id/instance_id injection (grep engine_id in python/kvs3/{vllm_tier,compat,identity,config}.py → none). serve.load_and_lint runs TierConfig.parse on the whole file: verified 'kv_connector: unknown key' → ValueError → prepare_serve 78. It reads KVS3_CONFIG_FILE, not KVS3_VLLM_CONFIG; with only the latter set, code 0 and argv lacks kv-transfer-config/prefix-caching.
- **核实证据**：deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:84-104,127-154; python/kvs3/tools/serve.py:101-109,119-130,143-187 (168 env key); python/kvs3/config.py:23-29,69-75; Dockerfile:87
- **建议修复**：Parse full vLLM config; validate secondary tier with TierConfig; inject engine_id/instance_id; build --kv-transfer-config and prefix-caching flags; honor KVS3_VLLM_CONFIG/BIN.
- **来源**：raw R15-F11, R15-F12 / claims B4c-C11

### C199 [CONFIRMED] Rootfs probe/drain keep old semantics and tier_ready is unwritten
- **审核事实**：Rootfs _cmd_probe: live returns 10 only when pid is dead, otherwise 0 when /health is 200 (no /health_generate, no 180s logic); ready returns 0 on health 200 + alive, ignoring deep_ok; tier reads state['tier_ready'], which rootfs write_state never writes (keys: pid, port, engine_id, freed_bytes, started_at, draining) so it always returns 3. _cmd_drain sets draining=True and returns 0 without polling /metrics.
- **核实证据**：deploy/docker/rootfs/usr/local/bin/kvs3:158-163,166-198,201-215,146; rootfs opt/kvs3/bin/kvs3-serve:107-116; python/kvs3/tools/serve.py:133-140; tests/contract/test_en28_supervision.py:80-85
- **建议修复**：Delegate probe/drain to Python modules or port full truth table; populate tier_ready/deep_ok or query metrics; implement drain wait loop.
- **来源**：raw R15-F13 / claims B4c-C12

### C211 [CONFIRMED] Shipped token/credential ownership (root:root 0600) incompatible with non-root runtime users
- **审核事实**：kvcat.service:8-9 runs as kvs3-kvcat; kvcat.toml:7 says tokens are "0600, root:root" and read_token_file (config.rs:599-611) demands exact 0600 then read_to_string, so a root-owned file is EACCES for the service. Dockerfile:96 is USER 2000:0 while docker/README.md:51-58 installs creds/tokens root:root 0600 (its own :171-177 says 2000:0); install-deploy.md:321 uses -o root -g root under a comment saying owner=vLLM user; config.py:784-785 rejects creds not owned by euid. EnvironmentFile= (service:10) is mandatory; kvcat.toml:57 shows the optional '-' form.
- **核实证据**：deploy/kvcat/kvcat.service:8-10; deploy/kvcat/kvcat.toml:7,9-12,57; crates/kvs3-kvcat/src/config.rs:599-611; deploy/docker/Dockerfile:96; deploy/docker/README.md:51-58,173-177; docs/install-deploy.md:161-164,320-321; python/kvs3/config.py:784-785
- **建议修复**：Create token/cred files owned by runtime user (kvs3-kvcat or 2000:0) mode 0600, kvcat.toml 0640 root:kvs3-kvcat, fix README/install-deploy ownership, and add non-root read smoke tests. | Chown token files to kvs3-kvcat or accept group mode consistently, mark EnvironmentFile optional or required in docs, add install smoke test.
- **来源**：raw R16-F1, R16-F4, R10-F19 / claims B5a-C01, B3b-C19

### C212 [PARTIAL] vLLM watchdog and stop scripts invoke host kvs3 against container-private state; drain/port args broken
- **审核事实**：kvs3-vllm@.service:15 mounts /run/kvs3-serve as container-private tmpfs. kvs3-vllm-live@.service:7 runs host /usr/local/bin/kvs3 probe live; with no host state.json the rootfs CLI returns 3 (never 10), so docker kill never fires. vllm-stop.sh:9-10 silently skips drain when host kvs3 is absent; nothing installs the CLI on the host (Dockerfile:44 is image-only; no install doc for /usr/local/bin/kvs3 or /usr/local/lib/kvs3/vllm-stop.sh). The --port detail is wrong for the invoked binary: rootfs CLI _cmd_drain takes no --port; only python kvs3.tools.serve drain (serve.py:230-231) requires it.
- **核实证据**：deploy/vllm/kvs3-vllm@.service:15,19; deploy/vllm/kvs3-vllm-live@.service:7; deploy/vllm/vllm-stop.sh:6-12; deploy/docker/rootfs/usr/local/bin/kvs3:146-173,201-214; python/kvs3/tools/serve.py:228-234; tests/contract/test_en28_supervision.py:33-37
- **建议修复**：Run probe and drain inside the container via docker exec (or share state dir), make vllm-stop.sh handle missing container, align drain argparse, and test with fake docker. | Run probes/drain inside container via docker exec, or bind-mount shared state; add state-visibility test.
- **更正/准确表述**：Host watchdog and stop scripts invoke host kvs3 against container-private /run/kvs3-serve state (and the CLI is not installed on the host), so probe never returns 10 and drain never runs. The --port requirement applies only to `python -m kvs3.tools.serve drain`, not to the `kvs3 drain` wrapper.
- **来源**：raw R16-F2, R15-F15 / claims B5a-C02, B4c-C14

### C213 [CONFIRMED] iam-init --rotate leaves old access-key users active
- **审核事实**：--rotate sets ROTATE=1 (line 58), so old creds are not read (:279-284); new access keys get a random suffix (:286-293), creds files are overwritten (:295-296), then only add-user/set-user-or-group-policy for the new keys run (:364-371). No delete-user, set-user-status or list-users call exists anywhere in the script; old users remain enabled with their policies.
- **核实证据**：deploy/rustfs/iam-init.sh:58,279-296,348-371
- **建议修复**：Rotate secret on same accessKey or disable/delete old users after new account/policy succeeds; test old key 403, new key 200 on RustFS 1.1.0.
- **来源**：raw R16-F5 / claims B5a-C04

### C222 [CONFIRMED] Release publish job has no checkout step and calls missing deploy/verify-release.sh
- **审核事实**：The publish job (:189-216) has no actions/checkout step; its only artifact is release-signed downloaded into ./release (:196-199), which attest uploads from the `release` directory only (:183-187). It then runs deploy/verify-release.sh release (:204), a path that does not exist in the downloaded tree, so the step fails before any gh release call.
- **核实证据**：.github/workflows/release.yml:183-187,189-204
- **建议修复**：Add pinned actions/checkout with persist-credentials:false in publish (or ship script in signed artifact) before verify.
- **来源**：raw R17-F1 / claims B5a-C14

### C223 [CONFIRMED] cosign is never installed in release attest/publish jobs
- **审核事实**：attest (:177-182) and publish (:200-204) abort if `command -v cosign` fails; verify-release.sh:12 also requires cosign. No workflow or composite action installs cosign (only references are the two checks and sign/verify calls). The actions/runner-images Ubuntu2404-Readme.md installed-software list contains no cosign/sigstore.
- **核实证据**：.github/workflows/release.yml:177-182,200-204; deploy/verify-release.sh:12; .github/actions/setup (no cosign)
- **建议修复**：Install pinned hash-verified cosign or pinned sigstore/cosign-installer in attest and publish; document tool setup.
- **来源**：raw R17-F2 / claims B5a-C15

### C224 [CONFIRMED] Release artifacts uploaded via upload-artifact lose executable bits
- **审核事实**：build-a/build-b upload out-a/out-b with upload-artifact@v7.0.1 in default (zipped) mode (:67-71, :86-90); the v7 README (Permission Loss, line 464) states files are restored 0644 after download. The image job downloads them (:125-128) and build-image.sh --prebuilt dies at `[ -x "$KVCAT" ]` (:157-158); verify-release.sh:53 executes ./bin/kvcat. No step tars/chmods after download.
- **核实证据**：.github/workflows/release.yml:67-71,86-90,125-135,152-155; deploy/docker/build-image.sh:151-158,229-234; deploy/verify-release.sh:53
- **建议修复**：Upload tar with archive:false/bundle preserving modes and extract, or chmod +x expected binaries after download; add roundtrip CI check.
- **来源**：raw R17-F3 / claims B5a-C16

### C225 [PARTIAL] Publish glob skips nested release assets and publishes without draft/readback verification
- **审核事实**：`gh release create "$TAG" release/*` expands the shell glob non-recursively: verified with a stub gh that bin/, config/, sbom/, wheel/ directories are passed and nested files (bin/kvcat, wheel, sbom/*.json) are never enumerated; gh's AssetsFromArgs stats directories without filtering and upload fails reading them. The readback loop skips non-regular entries (:213-214). However current gh (runner has 2.106.0) creates a draft while uploading and deletes it on upload failure (cli/cli create.go:500-565), so 'created immediately instead of draft' is inaccurate; still, the workflow's hash readback runs only after gh has already published, contrary to delivery.md:1406.
- **核实证据**：.github/workflows/release.yml:205-216 (:211,:213-214); dev-docs/review_r5/design/delivery.md:1406; cli/cli pkg/cmd/release/create/create.go:500-565, pkg/cmd/release/shared/upload.go:36-70
- **建议修复**：Enumerate regular files recursively or upload explicitly; create draft, upload, read back/compare every hash, then publish; align notes.
- **更正/准确表述**：publish passes top-level directories to gh and never uploads nested assets, so the step fails (gh cleans up its draft); the workflow's readback skips directories and occurs after publication rather than before.
- **来源**：raw R17-F4 / claims B5a-C17

### C264 [CONFIRMED] kvcat rebuild false success; restore/rotate-token and rollback/none_hash routes missing
- **审核事实**：`kvcat rebuild` (main.rs:854-872) only checks the --bucket match, prints {"ok":true} and returns 0; no rebuild routine exists (only in-memory rebuild_indexes/rebuild_snapshot). `restore`/`rotate-token` print 'not available in this build' and return 78 (850-853). api.rs router (25-46) has no /v1/admin/ns/{ns}/rollback or /v1/admin/none_hash/reset (designed in fleet.md:1443/1469, tier-policy.md:2092). The CLI parser (44-94) exits 2 on unknown args, yet manifest_restore.sh:36 passes `restore --generation` and export_v1.sh:37 passes `export-v1 --out`. Handoff line 9 claims AV-12 implemented.
- **核实证据**：crates/kvs3-kvcat/src/main.rs:44-94,850-872; crates/kvs3-kvcat/src/api.rs:25-46; scripts/drills/manifest_restore.sh:36; scripts/drills/export_v1.sh:37; scripts/drills/rebuild.sh:35; design/fleet.md:1414-1469
- **建议修复**：Implement documented commands/routes or return nonzero not-implemented (never ok:true); align drill scripts; add CLI/HTTP integration tests asserting effects.
- **来源**：raw R20-F9 / claims B5c-C09

### C267 [CONFIRMED] Fencing degraded mode only metric/log; HA/v2 not blocked when conditional writes fail
- **审核事实**：main.rs:253-276: with lease != off, probe_fencing runs; Ok->fencing_mode=1, Degraded->fencing_mode=2 + eprintln, Unknown->eprintln only; execution then unconditionally builds LeaseClient and loops acquire_once. With lease=off (default) a probe stores fencing_mode (679-698) but nothing reads it: fencing_mode appears only at its stores and definition; readyz/write paths never read it. No process::exit(4) or flock fallback exists (design fleet.md:662 requires it). `ha` is parsed (features.rs:476-477) but never read; config validation does not enforce its prerequisites. AcquireError::Unsupported -> 'staying standby' loops forever (351-353). Probe cleanup delete (lease.rs:530) runs outside timeout_at and bypasses the deleter.
- **核实证据**：crates/kvs3-kvcat/src/main.rs:253-276,351-353,679-698; crates/kvs3-kvcat/src/lease.rs:384-540; crates/kvs3-kvcat/src/features.rs:476-477; crates/kvs3-kvcat/src/state.rs:1614; design/fleet.md:662; R5_DEV_PLAN.md:1052,1065
- **建议修复**：After fencing probe enforce degraded mode: require acquired flock for single-instance serving, refuse state_format=v2/HA/lease standby, validate configuration; add degraded-store test. | Handle verdicts: retry Unknown blocking writes, Degraded flock-only or exit 4, Unsupported fail clearly; gate writes/readyz on fencing_mode; put cleanup under timeout and sanitized deleter.
- **来源**：raw R20-F17, R11-F18 / claims B5c-C17, B3b-C35

## 2. 全部条目索引

按最终根因级 claim ID 排序；`审核` 列为 oracle verdict，`严重度` 为审核后严重度。每条完整事实、证据、影响与修复见 [FACTS.md](FACTS.md) 与 [dedupe/claims_deduped.json](dedupe/claims_deduped.json)。

| ID | 审核 | 严重度 | 标题 |
|---|---|---|---|
| C001 | CONFIRMED | high | Single 503 sets 1 s congestion flag and may_retry denies retry of that 503 |
| C002 | CONFIRMED | medium | One congestion event repeatedly shrinks ReadWindow up to five times over 1 s |
| C003 | PARTIAL | high | v2 ReadExec uses private TcpProber endpoint set disconnected from S3Store auth probe and pool clearing |
| C004 | CONFIRMED | high | No per-endpoint first-byte signal or header watchdog; blackhole GETs never eject endpoint in v2 |
| C005 | CONFIRMED | high | Rate meter is fed row-completion bytes instead of received bytes, distorting B and gap |
| C006 | CONFIRMED | medium | Retry budget charges resumed bytes as duplicates and omits row<bad and time checks |
| C007 | CONFIRMED | medium | submit accepts jobs while EXEC_BREAKER/EXEC_EP_DOWN are set; AllDown not set under core lock |
| C008 | CONFIRMED | low | first_get_ms misused as no-GET-sent proxy; pre-GET Abort classified Stopped and no submit-time feasibility check |
| C009 | CONFIRMED | medium | Remaining-byte accounting counts cancelled unissued rows of halted jobs, inflating ahead and demand |
| C010 | CONFIRMED | medium | DP-07 50 ms fallback permanently pins fleet_limit to 2 during catalog outage |
| C011 | PARTIAL | medium | DP-08 BwEstimator samples always rejected on HEAD kvcat because offer=None never falls back to grant |
| C012 | PARTIAL | medium | DP-08 Sample.blocked hardcoded 0 and rate timed from row issue, admitting throttled samples |
| C013 | CONFIRMED | medium | row_get/http1 stale pooled-connection defects: no liveness peek, resume retry blocked, dead ident check |
| C014 | CONFIRMED | low | Lane drops PermitGate guard before RowLease settles, reversing documented order |
| C015 | CONFIRMED | medium | read_exec engine tests are false-green and far below DP-04/DP-05 matrix |
| C016 | CONFIRMED | low | finish acquires control lock per successful key instead of one batch |
| C017 | CONFIRMED | low | Heartbeat get_permits_cap reports local max_inflight_reads, ignoring congestion window |
| C018 | CONFIRMED | high | Stale pooled-connection retry reissues RDMA GET into same slot while prior native transfer may be pending |
| C019 | CONFIRMED | medium | RDMA pre-send connect failures marked uncertain, blocking endpoint failover and quarantining slots |
| C020 | CONFIRMED | medium | Plain S3 501 or error decline without x-amz-rdma-reply is uncertain with no plain-HTTP retry |
| C021 | CONFIRMED | medium | read_response applies max_body to error responses, hiding probe 404 body as TooLarge/NoReply |
| C022 | CONFIRMED | low | Recovery GET probe accepts HTTP 200 with any body length despite requiring 16 bytes |
| C023 | CONFIRMED | low | Segment GET path never clears destination slots on validation failure, timeout, cancellation, or deadline |
| C024 | PARTIAL | medium | Legacy error classification contradicts R5: MAC mismatch reported corrupt and non-5xx errors feed breaker |
| C025 | CONFIRMED | medium | 401/403 credential refresh rebuilds S3Store/HttpClient/EndpointSet per key without single-flight |
| C026 | CONFIRMED | high | Segment read fails open on empty row.mac with mac_key configured and trusts unvalidated seg placement |
| C027 | CONFIRMED | low | Instance IAM omits s3:AbortMultipartUpload for RDMA PUT abort path |
| C028 | CONFIRMED | medium | Segment v1 PUT/delete permissions absent and 403 hidden as silent fallback |
| C029 | CONFIRMED | medium | Claim TTL derives from put_timeout_ms, not expandable DP-14 job deadline |
| C030 | CONFIRMED | medium | Advisory claim mode not converted to sync under write_partial_grant; 1s timeout discards prefix |
| C031 | PARTIAL | medium | DP-14 prefix-hole semantics missing: rows after busy/tombstoned/failed row still uploaded |
| C032 | CONFIRMED | low | Exact-overdraft job can skip all uploads because write_ready uses strict > |
| C033 | CONFIRMED | low | Prepaid partial-grant tokens leak when inner job exits early on closed/draining |
| C034 | CONFIRMED | low | DP-14 shrinkable deadline double-counts current job's bytes |
| C035 | CONFIRMED | low | note_put_congestion can increase PUT permit limit from 1 to 2 |
| C036 | CONFIRMED | medium | DP-14 busy/unclaimed/claim_retries/put_rate metrics and store_truncated logs missing |
| C037 | CONFIRMED | low | Sync claim retry ignores Retry-After and retries non-retryable errors with fixed backoff |
| C038 | CONFIRMED | low | Partial-grant suffix reports invalid keys as FAIL_SKIPPED instead of FAIL_LOCAL |
| C039 | PARTIAL | low | DP-14 test coverage is happy-path only, letting defects pass CI green |
| C040 | CONFIRMED | medium | Readiness bitmap race in set_block_bit and direct block-bit writers bypass hot bits |
| C041 | CONFIRMED | medium | Poisoned locks never enter FAILED and AV-06 test asserts opposite |
| C042 | CONFIRMED | high | Default v1 submit paths ignore closed/draining/FAILED; post-close submits hang, FAILED code wrong |
| C043 | CONFIRMED | high | start/close lifecycle lock held across allow_threads: GIL deadlock and start/close race |
| C044 | CONFIRMED | medium | Engine has no Drop implementation; prefault/RDMA lifetime unbounded on destruction |
| C045 | CONFIRMED | medium | start() failure path leaks prefault/executor state and can panic uncaught |
| C046 | CONFIRMED | medium | Engine FAILED state incomplete: ready stays 1, hot bits unrefreshed, live jobs not wound up |
| C047 | CONFIRMED | high | In-flight publish/release batches lost on cancellation; close only flushes one batch |
| C048 | CONFIRMED | medium | Critical background loops and executor tasks unsupervised; supervise mk() panic escapes |
| C049 | CONFIRMED | medium | FFI panic boundary incomplete; CompletionDebt can double-complete on post-accept panic |
| C050 | CONFIRMED | high | CS-05/DP-16 FFI missing and new JSON weights_version_file format incompatible |
| C051 | CONFIRMED | high | Engine cumulative counters re-emitted as fresh increments every get_stats scrape |
| C052 | CONFIRMED | medium | register_rejected_total emitted and counted twice per reason |
| C053 | CONFIRMED | medium | EN-14 descriptor/frame contract unimplemented: engine_metric_descs wrong shape, Emitter dead/broken |
| C054 | CONFIRMED | high | Presence delta batching corrupted by concurrent namespace switch/snapshot and clobbers ctrl.seq |
| C055 | CONFIRMED | medium | EN-22 logger is synchronous/blocking with global mutex, log_dropped counts suppression, log_level ignored, kvcat prints bypass it |
| C056 | CONFIRMED | medium | log_raw collapses engine logs to generic event 'log' empty ctx; req16/S3/job correlation and event catalogue missing |
| C057 | CONFIRMED | medium | EN-22 Python->Rust log bridge dead: _native.log_event unexported and Engine::log_event discards kv |
| C058 | CONFIRMED | medium | obs JSON line truncation panics on UTF-8 boundary and emits invalid/oversized JSON |
| C059 | CONFIRMED | low | engine_failed event fields passed in wrong argument order |
| C060 | CONFIRMED | medium | R5.1/DP-15 metrics missing or label-mismatched (object_seconds, admit_bandwidth_bytes_per_s, read_permits, control_lock_hot, publish_queue_len) |
| C061 | CONFIRMED | medium | Monitoring alert Kvs3ReadRetries can never evaluate: requests_total{op=get,result=ok} never emitted and labels mismatch |
| C062 | CONFIRMED | medium | Metric-registry consistency tests are false-green and miss actual metric defects |
| C063 | PARTIAL | low | identity.py emits unregistered secret_reload_failed_total swallowed by broad except and with unbounded file label |
| C064 | CONFIRMED | high | Three independent OnceLock clocks mixed in EndpointSet timestamps, making idle-probe silence zero |
| C065 | CONFIRMED | medium | Observe mode skips would_eject and Congested for silent/idle probe failures |
| C066 | CONFIRMED | medium | on_status never resets connect_fails, allowing non-consecutive connect failures to eject |
| C067 | CONFIRMED | medium | put_conditional still exists with silent default and weak fallback, contrary to AV-02 |
| C068 | CONFIRMED | medium | AV-04 presigned delete expiry unimplemented: sign_window unused, no presign_query, delete_objects lacks CallOpts |
| C069 | CONFIRMED | medium | Multi-endpoint failover skips HTTP error statuses for HEAD/LIST/PUT and legacy get_into |
| C070 | CONFIRMED | low | kvcat never installs DP-06 endpoint health and feature registry lacks endpoint_health |
| C071 | CONFIRMED | low | SO_RCVLOWAT reset result/state untracked; pool guard passed literal 1 |
| C072 | CONFIRMED | low | Memory conditional-write concurrency test is false-green |
| C073 | CONFIRMED | medium | CP-05 bf16 snapshot format undecodable by shared decoder and built synchronously on HTTP request path |
| C074 | CONFIRMED | medium | SE-02 canonical key validation absent: parse_key_id permissive, strict_parse bypass, no KeyId/NsId types |
| C075 | CONFIRMED | medium | proto.rs lags §3.4 wire fields and engine drops segmented tentative rows/ETA from kvcat deltas |
| C076 | CONFIRMED | low | describe_key misclassifies canonical epoch and v1-frozen keys |
| C077 | CONFIRMED | low | deletable_seg_key approves non-canonical segment object keys |
| C078 | CONFIRMED | low | SlotLease safe API with unsafe Sync allows data races and aliased &mut references from safe code |
| C079 | CONFIRMED | low | xxh3 dispatch fails non-x86 build and safe with_kernel(Avx2) executes AVX2 without CPU check |
| C080 | CONFIRMED | medium | Loom build broken (non-const loom AtomicU64 in static) and gate/publish have no loom models |
| C081 | CONFIRMED | high | GC data deletes bypass delete_checked quarantine/audit |
| C082 | CONFIRMED | high | GC delete planning state/gen-blind; republish during DELETE loses object |
| C083 | CONFIRMED | medium | GC tombstone and delta append use separate locks |
| C084 | CONFIRMED | high | Reconcile blind-deletes HEAD-404 and invalid-metadata objects |
| C085 | CONFIRMED | medium | Truncated reconcile misses Tomb restore and clears truncated after one pass |
| C086 | CONFIRMED | medium | Verify corrupt report short-circuits on matching HEAD metadata |
| C087 | PARTIAL | medium | Verify verdicts lack generation/reporter isolation |
| C088 | CONFIRMED | medium | CP-12 state machine dead; legacy 10-failure poison live |
| C089 | CONFIRMED | medium | publish_with_seq lacks SE-02 ownership/content checks |
| C090 | CONFIRMED | medium | Same-content durable-to-temp publish indexed with old t_store |
| C091 | CONFIRMED | low | Duplicate claim keys corrupt ClaimTable bitmaps |
| C092 | CONFIRMED | medium | Delta log ignores delta_log_max_changes and emits per-object seqs |
| C093 | CONFIRMED | low | settle_permits returns early when get_total==0, skipping PUT ledger |
| C094 | CONFIRMED | medium | v2 WAL damage/transient errors mishandled; boot ignores damaged_wal and gap lookahead |
| C095 | CONFIRMED | medium | apply_record replay lacks seq gates and records incorrect TOMB/FENCE semantics |
| C096 | CONFIRMED | high | persist_v2_ns skips empty shards, resurrecting purged objects |
| C097 | PARTIAL | medium | Namespace creation unbounded and bypasses cap/strict_ns |
| C098 | CONFIRMED | medium | Tests encode legacy behavior and omit new R5 paths |
| C099 | CONFIRMED | medium | No production v2 WAL/FENCE writes, shadow comparison or promotion |
| C100 | CONFIRMED | medium | persist_v2_ns rewrites all shards every cycle with nondeterministic ordering |
| C101 | CONFIRMED | medium | MANIFEST CAS retry drops pending updates and accepts competing manifest |
| C102 | CONFIRMED | high | recover_v2 ignores missing shards; manifest.prev fallback never populated |
| C103 | CONFIRMED | medium | Manifest::validate accepts empty/default manifests and unknown features |
| C104 | CONFIRMED | low | WAL/checkpoint decoders ignore min_reader and unknown record kinds |
| C105 | CONFIRMED | medium | ObjRec mapping/export loses segments, MAC, flags and truncates seg_off |
| C106 | CONFIRMED | high | export-v1 CLI lacks lease/confirm/target/readback safety and shadow demotion |
| C107 | CONFIRMED | medium | verify-shadow --all is a no-op and never compares digests |
| C108 | CONFIRMED | high | v2 boot marks transient errors Failed and skips seq rotation/truncation handling |
| C109 | CONFIRMED | high | state_format switch/role/life/promotion/v1-freeze guards not implemented |
| C110 | CONFIRMED | medium | Legacy namespace discovery drops mixed buckets and imports unowned namespaces |
| C111 | CONFIRMED | medium | Manifest copies unretained/unpaginated; recovery selects stale generation |
| C112 | PARTIAL | low | FENCE record codec disagrees with WAL record layout |
| C113 | CONFIRMED | low | V2Runtime open/recover mishandles prev_crc/next_wal and WAL LIST errors |
| C114 | CONFIRMED | low | Config validation omits CS-04 temp_grace_s and max_objects bounds; docs stale |
| C115 | PARTIAL | low | Non-boot loader skips v2-only namespaces and ignores WAL errors; test loads v1 |
| C116 | CONFIRMED | medium | takeover_reauthoritative calls persist_state_inner without persist_lock |
| C117 | CONFIRMED | medium | SE-03 admin_listen/tls_cert/tls_key ignored as unknown features |
| C118 | CONFIRMED | high | No kvcat TLS listener; control plane serves plaintext HTTP |
| C119 | CONFIRMED | medium | Admin routes remain on data router and admin_router is unreachable |
| C120 | CONFIRMED | high | Instance-token auth returns no Principal and never enforces identity binding |
| C121 | CONFIRMED | high | AV-09 duplicate-instance rejection and 5 s replacement rules unimplemented |
| C122 | PARTIAL | medium | Request validation omits namespace, identity, field, and list limits |
| C123 | CONFIRMED | medium | Auth and overload gating occur after JSON body extraction |
| C124 | CONFIRMED | high | AV-12 secret hot reload and rotation/restore commands are dead or absent |
| C125 | CONFIRMED | medium | Config accepts instance_tokens=require without fleet key and weak non-hex keys |
| C126 | PARTIAL | low | Secret redaction incomplete: Config serializable and Debug leaks tokens |
| C127 | CONFIRMED | medium | Instance flags endpoint in-memory only and 404 for unknown; admin_instances omits fields |
| C128 | CONFIRMED | medium | PUT admin/rules applies in memory and returns 200 when persistence fails; no force guard |
| C129 | CONFIRMED | low | Report uses boot.check_read despite mutating state |
| C130 | CONFIRMED | low | role_mw predates authentication and leaks leader/holder on 407/421 |
| C131 | CONFIRMED | medium | kvcat API/feature/TLS tests are false-green for SE-02/SE-03/AV-09/AV-12 gaps |
| C132 | CONFIRMED | high | Takeover serves Active before authoritative reload, losing acknowledged writes |
| C133 | CONFIRMED | high | Mount-derived write-meter device "major:minor" cannot be parsed, closing write gate |
| C134 | CONFIRMED | medium | CP-13 lifecycle state is helper-only; idle namespaces deleted immediately |
| C135 | CONFIRMED | medium | CP-13 sharded rate-limited reconcile and reconcile_pages_per_s unimplemented |
| C136 | CONFIRMED | high | AV-08 multi-bucket config accepted but runtime is single-bucket |
| C137 | CONFIRMED | medium | Graceful shutdown never calls release_once; lease slot never populated |
| C138 | CONFIRMED | medium | become_active writes flock without holding it and never retries |
| C139 | CONFIRMED | high | timeline_history never populated; fork_seq always 0 and stale timelines accepted |
| C140 | CONFIRMED | medium | Empty usage_volumes converted Failed to Ok; WRITE_GATE_METER_USAGE never set |
| C141 | CONFIRMED | medium | Suspended returns 503 for heartbeat/register; heartbeat ignores lease validity |
| C142 | CONFIRMED | medium | RULES not reloaded on takeover; multi-bucket copies unmaintained |
| C143 | CONFIRMED | medium | DWPD sliding window mishandles cumulative counter resets |
| C144 | CONFIRMED | medium | LeaseMode::Warn still flips role to Standby and returns 421 |
| C145 | CONFIRMED | low | DWPD/capacity calibration uses hardcoded 20x7.68 TB default vs measured statvfs |
| C146 | CONFIRMED | medium | Lifecycle/fencing/quotas tests false-green for production wiring |
| C147 | CONFIRMED | high | Non-ASCII sig / lone-surrogate hint fields raise instead of rejecting |
| C148 | CONFIRMED | high | Default v1 tentative path suppresses waiting after HIT and allows HITs after RETRY |
| C149 | PARTIAL | medium | v2 waits after admitting prefix and leaves wait_t0 stale when p.loads blocks _try_wait |
| C150 | CONFIRMED | high | sync_chain/prefix_info cache misses same-length position rewrites and main uses id(ctx) |
| C151 | CONFIRMED | medium | on_request_keys appends unaligned VMain keys to PrefixChain, desyncing indices |
| C152 | PARTIAL | low | VMain job.positions never used; load/store/cut rely on ctx getter |
| C153 | CONFIRMED | medium | ReadPolicy treats rows==0 as admissible with min_load_tokens=0 in throughput mode |
| C154 | CONFIRMED | medium | Stored KV events omit exists/skipped-present rows in non-coalesced path |
| C155 | CONFIRMED | medium | Coalesced store parts over-report transfer_bytes for exists/skipped rows |
| C156 | CONFIRMED | low | WritePolicy.plan emits duplicate keys/slots; test hides via set assertion |
| C157 | CONFIRMED | low | lookup_decisions_total hit suppressed by admission decision dedup |
| C158 | PARTIAL | low | PrefixChain.single_group never returns True after clear/rebuild |
| C159 | CONFIRMED | low | DP-17 prefetch removal incomplete and its test is vacuous |
| C160 | PARTIAL | low | Vacuous assertions and reduced coverage in tier unit tests |
| C161 | PARTIAL | low | Generated schema validator accepts configs TierConfig.parse rejects |
| C162 | CONFIRMED | medium | Python accepts https catalog URLs with control_tls=off while engine rejects |
| C163 | PARTIAL | medium | CS-04 durability_by_class default diverges across schema/Python, Rust, templates and docs |
| C164 | CONFIRMED | medium | gen_config freshness gate false-green for missing Rust/docs artifacts |
| C165 | CONFIRMED | medium | Rust engine hand-parses config; validate_config accepts configs Python rejects |
| C166 | CONFIRMED | medium | check_features.py not wired into CI and test never checks real docs |
| C167 | CONFIRMED | medium | docs/config-reference.md tables contradict implementation |
| C168 | CONFIRMED | low | kvs3-lint credential scan misses access_key/secret_key names |
| C169 | CONFIRMED | low | configure fingerprint OSError escapes as traceback/exit 1 instead of exit 2 |
| C170 | CONFIRMED | medium | configure check ignores stored features.fp_extras; --full-hash is no-op |
| C171 | CONFIRMED | low | configure generate output-path checks omit --kvcat-out collisions |
| C172 | CONFIRMED | low | Regex validation accepts trailing newline in bucket/model_fp/catalog_url |
| C173 | PARTIAL | low | Gateway accepts captured signed client hints without rid/replay check and re-signs |
| C174 | CONFIRMED | medium | Gateway tenant loader accepts empty API keys and missing secrets |
| C175 | CONFIRMED | medium | Weights ack boot always empty because KVS3_BOOT_ID is never set or passed |
| C176 | CONFIRMED | medium | WeightsVerifier._run_new wedges pending pairs after transient failures |
| C177 | CONFIRMED | medium | WeightsVerifier._run_new leaks subprocesses and submits stale fp under new signature |
| C178 | CONFIRMED | medium | Weights fingerprint subprocess PYTHONPATH off by one directory |
| C179 | CONFIRMED | medium | Non-UTF-8 secret/key files raise uncaught UnicodeDecodeError |
| C180 | CONFIRMED | medium | HintKeys secret handling diverges and skips file-permission validation |
| C181 | CONFIRMED | medium | Gateway X-Session-Id affinity lookup is case-sensitive |
| C182 | CONFIRMED | low | Gateway GET /v1/models forwards without upstream Authorization |
| C183 | PARTIAL | medium | SE-05/CS-05/EN-22/EN-14 tests are false-green, missing real integration paths |
| C184 | PARTIAL | low | obslog filter_kv drops designed weights_verdict fields content and dir |
| C185 | CONFIRMED | low | Docs still document gateway_sig and kvs3.tenant metadata |
| C186 | PARTIAL | low | identity.parse_registration_error mismatches actual kvcat 409 body |
| C187 | CONFIRMED | low | weights_version _read_acks exposes _begin.json as instance ack |
| C188 | CONFIRMED | medium | Doctor conditional-write probe collides with IAM probe key |
| C189 | CONFIRMED | medium | Doctor SigV4 signs bucket paths with trailing slash but sends none |
| C190 | CONFIRMED | medium | Doctor kvcat check probes healthz and hardcodes fencing/p99 |
| C191 | CONFIRMED | medium | Doctor permits check parses nonexistent metrics and cannot sum instances |
| C192 | CONFIRMED | high | RealContext leaves core check inputs permanently unpopulated |
| C193 | CONFIRMED | medium | Doctor cfg check returns OK for absent/invalid config and early-returns host checks |
| C194 | CONFIRMED | medium | Doctor kernel check uses unaligned memory and wrong MADV advice |
| C195 | CONFIRMED | medium | Doctor sysctl check passes because template is absent from image |
| C196 | CONFIRMED | low | Doctor 60s budget excludes RealContext collection and timeout_s is unused |
| C197 | CONFIRMED | medium | Doctor --role storage implements no storage checks |
| C198 | CONFIRMED | high | serve.py vLLM config handling fails injection, validation, and flag forwarding |
| C199 | CONFIRMED | high | Rootfs probe/drain keep old semantics and tier_ready is unwritten |
| C200 | CONFIRMED | low | Rootfs and package state schemas, clocks, and env vars diverge |
| C201 | CONFIRMED | low | probe_live cache is not single-flight and races on timeout state |
| C202 | CONFIRMED | low | serve.py drain CLI requires --port despite no-arg documented callers |
| C203 | CONFIRMED | medium | Hold compatibility mode is unwired and bypasses eid validation |
| C204 | CONFIRMED | low | describe.py keyspace asset missing from shipped image |
| C205 | PARTIAL | low | CLI integration lacks cli.py, doctor.py, console script, and rootfs commands |
| C206 | CONFIRMED | medium | Doctor and supervision tests are false-green for real paths |
| C207 | CONFIRMED | low | describe.py returns 2 for bad keyspace config despite advertising 78 |
| C208 | CONFIRMED | low | logs.py main return conditional is dead code and always 0 |
| C209 | CONFIRMED | low | K8s exec probes omit timeoutSeconds for multi-second probes |
| C210 | CONFIRMED | low | serve.prepare_serve ELOOP uncaught and --dry-run mutates state/shm |
| C211 | CONFIRMED | high | Shipped token/credential ownership (root:root 0600) incompatible with non-root runtime users |
| C212 | PARTIAL | high | vLLM watchdog and stop scripts invoke host kvs3 against container-private state; drain/port args broken |
| C213 | CONFIRMED | high | iam-init --rotate leaves old access-key users active |
| C214 | CONFIRMED | medium | Engine probes unauthorized legacy snapshot key; LP tap/LP-07 masks the 403 |
| C215 | CONFIRMED | medium | iam-init writes new credentials before admin API calls succeed, with no rollback |
| C216 | PARTIAL | medium | keyspace registry and Python key mirror diverge; LP-10 under-tests cells and seg2 since is wrong |
| C217 | CONFIRMED | low | Dockerfile defaults to hold and lacks HEALTHCHECK despite EN-28 serve/probe design |
| C218 | CONFIRMED | low | migrate-owner.sh masks RustFS restart failure and aborts with service stopped |
| C219 | CONFIRMED | medium | Release attestation omits SBOM/image-digest evidence and verify-release checks are shallow |
| C220 | CONFIRMED | medium | Build/nightly tooling unpinned: maturin lacks hash lock, actions float, nightly-rustfs lacks permissions/locked builds |
| C221 | PARTIAL | low | bucket-init silently skips durability/etag configuration on non-JSON HTTP 200 |
| C222 | CONFIRMED | high | Release publish job has no checkout step and calls missing deploy/verify-release.sh |
| C223 | CONFIRMED | high | cosign is never installed in release attest/publish jobs |
| C224 | CONFIRMED | high | Release artifacts uploaded via upload-artifact lose executable bits |
| C225 | PARTIAL | high | Publish glob skips nested release assets and publishes without draft/readback verification |
| C226 | CONFIRMED | medium | fetch_artifacts --baseline does not bind artifact to requested commit and fails open on hash file |
| C227 | CONFIRMED | medium | Nightly contract/RustFS suites lack gate.py manifests and invocation |
| C228 | CONFIRMED | medium | EN-01 gate protection files CODEOWNERS and ci/ruleset-main.json absent |
| C229 | PARTIAL | low | check_claims whole-file exemption hides design-cited performance claims in docs/config-reference.md |
| C230 | CONFIRMED | medium | EN-10 perf gate, nightly freshness and GP-09 hot-icount are not wired; hot.rs absent |
| C231 | CONFIRMED | low | Nightly-contract main-lane never fetches artifacts and ignores wheel install failure |
| C232 | CONFIRMED | medium | Red-proof registry trusted without archive/build-id/assertion validation |
| C233 | CONFIRMED | low | Version/dependency pinning parity and pip-audit coverage gaps |
| C234 | PARTIAL | low | fuzz/Cargo.lock is stale; fuzz builds and --locked metadata checks fail or run unlocked |
| C235 | CONFIRMED | low | Self-test checks are vacuous/false-green (perf_guard --test, loom planted defect) |
| C236 | CONFIRMED | low | check_prebuilt does not validate MANIFEST files map and accepts empty SHA256SUMS |
| C237 | CONFIRMED | low | mocks3 error body RequestId hardcoded to mocks3, disagrees with x-amz-request-id header |
| C238 | CONFIRMED | low | DeleteObjects requires s3:ListBucket before per-key s3:DeleteObject |
| C239 | CONFIRMED | low | mocks3 fault injection and stats bypassed on DELETE, multipart POST, non-first DeleteObjects keys |
| C240 | CONFIRMED | low | mocks3 does not persist bucket metadata across --data-dir restart |
| C241 | CONFIRMED | medium | mocks3 save_snapshot races concurrent mutations and shares one meta temp file |
| C242 | PARTIAL | low | mocks3 LIST omits LastModified and delimiter/CommonPrefixes |
| C243 | CONFIRMED | low | mocks3 GET/LIST clone full object bodies despite EN12-6 storage requirement |
| C244 | CONFIRMED | medium | RustFS fixture recorder records wrong cases and tests never consume recorded fixtures |
| C245 | REJECTED | low | FakeKvcat returns JSON from /snapshot while engine expects binary KVS3SNP2, making reload test false-green |
| C246 | CONFIRMED | low | benchpeer BodyStore::write_body double-advances pwrite offset on short writes |
| C247 | CONFIRMED | medium | benchpeer parse_query leaves query values percent-encoded, breaking prefix/token semantics |
| C248 | CONFIRMED | medium | benchpeer memory-table conditional PUT is not atomic across locks |
| C249 | CONFIRMED | medium | benchpeer applies PUT faults after inserting memory-table object |
| C250 | CONFIRMED | medium | KVCat harness waits on /v1/healthz instead of /v1/readyz |
| C251 | CONFIRMED | medium | Semantics suite has no RustFS reset and test_list_09 assumes an empty shared bucket |
| C252 | CONFIRMED | medium | RustFS semantics suite never run in nightly and fault cases return early as passing on rustfs |
| C253 | CONFIRMED | medium | loadgen audit hardcodes loadgen/loadgen credentials |
| C254 | CONFIRMED | medium | loadgen drive always emits valid:true with hardcoded env/artifact fields and no assertions |
| C255 | CONFIRMED | medium | EN-24 coverage ratchet never run in CI, check_coverage skips with exit 0, Python coverage unthresholded |
| C256 | CONFIRMED | medium | EN-24 acceptance unmet in-tree: dead_code exemptions, oversized files, allowlists, no unwrap lint |
| C257 | CONFIRMED | medium | Handoff claims kvs3-sim and EN-20/29/33 implemented; no crate or runners exist |
| C258 | CONFIRMED | medium | Chaos Runner never evaluates scenario checks and no workflow runs chaos |
| C259 | CONFIRMED | medium | EN-21 e2e matrix never executed and NIXL stub only substring-checked |
| C260 | CONFIRMED | low | EN-19 symbol snapshot drift undetected; snapshot contains extra OffloadingConnectorStats symbol |
| C261 | CONFIRMED | medium | EN-23 monitoring gate whitelists unexported metrics and kvcat --describe advertises them |
| C262 | CONFIRMED | medium | Contract tests assert absence of future proof/rollout/GA evidence, causing future false-red |
| C263 | PARTIAL | medium | R5 P1-P3 default feature flips absent; default deployment runs pre-R5 paths |
| C264 | CONFIRMED | high | kvcat rebuild false success; restore/rotate-token and rollback/none_hash routes missing |
| C265 | CONFIRMED | medium | CP-09 compact kernel not integrated; live directory uses legacy String kernel |
| C266 | PARTIAL | low | Real _native.Completion lacks merged field required by §3.3/CS-08 |
| C267 | CONFIRMED | high | Fencing degraded mode only metric/log; HA/v2 not blocked when conditional writes fail |
| C268 | CONFIRMED | medium | Capability advertisement omits bf16/seg2_read and advertises unimplemented mac_v2 |
| C269 | PARTIAL | medium | drain_jobs flushes stores then cancels queued PUTs; drain ignores flush_ms/publish queue |
| C270 | CONFIRMED | low | Duplicate claim reaper/verify loops in production |

## 3. PARTIAL / REJECTED 明细

### 3.1 PARTIAL

| ID | 标题 | 审核修正摘要 |
|---|---|---|
| C003 | v2 ReadExec uses private TcpProber endpoint set disconnected from S3Store auth probe and pool clearing | With endpoint_health=on, v2 reads use a private TcpProber EndpointSet whose unsigned GET / recovery cannot succeed against mocks3 (404; RustFS likely 403), so endpoints ejected via 10x500/502/504 or connect failures are never re-admitted; its hook ignores Ejected so idle pooled sockets are not cleared; S3Store keeps a second, divergent set. |
| C011 | DP-08 BwEstimator samples always rejected on HEAD kvcat because offer=None never falls back to grant | With a legacy kvcat that omits read_offer_bytes_per_s (offer=None), Sample.offer=0 and every BwEstimator sample is rejected; the design's grant>=0.9*link fallback is missing. Not triggered by HEAD-to-HEAD kvcat. |
| C012 | DP-08 Sample.blocked hardcoded 0 and rate timed from row issue, admitting throttled samples | Sample.blocked is hardcoded 0.0 and rate is timed from first row dispatch (includes permit waits), so throttled jobs produce low-rate 'valid' samples that lower cap; the 40 s raise schedule matches design and is not a defect. |
| C024 | Legacy error classification contradicts R5: MAC mismatch reported corrupt and non-5xx errors feed breaker | Legacy fetch_one_inner treats MAC mismatch as CORRUPT with corrupt report and feeds the breaker with timeout/connect/protocol/401/403/non-NoSuchKey-404/other non-200 errors; v2 maps 'mac' to LOCAL without corrupt report (no cooldown), and records breaker errors only for 408/429/5xx. |
| C031 | DP-14 prefix-hole semantics missing: rows after busy/tombstoned/failed row still uploaded | With write_partial_grant=true, the sync path lacks DP-14 hole semantics: rows after a Tombstoned claim or a failed upload still upload and publish (design requires stopping at the first tombstoned/failed row, finishing already-started uploads). Busy correctly does not stop later rows. No store_truncated cause=hole event is emitted. |
| C039 | DP-14 test coverage is happy-path only, letting defects pass CI green | DP-14 coverage under write_partial_grant is happy-path only (E1 scenario, misnamed dp14_u2); E2/E4/E5 and sync-path busy/hole/refund are untested. Busy/unclaimed mapping is tested only for the advisory claim mode. |
| C063 | identity.py emits unregistered secret_reload_failed_total swallowed by broad except and with unbounded file label | identity.py emits unregistered secret_reload_failed_total{file}; the inc succeeds silently and the failure surfaces as a KeyError at the next scrape in _fill_real_stats. Latent (loaders used only in tests without metrics); label cardinality is bounded by configured files; AV-12 secret_generation{file} gauge is unimplemented. |
| C087 | Verify verdicts lack generation/reporter isolation | Verify verdicts carry no generation and are applied without a content/generation recheck (only a Present-state check), so a republish racing the final lock acquisition can be tombstoned; reporter isolation is dead because note_reporter_verdict is never called. |
| C097 | Namespace creation unbounded and bypasses cap/strict_ns | Namespace creation is uncapped outside register; strict_ns is enforced only on GET snapshot/delta, so claim/release/publish/report(non-empty) create unknown namespaces and reads create them when strict_ns=false; segmap is read-only. |
| C112 | FENCE record codec disagrees with WAL record layout | FENCE codec disagrees with WAL layout: encode_fence_record output fails WalRecord::decode; decode_fence_record returns BadLength for real fence_ns records with holder<16 bytes and otherwise returns only the first holder_len-16 bytes (drops trailing 16). |
| C115 | Non-boot loader skips v2-only namespaces and ignores WAL errors; test loads v1 | Non-boot loader skips v2-only namespaces; v1 WAL LIST/GET failures are logged and deliberately treated as 'no WAL' (data loss is silent in the API result). Test v2_live_persist_and_load_paths exercises the v1 path since persist_all also writes state-latest. |
| C122 | Request validation omits namespace, identity, field, and list limits | Validation is partial: no owner/instance charset or length checks, no len/xxh3 validation (Class/Durability silently default), no caps on release/segmap/report lists, and ClaimExt/HeartbeatExt decode failures silently fall back to defaults. Namespace checks exist only via opt-in strict_ns on snapshot/delta; claim TTL is clamped (claims.rs:229). |
| C126 | Secret redaction incomplete: Config serializable and Debug leaks tokens | SE-03 redaction is unimplemented (no Secret newtype; Credentials and SecretFile derive Debug; Config is Serialize with plaintext tokens; Config Debug exposes access_key). Exposure is latent: the only Config serialization is Config::default() in --describe. |
| C149 | v2 waits after admitting prefix and leaves wait_t0 stale when p.loads blocks _try_wait | In v2, wait_t0 is not cleared when the step boundary or in-flight loads interrupt the wait; the subsequent _replan (v.ok → _end_wait('hit') or _try_wait) counts load/step time into waited, inflating tentative_wait_seconds and setting wait_over prematurely. Prefix HIT followed by RETRY for the tentative key is intended DP-10 behavior. |
| C152 | VMain job.positions never used; load/store/cut rely on ctx getter | VMain.job_position is dead code; load/store/cut derive positions from the ctx getter and ignore job.positions. A None-returning getter yields pos 0/empty parents/cut 0; a ctx without the getter crashes submit_load/_on_load_failed with AttributeError. |
| C158 | PrefixChain.single_group never returns True after clear/rebuild | PrefixChain.single_group is never restored after a multi-group mismatch, permanently disabling the chain fast path (index_of falls back to prefix_info; VMain.sync_chain returns False), but the next successful on_request_keys re-sets chain_synced so the request leaves the discover path. |
| C160 | Vacuous assertions and reduced coverage in tier unit tests | Same claim, except the RETRY-after-HIT case is at tests/vllm_contract/test_scan.py:14-21 (file is 53 lines), not :114-121; it is contract-level, with no unit test. |
| C161 | Generated schema validator accepts configs TierConfig.parse rejects | The generated schema validator is laxer than TierConfig.parse (null sections, partial prefill_cost, zeros for >0 fields) and so is not a faithful gate, but every lint/doctor path runs TierConfig.parse afterwards; the gap affects EN-26 parity goals, not current lint results. |
| C163 | CS-04 durability_by_class default diverges across schema/Python, Rust, templates and docs | Rust default, its tests, docs and deploy templates diverge from CS-04's all-durable default, but because Python to_json always sends an explicit all-durable map, the engine's temp default applies only to direct EngineConfig construction/validate_config, not to tier-driven or rolling deployments. |
| C173 | Gateway accepts captured signed client hints without rid/replay check and re-signs | plugin.rewrite itself accepts any validly signed hint for the tenant without rid/replay/digest binding and re-signs it, but the example gateway strips kv_transfer_params before calling it, so the shipped server is not exploitable; the gap only affects integrators calling plugin.rewrite on unsanitized bodies. |
| C183 | SE-05/CS-05/EN-22/EN-14 tests are false-green, missing real integration paths | Tests bypass real boundaries: obslog test fakes a non-existent module-level _native.log_event; fenced-weights FFI (fp_request/submit_weights_fp) and examples/gateway/server.py have zero tests; metrics tests use synthetic values; HintKeys polling thread and key-file permissions untested. Hint expiry and rid-binding are covered. |
| C184 | obslog filter_kv drops designed weights_verdict fields content and dir | obslog._EVENT_KV['weights_verdict'] omits content/dir (inconsistent with tier-policy.md:710), but weights._publish writes all fields into the text msg, so no data is lost in emitted logs today; the whitelist gap is latent, not an active data loss. |
| C186 | identity.parse_registration_error mismatches actual kvcat 409 body | identity.parse_registration_error (test-only, no production callers) does not parse kvcat's JSON 409 body; ns_id/ns_limit and non-whitelisted descriptor fields fall to 'conflict' instead of 'ns_id'/'descriptor', while bucket/row_bytes match by substring. Rust register_field_reason maps ns_id to 'ns_id'. |
| C205 | CLI integration lacks cli.py, doctor.py, console script, and rootfs commands | pyproject lacks [project.scripts] and kvs3.tools.cli/doctor modules, so EN-13 (cli registry, console script, rootfs forwarding to cli) and EN-22 (`kvs3 logs`) are unmet; rootfs `kvs3` returns 2 for logs, while doctor works in-image only via a documented script fallback. |
| C212 | vLLM watchdog and stop scripts invoke host kvs3 against container-private state; drain/port args broken | Host watchdog and stop scripts invoke host kvs3 against container-private /run/kvs3-serve state (and the CLI is not installed on the host), so probe never returns 10 and drain never runs. The --port requirement applies only to `python -m kvs3.tools.serve drain`, not to the `kvs3 drain` wrapper. |
| C216 | keyspace registry and Python key mirror diverge; LP-10 under-tests cells and seg2 since is wrong | keyspace.py and ci/keyspace.toml diverge: LP-10 follows the python table and skips 17 cells the shipped policies already allow; the TOML (not python) marks seg2/seg-v1 since R5.1, so gen_iam --release R5.1+ would grant seg2 before the designed R5.5. |
| C221 | bucket-init silently skips durability/etag configuration on non-JSON HTTP 200 | bucket-init.sh intentionally (per migration-r3.md) skips durability/etag with exit 0 when the admin durability GET returns non-JSON 200; the auto-detect cannot distinguish a 1.0.x server from a misrouted 200 response on 1.1.0, which conflicts with README's '1.1.0 requires admin steps'. |
| C225 | Publish glob skips nested release assets and publishes without draft/readback verification | publish passes top-level directories to gh and never uploads nested assets, so the step fails (gh cleans up its draft); the workflow's readback skips directories and occurs after publication rather than before. |
| C229 | check_claims whole-file exemption hides design-cited performance claims in docs/config-reference.md | Config-reference.md is exempt by design, leaving its 实测 line :148 unregistered; the h2d claim is a target registered elsewhere. no-claim reasons are only length-checked and the duplicate-id path is untested. |
| C234 | fuzz/Cargo.lock is stale; fuzz builds and --locked metadata checks fail or run unlocked | fuzz/Cargo.lock is stale (metadata --locked exit 101; root-dep lists miss futures for kvs3-common and crc32fast/hmac/sha2 for kvs3-kvcat) and CI/nightly fuzz builds run unlocked. |
| C242 | mocks3 LIST omits LastModified and delimiter/CommonPrefixes | mocks3 LIST lacks LastModified and delimiter/CommonPrefixes, and MemoryStore/mocks3 carry no last_modified, so ListEntry.last_modified is None against mocks3 and kvcat's 7-day WAL retention (snapshot.rs:413) is bypassed/untestable there. CP-13 (planned, not yet landed) schedules this fix. |
| C263 | R5 P1-P3 default feature flips absent; default deployment runs pre-R5 paths | Feature registries sit at §3.6 'introduced' (R5.0) values and deploy templates carry no features block, so default deployments run pre-flip paths; most flips are design-gated on pending KPI evidence, but `lease` defaults to `off` instead of the §3.6 introduced `warn`, and AV-03/AV-02 protections are inactive by default. |
| C266 | Real _native.Completion lacks merged field required by §3.3/CS-08 | Real _native.Completion lacks the §3.3 `merged` field and the mock/real contract has drifted (tests only check the mock), but this is unimplemented CS-08 (P5) scope: the engine merges no jobs today and per-part bytes are not amplified. |
| C269 | drain_jobs flushes stores then cancels queued PUTs; drain ignores flush_ms/publish queue | drain_jobs flushes buffered rows into the PUT queue then immediately cancels queued PUTs, and engine drain ignores flush_ms; the publish-queue half of the claim is overstated since publish_loop/close flush pending publishes asynchronously. |

### 3.2 REJECTED

- **C245 — FakeKvcat returns JSON from /snapshot while engine expects binary KVS3SNP2, making reload test false-green**
  - 审核事实：decode_snapshot_bytes (snapfmt.rs:154-181) explicitly falls back to JSON when the body lacks the KVS3SNP2 magic ('JSON backward compatibility', line 1). FakeKvcat returns {ns,seq,keys,filter:null,built_at_ms}, which deserializes into proto::Snapshot; fetch_snapshot's ns check passes (lib.rs:2817-2823) and apply_decoded_snapshot runs (lib.rs:1525-1546). The reload/apply path is therefore exercised. Residual weakness: the test only asserts snapshot_calls and read_ready, not the applied result.
  - 备注：Refuted by reading the decoder; raw_timeout performs no content-type check (kvcat_client.rs:703-716). No test run needed.
  - 原报告 claim：FakeKvcat /snapshot returns JSON, but the engine decodes KVS3SNP2 binary; the 410 reload test only checks snapshot_calls and read_ready, so it passes though decoding fails.

## 4. 归档索引与复现

- `raw/reviewer-01..20.{md,json}`：20 份独立 reviewer 原始报告，`raw/all_findings.json` 为 336 条原始 finding 汇总。
- `dedupe/merge-B*.json`：分领域一阶段归并；`dedupe/global_merge.json`：跨批重复组；`dedupe/stage1_claims.json`（321 条）与 `dedupe/claims_deduped.json`（270 条）。
- `fact_audit/batches/`：18 批（F02 因 provider stream 错误拆为 5 条/1 条重试）审核输入；`fact_audit/F*.json`：每批原始 verdict；`fact_audit/verdicts.json`：270 条统一 verdict。
- `support/build_report.py`：生成本报告/`FACTS.md`/`SUMMARY.json`；`support/verify_archive.py`：校验 20 reviewers → 336 raw findings → 321 stage1 → 270 deduped → 270 verdicts 的覆盖一致性；校验结果在 `support/audit_checks.json`。
- 复现命令（在仓库根）：`python3 dev-docs/review_r5/code-review-2026-12-30/support/verify_archive.py`（应 exit 0，`ok: true`）。本次归档生成时已执行；`audit_checks.json` 记录各计数与错误列表。
