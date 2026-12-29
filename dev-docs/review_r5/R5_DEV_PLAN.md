# pkvrfs（kvs3）R5 开发计划

> 本文是约束性主文档。代码基线为 commit `7cf9893e36`，所有 `path:line` 均指该提交。
> 数字标注：**实测**＝仓库或运行记录中测得；**引用**＝外部资料或已核实台账；**推导**＝由公式或源码算出；**【待实测】**＝尚无证据，后面写明判定方法；**【待核实】**＝接口或行为尚未在源码中确认。

## 0. 摘要与阅读指南

**这是什么**：kvs3（仓库名 pkvrfs）把 vLLM 算过的 KV 缓存存进一台 RustFS（S3 协议）存储服务器，同一舰队的其他实例可以直接读回，省去重复的提示计算（下称“重算”）。它有三个部件：vLLM 调度进程里的 Python 层（tier）、同一进程里的 Rust 数据面（引擎）、独立的目录服务 kvcat。文中 HEAD 指代码基线。

**目标**：把它从“默认配置下基本不起作用、且无法证明自己有效”，做成单张 100GbE 存储网卡上接近线速、目录可到 10M 对象、控制面故障 10 秒内恢复、每个数字都有自动门禁的冷 KV 层。

**现状中最要紧的四点**（出处见 `R5_ISSUES.md`）：
- 默认部署几乎不提供冷读：8 实例时 70B 冷读的最小可准入长度约 298,048 token（推导，RC-01），同一前缀第二次出现才写入的规则在 4,096 个前缀后永久失效（RC-02），写入的数据 5 分钟后过期（RC-63）。
- 单个加载作业的拷贝与哈希都在一个核上，上限 3.2–7.5 GB/s（推导，RC-04）。
- 目录状态超过 64 MiB 后 kvcat 无法重启（RC-25），误起第二个实例会静默互相覆盖（RC-78）。
- CI 从未变绿（RC-40），与真实 vLLM 的契约从未被自动验证（RC-42）。

**关键决策**（完整内容见第 2 节）：
1. 先建立会在已知缺陷上变红的门禁，再改热路径；止血类小改动不等待（ADR-01）。
2. 读路径改为对象级并行执行器，停止条件用“继续加载是否仍比重算划算”判断（ADR-02、ADR-03）。
3. 准入带宽从链路速率乐观起步，配合服务端下发的最大最小份额；它与执行器在同一版本翻转（ADR-04）。
4. 目录改为分片 checkpoint 加 WAL，写者身份由租约和日志位置围栏共同保证（ADR-11、ADR-12）。
5. 默认改为持久保存（durable）放在权重指纹、围栏、新状态格式、快照修复之后；在此之前先把保留期从 300 s 提到至多 3,600 s（ADR-14）。
6. 段打包、RDMA、正文级 MAC 默认关闭，GA 之后逐个凭证据放开（ADR-16、ADR-17、ADR-20）。

| 阶段 | 发布 | 结果 | 工作项 | 人日 | 周次 |
|---|---|---|---:|---:|---|
| P0 可信底座与止血 | R5.0 | CI 可信；RC-02、62、63、64、92 等止血 | 18 | 48.5 | W1–W3 |
| P1 冷读可用 | R5.1 | 8 实例默认部署真正提供冷读，单作业接近线速 | 21 | 77.5 | W3–W7 |
| P2 目录规模与默认 durable | R5.2 | 10M 对象、写者围栏、默认 durable | 27 | 103 | W4–W14 |
| P3 高可用与舰队规模 | R5.3 | 热备、多桶、100 实例 | 15 | 55.5 | W6–W16 |
| P4 GA | R5.4 | 72 h soak、签名发布、真机验收 | 3 | 13.5 | W8–W16 |
| P5 条件特性 | R5.5 | 段打包、RDMA、正文级 MAC 逐个放开 | 11 | 45 | W16–W20 |

**工作量与日期**：95 个工作项、343 人日；团队 5 人（Rust 2、Python 1、SRE 1、QA 1），负荷依次为 183.5、45、58、56.5 人日。按依赖和人力排程为 20 周，关键依赖链 47 人日（推导，未计请假与返工）。GA 的工作在第 16 周做完，加上 7 晚门禁窗口与 72 h 运行的自然时间，最早第 17 周发布；对外承诺第 20 周（§4.3）。**最小可交付子集**在第 6 周完成（§4.2），此时默认部署已能提供冷读。

**文档地图**：`design/data-plane.md`、`design/tier-policy.md`、`design/catalog.md`、`design/fleet.md`、`design/verification.md`、`design/delivery.md`（六个设计分册，每个工作项一节）；`r5-wbs.csv`（机读工作分解）；`R5_ISSUES.md`（102 条问题，权威）；`R4_VERIFICATION_REPORT.md`（核验结论）；`PLAN_SCORING.md`（方案评分）。编号含义：RC 问题、KPI 指标、ADR 决策、GP/GN/GW/GR 分别为 PR、夜间、真机、发布门禁，CH 混沌场景。第 2、3 节对各分册有约束力；分册与本文冲突时先改本文。

## 1. 目标、指标与门禁

说明：“对标”列的 T 编号见 `reference/INDUSTRY_REFERENCE.md` 第 5 节，“—”表示未找到公开的同口径数据；门禁编号见 §5.2。性能口径一律为：发布制品、裸机、预热 10 s 后稳态 ≥30 s；CPU 为整机口径（`/proc/stat` 差值扣除空载），因此包含 softirq。70B 指 `deploy/vllm/llama31-70b.json` 的行大小与系数（20 MiB/64 token，a=5.05×10⁻⁵，b=4.73×10⁻¹⁰，h2d=25 GB/s×8）；由此推导 T_rec(8K/32K/128K)＝0.445/2.163/14.745 s，数据量 2.68/10.74/42.95 GB。

### 1.1 数据面

| 编号 | 指标 | 现状与依据 | 目标 | 测量方法 | 门禁位置 | 对标出处 |
|---|---|---|---|---|---|---|
| KPI-01 | 单作业 HTTP GET 吞吐 | 上限 3.2–7.5 GB/s（推导，`crates/kvs3-engine/src/get.rs:1454` 单任务轮询全部对象）；从未测过 | ≥10.35 GB/s，且 ≥0.92×L2（跨机裸 TCP 上限） | engine-bench，512×20 MiB，零拷贝对端与真实 RustFS 各一组 | 夜间 GN-03，发布 | T1（11.5×90%，推导） |
| KPI-02 | 16 实例聚合 GET | 未测；16×32＝512 路在途对服务端 64 个读许可（`rustfs-1.1.0:crates/config/src/constants/object.rs:69`） | ≥10.35 GB/s，持续 10 分钟 | 16 个引擎进程压真实 RustFS | 夜间 GN-03 | T7 |
| KPI-03 | 每 GB CPU | 0.21–0.31 CPU·s/GB（推导：每 20 MiB 行 4.5–6.6 ms） | ≤0.30，即线速约 3.1–3.5 核 | 同 KPI-01、02，整机口径 | 夜间 GN-03 | T2 |
| KPI-04 | 缺页与多余拷贝 | tier 进程以 `populate=False` 映射（`vllm-0.35.0:vllm/v1/kv_offload/tiering/spec.py:428`），首轮逐页缺页 | 稳态缺页 ≤1 次/行；内核到槽位之外的用户态拷贝 0 次，随响应头一次读入的 ≤8 KiB 正文前缀除外 | 进程缺页计数、代码路径断言 | 夜间 GN-03 | T5 |
| KPI-05 | 单对象尾延迟 | 未测；p99>2 s 即被判为故障（`crates/kvs3-engine/src/breaker.rs:175`） | 满载时 p99 ≤3×均值，首字节 p99 ≤200 ms | 引擎分段直方图 | 夜间 GN-03 | — |
| KPI-06 | 冷命中 TTFT ÷ 重算（70B） | 独占 10.35 GB/s 时理论值 0.73/0.53/0.30（8K/32K/128K，推导），现实现达不到 | ≤0.85/≤0.60/≤0.35；超过重算 1.05 倍的请求 <1% | GPU 真机 A/B | 真机 GW-01，发布 | T15（短前缀不划算） |
| KPI-07 | 准入有效性（8 实例仅 1 个有负载） | 最小可准入长度 298,048 token（推导，RC-01） | ≥8,192 token 准入率 ≥95%；慢样本后 ≤90 s 恢复；ETA÷实际 p90 在 0.8–1.2 | 8 引擎＋真实 kvcat | PR GP-05（逻辑），夜间 GN-03 | — |
| KPI-08 | 并发长加载 | 过度准入后集体截断（RC-07） | 6 个并发 128K 的平均 TTFT ≤重算 1.0 倍，截断率 <1% | 引擎＋按系数模拟重算 | 夜间 GN-03 | — |
| KPI-09 | 调度线程开销 | 2,048 键首轮 2–4 ms；含 128 个 tentative 键时每步 22–44 ms、含 384 个时约 132 ms（推导，RC-18、RC-03） | lookup＋submit＋poll ≤1 µs/键（2,048 键请求首轮的平均值）；每步停顿 p99 ≤2 ms（含 384 个 tentative 键）；`get_stats` 按步平均 ≤20 µs，每秒一次的发送步 ≤300 µs | 真实 `TieringOffloadingManager`＋真实 `_native` | 夜间 GN-05，指令数 PR GP-09 | T9（热路径零网络往返） |
| KPI-10 | 第二次出现的前缀写入率 | 4K/8K 提示约 23%/47%（推导，RC-05）；4,096 个前缀后为 0（RC-02） | ≥95%，处理 10 万个前缀后下降 ≤1 个百分点 | 长跑用例 | 夜间 GN-11 | — |
| KPI-11 | 写预算利用 | 一次 skip 使该请求后续 store 全部落空（RC-06） | 落盘行数 ≥预算可负担行数的 95%，且为连续前缀 | 限速下写入回放 | 夜间 GN-11 | — |
| KPI-12 | RDMA GET（条件特性） | 从未在真实硬件运行（RC-17） | ≥10.9 GB/s，≤0.08 CPU·s/GB，未决率 <0.01% | RoCE 真机 | 真机 GW-02 | T3、T4 |

### 1.2 控制面

| 编号 | 指标 | 现状与依据 | 目标 | 测量方法 | 门禁位置 | 对标出处 |
|---|---|---|---|---|---|---|
| KPI-20 | 可自加载规模 | 约 51.5/45.6/36.4 万对象（普通/段/带 MAC）或 104 万条 frontier 后无法重启（引用 RC-25，`crates/kvs3-common/src/s3/http1.rs:116`） | 10M 对象；写出的状态必能被自身加载 | 负载器写出后重启 | 夜间 GN-04（10M 自 CP-11 合入后，周日 20M） | T11 |
| KPI-21 | 冷启动 | 加载完才监听（`crates/kvs3-kvcat/src/main.rs:415`）；10M 约 5–7.5 分钟（推导，RC-28） | 监听 ≤1 s；10M 可服务 ≤10 s；RSS 峰值 ≤常驻 1.2 倍 | 同上 | 夜间 GN-04 | T11（≤30 s） |
| KPI-22 | 单次持锁 | 5.5M 对象时每 300 s 停顿 1.7–4 s（推导，RC-25） | p99.9 ≤5 ms | `lock_hold_seconds` | 夜间 GN-04 | — |
| KPI-23 | claim 时延（10M、100 实例） | 未测；引擎 1 s 超时即丢整作业（`crates/kvs3-engine/src/put.rs:1506`） | p99 <10 ms，p99.9 <50 ms，超时率 <0.01% | 负载器 | 夜间 GN-04 | — |
| KPI-24 | 快照 | 5.5M 键、每秒 5 次变更时单次成功率 ≤7.5%（推导，RC-26） | 成功率 ≥99.9%，服务端 p99 ≤50 ms，构建 <0.3 核，≤2.4 B/键（键数 ≥35 万；更少时 ≤4.0） | 负载器持续写入 | 夜间 GN-04 | 三路二元熔丝约 1.125 槽/键 |
| KPI-25 | 增量可见性 | 1 Hz 轮询，失败时 5–6 s（推导，RC-29） | 有等待者 p99 ≤300 ms；无等待者 p99 ≤2 s；上限 10 s | 发布到可见打点 | 夜间 GN-04 | T10 |
| KPI-26 | 目录内存 | 0.7–0.9 KB/对象（推导，RC-33） | ≤200 B/对象；10M 时 RSS ≤2.5 GB（`state_format=v2`） | 负载器＋RSS | 夜间 GN-04 | — |
| KPI-27 | 删除 | 119–237 对象/s（实测，RustFS 1.0.7）；失败 10 次后永久搁置（`crates/kvs3-kvcat/src/state.rs:606`） | ≥2×写入行速率（16–20 MiB 行即 ≥120/s；1.75 MiB 行须靠整段删除）；永久搁置 0；“目录有而对象无” 0 | 负载器＋审计器 | 夜间 GN-02、GN-04 | — |
| KPI-28 | 目录全失后重建 | 无重建手段（RC-86） | 10M 目标 ≤10 分钟【待实测：带元数据 LIST 的速率】，硬门限 30 分钟 | `kvcat rebuild` | 发布 GR-04 | 台账要求 <10 分钟 |

### 1.3 可用性

| 编号 | 场景 | 现状与依据 | 目标 | 测量方法 | 门禁位置 | 对标出处 |
|---|---|---|---|---|---|---|
| KPI-40 | kvcat 故障切换 | 单进程，无备（RC-78） | RTO ≤10 s；计划内 ≤2 s | CH-06、CH-14 | 夜间 GN-06（P3 起） | T11（≤15 s） |
| KPI-41 | 目录 RPO | 普通崩溃丢 ≤30 s 发布（RC-28） | 新增记录 ≤1 s，引擎重放后 0；删除意图、epoch、开关规则 0 | CH-06、CH-17 | 夜间 GN-06 | T12 |
| KPI-42 | 双写者 | state 无条件覆盖（`crates/kvs3-kvcat/src/snapshot.rs:381`） | 1,000 轮竞争覆盖 0、误删 0 | CH-14 | 夜间 GN-06 | T13 |
| KPI-43 | 端点黑洞 | 每个冷命中白等一个截止期（RC-79） | ≤1 s 摘除，此后新请求零等待；检测窗口内单作业额外等待 ≤500 ms | CH-12 | 夜间 GN-06 | T15 |
| KPI-44 | 两端点坏一 | 轮询仍会选中坏端点（`crates/kvs3-common/src/s3/http1.rs:1547-1551`） | 吞吐 ≥健康容量 90%；恢复后 ≤5 s 可读 | CH-12 | 夜间 GN-06 | T15 |
| KPI-45 | 链路饱和而无故障 | N≥16 即可触发熔断，读写同停 30 s（推导，RC-09） | 误熔断 0；心跳与续租 p99 ≤500 ms | CH-13 | 夜间 GN-06 | T14 |
| KPI-46 | 写入方被杀 | 跟随者最长等 60 s（RC-03） | claim ≤5 s 撤销；跟随者的额外等待 ≤min(0.5·T_rec, 300 ms) 加一个调度步；写入方正常时跟随者 TTFT p95 ≤重算 1.1 倍 | CH-15（只判撤销时延与额外等待）、端到端用例 | 夜间 GN-06 | — |
| KPI-47 | 内部故障 | 持锁 panic 使组件静默失效（RC-82）；计量失败按 0 处理（`crates/kvs3-kvcat/src/gc.rs:54`） | 引擎降级为 MISS；kvcat ≤10 s 恢复；计量来源失败超过 1/10 时 ≤60 s 停写并告警 | CH-07、CH-16 | 夜间 GN-06 | T14 |
| KPI-48 | 冷层留存 | 300 s 后删除（`crates/kvs3-kvcat/src/config.rs:24`） | R5.0：16–20 MiB 行写入 10 分钟后命中率 ≥95%（1.75 MiB 行取 TTL 的 80% 时刻）；R5.2：低于低水位时 1 h 后 ≥95% | 写入后延时复用 | 夜间 GN-11 | — |
| KPI-49 | 请求影响 | 未测 | 全部混沌场景请求失败 0；kvcat 停机时已知对象读成功率 ≥99% | CH-01…CH-19 | 夜间 GN-06，发布 GR-01 | T14、T15 |

存储服务器与它的单张网卡仍是物理单点：本计划只保证它失效时退化为重算，不承诺冷层自身可用。

### 1.4 工程

| 编号 | 指标 | 现状与依据 | 目标 | 测量方法 | 门禁位置 | 对标出处 |
|---|---|---|---|---|---|---|
| KPI-60 | 合并门禁 | 14 次运行全部失败，`main` 无保护（引用 RC-40） | 30 天绿灯率 ≥99%；PR p95 ≤15 分钟；白名单外 skipped 0 | 工作流统计 | PR 聚合检查 `gate` | `rustfs-1.1.0:docs/testing/ci-gates.md:9-15` |
| KPI-61 | vLLM 契约 | 契约测试断言 mock 自身（`tests/unit/test_mock_vllm_contract.py:9`） | 0.35.0 上全部通过；依赖符号快照差异 0 | 真实 vLLM 包 | 夜间 GN-01 | T16 |
| KPI-62 | 最小权限 | 按随附策略 kvcat 起不来（RC-41） | 全流程 403 为 0；唯一允许并单独计数的是实例读取尚不存在的快照键 | 两个最小权限账号 | PR GP-05，夜间 GN-02 | T16 |
| KPI-63 | 数字可追溯 | 文档数字无证据（RC-58） | 未登记、无门禁或过期的数字 0；`target` 状态的数字只能写成“目标” | `ci/check_claims.py` | PR GP-11 | 自定 |
| KPI-64 | 回归发现 | 无 | PR：指令数 ≥2% 或分配 ≥5% 判红；夜间：吞吐或 CPU 劣化 >3% 判红；注入 5% 退化必被发现；A/A 变异系数 <1.5% | ABBA 配对＋95% bootstrap 区间 | PR GP-09，夜间 GN-03…GN-05 | `rustfs-1.1.0:hotpath/policy.toml:7-20` |
| KPI-65 | 覆盖率 | Rust 从未测量（RC-57） | 各 crate ≥80%，关键模块 ≥90%；单 PR 降幅 ≤0.2 个百分点 | 行覆盖 | PR GP-02 | T16 |
| KPI-66 | 健壮性 | 无 fuzz、sanitizer、仿真、soak（RC-46） | 每目标夜间 ≥10 CPU 分钟；报告 0；目录仿真 ≥10,000 种子/晚；RSS 斜率 <1%/h | 对应工具 | 夜间 GN-07、GN-08 | T16 |
| KPI-67 | 供应链与发布 | 镜像内 build id 恒为 `unknown`（RC-54），锁文件命中公开通告（RC-56） | 四处 build id 等于构建所用的 40 位提交；两次构建哈希一致；SBOM、签名、来源证明齐全；未豁免漏洞 0 | 回读与校验命令 | PR GP-03、GP-08，发布 GR-03 | T17 |
| KPI-68 | 升级回滚 | 旧二进制会静默丢字段并写回（RC-85） | N−1/N 组合全流程通过，静默丢字段 0 | 版本矩阵 | 夜间 GN-10 | 自定 |
| KPI-69 | 值守 | 无告警规则与 SLO（RC-49） | 6 项 SLO 可计算；14.4/6/1 倍燃烧率告警各有演练记录 | 规则单测＋演练 | PR GP-01，发布 GR-04 | 自定 |

## 2. 架构决策

每条决策的依据即文中引用的 `path:line`；标“推导”的数值，算式在同一条内或 §1 开头。

### ADR-01 先证明、后改造；止血不等证明

- **背景**：唯一的工作流从未变绿（引用 RC-40）。契约测试断言的是 mock（`tests/unit/test_mock_vllm_contract.py:9`），环回基准每作业只提交一个键（`benches/loopback_bench.py:139`），看不到单核上限；RC-64 还把正常跳过报成层失败，污染性能结论。
- **决策**：P0 建立可信合并门禁、真实 vLLM 契约、最小权限门禁和 HEAD 双基线，同时合入能立即止损的小改动。新门禁先在 HEAD 上变红并存档到 `proof/red/`，才进入聚合检查。对外数字一律登记在 `proof/claims.toml`（§3.8）。引擎与 kvcat 的 HEAD 基线入库（EN-06、EN-07）之前不合并性能类改动。
- **否决**：先重写热路径再补门禁（收益无法证明，回归无法归因）；等门禁全部齐备再止血。
- **后果**：第一项吞吐收益出现在 P1。

### ADR-02 对象级读执行器

- **背景**：`run_get_job` 在一个任务内用 `FuturesUnordered` 轮询全部对象（`crates/kvs3-engine/src/get.rs:1446`、`crates/kvs3-engine/src/get.rs:1454`），内核拷贝与 xxh3 都落在一个核上，加并发也不提速。
- **决策**：启动 `max_inflight_reads` 个常驻 lane 任务，跑在现有多线程 runtime 上；所有作业的对象进入一个全局就绪集，lane 每次取一个，次序沿用剩余字节优先加老化（`crates/kvs3-engine/src/sched.rs:4`）。作业状态打包进一个 `AtomicU64`：`next:16 | inflight:16 | done:16 | stop:16`，因此单作业至多 65,535 行，超出在提交时以 `CONFIG` 拒绝。必须保持的不变量：
  - I1 每个作业恰好产生一个完成项，由使 `inflight` 归零且 `next ≥ stop` 的那个 lane 发布；
  - I2 完成项发布后不再写该作业的任何槽位（RDMA 未决行除外，见 ADR-16）；
  - I3 每行独立判定，已完整校验的行一律计为成功（vLLM 接受任意子集，`vllm-0.35.0:vllm/v1/kv_offload/tiering/base.py:102-105`），连续前缀长度只用于停止决策；
  - I4 `drain_jobs` 与 `close` 只在所有作业 `inflight=0` 之后返回；
  - I5 lane 内 panic 计为该行失败，并归还许可与字节预算。
  - 需要 loom 模型检查的并发状态机（作业状态字、许可闸门、发布队列、快照游标）放在不依赖 tokio 的新 crate `crates/kvs3-sync`，引擎与 kvcat 依赖它：`--cfg loom` 下 tokio 会裁掉网络等模块，引擎 crate 自身无法编译（核对 tokio 1.55.0 源码）。
- **否决**：每对象 `tokio::spawn`（无全局次序）；绑核专用线程（仅当夜间证据显示共享 runtime 使 CPU 劣化 ≥10% 或 p99 劣化 ≥20% 时再立项）；io_uring、hyper 或 AWS CRT（分别受内核与网卡限制，或失去直接写入槽位的零拷贝路径）。
- **后果**：吞吐随 lane 扩展到链路上限。loom 模型、ASan 与故障注入是 DP-03 的合入条件，不放到后续阶段。

### ADR-03 停止规则、截止期与首字节预算

- **背景**：首个失败即停止派发（`crates/kvs3-engine/src/get.rs:1488`），截止期后到达且已校验的行被丢弃（`crates/kvs3-engine/src/get.rs:727-729`），多个长加载同时在截止期截断（RC-07）。
- **决策**：设 `next` 为下一个待派发的行，`k` 为已完成的连续前缀，`T_tail(x)` 为从第 x 行重算到末尾的时间；`A` 为优先级更高的作业尚未完成的字节，`R_u`、`R` 为本作业未派发、未收到的字节；`B` 为引擎级活跃速率（窗口 `clamp(0.05·T_rec, 200 ms, 1 s)`，只计收到过字节的 20 ms 格，有效格不足 60 ms 时用 `b_admit`）；`g` 为距上次收到字节的时长。
  1. 每 20 ms 评估一次，同一结论连续两次成立才执行，分两个判定：
     - **停发**：`(A＋R_u)/B ＋ R_u/(tp·h2d) > 1.1×T_tail(next)`，在途行照常收完；
     - **放弃**：`g ＋ F > 1.1×T_tail(k) ＋ 20 ms`，连在途行一并丢弃，返回已完成部分。`F` 为收尾时间：仍有未派发行时取 `(A＋R)/B ＋ R/(tp·h2d)`，全部派发后取 `min(最慢一行的剩余×在途行数, 在途总字节)/B ＋ R/(tp·h2d)`。含 RDMA 在途行的作业只停发、不放弃。
  2. 硬截止期 `min(deadline_cap, max(deadline_floor, 2·β·T_rec))`，仅作兜底。
  3. 首字节预算 `max(100 ms, min(0.25·T_rec, 500 ms))`，从该作业首个 GET 实际发出起计，等待许可的时间不计入；耗尽则以 `no_first_byte` 结束。
  4. 派发前裁剪：剩余时间内可完成的行数低于 `min_load_tokens` 对应行数时直接以 `infeasible` 结束，不发任何 GET。
  5. 对象级重试（`get_retries` 次，DP-05）用尽后，只停止该作业在失败行之后的派发。连接失败或端点摘除后换端点不占重试次数，每行至多换“端点数−1”次。
- **否决**：维持单一固定截止期（无法区分“慢但仍划算”与“已不划算”）；用本作业自身的速率判断（剩余字节优先调度下，给短作业让路的长作业速率趋近 0，会被误停；行级模型中 6×128K 的平均 TTFT÷重算由 0.90 降到 0.78，推导）。
- **后果**：准入估计偏乐观时，损失限定在约 50–100 ms（推导：两次评估加在途对象收尾），这是 ADR-04 敢于乐观起步的前提。

### ADR-04 读准入与带宽份额

- **背景**：kvcat 只给上报了需求的实例分份额（`crates/kvs3-kvcat/src/shares.rs:91`），空闲实例回退为链路÷活跃数（`crates/kvs3-engine/src/budget.rs:189`），准入又发生在产生需求之前（`python/kvs3/policies.py:93`），形成自举死锁。γ=0.85 且链路空闲时，70B 的最小可准入长度随假定带宽变化（推导）：

  | 假定带宽 GB/s | 3.4 | 5.75 | 7.5 | 8.5 | 10 | 11.5 |
  |---|---:|---:|---:|---:|---:|---:|
  | 最小可准入 token | 137,984 | 42,048 | 14,592 | 8,320 | 4,800 | 3,520 |

- **决策**：ETA 公式沿用现状（`python/kvs3/policies.py:93`），分母改为 `b_admit = min(cap_est, max(grant, offer))`，再乘偏差修正后与 `γ·T_rec` 比较。
  - `offer`（服务端）：假设本实例需求无限、其余实例按上报需求时的最大最小份额，跨该 kvcat 管理的全部 ns 计算；1 Hz 重算，需求跳变时引擎在 ≤20 ms 内补发心跳，每实例 ≤10 次/s。
  - `cap_est`（引擎）：初值取 `link_bytes_per_s`。有效样本须同时满足：≥8 行；被许可或字节预算阻塞的时间 <5%；期间无端点故障；`offer ≥ 0.9×link`。`cap_est = min(link, 1.15×最近 8 个有效样本的最大值)`。连续 30 s 没有有效样本后，每 10 s 乘 1.5 直到 `link`：从 1 GB/s 恢复到可准入 8,192 token（需 8.52 GB/s）用时 80 s（推导）。
  - `γ=0.85`、`β=1.0`；`γ > 0.95β` 时夹取并告警。否决判定 250 ms 后失效重判（现状按请求永久缓存，`python/kvs3/policies.py:66`）。偏差修正为实际÷预测的 EWMA，夹在 [0.8, 2.0]，只乘存储部分，截断样本按已完成比例外推，不设死区；没有新样本时以 20 s 半衰期回到 1.0，否则偏差升高后不再有样本，会重建 RC-01 的自锁。
  - 退化口径：kvcat 失联时用 `link ÷ max(1, 最后已知活跃读者数)`；从未连上时用 `link ÷ fleet_size`。
  - RC-04 与 RC-01 的默认值在 R5.1 同时翻转：单独放开准入会让请求排在单核瓶颈上，单独提速则没有请求被准入。
- **否决**：从链路一半起步、只从已准入的加载学习、对争用中的作业取中位数，三者都会重建 RC-01（5.75 GB/s 时短于 42,048 token 的请求永不准入，于是永无样本）；“链路减去他人用量”（饱和时新来者恒为 0，永远挤不进来）。
- **后果**：乐观起步在真实带宽偏低时会错放少量请求，由 ADR-03 限损；每个实例约每 90 s 至多一次。

### ADR-05 舰队级并发许可

- **背景**：RustFS 单机默认 64 个磁盘读许可，占用到响应体传完，等待 5 s 后降级或返回 503（`rustfs-1.1.0:crates/config/src/constants/object.rs:69`、`rustfs-1.1.0:crates/config/src/constants/object.rs:78-85`）。16 个实例各 32 路在途已是 512 路。
- **决策**：kvcat 随心跳下发 `get_permits`，全舰队总和 ≤56（56 路时每个 20 MiB 对象平均 102 ms，推导；余下 8 个给 kvcat 自身与运维）。每个有读作业的实例至少 2 个；读者超过 28 个时按 1 s 轮转，轮空者得到 `Some(0)`。账本先收后放：引擎在心跳里回报此刻的占用上界与可用上限，服务端只把别人已归还的额度增发出去，所以总和不会因生效先后而越界。拥塞信号（503、首字节变慢）只收缩窗口。PUT 同理，总和 ≤28。同机有多个 kvcat 时（AV-08 之前），运维按实例数均分总额，`kvs3 doctor` 检查总和。
- **否决**：静态除法（`python/kvs3/config.py:515`，`fleet_size>28` 没有合法配置）；让服务端排队（服务端按到达次序，无法按剩余字节排序）。

### ADR-06 端点健康与熔断

- **背景**：直方图 p99>2 s 即判故障（`crates/kvs3-engine/src/breaker.rs:175`），正常排队就能触发；而截止期取消不计入错误（`crates/kvs3-engine/src/get.rs:640-642`），真正的黑洞反而看不见。
- **决策**：在 `kvs3-common` 建 `EndpointSet`，引擎与 kvcat 共用，状态为 Healthy、Suspect、Ejected，连接超时 300 ms。没有应答归端点健康，有应答但是错误归熔断器，应答变慢只收缩并发窗口。
  - **摘除**（满足任一条，合计 ≤1 s）：① 端点静默 100 ms 即发探测（对探针键 HEAD，超时 350 ms，200 与 404 都算存活），探测失败且该端点的全部连接已 ≥400 ms 没有收到字节；② 连续 3 次连接失败，被拒立即计入，超时只在端点同时静默 ≥400 ms 时计入；③ 相继 ≥2 次等不到首字节（作业因首字节预算、放弃或硬截止期结束，或单次 GET 尝试等满首字节上限），且其间该端点 ≥400 ms 全无数据；④ 连续 10 个 500、502、504。第③条覆盖“HEAD 正常而数据路径挂住”。探测得到应答则判为拥塞。
  - **恢复**：以 1→2 s 退避（±20% 抖动）探测，首次成功后隔 200 ms 再探一次，连续 2 次成功即恢复。引擎用 GET 探针键且须得 200；kvcat 没有 `kv/*` 的 Put 授权，仍用 HEAD。
  - 选择策略为二选一取在途较少者。全部摘除时 lookup 直接返回 MISS。
  - 熔断器只看应答错误率，样本为重试用尽后的 5xx、408、429；读写互不牵连。`breaker.p99_s` 仍可解析，但忽略取值并告警。
- **否决**：提高 p99 阈值（只推迟误判，黑洞依旧看不见）。

### ADR-07 接收路径的每字节成本

- **预算**（CPU·s/GB，推导）：内核协议栈与拷贝 0.13–0.19；xxh3 0.02–0.03；唤醒与定时器 <0.01；缺页 0。合计 0.16–0.23，对 KPI-03 的 0.30 留有余量。
- **决策**：
  - 每次最多读 256 KiB 入槽并立即喂给 xxh3，使哈希命中二级缓存（现状每次至多 1 MiB，`crates/kvs3-common/src/s3/http1.rs:973`）。
  - `SO_RCVLOWAT = min(512 KiB, 剩余字节)` 减少唤醒；**归还连接池或读取响应头之前必须复位为 1**，否则小于水位的响应会一直不可读。
  - 每个对象一个停滞看门狗，取代每次 read 一个定时器（`crates/kvs3-common/src/s3/http1.rs:579-589`）。
  - 槽区按 2 MiB 块后台建立页表映射：只对 `mincore` 报告已驻留的块调用 `MADV_POPULATE_WRITE`，即等 vLLM worker 完成首触放置后再映射，不改变 NUMA 归属；连续 60 s 没有新块驻留后，填充其余块。该调用不可用时跳过，不逐页写入。
  - `cpu_auto_numa` 开启且未给 `cpu_list` 时，选择与出口网卡同节点、且不与 worker 绑核重叠的核；网卡与槽区跨节点时以槽区节点为准。
- **否决**：zcrx 或其他旁路接收（依赖特定网卡与内核，只省内核拷贝一项）；大页（槽区由 vLLM 创建，tier 无权更改）。

### ADR-08 写路径与二次命中

- **决策**：
  - 预算授予从“整作业”改为“可负担的最长前缀”（现状 `crates/kvs3-engine/src/budget.rs:228-240`、`crates/kvs3-engine/src/put.rs:1282`）。
  - 截止期 `clamp(3×字节÷近期速率, 20 s, 120 s)`，取代固定值（`crates/kvs3-engine/src/lib.rs:3542`）。claim 超时退避后重试一次。取消与过期不计入写熔断。
  - 发布按 32 行或 50 ms 成批，在各行上传成功后即入队（现状等整作业结束，`crates/kvs3-engine/src/put.rs:1650-1667`）。
  - 二次命中：引擎本地两代计数表（最近 65,536 个不同键必在表内）；同一键第二次出现时 ≤10 ms 内立即上报；kvcat 用两代有界计数表（每代 1,048,576 个桶、可装 917,504 条，两代共 52 MB，推导）取代无界表（`crates/kvs3-kvcat/src/state.rs:1977-1990`），两侧的表都由 DP-02 交付。
- **否决**：把计数并入 claim 请求（少一次往返，但要为“未授权的 claim”定义计数语义）。只有 KPI-10 低于 95% 时才重新考虑。

### ADR-09 tentative 键有界等待

- **背景**：他人正在上传的键一律返回 RETRY（`python/kvs3/vllm_tier.py:370-373`），没有上界，也不与重算比较。vLLM 对 RETRY 继续扫描、对 MISS 停止扫描（`vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:455-473`），所以整串 RETRY 会让每步扫描全部键。
- **决策**：遇到首个 tentative 键时，仅当“已等待＋剩余 ETA ≤ `min(0.5·T_rec, tentative_wait_ms)`”且“已等待＋ETA＋加载时间 ≤ γ·T_rec”才返回 RETRY；同一请求其后的键返回 MISS，且不写入缺失缓存。ETA 来自写入方 claim 时给出的 `est_ms`，由 kvcat 按剩余值下发。写入方失联后 ≤5 s 撤销其 claim（DP-11：4 s 无心跳，每 0.5 s 检查一次）。
- **否决**：直接 MISS（重复计算并重复写入同一前缀）。

### ADR-10 快照与增量协议

- **背景**：构建期间有一次变更即作废（`crates/kvs3-kvcat/src/state.rs:1435`、`crates/kvs3-kvcat/src/state.rs:1471`），命中要求 seq 完全相等（`crates/kvs3-kvcat/src/state.rs:1418`），大目录持续写入时 `/snapshot` 长期 503（RC-26）。
- **决策**：
  - 模糊构建：记下开始时的 `seq0`，按键序每批 ≤4,096 个复制（沿用现有批量游标），中途变更不作废；锁外去重并构建过滤器，快照标注 `seq0`。
  - 正确性：构建期间的增删都在 `seq > seq0` 的增量里，引擎从 `seq0` 追增量即得到正确视图。这一论证以历史不分叉为前提，所以 `state_format=v2` 时，快照须等 `durable_seq` 不小于收集结束时的 seq 才对外给出（含 `snap-latest`）。
  - 命中条件改为“增量日志仍覆盖 `seq0`”。日志改按键变更数限额（`delta_log_max_changes`，默认 131,072；满写预算且删除与写入等量时，16 MiB 行约覆盖 18 分钟、1.75 MiB 行约 2 分钟，推导）。请求路径不触发构建（ns 的首份快照除外）。
  - 重建时机：累计变更 ≥ `max(4,096, 键数/16)`，或日志对当前快照的剩余覆盖低于一半。
  - 引擎接受任何不早于自身过滤器基线的快照（`presence` 会保留 seq 更大的增删，`crates/kvs3-engine/src/presence.rs:214-224`）。HEAD 引擎则拒绝 `snap.seq < 当前 seq` 的快照，并在压实条件满足后每秒整份重下（`crates/kvs3-engine/src/lib.rs:2474`），因此 `snapshot_mode=auto` 仅当该 ns 的全部活跃引擎声明 `snap_fuzzy` 时才用模糊快照，混跑期维持 HEAD 行为。
  - 过滤器换成三路二元熔丝 `bf16`（键数 ≥35 万时 ≤2.4 B/键），散列输入为 36 字节原始键。现有 `fuse16` 是 xor 结构且把段长取 2 的幂（`crates/kvs3-common/src/fuse16.rs:48-55`），实占 2.44–4.9 B/键，且约一成的规模区间必然先失败两次（引用 RC-34）。
- **否决**：下发精确键表（10M×36 B＝360 MB/次）；把放置信息放进快照（只有 seg2 需要，见 ADR-17）。

### ADR-11 目录内核与持久化 v2

- **背景**：每 300 s 在全局读锁内深拷贝整个 ns 并写成单个对象（`crates/kvs3-kvcat/src/snapshot.rs:375`），读回上限 64 MiB；冷启动逐 ns 串行并反复重建索引（`crates/kvs3-kvcat/src/snapshot.rs:223`、`crates/kvs3-kvcat/src/snapshot.rs:1128`）。
- **内存决策**：键用 `KeyId([u8;36])`（32 B 哈希＋4 B 组号）。对象放在 96 B 定长槽的 slab 中，下标稳定；索引表只存 `u32` 下标，哈希由槽内键计算；父键存槽下标，父先于子被删时槽保留为 Ghost，直到 `child_count` 归零。LRU 与到期用 60 s 粒度的时间轮。每个 ns 一把独立锁。预算（推导）：槽 96 B＋索引约 8–11 B＋日志与 claim 摊销，目标 ≤200 B/对象。
- **持久化决策**（格式见 §3.2）：
  - **WAL**：每 ns 每 ≤1 s 或每满 4 MiB 成组提交一个只创建不覆盖的对象。记录携带 `at_ms`，重放取 `min(at_ms, now)`（现状一律用当前时间，`crates/kvs3-kvcat/src/snapshot.rs:212`）。
  - **Checkpoint**：按键首字节分 256 片，逐片模糊复制，锁外编码。10M 对象约 1.28 GB，每片约 5 MB；4,096 s 轮完一遍，平均写入 0.31 MB/s（推导）。WAL 积压达 256 MiB 或 4,096 段时加速。每条对象带 `mod_seq`，重放跳过 `seq ≤ mod_seq` 的记录。
  - **MANIFEST**：以 If-Match 条件写更新，另留最近 4 代副本；任何一代仍被引用的分片与 WAL 不删除。
  - **应答时机**：publish 先应答、≤1 s 内落盘，未落盘部分由引擎重放（§3.4）；删除意图、权重 epoch、开关规则先落盘后生效。
  - **时间线**：每次取得写者身份产生新 `timeline`（＝`writer_epoch`）和 `fork_seq`（恢复到的最后一个 seq）；引擎只在本地 seq > `fork_seq` 时重载快照。MANIFEST 保留最近 16 次切换（`history`），服务端按请求方的时间线取其后各次切换的最小值，引擎错过中间一次切换也不会漏判。
- **可仿真**：目录内核与持久化的新代码只经 `crates/kvs3-kvcat/src/env.rs` 的具体类型 `Env` 取墙钟、`CLOCK_BOOTTIME` 与随机数，派生任务、隔离线程与 CPU 密集段也由它执行（生产为 `spawn_blocking`，仿真就地执行）；容器用 `Map`、`Set` 别名；`crates/kvs3-kvcat/src/main.rs` 的后台循环移入库函数 `runtime::run`。EN-20 靠这一层让生产代码确定性地运行。
- **否决**：本机 SQLite 或 RocksDB（备机与灾备都要另解复制问题）；外部一致性服务（新增一个需要运维的单点）；继续整表持久化（RC-25 的根因）。

### ADR-12 写者租约与日志位置围栏

- **背景**：state 与 WAL 都是无条件写（`crates/kvs3-kvcat/src/snapshot.rs:381`、`crates/kvs3-kvcat/src/snapshot.rs:610`）；epoch 文件首次创建时 `if_match` 为 None，同样是无条件写（`crates/kvs3-kvcat/src/state.rs:2404-2412`）；存储抽象的默认实现还会静默丢弃条件（`crates/kvs3-common/src/s3/mod.rs:203-213`）。
- **决策**：租约负责快，围栏负责对。
  - **租约**：每桶一个 `LEASE` 对象。主每 2 s 以 If-Match 续租，有效期自续租请求发出起 5 s（`CLOCK_BOOTTIME`）。到期先挂起：停止一切写出、读照常，续租成功即原地恢复；证实丢失（条件写冲突且 nonce 不是自己的，或遇到更高的 `writer_epoch`）才退出进程，以备机身份重来。备观察到 ETag 6 s 未变才以 If-Match 接管。正常退出写 `released`，或同机 `flock` 已释放且锁文件内的 nonce 与 `LEASE` 相同时，可立即接管。`LEASE` 首次创建（含误删后重建）时 `writer_epoch` 取当前 Unix 秒，其后每次接管加一，时间线因此只增不减。
  - **围栏**：每个 ns 的 WAL 以 `If-None-Match: *` 创建，`wal_id` 逐一递增。新主取得租约后，先以 If-Match 推进 MANIFEST 的 `writer_epoch`，再在下一个位置写入 FENCE 记录。若 412 则读出该对象：nonce 是自己的即已成功；是旧主的普通记录则重放并前移；是更高 `writer_epoch` 的 FENCE 则退位。旧主此后在该位置的写必然 412，随即自停。同一位置的重试必须发送相同字节，得到 200 后须再查一次租约才算落盘。只有 404 才表示日志结束，其他错误一律重试或判 `truncated`。
  - **留存**：被 checkpoint 取代的 WAL 与 FENCE 至少保留 1,800 s。SigV4 请求在 900 s 时钟偏差内有效（`rustfs-1.1.0:crates/e2e_test/src/negative_sigv4_test.rs:1407-1420`），留存须超过它，否则迟到的旧写会落在已清空的位置上而显得成功。`wal_floor` 只增不减。
  - **接管隔离**：接管后 20 s 内，对 Tomb、Deleting 和最近 60 s 内有过删除意图或 PURGE 的键不授予 claim，也不发起任何数据桶删除。删除请求另用 10 s 有效期的预签名查询串，签名时刻取自查租约之前，所以旧主停在“查租约”与“发出删除”之间再久，恢复后发出的请求也已过期【待核实：RustFS 对过期预签名 `POST ?delete` 的处理，AV04-R1】。20 s 用来覆盖服务端执行一批删除的时间：RustFS 把删除放进独立任务，断连后仍会做完（`rustfs-1.1.0:rustfs/src/app/object/delete.rs:701`）。剩余窗口是一批删除在服务端执行超过 13 s，后果只是误删个别对象，读侧按 miss 处理并由 absent 上报纠正。
  - **首次创建**：`LEASE`、`MANIFEST`、`RULES`、`_epoch`、descriptor 的首次写入一律 `If-None-Match: *`。RustFS 对不存在的对象执行 If-Match（含 `*`）返回 404 NoSuchKey 而不是 412（`rustfs-1.1.0:crates/e2e_test/src/reliant/conditional_writes.rs:172-181`），If-None-Match 只接受 `*`，给 ETag 返回 501；读改写循环须把 404 当作“对象丢失，走只创建路径”。RustFS 在提交锁内检查写前提条件（`rustfs-1.1.0:crates/ecstore/src/set_disk/ops/object.rs:6038-6042`）；lockless 缓存桶不提供该保证（`rustfs-1.1.0:crates/ecstore/src/bucket/lockless_cache.rs:24-27`），所以元数据桶不得设为 lockless。
  - **v1 期间**：state 与 WAL 段的写入同样改为条件写（AV-03）。取得租约后须重新列举各 ns 的 `wal/` 补放新增段，再更换 `state_id` 全量写出一次，成功之前该 ns 只读：v1 的增量段不改变 `state-latest` 的 ETag，只比对 ETag 会漏掉旧主最后的写入。此后遇到冲突且不是自己所写，即停写退出。
  - **自检**：启动时实测一次双写竞争。不通过则 `fencing_mode=degraded`：只允许单实例加 `flock`，禁止热备与 `state_format=v2`。
- **恢复时间**（推导）：观察延迟 1 s＋等待 6 s＋接管与尾部重放 ≤1 s＋引擎发现 ≤1 s＝≤9 s；同机进程崩溃走 `flock` 路径约 2 s。
- **否决**：只用租约（进程长暂停后恢复仍会写出）；只用 epoch 比对（检查与写入之间有窗口）。

### ADR-13 热备放置、用量计量与多桶

- **背景**：用量来自本机 `statvfs`，`volumes` 为空时直接返回 0（`crates/kvs3-kvcat/src/dwpd.rs:266-268`）；写量计量把挂载点当设备传给 `nvme smart-log`（`crates/kvs3-kvcat/src/dwpd.rs:253`），恒读不到。
- **决策**：主备两个 kvcat 都部署在存储主机上，备机持续跟读 WAL。异机备机只有在 `usage_source=accounted`（以主最后一次 `statvfs` 标定，再按自身账目累计）下才允许继续写，否则接管后只读停写。用量取 `statvfs`，写量取 `/sys/dev/block/{主}:{次}/stat`，都不需要特权；挂载点与设备分列为 `usage_volumes` 与 `smart_devices`，后者缺省由挂载点推导。失败的来源数超过总数的 1/10（向下取整）且持续 30 s 即停写告警；不超过时只告警，用其余读数计算：RustFS 每 10 盘一组、EC:2，坏一两块盘时仍可写。两种情形读都照常。一个 kvcat 进程管理本机全部模型桶，链路、GET 与 PUT 许可、写预算、容量水位按整机计算，再按各桶 `weight` 与 `min_share` 分配。
- **否决**：用 RustFS 的 storageinfo 接口取用量（需要管理员凭据，`rustfs-1.1.0:rustfs/src/admin/route_policy.rs:334`）；每桶一个 kvcat（RC-84 的成因）。

### ADR-14 对象保留与 durable 切换次序

- **背景**：默认映射把 `auto`、`session` 写成 temp（`python/kvs3/config.py:48`），kvcat 300 s 后删除（`crates/kvs3-kvcat/src/config.rs:24`）。直接改 durable，16–20 MiB 行在满写预算下 2.4–3.0 小时、1.75 MiB 行约 16 分钟就越过 64 MiB 状态上限（推导），并把换权重后仍命中旧 KV 的窗口从 5 分钟放大到约一天。
- **决策**：
  1. **R5.0 过渡**：先做权重内容指纹（CS-01），再把 TTL 提到 `max(60, min(3600, ⌊0.5×N_reload ÷ 行速率⌋ − temp_grace_s))`；减去宽限是因为宽限期内的墓碑仍占状态。`N_reload` 约 516,000，即 64 MiB 可装下的对象数（推导自实测 130 B/对象；R5.0 起 `child_count` 也写空表，实际约 100 B/对象，公式仍取保守值）。按写预算 0.996 GB/s（`crates/kvs3-kvcat/src/config.rs:293`），16 与 20 MiB 行（59.3 与 47.5 行/s）得 3,600 s，1.75 MiB 行（542 行/s）得 415 s（推导）。v1 状态期间 kvcat 另按 ns 内在场对象的平均行长算出同一公式值，取它与配置值的较小者。
  2. **R5.2 切换 durable**，前置条件缺一不可：指纹（CS-01）、写者围栏（AV-04）、紧凑内核与 v2 状态（CP-09、CP-10、CP-11，`state_format=v2`）、快照与重同步（CP-04、CP-05、CP-06）、删除状态机（CP-12，`delete_mode=on`）、计量失败关闭（AV-05）、目录仿真（EN-20）、5M 对象夜间门禁连续 3 晚全绿。
  3. 切换后容量由水位加叶子优先 LRU 控制，另设 `max_objects`（默认 10,000,000）。temp 只在引擎与 kvcat 两侧都配置同一 `temp_bucket` 时生效，宽限下限 60 s。两侧 `temp_bucket` 不一致时，CS-04 合入前挡住写入（AV-01），合入后改为按 durable 写入主桶并告警。
- **否决**：立即默认 durable（见背景）；P2 结束前维持 300 s（多数开发期内冷层没有价值，也得不到真实流量）。

### ADR-15 删除协议

- **决策**：`Present → Tomb → （宽限）→ Deleting → 已删`，每个箭头对应一条 WAL 记录（TOMB、DEL_INTENT、PURGE），**意图落盘后才发 S3 删除**。
  - 每次发布写入新的 `gen`，取自 ns 级计数器（逐槽加一会让清除后重建的新旧化身同号）；发出删除前在锁内复核 `gen` 与状态。
  - `delete_mode=on` 时的 claim 应答：Deleting 与 PURGE 尚未落盘的键答 `busy`；Tomb 因 LRU 或 TTL 产生且从未发出过删除时直接复活并答 `exists`；原因为缺失、损坏、孤儿时答 `granted`；其余 Tomb 答 `tombstoned`。`legacy` 与 `audit` 下 Tomb 一律答 `tombstoned`。
  - 被明确拒绝的键按 5→300 s 退避一直重试；结果未知的键保持 Deleting，按 1→30 s 重发。30 分钟未成功计入 `gc_parked_keys` 并告警（现状 10 次后永久搁置，`crates/kvs3-kvcat/src/state.rs:606`）。
  - 接管隔离期内，Deleting 键收到 publish 时转回 Present；接管后重放的、目录里没有的发布照收，不要求 claim。二者都在隔离期满后以一次 HEAD 复核。
  - 对账发现的孤儿走同一状态机，不再整轮结束后盲删。所有删除键只能由 CP-01 的 `DeletableKey` 断言构造（现状无法解析的键会按原样删除，`crates/kvs3-kvcat/src/gc.rs:17-22`）。`delete_mode=audit` 时新逻辑只计算并记录、实际删除仍走旧路径，连续 3 晚零误判后切 `on`。
- **v1 期间**：CP-12 先于 v2 启用，此时“落盘”指等到覆盖该墓碑的那一段 v1 WAL 写出，不强制冲刷：墓碑宽限 ≥60 s 而 v1 WAL 周期 30 s，几乎总已覆盖。
- **否决**：先删后记（崩溃后目录声称对象存在而实际已删，或误删重新发布的对象，RC-72、RC-75）。

### ADR-16 RDMA 的结算、隔离与接入

- **背景**：服务端把同一个超时 T 分别用于等待传输槽和传输本身（`rustfs-1.1.0:docs/operations/nixl-s3-over-rdma.md:43`），超时应答发出后原生写仍可能继续（`rustfs-1.1.0:crates/nixl/src/lib.rs:1017-1030`）。HEAD 只隔离一个 T 加 5 s（`crates/kvs3-engine/src/lib.rs:172-176`），偏短。此外，`dlopen("libnixl_capi.so")`（`crates/kvs3-engine/src/rdma.rs:122`）找不到 `nixl_cu13` wheel 私有目录 `.nixl_cu13.mesonpy.libs/` 里的库，会静默回落 HTTP（实测：1.5.2 wheel 文件清单）。
- **结算规则**：
  1. 收到带 `x-amz-rdma-reply` 的成功应答：已结算。服务端在最后一个原生传输完成后才发送它（`rustfs-1.1.0:docs/operations/nixl-s3-over-rdma.md:107`）。
  2. 收到 403、404，或不带该头的普通 HTTP 正文（服务端拒绝了 RDMA）：已结算，此时传输尚未开始。
  3. 其余一律未决：引擎内只隔离该行槽位，该作业立即停发。vLLM 侧延迟释放的粒度是该作业的全部失败键（`vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:593-601`），引擎无法缩小，由立即停发与 5% 上限约束。**其他错误应答不能当作结算依据**：收尾阶段（`finish`）里某一块写失败时，服务端立即返回，不等待同一请求的其他在途写（`rustfs-1.1.0:rustfs/src/app/object/cuobject.rs:690-695`、`rustfs-1.1.0:rustfs/src/app/object/cuobject.rs:1372-1382`）；填充阶段出错则会先等全部在途写结束（`abort`，`rustfs-1.1.0:rustfs/src/app/object/cuobject.rs:701-705`、`rustfs-1.1.0:rustfs/src/app/object/cuobject.rs:787-790`）。客户端收到 5xx 时分不清是哪一种，只能按前者处理。隔离时长分两档：收到 416 或 5xx 时自应答起 `2T + 5 s`（剩余写都已投递，各自至多等槽 T、传输 T）；超时或断连时自连接以 `SO_LINGER=0` 关闭起 `max(120 s, 60 s + ⌈len/16 MiB⌉×(2T + 10 s))`，覆盖打开对象 30 s、等待暂存块 30 s 与逐块读盘、等槽、传输（推导）。T 两端统一设 10 s，即 25 s 与 120 s；后者与 RustFS 自身对废弃接收缓冲的两分钟隔离一致（`rustfs-1.1.0:docs/operations/nixl-s3-over-rdma.md:166-168`）。
- **后果**：`drain_jobs` 先等在途 RDMA 行至多 1 s 应答，再等全部隔离到期才返回（vLLM 要求此前所有延迟释放事件已触发，`vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1322-1324`），所以启用 RDMA 时 `reset_cache` 最长阻塞 121 s。隔离槽位超过主层 5% 或连续 3 次未决时，≤1 s 回落 HTTP 并冷却。
- **接入**：库按 `rdma_capi_path`、nixl wheel 私有目录、系统路径依次查找，构建期校验 `wrapper.h` 哈希。区域按 ≤32 块在后台注册，全部块完成并一次性导出元数据之后才启用，此前一律走 HTTP（`rustfs-1.1.0:docs/architecture/s3-over-rdma-llm-serving.md:48`、`rustfs-1.1.0:crates/nixl/src/remotes.rs:126`）；NIXL 代理名必须含 `boot8`，否则重启后会命中服务端缓存的旧注册。GET 通过 GW-02 之前 PUT 不走 RDMA。定时隔离假定原生写在超时后有界结束；注销对应分块的注册能否从网卡侧硬性阻断迟到写【待实测，DP-21】，若能则作为更强的保证。
- **否决**：引擎内整作业隔离（把无关的行也扣住，代价随作业增大）；以“早于 T 的错误应答”作为结算依据（见规则 3）。

### ADR-17 segment：新前缀、逐区间自校验、删除授权最后给

- **背景**：v1 段的索引只存在于目录状态中，状态丢失后健康段被当孤儿删除（RC-69）；复核用的是普通对象键，404 恒被当作确认（RC-67）；放置信息与校验值来自同一响应，空 MAC 还会跳过校验（`crates/kvs3-engine/src/get.rs:1042`）。
- **决策**：
  - v1 `seg/` 不启用、不授权。新格式用前缀 `seg2/`，HEAD 的清扫只列 `seg/{ns}/`（`crates/kvs3-kvcat/src/reconcile.rs:300`），看不到它。
  - 每段 ≤16 行，行索引（键、xxh3、可选 MAC）写入用户元数据 `kv-idx`。RustFS 的 GET 响应携带用户元数据（`rustfs-1.1.0:rustfs/src/app/object/get.rs:5092`），所以**每个区间响应都自带校验所需的全部信息**，无需段尾或 segmap 往返，也补上了放置缓存缺 MAC 的漏洞。
  - 放置信息随增量下发并本地缓存（字段见 §3.4）；未命中时每作业一次批量 `segmap`。
  - 读能力双向把关：ns 内已有段行时，未声明 `seg2_read` 的引擎注册得到 409；存在未声明该能力的存活实例时，kvcat 以 409 拒收段行的发布与收编。只查注册会留下最长一次心跳的空档。
  - 淘汰以整段为单位，不做在线压实。新的清扫与复核逻辑先跑审计模式，`seg2/*` 的删除授权在 CS-10 最后下发。
  - 带 MAC 的 16 行索引为 1,692 B，全部用户元数据约 1.9 KB，低于 S3 通行的 2 KB。RustFS 源码中未见显式检查【待实测，CS-06 首日；不通过则带 MAC 时每段上限降为 8 行】。
- **否决**：段尾索引（每次区间读多一次往返，或失去逐区间自校验）；沿用 `seg/` 前缀（旧版 kvcat 会清扫新段）。

### ADR-18 失败分类契约

- **背景**：`failures` 是 `Vec<u8>`（`crates/kvs3-engine/src/lib.rs:3391-3392`），经 PyO3 变成 `bytes`，而 Python 只识别列表与元组（`python/kvs3/vllm_tier.py:107-111`），于是正常跳过全部被报为层失败（RC-64）。
- **决策**：保留 0–7 码值，改为整数元组输出，并新增作业级 `outcome`。码到 vLLM 语义的映射见 §3.3，是唯一权威。策略性跳过与取消对 store 一律 `success=True` 且字节为 0（0 字节样本被背压检测忽略，`vllm-0.35.0:vllm/v1/kv_offload/tiering/backpressure.py:156-157`）。模板删除 `failure_threshold`：vLLM 只对内置存储层设该默认值（`vllm-0.35.0:vllm/v1/kv_offload/tiering/backpressure.py:271-272`）。
- **否决**：只在 Python 侧兼容 `bytes`（掩盖类型契约漂移，作业级结果仍无从表达）。

### ADR-19 特性容器与开关治理

- **背景**：两侧都把未知配置键当致命错误（`python/kvs3/config.py:71`、`crates/kvs3-kvcat/src/config.rs:119`），任何新键都会让二进制回滚后启动失败。
- **决策**：R5.0 先发布容错容器：tier JSON 的 `features` 对象与 kvcat TOML 的 `[features]` 表，其中未知键只告警并计数。此后新增的键、以及既有键的新取值，都只能放进容器，直到回滚下限前移。已知枚举键遇到本版本不认识的取值时，使用本版本默认值并计入 `config_clamped_total`，不拒绝加载。每个有风险的改动一个独立开关，登记负责人、翻转门禁和删除版本；到期未删由 GP-04 判红。回滚到 HEAD 仍需旧配置文件，所以配置文件按发布命名并保留上一份。
- **否决**：对所有未知键一律忽略（拼写错误会静默失效）；按发布改配置结构（每次回滚都要改配置）。

### ADR-20 身份、授权与机密性

- **背景**：实例身份是自报的，默认取 vLLM 每次启动新生成的 `engine_id`，取不到才用 `主机名:pid:dp`（`python/kvs3/compat.py:193-202`），重启即变、可重名、可冒充（RC-95）；三条链路全部明文（RC-97）。
- **决策**：身份跨重启稳定，另带每次启动随机的 `boot_id`；令牌由舰队密钥与身份派生，kvcat 无需令牌表。同 id 的新 boot 注册时，旧 boot 5 s 内仍有心跳则拒绝（409 `duplicate_instance`），否则撤销其 claim。TLS 只覆盖控制面，数据面依靠隔离网络加可选 MAC v2。密钥类型不实现 `Debug`。签名提示绑定网关生成的 `rid`，不绑定 `ctx.req_id`：vLLM 0.35.0 会追加 8 个随机字符（`vllm-0.35.0:vllm/v1/engine/input_processor.py:392`），并行采样还会加前缀（`vllm-0.35.0:vllm/v1/engine/parallel_sampling.py:102`）。具体格式见 §3.5。
- **MAC v2** 直接覆盖正文，默认关闭：keyed BLAKE3 的单核开销可能与内核拷贝同量级【待实测，SE-06】。
- **否决**：数据面 TLS（线速加密会突破 KPI-03，列为延后）；每实例独立令牌表（多一份需要同步与轮换的状态）。

### ADR-21 RustFS kv-cache 桶引擎：先定阈值再做对照

- **背景**：RustFS 1.1.0 自带 kv-cache 桶引擎，整条目存单盘、无纠删码、自带淘汰（`rustfs-1.1.0:docs/architecture/kv-cache-buckets.md:19-27`），需以 `bucket-engines` 特性构建（`rustfs-1.1.0:rustfs/Cargo.toml:90`）。它可能替代 EC 桶与本项目的一部分 GC，但仓库里没有任何比较（RC-89）。
- **决策**：EN-16 在 CP-09 开工前给出结论。五项阈值全部满足才立新决策采用：GET 吞吐 ≥EC 桶的 95%；p99 不劣化；删除回收速率 ≥10 倍；容量压力下热前缀存活率 ≥95%；对象能携带本项目的校验元数据。任一不满足则维持 EC 桶，并把数据存档。
- **否决**：直接迁移（无法配额、无列举保证，会使对账与重建失去依据）；不评估。

### ADR-22 CI 与真实组件策略

- **决策**：PR 层只用托管 runner，但必须跑真实 `_native`、真实 kvcat 与执行 IAM 的 mocks3；夜间层用自托管 CPU 机与裸机跑真实 vLLM 0.35.0、RustFS 1.1.0 和性能门禁；GPU 与 RoCE 真机每周及发布前运行。唯一的强制检查是聚合任务 `gate`，它核对每个必需任务的确切结果与 skipped 白名单。mocks3 的数字不得用于性能结论；性能差值按上限阶梯归因：L0 盘阵、L1 RustFS 本机、L2 跨机裸 TCP、L3 引擎对零拷贝对端、L4 引擎对真实 RustFS。
- **否决**：所有门禁都放到自托管机（一台机器故障就停止合入）；只用 mock（RC-42 的成因）；让 vLLM main 阻塞合入（上游变化不受本项目控制，只作预警车道）。

## 3. 共享契约

本节对六个设计分册有约束力。分册可以细化，不能改名、改型或改默认值；确需修改时先改本节与对应黄金样本（GP-07）。总规则：协议与格式只增加可选字段；会改变对端行为的变更必须先由注册握手确认能力；二进制整数一律小端，唯一例外是键：36 字节键就是 vLLM OffloadKey 的原始字节（32 B 散列＋**大端** u32 组号），在 ObjRec、WAL、SegIndexV1、MAC v2、`bf16` 中原样使用，任何模块不得重排。

### 3.1 对象键族与授权

| 键族（桶内键） | 桶 | 写入者 | 引擎账号 | kvcat 账号 |
|---|---|---|---|---|
| `kv/{ns16}/{h0h1}/{h2h3}/{hash64}-g{group}.kv` | 数据桶、temp 桶 | 引擎 | Get、Put；仅 RDMA PUT 放行后另加 Abort | Get、Delete |
| `kv/_kvs3_probe/{inst16}`（固定 16 B） | 数据桶 | 引擎 | Get、Put | （随 `kv/*`） |
| `_ns/{ns16}.json` | 数据桶 | 引擎 | Get、Put | Get（重建用） |
| `_epoch/{bucket}.json` | 元数据桶 | kvcat | —（引擎经 `GET /v1/epoch` 取得） | Get、Put |
| `_epoch.json`（旧） | 元数据桶 | — | — | Get，仅迁移期；403 不致命 |
| `kvcat-meta/{bucket}/{ns16}/state-latest.zst`、`…/wal/*.zst`、`…/snap-latest`（v1） | 元数据桶 | kvcat | 仅 `snap-latest` 可 Get | Get、Put、Delete |
| `kvcat-meta/{bucket}/{ns16}/v2/*` | 元数据桶 | kvcat | 仅 `v2/snap-latest` 可 Get | Get、Put、Delete |
| `kvcat-meta/{bucket}/LEASE` | 元数据桶 | kvcat | — | Get、Put |
| `kvcat-meta/{bucket}/RULES` | 元数据桶 | kvcat（AV-10） | — | Get、Put |
| `kvcat-meta/{bucket}/_probe/{nonce16}` | 元数据桶 | kvcat（AV-02 自检） | — | Get、Put、Delete |
| `kvcat-meta/{bucket}/v1-frozen/{ns16}/*` | 元数据桶 | kvcat（§6.2 第 3 步） | — | Get、Put、Delete |
| `seg2/{ns16}/{h0h1}/{h2h3}/{ts_ms:013}-{inst16}-{boot8}-{n}.seg` | 数据桶 | 引擎 | R5.5 起 Get、Put | R5.5 起 Get；Delete 由 CS-10 最后下发 |
| `seg/*`（v1 段） | — | 不启用 | 不授权 | 不授权 |

- 两个账号都保留数据桶 ListBucket（区分 404 与 403），kvcat 另需元数据桶 ListBucket。kvcat 现有的 `kv/*` Put 与 `_ns/*` Put 收回：生产代码不写这两处。
- kvcat 现缺元数据桶 Delete，SE-01 补上，仅限 `kvcat-meta/{bucket}/*`；该通配以显式 Deny 排除 LEASE 与 RULES 的 DeleteObject。
- 名称第二段以 `_` 开头的 `kv/` 键不是命名空间，对账、收编、重建一律忽略。元数据桶不得设为 lockless 桶。
- EN-25 起由 `ci/keyspace.toml` 生成两份 IAM 策略，本表是其内容依据。

### 3.2 对象与元数据格式

**（1）普通行对象 `kv/`**：正文与现有元数据（`crates/kvs3-engine/src/put.rs:842-857`）不变。启用 MAC v2 时新增 `kv-mac2 = {kid:8hex}:{mac:64hex}`；`kv-mac`（v1）继续可读。

**（2）MAC v2**：keyed BLAKE3-256，输入为 `"kvs3-mac-v2\0" ‖ u16 ns_len ‖ ns ‖ u16 key_len ‖ key ‖ u16 seg_len ‖ seg ‖ u32 seg_off ‖ u64 body_len ‖ body`；普通行的 `seg_len=0`、`seg_off=0`；`key` 为 36 个原始字节，`key_len=36`。密钥 K＝SHA-256(密钥文件去首尾空白后的内容)，`kid`＝SHA-256(K) 的前 4 字节；若直接取 K 的前 4 字节，会在对象元数据里公开派生密钥的一部分。

**（3）`seg2/` 段**：正文为 n 行（1–16）等长行首尾相接，同一段内必须是同一条链、同一组号上连续的行。用户元数据：`kv-seg=2`、`kv-ns`、`kv-writer`、`kv-row`（行字节数）、`kv-rows`（n）、`kv-class`、`kv-durability`、`kv-idx`＝base64(SegIndexV1)，以及 `kv-mac2-kid`（8 位十六进制，仅当索引标志 bit0＝1）。

| SegIndexV1 偏移 | 类型 | 字段 |
|---:|---|---|
| 0 / 1 / 2 / 3 | u8×4 | magic `0x53`；版本 1；n；标志（bit0＝带 MAC） |
| 4 / 8 | u32×2 | 首行 pos；每行 token 数 |
| 12 | [u8;36] | 首行父键，无父键时全 0（其后各行的父键即前一行的键） |
| 48 | n×（[u8;36]，u64[，[u8;32]]） | 键；xxh3；可选 MAC |
| 末尾 | u32 | crc32（覆盖之前全部字节） |

长度 52＋44n（带 MAC 为 52＋76n）；n=16 时 base64 后 1,008 或 1,692 B。

**（4）目录 v2** 位于 `kvcat-meta/{bucket}/{ns16}/v2/`：

| 对象 | 写法 | 内容 |
|---|---|---|
| `MANIFEST` | If-Match；首次 `If-None-Match: *` | JSON，≤64 KiB，字段见下 |
| `manifest/{generation:016x}.json` | 只创建 | 每小时一份副本，保留 4 份 |
| `ckpt/{shard:02x}/{writer_epoch:016x}-{base_seq:016x}.kc` | 只创建 | 头 64 B＋zstd（count×ObjRec＋扩展区）＋crc32 |
| `wal/{wal_id:016x}.kw` | 只创建；同一 `wal_id` 重试须发送相同字节 | 头 64 B＋zstd（记录序列）＋crc32 |
| `snap-latest` | 覆盖 | `bf16` 快照，供引擎在 kvcat 不可达时读取 |

MANIFEST 字段：`format:u16=2`、`min_reader:u16`、`features:[string]`（必须理解，遇未知项则拒绝加载该 ns 并置 Failed，不回退读 v1、不写回，其他 ns 不受影响）、`role:"primary"或"shadow"`、`life:"active"、"frozen"或"purging"`、`frozen_at_ms:u64`、`truncated:bool`、`bucket`、`ns`、`row_bytes:u64`、`writer_epoch:u64`、`timeline:u64`、`fork_seq:u64`、`history:[{t:u64,f:u64}]`（最近 ≤16 次切换：时间线与切换到它时的 fork_seq）、`generation:u64`、`wal_floor:u64`、`descriptor`、`shards:[{e,s,n,l,c}]×256`（写者 epoch、base_seq、条数、字节、crc32）、`prev:[u64]`（≤4 个保留的 generation）、`written_at_ms:u64`，以及可选的 `meter:{used,total,accounted,at_ms}`（AV-05 的用量标定值）。

| WAL 头偏移 | 类型 | 字段 |
|---:|---|---|
| 0 | [u8;8] | `"KVS3WAL2"` |
| 8 / 10 / 12 | u16 / u16 / u32 | format=1；min_reader=1；features |
| 16 / 24 | u64×2 | writer_epoch；wal_id |
| 32 / 40 | u64×2 | first_seq；last_seq |
| 48 | u64 | nonce（写者每次启动随机） |
| 56 / 60 | u32×2 | 前一段的 crc32；记录数 |

checkpoint 头同为 64 B：`"KVS3CKP2"`、format、min_reader、features、writer_epoch、base_seq、count:u32、shard:u8、rec_size:u8=128、保留:u16、ext_len:u32，其余补零。

ObjRec（128 B，checkpoint 与 PUT 记录共用）：`key[36]`（见第 3 节总规则；`hash_algo` 只允许 `sha256_cbor`，`python/kvs3/config.py:485`）、`parent[36]`、`pos:u32`、`len:u32`、`xxh3:u64`、`t_store_ms:u64`、`t_access_s:u32`、`gen:u32`（取自 ns 级计数器）、`mod_seq:u64`、`state:u8`（1 Present，2 Tomb，3 Deleting，4 Ghost）、`class:u8`（0 auto，1 session，2 shared）、`durability:u8`（0 durable，1 temp）、`flags:u8`（见下）、`tomb_at_s:u32`、`seg_ref:u32`、`seg_row:u16`、`保留:u16`。`flags`：bit0 扩展区有 MAC；bit1 有段引用；bit2 不可复活（墓碑来自 v1，或删除结果曾未知）；bit3 待复核（没有 claim 的发布，对象是否存在尚未核对）；bit4–6 墓碑原因（1 LRU，2 TTL，3 缺失，4 损坏，5 孤儿，6 管理；0 未知，按不可复活处理）。

WAL 记录：`type:u8, flags:u8, len:u16, seq:u64, at_ms:u64` 后接载荷。

| type | 名称 | 载荷 |
|---:|---|---|
| 1 | PUT | ObjRec（可带扩展） |
| 2 | TOMB | key[36]、gen:u32、reason:u8（取值同 ObjRec 墓碑原因）；记录 `flags` bit0＝不可复活 |
| 3 | DEL_INTENT | batch:u64、n:u16、n×（key[36]、gen:u32），n ≤1,000 |
| 4 | PURGE | batch:u64、n:u16、n×（key[36]、gen:u32、status:u8）。status：0 已删除；1 本不存在；2 键不合规，仅清目录；3 被明确拒绝，退回 Tomb；4 同 3，但此前有过未知结果 |
| 5 | PLACE | key[36]、seg_ref、seg_row |
| 6 | HEAT | n:u16、n×（key[36]、t_access_s:u32）；同一键 ≥60 s 才再记一次 |
| 7 / 8 / 9 | DESCRIPTOR / 保留 / RESET | JSON；type 8 读到即报错（规则改存 `RULES` 对象） |
| 10 | SEG_NEW | 段引用号:u32、段名、行数:u16、字节:u32 |
| 11 | FENCE | 新 writer_epoch:u64、nonce:u64、holder |

`LEASE`：JSON `{format:1, writer_epoch:u64, holder:string, addr:string, renewed_at_ms:u64, nonce:16hex, state:"active"或"released"}`。`writer_epoch` 是写者代次，与权重 epoch（`_epoch/{bucket}.json`）是两个概念，日志与指标中不得混用。

`RULES`：JSON `{format:1, rev:u64, rules:[…]}`，If-Match 写，首次只创建，`rev` 严格递增。规则是整机级的，而 WAL 按 ns 划分并随 ns 回收，所以不进 WAL；每个桶各存一份相同内容，加载时取 `rev` 最大者。

**（5）v1 状态**：R5.0 起 `claims`、`frontier`、`child_count` 恒写为空表 `{}`，`snapshot` 写 `null`，字段本身必须保留。前三者没有 serde 默认值（`crates/kvs3-kvcat/src/state.rs:201-205`），缺字段会使 HEAD 解析失败（`crates/kvs3-kvcat/src/snapshot.rs:1116`）并以码 2 退出（`crates/kvs3-kvcat/src/main.rs:119-121`）；`child_count` 在 HEAD 加载后必重算（`crates/kvs3-kvcat/src/state.rs:452`）。v2 的回滚路径（CP-11、EN-31）验证通过之前不得删除这些字段。`export-v1` 同样要写全 HEAD 的必填字段（含 `hits`，`crates/kvs3-kvcat/src/state.rs:138-147`）。R5 读取上限放宽到 1 GiB；写出时压缩体超过 48 MiB 告警“回滚到 HEAD 即将不可用”，超过 960 MiB 拒绝写出并保留上一份。

**（6）快照二进制**：沿用 `KVS3SNP2`（`crates/kvs3-common/src/snapfmt.rs:4-8`）。仅对请求了 `?filter=bf16` 的客户端置 flags bit1，并在 ns 字节后插入 `timeline:u64`、过滤器 kind 置 `"bf16"`、末尾追加覆盖此前全部字节的 `crc32:u32`；`bf16` 的散列输入是 36 字节原始键，不是 kid 文本。HEAD 解码器遇到未知标志会报错（`crates/kvs3-common/src/snapfmt.rs:184-186`），所以默认响应保持 `fuse16` 且不置新标志，v1 的 `snap-latest` 在 R5.4 之前继续以 `fuse16` 写出。

### 3.3 FFI 类型与失败码

`_native.Completion`（字段只增不改名）：

| 字段 | 类型 | 说明 |
|---|---|---|
| `job_id`、`ok`、`bytes`、`seconds`、`release_token` | 同现状 | `bytes` 只计实际传输；`ok[i]` 表示作业结束后该行在本层内 |
| `failures` | `tuple[int, …]` | 与 `ok` 等长；不得再返回 `bytes` |
| `outcome` | `str` | `ok`、`partial`、`stopped`、`infeasible`、`queue_expired`、`no_first_byte`、`transfer_timeout`、`skipped`、`cancelled`、`error` 之一 |
| `queue_seconds`、`service_seconds` | `float` | 排队与服务时间；`service_seconds` 用于 `JobResult.transfer_time` 与指标。vLLM 0.35.0 的背压按“现在减提交时刻”计时，不读该字段（`vllm-0.35.0:vllm/v1/kv_offload/tiering/backpressure.py:156-159`） |
| `retries` | `int` | 对象级重试次数，含换端点 |
| `finished_at` | `float` | `CLOCK_MONOTONIC` 绝对秒，与 `time.monotonic()` 同域 |
| `merged` | `bool` | 默认 false；与其他作业合并成段写入时为 true，Python 据此向 vLLM 上报 0 字节，避免整段时延被重复计入背压（CS-08） |

| 码 | 名称 | 含义 | load：该键 | store：JobResult | 计入熔断 |
|---:|---|---|---|---|---|
| 0 | OK | 成功 | 成功 | success | — |
| 1 | NOT_FOUND | 对象不存在 | 失败，上报 absent | 不出现 | 否 |
| 2 | CORRUPT | 正文摘要不符 | 失败，按键冷却并上报 | 失败 | 否 |
| 3 | TRANSIENT | 重试用尽的超时、连接错误、停滞、端点摘除、5xx、408、429 | 失败 | 失败 | 仅 5xx、408、429；其余归 `EndpointSet` |
| 4 | CANCELLED | 截止期、停止规则、排空、关闭 | 失败 | success，0 字节 | 否 |
| 5 | LOCAL | 本地错误（槽位、内存）；正文完好而 MAC 不符、kid 未知或 `require` 下缺少 `kv-mac2` | 失败，按键冷却；MAC 类**不上报损坏** | 失败 | 否 |
| 6 | CONFIG | 403、桶不存在、作业超限 | 失败 | 失败 | 否，单独告警 |
| 7 | SKIPPED | busy、tombstoned、exists、预算、策略。exists 为 `ok=true`，其余为 `ok=false` | 不出现 | success，0 字节 | 否 |

一个 store 作业同时含 OK 与 4、7 时仍为 success，字节按实际计；load 部分成功时以 `successful_keys` 返回已校验的键。

新增入口。热路径入口（`admission_probe`、`tentative_probe`、`submit_get_run`、`submit_put_run`、`stats_frame`、`drain_samples`）在 GIL 内执行，不得获取引擎全局 control 锁，探测 ≤100 µs/2,048 键；低频入口（`set_block`、`fence_drain`、`fp_request`、`submit_weights_fp`）需要 control 锁或读文件时先释放 GIL。`offsets` 为 n+1 个小端 u32；现有 packed 入口同时接受 `list[int]`（HEAD 的传法，`python/kvs3/packed.py:7-16`）与 `bytes`。
- `admission_probe(blob: bytes, offsets: bytes, start: int) -> tuple[int, int, float, int]`：返回（自 `start` 起连续存在的行数，本引擎排在其前的读字节数，`b_admit` 字节/秒，标志）。第二项不含同一调度步内已准入但尚未 `submit_load` 的加载，由调用方累加（DP-09）。标志：bit0 可读；bit1 紧随其后的键为 tentative；bit2 offer 已过期；bit3 带宽估计处于探索期；bit4 正在排空。不可读或 `start ≥ n` 时返回 `(0, 0, 0.0, 标志)`，此时只有标志有意义。
- `tentative_probe(blob: bytes, offsets: bytes, start: int) -> tuple[int, int]`：返回（自 `start` 起连续为“已存在或正在写”的行数，其中正在写的行剩余 ETA 的最大值，单位 ms）；任一行 ETA 未知则第二项为 −1，按不等待处理。
- `submit_get_packed` 增加可选关键字参数 `req16: str = ""`；`drain(cancel_queued, flush_ms=0)` 增加可选参数 `flush_ms`；`log_event(event, level, msg="", req16="", kv=None)`（EN-22）；模块函数 `engine_metric_descs()` 与 `validate_config(json)`。其余入口的签名见 `design/tier-policy.md` 2.2 节。

### 3.4 kvcat HTTP 协议

现有路由与字段不变，下表均为新增的可选字段（括号内为缺省值）。

| 消息 | 新增字段 |
|---|---|
| RegisterRequest | `caps:[string]`（[]）、`build_id:string`、`boot_id:string`、`row_bytes:u64`（0＝未声明）、`deadline_cap_ms:u64`（0）、`timeline:u64`（0） |
| Descriptor | `bucket:string`（""）顶层字段，不进入 `fields`，不参与 ns_id。引擎已在发送（`crates/kvs3-engine/src/lib.rs:1931`），kvcat 却从 `fields` 读取（`crates/kvs3-kvcat/src/state.rs:2046-2051`），所以校验从未生效 |
| RegisterResponse | `caps:[string]`、`authority:{bucket, temp_bucket, meta_bucket, temp_ttl_s, grace_s, temp_grace_s, row_bytes, state_format}`、`timeline:u64`、`fork_seq:u64`、`none_hash_fp:string?` |
| HeartbeatRequest | `boot_id`、`caps:[string]`（[]）、`hb_seq:u64`（0＝无；同一 `boot_id` 内逐次加一）、`timeline:u64`（0）、`read_used_bytes_per_s:f64`（0）、`read_backlog_bytes:u64`（0，含在途行）、`put_backlog_bytes:u64`（0）、`tentative_waiters:u32`（0）、`get_permits_held:u32?` 与 `put_permits_held:u32?`（此刻占用的上界；缺省＝不受控）、`get_permits_cap:u32?` 与 `put_permits_cap:u32?`（此刻最多用得上多少＝本地上限与拥塞窗口的较小者；缺省＝不限） |
| HeartbeatResponse | `read_offer_bytes_per_s:f64?`、`read_readers:u32?`（活跃读者数）、`get_permits:u32?`、`put_permits:u32?`（缺省＝服务端不支持；`0`＝本轮轮空）、`timeline`、`fork_seq`、`durable_seq:u64`（0）、`leader:string?`、`seg2_rows:u64`（0，该 ns 的段行数）、`seg2_ok:bool`（false，该 ns 全部存活实例都声明了 `seg2_read`） |
| Delta 查询参数 | `timeline`、`instance`、`wait_ms`（0，上限 1,000） |
| Delta | `timeline:u64`；`tentative[]` 增加 `owner16`、`eta_ms:u64`（0＝未知）、`rows:u32`（1）、`last16:string`（""）、`last_eta_ms:u64`（0） |
| ClaimRequest | `boot_id`、`est_ms:u64`（0）；`ttl_s` 夹取到 1–600 |
| PublishResponse | `seq:u64`、`timeline:u64` |
| Snapshot 查询参数 | `filter=bf16`；`newer_than:u64`，服务端快照不更新时回 304 |
| RetireResponse | `seq:u64`、`durable:bool`（retire 即时返回，是否已落盘由二者判断） |

- **能力名**：引擎侧 `snap_fuzzy`、`bf16`、`timeline`、`permits`、`publish_replay`、`seg2_read`、`mac_v2`；服务端侧 `read_offer`、`permits`、`bf16`、`timeline`、`long_poll`、`seg2_placement`（已有段表，可接受并返回放置字段）。
- **在途行分段**：带 `instance` 参数的增量请求按段得到 `tentative[]`：同一批内、请求中相邻、同一组号、都在途的一串行只下发首键，`rows`、`last16`、`last_eta_ms` 描述段长、末键与末行剩余时间；`rows ≤1` 时可省略 `last_eta_ms`，读取方取 `eta_ms`。不带 `instance` 的请求仍逐键返回。
- **时间线**：`fork_seq` 是请求方时间线之后各次切换的最小值，请求方时间线太旧或未知时为 0。带 `timeline` 的增量请求得到 200，即表示 `since` 在两条时间线的公共前缀内，引擎须在同一临界区采用应答的 `timeline` 与 `seq`。注册与心跳的 `timeline` 填引擎已完成重放与重新注册的那一条。
- **seg2 放置**：段行的发布、增量与 `segmap` 沿用现有字段 `seg`（完整的 `seg2/` 对象键）与 `seg_off`（行号 × `row_bytes`），`mac` 恒空，MAC 只在段索引里。
- **请求头**：claim、publish、release 可附 `X-KVS3-Trace: {inst16}-{job_id}`，服务端只用于日志，旧 kvcat 忽略。
- **发布重放**：引擎保留最近 4,096 条已应答的发布；`durable_seq` 越过后丢弃；`timeline` 改变时把 `seq > fork_seq` 的条目重新发布。
- **退化**：心跳响应超过 `share_ttl_s` 未更新时，引擎用 `min(本地上限, 56 ÷ 最后已知读者数)`，至少 2。

| 状态码 | 触发 | 引擎动作 |
|---:|---|---|
| 400 | 解析或范围校验失败 | 计数，不重试 |
| 401 / 403 | 令牌缺失 / 身份不符 | 告警；读继续使用本地视图 |
| 404 `unknown_ns` | `strict_ns` 下 ns 未注册 | 重新注册后重试一次 |
| 409 | 描述符、桶、行大小、实例或段能力（`fields=["seg2_read"]`）冲突 | 进入 miss-only 并告警；段发布被拒时改写为普通对象 |
| 410 `too_far_behind` 或 `timeline_changed` | 增量不可续 | 按退避重载快照；响应体保留 `error`、`oldest_seq` 以兼容 HEAD |
| 421 `not_leader` | 请求发到备机 | 切换到 `leader` |
| 503 ＋ `Retry-After` | 过载、`loading`、`standby`、`draining`、`lease_expired`（后四者写在响应体 `error`） | 过载时退避重试；其余换端点；写入跳过 |

新增路由与参数（请求体上限 8 MiB）：
- `GET /v1/readyz`（无需令牌）：`{ready:bool, reasons:[string], degraded:[string]}`，`ready=true` 回 200，否则 503。AV-03 起另有 `role`、`holder`、`addr`、`writer_epoch`，AV-05 起 `writes:bool`，AV-08 起 `buckets[]`，均可缺省。
- `GET /v1/epoch` 与 `POST /v1/admin/epoch/bump` 增加 `bucket` 参数，多桶时必填（缺失返回 400），单桶可省。
- 管理令牌下：`GET /v1/admin/instances`、`GET 与 PUT /v1/admin/rules`、`POST /v1/admin/gc/retry`、`POST /v1/admin/ns/{ns}/restore`（只表示解除冻结）、`POST /v1/admin/ns/{ns}/rollback`（请求体 `{"generation":u64,"until_ms":u64?}`，回退到旧代，AV-12）。
- `POST /v1/admin/none_hash/reset`：请求 `{"ns","none_hash_fp"?}`；200 `{"ns","old","new","agree","disagree"}`；400 格式错误；404 未知 ns；409 `{"error":"ambiguous","candidates":[{"none_hash_fp","instances"}]}`（省略指纹且没有过半者）。新值先落盘后应答。重置之后，最近上报值与之不同的实例，心跳应答 `read_enabled=write_enabled=false`，重新注册一致后解除；引擎看到 `read_enabled` 由真变假时立即重新注册一次。

### 3.5 身份、令牌与签名提示

- **实例身份**：`instance_id = {prefix}-{host}-{dp}`。`prefix` 默认取 systemd 单元名（没有则为 `vllm`），限定可见 GPU 时追加 `-g`＋散列 4 位，使同机多个服务互不同名；`dp` 取 vLLM 的 `data_parallel_index`。配置里显式给出的 `instance_id` 优先，在 `dp>0` 时追加 `-{dp}`。长度 ≤64，字符集 `[A-Za-z0-9._-]`；含其他字符或过长时规范化并追加原值散列，不报错。现状默认是每次启动新生成的 `engine_id`（`python/kvs3/compat.py:193-202`），重启即变。`boot_id` 为每次启动随机的 16 位十六进制。`inst16` 取 `SHA-256(instance_id)` 前 16 位，`boot8` 取 `boot_id` 前 8 位。
- **实例令牌**：`base64url(HMAC-SHA256(K_fleet, "kvs3-inst-v1\0" ‖ instance_id))`，经 `Authorization: Bearer` 发送并附 `X-KVS3-Instance`。kvcat 同时接受当前与前一把 `K_fleet`；各密钥文件（`auth_token_file`、`admin_token_file`、`fleet_key_file`、`gateway_hmac_key_file`）至多两行，首行为当前、次行为前一把（AV-12、SE-05）。`instance_tokens=accept` 期间旧共享令牌仍有效。
- **权重指纹 v2**：对 `config.json` 全文、索引文件全文、每个分片的文件名、大小与 safetensors 头，以及每个张量首、中、尾各 4 KiB 求散列，再与 `features.fp_extras`（quant、hf_overrides、attn_backend）的规范 JSON 一起散列，取前 16 位十六进制。字节布局与黄金样本见 CS-01。占位值 `0123456789abcdef` 与空值一律拒绝。离线工具另提供全量散列。
- **fenced 身份**（CS-05）：fenced 命名空间由（权重 epoch、kvcat generation、版本文件内容、复算指纹）决定，取代版本文件路径；epoch 只作作废计数，bump 不关闭未换权重的实例。版本文件为 JSON `{state: "loading"或"ready", version, model_fp?, in_memory?, nonce?}`，兼容纯文本。换权重须先写 `loading` 并等全部实例确认，再更新权重、重置前缀缓存（服务中必须先更新后重置，且应答 `success=true`），最后写 `ready`。`in_memory=true` 的版本在实例重启后不予采信，直到该实例亲历下一次更新。`weights_epoch=fenced` 时 `fp_verify` 不得为 off。
- **签名提示 v2**：在现有字段（`python/kvs3/hints.py:10`）上增加 `v=2` 与 `rid`（32 位十六进制）。规范串首行改为 `kvs3-hint-v2`，`rid` 追加在末行。网关同时把 `X-Request-Id` 设为同一 `rid`（vLLM 采用该头，`vllm-0.35.0:vllm/entrypoints/serve/engine/serving.py:136-145`）。校验：签名正确；`|now − ts| ≤ 60 s`；`rid` 是 `ctx.req_id` 中以 `-`、`_` 或首尾为界的完整片段；按（`nonce`，去掉随机后缀的请求号）去重，同一 `nonce` 只允许同一请求号主干下的不同子请求（`n>1` 的子请求共享同一份提示，`vllm-0.35.0:vllm/v1/engine/async_llm.py:569-576`），记录保留 120 s、至多 65,536 条。密钥按文件 mtime 缓存。租户隔离由网关写入 `cache_salt` 实现。

### 3.6 特性开关

全部位于 tier JSON 的 `features` 或 kvcat TOML 的 `[features]`。“引入→翻转”指首次出现时的默认值与改变默认值的发布。

| 开关（侧） | 取值 | 引入→翻转 | 工作项 | 翻转依据 | 旧路径删除 |
|---|---|---|---|---|---|
| `read_exec`（tier） | v1、v2 | v1→v2 @R5.1；要求 `rdma.mode=http` 且 `segment_max_chunks<2`，否则降为 v1（DP-20 起 `rdma=on` 可同用） | DP-03 | KPI-01，EN-18 | R5.3 |
| `read_stop`（tier） | bool | false→true @R5.1；依赖 `read_exec=v2` | DP-04 | KPI-08 | R5.3 |
| `admission_bw`（tier） | v1、v2 | v1→v2 @R5.1，须与 `read_exec` 同版本翻转；依赖 `read_exec=v2` 且 `read_stop=true`，否则两侧都按 v1 | DP-08、DP-09 | KPI-07 | R5.3 |
| `endpoint_health`（tier、kvcat） | off、observe、on | observe→on @R5.1 | DP-06 | KPI-43…KPI-45 | R5.3 |
| `get_retries`（tier） | 0–3 | 0→2 @R5.1；换端点不计入 | DP-05 | 截断率 <1% | 永久参数 |
| `tentative_wait_ms`（tier） | 0–2,000 | 300 @R5.1 | DP-10 | KPI-09、KPI-46 | 永久参数 |
| `rcv_lowat`、`prefault`、`cpu_auto_numa`（tier） | bool | false→true @R5.1 | DP-12 | KPI-03、KPI-04 | R5.3 |
| `write_partial_grant`（tier） | bool | false→true @R5.2 | DP-14 | KPI-11 | R5.3 |
| `hot_ready`（tier） | bool | false→true @R5.2 | DP-15 | KPI-09 | R5.3 |
| `snapshot_mode`（kvcat） | exact、auto、fuzzy | exact→auto @R5.2 | CP-04 | KPI-24 | R5.4 |
| `filter_bf16`（kvcat） | bool | false→true @R5.2 | CP-05 | KPI-24 | R5.4 |
| `state_format`（kvcat） | v1、shadow、v2 | v1→shadow→v2 @R5.2 | CP-10、CP-11 | 摘要差异 0 连续 3 晚 | v1 写路径 R5.4 |
| `lease`（kvcat） | off、warn、enforce | warn→enforce @R5.2 | AV-03 | KPI-42 | 永久 enforce |
| `delete_mode`（kvcat） | legacy、audit、on | legacy→audit→on @R5.2 | CP-12 | 零误判连续 3 晚 | R5.3 |
| `strict_parse`、`strict_ns`（kvcat） | bool | false→true @R5.2、@R5.3 | SE-02 | HEAD 引擎已退役 | R5.4 |
| `instance_tokens`（kvcat） | off、accept、require | off→accept @R5.3 | AV-09 | 全部引擎 ≥R5.3 | 永久参数 |
| `ha`（kvcat） | bool | false，按部署开启 @R5.3；前置为 `lease=enforce`、`state_format=v2`、`delete_mode=on` | AV-07 | KPI-40…KPI-42 | 永久参数 |
| `control_tls`（两侧） | off、on | off，按部署开启 @R5.3 | SE-03 | 握手用例 | 永久参数 |
| `seg2_read`、`seg2_write`（tier） | bool | false；读先于写放开 @R5.5 | CS-06、CS-08 | EN-33 | 永久参数 |
| `seg2_delete`（kvcat） | audit、on | audit→on @R5.5 | CS-10 | 零误判连续 7 晚 | 永久 on |
| `rdma`（tier） | off、on | off，GW-02 达标后按部署开启 | DP-20 | KPI-12 | 永久参数 |
| `mac_v2`（tier） | off、write、require | off，按部署开启 @R5.5 | SE-06 | EN-33 | 永久参数 |
| `read_focus`（kvcat） | off、on | off | DP-18 | 平均 TTFT 改善 ≥10% | 不达标即删 |
| `segment_v1_unsafe`（tier、kvcat）、`rdma_unsafe`、`prefetch_unsafe`、`fenced_unversioned_unsafe`（tier） | bool | false | EN-04、CP-01 | 仅供测试 | 各自替代品放开时 |

治理：每个开关在 `ci/features.toml` 登记负责人、翻转门禁与删除版本，GP-04 检查文档、代码、登记三方一致，到期未删判红。翻转默认值必须单独成 PR，便于单独回退。

### 3.7 配置键与默认值

**改变默认值的既有键**

| 键 | HEAD | 新值 | 发布 | 说明 |
|---|---|---|---|---|
| `read_policy.gamma` | 1.2 | 0.85 | R5.0 | HEAD 的下限为 0.8（`python/kvs3/config.py:533`），旧二进制可加载；`>0.95×deadline_beta` 时夹取并告警 |
| `backpressure.failure_threshold`（模板） | 3 | 删除 | R5.0 | 见 ADR-18 |
| `io.max_inflight_puts` | 超出 `28÷fleet_size` 时报错 | 夹取到 ≥1 并告警 | R5.0 | RC-80 |
| `breaker.p99_s` | 2.0 | 解析但忽略 | R5.1 | ADR-06 |
| `write_policy.durability_by_class` | auto、session 为 temp | 全部 durable | R5.2 | CS-04 |
| kvcat `temp_ttl_s` | 300 | `max(60, min(3600, ⌊0.5×516000 ÷ 行速率⌋ − temp_grace_s))` | R5.0 | 行速率＝写预算 ÷ 行大小；`kvs3.tools.configure` 计算并写入模板。v1 状态期间 kvcat 另按 ns 内平均行长算出同一值，取较小者 |
| kvcat `temp_grace_s` | 5 | 60；R5.2 起低于 60 拒绝启动 | R5.0 | RC-70 |

**`features` 内的新参数**（非开关）

| 键（侧） | 类型与默认值 | 工作项 |
|---|---|---|
| `catalog_urls`（tier） | [string]，默认空＝沿用 `catalog_url` | AV-07 |
| `rdma_capi_path`（tier） | string，默认空＝自动发现 | DP-19 |
| `rdma_server_timeout_s`（tier） | 整数 1–60，默认 10；须与服务端 `RUSTFS_NIXL_TRANSFER_TIMEOUT_SECS` 相同 | DP-20 |
| `get_permits_total`、`put_permits_total`（kvcat） | 整数，默认 56、28；0＝不下发 | DP-07、AV-11 |
| `usage_volumes`、`smart_devices`（kvcat） | [string]；前者缺省取现有 `volumes`，后者缺省由挂载点的设备号推导，推导不出才按写量计量失败处理 | AV-05 |
| `usage_source`（kvcat） | `statvfs`（默认）或 `accounted` | AV-05 |
| `delta_log_max_changes`（kvcat） | u64，默认 131,072；启用 `snapshot_mode=auto` 后取代 `delta_log_capacity` | CP-04 |
| `max_objects`（kvcat） | u64，默认 10,000,000。淘汰看 Present（越过即淘汰到 95%）；写入控制看 Present＋Tomb＋Deleting＋Ghost：1.0–1.05 倍之间把写授予收紧到近 10 分钟的删除速率，1.1 倍关闭写入，回落到 1.05 倍恢复 | CS-04 |
| `buckets`（kvcat） | 表：`name`、`temp_bucket`、`row_bytes`、`weight`＝1.0、`min_share`＝0.05 | AV-08 |
| `admin_listen`、`tls_cert`、`tls_key`（kvcat） | string；`admin_listen` 默认 `127.0.0.1:7071` | SE-03 |
| `legacy_epoch_import`（kvcat） | bool，默认 false | CP-01 |
| `ckpt_round_s`（kvcat） | u64，默认 4,096，范围 60–86,400；256 个分片 checkpoint 轮完一遍的目标时长 | CP-10 |
| `reconcile_pages_per_s`（kvcat） | u32，默认 5，范围 1–1,000 | CP-13 |
| `advertise_addr`（kvcat） | string，默认空＝`listen` 为具体地址时取它 | AV-07 |
| `fleet_key_file`（kvcat） | string，舰队密钥文件路径 | AV-09 |
| `weights_dir`（tier） | string，默认空＝自动定位 | CS-01 |
| `fp_extras`（tier） | object，默认 {}；只允许 quant、hf_overrides、attn_backend | CS-01 |
| `fp_verify`（tier） | off、on、strict，默认 on | CS-01 |
| `control_tls_ca`（tier） | string，PEM 路径，默认空 | SE-03 |
| `log_level`（tier、kvcat） | debug、info、warn、error，默认 info | EN-22 |
| `mac_key_prev_file`（tier） | string，默认空；轮换期间的上一把 MAC 密钥 | SE-06 |

环境变量只用于构建与测试：`KVS3_BIN_DIR`（测试所用二进制目录）、`KVS3_BUILD_ID`（40 位提交）。

### 3.8 指标、日志与主张登记

写法为 `名称{标签}`：以 `_total` 结尾的是 counter，以 `_seconds` 结尾的是 histogram，其余为 gauge；两个例外是 `standby_tail_lag_seconds` 与 `tls_cert_not_after_seconds`，它们是 gauge。下列除注明外均为新增；现有名称、类型与标签不变。

**tier**（前缀 `vllm:kv_offload_rustfs_`）：
- 准入与加载：`read_admission_total{decision,reason}`、`admit_bandwidth_bytes_per_s{kind}`（cap、grant、offer、admit）、`load_outcome_total{outcome}`、`cold_hit_requests_total{result}`（good、bad；§5.6 第一项 SLO 的来源）、`object_seconds{op,phase}`（queue、first_byte、body）、`get_retries_total{reason}`、`read_permits{kind}`（granted、in_use、cwnd）。
- 等待与写入：`tentative_wait_seconds`、`tentative_total{result}`、`write_rows_total{result}`（written、exists、budget、busy、unclaimed、cancelled、error）、`publish_replayed_total`。
- 视图：`catalog_timeline`、`resync_total{reason,result}`、`presence_entries{kind}`。
- 健康与身份：`endpoint_state{ep}`（0 健康、1 可疑、2 摘除）、`register_rejected_total{reason}`、`weights_state`（0 正常、1 复算中、2 不一致、3 无法复算但放行、4 未启用、5 等待外部动作、6 切换中）、`quarantined_slots`、`panics_total{component}`、`config_unknown_total`、`config_clamped_total`、`config_errors_total`、`numa_bind_failures_total`、`log_dropped_total`、`build_info{build_id,version}`。
- HEAD 已产生却被丢弃的 17 个引擎仪表按原名补登，清单见 EN-14 第 9 条。各分册标为“引擎计数器”的诊断量同样登记进 EN-14 的描述表并导出，名称以分册为准，遵守上述后缀规则。

**kvcat**（前缀 `kvs3_kvcat_`）：
- 服务：`http_requests_total{route,status}`、`http_request_seconds{route}`（`route` 取路由模板，例如 `/v1/ns/{ns}/claim`）、`overload_rejected_total{lane}`、`strict_would_reject_total{route}`、`lock_hold_seconds{lock}`、`loop_age_ms{loop}`、`panics_total{component}`、`process_resident_bytes`、`build_info{build_id,version}`、`config_unknown_total`、`log_dropped_total`。
- 目录：`ns_objects{ns,state}`、`state_bytes{ns,kind}`、`ns_load_state{ns}`（0 正常、1 截断、2 失败）、`snapshot_requests_total{ns,result}`、`snapshot_builds_total{ns,result}`、`snapshot_lag_seq{ns}`、`publish_rejected_total{reason}`、`persist_total{kind,result}`、`persist_lag_ms{ns}`、`wal_flush_seconds{ns}`、`wal_unflushed_records{ns}`、`shadow_mismatch_shards{ns}`、`seg_objects{ns,state}`、`seg_dead_bytes{ns}`。
- 写者与切换：`writer_epoch{bucket}`、`lease_state{bucket}`（0 关闭、1 备、2 主、3 挂起、4 丢失）、`fencing_mode{bucket}`（0 未知、1 正常、2 降级）、`standby_tail_lag_seconds`、`restore_seconds`。
- 删除与核对：`gc_deletes_total{result}`、`gc_parked_keys`、`quarantined_keys{ns}`、`delete_audit_mismatch_total`、`delete_key_rejected_total`、`reconcile_pages_total{result}`、`verify_total{kind,verdict}`、`reporters_isolated`。
- 容量与份额：`usage_ratio`（现有）、`meter_failures_total{source}`、`meter_sources{source,state}`、`write_gate`（位图：1 水位、2 用量计量、4 写量计量、8 租约、16 对象数）、`bucket_bytes{bucket}`、`bucket_evicted_total{bucket}`、`bucket_state{bucket}`、`read_offer_bytes_per_s{instance}`、`permits{op,kind}`。
- 规则与密钥：`rules_active`、`rules_rev`、`secret_generation{file}`、`tls_cert_not_after_seconds`、`tls_handshake_failures_total`。

标签基数上限：`ns` ≤64、`instance` ≤128，超出并入 `other`；对象键、作业号、请求号不得作标签。时延直方图统一桶：0.5、1、2、5、10、20、50、100、250、500 ms，1、2.5、5、10 s；`method_seconds` 例外，使用 10、20、50、100、200、500 µs，1、2、5、10、20、50 ms，否则看不出 `get_stats` 是否 ≤20 µs。

**日志**：每行一个 JSON（≤3 KiB），字段 `ts`、`level`、`event`、`build_id`、`instance_id`、`boot_id`、`ns`、`job_id`、`req16`、`key16`、`ep`、`status`、`s3_request_id`、`timeline`、`seq`、`latency_ms`、`suppressed`、`summary`（bool）、`msg`（≤256 字节）、`kv`（对象，≤12 个随事件登记的专有字段，值 ≤64 字节）；`req16` 与 `key16` 是散列前 16 位。限频键是（`event`，`ep`），`ep` 基数 ≤8，每键 ≤1 条/s，被抑制的条数写入下一条；进程即将结束时的最后一条不限频并同步冲刷。不得输出凭据、令牌、提示正文。

**`proof/claims.toml`** 每条：`id`、`metric`、`op`（`>=` 或 `<=`）、`value`、`unit`、`gate`、`status`（`target` 或 `proven`）、`evidence`、`build_id`、`measured_at`、`max_age_days`（默认 90）。`proven` 缺证据或过期、文档数字与登记不符，均由 GP-11 判红。夜间性能门禁只对 `proven` 条目按绝对阈值判红，`target` 条目只记录；相对基线的劣化判定与状态无关。

### 3.9 兼容矩阵

| 组合 | 承诺 |
|---|---|
| vLLM 0.35.0 | 唯一承诺支持的版本；GN-01 阻塞发布 |
| vLLM main | 预警车道；七处差异（`locality` 为枚举、位置改由接口推送、`finished_at`、发现阶段的 `lookup` 早于键上报、`materialize()` 延迟分配槽位、`HIT_PENDING` 等同 MISS、事件列表归基类）由 `compat.py` 与 tier 吸收（EN-27）；连续 14 晚全绿后写入支持矩阵 |
| RustFS 1.1.0 | 目标版本，全部功能 |
| RustFS 1.0.7（现网） | 数据面与单实例 kvcat；条件写语义未核实，自检不通过即 `fencing_mode=degraded`；RDMA 与 kv-cache 桶引擎不可用 |
| 引擎与 kvcat | 允许相差一个发布；先升 kvcat，后升引擎；降级次序相反 |
| 配置文件 | 含 `features` 的文件可被 R5.0 及以后任意版本加载；HEAD 只能加载旧文件 |
| 目录状态 | R5.0、R5.1 写出的 v1 可被 HEAD 加载（压缩体 ≤64 MiB，约 67 万对象，推导）；v2 可由 R5.2 以后任意版本加载，回到 v1 须经 `kvcat export-v1` |
| 数据对象 | `kv/` 对象在 HEAD 与全部 R5 版本间双向可读；`seg2/` 只对声明 `seg2_read` 的引擎可见：ns 内已有段行时，未声明者注册得到 409；反过来，存在未声明的存活实例时，kvcat 以 409 拒收段行的发布与收编 |

## 4. 阶段、里程碑与门禁

阶段序号即交付次序。P0 全部完成后才开始 P1；其后各阶段按依赖重叠推进，但**发布**只在该阶段准出条件全部满足后进行。各项周次由排程脚本按依赖与人力计算，周历见 §4.6，逐项周次见第 9 节。

### 4.1 阶段定义

**P0 可信底座与止血（R5.0，18 项，48.5 人日）**
- 目标：门禁可信；默认部署中立即可消除的失效全部消除。
- 工作项：EN-01…EN-09，SE-01，CP-01，CP-02，CP-03，DP-01，DP-02，AV-01，CS-01，CS-02。
- 准入：无。仓库管理员在 EN-01 完成当日开启对 `gate` 的强制检查。
- 准出：GP-01…GP-05、GP-07、GP-10 全绿且 EN-01 的三种破坏演示通过；GN-01、GN-02 连续 3 晚全绿（KPI-61 首版、KPI-62）；§5.4 的 10 条断言已在 HEAD 上变红存档；引擎与 kvcat 的 HEAD 基线入库；KPI-10 与 KPI-48 的 R5.0 部分达标；HEAD 二进制可加载 R5.0 写出的状态。
- 演示物：按文档从空桶部署，写入 10 分钟后复用命中；一个故意破坏的 PR 被拦下。

**P1 冷读可用（R5.1，21 项，77.5 人日）**
- 目标：8 实例默认部署真正提供冷读；单作业接近线速；存储故障不拖垮请求。
- 工作项：DP-03…DP-13，EN-10…EN-19。
- 准入：P0 准出。
- 准出：GP-08、GP-09、GP-11 启用；KPI-01…KPI-05、KPI-07、KPI-08、KPI-43…KPI-46、KPI-61、KPI-63、KPI-64 达标并在登记册中转为 `proven`；KPI-06 有首份真机记录；GN-01、GN-02、GN-03、GN-06 连续 3 晚全绿；`read_exec` 与 `admission_bw` 在同一发布翻转。
- 演示物：8 实例仅 1 个有负载时 32K 冷命中与重算的 TTFT 对比报告；拔掉一个端点时请求零失败。

**P2 目录规模与默认 durable（R5.2，27 项，103 人日）**
- 目标：目录到 10M 对象；写者身份有围栏；默认 durable。
- 工作项：CP-04…CP-13，SE-02，AV-02…AV-06，CS-03，CS-04，DP-14…DP-17，EN-20…EN-24。
- 准入：P0 准出；CP-09 另须 EN-16 的结论。
- 准出：KPI-09、KPI-11、KPI-20…KPI-27、KPI-42、KPI-47、KPI-48、KPI-65、KPI-66、KPI-69 与 KPI-60 的 30 天口径达标（KPI-42、KPI-47 先以 AV-04、AV-05、AV-06 的组件用例判定，KPI-66 先判 fuzz、sanitizer 与仿真；对应混沌与 soak 由 EN-29 接入；10M 档自 CP-11 合入后判定）；`state_format=shadow` 连续 3 晚差异 0；5M durable 对象的 GN-04 连续 3 晚全绿后合入 CS-04。
- 演示物：10M 目录 kill -9 后 ≤10 s 恢复服务；默认部署写入 1 h 后命中率报告。

**P3 高可用与舰队规模（R5.3，15 项，55.5 人日）**
- 目标：kvcat 无进程级单点；单台存储服务多个模型与约 100 个实例；身份、传输与权重切换可信。
- 工作项：AV-07…AV-12，SE-03，SE-04，SE-05，CS-05，EN-25…EN-29。
- 准入：P0 准出；AV-07 另须 AV-04、CP-11 完成，且 `lease=enforce` 已在测试环境运行 ≥7 天。
- 准出：KPI-40、KPI-41、KPI-49 达标；GN-06 全场景与 GN-07 连续 7 晚全绿；AV-08、AV-11 的 100 实例验收通过。
- 演示物：有流量时 kill -9 主 kvcat，请求零失败、10 s 内恢复写入。

**P4 GA（R5.4，3 项，13.5 人日）**
- 工作项：EN-30，EN-31，EN-32。
- 准入：EN-30 只依赖 P1，可提前完成，且须在候选冻结之前合入（它会改变制品字节）。P3 全部工作项合入后冻结候选：打 `-rc` 标签并切出 `release/0.5` 分支；EN-32 的证据脚本与 4 小时预演可在冻结前进行。
- 准出：GR-01…GR-04 全部满足，且证据取自同一候选制品；KPI-28、KPI-67、KPI-68 达标；除 KPI-12 外全部 KPI 在登记册中为 `proven` 且未过期。
- 演示物：验收包（证据索引、soak 报告、演练记录、遗留清单）。

**P5 条件特性（R5.5，11 项，45 人日）**
- 工作项：CS-06…CS-10，SE-06，DP-18…DP-21，EN-33。
- 准入：R5.4 候选已冻结并切出 `release/0.5` 分支。P5 的提交只进 `main`，不进候选分支，因此不影响 GA 证据；任何 P5 特性在现网的放量须等 GA 发布之后。每个特性单独准出，互不等待：seg2 看 EN-33 与 CS-10；RDMA 看 KPI-12；MAC v2 看 SE-06；集中放行看 DP-18 的 10% 阈值。任一不达标就保持关闭并归档数据。
- P5 是全计划的缓冲：前面阶段延误时先压缩或推迟 P5，不推迟 GA。

### 4.2 最小可交付子集

P0 全部加 DP-03、DP-04、DP-06、DP-07、DP-08、DP-09、DP-10。完成后 RC-01、RC-02、RC-04、RC-64 关闭，RC-03 已有等待上界（撤销失联 claim 由 DP-11 补齐），RC-63 由 3,600 s 过渡保留期缓解。默认部署在 8 实例下即可提供冷读，可作为 R5.1 的候选版交付。按排程脚本，该子集在**第 6 周**完成（推导；Rust 增至 3 人时为第 5 周）。

### 4.3 团队、负荷与工期

| 角色 | 人数 | P0 | P1 | P2 | P3 | P4 | P5 | 合计人日 | 20 周占用率 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Rust | 2 | 18.5 | 34.5 | 67 | 26.5 | 0 | 37 | 183.5 | 95% |
| Python | 1 | 10 | 13.5 | 8 | 13.5 | 0 | 0 | 45 | 46% |
| SRE | 1 | 10.5 | 15 | 10.5 | 10.5 | 7.5 | 4 | 58 | 60% |
| QA | 1 | 9.5 | 14.5 | 17.5 | 5 | 6 | 4 | 56.5 | 58% |
| 合计 | 5 | 48.5 | 77.5 | 103 | 55.5 | 13.5 | 45 | 343 | — |

- **瓶颈是 Rust**：两人几乎满负荷，没有余量吸收返工。其余角色的空闲时间用于评审、返工、值守与文档，不能折算成 Rust 产能。
- QA 角色指测试与性能工程师，要求能写 Rust；AV-02、CP-05、DP-13 三项验收主体可独立验证，由其承担。
- **日期口径**：排程脚本只计人日，EN-32 在第 16 周做完。GA 另需 7 晚门禁窗口、72 h 运行与判定的自然时间，自候选冻结（第 16 周初）起约 9 个工作日，所以 GA 下限是第 17 周末；这是无请假、无返工的数字。**对外承诺按人日排程的 1.25 倍**：GA 第 20 周（已含上述自然时间），全部 25 周。
- 到期旧路径的删除（§3.6 末列）没有单列工作项：由开关登记的负责人单独成 PR，在对应发布的候选冻结之前合入，工作量计入上述余量；逾期由 GP-04 判红。
- 备选：Rust 增至 3 人（共 6 人）时脚本结果为 15 周、GA 第 13 周。是否增员由负责人决定（§7.2）。

### 4.4 关键路径与并行

- 依赖关键链（47 人日）：EN-01 → EN-09 → EN-12 → AV-02 → CP-10 → CP-11 → AV-04 → AV-07 → EN-29 → EN-32。实际工期由 Rust 人力而非该链决定。
- P0 之后数据面（DP-03 起）与目录（CP-04、CP-07、SE-02 起）没有相互依赖，两名 Rust 各持一线；交汇点只有心跳字段（DP-07）、`EndpointSet`（DP-06）与 `caps`（§3.4）。
- 合入纪律：一个工作项一个可单独回退的变更集；默认值翻转单独成 PR；数据面与目录两侧的高风险开关不得在同一天翻转。共用文件的先后见各分册的合入次序一节。

### 4.5 设计分册与契约归属

契约的归属分册负责其实现细节与黄金样本；其他分册只引用。

| 分册 | 工作项 | 归属的契约 |
|---|---|---|
| `data-plane` | DP-02…DP-06，DP-08，DP-12…DP-15，DP-19，DP-20，AV-06，CS-06…CS-08，SE-06 | §3.2（1）–（3）、`EndpointSet`、数据面开关 |
| `tier-policy` | DP-01，DP-09，DP-10，DP-16，DP-17，EN-04，EN-14，EN-26，EN-27，CS-01，CS-02，CS-04，CS-05，SE-05 | §3.3、§3.5 的指纹与提示、tier 侧 `features` |
| `catalog` | CP-01…CP-13，SE-02，CS-03，CS-09，CS-10 | §3.2（4）–（6）（LEASE 与 FENCE 除外）、kvcat 侧 `features` |
| `fleet` | AV-01…AV-05，AV-07…AV-12，DP-07，DP-11，DP-18，SE-03 | §3.4、§3.5 的身份与令牌、LEASE、FENCE 与 RULES |
| `verification` | EN-01，EN-02，EN-05…EN-08，EN-10…EN-13，EN-18…EN-21，EN-24，EN-29，EN-32，EN-33 | 第 5 节、`proof/`、`ci/gate.py`、`crates/kvs3-sync` 的骨架、`Env` 的接口 |
| `delivery` | EN-03，EN-09，EN-15…EN-17，EN-22，EN-23，EN-25，EN-28，EN-30，EN-31，SE-01，SE-04，DP-21 | §3.1、§3.8 的日志、第 6 节、制品与部署 |

### 4.6 周历

由排程脚本按 §4.3 的人力与各工作项的依赖算出：P0 全部完成后才开始后续阶段，每周 5 个工作日，同一人同一时刻只做一项。总工期 20 周（97 个工作日）；关键依赖链 47 人日，见 §4.4。末列写在该周内完成的里程碑。

| 周 | Rust 甲 | Rust 乙 | Python | SRE | QA | 里程碑与门禁 |
|---|---|---|---|---|---|---|
| W1 | EN-02、DP-02、CP-03 | EN-08、CP-01 | EN-04、CS-01 | EN-01、SE-01 | EN-06 | `gate` 生效，开启强制检查（EN-01）；引擎 HEAD 基线入库（EN-06） |
| W2 | CP-03、AV-01 | DP-01、CP-02 | EN-05 | SE-01、EN-09、EN-03 | EN-07 | GN-01 建立（EN-05）；GN-02 建立（EN-09）；kvcat HEAD 基线入库（EN-07） |
| W3 | DP-03 | CP-02、DP-07 | CS-02、DP-09、EN-19 | EN-03、EN-13 | EN-12 | **P0 全部完成**，进入 R5.0 准出判定 |
| W4 | DP-03、DP-06 | DP-11、CP-07 | EN-19、DP-10、EN-11 | EN-13、EN-16 | EN-12、EN-10 | 读执行器合入（DP-03） |
| W5 | DP-06 | CP-07、DP-04 | EN-11、EN-14 | EN-16、EN-15、EN-17 | EN-10、DP-13、AV-02、EN-21 | GN-03、GN-04、GP-09、GP-11 建立（EN-10）；GW-01 首份记录（EN-11）；桶引擎结论（EN-16）；GP-08 建立（EN-15） |
| W6 | DP-06、DP-08、DP-12 | DP-04、DP-05 | DP-17、DP-16 | EN-17、AV-05、EN-25 | EN-21 | **最小可交付子集完成**（DP-08）；端点健康合入（DP-06）；GN-09 建立（EN-17）；GP-06、GN-10、GN-11 建立（EN-21） |
| W7 | DP-12、CP-04 | SE-02、CP-10 | DP-16、CS-05 | EN-25、EN-22 | EN-18 | **P1 全部完成**，进入 R5.1 准出判定；GN-06 数据面场景建立（EN-18）；GN-05 建立（DP-16） |
| W8 | CP-04、CP-09 | CP-10 | SE-05、EN-26 | EN-22、SE-04、EN-30 | CP-05 | 快照修复合入（CP-04）；`bf16` 合入（CP-05） |
| W9 | CP-09、CP-11 | CP-10、CP-12 | EN-26、EN-27 | EN-30 | — | WAL 与 checkpoint 合入（CP-10）；紧凑内核合入（CP-09）；签名发布演练（EN-30） |
| W10 | CP-11、AV-06 | CP-12、AV-03、CP-06 | — | EN-23 | — | v2 恢复合入，GN-04 加 10M 档，开始 shadow（CP-11）；删除状态机合入（CP-12）；写者租约合入（AV-03） |
| W11 | AV-06、CP-13 | CP-06、AV-04 | — | EN-23、EN-28 | — | 日志位置围栏合入（AV-04）；告警与看板（EN-23） |
| W12 | CP-13、DP-14 | CS-03、DP-15 | — | EN-28 | EN-20 | GN-08 目录仿真建立（EN-20）；受监管部署（EN-28） |
| W13 | DP-14、CP-08、AV-09 | DP-15、AV-07 | CS-04 | — | EN-24 | 默认 durable 翻转（CS-04，另须 GN-04 连续 3 晚全绿） |
| W14 | AV-09、AV-12、AV-11 | AV-07、AV-08 | — | EN-31 | EN-24、EN-29 | **P2 全部完成**，进入 R5.2 准出判定；热备合入（AV-07） |
| W15 | AV-11、SE-03 | AV-08、AV-10 | — | EN-31 | EN-29、EN-32 | GN-06 全集与 GN-07 建立（EN-29）；升级回滚矩阵与四项演练（EN-31） |
| W16 | SE-03、CS-06 | AV-10、DP-19、DP-20 | — | — | EN-32 | **P3 全部完成**，冻结候选并切出 `release/0.5`；P5 开工；EN-32 的人日用完 |
| W17 | CS-06、CS-09 | DP-20、CS-08 | — | DP-21 | — | 7 晚窗口、72 h 运行与判定结束，**GA（R5.4）最早发布**（自然时间，不占人日） |
| W18 | CS-09、CS-07、SE-06 | CS-08、CS-10 | — | DP-21 | — | 段级收编合入（CS-09）；读能力协商合入（CS-07）；RDMA 真机结论（DP-21） |
| W19 | SE-06 | CS-10、DP-18 | — | — | EN-33 | 段删除进入审计（CS-10）；MAC v2 合入（SE-06）；集中放行结论（DP-18） |
| W20 | — | — | — | — | EN-33 | **P5 全部完成**，三项条件特性各有放量结论（EN-33） |

“—”表示该周没有排入工作项，用于评审、值守、文档与返工。GA 不在第 16 周而在第 17 周末，原因见 §4.3 的日期口径。

## 5. 验证体系

### 5.1 分层与职责

| 层 | 内容 | 负责 |
|---|---|---|
| 单元、属性、并发模型 | 编解码与状态机转移；loom 覆盖读作业状态字、许可闸门、发布队列、快照游标（均在 `crates/kvs3-sync`）；Miri 与 ASan 覆盖槽区 `unsafe` | 改动作者（QA 维护骨架） |
| 契约与组件 | 真实 vLLM 0.35.0 × `_native`；真实 `_native` × 真实 kvcat × 双后端；格式黄金样本 | Python、QA |
| 仿真 | 目录生产代码运行在可控时钟、存储、随机源上 | QA |
| 性能 | L0–L4 上限阶梯（ADR-22），新旧版本配对比较 | QA、SRE |
| 混沌、soak、真机 | §5.5；GPU 上的 TTFT 与输出一致性；RoCE | QA、Python、SRE |

### 5.2 门禁清单

PR 门禁（每个 PR，托管 runner，汇总到 `gate`；GP-08 另每日运行）：

| 编号 | 内容 | 判红条件 | 建立于 |
|---|---|---|---|
| GP-01 | 格式、clippy `-D warnings`、ruff、mypy、shell 与工作流检查、告警规则单测、文档引用检查 | 任一告警 | EN-01 |
| GP-02 | 单元与属性测试（debug、release）、覆盖率棘轮 | 失败；违反 KPI-65 | EN-01；覆盖率 EN-24 |
| GP-03 | wheel、kvcat、mocks3 一次构建并回读 build id | 不等于任务检出的 40 位提交（PR 上为合并提交 `github.sha`）；发布制品中出现故障钩子标记或测试特性 | EN-03 |
| GP-04 | Python 单测；开关、配置、键族、指标的三方一致性 | 差集非空；开关逾期 | EN-04；键族 EN-25 |
| GP-05 | 真实 `_native` × 真实 kvcat × mocks3，两个最小权限账号，含 8 实例准入逻辑用例 | 失败；403；白名单外 skipped | EN-01；IAM 自 EN-12 |
| GP-06 | 端到端成对覆盖子集 | 失败；>5 分钟 | EN-21 |
| GP-07 | 状态、WAL、协议、索引的黄金样本；HEAD 与上一发布的二进制加载当前写出的状态 | 旧样本读不出；字节不符；旧二进制加载失败 | CP-02 |
| GP-08 | 依赖漏洞与许可证 | 未豁免命中 | EN-15 |
| GP-09 | 热函数指令数与分配数 | ≥2% 或 ≥5% | EN-10 |
| GP-10 | 每个 fuzz 目标 60 s | 崩溃 | EN-08 |
| GP-11 | 主张登记册 | 见 §3.8 | EN-10 |

“建立于”之前，相应 KPI 以工作项自身的验收用例判定。夜间、真机与发布门禁：

| 编号 | 内容 | 判红条件 | 频率与环境 | 建立于 |
|---|---|---|---|---|
| GN-01 | 真实 vLLM 0.35.0 契约；main 独立车道。真实 manager 上最小行为 4 KiB（主层按页对齐，`vllm-0.35.0:vllm/v1/kv_offload/cpu/shared_offload_region.py:175`），64 B 行只能用于 mock | 失败、skipped、符号差异；main 只开 issue | 每晚，自托管 CPU | EN-05 |
| GN-02 | RustFS 1.1.0：最小权限全流程、双后端语义、64 路条件写竞争 | 403（KPI-62 所列一种除外）；未豁免差异；赢家数 ≠1 | 每晚，容器 | EN-09 |
| GN-03 | 数据面 L1–L4：吞吐、CPU、尾延迟、16 实例、准入 | `proven` 条目低于登记值；相对固定基线劣化 >3%。`target` 条目只记录 | 每晚，裸机 100GbE | EN-10 |
| GN-04 | kvcat 1M、5M × 100 实例；CP-11 合入后加 10M，周日 20M（10M 对象的 v1 状态约 954 MiB，已贴近 960 MiB 的写出上限） | 同上 | 每晚，裸机 | EN-10 |
| GN-05 | 真实 manager 下每键、每步耗时 | 违反 KPI-09 | 每晚，裸机 | DP-16 |
| GN-06 | 混沌场景 | 请求失败 >0 或专项标准不达 | 每晚 | EN-18；全集 EN-29 |
| GN-07 | 1 h 加速时钟 soak 与双向审计 | RSS 斜率 ≥1%/h；偏差 >0 | 每晚 | EN-29 |
| GN-08 | loom、Miri、ASan、TSan、fuzz（每目标 ≥10 CPU 分钟）、目录仿真 | 任一报告 | 每晚 | EN-08；仿真 EN-20 |
| GN-09 | 完整镜像构建、冒烟、漏洞扫描、非 root | 高危未豁免（自有层命中须为 0，基础镜像存量按摘要登记，期限 ≤90 天）；相对基础镜像新增编译工具链 | 每晚 | EN-17 |
| GN-10 | N−1/N 升级与回滚矩阵 | 静默丢字段 | 每晚 | EN-21；全流程 EN-31 |
| GN-11 | 端到端全矩阵、10 万前缀长跑、延时复用 | 失败、skipped | 每晚 | EN-21 |
| GW-01 | GPU：TTFT、截断率、贪心输出一致性 | 低于登记值 | 每周与发布前 | EN-11 |
| GW-02 | RoCE：RDMA 吞吐、CPU、未决率 | 违反 KPI-12 | 硬件就绪后每周 | DP-21 |
| GR-01…GR-04 | 72 h soak；72 h 运行开始之前的连续 7 晚夜间门禁全绿；签名与来源校验；灾备与回退演练 | 任一不满足即不发布；GR-01、GR-02、GR-04 与 GW-01 的证据须取自同一冻结候选制品 | 发布 | EN-30…EN-32 |

### 5.3 基准方法与回归判定

1. 只测 GP-03 同一提交产出的制品，启动时回读 build id，不符即中止。唯一例外：CH-14 的精确位置变体与 CH-16 可用同一提交、同一参数另行构建的 `fault-hooks` 制品，GP-03 断言其标记字符串在故障制品中存在、在发布制品中不存在。HEAD 与各基线提交的制品由 `baseline.yml` 构建一次，作为预发布附件长期保存；包内附该提交自己的配置模板，对照运行以它为准。
2. 裸机、固定频率、CPU 隔离；网卡队列、NUMA、内核、RustFS 配置写入指纹，指纹变化即重建基线。
3. 引擎分别对零拷贝对端与真实 RustFS 测量，差值归因于服务端；首轮（含缺页）与稳态分开报告。
4. 新旧版本 ABBA 交替：6 块起步，95% 区间跨越限值时每次加 2 块，至多 12 块。夜间对照方为 `proof/baselines/current.toml` 指向的固定基线提交，PR 对照方为合并提交的第一个父提交；kvcat 的 ABBA 只在 1M 档做。取配对差的 95% bootstrap 区间：吞吐、CPU·s/GB、每键耗时的区间下界劣化 >3% 判红；p99 劣化 >10% 且连续两晚判红；冷启动、RSS、过滤器字节劣化 >5% 或越过登记值判红。
5. 共享 runner 上只判指令数与分配数，不判墙钟。

### 5.4 必须先在 HEAD 上变红的断言

| 断言 | 问题 | P0 存档项 | 长期门禁 |
|---|---|---|---|
| busy、tombstoned、预算拒绝应为 `success=True` | RC-64 | EN-05 | GN-01 |
| 最小权限下全新 kvcat 60 s 内就绪，写熔断可自愈 | RC-41 | EN-09 | GN-02 |
| 单作业 512×20 MiB ≥10.35 GB/s | RC-04 | EN-06 | GN-03 |
| 1M 对象写出后可重启 | RC-25 | EN-07 | GN-04 |
| 持续写入时 `/snapshot` 不返回 503 | RC-26 | EN-07 | GN-04 |
| 含 384 个 tentative 键时，每步整前缀存在性查询 1–2 次（P0 存档判次数，不受机器噪声影响；≤2 ms 的墙钟阈值只在 GN-05 裸机判定） | RC-03 | EN-05 | GN-05 |
| 第 4,097 个新前缀第二次出现时能写入 | RC-02 | DP-02 | GN-11 |
| 写入 10 分钟后仍命中 | RC-63 | CS-02 | GN-11 |
| 端点黑洞摘除后 TTFT ≤重算 1.1 倍 | RC-79 | EN-06 | GN-06 |
| 镜像内 build id 等于构建所用提交 | RC-54 | EN-03 | GP-03 |

登记在 `proof/red/index.toml`（字段 rc、suite、test、gate、fixed_by、archive、state=red 或 green）。`state=red` 时，pytest 用例自动加 `xfail(strict)`，性能与混沌场景由 `ci/red.py` 把失败解释为符合预期；意外变绿即判红，迫使修复者同时改登记。登记过的 xfail 不计入 KPI-60 的“白名单外 skipped”。存档必须用 HEAD 制品跑出。

### 5.5 故障注入与 soak

统一标准：请求失败 0；TTFT ≤(1+β)·T_rec；调度步 p99 升幅 ≤5%。

| 编号 | 注入 | 专项标准 | 负责项 |
|---|---|---|---|
| CH-01…CH-03 | 延迟、丢包、断连 | 准入收紧，不误熔断；CH-03 截断率 <1%，不计按规则主动结束的作业（`stopped`、`no_first_byte`、`infeasible`） | EN-18 |
| CH-04、CH-05 | 存储进程被杀、挂死 | 退化为 MISS；恢复后 ≤5 s 可读 | EN-18 |
| CH-06、CH-11 | kvcat 短时与长时停机 | 已知对象仍可读；长停机自动停写 | EN-29 |
| CH-07 | 用量越限或读数失败 | 越限或失败来源超过 1/10 时 ≤60 s 停写并告警，不超过时只告警；读照常 | EN-29 |
| CH-08、CH-09 | 正文翻转字节、读取途中删除 | 不返回错误 KV；坏对象可重写 | EN-18、EN-29 |
| CH-10 | 权重更新 | 旧权重 KV 零复用 | EN-29 |
| CH-12 | 黑洞：单端点丢包、两端点坏一、整体降速 | KPI-43、KPI-44 | EN-18 |
| CH-13 | 16 实例压满链路，无故障 | KPI-45 | EN-18 |
| CH-14 | 双写者、SIGSTOP 后恢复的旧主 | KPI-42；停在“查租约”与“发出删除”之间的轮次单独计数（ADR-12） | EN-29 |
| CH-15 | 写入方上传中 kill -9 | KPI-46 的撤销时延与额外等待 | EN-18 |
| CH-16 | control 锁、目录锁、GC 循环内 panic | KPI-47 | EN-29 |
| CH-17 | 重启期间 WAL GET 失败、LIST 超时、段损坏 | 已落盘变更丢失 0；不清扫 | EN-29 |
| CH-18 | 段开关、传输模式、版本混跑 30 分钟 | 健康行误删 0、读错 0 | EN-33 |
| CH-19 | 单实例错配 MAC 密钥、`temp_bucket`、凭据 | 健康对象墓碑 0；异常实例被隔离 | EN-29 |

夜间 soak 1 h（缩短周期参数，不改系统时钟；TTL、水位、checkpoint、切换各 ≥20 次）。发布前 72 h：70% 负载，周期参数取生产值，每小时轮换一项故障，不含需要故障制品的 CH-16，CH-14 用进程外变体。两者结束后都做目录与对象的双向审计，带“待复核”标记的条目不计入“目录有而对象无”。

### 5.6 SLO

| SLO | 目标 | 指标来源 |
|---|---|---|
| 冷命中 TTFT ≤重算 1.05 倍 | ≥99% | `cold_hit_requests_total{result}`（按模板系数估算，GW-01 每周以真机 TTFT 校准） |
| 引擎可读时间占比 | ≥99.9% | `ready`、`endpoint_state` |
| claim p99 <10 ms | ≥99% 的分钟 | `http_request_seconds` |
| 增量滞后 ≤2 s | ≥99% 的分钟 | `catalog_lag_seconds` |
| 月写入量 ≤写寿命预算 | 100% | `usage_ratio`、写量计量 |
| 由本 tier 引起的请求失败 | 0 | `panics_total`、vLLM 错误计数 |

### 5.7 覆盖率与静态分析

- 棘轮按 crate 记录，KPI-65 的“关键模块”指：读执行器、准入与预算、写路径、目录内核、持久化、围栏、删除、签名与 HTTP 解析。
- 每处 `unsafe` 须有 SAFETY 说明并被 Miri 或 ASan 用例覆盖；`unwrap` 不得出现在持锁区与请求路径（EN-24 起由 lint 判红）。
- 门禁自身质量：每个门禁登记负责人、最长间隔与误报率。误报 >2% 降为只报告，两周内修复或删除；夜间门禁超过 48 小时未运行视同红灯。

## 6. 发布、灰度、迁移与回滚

### 6.1 升级次序

| 发布 | 升级次序 | 翻转的默认值 | 并行窗口 | 可直接回退到 |
|---|---|---|---|---|
| R5.0 | kvcat → 引擎 | TTL、宽限、γ、模板去 `failure_threshold` | 无格式变化 | HEAD（换回旧配置文件） |
| R5.1 | kvcat → 引擎 | §3.6 中标 R5.1 的各项 | 新旧心跳字段并存 | R5.0 |
| R5.2 | kvcat → 引擎 → 再翻转 kvcat 开关 | §3.6 中标 R5.2 的各项；两侧日志改为单行 JSON，不双写文本；默认 durable 最后翻转 | v1 与 v2 双写（shadow） | R5.1（v2 已启用时先 `export-v1`） |
| R5.3 | kvcat → 引擎 → 令牌与 TLS | `strict_ns`、`instance_tokens=accept`；热备与 TLS 按部署开启 | 新旧令牌并存 | R5.2 |
| R5.4 | 同上 | 删除已到期的旧路径 | — | R5.3 |
| R5.5 | 全部引擎具备 `seg2_read` → 单 ns 开 `seg2_write` → 审计 → 下发删除授权 | 无（按部署开启） | `kv/` 与 `seg2/` 双读 | R5.4；ns 内已有段行时，引擎须保留 `seg2_read` |

灰度：引擎侧按 1 个实例 → 25% → 100%，每级 ≥24 h；kvcat 侧按桶逐个翻转，先小模型桶。每级开始前记录基线，结束时对照 §6.4 的触发条件。

### 6.2 v1 到 v2 的状态迁移

1. 以 `state_format=v1` 启动 R5.2，取得租约后加载 v1；只载入归属本桶的 ns，旧布局且无法确认归属的 ns 列入报告，不自动收编。
2. `shadow`：读 v1，同时写 v1 与 v2；每小时按 256 分片比较两侧的 XOR 摘要，差异计数进入 GN-04。
3. 连续 3 晚差异 0 后切 `v2`：重启后从 v2 加载并再次比对摘要，随后停写 v1。原 v1 对象复制到 `kvcat-meta/{bucket}/v1-frozen/{ns16}/` 并从原位删除，保留 14 天，以免旧二进制误用过期状态。
4. 回到 v1 一律用 `kvcat export-v1` 重新生成。压缩后约 100 B/对象：R5.1 受 960 MiB 写出上限约束，约 10M 对象；HEAD 受 64 MiB 读取上限约束，约 67 万对象（推导）。

### 6.3 回滚阶梯

| 级别 | 动作 | 生效时间目标 | 影响 |
|---|---|---|---|
| L0 停用 | 主机放置 `/run/kvs3/disable`（`crates/kvs3-engine/src/config.rs:11`，模式 0644），或用 kvcat 开关停读停写。R5.3 起容器只读挂载 `/run/kvs3`，文件存在但读不出时视为停用；R5.0–R5.2 的容器没有该挂载，须用 `docker exec` 在容器内创建 | ≤10 s | 全部重算，无错误 |
| L1 退开关 | 把对应 `features` 值改回旧值并重启该实例或 kvcat | 单实例 ≤10 分钟 | 仅该特性 |
| L2 退一个发布 | 先退引擎，后退 kvcat：回装上一发布制品，配置文件不变。退到 R5.2 及更早的镜像须先装 `pre-r5.3.conf`；需要回到 v1 时先停 kvcat，再执行 `kvcat export-v1 --all --target r5.1`；已开热备的先停 `kvcat@b` | ≤30 分钟 | 见 §6.1 末列 |
| L3 退到 HEAD | 先 L0 停用，再退引擎，最后退 kvcat：旧配置文件＋可读的 v1 状态（`kvcat export-v1 --all --target head`）；状态不可用时移走 `state-latest`，由对账从 `kv/` 对象头重新收编 | ≤2 小时 | 恢复 HEAD 的全部已知缺陷 |

回滚下限低于 R5.3 期间，令牌与 S3 凭据文件必须恰为 0600 且属运行用户，旧二进制不接受其他模式。

演练目标（EN-31、GR-04）：MANIFEST 回退一代 ≤2 分钟；清空元数据桶后由对象重建 10M 对象 ≤30 分钟；`export-v1` 往返后目录摘要一致；L2 退回上一发布 ≤30 分钟。

### 6.4 回滚触发条件

任一条件满足即停止灰度并回退到上一级：
- 由 tier 引起的请求失败 >0，或经复核确认返回过错误 KV（同时执行 L0）；
- `delete_audit_mismatch_total` >0，或审计发现健康对象被删（同时停止删除）；
- 冷命中 TTFT 超过重算 1.05 倍的比例 >1% 持续 15 分钟；
- 无端点故障时熔断或摘除发生；
- `lock_hold_seconds` p99.9 >20 ms 持续 10 分钟，或 RSS 超过预期 1.2 倍；
- 任一 SLO 燃烧率 >6 倍。

### 6.5 退出码与版本号

kvcat、`kvs3 serve` 与随附运维脚本统一：0 正常；3 证实失去写者身份；4 条件写自检退化且拿不到本机锁；70 内部错误；75 暂时失败（存储不可达、端口占用、上一实例未退尽）；78 配置错误；panic 以 SIGABRT 结束。只有 78 写入 `RestartPreventExitStatus`，该设置对 `ExecStartPre` 无效。RC-41 建议的 `RestartPreventExitStatus=2` 不采用：HEAD 用 2 表示包括存储暂不可达在内的全部失败，照做会使 kvcat 在 RustFS 停机约 4 分钟后永久停止。

发布名 R5.x 对应 workspace 版本 `0.5.x`、标签 `v0.5.x`，候选为 `v0.5.x-rc.N`；是否在 GA 改称 1.0.0 由负责人决定，不决定时沿用 `0.5.4`。

## 7. 风险登记与未决问题

### 7.1 风险

| 编号 | 风险 | 触发信号 | 应对 |
|---|---|---|---|
| R-01 | Rust 人力占用 95%，任何返工都会推迟里程碑。工时偏紧的有 DP-02（含 kvcat 半边）、CP-02、CP-06、CP-10、CP-11、CP-12；其他角色为 CS-05、EN-07、EN-20 | 周末完成量连续两周低于计划 80%；单项用时超过计划 125% | P5 先让路；对外按 1.25 倍承诺；超时项先减压测与调优，不减安全用例；增员见 §7.2 |
| R-02 | 单机吞吐受 RustFS 或网络而非引擎限制，KPI-01 不可达 | EN-13 的 L1 或 L2 低于 10.35 GB/s | 目标改按“≥0.92×min(L1, L2)”判定，并把差值列为服务端事项 |
| R-03 | 目标 CPU 上内核拷贝高于预算 | KPI-03 >0.30 而引擎用户态已达预算 | 先核对网卡队列与 NUMA；仍不足时才评估绑核线程或 RDMA |
| R-04 | 乐观准入在慢链路上造成 TTFT 回退；停止规则的收尾余量（20 ms）只在速率服从对数正态分布的模型中验证过 | KPI-06 尾部、`load_outcome_total{outcome="stopped"}` 占比 >1% | 先调大余量；仍不达标则 `read_stop` 不翻转，`admission_bw` 随之停在 v1 |
| R-05 | 读执行器并发缺陷导致写入已释放槽位 | loom、ASan 报告；真机输出不一致 | DP-03 合入门槛；GW-01 贪心一致性；L0 停用 |
| R-06 | 过渡期 3,600 s 使目录变大 12 倍，暴露 v1 的 O(N) 停顿 | `lock_hold_seconds` 上升、claim 超时 | 小行模型按公式限制 TTL；CP-07 提前 |
| R-07 | 条件写在现网 RustFS 1.0.7 上无效 | 启动自检失败 | `fencing_mode=degraded`，单实例加 `flock`；升级 1.1.0 后再开热备 |
| R-08 | v2 写路径缺陷损坏目录 | shadow 摘要差异、仿真失败 | shadow 期不读 v2；4 代副本；`rebuild` |
| R-09 | 默认 durable 后磁盘占用快速上升 | 水位 24 h 内越过 `lw` | `max_objects`、写预算、按桶水位；两侧都配置 `temp_bucket` 时可经 `durability_by_class` 退回 temp，否则须还原 CS-04 的翻转 PR |
| R-10 | 裸机只有一对，同时承担性能 PR、每晚约 3.5 小时门禁与 72 h soak；GPU 机未必按时到位 | GN-03 超过 48 h 未运行；性能 PR 排队超过 1 天 | 性能类改动停止合入；先用环回加 L3 对端做相对比较；72 h 期间登记 `paused_until` |
| R-11 | nixl wheel 的库路径或插件发现不可靠 | DP-19 启动自检失败 | 保持 HTTP；`rdma_capi_path` 显式指定 |
| R-12 | 上游 vLLM 接口变化 | main 车道失败 | 固定 0.35.0；EN-27 单独适配 |
| R-13 | 本计划的 Rust、Python 与配置片段都未编译或运行，许多数字来自源码推导与仿真模型 | 实现时与用例、模型不符 | 每项先落会变红的测试再落实现；登记册一律先记 `target`；以 GN-03、GN-04、GW-01 的实测替换模型数字 |
| R-14 | CS-04、CS-05 的主要编码在 Rust 侧而由 Python 负责人承担 | 开工前一周 Rust 评审人仍未排定 | CP-12、DP-03 的负责人分别评审删除路径与 `fence_tick` 锁次序；必要时把 CS-04 第 4–6 条并入 CP-12 |
| R-15 | 接管后旧主的一批删除在服务端执行超过 13 s，或 RustFS 不检查预签名 `POST ?delete` 的有效期 | AV04-R1 失败；EN-13 测得单批删除 p99.9 >6 s | 退回请求头签名并单独计数；下调 CP-12 的批上限；误删只表现为 MISS |
| R-16 | 单个 ns 损坏后长期降级：截断的 ns 在 CP-13 之前停止物理删除，空间只增不减；分区 epoch 文件缺失而又有 ns 处于 Failed 时，kvcat 一直不就绪 | `ns_load_state` 非 0 持续 24 h | 运维手册给出人工处置步骤（AV-12）；必要时提前 CP-13 |
| R-17 | 在线更换权重的三类误用没有本地信号：加载前就写新版本、更新前不写 `loading`、服务中先重置后更新。纯文本版本文件在“中途重启加无关重置”时，模型中仍有极少量违例；在线更新后重启的实例会一直关闭冷层，直到下一次两阶段更新 | 输出异常；`weights_state=5` 持续 10 分钟 | 部署流程只允许 `weights_version begin` 与 `commit --reset-url`，不用纯文本形式；重置、睡眠与在线更新接口要求 `VLLM_SERVER_DEV_MODE=1`，须由网关或管理网隔离 |
| R-18 | 有意接受的退化：全部端点同时拒绝连接时立即放弃存活作业，约 1.2–1.4 s 后恢复；恢复探测只读 16 B 探针对象，证明 GET 路径已通，证明不了纠删码分片可读；kvcat 整体停机期间新开始读的实例会使在途 GET 短暂超过 56；HEAD 引擎不带 `timeline`，与 v2 kvcat 混跑时重启后可能多出最长约 600 s 的 MISS | GN-06 记录的在途峰值 >64；混跑期 MISS 上升 | 都只退化为重算；先完成引擎升级再开热备 |
| R-19 | 主备 kvcat 与 RustFS 同机，整机故障时同时失效；虚拟机被挂起超过 1,800 s 时围栏的时间前提不成立 | 主机失联 | 冷层整体退化为重算，不额外承诺；部署文档禁止把 kvcat 放在会被挂起或热迁移的虚拟机上 |
| R-20 | 停机时限先被挂死的 GPU 工作进程用完，tier 收尾落空；Kubernetes 部署在 R5.4 之前没有上一发布可退 | 停机后仍有未释放 claim | claim 由 DP-11 在 5 s 内撤销；首批现网部署用 systemd 形态，Kubernetes 只用 L0、L1 |

### 7.2 未决问题

| 问题 | 由谁决定或如何判定 | 不决定时的默认做法 |
|---|---|---|
| 5 人还是 6 人（Rust 3 人，15 周） | 负责人 | 5 人 |
| 仓库管理员何时开启强制检查；第二个有写权限的账号何时到位 | 负责人 | EN-01 完成当日开启；第二个账号到位前不要求代码所有者批准，PR 可以自行修改 `ci/gate.py`，由人工抽查 |
| 裸机 100GbE 对与 GPU 机的到位时间 | 负责人 | EN-06 第一周用环回，基线标注为环回 |
| RoCE 网卡与交换机何时可用 | 负责人 | DP-19、DP-20 只做软件回环，`rdma` 保持关闭 |
| 现网 RustFS 1.0.7 的条件写语义 | EN-13 与 AV-02 自检实测 | 视为不支持 |
| RustFS 1.1.0 单机吞吐、首字节、删除速率 | EN-13 实测 | 按 KPI 目标，允许按 R-02 改判 |
| 带元数据 LIST 在百万级对象上的速率 | EN-13 实测，接口见 `rustfs-1.1.0:rustfs/src/app/bucket_usecase/listing.rs:706-712` | 重建按 30 分钟硬门限承诺 |
| 用户元数据约 1.9 KB 是否被接受；区间读在纠删码上的读放大 | CS-06 首日实测 | 带 MAC 时每段 8 行；放大 >1.5 倍且无法对齐条带时 `seg2_write` 保持关闭 |
| 过期的预签名 `POST ?delete` 是否被 RustFS 拒绝 | AV04-R1 | 退回请求头签名，删除钩子轮次按 ADR-12 单独计数 |
| 单批删除在服务端的耗时上沿；小对象 PUT 与带前缀 LIST 的时延 | EN-13 实测 | 删除批按时延自适应；WAL 间隔 1 s 不达标时放宽到 2 s，RPO 随之变为 2 s |
| 目标内核上 `SO_RCVLOWAT` 对接收窗口与可读事件的影响 | DP12-U2、DP12-P1 | `rcv_lowat` 保持关闭 |
| CUDA 版 vLLM 镜像能否在无 GPU 机器上构造 tiering manager | EN-05 首日 | GN-01 改挂 GPU 机，P0 准出受硬件到位时间影响 |
| 慢样本后 90 s 恢复准入（KPI-07）：偏差修正为 2.0 时恰在第 90 s，没有余量 | GN-03 的准入场景 | DP-08 提前首次抬升 |
| 调度线程 1 µs/键的预算余量约 35%，前提是过滤器探测 0.2–0.3 µs/键 | GN-05 | 先加大预取批次，再把计划结果缓存到请求首次被调度 |
| 强杀后内核释放 480 GiB 锁页内存的耗时，决定“≤10 s 开始重启” | EN28-1 | `RestartSec` 由 2 降到 1 |
| 目标机的 node_exporter 是否启用 systemd 收集器 | 运维，EN-23 | 未启用则 `Kvs3UnitFailed` 不可用，改用外部探活 |
| 环回能否达到 1.3 倍链路速率 | EN-06 | 环回只作相对比较，绝对值等双机到位 |
| RustFS 1.1.0 容器标签与摘要、vLLM main 每夜制品渠道、GitHub 规则集的 `integration_id`【待核实】 | EN-09、EN-19、EN-01 首日 | 分别固定首日取得的摘要、把 main 车道记为“未运行”、从检查记录读取 |
| 模板系数 a、b、h2d 与真机的偏差 | EN-11 实测 | 沿用模板值，由偏差 EWMA 修正 |
| 注销分块注册能否阻断迟到的 RDMA 写 | DP-21 实测 | 仅用 ADR-16 的定时隔离 |
| 是否向 RustFS 上游报告“写失败时不等待其余在途写即应答” | 负责人 | 不报告；本项目按 ADR-16 规则 3 自行防护 |
| 自写的 AVX2 xxh3 内核能否达到 40 GB/s/核 | DP13-P1 | 达不到则改为链接上游 C 库的运行时分派入口【待核实】 |
| 目标 CPU 上 keyed BLAKE3 的单核速率 | SE-06 实测 | MAC v2 保持关闭 |

### 7.3 明确延后

- **RC-97 的数据链路部分**：不对 S3 数据面启用 TLS。理由：线速加密会使每 GB CPU 超出 KPI-03；风险由隔离网络、最小权限账号和可选 MAC v2 控制。控制面 TLS 由 SE-03 完成。
- **RC-99 的生产网关部分**：只交付经真实 vLLM 验证的示例网关与签名库（SE-05），不承担网关产品的高可用、限流与租户管理。

## 8. 对获胜方案的修正与吸收

骨架取自获胜方案 P-91（平均 87.66 分）。下列意见均已对照源码复核；除最后两条外全部成立。

### 8.1 评委意见与处理

| 意见（提出者） | 本计划的处理 |
|---|---|
| v1 状态去掉 `claims`、`frontier` 且声明无需回滚（J1–J4） | 恒写空表，直到 v2 回滚路径验证通过（§3.2、CP-02）。依据：两字段无 serde 默认值（`crates/kvs3-kvcat/src/state.rs:203-204`） |
| 带宽估计从链路一半起步，准入自锁（J3、J4） | 从链路速率起步，30 s 无样本即上探，争用样本不计（ADR-04）。依据：5.75 GB/s 时 <42,048 token 永不准入 |
| 新开关没有前向兼容容器（J2） | R5.0 先发布 `features` 容器（ADR-19、EN-04、CP-01）。依据：`python/kvs3/config.py:71`、`crates/kvs3-kvcat/src/config.rs:119` |
| 三项高风险改动共用一个开关（J1） | 逐项独立开关（§3.6） |
| 过渡期仍是 5 分钟缓存、价值出现太晚（J3、J4） | R5.0 把 TTL 提到至多 3,600 s；给出第 6 周的最小子集（§4.2） |
| 负荷按平均数掩盖峰值，P0 链条排不下（J2–J4） | 工期由脚本按角色计算，逐阶段列出负荷与 95% 的 Rust 瓶颈（§4.3） |
| 7 人、386 人日过大（J1、J4） | 5 人、343 人日；条件特性移到 GA 之后 |
| 段放置缓存没有 MAC（J2） | 索引与 MAC 随每个 GET 响应返回（ADR-17） |
| 接收路径较浅，预缺页不检查 worker 是否已放置页面（J1、J2） | ADR-07、DP-12 |
| 未测量就放弃 `may_load_async`（J1） | DP-17 先做 A/B，达标才转正 |
| 围栏位置无最短留存、接管时墓碑无隔离（J3） | 1,800 s 留存、20 s 接管隔离（ADR-12、AV-04） |
| 全失重建目标 30 分钟（J3） | 目标 10 分钟、硬门限 30 分钟（KPI-28） |
| 签名提示与 `ctx.req_id` 比较（J4） | 绑定网关生成的 `rid`（§3.5、SE-05）。依据：`vllm-0.35.0:vllm/v1/engine/input_processor.py:392` |
| 探针修复与熔断修复分属两个阶段（J1） | 合并在 DP-02 |
| NIXL 1.6 与 1.5.2 的 ABI 不匹配（P-58 提出，四位评委采信） | **不成立**：1.5.2 与 1.6.0 的 `src/bindings/rust/wrapper.h` 逐字节相同（实测），HEAD 使用的 20 个符号与结构体布局全部一致，仅注释误导。保留绑定并加头文件哈希校验；真正的缺陷是找不到 wheel 内的库（ADR-16、DP-19） |
| “T 内收到完整应答即视为已结算”（P-58 提出，评委建议吸收） | **只对成功应答及传输开始前的 403、404 成立**：收尾阶段某一块写失败时服务端立即返回 5xx，不等待其他在途写（`rustfs-1.1.0:rustfs/src/app/object/cuobject.rs:690-695`），而客户端无法把它与“已等完才返回”的错误区分开。按 ADR-16 规则 3 隔离 |

### 8.2 从其他方案吸收的内容

| 来源 | 吸收内容 | 落点 |
|---|---|---|
| P-58 | 每 GB CPU 预算；接收循环与预缺页；边际收益停止；断点续传；RDMA 按应答结算；上限阶梯；贪心输出一致性；`doctor`；集中放行（改为实验项） | ADR-03、07、16；DP-04、05、12、18、20；EN-11、13 |
| P-42 | `features` 容器与危险特性互锁；过渡 TTL 公式；首个 RETRY 其余 MISS；两步式二次命中；开关到期治理；回滚阶梯；发布重放环；接管隔离；`max_objects`；1.1.0 写入、1.0.7 读回检查 | ADR-08、09、14、19；EN-04、CP-01、CS-02、DP-10；§6.3 |
| P-17 | 带 nonce 的只创建日志与“仅 404 为末尾”；目录确定性仿真；删除意图先落盘；shadow 摘要；审计式删除；整段淘汰；旧清扫不可见的新前缀 | ADR-11、12、15、17；CP-10…CP-12、AV-04、EN-20、CS-09、CS-10 |
| P-73 | 先标定存储上限再定目标；EC 块与行大小对齐实验；元数据内联段索引；kv-cache 桶引擎的预设阈值；带元数据 LIST 重建 | ADR-17、21；EN-13、EN-16、AV-12 |

### 8.3 冲突的取舍

- 停止规则：以 P-58 的边际收益规则为主，P-91 的固定截止期改作兜底（ADR-03）。
- 二次命中：采用 P-42 的两步式，不并入 claim（ADR-08）。
- 段索引位置：采用 P-73 的元数据内联，不用 P-91 与 P-17 的段尾索引（ADR-17）。
- RDMA 隔离时长：P-91 的 25 s 只适用于已收到错误应答的情形；超时或断连改为 120 s（ADR-16）。
- 以 S3 列举为唯一事实源（P-73）：不采用，列举时延无法满足 KPI-25；只用于重建与审计。

## 9. 工作分解结构（WBS）

> 本节与第 10 节由脚本从工作项数据生成；同一数据的机读版本见 `r5-wbs.csv`。周次按依赖关系与团队人力计算（Rust 2 人、Python 1 人、SRE 1 人、QA 1 人；P0 全部完成后才开始后续阶段；每周 5 个工作日），未计入请假与返工。

合计 **95 个工作项、343 人日，日历工期 20 周**。关键依赖链（47 人日）：EN-01 → EN-09 → EN-12 → AV-02 → CP-10 → CP-11 → AV-04 → AV-07 → EN-29 → EN-32。

| 阶段 | 工作项数 | 人日 | 周次 |
|---|---:|---:|---|
| P0 | 18 | 48.5 | W1–W3 |
| P1 | 21 | 77.5 | W3–W7 |
| P2 | 27 | 103 | W4–W14 |
| P3 | 15 | 55.5 | W6–W16 |
| P4 | 3 | 13.5 | W8–W16 |
| P5 | 11 | 45 | W16–W20 |

| 角色 | 人日 |
|---|---:|
| SRE | 58 |
| Rust | 183.5 |
| Python | 45 |
| QA | 56.5 |

| 编号 | 阶段 | 任务 | 角色 | 人日 | 周次 | 依赖 | 关闭的问题 | 验收标准 | 设计 |
|---|---|---|---|---:|---|---|---|---|---|
| EN-01 | P0 | CI 变绿并成为唯一合并入口 | SRE | 4 | W1 | — | RC-40、RC-53 | 无缓存环境连续 10 次全绿；编译错误、失败用例、缺失二进制三种破坏各使 gate 变红；白名单外 skipped 为 0；PR p95 ≤15 分钟（KPI-60）；main 只能经 PR 且 gate 通过后合入 | [verification](design/verification.md) |
| EN-02 | P0 | 内嵌测试模块外移（纯移动） | Rust | 1 | W1 | — | RC-61 | 移动前后测试名集合与通过数完全一致；engine 的 lib.rs 由 11,710 行降到 ≤4,400 行；差异中没有非测试行变更 | [verification](design/verification.md) |
| EN-04 | P0 | 特性容器与危险特性互锁（tier 侧） | Python | 2 | W1 | — | RC-59、RC-21、RC-65、RC-68、RC-80 | 未知 features 键只告警并计数；segment_max_chunks≥2、rdma 非 http、prefetch_window>0、fenced 且无版本文件四种配置在解析期被拒绝，仅对应 *_unsafe 开关放行；fleet_size=100 可加载并把 max_inflight_puts 夹取为 1 且告警 | [tier-policy](design/tier-policy.md) |
| EN-06 | P0 | 零拷贝对端、引擎基准与 HEAD 基线 | QA | 5 | W1 | — | RC-43 | 对端在环回空接收下 ≥1.3 倍链路速率，测量时自身 CPU 不饱和；同一提交 10 次重复变异系数 <1.5%；HEAD 的 512×20 MiB 单作业吞吐、整机 CPU·s/GB、缺页数入库；RC-04 与黑洞（RC-79）断言在 HEAD 上为红并存档 | [verification](design/verification.md) |
| EN-08 | P0 | loom、Miri、ASan、fuzz 骨架与 SigV4 按字节解析 | Rust | 3 | W1 | — | RC-46、RC-102 | 每个目标 PR 冒烟 60 s 无崩溃；loom 样例能抓到故意植入的提前释放；非 ASCII 输入的 SigV4 用例在 HEAD 上 panic、修复后返回错误 | [verification](design/verification.md) |
| DP-02 | P0 | 写路径止血：frontier 淘汰、即时上报、取消不计熔断与授权键探针 | Rust | 2.5 | W1 | EN-02 | RC-02、RC-05、RC-10、RC-41 | 处理 10 万个不同前缀后第二次出现写入率 ≥95% 且下降 ≤1 个百分点（KPI-10，HEAD 在 4,096 条后为 0）；计数回执 p99 ≤50 ms；1,000 次取消后写熔断仍关闭；写探针只访问授权键，熔断打开后 ≤2×open_s 恢复 | [data-plane](design/data-plane.md) |
| CS-01 | P0 | 权重内容指纹 v2 与占位值拒绝 | Python | 3 | W1 | EN-04 | RC-62 | 同名原地替换任一整张量后指纹改变；占位值在 tier 启动时被拒绝；约 140 GB 的 70B 目录计算 ≤10 s；后台复算不一致时 ≤60 s 进入 miss-only | [tier-policy](design/tier-policy.md) |
| CP-01 | P0 | kvcat 特性容器、段互锁与删除键断言 | Rust | 2 | W1 | EN-02 | RC-41、RC-59、RC-67、RC-69、RC-93 | 未知 features 键只告警；全部 S3 删除只经 DeletableKey 断言，kv/{ns}/ 规范键以外一律拒绝并计数；段清扫默认关闭，三种丢状态故障后 seg/ 对象数不减；旧 _epoch.json 返回 403 时不再退出 | [catalog](design/catalog.md) |
| CP-03 | P0 | 真直方图、路由级指标与 readyz | Rust | 3.5 | W1–W2 | EN-02 | RC-47 | 2,000 次观测后直方图计数正确（HEAD 超过 1,024 样本后失真）；现有 15 条路由都有时延与状态码指标；/v1/readyz 在加载未完成、持久化失败、写者身份丢失时返回 503 与原因 | [catalog](design/catalog.md) |
| SE-01 | P0 | RustFS 默认凭据止血与 IAM 修正 | SRE | 2 | W1–W2 | — | RC-92、RC-41 | 未设置 root 凭据或仍为公开默认值时服务单元拒绝启动；用公开默认凭据请求返回 403；§3.1 键族表每一行的允许与拒绝各有一个 IAM 用例 | [delivery](design/delivery.md) |
| DP-01 | P0 | 完成项失败码与 outcome 契约 | Rust | 1.5 | W2 | EN-02 | RC-64 | 真实 _native 的 failures 为整数元组；busy、tombstoned、预算拒绝、策略跳过、取消在 vLLM 侧均为 success=True 且字节为 0；failure_threshold=3 时连续 100 次跳过不触发背压（HEAD 为红） | [tier-policy](design/tier-policy.md) |
| EN-05 | P0 | 真实 vLLM 0.35.0 契约套件 v1 | Python | 4 | W2 | EN-01 | RC-42 | 覆盖 lookup、submit_load、submit_store、get_finished_jobs、drain_jobs、reset_cache 六个入口且 skipped 为 0；RC-64 与 RC-03 的断言在 HEAD 上为红并存档，前者在 DP-01 合入后转绿 | [verification](design/verification.md) |
| EN-07 | P0 | kvcat 规模负载器与 HEAD 基线 | QA | 4.5 | W2 | — | RC-43 | 在 HEAD 上稳定复现 RC-25（越过 64 MiB 后重启失败）与 RC-26（持续写入时 /snapshot 返回 503）并存档；10M 状态生成 ≤10 分钟；请求构成与真实引擎录制流量相差 ≤10% | [verification](design/verification.md) |
| EN-09 | P0 | 最小权限全流程门禁（RustFS 1.1.0 容器） | SRE | 3.5 | W2 | EN-01、SE-01、CP-01、DP-02 | RC-41、RC-45 | 两个最小权限账号从空桶启动到首次冷命中，403 计数为 0，只有实例读取尚不存在的快照键单独计数（KPI-62）；kvcat ≤60 s 就绪；写熔断打开后 ≤60 s 自愈；同一用例在 HEAD 上为红并存档 | [delivery](design/delivery.md) |
| CP-02 | P0 | v1 状态止血：写空表、限额、先 bind 与单 ns 隔离 | Rust | 4 | W2–W3 | CP-01 | RC-25、RC-28、RC-81 | 104 万条 frontier 加 50 万对象写出后可重启；HEAD 二进制能加载新写出的状态（回滚用例）；bind ≤1 s；一个 ns 损坏不影响其他 ns；WAL 读取失败的 ns 标记 truncated 且不清扫、不淘汰 | [catalog](design/catalog.md) |
| AV-01 | P0 | 注册握手 v1：桶绑定校验与权威配置 | Rust | 1 | W2 | EN-02 | RC-66 | 桶不一致的实例注册得到 409 并进入 miss-only，拒绝计数加一（HEAD 校验为死代码）；响应携带 §3.4 authority 全部字段；HEAD 引擎仍可注册 | [fleet](design/fleet.md) |
| EN-03 | P0 | 构建标识贯通与版本号单一来源 | SRE | 1 | W2–W3 | EN-01 | RC-54 | wheel、kvcat、mocks3、镜像四处回读的 build id 都等于构建所用的 40 位提交（HEAD 镜像内为 unknown）；既无 git 元数据又未传参时构建失败 | [delivery](design/delivery.md) |
| CS-02 | P0 | 过渡保留期与模板收紧 | Python | 1 | W3 | CS-01、CP-02、DP-01 | RC-63、RC-70、RC-08 | 模板为 temp_ttl_s 按 §3.7 公式（上限 3,600）、temp_grace_s=60、gamma=0.85 且不含 failure_threshold；16 与 20 MiB 行写入 10 分钟后复用命中率 ≥95%（KPI-48，HEAD 为 0）；1.75、16、20 MiB 三种行的稳态 v1 状态均 ≤32 MiB | [tier-policy](design/tier-policy.md) |
| DP-03 | P1 | 对象级读执行器与完成协议 | Rust | 8 | W3–W4 | DP-01、EN-06、EN-08 | RC-04、RC-07、RC-39 | 对零拷贝对端单作业 512×20 MiB ≥10.35 GB/s（KPI-01）；loom 穷举 3 对象×2 lane×取消与截止期，完成恰好一次且完成后零写入；ASan 与四种注入矩阵在合入前全绿；read_exec=v1 时行为与 HEAD 一致 | [data-plane](design/data-plane.md) |
| DP-07 | P1 | 读份额 offer 与舰队 GET 许可 | Rust | 3.5 | W3 | CP-03 | RC-01、RC-39、RC-80 | 8 实例仅 1 个有负载时其 offer ≥0.9 倍链路；N 个实例同时满需求时 offer 等于最大最小份额且总和 ≤链路；全舰队 GET 许可总和恒 ≤56；100 实例单次心跳处理 p99 ≤1 ms；HEAD 引擎忽略新字段 | [fleet](design/fleet.md) |
| DP-09 | P1 | 读准入口径 v2（tier 侧） | Python | 2.5 | W3 | EN-05、CS-02 | RC-01、RC-08 | 用例覆盖 §3.3 admission_probe 的全部标志位；否决判定 250 ms 后失效重判；γ>0.95β 时夹取并告警；偏差 EWMA 无死区且截断样本按已完成比例外推；admission_bw=v1 时行为与 HEAD 一致 | [tier-policy](design/tier-policy.md) |
| EN-12 | P1 | mocks3 语义、IAM 执行与双后端用例 | QA | 5 | W3–W4 | EN-09 | RC-45 | ≥60 条语义用例在两个后端结果一致或逐条豁免；mocks3 按随附的两份策略执行 IAM；If-Match、If-None-Match、SlowDown、Range 越界四类语义与 1.1.0 相同 | [verification](design/verification.md) |
| EN-13 | P1 | 存储上限标定、RustFS 配置 A/B 与 kvs3 doctor | SRE | 5 | W3–W4 | EN-06 | RC-43 | 给出 L0–L4 各层上限并能逐层归因；EC 块对齐、1.0.7 与 1.1.0 各有 A/B 结论，1.1.0 写入的对象能被 1.0.7 读回；doctor ≤60 s 报告各层实测值与配置问题 | [verification](design/verification.md) |
| EN-19 | P1 | 契约套件 v2：符号快照、reset 与 RETRY 语义、main 预警车道 | Python | 3 | W3–W4 | EN-05 | RC-42、RC-88 | 对 0.35.0 的符号快照差异为 0（KPI-61）；reset_cache、延迟释放、RETRY 与 MISS 混合扫描用例在真实 manager 上通过；main 车道每晚运行，失败只开 issue | [verification](design/verification.md) |
| DP-11 | P1 | claim 归属与失联撤销、分批发布、delta 长轮询 | Rust | 4 | W4 | DP-07 | RC-03 | 写入方 kill -9 后其 claim ≤5 s 撤销，跟随者额外等待 ≤min(0.5·T_rec, 300 ms) 加一个调度步（KPI-46）；有等待者时发布到可见 p99 ≤300 ms，无等待者 ≤2 s（KPI-25）；发布按 32 行或 50 ms 成批；100 个长轮询占用内存 ≤64 KiB/个 | [fleet](design/fleet.md) |
| EN-10 | P1 | 主张登记册、配对回归判定与夜间性能门禁 | QA | 4 | W4–W5 | EN-03、EN-06、EN-07 | RC-43、RC-58 | 文档中每个性能数字都能在登记册找到且未过期（KPI-63）；注入 5% 吞吐退化当晚判红；同版本 A/A 连续 20 次误报 ≤1 次（KPI-64）；性能类改动须附 ABBA 报告 | [verification](design/verification.md) |
| EN-16 | P1 | kv-cache 桶引擎对照实验 | SRE | 4 | W4–W5 | EN-13 | RC-89 | 按 ADR-21 事先写定的五项阈值给出采用或不采用的结论；结论在 CP-09 开工前归档 | [delivery](design/delivery.md) |
| DP-10 | P1 | tentative 有界等待（调度线程侧） | Python | 2.5 | W4 | EN-05 | RC-03 | 含 384 个 tentative 键的请求每步 lookup ≤2 ms（HEAD 推导约 132 ms）；单请求累计等待 ≤min(0.5·T_rec, 300 ms)；首个 tentative 键返回 RETRY、其后返回 MISS 且不写入缺失缓存 | [tier-policy](design/tier-policy.md) |
| DP-06 | P1 | 端点健康、停滞判死与熔断重定义 | Rust | 6 | W4–W6 | DP-02、DP-03、EN-06 | RC-79、RC-09 | 黑洞端点 ≤1 s 摘除且此后新请求零等待（KPI-43）；两端点坏一时吞吐 ≥健康容量的 90%、恢复后 ≤5 s 可读（KPI-44）；16 实例饱和 10 分钟误熔断 0 次（KPI-45） | [data-plane](design/data-plane.md) |
| EN-11 | P1 | 真机 TTFT 与贪心输出一致性门禁 | Python | 2.5 | W4–W5 | EN-03、EN-05 | RC-43、RC-58 | 每周产出 8K、32K、128K 的 TTFT 与重算之比及截断率（KPI-06）；冷层命中与重算的贪心输出一致率不低于两次重算之间的一致率；给出模板系数 a、b、h2d 的实测值 | [verification](design/verification.md) |
| DP-13 | P1 | 运行时分派 xxh3 与分配器裁决 | QA | 2 | W5 | EN-06 | RC-19 | 同一 wheel 在 AVX2 主机上 xxh3 ≥40 GB/s/核【待实测】，在仅 SSE2 的主机上可运行且结果逐位一致；jemalloc 与 glibc 的 A/B 收益 <3% 时不引入 | [data-plane](design/data-plane.md) |
| EN-15 | P1 | 依赖与许可证门禁、SBOM 与 pyo3 升级 | SRE | 3 | W5 | EN-01、DP-01 | RC-56 | 漏洞与许可证检查在 PR 与每日运行，未豁免命中为 0；pyo3 ≥0.24.1；wheel、kvcat、镜像各有 CycloneDX SBOM（KPI-67） | [delivery](design/delivery.md) |
| EN-14 | P1 | 引擎与调度线程指标 | Python | 3 | W5 | DP-01 | RC-48 | §3.8 中 P1 已实现的 tier 指标在真实 vLLM 的 /metrics 中全部出现（HEAD 丢 21 项）；method_seconds 覆盖六个 tier 方法；get_stats 按步平均 ≤20 µs | [tier-policy](design/tier-policy.md) |
| EN-17 | P1 | 镜像流水线门禁与生产镜像净化 | SRE | 3 | W5–W6 | EN-03 | RC-52、RC-101 | 每晚从干净检出构建镜像并冒烟；生产镜像不含 mocks3，相对基础镜像不新增编译工具链；构建上下文 ≤50 MiB；漏洞扫描高危未豁免为 0 | [delivery](design/delivery.md) |
| DP-04 | P1 | 边际收益停止、可行性裁剪与首字节预算 | Rust | 3 | W5–W6 | DP-03 | RC-07 | 6 个并发 128K 加载的平均 TTFT ≤重算的 1.0 倍、截断率 <1%（KPI-08）；截止期后到达且已校验的行计为成功（HEAD 丢弃）；首字节预算耗尽的作业 ≤500 ms 内以 no_first_byte 结束 | [data-plane](design/data-plane.md) |
| DP-08 | P1 | 引擎带宽估计器、admission_probe 与端到端准入验收 | Rust | 2.5 | W6 | DP-03、DP-07、DP-09 | RC-01 | 8 实例 1 活跃时 ≥8,192 token 的 70B 加载准入率 ≥95%（KPI-07，HEAD 门槛推导为 298,048 token）；注入一次 1 GB/s 慢样本后 ≤90 s 恢复；ETA 与实际之比 p90 在 0.8–1.2；2,048 键的 admission_probe ≤100 µs | [data-plane](design/data-plane.md) |
| DP-05 | P1 | 对象级重试与断点续传 | Rust | 3 | W6 | DP-03、DP-04、DP-06 | RC-11 | 注入 0.1% 的 503、重置、截断时 2,048 键作业截断率 <1%；续传只请求缺失字节且 xxh3 仍覆盖整行；重复传输的字节 ≤作业字节的 2%（续传计 0），出现过载信号即停止重试 | [data-plane](design/data-plane.md) |
| DP-12 | P1 | 接收循环、单看门狗、槽区预缺页与同域绑核 | Rust | 4.5 | W6–W7 | DP-04、DP-06 | RC-04、RC-19 | 对真实 RustFS：16 实例聚合 ≥10.35 GB/s（KPI-02），整机含 softirq ≤0.30 CPU·s/GB（KPI-03），稳态缺页 ≤1 次/行（KPI-04），p99 ≤3 倍均值（KPI-05）；预缺页不改变 worker 已放置页面的 NUMA 归属；大小响应混跑 10⁶ 次无挂起 | [data-plane](design/data-plane.md) |
| EN-18 | P1 | 数据面混沌套件 | QA | 3.5 | W7 | EN-12、DP-04、DP-05、DP-06、DP-08、DP-10、DP-11 | RC-46 | CH-01…CH-05、CH-08、CH-12、CH-13、CH-15 每晚自动运行且请求失败数为 0；CH-12 由 EN-06 存档的红色基线转绿 | [verification](design/verification.md) |
| CP-07 | P2 | 锁内去 O(N)、心跳原子化与过载保护 | Rust | 5 | W4–W5 | CP-03、EN-07 | RC-27、RC-37、RC-39 | 5M 对象加 100 实例负载下单次持锁 p99.9 ≤5 ms（KPI-22），claim p99 <10 ms、p99.9 <50 ms（KPI-23）；心跳不再取目录写锁；排队超限返回 503 与 Retry-After | [catalog](design/catalog.md) |
| AV-02 | P2 | 条件写原语与启动自检 | QA | 1.5 | W5 | EN-12 | RC-97、RC-78 | put_if_match 与 put_if_absent 为必须实现的方法，不支持时返回 Unsupported 而非退化为无条件写；RustFS 1.1.0 上 64 路竞争 1,000 轮恰好一个赢家；自检 ≤2 s 并写入 fencing_mode 指标 | [fleet](design/fleet.md) |
| EN-21 | P2 | 跨组件 e2e 矩阵与 NIXL 桩 | QA | 4.5 | W5–W6 | EN-12 | RC-44 | 真实 _native × 真实 kvcat × 双后端成对覆盖行大小 1.75、16、20 MiB 与类别、MAC、版本；PR 子集 ≤5 分钟；桩动态库使 RDMA FFI 的注册、投递、拒绝、超时四条路径被执行 | [verification](design/verification.md) |
| DP-17 | P2 | 移除 scratch 预取与排队期加载实验 | Python | 2.5 | W6 | DP-03、EN-11、EN-19 | RC-21、RC-24 | 删除预取路径后吞吐与准入无回退；may_load_async 的 TTFT p50 改善 ≥15% 且 ITL p99 劣化 ≤5% 才转正，否则移入 examples 并标注不受支持；探测键粒度取自运行时配置 | [tier-policy](design/tier-policy.md) |
| AV-05 | P2 | 用量与写量计量失败关闭 | SRE | 3 | W6 | CP-03 | RC-83 | 用量或写量来源失败超过 10% 且持续 30 s 时，≤60 s 内停写并告警（少于此数只告警）、读照常（KPI-47）；随附服务单元权限下写量读数非 0（HEAD 恒为 0）；计量与注入写入量相差 ≤10% | [fleet](design/fleet.md) |
| DP-16 | P2 | 调度线程 Python 热路径减法 | Python | 3 | W6–W7 | EN-14 | RC-18 | lookup、submit、poll 合计 ≤1 µs/键，每步停顿 p99 ≤2 ms，get_stats 按步平均 ≤20 µs（KPI-09） | [tier-policy](design/tier-policy.md) |
| SE-02 | P2 | kvcat 请求强类型边界与写入归属 | Rust | 4 | W7 | CP-01、CP-03 | RC-93 | 10⁶ 例属性测试中持 data token 者无法使 GC 触碰规范键以外的对象；非法请求 400 且状态不变；无有效 claim 者不能覆盖 Present；strict_ns 下未注册 ns 返回 404 | [catalog](design/catalog.md) |
| CP-04 | P2 | 快照模糊构建与按覆盖命中 | Rust | 4.5 | W7–W8 | CP-03、EN-07 | RC-26 | 5M 键（CP-11 合入后 10M）、每秒 600 次变更下 /snapshot 成功率 ≥99.9%、服务端 p99 ≤50 ms（KPI-24）；请求路径不触发构建；快照加增量后与审计器视图相比漏键 0；未声明 snap_fuzzy 的引擎不进入重复下载 | [catalog](design/catalog.md) |
| EN-22 | P2 | 结构化日志与关联 ID | SRE | 3.5 | W7–W8 | CP-03、DP-05、DP-06 | RC-50 | 生产路径 eprintln! 为 0；同类错误 100 万次输出 ≤1 条/s 并带 suppressed；一次失败加载可由 job_id 追到 S3 request_id；日志管道堵塞 60 s 时数据面吞吐不变 | [delivery](design/delivery.md) |
| CP-10 | P2 | v2 持久化写路径：WAL、分片 checkpoint 与 MANIFEST | Rust | 7 | W7–W9 | SE-02、AV-02 | RC-25、RC-85、RC-90 | 变更落 WAL ≤1 s；checkpoint 期间持锁 p99.9 ≤5 ms；任意写点注入 1,000 次 kill -9 均可恢复；遇到未知必须理解特性时拒绝加载该 ns，其他 ns 不受影响；10M 自加载（KPI-20）与 shadow 连续 3 晚差异 0 随 CP-11 判定 | [catalog](design/catalog.md) |
| CP-05 | P2 | 三路二元熔丝过滤器与格式协商 | QA | 3 | W8 | CP-04 | RC-34 | 1K–20M 键单次构建成功率 ≥99% 且 ≤3 次必成；键数 ≥35 万时 ≤2.4 B/键，更少时 ≤4.0 B/键；非成员误判率 ≤2×10⁻⁵；未请求 bf16 的旧引擎仍得到 fuse16 | [catalog](design/catalog.md) |
| CP-09 | P2 | 紧凑目录内核 | Rust | 6 | W8–W9 | SE-02、CP-07、EN-16 | RC-33 | 10M 对象稳态 ≤200 B/对象、RSS ≤2.5 GB（KPI-26）；10⁷ 步随机操作与 v1 内核结果一致；claim 与 publish 吞吐不低于 v1；一个 ns 的批量操作使其他 ns 的 p99 劣化 ≤10% | [catalog](design/catalog.md) |
| CP-12 | P2 | 删除状态机、代际复核与持续重试 | Rust | 5 | W9–W10 | CP-07、SE-02 | RC-30、RC-72、RC-75 | 意图落盘后才物理删除；重新发布与删除竞态 10⁵ 次健康对象丢失 0；连续失败后仍按退避重试，永久搁置 0（KPI-27）；delete_mode=audit 时新逻辑只记录，并与旧路径的实际删除逐项比对；万种子仿真由 EN-20 判定 | [catalog](design/catalog.md) |
| CP-11 | P2 | v2 恢复、时间线、影子比对与迁移导出 | Rust | 6 | W9–W10 | CP-09、CP-10 | RC-28、RC-81、RC-85、RC-91 | 10M 对象 ≤10 s 可服务且 RSS 峰值 ≤常驻 1.2 倍（KPI-21）；shadow 模式连续 3 晚摘要差异 0；WAL 缺段或损坏只影响该 ns 并产生新 timeline；重放保持 at_ms 原值（HEAD 重置为当前时间）；export-v1 产物可被 R5.1 加载，≤64 MiB 时也可被 HEAD 加载 | [catalog](design/catalog.md) |
| AV-03 | P2 | 写者租约（v1 与 v2 通用） | Rust | 3 | W10 | AV-02、CP-02 | RC-78 | 误起第二实例时 ≤1 s 拒绝写入并由 readyz 说明（HEAD 静默互相覆盖）；主进程 SIGSTOP 10 s 后恢复，任何写出之前先挂起，证实失去租约才退出；v1 状态写改为条件写，冲突且非自己所写即停写退出 | [fleet](design/fleet.md) |
| AV-06 | P2 | panic 边界、循环监督与引擎生命周期 | Rust | 4 | W10–W11 | DP-03 | RC-77、RC-82 | 在 control 锁、读作业、GC 循环内注入 panic 时 EngineCore 存活且引擎降级为 MISS，kvcat ≤10 s 恢复（KPI-47）；并发 start 与 close 10⁴ 次无重复初始化与泄漏；close 等待释放窗口 | [data-plane](design/data-plane.md) |
| CP-06 | P2 | 引擎重同步独立化、退避与时间线感知 | Rust | 3 | W10–W11 | CP-04 | RC-29、RC-81 | 快照接口持续失败 10 分钟时请求 ≤30 次（HEAD 每秒一次）且增量轮询不中断；timeline 改变且本地 seq 大于 fork_seq 时恰好重载一次；接受不早于当前基线的快照，漏键 0 | [catalog](design/catalog.md) |
| EN-23 | P2 | SLO、告警与看板 | SRE | 4 | W10–W11 | EN-14、AV-03、AV-05、CP-12、EN-22 | RC-49 | §5.6 的 6 项 SLO 均由现有指标计算；规则通过 promtool 单测；14.4、6、1 倍三级燃烧率告警各有一次演练记录（KPI-69）；每条 P1、P2 告警链接处置步骤 | [delivery](design/delivery.md) |
| AV-04 | P2 | 日志位置围栏、留存与接管隔离 | Rust | 3 | W11 | AV-03、CP-11 | RC-78 | 1,000 轮僵尸主与双主竞争中目录覆盖、健康对象误删均为 0（KPI-42）；接管后 20 s 内墓碑键不授予 claim、不发起删除；被取代的 WAL 至少保留 1,800 s | [fleet](design/fleet.md) |
| CP-13 | P2 | 对账分片限速与命名空间生命周期 | Rust | 3.5 | W11–W12 | CP-12 | RC-36、RC-38 | 对账默认 ≤5 页/s，10M 对象一轮 ≤1 h 且前台 claim p99 劣化 ≤5%；ns 只由注册创建，删除前冻结且 7 天内可恢复；逐键删除错误不再被当作成功 | [catalog](design/catalog.md) |
| CS-03 | P2 | 损坏裁决读正文、按键冷却与上报方隔离 | Rust | 2.5 | W12 | CP-12 | RC-71 | 正文翻转 1 字节的对象被上报后 ≤60 s 摘除且可重写（HEAD 永久毒化）；单个密钥错配实例持续上报时健康对象墓碑 0，该实例被隔离并告警 | [catalog](design/catalog.md) |
| EN-20 | P2 | 目录确定性仿真 | QA | 5 | W12 | CP-11、CP-12、AV-04 | RC-46 | 每晚 ≥10,000 个种子，覆盖崩溃、延迟、双主、重放（KPI-66）；植入的 5 个已知缺陷全部被发现；失败种子可单命令复现 | [verification](design/verification.md) |
| DP-14 | P2 | 写预算前缀授予、伸缩截止期与 claim 重试 | Rust | 4.5 | W12–W13 | DP-02、DP-11 | RC-06、RC-10 | 预算不足时写下可负担的最长前缀，落盘行数 ≥可负担行数的 95%（KPI-11）；低速率下大作业不再因固定 20 s 截止期失败；claim 单次超时后重试，不丢弃整作业 | [data-plane](design/data-plane.md) |
| DP-15 | P2 | 无锁就绪位图与发布队列 | Rust | 4.5 | W12–W13 | DP-03 | RC-12、RC-20 | 2,048 键 lookup 期间获取引擎全局锁 0 次；后台争用下每键引擎侧 p99 ≤1 µs；4,096 条待发布去重 ≤1 ms（HEAD 为 O(Q²)） | [data-plane](design/data-plane.md) |
| CS-04 | P2 | 默认 durable 切换、宽限下限与对象数水位 | Python | 2.5 | W13 | CS-02、CP-05、CP-06、CP-12、AV-04、AV-05、EN-20 | RC-63、RC-70 | 5M durable 对象的 GN-04 连续 3 晚全绿后才改默认值；低于低水位时写入 1 h 后命中率 ≥95%（KPI-48）；触及 max_objects 时按叶子优先淘汰且 RSS 不越界；temp 宽限低于 60 s 的配置被拒绝 | [tier-policy](design/tier-policy.md) |
| CP-08 | P2 | retire 常数时间化与后台分批删除 | Rust | 1.5 | W13 | CP-07 | RC-32 | 5M 对象的 ns 调用 retire ≤10 ms 返回，期间其他 ns 的 claim p99 劣化 ≤10%；删除受 GC 限速；kvcat 重启后继续 | [catalog](design/catalog.md) |
| EN-24 | P2 | 覆盖率棘轮、死代码与大文件拆分 | QA | 3.5 | W13–W14 | DP-15、DP-17、AV-06、CP-09 | RC-57、RC-61 | 各 crate 行覆盖 ≥80%、关键模块 ≥90%，单 PR 降幅 >0.2 个百分点判红（KPI-65）；去掉 crate 级 dead_code 豁免；单个非测试源文件 ≤2,500 行 | [verification](design/verification.md) |
| EN-25 | P3 | 键布局注册表、IAM 生成与文档模板机检 | SRE | 3.5 | W6–W7 | SE-01、EN-12 | RC-41、RC-60 | 两份 IAM 策略由注册表生成，手工改动判红；文档中的键名、端口、脚本、配置键与代码差集为 0 | [delivery](design/delivery.md) |
| CS-05 | P3 | fenced 权重状态机与 NONE_HASH 自愈 | Python | 4.5 | W7 | CS-01、EN-19 | RC-65、RC-76 | 未换权重的 drain 不关闭实例（HEAD 会）；换了权重但版本文件未变时不放行；指纹复算一致才解除围栏；NONE_HASH 重置后 ≤60 s 全舰队恢复，epoch 切换后继续核对 | [tier-policy](design/tier-policy.md) |
| SE-05 | P3 | 网关示例与绑定 rid 的签名提示 | Python | 3.5 | W8 | EN-19 | RC-99、RC-100 | 经网关的签名提示在真实 vLLM 0.35.0 上验证通过率 100%；重放、改 rid、超过 60 s 均被拒绝；请求路径不再读密钥文件；两个租户的相同前缀互不命中 | [tier-policy](design/tier-policy.md) |
| SE-04 | P3 | 非 root 运行与沙箱 | SRE | 3 | W8 | AV-05 | RC-96 | RustFS、kvcat、运行镜像均以非 root 运行；systemd-analyze security 评分 ≤3.0【待实测】；降权后用量计量、绑核、锁页内存仍可用 | [delivery](design/delivery.md) |
| EN-26 | P3 | 跨语言配置 schema 单一事实源 | Python | 3 | W8–W9 | EN-04、EN-15 | RC-59 | ≥200 条差分用例中 Python 与 Rust 对未知字段、枚举外值、NaN 的处理一致；随附的全部模板与 HEAD 时代配置仍可加载 | [tier-policy](design/tier-policy.md) |
| EN-27 | P3 | vLLM main 适配 | Python | 2.5 | W9 | EN-19 | RC-88 | 同一 wheel 在 0.35.0 与固定的 main 快照上通过同一契约套件；§3.9 所列七处差异各有用例；main 车道连续 14 晚全绿后才写入支持矩阵 | [tier-policy](design/tier-policy.md) |
| EN-28 | P3 | 受监管的 vLLM 部署 | SRE | 4 | W11–W12 | EN-17、CP-03、AV-06 | RC-51 | 单 rank 实例的 vLLM 进程被 kill 后 ≤10 s 开始重启；存活与就绪可分别探测；日志轮转且跨重启保留；优雅停机不遗留未释放的 claim | [delivery](design/delivery.md) |
| AV-07 | P3 | 同机热备、引擎多端点切换与发布重放 | Rust | 6 | W13–W14 | AV-04、CP-06、DP-06 | RC-78 | kill -9 主进程后 RTO ≤10 s、计划内切换 ≤2 s（KPI-40）；引擎重放后新增记录丢失 0（KPI-41）；切换期间请求失败 0、已知对象读成功率 ≥99%（KPI-49） | [fleet](design/fleet.md) |
| AV-09 | P3 | 稳定实例身份、换代撤销与实例令牌 | Rust | 3.5 | W13–W14 | SE-02 | RC-95 | 重启后身份不变，旧 boot 的 claim 在新注册时立即撤销；重名的第二个注册被拒绝；冒充其他实例的请求 403；校验 100 个实例令牌无需令牌表 | [fleet](design/fleet.md) |
| AV-12 | P3 | 令牌轮换、多代恢复与重建命令 | Rust | 3.5 | W14 | CP-11、AV-09 | RC-86 | 双令牌窗口内轮换全程 401 为 0 且无需重启；可回退到最近 4 代 MANIFEST；rebuild 由对象元数据重建 10M 目录目标 ≤10 分钟【待实测】、硬门限 30 分钟（KPI-28） | [fleet](design/fleet.md) |
| AV-08 | P3 | 单 kvcat 多桶与整机资源仲裁 | Rust | 5.5 | W14–W15 | CP-11、AV-01、AV-05、DP-07 | RC-84、RC-66 | 3 个模型桶共用一台存储时 GET 许可总和 ≤56、写预算总和 ≤整机预算、水位按整机计算；大模型写满时小模型桶保有 min_share；一个桶故障不影响其他桶 | [fleet](design/fleet.md) |
| EN-29 | P3 | 混沌全集、加速时钟 soak 与双向审计 | QA | 5 | W14–W15 | EN-18、EN-21、AV-05、AV-06、AV-07、CS-03、CS-05 | RC-46 | CH-01…CH-17 与 CH-19 每晚运行且请求失败 0（KPI-49）；1 h 加速时钟内 TTL、水位、checkpoint、切换各触发 ≥20 次；审计偏差在允许窗口内归零；RSS 斜率 <1%/h | [verification](design/verification.md) |
| AV-11 | P3 | 舰队 PUT 动态许可与控制环抖动 | Rust | 2.5 | W14–W15 | DP-07、DP-14 | RC-80 | 100 实例时全舰队在途 PUT ≤28，且每个有积压的实例 60 s 内至少写入一次；心跳、增量、报告加 ±20% 抖动后 kvcat 每 100 ms 请求数峰均比 ≤2 | [fleet](design/fleet.md) |
| SE-03 | P3 | 控制面 TLS、独立监听与密钥脱敏 | Rust | 3.5 | W15–W16 | EN-15 | RC-97、RC-101 | 管理接口与数据接口分开监听；启用 TLS 后抓包看不到令牌；证书热更新不断开现有请求；日志、Debug 与 panic 输出中的密钥命中为 0（自动扫描） | [fleet](design/fleet.md) |
| AV-10 | P3 | 持久开关规则与实例列表 | Rust | 2 | W15–W16 | AV-09、CP-11 | RC-87 | 被隔离的实例在自身重启、kvcat 重启、主备切换后仍被隔离；规则 ≤2 s 生效；GET /v1/admin/instances 返回身份、版本、能力、份额与最近错误 | [fleet](design/fleet.md) |
| EN-30 | P4 | 版本治理、可复现构建与签名发布 | SRE | 4 | W8–W9 | EN-15、EN-17 | RC-54、RC-55 | 两次独立构建的 wheel 与二进制哈希一致；签名、来源证明、SBOM 可由第三方命令校验（KPI-67）；--prebuilt 拒绝 build id 不符的制品；以 -rc 标签完整演练一次 | [delivery](design/delivery.md) |
| EN-31 | P4 | 升级回滚矩阵与恢复演练 | SRE | 3.5 | W14–W15 | AV-07、AV-12、CP-11 | RC-85、RC-86 | 引擎与 kvcat 的 N−1/N 四种组合全流程通过、静默丢字段 0（KPI-68）；v2 导出回 v1、MANIFEST 回退、清空 meta 桶重建三项恢复演练与一次退回上一发布的演练各有计时记录且达到 §6 目标 | [delivery](design/delivery.md) |
| EN-32 | P4 | 72 h soak、真机验收与 GA 判定 | QA | 6 | W15–W16 | EN-11、EN-29、EN-30、EN-31、CS-04、AV-08、AV-11 | RC-43、RC-46 | 72 h soak 请求失败 0、RSS 斜率 <1%/h、审计偏差 0；此前连续 7 晚夜间门禁对同一候选制品全绿；除条件特性外的全部 KPI 有未过期证据 | [verification](design/verification.md) |
| CS-06 | P5 | seg2 自描述段格式与流式区间读 | Rust | 6 | W16–W17 | DP-05、SE-02 | RC-13、RC-23、RC-94 | 任一区间 GET 只凭响应头即可校验键、偏移、xxh3 与 MAC；放置信息的 5 种篡改全部拒绝；边收边哈希且不跨行合并间隙；Range 被忽略时 ≤1 MiB 内中止；16 行元数据被 RustFS 1.1.0 接受【待实测】 | [data-plane](design/data-plane.md) |
| DP-19 | P5 | RDMA 接入：库发现、分块后台注册与令牌配对 | Rust | 4 | W16 | DP-03、AV-06、EN-21 | RC-17、RC-73 | 在 vLLM 0.35.0 镜像内自动找到随 nixl wheel 分发的 libnixl_capi.so（HEAD 静默回落 HTTP）；头文件哈希不符时拒绝启用；480 GiB 区域注册不阻塞启动，全部块注册完成前走 HTTP；令牌先到期后登记时不丢失 | [data-plane](design/data-plane.md) |
| DP-20 | P5 | RDMA 按应答结算、隔离与自动回落 | Rust | 4.5 | W16–W17 | DP-19 | RC-17、RC-73 | ADR-16 三条结算规则各有桩用例，含 5xx 应答之后才到达的写入；引擎内按行隔离，出现未决行即停发该作业；隔离占比 >5% 或连续 3 次未决时 ≤1 s 回落 HTTP；已复用槽位被迟到写改写 0 次 | [data-plane](design/data-plane.md) |
| CS-09 | P5 | 段级复核、有证据才删与收编 | Rust | 4.5 | W17–W18 | CS-06、CP-13、CS-03 | RC-35、RC-67、RC-69 | kill -9、清空 meta 桶、WAL 段 5xx 三种故障后健康段误删 0；空目录可收编 ≥99% 的行；单实例批量错误上报不删除健康段；清扫不持目录全局锁 | [catalog](design/catalog.md) |
| CS-08 | P5 | 引擎内打包、多切片段写与 Flushing drain | Rust | 5.5 | W17–W18 | CS-06、DP-14 | RC-15、RC-16、RC-74 | 1.75 MiB 行按 16 行打包后 PUT 请求数 ≤原来的 1/8 且无额外整组拷贝；每个原始作业独立完成，背压样本不随合并放大；drain_jobs 前已缓冲的行全部落盘或明确报告为跳过 | [data-plane](design/data-plane.md) |
| DP-21 | P5 | RDMA 软件回环与 RoCE 硬件门禁 | SRE | 4 | W17–W18 | DP-20、EN-13 | RC-17、RC-44 | UCX_TLS=tcp,self 回环每晚 1 h 无未决泄漏；RoCE 真机 ≥10.9 GB/s 且 ≤0.08 CPU·s/GB（KPI-12）；未达标则 rdma 保持关闭并登记结果 | [delivery](design/delivery.md) |
| CS-07 | P5 | 读能力协商、放置缓存与桶直达 | Rust | 3.5 | W18 | CS-06、AV-09、CS-09 | RC-14、RC-22、RC-68 | 放置缓存命中时对 kvcat 往返 0 次，未命中时每作业 ≤1 次；不具备 seg2_read 的实例不会把段行报为缺失；temp 对象不再先访问主桶；kvcat 停机时已知放置仍可读 | [data-plane](design/data-plane.md) |
| CS-10 | P5 | 段级核算、整段淘汰与删除授权放开 | Rust | 3 | W18–W19 | CS-07、CS-08、CS-09 | RC-31、RC-41 | seg2_delete=audit 连续 7 晚零误判后才下发 seg2/* 删除授权；整段淘汰的回收字节与磁盘用量变化相差 ≤5%；部分死亡段的空间放大 ≤1.3 | [catalog](design/catalog.md) |
| SE-06 | P5 | MAC v2：流式覆盖正文 | Rust | 3.5 | W18–W19 | CS-06 | RC-98、RC-71 | 正文、键、ns、偏移任一字节被改均验证失败；v1 与 v2 对象可混读；轮换 kid 期间新旧密钥并存；单核开销实测并登记，未启用时开销为 0 | [data-plane](design/data-plane.md) |
| DP-18 | P5 | 舰队集中放行实验 | Rust | 2.5 | W19 | DP-07、EN-10 | RC-07 | 16 实例争用时平均 TTFT 相对逐实例公平份额改善 ≥10% 且最差实例劣化 ≤20% 才默认开启，否则删除代码只留结论 | [fleet](design/fleet.md) |
| EN-33 | P5 | 条件特性混跑、篡改与放量验收 | QA | 4 | W19–W20 | CS-10、DP-20、DP-21、SE-06 | RC-44、RC-46 | CH-18 混跑 30 分钟健康行误删 0、读错 0；篡改用例全部拒绝；seg2、RDMA、MAC v2 各有独立放量记录与一次回退演练 | [verification](design/verification.md) |

## 10. 问题覆盖矩阵

> 覆盖 `R5_ISSUES.md` 的全部 102 条规范问题。

| 问题 | 级别 | 标题 | 工作项 / 处置 |
|---|---|---|---|
| RC-01 | high | 读准入按 link/N_active 估算可用带宽：大行模型在多实例下冷读基本不被准入 | DP-07、DP-08、DP-09 |
| RC-02 | high | 引擎 frontier_counts 满 4096 条后拒收新键：默认 second_hit 准入对新前缀永久失效 | DP-02 |
| RC-03 | high | tentative 键返回 RETRY 没有等待上界、不比较重算成本，且每键清空整份 present_batch | DP-10、DP-11 |
| RC-04 | high | 每个 GET 作业只有一个 tokio 任务：全部对象的内核拷贝与 xxh3 串行在一个核上 | DP-03、DP-12 |
| RC-05 | medium | second_hit 的计数回执走 1 Hz report，常晚于首个 store 作业，整条请求随后被 L3 放弃 | DP-02 |
| RC-06 | medium | 写预算按整作业全有或全无，叠加 L3 前缀闭包：一次 skip 后该请求后续 store 全部落空 | DP-14 |
| RC-07 | medium | 读调度没有作业级排序与可行性判断：并发长加载被过度准入并在截止期集体截断 | DP-03、DP-04、DP-18 |
| RC-08 | medium | 准入系数 γ=1.2 大于截止期系数 β=1.0：自己预测会超期的加载被准入后截断，反馈落在死区 | CS-02、DP-09 |
| RC-09 | medium | 读熔断以固定 p99>2 s 判故障：链路饱和时的正常排队即可触发，读写同停 30 s | DP-06 |
| RC-10 | medium | 写取消与作业过期计入写熔断，且 PUT 作业使用与大小无关的固定 20 s 截止期 | DP-02、DP-14 |
| RC-11 | medium | GET 没有对象级重试：首个瞬时失败即截断整个作业的后续前缀 | DP-05 |
| RC-12 | medium | 调度线程每个 lookup 键都取引擎全局 control 锁，后台在同一把锁内做 O(Q²) 去重与 O(n) 格式化 | DP-15 |
| RC-13 | medium | segment 读路径收完整行后才哈希、跨 4 行间隙合并并用 8 KiB 缓冲丢弃、整个 span 共用 5 s 超时 | CS-06 |
| RC-14 | medium | segment GET 每个作业先同步调用 kvcat `/segmap`：多一次往返，并使冷读硬依赖单点 kvcat | CS-07 |
| RC-15 | medium | segment PUT 在持许可的同步循环里整组 memcpy 加哈希，失败后先等删除再串行逐键回退 | CS-08 |
| RC-16 | medium | Python 层 store 合并缓冲与 vLLM 的作业、背压、前缀语义不匹配 | CS-08 |
| RC-17 | medium | RDMA 数据路径未经真实硬件验证，且带有同步全区注册、整作业隔离 65 s、占许可等待等结构性代价 | DP-19、DP-20、DP-21 |
| RC-18 | low | 调度线程上的 Python/FFI 固定开销：每键标签构造、全量计数与每步重建约 77 项指标 | DP-16 |
| RC-19 | low | 交付构建仍是 SSE2 版 xxh3 与 glibc malloc：镜像与 CI 的 wheel 都不带 target-cpu | DP-12、DP-13 |
| RC-20 | low | GET/PUT 每对象的锁 fan-out 与小分配：微秒级常数项 | DP-15 |
| RC-21 | low | scratch 预取（prefetch_window）在 vLLM 0.35.0 时序下几乎不命中，反而重复下载、绕过预算并持全局锁拷贝 | EN-04、DP-17 |
| RC-22 | low | 配置 temp_bucket 后 GET 恒先打主桶：temp 类对象每次读取多一次必然 404 的往返 | CS-07 |
| RC-23 | low | Range 被忽略（返回 200）时每个 span 都读完整个 segment 对象 | CS-06 |
| RC-24 | low | 预取连接器的探测键写死 tokens_per_hash=32，block_size=16 等配置下探测恒不命中 | DP-17 |
| RC-25 | high | state-latest 单片整表持久化：越过 64 MiB 后 kvcat 无法重启，默认部署由无上限的 frontier 表触发 | CP-02、CP-10 |
| RC-26 | high | 快照只有在构建全程无写入时才能提交：大目录持续写入下空转重建、`/snapshot` 返回 503、410 循环复现 | CP-04 |
| RC-27 | medium | kvcat 全部 namespace 共用一把 std RwLock 且锁内做 O(N) 工作，与引擎 1 s claim 超时耦合成丢写 | CP-07 |
| RC-28 | medium | kvcat 冷启动在 bind 之前串行完成，且每重放一个 WAL 段就全量重建一次索引 | CP-02、CP-11 |
| RC-29 | medium | 引擎快照重载与 presence 压实没有退避且内联在 delta 循环，失败时每秒重试并整份下载陈旧快照 | CP-06 |
| RC-30 | medium | GC 删除失败 10 次后永久搁置：不再重试、键不可重写、字节仍计入待回收 | CP-12 |
| RC-31 | medium | segment 没有段级活性核算与压实：GC 按 chunk 记“已释放”，部分死亡的段不还空间 | CS-10 |
| RC-32 | medium | retire 在全局写锁内逐键处理整个 namespace，report 与 delta 有锁内冗余克隆 | CP-08 |
| RC-33 | medium | 目录内存表示以十六进制字符串为主且多处重复：约 0.7–0.9 KB/对象 | CP-09 |
| RC-34 | medium | Fuse16 实为 xor 过滤器却按 1.15 倍加 2 的幂定容：约一成规模区间先失败两次再翻倍，大规模哈希位不足 | CP-05 |
| RC-35 | medium | reconcile `sweep_segments` 每个 LIST 页与每批孤儿都在全局读锁内重扫全部对象 | CS-09 |
| RC-36 | low | 命名空间回收与隐式创建不成体系：读路径建 ns、回收无条件移除、逐键删除错误被当作成功 | CP-13 |
| RC-37 | low | GC 每个 tick 全量遍历到期积压以更新 gauge，淘汰时逐条扫描全部 namespace | CP-07 |
| RC-38 | low | reconcile 每小时对每个 namespace 顺序全量 LIST，启动时再全桶 LIST 一遍 | CP-13 |
| RC-39 | low | dispatcher 每轮重建排队读列表，heartbeat 每次重算全体份额并取全局写锁 | DP-03、DP-07、CP-07 |
| RC-40 | high | CI 从未变绿且不构成合并门禁：干净环境缺测试依赖与二进制，main 无分支保护 | EN-01 |
| RC-41 | high | 随附最小权限 IAM 与代码实际访问的键不符：kvcat 全新部署起不来，写熔断打开后永不闭合 | EN-09、SE-01、CP-01、DP-02、EN-25、CS-10 |
| RC-42 | high | 与真实 vLLM 的契约从未被自动验证：契约测试断言 mock 自身，真实组件门禁启用后也无法通过 | EN-05、EN-19 |
| RC-43 | medium | 没有可信基准与性能回归门禁：现有数字主要测到 mock 自身，kvcat 规模测试不具代表性 | EN-06、EN-07、EN-10、EN-11、EN-13、EN-32 |
| RC-44 | medium | 真实引擎与真实 kvcat 之间没有 R3 特性的端到端测试，行大小只有 8–64 字节，RDMA FFI 从未执行 | EN-21、DP-21、EN-33 |
| RC-45 | medium | mocks3 与 RustFS 1.1.0 语义不一致且不执行 IAM，“权限矩阵”与夹具都是自证 | EN-09、EN-12 |
| RC-46 | medium | 没有模糊测试、sanitizer、并发模型检查、混沌与 soak，CI 没有定时触发 | EN-08、EN-18、EN-20、EN-29、EN-32、EN-33 |
| RC-47 | medium | kvcat 指标与健康检查不足以值守：伪直方图 1024 样本后失效，无路由级指标，healthz 恒 ok | CP-03 |
| RC-48 | medium | 引擎与调度线程的关键信号不可见：method_seconds 从不观测，21 个引擎指标在真实 vLLM 下被丢弃 | EN-14 |
| RC-49 | medium | 告警规则、看板与 SLO 记录规则全部缺失，且部分计划中的 SLO 用现有指标无法计算 | EN-23 |
| RC-50 | medium | 日志是无级别、无关联 ID 的 eprintln，错误路径逐对象不限流且经阻塞管道输出 | EN-22 |
| RC-51 | medium | 交付的部署形态中 vLLM 进程无人监管：PID 1 是空转的 hold，无健康检查、无自动重启、日志每次启动清空 | EN-28 |
| RC-52 | medium | Docker 构建链路不在任何门禁内，根 `.dockerignore` 对实际构建无效 | EN-17 |
| RC-53 | medium | 工具链与构建工具未固定：CI 与镜像用不同编译器，wheel 构建不带 `--locked` | EN-01 |
| RC-54 | medium | 发布产物无法溯源到源码：镜像内 `__build_id__` 必为 unknown，provenance 清单不能自证 | EN-03、EN-30 |
| RC-55 | medium | 发布合规与版本治理缺失，`--prebuilt` 可把旧提交的同版本 wheel 打进镜像 | EN-30 |
| RC-56 | medium | 没有依赖漏洞与许可证扫描、更新机器人与 SBOM，锁文件已命中一条公开通告 | EN-15 |
| RC-57 | medium | “100% 覆盖率”只统计 Python unit 加 FakeEngine，Rust 覆盖率从未测量 | EN-24 |
| RC-58 | medium | 文档声称的真机与 benchmark 验证在仓库内没有任何可追溯证据 | EN-10、EN-11 |
| RC-59 | low | 配置没有跨语言单一 schema：未知字段吸收、枚举与 NaN 未校验、文档字段在 Python 层被拒 | EN-04、CP-01、EN-26 |
| RC-60 | low | 文档与模板同代码漂移且无机器校验：WAL 命名、meta 布局、缺失脚本、回环监听 | EN-25 |
| RC-61 | low | 超大单体文件、crate 级 dead_code 豁免与重复 helper | EN-02、EN-24 |
| RC-62 | high | model_fp 不绑定权重内容且占位值能通过运行时：同名原地换权重后静默复用旧权重的 KV | CS-01 |
| RC-63 | high | 默认映射把 auto/session 写成 temp，kvcat 按写入时间 300 s 过期：默认部署的冷层只是 5 分钟缓存 | CS-02、CS-04 |
| RC-64 | high | 真实引擎的 Completion.failures 是 bytes，Python 只认 list/tuple：正常 skip 全部被报成层失败 | DP-01 |
| RC-65 | high | fenced 用“发生过 drain”代表“权重已更换”：既会误放行旧权重，也会误关闭正常实例 | EN-04、CS-05 |
| RC-66 | high | register 不校验桶等跨进程配置：bucket 绑定校验是死代码，模板把多个模型桶指向同一 kvcat | AV-01、AV-08 |
| RC-67 | high | segment chunk 的 absent/corrupt 复核查的是 legacy 键：404 恒被当作确认，单个读实例即可批量删除健康段 | CP-01、CS-09 |
| RC-68 | high | segment 读能力绑在写开关与 HTTP 模式上：灰度、回滚或混用 RDMA 的实例会把健康行判为缺失 | EN-04、CS-07 |
| RC-69 | high | segment 不自描述，kvcat 状态是唯一索引：状态丢失或回退后健康段被当作孤儿批量删除 | CP-01、CS-09 |
| RC-70 | medium | temp 类删除宽限只有 5 s，低于设计自定的 60 s 下限，守护该不变量的指标从不递增 | CS-02、CS-04 |
| RC-71 | medium | corrupt 复核在头部与目录一致时不读对象体即驳回：真实损坏与换 MAC 密钥后的对象成为永久毒对象 | CS-03、SE-06 |
| RC-72 | medium | GC 与 verify 在发出删除或应用墓碑前不复核对象代际，与重新发布存在窄窗口竞态 | CP-12 |
| RC-73 | medium | RDMA uncertain GET 的延迟释放令牌先到期、后登记时丢失，使 vLLM reset_cache 断言失败 | DP-19、DP-20 |
| RC-74 | low | drain_jobs 先 flush 合并写再以 cancel_queued 取消，缓冲中的行不会进入冷层 | CS-08 |
| RC-75 | low | reconcile 把 HEAD 404 的对象记入待删列表，整轮结束后盲删，期间重写的对象会被删掉 | CP-12 |
| RC-76 | low | NONE_HASH 指纹冲突无自愈与管理端重置，epoch 切换后停止核对；前缀链仍依赖 vLLM 私有字段 | CS-05 |
| RC-77 | low | Engine::start/close 不是原子状态机：并发 start 会互相覆盖，close 不等待 RDMA 释放窗口 | AV-06 |
| RC-78 | high | 单 kvcat 控制面没有 HA 与写者 fencing：误起第二实例即静默互相覆盖唯一的目录副本 | AV-02、AV-03、AV-04、AV-07 |
| RC-79 | high | 数据面没有端点级健康状态，截止期取消不计入熔断：存储黑洞时每个冷命中请求白等一个截止期 | DP-06 |
| RC-80 | high | 约 100 实例目标的硬阻断：fleet_size>28 没有合法配置，写并发靠静态除法，控制环无抖动 | EN-04、DP-07、AV-11 |
| RC-81 | medium | 启动时 WAL 读取失败被静默截断后照常上线，同一 state_id 下时间线分叉，且回退对引擎不可见 | CP-02、CP-06、CP-11 |
| RC-82 | medium | 任何持锁 panic 都会让组件静默永久失效：全仓 std 锁加 unwrap，无 panic 边界与循环监督 | AV-06 |
| RC-83 | medium | 模板下写量计量恒为 0、用量读取失败按 0 处理：写寿命与容量保护静默失效 | AV-05 |
| RC-84 | medium | 容量水位、写预算与链路份额都按“独占整机”计算：多 kvcat 或多 namespace 时成倍超配，小模型的桶被清空 | AV-08 |
| RC-85 | medium | state、WAL 与协议没有 schema 版本和降级护栏：回滚二进制会静默丢字段并写回 | CP-10、CP-11、EN-31 |
| RC-86 | medium | 关键运维流程缺失：令牌轮换需全舰队重启，state 原地覆盖且无备份恢复，加载失败的 ns 无处置手册 | AV-12、EN-31 |
| RC-87 | medium | 实例级读写开关只存在内存且绑定易变 ID：被隔离的实例重启后以读写全开重新出现 | AV-10 |
| RC-88 | medium | vLLM main 契约三处断裂：locality 枚举、ReqContext 位置接口、finished_at 时钟域 | EN-19、EN-27 |
| RC-89 | medium | 未评估 RustFS 1.1.0 已内置的 kv-cache 桶引擎，外置单点目录加 EC 对象桶的选型缺少决策依据 | EN-16 |
| RC-90 | low | WAL 重放重置 temp t_store、墓碑 at_ms 与 LRU t_access，purge 与就地更新不进 WAL | CP-10 |
| RC-91 | low | 多模型共用的旧 meta 桶首次升级时，每个 kvcat 都会载入所有模型的旧 namespace 并固化到自己的分区 | CP-11 |
| RC-92 | high | 按模板与文档部署的 RustFS 落在公开默认 root 凭据上 | SE-01 |
| RC-93 | high | kvcat 数据面 API 对请求体没有信任边界：持 data token 即可诱导 GC 删除任意 kv/ 对象、无界建 ns、污染记账 | CP-01、SE-02 |
| RC-94 | high | segment 读完全信任 kvcat 返回的放置信息，且空 mac 跳过校验：可把任意 key 的读取替换成其他数据 | CS-06 |
| RC-95 | medium | 实例身份是自报字符串且共享一个 data token：重启即变、可重名、可冒充，能让全舰队读准入归零 | AV-09 |
| RC-96 | medium | RustFS、kvcat 与运行镜像都以 root 运行，没有沙箱加固 | SE-04 |
| RC-97 | medium | 三条链路全部明文 HTTP，对象存储抽象不可替换，`put_conditional` 默认静默退化为无条件写 | AV-02、SE-03；延后：仅数据链路部分延后：不对 S3 数据面启用 TLS，线速加密会使每 GB CPU 突破 KPI-03。过渡措施为隔离网络、最小权限账号与可选 MAC v2；控制面 TLS 由 SE-03 完成，条件写静默退化由 AV-02 修复。 |
| RC-98 | medium | kv-mac 只经 64 位非密码学 xxh3 间接绑定正文，且输入直接拼接、没有域分隔 | SE-06 |
| RC-99 | medium | 多租户能力只有库函数：没有可运行网关，tenant 解析后无人消费，文档字段名与代码不符 | SE-05；延后：仅生产网关部分延后：只交付经真实 vLLM 验证的示例网关与签名库（SE-05），不承担网关产品的高可用、限流与租户管理。过渡措施为网关写入 cache_salt 隔离租户，无可信提示时一律按 auto 类处理。 |
| RC-100 | low | 签名 hint 没有重放去重，digest 未绑定请求，且每请求在调度线程读一次密钥文件 | SE-05 |
| RC-101 | low | 凭据结构派生 Debug，生产镜像内置无鉴权管理接口的 mocks3 | EN-17、SE-03 |
| RC-102 | low | SigV4 解析按字节下标切 `&str`，非 ASCII 输入可 panic（可达面仅 mocks3） | EN-08 |
