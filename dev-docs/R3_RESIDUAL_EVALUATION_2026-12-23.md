# R3 非阻塞残余项独立评估与综合审核（2026-12-23）

方法：4 个独立子代理分别分析 (1) GET/loopback/RDMA、(2) 大 delta 与持久化 dirty、(3) GC 删除/积压、(4) 微分配；主代理对其证据做代码复核、交叉去重，并做了一次干净的 loopback 复测（修复了 `benches/loopback_bench.py` 中把 Python 槽位校验放进计时区间的缺陷）。下表的“性能影响”均按 HEAD `adf7b34` 的实现与实测，不沿用被污染的旧 loopback 数字。

## 0. 综合评分总览

| 原残余项 | 性能/正确性影响（量化） | 证据强度 | 改进强度/ROI | 建议优先级与成本 | 触发条件 |
|---|---|---|---|---|---|
| 1. loopback 数字受 mocks3/harness 干扰；GET 固定开销 ~50µs | **测量影响高；生产影响低**。旧 1MiB/4MiB 数字中 Python 校验占 ~14%/43%，且旧 50µs 固定开销来自旧 64B 的 69µs 推算。干净复测：64B **11–18µs/obj**（mocks3 服务端 10–11µs，引擎固定项约 **1–7µs**）；1MiB **0.17–0.28ms/obj（3.5–5.9GiB/s）**；4MiB **0.68–0.94ms/obj（4.2–5.8GiB/s）**。11.5GB/s 满链路下元数据占比：20MiB ~<1%、1MiB ~1–2%。 | 中→强（干净复测+代码/alloc 计数） | 测量修复：高；引擎微优化：低–中 | **测量已修（高）**；引擎热路径微优化仅在小对象高 QPS 且 CPU 受限时做（成本中） | 1MiB/≤64KiB 高 QPS、perf 显示锁/分配占比 >3% |
| 2. 大 retire 单条 delta JSON；?format=json 兼容 | **条件性高风险**。1M 对象 retire 单条 delta ≈70MB > 引擎 64MiB `MAX_RESPONSE_BODY`：引擎 delta 循环无日志地 1Hz 重试、kvcat 每秒重复合并/序列化（读锁 0.3–0.8s、瞬时 ~300MB、常驻 ~430MB peak）；心跳会清 catalog_down 标志，故不会停写而是持续重试；恢复靠 8000 条日志推进或重启。下一次操作触发阈值 ≈96 万 removes（67B key）/≈30 万 adds；`?format=json` 仅测试/人工使用（1M≈4.2MB、瞬时~15MB、5–15ms，生产≈0）。 | 强（64MiB 常量+路径+单测/测试缺口明确；1M 内存/耗时为中/推算） | **高/成本低**：`delta()` 合并超阈值直接返回 `TooFarBehind` 走 410→二进制快照重载（~30 行）；retire 分片/限流可选 | **下轮优先**；ops-runbook 立即补“百万对象 retire 后引擎不更新需重启/等 410” | 在线引擎 + ≥~96 万对象 retire / 净变更超过阈值 |
| 3. 持久化 dirty 仅按 seq | **性能影响无；正确性影响低（窄窗口）**。seq 唯一递增点确认；非 seq 状态中 claims/frontier/t_access/grace/purge/write_enabled 均可重建/自愈；**descriptor 的 `fill_none_hash` 在无后续 seq 变化时永不落盘**（连优雅停机也跳过），使 none_hash_fp 跨实例检查与 descriptor_max_epoch 兜底在极窄故障组合下退化；不代表对象数据丢失。全量 dirty 会撤销 R3 的“无变更不写”。 | 强（代码+已有测试固化 seq-only 语义） | descriptor-only dirty：中；其他仅文档 | **下轮低成本**（~30–50 行+2 测试）；不采用全量 dirty；文档明确软状态可重建 | 只读/空闲 ns 发生 register/fill_none_hash 后重启；或未来调小 ns_reclaim_idle |
| 4. GC S3 删除 1000/批顺序 | **稳态低；紧急/大批量中**。实际天花板是 5s tick + 2000/tick = **400 obj/s**；串行 2×1000 仅在单批 L≥0.5s 时明显。1M 积压：现状约 42–92min（L=50ms–3s）；独立 worker 在服务端 341→1818 obj/s 时为 49→8–17min；但 RustFS 1.0.7 删除/回收吞吐未实测，且 20MiB 对象下 400 obj/s 已 ≈10.5GiB/s 物理流量。正常写入 ~50 obj/s，默认 2000/tick 有 2–8× 余量。 | 中（代码/公式强，服务端吞吐弱，1.0.7 未测） | 观测+退避：高/低；worker/并发：中/中，需门控 | **下轮先做指标(due backlog/delete_errors/延迟)与失败退避**；并发/worker 先做 warp delete 实测再定；不盲目调大参数 | 可观测积压 >2–5 万、delete_errors>0、写阻断窗口不可接受；服务端并发实测可扩展 |
| 5. 微分配（Presence/header/queue_access/meta JSON 及同族项） | **20MiB：全部 <1%**；**≤64KiB 高 QPS：合计 8–20% 单核**。实测：presence 读查询 **0 alloc**（15–163ns），插入 1 String（内存 119–153B/key vs RawKey 78–103B，省 25–35%）；响应 header GET 13–19 alloc/0.65–0.93µs、PUT 7 alloc/0.35µs；请求头+SigV4 GET 33 alloc/1.6–2µs、PUT 68 alloc/3.7–4.5µs；`queue_access` 52ns/obj + kvcat ~0.35–0.4µs/access，**但 `REPORT_BUF_CAP=4096` 在 >4096 成功 GET/s/实例时静默丢弃 access（GC/LRU 准确性风险）**；`submit_put` meta：N=1/128/2048 分别为 1.7/0.58/0.70µs/key、N=2048 ~1.5ms/job、6155 alloc；新发现 `submit_get` Vec<Vec<u8>> 提取 0.32µs/key（2048 键 655µs）；GET GetSpec 约 6 Strings (~0.2–0.3µs)，启用 MAC 时每对象重派生 SHA256。 | **强**（真实 _native 计时+自定义 allocator 计数） | 高：report drop/owned kid、meta typed FFI、submit_get packed；中：header 视图/SigV4；低：Presence RawKey（内存型） | **立即**：report 丢弃计数+owned kid（低）；**下轮**：submit_put typed（高）、submit_get packed、≤64KiB 高 QPS 的 header/签名；**可选/触发**：Presence RawKey（>50 万键）、GET GetSpec 借用、MAC 派生缓存 | >4096 GET/s/实例；store/load job ≥128 键；≤64KiB 高 QPS；Presence >50 万键；启用 mac_key_file |
| 6. TCP 内核拷贝与 RDMA/io_uring | **中低**。用户态整对象拷贝 0，仅 ≤8KiB 前缀有两次小拷贝；内核 socket→user 保留 1×N；`io_uring` **不能消除**内核拷贝（只省 syscall），`MSG_ZEROCOPY` 仅发送侧；RDMA 可省 CPU 但既有数据不增带宽（2.1–2.2 vs 1.9–2.3GB/s）。11.5GB/s 满链路估算内核拷贝+TCP ~0.8–1.9 核，元数据+xxh3 合计约 1.4–3 核/链路，14 核单实例通常非瓶颈。 | 事实强；CPU 核数为估算中；RDMA 收益数据来自既有记录中 | **实现 RDMA 低**（5–8 人周+，槽位 MR 注册/deferred_release 空实现/无损网络/NIXL 非默认）；文档补缺高/低成本 | **不做 RDMA**；**立即补文档**（README/architecture/protocol 缺“RDMA 未实现”说明）；保留 deferred_release 设计语义 | 真实 100GbE perf 显示 CPU/softirq 瓶颈且 RDMA 原型 CPU↓≥30%/吞吐不降/混沌通过；1MiB 高 QPS 核受限；NIXL 成熟 |

## 1. 逐项审核与关键证据

### 1.1 loopback 测量与 GET 固定开销（原项 1）
- 旧 `loopback_bench.py` 在计时区间内执行 `self.buf[start:start+row] != expected_slot(slot)`（每对象 2×N Python 分配/比较）：1MiB ≈0.152ms/obj（占旧 1.066ms 的 14%）、4MiB ≈0.636ms/obj（占旧 1.493ms 的 43%）、20MiB ≈9.25ms/obj；且 `wait()` 1ms 轮询、1-key/job、debug/release 混用、未保存 `_mock/stats`。
- 交叉复核：mocks3 GET 每次有 2 次整对象 clone（`memory.rs:96-103` 持全局 Mutex + `api.rs:252-253`），并有完整 SigV4 验证；因此 “loopback 被服务端主导” 方向正确。
- 主代理干净复测（服务端校验/零填充移出计时，release mocks3，0.2ms 轮询）：见 §0 表；证明引擎固定元数据项实际约 **1–7µs/对象**（64B 引擎 11µs vs 服务端 10µs），旧 “50µs” 不成立。已修复 `benches/loopback_bench.py` 的计时污染并在 `benches/profile_segments.py` 复测。

### 1.2 大 delta 与 ?format=json（原项 2）
- 强证据：`http1.rs:96` `MAX_RESPONSE_BODY=64MiB`，`read_response` 直接返回 TooLarge；`state.rs:1158-1196` 在 read lock 内合并/排序；`state.rs:1812-1826` retire 持写锁 clone 全部 present keys 并合并成单条 delta；`lib.rs:1469-1545` Err 分支仅设 catalog_down、无日志/指标，而 heartbeat 成功会清掉标志。 
- 触发边界（67B kid）：removes > ~958,698 即 >64MiB；adds > ~302k（ObjMeta JSON ~222B）同样超限。
- 复核局限：1M 的 wall-clock/内存为结构体尺寸+100k profile 外推；仓库无 1M retire 基准；生产当前单 ns 对象量远小于阈值，所以仍列“非阻塞/条件触发”，但下轮修复成本极低、收益确定。
- ?format=json：生产引擎不用（`kvcat_client.rs` 用无参数二进制路径），仓库仅测试/人工引用；1M 约 4.2MB JSON、瞬时 ~15MB、5–15ms；保持现状即可。

### 1.3 持久化 dirty（原项 3）
- seq 唯一递增点 `state.rs:265-275`；`persist_state` 仅比较 `persisted_state_seq==seq`（`snapshot.rs:133-146`）；优雅停机走同一路径；`snapshot.rs:770-808` 测试固化了该语义。
- descriptor 的 `fill_none_hash`（`state.rs:1435-1443` 调用 `ns.rs:139-153`）不 bump seq；重启后磁盘 descriptor 可缺 fp。仅影响 none_hash 跨实例防护与 epoch 兜底（前者需“已 fill→无 seq 变更重启→错误实例先注册”的窄组合）。
- 方案：descriptor-only dirty（~30–50 行）；不建议全量 dirty（会把每秒 report access/frontier 变成持续脏，每 300s 全量持久化，撤销 R3 优化）。

### 1.4 GC S3 删除（原项 4）
- 代码/公式证据见独立报告：5s tick+2000/tick = 400 obj/s 上限；每 tick 2×1000 串行；`gc_max_purges_per_tick` 新增；失败键按原 at_ms 回插头部会占预算；`trash_pending` 300s 固定窗口在高速率下存在 R2-32 风险。
- 重要更正：`purge` 不追加 delta（`state.rs:420`），与 delta 410 无关；正常稳态（~50 obj/s 写预算）不需要并发化；真正决定收益的是 RustFS 1.0.7 的 DeleteObjects 并发曲线与 trash 回收速率，仓库无 1.10.7 实测数据，必须先用 warp delete（batch 1000, 20MiB, concurrent 1/2/4/8）门控。
- 先做低风险高收益：指标（due backlog、delete_errors 口径统一、每批延迟/速率、GcReport 不丢弃）+ 失败退避/毒键隔离 + 参数校验/文档；worker/并发仅在实测 L≥0.5s 且服务端可扩展时做；任何提速需 obj/s+bytes/s 双限速并改 trash_pending。

### 1.5 微分配（原项 5）
- 独立 allocbench（真实 presence.rs 等价代码/真实 _native，release）给出了确定性 alloc 计数：Presence 读查询 0 alloc；响应头 BTreeMap 13–19 alloc；请求头+SigV4 GET 33/PUT 68 alloc；S3Store::get_into 整调用 59 alloc/12.5KB，put(9 meta) 124 alloc/33KB；submit_put meta N=2048 6155 alloc/774KB；submit_get 2048 键 655µs。
- 场景结论：20MiB 全部微项 <1%；1MiB 合计 ~1–3%（含请求头签名等新发现项）；64KiB/4KiB 高 QPS 合计 8–20%/20%+，值得改但不是当前 20MiB 路由的重点。
- 必须立即看的功能风险：`REPORT_BUF_CAP=4096` 静默丢弃（高 QPS 下 GC/LRU 视图不准），修 drop 计数器/owned kid/提高或 ring 化，成本低。
- 建议优先：submit_put typed FFI（保留旧 API，`Plan.meta` 惰性属性，N≥128 ~74µs→个位数 µs 级，Python/Rust 双端省 JSON/parse/3 alloc/key）；submit_get packed FFI（2048 键省 ~0.5ms/job）；响应头借用视图/签名合并（小对象 QPS 触发）；Presence RawKey（内存 25–35%，读已零分配，非优先）；GET GetSpec 借用（省 ~5 个 String/对象）；启用 MAC 时缓存派生 key（每 GET 去 SHA256+2 alloc）。Completion 转换不做。

### 1.6 TCP 内核拷贝与 RDMA（原项 6）
- 强证据：`perform_into` 标准 TCP read 直接写槽位（1×N 内核拷贝），整对象用户态 0 拷贝；RDMA 未实现（`rdma.rs` 桩、`release_token:0`、`await_releases` 空）。
- 修正：`io_uring` 仅省 syscall，不能消除内核拷贝；`MSG_ZEROCOPY` 是发送侧；只有 RDMA/AF_XDP 可省接收拷贝。RDMA 的代价/前置条件远超当前收益（槽位大区域注册、deferred_release 真实语义、NIXL 1.5/1.6 互通、无损网络、后置 xxh3 仍需 1.39ms/20MiB）。
- 文档缺口：README/docs/architecture/docs/protocol 无 “RDMA 未实现” 说明（仅 python/__init__.py docstring 有）；建议立即补文档/清理死代码，RDMA 立项需真实 100GbE perf 门控。

## 2. 建议执行顺序（综合 ROI）

1. **立即（低风险、行为正确性/文档）**：
   - report_buf 4096 丢弃计数 + `queue_access_owned` + 评估提高/ring cap；
   - ops-runbook 增加“百万对象 retire 后若引擎 delta 停滞，重启引擎/写入推进触发 410 重载”的排障提示；
   - README/architecture/protocol 明确 RDMA 未实现、当前仅 HTTP/TCP；
   - `loopback_bench.py` 计时污染已修（本提交）。
2. **下轮优先（低成本高确定性）**：
   - `delta()` 合并 key 数上限 → 返回 `TooFarBehind` 走 410 重载（防 64MiB 重试风暴）；retire 可考虑分片/写锁外化；
   - descriptor-only dirty 持久化；
   - `submit_put_typed`（保留旧接口）与 `submit_get` packed FFI（大 job 收益明确）；
   - GC 指标 + 失败退避/参数护栏；补 `gc_max_tombstones_per_tick` 配置文档。
### 执行状态（后续提交）
- 已完成“立即”项：`report_access_dropped` 指标 + `queue_access_owned`（消除 1 String/成功 GET）+ access 缓冲上限 4096→16384（约 1.5MB 最坏内存，覆盖 16k GET/s/实例，超限计数不再静默）；`vllm:kv_offload_rustfs_report_access_dropped` / `report_buf_access_len` 已加入指标定义；`ops-runbook` 增加百万对象 retire 排障与 report 丢弃告警；README/architecture/protocol 补齐 RDMA 未实现说明；`loopback_bench.py` 计时污染已修。
- 已完成“下轮优先”项：
  - kvcat：`delta_resync_max_keys`（默认 100000，0 关闭）在合并超过键数上限时立即返回 410 TooFarBehind，避免大 retire delta 越过引擎 64MiB 上限并复用快照重载；descriptor-only dirty（`meta_dirty_gen`）持久化（含并发置脏不丢、失败不标记、加载后跳过）；GC 指标（due backlog/批次/逐键错误/purged/poisoned/delete seconds）；失败键 5s→300s 指数退避、10 次失败隔离（毒键）且不占队头预算；配置 validate 范围与文档。
  - engine/Python：`submit_put_typed`（保留旧 JSON API 与惰性 `Plan.meta`；PutMetaStr 内联、typed 后 N=2048 submit-only 921→402µs、alloc 10255→4102）；`submit_get_packed`（GetJob packed arena；预打包 FFI 884→44µs / 20×，含 Python encode 实际路径 884→347µs / 2.5×，alloc 4104→115）；Python 有 hasattr 探测与旧 API fallback；134 tests 100% 覆盖。
- 已执行“条件/可选”组中门控通过/可安全落地项：
  - **GC 门控实测（真实 RustFS 1.0.7，隔离桶 1KB 对象）**：1000-key DeleteObjects 单批 7.8–8.8s，conc1 ~119 obj/s，conc4 ~236 obj/s（~2×，服务端饱和 ~237）；500-key 批 conc4 ~237 obj/s。门控通过，已实现 `gc_delete_concurrency`（默认 4，1..=16）与 `gc_delete_batch_keys`（默认 500，100..=1000）锁外并发批删除、backlog 时 GC 等待 5s→500ms（空闲仍 5s）；保留退避/毒键/并发 republish 安全检查与指标。按实测预期 purge 吞吐 ~91→210–237 obj/s（>2×）。
  - **GET/HTTP/SigV4 微效率**：GetSpec 改借用 + MAC 派生缓存每次启动一次（栈 `kv_mac_hex_with_key_into` 0 堆分配）；GET 200 响应头改为 httparse Header slice 直接借用校验（成功路径无 BTreeMap），PUT/delete/list 走 fast response；SigV4 复用 lower map/零小写分配、canonical 直接拼接、单 endpoint 不 clone extra。实测 alloc：sign GET 33→15、PUT 68→39；MAC verify 1→0 alloc；`get_into` 65→25、`put`(9 meta) 124→60、`request_into_parts` 25→4；sign GET/PUT 1.09→0.57µs / 2.58→1.82µs。
  - **Presence RawKey**：已在后续提交中实现（不再等待门控）：Presence 6 个集合改为 40B 内联 `PresKey`（36B raw key 零堆分配/零插入 alloc；canonical kid 零分配解析为同一 raw 键，非规范/长键安全 fallback），新增 `*_raw` 热路径 API 并迁移 GET/PUT/packed FFI 调用点；结构尺寸与互操作/边界测试覆盖，预计每键内存 119–153B→~78–103B（省 25–35%）。
  - **RDMA GET**：已在后续提交中实现软件全路径（不再等待生产 perf 门控）：`rdma.enabled` 配置；运行时 `dlopen("libnixl_capi.so")` 动态加载 NIXL 1.6 C API（agent + UCX backend + DRAM slot region 注册 + 本地 metadata base64），按 RustFS NIXL 线上协议发送签名 `x-rustfs-nixl-agent/metadata/buffer`；解析 `x-amz-rdma-reply` 200/206 + `x-amz-rdma-bytes-transferred` 的 Content-Length=0 回复，槽位响应后重算 xxh3/MAC；无 reply 走普通 HTTP body、501/decline 重试 plain HTTP；超时/IO/5xx 不确定态失败并登记 `release_token`（`released_tokens`/`await_releases` 真实实现，供 Python `deferred_release`）；指标与配置覆盖；本机以模拟 RDMA transport + 模拟服务端槽位直写测试覆盖全部路径（无 NIXL 库 fail-open、require 报错），真实 RDMA/NIXL 硬件联调需在生产环境按 RustFS nixl 构建/无损网络完成（验证机仅作功能冒烟，不作为生产硬件证据）。
  - **安全 RDMA PUT + 部署切换开关**：新增 `rdma.mode`（`http` 默认 / `get` / `rdma`）与环境变量 `KVS3_TRANSPORT_MODE`（优先覆盖，供部署在 HTTP/RDMA 间切换）；RDMA PUT 只通过 CreateMultipartUpload(HTTP)→UploadPart(RDMA 空体、NIXL READ 槽位)→验证 reply/bytes/ETag→CompleteMultipartUpload(HTTP) 暂存，绝不直接 PutObject RDMA（避免被拒时 0 字节毒对象）；拒绝/忽略/字节不符/4xx → Abort + HTTP PutObject 回退；uncertain 超时在任务内等待 transfer_timeout+margin 再 abort/回退；Complete 5xx/超时按失败不重放；PUT release_token 恒 0；新增 `rdma_put_*` 与 `rdma_mode` 指标；模拟 multipart RDMA 服务端测试覆盖成功/拒绝/不确定/模式切换/env 覆盖。

3. **条件/可选（需门控）**：
   - GC 独立 worker/批内并发：先做 RustFS 1.0.7 warp delete 并发/回收实测；
   - header 借用视图 + SigV4 分配合并、GET GetSpec 借用、Presence RawKey：仅在小对象高 QPS / 内存 >100MB / CPU profile 触发时；
   - kv_mac GET 派生缓存：启用 mac_key_file 时立即改；
   - RDMA：真实 100GbE CPU 瓶颈 + 原型 CPU↓≥30%/吞吐不降/混沌通过之后再考虑。
