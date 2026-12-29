# pkvrfs（kvs3）深度评审报告

- 评审对象：https://github.com/ipconfiger/pkvrfs ，提交 5018d01a28（只读快照）
- 报告日期：2026-12-22
- 评审方式：纯静态核查（环境中无 cargo/rustc/python3，无法编译或运行），逐函数追踪代码路径，并与 vLLM v0.35.0 源码、vLLM main 快照（2026-12-20）、RustFS 1.1.0 源码交叉核对。流程与统计见附录 B。
- 配套文件：`FACTS.md`（设计附录 E【待验证】项与额外集成事实的独立调查）。
- 文中代码位置一律写作仓库相对路径加行号；`vllm-0.35.0 …`、`rustfs-1.1.0 …` 指参考源码。所有耗时、核数、内存量如无特别说明均为静态估算，需实测的部分见第四节。
- 本报告只记录状态为 CONFIRMED（已确认）或 PARTIAL（部分成立，采用修正后的结论）的问题；UNVERIFIED 条目只列入附录 A。台账中各评审者对同一根因的重复报告已合并为一个问题编号，每个问题下列出全部台账 id，没有遗漏（对照表见各问题条目及附录 B）。
- **主代理逐行复核**：在多代理「评审 → 对抗核验 → 辩论裁决」之后，主代理又对下列结论逐行重读源码，全部成立。
  - **C-1**：读失败一律上报为 absent，最终删除对象。
    - vllm_tier.py:319-320 → lib.rs:1228-1233 一律以 `"404"` 上报 absent。
    - kvcat state.rs:639-649 对所有上报键执行 tombstone。
    - gc.rs 宽限期到期后执行 DeleteObjects。
  - **C-4 / EF-7**：gc.rs 中淘汰目标 `target=(usage-lw)*total` 每个 tick 重算，且不扣除已墓碑未删除的字节；每淘汰一个对象，都要在 `namespaces.write()` 下全表扫描一次。
  - **SE-1**：kvcat config.rs:3-4 默认监听 `0.0.0.0:7070`；kvcat_client.rs 只设置 content-type，从不发送 token。
  - **C-5**：report() 先拿 namespaces 写锁再拿 instances 写锁（state.rs:625、664）；heartbeat() 先拿 instances 写锁再拿 namespaces 读锁（state.rs:740、794），加锁顺序相反。
  - **C-6**：timer_loop 的半开探针 HEAD `_ns/<ns>.json`，要求返回 200（lib.rs:783-795）。该对象只在 kvcat 注册失败时才会写入（lib.rs:422-430）。而 `is_read_ready` 要求熔断器处于 Closed，数据面在 HalfOpen 期间不会产生样本。
  - **SA-1**：drain 最长只等 `max(put_timeout, get_timeout)+1s` 就返回（lib.rs:1323-1343），而 PUT 作业对多个键串行执行、没有总时长上界（put.rs:45-165）。
  - **EF-5**：心跳上报的 read_demand 恒为 link_bytes_per_s（budget.rs:79-81），因此加权 max-min 分配退化为 link/N 等分。
  - **I-1**：vLLM main 仅在 `_offloading_enabled = not spec.async_init` 为假时才调用 `on_workers_ready()`（offloading/scheduler.py:272、2038-2042）；而 compat.HAS_BG_INIT_HOOK 在 main 上为真，本层不会自启。
  - **I-2**：引擎 `finished_at` 用的是 `SystemTime::now()`（lib.rs:50-54），而 vLLM main 的 tiering/manager.py:901-904 计算的是 `finished_at - tj.submit_time`，其中 submit_time 取自 monotonic 时钟。
  - **BD-1**：仓库确实提交了 2.76 MB 的预编译 `python/kvs3/_native.abi3.so`，且 .gitignore 未排除。

---

## 结论摘要

### 问题 1：所有热链路是否全程 zero copy？

**否。** 只有 LOOKUP 路径不搬运载荷；GET、PUT 两条载荷热链路以及控制面快照链路都存在可以消除的拷贝。

| 链路 | 载荷是否零拷贝 | 可消除的拷贝（每对象） | 问题编号 |
|---|---|---|---|
| GET（S3 → /dev/shm 槽位） | 否 | ① 64 KiB 中转块 → body Vec 的 memcpy（20 MiB）；② body Vec 未按 Content-Length 预分配，9–10 次倍增扩容（realloc 拷贝 0.2–37 MB、约 5,120 次缺页、最终容量为对象的 1.6–1.78 倍）；③ 收完后单独一遍 xxh3（从 DRAM 再读 20 MiB）；④ 校验后 body → 槽位再 memcpy 一次（读写各 20 MiB） | ZC-1、ZC-2、ZC-4、ZC-3 |
| PUT（槽位 → S3） | 否 | ① `read_slot` 用 `to_vec` 把整行（16–20 MiB）拷到堆上，且发生在获取 `put_sem` 之前；② 内核发送拷贝（只能靠 MSG_ZEROCOPY / io_uring send_zc / RDMA 消除，非本轮必改） | ZC-5 |
| LOOKUP / 提交 / 完成（元数据） | 不涉及载荷 | PyO3 把 `Vec<Vec<u8>>` 参数逐字节提取（每个 36 B 键 36 次 Python int 转换）；每次查询把键格式化为 67 字符 hex String；写入元数据经 JSON 往返；numpy `int32` 逐个 `int()`。与设计中的 `Vec<&[u8]>` / `PyReadonlyArray1<i32>` 零拷贝接口不符，且全部在持 GIL 的 EngineCore 调度线程上执行 | ZC-7 |
| CONTROL（kvcat 快照/增量） | 否 | Fuse16 快照以 JSON 内嵌 base64 传输：引擎侧 5–6 次全量拷贝，kvcat 每次请求克隆全部键并 base64 编码 | ZC-6 |

量化（估算，见 1.5）：GET 侧 ZC-1～ZC-4 合计，除不可避免的内核拷贝（约 2.1 ms）外，每个 20 MiB 对象约 8.7–15.0 ms CPU、84–158 MB DRAM 流量；单实例线速（约 550 对象/s）时约 4.8–8.2 个核、46–87 GB/s 内存带宽。按设计改为「先校验响应头 → 直接 recv 进槽位 → 边收边算 xxh3」后，约 1.05 ms/对象（0.58 核）、约 21 MB DRAM/对象。

零拷贝改造在 vLLM v0.35.0 契约下是安全的：晋升（promotion）槽位在 `complete_write(True)` 之前对 vLLM 不可读，失败键会被立即释放；store 源槽位在 JobResult 被处理前一直被 pin。但前提是先修复 drain/close 的生命周期缺陷（SA-1、SA-2），否则无论是否零拷贝，槽位都可能在被复用后仍被读写。详见 1.6。

### 问题 2：其他效率问题（均已验证）

共 14 组（第二节），其中 high 8 组：

- **EF-1** absent 集合在每次 `maybe_present`/`is_absent` 时全表 `retain`，持 presence 写锁且不释放 GIL；一个 2048 键请求的首轮查找在 |absent|=1 万–2 万时让调度线程停顿约 0.1–0.25 s。
- **EF-2** dispatcher 把所有作业立即 spawn：SRPT、读优先于写、1024 队列上限全部失效；短请求被长请求拖慢数倍，准入估算系统性偏乐观。
- **EF-3** 单个 GET 作业在一个 tokio 任务内以 K_WAY=8 锁步 `join_all`，全部拷贝与哈希串行在一个 worker 上：单作业上限约 1.8–3.0 GB/s（链路 11.5 GB/s 的 16–26%）。
- **EF-4** 读预算 Q_max 可低于一行且无唤醒，等待者还占着信号量许可：整个 GET 路径可冻结到截止期。
- **EF-5** 读份额恒为 link/N_active：8 实例时 70B 模板任何 c=0 请求都不会被读准入，冷层对典型请求「只写不读」。
- **EF-6** 写令牌桶容量只有 1 s 且第一次不足就永久关闭该请求的写链：每个请求最多写入 5–7 个新块。
- **EF-7** kvcat GC 每淘汰 1 个对象就在全局写锁下全表扫描：模板规模下一轮要 2–10 天，期间 kvcat 等同宕机。
- **EF-8** kvcat 快照在全局写锁内同步重建、引擎只等 200 ms、增量日志只有 1200 条：规模化后实例陷入「410 → 过期快照 → 410」循环。

另有 medium 6 组：EF-9 kvcat 全局锁与周期性全表操作、EF-10 熔断器每样本全量排序、EF-11 Python 调度线程上的逐键/逐作业开销、EF-12 PUT 作业内串行且同步等待 claim/publish、EF-13 io.cpu_list 绑错线程、EF-14 连接池上限 8 且 io.connections 未生效。

### 问题 3：结构与实现问题（均已验证）

critical 5 组：

- **C-1** 任何读失败（截止期、超时、5xx、取消）都以 absent「404」上报，kvcat 不复核就打墓碑，60 s 后从 S3 删除有效对象。七名评审者独立报告了同一缺陷。
- **C-2** GET 返回非 404 的 4xx（凭据过期、时钟偏差 >15 min、IAM 错误）以及传输截断被判为 corrupt 上报且不计熔断：单个实例出问题即可删除全舰队热数据。
- **C-3** fenced 权重 epoch 栅栏失效：未栅栏实例也采纳新 epoch；启动先用无编号命名空间；kvcat 重启后 epoch 归零并复用旧权重的命名空间——会加载错误权重的 KV。
- **C-4** GC 淘汰目标不扣除已墓碑未删除的字节、逻辑/物理字节混用，宽限期内每个 tick 重复淘汰：模板规模多删约 19 个百分点，小集群或配置偏差时整库被删。
- **SE-1** kvcat 默认监听 0.0.0.0 且无鉴权，retire/report 等破坏性接口任何人可调用；而一旦开启 `auth_token`，引擎从不发送 token，整个冷层失效。

high 7 组：C-5 kvcat 两把锁顺序相反导致 ABBA 死锁；C-6 熔断半开探针探测一个正常部署中不存在的对象，熔断一旦打开就永不恢复（且截止期超时被计为错误，极易误触发）；SA-1 drain 最多等 21 s 即返回，违反 vLLM drain 契约；I-1 vLLM main 下引擎永不启动；I-2 vLLM main 下 `finished_at` 时钟域错误导致写入几乎全被丢弃；ST-1 / ST-2 引擎与 kvcat 的控制状态无界增长。其余 medium/low 见第三节。

### 修复优先级

**P0（上线阻断：删数据、错推理、挂死、安全缺口；未修复前不建议上线）**

| 顺序 | 问题 | 台账 id | 要点 |
|---|---|---|---|
| 1 | C-1、C-2（附带 I-7） | F1-01、F2-01、F3-01、F4-01、F5-01、F6-01、F7-01、F2-M-1、F7-M-02、F1-14 | 先止血：删除 `_on_load_failed` 中的 `mark_absent`；Completion 带逐键失败原因；只有 404 NoSuchKey 与完整 200 响应上的内容校验失败才上报；4xx/传输错误计入熔断并告警；kvcat 墓碑前 HEAD 复核或多实例佐证；配置层拒绝 https |
| 2 | C-4 + EF-7 | F2-02、F3-M-02、F6-M-05、F3-05、F5-06、F7-M-01 | 两者必须一起修：只修性能会让过度淘汰在 60 s 内整库清空 |
| 3 | C-3 | F4-M-1、F5-02 | 修复前不要启用 `weights_epoch=fenced` |
| 4 | SE-1 | F5-03、F6-09、F2-13、F7-14 | 引擎发送 Bearer token；admin 独立凭据；默认绑定内网 |
| 5 | C-5 | F2-M-2、F3-07、F5-04 | 统一加锁顺序，改动很小 |
| 6 | C-6 | F5-05、F6-04、F7-02、F5-M-6、F2-09 | 探针改为与对象存在性无关；截止期取消不计错误；PUT 成功也记样本 |
| 7 | SA-1、SA-2 | F1-07、F2-03、F4-02、F6-02、F7-03、F6-03、F7-08 | draining 标志 + 等到 active_jobs==0；close 先等 I/O；同时是零拷贝改造的前提 |

**P1（大幅影响性能、缓存有效性或与真实 vLLM 的契约）**

- 零拷贝改造：ZC-1、ZC-2、ZC-3、ZC-4（F1-02、F1-03、F3-13、F1-04、F1-08）与 ZC-5（F2-07），依赖 P0-7。
- 调度与预算：EF-1（F1-05、F2-05、F3-03、F5-M-4、F6-08、F7-06）、EF-2（F1-06、F3-08、F7-05）、EF-3（F3-02、F1-09）、EF-4（F3-04、F1-10）、EF-5（F3-M-01）、EF-6（F2-M-4、F4-06）。
- kvcat 规模化：EF-8（F2-04、F3-06、F5-07、F6-M-01）连同 I-9（F2-M-3）；ST-2（F5-08、F2-11、F3-15）。
- 引擎资源：ST-1（F2-06、F3-10、F5-M-2、F6-06）。
- vLLM main 兼容（若计划跟进 main）：I-1（F4-04）、I-2（F4-05）。

**P2（其余 medium / low）**

ZC-6、ZC-7、EF-9～EF-14、C-7～C-17、I-3～I-6、I-8、I-10、I-11、SA-3、SE-2～SE-5、ST-3、ST-4、BD-1、BD-2、TS-1～TS-3。其中建议优先处理：C-12（PUT 内存与 L5 死代码）、C-9（kvcat 启动对账阻塞监听、S3 调用无超时）、I-8（lockless 桶前提）、SE-2（客户端可自设写入类别）、TS-1/TS-2（补真实 vLLM 契约测试，否则上述问题会继续被 mock 掩盖）。

### 问题编号总表

| 编号 | 严重度 | 标题 | 台账 id |
|---|---|---|---|
| ZC-1 | high | GET 响应体先在私有堆完整缓冲（中转块→body memcpy） | F1-02 |
| ZC-2 | high | GET body Vec 未预分配：倍增扩容、mmap、缺页 | F1-03、F3-13 |
| ZC-3 | medium | 校验后 body→槽位再拷一次，约 4 ms 同步段不让出 | F1-04 |
| ZC-4 | medium | xxh3 收完后单独再读一遍，且构建未启用 AVX2 | F1-08 |
| ZC-5 | medium | PUT `read_slot` 整行 `to_vec`，且在拿许可之前 | F2-07 |
| ZC-6 | medium | 控制面快照 JSON+base64 多次全量拷贝 | F2-08 |
| ZC-7 | medium | FFI 元数据转换：PyO3 逐字节提取、hex kid、JSON 往返 | F1-M-01、F2-14、F1-15 |
| EF-1 | high | absent 全表 retain + presence 写锁 + 不释放 GIL | F1-05、F2-05、F3-03、F5-M-4、F6-08、F7-06 |
| EF-2 | high | dispatcher 立即 spawn，SRPT/读优先/队列上限失效 | F1-06、F3-08、F7-05 |
| EF-3 | high | GET 作业单任务执行 + K_WAY=8 锁步 join_all | F3-02、F1-09 |
| EF-4 | high | Q_max 可低于一行且无唤醒，等待者占许可 | F3-04、F1-10 |
| EF-5 | high | 读份额恒为 link/N_active，多实例下读准入几乎全拒 | F3-M-01 |
| EF-6 | high | 写令牌桶 1 s 容量 + 永久关闭写链 | F2-M-4、F4-06 |
| EF-7 | high | kvcat GC 每淘汰一个对象全表扫描（O(N·E)） | F3-05、F5-06、F7-M-01、F6-M-05、F2-02 |
| EF-8 | high | kvcat 快照锁内重建 + 200 ms 超时 + 1200 条日志 → 410 循环 | F2-04、F3-06、F5-07、F6-M-01 |
| EF-9 | medium | kvcat 全局写锁与周期性全表操作 | F3-M-03、F5-M-3、F3-15、F2-11 |
| EF-10 | medium | 熔断器每样本全量排序，与 read_ready 争锁 | F1-11、F2-10、F3-09、F5-M-8 |
| EF-11 | medium | 调度线程上的 Python 逐键/逐作业开销 | F3-14、F2-12、F3-17 |
| EF-12 | medium | PUT 作业内串行、同步等待 claim/publish | F3-12、F3-M-05、F2-09 |
| EF-13 | medium | io.cpu_list 绑到 EngineCore 主线程而非 I/O 线程 | F1-13、F3-11、F4-10、F6-05、F7-07 |
| EF-14 | medium | 连接池每 host 8 个空闲连接，io.connections 未生效 | F1-12、F3-16、F5-12 |
| C-1 | critical | 读失败一律上报 absent → 全舰队墓碑 → 60 s 后删除 | F1-01、F2-01、F3-01、F4-01、F5-01、F6-01、F7-01 |
| C-2 | critical | 非 404 的 4xx 与传输截断判为 corrupt，且不计熔断 | F2-M-1、F7-M-02 |
| C-3 | critical | fenced 权重 epoch 栅栏多处失效 | F4-M-1、F5-02 |
| C-4 | critical | GC 过度淘汰（不扣墓碑字节、单位混用、tick 重复） | F2-02、F3-M-02、F6-M-05 |
| C-5 | high | kvcat report/heartbeat 加锁顺序相反（ABBA 死锁） | F2-M-2、F3-07、F5-04 |
| C-6 | high | 熔断半开探针永不成功；截止期计为错误；p99 取最大值 | F5-05、F6-04、F7-02、F5-M-6、F2-09 |
| C-7 | medium | DeleteObjects 逐键错误被忽略 | F5-09、F2-15、F7-11 |
| C-8 | medium | pending_publishes 无上限、整批重发 | F5-10、F6-06 |
| C-9 | medium | kvcat 启动对账阻塞监听、S3 无超时、reconcile 误删/复活 | F5-11、F7-10 |
| C-10 | medium | PUT 侧状态映射错误 | F5-14 |
| C-11 | medium | DWPD 与容量计量失效，多 kvcat 重复计算 | F5-15 |
| C-12 | medium | PUT 内存不受控，L5 max_pending_bytes 是死代码 | F6-07、F2-12、F3-12 |
| C-13 | medium | NONE_HASH 跨实例核对不生效 | F4-11、F7-12 |
| C-14 | medium | 前缀/父链取自私有 `_offload_key_positions` | F4-12 |
| C-15 | medium | fenced 下 none_hash_fp 混入 ns_id，同 epoch 分裂 | F4-M-2、F5-M-1 |
| C-16 | low | epoch 切换不重置 presence，PUT 发布到新 ns | F2-17 |
| C-17 | low | 网关插件按字节分词且覆盖客户端 class | F6-16 |
| I-1 | high | vLLM main：未开 async_init 时引擎永不启动 | F4-04 |
| I-2 | high | vLLM main：`finished_at` 传 UNIX 秒，背压几乎全丢 | F4-05 |
| I-3 | medium | 模板背压水位与 vLLM 检测器语义不符 | F4-07 |
| I-4 | medium | 读取 OffloadingSpec 中不存在的属性 | F4-08 |
| I-5 | medium | instance_id 回落为 `inst-{id(self)}` | F4-09 |
| I-6 | medium | 预取连接器导入路径不存在、探测键域错误 | F4-03、F7-04、F2-16 |
| I-7 | medium | 配置接受 https 但客户端不支持 | F1-14、F6-10 |
| I-8 | medium | 违背 RustFS lockless 桶前提 | F5-13 |
| I-9 | medium | S3 快照回退桶名写死为 kvcat-meta | F2-M-3 |
| I-10 | medium | 部署模板与真实组件接口不符 | F7-09、F4-14、F5-18 |
| I-11 | low | warm-up 工具不设优先级、限制放错位置 | F4-15、F7-13 |
| SA-1 | high | drain 有界等待 21 s，违反 vLLM drain 契约 | F1-07、F2-03、F4-02、F6-02、F7-03 |
| SA-2 | medium | close/shutdown 不等在途 memcpy，随后被 munmap | F6-03、F7-08 |
| SA-3 | low | FFI/任务健壮性：锁 unwrap、任务 detached | F6-12 |
| SE-1 | critical | kvcat 无鉴权且引擎不发 token | F5-03、F6-09、F2-13、F7-14 |
| SE-2 | medium | 客户端可自设 kvs3.class/persist | F6-M-02 |
| SE-3 | medium | 数据面完整性/机密性薄弱 | F5-16、F6-10 |
| SE-4 | medium | 构造对象键使 kvcat 启动 panic | F6-11 |
| SE-5 | low | 文档泄露内网信息、默认口令、Debug 打印凭据 | F6-17 |
| ST-1 | high | 引擎控制状态无界增长 | F2-06、F3-10、F5-M-2、F6-06 |
| ST-2 | high | kvcat 状态无界增长（claims 等） | F5-08、F2-11、F3-15 |
| ST-3 | low | 配置/文档漂移、死代码被 allow(dead_code) 掩盖 | F6-15 |
| ST-4 | low | RDMA 只是未被引用的占位 | F1-16 |
| BD-1 | medium | 提交预编译 .so，CI 未接入，Python 版本不一致 | F6-13 |
| BD-2 | low | release 构建 opt-level=2/无 LTO/无 target-cpu；SigV4 每请求派生 | F3-18 |
| TS-1 | medium | tests/mock_vllm 与真实 vLLM 不一致 | F4-13 |
| TS-2 | medium | 生命周期/集成场景从未用真实 vLLM 测过 | F6-14 |
| TS-3 | low | mocks3 与 RustFS 1.1.0 行为差异 | F5-17 |

说明：F2-02、F6-M-05 同时包含「扫描性能」与「过度淘汰」两部分，分别在 EF-7 与 C-4 中讨论，严重度沿用台账（F2-02 critical 计入 C-4）；F2-09、F2-11、F2-12、F3-12、F3-15、F6-06、F6-10 也各有两部分，主条目与交叉引用已在相应条目中注明。

---
## 一、热链路 zero-copy 审计

### 1.0 说明

- 下列步骤表以各评审者的 hot_path_trace 为基础（GET 取 F1 的 28 步，PUT/LOOKUP/CONTROL 取 F2 的追踪），并已并入核验者的 trace_corrections 与 F3–F6 追踪中的补充；凡经核验更正之处，在备注中标「核验更正」或「核验补充」。
- 「拷贝类型」：无 / 内核→用户 / 用户→内核 / 用户态 memcpy / realloc 拷贝 / 哈希遍历（额外读一遍）/ 仅分配 / FFI·Python 转换 / 序列化。
- 「零拷贝」列：**否（载荷）** 表示对 16–20 MiB 对象体的可消除拷贝或额外遍历，是本节关注重点；「否（元数据）」表示每键几十到几百字节的转换；「不可避免」指 TCP 下必需的一次内核↔用户拷贝。
- 字节量按 20 MiB（20,971,520 B）行估算；部署模板行大小为 16–20 MiB，测试配置为 1,835,008 B。

### 1.1 GET 链路（S3 → vLLM CPU 主层 /dev/shm 槽位）

| # | 位置 | 操作 | 拷贝类型 | 字节量 | 零拷贝 | 备注 |
|---|---|---|---|---|---|---|
| 0 | python/kvs3/vllm_tier.py:194-226；python/kvs3/policies.py:59-98 | 调度线程上的 lookup 与读准入 | FFI 转换、仅分配 | 见 1.3 | 否（元数据） | 核验补充：加载链路的前半段，持 GIL 与 tiering manager 锁，是阻塞调度最明显的部分（EF-1、ZC-7） |
| 1 | python/kvs3/vllm_tier.py:228-241 | submit_load 入口：materialize 检查、keys 列表、deadline、登记 `_jobs` | 无 | 载荷 0；每键 8 B 引用 | 是 | 在 vLLM on_schedule_end 中执行 |
| 2 | vllm_tier.py:242-245；python/kvs3/namespace.py:106-110；python/kvs3/compat.py:40-45 | np.int32 的 chunk_ids 逐个 `int()`；构造引擎不读的 positions；`parents()` 对全部前缀键排序并重建 group_parent_map | Python 转换 | 每键约 44 B；2048 键约 1–1.5 ms | 否（元数据） | ZC-7（F1-15） |
| 3 | crates/kvs3-engine/src/lib.rs:1103-1165 | PyO3 提取 `Vec<i32>`/`Vec<Vec<u8>>`/`Vec<u32>`；持 queue 锁 clone parents、拷贝 pos | FFI 转换 | 每键约 72 次 Python int 转换 + 2–3 次小分配；2048 键约 1.9–6.3 ms | 否（元数据） | 核验更正：`Vec<Vec<u8>>` 是逐字节迭代提取，不是 memcpy（pyo3-0.23.5 sequence.rs:334-370、num.rs:307-311）；不释放 GIL（ZC-7） |
| 4 | lib.rs:804-846 | dispatcher：O(#queued) SRPT 扫描后立即 `tokio::spawn` | 无 | 0 | 是 | 无并发上限，SRPT 实际不生效（EF-2） |
| 5 | crates/kvs3-engine/src/get.rs:165-185 | run_get_job：每批 K_WAY=8 `join_all`（锁步） | 无 | 0 | 是 | 批屏障；整个作业的拷贝与哈希串行在一个 worker 上（EF-3） |
| 6 | get.rs:28-83 | fetch_one 准入：key_id hex String、槽位越界检查、get_sem 许可、Q_max 预算循环 | 仅分配 | 约 70 B | 是 | 核验补充：许可（get.rs:47）先于预算循环（:54）获取，等预算的任务占着许可（EF-4） |
| 7 | get.rs:84-97；crates/kvs3-common/src/key.rs:85-99；lib.rs:178-180 | get_s3（Arc clone）、current_ns_id（String clone）、object_key、timeout_at | 仅分配 | 约 3 个小 String | 是 | |
| 8 | crates/kvs3-common/src/s3/http1.rs:398-425、362-396；crates/kvs3-common/src/s3/sigv4.rs:188-309 | S3Store::call：canonical URI、BTreeMap 头、SigV4（每请求重新派生 signing key） | 仅分配 | 约 1 KiB；3–10 µs | 是 | 550 req/s 时约 0.3% 核（BD-2） |
| 9 | http1.rs:66-133 | HttpClient::request：拼请求头，连接池 pop 或新建连接 | 仅分配 | 头部约 1 KiB | 是 | 核验补充：池化连接首次出错时清空该 host 全部空闲连接并在新连接上重发整个 GET，重新下载 20 MiB（http1.rs:171-180）；S3Store::call 还按 endpoint 数重试（:410-423） |
| 10 | http1.rs:135-150 | write_all(head) + flush | 用户→内核（头部） | 0.6–1 KiB | 是（非载荷） | |
| 11 | http1.rs:212-234 | 读响应头：read 到 8 KiB 栈缓冲 tmp，再 extend 到 buf | 内核→用户 + 用户态 memcpy | ≤8 KiB（可含 ≤7.5 KiB 首段 body） | 否（小量） | |
| 12 | http1.rs:235-256 | httparse；每个头 to_ascii_lowercase + from_utf8_lossy 存 BTreeMap | 仅分配 | 每头 2 次分配，15–25 个头 | 是 | |
| 13 | http1.rs:257-273 | `let mut body = Vec::new();`（未 with_capacity），把 buf 中已读到的 body 前缀拷入 | 用户态 memcpy | ≤8 KiB | 否（小量） | |
| 14 | http1.rs:275-287 | 每响应 `vec![0u8; 65536]`（清零 64 KiB）；循环 read 到 chunk | 内核→用户 | 20,971,520 B/对象；≥320 次 read | 不可避免（TCP） | 核验更正：320 次只是下限，并发时单次 read 常小于 64 KiB。零拷贝方案把 read 目标改为槽位即可省去后两步 |
| 15 | http1.rs:288 | `body.extend_from_slice(&chunk[..n])` | 用户态 memcpy | 20,971,520 B/对象 | **否（载荷）** | ZC-1 |
| 16 | http1.rs:257-288 | Vec 从 0 倍增扩容 9–10 次，终容量 33,554,432–37,394,432 B | realloc 拷贝 + 缺页 | realloc memcpy 0.2–37.1 MB/对象；约 5,120 次缺页 + 20 MiB 内核清零 | **否（载荷）** | 核验更正：终容量 ≥32 MiB 时走 mmap/mremap，不 memcpy 但逐页缺页；PUT 的 20 MiB 分配释放后 glibc 动态 mmap 阈值升到约 20 MiB，此后 <20 MiB 的扩容落在 arena 内需整段 memcpy，额外约 0.9–1.8 份拷贝；16 MiB 行终容量 <32 MiB（ZC-2） |
| 17 | http1.rs:154-169 | 连接放回池（空闲 <8 才保留，否则关闭） | 无 | 0 | 是 | EF-14 |
| 18 | http1.rs:454-464 | RawResponse → GetObject（move） | 无 | 0 | 是 | |
| 19 | get.rs:98-133 | 错误与状态分类 | 无 | 0 | 是 | 分类错误导致删除（C-1、C-2） |
| 20 | get.rs:134-150；crates/kvs3-engine/src/verify.rs:40-90；crates/kvs3-common/src/xxh3.rs:7-9 | verify_get：`xxh3_hex(&resp.body)` 全量读一遍；可选 MAC | 哈希遍历 | 20,971,520 B/对象（从 DRAM 读，SSE2） | **否（额外一遍）** | ZC-4 |
| 21 | get.rs:151-156；crates/kvs3-engine/src/slots.rs:68-80 | 截止期检查后 `write_slot`：`copy_nonoverlapping(body → 槽位)` | 用户态 memcpy | 读 20,971,520 B + 写 20,971,520 B | **否（载荷）** | ZC-3；与 xxh3 合计约 3.85 ms 同步段，不让出 worker |
| 22 | get.rs:157-162；crates/kvs3-engine/src/breaker.rs:80-106 | record_success（collect 并排序 10 s 窗口样本）、metrics、budget、queue_access | 仅分配 | 每次约 44 KB 的 Vec（n≈5,500） | 是（元数据） | EF-10 |
| 23 | get.rs:13-26 | ReadGuard drop（notify_one）、释放许可；drop 33.5–37.4 MB body 缓冲 | 释放 | 约 21 MB 已触碰页的 munmap + TLB shootdown | 否（分配开销） | ZC-2 |
| 24 | get.rs:186-195；lib.rs:194-197、838-845 | CompletionData（ok 位图）、push_completion、active_jobs 减 1 | 无 | 每键 1 B | 是 | |
| 25 | lib.rs:1218-1221、868-896 | Engine.poll：取出 completions，生成 Python 对象 | FFI 转换 | 每键 1 B | 否（元数据） | |
| 26 | vllm_tier.py:271-302 | get_finished_jobs：`c.ok` getter 每次 clone Vec<bool> 为新 list（访问 2 次）；构造 JobResult | Python 转换 | 每键约 2×8 B | 否（元数据） | ZC-7 |
| 27 | vllm_tier.py:319-328；lib.rs:1228-1234、688-746 | 失败键：`_on_load_failed` → `Engine.mark_absent`（reason 404）→ report_loop → kvcat 墓碑 | FFI 转换 | — | 否（元数据） | 核验补充：mark_absent 同样逐字节提取，并把 Rust 侧已上报的 404/corrupt 键再按「404」报一次（C-1） |
| 28 | vllm-0.35.0 vllm/v1/kv_offload/tiering/manager.py:557-607；cpu/manager.py:495-522 | `_complete_promotion`：成功键 `complete_write(True)` 后才可读；失败键 `complete_write(False)` 释放槽位 | 无 | 0 | 是 | 槽位只在这里变为可读，因此「直写槽位」安全（见 1.6） |

GET 小结：每个对象体在用户态被触碰 4 次（chunk→body、扩容、xxh3、body→槽位），外加约 5,120 次缺页和一次 33–37 MB 的 mmap/munmap；零拷贝目标是只保留 1 次「socket → 槽位」的内核拷贝，并在数据仍在缓存中时增量计算 xxh3。F3/F5/F6 的独立追踪给出了同样的四处拷贝；F6 另指出 body 在与 row_bytes 比较长度之前就被完整读入（SE-3）；F4 指出 write_slot 与 drain/close 存在竞态（SA-1、SA-2）。

### 1.2 PUT 链路（vLLM CPU 主层槽位 → S3）

| # | 位置 | 操作 | 拷贝类型 | 字节量 | 零拷贝 | 备注 |
|---|---|---|---|---|---|---|
| 1 | vllm-0.35.0 tiering/manager.py:1104-1113、1121-1146 | complete_store → create_store_job：`prepare_read` 给槽位加引用计数（pin），再调 `tier.submit_store` | 无 | 0 | 是 | 槽位在 JobResult 处理前一直 pin（manager.py:655-662） |
| 2 | vllm_tier.py:250-258 | submit_store：ReqState、WritePolicy.plan、登记 `_Job` | 无 | 0 | 是 | 核验补充：提交与每个完成项都 O(J) 遍历 `_jobs` 计数（vllm_tier.py:248、258、260-261、316） |
| 3 | policies.py:144-162 | L0 write_ready（control/breaker/budget 三把锁）；L5 读 inflight_write_bytes | 无 | 0 | 是 | inflight_write_bytes 恒为 0，L5 形同虚设（C-12） |
| 4 | policies.py:164-174；compat.py:40-45；namespace.py:31-48 | 每个作业对整个请求前缀二次排序（Python lambda），重建 pos_map/prev_map | Python 转换 | P 个键引用；P=2048 时 1.4–1.7 ms/作业 | 否（元数据） | EF-11 |
| 5 | policies.py:180-208 → lib.rs:1048-1057、1095-1101 | 每键 2 次 maybe_present_for_write（kid 3 次分配 + presence 写锁 + prune）、try_take_write_bytes | 仅分配 | 约 140 B/调用 | 是（元数据分配） | 核验补充：auto 类每键再加一次 frontier_count（kid + control 锁）；令牌桶容量只有 1 s，每作业通常只放行 5–7 键（EF-6） |
| 6 | policies.py:209-221；namespace.py:25-28 | 每键构造 meta dict（key/parent 的 hex kid），整表 `json.dumps` | 序列化 | 约 190 B/键 | 否（元数据） | ZC-7 |
| 7 | vllm_tier.py:256-257 → lib.rs:1167-1173 | `[int(c) …]`、`list(plan.keys)`；PyO3 提取 Vec<i32>、Vec<Vec<u8>>（逐字节）、meta &str（借用） | FFI 转换 | 36 B/键 | 否（元数据） | ZC-7 |
| 8 | lib.rs:905-937、1179-1187 | parse_put_meta：serde_json::Value DOM 再 to_string；pending_kids 再算一次 kid | 序列化 | 约 190 B/键 + 约 15 次小分配 | 否（元数据） | |
| 9 | lib.rs:1188-1216、804-859 | PutJob 入队；dispatcher 立即 spawn | 无 | 0 | 是 | 已排队 PUT 作业全部立即 spawn，数量不受限（EF-2、C-12） |
| 10 | crates/kvs3-engine/src/put.rs:20-42 → crates/kvs3-engine/src/kvcat_client.rs:87-102 | 第三次计算 kid；claim：`json!` 复制 keys 进 Value 再 to_vec；HTTP 往返（200 ms 超时） | 序列化 | 约 80 B/键 ×2 | 否（元数据） | EF-12 |
| 11 | put.rs:63-73 | claim 失败时 `presence.write().maybe_present`（只读却拿写锁） | 无 | 0 | 是 | EF-1 |
| 12 | put.rs:75-83 → slots.rs:82-87 | read_slot：`slice.to_vec()` 整行分配 + 复制 | 用户态 memcpy | 16–20 MiB/对象 | **否（载荷）** | ZC-5；核验更正（F3）：拷贝先于 put_sem（put.rs:80 早于 :84），每个等许可的作业各持一份整行拷贝 |
| 13 | put.rs:84-87 | `put_sem.acquire()`（默认 3 个许可，无超时） | 无 | 0 | 是 | SA-1 |
| 14 | put.rs:92 → xxh3.rs:7-9 | xxh3_64 遍历整行生成 kv-xxh3 | 哈希遍历 | 读 16–20 MiB | 否（一遍读；可直接对槽位切片计算） | ZC-4 |
| 15 | put.rs:93-113；xxh3.rs:16-26 | 9–10 个元数据头 String、可选 kv-mac（输入约 100 B）、object key | 仅分配 | 约 1 KB | 是 | |
| 16 | http1.rs:466-483、398-419 | put() 加 `x-amz-meta-` 前缀重建 map；call() 每次尝试 `extra.clone()` | 仅分配 | 约 1 KB/次尝试 | 是 | |
| 17 | http1.rs:362-396 → sigv4.rs:188-193、220-309 | SigV4 使用 UNSIGNED-PAYLOAD（不对载荷做 SHA-256）；每次重新派生 signing key | 无 | 载荷 0；元数据约 1 KB，5–10 µs | 是 | BD-2；完整性影响见 SE-3 |
| 18 | http1.rs:79-108 | 拼请求头 String | 仅分配 | 约 1 KB | 是 | |
| 19 | http1.rs:135-152 | write_all(head) + write_all(body)：由内核复制进发送缓冲 | 用户→内核 | 16–20 MiB/对象（池化连接失败重试或 503 重试时 ×2） | 内核拷贝（只能用 MSG_ZEROCOPY / io_uring send_zc / RDMA 消除） | 503 立即整体重传一次（put.rs:130-136，C-10） |
| 20 | http1.rs:211-297 | 读 PUT 响应头（8 KiB tmp → buf） | 仅分配 | <1 KB | 是 | |
| 21 | put.rs:143-156 | 释放许可；add_own_write（presence 写锁，分配 String）；clone ObjMeta | 仅分配 | 约 200 B | 是 | |
| 22 | put.rs:167-187 → kvcat_client.rs:104-113 → crates/kvs3-kvcat/src/state.rs:599-621、239-288 | publish：`json!` 深拷贝 objs 再 to_vec；kvcat 反序列化、insert_present 多次 clone，每对象一条 delta（持全局写锁） | 序列化 | 约 200 B/键 | 否（元数据） | 核验更正（F3）：publish 在构造 Completion 之前同步 await，设计（dev-plan 715-720 行）要求先报 Completion 再异步 publish；其 RTT/超时计入 vLLM 背压（EF-12） |
| 23 | put.rs:188-202 → lib.rs:1218-1221 → vllm_tier.py:277-314 | remove_pending_write；CompletionData → Completion；Python 两次访问 `c.ok` | Python 转换 | 每键 1 个 bool ×2 | 否（元数据） | 核验补充：每处理一个完成项都调用一次 O(J) 的 `_count_inflight` |
| 24 | vllm-0.35.0 tiering/manager.py:640-662 | `_process_finished_jobs`：complete_read 解除 pin，更新背压 EMA | 无 | 0 | 是 | |

PUT 小结：对象体在用户态被触碰 2 次（`to_vec` 拷贝 + xxh3），可降为 1 次（直接对槽位切片计算 xxh3 后发送）；内核发送拷贝另计。由于 `to_vec` 早于获取许可，RustFS 变慢时进程内会同时存在大量整行副本（见 ZC-5）。

### 1.3 LOOKUP 链路（vLLM 调度线程，持 GIL 与 tiering manager 锁）

调用频率（见 FACTS.md 事实 17）：vLLM v0.35.0 只在 CPU 主层 MISS 时才调用 `tier.lookup`；一个 2048 块、全部在 S3 的请求，在首次被考察的那一步会对全部 2048 个键调用 `tier.lookup`（HIT_PENDING 不中断前缀扫描）；完全未缓存的请求每次考察只调用 1 次。

| # | 位置 | 操作 | 拷贝类型 | 字节量 | 零拷贝 | 备注 |
|---|---|---|---|---|---|---|
| 1 | vllm_tier.py:194-201 → lib.rs:1029-1031、246-260 | read_ready：原子量 + control 锁 + breaker 锁 | 无 | 0 | 是 | breaker 锁与每次 GET 完成时的排序争用（EF-10）。核验补充（F4）：未就绪/熔断时 `_ready_denial_label()` 调 `stats()`，依次取 control、presence（写锁 + 全表 prune）、breaker、budget 四把锁并构造 PyDict |
| 2 | vllm_tier.py:202-203 | get_offload_key_position、decided.get | 无 | 0 | 是 | |
| 3 | vllm_tier.py:204 → lib.rs:1059-1064 → crates/kvs3-engine/src/presence.rs:80-83 → key.rs:27-63 | is_absent：`&[u8]` 借用；kid 3 次分配；presence 写锁 + O(\|absent\|) prune | 仅分配 | 约 140 B | 是（借用，但有分配与全表扫描） | EF-1 |
| 4 | vllm_tier.py:211 → lib.rs:1037-1046 → presence.rs:85-100 → crates/kvs3-common/src/fuse16.rs:151-158 | maybe_present：kid、写锁、prune、最多 4 次 SipHash(67 B)、xxh3(kid)、3 次过滤器随机读 | 仅分配 | 约 140 B；\|absent\|≈0 时 0.4–0.6 µs | 是（同上） | 核验更正：hashbrown 对空表不计算哈希，「4 次 SipHash」只在各表非空时成立（稳态下 adds/removes 通常非空） |
| 5 | policies.py:59-67；compat.py:40-45 | admit（每请求一次）：前缀列表 C 排序 + Python lambda 再排序 + `keys.index`（O(P)） | Python 转换 | P 个引用 | 否（元数据） | EF-11 |
| 6 | policies.py:68 → lib.rs:1066-1081 | contiguous_present：PyO3 把全部 P 个前缀键逐字节转成 `Vec<Vec<u8>>`；对 `keys[idx..]` 逐键算 kid + maybe_present（每次 prune），全程持写锁与 GIL | FFI 转换 | P×36 B（P=2048 时约 74 KB，即 73.7k 次 PyLong→u8） | **否（元数据；设计规定为 `Vec<&[u8]>`）** | ZC-7、EF-1 |
| 7 | policies.py:80-98 → lib.rs:1083-1093 | inflight_read_bytes、b_share（budget 锁）、ETA 计算 | 无 | 0 | 是 | EF-5 |
| 8 | vllm_tier.py:216-221 → python/kvs3/metrics.py:130-150 | metrics.inc：每次新建 labels dict 与 sorted tuple | 仅分配 | 约 100 B | 是 | EF-11 |
| 9 | vllm_tier.py:222-225 → policies.py:134-138 → lib.rs:1253-1279 | 未命中时：note_frontier（每请求一次：Vec<Vec<u8>> 转换、control 锁、推入 report_buf）；frontier_count（每次未命中：kid、control 锁） | 仅分配 | 约 140 B | 是 | |

LOOKUP 小结：不搬运载荷，但每个到达本层的键要付出 2–3 次 FFI 调用、3 次堆分配、presence 写锁和 O(\|absent\|) 全表扫描；准入时再把全部前缀键逐字节复制一次。在健康状态下单键约 3.5–5 µs（Python 侧）加 admit 2–3 µs，2048 键首轮约 11–16 ms；absent 集合膨胀后可达 0.1–0.25 s（EF-1）。设计预算是每键 1–2 µs（dev-docs/vLLM-KV-FINAL_PLAN.md:791）。

### 1.4 CONTROL 链路（kvcat 目录、快照、增量、心跳、GC）

| # | 位置 | 操作 | 拷贝类型 | 字节量 | 零拷贝 | 备注 |
|---|---|---|---|---|---|---|
| 1 | lib.rs:553-569 → kvcat_client.rs:29-50、73-85 | delta_loop 每 1 s `GET /delta?since=seq`（200 ms 超时） | 无 | 0 | 是 | |
| 2 | crates/kvs3-kvcat/src/api.rs:81-101 → state.rs:483-486、516-553 | kvcat delta：ensure_ns 取全局写锁；遍历 ≤1200 条日志，ObjMeta clone 进 HashMap、排序、再 clone 进 Delta；axum 输出 JSON | 序列化 | 约 200 B/变更 | 否（元数据） | EF-9 |
| 3 | http1.rs:211-297 | read_response：内核 → 8 KiB tmp → buf → body，64 KiB chunk → body | 用户态 memcpy | 响应体 ×1–2 | 否 | ZC-6 |
| 4 | http1.rs:257-289 | body 未按 Content-Length 预留，倍增扩容 | realloc 拷贝 | 最多 1× 响应体 | 否 | ZC-2、ZC-6 |
| 5 | kvcat_client.rs:83 | `serde_json::from_slice::<Delta>` | 序列化 | 约 200 B/变更 | 否（元数据） | |
| 6 | lib.rs:570-581 → presence.rs:41-55 | presence 写锁下 apply_add/apply_remove：key 再 to_string；扩容时整表 rehash | 仅分配 | 约 80 B/变更 | 是 | ST-1 |
| 7 | lib.rs:583-590、366-376 | 收到 410 后 fetch_snapshot：请求 kvcat `/snapshot`（200 ms 超时） | 无 | 0 | 是 | EF-8 |
| 8 | crates/kvs3-kvcat/src/state.rs:488-514、158-177 → fuse16.rs:57-76、160-171 | kvcat 在全局写锁下：present_keys clone n 个 String、排序、Fuse16::build、u16→Vec<u8>→base64，再 `snap.clone()` 存回 | 序列化 | n=1M：原始 3.15 MB / base64 4.19 MB；n=5.5M：原始 25.2 MB / base64 33.6 MB；另 n×约 80 B 键克隆 | **否** | 核验更正：n=5.5M 时段长 l=2^22（5.5e6×1.15/3=2,108,333 > 2^21），指纹 3·2^22+8=12,582,920 个 u16；seq 未变时不重建，但仍 `st.snapshot.clone()` 复制整段 base64（state.rs:512）（EF-8、ZC-6） |
| 9 | api.rs:70-79 | axum Json 把快照再序列化一次 | 序列化 | 4–34 MB | **否** | 核验更正：n=5.5M 时上限约 34 MB，而非 17 MB |
| 10 | http1.rs:257-291 | 引擎读取快照响应体（同 3、4） | 内核→用户 + memcpy | 4–34 MB ×(2–3) | **否** | |
| 11 | kvcat_client.rs:58-59；lib.rs:388 | serde_json 把 base64 文本复制进 `FilterSnapshot.fingerprints: String` | 序列化 | 4–34 MB | **否** | |
| 12 | fuse16.rs:183-193 | base64 解码到 Vec<u8>，再 `chunks(2)` 收集为 Vec<u16> | 用户态 memcpy | 3–25 MB ×2 | **否** | |
| 13 | lib.rs:182-192 → presence.rs:30-39 | apply_snapshot：过滤器 move；写锁下 retain adds/removes，own_writes 逐个 contains | 无 | 0 | 是 | |
| 14 | lib.rs:377-388 | S3 回退：`s3.get("kvcat-meta", …)`，拷贝链同 3/4/11/12 | 序列化 | 4–34 MB | **否** | 核验更正：桶名写死为 `kvcat-meta`，而 kvcat 写入的是可配置的 `kvcat_meta_bucket`（snapshot.rs:21），不一致时回退必然失败（I-9） |
| 15 | lib.rs:605-646 → kvcat_client.rs:137-154 → state.rs:724-808 | heartbeat：先 to_value 再 to_vec；kvcat 取 instances 写锁，O(I) 加权 max-min | 序列化 | 约 250 B | 否（元数据） | 核验更正：持 instances 写锁（state.rs:740）时再取 namespaces 读锁（:794），与 report 顺序相反，可死锁（C-5）；此前还先经 ensure_ns 取一次 namespaces 写锁（:730） |
| 16 | lib.rs:688-745 → kvcat_client.rs:104-124 → state.rs:623-671 | report_loop：`mem::take` 取缓冲（无拷贝）；publish/report 双重序列化；kvcat 写锁下更新 access、墓碑 absent/corrupt、对 frontier 全表 retain | 序列化 | access 约 70 B/条 | 否（元数据） | 核验更正：持 namespaces 写锁（:625）时再取 instances 写锁（:664），与 heartbeat 相反（C-5）；墓碑逻辑见 C-1 |
| 17 | crates/kvs3-kvcat/src/snapshot.rs:15-57；crates/kvs3-kvcat/src/main.rs:112-126 | 每 300 s：persist_snapshot（写锁内重建）后 to_vec；persist_state 深拷贝 NsState → JSON → zstd | 用户态 memcpy | 每对象约 250 B（5.5M 对象约 1.4 GB）×3 | **否** | 核验更正：深拷贝在 namespaces 读锁内完成，期间所有需要 ensure_ns 写锁的 API 被阻塞；两者每 300 s 各制造一次秒级全局停顿（EF-9） |
| 18 | crates/kvs3-kvcat/src/gc.rs:35-216 → http1.rs:502-544 | GC：每 tick 4 次全表遍历；驱逐时每个 victim 再全表扫描一次；DeleteObjects 构造 XML、MD5+base64、解析响应 | 仅分配 | 约 120 B/键（每批 1000 键约 120 KB） | 是（构造本身很轻） | 问题在驱逐循环（EF-7、C-4）与忽略逐键错误（C-7） |

CONTROL 小结：小消息（delta、heartbeat、report、publish）的双重序列化只有 KB 级，影响很小；真正的问题是 Fuse16 快照：kvcat 每次请求在全局写锁内克隆全部键并重建、base64 编码，引擎再经 JSON 字符串、base64 解码、u16 转换多次全量拷贝。正常情况下快照很少加载，但在 EF-8 的 410 循环中每个实例每 0.3–1 s 就要加载一次。

### 1.5 零拷贝问题清单

GET 侧每个 20 MiB 对象的成本拆分（估算，来自台账；单实例线速按约 550 对象/s 计）：

| 步骤 | 每对象字节 | CPU/对象 | 线速时 | 问题 |
|---|---|---|---|---|
| socket → 用户态（TCP 下不可避免） | 20 MiB | 约 2.1 ms | 约 1.15 核 | — |
| 64 KiB chunk → body memcpy | 20 MiB | 约 2.1 ms | 约 1.15 核、11.5 GB/s | ZC-1 |
| body Vec 扩容：realloc 拷贝 + 约 5,120 次缺页 | 0.2–37.1 MB + 20 MiB 清零 | 约 2.6–8.8 ms | 约 1.4–4.8 核 | ZC-2 |
| 收完后 xxh3（SSE2，从 DRAM 读） | 读 20 MiB | 约 1.75 ms | 约 0.96 核 | ZC-4 |
| body → 槽位 memcpy | 读 + 写各 20 MiB | 约 2.1 ms | 约 1.15 核、23 GB/s | ZC-3 |
| **ZC-1～ZC-4 合计（不含内核拷贝）** | DRAM 84–158 MB | **8.7–15.0 ms** | **4.8–8.2 核、46–87 GB/s** | |
| 零拷贝方案：recv 直写槽位 + 缓存内流式 xxh3 | DRAM 约 21 MB | 约 1.05 ms（另加内核拷贝） | 约 0.58 核、11.5 GB/s | 见 1.6 |

这些 CPU 全部落在单个作业的 tokio 任务上（EF-3），因此单作业吞吐被限制在约 1.8–3.0 GB/s。

#### ZC-1 GET 响应体先在私有堆完整缓冲（中转块 → body memcpy）

- 严重度：high
- 台账：F1-02（CONFIRMED）
- 位置：crates/kvs3-common/src/s3/http1.rs:257-291、454-464；crates/kvs3-engine/src/get.rs:96-97、136-156；设计 dev-docs/kvs3-dev-plan.md:689-704、dev-docs/vLLM-KV-FINAL_PLAN.md:380-381、520
- 核实结论：`read_response` 把对象体完整缓冲进私有 Vec（64 KiB 中转块加不断增长的 body）；`fetch_one` 要等全部收完、对整个 body 做完哈希之后才 memcpy 进槽位。设计要求先校验响应头、直写槽位、边收边算 xxh3。与设计相比，多出 chunk→body、整体 xxh3 重读、body→槽位三次 CPU 触碰（后两者见 ZC-4、ZC-3，扩容见 ZC-2）。
- 证据：http1.rs:257 `let mut body = Vec::new();`；:275 `let mut chunk = vec![0u8; 65536];`；:288 `body.extend_from_slice(&chunk[..n]);`；get.rs:136-143 先 `verify_get`，:154 才 `region.write_slot(slot, &resp.body)`。设计原文：dev-plan:699「循环 read 到槽位窗口，边读边算 xxh3」；FINAL_PLAN:380「先校验响应头（200、Content-Length==row_bytes、ns/key/parent），通过后再 read_exact 写入槽位」；FINAL_PLAN:520「直写槽位，边收边算 xxh3」。
- 每对象字节与成本：chunk→body memcpy 20,971,520 B，约 2.1 ms；线速时约 1.15 核、11.5 GB/s；64 KiB 单次读上限使每对象至少约 320 次 read（约 17.6 万次/s）；32 个在途 GET 各占 21–37 MB，瞬时 RSS/虚拟内存约 0.67–1.2 GB，与槽位内容重复。
- 修复：见 1.6 的 GET 方案（拆分 read_head 与 body 读取器，新增 `get_into` 直写槽位，流式 xxh3）。
- 核实依据：核验者确认。

#### ZC-2 GET body Vec 未按 Content-Length 预分配：倍增扩容、mmap、逐页缺页

- 严重度：high（F1-03）；F3-13 为 medium
- 台账：F1-03（CONFIRMED）、F3-13（PARTIAL，经辩论）
- 位置：crates/kvs3-common/src/s3/http1.rs:253-257、265-290；crates/kvs3-engine/src/slots.rs:83-87；crates/kvs3-engine/src/get.rs:154
- 核实结论：
  - http1.rs:265 已拿到 `expected`（Content-Length），:257 仍用 `Vec::new()`。按 RawVec 规则 new_cap=max(2·cap, len+n) 模拟：20 MiB 对象 9–10 次 realloc，终容量 33,554,432–37,394,432 B（对象的 1.6–1.78 倍）；16 MiB 对象 8–9 次；测试行 1,835,008 B 为 5–6 次。
  - 纯 mmap 态时最终缓冲由 16 MiB 映射经 mremap 扩张而来，不一定每次新建 mmap；但无论哪种状态，写入的约 20 MiB 页面各缺页一次（约 5,120 次/对象），用户态 realloc 拷贝量 0.2–37.1 MB。
  - 本进程 PUT 路径 `slice.to_vec()` 每对象分配并释放 20 MiB，会把 glibc 动态 mmap 阈值抬到约 20 MiB；此后 GET 扩容链中 <20 MiB 的各步落在 arena 内需要 memcpy，最后一步跨到 mmap 时 malloc+memcpy 约 18.7 MB。
  - （F3-13 仲裁修正）最终容量 =(f+r1)·2^k，f 为头部读带出的 body 字节、r1 为首次 body 读长。首次 body 读拿满 64 KiB（线速常见）时，20 MiB 行的终容量恒在 32–36 MiB；读长随机时约 17–30% 的对象超过 32 MiB；16 MiB 行（8B、Qwen3-32B 模板）终容量恒小于 32 MiB。原文「约 1/3 对象」不准确。是否每个对象都落到新 mmap 取决于 glibc arena 状态，静态无法确定。
- 证据：http1.rs:253-255 解析 content_length、:265 `let Some(expected) = content_length`、:257 `Vec::new()`、:271/:273/:288 `extend_from_slice`、:275 每响应 `vec![0u8; 65536]`；模拟脚本 scratch-review/F1/vecgrow.js、F3v/vecgrow2.js；glibc DEFAULT_MMAP_THRESHOLD_MAX = 4 MiB×sizeof(long) = 32 MiB。
- 每对象字节与成本：realloc memcpy 0.2–37.1 MB；约 5,120 次 4 KiB 缺页 + 20 MiB 内核清零；释放时 munmap 与 TLB shootdown。线速时缺页约 282 万次/s，按 0.5–1 µs/次约 1.4–2.8 核；realloc memcpy 0–20.4 GB/s，约 0–2 核；32 个在途约 1.07–1.2 GB 虚拟内存。THP=always 时缺页降到约 10 次/对象，清零量不变。
- 修复：按 1.6 直写槽位后 body 不再分配。暂时保留缓冲时：先校验 `expected <= row_bytes`，再 `Vec::with_capacity(expected)`，用 `read_buf` 直接读入 spare capacity，去掉 64 KiB 中转块（单次读不小于 1 MiB）；或每 worker 复用一个预先触页的 row_bytes 缓冲；或 `mallopt(M_MMAP_THRESHOLD)` / 改用 jemalloc。
- 核实依据：F1-03 由核验者确认；F3-13 经辩论，仲裁裁定 PARTIAL（比例修正）。运行时确认：`perf stat -e page-faults -p <pid>`、`strace -f -c -e trace=mmap,munmap,mremap,read`，按对象数折算。

#### ZC-3 校验后 body → 槽位再拷一次，约 4 ms 同步段不让出

- 严重度：medium（评审原定 high，经辩论下调）
- 台账：F1-04（PARTIAL）
- 位置：crates/kvs3-engine/src/get.rs:136-156；crates/kvs3-engine/src/slots.rs:68-80
- 核实结论：verify_get（含整对象 xxh3）通过后，`write_slot` 用 `copy_nonoverlapping` 把整个 body 再拷进 /dev/shm 槽位。verify_get 与 write_slot 之间没有 await，get_sem 许可与 Q_max 配额在此期间一直被占用。单项约 1 核，定为 medium；它与 ZC-1、ZC-2 共同构成「body 中转」的根因。原文「同一 worker 上其他连接的 socket 读和定时器被推迟数 ms」不成立：tokio 多线程调度器中其他 worker 可窃取任务，只有 LIFO slot 里的任务会被拖住。
- 证据：get.rs:154 `if region.write_slot(slot, &resp.body).is_err()`；slots.rs:76-78 `std::ptr::copy_nonoverlapping(data.as_ptr(), self.base.add(off), data.len());`；get.rs:47 的 `_permit` 与 :79 的 `_guard` 存活到函数末尾。
- 每对象字节与成本：读 20,971,520 B（body 早已被逐出缓存：32 在途 × 21 MB≈671 MB，远大于 LLC）+ 写 20,971,520 B；约 2.1 ms/对象，线速约 1.15 核、23 GB/s DRAM。xxh3+拷贝约 3.85 ms 同步段：550×3.85 ms≈2.1 worker·s/s，32 个许可中平均约 2 个在做 CPU 工作而非网络传输。
- 修复：直写槽位（1.6），前提是 SA-1。短期：body 按 Content-Length 预留；xxh3 与 memcpy 放进 spawn_blocking，或分段执行并在段间 yield。
- 核实依据：经辩论，仲裁裁定 PARTIAL 并下调为 medium。运行时确认：perf 采样 write_slot 下 memcpy 占比；tokio-console 观察约 4 ms 的长 poll。

#### ZC-4 xxh3 在收完后单独从 DRAM 再读一遍，且构建未启用 AVX2

- 严重度：medium
- 台账：F1-08（CONFIRMED）；构建参数另见 BD-2（F3-18）
- 位置：crates/kvs3-engine/src/verify.rs:71-77；crates/kvs3-common/src/xxh3.rs:2-9；Cargo.toml:41-43；ci/pipeline.yml:13；deploy/docker/Dockerfile:52；PUT 侧 crates/kvs3-engine/src/put.rs:92
- 核实结论：xxh3 在 body 全部收完后才对 DRAM 中的 20 MiB 一次性哈希，多出一次完整读取。构建没有设置 target-cpu，xxhash-rust 0.8.21 在编译期按 target_feature 选择实现，只会编出 SSE2 路径。
- 证据：verify.rs:74 `let expected_xxh3 = xxh3_hex(&resp.body);`；Cargo.toml:42-43 `opt-level = 2`、`lto = false`；ci/pipeline.yml:13 与 Dockerfile:52 的 maturin build 都不带 RUSTFLAGS，仓库无 .cargo/config；Cargo.lock:1153-1154 xxhash-rust 0.8.21，其 src/xxh3.rs:16-30 用 cfg(target_feature) 选实现；流式 Xxh3 的 new/update/digest 见同文件 :1145、:1215、:1240。
- 每对象字节与成本：GET 读 20,971,520 B，SSE2 读 DRAM 约 12 GB/s → 约 1.75 ms/对象，线速约 0.96 核、11.5 GB/s 读带宽；PUT 读 16–20 MiB。流式方案在 recv 刚写入、数据仍在 L1/L2 时哈希（约 20 GB/s）→ 约 1.05 ms、0.58 核，且无额外 DRAM 读。按 x86-64-v3 构建启用 AVX2 后哈希吞吐预计约翻倍（需基准确认）。
- 修复：与 ZC-1 一起改用 `xxhash_rust::xxh3::Xxh3` 流式 update；部署 CPU 支持时构建加 `RUSTFLAGS=-C target-cpu=x86-64-v3`，并考虑 opt-level=3；PUT 路径同样处理。
- 核实依据：核验者确认。

#### ZC-5 PUT `read_slot` 整行 `to_vec`，且发生在获取 put_sem 之前

- 严重度：medium
- 台账：F2-07（CONFIRMED）
- 位置：crates/kvs3-engine/src/slots.rs:82-93；crates/kvs3-engine/src/put.rs:75-92、120-124、195-202；crates/kvs3-common/src/s3/http1.rs:135-152
- 核实结论：`read_slot` 用 `to_vec` 复制整行（16–20 MiB），且复制发生在获取 put_sem 之前。按 vLLM 契约，store 作业期间槽位已被 pin（prepare_read 加引用，处理完 JobResult 后才 complete_read），可以改为直接借用 `slot_slice` 发送；前提是修复 SA-1 并让 close() 等待仍在访问槽位的任务（SA-2）。
- 证据：slots.rs:83-86 `let slice = unsafe { std::slice::from_raw_parts(...) }; Ok(slice.to_vec())`；slots.rs:90-92 已有 `slot_slice`（目前只在 get.rs:40 用于边界检查）；put.rs:80 `region.read_slot(slot)` 先于 :84 `inner.put_sem.acquire().await`；put.rs:92 `xxh3_hex(&body)`；put.rs:122 `s3.put(&inner.cfg.bucket, &obj_key, &body, &headers)`；http1.rs:140-144 `write_all` 前无其他用户态拷贝。vLLM v0.35.0 tiering/base.py:272-274「chunk_ids are valid primary-tier slots, pinned (ref-counted) for the duration of the transfer」；tiering/manager.py:1136 prepare_read、:655-662 只在处理 store JobResult 时 complete_read；put.rs:195-202 循环结束后才构造 CompletionData。
- 每对象字节与成本：16–20 MiB 分配 + memcpy，单线程 1.2–2.0 ms；冷分配（glibc 阈值上调前每次 mmap）再加 4,096–5,120 次缺页约 1.5–2.5 ms；DRAM 流量增加 32–40 MiB/对象，PUT 路径内存流量约翻倍。默认每实例写上限 125 MB/s（约 6–7.5 PUT/s）时约 1–3% 核；若单实例承担舰队 150 PUT/s，约 0.2–0.7 核、4.8–6 GB/s 额外内存带宽。由于拷贝先于拿许可，准入 7 行/s、RustFS 卡顿 20 s 时约有 140 份副本，即 2.2–2.8 GiB 瞬时堆占用（glibc 线程 arena 可能不归还）。
- 修复：先拿 put_sem，再 `let body = region.slot_slice(slot)?;`，在切片上计算 xxh3，把切片直接传给 `s3.put`（ObjectStore::put 已接受 &[u8]）；同时修复 SA-1、SA-2。进一步可用 MSG_ZEROCOPY / io_uring send_zc（必须等零拷贝完成通知后才上报作业）或 RDMA 去掉内核拷贝。
- 核实依据：核验者确认。

#### ZC-6 控制面快照 JSON+base64 多次全量拷贝，kvcat 每次请求克隆全部键

- 严重度：medium
- 台账：F2-08（CONFIRMED）
- 位置：crates/kvs3-common/src/s3/http1.rs:211-297；crates/kvs3-engine/src/kvcat_client.rs:52-60、87-154；crates/kvs3-common/src/fuse16.rs:160-205；crates/kvs3-kvcat/src/state.rs:158-177；crates/kvs3-kvcat/src/api.rs:70-79；crates/kvs3-kvcat/src/snapshot.rs:15-57；crates/kvs3-engine/src/presence.rs:41-55
- 核实结论：快照以 JSON 内嵌 base64 传输。引擎侧：内核 → tmp/chunk → body（未预分配）→ serde String → base64 解码 Vec<u8> → Vec<u16>；kvcat 侧：克隆全部键、u16→bytes→base64、再 clone 一份，最后由 axum 序列化。persist_state 深拷贝整个 NsState；小消息双重序列化（先 `json!`/`to_value` 再 `to_vec`）；presence 对已解析出的 String 又 `to_string` 一次。数值修正：n=5.5M 时段长为 2^22，不是 2^21。
- 证据：http1.rs:257、:226、:271、:288；kvcat_client.rs:59 `serde_json::from_slice(&bytes)`；fuse16.rs:183-193（base64 解码后 `chunks(2).map(...).collect()`）；fuse16.rs:161-169；state.rs:159-163 `present_keys()`、:173 `snap.clone()`；api.rs:78；snapshot.rs:36-41 `map.get(ns).cloned()`；kvcat_client.rs:94/105 `json!`、:116/:142 `to_value`、:40 `to_vec`；presence.rs:43/54；fuse16.rs:48-55 segment_for_keys。
- 每次快照字节：n=5.5M 时原始 25.2 MB、base64 33.6 MB（n≤约 5.47M 时为 12.6 / 16.8 MB）。
- 估算成本：原文按 12.6/16.8 MB 估算，引擎每加载一次约 76–93 MB 内存写入、峰值堆 60–75 MB、单线程 50–100 ms CPU；按修正后的段长约翻倍（未重新测算）。kvcat 每次请求 5.5M 次 String 克隆（约 440 MB 分配）加 4 个 12.6–16.8 MB 缓冲。persist_state 在 5.5M 对象时每 5 min 深拷贝约 1.4 GB、生成 1.5–2 GB JSON。小消息双重序列化每次只有 KB 级，影响很小。正常情况下快照很少加载，但在 EF-8 的循环中每个实例每 0.3–1 s 加载一次。
- 修复：快照改用二进制格式（头部 {seq, seed, segment_length} + 原始小端 u16，Content-Type application/octet-stream）；引擎按 Content-Length 预分配 Vec<u16>，`read_exact` 直接读入（bytemuck::cast_slice_mut），不经 JSON/base64；kvcat 缓存 `Arc<Bytes>` 形式的预序列化快照，增量维护键列表以免克隆加排序；持久化改为读锁内流式序列化；小消息直接 `to_vec(&struct)`。
- 核实依据：核验者确认。

#### ZC-7 FFI 元数据转换：PyO3 逐字节提取、每次查询生成 hex kid、元数据 JSON 往返

- 严重度：medium（F1-M-01）；F2-14、F1-15 为 low
- 台账：F1-M-01（CONFIRMED，核验者新发现，经辩论）、F2-14（CONFIRMED）、F1-15（PARTIAL，经辩论）
- 位置：crates/kvs3-engine/src/lib.rs:1066、1104-1113、1167-1173、1228、1253、67-77、905-937；python/kvs3/vllm_tier.py:234-247、277-280、320；python/kvs3/policies.py:63-68、209-221；python/kvs3/namespace.py:106-110；python/kvs3/compat.py:40-45；crates/kvs3-common/src/key.rs:27-63；crates/kvs3-engine/src/presence.rs:13-23；crates/kvs3-engine/src/put.rs:93-109；crates/kvs3-common/src/s3/http1.rs:398-419、466-483；crates/kvs3-common/src/s3/sigv4.rs:188-193、220-257
- 核实结论：
  - （F1-M-01）`contiguous_present`、`submit_get`（keys 与 parents）、`submit_put`、`mark_absent`、`note_frontier` 的参数都是 `Vec<Vec<u8>>`。pyo3 0.23.5 对 `Vec<T>` 走 extract_sequence，没有 bytes 特化：先迭代外层 list，再把每个 36 B 的 bytes 当序列逐字节迭代，每字节一次 PyLong_AsLong，每键再分配一个 Vec。admit() 还把请求全部前缀键传给 contiguous_present，而 Rust 只用 start 之后的部分。按每键每列表约 0.3–0.7 µs 估算：2048 键的 submit_get 约 1.2–2.9 ms，admit 中的 contiguous_present 约 0.6–1.4 ms，失败路径的 mark_absent 再加约 0.6–1.4 ms；每个长请求在持 GIL 与 manager 锁的调度线程上阻塞约 2–4 ms（失败时更多），远超 FINAL_PLAN:791「本层每键约 1–2 µs」。设计（FINAL_PLAN:366-368）规定 contiguous_present 用 `Vec<&[u8]>`、slots 用 `PyReadonlyArray1<i32>`，实现属于零拷贝回退；submit_get 的 keys/parents 在设计中本来就是 `Vec<Vec<u8>>`。
  - （F1-15，仲裁修正）submit_load 对 np.int32 数组逐元素 `int()`；构造引擎从不读取的 positions（`GetJob.pos` 无读取者）；每次 submit_load 都经 Namespace.parents 对全部前缀键排序并重建 group_parent_map（v0.35 的 ReqContext 没有 get_prefix_keys），admit 与 WritePolicy.plan 也各自重新排序；submit_get 持 queue 锁 clone parents；`Completion.ok` 每次访问都 clone 并新建 list，且被访问 2 次。2048 键约 1–2 ms/长请求。原文对 PyO3 提取成本的估计（0.2–0.3 ms）偏低一个数量级，这部分归入 F1-M-01，不重复计数。
  - （F2-14）每次 FFI 调用为生成 kid 做 3 次分配；写入元数据经 JSON 往返；请求头 map 被多次克隆；每个请求重新派生 SigV4 signing key。P=2048 时逐字节提取约 1–1.5 ms，kid 格式化加 SipHash 约 1.2–2 ms；PUT 元数据每对象约 30–60 次小分配 + 6 次 HMAC/SHA-256（10–30 µs），相对载荷可忽略。
- 证据：pyo3-0.23.5 src/types/sequence.rs:334-370、src/conversions/std/num.rs:307-311，对照 src/conversions/std/slice.rs:47-51（`&[u8]` 零拷贝借用）；Cargo.lock:666-667 pyo3 0.23.5；vllm_tier.py:243 `[int(c) for c in job.chunk_ids]` 与 vllm-0.35.0 tiering/manager.py:893 `np.array(entry.chunk_ids, dtype=np.int32)`；key.rs:40 `hash.to_vec()`、:57 `format!("{}-g{}", hex::encode(block_hash), group_idx)`；lib.rs:873-874 `#[pyo3(get)] pub ok: Vec<bool>`；测试 mock 中 chunk_ids 是 list（tests/mock_vllm/vllm/v1/kv_offload/tiering/base.py:55），掩盖了 numpy 标量开销。
- 估算成本：F1-M-01 与 F1-15 合计每个长请求约 3–6 ms 调度线程阻塞，失败时更多；全部发生在持 GIL 的 EngineCore 忙循环上。
- 修复：参数改为 `Vec<PyBackedBytes>` 或 `Vec<Bound<PyBytes>>` + `as_bytes()`，或由 Python 传一个按 36 B 定长拼接的 bytes、Rust 以 `&[u8]` 切分；contiguous_present 只传 `keys[idx:]`；submit_get 去掉 parents（由 Rust 按有序 keys 推导）和 pos；slots 改用 `PyReadonlyArray1<i32>`；ReqState 缓存有序前缀与 prev_map；`Completion.ok` 改为 bytes 或只读一次；presence 内部改用 `[u8; 36]`/u128 键 + FxHash/ahash，只在上报 kvcat 时生成 kid 字符串；PUT meta 改为并行数组；按日期缓存 SigV4 signing key。
- 核实依据：F1-M-01、F1-15 经辩论由仲裁裁定；F2-14 由核验者确认。耗时需用 timeit/py-spy 实测（第四节）。

### 1.6 零拷贝改造方案及其在 vLLM 契约下的安全性

#### 1.6.1 GET：校验响应头 → recv 直写槽位 → 流式 xxh3（来自 F1-02 的修复方案）

1. 把 `read_response` 拆成两部分：`read_head` 解析状态行与头部，并返回已经读入的 body 前缀（≤8 KiB）；另一部分是 body 读取器。新增 `S3Store::get_into(bucket, key, pre_check, &mut [u8])`。
2. 头部预校验，期间不碰槽位：status==200、无 chunked、Content-Length==row_bytes、kv-ns/kv-key/kv-parent 相等、kv-xxh3 为 16 位 hex。启用 MAC 时用头部声明的 kv-xxh3 先算 MAC 比对——MAC 的输入本来就是 xxh3 的 hex 串（crates/kvs3-common/src/xxh3.rs:16-26），前置计算与现在等价。任一失败就关闭连接（或读掉小错误体），不写槽位。这一步同时修复了 SE-3 中「先完整读入、再比较长度」的问题。
3. 校验通过后，把头缓冲中的 body 前缀拷进 `slot[0..k]`，再循环 `stream.read(&mut slot[off..row_bytes])`（单次上限 1–4 MiB，限制单次 poll 时长），每次读完立即 `Xxh3::update(&slot[off..off+n])`，此时数据仍在 L1/L2（xxhash-rust 0.8.21 提供流式 API）。
4. 恰好读满 Content-Length 后比对 digest 与 kv-xxh3；只有这时才把连接放回池。
5. `SlotRegion` 增加 `unsafe fn slot_mut(&self, slot) -> &mut [u8]`，不变式为「从 submit_load 到 JobResult，该槽位由本作业独占」。
6. 截止期取消：`timeout_at` 丢弃 future 后，读循环随之终止；写槽位只发生在 future 内部。

效果（估算）：每对象用户态 CPU 从 8.7–15.0 ms 降到约 1.05 ms（另加不可避免的内核拷贝），线速时从 4.8–8.2 核降到约 0.58 核；DRAM 流量从 84–158 MB/对象降到约 21 MB/对象；不再有 33–37 MB 的临时缓冲、mmap/munmap 与约 5,120 次缺页。

#### 1.6.2 PUT：直接从槽位切片计算 xxh3 并发送（来自 F2-07 的修复方案）

先获取 put_sem，再 `slot_slice(slot)` 借用槽位，在切片上计算 xxh3，把切片直接交给 `s3.put`。若再用 MSG_ZEROCOPY / io_uring send_zc 去掉内核拷贝，必须等收到零拷贝完成通知之后才上报作业完成。

#### 1.6.3 安全性分析（逐条对照 vLLM v0.35.0 源码）

| 契约点 | vLLM 源码依据 | 对零拷贝方案的含义 |
|---|---|---|
| 晋升槽位在完成前不可读 | cpu/policies/base.py:60-62 `is_ready = ref_cnt >= 0`；cpu/manager.py:238-244 未就绪块只返回 HIT_PENDING；cpu/manager.py:271 `_prepare_load` 断言 is_ready | 在 JobResult 之前，vLLM 不会把这些槽位交给 GPU 读取，因此「先写入槽位、读完后再校验」不会让未校验的数据被消费 |
| 失败键立即释放、随后可被复用 | tiering/manager.py:602-607 对失败键 `complete_write(failed, False)`；cpu/manager.py:515-522 `policy.remove` + `_free_chunk` | 校验失败的半写入数据不会被读到；但层在上报失败之后**绝不能再写**这些槽位，否则会写进别的请求刚分配到的槽位 |
| 部分成功 | tiering/base.py:100-105：successful_keys 必须是原键集合的子集 | 逐键报告即可，与现在相同 |
| 迟到写入必须用 deferred_release | tiering/base.py:108-114：I/O 可能在失败上报后仍写入时，返回 `deferred_release`，I/O 结束后再 set | 当前 HTTP 路径：截止期检查在写之前，作业在 `join_all` 结束后才上报（get.rs:151-156、165-195）；直写方案中读循环在 future 内同步执行，future 被丢弃后不会再写，满足要求（FACTS.md 事实 19）。RDMA/io_uring 等异步路径落地时（ST-4）必须实现 deferred_release |
| store 源槽位在作业期间被 pin | tiering/manager.py:1104-1113、1121-1147 `create_store_job` → `prepare_read` 加引用；:646-662 处理 JobResult 时才 `complete_read`；tiering/base.py:272-274「pinned (ref-counted) for the duration of the transfer」 | 作业内借用 `slot_slice` 计算 xxh3 并发送是安全的（FACTS.md 事实 18）。vLLM main 快照中 cascade 作业的 TieringTransferJob 在构造时即 materialize（vllm-main tiering/manager.py:150-160），语义相同 |
| drain 契约 | tiering/base.py:407-426：返回后不得再有 tier I/O 触碰主层，且不得中止进行中的传输；manager.py:1316-1321 随后 `assert not self._jobs` 并 reset 主层 | 当前实现违反（SA-1），见下 |

**前提条件（当前实现不满足，必须先修）：**

1. **SA-1（drain）**：drain 最多等 21 s 就返回，PUT 作业时长没有上界。reset_cache 之后槽位可能被复用，此时 GET 仍可能写、PUT 仍可能读。默认 Python 下表现为 reset/sleep 失败并留下半重置状态；以 `python -O` 运行时会造成 KV 污染与跨实例投毒。零拷贝本身不引入这个问题，但会把 PUT 侧的风险窗口从「`read_slot` 那一次 memcpy」扩大到「整个 HTTP 发送期间」。
2. **SA-2（close/shutdown）**：`close()` 只调 `shutdown_background`，vLLM 随即 release memoryview 并 munmap；直写/直读之后，在途访问的时间窗从一次 memcpy 扩大到整个网络收发，SIGSEGV 概率更高。
3. **槽位区域的生命周期类型**：`SlotRegion` 是 `Copy`、没有生命周期（crates/kvs3-engine/src/slots.rs:26-47），会被复制出锁后跨 await 使用（get.rs:35-38）；`start()` 不校验区域长度（lib.rs:988-1009），也不持有 buffer 导出（vllm_tier.py:161-169）。应改为带引用计数的 guard，并持有导出直到 close 完成，使 vLLM 在异常时走 BufferError 分支保留映射。
4. **失败分类**：C-1、C-2 必须先修，否则直写槽位后的任何失败仍会触发误删。

**结论**：在上述 4 个前提满足后，GET 直写槽位与 PUT 直接从槽位发送都与 vLLM v0.35.0 的晋升/存储契约兼容，不需要 deferred_release；只有将来引入 RDMA 或 io_uring 等异步 I/O 时才需要。

---

## 二、其他效率问题（已验证）

按严重度从高到低排列。每条注明核实依据：「核验者确认」表示经对抗核验成立；「经辩论」表示进入了辩护/仲裁环节，结论以仲裁裁定为准。

### EF-1 absent 集合每次查询全表 retain，持 presence 写锁且不释放 GIL

- 严重度：high（F1-05、F2-05、F3-03）；F5-M-4、F6-08、F7-06 为 medium
- 台账：F1-05、F2-05、F3-03、F6-08、F7-06（CONFIRMED）；F5-M-4（CONFIRMED，核验者新发现，经辩论）
- 位置：crates/kvs3-engine/src/presence.rs:69-100、106-120；crates/kvs3-engine/src/lib.rs:1037-1081、285；crates/kvs3-engine/src/config.rs:10；python/kvs3/vllm_tier.py:194-226；python/kvs3/policies.py:63-68、193、201；crates/kvs3-engine/src/put.rs:63-68
- 核实结论：`is_absent`、`maybe_present`、`maybe_present_for_write`、`absent_count` 每次都先对整个 absent HashMap 做 `retain`（O(\|absent\|)），因此全部需要 `&mut self`，PyO3 入口一律取 `presence.write()`，RwLock 实际退化为互斥锁；这些 pymethod 都不释放 GIL。`contiguous_present` 在一次持写锁的循环里对每个键各 prune 一次（O(N×\|absent\|)）。absent 条目 TTL 600 s、无条数上限，并被 C-1 的误上报大量注入（所有 ok=false 的加载键都进入）。vLLM v0.35.0 的前缀扫描遇 HIT/HIT_PENDING 不中断，一个在冷层全命中的 2048 键请求在同一次调度尝试中会触发约 4096 次全表扫描。修复 C-1 后 absent 只剩真实 404/损坏，规模会大幅下降，但「每次查询全表清理」的设计仍应修正。
- 证据：presence.rs:74-78 `self.absent.retain(|_, a| now_ms.saturating_sub(a.at_ms) < ttl_ms)`，:80-87 is_absent / maybe_present 的第一行都是 `self.prune_absent(now_ms)`；lib.rs:1041-1045、1052-1056、1063、1068 均为 `presence.write()`；lib.rs:1068-1079 循环内逐键 `p.maybe_present(&kid, now)`；config.rs:10 `ABSENT_TTL_S: u64 = 600`；lib.rs 中 `allow_threads` 只出现在 990、1283、1350、1373 四处；vllm-0.35.0 offloading/scheduler.py:455-473。
- 影响：retain 每条约 1–3 ns（hashbrown 还要扫描全部控制字节，表扩容后不收缩）。\|absent\|=3,600（600 GET/s × 1% 失败 × 600 s）时每次约 7–11 µs，2048 键首轮（lookup + admit）约 15–45 ms；\|absent\|=1 万时约 25 µs/次、合计约 100 ms；2 万时 80–250 ms；5 万时 0.2–0.6 s。全部发生在持 GIL 的 EngineCore 调度线程上，所有请求的调度与 decode 步一起停顿（ITL 尖刺）；持写锁期间 tokio worker 上的 mark_absent_key、add_own_write、delta 应用也被阻塞。过载时形成正反馈：失败 → absent 增长 → 查找变慢 → 更多截止期失败。
- 修复：过期清理移到 timer_loop（每秒一次），或用按 at_ms 排序的 VecDeque 只弹出已过期的队首；查询只比较被查键自身的 at_ms 并改用读锁；contiguous_present 一次持锁只 prune 一次，且只传 `keys[idx:]`；pymethod 内的长循环用 `allow_threads`；absent 设容量上限；根本上先修 C-1。
- 核实依据：F1-05、F2-05、F3-03、F6-08、F7-06 由核验者确认；F5-M-4 经辩论，仲裁定为 medium（每个新长请求触发一次的调度停顿，\|absent\| 很大时接近 high）。

### EF-2 dispatcher 立即 spawn 全部作业：SRPT、读优先于写、队列上限均失效

- 严重度：high（F1-06）；F3-08、F7-05 为 medium
- 台账：F1-06、F3-08、F7-05（CONFIRMED）；SRPT 不生效的结构问题另见 ST-3（F6-15）
- 位置：crates/kvs3-engine/src/lib.rs:804-866、1121-1131、1189；crates/kvs3-engine/src/sched.rs:4-23；crates/kvs3-engine/src/get.rs:47-51、58-64、165-185；python/kvs3/policies.py:80-94；dev-docs/kvs3-dev-plan.md:726-731
- 核实结论：dispatcher 取到作业就立即 spawn，没有并发上限，SRPT 只决定微秒级的 spawn 先后。实际服务顺序由各作业的 K_WAY 批次在公平（FIFO）信号量 get_sem 上交错决定，近似按批轮转的处理器共享。「读优先于写」只看排队中的读作业，而读作业从不在队列中停留，因此同样失效；没有排队读时 PUT 作业立即 spawn。`remaining_bytes` 从不递减，`GetJob.pos` 从不读取；1024 上限只统计未派发的队列，几乎不会触发。读准入公式中的 q 只计入已通过 Q_max 的在途字节，看不到已 spawn 但在 get_sem 上排队的作业。
- 证据：lib.rs:822-825 `let job = q.reads.remove(i); q.active_jobs += 1;`，:835-846 spawn 后回到循环顶部，只有 None 分支 await（:861-863）；lib.rs:826 `sched::should_start_write(0, q.puts.len())`，sched.rs:21-23；lib.rs:815 是 remaining_bytes 唯一读取点；active_jobs 只在 lib.rs:824/828/842/855 增减，从不用于比较；get.rs:47 `timeout_at(job.deadline.into(), inner.get_sem.acquire())`；policies.py:80 `q = float(self.engine.inflight_read_bytes())`；dev-plan:728-730 要求 SRPT 加老化、读严格优先于写。
- 影响：3 个 2048 键作业运行中（各剩约 43 GB）时，新到的 64 键作业（1.34 GB）只拿到约 1/4 许可，完成时间约为 SRPT 下的 4 倍，而准入按 (0.67+1.34)/b 预测，必然超截止期，尾部键再经 C-1 被删除。8 个加载并发共享 11.5 GB/s 时，一个 32×20 MiB（672 MB）的 2K token 加载在 SRPT 下约 58 ms，按批轮转约 0.47 s，超过其 0.3 s 截止期下限。过载时所有作业同时变慢、在截止期一起失败（SRPT 至少能完成短作业）；写作业与读作业同时占用 RustFS 磁盘与写带宽。
- 修复：dispatcher 只保留有限个活动读作业（如 ⌈max_inflight_reads/K_WAY⌉），其余留在队列按 SRPT+老化排序；或改为对象级中心调度：在排好序的作业中取下一个对象再申请许可；remaining_bytes 随对象完成递减；读队列或活动读作业非空时不启动写作业；准入的 q 改为全部未完成读作业的剩余字节，或按 SRPT 排位计算排在前面的字节；启动前按截止期估算可行性，不可行直接失败、不发起 I/O。
- 核实依据：核验者确认。

### EF-3 单个 GET 作业在一个 tokio 任务内执行，K_WAY=8 锁步 join_all

- 严重度：high（F3-02）；F1-09 为 medium
- 台账：F3-02、F1-09（CONFIRMED）
- 位置：crates/kvs3-engine/src/get.rs:165-185；crates/kvs3-engine/src/lib.rs:835-846；crates/kvs3-engine/src/config.rs:4；crates/kvs3-common/src/s3/http1.rs:268-290；crates/kvs3-engine/src/verify.rs:74；crates/kvs3-engine/src/slots.rs:76-78；dev-docs/kvs3-dev-plan.md:729
- 核实结论：每个 GET 作业是一个 tokio task；`run_get_job` 每批构造 ≤8 个 `fetch_one`，在本 task 内 `join_all`，批与批之间有屏障，批内最慢的对象决定整批完成时间。`fetch_one` 内没有 spawn，作业内的全部 recv 拷贝、extend、xxh3、write_slot 的 CPU 都串行在同一时刻的一个 worker 上。vLLM v0.35.0 对一个请求在一步内的全部 tier 命中只发一次批量 submit_load，所以 2048 键就是一个作业。不同请求的作业可以并行在不同 worker 上，因此这是单请求/单作业的吞吐上限，不是实例总吞吐上限。
- 证据：get.rs:175-180 `let end = (idx + K_WAY).min(n); … futures::future::join_all(futs).await;`；config.rs:4 `K_WAY: usize = 8`；lib.rs:837 每作业一次 `tokio::spawn`；vllm-0.35.0 offloading/scheduler.py:458-466、tiering/manager.py:864-898。
- 影响（估算，需实测）：每个 20 MiB 对象在作业线程上的 CPU ≈ recv 2.1–3.0 ms + extend 约 2.1 ms + 首次触页 0–2.6 ms + xxh3 0.7–1.4 ms + 写槽 2.1–2.6 ms ≈ 7–12 ms，单作业上限约 1.8–3.0 GB/s，仅为 11.5 GB/s 链路的 16–26%。网络受限时锁步再打折：有效并发 = 8×E[T]/E[8 个中的最大值]，延迟变异系数 0.3 时约 5.6（损失约 30%），0.5 时约 4.7（损失约 42%）；单个慢 GET（最长 get_timeout 5 s）阻塞整批。2048 键（42.9 GB）单请求需 14–24 s（链路极限 3.7 s），T_rec≈14.75 s 的截止期经常被击穿，再经 C-1 被误删。即便改成滑动窗口，K_WAY=8 也要求单对象耗时 ≤ 8×20.97 MB/11.5 GB/s = 14.6 ms 才能跑满链路。
- 修复：每个对象独立 spawn（JoinSet / FuturesUnordered）实现滑动窗口，完成一个立即补一个，窗口 = min(剩余, max_inflight_reads, ⌈B_share×T_est/row_bytes⌉)；或 `futures::stream::iter(..).buffered(K_WAY)` 保持前缀顺序；截止期到达后停止补位；校验与拷贝放到专用计算线程或 spawn_blocking；配合 1.6 把每对象 CPU 降到 recv+hash。
- 核实依据：核验者确认。

### EF-4 读预算 Q_max 可低于一行且无唤醒，等待者占着许可：GET 路径可冻结到截止期

- 严重度：high（F3-04）；F1-10 为 medium（类别 correctness）
- 台账：F3-04、F1-10（CONFIRMED）
- 位置：crates/kvs3-engine/src/budget.rs:57-101；crates/kvs3-engine/src/get.rs:18-26、46-78；crates/kvs3-engine/src/lib.rs:638-646、764-773；python/kvs3/policies.py:80-93；dev-docs/kvs3-dev-plan.md:799-802
- 核实结论：Q_max = B_share×1 s，B_share = min(EMA, grant)，EMA 是「已完成 GET 字节」的 1 s 指数平均。空闲之后的某个 1 s 窗口若只完成 1 个对象，EMA = 0.632×row < row，Q_max 小于一行，任何 GET 都无法开始。sample_tick 把 EMA 清零、心跳更新 grant 之后都不唤醒等待者，唯一的唤醒是 `ReadGuard::drop` 里的 `notify_one`。`fetch_one` 先占 get_sem 许可再等预算，因此只要 4 个作业（4×8 个 future）在死区内到达，就会占满全部 32 个许可；之后所有新作业都在 FIFO 的 get_sem 上排队，直到这些持有者各自的截止期（0.3–20 s）到期。也就是说整个 GET 路径最长可冻结约 20 s，期间失败的键再经 C-1 被墓碑。较常见的弱化形态（窗口内完成 2–5 个）只把在途限制为 1–3 个对象（约 1.4–4 GB/s），不超过 1 s 即恢复。准入使用同一个 b_share，轻载后 EMA 偏小会让请求被拒，且拒绝结论缓存在 `st.admitted` 直到请求结束。实现与 dev-plan:799-802 的定义一致，设计本身缺少 Q_max≥row 的下限。
- 证据：budget.rs:63-69（空窗口时 `self.ema = 0.0`，否则 `alpha = 1.0 - (-dt).exp()`）、:89-94 `if self.ema > 0.0 { self.ema.min(g) } else { g }`、:99-101 `q_max()` 等于 `b_share()`；get.rs:47 先 `get_sem.acquire()`，:58-77 `fits = inflight + row <= qmax`，不满足就 `timeout_at(job.deadline, notify_budget.notified())`；全仓唯一的唤醒是 get.rs:24 `notify_one()`；lib.rs:772-773 只调 sample_tick；policies.py:60-62 缓存 admitted。node 计算：空闲后完成 1 个对象时 EMA=13,256,529 B < 20,971,520 B。
- 影响：触发是概率性的（突发开始后的第一个 1 s 边界恰好落在第 1、2 个完成之间），一旦触发就卡到截止期：该请求 TTFT 增加整个截止期，剩余键全部失败并被误删。准入侧：EMA=13.3 MB/s 时 2.7 GB 命中的预测 ETA≈203 s，必被拒。
- 修复：Q_max 设下限（至少 K_WAY×row_bytes，grant 允许时取 max_inflight_reads×row）；只有上一窗口确实受限（在途已到上限或有排队）时才用 EMA 收紧，空闲后回到 grant；准入不要把受需求限制的 EMA 当作可用带宽；sample_tick 与 on_heartbeat_ok 之后调用 `notify_waiters()`；先拿预算再拿许可，或等待期间释放许可；或改用按字节计数的 tokio Semaphore（acquire_many）代替 Mutex+Notify。
- 核实依据：核验者确认。

### EF-5 读份额恒为 link/N_active：多实例下读准入几乎全部被拒

- 严重度：high
- 台账：F3-M-01（CONFIRMED，核验者新发现，经辩论）
- 位置：crates/kvs3-engine/src/budget.rs:79-97；crates/kvs3-engine/src/lib.rs:625-637；crates/kvs3-kvcat/src/state.rs:754-791；crates/kvs3-kvcat/src/shares.rs:2-66；python/kvs3/policies.py:76-98；deploy/vllm/llama31-70b.json
- 核实结论：引擎心跳上报的 read_demand 恒等于 link_bytes_per_s，权重恒为 1.0；kvcat 把 5 s 内有心跳的实例都算作活跃（空闲实例每 1 s 也发心跳）；weighted_max_min 在需求全部相等时退化为平分，grant ≡ link/N_active。b_share = min(EMA, grant) ≤ link/N_active，`ReadPolicy.admit` 据此估算 ETA 并把结论缓存到请求结束；kvcat 不可达时回退为 link/fleet_size（模板 fleet_size=8）。按模板参数（a=5.05e-5、b=4.73e-10、γ=1.2、t_fixed=0.05 s、H2D 25 GB/s）复算 70B（每 64 token 20 MiB，tp=8）在 c=0 时的最小准入长度：N_active=8 时 L≥298,048 token，超过 128K 上下文上限，永不准入（32K 的加载要求本地已有 ≥134K token）；N_active=4 时 ≥97,856；N_active=2 时 ≥7,808；N_active=1 时 2,048。dsv3（MLA，约 4.5 MB/行）在 N_active=8 时从 4,416 token 起即准入。因此「几乎全部被拒」专指 70B 这类大行模型，但根因（份额分配不做工作守恒）与模型无关。另外 EMA 只统计已完成 GET 的字节、受需求限制，轻负载之后 b_share 会被进一步压低。
- 证据：budget.rs:79-81 `fn read_demand_bytes_per_s(&self) -> f64 { self.link_bytes_per_s }`；lib.rs:625-636 `read_weight: 1.0`；engine config.rs:7 HEARTBEAT_MS=1000；kvcat state.rs:16 HEARTBEAT_ACTIVE_MS=5000、:755-761、:777 `weighted_max_min(&read_demands, &read_weights, link)`；shares.rs:15-21、46-56；budget.rs:87-95；policies.py:89-92、:95 `st.admitted = ok`。
- 影响：多实例部署下，冷层对 70B 典型请求基本「只写不读」（lookup_decisions_total{decision=admission}），与链路实际是否空闲无关。
- 修复：上报真实读需求（最近窗口内已准入或排队待取的字节速率，并设下限防止反馈收缩）；kvcat 只在有需求的实例间做 max-min，或改为工作守恒分配（grant = link − 其他实例近期实际用量）；准入改用可用带宽估计，如 min(链路剩余, 单作业实测吞吐)；EMA 只在本实例饱和时参与取 min；`st.admitted` 设有效期。
- 核实依据：经辩论，仲裁确认（node 复算脚本 scratch-review/F3v/admit.js、scratch-review/DEF/admit_dsv3.js）。

### EF-6 写令牌桶容量只有 1 s，且第一次不足就永久关闭该请求的写链

- 严重度：high
- 台账：F2-M-4（CONFIRMED，核验者新发现，经辩论）、F4-06（CONFIRMED）
- 位置：python/kvs3/policies.py:149-153、190-199、204-208；crates/kvs3-engine/src/budget.rs:25-47、123-162；crates/kvs3-kvcat/src/state.rs:769-790；python/kvs3/config.py:184-192；dev-docs/kvs3-dev-plan.md:803、931；vllm-0.35.0 tiering/manager.py:1102-1113、offloading/scheduler.py:1564-1569、store_triggers/on_compute.py:126-150
- 核实结论：写令牌桶容量 = 速率×1 s，每实例速率 ≤ write_static_rate_bytes_s = 125 MB/s（kvcat 下发前取 min(static_cap)，8 实例时约 124.4 MB/s），一次最多放行 ⌊125e6/row_bytes⌋ 个键：20 MiB 行 5 个、16 MiB 行 7 个、dsv3 行约 6 个。`plan()` 第一次 `try_take` 失败就设 `st.store_frontier_ok=False` 并 break，该字段在请求生命周期内永不恢复，此后同一请求的所有 store 作业在 L3 前置检查处直接返回空计划。L0 只要求令牌 >0，令牌处于 (0, row_bytes) 时到达的请求写 0 个键就被关闭（补满一行约 169 ms）。vLLM v0.35.0 在 complete_store 时以一次 GPU→CPU store 作业的全部 key 为每个 tier 创建一个 cascade 作业，OnCompute 触发器每步为每个请求生成一个包含该步全部新 chunk 的作业，所以一个请求最多写入一个桶突发。实现与 dev-plan:803、:931 一致，问题在设计层面，并与 FINAL_PLAN:612 的 32K frontier 窗口目标冲突。
- 证据：policies.py:152-153 `if not st.store_frontier_ok: return self._empty("L3")`；:205-208 `if not self.engine.try_take_write_bytes(row_bytes): st.store_frontier_ok = False … break`；rg 显示 store_frontier_ok 只在 request_state.py:29 初始化为 True、policies.py:197/206 置 False；budget.rs:27 `capacity = static_write * 1.0`、:126 `self.write_capacity = rate * 1.0`、:152-161；kvcat state.rs:784-788 `.min(static_cap)`。算术：125,000,000/20,971,520 = 5.96；/16,777,216 = 7.45；20,971,520/124.4e6 ≈ 0.169 s。
- 影响：每个请求最多为缓存新增 5–7 块（320–448 token；dsv3 约 1536 token），frontier_window_tokens=32768 对单个请求不可达；128K token（2048 行）的请求最多写约 0.3% 就闭锁，若桶已被别的请求取空则终生 0 写入。second_hit 模式下同一前缀每推进 5 块约需 2 个请求，完整写入一个 128K 前缀需要数百个共享该前缀的请求（F2-M-4 估约 800 个，F4-06 估约 290 次合格重复）。session 类每轮追加超过约 448 token 时，缓存前缀越来越落后于实际上下文。低并发时令牌桶满额闲置（每 10 s 一个长请求只用到预算的约 9%），高并发时多数请求只写 0–1 块即被关闭。
- 修复：令牌不足时只截断本作业并记录断点，不永久关闭写链（父块已写或已保留时后续作业可继续，缺父的情况 L3 会自然拒绝）；桶容量至少覆盖一个典型 cascade 作业（max_num_batched_tokens/tokens_per_chunk 行）或 frontier_window 对应的字节，按请求公平分配，或按作业预留令牌、允许短时排队；同步修订 dev-plan §5.2.12 与 FINAL_PLAN §6.2 的 L5 规则。
- 核实依据：F4-06 由核验者确认；F2-M-4 经辩论由仲裁确认。

### EF-7 kvcat GC 每淘汰一个对象就在全局写锁下全表扫描（O(N·E)）

- 严重度：high（F3-05、F5-06、F7-M-01、F6-M-05）；F2-02 的同一部分随其 critical 评级计入 C-4
- 台账：F5-06（CONFIRMED）、F3-05（PARTIAL，经辩论）、F7-M-01（CONFIRMED，核验者新发现，经辩论）、F6-M-05（CONFIRMED，核验者新发现，经辩论；扫描部分）、F2-02（CONFIRMED；扫描部分）
- 位置：crates/kvs3-kvcat/src/gc.rs:35-139、84-93、141-206；crates/kvs3-kvcat/src/main.rs:101-111；crates/kvs3-kvcat/src/config.rs:12-17、99-108；crates/kvs3-kvcat/src/state.rs:483-486
- 核实结论：usage>hw 时 gc_tick 进入淘汰循环：每轮取 namespaces 全局写锁，遍历所有命名空间的所有对象（每个 Present 对象一次 child_count 的 SipHash 查找，每个叶子候选克隆 ns 与 key 两个 String），只墓碑 1 个就释放锁，下一轮重新全表扫描，复杂度 O(N·E)。循环内没有 await，GC 任务被 5 s interval 串行 await，同步占住一个 tokio worker。std futex RwLock 的写者可以无视等待位抢锁，GC 线程 drop 后立即重新拿到锁，被唤醒的请求线程几乎抢不到；所有 API 都先经 ensure_ns 取写锁，即便拿到锁也常要等半次扫描（0.25–0.6 s），超过引擎 200 ms 超时——驱逐期间 kvcat 对引擎等同宕机。DeleteObjects 阶段排在淘汰循环之后；ew/hw 写开关只在 tick 开头评估一次（F3-05 原文「用量升到 0.92 触发全局禁写」不成立，实际停写发生在引擎侧：连续 600 s 联系不上 kvcat 后 write_auto_stopped）。本 tick 产生的墓碑在本 tick 内不会到期。
- 证据：gc.rs:99-133（`loop { … let mut map = state.namespaces.write().unwrap(); for (ns, st) in map.iter() { for (k, o) in st.objs.iter() { … } } … st.tombstone(&key, now_ms) … drop(map); }`）；gc.rs:110 child_count.get、:114 `let cand = (ns.clone(), k.clone(), …)`；main.rs:104-109；state.rs:483-486（调用点 :489/:517/:563/:600/:624/:682/:730）；引擎 lib.rs:591-600、671-683。
- 影响：默认容量 20×7.68 TB = 153.6 TB、20 MiB 行：越过 hw 时 N ≈ 0.85×153.6e12/1.25/20.97e6 ≈ 4.98M，需淘汰 E ≈ 73–81 万个（16 MiB 行约 92 万）；每对象 50–250 ns，单次扫描 0.25–1.25 s，单轮约 2–10 天（叠加 C-4 的第二轮，合计约 6–14 天）。期间：磁盘空间不释放；被逐个墓碑的对象经 delta 从实例视图消失；claim/publish/report/heartbeat/delta 大量超时，600 s 后全舰队 write_auto_stopped，claim 降级为本地判重，publish 积压；最小权限部署下新实例无法注册。缓存写满到 hw 是稳态必然事件，不是边角情形。
- 修复：维护按 (class order, t_access, key) 排序的叶子索引（BTreeSet 或堆），在 publish/access/tombstone/child_count 变化时增量更新，一次持锁批量弹出；每批数千个后释放锁并 yield，限制单个 tick 的持锁时长，或放进 spawn_blocking / 在锁外基于快照选候选；每个 tick 都执行到期删除并重新评估 ew。**必须与 C-4 同时修复**，否则加速后的驱逐会在 60 s 宽限期内整库清空。
- 核实依据：F5-06 由核验者确认；F3-05、F6-M-05、F7-M-01 经辩论由仲裁确认（算术复核脚本 scratch-review/DEF/gcsim_real.js）；F2-02 见 C-4。

### EF-8 kvcat 快照在全局写锁内同步重建 + 引擎只等 200 ms + 增量日志 1200 条 → 410 循环

- 严重度：high
- 台账：F2-04、F3-06、F5-07（CONFIRMED）；F6-M-01（CONFIRMED，核验者新发现，经辩论）。回退桶名写死见 I-9（F2-M-3）
- 位置：crates/kvs3-engine/src/kvcat_client.rs:21-27、44-48；crates/kvs3-engine/src/lib.rs:182-192、366-389、553-603；crates/kvs3-kvcat/src/state.rs:158-177、179-197、210-237、239-288、483-526；crates/kvs3-kvcat/src/main.rs:112-126；crates/kvs3-kvcat/src/snapshot.rs:15-41；crates/kvs3-kvcat/src/api.rs:70-79；crates/kvs3-common/src/fuse16.rs:15-23、47-55
- 核实结论：
  - 引擎对 kvcat 的所有请求统一使用 200 ms 超时（计时包含读完响应体），快照请求也一样。
  - kvcat 的 `snapshot()` 在 namespaces 全局写锁内执行，只要 seq 变过就同步重建：克隆全部 Present 键、排序（对数百万个堆上字符串排序，比较时随机解引用）、Fuse16::build、base64，再 clone 一份。handler 同步调用，客户端超时不会取消服务端的重建。
  - 每次 insert_present、tombstone、purge 各让 seq+1 并追加一条 delta，日志只保留 1200 条。按舰队 50–150 PUT/s、每个对象生命周期约 3 条计，日志只覆盖约 3–8 s（库未满时约 8–24 s）；since 早于最旧条目即返回 410。
  - 超时后引擎回退到 S3 上每 300 s 才写一次的 `kvcat-meta/<ns>/snap-latest`，并把 control.seq 设为这个旧 seq。旧 seq 必然落在日志窗口之外 → 下一轮 delta 立即 410 → 重拉快照 → 再 410，每秒一次，直到恰好拉到持久化后几秒内的快照（平均约 150 s）。每次重拉都让 kvcat 在全局写锁内全量重建一次；多个实例同时 410 时 kvcat 几乎持续持写锁，其他实例的 heartbeat/claim/publish/report 全部超时。kvcat 停机恢复后，pending_publishes 一次发布超过 1200 个对象也会把所有实例推出日志窗口（C-8）。
  - 410 分支里拉取失败时既不打日志、也不设置 catalog_down_start，视图静默冻结，catalog_lag_seconds 仍显示 0；meta 桶名不是 kvcat-meta 时回退必然失败，实例无法完成 initial_init，一直 100% MISS（I-9）。
  - persist_all 每 300 s 在写锁内重建快照、在读锁内深拷贝整个 NsState，大命名空间下每 5 min 一次秒级全局停顿（EF-9）。
- 证据：kvcat_client.rs:25 `timeout_ms: 200`，:45 套在每个请求上；lib.rs:372-376 `tokio::time::timeout(Duration::from_millis(200), kvcat.snapshot(&ns_id))`，:377-388 `s3.get("kvcat-meta", &key)`；lib.rs:583-589 TooFarBehind → fetch_snapshot（Err 分支什么都不做）；lib.rs:191 `control.seq = snap.seq`；kvcat state.rs:490 `namespaces.write()`，:493-500 `s.seq != st.seq` 即重建，:159-165 present_keys → sort → Fuse16::build，:173 `snap.clone()`；state.rs:180-195 `self.seq += 1` 与 `while self.log.len() > 1200 { pop_front }`，:226/:232/:286 各追加一条；:520-526 410 判定；main.rs:116 间隔 300 s；fuse16.rs:48-55 段长取 2 的幂。
- 影响（估算，需实测）：重建耗时 n=1M 约 0.35–1 s，n=5–6M 约 1–5 s；约 30 万键起就超过 200 ms。达到该规模后，每次实例启动、扩容、滚动发布，以及每次 GC 删除突发（单轮超过 1200 条）都会触发：(a) 实例视图停留在最多 5 min 前——新发布的对象不可见（漏命中、重复写），已删除的对象仍判 HIT 后 GET 404；(b) 每个实例每秒下载并解码一次约 33.6 MB 快照（16 个实例约 537 MB/s，约占存储网卡 4.7%），平均持续约 150 s，每次事件约 5 GB；(c) kvcat 被拖慢又使更多实例落后，可自我维持，对全舰队等同 kvcat 不可用：claim 降级、publish 积压。
- 修复：kvcat 侧在锁外基于副本（或增量维护过滤器）后台构建快照，按 seq 缓存并限频，`/snapshot` 直接返回最近一次结果，差额由 delta 补齐；delta 日志按时间保留（至少覆盖持久化周期，如 10 min），批量 publish 合并为一条；S3 snap-latest 在每次重建后写入并带 seq；Fuse16 段长不必取 2 的幂（按 1.23×N/3 取整约省 47%）；ensure_ns 先用读锁检查。引擎侧快照请求单独使用秒级超时并流式下载；连续 410 指数退避并告警；meta 桶名从配置或 kvcat 响应获取（I-9）；回退失败时设置 catalog_down_start 并打日志。
- 核实依据：F2-04、F3-06、F5-07 由核验者确认；F6-M-01 经辩论由仲裁确认。

### EF-9 kvcat 全局写锁与周期性全表操作

- 严重度：medium
- 台账：F3-M-03、F5-M-3（CONFIRMED，核验者新发现，经辩论）；F3-15、F2-11（CONFIRMED，本条取其锁粒度/全表扫描部分；状态无界增长部分见 ST-2）
- 位置：crates/kvs3-kvcat/src/gc.rs:46-62、141-166、208-214；crates/kvs3-kvcat/src/state.rs:17、81-85、134-146、483-486、623-662；crates/kvs3-kvcat/src/snapshot.rs:15-57；crates/kvs3-kvcat/src/main.rs:101-126；crates/kvs3-kvcat/src/api.rs:70-174；crates/kvs3-engine/src/lib.rs:733-740；python/kvs3/policies.py:134-138
- 核实结论：
  - （F3-M-03）无论 usage 多少，每个 gc_tick（5 s）都对全部对象遍历 4 次：gc.rs:49-62 读锁下统计；:141-166 写锁下 `iter_mut` 找到期墓碑；:208-214 在同一个读守卫内先 `present_count()` 再 `tombstone_count()`。snapshot、delta、claim、publish、report、register、heartbeat 都先经 ensure_ns 取 namespaces 写锁，所以读锁下的遍历同样挡住全部 API；handler 在 async fn 中同步获取 std 锁，等锁时还占住 tokio worker。规模（hw=0.85、153.6 TB、×1.25）：20 MiB 行 N≈4.98M，16 MiB 行 N≈6.2M（原文「8 MiB 行（8B 模型）」有误，8B 模板为 16 MiB 行）；HashMap 约 1 GB。单次遍历约 50–100 ms，每 5 s 合计约 0.2–0.4 s（占 4–8%）；最长连续停顿是第 3、4 遍，约 100–200 ms，接近引擎 200 ms 超时。
  - （F5-M-3）`report()` 在全局写锁内无条件对 frontier 表（TTL 6 h）全表 retain，即使请求中没有 frontier 条目；有流量的实例基本每秒调用一次。舰队 100 req/s 时约 216 万条，每次 retain 约 11–22 ms，16 个实例时每秒 0.17–0.35 s 写锁被占用（20 req/s、8 实例时约 2–4%）。每个 Frontier 带一个 HashSet<String> 保存 6 h 内的全部 req id，而代码只需判断计数是否 ≥2；frontier 还随 NsState 每 5 min 被深拷贝和序列化。
  - （F3-15 / F2-11）每个请求都取 namespaces 写锁（ensure_ns 的 `entry().or_default()`）；persist_state 在读锁下 clone 整个 NsState，期间所有 handler 的 ensure_ns 写锁被挡住（std RwLock 写者优先），500 万对象时为秒级全局停顿；frontier 的 reqs 集合没有上限。
- 证据：gc.rs:49-62、143-145、209-211；state.rs:134-146（present_count、tombstone_count 各遍历一次）；state.rs:483-486 及调用点 :489/:517/:563/:600/:624/:682/:730；state.rs:651-652 `st.frontier.retain(|_, f| now_ms.saturating_sub(f.last_ms) <= FRONTIER_TTL_MS)`，:17 `FRONTIER_TTL_MS = 6 * 3600 * 1000`，:655-657 `entry.reqs.insert(f.req.clone())`；snapshot.rs:36-43 `map.get(ns).cloned()` → `serde_json::to_vec` → `zstd::stream::encode_all`；main.rs:116；lib.rs:733-740；policies.py:135-138。
- 影响：与 GC 淘汰（EF-7）、快照重建（EF-8）、持久化叠加后，引擎侧 200 ms 的 kvcat 超时更容易被触发，进而放大 I-8（无 claim 并发写）、EF-12（同步 publish 计入背压）、C-8（publish 积压）。frontier 约 250 B/条，216 万条约 0.5 GB。
- 修复：在 insert_present/tombstone/purge 中增量维护 present/tomb 计数与 total_len，GC 统计改为 O(1)；墓碑按 at_ms 建有序索引，只弹出已到期项；frontier 的 TTL 清理移到 GC tick 或按 last_ms 的时间队列增量过期，reqs 最多保存 2 个 id 或只存计数，frontier 不持久化；ensure_ns 改为读锁快路径；按 ns 分锁（DashMap 或 `Arc<RwLock<NsState>>`），长操作放 spawn_blocking；持久化改为增量日志或读锁内流式序列化。
- 核实依据：F3-15、F2-11 由核验者确认；F3-M-03、F5-M-3 经辩论由仲裁确认（耗时按内存带宽估算，准确锁占用比例需实测）。

### EF-10 熔断器每记录一个样本就对 10 s 窗口全量排序，并与调度线程的 read_ready 争锁

- 严重度：medium
- 台账：F1-11、F2-10、F3-09（CONFIRMED）；F5-M-8（PARTIAL，核验者新发现，经辩论）。F1-11 中「截止期取消被记为存储错误」的部分见 C-6
- 位置：crates/kvs3-engine/src/breaker.rs:80-106；crates/kvs3-engine/src/get.rs:94-104、157；crates/kvs3-engine/src/lib.rs:246-260；python/kvs3/vllm_tier.py:199；python/kvs3/policies.py:146
- 核实结论：Closed 状态且窗口样本 ≥20 时，每次 record 都要 filter 计数、collect 出新的 Vec<f64> 并稳定排序（O(n log n)），全程持 breaker Mutex。调用来源：每个成功 GET、每个超时/IO/5xx 的 GET、每个失败的 PUT。调度线程每次 lookup 都经 read_ready → is_read_ready 在持 GIL 的状态下获取同一把锁（write_ready 也经过它）。只有单实例 GET 速率高时才明显：548–685 GET/s 时窗口 n≈5.5k–6.9k，单次 record 约 0.05–0.3 ms，IO 侧 CPU 约为单核的 3–20%，锁占用率 ρ 同量级；8 个实例平分链路时（每实例约 70 GET/s，n≈700–750）可以忽略。总成本随 GET 完成速率 r 按 O(r²·log r) 增长，小行配置下（如测试用 1,835,008 B 行，线速约 6.3k GET/s）这把锁会把每实例 GET 完成速率限制在约 2–3k/s（估算）。
- 对调度线程的影响（仲裁修正）：lookup 是紧凑的连续调用，每个持锁区间最多被撞上一次，额外等待约为该轮 lookup 循环自身耗时的 ρ/(1−ρ)，即 3–25%，一般为数 ms 到十几 ms。原文「2048 键一轮 6–98 ms」只有在单次 lookup 耗时与持锁时长相当（例如 EF-1 中 absent 很大）时才接近。
- 证据：breaker.rs:94-101 `if self.samples.len() >= 20 { … let mut lats: Vec<f64> = self.samples.iter().map(|s| s.2).collect(); lats.sort_by(…)`；get.rs:102/115/128/157 各处 record；lib.rs:253-259 `self.breaker.lock().unwrap().is_closed(now_s)`；vllm_tier.py:199 每次 lookup 调 `self._eng.read_ready()`。
- 修复：错误计数与样本数改用按 1 s 分桶的环形计数器；p99 改用固定对数桶直方图（按 1 s 子窗口滚动）或 P² 估计，O(1) 更新，在 timer_loop 至多每 100 ms 计算一次（或 select_nth_unstable）；熔断状态放进 AtomicU8 + AtomicU64(open_until)，read_ready 无锁读取，Open→HalfOpen 用 CAS。
- 核实依据：F1-11、F2-10、F3-09 由核验者确认；F5-M-8 经辩论，仲裁裁定 PARTIAL（量级修正）。

### EF-11 调度线程上的 Python 逐键/逐作业/逐步开销

- 严重度：medium（F3-14、F2-12）；F3-17 为 low
- 台账：F3-14、F2-12、F3-17（CONFIRMED；F2-12 中 L5 失效的部分见 C-12）
- 位置：python/kvs3/vllm_tier.py:186-192、194-226、248、258、260-261、316、362-377；python/kvs3/policies.py:59-98、144-222、224-245；python/kvs3/namespace.py:31-48、106-110；python/kvs3/compat.py:40-45；python/kvs3/metrics.py:98-135、150-152；crates/kvs3-engine/src/lib.rs:276-319、905-937；crates/kvs3-common/src/key.rs:60-63
- 核实结论：
  - （F3-14）lookup 每键 2–3 次 FFI（read_ready、is_absent、maybe_present），metrics.inc 每次新建 labels dict 与 sorted tuple；admit 对前缀二次排序、`keys.index`（O(N)）、contiguous_present；plan 中每个入选键最多 4 次 FFI（auto 类的 frontier_count、maybe_present_for_write×2、try_take_write_bytes），每次 maybe_present_for_write 还带 EF-1 的全表 prune；写入元数据 JSON 往返。
  - （F2-12）`plan()` 对每个 store 作业都取全部前缀键、用 Python lambda 再排序一次、重建 pos_map 与 group_parent_map，代价 O(P)。vLLM 0.35 在请求到达时就为整个 prompt 登记了全部 offload key，所以从第一个作业起 P 就是整个 prompt 的键数，单请求开销 ≈ 作业数 × O(P)（核验修正：与作业数线性相关，不是 P²/2）。
  - （F3-17）`get_stats` 每步都返回非空统计：每步重建 18 个 MetricDef、调用含 prune 的引擎 `stats()`；`_count_inflight` 为 O(J)；`_ready_denial_label` 调 `stats()`（取 4 把锁）。vLLM 每步都会经 connector 调用 tier.get_stats；没有执行模型时 EngineCore 约每 1 ms 空转一步。
- 证据：vllm_tier.py:199/211/221；metrics.py:132-135 `tuple(sorted(...))`；policies.py:63 二次排序、:65 `keys.index(key)`、:165-167 prefix/pos_map/prev_map、:186-207 每键 FFI、:221 `json.dumps` → lib.rs:906 `serde_json::from_str`；compat.py:44-45；namespace.py:39-48（key_group 每键 `int.from_bytes(key[-4:])`）；vllm_tier.py:363 `self._eng.stats()`、metrics.py:99 每次 `build_metric_definitions()`、:111-119 每步 set_gauge；vllm-0.35.0 v1/core/sched/scheduler.py:2776、offloading/scheduler.py:1598-1605、tiering/manager.py:1374-1376、engine/core.py:1943-1944。
- 影响（估算）：lookup 3.5–5 µs/键 + admit 2–3 µs/键，2048 键新请求首轮约 11–16 ms（不含 EF-1 的 prune 与 EF-10 的锁等待），集中在一个调度步内，使该步所有 decode 请求的 ITL 增加同等时长。plan 每个前缀键每作业约 0.7–0.85 µs，P=2048 时每作业 1.4–1.7 ms；128K 提示词按 2K–8K token 分块预填充需 16–64 个 store 作业，每请求约 13–55 ms 调度线程时间。每步簿记约 60–100 µs：忙碌 decode（20–100 步/s）占调度线程 0.1–1%，等待加载的空转步（约 1000 步/s）占单核 6–10%；500 个在途作业时每次提交/完成约 20 µs。
- 修复：每步缓存 read_ready（或改为原子快照）；把 contiguous_present 的结果缓存进 ReqState，[idx, idx+n) 直接判 HIT 不再 FFI；提供批量 API（lookup_many / plan_many）一次完成 presence、frontier 与令牌；ReqState 增量维护有序前缀与 pos/parent 映射（只追加新键）；指标用预构造的常量标签；元数据直接传 list/tuple；缓存 MetricDef 表，引擎指标只在变化或每 N 秒上报；未就绪原因用原子快照代替 `stats()`；inflight 用计数器维护。
- 核实依据：核验者确认。

### EF-12 PUT 作业内串行、同步等待 claim 与 publish，kvcat 时延被计入 vLLM 背压

- 严重度：medium
- 台账：F3-12（CONFIRMED）；F3-M-05（PARTIAL，核验者新发现，经辩论）；F2-09（PARTIAL，经辩论；本条取其串行部分，熔断部分见 C-6）
- 位置：crates/kvs3-engine/src/put.rs:18、33-42、45-165、167-187、194-202；crates/kvs3-engine/src/lib.rs:848-859；crates/kvs3-engine/src/kvcat_client.rs:25、104-113；vllm-0.35.0 vllm/v1/kv_offload/tiering/backpressure.py:85-111、148-159、341-343；tiering/manager.py:693-713；dev-docs/kvs3-dev-plan.md:715-720
- 核实结论：
  - （F3-12）`run_put_job` 在一个作业内逐键串行 PUT（每作业并发 1），作业开头 await claim、结尾 await publish（各 200 ms 超时）；max_inflight_puts 只跨作业生效。
  - （F2-09，仲裁修正）作业内串行的影响很小：L5 令牌桶使每个作业最多 5–7 个键（EF-6），串行只多出约 0.1–0.3 s 的 pin 时间；每实例写吞吐受令牌桶（约 6 行/s）而非串行限制。原文 K=64 的例子不可达。
  - （F3-M-05，仲裁修正）`run_put_job` 在构造 CompletionData 之前同步 await `kvcat.publish`（失败才转入 pending_publishes），dispatcher 等其返回后才 push_completion；而 dev-plan §5.2.6（715-720 行）要求先上报 Completion、再异步 publish。作业开头的 claim 属于设计内同步段，不算偏离。vLLM 用（处理完成时刻 − submit_time）/MiB 更新背压 EMA，所以 publish 时延直接计入背压；可归因于同步 publish 的只有 publish 本身（≤200 ms）。单键 20 MiB、t_put=50 ms 的作业：kvcat 正常（每次调用 1–2 ms）时影响可忽略；kvcat 每次调用 30 ms（GC 遍历、frontier retain、持久化深拷贝等锁停顿期间）时，同步实现为 5.5 ms/MiB，ThrottledDrop 约丢弃 19%，按设计异步则为 4.0 ms/MiB，恰好等于 high_water、不丢弃；kvcat 超时时同步 22.5 ms/MiB、异步 12.5 ms/MiB，都 ≥3×high_water、都 100% 丢弃，这种情况不能归因于同步 publish。多键作业时影响被摊薄；主层 pin 与 drain/pause 的等待最多多出约 0.2 s（原文 0.4 s 把设计内同步的 claim 也算了进去）。
- 证据：put.rs:45 `for i in 0..n {` → :84 `put_sem.acquire().await` → :120-124 await PUT → :143 `drop(permit)`；put.rs:33-42 claim；put.rs:167-187 publish 位于 :194-202 构造 Completion 之前；lib.rs:851-852 `let comp = put::run_put_job(...).await; inner2.push_completion(comp);`；backpressure.py:148-159 `elapsed = time.monotonic() - submit_time`、:343 `s_per_mib = elapsed_s / (num_bytes / self._MIB)`、:85-111 丢弃率 min(1, (ema−high)/high/2)；tiering/manager.py:710 `detector.update(tj.submit_time, num_bytes)`。
- 影响：目录服务一变慢（EF-7、EF-8、EF-9 的锁停顿）就会被放大成 vLLM 侧丢弃 cascade 写入，再叠加 EF-6/I-3 的 L3 闭锁，丢一个作业即截断整个请求后续的写入。
- 修复：按设计先 push_completion，把 publish_objs 放入 pending_publishes，由 report_loop 分块、带退避批量发送（同时缓解 C-8）；claim 失败时快速降级（kvcat 客户端熔断或缩短超时）；作业内用有界并发窗口（JoinSet + put_sem）、claim 与 PUT 流水化（次要）。
- 核实依据：F3-12 由核验者确认；F2-09、F3-M-05 经辩论，仲裁裁定 PARTIAL。

### EF-13 io.cpu_list 绑核作用在 EngineCore 主线程上，kvs3-io 线程反而没有绑核

- 严重度：medium
- 台账：F1-13、F3-11、F4-10、F7-07（CONFIRMED）；F6-05（CONFIRMED，经辩论；评审原定 high）
- 位置：crates/kvs3-engine/src/lib.rs:990-1007；crates/kvs3-engine/src/numa.rs:35-59；python/kvs3/vllm_tier.py:129-131、161-169；python/kvs3/compat.py:12；deploy/vllm/*.json:42；dev-docs/kvs3-dev-plan.md:484、621
- 核实结论：`Engine.start` 先 `rt_builder.build()`（tokio 1.55 在 build 内 launch，立即创建 worker 线程，继承调用线程当时的亲和性），之后才对调用线程执行 `sched_setaffinity(0, …)`，返回值被 `let _` 丢弃；`py.allow_threads` 不切换 OS 线程。vLLM v0.35.0 没有 start_background_init 钩子，start 在 `RustFSKVTier.__init__` 中直接调用，调用线程就是 EngineCore 主线程（Scheduler 构造 → OffloadingConnectorScheduler → spec.get_manager() → 创建 tier）。EngineCoreProc 在 `super().__init__` 之后才创建 ZMQ input/output 线程，它们继承收窄后的掩码。单卡部署时 vLLM 默认 UniProcExecutor，模型前向也在这个线程上执行。结果与设计（dev-plan:484 要求 cpu_list 避开 EngineCore 主线程，:621 写明 kvs3-io 线程绑定 io.cpu_list，验收项 T1.6）完全相反。
- 证据：lib.rs:999 `let rt = rt_builder.build()…`，:1002-1006 `let _ = numa::bind_current_thread(&cpus);`；numa.rs:50 `libc::sched_setaffinity(0, …)`；tokio-1.55.0 runtime/builder.rs:2401-2403、scheduler/multi_thread/worker.rs:515-527；vllm-0.35.0 engine/core.py:204-212、1443、1466-1488；offloading/scheduler.py:253；config/parallel.py:1329-1330；uniproc_executor.py:90-128。
- 影响：持 GIL 的调度忙循环（及之后创建的线程）被限制在模板的 32-41 这 10 个 NIC 侧核上，与网卡软中断争用；kvs3-io 线程（线速时 memcpy+xxh3 约 1–3 核）可漂移到 GPU worker 所在核或另一 NUMA 节点，造成跨 NUMA 内存流量与 GPU worker 侧 CPU 抖动；同机 DP=N 时 N 个忙循环加 2N 个 ZMQ 线程挤在同 10 核上。容器 cpuset 导致绑核失败时也没有日志。具体吞吐/延迟损失未量化，需实测。
- 修复：用 `Builder::on_thread_start(move || bind(&cpus))` 让每个 kvs3-io worker 启动时自行绑核（可按序号分配独立核），失败时打日志并计数；绝不修改调用线程的亲和性；同机多 DP 时分配不重叠的 cpu_list；启动后读取 /proc/self/task/*/status 的 Cpus_allowed_list 断言，并纳入 T1.6 测试。
- 核实依据：F1-13、F3-11、F4-10、F7-07 由核验者确认；F6-05 经辩论，仲裁维持 medium（未测量，未达 high 的「≥20% 吞吐」门槛）。

### EF-14 连接池每 host 只保留 8 个空闲连接，io.connections 未生效；单个错误清空整个池

- 严重度：medium（F1-12）；F3-16、F5-12 为 low
- 台账：F1-12、F3-16（CONFIRMED）；F5-12（PARTIAL，经辩论；评审原定 medium）
- 位置：crates/kvs3-common/src/s3/http1.rs:46-63、113-133、154-180、340-354；crates/kvs3-engine/src/config.rs:27-37、95-100；python/kvs3/config.py:148、390；crates/kvs3-engine/src/get.rs:175-180；deploy/vllm/llama31-70b.json:27-29、43
- 核实结论：S3Store 固定使用 `HttpClient::default()`，每 host 最多保留 8 个空闲连接；文档化的 `io.connections`（Python 默认 48，模板 48）在引擎里从未被读取；引擎并发上限是 32 个 GET + 3 个 PUT。只有归还时池中已有 8 个空闲连接，新归还的连接才会被关闭（「每次请求完成都关闭」不准确）：高并发稳态下空闲连接立即被取走，主动关闭主要发生在 K_WAY 批次等待最慢请求、并发回落的时候。池化连接上任何一次错误都会清空该 host 的整个连接池；截止期或超时取消请求时，正在使用的连接被直接 drop。
- 量化（仲裁修正）：离散事件模拟（scratch-review/F5d/poolsim.js）给出关闭比例约 0–35%；按 600 GET/s、35% 计算约每秒 210 次主动关闭，60 s 内 TIME_WAIT 约 12,600 个，低于 28,232 个临时端口，关闭比例要接近 80% 才会逼近耗尽。对 16–20 MiB 对象，局域网内的握手与慢启动开销可以忽略。剩下的问题是配置失效与连接抖动（单个异常连接导致其余健康连接全部重建）。
- 证据：http1.rs:53 `Self::new(8)`；:348 `client: Arc::new(HttpClient::default())`；:165-167 `if entry.len() < self.max_idle_per_host { entry.push(stream); }`；:172-178 `self.pool.lock().await.remove(&authority)`；engine config.rs:30 `pub connections: usize` 全仓无读取。
- 修复：用 io.connections 设置每 host 空闲上限（不少于 max_inflight_reads + max_inflight_puts），或改用 hyper/reqwest 的连接池；只有「写入前或首字节前即 EOF/ECONNRESET」才判定为陈旧连接，并只丢弃该连接；设置 SO_KEEPALIVE，空闲连接在服务端 keep-alive 超时前淘汰；可选启动时预热；主机侧 `net.ipv4.tcp_slow_start_after_idle=0`。
- 核实依据：F1-12、F3-16 由核验者确认；F5-12 经辩论，仲裁裁定 PARTIAL 并下调为 low（临时端口耗尽风险被高估）。

---

## 三、结构与实现问题（已验证）

按类别分组，组内按严重度从高到低：3.1 正确性；3.2 集成（与 vLLM / RustFS 的契约）；3.3 安全性（生命周期与内存安全）；3.4 安全（鉴权、完整性）；3.5 结构与资源管理；3.6 构建；3.7 测试；3.8 文档。

### 3.1 正确性

#### C-1 任何读失败都以 absent「404」上报，kvcat 不复核即墓碑，60 s 后从 S3 删除有效对象

- 严重度：critical
- 台账：F2-01、F3-01、F4-01、F5-01、F6-01（CONFIRMED）；F1-01（CONFIRMED，经辩论）；F7-01（PARTIAL，经辩论）——七名评审者独立报告
- 位置：python/kvs3/vllm_tier.py:277-283、319-328；crates/kvs3-engine/src/lib.rs:232-244、688-747、1121-1131、1228-1234、1285-1311；crates/kvs3-engine/src/get.rs:43-133、151-153、165-185；crates/kvs3-kvcat/src/state.rs:210-228、569-575、639-649；crates/kvs3-kvcat/src/gc.rs:141-206；crates/kvs3-engine/src/put.rs:55-60；python/kvs3/policies.py:48-57、89-95；deploy/kvcat/kvcat.toml:15；设计 dev-docs/kvs3-dev-plan.md:683、694-695、880、1350，dev-docs/vLLM-KV-FINAL_PLAN.md:333-334、540-541、798-799
- 核实结论：
  - 删除链路：`get_finished_jobs` 对加载作业中所有 ok=false 的键调用 `_on_load_failed` → `Engine.mark_absent`；Rust 侧一律以 reason="404"、corrupt=false 写入本地 absent（TTL 600 s）并排入上报队列；report_loop 每 1 s 上报；kvcat `report()` 不读 reason、不复核、不比对 seq，对 absent∪corrupt 中仍为 Present 的键直接 tombstone，并通过 delta 下发 remove，全舰队立即 MISS；GC 每 5 s 一轮，grace_s=60 s 后 DeleteObjects 并 purge。墓碑期间 claim 返回 tombstoned，put.rs 当作成功跳过，不会重写。
  - 触发 ok=false 的原因大多不是数据问题：作业截止期到达（get.rs:43-45；:151-153 甚至包括已完整下载并通过校验、只是完成时已过截止期的对象；:170-174 截止后剩余键）、get_sem 或 Q_max 等待到期（:47-51、:54-77）、单对象超时与连接/IO 错误（:100-104、:113-117，含 RustFS 滚动重启时的 connection refused）、5xx 与 503 SlowDown（:125-129，RustFS 1.1.0 磁盘读准入满时返回）、https 端点误配（I-7）。
  - 截止期截断是结构性的：截止期 D = max(floor, min(cap, β·T_rec))，β=1.0；ttft 模式准入条件 eta ≤ γ·T_rec，γ=1.2（所有模板）。预测落在 (T_rec, 1.2·T_rec] 的加载会被准入，但按自身模型必然超期。llama31-70b 模板：n=2048、tp=8 时 T_rec=D=14.745 s，准入允许的预测上限 17.43 s，超出 2.68 s；512 键加载 T_rec=2.163 s，b_share ∈ [4.31, 4.97) GB/s 时被准入却必然超期，最多约 13%（约 67 个键）被删。`run_get_job` 只检查 closed 与截止期，不检查熔断，RustFS 一次重启或挂起会让所有在途作业的剩余键全部失败并被删除。
  - Rust 侧另有过度上报（C-2）；Python 侧还会把 Rust 已上报过的 404/corrupt 键再按「404」报一次。
  - 修正（F4-01、F7-01 的核验/仲裁）：「引擎队列满（≥1024）」与「drain(cancel_queued) 取消排队作业」两条路径实际几乎不可达，因为 dispatcher 立即取出并 spawn 作业（EF-2），「RL 场景每次 sleep/reset 都会删除排队加载的键」的说法撤回。池化连接首次读失败会先换新连接重试一次（http1.rs:171-180），ShortBody 主要出现在新连接或重试时；但 docs/ops-runbook.md:27-28 与 docs/install-deploy.md:305、310 记录过传输中断导致误墓碑的真实事件。
  - 这是设计与实现共同的缺陷：FINAL_PLAN:333-334、540-541 与 dev-plan:880 要求对全部失败键 mark_absent 并上报，dev-plan:1350 把 len|status 列为 corrupt 原因；这与 dev-plan:683、694-695（absent 只来自 404/损坏/元数据不符，len 类不报 corrupt）和 FINAL_PLAN:798-799 自相矛盾。
- 证据：vllm_tier.py:280 `bad = [k for k, b in zip(j.keys, c.ok) if not b]`，:283 `self._on_load_failed(j.ctx, bad)`，:320 `self._eng.mark_absent(bad)`；lib.rs:1232 `self.inner.mark_absent_key(&kid, "404", false);`；kvcat state.rs:640-648 `for a in req.absent.iter().chain(req.corrupt.iter()) { if let Some(o) = st.objs.get(&a.key) { if matches!(o.state, ObjState::Present) { to_remove.push(a.key.clone()); } } } for k in to_remove { st.tombstone(&k, now_ms); }`；state.rs:226 tombstone 末尾 `append_delta(vec![], vec![key.to_string()])`；gc.rs:146-162 宽限期到期入 due，:179 `store.delete_objects(&bucket, &keys)`，:193 purge；kvcat.toml:15 `grace_s = 60`；kvcat main.rs:105 GC 周期 5 s；state.rs:569-575 Tomb → "tombstoned"，put.rs:57-59 `"exists" | "busy" | "tombstoned" => { ok[i] = true; continue; }`；policies.py:56 `d = max(floor_s, min(cap_s, rp.deadline_beta * trec))`、:91-92 `ok = eta <= self.gamma * trec`；kvcat 单测 delta_merges_and_410、report_access_absent_corrupt_frontier 也断言 absent 会变成 Tomb。
- 影响：
  - 截止期部分成功是设计中的常规路径（§5.3），普通负载就会触发：被准入的长前缀加载在截止期前没取完的尾部（完好且最有价值的深前缀）被墓碑，60 s 后从 S3 删除。2048 键、tp=8 的作业按准入边界速率（42.95 GB / 17.43 s ≈ 2.46 GB/s）运行时，截止期到达时约 6.6 GB、约 315 个对象被删。
  - 1% 读失败率（600 GET/s）约 6 键/s，每小时约 21,600 个对象、约 362 GB 有效数据被删，重写占舰队写能力 4–12%。
  - RustFS 一次 5 s 抖动或重启：所有在途作业的剩余键被删，例如 4 个作业各剩 500 键 ≈ 2000 个对象 ≈ 31 GiB。
  - 被删对象要重新经过二次命中准入、占用约 1 GB/s 的 DWPD 写预算才能回来，形成正反馈；这些键同时进入本地 absent（TTL 600 s），放大 EF-1；一个 2048 键大作业失败一次就追加超过 1200 条 delta，使所有实例收到 410（EF-8）。
- 修复：
  1. Completion 增加逐键失败原因码（ok / not_found / corrupt / transient / cancelled）；删除 `_on_load_failed` 中的 `mark_absent`（Rust 已自行上报 404 与校验失败），Python 只做 cut_pos 与 decided 失效。
  2. 截止期、等待超时、HTTP 超时、IO、5xx、取消一律视为瞬时：只计入熔断（截止期取消不计，见 C-6），最多放入本地 5–30 s TTL 的冷却集合防活锁，绝不上报 kvcat。
  3. kvcat 收到 absent/corrupt 后先 HEAD/GET 复核（只有 404 或元数据不符才墓碑），或要求至少 2 个实例独立上报且上报携带观测 seq；按实例限速、设上限；熔断打开期间忽略 absent 上报；按 reason 统计墓碑数并告警。
  4. 使 β ≥ γ，或在截止期上留余量（参见附录 A 中的 F3-M-04）；`run_get_job` 在熔断打开后停止发起新键。
  5. 同步修订 FINAL_PLAN §5.2、dev-plan §5.3.5 与 report 协议；在 tier1 补回归测试（mocks3 注入延迟、503、断连，断言 kvcat 的 tombstones 不增长）。
- 核实依据：F2-01、F3-01、F4-01、F5-01、F6-01 由核验者确认；F1-01 经辩论由仲裁确认，并认定为设计缺陷；F7-01 经辩论，仲裁裁定 PARTIAL（撤回两条不可达路径，补充截止期结构性触发的算例）。

#### C-2 GET 的非 404 4xx 与传输截断被判为 corrupt 且不计熔断：单个实例出问题即可删除全舰队热数据

- 严重度：critical
- 台账：F2-M-1、F7-M-02（CONFIRMED，均为核验者新发现，经辩论）
- 位置：crates/kvs3-engine/src/get.rs:105-111、121-133；crates/kvs3-common/src/s3/http1.rs:171-181、215-225、248-252、276-287、336-352；crates/kvs3-engine/src/lib.rs:232-244、344-364、466-501；python/kvs3/vllm_tier.py:279-283；crates/kvs3-kvcat/src/state.rs:639-649；crates/kvs3-kvcat/src/gc.rs:141-197；crates/kvs3-engine/src/put.rs:130-136、157-164；rustfs-1.1.0 crates/s3-types/src/error/code.rs:52-59、106-133
- 核实结论：
  - get.rs 对既非 200 也非 404 的响应：≥500 计入熔断；其余（400/401/403/408/429 及 3xx）一律 `mark_absent_key(kid, "status", true)` 作为 corrupt 上报，且不计入熔断。Chunked、MissingContentLength、ShortBody 一律 `mark_absent_key(kid, "len", true)`。两者进入 report.corrupt，kvcat 对 corrupt 与 absent 同样处理：Present 即墓碑，约 60 s 后被 GC 删除。Python 随后还会对同一批键再按「404」报一次。
  - 这些错误大多来自请求方或传输层而非对象本身：RustFS 1.1.0 对 SignatureDoesNotMatch、InvalidAccessKeyId、RequestTimeTooSkewed、AccessDenied 返回 403，对 ExpiredToken、RequestTimeout 返回 400；时钟偏差超过 15 min 即返回 403。对端在发出任何响应字节之前、或 body 中途有序关闭连接都记为 ShortBody；chunked 判定发生在检查 status 之前，任何 chunked 响应（包括代理返回的 5xx）都记为 len corrupt。404 不区分 NoSuchKey 与 NoSuchBucket，配错 bucket 的实例每个 GET 都会被报 absent。
  - 扩大因素：凭据只在 initial_init 加载一次，S3Store 持有不可变 Credentials，没有刷新路径；kvcat 可达时启动流程完全不访问 S3，凭据/时钟/IAM 有错的实例照样 ready；`run_get_job` 不会因前面的键失败而停止，一个被准入的长请求会把它全部 HIT 的键（最多 2048 个、32–40 GiB）报为 corrupt；熔断保持闭合、read_ready 仍为真，实例会随请求流逐步扫过整个热前缀集合。PUT 的 4xx 同样不计熔断（C-10），问题更不易被发现。
  - 根因在 Rust 侧错误分类，独立于 C-1 中 Python 的 mark_absent。部署前提「时钟同步正常」（dev-plan:1783）一旦被违反，后果是删除而不仅是 MISS（这也是 FACTS.md 事实 16 被核验者更正的原因）。
  - 仲裁附注：按交付的实例 IAM 策略（kv/* 上没有 ListBucket），RustFS 对缺失对象返回 403 而不是 404，同样会走 corrupt 分支；但 kvcat 只对 Present 键墓碑，所以对已删除的键无害。
- 证据：get.rs:106-110 `StoreError::Chunked | StoreError::MissingContentLength | StoreError::ShortBody { .. } => { … inner.mark_absent_key(&kid, "len", true);`；get.rs:125-131 `if resp.status != 200 { … if resp.status >= 500 { … record_error … } else { inner.mark_absent_key(&kid, "status", true); } return false; }`；http1.rs:220-224 读响应头阶段 n==0 → ShortBody{expected:0}，:282-287 读正文阶段 n==0 → ShortBody，:248-252 先判 chunked；http1.rs:171-181 只有「池化连接且 attempt==0」才换新连接重试；lib.rs:239-240 corrupt → queue_corrupt；lib.rs:470-485 只在 s3 为 None 时 load_credentials 一次；lib.rs:496-499 initial_init 只调用 kvcat 的 snapshot/register；rustfs-1.1.0 rustfs/tests/embedded_gateway_stack_test/main.rs:372-386、crates/e2e_test/src/negative_sigv4_test.rs:1406-1428；docs/install-deploy.md:310 作者自己记录「stale 连接会触发 verify_fail(len) 并误墓碑化」。
- 影响：任一实例出现以下任一情况即触发——STS token 过期（1–12 h 后必然发生）、密钥轮换后进程仍持有旧密钥、IAM 策略误改、时钟偏差超过 15 min。此后该实例每个晋升 GET 都返回 403/400，被查到 HIT 的键全部以 corrupt 上报，全舰队墓碑，约 60 s 后物理删除。lookup 只对 presence 判定存在的键发 GET，所以被删的恰好是热数据：每个路由到该实例的 128K 请求约删除 32–40 GiB 有效缓存，几分钟内即可清空热数据集。传输层截断（RustFS 重启、连接数达上限、LB 或中继空闲断开）也会逐个对象误删。
- 修复：
  1. 只有拿到完整 200 响应且内容校验失败（len/xxh3/ns/key/parent/mac）才判 corrupt；400/401/403/408/429、3xx、ShortBody/Chunked/MissingContentLength 归为瞬时或本地故障：计入熔断或单独 fence（read_ready/write_ready 置假并告警），绝不上报 absent/corrupt。
  2. 404 要解析 S3 错误码，只有 NoSuchKey 记 absent；NoSuchBucket、AccessDenied 转 miss_only 并告警。
  3. 收到 InvalidAccessKeyId、SignatureDoesNotMatch、ExpiredToken、RequestTimeTooSkewed 时重新加载凭据（监视 credentials_file，支持 STS 刷新）并检查时钟；启动时增加一次 S3 HEAD 探测。
  4. HTTP 客户端对新建连接的早期断开也重试一次。
  5. kvcat 端复核或多实例佐证，与 C-1 合并实施。
- 核实依据：经辩论由仲裁确认（critical：单点故障触发的批量删除）。运行时确认：给一个实例配置错误 secret（或用 faketime 把时钟调快 20 min），对 100 个已存在的键发起加载，预期 kvcat tombstones 增加 100、60 s 后 delete_objects_total 增长，而 breaker_state 始终为 0。

#### C-3 fenced 权重 epoch 栅栏多处失效：会加载旧权重计算出的 KV

- 严重度：critical
- 台账：F5-02（CONFIRMED）；F4-M-1（CONFIRMED，核验者新发现，经辩论；评审原定 high，仲裁上调为 critical）
- 位置：crates/kvs3-engine/src/lib.rs:466-501、605-669、946-970、1355-1357；crates/kvs3-engine/src/config.rs:168-178；python/kvs3/vllm_tier.py:114、333-340；python/kvs3/namespace.py:79-81；crates/kvs3-kvcat/src/state.rs:449、473、731、822-824；crates/kvs3-kvcat/src/snapshot.rs:34-57、126-139；crates/kvs3-kvcat/src/main.rs:96-98；crates/kvs3-kvcat/src/reconcile.rs:213-240；crates/kvs3-engine/src/verify.rs:40-90；crates/kvs3-common/src/ns.rs:51-55
- 核实结论：
  1. **未栅栏的实例也采纳新 epoch**：heartbeat_loop 只判断配置 `weights_epoch.starts_with("fenced")` 与 `r.epoch != local_epoch`，不读 `ctrl.fenced`，切换后无条件置 `fenced=false`。设计（dev-plan:1057）只允许处于栅栏态的实例采纳新 epoch。尚未 drain、仍用旧权重的实例看到 bump 后切到新 ns 继续读写；滚动或错峰更新时，旧权重实例会把旧 KV 写进新 ns。
  2. **启动先用无编号的命名空间**：Python 以 epoch=None 构造命名空间，初始 ns 是不带后缀的 "fenced"，即第一代权重的命名空间；initial_init 不取 epoch 就置 ready（设计 dev-plan:476 要求后台初始化时从 kvcat 取得 epoch）。首个心跳约 1 s 后才到，此前的 lookup/GET 读的是第一代权重的 KV，PUT 则把新权重的 KV 写进该 ns。更严重的变体：kvcat 不可达时启动的实例，经 S3 快照回退与 S3 注册回退后同样会 ready，心跳一直失败、拿不到 epoch，在 kvcat 恢复前持续读第一代权重的 KV，600 s 内还会继续写入。
  3. **kvcat 重启后 epoch 归零**：epoch 是进程内 `AtomicU64::new(0)`，没有任何持久化；启动时却通过 load_all_persisted 完整恢复所有历史 ns，reconcile 的 discover_namespaces 还会从 S3 的 kv/ 前缀重新发现旧 ns 并把其中对象 adopt 为 Present（即使 kvcat-meta 中没有它的状态）。重启后运行中的实例切到 "fenced:0"，之后启动的实例停在 "fenced"；此后每次 bump 依次复用 "fenced:1"、"fenced:2" 等历史权重版本的命名空间，在 LRU 淘汰旧对象之前都会命中错误权重的 KV（GC 只在 usage>85% 时淘汰，ILM 规则 30 天）。
  4. 每次 drain_jobs 都会 fence，只有 epoch 变化才能解除。这一点符合设计（FINAL_PLAN:128、675），但没有其他解除路径也没有告警，不伴随权重更新的 reset 会让冷层一直 MISS-only 并停写（可用性隐患，不属于实现偏离）。
  - 读端没有任何防护：verify_get 只校验 ns/key/parent/len/xxh3/mac，旧 ns 中的对象全部能通过；block hash 与权重无关，RL 中反复出现的系统提示词与提示必然命中。
- 证据：lib.rs:617-623 取 `fenced_cfg = …weights_epoch.starts_with("fenced")`，:654-665 `if fenced_cfg && r.epoch != local_epoch { … ns.recompute_for_epoch(r.epoch) … inner.control.lock().unwrap().fenced = false;`；lib.rs:1355-1357 `fence()` 置位后只有 :665 会清除；vllm_tier.py:339-340 drain 后 fence；vllm_tier.py:114 `Namespace.build(offloading_spec, self._cfg)`（epoch=None），namespace.py:80-81 只在 epoch 非 None 时加后缀；lib.rs:496-499 initial_init 之后 `ready.store(true)`；lib.rs:948 `let initial_epoch = 0u64;`；kvcat state.rs:473 `epoch: AtomicU64::new(0)`、:731、:822-824 bump 只做 fetch_add；在 snapshot.rs、main.rs、reconcile.rs 中 grep epoch 均为 0 次；config.rs:170-176 写入 `format!("fenced:{epoch}")` 后 `ns_id_from_fields`（ns.rs:51-55 为 sha256 前 8 字节，不含 kvcat 代际）。
- 影响：按设计，fenced 是原地更新权重（RL / 在线更新）的唯一安全模式。bump 早于全部实例完成 drain、kvcat 重启（设计要求杀掉 kvcat 不产生失败请求，可见这是常规事件）、bump 后实例重启或扩容、kvcat 不可达时启动——任何一个都会让实例加载错误权重的 KV，推理输出被静默污染，且不会出现任何校验失败告警。只影响 weights_epoch=fenced 的部署（模板默认 static）。
- 修复：
  1. 心跳只在 `ctrl.fenced == true` 时才采纳新 epoch；未栅栏实例看到更高 epoch 时立即进入 MISS-only 并停写，直到自身完成 drain。
  2. fenced 模式下实例启动即处于 fenced（只 MISS、禁写）；initial_init 先从 kvcat 取得当前 epoch、计算 ns、完成 register 后才置 ready；kvcat 不可达时不走 S3 回退。
  3. kvcat 持久化 epoch（bump 时先写入 kvcat-meta、成功后再返回；启动时恢复且保证单调不回退），或在 ns 字段中加入 kvcat 生成的随机代际 ID / 权重指纹；心跳返回的 epoch 小于 local_epoch 或代际变化时保持 fenced 并告警；bump 时自动 retire 旧 ns。
  4. 提供显式的解除栅栏 API，或在确认权重未变时自动解除，并加告警。
  5. 纵深防御：PUT 写入 kv-weights-epoch（或权重指纹）头，GET 校验。
- 核实依据：F5-02 由核验者确认（并补充 discover_namespaces 会复活旧 ns）；F4-M-1 经辩论，仲裁上调为 critical（可破坏推理输出，且是适用部署中唯一的权重隔离机制，失效时无任何信号）。运行时确认：fenced 模式下 bump 一次后重启 kvcat，新起一个实例，比较其 `Engine.current_ns_id()` 与首次 bump 前的 ns_id（预期相同），再对旧版本写入过的前缀发请求，观察 lookup_decisions_total{decision=hit}。

#### C-4 GC 过度淘汰：不扣除已墓碑未删除的字节、逻辑/物理字节混用、宽限期内每个 tick 重复淘汰

- 严重度：critical（F2-02）；F3-M-02、F6-M-05 为 high
- 台账：F2-02（CONFIRMED）；F3-M-02、F6-M-05（CONFIRMED，核验者新发现，经辩论）。淘汰扫描的性能部分见 EF-7，多 kvcat 共盘见 C-11
- 位置：crates/kvs3-kvcat/src/gc.rs:35-39、63-67、95-139、141-166；crates/kvs3-kvcat/src/dwpd.rs:242-278；crates/kvs3-kvcat/src/main.rs:101-111；crates/kvs3-kvcat/src/config.rs:42-46、99-108；crates/kvs3-kvcat/src/state.rs:210-227；docs/model-adaptation.md:78、207
- 核实结论：
  - usage 取自 statvfs（物理字节），每个 gc_tick 都按 target = (usage − lw) × total 重新淘汰；freed 累加的却是逻辑长度 `o.len`，而 usage 与 total 含纠删冗余（代码自己在 gc.rs:64 按 ×1.25 换算），单轮就多淘汰约 25%。
  - 墓碑要等 grace_s=60 s 后的 due 扫描才执行 DeleteObjects，在此之前物理占用不变；而 now_ms 固定为 tick 开始时刻，本 tick 的墓碑在本 tick 的 due 扫描中永远不会到期。下一个 tick（5 s 一次；tokio interval 默认 Burst，超时的 tick 立即补跑）看到的 usage 不变，又按完整 target 淘汰一整轮。
  - total 缺省为 20×7.68e12，文档标为可选，与实际卷容量无关；每个 kvcat 只服务一个 s3_bucket，而文档要求按模型独立部署 kvcat，多个模型共用一台存储服务器时，每个 kvcat 读到同一个全局 usage，各自淘汰完整的 target（C-11）。
  - 按真实时序复算（scratch-review/DEF/gcsim_real.js）：N≥10 万（含模板规模约 500 万）稳定为 2 轮，删除约 32% 的对象（目标 12.8%），多删约 19 个百分点，模板规模约 96 万个对象、约 20 TB；N=5 万时删除 48–64%；N≤2 万时 8–13 轮，整个缓存被删除。原评审「N≥10 万时为 16%」偏乐观。
  - 模板规模下多删目前被 EF-7 的多日淘汰延后；一旦把淘汰改快（单轮 <5 s），60 s 宽限内会跑满约 12 轮，任何规模都会整库清空。total_bytes 未配置而实际容量小于 153.6 TB（约 ≤22.6 TB 的集群）时，target 按比例放大，一次越过 hw 就可能在数小时内全部清空；K 个 kvcat 共盘时淘汰量放大 K 倍。
  - 被墓碑的键立即经 delta 下发 removes，全舰队读命中同时消失；子节点被墓碑后父节点变成叶子，淘汰逐层向上推进。
- 证据：gc.rs:36 `let usage = current_usage(state).await;` → dwpd.rs:264-277 statvfs `(total - avail, total)`；gc.rs:95-97 `let target = (usage - state.cfg.lw) * total as f64; let mut freed = 0.0f64;`；gc.rs:128-130 `freed += len as f64`；gc.rs:64 `total_len as f64 * 1.25 / total as f64`；gc.rs:146-149 墓碑未满 grace 即 continue；main.rs:105-108 5 s interval、tick 开始取 now；state.rs:218 at_ms=now_ms；config.rs:99-101 `self.total_bytes.unwrap_or(20 * 7_680_000_000_000u64)`；gc.rs 单测 leaf_first_lru_and_class_order 中 total=1000、usage=0.86，4 个对象全部被墓碑（target=110 超过库存）；现有测试只跑单次 tick，没有覆盖连续 tick。
- 影响：设计规格下（单模型、20×7.68 TB、total_bytes 缺省值恰好匹配）表现为约 25–32% 的过度淘汰（多删约 20 TB 有效缓存），且淘汰期间 kvcat 数天不可用（EF-7）；在小集群、total_bytes 偏大、多 kvcat 共盘时演变为大规模删除有效数据。按严重度定义属于「批量删除有效缓存数据」。
- 修复：target 扣除已墓碑未物理删除的字节（维护 pending_tomb_bytes），或在上一轮删除生效前不发起新一轮淘汰；freed 按物理字节计（len×EC 系数，或以 statvfs 实测回读为准）；due 扫描使用实时时钟；total 改用 statvfs 实测容量或与之交叉校验，偏差过大拒绝启动；多 kvcat 共盘时按各桶占比分摊 target，或由单一协调者执行 GC；删除阶段与淘汰阶段解耦，每个 tick 重新评估 ew。**必须与 EF-7 同时修复。**
- 核实依据：F2-02 由核验者确认（critical）；F3-M-02、F6-M-05 经辩论由仲裁定为 high，并注明在小集群、total_bytes 偏大、多 kvcat 共盘时，或在 EF-7 修好之后，应按 critical 处理。运行时确认：mock_usage_override 固定为 0.86，灌入 1 万个链式对象，按 now=0, 5000, …, 60000 连续调用 gc_tick，统计累计墓碑数与 target 之比。

#### C-5 kvcat 的 report() 与 heartbeat() 以相反顺序获取两把锁（ABBA 死锁）

- 严重度：high
- 台账：F3-07、F5-04（CONFIRMED）；F2-M-2（CONFIRMED，核验者新发现，经辩论）
- 位置：crates/kvs3-kvcat/src/state.rs:623-671、724-808；crates/kvs3-kvcat/src/api.rs:131-141、164-174；crates/kvs3-kvcat/src/main.rs:24-29；crates/kvs3-engine/src/lib.rs:511-522、605-638、688-740
- 核实结论：`report()` 在 state.rs:625 取 namespaces 写锁并持有到函数结束，期间在 :664 取 instances 写锁；`heartbeat()` 在 :740 取 instances 写锁并持有到函数结束（guard 实现了 Drop，NLL 不会提前释放），期间在 :794 取 namespaces 读锁。两个 handler 在 axum 多线程 runtime 的不同 worker 上同步执行（async fn 内直接调用，没有 spawn_blocking）。只要 heartbeat 已越过 :730 的 ensure_ns 并持有 instances、尚未拿到 namespaces，此时有 report 取得 namespaces 写锁（或因 std futex RwLock 写者优先而排队等待），就形成永久死锁。std RwLock 没有超时，此后所有触及 namespaces 的请求以及 GC、持久化都会阻塞并逐个耗尽 tokio worker，整个 kvcat（包括 /v1/healthz）挂死，只能重启。rg 确认其他路径都只单独取其中一把锁。每个实例的 heartbeat_loop 与 report_loop 由同一时刻创建的 1 s interval 驱动，两类请求几乎同时到达；GC 淘汰、快照重建等长时间占写锁的操作结束后，积压的 report 与 heartbeat 被同时唤醒，正是触发交错的典型时机。
- 证据：state.rs:625 `let mut map = self.namespaces.write().unwrap();`、:664 `if let Some(inst) = self.instances.write().unwrap().get_mut(&req.instance)`；state.rs:740 `let mut inst_map = self.instances.write().unwrap();`、:794 `let map = self.namespaces.read().unwrap();`；api.rs:140 `Json(st.state.report(&ns, &req, real_now_ms()))`、:173 `Json(st.state.heartbeat(&id, &req, real_now_ms()))`；main.rs:25-28 `new_multi_thread()`；lib.rs:711 report 总带 instance_id；Cargo.toml:12 edition 2021（if-let 临时量在整个 if 体内存活）；Rust 1.85.0 std futex RwLock：读锁要求没有写者等待（写者优先），写者可无视等待位抢锁。
- 影响（估算）：死锁窗口 W 为 heartbeat 持有 instances 锁到请求 namespaces 读锁之间的计算（遍历实例、两次 100 轮二分的 weighted_max_min），约 3–10 µs；死锁速率 ≈ N²×W：N=16、W=5 µs 时约 1.3×10⁻³/s（平均约 13 min 一次），N=8 约 45–52 min 一次，N=4 约 3.5 h 一次——长期运行必然发生。挂死后：delta 停止、presence 冻结；claim 失败、退化为本地判重；publish 无限堆积；heartbeat 失败、退回静态速率；600 s 后全舰队 write_auto_stopped；GC 停止，容量只增不减直到盘满，盘满后 PUT 503 计入熔断（叠加 C-6 读路径会被永久关闭）；重启 kvcat 又会触发 C-3 的 epoch 归零与 C-9 的长时间启动对账。
- 修复：统一加锁顺序并消除嵌套：report() 在更新 applied_seq 之前 `drop(map)`，或把 applied_seq 改为原子量 / 独立的小锁；heartbeat() 先读出 ns_flags 再取 instances 锁，或在 :794 之前 `drop(inst_map)`。长期把同步临界区移到 spawn_blocking 或改为分片锁，为锁获取加监控，并用 loom 或高并发压测覆盖。
- 核实依据：F3-07、F5-04 由核验者确认；F2-M-2 经辩论由仲裁确认。运行时确认：N 个实例以 1 Hz 发送 heartbeat 与 report 压测（可同时周期性请求 /snapshot），挂起后执行 `gdb -p <pid> -batch -ex 'thread apply all bt'`，应看到一个线程阻塞在 state.rs:664、另一个阻塞在 :794。

#### C-6 熔断器：半开探针永不成功（一旦打开就无法自动恢复），且截止期取消被计为错误、小样本时 p99 等于最大值

- 严重度：high
- 台账：F5-05、F7-02（CONFIRMED）；F5-M-6（CONFIRMED，核验者新发现，经辩论）；F6-04（PARTIAL，经辩论）；F2-09（PARTIAL，经辩论；本条取其熔断部分）；F1-11（CONFIRMED，本条取其「截止期取消计为错误」部分）
- 位置：crates/kvs3-engine/src/lib.rs:246-274、391-464、764-802；crates/kvs3-engine/src/breaker.rs:44-46、56-106；crates/kvs3-engine/src/get.rs:94-104；crates/kvs3-engine/src/put.rs:18、144-164；deploy/iam/instance-policy.json:13-22；docs/ops-runbook.md:6-8；python/kvs3/vllm_tier.py:186-201；python/kvs3/policies.py:48-57、88-95
- 核实结论：
  1. **半开探针永不成功**：Open→HalfOpen 之后唯一的恢复途径是 timer_loop 的探测，即 `HEAD <bucket>/_ns/<ns>.json`，只有 status==200 才算成功。该对象只在 kvcat 注册不可达、走 S3 回退时由引擎写入；kvcat 注册返回 200/409 时直接 return，不写 S3；kvcat 代码中没有任何 _ns/ 写入（尽管 kvcat-policy.json:43-52 授予了权限）；实例策略对 _ns/* 只有 GetObject。按交付策略（没有 ListBucket），RustFS 1.1.0 对缺失对象的 HEAD 返回 403 而不是 404，结论不变。探测失败后 `record_probe(false)` 再 Open 30 s，无限循环。
  2. **数据面也无法让熔断恢复**：Open/HalfOpen 期间 read_ready 与 write_ready 都为 false（lookup 直接 MISS、写入在 L0 丢弃），不会产生新的 GET；只有 HalfOpen 下的数据面 record 能关闸，但默认 deadline_cap 20 s < open_s 30 s；PUT 成功从不调用 record_success。runbook RB-1 所说的「观察半开探针关闭熔断」不会发生，只能重启 vLLM。
  3. **极易误触发**：`fetch_one` 的超时点是 min(job.deadline, now+get_timeout)，作业截止期截断在途 GET 时走 timeout 分支 `record_error`，一次截断最多同时记 8 个错误；ttft 模式下 γ=1.2 > β=1.0 使被准入的加载系统性超期；throughput 模式按 eta ≤ ttft_budget_s 准入，截止期却仍是 β·T_rec，超时更多。样本数 ≥20 即开始判定，idx = ⌈(n−1)·0.99⌉，n≤100 时 p99 就是最大值。PUT 失败时 `record_error` 记录的是从作业开始累计的耗时（含 claim RTT、无超时的 put_sem 排队、此前各键 PUT），超时分支样本 ≥20 s；PUT 成功从不记录，写失败而读正常时错误率的分母里没有 PUT 成功样本——写侧限流或 503 会连带关闭读层。
  4. 修正（F6-04 仲裁）：熔断期间每次被拒 lookup 调 `stats()`，原文「每次调度尝试额外占用 10–20 ms」不成立——vLLM 的 `_maximal_prefix_lookup` 遇 MISS 即 break，每次调度尝试只在首键调用一次（滑窗组除外）。
- 证据：lib.rs:785-792 `let key = format!("_ns/{}.json", inner.current_ns_id()); … Ok(Ok(resp)) => resp.status == 200`；lib.rs:410-413 注册返回 200 即 return；全仓构造 _ns/ 键的只有 lib.rs:423 与 :785；breaker.rs:44-46 is_closed 只认 Closed，:73-76 探测失败重新 Open，:94-104 `let idx = ((n as f64 - 1.0) * 0.99).ceil() as usize; … if err_rate > self.cfg.error_rate || p99 > self.cfg.p99_s { self.open(now); }`（默认 0.05 / 2.0 s / 30 s）；get.rs:94-103；put.rs:18 `let start = Instant::now();`、:157-163 `record_error(now_s, start.elapsed().as_secs_f64())`，rg 显示 record_success 只在 get.rs:157；lib.rs:259 is_read_ready 依赖熔断闭合；rustfs-1.1.0 rustfs/src/app/object/head.rs:515 与 shared.rs:85-103（无 ListBucket 时缺失对象返回 AccessDenied）；deploy/README.md:45 作者 benchmark 把 breaker.p99_s 覆盖为 120，说明默认 2 s 门限在实测中会被触发。
- 影响：低负载实例（10 s 窗口内 20–100 个样本）只要出现一次有 ≥2 个在途 GET 的截止期截断（例如 32 键加载最后一批 8 个被截断，到第 26 个样本时错误率 2/26=7.7% > 5%）、一次 >2 s 的样本或几次 PUT 503，冷层就在整个进程生命周期内停用（lookup 标签显示 breaker，breaker_state 在 1 与 2 之间循环）。重负载实例需要 >5% 的错误率，拥塞（8 实例×32 在途共享 11.5 GB/s，单对象平均约 0.47 s）、RustFS 重启或 GC 抖动、SIGSTOP（G0-10 演练本身就会做）、盘满导致的 PUT 503 都会触发。属于频繁且永久的缓存有效性损失。
- 修复：探针改为只判断「服务可达」（HEAD 返回 200 或 404 都算成功，只有传输错误、超时、5xx 算失败；或 HEAD 桶 / ListObjectsV2 max-keys=1；403 单独告警），或由 kvcat 在 register 时写入 _ns/<ns>.json（kvcat 策略已允许）、部署时预置金丝雀对象；HalfOpen 时放行少量真实 GET 作为探针；截止期与取消导致的超时不计入熔断；p99 要求足够样本（如 ≥100）或改用直方图 / 首字节延迟；PUT 按单次请求记录延迟，成功也记录；读写熔断分离，写侧故障只门控写；`_ready_denial_label` 改读轻量状态码；补 Open→HalfOpen→Closed 的端到端测试（真实探测路径、最小权限凭据）。
- 核实依据：F5-05、F7-02 由核验者确认；F6-04、F2-09 经辩论，仲裁裁定 PARTIAL；F5-M-6 经辩论由仲裁确认（若探针问题先修复，误触发单独约为 medium，每次停用 30 s）。运行时确认：tier1 中对某键注入超过作业截止期的 delay_ms，发起一次 32 键加载，观察 `Engine.stats()['breaker_state']` 从 0 变为 1，之后在 1 与 2 之间循环、不再回到 0。

#### C-7 DeleteObjects 的逐键错误被忽略：HTTP 200 即 purge 整批

- 严重度：medium（F5-09）；F2-15、F7-11 为 low
- 台账：F5-09、F2-15、F7-11（CONFIRMED）
- 位置：crates/kvs3-common/src/s3/http1.rs:502-544；crates/kvs3-kvcat/src/gc.rs:172-206；crates/kvs3-kvcat/src/reconcile.rs:89-128、163-193
- 核实结论：`delete_objects` 的响应解析用朴素的 `find("<Key>")` 扫描整个响应，把 `<Error><Key>` 也收进 deleted；gc_tick 只要 HTTP 200 就 purge 整批键，根本不看 `res.deleted`；reconcile 的删除路径相同。RustFS 正是用 200 返回逐键失败（包括 embedded 503 繁忙与 AccessDenied）。
- 证据：http1.rs:527-538 `while let Some(i) = text[cursor..].find("<Key>") { … deleted.push(…) }`；gc.rs:180-197 `Ok(res) if res.status == 200 => { … for (ns, k) in chunk { … if still_tomb && st.purge(k) { … } } }`；reconcile.rs:166-189；rustfs-1.1.0 rustfs/src/app/object/delete.rs:1136-1139、1176-1188；rustfs/tests/embedded_gateway_stack_test/object_misc.rs:738-810（混合批次成功返回，errors 含 AccessDenied，且这两个对象仍然存在）；rustfs gateway delete_objects.rs:28-29（每个键恰好出现在 Deleted 或 Error 之一）。
- 影响：删除失败的对象仍占空间却从 kvcat 中消失：GC 以为释放了空间但 usage 不降，于是继续淘汰更多有效对象（叠加 C-4）；泄漏对象最长 1 h 后被 reconcile 重新收编为 Present（之后再被淘汰一次），或等 30 天 ILM 规则清除；delete_objects_total 虚高。
- 修复：用 quick_xml 分别解析 Deleted 与 Error（含 Code）；只 purge Deleted 中的键（以及 Error.Code 为 NoSuchKey 的键），其余保留墓碑、下个 tick 带退避重试；启用 `<Quiet>true</Quiet>` 缩小响应；指标区分成功与失败。
- 核实依据：核验者确认。

#### C-8 pending_publishes 无上限且每秒整批重发；单次大 publish 触发全舰队 410

- 严重度：medium
- 台账：F5-10（PARTIAL，经辩论）；F6-06（PARTIAL，经辩论；本条取其 pending_publishes 与 report 丢弃部分，其余见 ST-1）
- 位置：crates/kvs3-engine/src/put.rs:167-187；crates/kvs3-engine/src/lib.rs:581、591-600、647-653、678-682、700-732、740；crates/kvs3-engine/src/kvcat_client.rs:21-27、104-113；crates/kvs3-engine/src/budget.rs:114、118-121；crates/kvs3-kvcat/src/api.rs:118-129；crates/kvs3-kvcat/src/state.rs:193-195、284-286、520-526、599-621
- 核实结论（仲裁修正版）：
  - publish 失败的对象无上限地进入 pending_publishes；report_loop 每秒把全部积压作为一个请求整批重发，不分块、不退避。kvcat 的 publish handler 用 Json 提取器，没有配置 DefaultBodyLimit（axum 0.8.9 默认 2 MiB，约 9,000–9,300 条 ObjMeta，每条约 225–230 B）。超过上限后服务端每次返回 413，引擎当作普通失败再塞回积压，于是积压永远发不出去，直到进程退出（kvcat 每小时的 reconcile 能把这些对象收编进目录，但清不掉引擎侧的积压）。
  - 默认配置下达不到 413 阈值：16–20 MiB 行、static_rate 125 MB/s 时单实例约 6–7.5 PUT/s，kvcat 完全不可达 600 s 后 write_auto_stopped，积压上限约 3,600–4,500 条（0.8–1.0 MB）。真正触发 413 需要更小的行（测试 1.8 MB 行约 68 PUT/s）、调高的写速率，或 kvcat 间歇可达（任何一次 heartbeat/delta 成功都会清零 600 s 计时，而 publish 持续失败）。
  - 恢复时更确定的后果：kvcat 每个对象追加一条 delta，而日志只保留 1,200 条；只要某个实例一次 publish 的对象数，或全舰队积压之和超过 1,200（8 个实例写入约 20 s 即可达到），所有实例的下一次 delta 都收到 410，全体重拉快照（EF-8）。
  - report 失败时，被 `mem::take` 取走的 report_buf 直接丢弃（F6-06）。200 ms 超时的 publish 若请求体已送达，服务端通常仍会执行，重发时被判为重复而跳过；真正永久卡住的只有 413。
- 证据：put.rs:179-185 `pending_publishes.extend(publish_objs)`；lib.rs:702 `let publishes = std::mem::take(&mut ctrl.pending_publishes);`、:720-731 整体 publish、失败则 `.extend(publishes)`；lib.rs:703、:740 report_buf 取走后失败不回填；api.rs:122 `Json(req): Json<PublishRequest>`；Cargo.lock:35-36 axum 0.8.9；kvcat state.rs:613 每对象一次 insert_present、:286 每次追加一条 delta。算术：125e6/16.78e6 ≈ 7.45 PUT/s，×600 s ≈ 4,470 条，×约 230 B ≈ 1.0 MB；2,097,152/230 ≈ 9,100 条；1,200/(8×7.45) ≈ 20 s。
- 修复：引擎侧积压按条数与字节设上限，超限丢弃并计数（由 reconcile 收编）；按 ≤500 条或 ≤256 KiB 分块发送，失败指数退避，413 时分片重试；report 失败时回填缓冲（至少保留 absent/corrupt 计数）；kvcat 侧把一次批量 publish 合并为一条 delta 或扩大日志容量，显式设置 DefaultBodyLimit 并返回可识别的错误；同时按 EF-12 改为先上报 Completion、再异步 publish。
- 核实依据：经辩论，仲裁裁定 PARTIAL。运行时确认见第四节。

#### C-9 kvcat 启动前同步全量对账、S3 调用无超时、reconcile 误删并复活墓碑、重启后 seq 时间线复用

- 严重度：medium
- 台账：F5-11（CONFIRMED，类别 correctness）；F7-10（CONFIRMED，类别 structure）
- 位置：crates/kvs3-kvcat/src/main.rs:96-99、164-187；crates/kvs3-kvcat/src/reconcile.rs:63-161、210-265；crates/kvs3-kvcat/src/gc.rs:179；crates/kvs3-kvcat/src/snapshot.rs:19-27、44-52、76-89、134-148；crates/kvs3-common/src/s3/http1.rs:110-133、211-297；crates/kvs3-kvcat/src/state.rs:258-283、516-553；crates/kvs3-engine/src/lib.rs:569-582、591-600
- 核实结论：
  - kvcat 在绑定监听端口之前同步执行 load_all_persisted 与 reconcile_all：先全量 LIST kv/ 前缀发现命名空间，再对每个 ns 全量 LIST kv/<ns>/（每页 1000 键、串行翻页），对持久化状态中不是 Present 的键（含 Tomb 条目）逐个串行 HEAD；每小时还重复两遍全量列举；启动前还要下载并用 serde_json 解析整个 state-latest.zst。
  - kvcat 的所有 S3 调用（GC 的 DeleteObjects、持久化 PUT 等）都没有超时；HttpClient 只有 10 s 连接超时，读写无超时，也未设 SO_KEEPALIVE。RustFS 挂起时 GC 永久停摆。
  - reconcile：HEAD 返回非 200（503/500/403 等）的对象被列为无效并删除（传输层错误则通过 `?` 中止整个 ns 的对账，不会误删）；reconcile 只跳过 Present，会把 Tomb 对象重新 adopt 为 Present（墓碑复活，与 GC 形成周期性抖动）。
  - 重启后 seq 时间线被复用：Delta 直接返回 st.seq，引擎直接 `seq = d.seq`，没有代际检测。
- 证据：main.rs:96-98 `let loaded = snapshot::load_all_persisted(&state).await; … let reconciled = reconcile::reconcile_all(&state, real_now_ms()).await;` 早于 main.rs:180 `TcpListener::bind`；reconcile.rs:216-236、79-86 全量 LIST，:101-104 循环内逐键 `store.head(&bucket, obj_key).await`，:105-108 非 200 → invalid_keys → :165 delete；reconcile.rs:91-99 只跳过 Present，:127 `st.insert_present(...)`（state.rs:275-280 注释「Re-publishing over a tombstone」，docs/ops-runbook.md:34 也确认会重新收编之前打过墓碑的对象）；gc.rs:179、snapshot.rs:19-27 无 timeout；http1.rs:123-130；state.rs:548-552；lib.rs:580。
- 影响（估算，需实测）：600 万对象时 LIST 2×6,000 页串行，按每页 50–100 ms 计，kvcat 启动约 10–20 min 不可用，超过 CATALOG_DOWN_STOP_WRITE_S=600 s，全体实例自动停写，pending_publishes 可能越过 C-8 的阈值；若 state-latest.zst 丢失，600 万次串行 HEAD 需 1.7–8.3 h；RustFS 挂起时 GC 永久停摆、容量失控；HEAD 返回 5xx/403 时误删有效孤儿对象（例如崩溃前最多 5 min 内发布、尚未持久化的对象）。
- 修复：kvcat 所有 S3 调用加超时与带退避的重试，HttpClient 设 SO_KEEPALIVE 与读超时；先绑定监听，用持久化状态以「降级只读」对外服务，对账放到后台；discover 改用 delimiter=/ 一次列出所有 ns 前缀（或直接从持久化状态与 kvcat-meta 得到），全量列举只做一遍；HEAD 并发（如 64 路），只有 404 或元数据不符才删除，其余跳过；reconcile 不收编 Tomb 对象（或只在宽限期外且确认 GC 未在处理时收编）；delta/snapshot 增加 kvcat 代际 ID，实例发现代际变化时强制重拉快照；快照在锁外基于副本重建（EF-8）。
- 核实依据：核验者确认。

#### C-10 PUT 侧状态映射错误：4xx 被静默吞掉、claim 不释放、busy/tombstoned 报成功、503 立即重试

- 严重度：medium
- 台账：F5-14（CONFIRMED）
- 位置：crates/kvs3-engine/src/put.rs:32-74、114-165、167-187；crates/kvs3-kvcat/src/state.rs:555-621；crates/kvs3-engine/src/config.rs:11
- 核实结论：4xx 被静默吞掉（只有 ≥500 或 0 才记 breaker，也没有告警指标）；claim 没有释放 API，失败的 PUT 让 claim 保持到 TTL（60 s）；claim 结果为 busy 与 tombstoned 时被报告为写入成功；503 立即重试一次、无退避；整个作业结束后才 publish。补充：客户端先写完整个 16–20 MiB 请求体再读响应（没有 Expect: 100-continue），RustFS 在读完请求体之前以 403/503 拒绝并关闭连接时，客户端可能拿到写错误（HttpError::Io，last_status=0），这种情况反而计入 breaker，也不会进入 503 重试分支。
- 证据：put.rs:56-60 `"exists" | "busy" | "tombstoned" => { ok[i] = true; continue; }`；put.rs:130-136 `if r.status == 503 && attempt == 1 && Instant::now() < job_deadline { continue; }`；put.rs:157-164 只对 `last_status >= 500 || last_status == 0` 记 breaker；kvcat state.rs:577-583 返回 busy；config.rs:11 `CLAIM_TTL_S: u64 = 60`；http1.rs:135-150 先写体后读响应。
- 影响：IAM 或凭据出错时写路径静默失效，只能从命中率下降看出；RustFS 过载时 PUT 503 立即重试使写流量翻倍（每次 16–20 MiB）；一个实例的 PUT 失败会让该键在 60 s 内被全舰队跳过，并对 vLLM 谎报已存储。
- 修复：4xx 计入告警指标，401/403 触发「配置错误」熔断；503 按 Retry-After 或指数退避重试，并受 PUT 预算约束；PUT 失败时向 kvcat 发送 release（或标记 publish 失败），立即释放 claim；busy 与 tombstoned 返回失败或延迟处理，而不是成功；可考虑 Expect: 100-continue。
- 核实依据：核验者确认。

#### C-11 DWPD 与容量计量失效；多个模型各自部署 kvcat 时容量、DWPD、链路份额被重复计算

- 严重度：medium
- 台账：F5-15（CONFIRMED）
- 位置：crates/kvs3-kvcat/src/dwpd.rs:86-101、228-262；crates/kvs3-kvcat/src/main.rs:127-163；crates/kvs3-kvcat/src/state.rs:736-738；crates/kvs3-kvcat/src/gc.rs:95-96；crates/kvs3-kvcat/src/config.rs:99-108；deploy/kvcat/kvcat.toml:4-11；deploy/rustfs/bucket-init.sh:9；docs/install-deploy.md:150
- 核实结论：写量计量调用 `nvme smart-log <dev>`，但 dev 取自 cfg.volumes，模板里是 /mnt/nvme0 等挂载点而不是设备，失败时静默跳过，写量恒为 0；写令牌桶从未被消费（try_take 只在测试中调用，heartbeat 只读 rate）；部署拓扑是每个模型一个桶（s3_bucket = "kv-<model>"），bucket-init 在同一台 RustFS 上创建 4 个模型桶，若按文档每个模型部署一个 kvcat，每个 kvcat 都按同一个全局 statvfs usage 与默认 total 计算容量、DWPD 与链路份额。
- 证据：dwpd.rs:89-92 `Command::new("nvme").arg("smart-log").arg(dev)`，:94-97 失败不报错；dwpd.rs:233-234 devices 取自 cfg.volumes；kvcat.toml:6-11 `write_meter_source = "smart_log"`、`volumes = ["/mnt/nvme0", …]`；rg `try_take(` 只在 dwpd.rs 的测试中出现；state.rs:736 只读 `self.write_bucket.lock().unwrap().rate`；config.rs:99-101 默认 total；install-deploy.md:150；deploy/rustfs/rustfs.env:12 四个模型桶共用一台 RustFS。
- 影响：DWPD 预算控制形同虚设（可能写超预算，带来 SSD 寿命风险，而 DWPD 指标显示为 0）。部署 4 个 kvcat 时，usage=0.86 下每个都按 (0.86−0.75)×153.6 TB ≈ 16.9 TB 淘汰本模型的数据，合计 67.6 TB，是实际所需的 4 倍（叠加 C-4）；写份额合计约 4 GB/s（预算约 1 GB/s），读份额合计 46 GB/s（网卡只有 11.5 GB/s）。
- 修复：单独配置 NVMe 设备列表（或从挂载点解析出 /sys/block 下的设备），读取失败时告警或拒绝启动；在 heartbeat 中真正消费令牌桶，或删除这个概念；多模型场景用单个 kvcat 管理多个桶（维护 ns→bucket 映射），或为每个 kvcat 分别配置容量、写与链路份额，并按各自桶的实际占用（ListObjects 汇总或 RustFS bucket usage API）触发 GC。
- 核实依据：核验者确认。

#### C-12 PUT 内存不受控：inflight_write_bytes 从不累加，L5 max_pending_bytes 形同虚设；read_slot 先于拿许可

- 严重度：medium
- 台账：F6-07（CONFIRMED）；F2-12、F3-12（CONFIRMED，本条取其 L5 失效部分，其余见 EF-11、EF-12）
- 位置：crates/kvs3-engine/src/budget.rs:13、37；crates/kvs3-engine/src/lib.rs:822-833、1087-1089、1188-1200；python/kvs3/policies.py:158-162；crates/kvs3-engine/src/put.rs:75-87；crates/kvs3-engine/src/sched.rs:20-23；docs/config-reference.md:145；dev-docs/kvs3-dev-plan.md:804
- 核实结论：`inflight_write_bytes` 构造时为 0，之后从未累加（全仓只有 budget.rs:13、37 的定义与初始化，以及 lib.rs:1087-1089 的读取），policies.py:160-162 的 L5 `max_pending_bytes`（默认 8 GiB）只能拦下单个超过 8 GiB 的作业；而设计（dev-plan:804）与配置文档（config-reference.md:145「全局在途写字节上限」）都要求它生效。PUT 在获取 put_sem 之前就执行 `read_slot` → `to_vec`；每个作业同一时刻只持有一行拷贝，所以内存 ≈ 活跃 PUT 作业数 × row_bytes；dispatcher 不限制活跃 PUT 作业数。默认令牌桶约 6 行/s，只有在 PUT 变慢、出现积压时这部分内存才会显著增长。
- 证据：rg `inflight_write_bytes` 只命中 budget.rs:13、37，lib.rs:1087-1088，policies.py:160；put.rs:80 `region.read_slot(slot)` 位于 :84 `inner.put_sem.acquire().await` 之前；sched.rs:22 `reads_queued == 0 && writes_queued > 0`；lib.rs:826-829 没有读作业时直接派发 PUT。
- 影响：N 个并发 PUT 作业、3 个许可时常驻 N×20 MiB 堆拷贝（N=50 时 1 GiB），其中只有 3 个在实际上传；glibc 动态 mmap 阈值在首次释放 20 MiB 块后升到约 20 MiB，之后这类缓冲落入 arena，突发结束后 RSS 很难回落；活跃 PUT 越多，SA-1 的 drain 超时越容易触发；设计中的写侧背压之一实际不起作用。
- 修复：submit_put 时按 n×row_bytes 累加 inflight_write_bytes，作业完成或取消时用 RAII 扣减；先获取 put_sem 再 read_slot（或按 ZC-5 直接从槽位发送）；限制活跃 PUT 作业数（例如 2×max_inflight_puts），其余留在队列中，使 drain 可以取消它们。
- 核实依据：核验者确认。

#### C-13 NONE_HASH 跨实例一致性核对实际不生效

- 严重度：medium（F4-11）；F7-12 为 low（类别 safety）
- 台账：F4-11、F7-12（CONFIRMED）
- 位置：python/kvs3/vllm_tier.py:174-177；python/kvs3/compat.py:48-50；crates/kvs3-engine/src/lib.rs:466-499、1236-1251；python/kvs3/namespace.py:60-92；crates/kvs3-common/src/ns.rs:95-125；python/kvs3/config.py:374-376
- 核实结论：命名空间字段不含 none_hash_fp，注册的描述符也就没有该字段；首个请求时 verify_nonehash 发现本地为 None，只在本地写入 fp——既不与任何实例比较，也不重新注册（重新注册只在 fenced 模式 epoch 变化时发生）；kvcat 的 diff_fields 在任一方为空时跳过 none_hash_fp。hash_algo 只校验配置字符串是否等于 sha256_cbor，不反映 vLLM 实际的 prefix_caching_hash_algo（默认 sha256）或 PYTHONHASHSEED。因此设计中「NONE_HASH 不一致即 miss_only 并告警」的保护（设计 §4.3、§11）不生效。时序上 vLLM v0.35.0 先构造 Scheduler（创建 tier）、后 init_none_hash，引擎注册时本来就拿不到 fp（FACTS.md 事实 20）。
- 证据：lib.rs:1243-1249 `match ns.none_hash_fp() { Some(existing) => { if existing != fp { miss_only } } None => ns.set_none_hash_fp(&fp), }`；namespace.py:82-91 fields 无 none_hash_fp；ns.rs:108-113 `if a_empty || b_empty { continue; }`；config.py:374-376 `if hash_algo != "sha256_cbor": _fail`；vllm-0.35.0 config/cache.py:273 默认 "sha256"；engine/core.py:204-212 构造 Scheduler 早于 :260 init_none_hash。
- 影响：不经 kvs3-serve 包装（deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:31 会自动加 `--prefix-caching-hash-algo sha256_cbor`）启动、仍用默认 sha256 或随机 NONE_HASH 的实例会被判为同 ns，正常写入别人永远命不中的对象：浪费 PUT 带宽、DWPD 与容量，并通过 LRU GC 挤掉有用对象。块哈希链不同、键空间不相交，不会产生错误命中。
- 修复：首个请求得到 fp 后携带 none_hash_fp 重新 register（或把注册推迟到首个请求），由 kvcat 与已有值比较，不一致即 miss_only 并告警；或在 tier 内按 sha256_cbor('vllm-none-hash') 计算期望值直接比对；若要把实际 NONE_HASH 指纹纳入 ns 字段，须同时避免 C-15 的分裂问题。
- 核实依据：核验者确认。

#### C-14 前缀/父链取自 ReqContext 私有 `_offload_key_positions`：边界键与过期键混入，父链不一致会被当作损坏

- 严重度：medium
- 台账：F4-12（CONFIRMED）
- 位置：python/kvs3/compat.py:40-45；python/kvs3/namespace.py:31-48、106-110；python/kvs3/policies.py:63-68、164-167；python/kvs3/vllm_tier.py:96-101；crates/kvs3-engine/src/verify.rs:66-69；crates/kvs3-engine/src/get.rs:136-149
- 核实结论：v0.35.0 的 ReqContext 没有 get_prefix_keys（main 的 `get_prefix_keys(None)` 也是对同一个 `_offload_key_positions` 排序），compat.prefix_keys 直接排序这个私有字典。vLLM 会在其中登记：混合 Mamba 模型（supports_partial_tail）的非 chunk 对齐边界键；resumable + lookahead 重算 hash 后残留的旧键（只清 offload_keys，不清字典）。后果：group_parent_map 在写端与读端可能得到不同父键，verify_get 对 kv-parent 严格比较，不一致即标记 corrupt，经 C-1/C-2 链路被墓碑删除；或 L3 因父键是从未写入的边界键而闭锁停写；contiguous_present 跨组交错计数；滑窗组由 vLLM 从尾部反向查找，首个 tier.lookup 位于尾部，contiguous_present≈1，请求被缓存为 small，整请求永不加载。计划中「v1 对滑窗/混合模型旁路」（dev-plan:103）没有实现。对模板中的稠密/MLA 模型（llama、qwen3、dsv3）没有影响。
- 证据：compat.py:44-45 `pos = getattr(ctx, "_offload_key_positions", None); return sorted(pos, key=pos.__getitem__)`；namespace.py:45-47 `if group in last: prev_map[key] = last[group]`；verify.rs:66-69 `if resp.header("x-amz-meta-kv-parent") != Some(expected_parent.as_str()) { return Err(VerifyReason::Parent); }`；get.rs:146-147 `inner.mark_absent_key(&kid, r, true)`；vllm-0.35.0 offloading/state.py:375-379 register_boundary_key → set_offload_key_position；offloading/scheduler.py:958-962 只执行 `offload_keys.clear()`；scheduler.py:487 滑窗反向扫描。
- 修复：按组只取位置为该组 tokens_per_chunk 整数倍的键（main 上改用 get_prefix_keys）；父链不一致只作本地 MISS，不上报 corrupt；按 v1 范围在构造时检测 `len(config.groups) > 1` 或任一 sliding_window_size_in_chunks 非空，即进入 miss-only 或拒绝启动。
- 核实依据：核验者确认。

#### C-15 fenced 模式下 none_hash_fp 混入 ns_id：同一 epoch 的实例分裂为两个命名空间

- 严重度：medium
- 台账：F4-M-2、F5-M-1（CONFIRMED，均为核验者新发现，经辩论；同一缺陷）
- 位置：crates/kvs3-engine/src/lib.rs:605-669、1236-1251；crates/kvs3-engine/src/config.rs:161-178；crates/kvs3-common/src/ns.rs:51-55；python/kvs3/vllm_tier.py:174-177；python/kvs3/namespace.py:54-57、82-92；crates/kvs3-kvcat/src/state.rs:681-690、755-778
- 核实结论：Python 计算的初始 ns 字段不含 none_hash_fp；首个请求时 verify_nonehash 把 none_hash_fp 写入 ns.fields，但不重算 ns_id。fenced 模式 epoch 变化时，recompute_for_epoch 对整份 fields 做 canonical JSON 并取 sha256 前 8 字节，把 none_hash_fp 一起算了进去。于是：切换时已处理过请求的实例得到 H(F ∪ {weights_epoch: fenced:E, none_hash_fp})；在该 epoch 内新启动、且首个心跳（约 1 s）早于首个请求的实例得到 H(F ∪ {weights_epoch: fenced:E})。两组各自注册、互不可见，直到下一次 bump 才汇合；之后新起的实例又会再次分裂。kvcat register 只校验路径中的 ns 与 descriptor.ns_id 一致，发现不了这种分裂。tier 在 Scheduler 构造时创建，此后才完成 EngineCore 握手、API 就绪与健康检查，所以新实例的首个心跳通常早于首个请求（常见情形，并非必然）。
- 证据：lib.rs:1243-1250 `None => ns.set_none_hash_fp(&fp)`；config.rs:162-166 插入 fields、不改 ns_id；config.rs:168-177 写入 `weights_epoch = fenced:{epoch}` 后 `let new_id = kvs3_common::ns::ns_id_from_fields(&self.fields);`；ns.rs:51-55；namespace.py:82-91；lib.rs:605-609 首个心跳约 1 s 后；kvcat state.rs:685-690。
- 影响：只影响 weights_epoch=fenced 的部署。每次权重更新后重启或扩容的实例与常驻实例分属不同 ns：彼此冷层命中为零；同一前缀写两份，写份额、DWPD 与容量翻倍；kvcat 按 ns 分组做读写份额的 max-min（state.rs:755-778），两组各拿到整条链路与整个 write_rate，总份额被放大。两组对应同一权重版本，不会产生错误命中；分组取决于心跳与首个请求的竞态，难以排查。
- 修复：计算 ns_id 时显式排除 none_hash_fp（Python 与 Rust 两端都只把它作为描述符的校验字段）；recompute_for_epoch 只替换 weights_epoch，并在剔除 none_hash_fp 后计算 ns_id；增加单测：调用过与未调用过 verify_nonehash 时，recompute_for_epoch 的结果必须相同。
- 核实依据：经辩论由仲裁确认。运行时确认：fenced 模式下先让实例 A 处理一个请求，再 bump epoch；启动实例 B 但不发请求，2 s 后比较 A、B 的 `current_ns_id()`，预期不同。

#### C-16 epoch 切换不重置 presence；跨越切换的 PUT 把旧 ns 路径下的对象发布到新 ns

- 严重度：low
- 台账：F2-17（CONFIRMED）
- 位置：crates/kvs3-engine/src/lib.rs:654-669；crates/kvs3-engine/src/presence.rs:30-39；crates/kvs3-engine/src/put.rs:25、167-178
- 核实结论：epoch 切换时不重建 Presence，kid 中不含 ns；新旧 ns 的 seq 空间不同，旧 ns 的 adds（seq 远大于新 ns 快照的 seq）会被保留并判为 present，own_writes 也被保留。跨越切换的 PUT 用作业开始时的旧 ns 生成对象键和 kv-ns（put.rs:25），却 publish 到切换后的新 ns（put.rs:168）。
- 证据：presence.rs:34-37 `self.adds.retain(|_, s| *s > seq)`；key.rs:53-58；put.rs:25 `let ns_id = inner.current_ns_id();`、:168 `let ns_now = inner.current_ns_id();` 之后 `kvcat.publish(&ns_now, …)`。
- 影响：切换后热门前缀触发晋升，GET kv/<new_ns>/… 返回 404，每个热键白白浪费一次 GET 和一次失败的晋升；跨越切换的 PUT 把旧 ns 路径下的对象登记到新 ns 目录，新 ns 的实例读到 404 后将其墓碑。由于 verify 检查 kv-ns，不会跨 ns 加载错误数据，因此为 low。
- 修复：ns 变化时用新的 Presence 实例替换旧的，并清空 frontier_counts 与 absent；publish 使用作业开始时的 ns_id，或在 ns 已变化时丢弃这一批 publish；快照拉取失败时保持 fenced。
- 核实依据：核验者确认。

#### C-17 网关插件默认按 UTF-8 字节计数分词，且无条件覆盖客户端的 kvs3.class

- 严重度：low
- 台账：F6-16（CONFIRMED）
- 位置：python/kvs3/gateway/classify.py:8-10、65-73；python/kvs3/gateway/plugin.py:20-36；python/kvs3/tools/warmup.py:11-20；docs/ops-runbook.md:14-15
- 核实结论：网关默认分词器按 UTF-8 字节计数；rewrite 无条件丢弃客户端的 kv_transfer_params 并重新分类，只会得到 shared/session/auto 三种，prefetch（warm-up 工具使用）与 never（runbook RB-4 的止血手段）经过网关后失效；shared 时把 max_offload_tokens 设为按字节算出的 shared_len。（反向问题：不经网关时客户端可以随意设定 class，见 SE-2。）
- 证据：classify.py:10 `return list(text.encode('utf-8'))`；plugin.py:22 默认 tokenize_text，:26 `body.pop('kv_transfer_params', None)`，:33-34 `kvp['max_offload_tokens'] = shared_len`；classify.py:69-73；warmup.py:18 class=prefetch；ops-runbook.md:14-15 RB-4。
- 影响：未显式传入模型分词器时，约 500–700 token 的前缀就会被判为达到 2048 的 shared，max_offload_tokens 被放大 3–4 倍，请求的私有后缀也以 shared/persist 身份写入冷层，浪费写带宽和 DWPD；经过网关的 warm-up 与故障止血手段失效。
- 修复：把 tokenizer 设为必填参数（或从模型目录加载）并补单测；允许受信任的来源（例如带管理 token 的内部调用）保留 prefetch/never；在 docs/ 中写明网关用法（目前完全没有提到网关）。
- 核实依据：核验者确认。

### 3.2 集成（与 vLLM / RustFS 的契约）

#### I-1 vLLM main：未开 async_init 时引擎永不启动，整层静默失效

- 严重度：high
- 台账：F4-04（CONFIRMED）
- 位置：python/kvs3/compat.py:12；python/kvs3/vllm_tier.py:130-131、161-169；crates/kvs3-engine/src/lib.rs:246-260、466-500
- 核实结论：vLLM main 的 SecondaryTierManager 定义了 `start_background_init`，于是 `compat.HAS_BG_INIT_HOOK=True`，`RustFSKVTier.__init__` 不再自行启动引擎；而 main 只在 `TieringOffloadingManager.on_workers_ready()` 中调用它，后者只有在 async_init=True 时才由 OffloadingConnectorScheduler 触发。async_init 默认 False、模板未设置，所以 `Engine.start` 从不执行，ready 永为 false：所有 lookup 都是 MISS（not_ready），所有 store 都在 L0 丢弃，且没有错误日志。项目文档（dev-plan:282、1470，FINAL_PLAN:205-213）明确承诺兼容 main 并做双版本 CI。
- 证据：compat.py:12 `HAS_BG_INIT_HOOK = hasattr(SecondaryTierManager, "start_background_init")`；vllm_tier.py:130-131 `if not compat.HAS_BG_INIT_HOOK: self.start_background_init()`；vllm-main tiering/base.py:298-305；main tiering/manager.py:533-535；main offloading/scheduler.py:272 `self._offloading_enabled = not spec.async_init`、:2038-2042 只在 `not self._offloading_enabled and meta.ready_ranks` 时调 `on_workers_ready()`；main cpu/spec.py:202 默认 False；lib.rs:497-499 ready 只在 initial_init 中置位。
- 影响：vLLM main 默认配置下冷层零命中、零写入，只能从指标（lookup 标签 not_ready）看出。
- 修复：改为 `if not compat.HAS_BG_INIT_HOOK or not getattr(offloading_spec, "async_init", False): self.start_background_init()`（start 已有幂等保护）；补充 main 形态、async_init=False 的测试。
- 核实依据：核验者确认。

#### I-2 vLLM main：JobResult.finished_at 传 UNIX 纪元秒，main 按 monotonic 计算背压，几乎丢弃全部写入

- 严重度：high
- 台账：F4-05（CONFIRMED）
- 位置：python/kvs3/vllm_tier.py:287-295、306-312；python/kvs3/compat.py:24-27；crates/kvs3-engine/src/lib.rs:50-55；crates/kvs3-engine/src/put.rs:195-201；crates/kvs3-engine/src/get.rs:187-194
- 核实结论：main 的 JobResult 有 finished_at 字段，compat.job_result 原样透传引擎给出的 UNIX 纪元秒，而 main 约定该值是 `time.monotonic()`，并用 `finished_at − tj.submit_time` 更新背压 EMA。每次成功的 cascade 样本约为 1.1e8 s/MiB：第 11 次完成后进入压力态，ThrottledDropPolicy 的 drop_rate=1；之后要靠 2 s 半衰期衰减约 60–70 s 才放行一个作业，而该作业完成又把 EMA 拉回约 1.65e7，再次全部丢弃。0 字节的结果被 `num_bytes <= 0` 忽略，不会除零。v0.35.0 不受影响（没有该字段，update 自己用 monotonic）。
- 证据：vllm_tier.py:293、:311 `finished_at=c.finished_at`；lib.rs:50-55 `SystemTime::now().duration_since(UNIX_EPOCH)…as_secs_f64()`；put.rs:200、get.rs:192 `finished_at: unix_secs_f64()`；vllm-main tiering/base.py:165-166「time.monotonic() when the job finished」；main tiering/manager.py:901-904；main backpressure.py:148-158、340-358、97-109。算例：1.766e9 − 2.6e6 ≈ 1.763e9 s，除以 16 MiB 约 1.10e8 s/MiB；衰减到 3×0.004 需 log2(1.1e8/0.012) ≈ 33 个半衰期 ≈ 66 s。
- 影响：在 vLLM main 上估算 >98% 的写入被丢弃（再叠加 EF-6 的请求级闭锁）。
- 修复：传 `finished_at=None`（由 manager 使用轮询时刻），或在 Python 换算为 `time.monotonic() - (time.time() - c.finished_at)`，或 Rust 改用 CLOCK_MONOTONIC；补充时钟域断言测试（现有 test_compat 只校验透传）。
- 核实依据：核验者确认。

#### I-3 模板背压水位与 vLLM 检测器的逐作业语义不符

- 严重度：medium
- 台账：F4-07（CONFIRMED）
- 位置：deploy/vllm/qwen3-32b.json:20-27、deploy/vllm/llama31-70b.json:20-27、deploy/vllm/dsv3.json:20-27；python/kvs3/policies.py:190-199；crates/kvs3-engine/src/put.rs:45-165；dev-docs/kvs3-dev-plan.md:455-456
- 核实结论：v0.35.0 的 EMA 检测器样本 =（manager 处理完成的时刻 − cascade 创建时刻）/（transfer_bytes/MiB），完成至多每步处理一次。引擎在单作业内逐键串行 PUT，样本近似为单流 PUT 的 s/MiB 加上「轮询延迟 / 作业字节」。模板 high_water=0.004 s/MiB，比 vLLM NETWORK 默认值 0.050 紧 12.5 倍；设计公式 4/S_i 中的 S_i 是单实例聚合写速率，按引擎自身 125 MB/s 令牌桶应约为 0.034。单行作业（16 MiB）只要「PUT 延迟 + 轮询延迟」超过 64 ms 即越线；写入集中在 prefill 阶段，此时引擎步长 100–500 ms，仅轮询延迟就可能用完这一预算。ThrottledDropPolicy drop_rate = min(1, (EMA−0.004)/0.004/2)：EMA=0.008 时丢 50%，≥0.012 时全丢直至衰减。vLLM 丢掉一个 cascade 作业后，下一作业首个键的父键缺失，触发 L3 永久闭锁（EF-6），该请求剩余部分永不写入。实际 EMA 需运行期测量。
- 证据：模板 `"high_water_s": 0.004, "low_water_s": 0.002, "failure_threshold": 3`；vllm-0.35.0 tiering/factory.py:73-90；tiering/manager.py:545-556、680-691、704-710、1110；backpressure.py:158、343、252-253 `NETWORK_HIGH_WATER_S = 0.050`；dev-plan:455-456；policies.py:195-199。
- 修复：按逐作业语义标定水位（至少不紧于 vLLM NETWORK 默认值，或取实测逐作业 p50 s/MiB（含轮询延迟）的 4 倍）；或不给本 tier 配置 vLLM 背压、完全依赖自身准入；同时取消 L3 永久闭锁（EF-6）。
- 核实依据：核验者确认。

#### I-4 读取 v0.35.0 OffloadingSpec 中不存在的属性，全部静默回落默认值

- 严重度：medium
- 台账：F4-08（CONFIRMED）
- 位置：python/kvs3/vllm_tier.py:63-83、95-107、133-143；python/kvs3/policies.py:88-89；python/kvs3/config.py:16-21；docs/model-adaptation.md:75
- 核实结论：v0.35.0 的 OffloadingSpec 上没有 tp_size、mla_single_copy、instance_id、tokens_per_chunk、backpressure 这些属性，getattr 全部回落：tp_size=1（正确来源是 config.parallel.tp_size）；mla_single_copy=False（正确来源是 replicated_layout）；tokens_per_chunk 取 tokens_per_hash×blocks_per_chunk（vLLM 实际为 group.tokens_per_block×blocks_per_chunk，单组或统一块大小时相等）；背压参数靠 detector 的私有属性 _high/_low/_failure_threshold 反推。TierConfig 的 _TOP_KEYS 也不接受 tp_size/instance_id，用户无法自行配置。docs/model-adaptation.md:75 声称这些由 vLLM 注入，与源码不符。
- 证据：vllm_tier.py:102-104 的 getattr 回退、:135-142、:64-73；policies.py:88-89 `tp = 1 if self.cfg.mla_single_copy else max(1, self.cfg.tp_size)` 与 `eta = … + s_hit / (tp * rp.h2d_bytes_per_s_per_gpu)`；vllm-0.35.0 kv_offload/base.py:809-840（属性列表）、kv_offload/config.py:96 tp_size、:137 replicated_layout；offloading/state.py:170-174；backpressure.py:296-297。算例：512×20 MiB = 10.737 GB；H2D 项 10.737/25e9 = 0.429 s，而 TP8 应为 0.054 s；T_rec(32768) = 1.655+0.508 = 2.163 s，γ·T_rec = 2.595 s；b_share 落在 [4.31, 5.07) GB/s 的请求被误拒。
- 影响：tp_size=1 使准入 ETA 的 H2D 项被放大 TP 倍，llama31-70b 上 b_share 为链路 37–44% 的请求被错误拒绝；MLA（replicated_layout=True）下两处错误恰好抵消；多组且块大小不同或设置 prefix_match_unit 时，t_rec、截止期、min_load 全按错误的 token 数计算。
- 修复：`tp_size = spec.config.parallel.tp_size`；`mla_single_copy = spec.replicated_layout`；tokens_per_chunk 取唯一的 group.tokens_per_block×spec.blocks_per_chunk（不唯一则拒绝或降级）；backpressure 只在 detector 是 EMABackpressureDetector 时读取，并加版本守护；同步修正文档与 mock（TS-1）。
- 核实依据：核验者确认。

#### I-5 instance_id 回落为 `inst-{id(self)}`：重启即变、无法定位，而 kvcat 用它做 claim 属主、心跳份额与实例开关

- 严重度：medium
- 台账：F4-09（CONFIRMED）
- 位置：python/kvs3/vllm_tier.py:104；crates/kvs3-engine/src/put.rs:33-42、55-62；crates/kvs3-engine/src/lib.rs:605-638；crates/kvs3-kvcat/src/state.rs:555-597、599-621、724-792；crates/kvs3-kvcat/src/admin.rs:5-12；docs/install-deploy.md:363
- 核实结论：instance_id 在 v0.35.0 下回落为 `inst-{id(self)}`（Python 对象地址），而 vLLM 已有唯一的 `config.engine_id`（默认 uuid4）却未被使用；instance_id 不在 TierConfig 允许的顶层键中，运维无法配置；启动日志不打印它，kvcat 也没有列出实例的 API，因此运维手册依赖的实例级 flags 开关实际上无法定位实例。
- 证据：vllm_tier.py:104；config.py:16-21 `_TOP_KEYS`；vllm_tier.py:108-113 布局日志不含 instance_id；kvcat api.rs:20-34 没有列实例的路由；put.rs:35 claim 使用 instance_id、:57-59 busy 记为 ok；kvcat state.rs:576-582 他人未过期 claim 返回 busy、:607-612 publish 跳过他人 claim、:740-743 `or_insert_with` 且无移除；vllm-0.35.0 config/kv_transfer.py:131-133 `self.engine_id = str(uuid.uuid4())`。
- 影响：(a) 唯一性只靠 ASLR，关闭 ASLR 的环境下同镜像同启动序列可能撞号，两实例共享 claim 属主（重复 PUT）与心跳份额键（链路超额分配）；(b) 重启换号后，上一进程未完成键的 claim 在 60 s 内对新进程返回 busy，被记为 ok 而不写，这些 chunk 在此期间不入冷层；(c) 运维无法预知或持久地按实例下发开关，重启即失效；(d) kvcat 实例表每次重启新增一项、永不回收（ST-2）；kv-writer 元数据与 claim owner 无法对应到主机，投毒溯源失效。
- 修复：instance_id 取 `spec.config.engine_id`（必要时拼主机名与 DP rank），或增加显式配置项，并在启动时打印；kvcat 增加 `GET /v1/admin/instances` 并清理长期无心跳的实例；同步文档与 runbook。
- 核实依据：核验者确认。

#### I-6 预取连接器导入路径不存在；likely_cold_hit 的探测键与 OffloadKey 不在同一键域

- 严重度：medium（F4-03、F7-04 由 high 下调）；F2-16 为 low
- 台账：F4-03、F7-04（CONFIRMED，经辩论）；F2-16（CONFIRMED）
- 位置：python/kvs3/connector.py:6、11-19；python/kvs3/vllm_tier.py:391-401；crates/kvs3-common/src/key.rs:27-43；tests/mock_vllm/vllm/v1/kv_connector/v1/offloading_connector.py:1-10；tests/unit/test_vllm_tier.py:450-461
- 核实结论：
  1. connector.py:6 从 `vllm.v1.kv_connector.v1.offloading_connector` 导入，但 v0.35.0 与 main 中都不存在 vllm/v1/kv_connector 目录，类实际位于 vllm/distributed/kv_transfer/kv_connector/v1/offloading_connector.py:56。按 FINAL_PLAN 设置 `kv_connector_module_path=kvs3.connector` 启用时，KVConnectorFactory 的 importlib 抛 ModuleNotFoundError，启动中止（API server 侧的指标初始化同样会导入它）。
  2. 修好导入后，预取判断仍然无效：likely_cold_hit 把 `block_hashes[0]` 交给 maybe_present，它既没有 4 字节 group 后缀，也不是 chunk 的最后一个 hash；真实键是 `make_offload_key(block_hashes[hpc·(i+1)−1], group_idx)`。Rust 的 key_id_from_offload 把末 4 字节当 group 解析，得到的 kid 永远不会命中，只有 Fuse16 假阳性（约 2^-16）时才返回真，预取是死代码。
  3. 测试能通过，是因为 tests/mock_vllm 恰好在错误路径下提供了 mock，test_vllm_tier.py:450-461 又直接用 OffloadKey 充当 block hash，把错误契约固化进了测试。
  - 严重度为 medium 的理由：这是 P3 门控的可选功能（dev-plan:1074、FINAL_PLAN:406-409），所有部署模板都用内置 OffloadingConnector（kvs3.tools.configure 的检查也要求如此，configure.py:935-936）；may_load_async 只在设置了 max_num_inflight_kv_loads 或 max_async_kv_loads_per_step 时才被调用；导入失败在启动期显式暴露，没有数据风险。
- 证据：`ls vllm-0.35.0/vllm/v1` 无 kv_connector；offloading_connector.py:56 `class OffloadingConnector(KVConnectorBase_V1, SupportsHMA)`；factory.py:115-117；vllm_tier.py:398-401 `first = block_hashes[0] … return bool(self._eng.maybe_present(bytes(first)))`；key.rs:34-38 `split_at(bytes.len() - 4)`；offloading/state.py:328-335；kv_offload/base.py:39-41；scheduler.py:2921-2929。
- 影响：按设计启用 P3 预取会使实例无法启动；修好导入后，冷命中请求在批满时也无法进入 async_kv_waiting，§5.6 的门槛评估会得到 0 收益。
- 修复：改为 `from vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector import OffloadingConnector`；likely_cold_hit 按 vLLM 规则构造 `make_offload_key(block_hashes[hashes_per_chunk-1], group_idx)`（取首个全注意力组，并考虑从 GPU 前缀命中之后的第一个 chunk 开始探测）；单测改用真实 block hash 序列；CI 中针对真实 vllm==0.35.0 执行 `python -c 'import kvs3.connector'` 冒烟。
- 核实依据：F2-16 由核验者确认；F4-03、F7-04 经辩论，仲裁维持事实、下调为 medium。

#### I-7 配置校验接受 https 端点，但 HTTP 客户端不支持；tier 仍会就绪，GET 全部失败并触发误删

- 严重度：medium
- 台账：F1-14（CONFIRMED）；F6-10（PARTIAL，本条取其第 (1) 项）
- 位置：python/kvs3/config.py:12-13、348-350；crates/kvs3-common/src/s3/http1.rs:189-196、303-310；crates/kvs3-engine/src/lib.rs:366-421、499；crates/kvs3-engine/src/get.rs:113-117、165-185；dev-docs/vLLM-KV-FINAL_PLAN.md:875；python/kvs3/tools/configure.py:945-951；docs/ops-runbook.md:36-37
- 核实结论：配置正则 `^https?://` 接受 https，HTTP 客户端遇到 https 前缀返回 HttpsUnsupported。S3 端点配成 https、catalog 仍为 http 时，快照与注册都经 kvcat 完成，实例照常 ready；此后每个 GET 都在 parse_url 失败，走 record_error 分支；熔断大约在 24 个样本后打开，但已派发的作业仍会跑完全部键（run_get_job 不检查熔断），这些键经 C-1 链路在全舰队被墓碑并删除，随后熔断按 C-6 永不恢复。只有 catalog_url 也配成 https 时，实例才会一直无法就绪。已有的防护：kvs3.tools.configure 的 check 把 https 报为 E_HTTP_SCHEME，ops-runbook 写明不支持 https，但 lint 与运行期都不拦截。FINAL_PLAN:875 提到合规场景用 kTLS，未实现。
- 证据：config.py:12 `_ENDPOINT_RE = re.compile(r"^https?://[^/\s]+$")`；http1.rs:192-193 `else if url.starts_with("https://") { return Err(HttpError::HttpsUnsupported); }`；lib.rs:372-375、404-413、499；get.rs:113-116。
- 影响：配置看起来合法，加载却全部失败，并触发有效缓存的批量删除。
- 修复：实现 TLS 之前在 `TierConfig.parse` 中拒绝 https（与 configure 的检查保持一致）；或实现 rustls/kTLS，并把 TLS 开销计入预算。
- 核实依据：F1-14 由核验者确认；F6-10 中此项经辩论，仲裁认定后果比原文更严重。

#### I-8 违背 RustFS lockless 桶的使用前提（同键同字节、不依赖与生命周期删除的串行化）

- 严重度：medium
- 台账：F5-13（PARTIAL，经辩论）
- 位置：deploy/rustfs/rustfs.env:12；deploy/rustfs/bucket-init.sh:13；crates/kvs3-engine/src/put.rs:32-74、114-142；crates/kvs3-common/src/s3/http1.rs:466-488；crates/kvs3-engine/src/config.rs:11；crates/kvs3-engine/src/get.rs:125-128；python/kvs3/vllm_tier.py:319-320；crates/kvs3-kvcat/src/state.rs:569-593；crates/kvs3-kvcat/src/gc.rs:179-197；dev-docs/vLLM-KV-FINAL_PLAN.md:614、645、666
- 核实结论：RustFS 对 lockless 桶的前提是：同一个键永远对应同样的字节；写不串行，同键并发提交可能让对象失去读 quorum；读不与覆盖或删除互斥。lockless 桶上的 GET/HEAD 设置 no_lock 与 metadata_cache_safe，读 quorum 丢失时返回 503 SlowDownRead；RustFS 文档要求会改写键、且依赖与生命周期删除串行化的缓存使用普通桶模式。kvs3 的部署与之不符：4 个模型桶都列入 lockless（rustfs.env:12，原文写成 :15，有误），bucket-init.sh:13 又在 kv/ 前缀上配置了按 mtime 的 30 天 Expiration。会出现同键并发写或写删竞争的场景：(a) claim 失败或 200 ms 超时时，引擎只凭本地 presence 判断就直接 PUT（设计 L4 明确允许的降级），而 kvcat 的锁停顿让 claim 超时变得常见；(b) claim TTL 固定 60 s，作业内键串行 PUT，RustFS 退化时作业时长超过 60 s，后面键的 claim 过期，其他实例可再次拿到 granted；(c) 不同实例为同一前缀算出的 KV 字节只在浮点低位上有差异，但已违反「同键同字节」；(d) 30 天 ILM 会删掉仍被频繁读取的热对象，kvcat 仍显示 Present，读到 404 后标为 absent 再重写。更正：GC purge 之后重写同一键不构成竞争（kvcat 只在 DeleteObjects 返回 200 后才 purge，此前 claim 返回 tombstoned）。PUT 不带任何条件头；lockless 路径下 If-None-Match:* 是否具备原子语义未能从源码确认（FACTS.md 事实 2 认为不能当作原子创建使用）。设计 FINAL_PLAN:666「本方案不改写已有键，因此无害」与实现不符。
- 证据：rustfs-1.1.0 crates/ecstore/src/bucket/lockless_cache.rs:17-28；rustfs/src/app/object/get.rs:3422-3427、head.rs:569-573；storage/sse.rs:558-563 与 error.rs:143-157；docs/operations/hourly-lifecycle.md:3、12；rustfs put.rs:1425（只拒绝非通配的 If-None-Match）；pkvrfs put.rs:63-73、http1.rs:466-488。
- 影响：kvcat 一旦慢或不可达（C-5、EF-7、EF-8 让这很常见），热门前缀被多个实例并发写入，产生不可读对象：GET 收到 503，计入熔断（叠加 C-6 可能永久停用），同时经 Python 的 `_on_load_failed` 上报为 absent，导致墓碑后重算重写；生命周期删除与重写竞态时会出现「kvcat 显示 Present 但对象已被删除」。读侧有 xxh3 校验，不会造成静默的数据损坏，影响是可用性与命中率。
- 修复：让写入真正只发生一次（claim 失败时不写，或只在能确认唯一写者时写；作业内按键续期 claim，或让 TTL 覆盖作业最坏耗时）；先在 RustFS 上验证 If-None-Match:* 在 lockless 路径下的原子性再使用；去掉 lockless 桶上的 30 天 ILM，改由 kvcat 的孤儿对账防泄漏，或改用普通桶并承担加锁开销；把 503 SlowDownRead 视为「对象暂不可读」，只记本地 miss，不计熔断、不上报 absent。
- 核实依据：经辩论，仲裁裁定 PARTIAL（行号与「purge 后重写竞争」两处更正）。

#### I-9 引擎 S3 快照回退的桶名写死为 kvcat-meta，与 kvcat 可配置的 kvcat_meta_bucket 不一致时回退必然失败

- 严重度：medium
- 台账：F2-M-3（CONFIRMED，核验者新发现，经辩论）
- 位置：crates/kvs3-engine/src/lib.rs:366-389、496、533-550、583-590；crates/kvs3-kvcat/src/snapshot.rs:7-32；crates/kvs3-kvcat/src/config.rs:46、117-119；python/kvs3/config.py:16-21、52-57；docs/install-deploy.md:304；docs/model-adaptation.md:78、207；deploy/iam/instance-policy.json:21；deploy/kvcat/kvcat.toml:5
- 核实结论：引擎快照回退固定读取桶 kvcat-meta（键 `kvcat-meta/<ns>/snap-latest`），而 kvcat 持久化时写入必填且可任意命名的 `cfg.kvcat_meta_bucket`；TierConfig 没有对应字段（未知键会报错），两边无法对齐。默认模板与 IAM 策略都用 kvcat-meta，默认部署不受影响；但文档建议每个模型（组）独立部署/初始化 kvcat_meta_bucket，作者自己的 benchmark 环境用的就是 kvcat-meta-bench4。桶名不一致时：kvcat 不可达或 `/snapshot` 超过 200 ms（规模化后的常态，见 EF-8），initial_init 失败，实例一直不 ready，background_init 以 1→30 s 退避重试，每次重试又触发一次 kvcat 全量重建；delta 收到 410 后 fetch_snapshot 失败，presence 停在旧 seq，之后每秒都再收到 410。
- 证据：lib.rs:377-380 `let key = format!("kvcat-meta/{ns_id}/snap-latest"); … s3.get("kvcat-meta", &key)`；snapshot.rs:19-23 `store.put(&state.cfg.kvcat_meta_bucket, &snap_key(ns), …)`；kvcat config.rs:117-119 必填；install-deploy.md:304。
- 修复：TierConfig 增加 catalog_meta_bucket（默认 kvcat-meta）并传给引擎，IAM 模板同步参数化；或由 kvcat 在 `/register` 响应中返回快照位置。
- 核实依据：经辩论由仲裁确认。

#### I-10 部署模板与真实组件接口不符

- 严重度：medium（F7-09）；F4-14、F5-18 为 low
- 台账：F7-09（CONFIRMED）；F4-14（PARTIAL，经辩论，由 medium 下调）；F5-18（PARTIAL）
- 位置：deploy/vllm/obj-baseline.json:14-30；python/kvs3/baseline.py:7-11；deploy/rustfs/rustfs.service:8；deploy/rustfs/bucket-init.sh:5-16；crates/kvs3-engine/src/lib.rs:377-380、422-442；crates/kvs3-kvcat/src/config.rs:46；deploy/iam/instance-policy.json:13-21
- 核实结论：
  1. obj-baseline.json:17 含 `"client": "nixl-obj"`：v0.35.0 的 ObjectStoreSecondaryTierManager.__init__ 没有 client 参数，也没有 **kwargs；factory 只弹出 type/module_path/backpressure、其余以 **config 透传，必然 TypeError，P0 对照基线（T0.6、G0-8 键名冒烟、TTFT 基线）无法启动；client 参数只在 main 中存在。同一模板另有两处问题：store_config.bucket "kv-baseline" 不在 bucket-init.sh:9 的默认桶列表中（可通过 KVS3_BUCKETS 覆盖）；access_mode "write" 按 v0.35.0 语义只存不读，与 T0.6「跑通 store→load」不符（dev-plan:428 写「按灰度阶梯」，存在歧义）。「NormalizedObjTier 未接入模板」不算缺陷：按 dev-plan:1072 只在 Day-1 冒烟失败时才启用。
  2. rustfs.service:8 的 ExecStart 为 `rustfs /mnt`：RustFS 1.1.0 把它改写为 `rustfs server /mnt`，位置参数覆盖 RUSTFS_VOLUMES（env 只在命令行缺省时生效）；上游写法是 `rustfs server`。结果 RustFS 以单卷 /mnt 运行，或因 ERASURE_SET_DRIVE_COUNT=10 与卷数不符而启动失败，2×10 EC:2 布局不存在，全部 P0 数据失真。
  3. bucket-init.sh 用 `curl --aws-sigv4` 调 RustFS admin API，需要 curl ≥8.0.0（FACTS.md 事实 5），且以 `|| true` 吞掉失败：只有 create-bucket 同时重定向了 stdout/stderr，两个 curl 与 lifecycle 调用只重定向 stdout，失败时 stderr 仍会打印，但脚本照样退出 0 并打印 "buckets initialized"（F5-18 更正了原文「完全静默」）。两个 admin 请求体与 RustFS 1.1.0 一致。旧 curl 环境下，KV 桶会静默保持 strict 持久化与 MD5 ETag。
  4. （F5-18）引擎回退快照桶名写死（I-9）；register 的 S3 回退会 PUT `_ns/<ns>.json`，但实例 IAM 对 _ns/* 只有 GetObject，回退必然 403，kvcat 宕机时实例永远无法 ready（FACTS.md 事实 25）。
- 证据：vllm-0.35.0 tiering/obj/manager.py:133-145、tiering/factory.py:62-97、121-122；vllm-main tiering/obj/manager.py:161 `client: str = "nixl-obj"`；rustfs-1.1.0 rustfs/src/config/cli.rs:39-73、1503-1510，deploy/build/rustfs.service:24；curl 源码 curl-8_0_0 lib/http_aws_sigv4.c:483-505 有 sign_as_s3，curl-7_88_0 没有；bucket-init.sh:8、10-13；rustfs native_authority.rs:40-43、204-206；instance-policy.json:14-23。
- 影响：P0 基线无法启动；RustFS 存储布局与设计不符，P0 数据失真；旧 curl 下 XXH3 ETag 未生效时，每个 16–20 MiB 的 PUT 在 RustFS 上多算一次 MD5（单核约 0.6–0.8 GB/s，每对象约 21–28 ms CPU，150 PUT/s 时约 3–4 核），持久化模式若仍为 strict 则每次写都 fsync。
- 修复：v0.35.0 模板删除 client 键，或按 vLLM 版本分别维护模板；bucket-init 默认列表加入 kv-baseline 或在文档中说明；T0.6 验证时 access_mode=readwrite；只有冒烟证实键名被拒时才改用 NormalizedObjTier；ExecStart 改为 `/usr/local/bin/rustfs server`；bucket-init 检查 curl 版本或显式加 `-H x-amz-content-sha256`，去掉 `|| true`，检查 admin 调用的 HTTP 状态并 GET 回读 durability 与 etag 设置；回退快照桶名从配置传入；IAM 给实例授予 _ns/* 的 PutObject，或删除该回退、改由 kvcat 写描述符。
- 核实依据：F7-09 由核验者确认；F4-14 经辩论，仲裁裁定 PARTIAL 并下调为 low；F5-18 由核验者裁定 PARTIAL。

#### I-11 warm-up 工具不设低优先级，max_offload_tokens 放错位置

- 严重度：low
- 台账：F4-15、F7-13（CONFIRMED）
- 位置：python/kvs3/tools/warmup.py:11-20
- 核实结论：warm-up 请求不设 priority，与在线请求同优先级；max_offload_tokens 放在请求体顶层，而 vLLM 只从 kv_transfer_params 中读取，顶层未知字段由 OpenAIBaseModel（extra=allow）记录警告后忽略。class=prefetch 时本层 store_enabled=False，不会写入 RustFS，但 GPU→CPU 主层卸载照常进行。gateway 插件的放置方式是正确的。
- 证据：warmup.py:15-19 `"max_tokens": 1, "max_offload_tokens": 0, "kv_transfer_params": {"kvs3": {...}}`；vllm-0.35.0 distributed/kv_transfer/kv_connector/utils.py:77-86；chat_completion/protocol.py:428-437（priority 默认 0、越小越先，非 0 需 priority 调度策略）；entrypoints/serve/engine/protocol.py:36-67；request_state.py:61；FINAL_PLAN:581；gateway/plugin.py:30-35。
- 影响：warm-up 与在线请求以同样的优先级竞争调度和链路，其前缀照常写入 CPU 主层，与设计 §5.6 不符；影响有限。
- 修复：加上正值 priority（如 10），并在文档中要求 `--scheduling-policy priority`；把 `max_offload_tokens: 0` 移进 kv_transfer_params。
- 核实依据：核验者确认。

### 3.3 安全性（生命周期与内存安全）

#### SA-1 drain_jobs 最多等 21 s 即返回，PUT 作业时长无上界：违反 vLLM drain 契约

- 严重度：high
- 台账：F7-03（CONFIRMED）；F1-07、F2-03、F4-02、F6-02（PARTIAL，均经辩论；F4-02 评审原定 critical）
- 位置：crates/kvs3-engine/src/lib.rs:804-866、1281-1346、1348-1353、1371-1382；crates/kvs3-engine/src/put.rs:45-165；crates/kvs3-engine/src/get.rs:43-51、94-97、165-185；crates/kvs3-engine/src/budget.rs:13；python/kvs3/vllm_tier.py:333-340；python/kvs3/policies.py:48-57、159-162；python/kvs3/config.py:422-424；deploy/README.md:45
- 核实结论：
  - `Engine.drain(cancel_queued=True)` 只取消排队中的作业；对运行中的作业最多等 max(put_timeout, get_timeout)+1 s（默认 21 s）就返回，不管 active_jobs 是否归零；`await_releases` 是空操作。dispatcher 不限并发、作业到达即 spawn（EF-2），所以 cancel_queued 几乎取消不到任何作业。没有「停止发起新对象」的标志：run_get_job 只检查 closed 与截止期，run_put_job 什么都不检查。
  - PUT 作业时长没有上界：逐键串行；每个键先 read_slot，再无超时地等待 put_sem（默认 3 个许可）；每次尝试独立 20 s 截止，503 时再试一次（单键最长约 40 s）；HTTP 客户端只有 10 s 连接超时，对失联对端的读写只受外层 20 s 的 timeout_at 约束。inflight_write_bytes 从不递增（C-12），在途 PUT 没有上限。
  - GET 作业寿命等于截止期：默认 deadline_cap 20 s < 21 s，所以默认模板下 GET 侧恰好安全——这是参数巧合，不是机制保证；配置允许 cap 到 50 s，作者 benchmark 用的就是 floor 30 s、cap 50 s。
  - 违反 vLLM 契约：tiering/base.py:407-426 要求 drain_jobs 阻塞到所有作业完成或失败、返回后不再有 tier I/O 触碰主层、不得中止进行中的传输；manager.py:1296-1300 的注释明确「宁可可见地卡住，也不要静默损坏」。设计本身（FINAL_PLAN:128「等待在途作业（受超时约束）」、:813「GET ≤5 s、PUT ≤20 s」）也与契约冲突。
  - 后果（仲裁更正）：
    1. 默认 Python 下，reset_cache 中 `assert not self._jobs` 抛出的 AssertionError 被 utility 调用边界（core.py:2120-2136）或 pause 回调（:2520-2526）捕获，EngineCore 不会崩溃；实际后果是 reset_prefix_cache(reset_external)、sleep、pause(clear_cache)、权重更新失败（checkpoint prepare 路径会把引擎置为 FAILED，core.py:1029-1053），并留下不一致状态：GPU 前缀缓存已在 scheduler.py:3515 清空而 CPU 主层未清，offloading scheduler 已被部分改写（offloading/scheduler.py:1715-1726），调度器停在 PAUSED_NEW 直到显式 resume；fenced 模式下 tier 已被 fence。
    2. 多进程 EngineCoreProc 中，sleep/pause 要等 has_work() 为假才执行 _finish_pause，而 has_work 一路追到 RustFSKVTier.has_pending_work，所以这条路径不触发断言，但 RustFS 停顿时要等所有 PUT 作业结束（单作业受令牌桶限制约 5–7 行，可达 100–280 s）。显式调用 reset_prefix_cache(reset_connector=True)（LLM API 或 dev 接口 `/reset_prefix_cache?reset_external=true`）时，drain 在忙循环线程内同步执行，先阻塞全部调度最多 21 s，仍有在途作业则断言失败。进程内 EngineCore（VLLM_ENABLE_V1_MULTIPROCESSING=0，部分 RL 同置部署使用）中，pause/sleep 在 reset_connector=True（sleep 的默认值）时不等 connector，作业超过 21 s 就把 AssertionError 抛给 `llm.sleep()` 的调用方。
    3. 只有以 `python -O` 运行（断言被剥离）时，主层才会在作业仍运行时被 reset 并复用槽位：仍在运行的 PUT 对后续键 read_slot，读到别的请求的 KV，xxh3/MAC 都在这份错误数据上计算，再以原键上传并 publish，其他实例 verify_get 必然通过——跨实例 KV 投毒；GET 在截止期内 write_slot 写进已重新分配的槽位，错误 KV 直接进入推理。这是 critical 级后果，但需要 -O。
    4. F4-02 原文「60 s 积压 267 行」的推算不成立：PUT 延迟 1 s 时 s/MiB≈62 ms，远大于 3×high_water，vLLM ThrottledDrop 在少数几次完成后就会 100% 丢弃新的存储；但触发本问题并不需要积压，一次存储挂起即可。
- 证据：lib.rs:1326-1336 `let max_wait_ms = inner.cfg.io.put_timeout_ms.max(inner.cfg.io.get_timeout_ms) + 1000; … if Instant::now() >= deadline { break; }`；lib.rs:1348-1353 await_releases 的函数体只有 `let _ = inner;`；lib.rs:822-833、826 `sched::should_start_write(0, q.puts.len())`、848-859；get.rs:171；put.rs:45、:80、:84 `inner.put_sem.acquire().await`、:117-142（:119 每次尝试重算 call_deadline，:132 503 重试只受 job_deadline 约束）；policies.py:55 `cap_s = min(rp.deadline_cap_ms / 1000.0, 50.0)`；config.py:422-424；deploy/README.md:45；vllm-0.35.0 tiering/base.py:407-426、tiering/manager.py:1296-1300、1316-1321、1344；engine/core.py:1029-1053、1054-1098、2120-2136、2497-2543、2608-2613；v1/core/sched/scheduler.py:3475-3491、3515、3525；offloading/scheduler.py:1453-1471、1700-1726。
- 影响：任一作业剩余寿命超过 drain 窗口时（PUT：存储挂起或网络分区时每键 10–20 s、遇 503 单键约 40 s、存储变慢到 20 MiB PUT 持续 >0.5 s/行；GET：deadline_cap 配到 20 s 以上），reset/sleep/权重更新失败并留下半重置状态；weights_epoch=fenced 的部署（RL 权重更新）每次更新都走这条路径；-O 下为 KV 污染。SA-1 同时是零拷贝改造（1.6）的前提。
- 修复：引擎增加 draining 标志，run_get_job 在每次 fetch_one 前、run_put_job 在每个键 read_slot 前检查，置位后剩余键以失败结束（不中断进行中的拷贝）；drain 等到 active_jobs==0 才返回（可不设上限，或上限覆盖单对象最坏耗时 2×put_timeout + claim/publish 超时，超时只告警）；PUT 作业整体受 job_deadline 约束，put_sem 用 timeout_at 获取，503 重试受 job_deadline 约束；真正维护 inflight_write_bytes 并限制在途作业数（C-12），使 drain 时长有界；await_releases 真正等待；配置校验交叉检查 deadline_cap_ms 与 PUT 作业上界都不超过 drain 可接受的时长。
- 核实依据：F7-03 由核验者确认；F1-07、F2-03、F4-02、F6-02 经辩论，仲裁裁定 PARTIAL（事实成立；后果更正为「调用失败 + 不一致状态」，-O 下为 critical 级）。运行时确认：mocks3 把 PUT 延迟设为 25 s，提交一个 3 键 PUT，再调用真实 vLLM 的 reset_prefix_cache(reset_connector=True)，预期出现 AssertionError；或直接调用 Engine.drain，约 21 s 后返回，poll() 中仍没有该作业的完成记录。

#### SA-2 close()/shutdown 不等在途 I/O，vLLM 随即 munmap 主层区域

- 严重度：medium（F6-03 评审原定 high）
- 台账：F7-08（CONFIRMED）；F6-03（PARTIAL，经辩论）
- 位置：crates/kvs3-engine/src/lib.rs:988-1009、1371-1382；python/kvs3/vllm_tier.py:161-169、351-356；python/kvs3/compat.py:53-55；crates/kvs3-engine/src/slots.rs:24-47、66-93；crates/kvs3-engine/src/get.rs:35-38、154；crates/kvs3-engine/src/put.rs:76-83
- 核实结论：`Engine.close()` 只置位 closed 并调用 `rt.shutdown_background()`（等价于 shutdown_timeout(0)），不等待正在 poll 中同步执行的 write_slot/read_slot（20 MiB 级 memcpy）；`RustFSKVTier.shutdown` 也不先 drain。start_background_init 用临时 memoryview 与临时 `c_char.from_buffer` 取地址，函数返回后不再持有任何 buffer 导出。vLLM 在 `tier.shutdown()` 成功返回后立即 `primary_tier.shutdown()`：先 `_kv_memoryview.release()`，再 `_mmap_region.cleanup()`，最终由 `mmap_obj.close()` 执行 munmap；只有仍存在导出、触发 BufferError 时映射才会保留。vLLM 的设计前提是「只有 tier shutdown 失败时才保留 primary mmap，因为失败的 tier 可能仍在使用它」（manager.py:1405-1425），而 kvs3 的 shutdown 总是「成功」返回、I/O 仍在进行。相关的类型安全问题：SlotRegion 是 Copy、没有生命周期，会被复制出锁后跨 await 使用；start() 不校验区域长度。影响范围只限于进程关闭（tier.shutdown 只在 EngineCore 关闭与初始化失败清理时调用，初始化阶段没有在途作业），原文「服务期间破坏推理输出」不成立。
- 证据：lib.rs:1374-1379 `if inner.closed.swap(true, …) { return; } let rt = self.runtime.lock().unwrap().take(); if let Some(rt) = rt { rt.shutdown_background(); }`；vllm_tier.py:168 `addr = ctypes.addressof(ctypes.c_char.from_buffer(v))`；vllm-0.35.0 tiering/manager.py:241-244、1442-1460；cpu/shared_offload_region.py:516-547（只有 BufferError 时才保留映射）；tiering/spec.py:443-447；offloading/scheduler.py:1761-1762；slots.rs:26 `#[derive(Clone, Copy)]`。
- 影响（泊松近似）：关闭瞬间至少有一个 memcpy 在途的概率——单实例 600 GET/s、每次拷贝 2–8 ms 时约 70–99%；8 个实例平分链路时约 14–45%。结果是 SIGSEGV/SIGBUS（EngineCore 崩溃、core dump、非零退出码，编排器可能据此判定异常并重启），或地址已被复用时的静默内存破坏。直写/直读槽位（1.6）后，访问窗口从一次 memcpy 扩大到整个网络收发，概率更高。close 之后若再调用 drain，被丢弃的任务从不递减 active_jobs，drain 会在已关闭的 runtime 上创建定时器（SA-3）。
- 修复：close() 依次执行：置 closing 并停止派发；在释放 GIL 的情况下等待 active_jobs==0（受作业截止期约束），或至少等待所有槽位访问退出（用 RwLock 或 epoch 计数包住 SlotRegion 的访问，close 时以写锁把区域置为 None）；最后 shutdown_timeout(N)。start() 改为接收 `PyBuffer<u8>`，校验可写、C 连续、长度 ≥ rows×row_bytes，并持有导出直到 close 完成，使异常时 vLLM 走 BufferError 分支保留映射。Python 的 shutdown() 先 drain_jobs() 再 close()。SlotRegion 去掉 Copy 或改为带引用计数的 guard，slot_slice 改为 unsafe 或删除。
- 核实依据：F7-08 由核验者确认；F6-03 经辩论，仲裁裁定 PARTIAL 并下调为 medium。运行时确认：真实 vLLM 0.35.0 + mocks3 持续加载 20 MiB 行时发送 SIGTERM，观察是否出现 SIGSEGV/SIGBUS 或非零退出；或在 ASAN 下 close() 后立即 munmap 测试缓冲区，同时让一个大 GET 正在拷贝。

#### SA-3 FFI 与任务健壮性：锁直接 unwrap、作业任务 detached、完成上报无 RAII

- 严重度：low
- 台账：F6-12（CONFIRMED）
- 位置：crates/kvs3-engine/src/lib.rs:179、834-860、1041-1045、1324-1343、1377
- 核实结论：作业任务 detached，push_completion 与 active_jobs 递减都在 await 之后，没有 RAII 保护；所有锁都直接 unwrap，panic 后锁被毒化，后续 pymethod 抛出 PanicException（BaseException 的子类），绕过 vLLM 的 `except Exception`（core.py:1795-1811 只在 Exception 分支调用 `_send_engine_dead`）；close() 只取走 runtime、保留 rt_handle，之后若 drain 时 active_jobs>0，会在已关闭的 runtime 上使用定时器导致 panic。
- 证据：lib.rs:837-845 `tokio::spawn(async move { let comp = get::run_get_job(...).await; inner2.push_completion(comp); q.active_jobs = q.active_jobs.saturating_sub(1); … })`；lib.rs:1328-1341 drain 中 `handle.block_on` + `tokio::time::timeout`；lib.rs:1377 只 take runtime。
- 影响：一旦发生 panic，相应请求的加载永远等不到结果，主层槽位永久被 pin，has_pending_work 恒为 True，此后每次 drain 都超时（加剧 SA-1）；锁被毒化则 EngineCore 以非常规方式退出。
- 修复：用 RAII guard 在 Drop 时推送失败完成并递减 active_jobs；用 `FutureExt::catch_unwind` 捕获任务内 panic 并转为失败完成；锁改用 parking_lot，或 `unwrap_or_else(PoisonError::into_inner)`；在 pymethod 边界把内部错误转为 RuntimeError；close() 清空 rt_handle，之后的调用直接返回。
- 核实依据：核验者确认。

### 3.4 安全（鉴权、完整性、信任边界）

#### SE-1 kvcat 默认 0.0.0.0 无鉴权，破坏性接口任何人可调用；而一旦开启 auth_token，引擎从不发送 token，整个冷层失效

- 严重度：critical（F5-03）；F6-09、F2-13 为 high，F7-14 为 medium
- 台账：F5-03、F6-09（CONFIRMED）；F2-13（CONFIRMED，经辩论，由 medium 上调为 high）；F7-14（PARTIAL，由 low 上调为 medium）
- 位置：crates/kvs3-kvcat/src/api.rs:21-56、131-141、194-207；crates/kvs3-kvcat/src/config.rs:3-5、55；crates/kvs3-kvcat/src/state.rs:826-839；crates/kvs3-engine/src/kvcat_client.rs:29-50；python/kvs3/config.py:16-21、52-57；deploy/kvcat/kvcat.toml:2、18；docs/config-reference.md:255；crates/kvs3-common/src/proto.rs:8-11、132-137；crates/kvs3-engine/src/lib.rs:404-421
- 核实结论：kvcat 默认监听 0.0.0.0:7070，auth_token 可选且模板未设置，`check_auth` 在没有 token 时放行全部请求；数据面与 admin 路由（retire、epoch/bump、flags）在同一个 router。引擎的 KvcatClient 只发送 content-type，从不发送 Authorization；TierConfig 没有 token 字段（未知键会被拒），运维连配置 token 的途径都没有。
  - 不开鉴权时，任何能访问端口的主机都可以：调用 retire 墓碑整个命名空间（对全部 present_keys 执行 tombstone，60 s 后被 GC 物理删除）；通过 /report 上报 absent 墓碑任意键；通过 flags 关闭实例读写；调用 epoch/bump（fenced 部署中可强制推进/切换 epoch，结合 C-3 让实例读到旧权重的 KV）。
  - 一旦开启 auth_token：register 收到 401 的 ErrorBody（缺少 RegisterResponse 的必填字段 status），解析失败后转走 S3 回退，而实例 IAM 对 _ns/* 只有 GetObject，回退 PUT 得到 403，initial_init 无限退避，冷层永远不就绪；snapshot 同样回退到 S3（桶名写死，I-9）；delta、claim、publish、heartbeat 全部失败，600 s 后 write_auto_stopped，publish 在 pending_publishes 中无限累积，claim 降级为本地判重。
  - 因此鉴权实际上无法开启。部署文档只建议用安全组限制端口（deploy/README.md:38），只能部分缓解。
  - 严重度说明：F5-03 由核验者确认为 critical（批量删除有效缓存 + 安全突破）；F2-13 仲裁定为 high（影响为可用性与缓存批量删除，不泄露数据）；F6-09 注明若 7070 端口能被不可信网络访问应按 critical 处理；F7-14 核验者上调为 medium（docs/config-reference.md:255 把 auth_token 描述为「可选文档/管理 token」，运维为保护 admin 路由开启它就会让整个冷层失效）。
- 证据：kvcat config.rs:3-5 `fn d_listen() -> String { "0.0.0.0:7070".into() }`；api.rs:44-54 `if let Some(tok) = &st.state.cfg.auth_token { let expected = format!("Bearer {tok}"); … if got != Some(expected.as_str()) { return Err(json_error(401, …)) } }`；api.rs:32-34 admin 路由与数据面同一 router；kvcat_client.rs:36-43 只插入 content-type；rg `Bearer` 全仓只命中 python/kvs3/tools/warmup.py:34；state.rs:831-838 retire 逐个 tombstone；proto.rs:132-137；lib.rs:420 解析失败走 S3 回退；instance-policy.json:14-22；docs/install-deploy.md:299 测试环境 kvcat 绑定在 0.0.0.0:17070。
- 影响：一次未认证请求即可在约 65 s 内删除整个命名空间（例如 620 万对象、约 104 TB 逻辑数据，写入成本与 DWPD 预算全部作废），或关闭全部实例读写；fenced 部署中可强制推进/切换 epoch。反过来，为了安全配置 auth_token，冷层会整体不可用。
- 修复：TierConfig 增加 catalog_token_file（或环境变量，与 credentials_file 一样校验 0600），KvcatClient 每个请求发送 `Authorization: Bearer`；kvcat 未配置 token 时拒绝启动（除非显式 insecure=true）；admin 路由使用独立的管理凭据或 mTLS；默认绑定内网地址；token 比较改为常量时间；report/publish/register 校验实例身份与 ns 归属，/report 中的 absent/corrupt 按实例限速并复核（与 C-1 合并）。
- 核实依据：F5-03、F6-09 由核验者确认；F2-13 经辩论由仲裁确认；F7-14 由核验者裁定 PARTIAL。

#### SE-2 未部署网关时，任意客户端可自设 kvs3.class / persist / max_offload_tokens

- 严重度：medium
- 台账：F6-M-02（CONFIRMED，核验者新发现，经辩论）
- 位置：python/kvs3/request_state.py:35-54、66-76；python/kvs3/vllm_tier.py:174-184；python/kvs3/policies.py:224-233；crates/kvs3-kvcat/src/state.rs:46-52；crates/kvs3-kvcat/src/gc.rs:105-122；python/kvs3/gateway/plugin.py:20-36
- 核实结论：kvs3 层直接信任客户端传入的写入提示：`ReqState.parse` 读取 `ctx.kv_transfer_params['kvs3']` 中的 class、tenant、persist 以及顶层 max_offload_tokens，只校验类型与枚举取值，仓库中没有签名校验或信任开关。vLLM 0.35.0 允许客户端在请求体中直接提交 kv_transfer_params（ChatCompletionRequest 字段在 chat_completion/protocol.py:551-554，CompletionRequest 在 completion/protocol.py:255），经 extra_args 透传（chat :814-817、completion :408-410），由 v1/request.py:126-128 取出，再由 `_create_req_context` 原样放入 ReqContext（offloading/scheduler.py:160-172）。剥离这些客户端字段的只有 gateway/plugin.py:25-27，而 docs/ 与 deploy/ 中没有任何网关部署说明（README.md:30 只提了一句）。因此按文档部署时，任何客户端都可以设 class='shared'（L2 直接放行，跳过 second_hit 与 frontier 检查）、persist=true（改用 REQUEST_LEVEL，连前缀命中的块一并卸载）；这些对象以 shared 类别发布，而 GC 按 Auto→Session→Shared 的顺序淘汰，shared 排在最后。缺少网关按租户注入的 cache_salt 时，跨租户相同前缀的复用（时延侧信道）会被 kvs3 扩展到整个舰队并长期保留。
- 证据：request_state.py:36 `raw = params.get('kvs3')`、:45-54、:69-72；vllm_tier.py:180 persist → OffloadPolicy.REQUEST_LEVEL；policies.py:232-233 shared/session 直接返回 True；kvcat state.rs:46-52 order 为 Auto 0、Session 1、Shared 2，gc.rs:113-117 按 (order, t_access) 取最小者淘汰。
- 影响：多租户场景下，单个客户端用唯一前缀的请求（长度不小于 min_store_prompt_tokens）就能占满本实例的写预算（至多 125 MB/s，约 10.8 TB/天）并消耗舰队 DWPD 预算；越过 HW 后 GC 先淘汰其他租户的 auto/session 对象，客户端写入的 shared 垃圾留到最后。
- 修复：层侧默认不信任客户端提示——只接受网关用共享密钥做过 HMAC 签名的 kvs3 字段，或增加默认 false 的 trust_client_hints；对 class=shared 与 persist 按租户设配额；把网关列为多租户部署的必选组件并写入 install-deploy；在 lint/configure 中检查多租户配置是否部署了网关。
- 核实依据：经辩论由仲裁确认（多租户且未部署网关时触发，属资源滥用与侧信道）。运行时确认：直接调用 vLLM 的 /v1/chat/completions，携带 `kv_transfer_params={'kvs3':{'class':'shared','persist':true}}`，观察 store_admission_total 中 L2 是否放行，以及 kvcat 中该对象的 class 是否为 shared。

#### SE-3 数据面完整性与机密性薄弱

- 严重度：medium
- 台账：F5-16（CONFIRMED）；F6-10（PARTIAL，经辩论；第 (1) 项 https 见 I-7）
- 位置：crates/kvs3-common/src/xxh3.rs:15-26；crates/kvs3-engine/src/verify.rs:54-60、74-88；crates/kvs3-engine/src/put.rs:92-109；crates/kvs3-common/src/s3/http1.rs:189-196、253-291、374-394；crates/kvs3-engine/src/lib.rs:947；deploy/iam/instance-policy.json:5-12
- 核实结论：
  - 签名使用 UNSIGNED-PAYLOAD，请求体不受签名保护；只支持明文 HTTP。
  - kv-mac 只有设置环境变量 KVS3_MAC_KEY 才启用，docs/ 与 deploy/ 中都没有提及（只在 dev-docs 出现，T4.5 的「kv-mac 启用文档」未交付）；未设置时 verify 接受没有 MAC 的对象。MAC 只覆盖 ns‖key‖xxh3，对象体只通过 64 位非密码学的 xxh3 间接绑定，且字段直接拼接、无长度前缀。
  - 实例策略对 `arn:aws:s3:::kv-*/kv/*` 授予 PutObject，任一实例的凭据都能写所有模型桶。
  - GET 先按服务端给出的 Content-Length 把整个 body 读入内存，之后 verify_get 才比较长度（另见附录 A 的 F5-M-7）。
- 证据：xxh3.rs:21-24 `h.update(ns_id.as_bytes()); h.update(key_id.as_bytes()); h.update(xxh3.as_bytes());`；verify.rs:74-82 以 body 的 xxh3 作为 MAC 输入，:83-88 无 key 时放行；http1.rs:376-379 UNSIGNED-PAYLOAD；lib.rs:947 `std::env::var("KVS3_MAC_KEY").ok()`；instance-policy.json:5-12；http1.rs:265-290 读满 expected，verify.rs:54-60 之后才比对。
- 影响：多租户场景下 KV 数据可被嗅探；写凭据泄露或网络被劫持时，攻击者可以在不触发任何校验失败的情况下污染全舰队的推理输出（MAC 默认关闭时只需写入自洽的 xxh3；开启时需构造 xxh3 的第二原像或碰撞，xxh3 不提供密码学保证）；放置一个 Content-Length 为数 GB 的对象，每个读到它的 EngineCore 会在 get_timeout（5 s）内读入数 GB（32 路并发合计受链路限制，约 ≤57 GB），存在 OOM 风险。
- 修复：对 body 计算 SHA-256/BLAKE3 作为签名的 payload hash，或填入 x-amz-checksum；MAC 改为对整个 body 做 keyed-BLAKE3（约 3–6 GB/s/核，10 GB/s 读需约 2–4 核，可只在多租户或写入方不可信时启用），字段用长度前缀拼接；多租户部署强制开启 MAC，密钥从权限 0600 的文件读取，并写入用户文档；IAM 按实例只授权其自己的桶；读完响应头即校验 Content-Length==row_bytes，不符就断开（1.6 的方案已包含）；支持 HTTPS（I-7）。
- 核实依据：F5-16 由核验者确认；F6-10 经辩论，仲裁裁定 PARTIAL。

#### SE-4 构造的对象键使 kvcat 在启动对账时 panic，systemd 下崩溃循环

- 严重度：medium
- 台账：F6-11（CONFIRMED）
- 位置：crates/kvs3-common/src/key.rs:102-116；crates/kvs3-kvcat/src/reconcile.rs:24-27、210-238；crates/kvs3-kvcat/src/main.rs:97-98；deploy/kvcat/kvcat.service:9；deploy/iam/instance-policy.json:5-12
- 核实结论：键 `kv/x/ab/cd/ab-g0.kv` 能通过校验，解析得到 1 字节哈希，hex_hash='ab'；parts[2]=='ab' 之后继续求值 `&hex_hash[2..4]`，切片越界 panic。kvcat 启动时 reconcile 中的 discover_namespaces 是在 `block_on(async_main)` 中直接 await 的（main.rs:98，没有放进 spawn），panic 会让进程退出，`Restart=always` 导致崩溃循环；构造键出现在运行期时，每小时的 reconcile 任务（在 spawn 中）会静默死掉。
- 证据：key.rs:111-112 `let hex_hash = hex::encode(&ok.block_hash); if parts[2] != &hex_hash[0..2] || parts[3] != &hex_hash[2..4]`；reconcile.rs:225-226 `if let Ok((ns, _, _)) = parse_object_key(&e.key)`；kvcat.service:9 `Restart=always`；instance-policy.json:5-12 实例可写 kv-*/kv/*。
- 影响：任何持有实例凭据的人（或任何一次程序缺陷）写入这样一个对象，就能让共享目录服务永久不可用：新实例的注册回退被 IAM 拒绝，永远不就绪；运行中的实例 10 min 后自动停写；GC 与 reconcile 全部停止。
- 修复：parse_object_key 在切片前检查 `hex_hash.len() >= 4`（或改用 `get(0..2)`/`get(2..4)`），不满足返回 Err；reconcile 与 discover 对单个键的错误只记日志并跳过；对 kvcat 中所有来自外部数据的解析做 fuzz（ci 中提到的 cargo fuzz 目标实际并不存在，见 BD-1）。
- 核实依据：核验者确认。

#### SE-5 公开文档泄露内网信息；脚本带默认管理员口令；Credentials 派生 Debug

- 严重度：low
- 台账：F6-17（CONFIRMED）
- 位置：docs/install-deploy.md:27-28、297-305、387；README.md:17；.gitignore:13；deploy/rustfs/bucket-init.sh:5-6；crates/kvs3-common/src/s3/sigv4.rs:8-13；crates/kvs3-engine/src/lib.rs:336-342；python/kvs3/_native.abi3.so
- 核实结论：仓库中未发现真实 AK/SK。公开文档包含内网 IP、主机名、端口与凭据文件路径；README 指向一份被 gitignore 的凭据文档（dev-docs 中不存在该文件）；bucket-init.sh 带默认管理员口令 admin/admin-secret；Credentials 与 CredFile 派生 Debug，可能在日志中打印 secret；提交的 .so 暴露开发者路径。
- 证据：install-deploy.md:27 `http://172.16.29.245:9000`、:299-301 实例内网地址与主机名；bucket-init.sh:5-6 `ADMIN_AK="${RUSTFS_ADMIN_AK:-admin}"`、`ADMIN_SK="${RUSTFS_ADMIN_SK:-admin-secret}"`；sigv4.rs:8 `#[derive(Debug, Clone, PartialEq, Eq)] pub struct Credentials`；lib.rs:336-342。
- 影响：为攻击者提供内网侦察信息；默认口令助长弱凭据；潜在的日志泄密。
- 修复：文档中改用占位符，环境映射移到私有文档；README 删除对凭据文档的描述；脚本在缺少口令时报错退出；为 Credentials 手写 Debug 实现隐藏 secret；从仓库删除提交的二进制（BD-1）。
- 核实依据：核验者确认。

### 3.5 结构与资源管理

#### ST-1 引擎侧控制状态无界增长：presence 的 adds/removes/own_writes 只在重载快照时裁剪，frontier_counts 从不清理

- 严重度：high（F2-06）；F3-10、F5-M-2、F6-06 为 medium
- 台账：F2-06、F3-10（CONFIRMED）；F5-M-2（PARTIAL，核验者新发现，经辩论）；F6-06（PARTIAL，经辩论；本条取其 frontier_counts 与 adds/removes 部分，pending_publishes 部分见 C-8）
- 位置：crates/kvs3-engine/src/presence.rs:30-59；crates/kvs3-engine/src/lib.rs:113、182-192、570-590、740-745；crates/kvs3-kvcat/src/state.rs:179-197
- 核实结论：
  - presence 的 adds/removes 只在 apply_snapshot 中按 seq 裁剪（apply_add/apply_remove 只在两个集合之间搬移键，从不删除）；own_writes 只在 apply_snapshot 与 apply_remove 中清理；apply_snapshot 只在 initial_init、delta 收到 410、fenced epoch 变化三处调用，没有周期性重拉，也没有按条数阈值触发。所以两次快照重载之间，|adds|+|removes| 等于这段时间内出现过的不同键数，单调增长。
  - frontier_counts 只 insert、从不删除，计数也不衰减（kvcat 侧按 6 h TTL 裁剪，两边语义不一致）。
  - 量化（F5-M-2 仲裁修正）：首次填满缓存期间只增不减（舰队写速率受 kvcat W_avg≈1 GB/s 限制，填满约 104 TB 约需 29 h），增长峰值约等于目录规模——20 MiB 行约 5.0M 条、16 MiB 行约 6.2M 条，每条约 135 B，即每个 EngineCore 约 0.67–0.84 GB。此后能否被裁剪取决于是否出现 410（两次 delta 轮询之间追加超过 1,200 条才会触发，可能来源是 GC purge 在一次写锁内追加 1,000 条）；若一直不出现 410，舰队以 W_avg 满速写入时每天最多再增加约 4–5M 条、0.55–0.7 GB。F2-06 原估「每天 1.1–3.4 GB」与 F5-M-2 原估「0.5–1.9 GB/天」都是按 50–150 PUT/s 推算的上界。
  - std HashMap 翻倍扩容时，delta_loop 在持 presence 写锁下 rehash 全部条目（F2-06 估约 7.3M 条时 0.7–1.1 s，F3-10 估 0.3–0.45 s），期间调度线程的每次 lookup（持 GIL）同步阻塞；真正触发重载时，apply_snapshot 在写锁内 retain 并释放数百万个 String，约 0.1–0.3 s，同样造成一次调度停顿。
  - frontier_counts 每条约 113–150 B：单实例 10 req/s 且前缀各不相同时约 0.1 GB/天，50 req/s 约 0.5 GB/天，连续运行 30 天累计 3–15 GB。
- 证据：presence.rs:34-37 是 adds/removes/own_writes 唯一的裁剪点（apply_snapshot 内的 retain）；apply_snapshot 只被 lib.rs:497、585-586、662-663 调用；lib.rs:572-578 delta 路径逐条 apply_add/apply_remove（presence.rs:41-55 各自 `key.to_string()` 后插入）；lib.rs:742-744 `ctrl.frontier_counts.insert(c.key, c.count)`，rg 显示 frontier_counts 只出现在 lib.rs:113、132、743、1275，没有 remove/retain/clear；kvcat state.rs:650-652 kvcat 侧 6 h 裁剪。
- 影响：EngineCore 进程内存持续上涨到 GB 级；扩容 rehash 与快照重载时调度线程停顿 0.1–1 s；add_count/remove_count 只在测试中使用，没有指标或告警。
- 修复：定期（每 5–30 min，或 |adds|+|removes| 超阈值时）重拉快照，或在本地把 adds 折叠进重建的过滤器，在锁外构建新的 Presence 后整体替换；或在 delta 响应中携带快照基准 seq，让客户端裁剪不大于该值的条目；键改用 36 B 二进制或 128 位指纹 + ahash/FxHash 代替 67 B 十六进制 String；frontier_counts 改为带 TTL（与 FRONTIER_TTL_MS 对齐）或有容量上限的 LRU；在 stats() 中导出各表大小。
- 核实依据：F2-06、F3-10 由核验者确认；F5-M-2、F6-06 经辩论，仲裁裁定 PARTIAL（量级修正）。

#### ST-2 kvcat 状态无界增长：claims 永不删除且被持久化，child_count、instances 不回收

- 严重度：high（F5-08）；F2-11、F3-15 为 medium
- 台账：F5-08（CONFIRMED）；F2-11、F3-15（CONFIRMED，本条取其 claims/child_count 部分，锁粒度部分见 EF-9）
- 位置：crates/kvs3-kvcat/src/state.rs:87-104、239-288、509、555-597、740-743；crates/kvs3-kvcat/src/snapshot.rs:34-57、126-139；crates/kvs3-engine/src/put.rs:27-41
- 核实结论：claims 只增不删：claim() 对每个 granted 键 insert，kvcat 代码中没有任何 `claims.remove/retain/clear`，publish 成功后不删除，过期后条目也不删除（只允许被覆盖）；引擎会对作业中所有键发起 claim（包括无效键的占位名 `__invalid_i`）。child_count 递减到 0 后不删除，purge 也不处理。instances 表只 insert（or_insert_with），没有剔除；而 v0.35 下 instance_id 每次重启都变（I-5），实例表随重启次数增长，heartbeat 又在 instances 写锁内遍历全部条目，拉长 C-5 的死锁窗口。snapshot_build_seconds 指标是一个只 push 的 Vec。claims、child_count、frontier 都参与 NsState 序列化，每 5 min 被深拷贝、JSON 序列化并 zstd 压缩后持久化，重启时重新加载——泄漏在重启后依然保留。
- 证据：state.rs:585-591 `st.claims.insert(key.clone(), Claim { owner: …, exp_ms: now_ms + ttl_ms })`；rg `claims\.(remove|retain|clear|drain)` 无结果；state.rs:272、278、282 `*self.child_count.entry(parent.clone()).or_insert(0) += 1`，tombstone（:219-224）只递减，purge（:230-237）不处理；state.rs:741-743 `inst_map.entry(id.to_string()).or_insert_with(..)`；state.rs:509 `snapshot_build_seconds.lock().unwrap().push(dt)`；state.rs:89-92 claims/child_count/frontier 参与 Serialize；snapshot.rs:36-43、126-139；put.rs:30 `format!("__invalid_{i}")`。
- 影响：claims 每个实际 PUT 的键一条，约 176–200 B：舰队 50–150 PUT/s 时每天新增 430 万–1300 万条，内存每天增长约 0.8–2.6 GB；child_count 同一量级，每天另增约 0.5–1.5 GB；持久化 JSON 每天增长约 0.4–1.3 GB（压缩前），每 5 min 的深拷贝与序列化耗时线性变长，加剧 EF-8、EF-9 的停顿。kvcat 部署在存储服务器上，数周内会挤占 RustFS 内存或导致 OOM，且重启无法恢复（数据会被重新加载）。
- 修复：publish 成功或 claim 过期时删除 claim，并在 GC tick 中清扫过期 claim；claims 不持久化（TTL 只有 60 s，重启后全部失效即可）；child_count 降到 0 时 remove，purge 一个对象时删除以它为父键的计数；实例连续若干心跳周期未上报即剔除；指标改为计数器或直方图桶。
- 核实依据：核验者确认。

#### ST-3 配置/文档漂移，死代码被 crate 级 allow(dead_code) 掩盖

- 严重度：low
- 台账：F6-15（PARTIAL）
- 位置：crates/kvs3-engine/src/lib.rs:1、377-380、804-866、1223-1226；crates/kvs3-kvcat/src/main.rs:1；python/kvs3/config.py:149、190；crates/kvs3-common/src/s3/http1.rs:51-55、347-348；crates/kvs3-engine/src/config.rs:30、63；crates/kvs3-kvcat/src/config.rs:46；crates/kvs3-engine/src/rdma.rs:1-19；crates/kvs3-engine/src/sched.rs:9-18；crates/kvs3-common/src/s3/memory.rs；crates/kvs3-common/src/s3/sigv4_verify.rs:1-3；docs/architecture.md:10-12；docs/config-reference.md:104
- 核实结论：成立的部分——io.connections 与 prefix_closed 无人读取（prefix_closed 只在 config.rs:63 与 config.py 中解析和序列化）；kvcat-meta 桶名写死（I-9）；RdmaState、pick_next_read、released、await_releases 是死代码，被 crate 级 `#![allow(dead_code)]` 掩盖；dispatcher 立即 spawn 所有作业，SRPT 只影响微秒级的 spawn 顺序（EF-2）。不成立的部分——MemoryStore 并没有进入生产 cdylib（提交的 .so 中 MemoryStore 出现 0 次）；但 kvs3-common 中 MemoryStore、sigv4 校验与生产代码混放的模块组织问题仍然存在。
- 证据：rg `connections` 只命中 engine config.rs:30；http1.rs:52-54 `Self::new(8)`、:348 `HttpClient::default()`；lib.rs:377-380；rdma.rs、sched.rs:9-18 只被测试引用；lib.rs:158 released 只在 :1224-1225 被 drain；lib.rs:1 与 kvcat main.rs:1 `#![allow(dead_code)]`；`grep -a -c MemoryStore python/kvs3/_native.abi3.so` 结果为 0。
- 影响：运维按文档调整 connections、prefix_closed、kvcat_meta_bucket，要么无效要么静默失败；SRPT 不生效，与 TTFT 优化目标不符；死代码加 allow(dead_code) 降低可维护性，C-12 这种「字段从不更新」的问题也因此没有被编译器发现。
- 修复：删除或真正实现无效配置（connections 用于连接池上限；prefix_closed 作为 L3 开关；meta 桶由 kvcat 下发或通过配置传入）；移除 crate 级 allow(dead_code)；dispatcher 增加活跃作业上限（EF-2）；把 MemoryStore 与 sigv4 校验移到 feature 或独立的 test-support crate；把 lib.rs 拆分为 ffi.rs、loops.rs、init.rs。
- 核实依据：核验者裁定 PARTIAL。

#### ST-4 RDMA 路径只是未被引用的占位代码

- 严重度：low
- 台账：F1-16（CONFIRMED）
- 位置：crates/kvs3-engine/src/rdma.rs:1-19；crates/kvs3-engine/src/lib.rs:1、1348-1353；crates/kvs3-engine/src/get.rs:193；python/kvs3/vllm_tier.py:263-269、286
- 核实结论：rdma.rs 只定义了 RdmaState 与 release_token_for，全仓没有引用；GET 只有 TCP 一条路径；release_token 恒为 0；await_releases 是空实现。RDMA 在设计中本就属于 P3，所以这是文档与标注问题。将来加入 RDMA 或 io_uring 时必须按 1.6 使用 deferred_release，而当前 drain/close 不具备相应的等待语义（SA-1、SA-2）；另外 RustFS 的 RDMA 回复 Content-Length 为 0，而 verify_get 要求 Content-Length==row_bytes，接入 RDMA 时须改用 x-amz-rdma-bytes-transferred 与 kv-len 校验（FACTS.md 事实 6）。
- 证据：rdma.rs:1-19；get.rs:193 `release_token: 0`；lib.rs:1 `#![allow(dead_code)]`；lib.rs:1348-1353 函数体只有 `let _ = inner;`；vllm_tier.py:264-266 token 为 0 时返回 None。
- 修复：在文档中明确标注 RDMA 未实现；移除 dead_code 豁免以暴露未用代码；RDMA 落地时，release token 与 drain/close 的等待逻辑一并实现。
- 核实依据：核验者确认。

### 3.6 构建

#### BD-1 仓库提交了预编译 `_native.abi3.so` 且测试加载的就是它；CI 未接入；Python 版本要求不一致

- 严重度：medium
- 台账：F6-13（CONFIRMED）
- 位置：python/kvs3/_native.abi3.so；tests/conftest.py:9-13；.gitignore:1-13；.dockerignore:1-18；ci/pipeline.yml:1-44；pyproject.toml:9；Cargo.toml:38、41-43；deploy/docker/build-image.sh:176-178；deploy/docker/scripts/verify_wheel.py:18
- 核实结论：仓库提交了未 strip 的 `_native.abi3.so`（2,759,216 B，内含 /home/alex/.cargo 路径），测试通过 sys.path 优先加载它，.gitignore 不含 *.so 与 dist/；ci/pipeline.yml 没有接入任何 CI（仓库中没有 .github 或 .gitlab-ci.yml），引用的 tests/mocks3 测试、tests/perf、fuzz 目标都不存在，dist/*.whl 路径不对，末尾还有 `|| true`；requires-python>=3.10 与 abi3-py312 不一致（verify_wheel.py:18 强制 cp312-abi3），vLLM 0.35.0 支持的 3.11 环境无法安装；release profile 为 opt-level=2、lto=false（BD-2）；Docker 构建通过 tar 把 python/（连同该 .so）打进构建上下文，.dockerignore 对这个暂存上下文不起作用，maturin 是否会把它打进 wheel 仍需确认。
- 证据：`file` 输出「ELF 64-bit LSB shared object, x86-64 … not stripped」；二进制中可 grep 到 /home/alex/.cargo/registry/…/pyo3-0.23.5；conftest.py:10-13 `sys.path.insert(0, …ROOT/'python'…)`；pipeline.yml:17 `pytest tests/mocks3`、:18 `pip install dist/*.whl`、:25 `cargo fuzz run slots`、:27 `pytest tests/perf`、:44 `|| true`；pyproject.toml:9 `requires-python = '>=3.10'`；Cargo.toml:38 `features = ['abi3-py312']`；vLLM 0.35.0 pyproject.toml:34 `requires-python = '>=3.11,<3.15'`。
- 影响：测试通过并不代表当前 Rust 源码正确——例如修复本报告的问题后如果不重新构建，Python 测试跑的仍是旧二进制；来源无法验证的二进制进入了仓库并可能进入镜像，构成供应链风险；文档声称的 CI 门禁（100% 覆盖率、fuzz、soak）实际上没有执行。
- 修复：从仓库删除该二进制，并在 .gitignore 与 .dockerignore 中忽略 *.so 与 dist/；测试改为从已安装的 wheel 导入，会话开始时断言 `_native.__file__` 与构建 ID；接入真实 CI，删除或补齐不存在的目标；requires-python 改为 '>=3.12'，或把 abi3 降到 py311 并确认与 vLLM 支持范围一致。
- 核实依据：核验者确认。

#### BD-2 release 构建 opt-level=2、无 LTO、无 target-cpu；SigV4 每请求重新派生签名密钥

- 严重度：low
- 台账：F3-18（CONFIRMED）
- 位置：Cargo.toml:41-43；crates/kvs3-common/src/xxh3.rs:2-9；crates/kvs3-engine/src/verify.rs:74；crates/kvs3-engine/src/put.rs:92；crates/kvs3-common/src/s3/sigv4.rs:188-193、220-257；crates/kvs3-common/src/s3/http1.rs:362-396；deploy/docker/Dockerfile:52
- 核实结论：release 构建 opt-level=2、lto=false，没有 codegen-units=1，也没有 target-cpu：xxh3 走 SSE2，且没有与接收重叠（ZC-4）；SigV4 每请求做 4 次 HMAC 重新派生 signing key（每请求约 5–10 µs，原估 10–20 µs 偏高）；没有评估 jemalloc/mimalloc。
- 证据：Cargo.toml:42-43；Dockerfile:52 `maturin build --release`，无 RUSTFLAGS；Cargo.lock 中 xxhash-rust 0.8.21，其 src/xxh3.rs:16-31 按编译期 target_feature 选实现；sigv4.rs:188-193；http1.rs:383 每请求 `amz_date_now()`。
- 影响：xxh3（SSE2）约 0.7–1.4 ms/20 MiB（线速 0.4–0.8 核），AVX2 对缓存内数据约快 1.5–2 倍；SigV4 在 700 req/s 时约 ≤1% 核；opt-level=3 + LTO + codegen-units=1 通常再得 5–15%（需基准确认）。整体影响低。
- 修复：profile.release 设 opt-level=3、lto="fat"、codegen-units=1；按部署 CPU 设 `RUSTFLAGS=-C target-cpu=x86-64-v3`（或改用运行时分派的哈希实现）；流式 xxh3 与 recv 重叠（1.6）；按 (date, region, service) 缓存 signing key 并复用头部缓冲；评估 jemalloc/mimalloc。
- 核实依据：核验者确认。

### 3.7 测试

#### TS-1 tests/mock_vllm 与真实 vLLM 的签名/行为差异使多个集成缺陷在测试中全部通过

- 严重度：medium
- 台账：F4-13（CONFIRMED）
- 位置：tests/mock_vllm/vllm/v1/kv_offload/tiering/base.py:73-88、110-159；tests/mock_vllm/vllm/v1/kv_offload/file_mapper.py:11-25；tests/mock_vllm/vllm/v1/kv_connector/v1/offloading_connector.py:1-10；tests/mock_vllm/vllm/v1/core/kv_cache_utils.py:1；tests/support/harness.py:185-211；tests/contract/test_contract_mock.py:46-48、256-266；tests/unit/test_compat.py:29-47；tests/conftest.py:186-199
- 核实结论：mock 与真实 vLLM 在以下方面不一致，使 I-1～I-6、SA-1 等问题在 CI 中不可见：spec 属性（mock spec 注入 tokens_per_chunk、tp_size、mla_single_copy、instance_id、backpressure，真实 OffloadingSpec 没有）；模块路径（mock 在错误路径 vllm/v1/kv_connector 下提供 OffloadingConnector，且可无参构造）；SecondaryTierManager 签名（mock 没有 start_background_init，接受 parent_ctx 与 **kwargs，block_size_bytes 取自 spec，真实为 `primary_kv_view.strides[0]`）；ReqContext 的 slots/property 语义（真实为 `@dataclass(slots=True)`、num_prompt_tokens 是 property、没有 max_load_tokens）；JobResult 时钟域（test_compat 只校验 finished_at 透传）；drain 与 reset 断言（FakeEngine 的 drain/await_releases/close 只计数，契约测试只断言 drain 被调用过）；背压 detector 的公开属性名；NONE_HASH（mock 为全零常量）。位置小修正：MockManager.lookup_prefix 位于 tests/support/harness.py:185-211，原文给出的 :136-160 是 tier_kwargs/make_real_tier。
- 证据：真实对照 vllm-0.35.0 kv_offload/base.py:98-152、809-840，file_mapper.py:76-116，offloading/scheduler.py:131-157，tiering/base.py:209-237，tiering/manager.py:1316-1324，backpressure.py:296-320。
- 影响：CI 全绿，但在真实 vLLM 下：连接器无法导入、main 上 tier 不启动、main 背压几乎全丢、spec 属性全部回落、reset_cache 可能失败——都无法在测试阶段发现。
- 修复：增加针对真实 vllm==0.35.0（及 main 快照）wheel 的契约测试：用 build_offloading_config 构造真实 TieringOffloadingSpec，经 SecondaryTierFactory.create_secondary_tier 实例化 tier，驱动真实 TieringOffloadingManager 的 lookup/on_schedule_end/reset_cache；mock 至少与真实签名、slots 语义和模块路径保持一致。
- 核实依据：核验者确认。

#### TS-2 关闭、重置、熔断恢复与墓碑副作用从未用真实 vLLM 管理器和真实行大小测试过

- 严重度：medium
- 台账：F6-14（CONFIRMED）
- 位置：tests/mock_vllm/vllm/v1/kv_offload/tiering/base.py:110-159；tests/conftest.py:20-21、89-212；tests/support/harness.py:185-241；tests/engine/test_engine.py:336-350；deploy/README.md:42-45；docs/install-deploy.md:297-312
- 核实结论：conftest.py:20 `ROW_BYTES = 64`；drain 测试只用 150/200 ms 超时；mock 中没有 TieringOffloadingManager 与 reset_cache；mock spec 注入了真实 OffloadingSpec 没有的字段；作者 benchmark 覆盖了 deadline_floor_ms=30000、deadline_cap_ms=50000、ttft_budget_s=60、breaker.p99_s=120 等生产默认值之外的参数；e2e 链路实测约 5–6 MiB/s，只用于功能验证。
- 影响：SA-1、SA-2、C-1、C-6、EF-13、SE-4 这类生命周期与集成缺陷在现有测试矩阵下都暴露不出来；生产默认参数（截止期 0.3–20 s、熔断 p99 2 s）从未与真实 vLLM 一起验证过。
- 修复：增加 CPU-only 的真实 vLLM 0.35.0（及 main nightly）契约作业：用真实 TieringOffloadingManager 驱动 RustFSKVTier，配合 mocks3 与 kvcat，覆盖 reset_cache 时有在途作业、负载下 shutdown、熔断跳闸与恢复、截止期部分成功后断言 kvcat 中没有墓碑、16–20 MiB 行的 soak 并监控 RSS。
- 核实依据：核验者确认。

#### TS-3 mocks3 与 RustFS 1.1.0 存在多处行为差异

- 严重度：low
- 台账：F5-17（CONFIRMED）
- 位置：crates/kvs3-mocks3/src/api.rs:123-150、229-231、435-481；crates/kvs3-common/src/s3/sigv4_verify.rs:1-3；crates/kvs3-mocks3/src/rustfs_rules.rs:93-100；tests/engine/test_engine.py:169-198；deploy/README.md:42；tests/env/tier2_check.py:22-50
- 核实结论：mocks3 用与客户端相同的 sigv4 实现验签（sigv4_verify.rs 只是 re-export），发现不了签名实现错误；DeleteObjects 只检查 checksum 头是否存在、只生成 Deleted 条目（没有逐键 Error）；不可读对象返回 503 SlowDown（RustFS 为 SlowDownRead）；缺失桶返回 NoSuchKey；不加载 deploy/iam 策略；引擎测试只断言 is_absent，不断言 kvcat 侧后果；真实环境测试用的是 RustFS 1.0.7（deploy/README.md:42），不是 1.1.0。
- 影响：测试通过不代表与 RustFS 1.1.0 兼容；C-1、C-6、C-7、I-8 等在现有测试矩阵下都无法暴露。
- 修复：mock 改用独立实现验签（aws-sigv4 或 s3s 的验证器）；DeleteObjects 支持注入逐键 Error；mocks3 加载 deploy/iam 策略；增加 SlowDownRead、空闲关闭、并发写导致不可读等故障注入；在 RustFS 1.1.0（lockless 配置）上运行合约测试，并断言 kvcat 侧的后果（墓碑与删除）。
- 核实依据：核验者确认。

### 3.8 文档

台账中没有单列「文档」类条目；以下是上文已验证问题中与文档相关的部分，汇总以便修订设计与运维文档（不构成新的问题）：

- **设计文档自相矛盾或与 vLLM 契约冲突**：失败键上报规则（C-1：FINAL_PLAN:333-334、540-541 与 dev-plan:880、1350 对比 dev-plan:683、694-695、FINAL_PLAN:798-799）；L5 令牌桶规则与 32K frontier 窗口目标（EF-6：dev-plan:803、931 对比 FINAL_PLAN:612）；drain「受超时约束」与 vLLM drain 契约（SA-1：FINAL_PLAN:128、813）；「本方案不改写已有键，因此无害」（I-8：FINAL_PLAN:666）；Q_max 定义缺少不低于一行的下限（EF-4：dev-plan:799-802）。
- **实现偏离设计**：GET 直写槽位与流式 xxh3（ZC-1）；先报 Completion 再异步 publish（EF-12）；FFI 零拷贝接口（ZC-7）；io.cpu_list 绑核对象（EF-13）；v1 对滑窗/混合模型旁路（C-14）；epoch 在后台初始化时从 kvcat 取得、只有栅栏态实例才采纳新 epoch（C-3）。
- **运维与配置文档与代码不符**：runbook RB-1 依赖的半开探针永不成功（C-6）；实例级 flags 开关无法定位实例（I-5）；docs/model-adaptation.md:75 声称 tp_size 等由 vLLM 注入（I-4）；docs/config-reference.md:145 的 L5「全局在途写字节上限」不生效（C-12），:255 的 auth_token「可选」实际无法开启（SE-1）；io.connections、prefix_closed、kvcat_meta_bucket 文档化但无效（EF-14、ST-3、I-9）；kv-mac 的启用方式没有写入用户文档（SE-3）；网关在 docs/ 中完全没有提及（C-17、SE-2）；RDMA 未标注未实现（ST-4）；公开文档包含内网信息（SE-5）。

---

## 四、需运行时测量确认

台账中没有状态为 UNVERIFIABLE 的条目。下表列出已确认问题中「机制已静态确认、但量级或触发频率只能在运行时确认」的部分，测量方法均取自核验与仲裁记录。附录 E 的待实测事实（第 3、9 项等）及其测量方法见 FACTS.md。

| # | 关联问题 | 需确认的内容 | 测量方法 | 预期/判定 |
|---|---|---|---|---|
| 1 | ZC-1～ZC-4 | GET 数据面每对象 CPU、缺页与内存带宽 | 单实例线速 GET 压测；`perf record -g` 采样 kvs3-io 线程中 memcpy、xxh3、缺页处理占比；`perf stat -e page-faults -p <pid>`；`strace -f -c -e trace=read,mmap,munmap,mremap` 按对象数折算；tokio-console 观察约 4 ms 的长 poll | 改造前每对象用户态 CPU 约 8.7–15 ms、约 5,120 次缺页；改造后约 1 ms |
| 2 | ZC-2 | body 扩容走 arena memcpy 还是 mremap | 同上，另用 ltrace 或 perf probe 跟踪 glibc realloc，对比 PUT 运行前后 | 确认是否出现额外 0.9–1.8 份拷贝 |
| 3 | EF-3 | 单作业吞吐上限 | FACTS.md 事实 4 的引擎微基准（4 个 512 键作业、io.threads=10、max_inflight_reads=32，吞吐 = ΣCompletion.bytes / 墙钟时间） | 静态估算单作业 1.8–3.0 GB/s |
| 4 | ZC-7 | PyO3 逐字节提取等 FFI 转换耗时 | 对 2048 键的 submit_get、contiguous_present、mark_absent 做 timeit，并与 `Vec<PyBackedBytes>` 版本对比；py-spy 采样 EngineCore 主线程 | 估算每键每列表 0.3–0.7 µs |
| 5 | EF-1 | absent 全表 prune 造成的调度停顿 | 读取 `Engine.stats()['absent_keys']`；py-spy 采样主线程；单测中插入 2 万条 absent 后对 2048 键 lookup 计时；读取 `vllm:kv_offload_tiering_lookup_sync_delay_seconds{tier=RustFSKVTier}` | 设计目标 p99 ≤10 µs/块、2048 块首轮 ≤4 ms（FACTS.md 事实 17） |
| 6 | EF-10 | 熔断器排序的 CPU 与锁占用 | 单实例约 600 GET/s 压测，perf 采样 Breaker::record 与排序占比，py-spy 观察主线程在 read_ready 上的阻塞时间 | 估算单核 3–20% |
| 7 | EF-5 | 读份额恒为 link/N_active | 8 个实例中只有 1 个有负载，读取 read_share_bytes_per_s 与 lookup_decisions_total{decision=admission} | 预期 read_share = 1.4375e9（11.5 GB/s / 8），70B 模板 c=0 请求全部被拒 |
| 8 | EF-6 | 写链被 L5 永久关闭 | 统计 store_admission_total{level=L5,decision=admit} 与 {level=L3,decision=drop}，以及 kvcat 中某共享前缀已发布块数随请求数的增长 | 预期每请求 admit ≤5–7 块 |
| 9 | EF-7、C-4 | GC 淘汰耗时与过度淘汰比例 | 用 gc.rs 测试脚手架灌入 10 万–100 万对象，mock_usage_override=0.86 或 0.9，测量 gc_tick 单次迭代与整轮耗时、同期 /delta 与 claim 的 p99；小规模下保持 usage 不变，按 now=0, 5000, …, 60000 连续调用 12 次 gc_tick，统计累计 tombstoned 与 target 之比 | 单次迭代随 N 线性增长，claim 大量超过 200 ms；累计墓碑明显超过 target |
| 10 | EF-8、I-9 | 快照重建耗时与 410 循环 | 向 kvcat 灌入 100 万与 500 万个 Present 键并持续 publish，读取 snapshot_build_seconds 与 `GET /v1/ns/<ns>/snapshot` 延迟；启动一个引擎实例，观察是否走 S3 回退、delta 是否连续返回 410，以及期间 claim/heartbeat 的 p99 | 约 30 万键以上重建超过 200 ms |
| 11 | EF-9 | kvcat 周期性全表遍历与 frontier retain 的锁停顿 | 灌入 500 万对象后测量 gc_tick 各段持锁时间及同期 /v1/ns/*/delta、heartbeat 的 p99；注入 100 万条 frontier，对只带一条 access 的 /report 计时 | 估算单次停顿 50–200 ms |
| 12 | EF-12 | 同步 publish 计入 vLLM 背压 | mocks3 正常，给 kvcat 注入 30 ms 与 150 ms 延迟，对比 vLLM 日志中的 back-pressure activated 与 stores_dropped 计数 | 30 ms 时同步实现约丢 19% |
| 13 | EF-13 | 绑核对象错误的实际影响 | `grep Cpus_allowed_list /proc/<enginecore_pid>/task/*/status` 对比主线程、ZMQ 线程与 kvs3-io 线程；NIC 满载下修复前后的 ITL p99 与 TTFT | 主线程掩码为 32-41，kvs3-io 线程不受限 |
| 14 | EF-14 | 连接流失率 | `ss -tan state time-wait '( dport = :9000 )' \| wc -l`；`nstat -az TcpActiveOpens` 与 GET 速率之比 | 模拟估计关闭比例 0–35% |
| 15 | C-1 | 读失败导致的删除 | mocks3 注入 1 s 延迟，或在加载过程中重启 mocks3，观察 kvcat /metrics 的 tombstones 与 delete_objects_total，以及 60 s 后对象是否从桶中消失 | tombstones 增长、对象被删 |
| 16 | C-2 | 4xx 导致的删除 | 给一个实例配置错误 secret（或用 faketime 把时钟调快 20 min），对 100 个已存在的键发起加载 | kvcat tombstones +100，60 s 后 delete_objects_total 增长，breaker_state 始终为 0 |
| 17 | C-3 | kvcat 重启后 epoch 复用 | fenced 模式下 bump 一次后重启 kvcat，新起一个实例，比较其 `Engine.current_ns_id()` 与首次 bump 前的 ns_id；再对旧版本写入过的前缀发请求，观察 lookup_decisions_total{decision=hit} | 预期 ns_id 相同、出现 hit |
| 18 | C-5 | ABBA 死锁 | N 个实例以 1 Hz 发送 heartbeat 与 report 压测（可同时周期性请求 /snapshot），挂起后 `gdb -p <pid> -batch -ex 'thread apply all bt'` | 一个线程阻塞在 state.rs:664，另一个阻塞在 :794 |
| 19 | C-6 | 熔断一旦打开即不恢复 | tier1 中对某键注入超过作业截止期的 delay_ms，发起一次 32 键加载，观察 `Engine.stats()['breaker_state']` | 0→1，之后在 1 与 2 之间循环、不回到 0 |
| 20 | C-8 | publish 积压越过 2 MiB 与恢复时全体 410 | 用 1.8 MB 行在 tier-1 停掉 kvcat 10 min 并持续写入，恢复后观察是否出现 413、全体实例是否收到 410；或让 kvcat 间歇丢弃 50% 请求 15 min，观察 pending_publishes 是否越过约 9.3k 条 | — |
| 21 | C-15 | fenced 下 ns 分裂 | fenced 模式下先让实例 A 处理一个请求，再 bump epoch；启动实例 B 不发请求，2 s 后比较 A、B 的 `current_ns_id()` | 预期不同 |
| 22 | SA-1 | drain 违反契约 | mocks3 把 PUT 延迟设为 25 s，提交一个 3 键 PUT，再调用真实 vLLM 的 `reset_prefix_cache(reset_connector=True)`；进程内模式下调用 `llm.sleep()`；同时打点 active_jobs 与 drain 返回时刻 | AssertionError；drain 约 21 s 返回而 poll() 中无该作业的完成记录 |
| 23 | SA-2 | 关闭时访问已解除映射的内存 | 真实 vLLM 0.35.0 + mocks3 持续加载 20 MiB 行时发送 SIGTERM；或在 ASAN 下 close() 后立即 munmap 测试缓冲区，同时让一个大 GET 正在拷贝 | SIGSEGV/SIGBUS 或非零退出 |
| 24 | ST-1、C-8 | 引擎内存增长 | 长时间 soak，采样 EngineCore RSS；临时导出 adds/removes/frontier_counts/pending_publishes 的长度 | 单调增长 |
| 25 | I-6 | 预取连接器无法导入 | 在装有真实 vLLM 0.35.0 的环境中执行 `python -c 'import kvs3.connector'` | ModuleNotFoundError |
| 26 | I-8 | lockless 桶上同键并发写 | 在 lockless 配置的 RustFS 1.1.0 上对同一键并发发起 8 个不同内容的 PUT，统计随后 GET 返回 503 的比例 | — |
| 27 | SE-2 | 客户端自设写入类别 | 直接调用 vLLM 的 /v1/chat/completions，携带 `kv_transfer_params={'kvs3':{'class':'shared','persist':true}}`，观察 store_admission_total 中 L2 是否放行、kvcat 中该对象的 class | L2 放行、class=shared |

---

## 附录 A 已排除 / 未证实的疑点

### A.1 未证实条目（UNVERIFIED，共 9 条）

这些条目均为核验阶段新提出、未经复核或辩论的疑点，本报告不将其列为问题。其中部分事实已在其他已确认条目中被确认，下表注明，但不据此提升这些条目本身的状态。

| 台账 id | 原严重度 | 疑点 | 未列入的理由 |
|---|---|---|---|
| F1-M-02 | low | presence 每次查询把 36 B 键格式化为 67 字符 hex String（3 次分配），并在 SipHash 表上最多查 4 次 | 未经复核；「kid 3 次分配」已作为 F2-14（见 ZC-7）的证据被确认，单键 0.3–0.5 µs 的耗时为未测量的估算 |
| F3-M-04 | low | 读准入阈值 γ(1.2)·T_rec 大于截止期 β(1.0)·T_rec，按自身估计必然超时的加载也会被准入 | 未作为独立条目复核；该参数关系已作为 F1-01、F7-01（C-1）已确认证据的一部分出现，独立影响未评估 |
| F5-M-5 | low | epoch 切换后旧 ns 的 publish/absent/corrupt 上报发往新 ns；Presence 未按 ns 重置 | 未经复核；「PUT 发布到新 ns」「Presence 不重置」已由 F2-17（C-16）确认，「旧 ns 的 absent/corrupt 误墓碑新 ns 的对象」一点未核实 |
| F5-M-7 | low | GET 在读取响应体前不校验 Content-Length==row_bytes，异常大对象被完整读入 | 未单独复核；同一事实已作为 F6-10 第 (5) 项（SE-3，PARTIAL）被确认 |
| F6-M-03 | medium | kvcat 的 claims 表只增不删 | 未单独复核；同一事实已由 F2-11、F5-08（ST-2）确认 |
| F6-M-04 | medium | instance_id、tp_size、mla_single_copy 不在 v0.35.0/main 的 OffloadingSpec 中 | 未单独复核；同一事实已由 F4-08（I-4）、F4-09（I-5）与 FACTS.md 事实 23 确认 |
| F6-M-06 | medium | 实例 IAM 无 s3:ListBucket，RustFS 对缺失对象的 GET/HEAD 返回 403 而非 404，正常缺失被判 corrupt、与鉴权失败无法区分 | 未经复核；「HEAD 缺失对象返回 403」在 F6-04 的仲裁中被接受、F7-M-02 的仲裁亦引用，但「所有正常缺失被判 corrupt」「verify_fail=0 上线标准无法满足」等影响未独立核实 |
| F7-M-03 | medium | 规模化后快照拉取超时、1200 条日志导致的 410 → 重拉循环 | 未单独复核；同一机制已由 F2-04、F3-06、F5-07、F6-M-01（EF-8）确认 |
| F7-M-04 | low | inflight_write_bytes 从不递增，L5 max_pending_bytes 是死代码 | 未单独复核；同一事实已由 F6-07、F2-12、F3-12（C-12）确认 |

### A.2 已排除的子论点

台账中没有 REFUTED 状态的条目。以下是核验与辩论中被否定或修正的子论点（所在条目整体仍成立或部分成立）：

| 来源 | 被排除或修正的说法 | 理由 |
|---|---|---|
| F1-04 | 「同一 worker 上其他连接的 socket 读与定时器被推迟数 ms」 | tokio 多线程调度器的其他 worker 可窃取任务，只有 LIFO slot 中的任务受影响 |
| F1-07、F2-03、F4-02、F6-02 | 「reset_cache 断言使 EngineCore 崩溃」 | AssertionError 被 utility 调用边界或 pause 回调捕获；实际后果是调用失败与不一致状态；槽位复用导致的 KV 污染只在 python -O 下发生 |
| F1-07、F6-02 | 「drain 超时后 GET 写入已复用的槽位」（默认配置） | 默认 deadline_cap 20 s < drain 上限 21 s，GET 作业先于 drain 返回结束；只在 cap>20 s 且 -O 时成立 |
| F4-02 | 「PUT 延迟 1 s 时 60 s 积压约 267 行」 | 此时 s/MiB≈62 ms，vLLM ThrottledDrop 早已 100% 丢弃新的存储；但触发问题不需要积压 |
| F1-15 | 「PyO3 参数提取约 0.2–0.3 ms」 | 低估一个数量级（逐字节提取），归入 F1-M-01 |
| F2-09 | 「64 键作业串行 PUT 使 pin 时间延长 1.9–3.8 s」 | 不可达：令牌桶使每作业最多 5–7 键，串行只多约 0.1–0.3 s |
| F2-12 | 「单请求 plan 开销随 P²/2 增长」 | vLLM 在请求到达时已登记全部 offload key，开销与作业数线性相关 |
| F3-01、F3-02 | 「2048 键截止期被击穿」示例的普适性 | 前提是请求被准入；按模板 8 实例均分份额，c=0 的 128K 请求不会被准入（EF-5），该示例只适用于活跃实例 ≤2 或深上下文加载；403、截止期等其他路径不受此限 |
| F3-01 | 「对端 FIN/RST 都记为 ShortBody」 | RST 走 Io 错误 → 熔断；ShortBody 只在有序关闭（read 返回 0）时产生，且池化连接首错会先换新连接重试 |
| F3-05 | 「用量升到 0.92 触发全局禁写」 | ew 只在 tick 开头评估；实际停写来自引擎侧 600 s 后的 write_auto_stopped |
| F3-13 | 「约 1/3 的 20 MiB 对象最终容量超过 32 MiB」 | 首次 body 读满 64 KiB 时几乎全部超过，随机读长时 17–30%，16 MiB 行为 0 |
| F3-M-02 | 「N≥10 万时过度淘汰 16%」 | 按真实时序（tick 开始时刻判定到期）为约 32%（2 轮） |
| F3-M-03 | 「8 MiB 行（8B 模型）」 | 8B 模板为 16 MiB 行 |
| F3-M-05 | 「每作业主层 pin 最多延长 0.4 s」 | claim 段按设计本来就是同步的，可归因于同步 publish 的只有约 0.2 s |
| F4-14 | 「NormalizedObjTier 未接入模板」 | 按 dev-plan:1072，它只在 Day-1 冒烟失败时才启用 |
| F5-10 | 「单实例 10–50 PUT/s，kvcat 不可用 3–15 min 即越过 2 MiB」 | 与默认写份额不符；默认 16–20 MiB 行、kvcat 干净断连时积压上限约 0.8–1.0 MB |
| F5-12 | 「TIME_WAIT 耗尽临时端口」 | 风险被高估：模拟关闭比例约 0–35%，需接近 80% 才会逼近 28,232 个端口 |
| F5-13 | 「GC purge 之后重写同一键构成竞争」 | kvcat 只在 DeleteObjects 返回 200 后才 purge，此前 claim 返回 tombstoned；另桶列表行号应为 rustfs.env:12 |
| F5-18 | 「部署脚本失败完全静默」 | 部分命令的 stderr 仍会打印（但脚本照样退出 0） |
| F5-M-2 | 「每天 0.5–1.9 GB 持续增长」 | 增长峰值约等于目录规模，此后取决于 410 是否出现 |
| F5-M-8 | 「一轮 2048 键 lookup 额外等锁 6–98 ms」 | 每个持锁区间最多被撞上一次，额外等待约为循环自身耗时的 3–25% |
| F6-03 | 「服务期间破坏推理输出」 | tier.shutdown 只在进程关闭与初始化失败时调用，影响限于关闭 |
| F6-04 | 「熔断期间每次调度尝试额外占用 10–20 ms」 | 前缀扫描遇 MISS 即 break，每次尝试只调用一次 stats()（滑窗组除外） |
| F6-06 | 「默认配置下 pending_publishes 越过 2 MiB」；「8 MiB 行」 | 默认 20 MiB 行干净断连时积压约 0.8 MB；8B 模板为 16 MiB 行 |
| F6-15 | 「MemoryStore 进入生产 cdylib」 | 提交的 .so 中 MemoryStore 出现 0 次 |
| F7-01、F4-01 | 「队列满（≥1024）」与「drain 取消排队作业」两条删除路径；「RL 场景每次 sleep/reset 都删除排队加载的键」 | dispatcher 立即 spawn，q.reads 几乎恒为空，两条路径实际不可达，说法撤回 |
| F1-12、事实 4 | 「超出 8 个的连接在每次请求完成后都被关闭」 | 连接先放回池再释放许可，持续负载下多被复用；关闭主要发生在突发结束时 |
| 事实 16 | 「依赖 chrony 对时，实现正确」 | 时钟偏差的后果是 403 → corrupt → 删除（C-2），实现处理应判为不正确 |
| 事实 18 | 「PUT 直到发 HTTP 前才 read_slot」 | read_slot 先于等待 put_sem；仍在 pin 窗口内，安全性结论不变 |
| F2-08、CONTROL 第 8 步 | 「n=5.5M 时快照 12.6 / 16.8 MB」 | 段长为 2^22，应为 25.2 / 33.6 MB |
| F3-18 | 「SigV4 每请求 10–20 µs」 | 更可能为 5–10 µs |

---

## 附录 B 评审方法与统计

### B.1 流程

1. **分域评审**：7 名分域评审者（F1–F7）各自审查一部分代码范围；F7 同时负责设计附录 E【待验证】事实的独立调查（结果见 FACTS.md）。每人提交问题台账与热链路追踪（hot_path_trace）。
2. **对抗核验**：每名评审者配一名核验者，逐条重新打开调用链上的每个函数复核证据，给出 trace 更正、事实核对（fact_check），并可提出新发现（台账中编号带 -M- 的条目）。
3. **辩论与仲裁**：有争议的条目与核验者新发现的条目进入辩护（defender）/仲裁（arbiter）环节，以仲裁裁定为准（状态、修正后的结论、严重度）。
4. **核实方式**：纯静态。逐函数追踪，不止于 grep 命中；与 vLLM v0.35.0 源码、vLLM main 快照（2026-12-20）、RustFS 1.1.0 源码及其文档/issue 交叉核对；数值以显式算术与 node 脚本复算（scratch-review 下的 vecgrow.js、vecgrow2.js、admit.js、admit_dsv3.js、gcsim_real.js、poolsim.js 等）。只能在运行时确认的部分列入第四节。
5. **本报告的整理**：只收录 CONFIRMED 与 PARTIAL（采用修正后的结论）；将 137 个已确认台账条目按根因合并为 66 个问题编号；UNVERIFIED 列入附录 A。

### B.2 统计

| 维度 | 数值 |
|---|---|
| 台账条目总数 | 146 |
| 状态 | CONFIRMED 113，PARTIAL 24，UNVERIFIED 9，REFUTED 0 |
| 已确认（CONFIRMED+PARTIAL）按严重度 | critical 13，high 38，medium 65，low 21（共 137） |
| 已确认按类别 | efficiency 40，correctness 39，integration 25，zero_copy 8，security 8，safety 6，structure 5，build 3，test 3 |
| 按评审者（全部条目） | F1 18，F2 21，F3 23，F4 17，F5 26，F6 23，F7 18 |
| 核验者新发现 | 31（经辩论确认或部分确认 22，未证实 9） |
| 经辩论条目 | 45（结论 CONFIRMED 24，PARTIAL 21） |
| 合并后的报告问题编号 | 66（critical 5，high 17，medium 35，low 9） |

经辩论的 45 个条目：F1-01、F1-04、F1-07、F1-15、F1-M-01；F2-03、F2-09、F2-13、F2-M-1、F2-M-2、F2-M-3、F2-M-4；F3-05、F3-13、F3-M-01、F3-M-02、F3-M-03、F3-M-05；F4-02、F4-03、F4-14、F4-M-1、F4-M-2；F5-10、F5-12、F5-13、F5-M-1、F5-M-2、F5-M-3、F5-M-4、F5-M-6、F5-M-8；F6-02、F6-03、F6-04、F6-05、F6-06、F6-10、F6-M-01、F6-M-02、F6-M-05；F7-01、F7-04、F7-M-01、F7-M-02。

严重度在核验/仲裁中被调整的条目：F1-04 high→medium；F2-13 medium→high；F4-02 critical→high；F4-03 high→medium；F4-14 medium→low；F4-M-1 high→critical；F5-12 medium→low；F6-03 high→medium；F6-05 high→medium；F7-04 high→medium；F7-14 low→medium（核验者调整，未进入辩论）。

### B.3 台账 id 与报告编号对照

| 评审者 | 对照 |
|---|---|
| F1 | F1-01→C-1；F1-02→ZC-1；F1-03→ZC-2；F1-04→ZC-3；F1-05→EF-1；F1-06→EF-2；F1-07→SA-1；F1-08→ZC-4；F1-09→EF-3；F1-10→EF-4；F1-11→EF-10（截止期计错部分见 C-6）；F1-12→EF-14；F1-13→EF-13；F1-14→I-7；F1-15→ZC-7；F1-16→ST-4；F1-M-01→ZC-7；F1-M-02→附录 A |
| F2 | F2-01→C-1；F2-02→C-4（扫描部分见 EF-7）；F2-03→SA-1；F2-04→EF-8；F2-05→EF-1；F2-06→ST-1；F2-07→ZC-5；F2-08→ZC-6；F2-09→C-6（串行部分见 EF-12）；F2-10→EF-10；F2-11→ST-2（锁/扫描部分见 EF-9）；F2-12→EF-11（L5 部分见 C-12）；F2-13→SE-1；F2-14→ZC-7；F2-15→C-7；F2-16→I-6；F2-17→C-16；F2-M-1→C-2；F2-M-2→C-5；F2-M-3→I-9；F2-M-4→EF-6 |
| F3 | F3-01→C-1；F3-02→EF-3；F3-03→EF-1；F3-04→EF-4；F3-05→EF-7；F3-06→EF-8；F3-07→C-5；F3-08→EF-2；F3-09→EF-10；F3-10→ST-1；F3-11→EF-13；F3-12→EF-12（L5 部分见 C-12）；F3-13→ZC-2；F3-14→EF-11；F3-15→EF-9（claims 部分见 ST-2）；F3-16→EF-14；F3-17→EF-11；F3-18→BD-2；F3-M-01→EF-5；F3-M-02→C-4；F3-M-03→EF-9；F3-M-04→附录 A；F3-M-05→EF-12 |
| F4 | F4-01→C-1；F4-02→SA-1；F4-03→I-6；F4-04→I-1；F4-05→I-2；F4-06→EF-6；F4-07→I-3；F4-08→I-4；F4-09→I-5；F4-10→EF-13；F4-11→C-13；F4-12→C-14；F4-13→TS-1；F4-14→I-10；F4-15→I-11；F4-M-1→C-3；F4-M-2→C-15 |
| F5 | F5-01→C-1；F5-02→C-3；F5-03→SE-1；F5-04→C-5；F5-05→C-6；F5-06→EF-7；F5-07→EF-8；F5-08→ST-2；F5-09→C-7；F5-10→C-8；F5-11→C-9；F5-12→EF-14；F5-13→I-8；F5-14→C-10；F5-15→C-11；F5-16→SE-3；F5-17→TS-3；F5-18→I-10；F5-M-1→C-15；F5-M-2→ST-1；F5-M-3→EF-9；F5-M-4→EF-1；F5-M-5→附录 A；F5-M-6→C-6；F5-M-7→附录 A；F5-M-8→EF-10 |
| F6 | F6-01→C-1；F6-02→SA-1；F6-03→SA-2；F6-04→C-6；F6-05→EF-13；F6-06→ST-1（pending_publishes 部分见 C-8）；F6-07→C-12；F6-08→EF-1；F6-09→SE-1；F6-10→SE-3（https 部分见 I-7）；F6-11→SE-4；F6-12→SA-3；F6-13→BD-1；F6-14→TS-2；F6-15→ST-3；F6-16→C-17；F6-17→SE-5；F6-M-01→EF-8；F6-M-02→SE-2；F6-M-03→附录 A；F6-M-04→附录 A；F6-M-05→C-4（扫描部分见 EF-7）；F6-M-06→附录 A |
| F7 | F7-01→C-1；F7-02→C-6；F7-03→SA-1；F7-04→I-6；F7-05→EF-2；F7-06→EF-1；F7-07→EF-13；F7-08→SA-2；F7-09→I-10；F7-10→C-9；F7-11→C-7；F7-12→C-13；F7-13→I-11；F7-14→SE-1；F7-M-01→EF-7；F7-M-02→C-2；F7-M-03→附录 A；F7-M-04→附录 A |
