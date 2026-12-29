# R4 评审深度复核台账

> 本文件由脚本从复核工作流的结构化结果生成，未经人工改写。对象：pkvrfs 提交 `7cf9893e36`（代码与 R4 评审的 `7def267` 相同）。
> 批复规则：每条结论必须附代码原文引用；全部引用已用脚本与源文件逐字比对（忽略空白差异）。R4 评为 high 的条目、被核验员修正/驳回/改级的条目，以及全部 R4 之外的新发现，另由批复官独立对抗复核。

## 1. 统计

- R4 条目：50 条；批复结果：修正后通过 46、批复通过 4
- 批复依据：核验员 + 批复官一致 44、核验员（证据经机械比对） 4、批复官改判 2
- 严重度调整：OR-35:medium->low、OR-49:low->medium、OR-06:high->medium、OR-15:medium->low、OR-17:medium->low、OR-18:medium->low、OR-27:medium->low、OR-09:high->medium、OR-16:medium->low、OR-20:medium->high、OR-22:medium->low、OR-05:high->low、OR-24:medium->low、OR-25:medium->low、OR-37:medium->high
- R4 之外的发现：113 条；状态：确认 84、部分成立 14、批复官新增（单方） 15
- 已确认新发现按严重度：high 30、medium 49、low 19
- 历史遗留问题状态：PARTIALLY_FIXED 40、NOT_FIXED 4、FIXED 40
- 证据机械比对：代码引用 2541 处，逐字命中 2524 处（99.3%）；R4 条目中至少有一处命中引用的 50/50，新发现 113/113。

## 2. 维度成熟度评分复评

| 维度 | R4 自评 | 缺口审查员 | 批复官复评 | 复评理由（摘要） |
|---|---:|---:|---:|---|
| 工程成熟度 | 3 | 2 | 2 | R4 给工程成熟度 3/5，我复核后给 2.0/5，与缺口查找者一致，依据全部是我能从代码或公开运行记录中独立复现的事实。(1) 合并门禁事实上不存在：ci workflow 共 14 次运行、14 次失败，自引入起从未变绿，Python 集成层在 CI 中执行次数为 0；HEAD 的首个失败点已前移到 clippy（浮动工具链，推断）；main 未受保护、没有任何 PR，全部功能都是在红灯下直推的。(2) 真实组件门禁按 mock 的签名编写，在真实 vLLM 0.35.0 上 3 个用例必然 TypeError，剩下 1 个验证的仍是继承 mock 基类的 tier；自称 TS-1 的契约测试断言的是 vLLM main 才有的接口。(3) 交付的部署工件有三处按模板即坏或不安全：全新部署时 kvcat 因未授权的 legacy _epoch.json 读取而 exit(2) 并无限重启（R2-10 的失败模式第三轮仍在）； |
| 执行效率·数据面 | 3 | 2.5 | 2.5 | 维持 gap-finder 的 2.5 分，低于 R4 的 3 分。成立的优势：legacy GET 头部先校验、body 直写槽位、流式 xxh3；packed FFI、O(1) 熔断记录、预算下限与唤醒、连接池、io 线程绑核、publish 异步化都已核实，抽查的 8 条 FIXED 线索全部属实。扣分集中在默认路径上的系统级问题：(1) 真实引擎的失败码经 FFI 后丢失，策略性 skip 被当成层故障触发 vLLM 背压（G-EFFD-01）；(2) 一个作业只用一个核，单请求上限估 3.2–7.5 GB/s，仓库没有能测出它的基准（G-EFFD-02）；(3) 70B/32B 模板在 4 个以上实例时冷读基本不准入（G-EFFD-03）；(4) tentative 等待无时限、不比较重算成本，并在调度线程上产生 O(T·P) 开销（A-EFFD-01、V-EFF-2-A02）；(5) 准入与截止期参数自相矛盾，反馈环 |
| 执行效率·控制面 | 3 | 2 | 2 | 给 2.0/5，低于 R4 对执行效率整体的 3 分，与 R4 原始报告中 kvcat 可扩展性子项的 2 分一致。6 个 R4 条目全部属实，均需修正；OR-09 降为 medium，OR-16 降为 low。 最重要的更正是触发条件。默认与模板配置把 auto/session 对象设为 temp 并在写入 300 s 后过期，目录只有约 1.4-1.8 万对象，所以多数规模问题在默认部署下不会出现，一审「模板必然触发」的说法不成立。这不是优点：它只是掩盖了问题。修复这个 TTL 默认值（代码维度的 G-CODE-02）是必然动作，而一旦改为 durable，按满写预算约 2.7 h 就会越过 state-latest 的加载上限。因此计划必须先修控制面，再放开 durable。 扣分依据：① state-latest 超过 64 MiB 后 kvcat 无法重启；默认配置下可由 frontier 单独触发，约 48 req/ |
| 代码成熟度 | 3 | 2.5 | 2.5 | 默认 static + http + 单行对象的数据面较扎实：头部先校验再写槽、流式 xxh3、uncertain 语义、两阶段 epoch 切换和失败码都经得起逐行追踪。我复核了 15 条前序线索（8 条被标为未完全修复，7 条为标成已修的抽查），6 条确认已修、9 条仅部分修复，其中 C-13 由“已修”改判为“部分修复”。不能给 3 分的理由：(1) 默认或模板配置下有三条缺陷会静默削弱冷层价值或拉高 TTFT——frontier 表满 4096 后 second_hit 对新前缀永久失效（G-CODE-01）、auto/session 对象写入 300 s 后即被删除（G-CODE-02）、跟随者遇到在途 claim 时 RETRY 不设等待上限，最长由 20 s 作业截止期或 60 s claim TTL 决定（G-CODE-03）。(2) segment、WAL、fenced、RDMA 释放四个状态机各有未闭合分支： |
| 架构成熟度 | 3 | 2.5 | 2.5 | R4 给 3 分，我给 2.5，与首轮一致。支撑分数的部分经核对属实：数据面与控制面分离清楚；epoch 有 CAS；meta 按桶分区；PUT 积压有界；对 vLLM 0.35.0 的契约适配正确；RDMA 有回退；设计文档对故障矩阵、宽限、保留时间都有明确推导。 扣分的核心是系统级默认行为没有兑现这份设计： 1. 冷层价值：默认类对象 300 s 即删，与设计否决 FIFO/TTL 主淘汰、预期保留约 29 h 相反（G-ARCH-02）；模板的 8 实例下 70B 级 ≤128K 冷读几乎不被准入（G-ARCH-04）；二次命中的写入取决于 1 Hz 定时器相位（A-ARCH-01）。三者叠加，按模板部署的 70B 冷层付出写成本却很少被读。 2. 故障传播：写实例变慢或崩溃会让其他实例等待 20–60 s 并拖慢调度线程（G-ARCH-03）；存储黑洞时不熔断（G-ARCH-06）。两者都违反项目自定的“有界等待”和 T |

**工程成熟度 — 达到业内领先所需条件（批复官）**

- 合并门禁：main 受保护（必须经 PR，聚合 required check，禁止直推与强推）；fmt、固定工具链的 clippy、debug 与 release 两套 Rust 测试、ruff、mypy、cargo-deny、Python 各层测试全部为必需检查；全部 cargo/maturin 命令带 --locked，action 以 commit SHA 固定；无缓存的全新 runner 一次通过，白名单外 skipped 为 0，收集到的用例数与入库清单一致；main 连续 30 天绿灯率不低于 99%，PR 门禁 p95 时长不超过 15 分钟。
- 真实契约门禁每晚执行：在固定 digest 的 vLLM 0.35.0 镜像（CPU）与 vLLM main 上，经真实 SecondaryTierFactory 与 TieringOffloadingManager 驱动 lookup/store/load/drain/reset_cache；0.35.0 的接口快照 diff 必须为 0，main 的漂移 24 小时内自动开 issue；行大小覆盖 64 B、1 MiB、20 MiB。
- 最小权限部署门禁每晚执行：在 RustFS 1.1.0 容器上用 deploy/iam 原样创建的两个账号完成「全新安装→kvcat 就绪→epoch bump→写入→另一实例命中→GC 删除→WAL 清理→写熔断打开并自愈→kvcat kill -9 后恢复」全流程；代码访问的每一个 S3 键族与动作都有由键布局单一事实源生成的策略断言，覆盖率 100%；RustFS 模板探测到默认口令即失败。
- 性能门禁：绑定 HEAD 的可复现基准（零拷贝后端与真实 RustFS 两级，固定裸机、CPU 隔离、稳态不少于 30 秒），报告 GB/s、CPU 秒/GiB、p50/p99/p99.9 与每对象分配数；单实例 GET 不低于 10 GB/s（100GbE 线速的 85% 以上），调度线程上 lookup 加 submit 加 poll 不高于 1 µs/键（2048 键的请求不高于 2 ms），调度步 p99 回归小于 2%；kvcat 在 1M 与 10M 对象下的快照构建、持久化与重启恢复时间有入库上限（如 10M 对象重启不超过 30 秒）；超出经噪声标定的容差（约 3%）即失败，结果连同 commit、配置哈希与镜像 digest 归档。
- 可用性目标与演练：冷层可用性（read_ready 时间占比）不低于 99.9%，kvcat 故障期间失败请求数为 0 且读路径不降级；kvcat 的 RTO 不超过 30 秒、RPO 不超过 30 秒并有季度演练记录；最小权限下读写熔断在故障消除后 open_s 加 5 秒内自愈；vLLM 实例由 systemd 或 Kubernetes 监管并带存活与就绪探针，崩溃后自动拉起，恢复时间不超过模型加载时间加 10 秒；CH-01 至 CH-11 混沌用例全部自动化并每晚运行。
- 可观测性：kvcat 每个路由与引擎每类 kvcat/S3 操作都有 requests_total{op,code} 与带合理分桶的时延直方图；tier 的每个方法有 µs 级直方图；两端导出 build_info{version,commit}；持久化最近成功时间、失败计数、WAL 积压、后台循环心跳可告警；累计量用 counter；stats_map 与指标定义的一致性由单测保证；Prometheus 告警与记录规则、Grafana 看板入库并通过 promtool 规则单测，每条 P1/P2 告警有 runbook 小节与演练记录，SLO 采用多窗口燃烧率告警。
- 日志与追踪：JSON 结构化日志（ts、level、instance_id、ns_id、req_id 哈希、job_id、key、event），非阻塞写入并有丢弃计数，错误事件按类型限频；从 vLLM 请求到引擎 job、kvcat 请求、RustFS 的 x-amz-request-id 可串联。
- 健壮性测试：HTTP/1.1 响应解析、SigV4、snapfmt、WAL 与 state 解码、kvcat 各 JSON 接口的模糊测试每晚每目标不少于 10 CPU 分钟并持久化语料；slots 与 FFI 相关测试跑 Miri、ASAN、TSAN；每晚 1 小时 soak、发布前 72 小时 soak，RSS、文件描述符与线程数有界；Rust 各 crate 行覆盖率不低于 80% 且只升不降，关键模块不低于 90%。
- 发布工程与供应链：由 tag 驱动的发布流水线，版本号单一来源；wheel、二进制与镜像带完整 40 位 commit、SBOM、签名与构建来源证明，镜像内 build id 与清单自动比对；N-1 与 N 之间的升级和回滚有自动化测试（协议版本与 state 格式版本有兼容矩阵）；LICENSE、CHANGELOG、SECURITY 齐备；cargo-deny 与 pip-audit 阻断高危通告，修复时限不超过 7 天；生产镜像不含 mocks3。
- 配置与数据安全护栏：model_fp 默认绑定权重内容，占位指纹在运行时 fail-closed，tier 启动时重算并比对指纹；模板默认的保留期与容量设计一致并有端到端证明（A 写入、T 秒后 B 命中）；模板经真实解析器校验（kvcat --check、与运行时共用规则集的 lint）；数据面令牌支持新旧并行的不停机轮换；kvcat 的 state 保留多代并有恢复命令；容量与写寿命探测失败时 fail-closed 并告警。

**执行效率·数据面 — 达到业内领先所需条件（批复官）**

- 单作业线速：单个 512×20 MiB 的 GET 作业在 100GbE 上 ≥10 GB/s，kvs3-io 合计 ≤4 核；基准用 HEAD 构建，进入 nightly，回归门槛 ±5%。
- 准入有效性：8 实例中仅 1 个有负载时，70B 模板 ≥8K token 的冷前缀可被准入；预测 ETA 与实际耗时之比的 p90 在 0.8–1.2；拒绝结论有有效期。
- TTFT 不劣于重算：被准入或被挂起等待的请求，TTFT 超过直接重算 5% 的比例 <1%；截止期截断率 <1%；配置校验强制 γ<β。
- 等待有界：因其他实例写入而挂起的时间 ≤min(0.5×T_rec, 200 ms)；写入方崩溃后 5 s 内撤销其 claim。
- FFI 契约：用真实 _native 运行的契约测试覆盖 busy、tombstoned、预算拒绝、claim 超时与截止期截断；策略性 skip 被 vLLM 记为失败的次数为 0。
- 调度线程：单个 2048 键请求每步 kvs3 侧停顿 p99 ≤2 ms，含 128 个以上 tentative 键的场景；PyO3 热路径入口不获取会被后台任务长持的锁。
- 瞬时错误韧性：注入 0.1% 的 GET 503 时，2048 键作业的截断概率 <1%；链路饱和但无故障时熔断器不打开。
- 并发调度：短作业与长作业并发时，完成时间不超过独占时的 1.5 倍；不可行作业在派发前剪枝。
- 写入有效性：预算不足时按前缀部分授予；单次瞬时 skip 不关闭整条请求写链。
- 可选特性门禁：segment 读字节放大 ≤1.05 且全程流式校验；RDMA 须经真实硬件验证，槽区注册不阻塞启动，隔离粒度到键；否则保持关闭。
- 交付与可观测：wheel 默认 x86-64-v3 或运行时分派；导出排队与服务时延、outcome、重试次数、单作业吞吐、ETA 误差直方图；指标下发按 ≥1 s 节流。

**执行效率·控制面 — 达到业内领先所需条件（批复官）**

- 顺序门禁：以下重启、快照与停顿三项在 5M durable 对象上达标之前，不把 auto/session 默认改为 durable
- 重启：10M 对象从进程启动到开始服务的 p99 不超过 10 s，内存峰值不超过常驻的 1.2 倍；状态体积没有硬上限，写出的 state 必须能被自身加载，并以 20M 对象作为回归测试
- 快照：在 1M-10M 键、1-50 次/s 持续写入下 /snapshot 成功率不低于 99.9%，p99 不超过 50 ms，陈旧度始终在 delta 日志覆盖范围内
- 停顿：10M 对象、100 实例、GC 与持久化及对账同时进行时，单次持锁 p99.9 不超过 5 ms；claim 与 segmap 的 p99 低于 10 ms、p99.9 低于 50 ms
- 持久化：检查点增量化，写放大不超过变更元数据的 2 倍，CPU 不超过单核 5%，RPO 不超过 1 s；frontier 与 claims 不持久化且有条数上限
- 内存：不超过 200 B/对象；过滤器不超过 2.3 B/键，任意规模下构建一次成功
- 准入：被全舰队第二次看到的前缀，写入成功率不低于 95%，且不随运行时长或实例数下降
- 重同步：失败使用带抖动的指数退避，下载前先做 seq 或 ETag 预检，全舰队重同步流量不超过链路的 1%；tentative 等待不超过预计重算时间且不超过 1 s
- GC：删除吞吐不低于舰队写入速率的 2 倍，批时延 p99 不超过超时的一半，没有永久搁置的键
- 可观测性：耗时指标为累计直方图并带分桶；导出快照落后量、构建失败数、state 字节数、frontier 条数与最长持锁时间
- 验证：夜间以随机 64 hex 键与链式 parent 运行 10M 对象、100 个模拟实例的浸泡测试，并对上述指标设门禁；包含 kill -9 的恢复测试

**代码成熟度 — 达到业内领先所需条件（批复官）**

- 默认配置长跑：单实例连续处理 ≥10 万个不同前缀后，新前缀第二次出现时的 L2 准入率与首小时相差 ≤1 个百分点；每 60 s 被访问一次的对象 24 h 内因 TTL 被删除次数为 0；由 CI 中的加速时钟长跑断言。
- TTFT 保护：冷层引入的任何单次等待（RETRY、排队、drain）≤ min(500 ms, 0.5×t_rec)，claim 持有方被 kill -9 后跟随者 P99 额外等待 ≤1 s，并导出等待时长直方图。
- 删除安全：对单个实例注入错误的 MAC 密钥、temp_bucket、segment 开关、传输模式与凭据，健康对象或段被墓碑数为 0；每次物理删除都能追溯到 kvcat 对该行实际字节或放置信息的独立复核。
- 特性滚动：N≥4 实例滚动开启与回滚 segment 的 30 分钟混跑期内，健康行误删为 0，已发布行可读率 ≥99.9%；读能力与写开关解耦并经 register 能力协商。
- 崩溃一致性：kvcat 在任意点 kill -9 叠加 S3 故障注入（LIST/GET 5xx、超时、部分写）≥1000 轮，恢复后的目录必等于某条真实时间线，RPO ≤ persist_interval_s，读失败与未知版本一律 fail-closed。
- 空间核算：启用 segment 后段内死字节占比 ≤20%，GC 淘汰的逻辑字节与实际释放的物理字节之比 ≤1.1，两者均有指标与告警。
- 失败分类契约：FFI 的每个失败码经真实 wheel 的契约测试逐码校验；skip 与取消不计入熔断和 vLLM 背压；404/len/xxh3/mac/5xx/403/timeout 各有独立指标、按键冷却与升级路径。
- 真实 vllm==0.35.0 契约测试覆盖 drain/reset/sleep/wake、deferred_release、背压与 RETRY；fenced 模式同 epoch 重置后 ≤2 s 恢复服务，未确认权重版本的实例跨权重命中为 0。
- 故障隔离：任意持锁 panic 注入后 EngineCore 存活且冷层降级为 MISS；kvcat ≤10 s 内自动重启并回放恢复；readyz 反映关键锁与全部后台循环心跳。
- 规模：fleet_size=100 可如实配置启动，活跃实例数变化后舰队并发 PUT 5 s 内收敛到上限的 1.2 倍以内；作业截止期按字节数与实测带宽伸缩，正常负载下因截止期取消的写入键占比 ≤0.1%。
- 质量门禁：Rust 行覆盖率 ≥80%；claim/publish、WAL 回放、epoch 切换、release 令牌四个状态机有 loom/shuttle 或属性测试；多实例故障注入与长跑每晚执行并作为发布门禁。

**架构成熟度 — 达到业内领先所需条件（批复官）**

- 有界等待：任一实例 kill -9 或限速时，其他实例同前缀请求的额外等待 p99 ≤ min(0.5 s, 0.25×t_rec)，且有可配置的绝对上限；2048 键前缀的 lookup（含 RETRY 路径）每步占用调度线程 ≤ 1 ms。
- 存储黑洞：单端点 DROP 后 2 s 内摘除或熔断，冷命中 TTFT 相对关闭冷层的劣化 ≤ 10%；两端点坏一个时，冷读成功率 ≥ 99%，吞吐不低于剩余端点能力的 90%。
- 缓存有效性：用量低于高水位时，默认类对象不因固定时长被删除；链路空闲时，8–16 实例中的单个空闲实例对 ≥ 8K token 的 70B 级冷命中准入率 ≥ 95%；第二次出现的前缀写入成功率 ≥ 95%。
- 目录恢复：kill -9 后 RTO < 10 s（1M 对象）、< 30 s（10M）；RPO ≤ 1 s，并导出距上次成功持久化的时间；持久化失败 60 s 内告警；目录全丢后可由数据对象自描述重建，10M 对象 < 10 分钟；任何目录丢失或回退场景下有效对象误删数为 0。
- 目录高可用与 fencing：双写者注入测试中静默覆盖次数为 0；故障转移 < 15 s；目录不可用期间，已知对象（含 segment）的读成功率 ≥ 99%。
- 规模：100 实例、10M 对象、3 万活动 claim 下，claim/publish/delta p99 < 20 ms，kvcat CPU < 4 核；delta 载荷只与变化量成正比；配置中没有舰队规模硬上限；容量信号读取失败时停写并告警。
- 删除与回收正确性：各类宽限 ≥ 增量传播上界 + 舰队最大截止期，由配置校验强制；宽限违例指标有真实递增点并经故障注入验证；segment 模式下记账释放与 statvfs 实际释放偏差 < 5%，平均存活率 ≥ 70%。
- 混合配置安全：segment 开关、传输模式、版本任意混跑 24 小时，有效对象误删数为 0；注册时交换桶、能力与格式版本，不兼容即拒绝；升级与降级矩阵在 CI 中执行。
- 身份：namespace 身份包含权重内容哈希，同名换权重后旧 KV 命中数为 0，并有自动 A/B 输出一致性测试；占位指纹无法启动；每实例独立凭据，心跳、claim、上报绑定认证主体，实例只能写本模型的桶。
- 多模型资源仲裁：同一存储节点上所有桶与 namespace 的读写份额之和不超过链路与写预算；淘汰量按超额份额分配，未超额的桶损失 < 5%。
- 契约与混沌门禁：每日用真实 vLLM 0.35.x 与 main wheel、真实 RustFS 与最小权限 IAM 跑构造、存取、drain 用例；混沌套件覆盖 kill -9、SIGSTOP、网络 DROP、加载途中删除，通过标准为请求失败数 0、TTFT ≤ (1+β)·T_rec、调度步 p99 升幅 ≤ 5%。
- 选型依据：在相同硬件上完成 RustFS kv-cache 引擎与现方案的对比（lookup 延迟、单客户端批量读 ≥ 10 GB/s、GET/PUT p99、回收速率、故障半径），并以书面结论决定 kvcat 的职责范围。

## 3. R4 的 50 条发现：逐条批复

| 条目 | 维度 | R4 级别 | 终审级别 | 批复 | 依据 | 引用比对 | 主要修正 |
|---|---|---|---|---|---|---|---|
| OR-01 | 工程成熟度 | high | high | 修正后通过 | 核验员 + 批复官一致 | 21/21 | 1) 「FileNotFoundError/等待超时」应为仅 FileNotFoundError（Popen 先于 wait_http 抛出）。2) R4 引的 harness.py:147 是拼命令行，启动进程在 :153（KVCat 在 :215）。3) tests/engine 只依赖 mocks3 二进制，kvcat 用的是 Python 的 FakeKvcat。4) 「触发前提：干净 runner/新开发者」低估了现状：14/ |
| OR-02 | 代码成熟度 | high | high | 修正后通过 | 核验员 + 批复官一致 | 26/26 | 认可一审的全部更正（raw-key 路径需要 corrupt 报告、存在不需要 report 的 TTL 路径、dwpd.rs:248-258 与本条无关、gc.rs 的原串回退是 reconcile 孤儿墓碑的删除通道）。补充一点影响口径：模板实例策略已授予 kv-*/kv/* 的 PutObject，机群内实例本来就能用覆盖写毁掉任意对象，所以真正的增量风险是只拿到 token 的一方（token 经明文 HTTP 传输）获得删除能 |
| OR-03 | 工程成熟度 | high | high | 修正后通过 | 核验员 + 批复官一致 | 45/45 | R4 所列行号准确。更正：1) 「新 snap 回退路径 403」不成立，R4 建议里的「实例加 kvcat-meta/kv-*/.../snap-latest」应删除——那是文档与测试里写的、代码未实现的布局。2) _epoch.json 不是 legacy 升级专属，而是每个数据桶首次启动的必经路径，等同 R2-10 未真正修复。3) ns 回收在 RustFS 上是静默假成功而非持续失败。4) seg/* 三条的前提是 segme |
| OR-04 | 工程成熟度 | high | high | 修正后通过 | 核验员 + 批复官一致 | 44/44 | 1) 验证者称「4 个用例都要经过 _req_ctx」不准确：test_ts2_fenced_switch_failure_and_kvcat_restart（:272-311）不调用 _req_ctx 与 _make_job；启用后是 3 个用例 TypeError，第 4 个还需要 KVS3_REAL_FENCED、KVS3_REAL_KVCAT_ADMIN_TOKEN、KVS3_REAL_WEIGHTS_VERSION_FILE  |
| OR-05 | 代码成熟度 | high | **low** | 修正后通过 | 核验员 + 批复官一致 | 16/16 | 更正一审的一处结论：在真实 native 引擎上，取消结果不会以 result=skipped、success=True 上报。Completion.failures 是 Vec<u8>，在 pyo3 0.23.5 下转成 bytes，_completion_failures 只接受 list/tuple，于是全部退化为 FAIL_TRANSIENT，结果是 store_jobs_total{failed} 与 success=Fals |
| OR-06 | 执行效率·数据面 | high | **medium** | 修正后通过 | 核验员 + 批复官一致 | 14/14 | 1) 严重度 high→medium。2) 触发条件收窄：积压到 4096 需要 allow_unclaimed_writes=true，或 claim 持续成功而 publish 持续失败。3) 影响面低估：control 锁还被 EngineCore 调度线程每个 lookup 键获取，且持有 GIL。4) dedupe 在现有不变量下是纯冗余。5) publish 失败后 ≤500 条 requeue 的 merge（lib.rs |
| OR-07 | 执行效率·控制面 | high | high | 修正后通过 | 核验员 + 批复官一致 | 18/18 | (1) 不接受一审「默认与模板部署下必然触发」的结论：默认 durability_by_class 把 auto/session 映射为 temp，kvcat 按 t_store 在 300 s 后过期，模板没有覆盖。按舰队写预算 995.6 MB/s 与 16-20 MiB 行计算，默认目录只有约 1.4-1.8 万对象，单次构建约 2-6 ms，开销可忽略。要出现 R4 描述的规模，需要按文档把 durability_by_clas |
| OR-08 | 执行效率·控制面 | high | high | 修正后通过 | 核验员 + 批复官一致 | 25/25 | (1) 阈值约 36-51 万对象，不是 R4 的 75-110 万。(2) 不接受一审「默认 20 盘模板必然触发」的结论：默认 temp TTL 下目录约 1.4-1.8 万对象，state 仅约 2 MB。对象路径需要改为 durable；改后按满写预算与 18 MiB 行约 2.7 h 即越线。(3) 默认部署下真正可达的是 frontier 路径：约 104 万条，相当于全舰队约 48 req/s 持续 6 h（16 实例各  |
| OR-09 | 执行效率·控制面 | high | **medium** | 修正后通过 | 核验员 + 批复官一致 | 17/17 | (1) O(对象数×页数) 只在 segment_max_chunks>=2 时出现。(2) 在默认 temp TTL 下即使开启 segment，目录也只有约 1.6 万对象，仍不成问题。(3) 持的是全局锁。(4) 补充 orphans.contains 的平方级成本。 |
| OR-10 | 架构成熟度 | high | high | 修正后通过 | 核验员 + 批复官一致 | 20/20 | 1) “segment GET 整 job 失败”只在 segment_max_chunks≥2 且 rdma.mode=http 时成立；默认关闭，模板未开。2) R4 漏了已有降级：读份额回退 link/fleet_size，写速率回退静态值，600 s 后自动停写。3) 双写覆盖是静态推论，需要误起第二实例才触发。4) R4 低估了放大：segmap 失败不计熔断，kvcat 主机黑洞时每个 GET job 要等 min(dead |
| OR-11 | 架构成熟度 | high | high | 修正后通过 | 核验员 + 批复官一致 | 19/19 | 1) 仅在启用 segment packing 时触发。2) “1h 后被清扫”不准确：宽限相对创建时间；状态整体丢失或回退时，历史 segment 在启动清扫中立即成批删除，这比 RPO 窗口严重得多。3) WAL LIST 失败或段损坏时，丢失窗口是全量周期 300 s 而非 30 s，且启动不失败、不留标记。4) GET 侧误报 absent 对 kvcat 无副作用（键已不在 state）。5) 新增修复顺序约束：R4 把 OR |
| OR-12 | 架构成熟度 | high | high | 修正后通过 | 核验员 + 批复官一致 | 22/22 | 1) 应补充已有但不足的缓解：文档要求每桶一个 kvcat，lint 的 R2-31 检查只在同一次调用传入多份配置时生效；两者都不是运行期保护。2) 错配模板是 kv-llama31-8b、kv-qwen3-32b、kv-dsv3 三个桶。3) 首轮复核仍低估了速度：默认 auto/session→temp 且 TTL 300 s，错桶模型的对象写入约 5 分钟后就从目录消失，但删除请求打在 kvcat 的桶上，对象本体永不删除，也不 |
| OR-13 | 执行效率·控制面 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 24/24 | (1) R4 高估了 report：16384 键/s 的上限在本工作负载下不可达。(2) R4 低估了 retire：除 3 份键列表外，还有每键多次分配与多次 BTree 操作。(3) 锁是全局锁，会停住所有 ns 的接口。(4) 默认 temp TTL 下目录约 1.6 万对象，retire 只需几十毫秒；秒级停顿需要 durable 的大目录。 |
| OR-14 | 执行效率·数据面 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 13/13 | 1) “prefetch 命中也先付 RTT”基本不可达：prefetch 只取 legacy 键，有 seg 映射的行通常没有 legacy 对象，只有遗留的孤儿 legacy 对象例外。2) 引擎侧每键 kid String 有 3 份（get.rs:1142、1155、kvcat_client.rs:298）。3) 失败不回退、不进熔断器，R4 未强调。4) 须注明默认关闭。 |
| OR-15 | 执行效率·数据面 | medium | **low** | 修正后通过 | 批复官改判 | 12/12 | 1) 生产行大小下并发上限是 12–16，不是 64；64 只在行 ≤4 MiB 时成立。2) 上限只约束缓存条目，不约束已 spawn 的任务。3) R4 建议的“命中移交数据避免二次拷贝”不可行：vLLM 在 lookup 返回 HIT 之后才分配槽位。4) 须注明默认关闭。 |
| OR-16 | 执行效率·控制面 | medium | **low** | 修正后通过 | 批复官改判 | 17/17 | (1) 遍历的是已到期前缀，不是全部索引。(2) 克隆只在候选更优时发生。(3)「约 250 s 排空」不成立，按已有实测约 70 min，瓶颈在 DeleteObjects。(4) 同一轮里更值得处理的是对 frontier 与 claims 的全表 retain（见 G-EFFC-06、V-EFF-1-A3）。 |
| OR-17 | 执行效率·数据面 | medium | **low** | 修正后通过 | 核验员 + 批复官一致 | 13/13 | 1) 锁与信号量约 18 次/对象：引擎 13 次、can_spawn_next 每对象 2 次 breaker、S3 客户端 3 次。R4 的 9–12 与 verifier 的 16 都偏低。2) 开发方自测 get_into 为 25 次分配/对象（R3_RESIDUAL_EVALUATION 第 69 行），R4 的 14 偏低。3) “高 QPS 下竞争集中”在设计负载下不成立。4) 严重度 medium→low。 |
| OR-18 | 执行效率·数据面 | medium | **low** | 修正后通过 | 核验员 + 批复官一致 | 15/15 | 1) 行为低估：200 时每个 span 会读完整个对象，不只是到首个目标偏移。2) “数十倍”高估：放大倍数不超过每段行数，示例配置 8×，20 MiB 行在 256 MiB 上限下最多 12×。3) 触发面：直连 RustFS 1.1.0 不触发。4) segment_max_bytes 默认值定义在 config.rs:29，R4 引的 553-557 是测试断言。5) 严重度 medium→low。 |
| OR-19 | 执行效率·数据面 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 14/14 | 1) 成本低估：还包括缺页、清零、munmap 与 8 次整行 xxh3，且整段阻塞一个 worker；估 60–90 ms，未实测。2) “串行”只限组内，组间仍受 perform_uploads 窗口并发，许可在回退前已释放。3) 回退会对每行重算 xxh3；401/403 会先整段重传一次。4) 最多 3 组并发时额外占用 480–768 MiB 内存。5) 须注明默认关闭。 |
| OR-20 | 代码成熟度 | medium | **high** | 修正后通过 | 核验员 + 批复官一致 | 19/19 | 认可一审对前提、系统性与严重度的更正。补充一个比配置错误更常见的触发面（R4 与一审均未列）：读路径能否识别 segment 由写侧开关 segment_max_chunks 与传输模式共同决定，滚动开启、按文档回滚或混用 RDMA 的机群里，未开启的实例读 segment 行会得到 legacy 404 并上报 absent，被同一处无效复核确认后删除整段。单列为 A-CODE-01。 |
| OR-21 | 代码成熟度 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 17/17 | 认可一审：窗口起点是 G1（gc.rs:651）而不是 DELETE 发出时刻；只影响 legacy 键，segment 键按作业唯一；比较 xxh3 对内容寻址键无效，因为同键重写内容相同。 |
| OR-22 | 代码成熟度 | medium | **low** | 修正后通过 | 核验员 + 批复官一致 | 15/15 | 认可一审的范围收窄与降级。同源的另一半问题是 purge、就地放置更新与访问热度都不进 WAL，应与时间戳一并修，否则只修时间戳不能让回放等价。 |
| OR-23 | 代码成熟度 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 12/12 | 认可一审：“异常 Python 调用即可使引擎永久失效”应限定为直接误用 _native 的场景；PyO3 把 Rust panic 转成 BaseException 子类，后果是 EngineCore 退出而不是冷层降级；row_bytes=0 取决于构造参数。 |
| OR-24 | 代码成熟度 | medium | **low** | 修正后通过 | 核验员 + 批复官一致 | 16/16 | 认可一审：删除“空 endpoints 运行时 panic”；“typo 静默吸收”只适用于直接构造 _native.Engine 的工具与跨语言字段漂移（已有实例 write_burst_bytes，见 V-CODE-2-A5）；不能直接在 EngineConfig 顶层加 deny_unknown_fields。 |
| OR-25 | 代码成熟度 | medium | **low** | 修正后通过 | 核验员 + 批复官一致 | 14/14 | 认可一审：失败后残留的是 slot_region 与 RDMA transport，dispatcher 随 runtime 关停；tokio Runtime 自带 Drop，缺的是优雅关闭。 |
| OR-26 | 工程成熟度 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 24/24 | 1) R4 列为证据的 4 个 benches/results/*.json 不在仓库，build_id 无法由仓库核实，应改用 R3_RESIDUAL_EVALUATION:3 自述的 adf7b34 与提交序列。2) 两次拷贝的位置是 memory.rs:96-103（全局锁内）与 api.rs:299；R4 引的 api.rs:306 不在基准路径上。3) R4 漏掉 PUT：0.50–0.52 GiB/s 测到的是 mocks3 |
| OR-27 | 执行效率·数据面 | medium | **low** | 修正后通过 | 核验员 + 批复官一致 | 15/15 | 1) is_tentative 的重复探测只发生在键确实在 tentative 表中时。2) “整请求 O(P²)”不成立：prompt-only 模板每请求约重算 1–2 次；session-pool 模板为每个 decode chunk 一次。3) 0.33→1.24 µs/key 无法复核：benches/results/ 被 .gitignore 排除；且 vLLM 遇 MISS 即停止扫描，该场景不代表真实序列。4) 严重度  |
| OR-28 | 工程成熟度 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 12/12 | R4 行号准确。更正：harness.native_build_status 不是「判不出」，而是对镜像产物不适用；把镜像构建的 .so 放进仓库树时，expected 已知则 :70-72 恒判 stale。补充：单测 build_id_is_exported 在无 .git 环境必失败；build id 是短哈希且无 dirty 标记；--prebuilt 路径的 wheel 带宿主机构建时的短哈希，但清单同样不记录也不校验。 |
| OR-29 | 工程成熟度 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 11/11 | R4 行号准确。更正：「Cargo.lock 在 wheel 构建阶段可被解析更新」在镜像路径上被 Dockerfile:50 的 --locked 实际兜住（cargo 的锁文件校验是 workspace 级的），真正没有保护的是 CI——ci.yml:22、24、28 的 clippy、test、maturin 全部不带 --locked，锁文件过期的提交会在 CI 通过、到镜像构建才失败。补充：apt 包同样未固定；按推算 HEA |
| OR-30 | 工程成熟度 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 10/12 | R4 行号准确。「本地 dist wheel 的 Requires-Python 为 >=3.10」无法核实（dist/ 被忽略，不在快照内），结论不依赖它；HEAD 的 pyproject.toml:9 已是 >=3.12。补充：build-image.sh:117 的硬编码版本断言；--prebuilt 产物的清单没有来源标记（见 V-ENG-2-A5）。 |
| OR-31 | 工程成熟度 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 6/6 | 1) R4 把「Python unit 100%」当作既成事实，但该步骤在 CI 中没有通过记录（抽查的 #1、#13 均失败，#14 被跳过），只能是本地数字，静态无法核实。2) dev-plan 同一段还要求 PR 阶段跑「契约测试（v0.35.0，CPU）」、nightly 跑 slots.rs fuzz 与 1 h soak，同样缺失（见 G-ENG-10）。 |
| OR-32 | 工程成熟度 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 11/11 | 1) 「现有 4 个结果文件 build_id 均非 HEAD」应改为仓库内没有任何结果文件。2) README 的原文是相关路径「are documented in docs/install-deploy.md」，「实测」措辞在 install-deploy.md:3-4、:288。3) 真机验证日期（12-21）早于全部 14 次 push；实测 RustFS 为 1.0.7，方案基线为 1.1.0。4) 两处文档对真机模型的描述不 |
| OR-33 | 架构成熟度 | medium | medium | 批复通过 | 核验员（证据经机械比对） | 8/8 |  |
| OR-34 | 工程成熟度 | medium | medium | 批复通过 | 核验员（证据经机械比对） | 4/7 |  |
| OR-35 | 工程成熟度 | medium | **low** | 修正后通过 | 核验员 + 批复官一致 | 9/9 | R4 行号准确，其中 :423 指向的是配置文件而非脚本。「事故结论不可验证」只对外部脚本那一半成立。文档引用缺失脚本背后真正的缺口——仓库没有交付任何 vLLM 进程的启停与监管工件——已由 G-ENG-12 单列。 |
| OR-36 | 工程成熟度 | medium | medium | 批复通过 | 核验员（证据经机械比对） | 3/4 |  |
| OR-37 | 代码成熟度 | medium | **high** | 修正后通过 | 核验员 + 批复官一致 | 15/15 | 认可一审：verify.rs:78-88 是死代码，legacy 依据应引用 http1.rs:727；影响不限于“先写后开 MAC”，还包括主动降级；攻击者不需要 seg/ 前缀的写权限。注意修复顺序：在 OR-20 修好之前，空 mac 不能按 corrupt 上报，否则会触发大面积误墓碑。 |
| OR-38 | 架构成熟度 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 10/10 | 1) register 带了顶层 bucket，只是被丢弃（OR-12）；真正不带的是 temp_bucket 与 catalog_meta_bucket。2) 两个方向不对称。引擎配了而 kvcat 没配：temp 桶对象只能靠 RustFS 生命周期兜底。kvcat 配了而引擎没配：更严重，主桶对象永不释放，每小时又被 reconcile 重新采纳为 temp，300 s 后再次只删目录不删对象。3) 默认与模板部署不触发。 |
| OR-39 | 架构成熟度 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 13/13 | 1) snapshot 二进制不止 magic，对未知 flags 与 filter kind 会拒绝。2) HTTP 路由有 /v1 前缀，缺的是能力协商。3) 首轮所称“上一发布版本”实为上一轮评审的提交 32b6a4e，项目没有正式发布记录。4) epoch 文件的 version 只写不读。5) R4 的“加 format_version、遇高版本不写回”保护不了已存在的旧二进制。 |
| OR-40 | 架构成熟度 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 14/14 | 1) 实例 ID 缺省值写错：真实 vLLM 0.35.0 下是每进程 uuid4，hostname:pid:dp_rank 只是 engine_id 为空时的回退（mock 环境）。2) 漏了 300 s 无心跳清除这条路径，它不需要任何重启。3) 漏了无法对未上线实例预置。4) R4 建议按“稳定 engine_id”持久化，其前提不成立，照做会得到一张永远匹配不上的表。 |
| OR-41 | 工程成熟度 | medium | medium | 修正后通过 | 核验员 + 批复官一致 | 22/22 | 1) 「multipart 三阶段/Abort 无法在 tier-1 回归」需收窄：引擎 lib.rs 有 10 个 rdma_put_* 单测（:6682、6793、6856、6897、6930、6977、7010、9435、9610、11365；验证者只数到 7 个），对着脚本化假 S3 覆盖了控制流；缺的是有状态的端到端语义、Python/tier 级覆盖以及对真实 RustFS 响应形状（如 x-amz-rdma-reply）的 |
| OR-42 | 架构成熟度 | medium | medium | 批复通过 | 核验员（证据经机械比对） | 7/7 |  |
| OR-43 | 代码成熟度 | low | low | 修正后通过 | 核验员 + 批复官一致 | 14/14 | 认可一审：残留 WAL 的前提是清理失败或关闭周期性全量持久化；legacy ns 丢失发生在升级后的第二次重启，后果是空目录加 reconcile 重建。 |
| OR-44 | 代码成熟度 | low | low | 修正后通过 | 核验员 + 批复官一致 | 12/12 | 认可一审：all 模式仍读取顶层 max_offload_tokens 是预期行为而非缺陷；按现有 digest 定义引擎侧无法校验摘要；附带问题是 signed 模式在调度线程上每请求读一次密钥文件。 |
| OR-45 | 代码成熟度 | low | low | 修正后通过 | 核验员 + 批复官一致 | 9/9 | 认可一审：R4 设想的“URI 解析限 ASCII”在锁定的 http 1.6.0 下不成立，但可达面只有 mocks3；是否真能送达还取决于 hyper/httparse 是否放行原始 UTF-8 字节，需运行确认。 |
| OR-46 | 工程成熟度 | low | low | 修正后通过 | 核验员 + 批复官一致 | 17/17 | 1) get.rs:518-519 的注释并无错误，R4 对它的指摘不成立。2) R4 漏列 install-deploy.md:182 与 :282。3) meta 布局在 migration-r3.md:12-14、deploy/iam/README.md:27-28、protocol.md:58-60 中的描述与代码不一致，这是 OR-03 中快照路径被误读的来源。4) ops-runbook.md:80-82 列出的 WAL 日 |
| OR-47 | 执行效率·数据面 | low | low | 修正后通过 | 核验员 + 批复官一致 | 12/12 | 只有计数需要修正：开发方自测 get_into 为 25 次、put（9 项元数据）为 60 次（dev-docs/R3_RESIDUAL_EVALUATION_2026-12-23.md 第 69 行），加上引擎自建头 map，PUT 合计约 80 余次；R4 的 GET“约 14 次”偏低。 |
| OR-48 | 执行效率·控制面 | low | low | 修正后通过 | 核验员 + 批复官一致 | 19/19 | (1)「队列满 1024 时每轮重建」的前提基本不可达，只在瞬时突发时出现。(2) 拥塞时单次份额计算为 O(N^2)，但在 100 实例以内仍可忽略。(3) heartbeat 真正值得改的是无谓地取全局 namespaces 写锁。 |
| OR-49 | 工程成熟度 | low | **medium** | 修正后通过 | 核验员 + 批复官一致 | 5/5 | 事实全部成立；严重度由 low 调为 medium。Python 侧同样没有任何锁定的依赖清单（构建与测试工具均为范围版本）。 |
| OR-50 | 代码成熟度 | low | low | 修正后通过 | 核验员 + 批复官一致 | 14/15 | FACTS_R4 把“四个 crate 根”更正为三个是错的：实际 4 个 crate 根、3 个 package。 |

### OR-01 — 修正后通过（high）

- **核实后的行为**：CI 只有一个 job、11 个步骤（触发：push main / pull_request）：fmt → clippy → `cargo test --workspace` → maturin 构建 wheel（同时 `pip install 'maturin>=1,<2' pytest pytest-cov`）→ `pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100` → `pytest tests/contract tests/engine tests/e2e tests/mocks3` → wheel import smoke。全流程没有任何一步构建 kvcat/mocks3 的可执行文件：两个 crate 只有 [[bin]]+src/，没有集成测试目标，`cargo test` 只把 bin 编成 deps/ 下的单测可执行文件；而 tests/support/harness.py:19-21 默认从 target/debug/{mocks3,kvcat} 取二进制，并在 :153/:215 直接 Popen，没有存在性检查、自动构建或 skip。numpy 只在 tests/unit/test_mock_vllm_contract.py:9 被无保护导入，pyproject.toml 没有任何依赖声明。ruff/mypy 只出现在 ci/pipeline.yml:9-10，该文件不被任何 runner 发现或引用。运行时事实：GitHub 上 `ci` workflow 在 main 共 14 次运行，全部失败；#1–#13 都在 “Python unit coverage” 失败（#13 的注解为 exit code 2，即 pytest 的中断码，在非交互环境下对应收集错误），集成步骤与 wheel smoke 从未执行；#14（仅新增文档的 7cf9893e36）在更早的 “Rust clippy” 步骤失败（exit code 101），而 Rust 代码相同的 #13 该步骤是通过的。
- **子论点**：
  - [CONFIRMED] `cargo test --workspace` 不产出 target/debug/{mocks3,kvcat} —— kvs3-kvcat、kvs3-mocks3 只有 [[bin]] 与 src/，没有 tests/ 目录，也没有 [[test]]/[[bench]]/[[example]] 目标；Cargo 文档规定 bin 只在有集成测试被构建时才作为普通可执行文件构建，否则只生成 target/debug/deps/<bin>-<hash> 的单测可执行文件。clippy（check 模式）与 maturin（只构建 engine 的 release cdylib）也不会产出这两个文件。
  - [CORRECTED] CI 的 pytest 集成步骤在干净 runner 上 FileNotFoundError/等待超时 —— 只会是 FileNotFoundError：harness.py:153/215 的 subprocess.Popen 先于 wait_http 抛出，不存在等待超时。受影响的是 tests/engine 12 个（只需 mocks3，kvcat 用 Python 的 FakeKvcat）、tests/e2e 6 个（mocks3+kvcat）、tests/mocks3 2 个中的 1 个；tests/contract 18 个不依赖二进制。该步骤在 GitHub 上从未真正执行过（14 次运行全部被 skipped），因此这是修好前序失败后才会暴露的下一个失败点。
  - [CONFIRMED] numpy 未声明、CI 未安装，unit 步骤会在收集阶段失败 —— 静态：ci.yml:27 只安装 maturin/pytest/pytest-cov（均不传递依赖 numpy），tests/unit/test_mock_vllm_contract.py:9 无保护地 import numpy，pyproject.toml 没有任何依赖声明。运行时：GitHub 运行 #1–#13 的失败步骤全部是 “Python unit coverage”，#13（sha 7def267）的注解是 exit code 2，即 pytest 的中断码（非交互环境下对应收集错误），与 numpy 导入失败一致。
  - [CONFIRMED] ruff/mypy 只存在于不被任何 runner 执行的 ci/pipeline.yml —— ci.yml 中没有 ruff/mypy；ci/pipeline.yml 不在 GitHub/GitLab 的默认发现路径上，全仓没有其他文件引用它；pyproject.toml 也没有 ruff/mypy 配置。dev-plan §9.2 的 PR 阶段要求 ruff+mypy。
  - [CONFIRMED] 两套 CI 定义漂移：pipeline 的 PR 阶段不含 e2e，而 GitHub 每次 push/PR 跑 e2e —— pipeline.yml:16-19 只有 unit/contract/engine/mocks3；ci.yml:44 含 tests/e2e。pipeline.yml:3 自称 GitHub 定义是它的 mirror，但 ruff/mypy、nightly、release（含模板 lint，:40）都只在 pipeline 里。
  - [CORRECTED] 触发前提：干净 runner/新开发者 —— 这不是条件性风险而是现状：GitHub 上 ci workflow 共 14 次运行、14 次失败，自 2026-12-22 引入起从未变绿。README:38-41 的本地流程同样没有装 numpy、没有构建两个二进制。
- **已排查的缓解因素**：逐项查找并排除了：(1) crates 下是否有 tests/、[[test]]、[[bench]]、[[example]]（无）；(2) harness 在二进制缺失时是否自动构建、skip 或给出可操作报错（无；只有 KVS3_BIN_DIR/KVS3_MOCKS3/KVS3_KVCAT 环境变量覆盖，CI 未设置；仅 tests/env/tier1.sh:27-28 有存在性检查）；(3) numpy 是否有 importorskip/try 保护（测试文件没有，只有 mock 的 tiering/base.py:8-11 有）；(4) maturin/pytest/pytest-cov 是否会传递安装 numpy（不会）；(5) 是否有别的 workflow、Makefile、pre-commit、.gitlab-ci.yml 引用 ci/pipeline.yml 或运行 ruff/mypy（无）；(6) pyproject 是否有 ruff/mypy/coverage 配置（无）；(7) README 的本地流程是否补了这两步（README:38-41 同样缺失）；(8) ci.yml 是否有 schedule/nightly 触发（无）。
- **对 R4 的修正**：1) “FileNotFoundError/等待超时”应改为仅 FileNotFoundError。2) R4 引的 harness.py:147 是拼命令行，真正启动进程在 :153。3) tests/engine 只依赖 mocks3，kvcat 是 Python 的 FakeKvcat（R4 原始报告称两者都依赖，不准确）。4) “触发前提：干净 runner/新开发者”低估了现状：GitHub 上 14/14 次运行失败，自 workflow 引入（#1，2026-12-22）起从未变绿。5) 缺二进制的失败在 GitHub 上尚未真正发生过（步骤 10 一直被 skipped），它是修好 numpy 之后才会暴露的下一个失败点。6) R4 的修复清单不足以让 HEAD 变绿：快照提交的运行 #14 已在更早的 clippy 步骤失败。根因需要登录看日志才能确定——可能是 ci.yml:13 的 `@stable` 浮动工具链带来新 lint（按 Rust 6 周发布节奏推算 2026-12-24 正好有新 stable，属推断），也可能是依赖下载瞬时失败；两种情况都说明还需要固定工具链并缓存依赖。7) 本项是第二轮评审 BD-1 的遗留：当时已指出 kvcat、mocks3 没有集成测试、按 pipeline 接入后在干净 runner 上必然失败。
- **量化复算**：GitHub Actions：ci workflow 14 次运行 → 14 次失败（100%）。“Python unit coverage” 执行 13 次、失败 13 次；“Python contract/engine/e2e/mocks3” 与 “Wheel import smoke” 执行 0 次；fmt/clippy/cargo test/wheel 在 #1–#13 全部通过，#14 的 clippy 失败。若前序步骤修好，缺二进制会让 12（engine）+ 6（e2e）+ 1（mocks3）= 19 个测试函数报错，占该步骤 18+12+6+2 = 38 个的一半。以上为实测计数，不是估算。
- **级别判断**：维持 high。这里不是“可能失败”，而是合并门禁事实上不存在：14 次运行 100% 失败，Python 单测与覆盖率门禁 13 次执行 0 次通过，Python 集成层（engine/e2e/mocks3/contract 共 38 个测试函数）在 CI 中执行次数为 0，R3 的 RDMA、segment、WAL 等功能全部是在红灯下直接推到 main 的。对应量表中“默认即坏”的一档；不直接影响运行时数据面，所以不到 critical。
- **R4 修复建议评估**：insufficient；更优修复：R4 的三项（构建二进制、声明 numpy、统一 CI）必要但不够，建议按“先变绿、再变严、最后强制”落地：(1) 固定工具链：新增 rust-toolchain.toml，channel 与 deploy/docker/Dockerfile:2 的 RUST_VERSION 保持同一个值，所有 cargo/maturin 命令加 --locked；另设每周一次、不阻塞的 canary job 用最新 stable 跑 clippy，提前暴露新 lint。(2) 依赖声明与锁定：pyproject 增加 [project.optional-dependencies].test（pytest、pytest-cov、numpy），并生成带哈希的约束文件，CI 用 --require-hashes 安装。(3) 拆分 job 并复用产物：lint（fmt/clippy/ruff/mypy）、rust-test（cargo nextest 或 cargo test，随后 `cargo build --locked -p kvs3-mocks3 -p kvs3-kvcat` 并上传二进制）、wheel（maturin build --release --locked 并上传）、py-unit（安装 wheel 后跑覆盖率）、py-integration（下载二进制，设置 KVS3_BIN_DIR，跑 contract/engine/e2e/mocks3）；加 cargo 缓存，action 以 commit SHA 固定。(4) 聚合必需检查：一个 if: always() 的 required job 校验所有上游结论为 success、JUnit 中 skipped 不超过白名单、收集到的用例数与仓库内清单一致，防止静默掉测；RustFS 自己的做法可参考（rustfs-1.1.0 docs/testing/ci-gates.md 第 27、77 行）。(5) harness 在二进制缺失时立即给出带 `cargo build -p …` 与 KVS3_BIN_DIR 提示的错误。(6) 删除 ci/pipeline.yml，或由同一来源生成；README 的 Build & test 改为调用同一个入口脚本，并能在固定的 builder 镜像里本地复现。(7) main 启用分支保护，要求 PR 与上述聚合检查（见相邻问题 V-ENG-1-A2）。验收标准：无缓存的全新 runner 一次通过。
- **需实测**：已取得 GitHub 公共 API 的运行记录（见证据）。还需要：(a) 登录查看运行 #14 的 clippy 日志，或在最新 stable 上本地运行 `cargo clippy --workspace --all-targets -- -D warnings`，确定是新 lint 还是网络失败；(b) 修复后在不带缓存的全新 runner 上跑通整条 workflow，并核对 `pytest --collect-only -q` 的用例数（unit 137 项、集成 38 项）与清单一致、skipped 为 0。
- **核验员证据**：
  - `.github/workflows/ci.yml:24`：`run: cargo test --workspace`
  - `.github/workflows/ci.yml:27`：`pip install 'maturin>=1,<2' pytest pytest-cov`
  - `.github/workflows/ci.yml:44`：`run: pytest tests/contract tests/engine tests/e2e tests/mocks3`
  - `.github/workflows/ci.yml:13`：`- uses: dtolnay/rust-toolchain@stable`
  - `tests/support/harness.py:19`：`BIN_DIR = Path(os.environ.get("KVS3_BIN_DIR") or (ROOT / "target" / "debug"))`
  - `tests/support/harness.py:153`：`self.proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)`
  - `tests/unit/test_mock_vllm_contract.py:9`：`import numpy as np`
  - `crates/kvs3-mocks3/Cargo.toml:7-9`：`name = "mocks3"`
- **批复官结论**（同意核验员）：静态部分全部可由代码复现：CI 只有一个 job，唯一的 Rust 构建/测试步骤是 cargo test --workspace；kvs3-kvcat 与 kvs3-mocks3 只有 [[bin]] 与 src/，没有 tests/ 目录或 [[test]]/[[bench]]/[[example]] 目标，按 Cargo 规则 bin 只有在存在集成测试时才构建为 target/debug/<bin>，clippy（check 模式）与 maturin（只构建 engine 的 release cdylib）也不产出这两个文件；harness.py:19-21 默认从 target/debug 取二进制并在 :153/:215 直接 Popen，无存在性检查。pip 只安装 maturin/pytest/pytest-cov，numpy 只在 tests/unit/test_mock_vllm_contract.py:9 被无保护导入，pyproject.toml 无任何依赖声明；ruff/mypy 只出现在不被任何 runner 发现的 ci/pipeline.yml。运行时部分我于 2026-12-25 用 GitHub 公共 API 独立复取：ci workflow 共 14 次运行，全部 failure、全部由 push 触发；我逐步核对了 #1、#13、#14 三次：#1 与 #13 的失败步骤是 Python unit coverage（#13 注解 exit code 2），其后的集成步骤与 wheel smoke 为 skipped；#14（7cf9893e36，仅新增文档）在更早的 Rust clippy 失败（exit code 101）。#2 至 #12 的失败步骤我没有逐一核对，沿用验证者的结论。exit code 2 与 pytest 收集错误一致（覆盖率不足为 1，conftest 导入失败为 4），与 numpy 缺失的静态推断吻合，但未见日志原文，属高置信推断。#14 的根因同样未见日志：按 Rust 每 42 天一版推算（1.85.0 为 2025-02-20），1.101 的发布日是 2026-12-24，恰在 #13 与 #14 之间，浮动 @stable 加 -D warnings 是最可能原因（推断）。维持 high：合并门禁事实上不存在，Python 集成层（38 个测试函数）在 CI 中执行次数为 0。
- **批复官修正**：1) 「FileNotFoundError/等待超时」应为仅 FileNotFoundError（Popen 先于 wait_http 抛出）。2) R4 引的 harness.py:147 是拼命令行，启动进程在 :153（KVCat 在 :215）。3) tests/engine 只依赖 mocks3 二进制，kvcat 用的是 Python 的 FakeKvcat。4) 「触发前提：干净 runner/新开发者」低估了现状：14/14 次运行失败，自 workflow 引入起从未变绿。5) 缺二进制的失败在 CI 上尚未真正发生（步骤 10 一直 skipped），它是修好 numpy 之后才暴露的下一个失败点。6) HEAD 的首个失败点已前移到 clippy，R4 的三项修复不足以让 HEAD 变绿，还必须固定工具链。7) 验证者给出的「unit 137 项」是 collect-only 口径，静态只能数到 unit 135 个、集成 18+12+6+2=38 个测试函数，参数化展开数需运行确认。8) 本项是第一轮 BD-1 的遗留。
- **批复官建议的修复**：按「先变绿、再变严、最后强制」落地，并把性能与可用性门禁挂在同一骨架上：(1) 立即变绿：新增 rust-toolchain.toml（channel 与 Dockerfile 的 RUST_VERSION 同值），cargo/maturin 全部加 --locked；pyproject 增加 [project.optional-dependencies].test（pytest、pytest-cov、numpy）并用带哈希的约束文件安装；pytest 前显式 cargo build --locked -p kvs3-mocks3 -p kvs3-kvcat 并设置 KVS3_BIN_DIR；harness 在二进制缺失时给出带构建命令的即时报错。(2) 拆分 job 并复用产物：lint（fmt/clippy/ruff/mypy/cargo-deny）、rust-test（nextest，debug 与 release 各一次）、wheel、py-unit、py-integration；action 以 commit SHA 固定，job 设置 timeout-minutes 与最小 permissions；每周一次非阻塞 canary 用最新 stable 跑 clippy。(3) 聚合 required check（if: always()）：校验上游全部 success、收集到的用例数与入库清单一致、白名单外 skipped 为 0。(4) main 启用分支保护：必须经 PR 且通过聚合检查，禁止直推与强推。(5) 删除 ci/pipeline.yml 或由同一来源生成，README 的 Build & test 调用同一入口脚本。(6) 在该骨架上挂入 nightly：真实 vLLM 契约、RustFS 最小权限冒烟、性能回归、fuzz 与 soak。验收：无缓存的全新 runner 一次通过；main 连续 30 天绿灯率不低于 99%，PR 门禁 p95 时长不超过 15 分钟。
- **批复官证据**：
  - `.github/workflows/ci.yml:24`：`run: cargo test --workspace`
  - `.github/workflows/ci.yml:27`：`pip install 'maturin>=1,<2' pytest pytest-cov`
  - `tests/unit/test_mock_vllm_contract.py:9`：`import numpy as np`
  - `.github/workflows/ci.yml:44`：`run: pytest tests/contract tests/engine tests/e2e tests/mocks3`
  - `tests/support/harness.py:19`：`BIN_DIR = Path(os.environ.get("KVS3_BIN_DIR") or (ROOT / "target" / "debug"))`
  - `tests/support/harness.py:153`：`self.proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)`

### OR-02 — 修正后通过（high）

- **核实后的行为**：api.rs 的 publish/report/segmap/claim 处理器只做 Bearer 校验，然后把反序列化结果原样交给 state.rs；publish→insert_present_impl 原样写入 key/seg/seg_off/len/mac。verify 默认开启、模板 IAM 下的三条删除链路：路径 A（不需要 report）：POST /v1/ns/{ns}/publish，条目为合法 key、durability=temp、seg=kv/<任意ns>/ab/cd/<hex>-g7.kv → 进入 temp_index；temp_ttl_s（默认 300 s）后 gc_tick 在 464-493 墓碑，seg 引用计数归零；temp_grace_s（默认 5 s）后 gc.rs:753-760 以（Temp 对应的桶，seg 原串）为删除目标，864 行发出 DeleteObjects。模板没有配置 temp_bucket，所以桶就是 s3_bucket。路径 B：同上但 durability 为空，再 POST /report 把该 key 放进 absent → pending_verify → gc.rs:202 用 legacy 键做 HEAD 得 404 → Some(true) → 墓碑 → grace_s（默认 60 s）后删除 seg 原串。路径 C：key 本身就是 kv/<任意ns>/…/<hex>-g7.kv（parse_key_id 失败，回退原串），放进 corrupt 列表且发布时 len/xxh3 与真实对象不符 → GET 比对不符 → Some(true) → 60 s 后 gc.rs:764 以原串删除。到达 DeleteObjects 的对象键：路径 A/B 是请求体里的 seg 原串，路径 C 是请求体里的 key 原串；合法 key 且无 seg 时是 kv/{URL 中的 ns}/{h01}/{h23}/{hex}-g{n}.kv。放行它的 IAM 语句是 deploy/iam/kvcat-policy.json 的第一条 Statement（s3:DeleteObject，Resource 为 arn:aws:s3:::kv-*/kv/*），即任何以 kv/ 开头的键；seg/*、_ns/* 在模板 IAM 下得到逐键 AccessDenied，kvcat 退避重试后 poison。
- **子论点**：
  - [CONFIRMED] /publish、/report、/segmap 不校验 key 格式、seg 前缀、len —— 处理器仅鉴权后原样下传（api.rs:192-228）；insert_present_impl 把 key/seg/seg_off/len/mac 原样写入（state.rs:807-838）。kvs3-common 已有 validate_key_id、parse_segment_object_key，但 kvcat 的 api.rs、state.rs 没有调用。api.rs 自带测试以 k1 这类非 key_id 键断言 published=1（api.rs:417-427）。/segmap 只读，不创建 ns。
  - [CONFIRMED] GC 以 o.seg 原串作删除对象；legacy 键解析失败回退原 kid —— gc.rs:753-766、17-22。补充：原串回退同时是 reconcile 孤儿墓碑的删除通道（reconcile.rs:125、205 以原始对象键作目录键），修复时不能直接删掉回退，应改成带类型标记的内部条目。
  - [CORRECTED] 先 publish 任意 key 再 report absent 即可墓碑并物理删除该 key 字符串 —— verify 默认开启。若该字符串处确有对象，absent 报告在 HEAD 200 时被拒绝（gc.rs:135-138），不会删除。可达路径是：(a) corrupt 报告，且发布时填入与真实对象不符的 len/xxh3（期望值取自该条目自身，gc.rs:203-213、158-164）；(b) 合法格式 key + seg=目标串 + absent 报告（verify 查 legacy 键得 404 即确认）；(c) durability=temp，不需要任何 report，temp_ttl_s + temp_grace_s 后自动删除（gc.rs:464-493）；(d) verify_enabled=false 时 report 直接墓碑（state.rs:1962-1973）。结论（可删除任意以 kv/ 开头的键串）不变。
  - [CONFIRMED] 最小权限 IAM 下物理删除限于 kv-*/kv/*，但可跨 namespace；IAM 更宽时为任意 key —— kvcat-policy.json 第一条 Statement。RustFS 1.1.0 对 DeleteObjects 逐对象鉴权，越权键得到逐键 AccessDenied，kvcat 记为删除失败并退避，10 次后 poison（state.rs:592-636）。桶由 kvcat 配置决定（s3_bucket 或 temp_bucket），请求方只能通过 durability 在两者之间选择。
  - [CONFIRMED] 任意 ns 触发 ensure_ns，内存 map、快照构建循环、持久化循环被放大 —— ensure_ns 被 snapshot、delta、claim、release、publish、report、register、heartbeat 调用。新 ns 首次持久化走 Full 分支：2 次 PUT + 1 次 LIST + 1 次 DeleteObjects（snapshot.rs:509-510、249-286、362-400）。R4 未提：仅经 delta/snapshot/register 创建的 ns，last_active_ms 为 0，被回收条件排除，进程生命周期内不会回收（见 V-CODE-1-A04）。
  - [CONFIRMED] durability/class 未知值静默回退 Durable/Auto —— state.rs:57-64、98-106。回退方向是 Durable：如果引擎已把对象写进 temp_bucket 而 kvcat 记为 Durable，verify 与 GC 会去主桶操作，temp 桶里的对象成为孤儿。
  - [CONFIRMED] claim TTL 的 ttl_s.max(1)*1000 与 now_ms+ttl_ms 无溢出保护 —— release profile 未开 overflow-checks，溢出时回绕，结果是 claim 立即过期，无害；debug 构建会在持有 namespaces 写锁时 panic 并毒化锁。生产上更实际的问题是 TTL 没有上限：不溢出的超大 ttl_s 让 claim 永不过期，其它 owner 的 publish 被持续 skipped（state.rs:1882-1886），delta 的 tentative 持续携带该键。
  - [CONFIRMED] 触发前提是持有 data token；多租户共享 kvcat 即跨租户 —— 单一全局 auth_token（api.rs:80-82），owner 字段由请求体自报。更正：跨 ns 不依赖畸形 key，直接对 /v1/ns/{其它ns}/publish 用合法 key 覆盖 xxh3（state.rs:866-892）再报 corrupt 即可，所以只做格式白名单堵不住跨 ns 删除。
  - [REFUTED] 证据 dwpd.rs:248-258 支撑本条 —— 该处是 read_write_meter（write_meter_source 分支），属于 CM-11，与数据面输入信任无关，应从本条证据中移除。
  - [CORRECTED] 影响限于删除对象、ns 写放大、durability 回退 —— 低估。启用 segment 读时，引擎完全信任 segmap 返回的 seg/seg_off/xxh3，mac 为空即跳过 MAC，持 data token 即可把任意 key 的读取重定向到桶内其它对象（见 V-CODE-1-A02）。另外 len 不校验可污染 GC 记账：usage_source=accounted 时约 2.4 万个 len=u32::MAX 的伪条目就能把记账用量推过 hw 并触发对真实对象的淘汰。
- **已排查的缓解因素**：确认存在的缓解：非 insecure 时 data/admin token 必配且必须不同（config.rs:326-355）；模板默认 listen 为 127.0.0.1:7070；verify_enabled 默认 true；模板 IAM 把 kvcat 的 DeleteObject 限定在 kv-*/kv/*；RustFS 逐键鉴权；DeleteObjects 请求体做了 XML 转义（http1.rs 的 xml_escape），不存在 XML 注入。查过但不存在的：ns 白名单或数量上限、key/seg 格式校验、每请求条目数上限、显式请求体上限、按 token 限流、claim TTL 上限（rg 均无结果）。请求体大小只依赖 axum 的框架默认上限，仓库内未显式配置，需运行确认。合法客户端只有引擎，引擎的 key 由 key_id 生成，正常运行不会触发；触发需要持 token 的恶意或有缺陷的调用方。
- **对 R4 的修正**：1) 机制更正：raw-key 路径删除已存在对象需要 corrupt 报告而不是 absent；另有不需要 report 的 Temp TTL 路径，R4 未列。2) 证据更正：dwpd.rs:248-258 与本条无关。3) 范围更正：/segmap 不创建 ns；跨 ns 删除不依赖畸形输入，因为 token 不绑定 ns。4) gc.rs:17-22 的原串回退是 reconcile 孤儿墓碑既有的删除通道，不是单纯疏漏。5) 影响低估：启用 segment 时可造成读路径跨 key 替换；len 可污染 GC 记账；只读路径建出的 ns 永不回收。6) 行号：state.rs:98-106 是 impl 块，parse 在 100-106；其余行号与代码一致。
- **量化复算**：均为静态推算。删除延迟：Temp 路径为 temp_ttl_s 300 s + temp_grace_s 5 s + GC tick 最多 5 s，约 305–310 s；report 路径为 verify 间隔 1 s + grace_s 60 s + tick，约 61–66 s。单请求规模受约 2 MiB 的框架默认请求体上限约束，按每条约 150 B 计约 1.4 万条；GC 物理删除上限为 gc_max_purges_per_tick 2000 × 每 0.5 s 一轮 = 4000 对象/s，100 万对象约 250 s。ns 放大：每个新 ns 首次持久化 4 次 S3 请求；重启加载每个 ns 3 次串行请求且在 bind 之前，10 万个 ns × 3 × 2–5 ms 约 10–25 分钟启动不可用。淘汰循环每条墓碑遍历全部 ns（gc.rs:499-536），10 万 ns × 2000 条/tick = 2×10^8 次迭代，按每次 50–100 ns 约 10–20 s 写锁占用。记账污染：0.85 × 153.6e12 ÷ 1.25 ÷ 4.295e9 ≈ 24,319 条 len=u32::MAX 的伪条目（约 2 个请求）即可让 accounted 用量越过 hw。
- **级别判断**：维持 high。默认与模板部署下的前提是持有 data token（全体实例共享、明文 HTTP 传输），后果是把实例账号本来没有的 DeleteObject 能力经 kvcat 放大到主桶与 temp 桶内所有 kv/ 前缀对象，并可无界创建 ns、钉死 claim、污染记账。没有到 critical：默认配置（segment 关闭、legacy 对象自描述校验）下不会造成推理输出错误，被删的是可重算的缓存，而且需要通过认证的恶意或缺陷调用方。启用 segment 并在多租户之间共享 token 时，会升级为影响推理正确性的问题（V-CODE-1-A02）。
- **R4 修复建议评估**：insufficient；更优修复：(1) 在边界一次性解析成强类型：key 解析为定长二进制 KeyId（32 B 哈希 + u32 组号，字节级零分配校验并要求规范形式），seg 用 parse_segment_object_key 解析且 ns 必须等于 URL 中的 ns，登记进每个 ns 的段表并以 SegId 引用（同时去掉每个 Obj 各存一份的 seg 字符串）；校验在取写锁之前完成。GC、verify、reconcile 只从强类型值重新格式化对象键，任何客户端字符串都不再直达 DeleteObjects；reconcile 孤儿改用带类型标记的内部条目；发送前再断言前缀为 kv/{ns}/ 或 seg/{ns}/，不符则隔离并计数。(2) ns 准入：格式固定为 16 位十六进制，必须先 register 且 ns_id 能由 descriptor 字段自证；未注册 ns 返回 404，读路径不建 ns；配置 max_namespaces。(3) 鉴权收敛：token 绑定实例身份与可访问的 ns 集合（或按 ns 派生 token），owner 取自认证身份而不是请求体。(4) 字段约束：len 必须等于该 ns 的 row_bytes，seg_off 对齐且不超过 segment_max_bytes，class/durability 严格枚举（未知值返回 400），每请求条目数上限与显式 DefaultBodyLimit；claim TTL 夹到 [1, 600] s 并使用饱和运算，每个 owner 的 claim 数设上限。(5) 覆盖保护：内容寻址键的 xxh3 不允许被不同值覆盖（返回冲突并计数），corrupt 复核以首次发布时记录的 xxh3 为准。(6) 加载持久化 state/WAL 时做同样的校验，不合格条目隔离。(7) 测试：API 校验器的属性测试与模糊测试、每个字段的 400 反例、基于 mocks3 IAM 矩阵的端到端断言：任何请求序列都不会产生 kv/{ns}/、seg/{ns}/ 之外的 DeleteObjects。
- **需实测**：用 mocks3 + kvcat 复现三条删除路径并抓取 DeleteObjects 请求体；在真机 RustFS 上确认越权键返回逐键 AccessDenied；注入 1 万和 10 万个空 ns 后测量持久化一轮耗时、重启到 bind 的时间、淘汰状态下 gc_tick 的写锁持有时间；在 debug 构建下用超大 ttl_s 验证锁毒化。
- **核验员证据**：
  - `crates/kvs3-kvcat/src/api.rs:192-203`：`let (published, skipped) = st.state.publish(&ns, &req.owner, &req.objs, real_now_ms());`
  - `crates/kvs3-kvcat/src/state.rs:1875-1902`：`let inserted = st.insert_present(&meta.key, meta, now_ms, now_ms);`
  - `crates/kvs3-kvcat/src/gc.rs:746-782`：`(dur.bucket(&state.cfg).to_string(), seg.to_string())`
  - `crates/kvs3-kvcat/src/gc.rs:17-22`：`object_key(ns, &ok.block_hash, ok.group_idx).unwrap_or_else(|_| kid.to_string())`
  - `crates/kvs3-kvcat/src/gc.rs:858-871`：`.s3_timeout(store.delete_objects(&bucket, &obj_keys))`
  - `deploy/iam/kvcat-policy.json:4-14`：`"arn:aws:s3:::kv-*/kv/*"`
  - `crates/kvs3-kvcat/src/gc.rs:124-138`：`// An object exists under the key: never delete it based on an absent report.`
  - `crates/kvs3-kvcat/src/gc.rs:464-493`：`let Some((t_store, key)) = st.temp_index.first().cloned() else {`
- **批复官结论**（同意核验员）：我逐行走通了三条在模板 IAM 与默认 verify 下可达 DeleteObjects 的链路：合法 key + durability=temp + seg=任意 kv/ 键（约 305 s 后删除 seg 原串，不需要 report）；合法 key + seg + absent 报告（复核查 legacy 键得 404 即确认）；原始键串 + 与真实对象不符的 len/xxh3 + corrupt 报告。token 全局唯一且不绑定 ns，跨 ns 删除成立；任意 ns 建表、durability 静默回退、claim TTL 无上限、len 可污染 accounted 记账也都核对属实。维持 high 而不是 critical：需要持有数据面 token，默认（segment 关闭）下不会产生错误推理输出，被删内容可重算。
- **批复官修正**：认可一审的全部更正（raw-key 路径需要 corrupt 报告、存在不需要 report 的 TTL 路径、dwpd.rs:248-258 与本条无关、gc.rs 的原串回退是 reconcile 孤儿墓碑的删除通道）。补充一点影响口径：模板实例策略已授予 kv-*/kv/* 的 PutObject，机群内实例本来就能用覆盖写毁掉任意对象，所以真正的增量风险是只拿到 token 的一方（token 经明文 HTTP 传输）获得删除能力，以及目录、claim、GC 记账被单个有缺陷的客户端污染。
- **批复官建议的修复**：边界处一次性解析成强类型：key 解析为 32 字节哈希 + u32 组号的定长二进制，seg 用 parse_segment_object_key 解析且 ns 必须等于 URL 中的 ns，并在 ns 内以整数 SegId 引用；解析在取写锁之前完成，同时省掉每对象重复的 seg/hex 字符串。GC、verify、reconcile 只从强类型值生成对象键，发送前再断言前缀属于本 ns；reconcile 孤儿改用带类型的内部条目。ns 必须先 register 且 ns_id 能由描述符自证，读路径不建 ns，设数量上限。len 必须等于该 ns 的 row_bytes，durability/class 严格枚举，claim TTL 夹到 [1,600] s 并用饱和运算，显式请求体与条目数上限。token 绑定实例身份与可访问的 ns。用属性测试断言：任何请求序列都不会产生本 ns 前缀之外的 DeleteObjects。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/api.rs:201`：`let (published, skipped) = st.state.publish(&ns, &req.owner, &req.objs, real_now_ms());`
  - `crates/kvs3-kvcat/src/state.rs:1889`：`let inserted = st.insert_present(&meta.key, meta, now_ms, now_ms);`
  - `crates/kvs3-kvcat/src/gc.rs:760`：`(dur.bucket(&state.cfg).to_string(), seg.to_string())`
  - `crates/kvs3-kvcat/src/gc.rs:19`：`return kid.to_string();`
  - `crates/kvs3-kvcat/src/gc.rs:136`：`// An object exists under the key: never delete it based on an absent report.`
  - `crates/kvs3-kvcat/src/gc.rs:477`：`match st.apply_tombstone(&key, now_ms) {`

### OR-03 — 修正后通过（high）

- **核实后的行为**：枚举了 HEAD 上引擎与 kvcat 的全部 S3 调用并逐条与两份策略对照（RustFS 1.1.0 语义：GET/HEAD/PUT 先鉴权后查对象；通配 * 与 ? 跨 /；有 GetObject 而对象缺失时再按 ListBucket 决定 404 或 403；DeleteObjects 逐 key 鉴权并以 HTTP 200 返回逐 key AccessDenied；AbortMultipartUpload 是独立动作）。实例账号已覆盖：数据桶与同前缀 temp 桶 kv/* 的 GET/PUT/分片上传（get.rs:93,246,265；put.rs:605,657,710,962）、_ns/*.json 的 GET/PUT（lib.rs:1962,1970）、kv/ LIST 探针（lib.rs:2011,3154）、meta 桶两种快照回退键（lib.rs:1775-1776）。实例账号未覆盖：seg/* 的 PUT 与 Range GET（put.rs:426、get.rs:996）；写熔断探针 HEAD <bucket>/_kvs3_probe_write（lib.rs:3173，默认路径）；segment 孤儿 DeleteObjects（put.rs:235）；AbortMultipartUpload（put.rs:558，仅 rdma 模式）。kvcat 账号已覆盖：数据桶 LIST kv/ 与 seg/（reconcile.rs:110,306,417,439）、kv/* 的 HEAD/GET/Delete（gc.rs:124,158,864；reconcile.rs:145,220）、meta 桶 LIST、_epoch/<bucket>.json 的 GET 与条件 PUT（state.rs:2304,2350）、kvcat-meta/<bucket>/<ns>/{snap-latest,state-latest.zst,wal/*,wal-latest.zst} 与 legacy kvcat-meta/<ns>/state-latest.zst 的 GET/PUT（snapshot.rs:269,381,612,664,904-907,1068-1081）。kvcat 账号未覆盖：根级 _epoch.json 的 GET（state.rs:2309，首次启动必经，403 即 exit(2)）；meta 桶 DeleteObjects（snapshot.rs:339 的 WAL 清理与 gc.rs:325 的 ns 回收）；seg/* 的 Delete（gc.rs:864 经 :760、reconcile.rs:362）。两份策略还各有代码从不使用的授权。
- **子论点**：
  - [CONFIRMED] 两份 IAM 模板均未授权 seg/* 对象（实例 Get/Put、kvcat Delete），而 segment 对象键为 seg/{ns}/… —— deploy/iam 三个文件中没有 seg 字样；键构造见 key.rs:311-320，写 put.rs:342-343、426，读 get.rs:996，删 gc.rs:753-766 与 reconcile.rs:362。
  - [CONFIRMED] 启用 segment 后 PUT 403 → 回退 legacy（写放大） —— 前提是显式设置 io.segment_max_chunks>=2（默认 0，模板未设）。put.rs:435-449 首次 403 会重载凭据并重建 S3Store（连接池清空）后重试一次；再 403 则 :511-517 计 put_seg_fallback/put_orphan_bytes、尝试删除（实例无任何 Delete 授权，失败被忽略）、逐 key 串行回退。放大的是线上上传字节，不是落盘字节。
  - [CONFIRMED] 桶内已有 segment 时 GET 持续 FAIL_TRANSIENT —— 纯模板部署下实例自己写不出 segment，只在权限不一致或曾用宽权限写入时出现。R4 未提：get.rs:1072/1095 同时给读熔断记错误，错误率超过 5% 会让该实例全部冷读（含 legacy kv/）停 open_s。
  - [CONFIRMED] kvcat GC 删段失败后退避/poison —— 同样以存在 segment 为前提。RustFS DeleteObjects 对无权限 key 返回 HTTP 200 + 逐 key AccessDenied，gc.rs:900-916 走 gc_record_delete_failure；reconcile.rs:362 的孤儿段清扫同样失败。
  - [CONFIRMED] 全量持久化后的 WAL 清理（meta 桶 DeleteObjects）持续失败 —— 默认路径。snapshot.rs:333 即使没有分段也会带上 legacy wal-latest.zst 键发一次删除；:343-348 只告警；:398 仍 mark_wal_cleared，WAL 段对象无界累积。
  - [CORRECTED] 命名空间回收持续失败 —— 在 RustFS 1.1.0 上是静默假成功：DeleteObjects 返回 200 + 逐 key 错误，gc.rs:328 只判 status==200，ns 被从内存移除，两个 meta 对象残留，重启后该 ns 被重新加载（见 V-ENG-2-A4）。
  - [CORRECTED] 仅 legacy 升级场景读根级 _epoch.json 得 403 —— 低估。只要分区键 _epoch/<bucket>.json 返回 404（每个数据桶首次启动都如此）就会读 _epoch.json（state.rs:2307-2309）；403 → :2317 Err → main.rs:139-141 exit(2)；kvcat.service 为 Restart=always、RestartSec=5、StartLimitIntervalSec=0，形成无限重启。第二轮 R2-10 的失败模式在 HEAD 仍然存在。
  - [REFUTED] kvcat 故障时引擎的 S3 快照回退键 kvcat-meta/<bucket>/<ns>/snap-latest 不被实例策略覆盖（403） —— 请求资源为 kvcat-meta/kvcat-meta/<bucket>/<ns>/snap-latest，被 instance-policy.json:40 的 kvcat-meta/kvcat-meta/*/snap-latest 匹配：RustFS 1.1.0 的 * 跨 /（resource.rs:264-269，测试用例 :875），仓库自带求值器 test_mocks3.py:33 也用 .*。对象存在即 200；对象不存在时因实例对 meta 桶没有 ListBucket 而得 403，引擎对两者都按“不可用”处理。
  - [CORRECTED] R4 列出的四类缺口即为全部漂移 —— 遗漏三处未授权调用：写熔断探针 HEAD <bucket>/_kvs3_probe_write（lib.rs:3173，默认路径，见 V-ENG-2-A1）、AbortMultipartUpload（put.rs:558，仅 rdma 模式）、实例侧 segment 孤儿删除（put.rs:235）。另有死授权：实例的 _epoch/* 与 ????????????????/snap-latest，kvcat 的 kvcat-meta/kv-*/*、kv/* 上的 PutObject、_ns/*。
- **已排查的缓解因素**：（1）特性开关：segment 默认关闭（engine config.rs:68、python config.py:182，deploy/vllm/*.json 均未设置，install-deploy.md:324 写明默认关闭），所以 seg/* 三条只在显式开启后触发；temp 桶模板未配置，install-deploy.md:191 要求其以 kv- 命名以复用策略。（2）测试能否拦截：mocks3 不做策略鉴权（crates/kvs3-mocks3/src 无 policy/iam 字样）；tests/mocks3/test_mocks3.py 是纯 Python 求值器，断言的 meta 路径 kv-tier1/ns-1/state-latest.zst 代码并不使用；test_deploy_contract.py:71-72 只断言资源串包含 _epoch/ 与 kvcat-meta；开发者备注承认最小权限契约未在真实 RustFS 上验证（R3_REMEDIATION_2026-12-22.md:45-47）。（3）代码侧容错：kvcat 对 legacy epoch 的 403 没有降级路径；WAL 清理失败只告警；引擎 segment PUT 403 有回退。（4）RustFS 1.1.0 的通配、先鉴权、DeleteObjects 逐 key、Abort 独立动作、缺失对象 404/403 均在其源码中核对。未找到能消除 _epoch.json 与 meta 删除两项的缓解。
- **对 R4 的修正**：R4 所列行号全部准确。需更正：a）“新 snap 回退路径 403”不成立，R4 建议里的“实例加 kvcat-meta/kv-*/.../snap-latest”应删除——那是文档与测试里写的、代码未实现的布局；b）_epoch.json 不是 legacy 升级专属，而是每个数据桶首次启动的必经路径，等同第二轮 R2-10 未真正修复；c）ns 回收在 RustFS 上是静默假成功而非持续失败；d）seg/* 三条的前提是 segment 已显式开启，其中 GET 与 GC 两条还要求桶内已有 segment；e）缺口清单需补 _kvs3_probe_write、AbortMultipartUpload、实例侧 segment 删除；f）kvcat 对 seg/* 只需要 Delete，不需要 Put。
- **量化复算**：WAL 段：persist_interval_s=30、persist_full_interval_s=300 → 每 300 s 周期 10 个 tick 中 1 次全量、至多 9 次增量 → 至多 9×(86400/300)=2,592 个对象/天/活跃 ns，30 天 77,760，1 年 946,080（上限，按每 30 s 都有增量计）。每次全量持久化的无效清理 = ceil(N/1000) 次 LIST + ceil((N+1)/1000) 次 DeleteObjects；30 天时为 78+78=156 次/ns/300 s，且在 persist_lock 内执行（单次耗时未测，属估算）。kvcat 崩溃循环：RestartSec=5 → 至多 86400/5=17,280 次重启/天。segment（仅开启时）：每组线上字节上限 = 2×S（两次 403 尝试）+ S（逐 key 回退）= 3S，S=min(segment_max_chunks×row_bytes, 256 MiB)；按 8×16~20 MiB 计 S=128~160 MiB，即 384~480 MiB/组（服务端若在 403 时提前断连则更少，属估算）。
- **级别判断**：保持 high：按模板最小权限部署时 kvcat 在首次启动即 exit(2) 并被 systemd 每 5 秒重启，属于“默认即坏”；WAL 对象无界增长也在默认路径上。seg/* 缺口受特性开关保护，单独看只到 medium。不到 critical：不涉及输出损坏、误删有效数据或越权。
- **R4 修复建议评估**：insufficient；更优修复：代码与模板同时改，并把“键布局 ↔ 所需动作”收敛为单一事实源。1）kvs3-common 增加键布局注册表（每个键构造函数声明使用它的角色与动作），由它生成两份 IAM JSON 与契约测试用例；mocks3 增加按 access key 加载策略的鉴权，engine/e2e 套件默认在实例与 kvcat 两个最小权限账号下运行；nightly 在真实 RustFS 1.1.0 上用 IAM 用户跑启动、bump、持久化、GC、熔断恢复冒烟。2）kvcat：legacy _epoch.json 读取改为显式迁移开关（默认关），或把该键的 403 视作不存在并告警；回收与清理统一检查逐 key errors；启动自检逐动作探测并在 healthz 给出缺失授权的 ARN，而不是 exit(2) 崩溃循环（unit 加 RestartPreventExitStatus=2）。3）引擎：写熔断探针改用已授权且无副作用的调用；segment PUT 遇 403 后锁存关闭打包一段时间并上报配置错误，避免每组两次整段上传加重建连接池。4）模板：实例加 kv-*/seg/* 的 Get/Put（rdma 模式另加 AbortMultipartUpload）；kvcat 加 kv-*/seg/* 的 Delete、kvcat-meta/kvcat-meta/* 的 Delete、迁移期 _epoch.json 的 Get；删除死授权与多余授权；IAM README 与 migration-r3 的布局描述同步为 kvcat-meta/<bucket>/<ns>/…。
- **需实测**：在 RustFS 1.1.0 上按两份模板原样创建 IAM 用户：① 空 meta 桶启动 kvcat，预期 stderr 出现 epoch load failed: epoch load status 403、退出码 2；② 预置 _epoch/<bucket>.json 后运行超过 300 s，预期每次全量持久化出现 WAL cleanup delete … status 200 errors N，kvcat-meta/<bucket>/<ns>/wal/ 下对象数单调增长；③ 引擎设 segment_max_chunks=8，记录 put_seg_fallback、put_orphan_bytes 以及 put_attempt 字节与 put_bytes 之比；④ 用实例账号 GET 已存在的 kvcat-meta/<bucket>/<ns>/snap-latest，预期 200（验证对子项 8 的反驳）。
- **核验员证据**：
  - `deploy/iam/instance-policy.json:11`：`"arn:aws:s3:::kv-*/kv/*"`
  - `deploy/iam/instance-policy.json:40`：`"arn:aws:s3:::kvcat-meta/kvcat-meta/*/snap-latest",`
  - `deploy/iam/kvcat-policy.json:51`：`"arn:aws:s3:::kvcat-meta/kvcat-meta/*",`
  - （不存在性）`deploy/iam`：grep -n "seg\\|DeleteObject\\|AbortMultipart\\|_epoch.json\\|_kvs3_probe" deploy/iam/instance-policy.json deploy/iam/kvcat-policy.json deploy/iam/README.md → 仅两行：kvcat-policy.json:9 "s3:DeleteObject"（数据桶 kv/* 语句）与 README.md:22 对同一条的说明；无 seg、无 meta 删除、无 _epoch.
  - `crates/kvs3-kvcat/src/state.rs:2309`：`.s3_timeout(store.get(&self.cfg.kvcat_meta_bucket, "_epoch.json"))`
  - `crates/kvs3-kvcat/src/state.rs:2317`：`return Err(format!("epoch load status {}", legacy.status));`
  - `crates/kvs3-kvcat/src/main.rs:139`：`if e.contains("403") || e.contains("belongs to bucket") || attempt == 11 {`
  - `deploy/kvcat/kvcat.service:10`：`Restart=always`
- **批复官结论**（同意核验员）：我逐条对照了两份策略与代码的 S3 调用，并在 RustFS 1.1.0 源码中核对了鉴权语义（GET/HEAD 先鉴权后查对象；通配 * 跨 /；DeleteObjects 无桶级预鉴权、逐键鉴权并以 HTTP 200 返回逐键 AccessDenied；AbortMultipartUpload 是独立动作）。结论：(a) kvcat 首次启动必然读取根级 _epoch.json——全新部署时分区文件返回 404（kvcat 对 _epoch/* 有 GetObject 且对 meta 桶有 ListBucket），随后读未授权的 _epoch.json 得 403，read_epoch_doc 返回 Err，main 对含 403 的错误直接 exit(2)，systemd 每 5 秒无限重启；kvcat 单测用 MemoryStore（无 IAM），发现不了。这是第二轮 R2-10 的失败模式在 HEAD 的再现，属于按模板部署默认即坏。(b) meta 桶没有 DeleteObject：全量持久化后的 WAL 清理逐键被拒，只打印告警并仍 mark_wal_cleared；ns 回收在 RustFS 上是静默假成功。(c) seg/* 完全未授权，但 segment 默认关闭，只在显式开启后触发。(d) R4 的「新 snap 回退路径 403」不成立：实例策略第 40 行的通配覆盖了代码使用的两种键。维持 high。以上 403 行为均为对 RustFS 源码的静态结论，需在真实 1.1.0 上用模板账号确认。
- **批复官修正**：R4 所列行号准确。更正：1) 「新 snap 回退路径 403」不成立，R4 建议里的「实例加 kvcat-meta/kv-*/.../snap-latest」应删除——那是文档与测试里写的、代码未实现的布局。2) _epoch.json 不是 legacy 升级专属，而是每个数据桶首次启动的必经路径，等同 R2-10 未真正修复。3) ns 回收在 RustFS 上是静默假成功而非持续失败。4) seg/* 三条的前提是 segment 已显式开启，其中 GET 与 GC 两条还要求桶内已有 segment。5) 缺口清单需补 _kvs3_probe_write（默认路径）、AbortMultipartUpload（仅 rdma 模式）、实例侧 segment 孤儿删除（put.rs:235）。6) kvcat 对 seg/* 只需要 Delete。7) 需补一条依赖关系：按模板原样部署时 kvcat 根本起不来，WAL 对象累积与 ns 回收假成功只有在运维绕过启动阻塞（预置分区文件或只补 _epoch.json 授权）而未补 Delete 时才会发生。8) 附带观察：每个 401/403 响应都会同步重读凭据文件并 build_s3 重建 S3Store、替换共享连接池（lib.rs:1736-1744，由 get.rs:563 与 put.rs:441 调用），没有限频；权限错配期间会让该实例全部流量失去连接复用，建议效率维度一并处理。
- **批复官建议的修复**：代码与模板同时改，并把「键布局 ↔ 角色 ↔ 动作」收敛为单一事实源：(1) kvs3-common 增加键布局注册表（每个键构造函数声明使用它的角色与动作），由它生成两份 IAM JSON、文档片段与契约测试用例；mocks3 增加按 access key 加载策略的鉴权（语义对齐 RustFS），engine 与 e2e 套件默认在实例与 kvcat 两个最小权限账号下运行；nightly 在真实 RustFS 1.1.0 上用模板账号跑「全新安装→kvcat 就绪→epoch bump→持久化→GC→WAL 清理→熔断恢复」冒烟。(2) kvcat：legacy _epoch.json 读取改为显式迁移开关（默认关），或把该键的 403 视作不存在并告警；回收、清理、GC、reconcile 统一检查逐键 errors；启动自检逐动作探测并在 readyz 给出缺失授权的 ARN，而不是 exit(2) 崩溃循环（unit 加 RestartPreventExitStatus=2）。(3) 引擎：写熔断探针改用已授权且无副作用的调用；403 归类为配置错误并锁存关闭相应特性一段时间；凭据重载按 mtime 或令牌桶限频，且不丢弃连接池。(4) 模板：实例加 kv-*/seg/* 的 Get/Put（rdma 模式另加 AbortMultipartUpload）；kvcat 加 kv-*/seg/* 的 Delete、kvcat-meta/kvcat-meta/* 的 Delete；删除死授权；IAM README、migration-r3、protocol.md 的布局描述同步为代码中的 kvcat-meta/<bucket>/<ns>/…。
- **批复官证据**：
  - `deploy/iam/instance-policy.json:11`：`"arn:aws:s3:::kv-*/kv/*"`
  - `deploy/iam/instance-policy.json:40`：`"arn:aws:s3:::kvcat-meta/kvcat-meta/*/snap-latest",`
  - `deploy/iam/kvcat-policy.json:50`：`"arn:aws:s3:::kvcat-meta/_epoch/*",`
  - （不存在性）`deploy/iam`：命令 `grep -rn "seg" deploy/iam/` 无输出（exit 1）；逐行阅读两份策略：DeleteObject 只出现在 kvcat-policy.json:9（数据桶 kv/* 语句），无 AbortMultipartUpload、无 _epoch.json、无 _kvs3_probe_write
  - `crates/kvs3-kvcat/src/state.rs:2309`：`.s3_timeout(store.get(&self.cfg.kvcat_meta_bucket, "_epoch.json"))`
  - `crates/kvs3-kvcat/src/state.rs:2317`：`return Err(format!("epoch load status {}", legacy.status));`

### OR-04 — 修正后通过（high）

- **核实后的行为**：tests/conftest.py 把 tests/mock_vllm 插到 sys.path 最前，并在收集期导入 mock 的 vllm 与 kvs3.vllm_tier，所以 tests/unit、contract、engine、e2e 和 benches 里的 vllm 全是手写 mock。TS-1 契约测试只是在 mock 上断言 mock：它导入的两个名字在真实 0.35.0 的对应模块里运行时不存在（OffloadingConnectorStats 只在 TYPE_CHECKING 下导入，TieringOffloadingSpec 定义在 tiering/spec.py），还断言了只有 mock 才满足的签名。tests/real 的 4 个用例未设环境变量即 skip，tier3_real.sh 全 skip 时退出 0，两套 CI 都没有 tests/real。更严重的是即使启用也测不到真实契约：_req_ctx 用 positions=/num_prompt_tokens= 构造 ReqContext，_make_job 按 (jid, keys, slots, ctx) 构造 TransferJob，对照真实 0.35.0 的 dataclass 都会 TypeError；_real_spec 的真实导入失败后被 except Exception 吞掉，回退成 SimpleNamespace；_require_real_vllm() 只清除 vllm* 模块，conftest 已导入的 kvs3.vllm_tier 仍绑定 mock 的 SecondaryTierManager，被测 RustFSKVTier 的基类仍是 mock。引擎 FFI 测试用 hasattr 判断后 skip；HEAD 的 _native 确实导出这些方法，新鲜构建不会 skip，但方法一旦被改名或删除，测试变 SKIP，而生产代码用同样的 hasattr 静默回退到逐键/JSON 路径。
- **子论点**：
  - [CONFIRMED] conftest 把 tests/mock_vllm 置于 site-packages 之前，`import vllm` 得到的是 mock —— conftest.py:11-14 用 sys.path.insert(0, …)，最终顺序为 tests → tests/mock_vllm → python；:31-36 在收集期就导入了 mock 的 vllm 和 kvs3.vllm_tier。
  - [CONFIRMED] TS-1 契约测试是自证 —— 不仅是自证，而且断言了对真实 0.35.0 不成立的事实：:15/:16-18 导入的 OffloadingConnectorStats、TieringOffloadingSpec 在真实的这两个模块里运行时不存在；:48 断言 parent_ctx 是 SecondaryTierManager.__init__ 的参数，真实 0.35.0 没有该参数（它是 main 分支才有的）；:66、:83 按 mock 的位置参数实例化抽象基类和 TransferJob。这个测试文件对真实 vLLM 根本无法导入。
  - [CONFIRMED] real 的 4 个用例默认 skip，tier3_real.sh 在全 skip 时退出 0 —— test_real_components.py:36-38 未设 KVS3_REAL_VLLM 即 pytest.skip；tier3_real.sh:48 以 pytest 退出码结束，全部 skip 时 pytest 返回 0；脚本注释第 24 行也写明 “skip unless env vars set”。
  - [CONFIRMED] engine FFI/RDMA 关键测试按 hasattr/库存在性 skip —— test_engine.py:407-408、435-436、528-529。需限定：HEAD 的 _native 确实导出这些方法（lib.rs:3839、4012、4107），新鲜构建下前两个不会触发；风险出现在 .so 过期（conftest:28-29 只 warn）或 FFI 被改名/删除时——测试变 SKIP，生产代码（packed.py:26-31，vllm_tier.py:451/517/572）静默回退到逐键/JSON 路径。
  - [CONFIRMED] CI 无 tests/real —— ci.yml 与 ci/pipeline.yml 中均无 tests/real 或 real_vllm；也没有任何 schedule 触发。
  - [CONFIRMED] 签名/字段漂移不会被门禁拦截 —— 并且漂移已经存在：mock 与真实 0.35.0 在 SecondaryTierManager.__init__、ReqContext 构造参数、TransferJob 字段、TieringOffloadingSpec/OffloadingConnectorStats 所在模块、OffloadingConfig 字段布局、LookupResult 成员上都不一致。
  - [CONFIRMED] deploy 契约测试断言 `_epoch/`、kvcat-meta 存在但不含 seg/*（CM-18 部分） —— test_deploy_contract.py:69-72。
  - [CONFIRMED] test_coverage_extras.py:100-116 只是 CLI smoke（CM-18 部分） —— runpy 运行模块入口并把 urlopen 打桩，只断言退出码 0。
- **已排查的缓解因素**：核对了生产代码是否因此已经与真实 vLLM 不兼容：RustFSKVTier.__init__ 以关键字方式调用 super().__init__（vllm_tier.py:177-183 加 compat.base_init_kwargs），与真实 0.35.0 工厂的关键字调用（tiering/factory.py:91-97）和基类签名相容；compat.job_result 传入的字段、Locality/Medium 取值、OffloadingMetricMetadata 的关键字、spec 上的 blocks_per_chunk/replicated_layout/kv_events_config 属性都与真实源码一致。也就是说没有发现生产路径上已经坐实的不兼容，问题在于没有任何自动化门禁能在漂移时报警。另外查了：是否存在其他使用真实 vllm 的测试、CI job 或 nightly（无）；dev-plan §9.2 是否有要求（有，未实现）；engine 当前是否导出被 hasattr 检查的方法（导出）。
- **对 R4 的修正**：1) R4 低估了问题：不只是“默认 skip 且退出 0”，tests/real 启用后也不可用——辅助函数按 mock 的构造签名编写（对真实 0.35.0 必然 TypeError），被测 tier 类仍继承 mock 基类，真实 spec 导入失败被静默兜底。仓库里不存在任何能通过的真实 vLLM 自动化用例，第二轮的 TS-1/TS-2 仍只是名义上的修复。2) “自证”可以落实为已存在的具体漂移（见 sub_claims 第 6 条）。3) capability-skip 的现状需要限定：HEAD 新鲜构建下前两个不会触发，风险是 .so 过期或 FFI 改名时的静默 SKIP 加生产静默降级。4) tests/engine 的 safe_engine_close 用 except BaseException: pass 吞掉 close() 的任何 panic，属于同一类“不可能失败的测试”。5) R4 行号基本准确；真实用例定义在 :181、:216、:244、:272。6) 上游仍在快速变化：本次复核期间 vllm-main 参考快照由 2026-12-20 版更新为 2026-12-25 版，新版中 SecondaryTierManager.__init__ 又多了 enable_kv_events、locality 两个形参（vllm-main:vllm/v1/kv_offload/tiering/base.py:350-351），TransferJob.__init__ 多了 positions（同文件 :96）；kvs3 调用 super().__init__ 时不传这两个新形参（vllm_tier.py:177-183），是否有行为影响只能靠真实契约测试回答。
- **量化复算**：已核实的 mock 与真实 0.35.0 差异 7 类：SecondaryTierManager.__init__ 签名；ReqContext 构造参数；TransferJob 字段（缺 is_promotion）；TieringOffloadingSpec 所在模块与构造参数；OffloadingConnectorStats 所在模块；OffloadingConfig 字段布局（groups 位置、model.name、parallel 字段）；LookupResult 缺 HIT_PENDING。tests/real：4 个用例，默认 4 个 skip；按真实 0.35.0 源码静态推演，启用后 4 个都会在 _req_ctx 处 TypeError（0 通过）。capability-skip 共 3 处。若 packed FFI 缺失而静默回退，按开发者自测数据（dev-docs/R3_PROFILE_2026-12-23.md:32-33）是 2048 键 50.5µs 变为 386.8µs，约 7.7 倍，绝对值不到 0.4ms/请求，属于有界的调度线程开销（数字取自其文档，未复测）。
- **级别判断**：维持 high。kvs3 是跑在 EngineCore 调度进程里的 out-of-tree tier，vLLM 自己声明这套接口是实验性的；而仓库唯一的“真实组件门禁”不在 CI、默认全 skip、启用后也无法通过，mock 与真实 0.35.0 和 main 已有多处形状差异。对应量表中“与真实 vLLM 的契约失配很可能在升级或漂移时出问题”的一档。未发现生产路径上已坐实的不兼容，所以不到 critical。
- **R4 修复建议评估**：insufficient；更优修复：R4 的方向正确（接口快照比对、去掉 capability-skip、real gate 进 nightly），但没有覆盖“real gate 本身是坏的”。建议：(1) 契约单一事实源：写脚本从固定 digest 的 vLLM 0.35.0 镜像里内省 kvs3 用到的约 25 个符号（模块路径、签名、dataclass 字段与默认值、Enum 成员、抽象方法集合），生成 JSON 快照入库。PR 门禁检查 mock_vllm 逐项符合快照；nightly 在真实镜像里重新生成并 diff（0.35.0 必须一致；main 有漂移则自动开 issue）。(2) 在 CPU 上用真实 vLLM 类驱动 tier：通过 SecondaryTierFactory.create_secondary_tier 构造，配合真实的 ReqContext、TransferJob(is_promotion=…)、JobResult，后端用 mocks3+kvcat，不需要 GPU；断言 RustFSKVTier.__mro__ 含真实的 SecondaryTierManager。(3) 修 tests/real：真实模式不得经过注入 mock 的 conftest（独立目录和 conftest，或设 KVS3_REAL_VLLM 时 conftest 不插入 mock 路径、不提前导入 kvs3）；按真实签名构造上下文（ReqContext 用 set_offload_key_position 写位置，用子类提供 num_prompt_tokens；TransferJob 用关键字并带 is_promotion）；删除 except Exception 的 SimpleNamespace 兜底。(4) skip 一律 fail-closed：门禁模式下要求通过数不少于 N 且 skipped 为 0；tier3_real.sh 缺环境变量时非零退出，除非显式 --allow-skip；删掉 hasattr 能力跳过，改为在 import 时断言 _native 的 API 版本或必需方法集合；生产代码的 hasattr 回退要么删除，要么计入指标并在测试中断言为 0。(5) nightly 在自托管 GPU runner 上把文档里的手工 A/B 流程脚本化，结果连同 commit、镜像 digest 归档（与 OR-32 合并）。
- **需实测**：在 Dockerfile:1 固定 digest 的 vllm/vllm-openai:v0.35.0 镜像内（仅需 CPU）：(a) 打印 inspect.signature(SecondaryTierManager.__init__) 和 ReqContext、TransferJob 的 dataclass 字段，与 mock 对比；(b) 设好 KVS3_REAL_* 后运行 tests/env/tier3_real.sh，预期在 _req_ctx 处 TypeError；(c) 在用例内打印 RustFSKVTier.__mro__，确认基类来自哪个模块。
- **核验员证据**：
  - `tests/conftest.py:11-14`：`for p in [ROOT / "python", ROOT / "tests" / "mock_vllm", ROOT / "tests"]:`
  - `tests/conftest.py:35`：`import kvs3.vllm_tier as vllm_tier_mod  # noqa: E402`
  - `tests/unit/test_mock_vllm_contract.py:48`：`assert "primary_kv_view" in sig.parameters and "parent_ctx" in sig.parameters`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/base.py:209-216`：`primary_kv_view: memoryview,`
  - （不存在性）`vllm-0.35.0:vllm/v1/kv_offload/tiering/base.py`：命令 `rg -n 'parent_ctx' vllm-0.35.0/vllm/v1/kv_offload/tiering/base.py` 无输出（exit 1）；同文件中也没有 TieringOffloadingSpec、CacheConfig、ParallelConfig 的定义。
  - `vllm-main:vllm/v1/kv_offload/tiering/base.py:343-347`：`parent_ctx: "ParentContext",`
  - `tests/mock_vllm/vllm/v1/kv_offload/tiering/base.py:135-138`：`def __init__(self, offloading_spec, tier_type=None, *, primary_kv_view=None,`
  - `tests/real/test_real_components.py:38`：`pytest.skip("set KVS3_REAL_VLLM=1 with real vllm==0.35 installed")`
- **批复官结论**（同意核验员）：逐条复现：conftest.py:11-14 把 tests/mock_vllm 插到 sys.path 最前并在 :35 于收集期导入 kvs3.vllm_tier，所以 unit/contract/engine/e2e 以及 tests/real 用到的 RustFSKVTier 基类都绑定到 mock。TS-1 契约测试断言的是 mock 自身：它从 vllm.v1.kv_offload.base 导入 OffloadingConnectorStats（真实 0.35.0 中只在 TYPE_CHECKING 块内导入），从 tiering.base 导入 TieringOffloadingSpec（真实定义在 tiering/spec.py:90），并断言 parent_ctx 是 __init__ 形参（真实 0.35.0 无此形参，只有 main 有）。tests/real 未设 KVS3_REAL_VLLM 即 skip，tier3_real.sh 以 pytest 退出码结束，全 skip 时为 0，两套 CI 都不含 tests/real。启用后 _req_ctx 用 positions=/num_prompt_tokens= 构造真实 ReqContext 必然 TypeError，_make_job 以 4 个位置参数构造真实 TransferJob 缺少 req_context；_require_real_vllm 只清除 vllm* 模块，:133 取到的 RustFSKVTier 仍继承 mock 基类。engine 测试的 hasattr 能力跳过与生产代码 packed.py 的同款静默回退成立；HEAD 的 _native 确实导出这些方法（lib.rs:3839、4012、4107），新鲜构建不会 skip。我另行核对了生产路径：真实工厂以关键字调用 tier 类（factory.py:91-97），RustFSKVTier 实现了真实基类的 5 个抽象方法（lookup/submit_store/submit_load/get_finished_jobs/drain_jobs），OffloadPolicy、SecondaryTierRequestContext、OffloadingEvent 的用法与真实 0.35.0 相容，未发现已坐实的不兼容；问题在于没有任何自动化门禁能在漂移时报警。维持 high。
- **批复官修正**：1) 验证者称「4 个用例都要经过 _req_ctx」不准确：test_ts2_fenced_switch_failure_and_kvcat_restart（:272-311）不调用 _req_ctx 与 _make_job；启用后是 3 个用例 TypeError，第 4 个还需要 KVS3_REAL_FENCED、KVS3_REAL_KVCAT_ADMIN_TOKEN、KVS3_REAL_WEIGHTS_VERSION_FILE 才不 skip，而且即使运行，被测 tier 仍继承 mock 基类。2) 有一处弱缓解未被提及：镜像构建在真实 vLLM 0.35.0 基础镜像内执行 import vllm 与 from kvs3 import vllm_tier（Dockerfile:102、build-image.sh:263），能挡住模块级导入漂移，但不实例化 tier、不调用任何方法，且镜像构建不在 CI。3) vllm-main 的行号以 2026-12-25 快照为准：parent_ctx 在 :346，enable_kv_events/locality 在 :350-351，TransferJob.__init__ 的 positions 在 :96，materialize 在 :107，start_background_init 在 :311。4) R4 低估了问题：不只是「默认 skip 且退出 0」，real gate 启用后也无法通过；第一轮 TS-1/TS-2 仍只是名义上的修复。
- **批复官建议的修复**：(1) 契约单一事实源：脚本在固定 digest 的 vLLM 0.35.0 镜像内内省 kvs3 用到的全部符号（模块路径、签名、dataclass 字段、Enum 成员、抽象方法集合），生成 JSON 快照入库；PR 门禁逐项校验 mock_vllm 与快照一致，nightly 在真实镜像重新生成并 diff（0.35.0 必须为 0，main 有漂移则自动开 issue）；mock 拆成 0.35 与 main 两套。(2) CPU-only 真实契约套件：独立 rootdir 与 conftest（不注入 mock、不提前导入 kvs3），经真实 SecondaryTierFactory.create_secondary_tier 构造 tier，用真实 ReqContext（set_offload_key_position 写位置）、TransferJob（关键字并带 is_promotion，chunk_ids 用 int32 ndarray）与真实 TieringOffloadingManager 驱动 lookup/store/load/drain/reset_cache，后端用 mocks3 加 kvcat，断言 RustFSKVTier.__mro__ 含真实基类；行大小覆盖 64 B、1 MiB、20 MiB。(3) skip 一律 fail-closed：门禁要求通过数不少于 N 且 skipped 为 0，tier3_real.sh 缺环境变量时非零退出；删除 hasattr 能力跳过，改为 import 时断言 _native 的必需方法集合；生产侧的 hasattr 回退要么删除，要么计数并在测试中断言为 0。(4) 把调度线程开销纳入同一套件：真实管理器下 1024/2048 键的 lookup、submit、poll 的 ns/key 作为回归指标。(5) 自托管 GPU runner 的 nightly 把手工 A/B 流程脚本化并归档（与 OR-32 合并）。
- **批复官证据**：
  - `tests/conftest.py:11`：`for p in [ROOT / "python", ROOT / "tests" / "mock_vllm", ROOT / "tests"]:`
  - `tests/conftest.py:35`：`import kvs3.vllm_tier as vllm_tier_mod  # noqa: E402`
  - `tests/unit/test_mock_vllm_contract.py:15`：`from vllm.v1.kv_offload.base import OffloadingConnectorStats`
  - `vllm-0.35.0:vllm/v1/kv_offload/base.py:24`：`if TYPE_CHECKING:`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/spec.py:90`：`class TieringOffloadingSpec(CPUOffloadingSpec):`
  - `tests/unit/test_mock_vllm_contract.py:48`：`assert "primary_kv_view" in sig.parameters and "parent_ctx" in sig.parameters`

### OR-05 — 修正后通过（high → low）

- **核实后的行为**：drain_jobs（vllm_tier.py:683-692）对每个桶调用 _flush_bucket，经 submit_put_typed→submit_put_items 把 synthetic PUT 压入 q.puts 并唤醒 dispatcher（lib.rs:3568-3578）。紧接着 Engine.drain 先置 draining=true，再由 fail_queued_puts 取走整个 q.puts，逐作业生成 FAIL_CANCELLED completion，并清理 pending-write 标记与 inflight_write_bytes（lib.rs:2318-2328、2390-2416）。无记账泄漏，也无 orphan 对象。

此时作业是 queued 还是 active：两者都可能。dispatcher 在 tokio worker 上运行、不需要 GIL，若抢在 draining 置位之前取出，作业会变为 active。但结果几乎相同：
(a) q.puts 是 FIFO，有积压时 synthetic 作业在队尾；
(b) 有排队 read 时，新 PUT 需等满 1s aging 才可启动（sched.rs:30）；
(c) 即便已 active，run_put_job 入口（put.rs:1236-1239）、upload_one（782-794）、upload_segment_group（296-303、413-417）都检查 draining；默认 claim_mode=sync 下，上传之前还隔着一次 kvcat claim RPC。

取消结果随后在 get_finished_jobs 中按 store_parts 拆回原 vLLM job：result=skipped、success=True、transfer_bytes=0（vllm_tier.py:485-499、648-659）。

真实 vLLM 0.35.0 对 drain_jobs 的要求：阻塞到所有已提交作业完成或失败且结果可取；不得中断进行中的传输；未开始的排队传输可取消（tiering/base.py:408-425）。reset_cache 在 drain 后立即处理结果并断言 not self._jobs（manager.py:1316-1321）。所以 flush 这一步对“让仍在合并窗口内的 job 产生结果”是必需的，取消也合乎契约。真实问题是：这些行不进冷层，flush 成为一次无效的 FFI 往返，而单测给出“flush 即落盘”的虚假保证。
- **子论点**：
  - [CONFIRMED] drain_jobs 先对每个 _pending_stores 桶调用 _flush_bucket（提交 synthetic PUT），随后调用 Engine.drain(cancel_queued=True) —— vllm_tier.py:683-686、505-522；SEGMENT_COALESCE_S=0.05 在 66 行
  - [CONFIRMED] Engine.drain 立即对所有排队 PUT 执行 fail_queued_puts(FAIL_CANCELLED) —— lib.rs:4220-4225、2390-2416；release_put_accounting 同时清理 pending-write 标记与 inflight_write_bytes
  - [CORRECTED] 刚提交的 store 大概率仍在队列中被取消 —— 近乎必然被取消，且不限于仍在队列：run_put_job、upload_one、upload_segment_group 都检查 draining
  - [CONFIRMED] 被取消的 chunk 不落 S3/kvcat（chunk 丢失） —— 属冷层少存，不是数据损坏；向 vLLM 上报 success=True、transfer_bytes=0
  - [CONFIRMED] FakeEngine 测试只验证调用顺序，未模拟取消 —— test_segment_coalesce.py:263-291；conftest.py:211-212
  - [CORRECTED] 触发前提：真实 Engine + 权重切换/fenced drain/关闭时有 pending stores —— 还需显式设 io.segment_max_chunks>=2 且 rdma.mode=http；默认 0，deploy 模板均未开启
  - [CORRECTED] （隐含）该行为与 vLLM 期望不符，属高严重度缺陷 —— vLLM 0.35.0 契约明文允许取消未开始的排队传输，只要求失败结果可由 get_finished_jobs 取得
- **已排查的缓解因素**：(1) 是否默认触发：Python 与 Rust 默认均为 0（config.py:182；engine config.rs:68），deploy 模板均未开启，默认/模板部署不触发。
(2) 是否有等待或不取消路径：只有 cancel_queued 一个开关且 tier 恒传 True；传 False 时排队作业会在 drain 返回后才被调度，同样不可用。
(3) 是否泄漏：无，release_put_accounting 已清理，排队作业尚未发起 claim。
(4) vLLM 是否因 success=True 误判：否，只做 complete_read 与背压统计（manager.py:656-662）。
(5) 测试：没有“合并写 + drain”的真实引擎用例。
- **对 R4 的修正**：1) “大概率仍在队列中被取消”应改为“无论仍在队列还是已被调度，都近乎必然被取消”。R4 漏看了 put.rs 内的 draining 检查，因此其建议的“对 synthetic store 走不取消路径”若只改队列层是无效的。
2) 触发前提需补充：segment 打包默认关闭且模板未开启。
3) “chunk 丢失”应表述为冷层少存：上界 3 个 class×(segment_max_chunks−1) 行，只涉及 drain 前约 50ms 窗口内的单 chunk store；fenced 切换后，旧 namespace 的 publish 本就会被丢弃（put.rs:1476-1492、1650-1667）。
4) 该行为不违反 vLLM 契约，且与 drain 对所有排队 PUT 的既有策略一致。
5) R4 行号核对无误。
6) 同一函数中真正违反 vLLM 契约的是 RDMA deferred-release 的处理顺序（V-CODE-2-A1）。
- **量化复算**：单次 drain 的损失上界 = 3×(segment_max_chunks−1) 行。按文档示例 segment_max_chunks=8、行大小 16–20 MiB：≤21 行 ≈ 336–420 MiB。
竞态窗口为估算（未实测）：submit 返回到 draining 置位之间约 5–30µs；sync 模式下开始上传需先完成一次 claim HTTP 往返（约 0.1–1ms 以上），相差 1–2 个数量级。
- **级别判断**：默认/模板部署不触发；损失有严格上界，且只发生在 reset_cache（sleep/权重更新/resume）或 shutdown 这类低频事件；不产生错误数据、不泄漏、不违反 vLLM 契约。不满足 high 的任何一条，是有界的边缘语义缺陷加测试虚假保证。若后续计划默认开启 segment 打包，应随之一并修复。
- **R4 修复建议评估**：insufficient；更优修复：(1) 引擎把 drain 做成显式三态 Running→Flushing(deadline)→Draining。Flushing 期间停止接收新提交，dispatcher 忽略读优先与 1s aging 把排队 PUT 发完；put.rs 各检查点只在 Draining 才取消；到预算（新增 io.drain_flush_budget_ms，建议 1000–2000ms，可设 0）后转 Draining 并等待 active_jobs==0。
(2) Python 按场景选择：weights_epoch=fenced 时不再把 pending 桶送进引擎，直接在本地生成 skipped 结果；sleep/shutdown 时走 Flushing。
(3) drain/close 触发的取消不计入 write breaker（V-CODE-2-A4）。
(4) 删除或重定义 cancel_queued=False 分支。
(5) 测试：真实引擎分别断言 flush 模式落盘并 publish、cancel 模式无对象且无预算泄漏；用真实 vLLM 的 TieringOffloadingManager.reset_cache 做契约测试。
(6) 指标：drain_seconds、drain_cancelled_store_keys_total、drain_flushed_store_keys_total。
- **需实测**：用真实 _native.Engine + mocks3 + kvcat，设 io.segment_max_chunks=4，提交 2 个单 chunk store 后立刻 drain_jobs() 再 get_finished_jobs()，重复 1000 次。统计对象数、publish 数、store_jobs_total 各 result 计数与 drain_jobs 耗时分布（预期 sync 模式取消率约 100%）。
- **核验员证据**：
  - `python/kvs3/vllm_tier.py:684-685`：`self._flush_bucket(cls)`
  - `python/kvs3/vllm_tier.py:686`：`self._eng.drain(cancel_queued=True)`
  - `crates/kvs3-engine/src/lib.rs:4220`：`inner.draining.store(true, Ordering::SeqCst);`
  - `crates/kvs3-engine/src/lib.rs:4222-4224`：`fail_queued_puts(&inner, FAIL_CANCELLED);`
  - `crates/kvs3-engine/src/put.rs:1236-1239`：`|| inner.draining.load(std::sync::atomic::Ordering::Relaxed)`
  - `python/kvs3/config.py:182`：`segment_max_chunks: int = 0`
  - `python/kvs3/vllm_tier.py:463`：`return self._cfg.io.segment_max_chunks >= 2 and self._cfg.rdma.mode == "http"`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/base.py:417-420`：`store. Queued (not-yet-started) transfers may be cancelled, but their`
- **批复官结论**（同意核验员）：flush 之后立刻取消的时序成立，且作业即使已出队也会在 put.rs 的 draining 检查处取消。但它不违反 vLLM 契约，默认与模板均未开启合并写，损失上界为 3 个 class ×（segment_max_chunks−1）行，只发生在 reset_cache 或 shutdown，不产生错误数据、不泄漏预算。R4 定为 high 不成立，同意降为 low。
- **批复官修正**：更正一审的一处结论：在真实 native 引擎上，取消结果不会以 result=skipped、success=True 上报。Completion.failures 是 Vec<u8>，在 pyo3 0.23.5 下转成 bytes，_completion_failures 只接受 list/tuple，于是全部退化为 FAIL_TRANSIENT，结果是 store_jobs_total{failed} 与 success=False；只有 FakeEngine（返回 list）才得到 skipped。reset_cache 末尾会 reset 背压检测器，所以 drain 场景没有持续影响，但同一类型错配在正常运行中会把所有 busy/预算 skip 计为层失败。
- **批复官建议的修复**：把 drain 做成三态 Running→Flushing(deadline)→Draining：Flushing 停止接收新作业并把排队 PUT 发完，预算用尽（建议 1–2 s，可配 0）后才转 Draining 取消。fenced 换权重时不再把待合并桶送进引擎，直接在本地生成 skipped。取消不计入写熔断。修正 failures 的类型契约（引擎显式返回 list，或 Python 接受 bytes），并用真实引擎加真实 vLLM 的 reset_cache 做契约测试。
- **批复官证据**：
  - `python/kvs3/vllm_tier.py:686`：`self._eng.drain(cancel_queued=True)`
  - `crates/kvs3-engine/src/lib.rs:4224`：`fail_queued_puts(&inner, FAIL_CANCELLED);`
  - `crates/kvs3-engine/src/put.rs:1236`：`let early = if inner.closed.load(std::sync::atomic::Ordering::Relaxed)`
  - `python/kvs3/config.py:182`：`segment_max_chunks: int = 0`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/base.py:419`：`store. Queued (not-yet-started) transfers may be cancelled, but their`
  - `crates/kvs3-engine/src/lib.rs:3392`：`pub failures: Vec<u8>,`

### OR-06 — 修正后通过（high → medium）

- **核实后的行为**：enqueue_publishes（lib.rs:1240-1258）在 control 锁内调用 merge_publish_into_with_drops，对每条 incoming 用 position 线性扫描整个 Vec<(String, ObjMeta)>（每元素约 208 B，另需解引用 ns 与 key 两个堆字符串）；flush_pending_publishes（2907-2917）在同一把锁内先 dedupe_publish_queue 再 select_publish_batch_with_drops；publish 失败时又在锁内对 ≤500 条 requeue 逐条线性 merge（2947-2954）。队列只有这三处写入点，merge 已保证 (ns,key) 唯一，所以 dedupe 永远找不到重复项，每次都付出 Q(Q-1)/2 次比较而结果不变。control 这把锁同时被 GET 热路径（get_s3_and_mac_key 880-886、queue_access_raw 1156-1173）和 Python 调度线程使用：RustFSKVTier.lookup() 每个键调用 self._eng.read_ready()，该 PyO3 方法不释放 GIL，进入 is_read_ready（1288-1301）先取 control 再取 breaker。因此长持锁不仅阻塞 GET，还会让 EngineCore 调度线程连同 GIL 与 tiering-manager 锁一起等待。
- **子论点**：
  - [CONFIRMED] merge_publish_into_with_drops 对每条 incoming 做全队列线性查找 O(Q) —— lib.rs:228-231，对 Vec<(String, ObjMeta)> 逐元素比较 ns 与 key 两个 String。
  - [CONFIRMED] dedupe_publish_queue 最坏 O(Q²/2)≈8.4M 次比较（Q=4096） —— 4096×4095/2=8,386,560。补充：队列的三处写入点（lib.rs:1245、2913-2915、2954）都经过 merge，(ns,key) 恒唯一，dedupe 每次都走满最坏路径且结果不变，属纯冗余。
  - [CONFIRMED] 两者均在 inner.control.lock() 内执行（flush :2912、入队 :1244） —— 另有失败 requeue 的 merge（lib.rs:2947-2954）也在锁内，R4 未列。
  - [CORRECTED] 持锁期间阻塞 GET 的 get_s3_and_mac_key 与 access 上报 —— 成立但低估：Python 调度线程每个 lookup 键调用 read_ready()（vllm_tier.py:328→lib.rs:3782-3784→1295）同样取 control 锁，长持锁会让 EngineCore 线程持 GIL 阻塞。
  - [CORRECTED] 触发前提：kvcat 慢/重启导致积压 —— 默认 claim_mode=sync 且 allow_unclaimed_writes=false 时，kvcat 不可用则 claim 失败、PUT 直接 FAIL_SKIPPED（put.rs:1523-1550），不产生新 publish；Q 逼近 4096 需要 allow_unclaimed_writes=true 或 publish 单独失败而 claim 成功并持续约 683 s。
- **已排查的缓解因素**：(1) 触发面约束：默认 claim_mode="sync"（config.rs:96-98）且 allow_unclaimed_writes=false（config.rs:172），run_put_job 在 claim 失败时直接返回 FAIL_SKIPPED、不上传也不入队（put.rs:1523-1550）；deploy/ 模板未覆盖这两项。故 kvcat 整体不可用时队列只保留故障瞬间在途作业的 publish。(2) 上限与节流：PENDING_PUBLISHES_CAP=4096（lib.rs:148）、批大小 500（lib.rs:183）、失败退避 0.5 s→30 s（lib.rs:185-186、3074-3075）。(3) dedupe 是否有实际作用：没有，三处写入点都经 merge。(4) Python 线程是否接触 control：是，read_ready 每键一次。(5) 测试：lib.rs:8360-8415、11640-11707 只验证去重语义与上限，没有耗时或复杂度防护。未找到任何把这些操作移出锁或建立索引的代码。
- **对 R4 的修正**：1) 严重度 high→medium。2) 触发条件收窄：kvcat 宕机时默认配置不产生新 publish（put.rs:1523），积压到 4096 需要 allow_unclaimed_writes=true 或 publish 单独失败。3) 影响面低估：control 锁还被 Python 调度线程每个 lookup 键获取（vllm_tier.py:328→lib.rs:1295），R4 只提到 GET 与 access 上报。4) dedupe_publish_queue 在现有不变量下恒为冗余（永远最坏路径、结果不变），R4 未指出。5) 失败 requeue 的 merge（lib.rs:2954）同样在锁内，R4 未列。R4 所引行号核对无误。
- **量化复算**：Q=4096：dedupe=4096×4095/2=8,386,560 次比较（R4 的 8.4M 成立）。失败重试一轮=dedupe 8,386,560+requeue merge Σ_{i=0..499}(3596+i)=1,922,750≈1,031 万次。恢复后排空满队列需 9 次 flush（Q=4096,3596,…,96），Σ Q(Q-1)/2=27,260,040 次。队列满时每个 k 键 PUT 作业入队=k×4096 次（k=16→65,536）。每次比较含两次 String 相等判断，工作集约 4096×(208+约 112) B≈1.3 MB，按 4-12 ns/次估算：单次 dedupe≈35-100 ms，失败重试一轮≈40-125 ms，排空合计≈110-330 ms（估算，未实测）。默认配置下的现实 Q：活动 PUT 作业 ≤max_inflight_puts×2=6（lib.rs:3224）×每作业 16-32 键（vLLM 默认 max_num_batched_tokens=2048）≈100-200，dedupe≈5,000-20,000 次比较≈0.02-0.25 ms。Q 到 4096 需 claim 成功而 publish 持续失败 ≥4096÷(125 MB/s÷20 MiB≈6 行/s)≈683 s，或开启 allow_unclaimed_writes。
- **级别判断**：算法缺陷与持锁位置属实，并且经 read_ready() 直达调度线程；但 Q 上限 4096 使单次最坏持锁为几十到一百毫秒量级（估算），而默认 sync claim 使队列在 kvcat 故障时无法持续增长，模板部署下现实 Q 只有 10² 量级（亚毫秒）。达不到 high 所要求的秒级停顿或 ≥20% 吞吐损失，定为 medium。
- **R4 修复建议评估**：adequate；更优修复：按性价比排序：① flush 路径直接去掉 dedupe_publish_queue（唯一性已由 merge 保证，保留 debug_assert 即可），O(Q²) 立即消失；② pending_publishes 改为带哈希索引的有序结构（HashMap<(ns,key),usize>+Vec 或 indexmap），merge/requeue 变为每条 O(1)；③ 把 publish/release 队列从 ControlState 拆到独立 Mutex，后台批处理不再与热路径共锁；④ is_read_ready/get_s3_and_mac_key 改为原子量 + ArcSwap<S3Store> 无锁读取（见 V-EFF-2-A03），让调度线程与 GET 热路径不再依赖 control；⑤ 增加 Q=4096 的基准与 control 锁持有时间指标作为回归门禁。
- **需实测**：Rust 基准：构造 4096 条不同 key 的 pending_publishes，分别计时 dedupe_publish_queue、500 条 requeue merge、16 条 enqueue；同时在另一线程循环调用 is_read_ready() 记录最大阻塞时间。线上：给 control 锁加持有时间直方图（>1 ms 计数），并导出 pending_publishes_len 峰值。
- **核验员证据**：
  - `crates/kvs3-engine/src/lib.rs:231`：`.position(|(qns, qo)| *qns == ns && qo.key == o.key);`
  - `crates/kvs3-engine/src/lib.rs:2913`：`let orig = dedupe_publish_queue(std::mem::take(&mut ctrl.pending_publishes));`
  - `crates/kvs3-engine/src/lib.rs:1245`：`merge_publish_into_with_drops(&mut ctrl.pending_publishes, incoming, true)`
  - `crates/kvs3-engine/src/lib.rs:2954`：`merge_publish_into_with_drops(&mut ctrl.pending_publishes, requeue, false);`
  - `crates/kvs3-engine/src/lib.rs:148`：`pub(crate) const PENDING_PUBLISHES_CAP: usize = 4096;`
  - `python/kvs3/vllm_tier.py:328`：`if st is None or not st.load_enabled or not self._eng.read_ready():`
  - `crates/kvs3-engine/src/lib.rs:1295`：`let ctrl = self.control.lock().unwrap();`
  - `crates/kvs3-engine/src/put.rs:1523`：`if claim_failed && !inner.cfg.write_policy.allow_unclaimed_writes {`
- **批复官结论**（同意核验员）：亲自核对了 pending_publishes 的全部非测试引用。写入点只有 lib.rs:1245、2913-2915、2954，都经过 merge，所以 (ns,key) 恒唯一，dedupe 每次都走满 Q(Q-1)/2 次比较而结果不变。Q=4096 时为 8,386,560 次，估算持锁几十毫秒到约 100 ms。但默认 claim_mode=sync 且 allow_unclaimed_writes=false，kvcat 整体不可用时 claim 先失败，队列不再增长，现实 Q 为 10² 量级，单次在毫秒以内。因此达不到 high。
- **批复官修正**：1) 严重度 high→medium。2) 触发条件收窄：积压到 4096 需要 allow_unclaimed_writes=true，或 claim 持续成功而 publish 持续失败。3) 影响面低估：control 锁还被 EngineCore 调度线程每个 lookup 键获取，且持有 GIL。4) dedupe 在现有不变量下是纯冗余。5) publish 失败后 ≤500 条 requeue 的 merge（lib.rs:2954）也在锁内，R4 未列。耗时为估算，未实测。
- **批复官建议的修复**：① 删除 flush 中的 dedupe_publish_queue，只留 debug_assert 校验唯一性；② pending_publishes 改为带哈希索引的有序结构，merge 与 requeue 每条 O(1)；③ publish/release 队列移出 ControlState，使用独立 Mutex；④ read_ready 与 get_s3_and_mac_key 改为原子量加 ArcSwap 无锁读；⑤ 增加 Q=4096 的基准和 control 锁持有时间直方图，作为回归门禁。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:2912-2913`：`let mut ctrl = inner.control.lock().unwrap(); ⏎ let orig = dedupe_publish_queue(std::mem::take(&mut ctrl.pending_publishes));`
  - `crates/kvs3-engine/src/lib.rs:231`：`.position(|(qns, qo)| *qns == ns && qo.key == o.key);`
  - `crates/kvs3-engine/src/put.rs:1523`：`if claim_failed && !inner.cfg.write_policy.allow_unclaimed_writes {`
  - `crates/kvs3-engine/src/lib.rs:1295`：`let ctrl = self.control.lock().unwrap();`
  - `python/kvs3/vllm_tier.py:328`：`if st is None or not st.load_enabled or not self._eng.read_ready():`

### OR-07 — 修正后通过（high）

- **核实后的行为**：锁与执行上下文：后台快照任务（tokio::spawn，main.rs:246-297）按 500ms tick 或 snapshot_notify 唤醒（被唤醒后再 sleep 一个节拍）。对每个 ns，snapshot_cache_hit 要求缓存 seq 与当前 seq 严格相等，否则进入 build_snapshot_cached：持有每 ns 的 tokio Mutex（单飞）贯穿全程；gather_present_keys 每批 4096 个 key 短暂持全局 namespaces 读锁并逐 key to_vec()，批间 yield；Fuse16::build 不持 namespaces 锁，但在 tokio worker 上同步执行；成功后短暂取 snapshot_caches Mutex 与 namespaces 写锁。publish 每插入一个新 key 就 append_delta 使 seq+1，所以任何写入都令缓存失效。构建是乐观并发：gather 每批检查 seq、构建后再查一次，变化即作废，4 次后报错。因此写入稀疏时表现为 R4 所述每 0.5-1s 一次全量重建；写入持续时每轮最多 4 次（部分）gather 被丢弃且拿不到快照。
- **子论点**：
  - [CONFIRMED] 默认 snapshot_build_interval_ms=500，后台循环每个 tick 或被唤醒后遍历全部 ns，缓存未命中即全量构建 —— config.rs:93-95；main.rs:250-294；部署模板未覆盖该项
  - [CORRECTED] publish/report/GC/retire 均唤醒快照循环 —— publish(state.rs:1899)、gc_tick(gc.rs:551-553)、retire(state.rs:2471-2473)、verify 后台任务(gc.rs:278-280) 会唤醒；report 仅在本次调用使 seq 变化时才唤醒(state.rs:1993-1996)，默认 verify_enabled=true 时 report 不直接墓碑化，通常不唤醒
  - [CORRECTED] seq 变化使缓存失效后每约 0.5-1s 做一次全量 gather + Fuse16::build —— 仅在写入稀疏（两次 seq 变化的间隔大于一次构建时长）时成立；持续写入下 gather 在下一批检测到 seq 变化即放弃(1435-1437)，构建完成后 seq 已变则丢弃(1524-1526)，4 次后返回错误(1550)：CPU 与分配照样消耗但不产出快照（见 V-EFF-1-A1）
  - [CONFIRMED] N=1M 时单次构建约 1M 次 key Vec 分配 + 约 32MB items + 临时数组 —— 重算：key 为 64 位 hex 加 -g0 共 67B（非 R4 假设的 73B），每 key 80B 堆块 + 24B Vec 头，共 104MB；items 32B×1M=32MB；其余临时数组约 38MB；合计约 174MB/次
  - [UNVERIFIABLE] 单次耗时百 ms 级、长期占用单核并造成分配抖动 —— 静态无法定量；开发者自测 100k 合成 key 为 14.34ms（dev-docs/R3_PROFILE_2026-12-23.md 第 60 行），1M 下界约 143ms，真实 67B key 估 0.25-0.4s；1M 时约占 0.3-0.8 核，约 3M key 以上才是持续单核
- **已排查的缓解因素**：已确认存在：通知去抖（main.rs:268-280，仅一个节拍）、每 ns 单飞锁（state.rs:1489-1499）、gather 分批短读锁（不长时间阻塞写者）、缓存命中 O(1) 返回 Bytes。未找到：允许返回略旧但一致快照的路径（缓存命中必须 seq 相等）、按落后量或时间门控的重建策略、spawn_blocking、构建失败计数指标（record_snapshot_metric 仅成功时调用，state.rs:1547）、并发写入下的构建测试（只有静止状态测试）。模板未调大节拍：grep -rnE 'snapshot_build_interval_ms|persist_full_interval_s|persist_interval_s' deploy/ 无输出。结论：默认与模板部署下必然触发。
- **对 R4 的修正**：(1) key 长度为 67B（sha256 的 64 位 hex 加 -g0），非 R4 假设的 73B，分配量结论不变；(2) report 不是无条件唤醒，仅在 seq 变化时；(3)「每 0.5-1s 全量构建」只适用于稀疏写入，持续写入下是反复放弃且无产出，实际后果比 R4 描述更重（快照饥饿，另列 V-EFF-1-A1）；(4) R4 未提：Fuse16 实为 3 分区 xor 布局却按 1.15n 定容再向上取 2 的幂，1M key 为 25.2 bit/key（3.15MB），5.5M key 为 36.6 bit/key（25.2MB）；按 xor 布局的可剥离阈值（需约 1.23n）推导，当 n 落在 (2.455L, 2.609L] 区间（如 1.29-1.37M、5.15-5.47M、10.3-10.94M）时前两次尝试大概率失败、L 翻倍后才成功，构建耗时约 3 倍（推导结论，需运行验证）；(5) R4 引文行号无漂移。
- **量化复算**：单次构建（每次尝试）的字节与操作数，N=1M / 10M：gather 读锁获取次数 ceil(N/4096)+1 = 246 / 2443；堆分配 N 次 to_vec（67B→80B 块）加 24B Vec 头，即 104B/key → 104MB / 1.04GB；Fuse16：min=ceil(1.15N/3)=383,334 / 3,833,334 → L=524,288 / 4,194,304，槽数 3L+8=1,572,872 / 12,582,920；fingerprints 2B/槽 = 3.15MB / 25.2MB（即快照体积）；degree+xorfp+xorid 共 7B/槽 = 11.0MB / 88.1MB；items 32B/key = 32MB / 320MB；peeled 16B/key = 16MB / 160MB；queue 至少 8B/key = 8MB / 80MB。合计瞬时约 174MB / 1.71GB。耗时：开发者自测 14.34ms/100k（12B 合成 key）线性外推得下界 0.143s / 1.43s；真实 key 与 cache miss 下估 0.25-0.4s / 4-8s（估算）。稀疏写入（每秒 1-2 次 seq 变化）时 1M 规模约 0.3-0.8 核，并有每秒 170-350MB 的分配抖动；约 3M key 以上构建时长超过 500ms 节拍，变为背靠背占满 1 核。持续写入时单次尝试成功概率约 e^(-λT)（λ 为每秒 seq 变化次数，T 取下界）：λ=10 时 1M 为 24%、5.5M 为 0.04%、10M 约为 0；λ=50 时 1M 为 0.08%。实例数：写入速率受舰队写预算约束（约 1GB/s，约 53 行/s），16 与 100 实例的 λ 上限相近；但快照需求随实例数线性增长（每实例至少每 600s 一次，失败时约每 1-5s 重试）。
- **级别判断**：默认配置下必然触发：1M key 以上后台重建长期占 0.3-1 核并带来每秒数百 MB 的分配抖动；更重要的是该构建模型在持续写入下无法产出快照（A1），导致 /snapshot 返回 503、snap-latest 不更新、引擎 presence 压缩失败并重试，属于目标规模下的可用性与缓存有效性风险，维持 high。
- **R4 修复建议评估**：insufficient；更优修复：R4 的门控重建只能降低 CPU，而且在缓存命中仍要求 seq 相等的前提下会把全量构建推到请求路径上，因此不足。建议：(1) 有界陈旧缓存：只要缓存快照的 seq 仍被 delta 日志覆盖且落后量不超过阈值（如 min(delta_log_capacity/2, delta_resync_max_keys/2)）就直接返回，请求路径永不触发全量构建；(2) 无需静默期的一致构建：分批模糊 gather 并记录 seq_begin/seq_end，再把日志中 (seq_begin, seq_end] 的 adds/removes 回放到已收集集合上，得到 seq_end 时刻的精确集合（日志被裁剪才重试），或把 present_keys 换成持久化/COW 结构；(3) 重建节流：按落后条数、距上次构建时间（30-60s）或请求方所需 seq 触发，Fuse 构建移入 spawn_blocking 并复用缓冲；(4) 降低单次成本：ns 内为每个 key 维护一次性计算的 64 位指纹数组（8B/key），gather 复制 u64 而非 67B String，省去 N 次 malloc；filter 改为真正的 binary fuse16（约 1.125n 槽）或修正为 1.23n 且不取 2 的幂，1M 快照由 3.15MB 降到约 2.3MB，5.5M 由 25.2MB 降到约 12.5MB；10M 以上采用分区 filter 只重建脏分区；(5) 增加构建尝试/放弃/失败计数、快照落后量 gauge、/snapshot 503 计数；(6) 引擎侧 presence 压缩失败要退避，并允许应用 seq 较旧但不早于上次基线的快照。
- **需实测**：在 release 构建上预置 N=1M/5.5M/10M 条随机 32B hash 的 key，以 2/10/50 次 publish/s 持续写入 10 分钟：采集 kvs3_kvcat_snapshot_build_seconds_count 增量（只统计成功）、stderr 中 kept racing with writes 的行数、GET /v1/ns/{ns}/snapshot 的 200/503 比例与时延分布、kvcat 进程 CPU 与 RSS 峰值（perf 加 heaptrack）；另对 1,350,000 个 key 调用 Fuse16::build_with_seed(seed=1, L=524_288) 验证 1.15n 定容区间是否失败。
- **核验员证据**：
  - `crates/kvs3-kvcat/src/config.rs:93-95`：`fn d_snapshot_build_interval_ms() -> u64 {`
  - `crates/kvs3-kvcat/src/main.rs:288-291`：`if st.snapshot_cache_hit(&ns).is_some() {`
  - `crates/kvs3-kvcat/src/state.rs:1418`：`if c.seq == seq {`
  - `crates/kvs3-kvcat/src/state.rs:930`：`self.append_delta(vec![meta_out], vec![]);`
  - `crates/kvs3-kvcat/src/state.rs:1447`：`batch.push(k.as_bytes().to_vec());`
  - `crates/kvs3-kvcat/src/state.rs:1435-1437`：`if st.seq != seq {`
  - `crates/kvs3-kvcat/src/state.rs:1512`：`let filter = Fuse16::build(&keys).ok();`
  - `crates/kvs3-kvcat/src/state.rs:1524-1526`：`if current_seq != Some(seq) {`
- **批复官结论**（同意核验员）：机制已逐行复现：seq 变化使缓存失效，循环做全量 gather 加 Fuse16::build。开发者自测 14.34 ms/10 万键线性外推，1M 键下界 0.14 s、10M 键下界 1.4 s；约 3M 键以上单次构建会超过 500 ms 节拍并长期占满一核。在共享上下文给定的设计规模（1M-10M 对象）下，更严重的后果是持续写入时构建反复作废、拿不到快照（见 G-EFFC-01），因此维持 high。耗时均为外推，未实测。
- **批复官修正**：(1) 不接受一审「默认与模板部署下必然触发」的结论：默认 durability_by_class 把 auto/session 映射为 temp，kvcat 按 t_store 在 300 s 后过期，模板没有覆盖。按舰队写预算 995.6 MB/s 与 16-20 MiB 行计算，默认目录只有约 1.4-1.8 万对象，单次构建约 2-6 ms，开销可忽略。要出现 R4 描述的规模，需要按文档把 durability_by_class 设为 {}，或大量使用签名的 shared 类。架构维度的 finder 也独立指出了这一点。(2) report 只在 seq 变化时才唤醒循环。(3) key 为 67 B，不是 73 B。(4) R4 所说的每 0.5-1 s 重建只适用于稀疏写入。
- **批复官建议的修复**：按优先级：① 缓存命中条件改为「快照 seq 仍被 delta 日志覆盖」，请求路径永不触发全量构建；② 分批模糊 gather 并记录起止 seq，把区间内的 delta 重放到键集合上，得到终点 seq 的精确快照，不再要求静默期；③ 按落后条数或最小间隔（30-60 s）节流，构建移入 spawn_blocking；④ 每键只缓存 64 位指纹，gather 复制 u64 而不是字符串；⑤ 增加构建尝试、作废、失败计数与快照落后量指标。只做 R4 建议的门控不够：命中条件仍要求 seq 相等，会把构建推到请求路径上。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/state.rs:1418`：`if c.seq == seq {`
  - `crates/kvs3-kvcat/src/main.rs:291`：`if let Err(e) = st.refresh_snapshot_cache(&ns, real_now_ms()).await {`
  - `crates/kvs3-kvcat/src/state.rs:1447`：`batch.push(k.as_bytes().to_vec());`
  - `crates/kvs3-kvcat/src/state.rs:1512`：`let filter = Fuse16::build(&keys).ok();`
  - `crates/kvs3-kvcat/src/state.rs:1524-1525`：`if current_seq != Some(seq) {`
  - `crates/kvs3-engine/src/config.rs:108`：`map.insert("auto".to_string(), "temp".to_string());`

### OR-08 — 修正后通过（high）

- **核实后的行为**：锁与执行上下文：持久化任务（tokio::spawn，main.rs:301-341）每 30s 走增量 WAL、每 300s 走 persist_all；persist_lock（tokio Mutex）贯穿整个周期。persist_state_inner 在全局 namespaces 读锁内同步执行 PersistedNsState::from_ns，深拷贝 objs、child_count、claims、frontier、log；释放锁后在同一 tokio worker 上同步做 serde_json 到 zstd(level 3) 的编码，再无大小检查地 PUT 到 state-latest.zst。只要 300s 内 seq 或 descriptor 有变化就整表重写，WAL 并不降低全量频率。启动时 load_all_persisted_checked 用 buffered GET（上限 64MiB）读取 state-latest，超限返回 TooLarge，该 ns 被标记失败且函数整体返回 Err，main 重试 12 次（退避合计约 211s）后 exit(2)：一个 ns 超限会拖垮全部 ns；systemd Restart=always 下形成重启循环，且没有配置项可调（MAX_RESPONSE_BODY 为常量）。
- **子论点**：
  - [CONFIRMED] 全量持久化在 namespaces.read() 内由 from_ns 深拷贝 objs/child_count/claims/frontier/log —— snapshot.rs:369-376、228-246
  - [CORRECTED] 读锁期间阻塞「该 ns」全部写锁 —— 锁是全部 namespace 共用的一把 std RwLock（state.rs:1281），阻塞的是所有 ns 的写者；std futex RwLock 写者优先，写者一旦排队（每实例每秒的 heartbeat 就取该写锁），后续读者（delta/segmap/snapshot_cache_hit）也全部阻塞；handler 在 tokio worker 上同步等待
  - [CORRECTED] 1M 对象约 4M 个短 String、瞬时内存约 200-400MB —— legacy 每对象 3 个堆串（key/parent/xxh3）加至多 1 个 child_count 键，segment 模式再加 seg/mac 共 5-6 个；按结构体重算瞬时内存约 0.71GB（legacy）到 0.87GB（segment），R4 低估约 2 倍（1M 条时 hashbrown 为 2^21 桶×176B=369MB）
  - [CONFIRMED] WAL 累计超 200k ops/32MiB 回退全量 —— snapshot.rs:14-15、554-562、580-596；但默认部署下主导触发是无条件的 300s 周期全量（config.rs:114-116、main.rs:326-329）；字节/ops 阈值需 300s 内超过约 18 万次新增才触发
  - [CONFIRMED] state 经 64MiB buffered 客户端读取，超限则 load 失败，12 次重试后 exit(2)，整目录拒绝启动 —— http1.rs:116、1300-1302；snapshot.rs:1069-1077、1172-1176；main.rs:109-127；写入侧没有任何大小检查；systemd 模板 Restart=always 使其成为无限重启循环
  - [CONFIRMED] runbook 只提示 snapshot 约 22M keys 触顶，未覆盖 state-latest —— ops-runbook.md:25-26；全文无 state-latest 体积说明
  - [CORRECTED] 64MiB 阈值约 75 万-110 万对象（R4 标注 UNVERIFIED） —— 合成实测（与 serde_json 输出同构的 JSON，zstd level 3）：legacy 为 134B/对象，约 50 万对象即达 64MiB；segment 加 MAC 为 190B/对象，约 35 万对象；frontier 每条再占约 57B、1M-key 的 retire delta 约 34.5MB，会进一步压低阈值
- **已排查的缓解因素**：查找并确认不存在：写入侧大小预检或告警（snapshot.rs:379-391）；流式或分片读取（load_state_at 与 load_all_persisted_checked 均用 store.get）；按 ns 降级而非整体退出（main.rs:116-126）；可调上限（pub const）；runbook 对 state-latest 的说明；覆盖该上限的测试（grep 无输出，MemoryStore::get 不带上限）；模板对持久化周期的调整。确有的缓解：未变更时跳过（state_persisted_matches）、锁内已不再克隆派生索引、WAL 使 RPO 约 30s、state_bytes_written_total 指标可反推对象体积。结论：默认 20 盘模板必然触发。
- **对 R4 的修正**：(1) 锁作用域是全局而非单 ns，且因写者优先实际近似互斥；(2) 瞬时内存约 0.7-0.9GB/1M（R4 为 200-400MB）；(3) 阈值约 35-50 万对象（R4 为 75-110 万），在模板容量（约 553 万行）下填充到约 9% 即越过；(4) 主导触发是无条件的 300s 周期全量；WAL 字节/ops 阈值需 300s 内超过约 18 万次新增；R4 未提的另一条回退路径是日志被裁剪（30s 内超过 8000 条 delta，即超过约 267 行/s、约 5GB/s，高于默认约 1GB/s 的舰队写预算），仅突发或小行场景可达，因此 R4 原文「可能每 30s 一次锁停顿」在 16-20MiB 行的稳态下不成立；(5) R4 未提：克隆后的 JSON+zstd 编码同步占用 tokio worker（1M 对象约 428-567MB JSON），以及优雅停机的 30s 持久化超时（main.rs:454-470）在数百万对象时会被突破；(6) R4 引文行号无漂移。
- **量化复算**：结构体：Obj = 4 个 String(96B) + 2 个 u64(16B) + ObjState(16B) + 4 个 u32(16B) + 2 个 u8，对齐后 152B；桶 (String,Obj) = 176B。hashbrown 桶数：1M 为 2^21（2^20×7/8=917,504 小于 1M），10M 为 2^24。克隆瞬时内存，1M / 10M：objs 表 369MB / 2.95GB；堆串（glibc 块：key 67B→80B、parent→80B、xxh3 16B→32B）192B/对象 = 192MB / 1.92GB（segment 模式再加 seg、mac 各 80B，共 352B/对象）；child_count 桶 32B 加键 80B = 147MB / 1.34GB；合计约 0.71GB（1M legacy）、0.87GB（1M segment）、6.2-7.8GB（10M）。堆分配 3-6 次/对象，即 3-6M / 30-60M 次。持锁时长按 0.3-0.75µs/对象估算（malloc、memcpy 与源串 cache miss）：0.3-0.75s（1M）、1.7-4s（5.5M）、3-7.5s（10M），每 300s 一次。体积（合成实测）：JSON 428B/对象（legacy）、567B/对象（segment 加 MAC）；zstd level 3 后 134B、190B；64MiB=67,108,864B 对应 500,812 / 353,204 个对象；1M 为 134-190MB（上限的 2.0-2.8 倍），10M 为 1.34-1.90GB。模板容量：20×7.68TB×0.85÷1.25=104.4TB 逻辑容量，除以 18MiB 约 553 万行；50 万行约 9.4TB，按默认写预算 995.6MB/s 约 2.6 小时即可写到。实例数：16 实例时平均不超过 62ms 就有一个 heartbeat 写者排队，100 实例不超过 10ms，此后所有读者被挡；持锁 T 秒内被阻塞的请求约为 (3-6)×实例数×T，100 实例、T=1s 时为 300-600 个，超过 worker 数后连 /v1/healthz 也无法响应。
- **级别判断**：模板规模下约 9% 填充率即越过 64MiB，此后任何重启（升级、崩溃、主机重启）都进入 exit(2) 重启循环，控制面不可用直至人工处理；legacy 模式可删除 state 后靠 reconcile 重新收编（丢失 LRU 与命中信息，需数百万次 HEAD），segment 模式下目录丢失等同整体缓存丢失（参见 OR-11）。同时每 300s 一次的全局停顿在 5.5M 规模达到秒级。属于模板部署下可预期发生的可用性风险加目标规模的秒级停顿，维持 high，且是本组 6 项中优先级最高的一项。未定为 critical：不直接损坏推理输出，也不挂死 EngineCore。
- **R4 修复建议评估**：insufficient；更优修复：R4 方向正确，但缺少可立即落地的止血措施与一致性方案。P0（小改动）：(1) kvcat 自有对象的读取改为不受 64MiB 限制的流式 GET，配合 zstd 流式解码与 serde_json::from_reader（或 Range 分段读取）；(2) 单个 ns 加载失败时按 ns 隔离并告警，不再整进程 exit(2)；(3) 写入侧输出 state 对象字节数与字节/对象指标，并在达到上限 50% 时告警；(4) claims（60s 过期）与 frontier 不再写入 state。P1（结构性）：(5) 分片 checkpoint：按 key 前缀切 256-4096 个 shard，各自成对象（二进制行格式，key 用 36B 原始字节而非 67B hex），manifest 记录各 shard 的 seq、长度与校验，只重写脏 shard，写放大由每 300s O(N) 降为 O(脏 shard)；(6) 每个 shard 在短读锁内拷贝（每次不超过 4096 个对象，毫秒级）后在锁外编码，采用模糊 checkpoint 加自 seq_begin 起的 WAL 幂等回放保证一致；(7) 锁拆分为每 ns 一把（或再按 shard 分片），任何持锁段设元素或时间上限并在批间让出，克隆、编码、Fuse 构建移入 spawn_blocking；(8) 或直接采用嵌入式 MVCC KV（RocksDB、redb 等）落本地 NVMe 并周期上传 checkpoint，一并解决快照迭代、增量持久化与 RPO；(9) key 驻留为定长字节或 u32 id，消除 objs/present_keys/leaf_index/child_count/parent 中 4-5 份 67B String，常驻内存可由约 0.65-1.0KB/对象降到约 0.2KB；(10) 以真实熵 key 在 1M/5M/10M 规模做「持久化后重启加载」回归，断言字节/对象与最大持锁时长。
- **需实测**：(a) 用真实熵数据（随机 32B hash、parent 链、可选 seg/mac）生成 0.3M/0.5M/1M/5.5M 对象的 ns，调用 persist_state 后读取 state_bytes_written_total 得到字节/对象，并用 S3Store（而非 MemoryStore）重启加载，验证 TooLarge 到 exit(2) 的路径；(b) 给 from_ns 段加计时，并统计 publish/heartbeat/segmap 的 p99 与 max 时延，确认每 300s 的全局停顿时长；(c) 线上可直接用 state_bytes_written_total 每次全量的增量除以 kvs3_kvcat_objects 估算当前体积。
- **核验员证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:369-376`：`let map = state.namespaces.read().unwrap();`
  - `crates/kvs3-kvcat/src/snapshot.rs:375`：`(st.seq, st.meta_dirty_gen, PersistedNsState::from_ns(st))`
  - `crates/kvs3-kvcat/src/snapshot.rs:228-246`：`objs: st.objs.clone(),`
  - `crates/kvs3-kvcat/src/state.rs:1281`：`pub namespaces: RwLock<HashMap<String, NsState>>,`
  - `crates/kvs3-kvcat/src/config.rs:114-116`：`fn d_persist_full_interval_s() -> u64 {`
  - `crates/kvs3-kvcat/src/main.rs:329`：`let errs = snapshot::persist_all(&st, real_now_ms()).await;`
  - `crates/kvs3-kvcat/src/snapshot.rs:14-15`：`const WAL_MAX_OPS: usize = 200_000;`
  - `crates/kvs3-kvcat/src/snapshot.rs:379`：`let compressed = encode_zstd_json(&view)?;`
- **批复官结论**（同意核验员）：加载链路完整复现：写出不检查体积，读回受 64 MiB 限制，失败重试 12 次（退避合计 211 s）后 exit(2)，systemd 再无限拉起。我用独立脚本按 serde 字段顺序生成随机 64 hex 键与链式 parent 的 state，并以 zstd level 3 压缩，结果与一审相差 8% 以内：legacy 130 B/对象，segment 147 B，segment 加 MAC 185 B，frontier 65 B/条。运行中的 kvcat 毫无异常，直到下一次重启才暴露，属于可预期运维动作触发的控制面不可用，维持 high，并建议列为本维度第一优先级。
- **批复官修正**：(1) 阈值约 36-51 万对象，不是 R4 的 75-110 万。(2) 不接受一审「默认 20 盘模板必然触发」的结论：默认 temp TTL 下目录约 1.4-1.8 万对象，state 仅约 2 MB。对象路径需要改为 durable；改后按满写预算与 18 MiB 行约 2.7 h 即越线。(3) 默认部署下真正可达的是 frontier 路径：约 104 万条，相当于全舰队约 48 req/s 持续 6 h（16 实例各 3 req/s，或 100 实例各 0.5 req/s）。(4) 锁作用域是全局。(5) 主要触发点是无条件的 300 s 周期全量，不是 WAL 的 ops/字节阈值。(6) 越线后数据没有丢失：state-latest 仍完整，换上放宽读取上限的二进制即可恢复，处置时不要先删除它。
- **批复官建议的修复**：先止血（小改动）：① kvcat 自有元数据改流式 GET 加流式解压解析，取消 64 MiB 限制；② frontier 与 claims 不再持久化，并设条数上限，这一项单独就能消除默认配置下的触发路径；③ 写出体积达到可加载上限的 50% 时告警，并导出 state 字节数；④ 单个 ns 加载失败只隔离该 ns，不退出整个进程。再做结构性改造：按 key 前缀分片的二进制 checkpoint 加 manifest，只重写脏分片；拷贝按每批不超过 4096 个对象或 1 ms 分段持锁，锁外编码并用 WAL 补齐一致性。加入随机真实键在 1M/5M/10M 规模的「写出后能重新加载」回归测试。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:375`：`(st.seq, st.meta_dirty_gen, PersistedNsState::from_ns(st))`
  - `crates/kvs3-kvcat/src/state.rs:1281`：`pub namespaces: RwLock<HashMap<String, NsState>>,`
  - `crates/kvs3-kvcat/src/snapshot.rs:379`：`let compressed = encode_zstd_json(&view)?;`
  - `crates/kvs3-common/src/s3/http1.rs:116`：`pub const MAX_RESPONSE_BODY: usize = 64 * 1024 * 1024;`
  - `crates/kvs3-common/src/s3/http1.rs:1300-1301`：`if expected > MAX_RESPONSE_BODY {`
  - `crates/kvs3-kvcat/src/snapshot.rs:1070`：`match timed_get(state, &store, &state.cfg.kvcat_meta_bucket, &primary_key).await {`

### OR-09 — 修正后通过（high → medium）

- **核实后的行为**：reconcile 任务（tokio::spawn；启动一次，之后每 3600s 一次）对每个 ns 在 reconcile_ns 末尾调用 sweep_segments。对每个桶循环 LIST seg/{ns}/（每页 1000）：每拿到一页就取全局 namespaces 读锁，遍历该 ns 全部 objs，把每个 Present 且 seg 非空的对象的 seg 字符串克隆进新建的 HashSet，然后才判断该页条目；LIST 结束后每 1000 个孤儿在删除前再整体重建一次。S3 调用在锁外。已有的 seg_refs 引用计数索引在此未被使用（只有 GC 使用）。另有一处 R4 未提的二次成本：orphans 是 Vec，第 332 行的 contains 为线性查找。
- **子论点**：
  - [CONFIRMED] 每收到一页 seg LIST（1000 keys）就在读锁下遍历全部 objs 重建 referenced —— reconcile.rs:313-324
  - [CONFIRMED] 每 1000 个孤儿在删除前再重建一次 —— reconcile.rs:342-358
  - [CONFIRMED] N=1M、125k 个 seg 对象时为 125 页×1M 次迭代 —— 算术成立（125,000÷1000=125 页，共 1.25×10^8 次迭代）；前提是已开启 segment 打包且约 8 行/段
  - [CONFIRMED] 启动 reconcile 与小时循环都会触发 —— main.rs:422-428、393-410；reconcile.rs:262
  - [CONFIRMED] 即使没有 segment 对象也至少一次 O(N) 扫描 —— 每个桶（主桶与可选的 temp 桶）至少一次；此时不克隆 seg，仅扫表
  - [CORRECTED] （隐含）默认部署即存在 O(N×页数) 的成本 —— segment_max_chunks 默认 0，部署模板均未开启（grep 无输出），默认部署只有每桶一次扫表
  - [CORRECTED] 读锁下遍历只阻塞写锁 —— 与 OR-08 相同：全局锁加写者优先，持锁期间实际是全服务停顿
- **已排查的缓解因素**：查找：是否复用 seg_refs（否）；无 seg 对象时是否跳过（否，LIST 为空也先建集合）；1h 年龄保护（有，但只影响删除，不影响扫描成本）；segment 是否默认开启（否：引擎默认 0，docs/config-reference.md 标注默认关闭，deploy/ 无一处设置）；批间是否让出（LIST 的 await 之间自然释放锁，但每次持锁都是同步的 O(N)）。结论：高成本路径只在显式开启 segment 打包后出现；默认部署仅每小时每桶一次扫表。
- **对 R4 的修正**：(1) 需补充触发条件：O(N×页数) 仅在 io.segment_max_chunks>=2 时出现（默认 0，模板未开启）；(2) 锁为全局锁，不是单 ns 锁；(3) 另有 orphans.contains 的 O(孤儿数^2) 字符串比较与无界的 orphans Vec；(4) R4 引文行号无漂移（小时循环的 spawn 起于 393 行）。
- **量化复算**：segment 模式（8 行/段），N=1M / 5.5M / 10M：页数 = ceil(N÷8÷1000) = 125 / 688 / 1250；每页 N 次迭代、N 次 seg 克隆（69B→80B 块）与 HashSet 插入（其中 7/8 为重复，立即释放），总迭代 1.25×10^8 / 3.8×10^9 / 1.25×10^10。按 0.2-0.35µs/次估算：单次持锁 0.2-0.35s / 1.1-1.9s / 2-3.5s；每轮 reconcile 累计持锁 25-44s / 12.6-22min / 42-73min（10M 时已超过 1 小时周期）。默认（无 seg 对象）：每桶一次扫表，176B×桶数 = 369MB / 1.48GB / 2.95GB 的顺序读，约 0.03-0.07s / 0.15-0.3s / 0.3-0.6s。实例数不改变扫描量，只决定持锁期间被阻塞的请求数（16 实例约 50-100 个/秒，100 实例约 300-600 个/秒）。以上耗时均为估算。
- **级别判断**：机制属实且修复极小，但高成本路径依赖默认关闭、模板未启用的 segment 打包：默认部署下只是每小时一次 0.03-0.3s 的扫表（low）；一旦按文档开启 segment 并达到 1M chunk 以上，即变为每小时数十秒到十余分钟、单次 0.2-1.9s 的全局持锁，并直接拖慢 segment GET 所依赖的 segmap（此时达到 high）。综合取 medium，并建议把它列为开启 segment 之前的必修项。
- **R4 修复建议评估**：adequate；更优修复：按 R4 建议实施即可，细化：每页在一次短读锁内对不超过 1000 个 key 调用 seg_ref_count(key)>0（O(页)），不再构造任何集合；孤儿改为按页即删或用 HashSet，去掉 orphans.contains 的线性查找与无界 Vec；删除前在同一短锁内复核；LIST 为空且 seg_refs 为空时直接返回；为 sweep 增加限速与耗时、扫描量指标。
- **需实测**：开启 segment_max_chunks=8，预置 1M/5.5M 个 chunk（12.5 万/68.8 万个 seg 对象，可用 mocks3），执行 reconcile_ns 并记录 kvs3_kvcat_reconcile_seconds、每次 referenced 构建耗时，以及同时段 heartbeat 与 segmap 的 p99 和 max 时延；关闭 segment 再测一次得到默认成本。
- **核验员证据**：
  - `crates/kvs3-kvcat/src/reconcile.rs:313-324`：`let referenced: std::collections::HashSet<String> = {`
  - `crates/kvs3-kvcat/src/reconcile.rs:314`：`let map = state.namespaces.read().unwrap();`
  - `crates/kvs3-kvcat/src/reconcile.rs:317`：`for o in st.objs.values() {`
  - `crates/kvs3-kvcat/src/reconcile.rs:319`：`set.insert(o.seg.clone());`
  - `crates/kvs3-kvcat/src/reconcile.rs:342-358`：`for chunk in orphans.chunks(1000) {`
  - `crates/kvs3-kvcat/src/reconcile.rs:332`：`if referenced.contains(&entry.key) || orphans.contains(&entry.key) {`
  - `crates/kvs3-kvcat/src/reconcile.rs:262`：`sweep_segments(state, ns, now_ms, &mut report).await?;`
  - `crates/kvs3-kvcat/src/main.rs:407`：`let _ = reconcile::reconcile_all(&st, real_now_ms(), false).await;`
- **批复官结论**（同意核验员）：机制属实。成本为对象数乘以 LIST 页数：1M 对象、每段 8 行时 125 页，共 1.25×10^8 次迭代；5.5M 时单页持锁估 1.1-1.9 s，已超过引擎 1 s 的 claim 上限。但它需要两个非默认条件同时成立：显式开启 segment，且目录为 durable 才能达到百万级。默认部署每小时每桶只扫一次约 1.6 万个对象，可忽略。因此同意由 high 下调为 medium，并要求列为开启 segment 之前的必修项。耗时为估算。
- **批复官修正**：(1) O(对象数×页数) 只在 segment_max_chunks>=2 时出现。(2) 在默认 temp TTL 下即使开启 segment，目录也只有约 1.6 万对象，仍不成问题。(3) 持的是全局锁。(4) 补充 orphans.contains 的平方级成本。
- **批复官建议的修复**：每页在一次短读锁内对不超过 1000 个 key 调用 seg_ref_count(key)>0，不再构造集合；孤儿按页即删或改用 HashSet；删除前在同一短锁内复核；LIST 为空且 seg_refs 为空时直接返回；为 sweep 增加耗时与扫描量指标。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/reconcile.rs:313`：`let referenced: std::collections::HashSet<String> = {`
  - `crates/kvs3-kvcat/src/reconcile.rs:317`：`for o in st.objs.values() {`
  - `crates/kvs3-kvcat/src/reconcile.rs:319`：`set.insert(o.seg.clone());`
  - `crates/kvs3-kvcat/src/reconcile.rs:332`：`if referenced.contains(&entry.key) || orphans.contains(&entry.key) {`
  - `crates/kvs3-kvcat/src/state.rs:242`：`pub seg_refs: HashMap<String, u32>,`
  - `crates/kvs3-engine/src/config.rs:68`：`segment_max_chunks: 0,`

### OR-10 — 修正后通过（high）

- **核实后的行为**：kvcat 是单进程：一个 axum router 服务全部路由，全部 namespace 在一把 RwLock<HashMap> 里。snap-latest、state-latest.zst、wal/ 段三类持久化对象都用无条件 store.put，全仓唯一的条件写是 epoch 文件，且首次创建时仍无条件。源码中没有 lease、选主或 create-only 写逻辑，engine 的 catalog_url 是单个 String。由此：(a) 第二个 kvcat 以同一 s3_bucket 启动时会加载同一 state（同一 state_id）、各自接受 claim/publish，并以 last-writer-wins 互相覆盖 state-latest 与同名或交叠的 WAL 段，双方都不报错；(b) kvcat 不可达时 engine 的 claim 失败即中止 PUT，publish 进入上限 4096 的重试队列；engine 自带降级（读份额回退 link/fleet_size、写速率回退静态值、600 s 后自动停写），R4 未提；(c) GET：默认 legacy 路径不调用 kvcat，凭本地 presence 直连 S3 继续命中；只有开启 segment（segment_max_chunks>=2 且 rdma.mode=http）时每个 GET job 先同步调 /segmap，失败即整 job FAIL_TRANSIENT，该失败不计入 read breaker，kvcat 主机不可达（无 RST）时每个 job 等 min(job deadline, 5 s) 才失败；(d) kvcat 状态回退后 delta() 对 since>seq 返回空增量和更小的 seq，engine 无条件接受（见 V-ARCH-A3）。RustFS 1.1.0 源码确认 PutObject 支持 If-Match/If-None-Match 并在提交路径判定，epoch CAS 静态看有效，state/WAL fencing 可复用同一机制。
- **子论点**：
  - [CONFIRMED] 单 kvcat 进程用一把 RwLock<HashMap> 持有全部 namespace，一个 axum router 服务全部路由 —— state.rs:1281；main.rs:412-452。
  - [CONFIRMED] state/WAL/snapshot 均为无条件 PUT，全仓只有 epoch 文件使用 If-Match 条件写 —— snapshot.rs:268-275、380-386、610-617 均为 store.put；put_conditional 唯一生产调用点是 state.rs:2350。补充：epoch 文件首次创建时 if_match=None，仍是无条件写（没有 If-None-Match:*）。
  - [CONFIRMED] 两个 kvcat 同时写同一数据桶的 meta 前缀会静默覆盖/回退 seq —— 属无 lease、无 CAS 的直接推论（静态）：两进程加载同一 state（同一 state_id），以 last-writer-wins 覆盖 state-latest 与同名 WAL 段，任何一方都不会报错。模板是单个 systemd unit，默认部署不会自行触发，需人工或编排误起第二实例；实际损坏程度需运行验证。
  - [CONFIRMED] kvcat 宕机期间 claim/publish/report 全停 —— claim 失败且 allow_unclaimed_writes=false（默认）即中止 PUT（put.rs:1523）；publish 进入上限 4096 的重试队列，溢出丢弃。R4 未提引擎已有降级：读份额回退 link/fleet_size、写速率回退静态值、600 s 后自动停写。
  - [CORRECTED] segment GET 的 segmap 失败使整个 job FAIL_TRANSIENT（数据明明在 S3） —— 代码属实（get.rs:1172-1177），但仅在 io.segment_max_chunks>=2 且 rdma.mode=http 时走该路径（get.rs:751-753）；默认 segment_max_chunks=0（config.rs:68），模板未设置。默认部署下 legacy GET 不调用 kvcat，宕机期间仍可凭本地 presence 直连 S3 命中。
  - [CONFIRMED] 文档只在迁移说明里声明单写者，无 HA/SLO 说明 —— docs/migration-r3.md:26；docs/ 与 deploy/ 中检索 HA/lease/standby/failover/单写/高可用 无相关说明。
  - [CONFIRMED] （复核补充）segmap 失败不计入 breaker，kvcat 主机不可达时每个 segment GET job 都要等到超时 —— get.rs:1172-1177 只加 metric 并返回；KvcatClient 默认超时 5000 ms（kvcat_client.rs:11），等待上限为 min(job deadline, 5 s)。R4 低估了这一放大效应。
- **已排查的缓解因素**：查了 6 处可能的缓解。(1) engine 降级：budget.rs:136-139、196-199 与 config.rs:14（CATALOG_DOWN_STOP_WRITE_S=600）存在，缓解读份额与写速率，但不改变 claim/publish 停摆。(2) segment 默认关闭（config.rs:68），模板未设置 segment_max_chunks（grep -rn segment_max_chunks deploy/ 无输出）→ 默认部署不触发 segmap 依赖。(3) kvcat.service 有 Restart=always、RestartSec=5，属快速重启而非 HA。(4) 启动加载失败会重试 12 次后 exit(2)，且 ns_persist_failed 拒绝覆盖加载失败的 ns（snapshot.rs:250-254、363-367），可防单实例空状态覆盖，但防不了双写者。(5) foreign_partition_buckets（main.rs:149-174）只对 meta 桶里其它数据桶的分区告警，不检测同桶第二写者。(6) 租约/选主/多 catalog 端点：不存在（见 absence 证据）。另外 mocks3 不实现 If-Match（OR-41），epoch CAS 在 CI 中没有对 S3 兼容服务端的覆盖。
- **对 R4 的修正**：1) “segment GET 整 job 失败”需加限定：仅在显式开启 segment packing（默认关闭、模板未开）时成立；默认部署下 kvcat 宕机不影响 legacy GET。2) R4 未提 engine 已有的降级逻辑（读份额静态回退、600 s 自动停写）。3) “双活静默回退 seq”是静态推论，默认模板不会自行触发。4) R4 低估 segmap 故障放大：失败不计 breaker，主机不可达时每 job 等待上限 min(deadline, 5 s)。5) R4 建议中的“segmap 失败降级 legacy”不安全（见 better_fix）。行号无漂移。
- **量化复算**：R4 本条无数值。复核补充（均为静态上界）：segment 模式下 kvcat 主机不可达时每个 GET job 的额外等待 ≤ min(job deadline, 5000 ms)，模板 deadline 区间为 300–20000 ms；kvcat 默认写预算 w_avg = 20×7.68e12×1×0.7/(1.25×86400) ≈ 9.96e8 B/s，宕机每秒最多阻塞约 9.96e8/16,777,216 ≈ 59 行（16 MiB 行）冷写；崩溃丢失窗口 = persist_interval_s 30 s，WAL 不可用时 = persist_full_interval_s 300 s。
- **级别判断**：维持 high，但依据要收窄。默认 legacy 部署下 kvcat 宕机只停冷层写入与跨实例新共享，推理走 recompute，不算 high。定为 high 的理由有两条：一是控制面状态没有任何写者 fencing，滚动重启或编排误起双实例这类常见运维操作就会静默覆盖唯一的目录副本（数据丢失风险，plausible operation）；二是开启 segment（R3 主推的降写放大特性）后，冷层读路径对单点 kvcat 强依赖，宕机期间全队冷命中归零且每请求可多等至 5 s。两者都属可用性风险，但不构成 critical（不损坏推理结果、不挂死 EngineCore）。
- **R4 修复建议评估**：insufficient；更优修复：按效率与成熟度优先排序：(1) 读路径去控制面依赖：engine 内置 segmap 本地缓存（kid→seg/off/xxh3/mac/durability），由自身 publish 结果与 delta adds 填充——kvcat 的 add_obj_meta 已在 delta 中携带 seg/seg_off/xxh3/mac（state.rs:501-512），engine 目前直接丢弃——未命中才批量调 /segmap 并回填；segmap 失败只影响未缓存 key 并接入 breaker（连续失败后短路，直接 MISS 而不是每 job 等 5 s）。这同时消掉每 job 一次同步 RTT。注意同内容重发布只更新位置而不发 delta（state.rs:842-864），所以缓存条目读到 404 或校验不符时要回源 /segmap 一次再下结论。(2) 不要照搬“segmap 失败降级 legacy”：segment chunk 没有 legacy 对象，降级后 404 会经 mark_absent_raw_key 上报 absent（get.rs:678），再被按 legacy key 做 HEAD 的 verify（gc.rs:202）“确认”并 tombstone 健康 chunk；若保留降级，必须在“segmap 未知”时抑制 absent 上报。(3) 写者 fencing：meta 桶放 writer-lease 对象，用 If-None-Match:* 创建、If-Match 续租；WAL 段 PUT 带 If-None-Match:*（同一 seq 段只能创建一次）；state-latest 改为写新 key 后 CAS 更新 manifest；丢租约立即停写退出。writer generation 写进 snapshot/delta/heartbeat，engine 见 generation 变化或 seq 回退即强制快照重同步。mocks3 同步补 If-Match/If-None-Match。(4) 可用性：state 分片流式加载，提供尾随 WAL 的只读热备（只服务 snapshot/delta/segmap），engine 的 catalog_url 支持多端点；给出 RTO/RPO 目标并把 kill -9 演练做成门禁。(5) publish 做 group-commit（先落 WAL 段再 ACK，10–50 ms 批窗），把 RPO 从 30 s 降到接近 0，代价是每批一次小对象 PUT。
- **需实测**：(1) 分别在 legacy 与 segment 模式下压测时 kill -9 kvcat：记录冷命中率、TTFT p50/p99、get_seg_map_fail、写丢弃计数与恢复时间。(2) 用 iptables DROP 黑洞 kvcat 主机，测每 job 实际阻塞时长。(3) 对同一 s3_bucket 起第二个 kvcat 并分流部分实例，5 分钟后比对 state-latest 的 seq 与 WAL 段集合、重启后的对象数。(4) 1M/10M 对象下 kvcat 冷启动到可服务的时间。(5) 真实 RustFS 1.1.0 上验证 If-Match/If-None-Match 的 412 行为。
- **核验员证据**：
  - `crates/kvs3-kvcat/src/state.rs:1281-1282`：`pub namespaces: RwLock<HashMap<String, NsState>>, ⏎ pub instances: RwLock<HashMap<String, Instance>>,`
  - `crates/kvs3-kvcat/src/snapshot.rs:381-383`：`.s3_timeout(store.put( ⏎ &state.cfg.kvcat_meta_bucket, ⏎ &state_key(&state.cfg.s3_bucket, ns),`
  - `crates/kvs3-kvcat/src/snapshot.rs:610-612`：`let key = wal_segment_key(&state.cfg.s3_bucket, ns, state_id, first_seq, last_seq); ⏎ let resp = state ⏎ .s3_timeout(store.put(`
  - `crates/kvs3-kvcat/src/state.rs:2350-2352`：`self.s3_timeout(store.put_conditional( ⏎ &self.cfg.kvcat_meta_bucket, ⏎ &self.epoch_key(),`
  - `crates/kvs3-engine/src/get.rs:1173-1175`：`inner.metrics.inc_get_seg_map_fail(); ⏎ for &(idx, _) in &valid { ⏎ outcomes[idx] = FAIL_TRANSIENT;`
  - `crates/kvs3-engine/src/get.rs:751-752`：`fn segment_reads_enabled(inner: &EngineInner) -> bool { ⏎ inner.cfg.io.segment_max_chunks >= 2 && inner.cfg.rdma.resolved_mode == TransportMode::Http`
  - `crates/kvs3-engine/src/config.rs:68`：`segment_max_chunks: 0,`
  - `crates/kvs3-engine/src/put.rs:1523`：`if claim_failed && !inner.cfg.write_policy.allow_unclaimed_writes {`
- **批复官结论**（同意核验员）：逐处核对成立。state-latest 与 WAL 段都是无条件写，没有租约、选主或 create-only 写。两个 kvcat 以同一 s3_bucket 启动时会加载同一 state_id，各自接受 claim/publish，并互相覆盖持久化对象，双方都不报错。segment 模式下读路径还强依赖 /segmap。维持 high 的依据是控制面单点、写者无 fencing，以及启用 segment 后冷读随 kvcat 一起失效。默认 legacy 部署下单次崩溃的影响是中等：systemd 5 s 后拉起，存量冷读凭本地 presence 继续，停掉的是新写入和新共享。
- **批复官修正**：1) “segment GET 整 job 失败”只在 segment_max_chunks≥2 且 rdma.mode=http 时成立；默认关闭，模板未开。2) R4 漏了已有降级：读份额回退 link/fleet_size，写速率回退静态值，600 s 后自动停写。3) 双写覆盖是静态推论，需要误起第二实例才触发。4) R4 低估了放大：segmap 失败不计熔断，kvcat 主机黑洞时每个 GET job 要等 min(deadline, 5 s)。5) R4 建议的“segmap 失败降级 legacy”不能采用：segment chunk 没有 legacy 对象，降级得到 404 后会上报 absent，kvcat 又按 legacy 键 HEAD 得 404 并墓碑健康 chunk。6) epoch 文件首次创建时 if_match 为空，仍是无条件写。
- **批复官建议的修复**：按优先级：(1) 读路径去掉对 kvcat 的同步依赖。引擎缓存 kid→{seg,off,xxh3,mac,durability}，由自身 publish 和 delta adds 填充（kvcat 已在 delta 中下发，lib.rs:2505 目前丢弃），未命中才批量查 /segmap；segmap 失败只影响未缓存键，返回瞬时失败且不得上报 absent，连续失败后短路。这同时省掉每 job 一次 RTT。(2) 写者 fencing：meta 桶放 lease 对象，用 If-None-Match:* 创建、If-Match 续租；WAL 段用 create-only 写；state-latest 改为新键加 manifest CAS；丢租约立即停写。RustFS 1.1.0 的 PutObject 已支持这两种条件头。(3) publish 做 10–50 ms group-commit，先落 WAL 再 ACK，RPO 从 30 s 降到批窗级。(4) 只读热备尾随 WAL，engine 支持多个 catalog 端点，并把 kill -9 与双写者演练设为门禁。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:381-383`：`.s3_timeout(store.put( ⏎ &state.cfg.kvcat_meta_bucket, ⏎ &state_key(&state.cfg.s3_bucket, ns),`
  - `crates/kvs3-kvcat/src/snapshot.rs:610-612`：`let key = wal_segment_key(&state.cfg.s3_bucket, ns, state_id, first_seq, last_seq); ⏎ let resp = state ⏎ .s3_timeout(store.put(`
  - `crates/kvs3-kvcat/src/state.rs:2350-2352`：`self.s3_timeout(store.put_conditional( ⏎ &self.cfg.kvcat_meta_bucket, ⏎ &self.epoch_key(),`
  - `crates/kvs3-engine/src/get.rs:1172-1174`：`if segmap_failed { ⏎ inner.metrics.inc_get_seg_map_fail(); ⏎ for &(idx, _) in &valid {`
  - `crates/kvs3-engine/src/get.rs:1194-1195`：`let Some(entry) = seg_by_kid.get(&kid) else { ⏎ legacy_indices.push(idx);`
  - `crates/kvs3-engine/src/config.rs:313`：`pub catalog_url: String,`

### OR-11 — 修正后通过（high）

- **核实后的行为**：开启 segment 后，engine 把若干等长行拼成一个 seg/{ns}/…/{ts_ms}-{inst}-{job}-{n}.seg 对象，对象头只有行长与行数；每行对应哪个 chunk key、pos、parent、class、mac 只通过 publish 进入 kvcat 的 Obj，并随 state-latest 与 WAL 持久化。kvcat 状态因此成为 segment 索引的唯一副本。reconcile 对 kv/ 对象能凭对象头采纳，对 seg/ 对象只做清扫：凡是当前内存 state 中没有 Present chunk 引用、且 key 内嵌创建时间早于 now-1h 的 segment 一律删除，清扫前不检查 state 是否完整。丢索引的途径至少四种：(1) 普通崩溃丢最近 ≤30 s 的 publish，这些 segment 在创建满 1 h 后的下一次小时 reconcile 被删；(2) 启动时 WAL LIST 失败、段损坏或断档，只告警并以 base state 继续，丢 ≤300 s；(3) kvcat 以空状态或旧状态启动（更换或恢复 meta 桶、state 被降级版本改写、状态文件被删）——启动 reconcile 会立即删除当时 state 未引用且创建超过 1 h 的全部 segment，空状态时即全部历史 segment；(4) publish 队列满被丢弃或迟到超过 1 h 的 segment。丢索引后 engine 侧表现为 segmap 无条目、legacy 404、MISS 重算，没有任何错误级信号。
- **子论点**：
  - [CONFIRMED] segment 对象头只有 kv-seg/kv-ns/kv-writer/kv-row/kv-chunks/kv-durability，没有每 chunk 元数据 —— put.rs:392-398。行等长，因此唯一不可从对象重建的是“第 i 行对应哪个 key”以及 pos/parent/class/mac。
  - [CONFIRMED] 每 chunk 的 seg/seg_off/xxh3/mac 只存在于 kvcat 的 Obj（及其 state/WAL） —— state.rs:148-159；reconcile 采纳时固定写 seg 为空（reconcile.rs:65-67）。
  - [CONFIRMED] reconcile 只从 kv/{ns}/ 采纳对象，seg/ 只做孤儿清扫 —— reconcile.rs:93、34-68、280-396。
  - [CORRECTED] 未被引用的 segment 在 1 小时后被物理删除 —— 宽限按 segment key 内嵌的创建时间 ts_ms 计算（reconcile.rs:290-291、329），不是从状态丢失时刻起算。启动 reconcile 以 discover=true 运行，会 LIST seg/ 发现只有 segment 的 ns（reconcile.rs:435-456）；ns 不在内存 map 时 referenced 为空集（:313-323）。因此 kvcat 一旦以空状态或旧状态启动，未被该状态引用且创建超过 1 h 的 segment 在启动 reconcile 中立即被删（空状态时即全部历史 segment），而不是“1 小时后”。
  - [CONFIRMED] kvcat 非正常退出或 WAL 被忽略会丢 chunk 索引，RPO≈30 s —— 增量 30 s、全量 300 s（kvcat config.rs:111-116）。WAL LIST 失败、段损坏或断档只打 warning 后继续（snapshot.rs:754-761、814-819），启动不失败，也不留任何“WAL 被截断”标记，此时丢失窗口可达 300 s。
  - [CONFIRMED] GET 时 segmap 无条目 → 走 legacy → 404 → 上报 absent —— get.rs:1193-1196、678。对 kvcat 无副作用（key 已不在 state），实际后果是 engine 侧 MISS 与重算。
  - [CONFIRMED] 表现为静默冷缓存丢失，随写入速率放大 —— sweep 没有任何“state 可信”前置条件；reconcile.rs 中没有对加载失败或 WAL 截断状态的引用。
  - [CORRECTED] （范围）问题只在开启 segment packing 后存在 —— R4 未写明：io.segment_max_chunks 默认 0，模板未开启；默认部署不触发。
- **已排查的缓解因素**：(1) 1 h 宽限只保护“PUT 后尚未 publish”的窗口。(2) 加载失败保护：状态文件 GET 或解析失败会重试 12 次后 exit(2)，且拒绝覆盖加载失败的 ns——能防“读坏了当成空”，但状态对象不存在（404）时按无状态处理，WAL 截断也不算失败。(3) segment 默认关闭，模板未开启（grep -rn segment_max_chunks deploy/ 无输出）。(4) 文档 install-deploy.md:324 把回滚后的 segment 交给“1h 孤儿 reconcile”处理，即把该清扫当作设计的一部分，未提状态丢失场景。(5) 没有找到 segment 自描述信息、采纳路径或清扫前置条件（absence 证据）。
- **对 R4 的修正**：1) 需写明仅在开启 segment packing 时触发（默认关闭）。2) “1h 后被清扫”不准确：宽限相对 segment 创建时间；状态整体丢失或回退时，历史 segment 在启动 reconcile 中立即被批量删除，这是比 RPO 窗口严重得多的场景，R4 未识别。3) WAL 被忽略时的丢失窗口是全量周期 300 s 而非 30 s，且启动不失败、无标记。4) “误报 absent”在 kvcat 侧无副作用。5) R4 的最小修复不足（见 fix）。行号无漂移。
- **量化复算**：RPO 复算：persist_interval_s=30、persist_full_interval_s=300（kvcat config.rs:111-116）。以 kvcat 默认写预算 9.96e8 B/s 为上界并假设全部写入走 segment：普通崩溃最多丢 9.96e8×30 ≈ 2.99e10 B ≈ 27.8 GiB，约 1,780 行（16 MiB）或 1,424 行（20 MiB）；WAL 被忽略时 ×10，约 278 GiB、17,800 行。空状态或旧状态启动时上界为全部 segment 数据。以上为估算，实际取决于写入速率与 segment 占比。
- **级别判断**：维持 high。触发需要两个条件：显式开启 segment（非默认）与一次状态丢失或回退；后者属合理运维事件（崩溃、更换或恢复 meta 桶、版本回滚）。后果是有效缓存数据被 kvcat 主动批量物理删除且无告警，属于“plausible operation 下的数据丢失”。因依赖非默认特性且丢的是可重算的缓存，不升 critical；但在计划默认启用 segment 之前必须关闭。
- **R4 修复建议评估**：insufficient；更优修复：R4 的方向正确，但“WAL 失效时不清扫”覆盖不了普通崩溃的 RPO 窗口、空状态启动和 publish 丢失三种情形。建议三层：(1) 立即止血：清扫改为“有证据才删”——只有 kvcat 持有该 segment 的丢弃记录或其全部 chunk 的 tombstone 时才物理删除；其余未引用 segment 只计数并隔离（延长到天级保留并暴露指标）；ns 不在内存 state、或本次启动 WAL 回放被截断时整体跳过清扫。(2) 让 segment 自描述：在对象末尾追加定长索引尾部（magic、版本、行数、每行 key/pos/parent/class/xxh3/mac、CRC），并在对象头写尾部偏移与长度；行偏移不变，GET 热路径零影响，写路径仍是一次 PUT（每 chunk 约 120 B，16 行约 2 KB，相对 256 MiB 可忽略）。reconcile 对未知 segment 发一次后缀 Range GET 即可采纳，与 kv/ 对象的自愈能力对齐。这与 SSTable/Parquet footer、对象存储卷文件可由数据文件重建索引的通行做法一致。(3) 缩小 RPO：publish 走 group-commit，先落 WAL 段再 ACK（10–50 ms 批窗），并把“状态代际 + seq”暴露给 engine 以便回退后重同步。三层都应带故障注入测试：kill -9、清空 meta 桶、WAL 段损坏后 segment 对象数不减少。
- **需实测**：设 io.segment_max_chunks=8 写入若干 segment 后：(a) 在下一次 WAL 周期前 kill -9 kvcat，重启后等待超过 1 h（或把 SEG_GRACE 改小），统计 seg/ 对象数与 seg_deleted；(b) 清空或更换 kvcat_meta_bucket 后启动，观察启动 reconcile 的 seg_deleted 是否等于全部超过 1 h 的 segment 数；(c) 注入 WAL 段 5xx，验证只有 warning 且后续清扫照常执行。
- **核验员证据**：
  - `crates/kvs3-engine/src/put.rs:393-395`：`headers.insert("kv-seg".to_string(), "1".to_string()); ⏎ headers.insert("kv-ns".to_string(), job.ns_id.clone()); ⏎ headers.insert("kv-writer".to_string(), inner.cfg.instance_id.clone());`
  - `crates/kvs3-engine/src/put.rs:396-398`：`headers.insert("kv-row".to_string(), row_bytes.to_string()); ⏎ headers.insert("kv-chunks".to_string(), key_count.to_string()); ⏎ headers.insert("kv-durability".to_string(), durability.clone());`
  - `crates/kvs3-kvcat/src/reconcile.rs:65-67`：`seg: String::new(), ⏎ seg_off: 0, ⏎ mac: String::new(),`
  - `crates/kvs3-kvcat/src/reconcile.rs:290-291`：`const SEG_GRACE_MS: u64 = 3_600_000; ⏎ let cutoff = now_ms.saturating_sub(SEG_GRACE_MS);`
  - `crates/kvs3-kvcat/src/reconcile.rs:316-318`：`if let Some(st) = map.get(ns) { ⏎ for o in st.objs.values() { ⏎ if matches!(o.state, ObjState::Present) && !o.seg.is_empty() {`
  - `crates/kvs3-kvcat/src/reconcile.rs:329`：`if parts.ns != ns || parts.ts_ms >= cutoff {`
  - `crates/kvs3-kvcat/src/reconcile.rs:435`：`// Also discover namespaces that only have packed segment objects.`
  - `crates/kvs3-kvcat/src/main.rs:425`：`let reconciled = reconcile::reconcile_all(&st, real_now_ms(), true).await;`
- **批复官结论**（同意核验员）：chunk→segment 映射只存在于 kvcat 的 Obj、state 与 WAL，对象本身无法重建。清扫只要内存里没有引用、且 segment 创建超过 1 h 就删除，没有任何“state 可信”的前置条件。空状态或旧状态启动时，启动清扫会删掉当时未被引用的全部历史 segment。维持 high，但必须写明门槛：segment 默认关闭，模板未开。它应作为启用 segment 的发布门禁。
- **批复官修正**：1) 仅在启用 segment packing 时触发。2) “1h 后被清扫”不准确：宽限相对创建时间；状态整体丢失或回退时，历史 segment 在启动清扫中立即成批删除，这比 RPO 窗口严重得多。3) WAL LIST 失败或段损坏时，丢失窗口是全量周期 300 s 而非 30 s，且启动不失败、不留标记。4) GET 侧误报 absent 对 kvcat 无副作用（键已不在 state）。5) 新增修复顺序约束：R4 把 OR-03（给 kvcat 加 seg/* Delete）列为 P0，把 OR-11、OR-20 列为 P1。按此顺序会先拆掉目前唯一挡住误删的权限屏障，必须反过来。
- **批复官建议的修复**：(1) 止血：清扫改为“有证据才删”，只有 kvcat 持有该 segment 全部 chunk 的墓碑或丢弃记录才物理删除，其余只计数并隔离保留数天；ns 不在内存、或本次启动 WAL 回放被截断时跳过清扫。(2) 自描述：在 segment 尾部追加定长索引（magic、版本、行数、每行 key/pos/parent/class/xxh3/mac、CRC）。行偏移不变，GET 热路径零开销，写入仍是一次 PUT，每行约 120 B。reconcile 对未知 segment 发一次后缀 Range GET 即可采纳。(3) publish 先落 WAL 再 ACK（group-commit），RPO 降到批窗级。(4) 故障注入门禁：kill -9、清空 meta 桶、WAL 段 5xx 三种情况下 seg/ 对象数不减少。以上完成后再放开 seg/* 的 Delete 权限。
- **批复官证据**：
  - `crates/kvs3-engine/src/put.rs:396-398`：`headers.insert("kv-row".to_string(), row_bytes.to_string()); ⏎ headers.insert("kv-chunks".to_string(), key_count.to_string()); ⏎ headers.insert("kv-durability".to_string(), durability.clone());`
  - `crates/kvs3-kvcat/src/reconcile.rs:65-67`：`seg: String::new(), ⏎ seg_off: 0, ⏎ mac: String::new(),`
  - `crates/kvs3-kvcat/src/reconcile.rs:316-318`：`if let Some(st) = map.get(ns) { ⏎ for o in st.objs.values() { ⏎ if matches!(o.state, ObjState::Present) && !o.seg.is_empty() {`
  - `crates/kvs3-kvcat/src/reconcile.rs:329`：`if parts.ns != ns || parts.ts_ms >= cutoff {`
  - `crates/kvs3-kvcat/src/main.rs:425`：`let reconciled = reconcile::reconcile_all(&st, real_now_ms(), true).await;`
  - `crates/kvs3-kvcat/src/snapshot.rs:814-816`：`let Some(wal) = maybe_wal else { ⏎ eprintln!( ⏎ "kvs3-kvcat warning: WAL segment for ns {ns} missing/corrupt: {}; stopping WAL replay",`

### OR-12 — 修正后通过（high）

- **核实后的行为**：真实注册链路：Python 的 Namespace.to_json 只输出 ns_id 与 fields → engine 的 NsInfo::parse → register_descriptor_for 构造 {ns_id, fmt, bucket, created_by, created_at, fields} → KvcatClient.register 以 {instance, descriptor} 发送 → kvcat 用 serde_json::from_value 转成 Descriptor（无 bucket 字段，未禁止未知字段）→ register() 读取 descriptor.fields.get("bucket")。fields 的全部来源（vLLM FileMapper、kvs3 namespace、engine 的三项改写）都不产生 bucket 键，所以 if let 分支在真实路径上永远不进入，桶不一致的实例得到 200 并正常工作。错配后的连锁：该实例的对象写在自己的桶，kvcat 对其执行的删除、verify HEAD、reconcile LIST 全部指向 kvcat 的桶。模板默认 usage_source=statvfs，kvcat 认为已删除的错桶对象实际永不释放，磁盘使用率不降，淘汰目标 (usage-lw)×total 始终大于 0，GC 持续按全局 LRU 把所有 namespace（含桶正确的模型）的对象墓碑化并删除；最终两个模型的冷缓存都被清空，而错桶数据永久泄漏，直到 ew 触发全局停写。同模型不同桶的两个集群共用一个 kvcat 时还会得到相同 ns_id，互相把对方桶里的对象当成可读，产生持续 404。engine 侧 S3 快照回退键含自己的桶名，与 kvcat 的持久化分区不一致，回退必然 404。
- **子论点**：
  - [CONFIRMED] engine 把 bucket 写在 descriptor 顶层 —— lib.rs:1928-1935。
  - [CONFIRMED] kvcat 把 descriptor 反序列化为没有 bucket 字段的 Descriptor，顶层未知字段被丢弃 —— api.rs:239；ns.rs:74-82 无 deny_unknown_fields（grep 无输出）。
  - [CONFIRMED] register 检查的是 fields.get("bucket")，真实路径的 fields 永不含 bucket，409 永不触发 —— 端到端核对：Python Namespace.build 的 fields 来自真实 vLLM FileMapper.get_run_config()（model_name、tokens_per_hash 等 10 余项）加 kvs3 自己的 8~9 项，均无 bucket；engine 对 fields 的修改只有 none_hash_fp、weights_epoch、kvcat_generation（engine config.rs:489-518）。全仓 "bucket" 字面量检索无其它写入点。
  - [CONFIRMED] 单测用人工构造的 fields.bucket 覆盖了不存在的路径 —— state.rs:3313-3333；api.rs 的 HTTP 流程测试与 e2e harness 都用一致的桶，没有真实 engine→kvcat 的桶不一致用例。
  - [CORRECTED] 部署模板把多个模型的桶指向同一个 kvcat —— 模板本身如此：5 个 RustFSKVTier 模板的 catalog_url 全是 http://10.10.0.10:7070，其中 llama31-8b、qwen3-32b、dsv3 三个桶与 kvcat.toml 的 s3_bucket=kv-llama31-70b 不一致，bucket-init.sh 默认一次建 6 个桶。但 R4 漏了已有的文档约束与离线检查：model-adaptation.md:110-112、207 与 iam/README.md:54-56 明确要求每桶一个 kvcat；kvs3-lint 的 R2-31 检查（lint.py:39-53）能发现“多模型共用 catalog_url”，但只有在同一次 lint 中传入多份配置时才生效，且不读取 kvcat.toml。它们都不是运行期保护。
  - [CONFIRMED] 错配后 GC/持久化/reconcile 作用于错误的桶：他桶孤儿累积、本桶僵尸删除、meta 分区错位、S3 快照回退失效 —— 删除与 verify 一律用 kvcat 自己的桶（state.rs:125-133、gc.rs:760-765）；持久化键含 kvcat 的桶名（snapshot.rs:17-19），engine 回退键用自己的桶名（lib.rs:1774-1777）。R4 低估了连锁后果，见 verified_behavior。
  - [CONFIRMED] 错配时没有任何运行期提示 —— register 返回 200，engine 清 miss_only；kvcat api.rs 中没有其它 bucket 处理。
- **已排查的缓解因素**：(1) 文档：model-adaptation.md:110-112、207 与 iam/README.md:54-56 要求每桶一个 kvcat；deploy/README.md:35 把 catalog_url 列为必改项——存在但不强制。(2) 离线 lint：R2-31 _check_shared_catalog 仅在同一次调用内比较多份配置（--fleet），常规单文件 lint 不触发，也不读 kvcat.toml。(3) 契约测试 tests/contract/test_deploy_contract.py 只断言 kvcat.toml 的 s3_bucket 非空与各模板 catalog_url 以 http:// 开头，不做桶与 kvcat 的交叉校验。(4) kvcat 启动时的 foreign_partition_buckets 只对 meta 桶中其它分区告警。(5) epoch 文件有 bucket 校验（state.rs:2274-2280），但只针对 kvcat 自己的 epoch 文件。(6) 运行期：无。
- **对 R4 的修正**：1) 应补充已有但不足的缓解：文档明确建议每桶一个 kvcat，lint 有 R2-31 离线检查；问题的准确表述是“唯一的运行期校验是死代码，其余只是文档与可选离线检查”。2) 模板问题的准确范围：5 个模板中 3 个桶与 kvcat.toml 不一致，全部共用一个 catalog_url。3) 影响被低估：statvfs 模式下 GC 永不收敛，会连带清空桶配置正确的模型的缓存，不只是“孤儿累积 + 僵尸删除”。4) 即便校验生效，engine 对 409 也只是置 miss_only 并打印一行 stderr（lib.rs:1944-1950），应升级为明确的配置错误。5) R4 建议的第一种改法有兼容性风险（见 better_fix）。行号无漂移。
- **量化复算**：R4 本条无数值。复核补充：错桶实例的泄漏速率等于其写入速率，按模板 static_rate_bytes_s=125,000,000 的上界为 125e6×86400 = 1.08e13 B ≈ 10.8 TB/天/实例（估算，实际取决于写准入）。
- **级别判断**：维持 high。多模型共享一台存储机是模板与 bucket-init 明示的拓扑，按模板原样部署两个模型即触发；后果是静默的存储泄漏加上全部模型冷缓存被持续清空（频繁的缓存失效与容量耗尽），且设计上的唯一运行期防线不可达、其单测在假路径上通过。单模型部署不受影响，也不损坏推理结果，故不到 critical。
- **R4 修复建议评估**：insufficient；更优修复：(1) 不要把 bucket 放进 fields：kvcat 已持久化的 descriptor 与 S3 上的 _ns/<ns>.json 都没有该键，而 diff_fields 把缺失键视为不一致（ns.rs:107-137），升级后全队注册会得到 409 并进入 miss_only；fenced 模式下 ns_id 由 fields 重新计算（engine config.rs:518），加入 bucket 还会改变 ns_id、使现有缓存整体失联。正确做法是给 Descriptor（或 RegisterRequest）增加带 serde(default) 的顶层可选 bucket 字段——engine 现在就在发送，无需改 engine——由 register 校验，不一致返回带明确字段名的 409。(2) 握手一次做全：在 register 请求中携带 bucket、temp_bucket、catalog_meta_bucket、row_bytes 与格式版本，kvcat 响应返回自己的权威配置；engine 把桶不一致当作配置错误（record_config_error + 指标），而不是静默 miss-only。(3) 测试：增加真实 engine→kvcat 的桶不一致集成用例，并把协议结构体加入“未知顶层字段即失败”的测试以防再次漂移。(4) 拓扑：单纯给每个模型起一个 kvcat 会引入资源控制器互不知情的问题（见 V-ARCH-A2）；更稳妥的方向是让一个 kvcat 把 bucket 作为 namespace 的一等属性（按 ns 路由删除、verify、reconcile、持久化分区），保留单一的容量、链路、写预算仲裁；若坚持每桶一个 kvcat，则提供带实例名的 unit 模板、每实例配额，并增加“每个 vLLM 模板都有桶与端口匹配的 kvcat 配置”的契约测试。
- **需实测**：(1) 用真实 kvcat 二进制与 engine 做注册：engine 桶为 B、kvcat s3_bucket 为 A，确认返回 200 且 miss_only=0。(2) 两个桶、一个 kvcat，把 mock 使用率抬到 hw 以上，观察 kvcat 的 delete_objects_total 增长而桶 B 对象数不变、桶 A 对象被持续淘汰。(3) 修复后同一用例应得到 409 与配置错误指标。
- **核验员证据**：
  - `crates/kvs3-engine/src/lib.rs:1929-1931`：`"ns_id": ns.ns_id, ⏎ "fmt": 1, ⏎ "bucket": inner.cfg.bucket,`
  - `crates/kvs3-common/src/ns.rs:75-77`：`pub struct Descriptor { ⏎ pub ns_id: String, ⏎ pub fmt: u32,`
  - `crates/kvs3-kvcat/src/api.rs:239`：`let desc: Descriptor = match serde_json::from_value(req.descriptor) {`
  - `crates/kvs3-kvcat/src/state.rs:2046-2048`：`if let Some(bucket) = descriptor ⏎ .fields ⏎ .get("bucket")`
  - `crates/kvs3-kvcat/src/state.rs:3319`：`json!({"model_fp":"a","tokens_per_hash":128,"bucket":"other"}),`
  - `python/kvs3/namespace.py:82-84`：`fields |= { ⏎ "model_fp": cfg.namespace.model_fp, ⏎ "hash_algo": cfg.namespace.hash_algo,`
  - `vllm-0.35.0:vllm/v1/kv_offload/file_mapper.py:51-53`：`self.fields: dict = { ⏎ "model_name": model_name, ⏎ "tokens_per_hash": tokens_per_hash,`
  - `deploy/kvcat/kvcat.toml:18`：`s3_bucket = "kv-llama31-70b"`
- **批复官结论**（同意核验员）：端到端复现：fields 的全部来源（vLLM FileMapper、namespace.py、引擎改写的 none_hash_fp/weights_epoch/kvcat_generation）都不产生 bucket，所以 409 分支不可达。错桶实例得到 200 并正常写入，而 kvcat 的删除、verify、reconcile 都打到自己的桶。维持 high：多模型共用一台存储机是模板与 bucket-init 明示的拓扑，按模板部署两个模型即触发。单模型不受影响，也不破坏推理结果，故不升 critical。
- **批复官修正**：1) 应补充已有但不足的缓解：文档要求每桶一个 kvcat，lint 的 R2-31 检查只在同一次调用传入多份配置时生效；两者都不是运行期保护。2) 错配模板是 kv-llama31-8b、kv-qwen3-32b、kv-dsv3 三个桶。3) 首轮复核仍低估了速度：默认 auto/session→temp 且 TTL 300 s，错桶模型的对象写入约 5 分钟后就从目录消失，但删除请求打在 kvcat 的桶上，对象本体永不删除，也不会被重新采纳。泄漏从部署当天开始，不必等到越过 hw。按写预算 0.996 GB/s（物理 1.25 倍）估算，上界约 29 h 把 153.6 TB 写到 hw。此后 GC 只能淘汰桶正确的模型，且永不收敛，直到 ew 全局停写。
- **批复官建议的修复**：(1) 给 Descriptor 增加带 serde(default) 的顶层 Option bucket 字段并在 register 校验，不一致返回 409；引擎现在就在发送，无需改线上协议。不要放进 fields：那会改变 ns_id，并使已持久化的 descriptor 全部判为 mismatch。(2) register 请求携带 bucket、temp_bucket、meta 桶、row_bytes 和能力位，响应返回 kvcat 的权威配置；不一致时引擎记 config_error 并拒绝写入，而不是只打一行 stderr 后 miss-only。(3) 增加真实 engine→kvcat 二进制的错桶集成用例，以及“模板桶与 kvcat.toml 一致”的契约测试。(4) 拓扑上优先让单个 kvcat 把 bucket 作为 namespace 的一等属性，保留单点的容量、链路和写预算仲裁；若坚持每桶一个 kvcat，必须同时下发资源配额（见 G-ARCH-09）。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:1929-1931`：`"ns_id": ns.ns_id, ⏎ "fmt": 1, ⏎ "bucket": inner.cfg.bucket,`
  - `crates/kvs3-common/src/ns.rs:75-77`：`pub struct Descriptor { ⏎ pub ns_id: String, ⏎ pub fmt: u32,`
  - `crates/kvs3-kvcat/src/api.rs:239`：`let desc: Descriptor = match serde_json::from_value(req.descriptor) {`
  - `crates/kvs3-kvcat/src/state.rs:2046-2048`：`if let Some(bucket) = descriptor ⏎ .fields ⏎ .get("bucket")`
  - `crates/kvs3-kvcat/src/state.rs:3319`：`json!({"model_fp":"a","tokens_per_hash":128,"bucket":"other"}),`
  - `crates/kvs3-kvcat/src/gc.rs:763-764`：`dur.bucket(&state.cfg).to_string(), ⏎ object_key_for_kid(ns, k),`

### OR-13 — 修正后通过（medium）

- **核实后的行为**：三条路径都由 axum 的 async handler 在 tokio worker 上同步调用。report：取全局 namespaces 写锁，逐个 access key 更新 t_access 与 hits，Present key 先克隆一次 key 构造 old_leaf，仅当该 key 是叶子时才从 leaf_index 删除旧元组并插入新元组（再克隆一次）；随后处理 absent/corrupt/frontier，最后再取 instances 写锁。delta：取全局读锁，从 partition_point 起把日志合并到 HashMap（克隆 key 与 ObjMeta）、排序、再克隆输出，并把全部未过期的 claims 克隆、排序后作为 tentative 返回；超过 delta_resync_max_keys 立即返回 410。retire：取全局写锁，present_keys() 克隆全部 key，tombstone_batch 对每个 key 执行 apply_tombstone 并把 key 克隆进 removed，再把 removed 整体克隆进 delta 日志，之后才释放锁。
- **子论点**：
  - [CORRECTED] report：写锁内每个 key 2 次 String 分配 + leaf_index remove/insert —— 每个 Present key 无条件 1 次克隆（state.rs:1925）；第 2 次克隆与 BTreeSet remove/insert 只对叶子（无子块）发生（1944-1948）。前缀链中被读取的 chunk 绝大多数不是叶子
  - [CORRECTED] 上报量为 1Hz×16384 keys/引擎（上限） —— 上限存在（lib.rs:157），但 access 只在成功 GET 后入队（get.rs:747、436），16-20MiB 行下全舰队不超过 11.5GB/s÷行大小，约 550-700 key/s，与实例数无关；要达到 16384/实例需行大小不超过约 44KB（16 实例）
  - [CONFIRMED] delta：每次轮询在读锁内合并/克隆/排序，引擎落后时为 O(entries+K logK) —— 有界：日志不超过 8000 条，合并键数不超过 100000（超限返回 410）；稳态 since==seq 时只遍历 claims
  - [CONFIRMED] retire：写锁内约 1M 次克隆 + 3 份 key 列表，在 tokio worker 上同步执行 —— 且被低估：还包含 N 次 apply_tombstone（每 key 约 7-8 次分配与约 5 次 BTree 操作）
  - [CORRECTED] 上述开销发生在 namespace 锁内 —— 是全部 ns 共用的全局锁（state.rs:1281）
- **已排查的缓解因素**：查找：report 是否只在跨冷却窗口时才重排（否）；访问量上限（有，16384/次，超出计数丢弃）；delta 的二分起点与键数上限（有，state.rs:1738、1741-1760）；retire 的分批或后台化（无；runbook 第 27 行承认持锁并建议分批 retire，但接口只有整 ns 一种粒度）；spawn_blocking（无）；每 ns 独立锁（无）。结论：report 与 delta 在本工作负载下成本有界且很小；retire 没有任何缓解。
- **对 R4 的修正**：(1) report 的量级被高估：按 16-20MiB 行，全舰队访问上报不超过约 700 key/s，写锁内约 0.2-0.6ms/s，R4 原始报告中「10 实例约 32 万次分配/s」在此负载下不可达；第二次分配与 BTree 重排只对叶子发生；(2) delta 成本受 8000 条日志与 100000 键上限约束，最坏约 10-30ms/次（估算）；(3) retire 被低估：是 O(N) 的全局写锁，1M 约 1.5-5s、5.5M 约 8-28s（估算），期间所有 ns 的全部接口停顿；(4) 锁为全局锁；(5) R4 引文行号无漂移（report_loop 起于 lib.rs:2822）。
- **量化复算**：report：每 key 1 次分配与释放加 2-3 次哈希查找（约 0.3-0.4µs），叶子另加 1 次分配与 BTreeSet remove/insert（约 1µs）。实际量不超过 11.5e9÷18.9e6，约 608 key/s（16MiB 行为 685，20MiB 行为 548），与 16 或 100 实例无关，写锁占用约 0.2-0.6ms/s。只有达到上限 16384×实例数（16 实例约 26 万/s，100 实例约 164 万/s）时才是 16 实例 0.1-0.4s/s、100 实例超过 0.7s/s 的量级，这需要约 44KB 以下的小行，或出现在故障积压后的首次上报（单次 16384 key 约 6-25ms）。delta：稳态每次 O(活跃 claims)（十到数百条）；落后 8000 条时约 1.6 万次 ObjMeta 克隆（每个约 6 个串，约 10 万次分配）加 8000 键排序，约 10-20ms 读锁；1M-key retire 之后每次落后轮询先做 10 万次键克隆（约 15-30ms）再返回 410。retire：每 key 为 present_keys 克隆 1 次、apply_tombstone 约 7-8 次分配加约 5 次 BTree 操作加约 6 次哈希查找、removed 克隆 2 次；开发者自测 0.51µs/墓碑（100k 合成数据，dev-docs/R3_PROFILE_2026-12-23.md 第 64 行）给出下界约 0.8s/1M，真实 67B key、parent 链与 cache miss 下估 1.5-5µs/key，即 1M 为 1.5-5s、5.5M 为 8-28s、10M 为 15-50s 的全局写锁；额外内存为 3 份 key 列表，约 3×104MB/1M，其中 1 份留在 delta 日志中直到被 8000 条新 delta 挤出。
- **级别判断**：report 与 delta 在给定工作负载下是毫秒级、有界的小开销（low）；retire 是 runbook 的 RB-3 列出的常规容量操作，在 1M 对象以上造成秒级到数十秒的全局写锁停顿（单看达到 high），但由管理员显式触发、频率低。合并项综合维持 medium，建议规划时把 retire 单独提级处理。
- **R4 修复建议评估**：adequate；更优修复：R4 的三条建议方向可行，建议调整优先级与做法：(1) retire 优先，并做成 O(1)：写锁内只把 ns 标记为 retired 且禁写，把旧 NsState 整体换出到后台清理队列，发一条 reset 标记（引擎走 410 重载空快照，而不是 100 万条 remove），物理删除由后台按批（如 2000 key/批，批间释放锁）推进；(2) report：仅叶子才克隆，同一毫秒内的重复访问跳过，用借用比较避免每 key 分配；中期用时钟或采样近似 LRU 取代带 String 的 leaf_index；(3) delta：稳态返回缓存的空响应，落后合并时直接借用日志项序列化以去掉两次 ObjMeta 克隆，tentative 仅在变化时下发；按 (ns,since) 缓存的收益有限，可不做；(4) 根因治理：每 ns 独立锁，重段移入 spawn_blocking（见 V-EFF-1-A2）。
- **需实测**：(a) 对 1M/5.5M 的真实熵 ns 调用 POST /v1/admin/ns/{ns}/retire，记录接口耗时以及同时段另一个 ns 的 heartbeat/claim/segmap 最大时延；(b) 以 700 与 16384 key/次的 report 压测，记录 report 处理耗时分布；(c) 让一个引擎落后 8000 条 delta 后轮询，记录 delta handler 耗时。
- **核验员证据**：
  - `crates/kvs3-kvcat/src/state.rs:1909-1992`：`let mut map = self.namespaces.write().unwrap();`
  - `crates/kvs3-kvcat/src/state.rs:1925`：`old_leaf = Some((o.class.order(), o.t_access, key.clone()));`
  - `crates/kvs3-kvcat/src/state.rs:1943-1949`：`if st.child_count.get(key).copied().unwrap_or(0) == 0 {`
  - `crates/kvs3-engine/src/lib.rs:157`：`pub(crate) const REPORT_ACCESS_CAP: usize = 16_384;`
  - `crates/kvs3-engine/src/get.rs:747`：`inner.queue_access_raw(key);`
  - `crates/kvs3-kvcat/src/api.rs:227`：`Json(st.state.report(&ns, &req, real_now_ms())).into_response()`
  - `crates/kvs3-kvcat/src/state.rs:1725`：`let map = self.namespaces.read().unwrap();`
  - `crates/kvs3-kvcat/src/state.rs:1761`：`final_state.insert(a.key.clone(), Some(a.clone()));`
- **批复官结论**（同意核验员）：三条路径都存在，但权重差别很大。report 按 16-20 MiB 行全舰队不超过约 550-700 键/s，写锁占用不到 1 ms/s；delta 受 8000 条日志与 10 万键双重约束，最坏约 10-30 ms；两者都是 low。真正的问题是 retire：全局写锁内 O(N)，开发者自测 0.51 µs/墓碑给出 1M 键约 0.5-0.8 s 的下界，真实键估 1.5-5 s，5.5M 为 8-28 s（估算）。它由管理员显式触发且频率低，合并后维持 medium。
- **批复官修正**：(1) R4 高估了 report：16384 键/s 的上限在本工作负载下不可达。(2) R4 低估了 retire：除 3 份键列表外，还有每键多次分配与多次 BTree 操作。(3) 锁是全局锁，会停住所有 ns 的接口。(4) 默认 temp TTL 下目录约 1.6 万对象，retire 只需几十毫秒；秒级停顿需要 durable 的大目录。
- **批复官建议的修复**：retire 单独提前处理并做成 O(1)：锁内只标记 ns 为 retired、禁写，把旧 NsState 整体换出，发一个 reset 标记让引擎走 410 重载；物理删除由后台按每批约 2000 键推进，批间释放锁。report 只对叶子克隆，用借用比较避免逐键分配。delta 合并时直接借用日志项序列化。不建议投入按 (ns,since) 缓存 delta，收益很小。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/state.rs:1925`：`old_leaf = Some((o.class.order(), o.t_access, key.clone()));`
  - `crates/kvs3-kvcat/src/state.rs:1944`：`if st.child_count.get(key).copied().unwrap_or(0) == 0 {`
  - `crates/kvs3-engine/src/get.rs:747`：`inner.queue_access_raw(key);`
  - `crates/kvs3-kvcat/src/state.rs:1734`：`let max_keys = self.cfg.delta_resync_max_keys;`
  - `crates/kvs3-kvcat/src/state.rs:2468`：`let keys = st.present_keys();`
  - `crates/kvs3-kvcat/src/state.rs:2469`：`let n = st.tombstone_batch(&keys, now_ms).len() as u64;`

### OR-14 — 修正后通过（medium）

- **核实后的行为**：run_get_job（get.rs:1446-1449）在 segment_reads_enabled（segment_max_chunks>=2 且 transport=http）时走 run_get_job_segment：先为全部键格式化 kid String（1136-1147），再 clone 成 kids_req（1155）并 await kvcat.segmap（1160），等待上限为 job 剩余 deadline 与 KvcatClient 默认 5000 ms 超时中的较小者；失败或超时则所有有效键置 FAIL_TRANSIENT 直接返回（1172-1178），不尝试 legacy 对象、不更新读熔断器。此后才做 cooldown 检查（1199）、slot 检查与 prefetch 查找（1219-1223）。KvcatClient::segmap 再 keys.to_vec() 并做 JSON 往返；kvcat 的 segmap（state.rs:1807-1828）在全局 namespaces 读锁下逐键克隆 key/seg/xxh3/mac 并生成 durability 字符串。
- **子论点**：
  - [CONFIRMED] segmap 在任何本地检查之前调用，位于 GET 关键路径 —— get.rs:1153-1160 先于 cooldown（1199）与 prefetch（1219-1223）。
  - [CORRECTED] 即使 prefetch 命中或 cooldown 快失败也先付 RTT —— cooldown 成立；prefetch 命中对有 seg 映射的键实际不可达：prefetch_one 只按 legacy 对象键 GET（get.rs:211、246），segment 行没有 legacy 对象，必然 404。
  - [CONFIRMED] segmap 失败整 job FAIL_TRANSIENT —— get.rs:1172-1178；补充：无 legacy 回退、不计入读熔断器，等待上限为 min(job 剩余 deadline, KvcatClient 默认 5000 ms)。
  - [CONFIRMED] keys.to_vec() + kvcat 侧逐 key 5 字段 clone —— kvcat_client.rs:297-299；state.rs:1816-1822。引擎侧每键 kid String 实为 3 份（get.rs:1142、1155、kvcat_client.rs:298）。
  - [CONFIRMED] 开启 segment 时 kvcat QPS 随 GET job 线性放大 —— 每个 GET job 恰好一次 segmap。
  - [CONFIRMED] 适用范围：仅在开启 segment 时生效（R4 已写明“开启 segment 时”） —— segment 默认关闭（config.rs:68），deploy 模板未启用，属 opt-in。
- **已排查的缓解因素**：(1) 默认是否开启：否，IoCfg 默认 segment_max_chunks=0（config.rs:68），deploy/ 模板无 segment_* 配置。(2) 是否有本地 seg 位置缓存：delta.adds 是带 seg/seg_off 的 ObjMeta（proto.rs:46-56），但 apply_delta_to_presence（lib.rs:2503-2514）只取 key，引擎不保存位置信息，无缓存。(3) segmap 失败是否回退 legacy：否，docs/architecture.md:157 明示 there is no legacy fallback。(4) segmap 是否有独立短超时或熔断：否。(5) prefetch 命中分支是否可达：prefetch_one 只请求 legacy 键，对 segment 行必然 404，get.rs:1225-1248 的 Ready 分支对有 seg 映射的键不可达。
- **对 R4 的修正**：1) “prefetch 命中也先付 RTT”实际不可达：prefetch 只取 legacy 键（get.rs:211/246），segment 键必 404。2) kid String 实为 3 份拷贝（get.rs:1142、1155、kvcat_client.rs:298），不是 2 份。3) R4 未强调：segmap 失败不回退、不进熔断器，等待可长达 min(job deadline, 5 s)；kvcat segmap 取的是全局 namespaces 读锁（state.rs:1808）。4) 适用范围需注明默认关闭（config.rs:68）。行号核对无误。
- **量化复算**：每个 GET job 多 1 次 kvcat HTTP 往返（同机房估 0.2-1 ms，另加 kvcat 读锁排队，无实测）。相对数据时间（20 MiB 行在线速 11.5 GB/s 下约 1.8 ms/行）：单行 job +11%~55%，32 行 job（约 58 ms）+0.3%~1.7%。1024 键 job：请求体约 1024×70 B≈72 KB，响应约 1024×约 250 B≈256 KB JSON；引擎侧每键约 8 次 String 分配（kid×3、seg、xxh3、mac、durability、key）≈8,000 次≈0.4 ms（按 50 ns/次估算）。kvcat 侧请求数=GET job 速率。
- **级别判断**：功能默认关闭、模板未启用；开启后每 job 增加一次同步 RPC，更重要的是把 kvcat 变成所有读请求的硬依赖（legacy 模式读路径不依赖 kvcat）。影响有界但涉及可用性，维持 medium；若计划默认启用 segment，应按 high 对待。
- **R4 修复建议评估**：insufficient；更优修复：R4 的第一步（把 cooldown/prefetch 提前）几乎没有收益：cooldown 键极少，prefetch 命中不可达。应把同步 RPC 移出 GET 关键路径：① 引擎维护本地 seg 位置索引：delta.adds 已携带 seg/seg_off/xxh3/mac，应用增量时写入 HashMap<PresKey, SegLoc>；快照覆盖的存量键由二进制快照附带紧凑位置表，或在 lookup 阶段（Python 首次批量 presence 查询时）异步批量 segmap 预热，使 submit_load 到达时已在本地；② GET 路径仅对本地缺失的键做带短超时（如 50-100 ms）的 segmap 兜底，失败时降级为逐键 legacy GET（404 记 transient、不标 absent），而不是整 job 失败；③ segmap 失败计入独立熔断与指标，SegMapRequest 改借用 &[String] 去掉 to_vec；④ 对 16-20 MiB 行重新评估 segment 的净收益：单行请求的固定开销只有微秒级，而 segment 带来单流串行、事后校验和 kvcat 依赖，建议只在 row_bytes 低于阈值（如 <4 MiB）时启用。
- **需实测**：segment 模式下对 kvcat /segmap 注入 0/50/200/1000 ms 延迟与连接拒绝，记录 GET job 完成时间分布、get_seg_map_fail 与请求侧 TTFT；对比 segment 关闭时 kvcat 宕机下的 GET 成功率（预期 legacy 不受影响、segment 全部 FAIL_TRANSIENT）。
- **核验员证据**：
  - `crates/kvs3-engine/src/get.rs:1160`：`match tokio::time::timeout(wait, kvcat.segmap(&ns_id, &kids_req)).await {`
  - `crates/kvs3-engine/src/get.rs:1199`：`if inner.presence.read().unwrap().in_cooldown_raw(key, now_ms) {`
  - `crates/kvs3-engine/src/get.rs:1175`：`outcomes[idx] = FAIL_TRANSIENT;`
  - `crates/kvs3-engine/src/kvcat_client.rs:298`：`keys: keys.to_vec(),`
  - `crates/kvs3-kvcat/src/state.rs:1818`：`seg: o.seg.clone(),`
  - `crates/kvs3-engine/src/config.rs:68`：`segment_max_chunks: 0,`
  - `crates/kvs3-engine/src/get.rs:211`：`let obj_key: &str = match object_key_from_offload_into(&ns_id, &key, &mut obj_buf) {`
- **批复官结论**（同意核验员）：segmap 先于一切本地检查执行。等待上限是作业剩余截止期与 KvcatClient 默认 5000 ms 中的较小者。失败时整个作业返回 FAIL_TRANSIENT，不计入读熔断器。RTT 本身有界，更重要的是它把 kvcat 变成所有 segment 读的硬依赖，而 legacy 读不依赖 kvcat。功能默认关闭，模板也未启用，故 medium。若计划默认启用 segment，应按 high 处理。
- **批复官修正**：1) “prefetch 命中也先付 RTT”基本不可达：prefetch 只取 legacy 键，有 seg 映射的行通常没有 legacy 对象，只有遗留的孤儿 legacy 对象例外。2) 引擎侧每键 kid String 有 3 份（get.rs:1142、1155、kvcat_client.rs:298）。3) 失败不回退、不进熔断器，R4 未强调。4) 须注明默认关闭。
- **批复官建议的修复**：① 引擎在应用 delta.adds 时写入本地 seg 位置索引，快照附带紧凑位置表，GET 路径不再同步 RPC；② 只对本地缺失的键做 50–100 ms 短超时的 segmap 兜底，失败时降级为逐键 legacy GET，不让整个作业失败；③ segmap 失败单独计入熔断与指标；④ 请求体借用 &[String]；⑤ 16–20 MiB 行默认不启用 segment，仅在 row_bytes 低于阈值（如 4 MiB）时启用。
- **批复官证据**：
  - `crates/kvs3-engine/src/get.rs:1160`：`match tokio::time::timeout(wait, kvcat.segmap(&ns_id, &kids_req)).await {`
  - `crates/kvs3-engine/src/get.rs:1175`：`outcomes[idx] = FAIL_TRANSIENT;`
  - `crates/kvs3-engine/src/get.rs:1199`：`if inner.presence.read().unwrap().in_cooldown_raw(key, now_ms) {`
  - `crates/kvs3-engine/src/get.rs:211`：`let obj_key: &str = match object_key_from_offload_into(&ns_id, &key, &mut obj_buf) {`
  - `crates/kvs3-engine/src/lib.rs:2504-2505`：`for a in &d.adds { ⏎ p.apply_add(&a.key, d.seq);`
  - `crates/kvs3-engine/src/config.rs:68`：`segment_max_chunks: 0,`

### OR-15 — 修正后通过（medium → low）

- **核实后的行为**：submit_prefetch_batch（lib.rs:3586-3630）在 Python 线程上取 prefetch 全局锁，为每个键预留 InFlight 条目后 spawn prefetch_one；prefetch_one 不经过 budget 循环、不取 get_sem、不检查读熔断器，直接分配 vec![0u8; row_bytes] 并对 legacy 对象键发 get_into_rdma(..., None)，成功后把整行 Vec 放入缓存（TTL 10 s）。正常 GET 在拿到 budget 与 get_sem 之后查询 take_ready：Ready 则 dst.copy_from_slice 整行拷贝并只计 prefetch_hit/get_bytes；InFlight 不等待，直接再发一次真实 GET（get.rs:440）。条目数由 make_room 约束：entries>=64 或 (entries+1)×row_bytes>256 MiB 时拒绝或淘汰 Ready 项；clear_req 与 TTL 清理只改 map，不取消已 spawn 的任务。
- **子论点**：
  - [CONFIRMED] prefetch 直接 S3 GET 到 vec![0u8; row_bytes]，不计 inflight_read_bytes、不取 get_sem、不检查 budget —— prefetch_one（get.rs:143-301）全函数无 budget/get_sem 代码。
  - [CORRECTED] 上限仅 PrefetchCache 64 项/256MiB —— 条数上限=min(64, floor(256 MiB/row_bytes))：20 MiB 行为 12 条、16 MiB 行为 16 条；且上限只约束 map 条目，clear_req/TTL 删除条目后已 spawn 的任务不被取消。
  - [CONFIRMED] 叠加在 max_inflight_reads=32 之上 —— 生产行大小下为 +12~16 路并发（+37.5%~50%）。
  - [CONFIRMED] 命中路径再 memcpy 且不计 zero_copy —— get.rs:425、433-434；segment 路径 1234。
  - [CONFIRMED] 读准入 ETA 低估 —— policies.py:84 只取 inflight_read_bytes；低估上限=256 MiB÷b_share，fleet_size=8 时 ≤0.19 s。
  - [CORRECTED] 适用范围：R4 未注明该路径需显式开启 prefetch —— prefetch_window 默认 0（python/kvs3/config.py:212），_maybe_prefetch 直接返回；模板未启用。
- **已排查的缓解因素**：(1) 默认是否启用：否，prefetch_window 默认 0，_maybe_prefetch 在 window<=0 时直接返回（vllm_tier.py:402-404），deploy/ 模板未设置。(2) 是否计入 inflight_read_bytes 或取 get_sem：否。(3) 是否受熔断器约束：引擎侧不检查，但 Python 只有在 read_ready()（含熔断器）为真并判定 HIT 后才提交，间接受限。(4) 条目上限是否约束在途任务：否（lib.rs:711-713、694-698）。(5) 命中是否计 zero_copy：否，文档已如实说明（docs/architecture.md:68-69）。
- **对 R4 的修正**：1) 上限表述：生产行大小（16-20 MiB）下并发上限是 12-16 而非 64；且上限只约束缓存条目，不约束已 spawn 的任务（clear_req/TTL 之后任务继续占用缓冲与连接直到完成或 get_timeout）。2) R4 建议的“命中移交数据避免二次拷贝”不可行：lookup 阶段尚无 slot，scratch 缓冲无法变成 slot。3) 需注明默认关闭。行号核对无误。
- **量化复算**：有效条数上限=min(64, floor(256 MiB/row_bytes))：20 MiB 行→12 条（240 MiB），16 MiB 行→16 条（256 MiB），1.8 MiB 测试行→64 条（115 MiB）。即生产行大小下最多 +12~16 路不受预算约束的并发 GET，相对 max_inflight_reads=32 为 +37.5%~50%；R4 的“64 路”只在行 ≤4 MiB 时成立。ETA 低估上限=256 MiB÷b_share：b_share=11.5 GB/s÷8=1.44 GB/s 时 ≤0.19 s。命中路径额外一次 20 MiB memcpy（估 2-4 ms）及 scratch 缓冲首次触页 5,120 次（20 MiB÷4 KiB，无 THP）。
- **级别判断**：绕过预算与 scratch 二次拷贝属实，但量级有界（≤256 MiB、生产行大小下 ≤12-16 路）且功能默认关闭，维持 medium。更大的问题是该功能在 vLLM 0.35.0 流程下基本产生不了有效命中（见 V-EFF-2-A04）。
- **R4 修复建议评估**：insufficient；更优修复：仅把 prefetch 计入 budget 不能让它变得有用。建议：① 保持默认关闭并标注为实验特性，或直接移除 W8；② 若保留，改为在途合并：真实 GET 遇到同键 InFlight 时在 deadline 内等待该任务结果而不是再发一次 GET；③ prefetch 任务走 get_sem.try_acquire 并计入 inflight_read_bytes 的低优先级通道，拿不到许可就放弃；④ clear_req 或过期时用 AbortHandle 取消在途任务；⑤ segment 模式下禁用或改走位置索引；⑥ 只有上层确实存在“先 lookup、隔若干 step 才 load”的窗口时才值得预取，而 vLLM 0.35.0 没有这个窗口。
- **需实测**：开启 prefetch_window=8 跑 2048 键全命中请求：对比 S3 侧 GET 请求数与字节数和引擎 bytes_get（验证重复下载比例）、prefetch_hits/prefetch_requests、引擎 RSS 峰值与并发连接数，并与 window=0 对比 TTFT。
- **核验员证据**：
  - `crates/kvs3-engine/src/get.rs:242`：`let mut buf = vec![0u8; row_bytes];`
  - `crates/kvs3-engine/src/get.rs:246`：`s3.get_into_rdma(&inner.cfg.bucket, obj_key, &spec, &mut buf, None),`
  - `crates/kvs3-engine/src/lib.rs:727`：`let too_big = self.used_bytes().saturating_add(bytes) > PREFETCH_MAX_BYTES;`
  - `crates/kvs3-engine/src/lib.rs:164`：`pub(crate) const PREFETCH_MAX_ENTRIES: usize = 64;`
  - `crates/kvs3-engine/src/lib.rs:712`：`self.entries.retain(|_, e| e.req_id != req_id);`
  - `crates/kvs3-engine/src/get.rs:425`：`dst.copy_from_slice(&data);`
  - `python/kvs3/config.py:212`：`prefetch_window: int = 0`
  - `python/kvs3/policies.py:84`：`q = float(self.engine.inflight_read_bytes())`
- **批复官结论**（不同意核验员）：绕过预算、scratch 缓冲和命中时二次拷贝都已核实。但影响有硬上限：16–20 MiB 行只有 12–16 路、不超过 256 MiB。功能默认关闭，没有任何模板启用。按 G-EFFD-10 的时序分析，它本来就几乎没有命中，正确处置是不启用或移除，而不是围绕它调优。我与 verifier 的分歧只在严重度（medium→low），事实部分一致。
- **批复官修正**：1) 生产行大小下并发上限是 12–16，不是 64；64 只在行 ≤4 MiB 时成立。2) 上限只约束缓存条目，不约束已 spawn 的任务。3) R4 建议的“命中移交数据避免二次拷贝”不可行：vLLM 在 lookup 返回 HIT 之后才分配槽位。4) 须注明默认关闭。
- **批复官建议的修复**：首选移除 W8，或标注为实验特性。若保留：真实 GET 遇到同键 InFlight 时在截止期内等待并接管结果；prefetch 经 get_sem.try_acquire 取许可并计入 inflight_read_bytes，拿不到就放弃；clear_req 与过期时用 AbortHandle 取消任务；segment 模式下禁用。
- **批复官证据**：
  - `crates/kvs3-engine/src/get.rs:246`：`s3.get_into_rdma(&inner.cfg.bucket, obj_key, &spec, &mut buf, None),`
  - `crates/kvs3-engine/src/lib.rs:727`：`let too_big = self.used_bytes().saturating_add(bytes) > PREFETCH_MAX_BYTES;`
  - `crates/kvs3-engine/src/lib.rs:712`：`self.entries.retain(|_, e| e.req_id != req_id);`
  - `python/kvs3/config.py:212`：`prefetch_window: int = 0`
  - （不存在性）`deploy/`：grep -rn "segment_max_chunks\\|prefetch_window\\|temp_bucket\\|allow_unclaimed_writes\\|claim_mode" deploy/ → 无输出（exit=1）

### OR-16 — 修正后通过（medium → low）

- **核实后的行为**：gc_tick 由独立任务驱动：空闲时 5s 一次，上一轮有 backlog、purge 或删除错误则 500ms 后再跑。每个 tick 依次为：读锁汇总计数；写锁更新 write_enabled；写锁做 temp TTL 墓碑化；需要淘汰时在写锁内循环，每淘汰一条都遍历全部 ns 取 leaf_index 最小元素以选出全局最优，再 apply_tombstone；写锁追加 delta；写锁内对全部 claims 与 frontier 做 retain；读锁统计 due backlog（遍历各 ns 的 durable_due_index、temp_due_index 的已到期前缀及 gc_retry_due）；写锁挑选至多 gc_max_purges_per_tick 条；锁外并发 DeleteObjects；写锁 purge。
- **子论点**：
  - [CORRECTED] 有 backlog 时每 500ms 遍历全部 due/retry 索引计数（读锁下） —— 遍历在遇到第一个未到期条目时 break（gc.rs:581-583、587-589、593-595），只覆盖已到期前缀，成本为 O(backlog) 而非 O(全部墓碑)；确在全局读锁内；节拍是 tick 结束后再等 500ms
  - [CORRECTED] 淘汰每条 tombstone 对 M 个 ns 各做 leaf_index.first() + key 元组 clone —— 每个 ns 各取一次最小元素属实；克隆只在出现更优候选时发生（510-512），每条 1 到 M 次；在全局写锁内，每 tick 至多 gc_max_tombstones_per_tick=2000 条
  - [CONFIRMED] 1M 条到期墓碑按 2000/tick 排空约 250s，期间持续扫描 —— 500 个 tick×0.5s=250s 是下界（未计每个 tick 的 DeleteObjects 往返）
- **已排查的缓解因素**：查找：backlog 是否有 O(1) 计数（无；已有 tomb_count，但不区分是否到期）；扫描是否提前终止（有，遇未到期即 break）；淘汰是否限量（有，2000/tick）；S3 删除是否在锁外（是）；稳态是否会累积 backlog（否：淘汰与 purge 同速，宽限 60s 内的墓碑不计入）。结论：大 backlog 只出现在整 ns 的 retire、大批量过期或删除持续失败之后。
- **对 R4 的修正**：(1) 扫描范围是已到期前缀（即 backlog 本身），不是全部 due 索引；(2) 元组克隆不是每个 ns 一次，而是仅在更优时；M 为 namespace 数，通常为个位数，该项可忽略；(3) 250s 是下界；(4) R4 未计同一 tick 内另一处更大的全表操作：写锁下对全部 frontier 与 claims 的 retain（见 V-EFF-1-A3）；(5) R4 引文行号无漂移。
- **量化复算**：backlog 扫描：每 tick B 步（B 为当前到期墓碑数），BTreeSet<(u64,String)> 顺序遍历约 5-15ns/步。初始 backlog 1M：500 个 tick，总步数 = 500×1M − 2000×(499×500÷2) = 2.5×10^8，约 2.5s CPU 分摊在至少 250s 内（占空约 1%），单次持读锁不超过约 10ms。初始 5.5M：2750 个 tick（至少 23min，计入删除往返约 37-69min），单次持锁不超过 30-80ms。初始 10M：5000 个 tick（至少 42min），总步数 2.5×10^10，约 250s CPU，单次持读锁不超过 50-150ms，约每 0.5-1.5s 一次。淘汰：每 tick 不超过 2000×(M 次 first() 加一次约 3µs 的 apply_tombstone)，约 6-10ms 写锁（M 不超过 5 时）。实例数只影响持锁期间被阻塞的请求数。以上耗时为估算。
- **级别判断**：机制属实但影响有界：稳态没有 backlog；仅在整 ns 的 retire 或删除长期失败之后出现，1M 规模约 1% 占空，10M 规模约 10% 占空且单次读锁 50-150ms。属于边缘场景下的中等低效，维持 medium（偏低），修复成本极小。
- **R4 修复建议评估**：adequate；更优修复：按 R4 建议即可，细化：has_backlog 只需判断各 due 索引的 first() 是否到期（O(1)）；gauge 用带上限的计数（数到 gc_max_purges_per_tick+1 即停）或每 30-60s 采样一次精确值，并额外导出已有的 tomb_count；淘汰候选在 M 小时保持线性比较，但只对最终的 best 克隆一次，M 大时再引入按 ns 的堆；把同一 tick 内对 claims 与 frontier 的全表 retain 改为按到期索引增量清理或降频。
- **需实测**：retire 一个 1M/5.5M 对象的 ns 后，记录每个 gc_tick 的总耗时与 backlog 统计段的耗时、kvs3_kvcat_gc_due_backlog 的下降曲线，以及同时段其他 ns 的接口 p99。
- **核验员证据**：
  - `crates/kvs3-kvcat/src/gc.rs:577`：`let map = state.namespaces.read().unwrap();`
  - `crates/kvs3-kvcat/src/gc.rs:580`：`for (at_ms, _) in st.durable_due_index.iter() {`
  - `crates/kvs3-kvcat/src/gc.rs:581-583`：`if *at_ms > threshold {`
  - `crates/kvs3-kvcat/src/main.rs:187`：`const GC_BACKLOG_INTERVAL: Duration = Duration::from_millis(500);`
  - `crates/kvs3-kvcat/src/main.rs:214-215`：`report.due_backlog > 0 || report.purged > 0 || report.delete_errors > 0;`
  - `crates/kvs3-kvcat/src/config.rs:99-101`：`fn d_gc_max_purges_per_tick() -> usize {`
  - `crates/kvs3-kvcat/src/gc.rs:498`：`let mut map = state.namespaces.write().unwrap();`
  - `crates/kvs3-kvcat/src/gc.rs:501`：`for (ns, st) in map.iter() {`
- **批复官结论**（不同意核验员）：代码描述属实，但影响被高估，我把严重度从 medium 降为 low。R4 与一审都按每 0.5 s 清 2000 条推算 1M 墓碑约 250 s 排空，却没有计入 S3 删除本身：按开发者实测约 237 obj/s，2000 条一轮约 8.4 s，1M 条约需 70 min。因此扫描占空比远低于一审估计的 1%：1M 时每轮约 10-20 ms 对约 8.9 s，约 0.1-0.2%；10M 时约 1-2%。稳态下 backlog 不超过一轮的量。ns 数通常为个位数，候选比较可忽略。真正的瓶颈是删除吞吐，不是这段遍历。扫描耗时为估算；删除吞吐为 RustFS 1.0.7 上 1 KB 对象的数据，1.1.0 上需重测。
- **批复官修正**：(1) 遍历的是已到期前缀，不是全部索引。(2) 克隆只在候选更优时发生。(3)「约 250 s 排空」不成立，按已有实测约 70 min，瓶颈在 DeleteObjects。(4) 同一轮里更值得处理的是对 frontier 与 claims 的全表 retain（见 G-EFFC-06、V-EFF-1-A3）。
- **批复官建议的修复**：has_backlog 只看各到期索引的首元素（O(1)）；gauge 改为数到 gc_max_purges_per_tick+1 即停的带上限计数，或每 30-60 s 采样一次精确值。不需要引入全局堆。精力应放在按实测延迟自适应删除批大小与并发上。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/gc.rs:580`：`for (at_ms, _) in st.durable_due_index.iter() {`
  - `crates/kvs3-kvcat/src/gc.rs:581-582`：`if *at_ms > threshold {`
  - `crates/kvs3-kvcat/src/gc.rs:502`：`if let Some(t) = st.leaf_index.iter().next() {`
  - `crates/kvs3-kvcat/src/gc.rs:511`：`best = Some((ns.clone(), t.clone()));`
  - `crates/kvs3-kvcat/src/main.rs:215`：`report.due_backlog > 0 || report.purged > 0 || report.delete_errors > 0;`
  - `dev-docs/R3_RESIDUAL_EVALUATION_2026-12-23.md:68`：`1000-key DeleteObjects 单批 7.8–8.8s，conc1 ~119 obj/s，conc4 ~236 obj/s`

### OR-17 — 修正后通过（medium → low）

- **核实后的行为**：legacy fetch_one_inner（get.rs:303-749）成功路径依次：read_breaker_closed()→breaker Mutex（309→lib.rs:1280）；presence 读锁（327）；slot_region 读锁（333）；budget Mutex（355）；get_sem 获取（382）；ns 读锁（396）；prefetch Mutex（411-415）；control Mutex（447→lib.rs:881，含 Arc<S3Store> clone）；S3 客户端内 sign_key_cache Mutex（http1.rs:1531）与连接池 tokio Mutex 取、还各一次（http1.rs:155、179）；完成后 breaker Mutex（730）、presence 读锁（733）、budget Mutex（744→get.rs:37）、control Mutex（747→lib.rs:1162），最后释放 get_sem。key/ns/parent/MAC 均为栈缓冲。S3 客户端层每请求约 21 次小分配：raw_path、encoded、host 键值与 BTreeMap 节点、amz_date、x-amz-date 与 x-amz-content-sha256 键值、signed_names、signed_headers、canonical_request、string_to_sign、signature、auth、Authorization 键、build_head、read_head 的 8 KiB Vec、xxh3 String、连接池归还时的 authority.to_string()。
- **子论点**：
  - [CORRECTED] 单次成功 GET 约 9-12 次锁/信号量操作 —— 实数约 16 次：引擎层 13 次（breaker×2、presence 读×2、slot_region 读、budget×2、get_sem 取+还、ns 读、prefetch、control×2），S3 客户端 3 次（连接池取/还、sign_key_cache）。R4 漏了 get.rs:309 的 breaker、连接池与签名密钥缓存。
  - [CONFIRMED] budget/control/prefetch/breaker 为全局 Mutex —— prefetch 锁在 prefetch 关闭时也照取（get.rs:411-415）。
  - [CORRECTED] 每请求约 14 次小堆分配 —— 逐项计数约 21 次，全部在 S3 客户端层；引擎层 fetch_one_inner 用栈缓冲，无堆分配。
  - [CORRECTED] 多 tokio worker 高 QPS 下竞争集中 —— 设计负载（20 MiB 行，全机群 ≤700 GET/s）下锁占用率 <0.12%，不存在实质竞争；仅对小对象/回环基准有意义。
  - [CONFIRMED] 纯常数因子、无正确性影响
- **已排查的缓解因素**：已有的收敛：q_max 与 fit 判定共用一次 budget 锁（get.rs:354-364）、成功结算合并为一次（get.rs:32-43）、s3 与 mac_key 一次 control 锁取回（lib.rs:880-886）、cooldown 清除先读后写（get.rs:733-735）、access 上报存 36 B 内联键无分配（lib.rs:1156-1173）、签名密钥按日期缓存。未发现：prefetch 关闭时跳过 prefetch 锁的分支、无锁读取 s3 句柄、每任务缓冲复用。
- **对 R4 的修正**：1) 锁次数漏计：get.rs:309 的 read_breaker_closed()、HTTP 连接池 Mutex 取/还（http1.rs:155、179）、sign_key_cache（http1.rs:1531）与 get_sem 释放，实际约 16 次而非 9-12。2) 分配次数约 21 而非 14。3) “高 QPS 下竞争集中”在设计负载（≤700 GET/s）下不成立。4) 严重度 medium→low。R4 所列行号本身核对无误。
- **量化复算**：锁/信号量：引擎层 13+客户端 3=16 次/对象，其中全局互斥 10 次（breaker×2、budget×2、control×2、prefetch、sign_key_cache、pool×2）。按无竞争 20-50 ns/次≈0.3-0.8 µs；21 次分配按 50 ns≈1 µs；SigV4（一次 SHA-256+一次 HMAC）约 1-3 µs。合计固定开销约 3-6 µs/对象（估算，与 dev-docs/R3_PROFILE 自述“引擎固定项约 1–7µs”同量级）。设计负载：20 MiB 行、全机群线速约 550-700 GET/s→固定开销 ≤700×6 µs=4.2 ms/s≈0.4% 单核；相对每对象数据面 CPU（recv 拷贝 2.1-3.0 ms+xxh3 0.7-1.4 ms）为 0.1-0.2%。锁占用率：700/s×16×<100 ns<0.12%。即使 1.8 MiB 测试行（线速约 6,400 GET/s）也只有约 4% 单核。
- **级别判断**：事实成立，但属于微秒级常数项：在 16-20 MiB 行的设计负载下只占每对象成本的 0.1-0.2%，没有竞争风险和正确性影响，定为 low。GET 数据面真正的上限是同一 job 的全部对象在一个 tokio task 内串行做内核拷贝与校验（V-EFF-2-A01），以及 control 锁被调度线程共用带来的耦合（V-EFF-2-A03）。
- **R4 修复建议评估**：adequate；更优修复：R4 的做法方向正确但收益很小，建议降为顺手项，并只做两件有可用性价值的事：① ControlState 中的 s3、mac_key_derived 与读写就绪标志改为 ArcSwap + 原子量，GET 与 read_ready() 无锁读取，消除与后台持锁任务的耦合；② prefetch_window=0 时跳过 prefetch 锁。签名与头部分配的进一步压缩只在确有小行（<1 MiB）高 QPS 负载时再做。优化预算应优先投给对象级并行（A01）。
- **需实测**：perf lock 或 off-CPU 采样下以 64 B 与 1 MiB 小对象跑 10⁴-10⁵ GET/s，观察 control/budget/breaker 的等待占比；20 MiB 行线速场景用 perf top 确认 copy_to_user 与 xxh3 之外的占比 <1%。
- **核验员证据**：
  - `crates/kvs3-engine/src/get.rs:309`：`if !inner.read_breaker_closed() {`
  - `crates/kvs3-engine/src/get.rs:355`：`let mut b = inner.budget.lock().unwrap();`
  - `crates/kvs3-engine/src/get.rs:415`：`.take_ready(key, ns_id, Instant::now())`
  - `crates/kvs3-engine/src/lib.rs:881`：`let ctrl = self.control.lock().unwrap();`
  - `crates/kvs3-engine/src/lib.rs:1162`：`let mut ctrl = self.control.lock().unwrap();`
  - `crates/kvs3-common/src/s3/http1.rs:155`：`let mut pool = self.pool.lock().await;`
  - `crates/kvs3-common/src/s3/http1.rs:1531`：`let mut cache = self.sign_key_cache.lock().unwrap();`
  - `crates/kvs3-common/src/s3/http1.rs:185`：`let entry = pool.entry(authority.to_string()).or_default();`
- **批复官结论**（同意核验员）：逐行计数，锁操作约 18 次/对象，比 R4 和 verifier 的数字都高。但全舰队线速也只有 550–700 个 20 MiB 对象/秒，按每次 20–50 ns 估算，每对象不到 1 µs，而内核拷贝与校验是毫秒级，因此没有可观竞争。定 low。
- **批复官修正**：1) 锁与信号量约 18 次/对象：引擎 13 次、can_spawn_next 每对象 2 次 breaker、S3 客户端 3 次。R4 的 9–12 与 verifier 的 16 都偏低。2) 开发方自测 get_into 为 25 次分配/对象（R3_RESIDUAL_EVALUATION 第 69 行），R4 的 14 偏低。3) “高 QPS 下竞争集中”在设计负载下不成立。4) 严重度 medium→low。
- **批复官建议的修复**：只做两件有可用性价值的事：s3 句柄、mac_key、就绪标志与熔断开闭状态改为 ArcSwap 加原子量（与 OR-06、V-EFF-2-A03 合并）；prefetch_window=0 时跳过 prefetch 锁。其余分配优化留到确有 <1 MiB 小行高 QPS 负载时再做，优化预算优先投给对象级并行（G-EFFD-02）。
- **批复官证据**：
  - `crates/kvs3-engine/src/get.rs:1498`：`inner.read_breaker_closed(),`
  - `crates/kvs3-engine/src/get.rs:309`：`if !inner.read_breaker_closed() {`
  - `crates/kvs3-engine/src/get.rs:415`：`.take_ready(key, ns_id, Instant::now())`
  - `crates/kvs3-common/src/s3/http1.rs:155`：`let mut pool = self.pool.lock().await;`
  - `crates/kvs3-common/src/s3/http1.rs:1531`：`let mut cache = self.sign_key_cache.lock().unwrap();`

### OR-18 — 修正后通过（medium → low）

- **核实后的行为**：perform_range（http1.rs:1078-1201）接受 200 或 206。206 时校验 Content-Range 与长度，stream_origin=req_start。200 时只校验各行 row_end<=content_length，置 range_ignored=true、stream_origin=0，随后对每行先把 gap 经 RangeBody::discard 用 8 KiB 栈缓冲循环 read 丢弃，再把行直接读入 slot；全部行读完后若 reader.remaining>0，还会把对象剩余部分全部 discard（为了让连接可复用）。因此 200 响应下每个 span 都会读完整个对象，而不只是到首个目标偏移。引擎侧 fetch_segment_span 仅 inc_get_seg_range_ignored 后照常校验完成。RustFS 1.1.0：GET 的单区间 Range 被解析为 rs，content_range 被设置为 bytes a-b/total，出口处 range_status() 映射为 206；没有 If-Range 头时 if_range_permits 返回 true，不会丢弃 range（get.rs:3148-3150）；bucket-engine 路径同样置 PARTIAL_CONTENT（gateway_handlers/bucket_engine.rs:185、210）。
- **子论点**：
  - [CONFIRMED] 200 响应时 stream_origin=0、range_ignored=true —— http1.rs:1138-1154。
  - [CORRECTED] 要读取并丢弃 0..row.off 的全部字节 —— 低估：最后一行之后的剩余 body 也会被全部 discard（http1.rs:1186-1188），每个 span 实际读完整个对象；discard 用 8 KiB 栈缓冲逐次 read。
  - [CORRECTED] 数十倍带宽/CPU 放大 —— 放大倍数=对象字节÷span 字节 ≤ 每段行数：示例配置 segment_max_chunks=8 时 ≤8×，20 MiB 行受 256 MiB 上限约束时 ≤12×。
  - [UNVERIFIABLE] 占满 get timeout —— 取决于链路速率：256 MiB 在 5 s 内读完需 ≥51 MiB/s，100GbE 下不会超时。
  - [CORRECTED] 触发前提：真实 RustFS/代理返回 200（R4 标 UNVERIFIED） —— RustFS 部分已可判定为不触发：1.1.0 源码对合法单区间 Range 返回 206（普通桶与 bucket-engine 路径均是）；仅剩中间代理剥离 Range 的情形仍可能。
  - [CONFIRMED] 引擎侧仅计数后照常完成 —— get.rs:1011-1012。
  - [CONFIRMED] segment_max_bytes 默认 256 MiB —— 定义在 config.rs:29；R4 引的 553-557 是测试断言。
- **已排查的缓解因素**：(1) 真实服务端行为：RustFS 1.1.0 普通桶与 bucket-engine 两条 GET 路径都对合法单区间返回 206；部署模板使用普通桶（deploy/rustfs/rustfs.env:12-14）且引擎直连 RustFS 端点。(2) segment 默认是否启用：否（config.rs:68）。(3) 是否有阈值或熔断：没有，只有计数器 get_seg_range_ignored 与 runbook 提示。(4) 测试：http1.rs:3752 的 range_200_ignored_skips_from_zero_and_large_gap 说明这是有意保留的兼容路径；mocks3 支持 206。
- **对 R4 的修正**：1) 行为低估：200 时不仅丢弃 0..首行偏移，还丢弃末行之后的全部剩余字节（http1.rs:1186-1188），每个 span 读完整个对象。2) “数十倍”高估：上限为每段行数（示例配置 8×，20 MiB 行最多 12×）。3) 触发面：R4 标为 UNVERIFIED，现已用 RustFS 1.1.0 源码证实返回 206，直连部署不触发。4) segment_max_bytes 默认值的定义在 config.rs:29（R4 引的 553-557 是测试断言）。5) 严重度 medium→low。
- **量化复算**：200 响应时每个 span 传输字节=整个 segment 对象；放大倍数=对象字节÷span 字节 ≤ 每段行数：示例 segment_max_chunks=8、20 MiB 行→160 MiB 对象，单行 span 放大 8×；256 MiB 上限下 20 MiB 行最多 12 行→≤12×；“数十倍”需要小行配大 segment_max_chunks（如 1.8 MiB 行×64）。同一 segment 被拆成 S 个 span 时总传输=S×对象大小。discard 每次 8 KiB：丢弃 140 MiB=17,920 次 read。5 s 内读完 256 MiB 需 ≥51 MiB/s。
- **级别判断**：代码行为属实，但触发依赖服务端忽略 Range：RustFS 1.1.0 源码明确返回 206，模板为直连，segment 又默认关闭；只剩非合规中间代理这一种入口，且放大倍数受每段行数约束（≤8-12×）。定为 low（防御性加固）。
- **R4 修复建议评估**：adequate；更优修复：比“超阈值才失败”更简单稳妥的做法是把“带 Range 的请求收到 200”视为能力缺失：① 首次出现即中止读取并丢弃该连接（不要为了复用连接去排空最多 256 MiB），置进程级原子标志 range_unsupported，停止新的 segment 打包并告警；② 读侧对该 segment 退化为一次整对象 GET 服务本 job 中该 segment 的全部 span，而不是每个 span 各读一遍；③ 引擎启动探测增加一次 Range GET 能力检查，segment 模式下不通过则拒绝启用；④ discard 缓冲从 8 KiB 提高到 ≥256 KiB，减少系统调用。
- **需实测**：对目标 RustFS 版本做一次带 SigV4 的 Range GET 冒烟（期望 206 与 Content-Range）；如经过任何 L7 代理或网关，对代理重复该冒烟；线上监控 get_seg_range_ignored 应恒为 0。
- **核验员证据**：
  - `crates/kvs3-common/src/s3/http1.rs:1153`：`(true, 0u64)`
  - `crates/kvs3-common/src/s3/http1.rs:1179`：`reader.discard(gap).await?;`
  - `crates/kvs3-common/src/s3/http1.rs:1188`：`reader.discard(rest).await?;`
  - `crates/kvs3-common/src/s3/http1.rs:1053`：`let mut tmp = [0u8; 8192];`
  - `crates/kvs3-engine/src/get.rs:1012`：`inner.metrics.inc_get_seg_range_ignored();`
  - `crates/kvs3-common/src/s3/http1.rs:1821`：`extra.insert("range".to_string(), format!("bytes={start}-{end}"));`
  - `rustfs-1.1.0:rustfs/src/app/object/get.rs:4153`：`Some(format!("bytes {}-{}/{}", start, start + length - 1, total_size)),`
  - `rustfs-1.1.0:rustfs/src/app/object/get_response.rs:135`：`self.dto.content_range.as_ref().map(|_| http::StatusCode::PARTIAL_CONTENT)`
- **批复官结论**（同意核验员）：200 分支的行为属实。R4 标为 UNVERIFIED 的触发面，我在 RustFS 1.1.0 源码中核实：带 Range 的 GET 会设置 content_range，出口状态映射为 206；没有 If-Range 头时不会丢弃 range。模板直连 RustFS，segment 又默认关闭，只剩不合规的中间代理这一种入口。定 low，作为防御性加固。
- **批复官修正**：1) 行为低估：200 时每个 span 会读完整个对象，不只是到首个目标偏移。2) “数十倍”高估：放大倍数不超过每段行数，示例配置 8×，20 MiB 行在 256 MiB 上限下最多 12×。3) 触发面：直连 RustFS 1.1.0 不触发。4) segment_max_bytes 默认值定义在 config.rs:29，R4 引的 553-557 是测试断言。5) 严重度 medium→low。
- **批复官建议的修复**：把“带 Range 的请求收到 200”视为能力缺失：首次出现即中止读取并丢弃该连接，置进程级 range_unsupported 标志，停止新的 segment 打包并告警；读侧对该 segment 改为一次整对象 GET 服务全部 span。引擎启动时增加 Range 能力探测。discard 缓冲提高到 ≥256 KiB。
- **批复官证据**：
  - `crates/kvs3-common/src/s3/http1.rs:1153`：`(true, 0u64)`
  - `crates/kvs3-common/src/s3/http1.rs:1188`：`reader.discard(rest).await?;`
  - `rustfs-1.1.0:rustfs/src/app/object/get_response.rs:135`：`self.dto.content_range.as_ref().map(|_| http::StatusCode::PARTIAL_CONTENT)`
  - `rustfs-1.1.0:rustfs/src/server/gateway_handlers/object_read.rs:279`：`let status = status.or_else(|| output.range_status());`
  - `crates/kvs3-engine/src/get.rs:1012`：`inner.metrics.inc_get_seg_range_ignored();`

### OR-19 — 修正后通过（medium）

- **核实后的行为**：upload_segment_group（put.rs:283-518）先取一个 put_sem 许可（322），随后在持有许可且没有任何 await 的同步循环里对每行做 xxh3_hex(slice)（366）并 body.extend_from_slice(slice)（384），拼出 row_bytes×key_count 的 Vec（350），再用一次 PUT 发送整段（内核再拷贝一次）。legacy upload_one 则把 slot 切片直接借给 HTTP 客户端，无用户态拷贝。segment PUT 非 200、超时或出错且未取消时：释放许可（479），记 orphan 字节，delete_object_best_effort（1 s 超时）await 完成后（516）才进入 fallback_upload_members，后者对组内成员逐个 upload_one(...).await（串行，每个重新取 put_sem 并重新计算 xxh3）。组与组之间仍由 perform_uploads 的外层窗口并发。遇到 401/403 时还会刷新凭据后把整段重传一次（435-446）。
- **子论点**：
  - [CONFIRMED] segment 组先拼装 row×key_count 的堆缓冲并逐行 extend_from_slice —— put.rs:350、384。
  - [CORRECTED] 8×20MiB=160MiB 多一次 memcpy，估 8-16 ms —— 低估：还有 mmap 缺页（40,960 次）、内核清零、munmap 与 8 次整行 xxh3，且整段同步占用一个 tokio worker，估 60-90 ms。
  - [CONFIRMED] 失败路径先等 1 s 超时的 best-effort delete —— put.rs:228-237、516。
  - [CORRECTED] 再串行 upload_one（无并发窗口） —— 组内串行成立（put.rs:206-220）；组与组之间仍受 perform_uploads 外层窗口并发（put.rs:1181），许可在回退前已释放（479）。回退还会对每行重新计算 xxh3（834）。
  - [CONFIRMED] legacy upload_one 借用 slot 切片、无拷贝 —— put.rs:805、962。
  - [CORRECTED] 适用范围：R4 未注明该路径需显式开启 segment —— segment 默认关闭（config.rs:68），模板未启用。
- **已排查的缓解因素**：(1) 默认关闭：segment_max_chunks 默认 0，模板未启用。(2) 是否有多切片或流式发送：HttpClient::write_request 只接受单个 Option<&[u8]> body（http1.rs:218-232），没有多切片接口。(3) 是否 yield 或 spawn_blocking：put.rs 只有 advisory claim 用 tokio::spawn（1314），拼装循环无 await。(4) delete 是否后台化：否，516 行直接 await。(5) 外层并发：perform_uploads 的窗口存在（put.rs:1181），所以“串行”仅限组内。
- **对 R4 的修正**：1) 成本低估：除 memcpy 外还有 mmap 缺页、内核清零、munmap 与 8 次整行 xxh3，并且整段同步占用一个 tokio worker，估 60-90 ms 而非 8-16 ms。2) “串行逐 key（无并发窗口）”应限定为组内；组间仍受 perform_uploads 窗口并发，许可在回退前已释放。3) 回退会对每行再算一次 xxh3，401/403 分支会整段重传一次，R4 未提。行号核对无误。
- **量化复算**：8×20 MiB=160 MiB：① Vec::with_capacity(160 MiB) 在 glibc 下走 mmap，首次写入触发 160 MiB÷4 KiB=40,960 次缺页（无 THP），内核需清零 160 MiB；② memcpy 160 MiB；③ drop 时 munmap 释放 40,960 页；④ 8 次整行 xxh3=8×1.39 ms≈11 ms。按清零约 10 GB/s（16 ms）、拷贝 5-10 GB/s（17-34 ms）、缺页 0.25-0.5 µs/次（10-20 ms）、释放 5-10 ms 估算，约 50-80 ms，加校验共约 60-90 ms 的同步 CPU，全部发生在一个 tokio worker 的单次 poll 内。R4 的 8-16 ms 只算了纯 memcpy。内存：同时最多 max_inflight_puts=3 个组持有缓冲→额外 480 MiB（按 256 MiB 上限为 768 MiB）。失败回退：+≤1 s 删除等待+组内 k 次串行 PUT；若失败原因是 403，还要先把整段重传一次。以上均为估算。
- **级别判断**：默认关闭的 opt-in 路径；开启后每组多一次 160-256 MiB 的分配与拷贝并阻塞执行器数十毫秒，失败回退有秒级尾延迟，影响有界，维持 medium。
- **R4 修复建议评估**：adequate；更优修复：首选直接消除拷贝而不是缩小组：S3 PUT 使用 UNSIGNED-PAYLOAD，无需对 body 预先哈希，给 HttpClient 增加多切片 body 接口（Content-Length=各行长度之和，按行顺序 write_all 各 slot 切片即可），segment PUT 即回到零用户态拷贝、零额外内存；行级 xxh3 改为边发送边按 ≤1 MiB 分块流式计算（数据仍在缓存内，legacy PUT 也可顺带省掉一次冷读），至少在行与行之间 yield。回退路径：delete 改为后台尽力而为，成员用与正常路径相同的窗口并发并复用已算好的 xxh3/mac；对确定性失败（如 403）置进程级标志停用 segment，避免每个作业都重复“整段上传→失败→回退”。
- **需实测**：开启 segment（8×20 MiB）压 PUT：perf stat -e page-faults 与 perf top 看 clear_page/memcpy/munmap 占比；打点记录 upload_segment_group 拼装段耗时与同 worker 上 GET 任务的调度延迟；注入 segment PUT 500/403，测回退总耗时与 put_physical_wa。
- **核验员证据**：
  - `crates/kvs3-engine/src/put.rs:350`：`let mut body = Vec::with_capacity(row_bytes.saturating_mul(key_count));`
  - `crates/kvs3-engine/src/put.rs:384`：`body.extend_from_slice(slice);`
  - `crates/kvs3-engine/src/put.rs:322`：`let permit = match tokio::time::timeout_at(job_deadline.into(), inner.put_sem.acquire()).await {`
  - `crates/kvs3-engine/src/put.rs:516`：`delete_object_best_effort(&current_s3, &bucket, &seg_key).await;`
  - `crates/kvs3-engine/src/put.rs:234`：`Duration::from_millis(1000),`
  - `crates/kvs3-engine/src/put.rs:206`：`for m in members {`
  - `crates/kvs3-engine/src/put.rs:962`：`current_s3.put(&bucket, obj_key, body, &headers),`
  - `crates/kvs3-engine/src/put.rs:1181`：`let window = total.min(inner.cfg.io.max_inflight_puts.max(2));`
- **批复官结论**（同意核验员）：拼装循环在持有 put 许可时同步执行，没有让出点，会占住一个 tokio worker。160 MiB 缓冲的首次写入还要付缺页与内核清零，再加 8 次整行 xxh3，R4 的 8–16 ms 只算了 memcpy。我认可 60–90 ms 的量级估算，但缺页部分取决于目标机 THP 设置，须实测。功能默认关闭，故 medium。
- **批复官修正**：1) 成本低估：还包括缺页、清零、munmap 与 8 次整行 xxh3，且整段阻塞一个 worker；估 60–90 ms，未实测。2) “串行”只限组内，组间仍受 perform_uploads 窗口并发，许可在回退前已释放。3) 回退会对每行重算 xxh3；401/403 会先整段重传一次。4) 最多 3 组并发时额外占用 480–768 MiB 内存。5) 须注明默认关闭。
- **批复官建议的修复**：用零拷贝替代缩小组：签名是 UNSIGNED-PAYLOAD，不需要预先哈希 body，可给 HttpClient 增加多切片 body 接口，按行顺序 write 各 slot 切片。行级 xxh3 改为 ≤1 MiB 分块流式计算，行间让出。回退时 delete 转后台，成员复用已算好的 xxh3/mac 并按正常窗口并发；403 等确定性失败置标志停用 segment。
- **批复官证据**：
  - `crates/kvs3-engine/src/put.rs:350`：`let mut body = Vec::with_capacity(row_bytes.saturating_mul(key_count));`
  - `crates/kvs3-engine/src/put.rs:366`：`let xxh3 = xxh3_hex(slice);`
  - `crates/kvs3-engine/src/put.rs:384`：`body.extend_from_slice(slice);`
  - `crates/kvs3-engine/src/put.rs:516`：`delete_object_best_effort(&current_s3, &bucket, &seg_key).await;`
  - `crates/kvs3-engine/src/put.rs:206`：`for m in members {`

### OR-20 — 修正后通过（medium → high）

- **核实后的行为**：对 legacy 对象，复核是有效的：对象存在时 absent 被拒绝，corrupt 在 HEAD 的 content-length 与 x-amz-meta-kv-xxh3 都相符时被拒绝（gc.rs:135-157，测试 1213-1269）。对 segment chunk，复核目标是由 key 推导出的 kv/{ns}/…/{key}.kv，这个对象不存在，所以无论报告真假、无论 absent 还是 corrupt，结果恒为 confirmed。引擎产生这类报告的条件（get.rs:1024-1053、1083-1091）：行长度不符、xxh3 不符、MAC 不符、segment GET 返回任何 404。其中 MAC 不符只取决于读方自己的 mac_key；404 不区分 NoSuchKey 与 NoSuchBucket，因为 range GET 的错误映射把 S3 错误码丢掉了，而 legacy 路径在 get.rs:675-692 明确区分。因此一个 MAC 密钥与写方不一致的实例（例如滚动轮换密钥期间），或 temp 桶名配错的实例，会把它读到的每个健康 segment chunk 上报并全部被墓碑；同样的故障落在 legacy 对象上会被复核拒绝。反方向也存在：某个 segment chunk 如果恰好有同名 legacy 对象，真实的 absent 报告会被 HEAD 200 一直拒绝。
- **子论点**：
  - [CONFIRMED] verify_pending_tombstones 对任意 key 固定构造 legacy 键，不使用 o.seg —— gc.rs:202；203-213 只取 len/xxh3/durability。PendingVerify 也不带 seg（state.rs:1262-1271）。
  - [CONFIRMED] segment chunk 的 legacy 键不存在，HEAD 404 即 Some(true) 并直接墓碑 —— segment 写入只产生 seg/ 对象（put.rs:372-398）；gc.rs:129-131、233-238。
  - [CONFIRMED] 一次误报即可删除健康 chunk 元数据，末引用时进而删除整个 segment 对象 —— 墓碑到期后，段仍有引用时只 purge 元数据，引用为 0 时删除 segment（gc.rs:753-760）。R4 低估了系统性：读侧单个实例的配置故障会把它读到的每个 segment chunk 都报成 corrupt 或 absent，并且全部被确认。
  - [CONFIRMED] 测试 gc.rs:2966-2978 固化了错误语义 —— 该测试先用 put_sync 写入 segment 对象，再断言 absent 报告的结果为 (confirmed, rejected) = (1, 0)。
  - [CORRECTED] 该问题在当前部署中生效（R4 未写前提） —— segment packing 默认关闭（segment_max_chunks=0，模板未设置），默认与模板部署不触发；启用 segment 后对所有 segment chunk 必现。
- **已排查的缓解因素**：segment 默认关闭；verify_enabled 默认开启但对 segment 无效；引擎只在 404 与内容校验失败时上报，超时与 5xx 不上报（get.rs:1069-1082、1093-1104）；引擎每个 GET 作业现取 segmap，没有长期缓存的陈旧放置信息；kvcat 复核速率有界（每批 64 条、默认每 1 s 一批、队列 4096）。没有找到针对 segment 的存在性检查、按上报实例异常率的熔断，或桶级 404 的判别。
- **对 R4 的修正**：1) 需要写明触发前提：segment packing 默认关闭。2) 影响低估：不是一次误报删一个 chunk，而是读侧配置故障即可系统性清空 segment 缓存，legacy 路径对同类故障有保护。3) 严重度按启用 segment 的部署应为 high。4) R4 的行号准确。5) 既有残留需要一并处理：复核把 HEAD 404 一律当作对象缺失，无法区分桶缺失（第二轮已记为 C-1 的残留）。
- **量化复算**：静态上限：每批 64 条、每 1 s 一批，每秒最多确认 64 个 chunk，即 230,400 个/小时；按 18 MiB/行计约 4.35 TB/小时（64 × 3600 × 18,874,368 B）的有效缓存内容被墓碑，grace 之后（durable 60 s，temp 5 s）清除元数据，整段无引用时物理删除。实际速率还受该实例读速率与上报缓冲（每秒最多 4096 条）限制，需实测。
- **级别判断**：默认配置不触发，所以不是 critical。但 segment packing 是后续性能方案要启用的特性；一旦启用，这是对第一轮 C-1/C-2（未经复核的上报删除有效对象，当时为 critical）所加保护的回退：单个读实例的 MAC 密钥不一致或 temp 桶配错，就能在正常运维操作下大面积删除有效缓存。项目文档要求多租户部署启用 MAC（python/kvs3/__init__.py:6-8），而 MAC 方案没有密钥版本，滚动轮换期间必然出现密钥不一致窗口。
- **R4 修复建议评估**：insufficient；更优修复：R4 的核心方向（按 seg 校验）正确，但缺少流量与误报控制，直接照做会引入新的放大路径。建议：(1) 按放置信息选择复核目标：legacy 仍 HEAD 原对象；segment 对同一批内的 (bucket, seg) 去重后各 HEAD 一次，404 则一次确认该段全部被报告的 chunk，200 且长度覆盖 seg_off+len 则拒绝 absent。(2) corrupt 报告才做 Range GET，范围只取该行，流式计算 xxh3 与目录中首次发布记录的 xxh3 比较，相等即拒绝（判为读方故障），不等才确认；设置复核字节速率上限（例如不超过链路的 1%）和按上报实例的配额。(3) 上报实例的拒绝率或上报速率异常时，停止采信该实例并告警。(4) 桶级 404 不得当作对象缺失：确认前做一次带缓存的桶存在性检查；引擎 segment 读路径保留 S3 错误码，只有 NoSuchKey 才上报 absent，与 legacy 路径一致。(5) 应用结果时在写锁内复核条目的 seg/seg_off/xxh3/durability 未变（与 OR-21 同修）。(6) 替换 gc.rs:2966-2978 的断言，并新增：段存在则拒绝、段缺失一次 HEAD 确认全部 chunk、MAC 不符但字节完好则拒绝、桶缺失不确认。(7) 长期：segment 尾部写入逐行索引（key、偏移、xxh3），复核与对账只读索引（与 OR-11 合并）。
- **需实测**：启用 segment 的两实例环境：给实例 B 配置不同的 mac_key_file 后读取 A 写入的前缀，观察 kvcat 的 verify_confirmed_total、tombstones 与 segment 对象存活情况；再用错误的 temp_bucket 复现 404 路径；对照 legacy 对象应全部被拒绝。
- **核验员证据**：
  - `crates/kvs3-kvcat/src/gc.rs:200-213`：`let obj_key = object_key_for_kid(&item.ns, &item.key);`
  - `crates/kvs3-kvcat/src/gc.rs:124-131`：`if h.status == 404 {`
  - `crates/kvs3-kvcat/src/gc.rs:2950-2978`：`// Absent/corrupt report: legacy key is missing (404) -> confirmed.`
  - `crates/kvs3-kvcat/src/gc.rs:2950-2978`：`assert_eq!((confirmed, rejected), (1, 0));`
  - `crates/kvs3-kvcat/src/state.rs:1262-1271`：`pub struct PendingVerify {`
  - `crates/kvs3-kvcat/src/gc.rs:1213-1269`：`// obj2 exists with matching bytes -> absent report is rejected.`
  - `crates/kvs3-engine/src/get.rs:1024-1053`：`inner.mark_absent_raw_key(key, "seg_mac", true);`
  - `crates/kvs3-engine/src/get.rs:1083-1091`：`if let StoreError::Status { status: 404, .. } = e {`
- **批复官结论**（同意核验员）：独立复现：segment chunk 的 legacy 键必然不存在，所以无论 absent 还是 corrupt、无论真假，复核恒为确认，verify 对 segment 等同于不存在。legacy 对象上同样的误报会被 HEAD 200 或头部一致驳回。默认关闭所以不是 critical；一旦启用 segment，单个读实例的密钥或桶配置偏差就能按每秒 64 行（约 1.2 GB/s 逻辑数据）的速度墓碑并物理删除健康缓存，按量表属于可在正常运维操作下发生的数据丢失，定为 high。
- **批复官修正**：认可一审对前提、系统性与严重度的更正。补充一个比配置错误更常见的触发面（R4 与一审均未列）：读路径能否识别 segment 由写侧开关 segment_max_chunks 与传输模式共同决定，滚动开启、按文档回滚或混用 RDMA 的机群里，未开启的实例读 segment 行会得到 legacy 404 并上报 absent，被同一处无效复核确认后删除整段。单列为 A-CODE-01。
- **批复官建议的修复**：复核按放置信息选目标：同一批内按 (bucket, seg) 去重，各 HEAD 一次，404 且桶存在才确认该段的全部上报行，200 且长度覆盖 seg_off+len 则驳回 absent；corrupt 才对该行做 Range GET 并流式重算 xxh3，与首次发布记录比较，设字节速率上限（不超过链路 1%）。MAC 类失败不作为删除依据。按上报实例的驳回率隔离异常上报方并告警。结果应用时在写锁内比较 seg/seg_off/xxh3 未变。替换现有单测断言，并补：段存在则驳回、段缺失一次 HEAD 确认全部行、桶缺失不确认、MAC 不符但字节完好则驳回。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/gc.rs:202`：`let obj_key = object_key_for_kid(&item.ns, &item.key);`
  - `crates/kvs3-kvcat/src/gc.rs:129`：`if h.status == 404 {`
  - `crates/kvs3-kvcat/src/gc.rs:237`：`.map(|st| st.tombstone(&item.key, now_ms))`
  - `crates/kvs3-kvcat/src/gc.rs:2974`：`assert_eq!((confirmed, rejected), (1, 0));`
  - `crates/kvs3-engine/src/get.rs:1051`：`inner.mark_absent_raw_key(key, "seg_mac", true);`
  - `crates/kvs3-engine/src/get.rs:1085`：`if let StoreError::Status { status: 404, .. } = e {`

### OR-21 — 修正后通过（medium）

- **核实后的行为**：GC 与 publish 的交错（K 为到期墓碑，legacy 对象键为 O）：G1［持 namespaces 写锁，gc.rs:618-732］取出 K，执行 due_remove_for（651），放入 due_groups，释放写锁。P［持 namespaces 写锁，state.rs:1877-1901］publish(K)：Tomb→Present（893-915），可发生在 G1 之后的任意时刻。G2［持 namespaces 读锁，gc.rs:747-782］按当前条目解析目标：seg 为空则为 O；不检查 state；释放读锁。G3［不持任何 namespaces 锁，gc.rs:858-871］DeleteObjects，单批最多 500 键、并发 4 批，超时为 s3_timeout_ms（默认 10 s）。G4［持 namespaces 写锁，gc.rs:898-935］K 已是 Present，跳过 purge，没有计数、日志或补偿。结果：若引擎的 PUT 先于 G3 的 DELETE 生效，O 被删而目录为 Present；之后读到 404、上报 absent、复核 404、重新墓碑，可自愈，但损失一次读和一次 16–20 MiB 的写。verify 的交错：V1［持 pending_verify 锁，182-186］取一批；V2［持 namespaces 读锁，203-213］读 expected 与桶；V3［无锁，217-227］HEAD/GET，全部完成后才进入 V4；V4［持 namespaces 写锁，233-238］直接 tombstone(key, now_ms)，now_ms 是函数入口时刻。
- **子论点**：
  - [CONFIRMED] 物理删除在 namespaces 锁外执行 —— gc.rs:858-871。
  - [CONFIRMED] 结果应用时只检查条目是否仍为 Tomb —— gc.rs:924。条目已变为 Present 时既不 purge，也不记录、不补偿。
  - [CONFIRMED] publish 允许 Tomb→Present —— state.rs:893-915。
  - [CORRECTED] 删除执行期间同 key re-publish，DELETE 落在新 PUT 之后，结果是 Present 但对象不存在 —— 代码路径成立，但 R4 漏了协议层的缓解：墓碑期间 claim 返回 tombstoned（state.rs:1845-1848），引擎在 sync 与 advisory 两种模式下都跳过写入与发布（put.rs:1582-1587、1428-1435），allow_unclaimed_writes 默认 false。默认配置下只有未获 granted claim 的 publish 才能触发：allow_unclaimed_writes=true、claim 过期后迟到的 publish 重试、或非引擎调用方。另外 segment 对象键按作业唯一，竞态只影响 legacy 单行对象。
  - [CORRECTED] 窗口为删除执行期间（窄窗口） —— 窗口更宽：从 G1 把 key 移出 due 索引（gc.rs:651）起算。G1 释放写锁后，G2 重新取读锁解析删除目标时不检查 state（751-766），这个间隙里完成的 Tomb→Present 仍会被发出 DELETE。
  - [CONFIRMED] verify 用派发时读取的 expected，完成后不比较当前对象即墓碑 —— gc.rs:203-213、233-238。结果在整批（最多 64 项）全部完成后才统一应用，窗口等于整批耗时。默认协议下 Present 键的 claim 返回 exists，引擎不会重写，触发同样需要非标准路径。
- **已排查的缓解因素**：claim 的 tombstoned/exists 语义与引擎的跳过逻辑；allow_unclaimed_writes 默认 false；reconcile 只收编目录中既非 Present 也非 Tomb 的键（reconcile.rs:126-132），不会在墓碑期把对象重新收编；同一 tick 内按 (bucket, obj_key) 去重。没有找到：G2 的状态复核、Deleting 中间态、删除超时后的隔离期、G4 的补偿或指标。
- **对 R4 的修正**：1) 补充缓解：标准引擎不会在墓碑期重写，默认配置下可达性低于 R4 的表述；allow_unclaimed_writes=true 时，kvcat 恢复后的补发布阶段才是现实的触发面。2) 窗口起点应为 G1 而不是 DELETE 发出时刻；G2 缺少状态检查，是最便宜的修复点。3) 只影响 legacy 对象键，segment 键唯一。4) R4 建议的携带 xxh3 复核对内容寻址对象无效：同 key 重写内容相同，xxh3 与 ETag 相同；而且 DELETE 已经发出，应用前复核只能避免误 purge 元数据。5) 另一条未提的路径：DeleteObjects 客户端超时后 kvcat 记失败并在 5 s 后重试，成功即 purge 并放开重写；如果服务端在超时后仍执行了第一次请求，晚到的删除会落在新对象上。RustFS 是否会继续执行已断开连接的批量删除需运行确认。
- **量化复算**：概率无法静态给出。窗口长度 = 锁交接 + 一次 DeleteObjects 往返（kvcat 已有 gc_delete_seconds 窗口统计），上界为 s3_timeout_ms 10 s；每个 tick 最多 2000 个键暴露在窗口内。单次命中的代价是一次读失败后回退重算，加一行 16–20 MiB 的重写。
- **级别判断**：缺陷确定存在，但默认配置下需要非标准发布路径才能命中，后果有界且可自愈（缓存对象丢失，不影响正确性），属于边界竞态。如果后续为提高可用性启用 allow_unclaimed_writes，命中面会明显扩大，应在那之前修复。
- **R4 修复建议评估**：insufficient；更优修复：(1) G2 解析目标时在读锁下丢弃已不是同一墓碑（state 不是 Tomb 或 at_ms 已变）的键，不再为 Present 键发 DELETE；这一步零成本。(2) 引入 Deleting 中间态：G1 在同一临界区把条目置为 Deleting；claim 继续返回 tombstoned，publish 对 Deleting 条目不直接转 Present，而是返回需重试并计数，使该不变量由服务端保证而不是依赖客户端配合。(3) 删除超时视为结果未知：保持 Deleting 并隔离至少 2 个 s3_timeout 周期后才允许 purge 与重写，避免晚到的删除落在新对象上。(4) G4 发现条目在窗口内被改写时计数（gc_delete_raced_total）并对该对象做一次 HEAD，404 则重新墓碑并下发 remove。(5) 结构性消除：对象键按写入化身唯一（segment 布局已满足；legacy 行可加代际后缀或整体迁到 segment），删除就不可能命中重写后的对象。RustFS 1.1.0 的 DeleteObjects 支持逐对象 ETag 条件，但相同内容的 ETag 相同，对内容寻址键帮助有限。(6) verify：在写锁内比较 seg/seg_off/xxh3/len/durability 与每条目的发布代际，并且逐项完成即应用，不等整批。(7) 用可注入延迟的 ObjectStore 桩写并发测试。
- **需实测**：带可控延迟的 ObjectStore 桩：在 G1 之后、G3 返回之前注入 publish(K)，断言不会发出对 O 的 DELETE，或事后得到补偿；压测下统计目录为 Present 但 HEAD 为 404 的键数；真机上验证客户端超时后的 DeleteObjects 是否仍被 RustFS 执行。
- **核验员证据**：
  - `crates/kvs3-kvcat/src/gc.rs:618-732`：`st.due_remove_for(&key, at_ms, dur);`
  - `crates/kvs3-kvcat/src/gc.rs:746-782`：`let seg = obj.map(|o| o.seg.as_str()).unwrap_or("");`
  - `crates/kvs3-kvcat/src/gc.rs:858-871`：`.s3_timeout(store.delete_objects(&bucket, &obj_keys))`
  - `crates/kvs3-kvcat/src/gc.rs:898-935`：`if matches!(obj.state, ObjState::Tomb { .. }) {`
  - `crates/kvs3-kvcat/src/state.rs:893-915`：`// Re-publishing over a tombstone (re-write after GC).`
  - `crates/kvs3-kvcat/src/state.rs:1845-1848`：`ObjState::Tomb { .. } => "tombstoned",`
  - `crates/kvs3-engine/src/put.rs:1576-1590`：`// R2-11: busy/tombstoned is a skip, not a layer failure.`
  - `crates/kvs3-engine/src/config.rs:160-180`：`allow_unclaimed_writes: false,`
- **批复官结论**（同意核验员）：交错路径属实：从 gc.rs:651 取出键到删除返回之间，任何使 Tomb→Present 的 publish 都会留下“目录 Present 而对象已删”，verify 的整批应用同理。默认 sync claim 下标准引擎不会在墓碑期重写，只剩 claim 过期后迟到的发布重试或 allow_unclaimed_writes，且后果可自愈（一次读失败加一行重写）。属于有界的边缘竞态，维持 medium。
- **批复官修正**：认可一审：窗口起点是 G1（gc.rs:651）而不是 DELETE 发出时刻；只影响 legacy 键，segment 键按作业唯一；比较 xxh3 对内容寻址键无效，因为同键重写内容相同。
- **批复官建议的修复**：零成本的一步先做：解析删除目标时丢弃状态已不是同一墓碑（at_ms 变化）的键。再引入 Deleting 中间态，由服务端保证 Deleting 期间 publish 返回需重试；删除超时视为结果未知，隔离至少两个 s3_timeout 周期后才放开重写；应用结果时若条目已变，计数并 HEAD 一次补偿。verify 逐项完成即应用，并在写锁内比较每条目的发布代际。长期让对象键按写入化身唯一（segment 已满足），从结构上消除竞态。用可注入延迟的 ObjectStore 桩做并发测试。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/gc.rs:651`：`st.due_remove_for(&key, at_ms, dur);`
  - `crates/kvs3-kvcat/src/gc.rs:753`：`let seg = obj.map(|o| o.seg.as_str()).unwrap_or("");`
  - `crates/kvs3-kvcat/src/gc.rs:864`：`.s3_timeout(store.delete_objects(&bucket, &obj_keys))`
  - `crates/kvs3-kvcat/src/state.rs:894`：`// Re-publishing over a tombstone (re-write after GC).`
  - `crates/kvs3-kvcat/src/state.rs:1847`：`ObjState::Tomb { .. } => "tombstoned",`
  - `crates/kvs3-engine/src/put.rs:1585`：`// R2-11: busy/tombstoned is a skip, not a layer failure.`

### OR-22 — 修正后通过（medium → low）

- **核实后的行为**：load_all_persisted_checked 以加载时刻的 real_now_ms() 调用 replay_wal_for_ns（snapshot.rs:1125-1142）；apply_wal_to_ns 对每条 add 调 replay_add_present(m, now_ms)，对每条 remove 调 replay_remove(k, now_ms)；前者用 now_ms 同时作为 t_store 与 t_access，后者生成 Tomb{at_ms: now_ms}。WAL 的载荷是客户端协议的 Delta（adds 为 ObjMeta，removes 为字符串），结构上不携带任何时间戳，所以无法恢复原值。重启后最迟 300 s 的下一次全量持久化会把被重置的时间戳写进 state-latest。
- **子论点**：
  - [CONFIRMED] WAL 回放把回放时间当作 t_store 与 t_access —— snapshot.rs:212 → state.rs:786-788 → 830-831；hits 同时清零。
  - [CONFIRMED] WAL 回放把回放时间当作墓碑 at_ms —— snapshot.rs:215 → state.rs:791-793 → apply_tombstone（676）。
  - [CORRECTED] Temp TTL 重新起算、墓碑宽限延长、LRU 顺序污染 —— 只影响 WAL 覆盖窗口内的条目（上次全量 state-latest 之后的增量，默认不超过 300 s）；基态对象的 t_store、t_access、at_ms 随 Obj 持久化，不受影响。被回放的 add 本来就是最近 5 分钟内发布的对象，LRU 位置变化很小。R4 未提的同源问题更值得注意：purge 与 access 上报不写 delta（state.rs:741、1915-1956），回放会把已 purge 的墓碑重新带回并再次发起删除，最近一次全量持久化之后的访问热度全部丢失。
  - [CONFIRMED] 文档已承认未修复 —— docs/ops-runbook.md:120-122。
  - [CONFIRMED] 测试不断言时间戳 —— snapshot.rs:2297 断言基态 k1 的 t_store 为 100，2298 对 WAL 回放的 k2 只断言存在。
  - [CONFIRMED] 触发前提：每次 kvcat 重启且存在 WAL 增量 —— 正常关停会做全量持久化（main.rs:454-470）并清掉 WAL，所以实际只在非正常退出后出现。
- **已排查的缓解因素**：基态时间戳随 state-latest 持久化；WAL 窗口受 persist_full_interval_s（默认 300 s）与 WAL_MAX_OPS 200k、WAL_MAX_BYTES 32 MiB 限制；正常关停无 WAL 可回放；运维手册已注明。persist_full_interval_s=0 或全量持久化持续失败时，窗口不再受 300 s 约束。
- **对 R4 的修正**：1) 影响范围应限定为 WAL 窗口内的条目，且只在非正常退出后出现。2) 严重度下调为 low。3) LRU 污染的表述偏重，实际更大的热度损失来自 access 上报不持久化。4) 同一根因（WAL 复用客户端 Delta，purge、就地更新、访问都不入日志）还导致已 purge 的墓碑被回放复活并重复删除，R4 未列。
- **量化复算**：默认配置下每次崩溃重启：受影响的是最近不超过 300 s 内发布或墓碑的条目；Temp TTL 与墓碑宽限各被延长至多（300 s + 停机时长）。按每实例静态写入上限 125 MB/s 计，窗口内最多 37.5 GB/实例；按 kvcat 默认 w_avg ≈ 995.6 MB/s（20 × 7.68e12 × 0.7 ÷ (1.25 × 86400)）计，全舰队至多约 299 GB，占 153.6 TB 裸容量的 0.19%，且只多留一个 TTL 周期。如果在首次全量持久化（启动后 300 s）之前反复崩溃，同一窗口会被反复重置。
- **级别判断**：事实成立，但默认配置下影响面被 WAL 窗口限定为最近不超过 5 分钟的条目，后果是少量 Temp 对象与墓碑多存活一个周期，不丢数据、不影响正确性，而且已写入运维手册。只有关闭周期性全量持久化或出现崩溃循环时才接近 medium。
- **R4 修复建议评估**：adequate；更优修复：R4 的方向正确。更省的落地方式：不给客户端协议的 ObjMeta 逐条加时间戳，而是让 WAL 使用内部记录格式，每条 delta 带一个 at_ms（append_delta 的时刻，8 字节），回放时 t_store、t_access、Tomb.at_ms 都取该值，并取 min(at_ms, now) 保证回放不会延长寿命；同时为 purge 和就地元数据更新（seg/durability/mac）各加一种记录，访问热度按持久化周期合并成一条批量记录。旧 WAL 没有该字段时保持现行为。补三类测试：回放后时间戳等于原值；回放两次与回放一次等价；purge 过的键回放后不再出现。
- **需实测**：kill -9 kvcat 后重启，对比重启前后同一批 Temp 键的 t_store 与实际过期时刻、gc_due_backlog 的变化；统计回放后重复 DeleteObjects 的键数。
- **核验员证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:180-225`：`ns_state.replay_add_present(m, now_ms);`
  - `crates/kvs3-kvcat/src/snapshot.rs:180-225`：`ns_state.replay_remove(k, now_ms);`
  - `crates/kvs3-kvcat/src/state.rs:785-793`：`self.insert_present_impl(&meta.key, meta, now_ms, now_ms, false)`
  - `crates/kvs3-kvcat/src/state.rs:785-793`：`self.apply_tombstone(key, now_ms).is_some()`
  - `crates/kvs3-kvcat/src/state.rs:824-838`：`t_access: now_ms,`
  - `docs/ops-runbook.md:120-122`：`'t_store' may be reset to load time by WAL replay semantics, so temp TTL may effectively start`
  - `crates/kvs3-kvcat/src/snapshot.rs:2273-2300`：`assert!(ns.temp_index.iter().any(|(_, k)| k == "k2"));`
  - `crates/kvs3-kvcat/src/config.rs:111-116`：`fn d_persist_full_interval_s() -> u64 {`
- **批复官结论**（同意核验员）：代码事实成立，但基态对象的时间戳随 state-latest 持久化，受影响的只有最近一次全量持久化（默认 300 s）之后的增量，并且只在非正常退出后出现。后果是少量 temp 对象与墓碑多存活一个周期，不丢数据、不影响正确性，同意降为 low。
- **批复官修正**：认可一审的范围收窄与降级。同源的另一半问题是 purge、就地放置更新与访问热度都不进 WAL，应与时间戳一并修，否则只修时间戳不能让回放等价。
- **批复官建议的修复**：WAL 改用内部记录格式而不是复用客户端 Delta：每条记录带 8 字节 at_ms，回放取 min(at_ms, now)；为 purge 与就地元数据更新各加一种记录，访问热度按持久化周期合并成一条批量记录。测试断言：回放后时间戳等于原值、回放两次与一次等价、purge 过的键不再出现。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:212`：`ns_state.replay_add_present(m, now_ms);`
  - `crates/kvs3-kvcat/src/snapshot.rs:215`：`ns_state.replay_remove(k, now_ms);`
  - `crates/kvs3-kvcat/src/state.rs:787`：`self.insert_present_impl(&meta.key, meta, now_ms, now_ms, false)`
  - `crates/kvs3-kvcat/src/state.rs:741`：`// Deliberately no delta append: tombstone already broadcast the remove.`
  - `docs/ops-runbook.md:121`：`'t_store' may be reset to load time by WAL replay semantics, so temp TTL may effectively start`

### OR-23 — 修正后通过（medium）

- **核实后的行为**：enqueue_get（lib.rs:3456-3510）在 3469 行取得 queue 的 MutexGuard，3484-3488 行把 NaN/±Inf/<=0 换成 io.get_timeout_ms，其余有限正值原样进入 3503 行，此时 guard 仍存活。溢出 panic 使 queue 锁中毒，此后 dispatcher_loop、timer_loop、submit_*、drain、close 中的 queue.lock().unwrap() 全部 panic。全仓锁均为 std 锁加 unwrap，无恢复手段。

R4 未指出的两点后果：
(1) PyO3 把 #[pymethods] 内的 panic 转成 PanicException（BaseException 子类）。lookup 每次都走 read_ready→control.lock().unwrap()，因此 tier 调用路径会触及的 engine 锁一旦中毒，下一次 tier 调用的异常会越过 vLLM 的 except Exception，按 PyO3 文档语义结果是 EngineCore 进程退出，而不是冷层降级为 MISS（静态推断，未运行）。
(2) 后台循环由裸 handle.spawn 启动且无监督（lib.rs:2264-2296），panic 后永久消失。kvcat 进程在任务 panic 后不会退出，/v1/healthz 仍返回 ok，systemd 的 Restart=always 不会介入。
- **子论点**：
  - [CONFIRMED] enqueue_get 持有 queue 锁期间执行 Duration::from_secs_f64 与 Instant 加法，入口只校验 is_finite 且 >0 —— lib.rs:3469、3484-3488、3503；guard 在 3507 行才释放
  - [CONFIRMED] 极大有限值（如 1e300）会 panic —— std 文档明确；负数/NaN/Inf 已被入口替换为默认超时，不会 panic
  - [CONFIRMED] panic 使 Mutex 中毒，后续 lock().unwrap() 持续 panic；catch_unwind 不重建锁 —— lib.rs:3315-3326、3344-3355 只包 job future，其后 3329、3358 行仍 unwrap
  - [CORRECTED] 异常/恶意 Python 调用即可使引擎永久失效 —— 仓内非测试调用只有 3 处，全部 ≤50s，默认/模板部署不可达；后果应为 EngineCore 进程退出
  - [CONFIRMED] engine 与 kvcat 全部锁路径同模式，无恢复策略 —— engine 约 219 处、kvcat 约 110 处；中毒处理 0 处
  - [CORRECTED] row_bytes=0 仅在两侧配置均为 0 时成立 —— inner.row_bytes 直接取构造参数（lib.rs:3655），与 JSON 字段无关；Engine::new 无 >0 校验
- **已排查的缓解因素**：(1) deadline_s 的全部非测试调用方：vllm_tier.py:454/459（值来自 ReadPolicy.deadline_s，NaN/Inf 也会落回 cap；st 为 None 时用 deadline_cap_s，config.py:540-541 限制 cap<=50000ms）与 benches/loopback_bench.py:139（常量 30.0），不可能触发。
(2) 其它 FFI 入参由 validate_get_packed_layout/validate_packed_offsets 校验。
(3) select_next_job/expire_queued 等持锁段未见可达的 unwrap 或越界。
(4) release 构建未开 overflow-checks，整数回绕不 panic。
(5) kvcat 持锁段存在一个真实但低概率的触发点（V-CODE-2-A2）。
- **对 R4 的修正**：1) “异常/恶意 Python 调用即可使引擎永久失效”需限定：随附 tier 与 bench 不会传入越界值，默认/模板部署不可达；这是内部 FFI 的防御性缺口，同进程 Python 不是信任边界。
2) panic 阈值：Duration 溢出需 deadline_s ≥ 2^64 s ≈ 1.845e19；Linux 上 Instant 加法约在 9.22e18 s 处溢出（依据 std 以 i64 秒表示的实现推断，未运行）。
3) 后果应写为 EngineCore 进程退出，而非仅引擎失效。
4) row_bytes：不是“两侧均为 0 才成立”，而是构造参数为 0 即成立；cfg.row_bytes 只被赋值，未见非测试代码读取。
5) R4 行号核对无误。
- **量化复算**：随附调用方的 deadline 上界 50s，与约 9.2e18s 的阈值相差约 1.8e17 倍。
锁点数量（.lock()/.read()/.write() 后接 .unwrap() 的非测试调用点）：engine lib.rs 160、get.rs 36、put.rs 19、metrics.rs 4，共 219；kvcat state.rs 62、gc.rs 28、reconcile.rs 8、snapshot.rs 8、main.rs 4，共 110。中毒处理点 0。
- **级别判断**：deadline 这一触发点在默认/模板部署不可达，单看属 low。但“任何持锁 panic → 组件永久不可用且不自愈”是 engine 与 kvcat 共有的结构性缺口，kvcat 侧还有一个真实的低概率触发点。影响面大但需另一缺陷触发，维持 medium。
- **R4 修复建议评估**：insufficient；更优修复：engine：
(a) 取锁之前校验并钳制 deadline_s，用 Duration::try_from_secs_f64 + Instant::checked_add；Engine::new 校验 row_bytes>0。
(b) 换成无中毒语义的 parking_lot，与 OR-17 的减锁合并实施。
(c) 所有 #[pymethods] 入口加统一 catch_unwind 边界：panic 时置 engine_failed、read_ready/write_ready 返回 false、engine_panics_total 加一，使冷层故障降级为 MISS 而不是带垮 EngineCore。
(d) 后台循环经监督器启动，panic 后退避重启并计数。

kvcat：
(e) 不建议用 into_inner 盲目恢复：持锁 panic 时索引/引用计数可能半更新并经 WAL 落盘。有 WAL 的有状态服务应采用 crash-only，panic 后 abort，由 systemd 重启并回放 WAL。注意 Cargo 的 panic 设置按 profile 生效，不能按 package 覆盖；engine 嵌在 vLLM 进程内绝不能 abort，因此应在 kvcat 的 main 中装 panic hook 后 abort，或使用独立 profile。
(f) 修掉 ensure_ns+unwrap 的 TOCTOU。
(g) 增加 /v1/readyz，反映关键锁与各后台循环心跳，供探针与 watchdog 使用。
- **需实测**：(1) Rust 单测：submit_get(deadline_s=1e19) 与 1e300，确认 panic 位置及之后 poll/submit 的行为。
(2) 故障注入：在持 control 锁处 panic，观察 vLLM EngineCore 是否退出。
(3) kvcat 在持 namespaces 写锁处 panic，确认进程存活、healthz=ok、数据面全部失败。
- **核验员证据**：
  - `crates/kvs3-engine/src/lib.rs:3469`：`let mut q = self.inner.queue.lock().unwrap();`
  - `crates/kvs3-engine/src/lib.rs:3484-3485`：`let deadline_secs = if deadline_s.is_finite() && deadline_s > 0.0 {`
  - `crates/kvs3-engine/src/lib.rs:3503`：`deadline: now + Duration::from_secs_f64(deadline_secs),`
  - `python/kvs3/policies.py:61-62`：`d = max(floor_s, min(cap_s, rp.deadline_beta * trec))`
  - `crates/kvs3-engine/src/lib.rs:3315-3329`：`let mut q = inner2.queue.lock().unwrap();`
  - `crates/kvs3-engine/src/lib.rs:1295`：`let ctrl = self.control.lock().unwrap();`
  - `crates/kvs3-kvcat/src/api.rs:88-89`：`Json(json!({"status": "ok"}))`
  - （不存在性）`crates/`：grep -rn "unwrap_or_else(\|e\| e.into_inner\\|PoisonError\\|parking_lot" crates Cargo.toml Cargo.lock → 无输出（exit=1）；grep -n "panic\\|overflow-checks" Cargo.toml crates/*/Cargo.toml → 无输出（exit=1）；全仓仅 lib.rs:3316、3345 两处 catch_unwind，无 panic hook
- **批复官结论**（同意核验员）：deadline 触发点对随附调用方不可达（上限 50 s，离溢出差约 17 个数量级），单看是 low；但 engine 与 kvcat 都没有任何中毒恢复、后台任务监督或能反映状态的健康检查，任何一次持锁 panic 都会让组件静默失效且不自愈。kvcat 侧还有一个真实的低概率触发点（V-CODE-2-A2）。结构性缺口影响面大、触发需另一缺陷，维持 medium。
- **批复官修正**：认可一审：“异常 Python 调用即可使引擎永久失效”应限定为直接误用 _native 的场景；PyO3 把 Rust panic 转成 BaseException 子类，后果是 EngineCore 退出而不是冷层降级；row_bytes=0 取决于构造参数。
- **批复官建议的修复**：引擎：取锁前校验并夹取 deadline（try_from_secs_f64 加 checked_add），换无中毒语义的 parking_lot（与 OR-17 减锁一起做），所有 #[pymethods] 入口加统一 panic 边界，panic 时置 engine_failed 并让 lookup 走 MISS，后台循环由监督器重启并计数。kvcat：有 WAL 的有状态服务采用 crash-only，panic hook 直接 abort 由 systemd 重启回放；不要用 into_inner 带着半更新状态继续；增加反映锁与各循环心跳的 readyz。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:3484`：`let deadline_secs = if deadline_s.is_finite() && deadline_s > 0.0 {`
  - `crates/kvs3-engine/src/lib.rs:3503`：`deadline: now + Duration::from_secs_f64(deadline_secs),`
  - `python/kvs3/policies.py:62`：`d = max(floor_s, min(cap_s, rp.deadline_beta * trec))`
  - `crates/kvs3-engine/src/lib.rs:3315`：`let comp = std::panic::AssertUnwindSafe(get::run_get_job(inner2.clone(), job))`
  - `crates/kvs3-kvcat/src/api.rs:89`：`Json(json!({"status": "ok"}))`
  - （不存在性）`crates/`：命令：grep -rn "PoisonError\\|parking_lot\\|panic::set_hook" crates → 无输出；.lock()/.read()/.write() 后接 .unwrap() 的非测试调用点我复数得 engine 219 处、kvcat 110 处

### OR-24 — 修正后通过（medium → low）

- **核实后的行为**：(1) EngineConfig 及其嵌套结构忽略未知字段，parse 不校验 endpoints/bucket 非空。但生产中唯一的配置来源是 Python TierConfig.to_json()，而 TierConfig.parse 逐层拒绝未知键并要求 endpoints 非空、桶名匹配正则，运维侧 typo 会被 Python 拦下。to_json 会发送 6 个 EngineConfig 未声明的顶层键：type、module_path、locality、enable_kv_events、backpressure、read_policy。
(2) 空 endpoints 不会 panic：endpoint() 只在 4 处被调用，全部有保护，空列表时统一返回 no endpoint 错误。
(3) kvcat validate（config.rs:326-405）校验了 usage_source，但不校验 write_meter_source、verify_max_queue（为 0 时 state.rs:2001 丢弃新的核实请求，仅计 verify_queue_dropped_total）、temp_bucket 桶名，以及三个浮点字段的有限性与符号。
(4) _get_float 的范围判断对 NaN 恒为 False，json.dumps 默认输出 NaN 字面量，Rust 侧解析报错、启动失败。这是 fail-closed，但报错不可读。
- **子论点**：
  - [CONFIRMED] EngineConfig 仅 serde(default)，无 deny_unknown_fields —— engine config.rs:303-305
  - [CONFIRMED] Rust 侧 endpoints/bucket 可为空，只有 Python 拦截 —— parse（330-459）无非空检查；Python config.py:446-454 拦截
  - [REFUTED] 空 endpoints 在 endpoint() 的 % len 处运行时 panic —— 4 个调用点全部被循环上界或显式判空保护，空列表时返回 no endpoint 错误
  - [CONFIRMED] kvcat validate 不校验 write_meter_source / verify_max_queue / temp_bucket —— dwpd_budget、w_avg_bytes_per_s、ec_factor 三个浮点字段同样未校验
  - [CONFIRMED] Python _get_float 对 NaN 放行，to_json 后被 Rust serde 拒绝，表现为启动失败 —— config.py:92、397 属实；serde_json 拒绝 NaN 字面量为库行为，未运行验证
  - [CORRECTED] （建议）Rust 配置直接加 deny_unknown_fields —— 直接加在顶层会拒绝 Python 自己生成的 6 个键，导致启动失败
- **已排查的缓解因素**：(1) Python 层先于 Rust 拦截未知键、空 endpoints、桶名、枚举与范围。
(2) grep self.endpoint() 仅 1596、1713、1818、1903 四行，全部有保护；kvcat 只传单个 endpoint 且 validate 要求非空。
(3) kvcat 模板显式设 write_meter_source=smart_log，未设 verify_max_queue，默认值合法。
(4) tests/engine 用真实 _native.Engine(cfg.to_json()) 构造，能捕获解析失败，但没有键集合一致性测试。
(5) 三方已有真实漂移（V-CODE-2-A5）。
- **对 R4 的修正**：1) “空 endpoints 到 endpoint() 的 % len 处运行时 panic”不成立，应删除；实际表现是每次 S3 调用返回 no endpoint 错误。
2) “typo 被静默吸收”不适用于运维输入（Python 先行严格校验），只适用于直接构造 _native.Engine 的测试/工具，以及 Python 与 Rust 之间的字段漂移。
3) 建议“Rust 配置加 deny_unknown_fields”不能直接加在顶层。
4) 可补充：kvcat 三个浮点字段无有限性/符号校验；Python 的 temp_bucket 不做桶名正则校验（config.py:601-609），与 bucket 不一致。
- **量化复算**：to_json 顶层键 26 个，EngineConfig 字段 20 个，差集 6 个：顶层直接加 deny_unknown_fields 会使每次启动都失败。endpoint() 调用点 4 个，受保护 4 个。
- **级别判断**：唯一被描述为运行时 panic 的子项不成立。其余缺口要么启动期 fail-closed，要么只在运维显式写入异常值时出现且有指标，要么等价于默认行为；engine 侧由严格的 Python 层兜底。影响很小，但修复成本低，建议随计划处理。
- **R4 修复建议评估**：insufficient；更优修复：(1) 以 Python schema 为唯一权威，to_json 只输出引擎消费的字段并带 schema_version；之后 Rust 结构加 deny_unknown_fields，并在 parse 中补 endpoints/bucket 非空、数值上界与 row_bytes 校验。
(2) CI 用构建出的 wheel 做跨语言契约测试：默认配置与全字段配置都能被 Rust 解析，键集合一一对应；文档字段表由同一 schema 生成。
(3) Python：_get_float 加 math.isfinite，json.dumps 传 allow_nan=False，temp_bucket 复用 _BUCKET_RE。
(4) kvcat：write_meter_source 枚举校验；verify_max_queue>=1（或明确定义 0 的语义）；桶名与 s3_endpoint 格式校验；浮点字段有限且在合理范围；提供 kvcat --check-config 供部署前置检查。
- **需实测**：(1) Rust 单测：endpoints 为空时调用 get/put/list/get_range_into，断言返回错误而非 panic。
(2) Python：deadline_beta 取 NaN 走 parse→_native.Engine，记录报错文本。
(3) kvcat 以错误的 write_meter_source 与 verify_max_queue=0 启动并观察。
- **核验员证据**：
  - `crates/kvs3-engine/src/config.rs:303-305`：`#[serde(default)]`
  - `python/kvs3/config.py:307-309`：`"module_path": self.module_path,`
  - `crates/kvs3-common/src/s3/http1.rs:1547-1550`：`let i = self.rr.fetch_add(1, Ordering::Relaxed) % n;`
  - `crates/kvs3-common/src/s3/http1.rs:1593-1596`：`for attempt in 0..attempts {`
  - `crates/kvs3-common/src/s3/http1.rs:1711-1713`：`for _ in 0..attempts {`
  - `crates/kvs3-common/src/s3/http1.rs:1803-1806`：`if attempts == 0 {`
  - `crates/kvs3-common/src/s3/http1.rs:1894-1895`：`if self.endpoints.is_empty() {`
  - `python/kvs3/config.py:92`：`if val < lo or (hi is not None and val > hi):`
- **批复官结论**（同意核验员）：唯一被描述为运行时 panic 的子项不成立：endpoint() 的 4 个调用点我逐个打开，全部被循环上界或判空保护，空列表返回 no endpoint 错误。其余缺口要么启动期 fail-closed（NaN 被 serde 拒绝），要么由严格的 Python 层先拦截。影响很小但修复便宜，low。
- **批复官修正**：认可一审：删除“空 endpoints 运行时 panic”；“typo 静默吸收”只适用于直接构造 _native.Engine 的工具与跨语言字段漂移（已有实例 write_burst_bytes，见 V-CODE-2-A5）；不能直接在 EngineConfig 顶层加 deny_unknown_fields。
- **批复官建议的修复**：以 Python schema 为唯一权威，to_json 只输出引擎消费的字段并带 schema_version，之后 Rust 侧再加 deny_unknown_fields 与非空、上界校验；CI 用构建出的 wheel 做键集合一一对应的契约测试。_get_float 加 math.isfinite，json.dumps 传 allow_nan=False。kvcat 补 write_meter_source 枚举、verify_max_queue 下限、浮点有限性，并提供 --check-config。
- **批复官证据**：
  - `crates/kvs3-common/src/s3/http1.rs:1549`：`let i = self.rr.fetch_add(1, Ordering::Relaxed) % n;`
  - `crates/kvs3-common/src/s3/http1.rs:1595`：`for attempt in 0..attempts {`
  - `crates/kvs3-common/src/s3/http1.rs:1804`：`if attempts == 0 {`
  - `crates/kvs3-common/src/s3/http1.rs:1894`：`if self.endpoints.is_empty() {`
  - `python/kvs3/config.py:92`：`if val < lo or (hi is not None and val > hi):`
  - `python/kvs3/config.py:308`：`"module_path": self.module_path,`

### OR-25 — 修正后通过（medium → low）

- **核实后的行为**：start（lib.rs:3704-3780）在 allow_threads 闭包内依次：started.load；建 runtime、写 rt_handle；非 http 模式注册 RDMA transport；写 slot_region；spawn dispatcher。startup_probe==fail 时 block_on(initial_init)，失败只清 rt_handle 并 shutdown_background。成功后才存 self.runtime 并置 started。

因此两个线程并发 start 都可能通过检查，后写入者覆盖 rt_handle/slot_region，并在 3775 行 drop 掉先前的 Runtime。spawn_loops 由 loops_started.swap 保护只执行一次，若循环恰好 spawn 在被 drop 的 runtime 上则永久消失。

close 有 closed.swap 幂等保护：取消排队作业、等待 active_jobs==0、限时 1s 刷 publish、清 RDMA transport 与 slot_region、shutdown_timeout(2s)，全程不调用 await_rdma_releases。
- **子论点**：
  - [CONFIRMED] start 在释放 GIL 的闭包内 started.load→构建 runtime→started.store，非原子 —— lib.rs:3723-3726、3776
  - [CONFIRMED] 并发 start 可产生双 runtime/双 dispatcher —— 代码层成立；但随附 tier 只调用一次 start，不可达
  - [CONFIRMED] 二次 start 静默忽略新 region —— lib.rs:3724-3726 直接返回 Ok(())
  - [CORRECTED] startup_probe=fail 失败时 slot_region/dispatcher 已残留 —— 残留的是 slot_region 与 R4 漏掉的 RDMA transport；dispatcher 随 shutdown_background 被取消
  - [CONFIRMED] 无 impl Drop for Engine —— 但 tokio Runtime 的 Drop 会关停调度器并丢弃任务，缺的是优雅关闭
  - [CONFIRMED] close 不等待 RDMA release 窗口 —— close（4309-4359）未调用 await_rdma_releases；随附 tier 的 shutdown 先 drain_jobs（含 await_releases）再 close
- **已排查的缓解因素**：(1) 是否并发/重复 start：_bg_started 守卫；vLLM 0.35.0 没有 start_background_init 钩子（grep 无结果），由 tier 的 __init__ 调用一次。
(2) shutdown 顺序：_closed 守卫，先 drain_jobs（内含 await_releases）再 close 再释放 memoryview。
(3) probe 失败后 tier 构造抛错，vLLM 启动失败。
(4) 无 Drop 时的资源去向：tokio 1.55.0 的 Runtime Drop 关停调度器，NixlRdmaTransport 自带 Drop。
结论：各子问题在随附集成中都没有可达触发路径。
- **对 R4 的修正**：1) “slot_region/dispatcher 已残留”需更正：残留的是 slot_region 与 RDMA transport 注册，dispatcher 已随 runtime 关停。
2) “无 Drop 兜底”应限定为缺少优雅关闭（publish 刷新、RDMA 窗口等待、告警）。
3) 应补充可达性：需直接误用 _native.Engine 才会出现。
4) R4 行号核对无误。
- **量化复算**：close 最长阻塞约等于活跃作业的最长截止期（GET ≤50s、PUT 默认 ≤20s）加 1s publish 刷新加 2s runtime 关闭。若在 close 内补 await_rdma_releases，默认配置最坏再加 60s+5s=65s。
- **级别判断**：代码事实全部成立，但仓内唯一调用方用法正确，默认/模板部署无触发路径。属于内部 API 的健壮性加固。
- **R4 修复建议评估**：adequate；更优修复：在 R4 建议基础上细化：
(1) 单一原子状态机 Created→Starting→Started→Closing→Closed，以 compare_exchange 进入 Starting；失败路径统一回滚 slot_region、RDMA transport、rt_handle、runtime；Started 后再次 start 且 region 不同应返回错误。
(2) close 顺序：取消排队→等待 active→有界等待 RDMA release 并注销内存注册→清 slot_region→关 runtime，并输出指标。
(3) Drop 只做非阻塞兜底，不要在持 GIL 的析构里 block_on。
(4) Python shutdown 用 try/finally：当前 drain_jobs 只捕获 Exception，抛出 PanicException 时会跳过 close 与 view.release。
- **需实测**：loom 或多线程压力测试并发调用 start/close；RDMA 环境下构造 uncertain GET 后直接 close 并释放缓冲区，用 ASAN 与 UCX 日志确认是否有迟到写入。
- **核验员证据**：
  - `crates/kvs3-engine/src/lib.rs:3724-3725`：`if inner.started.load(Ordering::SeqCst) {`
  - `crates/kvs3-engine/src/lib.rs:3776`：`inner.started.store(true, Ordering::SeqCst);`
  - `crates/kvs3-engine/src/lib.rs:3762-3763`：`*inner.slot_region.write().unwrap() = Some(region);`
  - `crates/kvs3-engine/src/lib.rs:3766-3769`：`rt.shutdown_background();`
  - `crates/kvs3-engine/src/lib.rs:3749`：`Some(t) => inner.set_rdma_transport(t),`
  - `crates/kvs3-engine/src/lib.rs:4351-4353`：`inner.clear_rdma_transport();`
  - `python/kvs3/vllm_tier.py:273-275`：`if getattr(self, "_bg_started", False):`
  - `python/kvs3/vllm_tier.py:687`：`self._eng.await_releases()`
- **批复官结论**（同意核验员）：非原子 start、失败不完整回滚、close 不等待 RDMA 窗口都是事实，但仓内唯一调用方只 start 一次、shutdown 先 drain，默认与模板部署没有可达触发路径。属于内部 API 的健壮性加固，low。
- **批复官修正**：认可一审：失败后残留的是 slot_region 与 RDMA transport，dispatcher 随 runtime 关停；tokio Runtime 自带 Drop，缺的是优雅关闭。
- **批复官建议的修复**：单一原子状态机 Created→Starting→Started→Closing→Closed，compare_exchange 进入 Starting，失败统一回滚，重复 start 且 region 不同时返回错误；close 内有界等待 RDMA 窗口并注销注册后再清 region；Drop 只做非阻塞兜底。Python shutdown 用 try/finally，保证 PanicException 时也会 close 与释放视图。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:3724`：`if inner.started.load(Ordering::SeqCst) {`
  - `crates/kvs3-engine/src/lib.rs:3776`：`inner.started.store(true, Ordering::SeqCst);`
  - `crates/kvs3-engine/src/lib.rs:3749`：`Some(t) => inner.set_rdma_transport(t),`
  - `crates/kvs3-engine/src/lib.rs:4351`：`inner.clear_rdma_transport();`
  - `python/kvs3/vllm_tier.py:273`：`if getattr(self, "_bg_started", False):`
  - `python/kvs3/vllm_tier.py:687`：`self._eng.await_releases()`

### OR-26 — 修正后通过（medium）

- **核实后的行为**：benches/loopback_bench.py 用真实 _native 引擎对本机 mocks3 做 PUT/GET：配置里没有 segment 和 rdma，PUT 走 submit_put 加 JSON meta，GET 走非 packed 的 submit_get，每个 job 1 个 key；每提交一批（默认 8 个）就等整批完成（批同步而不是滑动窗口），等待循环每轮 poll 后睡 0.2ms；默认用的是 target/debug/mocks3（harness.py:19-20），profile_segments.py 在 target/release/mocks3 存在时自动改用（:357-358），它的 loopback 默认 16 个对象、2 轮、取最小值。mocks3 侧：GET 先在全局 Mutex 内克隆整个对象，再克隆一次 body，共两次整对象拷贝；PUT 在同一把全局锁内克隆旧版本、对整个 body 算 MD5、再克隆入表，并把旧版本永久留在 writes 里。profile_segments.py 的 tier_lookup 用的是继承 FakeEngine 的 CountingEngine。仓库里没有任何基准结果文件；能在仓库内核实的“非 HEAD”证据是开发者文档自述实测基于 adf7b34，同一份文档还写着当时 RDMA 未实现。
- **子论点**：
  - [UNVERIFIABLE] benches/results 下 4 个结果文件的 build_id（32b6a4e/91ca0ab/91ca0ab/adf7b34）均非 HEAD —— 这 4 个文件不在仓库里：benches/ 下只有 4 个脚本，benches/results/ 被 .gitignore:9 忽略。它们是评审者本机的未跟踪文件，无法由仓库核实。
  - [CORRECTED] 现有性能数字不是在当前 HEAD 上测得的 —— 结论成立，但证据应换成仓库内可核实的：dev-docs/R3_RESIDUAL_EVALUATION_2026-12-23.md:3 自述实测基于 HEAD adf7b34，同文第 46 行还写着 RDMA 未实现，而当前 rdma.rs 已是 650 行实现；GitHub 运行记录显示 adf7b346dc 是第 2 次 push，其后到 7def267 还有 11 次 push（含 RDMA GET、multipart RDMA PUT、kvcat WAL、store 合并）。
  - [CORRECTED] GET 数字受 mocks3 双重拷贝污染 —— 每次 GET 确实有两次整对象拷贝，但位置是 memory.rs:96-103（get_sync 在全局 Mutex 内 cloned）和 api.rs:299；R4 引的 api.rs:306 只在带 Range 的请求上执行，基准不走这条路径。
  - [CONFIRMED] 计时受 0.2ms 轮询污染 —— loopback_bench.py:99-100。影响大小取决于行大小：1MiB 约 6–10%，4MiB 约 2%（估算，见 quantification）。另外窗口是批同步的（整批完成才提交下一批），吞吐被每批最慢的一个拖住。
  - [CONFIRMED] 基准走 legacy JSON PUT，未启用 segment/RDMA —— loopback_bench.py:47-59 的配置没有 segment_max_chunks 和 rdma；:116-117 用 submit_put 加 JSON meta；:139 用非 packed 的 submit_get；每个 job 只有 1 个 key。生产路径使用的 submit_put_typed、submit_get_packed 和 segment 合并都没有被基准覆盖。
  - [CONFIRMED] tier_lookup 基准用 FakeEngine（文件内自认） —— profile_segments.py:126、:297。
  - [UNVERIFIABLE] 具体数字 3.51/4.15 GiB/s、0.278ms/对象 —— 原始 JSON 不在仓库。仓库内只有 R3_PROFILE_2026-12-23.md:10 的区间（1MiB 0.17–0.28ms/obj=3.5–5.9GiB/s；4MiB 0.68–0.94ms/obj=4.2–5.8GiB/s），R4 的数字落在区间下沿且算术自洽。
- **已排查的缓解因素**：查了：是否有随仓库提交的结果或基线（无）；基准是否提供 segment、RDMA、packed FFI 或多键 job 场景（无）；是否有 Rust 侧的 criterion 或 [[bench]] 目标（无）；计时是否已排除 Python 侧校验（是，:151-157 已移出计时区，这是 12-23 修过的旧污染）；mocks3 是否有零拷贝或无锁的读取路径（无）；开发者文档是否自认局限（R3_PROFILE 第 52、79 行自认 loopback 受 mocks3 拷贝影响，第 49 行自认 PUT 瓶颈是 mocks3 的 MD5）。
- **对 R4 的修正**：1) R4 列为 “Verified evidence” 的 4 个 benches/results/*.json 不在仓库内，build_id 无法由仓库核实；应改用开发者文档自述的 adf7b34 和提交序列作为证据。2) 两次拷贝的位置应为 memory.rs:96-103（全局锁内）和 api.rs:299；api.rs:306 不在基准路径上。3) R4 只讲了 GET，漏掉 PUT：PUT 的 0.50–0.52GiB/s 测到的是 mocks3 全局锁内的单线程 MD5，不是引擎。4) 漏掉统计与负载形状问题：16 个对象 2 轮取最优、批同步窗口、行大小 1/4MiB（生产 16–20MiB）、每个 job 1 个键（生产每请求 1024–2048 键）、loopback_bench.py 默认用 debug 版 mocks3。5) 修复建议里的“用完成回调计时”不可行：引擎是轮询接口，没有回调；应改用 Completion 上引擎侧的 seconds/finished_at 时间戳。
- **量化复算**：轮询误差（估算）：名义睡眠 0.2ms，Linux 上实际约 0.25ms；批同步下每批额外等待均值约 0.13ms、最大约 0.25ms。1MiB、batch=8 时每批耗时 8×(0.17~0.28)=1.36~2.24ms，误差均值约 6–10%，最坏约 11–18%；4MiB（每批 5.4~7.5ms）约 2%。mock 拷贝（估算）：每次 GET 用户态 memcpy 2N 字节，N=20MiB 时为 40MiB，其中一半在全局锁内；按 5–10GB/s 的 memcpy 带宽，20MiB 行仅持锁拷贝就要 2–4ms，mocks3 的 GET 上限约 5–10GiB/s，已与 11.5GB/s 的链路同量级。PUT：纯 Rust MD5 约 0.5–0.7GiB/s 且在全局锁内，与开发者实测的 0.50–0.52GiB/s 吻合，比约 10.7GiB/s 的线速低约 20 倍。算术核对：1MiB/0.278ms=3.51GiB/s；4MiB/4.15GiB/s=0.94ms，与文档区间一致。
- **级别判断**：维持 medium：它不改变运行时行为，属于度量与证据缺口。但它是所有效率类条目能否被验证、能否防回归的前提，后续计划应把“可信的基准体系”排在效率轨道最前面。
- **R4 修复建议评估**：insufficient；更优修复：“在 HEAD 重跑并断言 build_id”只是起点，建议建立一套基准体系：(1) 后端分级：新增零拷贝的基准用服务器（预生成 body，用引用计数的 Bytes 发送；PUT 直接丢弃或流式校验；无全局锁、不算 MD5）测引擎上限；真实 RustFS 单机测端到端；mocks3 只用于正确性。(2) 驱动：用 Rust 写的压测程序直接走 submit_get_packed/submit_put_typed，滑动窗口并发，用引擎侧时间戳（Completion.seconds/finished_at）统计 p50/p99/p999，不依赖 Python 轮询的墙钟；Python 层单独测 lookup/submit/get_finished_jobs 在调度线程上的占用（每请求 1024–2048 键）。(3) 场景贴合负载：16/20MiB 行；每 job 1/8/64/1024 键；inflight 8/32；segment 打包加 Range GET；RDMA（功能性基准可用 RustFS 文档提到的 UCX_TLS=tcp,self 软件回环，性能基准用真实 RDMA 网卡）；4/16 个实例共享 kvcat；同时采集 perf stat，换算每 GB/s 所需核数。(4) 可追溯与回归门禁：结果 JSON 必须包含 build_id（不等于 HEAD 则脚本失败）、配置哈希、CPU/内核/网卡信息和命令行；小体积基线入库；在固定 runner 上做相对回归阈值（例如超过 10% 告警、超过 20% 失败），nightly 画趋势——RustFS 的 hotpath-recurring-benchmark workflow 是每天跑、与上一次对比的做法，可参考。(5) 统计方法：每个场景至少 30 秒或足够多的迭代，报告中位数和分位数，不取 2 轮中的最优值。
- **需实测**：在 HEAD 构建上：(a) 压测时对 mocks3 进程做 perf top，确认 memcpy/MD5/锁等待占比；(b) 对比 mocks3 的 /_mock/stats 服务端 p50 与引擎 Completion.seconds；(c) 同一场景换成零拷贝的 sink 后端和真实 RustFS 复测；(d) 用 20MiB 行、inflight 32、每 job 多键测 GET/PUT 的 GiB/s 与 p99。
- **核验员证据**：
  - （不存在性）`benches/`：命令 `ls benches` 输出只有 g0_quick.sh、loopback_bench.py、profile_segments.py、run_g0.sh；`find . -type d \( -name results -o -name reports \)` 无输出；`find . -name 'loopback-*.json' -o -name 'profile-*.json'` 无输出。
  - `.gitignore:9`：`benches/results/`
  - `dev-docs/R3_RESIDUAL_EVALUATION_2026-12-23.md:3`：`下表的“性能影响”均按 HEAD 'adf7b34' 的实现与实测，不沿用被污染的旧 loopback 数字。`
  - `dev-docs/R3_RESIDUAL_EVALUATION_2026-12-23.md:46`：`RDMA 未实现（'rdma.rs' 桩、'release_token:0'、'await_releases' 空）`
  - `benches/loopback_bench.py:99-100`：`time.sleep(0.0002)`
  - `benches/loopback_bench.py:116-117`：`self.eng.submit_put(jid, [slot], [key], meta)`
  - `crates/kvs3-common/src/s3/memory.rs:96-103`：`pub fn get_sync(&self, bucket: &str, key: &str) -> Option<StoredObject> {`
  - `crates/kvs3-mocks3/src/api.rs:299`：`let mut body = obj.body.clone();`
- **批复官结论**（同意核验员）：loopback_bench.py 的结构我逐行读过：配置不含 segment 与 rdma；PUT 走 submit_put 加 JSON meta，GET 走非 packed 的 submit_get，每 job 1 键；每提交一批就等整批完成（批同步而非滑动窗口），等待循环每轮睡 0.2 ms；默认 1 MiB 行、64 个对象、3 轮取最小值；只在有失败时返回非 0。mocks3 侧 GET 先在全局 Mutex 内克隆整个对象再克隆一次 body；PUT 在同一把锁内克隆旧版本、对整个 body 算 MD5、再克隆入表。仓库内没有任何基准结果文件；能在仓库内核实的「非 HEAD」证据是开发者文档自述实测基于 adf7b34（同文还写着当时 RDMA 未实现）。因此现有数字既不是 HEAD 的，也主要反映 mock 自身。维持 medium：不改变运行时行为，但它是所有效率类条目能否被验证与防回归的前提。
- **批复官修正**：1) R4 列为证据的 4 个 benches/results/*.json 不在仓库，build_id 无法由仓库核实，应改用 R3_RESIDUAL_EVALUATION:3 自述的 adf7b34 与提交序列。2) 两次拷贝的位置是 memory.rs:96-103（全局锁内）与 api.rs:299；R4 引的 api.rs:306 不在基准路径上。3) R4 漏掉 PUT：0.50–0.52 GiB/s 测到的是 mocks3 全局锁内的单线程 MD5。4) 漏掉统计与负载形状问题：批同步窗口、取多轮最小值、行 1/4 MiB、每 job 1 键、非 packed/非 typed FFI、loopback_bench 默认使用 debug 版 mocks3。5) 「用完成回调计时」不可行（引擎是轮询接口），应使用 Completion 的引擎侧时间戳。6) 3.51/4.15 GiB/s 等具体数字无法由仓库核实，只与 R3_PROFILE:10 的区间自洽。
- **批复官建议的修复**：建立分级基准体系，而不是只重跑：(1) 后端分级：新增零拷贝基准服务器（预生成 body、引用计数发送、PUT 直接丢弃或流式校验、无全局锁、不算 MD5）测引擎上限；真实 RustFS 单机测端到端；mocks3 只用于正确性。(2) 驱动：Rust 压测程序直接走 submit_get_packed/submit_put_typed，滑动窗口并发，用引擎侧时间戳统计 p50/p99/p99.9，同时采集 CPU 秒/GiB 与每对象分配次数；Python 层单独测 1024/2048 键的 lookup/submit/get_finished_jobs 在调度线程上的 ns/key。(3) 场景贴合负载：16/20 MiB 行，每 job 1/8/64/1024 键，inflight 8/32，segment 加 Range GET，RDMA（功能用 UCX_TLS=tcp,self 回环，性能用真实网卡），4/16 实例共享 kvcat。(4) 可追溯与门禁：结果 JSON 必须包含 build_id（不等于 HEAD 即失败）、配置哈希、硬件与命令行；小体积基线入库；固定裸机 runner 上稳态不少于 30 秒，超过经噪声标定的容差（约 3%）即失败，nightly 画趋势。(5) 报告中位数与分位数，不取最优值。目标值：单实例 GET 不低于 10 GB/s，调度线程不高于 1 µs/key。
- **批复官证据**：
  - （不存在性）`benches/`：命令 `ls -la benches`：只有 g0_quick.sh、loopback_bench.py、profile_segments.py、run_g0.sh 四个脚本，没有 results 目录或任何结果 JSON
  - `.gitignore:9`：`benches/results/`
  - `dev-docs/R3_RESIDUAL_EVALUATION_2026-12-23.md:3`：`下表的“性能影响”均按 HEAD 'adf7b34' 的实现与实测，不沿用被污染的旧 loopback 数字。`
  - `benches/loopback_bench.py:100`：`time.sleep(0.0002)`
  - `benches/loopback_bench.py:117`：`self.eng.submit_put(jid, [slot], [key], meta)`
  - `benches/loopback_bench.py:139`：`self.eng.submit_get(jid, [slot], [key], [4], [b""], self.row_bytes, 30.0)`

### OR-27 — 修正后通过（medium → low）

- **核实后的行为**：RustFSKVTier.lookup()（vllm_tier.py:320-390）每键固定执行：_req.get、_can_read()、一次 FFI self._eng.read_ready()（取引擎 control 与 breaker 两把互斥锁）、ctx.get_offload_key_position、decided.get；首次判定时查 present_batch（整前缀一次 packed FFI 后的 dict），命中则调用 _metrics.inc 并经 _labels_key 做 tuple(sorted(...))。lookup_probe 只在三种情况下被调用：已判 True 的键复查 absent、判 False 的键查 tentative、缓存为 False 的键复查；首轮 HIT 键不调用。is_tentative_key 用短路 &&，只有键确实在 tentative 表里才会继续做 removes/maybe_present/absent/cooldown 探测。prefix_info 以 (id(positions), len(positions)) 为缓存签名，字典长度一变就整体重算（sorted 加 5 个 O(P) 结构）。vLLM 0.35.0 的 update_offload_keys() 在首次 lookup 前一次性登记全部已有 block hash 的键，此后只在 decode 期间每生成一个 chunk 增加一个键。_count_inflight 是对 _jobs 的全量生成器求和。
- **子论点**：
  - [CONFIRMED] 每键 metrics 标签 tuple 构造 —— 每个 HIT 键一次 inc：新建 dict 并经 _labels_key 做 tuple(sorted(...))（vllm_tier.py:367；metrics.py:208-211、226-228）。
  - [CORRECTED] lookup_probe 内 is_tentative 重复 presence 探测 —— is_tentative_key 用短路 &&（presence.rs:521-525），只有键确实在 tentative 表中才会重复探测，常态只是一次 HashMap 查找；且首轮 HIT 键根本不调用 lookup_probe。
  - [CORRECTED] prefix_info 缓存键 (id,len) 使 prefix 增长时 O(P) 全量重算，整请求 O(P²) —— 缓存键与重算成立；但 vLLM 0.35.0 在首次 lookup 前一次性登记 prompt 全部键（state.py:323-335），prompt-only 模板每请求约 1-2 次重算；session-pool 模板为每个 decode chunk 一次，即 O(G·P)。
  - [CONFIRMED] _count_inflight 每次 submit、每条 completion O(J) 扫描 —— vllm_tier.py:580-581，调用点 460、531、578、665；J 受引擎队列上限 1024 约束。
  - [UNVERIFIABLE] bench 显示 absent lookup 更慢（0.33→1.24 µs/key），量化基于仓库内 bench —— benches/results/ 被 .gitignore 排除，快照中不存在；且该场景连续查询 2048 个缺失键，而 vLLM 遇 MISS 即 break。
- **已排查的缓解因素**：(1) 已做的批量化：present_flags_packed 一次覆盖整前缀（vllm_tier.py:350-353）、admit 结果按请求缓存（policies.py:66-68）、frontier 只记一次（policies.py:168-171）。(2) vLLM 是否会对 MISS 键逐个调用：不会，_maximal_prefix_lookup 遇 MISS 即 break，所以“absent 每键变慢”的基准场景在真实调用序列中每请求约发生 1 次。(3) R4 引用的 bench JSON：目录被 .gitignore 排除，快照中不存在，数字无法复核；仓库内只有 dev-docs/R3_PROFILE_2026-12-23.md:39 的“约 1–2µs/key”一句。(4) prefix 增长触发方式：见 vLLM state.py:323-335。(5) 未发现 label key 常量化或 inflight 整型计数。
- **对 R4 的修正**：1) is_tentative 的重复探测只发生在键位于 tentative 表时（presence.rs:521-525 短路），常态为一次查找；lookup_probe 也不在首轮 HIT 键上调用。2) “整请求 O(P²)”不成立：vLLM 0.35.0 一次性登记 prompt 全部键；重算次数=字典增长后又调用 prefix_info 的次数，prompt-only 模板约 1-2 次/请求，session-pool 模板为 O(G·P)。3) bench 数字（0.33→1.24 µs/key 等）所在的 benches/results/ 不在仓库（.gitignore:9），“仓库内 bench”的表述不准确，无法复核；该 absent 场景也不符合 vLLM 遇 MISS 即 break 的真实调用序列。4) 漏计每键一次 read_ready() FFI。5) 严重度 medium→low。行号核对无误。
- **量化复算**：(a) 每个 HIT 键一次 metrics.inc（dict 字面量+生成器+sorted+tuple+复合键哈希），估 0.6-1.0 µs；2048 键≈1.2-2 ms/请求。(b) read_ready() 每键一次 FFI≈0.1-0.15 µs，2048 键≈0.2-0.3 ms。(c) prefix_info 重算一次约 6 趟 O(P) 的 Python 循环，P=2048 估 1-3 ms；prompt-only 模板每请求约 1-2 次；session-pool 模板（offload_prompt_only=false、session_decode_blocks=true）每个 decode chunk 一次：G=32、P=1024 约 32×约 1 ms≈32 ms，分散在整段生成中。(d) _count_inflight：典型 J 为几十，每次 1-3 µs；极端 M=64 条 completion×J=1024≈65,536 次迭代≈3 ms。合计：一条 2048 键请求首轮 lookup 约 2-4 ms 的调度线程时间（估算）。
- **级别判断**：确认成立的部分（每 HIT 键约 1 µs 的标签构造、O(J) 计数）对最长请求也只有 2-4 ms 的一次性调度线程开销；R4 的两个放大论点（is_tentative 重复探测、O(P²) 重算）在默认调用序列下不成立，基准数字无法复核且场景不具代表性。定为 low。调度线程上真正的超线性成本在 tentative RETRY 路径（V-EFF-2-A02），R4 未覆盖。
- **R4 修复建议评估**：adequate；更优修复：低成本一次做完：① 计数器使用模块级预计算的 key 直接做 dict 自增；② 维护 _inflight_get/_inflight_put 整型计数；③ read_ready() 每请求每 step 只查一次并缓存（或引擎侧改为原子读，见 A03）；④ prefix_info 改为增量追加（记录已处理长度，只对新增键更新 pos/prev/index 与 packed blob）；⑤ 必须修：tentative 分支不要把整份 present_batch 置空（见 A02）。lookup_probe 合并哈希的收益很小，可不做。
- **需实测**：在真实 vLLM 0.35.0 与 _native 下，对 1024/2048 键请求用 py-spy 或 cProfile 采样 EngineCore 线程，量出 kvs3 lookup 与 vLLM 自身 manager.lookup 的每键耗时占比；用 HEAD 构建重跑 benches/profile_segments.py 并把结果纳入版本控制。
- **核验员证据**：
  - `python/kvs3/vllm_tier.py:367`：`self._metrics.inc("lookup_decisions_total", {"decision": "hit"})`
  - `python/kvs3/metrics.py:211`：`return tuple(sorted((str(k), str(v)) for k, v in labels.items()))`
  - `crates/kvs3-engine/src/presence.rs:521`：`self.tentative.get(key).is_some_and(|exp| *exp > now_ms)`
  - `python/kvs3/request_state.py:80`：`sig = (id(positions), len(positions)) if isinstance(positions, dict) else ("ctx", id(ctx))`
  - `python/kvs3/vllm_tier.py:581`：`return sum(1 for j in self._jobs.values() if j.load == load)`
  - `python/kvs3/vllm_tier.py:665`：`self._metrics.set_gauge("inflight", {"op": op}, self._count_inflight(j.load))`
  - `python/kvs3/vllm_tier.py:328`：`if st is None or not st.load_enabled or not self._eng.read_ready():`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/state.py:329`：`for req_block_hash in self.req.block_hashes[start::stride]:`
- **批复官结论**（同意核验员）：标签构造与 O(J) 计数属实，但一条 2048 键请求首轮合计估算只有 2–4 ms，且是一次性成本。R4 的两个放大论点在真实调用序列下不成立：is_tentative 由短路保护；vLLM 首次 lookup 前就登记了 prompt 全部键。调度线程上真正的超线性成本在 tentative RETRY 路径（V-EFF-2-A02、A-EFFD-01），R4 完全未覆盖。
- **批复官修正**：1) is_tentative 的重复探测只发生在键确实在 tentative 表中时。2) “整请求 O(P²)”不成立：prompt-only 模板每请求约重算 1–2 次；session-pool 模板为每个 decode chunk 一次。3) 0.33→1.24 µs/key 无法复核：benches/results/ 被 .gitignore 排除；且 vLLM 遇 MISS 即停止扫描，该场景不代表真实序列。4) 严重度 medium→low。
- **批复官建议的修复**：热计数器用模块级预计算 key 直接自增；维护 _inflight_get/_inflight_put 整型；read_ready 每请求每步只查一次或改原子读；prefix_info 增量追加。应与 V-EFF-2-A02 的修复同批完成，后者才是主要收益。
- **批复官证据**：
  - `python/kvs3/vllm_tier.py:367`：`self._metrics.inc("lookup_decisions_total", {"decision": "hit"})`
  - `crates/kvs3-engine/src/presence.rs:521`：`self.tentative.get(key).is_some_and(|exp| *exp > now_ms)`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/state.py:329`：`for req_block_hash in self.req.block_hashes[start::stride]:`
  - `python/kvs3/vllm_tier.py:581`：`return sum(1 for j in self._jobs.values() if j.load == load)`
  - `.gitignore:9`：`benches/results/`

### OR-28 — 修正后通过（medium）

- **核实后的行为**：build.rs 只执行 git rev-parse --short HEAD，失败就把 KVS3_BUILD_ID 设为 unknown，不读取任何环境变量。build-image.sh 组装的上下文只有 Cargo.toml、Cargo.lock、pyproject.toml、crates、python，没有 .git；builder 阶段的 apt 列表不含 git；两次 buildx 调用都没有 build id 类的 build-arg。因此默认路径构建出的 wheel，其 __build_id__() 静态必为 unknown。镜像内 provenance/manifest.json、dist/kvs3-image-manifest.json 与镜像 label 只有版本、base digest、built_at 和三个 sha256，没有源码提交。附带事实：lib.rs:4743-4746 的单测断言 build id 不等于 unknown，在没有 .git 的源码包上必然失败；若源码被解压到另一个 git 工作树内，git rev-parse 会取到外层仓库的提交。
- **子论点**：
  - [CONFIRMED] build.rs 只从 git 取 id，失败回退 unknown，不读取环境变量 —— build.rs:6-8、23-24。
  - [CONFIRMED] 构建上下文不含 .git、builder 未装 git、没有 KVS3_BUILD_ID build-arg —— build-image.sh:177-178、189-194；Dockerfile:30。vLLM 0.35.0 运行时基础镜像阶段也不安装 git。
  - [CONFIRMED] 镜像内 wheel 的 __build_id__ 必为 unknown —— 静态推导，仅指默认 builder 路径；--prebuilt 路径的 wheel 带宿主机构建时的短哈希，但清单同样不记录也不校验。
  - [CONFIRMED] manifest 与镜像 label 均无 commit —— build-image.sh:225-240、247-253、296-314；Dockerfile:82-89。kvs3 version 也只打印版本与 provenance 路径。
  - [CORRECTED] harness.native_build_status 的 stale 判断失效 —— harness 只检查仓库树内的 python/kvs3/_native.abi3.so（harness.py:22），不作用于镜像；把镜像构建的 .so 放进仓库树时，expected 已知则 :70-72 恒判 stale，是“恒 stale”而不是“判不出”。
- **已排查的缓解因素**：查找了 Dockerfile 与 build-image.sh 中的 git、KVS3_BUILD_ID（无）；build.rs 是否读 env（否）；manifest/label 是否有 revision 字段（否）；--prebuilt 路径（宿主机构建的 wheel 带短哈希，但清单不记录）；CI 的 wheel 冒烟只打印 build id 不做断言（ci.yml:48）。没有缓解。
- **对 R4 的修正**：行号准确。更正一处措辞：harness 的 stale 判断不是失效，而是对镜像产物不适用、放进仓库树后恒判 stale。补充两点：单测 build_id_is_exported 在无 .git 环境必失败；build id 是短哈希且无 dirty 标记。
- **量化复算**：无数值结论；__build_id__ 取值为静态推导。
- **级别判断**：发布可追溯性缺口，影响回滚、事故定位与基准归因，不影响运行时正确性与性能，影响面有界。
- **R4 修复建议评估**：adequate；更优修复：在 R4 方案上补四点：1）build.rs 读取 KVS3_BUILD_ID 与 SOURCE_DATE_EPOCH 并声明 cargo:rerun-if-env-changed，发布构建在无 git 且未注入时直接失败，测试构建才允许回退；2）提交号用完整 40 位加 -dirty，写入 OCI 标准 label（org.opencontainers.image.revision/source/created），并由脚本在镜像内读取 __build_id__ 与清单比对；3）kvcat、mocks3 增加 --version，kvcat 的 healthz 与 metrics 暴露 build_info{version,commit}，引擎 register 上报 build id，使滚动升级期间的版本混跑可观测（segment 与 WAL 格式兼容依赖这一点）；4）用 buildx 的 --provenance=mode=max --sbom=true 生成可验证的构建证明，替代手写清单。
- **需实测**：执行一次默认 deploy/docker/build-image.sh --no-save，再在镜像内运行 python3 -c 'import kvs3._native as n; print(n.__build_id__())'，预期输出 unknown；在无 .git 的解压目录运行 cargo test -p kvs3-engine build_id_is_exported，预期失败。
- **核验员证据**：
  - `crates/kvs3-engine/build.rs:23`：`.unwrap_or_else(|| "unknown".to_string());`
  - `crates/kvs3-engine/build.rs:7`：`.args(["rev-parse", "--short", "HEAD"])`
  - `deploy/docker/build-image.sh:177`：`cp Cargo.toml Cargo.lock pyproject.toml "$CTX/src/"`
  - （不存在性）`deploy/docker`：grep -rn "KVS3_BUILD_ID\\|git\b" deploy/docker/Dockerfile deploy/docker/build-image.sh → 无输出（exit 1）：没有安装 git，也没有传入 build id
  - `deploy/docker/build-image.sh:233`：`"built_at": "$BUILT_AT",`
  - `crates/kvs3-engine/src/lib.rs:4746`：`assert_ne!(id, "unknown");`
  - `tests/support/harness.py:22`：`NATIVE_SO = ROOT / "python" / "kvs3" / "_native.abi3.so"`
- **批复官结论**（同意核验员）：build.rs 只执行 git rev-parse --short HEAD，失败即把 KVS3_BUILD_ID 设为 unknown；build-image.sh 组装的上下文不含 .git，两次 buildx 调用都没有 build id 类 build-arg，因此默认 builder 路径构建出的 wheel 的 __build_id__() 静态必为 unknown（无论基础镜像是否带 git，上下文里都没有仓库）。镜像内 provenance、dist 清单与镜像 label 只有版本、base digest、built_at 与三个 sha256，没有源码提交。维持 medium：发布可追溯性缺口，影响回滚、事故定位与基准归因，不影响运行时正确性。
- **批复官修正**：R4 行号准确。更正：harness.native_build_status 不是「判不出」，而是对镜像产物不适用；把镜像构建的 .so 放进仓库树时，expected 已知则 :70-72 恒判 stale。补充：单测 build_id_is_exported 在无 .git 环境必失败；build id 是短哈希且无 dirty 标记；--prebuilt 路径的 wheel 带宿主机构建时的短哈希，但清单同样不记录也不校验。
- **批复官建议的修复**：(1) build.rs 优先读取 KVS3_BUILD_ID 与 SOURCE_DATE_EPOCH 并声明 cargo:rerun-if-env-changed；发布构建在无 git 且未注入时直接失败，仅测试构建允许回退。(2) 提交号用完整 40 位加 -dirty，写入 OCI 标准 label（org.opencontainers.image.revision/source/created）与清单，并由脚本在镜像内读取 __build_id__ 与清单比对。(3) kvcat、mocks3 增加 --version；kvcat 的 /metrics 暴露 build_info{version,commit}，引擎 register/heartbeat 上报 build id，使滚动升级期间的版本混跑可观测，基准结果也据此归因。(4) 用 buildx 的 --provenance=mode=max --sbom=true 生成可验证的构建证明并签名，替代手写清单。
- **批复官证据**：
  - `crates/kvs3-engine/build.rs:23`：`.unwrap_or_else(|| "unknown".to_string());`
  - `crates/kvs3-engine/build.rs:7`：`.args(["rev-parse", "--short", "HEAD"])`
  - `deploy/docker/build-image.sh:177`：`cp Cargo.toml Cargo.lock pyproject.toml "$CTX/src/"`
  - （不存在性）`deploy/docker`：命令 `grep -rn "KVS3_BUILD_ID\\|git\b" deploy/docker/Dockerfile deploy/docker/build-image.sh` 无输出（exit 1）
  - `deploy/docker/build-image.sh:233`：`"built_at": "$BUILT_AT",`
  - `crates/kvs3-engine/src/lib.rs:4746`：`assert_ne!(id, "unknown");`

### OR-29 — 修正后通过（medium）

- **核实后的行为**：仓库没有 rust-toolchain 文件，workspace 未声明 rust-version；CI 用浮动 stable，镜像与脚本固定 1.98.0。builder 通过 curl 管道安装 rustup（只强制 TLS，无校验和），maturin 在三处都是范围版本，apt 包未固定。--locked 在整个仓库只出现一次（Dockerfile:50 的 kvcat/mocks3 构建）。actions 以 @v4、@v5、@stable 引用。
- **子论点**：
  - [CONFIRMED] 无 rust-toolchain.toml，workspace 未声明 rust-version —— 全仓库 find 无 rust-toolchain*；Cargo.toml:10-13 只有 version/edition/license。
  - [CONFIRMED] CI 使用浮动 stable，镜像固定 1.98.0 —— ci.yml:13；Dockerfile:2；build-image.sh:11。
  - [CONFIRMED] rustup 安装脚本无校验和 —— Dockerfile:32-34 仅强制 https 与 TLS 1.2。apt 包同样未固定版本（Dockerfile:29-30）。
  - [CONFIRMED] maturin 为范围版本 >=1,<2 —— Dockerfile:43、ci.yml:27、pyproject.toml:2 三处。
  - [CORRECTED] Dockerfile:52 的 maturin build 无 --locked，Cargo.lock 在 wheel 构建阶段仍可被解析更新 —— 文本属实，但同一 RUN 的第 50 行 cargo build --release --locked 先对同一 workspace 的锁文件做了一致性校验（锁文件与清单不一致时该步即失败），镜像路径上 wheel 事实上仍按已提交的 Cargo.lock 构建。真正没有保护的是 CI：ci.yml:22、24、28 的 clippy、test、maturin 全部不带 --locked。
  - [CONFIRMED] actions 以 tag 或分支引用 —— ci.yml:12、13、16。
- **已排查的缓解因素**：Dockerfile:50 的 --locked 与 :52 的 maturin 在同一 RUN、同一 workspace：--locked 校验的是整个 workspace 的锁文件，所以镜像路径被间接兜住。CI 侧没有任何 --locked，没有缓解。Cargo.lock 已提交且来源全部是 crates.io（无 git 依赖）。runs-on 固定为 ubuntu-24.04，Python 固定到 3.12。
- **对 R4 的修正**：行号准确。更正：“Cargo.lock 在 wheel 构建阶段可被解析更新”在镜像路径上被第 50 行实际兜住，暴露面在 CI——锁文件过期的 PR 会在 CI 通过，到镜像构建才失败。补充：apt 包同样未固定。
- **量化复算**：编译器版本差为估算：按 Rust 6 周一版的节奏，1.98.0 约在 2026-08-20 发布，快照日 2026-12-23 时 stable 约为 1.100（1.101 约在 12-24），即 CI 与镜像相差 2~3 个版本；需以 CI 日志中的 rustc --version 为准。
- **级别判断**：构建不可复现、CI 与发布使用不同编译器，会带来无源码变更的 CI 失败与难以归因的二进制差异；不直接影响运行时，影响有界。
- **R4 修复建议评估**：adequate；更优修复：R4 的四项都保留，另加：CI 的 clippy、test、maturin 全部加 --locked（或先跑 cargo fetch --locked 再 --frozen），让锁文件过期在 PR 阶段暴露；builder 改用带 digest 的预制构建镜像（内含固定 rustup、rustc 与 maturin，glibc 基线不高于 2.34），日常构建不再联网取工具；pip 构建依赖用带哈希的约束文件安装；apt 使用快照源或同样收进预制镜像；设置 SOURCE_DATE_EPOCH 与 --remap-path-prefix 向可复现构建靠拢。
- **需实测**：在 CI 日志中记录 rustc/cargo/maturin 版本并与镜像构建日志对比；人为让 Cargo.lock 过期（改一条依赖版本约束但不更新锁文件）后观察 CI 是否仍然通过。
- **核验员证据**：
  - `.github/workflows/ci.yml:13`：`- uses: dtolnay/rust-toolchain@stable`
  - `deploy/docker/Dockerfile:2`：`ARG RUST_VERSION=1.98.0`
  - `deploy/docker/Dockerfile:33`：`curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs \`
  - `.github/workflows/ci.yml:27`：`pip install 'maturin>=1,<2' pytest pytest-cov`
  - `.github/workflows/ci.yml:24`：`run: cargo test --workspace`
  - （不存在性）`.`：grep -rn -- "--locked" .github ci deploy → 仅 deploy/docker/Dockerfile:50: cargo build --release --locked -p kvs3-kvcat -p kvs3-mocks3; \ 一处
  - （不存在性）`.`：find . \( -iname 'rust-toolchain*' -o -iname 'deny.toml' … \) → 无输出：没有工具链固定文件
- **批复官结论**（同意核验员）：仓库没有 rust-toolchain 文件，workspace 未声明 rust-version；CI 用浮动 stable，镜像与脚本固定 1.98.0；builder 通过 curl 管道安装 rustup（只强制 TLS），maturin 在三处都是范围版本，apt 包未固定；--locked 在整个仓库只出现一次；actions 以 @v4、@v5、@stable 引用。这个缺口已有可观察的后果：仅新增文档的提交在 clippy 步骤失败，而前一次相同 Rust 代码通过（按发布节奏推算 2026-12-24 有新 stable，属推断）。维持 medium：构建不可复现、CI 与发布使用不同编译器。
- **批复官修正**：R4 行号准确。更正：「Cargo.lock 在 wheel 构建阶段可被解析更新」在镜像路径上被 Dockerfile:50 的 --locked 实际兜住（cargo 的锁文件校验是 workspace 级的），真正没有保护的是 CI——ci.yml:22、24、28 的 clippy、test、maturin 全部不带 --locked，锁文件过期的提交会在 CI 通过、到镜像构建才失败。补充：apt 包同样未固定；按推算 HEAD 时 CI 的 stable 已比镜像固定的 1.98.0 新 3 个版本。
- **批复官建议的修复**：rust-toolchain.toml 固定 channel（与镜像同值），workspace 声明 rust-version；CI 的 clippy、test、maturin 全部加 --locked（或先 cargo fetch --locked 再 --frozen）；actions 以 commit SHA 固定并由 Dependabot 更新；builder 改用带 digest 的预制构建镜像（内含固定的 rustup、rustc、maturin），日常构建不再联网取工具；pip 构建依赖用带哈希的约束文件；设置 SOURCE_DATE_EPOCH 与 --remap-path-prefix 向可复现构建靠拢；另设每周非阻塞 canary 跟踪最新 stable 的新 lint。
- **批复官证据**：
  - `.github/workflows/ci.yml:13`：`- uses: dtolnay/rust-toolchain@stable`
  - `deploy/docker/Dockerfile:2`：`ARG RUST_VERSION=1.98.0`
  - `deploy/docker/Dockerfile:33`：`curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs`
  - `.github/workflows/ci.yml:27`：`pip install 'maturin>=1,<2' pytest pytest-cov`
  - `deploy/docker/Dockerfile:50`：`cargo build --release --locked -p kvs3-kvcat -p kvs3-mocks3;`
  - `deploy/docker/Dockerfile:52`：`/opt/build-venv/bin/maturin build --release --manifest-path crates/kvs3-engine/Cargo.toml --out /out/wheels;`

### OR-30 — 修正后通过（medium）

- **核实后的行为**：仓库没有许可证、变更日志与安全策略文件，却在 Cargo.toml 声明 Apache-2.0；pyproject 的 [project] 没有 license 与 classifiers。版本号 0.1.0 硬编码在 5 个文件的 8 处，且构建脚本直接断言该值。verify_wheel.py 只做形状检查，不读 METADATA 内容，也不核对构建来源。--prebuilt 时 wheel 取 dist 下通配的最后一个，kvcat/mocks3 取 target/release 下现成文件。镜像内 wheel 用 zipfile.extractall 展开（Dockerfile:97）而不经 pip，所以 Requires-Python 在镜像路径上不会被任何环节强制。
- **子论点**：
  - [CONFIRMED] 仓库无 LICENSE、CHANGELOG、SECURITY 文件 —— 全仓库 find 无 LICENSE*/COPYING*/NOTICE*/CHANGELOG*/SECURITY*。
  - [CONFIRMED] Cargo.toml 声明 Apache-2.0，pyproject 无 license 字段 —— Cargo.toml:13；pyproject.toml:5-9。
  - [CONFIRMED] 版本号分散在 5 个文件且无一致性测试 —— Cargo.toml:11、pyproject.toml:7、python/kvs3/__init__.py:11、Dockerfile:3、build-image.sh:8/12/18；build-image.sh:117 还硬编码断言版本等于 0.1.0，升版本必须改脚本。tests 中无版本比对。
  - [UNVERIFIABLE] 本地 dist wheel 的 METADATA 为 Requires-Python >=3.10 —— dist/ 被 .gitignore:12 忽略，不在快照内；结论不依赖它。
  - [CONFIRMED] verify_wheel.py 不校验 Requires-Python 与 build_id —— 只做文件名正则、9 个必备文件、无 __pycache__/.pyc、存在对应版本的 dist-info/METADATA 四项。
  - [CONFIRMED] --prebuilt 接受任意 dist/kvs3-*.whl —— build-image.sh:131-133 取通配的最后一个；kvcat/mocks3 默认取 target/release 下现成文件（:135-136），只做 --help 冒烟。
- **已排查的缓解因素**：runtime 阶段在镜像内执行 import kvs3._native 与 kvcat --help、mocks3 --help（Dockerfile:101-105），能挡住 ABI 或 glibc 不兼容的预构建产物，但挡不住“版本相同、来源过期”的产物。未找到版本一致性测试，也没有发布检查清单。
- **对 R4 的修正**：行号准确。“本地 dist wheel 的 Requires-Python 为 >=3.10”无法核实（开发机未跟踪产物）。补充：build-image.sh:117 的硬编码版本断言；--prebuilt 产物的清单仍写 rust_version=$RUST_VERSION 且没有来源标记（见 V-ENG-2-A5）。
- **量化复算**：0.1.0 字面量：Cargo.toml 1 处、pyproject.toml 1 处、__init__.py 1 处、Dockerfile 1 处、build-image.sh 4 处功能性出现（第 8、12、18、117 行），合计 5 个文件 8 处。
- **级别判断**：发布合规与版本治理缺口，过期产物只能经运维显式使用 --prebuilt 才会进入镜像，影响有界；不涉及运行时性能或正确性。
- **R4 修复建议评估**：adequate；更优修复：版本单一来源：以 workspace 版本为准，pyproject 用 dynamic version 由 maturin 取 Cargo 版本，__version__ 改为 importlib.metadata 读取，Dockerfile 与脚本通过 cargo metadata 或 tomllib 推导，删除脚本里的硬编码断言；--prebuilt 必须在清单中标记来源并校验 wheel 的 build id 等于当前 HEAD（依赖 OR-28），否则默认拒绝；verify_wheel.py 解析 METADATA 的 Requires-Python 与 wheel 内 RECORD 哈希；补 LICENSE/NOTICE、CHANGELOG、SECURITY 与 pyproject 的 license 字段，并在 wheel 与镜像中带上许可证文本。
- **需实测**：在 dist/ 放一个由旧提交构建的同版本 wheel，执行 build-image.sh --prebuilt --no-save，确认构建通过且清单与新构建无法区分。
- **核验员证据**：
  - （不存在性）`.`：find . \( -iname 'LICENSE*' -o -iname 'COPYING*' -o -iname 'CHANGELOG*' -o -iname 'SECURITY*' -o -iname 'NOTICE*' \) → 无输出
  - `Cargo.toml:13`：`license = "Apache-2.0"`
  - `deploy/docker/build-image.sh:117`：`[ "$KVS3_VERSION" = "0.1.0" ] || die "KVS3_VERSION mismatch: expected 0.1.0"`
  - `deploy/docker/build-image.sh:133`：`WHEEL="${wheels[-1]}"`
  - `deploy/docker/scripts/verify_wheel.py:43`：`meta = [n for n in names if n.startswith(f"kvs3-{expected_version}.dist-info/") and n.endswith("/METADATA")]`
  - `deploy/docker/build-image.sh:229`：`"rust_version": "$RUST_VERSION",`
  - `.gitignore:12`：`dist/`
- **批复官结论**（同意核验员）：仓库没有许可证、变更日志与安全策略文件，却在 Cargo.toml 声明 Apache-2.0；版本号 0.1.0 硬编码在 Cargo.toml、pyproject.toml、python/kvs3/__init__.py、Dockerfile、build-image.sh 五个文件中，构建脚本还直接断言该值；verify_wheel.py 只做文件名正则、9 个必备文件、无 pycache、存在对应版本的 dist-info/METADATA 四项形状检查；--prebuilt 时 wheel 取通配的最后一个，kvcat/mocks3 取 target/release 下现成文件，只做 --help 冒烟。镜像内 wheel 用 zipfile 展开而不经 pip，Requires-Python 在镜像路径上不会被任何环节强制。维持 medium：发布合规与版本治理缺口，过期产物只有在运维显式使用 --prebuilt 时才会进入镜像。
- **批复官修正**：R4 行号准确。「本地 dist wheel 的 Requires-Python 为 >=3.10」无法核实（dist/ 被忽略，不在快照内），结论不依赖它；HEAD 的 pyproject.toml:9 已是 >=3.12。补充：build-image.sh:117 的硬编码版本断言；--prebuilt 产物的清单没有来源标记（见 V-ENG-2-A5）。
- **批复官建议的修复**：版本单一来源：以 workspace 版本为准，pyproject 用 dynamic version 由 maturin 取 Cargo 版本，__version__ 改为 importlib.metadata 读取，Dockerfile 与脚本从 cargo metadata 推导，删除硬编码断言，并加一致性测试；发布由 tag 驱动。--prebuilt 必须在清单中标记来源并校验 wheel 的 build id 等于当前 HEAD（依赖 OR-28），否则默认拒绝；verify_wheel.py 解析 METADATA 的 Requires-Python 并校验 RECORD 哈希。补 LICENSE/NOTICE、CHANGELOG、SECURITY 与 pyproject 的 license 字段，并在 wheel 与镜像中带上许可证文本。
- **批复官证据**：
  - （不存在性）`.`：命令 `find . \( -iname 'LICENSE*' -o -iname 'COPYING*' -o -iname 'CHANGELOG*' -o -iname 'SECURITY*' -o -iname 'NOTICE*' -o -iname 'CODEOWNERS' ... \)` 无输出
  - `Cargo.toml:13`：`license = "Apache-2.0"`
  - `deploy/docker/build-image.sh:117`：`[ "$KVS3_VERSION" = "0.1.0" ] || die "KVS3_VERSION mismatch: expected 0.1.0"`
  - `deploy/docker/build-image.sh:133`：`WHEEL="${wheels[-1]}"`
  - `deploy/docker/scripts/verify_wheel.py:43`：`meta = [n for n in names if n.startswith(f"kvs3-{expected_version}.dist-info/") and n.endswith("/METADATA")]`
  - `deploy/docker/build-image.sh:229`：`"rust_version": "$RUST_VERSION",`

### OR-31 — 修正后通过（medium）

- **核实后的行为**：覆盖率门禁只统计 pytest tests/unit，被测对象是 python/kvs3（22 个文件，4,637 行）；unit 层通过 conftest 把 _native.Engine 换成 FakeEngine，所以这个 100% 不包含任何 Rust 代码，也不包含 contract/engine/e2e 层。两套 CI 都没有 Rust 覆盖率工具；项目计划要求 python/kvs3 与 crates/ 行覆盖率都不低于 80%，nightly 还要求 slots.rs fuzz，仓库里既没有覆盖率工具，也没有 fuzz、proptest、loom、miri。该门禁所在步骤在 GitHub 上执行 13 次、失败 13 次，覆盖率从未在 CI 中被计算出来。
- **子论点**：
  - [CONFIRMED] 覆盖率门禁只统计 tests/unit —— ci.yml:40；contract/engine/e2e/mocks3 在第 44 行单独运行，不带 --cov。
  - [CONFIRMED] unit 层用 FakeEngine 替换 _native.Engine —— conftest.py:328-342 的 EngineFactory 和 :400-409 的 build_tier 都通过 monkeypatch 替换。
  - [CONFIRMED] Rust 没有覆盖率门禁；计划要求 python/kvs3 与 crates/ 行覆盖率 ≥80% —— 全仓（不含 dev-docs）没有 llvm-cov、tarpaulin、grcov、coverage combine；dev-plan:1755 的门禁列写明 ≥80%。
  - [UNVERIFIABLE] Python unit 覆盖率为 100%（R4 作为既成事实引用） —— 静态无法核实。运行时证据反而显示该门禁从未被计算过：所在步骤在 GitHub 上执行 13 次、失败 13 次，#13 是收集阶段中断（exit code 2）。这个数字只能来自本地。口径本身没有被稀释：python/kvs3 中没有 pragma: no cover，仓库没有 .coveragerc。
- **已排查的缓解因素**：查了：是否存在 .coveragerc 或 [tool.coverage] 把文件排除在外（无，口径没有被稀释）；python/kvs3 是否用 pragma: no cover 降低分母（0 处）；ci/pipeline.yml 是否有更完整的覆盖率步骤（没有，:16 与 ci.yml 相同）；是否有 Rust 覆盖率或 fuzz 的本地脚本（无）。
- **对 R4 的修正**：1) R4 把 “Python unit 100%” 当作既成事实，但这个数字在 CI 中从未被计算过（13 次执行全部在收集阶段失败），只能是本地数字，静态无法核实。2) R4 引的 dev-plan:1755-1757 准确；同一行还要求 PR 阶段跑“契约测试（v0.35.0，CPU）”，第 1756 行要求 nightly 的 slots.rs fuzz，同样缺失。
- **量化复算**：Python：python/kvs3 共 22 个文件 4,637 行，全部在 unit 口径内；CI 中该门禁通过 0 次（执行 13 次）。Rust：4 个 crate 的 46 个 .rs 文件共 44,649 行（含测试代码），367 个测试属性（其中 7 个 #[ignore]），覆盖率没有任何测量；计划阈值是 ≥80%。
- **级别判断**：维持 medium：属于度量口径与门禁缺口，影响有界。真正的风险在于数据面（engine、kvcat）的回归没有任何覆盖率或 fuzz 的保护，而 “100%” 的说法容易让人误以为整体已被覆盖。
- **R4 修复建议评估**：adequate；更优修复：R4 的三点方向正确，可补充执行细节：Rust 用 cargo llvm-cov 按 crate 设基线并采用只升不降的棘轮，对 slots.rs、verify.rs、sigv4、WAL、GC 等关键模块设更高的地板；Python 用 coverage 的并行模式跨 unit/contract/engine/e2e 采集后合并，同时报告 “unit-only（FakeEngine）” 和合并后两个口径；覆盖率之外，对 slots.rs、HTTP 响应解析、snapfmt、sigv4 加 fuzz 和属性测试（PR 上 60 秒，nightly 10 分钟），并发结构在 nightly 跑 miri 或 loom——这些是计划 §9.2 已经承诺、RustFS 等项目也在做的常规项。前提是先让 CI 变绿（OR-01）。
- **需实测**：(a) 装好 numpy 后运行 `pytest tests/unit --cov=kvs3 --cov-branch`，确认是否真为 100%；(b) `cargo llvm-cov nextest --workspace --summary-only`（或 cargo llvm-cov）得到各 crate 的行/分支覆盖率基线。
- **核验员证据**：
  - `.github/workflows/ci.yml:40`：`run: pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100`
  - `tests/conftest.py:339-342`：`monkeypatch.setattr(vllm_tier_mod._native, "Engine", factory)`
  - `dev-docs/kvs3-dev-plan.md:1755`：`全部通过；'python/kvs3' 与 'crates/' 的行覆盖率 ≥80%`
  - （不存在性）`.`：命令 `rg -n -i 'llvm-cov\|tarpaulin\|grcov\|coverage combine\|cargo-fuzz\|cargo fuzz\|proptest\|quickcheck\|loom\|miri\|sanitizer\|criterion' --glob '!dev-docs/**' .` 无输出；`rg -c 'pragma: no cover' python` 无输出（exit 1）；仓库根目录没有 .coveragerc、pytest.ini、setup.cfg、tox.
  - （外部）https://api.github.com/repos/ipconfiger/pkvrfs/actions/runs/51291769125/jobs：Python unit coverage
- **批复官结论**（同意核验员）：覆盖率门禁只统计 pytest tests/unit 下的 python/kvs3（22 个文件、4,637 行，我用 wc 复核），unit 层通过 conftest 把 _native.Engine 换成 FakeEngine，所以这个 100% 不含任何 Rust 代码，也不含 contract/engine/e2e 层。全仓没有任何 Rust 覆盖率工具；Rust 侧 46 个 .rs 文件、367 个测试属性（7 个 #[ignore]）的覆盖率从未被测量，而计划要求 python/kvs3 与 crates/ 行覆盖率都不低于 80%。口径本身没有被稀释（python/kvs3 无 pragma: no cover，无 .coveragerc）。维持 medium：属于度量口径与门禁缺口。
- **批复官修正**：1) R4 把「Python unit 100%」当作既成事实，但该步骤在 CI 中没有通过记录（抽查的 #1、#13 均失败，#14 被跳过），只能是本地数字，静态无法核实。2) dev-plan 同一段还要求 PR 阶段跑「契约测试（v0.35.0，CPU）」、nightly 跑 slots.rs fuzz 与 1 h soak，同样缺失（见 G-ENG-10）。
- **批复官建议的修复**：前提是先让 CI 变绿（OR-01）。Rust 用 cargo llvm-cov 按 crate 设基线并采用只升不降的棘轮，对 slots.rs、verify.rs、sigv4、WAL、GC、http1 响应解析设更高地板（如行覆盖率 90%）；Python 用 coverage 并行模式跨 unit/contract/engine/e2e 采集后合并，同时报告「unit-only（FakeEngine）」与合并后两个口径；覆盖率之外对 HTTP 响应解析、snapfmt、sigv4、WAL 解码加 fuzz 与属性测试（PR 上 60 秒、nightly 每目标 10 分钟），slots 与 FFI 相关测试在 nightly 跑 Miri 与 ASAN/TSAN。
- **批复官证据**：
  - `.github/workflows/ci.yml:40`：`run: pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100`
  - `tests/conftest.py:341`：`monkeypatch.setattr(vllm_tier_mod._native, "Engine", factory)`
  - `dev-docs/kvs3-dev-plan.md:1755`：`全部通过；'python/kvs3' 与 'crates/' 的行覆盖率 ≥80%`
  - （不存在性）`.`：命令 `rg -n -i 'llvm-cov\|tarpaulin\|grcov\|coverage combine' --glob '!dev-docs/**' .` 无输出（exit 1）；`rg -c 'pragma: no cover' python` 无输出（exit 1）；find 未发现 .coveragerc、pytest.ini、setup.cfg、tox.ini
  - （外部）https://api.github.com/repos/ipconfiger/pkvrfs/actions/runs/51291769125/jobs："name":"Python unit coverage","status":"completed","conclusion":"failure"

### OR-32 — 修正后通过（medium）

- **核实后的行为**：docs/install-deploy.md 声称包含 2026-12-21 的真实 vLLM e2e 与 benchmark 验证，测试基线是 vLLM 0.35.0 加 RustFS 1.0.7 真实实例；README 把读者指向这份文档。仓库内没有任何对应的报告、日志或结果文件：基准脚本把输出写到被 .gitignore 忽略的目录，tests/real 默认全 skip 且启用后也无法通过。dev-docs/R3_PROFILE_2026-12-23.md §2.4 有一段 12-23 的真机 A/B 数字，但没有 commit、镜像 digest、命令和原始日志。
- **子论点**：
  - [CONFIRMED] 文档声称真实 vLLM 0.35.0、RustFS 1.0.7 与 benchmark 已实测 —— 措辞在 docs/install-deploy.md:3-4、:39、:288。README:44-46 的原文是这些路径 “are documented in docs/install-deploy.md”，并注明 RustFS “tested 1.0.7”。
  - [CONFIRMED] 仓库内没有原始测试报告或 benchmark 证据 —— 仓库中没有 results/ 或 reports/ 目录，benches/results/ 被 .gitignore:9 忽略，run_g0.sh:5-6 正是写到这个目录。
  - [CORRECTED] 现有 4 个结果文件 build_id 均非 HEAD —— 这 4 个文件不在仓库里，仓库内结果文件数是 0。
  - [CONFIRMED] tests/real 默认 skip，无法替代证据 —— 而且启用后也无法对真实 0.35.0 通过（见 OR-04 与 V-ENG-1-A1），所以文档里的“实测”只能来自手工执行。
- **已排查的缓解因素**：查了：是否有 docs/reports、CI artifact 上传步骤或 release 资产说明（无）；dev-docs 下的 profile/评估文档是否带可追溯标识（R3_RESIDUAL_EVALUATION 第 3 行只有一处 adf7b34；R3_PROFILE §2.4 的真机段落没有 commit）；build-image.sh 的 manifest 是否记录测试结果（不记录，那是构建产物清单）。
- **对 R4 的修正**：1) “现有 4 个结果文件 build_id 均非 HEAD” 应改为仓库内没有任何结果文件。2) README 的原文是“路径已在文档中说明”，真正的“实测”措辞在 docs/install-deploy.md。3) 可补充时间线：声明的真机验证日期（12-21）早于 GitHub 记录的全部 14 次 push，其后的 RDMA GET/PUT、kvcat WAL、segment 合并等功能没有任何可追溯的真机记录；实测的 RustFS 版本是 1.0.7，而方案基线是 1.1.0。4) 两处文档对真机模型的描述不一致（install-deploy.md:4 是 DeepSeek-R1-Distill-Qwen-1.5B；R3_PROFILE_2026-12-23.md:8 写的是 Qwen3.5-35B），说明缺少结构化的测试记录。
- **量化复算**：仓库内测试报告或基准结果文件数为 0。声明的真机验证日期之后有 14 次 push 没有对应的真机记录。这些是计数，不是估算。
- **级别判断**：维持 medium：属于证据与可审计性缺口，影响有界；与 OR-04（真实门禁不可用）和 OR-26（基准无效）叠加后，意味着当前没有任何可核验的真实环境或性能证据。
- **R4 修复建议评估**：adequate；更优修复：在 R4 建议的基础上补三点使其可执行：(1) 报告结构化：docs/reports/<日期>-<commit>/ 下放 manifest.json（commit、wheel 的 sha256、镜像 digest、vLLM/RustFS 版本、硬件、命令行）、指标摘要和脱敏日志节选；文档里每一句“实测/tested”都链接到具体报告并带 commit。(2) 自动核对：CI 增加文档检查，扫描 README 和 docs 中的“实测”声明是否引用了存在的报告文件，报告的 commit 落后 HEAD 超过若干次数据面提交时告警。(3) 由 nightly 真机任务自动产出报告并作为发布门禁的记录；benches/results 中的汇总 JSON 改为入库，原始大文件继续忽略。
- **需实测**：不需要运行时测量；验收方式是 nightly 真机任务产出带 commit 的报告并入库或归档为 artifact。
- **核验员证据**：
  - `docs/install-deploy.md:3-4`：`> 适用范围：当前仓库实现（含 2026-12-21 的真实 vLLM e2e / benchmark 验证）。`
  - `docs/install-deploy.md:288`：`以当前实测的 1.5B / RTX 4090 为例`
  - `README.md:44-46`：`real vLLM 0.35.0 e2e (Qwen1.5B on RTX 4090) and real RustFS deployment (tested 1.0.7,`
  - `.gitignore:9`：`benches/results/`
  - `benches/run_g0.sh:5-6`：`OUT="${OUT:-benches/results/$(date +%Y%m%d)}"`
  - （不存在性）`.`：命令 `find . -type d \( -name results -o -name reports \)` 无输出；docs/ 下只有 architecture.md、config-reference.md、install-deploy.md、migration-r3.md、model-adaptation.md、ops-runbook.md、protocol.md。
  - （外部）https://api.github.com/repos/ipconfiger/pkvrfs/actions/workflows/ci.yml/runs?per_page=10："total_count": 14
- **批复官结论**（同意核验员）：docs/install-deploy.md 声称包含 2026-12-21 的真实 vLLM e2e 与 benchmark 验证，README 把读者指向该文档；仓库内没有任何对应的报告、日志或结果文件：基准脚本把输出写到被 .gitignore 忽略的目录，tests/real 默认全 skip 且启用后也无法通过（OR-04）。R3_PROFILE §2.4 有一段 12-23 的真机 A/B 数字，但没有 commit、镜像 digest、命令与原始日志，且模型名与 install-deploy.md 不一致。声明的验证日期早于有记录的全部 14 次 push，其后的 RDMA GET/PUT、kvcat WAL、segment 合并等没有任何可追溯的真机记录。维持 medium：证据与可审计性缺口，与 OR-04、OR-26 叠加后意味着当前没有可核验的真实环境或性能证据。
- **批复官修正**：1) 「现有 4 个结果文件 build_id 均非 HEAD」应改为仓库内没有任何结果文件。2) README 的原文是相关路径「are documented in docs/install-deploy.md」，「实测」措辞在 install-deploy.md:3-4、:288。3) 真机验证日期（12-21）早于全部 14 次 push；实测 RustFS 为 1.0.7，方案基线为 1.1.0。4) 两处文档对真机模型的描述不一致（DeepSeek-R1-Distill-Qwen-1.5B 与 Qwen3.5-35B）。
- **批复官建议的修复**：(1) 报告结构化并自动产出：nightly 真机任务生成 docs/reports/<日期>-<commit>/，含 manifest.json（commit、wheel sha256、镜像 digest、vLLM/RustFS 版本、硬件、命令行）、指标摘要（TTFT p50/p99、命中率、GET GB/s、调度步 p99）与脱敏日志节选，作为发布门禁记录。(2) 文档中每一句「实测/tested」必须链接到具体报告并带 commit；CI 增加文档检查，报告缺失或其 commit 落后 HEAD 超过设定数量的数据面提交时失败。(3) 汇总 JSON 入库，原始大文件作为 artifact 归档并设保留期。
- **批复官证据**：
  - `docs/install-deploy.md:3`：`> 适用范围：当前仓库实现（含 2026-12-21 的真实 vLLM e2e / benchmark 验证）。`
  - `docs/install-deploy.md:4`：`> 测试基线：vLLM 0.35.0 + DeepSeek-R1-Distill-Qwen-1.5B（bf16 / RTX 4090）+ RustFS 1.0.7 真实实例；`
  - `README.md:45`：`real vLLM 0.35.0 e2e (Qwen1.5B on RTX 4090) and real RustFS deployment (tested 1.0.7,`
  - `dev-docs/R3_PROFILE_2026-12-23.md:8`：`- 真机 A/B（真实 vLLM 0.35 + Qwen3.5-35B + RustFS 1.0.7）vLLM/kvcat 指标。`
  - `benches/run_g0.sh:5`：`OUT="${OUT:-benches/results/$(date +%Y%m%d)}"`
  - `.gitignore:9`：`benches/results/`

### OR-33 — 批复通过（medium）

- **核实后的行为**：engine 到 RustFS、engine 到 kvcat、kvcat 到 RustFS 三条链路全部是手写 HTTP/1.1 明文：URL 解析与配置校验两处都拒绝 https。kvcat 的数据路由要求 Bearer token，但 healthz 与 metrics 在同一监听端口上免鉴权。SigV4 只签请求头（UNSIGNED-PAYLOAD），响应无签名，对象完整性靠 xxh3 头与可选的 HMAC（默认未开）。ObjectStore trait 只覆盖缓冲式 get/put/head/delete/list 与 put_conditional；engine 的热路径使用 S3Store 的专有方法，因此 engine 无法在不改代码的情况下替换存储实现；put_conditional 的默认实现静默退化，今后任何未覆写的实现都会让 epoch CAS 失效。
- **子论点**：
  - [CONFIRMED] 数据面与控制面只支持明文 http://，https 在配置期与客户端都被拒绝 —— engine config.rs:414-419；http1.rs:1206-1207；docs/install-deploy.md:41；README.md:114。
  - [CONFIRMED] kvcat 的 /v1/healthz 与 /metrics 无鉴权，且与数据路由同端口 —— api.rs:23-24、88-98，处理函数不调用 check_auth；docs/install-deploy.md:284 明示。
  - [CONFIRMED] 模板对多机部署只在注释里建议防火墙 —— kvcat.toml:2-5，默认监听 127.0.0.1:7070。
  - [CONFIRMED] put_conditional 的 trait 默认实现忽略 if_match、退化为无条件 PUT —— s3/mod.rs:203-213。目前两个非测试实现（S3Store、MemoryStore）都已覆写，唯一调用点是 epoch（state.rs:2350），所以是潜在缺陷而非现存故障；kvcat 测试里的若干桩实现依赖该默认行为。
  - [CONFIRMED] engine 直接持有具体类型 S3Store，流式、Range、RDMA、multipart 能力都在 ObjectStore trait 之外 —— lib.rs:1721-1730；get.rs:996 调 get_range_into。仅指 engine；kvcat 使用 Arc<dyn ObjectStore>。
  - [CONFIRMED] Bearer、SigV4 头与对象元数据明文传输，可被窃听或篡改 —— 复核补充一个更具体的后果：SigV4 统一使用 UNSIGNED-PAYLOAD（http1.rs:1572），mac_key_file 默认未配置，因此在路径上的主动攻击者可以同时改写 GET 响应体与 x-amz-meta-kv-xxh3 头而不被发现；只有配置 MAC 才能发现。
- **已排查的缓解因素**：(1) 文档要求部署在受信内网（install-deploy.md:41），kvcat 模板默认只监听回环。(2) 数据面与管理面 token 分离、0600 强制、常量时间比较均存在。(3) 可选 MAC（mac_key_file）可防对象内容被篡改，但模板未启用。(4) S3Store 与 MemoryStore 均覆写了 put_conditional。结论：都是约定或可选项，没有强制措施。
- **量化复算**：本条无数值声明。
- **级别判断**：维持 medium。利用需要攻击者处于存储网络路径上，属于需靠网络隔离兜底的安全成熟度缺口；put_conditional 是潜在缺陷。存储专网是此类系统的常规前提，不构成默认部署下的直接突破，故不升级。
- **R4 修复建议评估**：adequate；更优修复：R4 的建议可行，按效率优先做三点细化：(1) 数据面（线速 11.5 GB/s）不建议经 TLS 代理，保持专网明文或 RDMA，并把对象 MAC 设为多主机部署的默认要求，用极低成本补上完整性；控制面流量小，可直接给 kvcat 客户端与服务端加 rustls（或 mTLS），顺带保护 Bearer token。(2) put_conditional 去掉默认实现、改为必须实现的方法，让遗漏在编译期暴露，比运行期返回错误更可靠；同时增加 If-None-Match 支持供 fencing 使用。(3) 数据面抽象用泛型静态分发的独立 trait，避免在热路径引入动态分发与额外拷贝；metrics 与 healthz 提供独立监听地址。
- **需实测**：不需要运行即可定性。若要量化 TLS 方案：分别测控制面启用 TLS 后的 heartbeat/delta/claim 延迟，以及数据面经本机 TLS 代理时单连接吞吐与 CPU 占用相对明文的变化。
- **核验员证据**：
  - `crates/kvs3-common/src/s3/mod.rs:211-212`：`let _ = if_match; ⏎ self.put(bucket, key, body, meta).await`
  - `crates/kvs3-engine/src/config.rs:414-415`：`if !cfg.catalog_url.is_empty() && !cfg.catalog_url.starts_with("http://") { ⏎ return Err("catalog_url must use http:// (TLS is not supported)".into());`
  - `crates/kvs3-common/src/s3/http1.rs:1206-1207`：`} else if url.starts_with("https://") { ⏎ return Err(HttpError::HttpsUnsupported);`
  - `crates/kvs3-kvcat/src/api.rs:23-24`：`.route("/v1/healthz", get(healthz)) ⏎ .route("/metrics", get(metrics))`
  - `crates/kvs3-engine/src/lib.rs:1721`：`fn build_s3(cfg: &EngineConfig) -> Result<Arc<S3Store>, String> {`
  - `deploy/kvcat/kvcat.toml:4-5`：`# and restrict the port to GPU hosts with firewall/security groups; traffic is HTTP. ⏎ listen = "127.0.0.1:7070"`
  - `crates/kvs3-common/src/s3/http1.rs:1572`：`"UNSIGNED-PAYLOAD",`
  - `docs/install-deploy.md:41`：`- 当前实现的最小 HTTP/1.1 客户端只支持 http://，不支持 HTTPS（配置校验已拒绝 https://）。生产请将 RustFS/kvcat 放在受信任的内网/VLAN，或计划替换传输层后再启用 TLS。`

### OR-34 — 批复通过（medium）

- **核实后的行为**：两个 systemd unit 的 [Service] 段没有 User=/Group= 与任何沙箱指令，按 systemd 默认以 root 运行；kvcat 的 S3 凭据经 EnvironmentFile 注入。运行镜像显式 USER root 且不再切换，README 明确以 root 运行并要求凭据 root:root 0600。对照：RustFS 1.1.0 自带 unit 使用专用用户并启用多项沙箱指令；vLLM 0.35.0 基础镜像内置 vllm 用户（UID 2000）并提供非 root 目标。
- **子论点**：
  - [CONFIRMED] kvcat.service 无 User= 与沙箱指令，默认以 root 运行 —— kvcat.service:7-12 只有 ExecStart、EnvironmentFile、Restart、RestartSec、LimitNOFILE。
  - [CONFIRMED] rustfs.service 同样无 User= 与沙箱指令 —— rustfs.service:6-10。对照 RustFS 1.1.0 自带 unit 使用 User=rustfs 并启用 NoNewPrivileges、ProtectSystem、PrivateTmp、PrivateDevices 等，模板比上游弱。
  - [CONFIRMED] 运行镜像 USER root 且未切换 —— Dockerfile:73 显式 USER root，此后到 :122 的 ENTRYPOINT 没有再切换；入口脚本不降权。vLLM 0.35.0 基础镜像已内置 vllm 用户并提供 nonroot 目标。
  - [CONFIRMED] docker/README.md 自述以 root 运行 —— README.md:58，并要求凭据 root:root 0600。
- **已排查的缓解因素**：两个 unit 中 User=、Group=、NoNewPrivileges、ProtectSystem、PrivateTmp、CapabilityBoundingSet、DynamicUser 均不存在；Dockerfile 没有第二个 USER；入口脚本不降权。kvcat 默认监听 127.0.0.1:7070（非特权端口），自身不需要 root。设计评审文档记录过非 root 方案被放弃（dev-docs/kvs3-docker-design-review.md:18），属有意取舍，但缺口仍在。
- **量化复算**：无数值结论。
- **级别判断**：纵深防御缺失：进程被攻破即获得宿主或容器 root 与全部挂载凭据；本身不构成漏洞，影响取决于其它缺口是否被利用，故为 medium。
- **R4 修复建议评估**：insufficient；更优修复：R4 的方向正确，但直接加 User= 与沙箱会被三处代码与模板约束卡住，需要一并处理。1）rustfs.service 以 RustFS 上游 unit 为基线（专用用户、Type=notify-reload、NoNewPrivileges、ProtectSystem 等），只叠加 kvs3 需要的环境变量。2）kvcat.service 使用专用用户或 DynamicUser，以 LoadCredential 下发 token 与 S3 凭据，配置 ProtectSystem=strict、空的 CapabilityBoundingSet、RestrictAddressFamilies、SystemCallFilter=@system-service、IPAddressAllow 白名单（同时收敛明文端口暴露面），并加 RestartPreventExitStatus=2 使配置或权限类永久错误不再每 5 秒无限重启。3）写量计量改读 /sys/block/<dev>/stat（无需特权）或 RustFS 指标，去掉对 nvme smart-log 与 root 的依赖——这同时处理第一轮 C-11 中把挂载点当设备传给 nvme 的残留（dwpd.rs:253 仍取 cfg.volumes）。4）凭据权限校验放宽为“无 group/other 位”并接受只读 0400，属主校验允许 root 属主加进程属组可读（config.py:730-733、743-746；lib.rs:1835；kvcat config.rs:416），否则 systemd LoadCredential 与 K8s Secret 卷在非 root 下都无法使用。5）镜像提供基于上游 vllm 用户的非 root 变体，/etc/kvs3、/var/log/kvs3、/run/kvs3 设为 group-0 可写，文档给出只读挂载、--cap-drop=ALL 与 no-new-privileges 的运行示例。
- **需实测**：systemd-analyze security kvcat.service 与 rustfs.service 的暴露评分（改造前后对比）；docker inspect 镜像的 Config.User；以 UID 2000 运行容器时 lint 与引擎初始化是否因凭据属主校验失败。
- **核验员证据**：
  - `deploy/kvcat/kvcat.service:8`：`ExecStart=/usr/local/bin/kvcat --config /etc/kvs3/kvcat.toml`
  - （不存在性）`deploy`：grep -n "User=\\|Group=\\|NoNewPrivileges\\|ProtectSystem\\|PrivateTmp\\|CapabilityBoundingSet\\|DynamicUser" deploy/kvcat/kvcat.service deploy/rustfs/rustfs.service → 无输出（exit 1）
  - `deploy/docker/Dockerfile:73`：`USER root`
  - `deploy/docker/README.md:58`：`# Image runs as root (matches upstream vLLM image), so credentials/tokens must be root:root 0600.`
  - `rustfs-1.1.0:deploy/build/rustfs.service:14`：`User=rustfs`
  - `vllm-0.35.0:docker/Dockerfile:1391`：`USER vllm`
  - `crates/kvs3-kvcat/src/dwpd.rs:89`：`if let Ok(res) = std::process::Command::new("nvme")`
  - `python/kvs3/config.py:732`：`if st.st_uid != os.getuid():`

### OR-35 — 修正后通过（medium → low）

- **核实后的行为**：docs/install-deploy.md 在 6.5（两主机映射示例）、8.1（升级顺序）、8.2（回滚）、8.3（常见问题）引用了中继与启停脚本及一个 mock 配置文件，docs/config-reference.md:392 列出四个 KVS3_RELAY_* 变量；全仓库没有这些文件，也没有代码读取这些变量。文档自己把中继标为可选的测试手段。
- **子论点**：
  - [CONFIRMED] install-deploy.md 引用 relay_client.py、relay_agent.py、stop_vllm.sh、start_vllm_* 脚本 —— 第 350、357、358、410、436、440 行。
  - [CONFIRMED] install-deploy.md:423 引用未随仓库交付的文件 —— 引用的是 /opt/kvs3/env/vllm-config.mock.json（测试环境备份文件），不是脚本。
  - [CONFIRMED] config-reference.md:392 列出 KVS3_RELAY_* 环境变量 —— 四个变量，仓库内无任何代码读取。
  - [CONFIRMED] 上述脚本与变量在仓库内零实现 —— 按扩展名全仓库 grep 与 find 均无结果。
  - [CORRECTED] 影响为事故结论不可验证、存在看似已修复实际未部署的风险 —— 中继在文档中标为可选且仅用于功能 e2e 与受限 benchmark（install-deploy.md:350、359）；与该故障条目相关的仓库内修复（池化连接失效后换新连接重试，http1.rs:303、523）存在并有单测。不可验证的只是外部脚本那一半。
- **已排查的缓解因素**：检查了 tests、benches、deploy、python 下是否有同名或等价脚本（无）；镜像运行手册 deploy/docker/README.md 使用 docker stop 与 kvs3 serve 管理生命周期，不依赖这些脚本；引擎侧的失效连接重试在仓库内且有单测（http1.rs:2347 起）。
- **对 R4 的修正**：行号准确，其中 :423 指向的是配置文件而非脚本。严重度由 medium 调为 low。
- **量化复算**：7 行文档引用了 5 个不存在的工件（relay_client.py、relay_agent.py、stop_vllm.sh、start_vllm_*、vllm-config.mock.json）与 4 个无实现的环境变量。
- **级别判断**：文档引用了未随仓库交付的测试环境辅助脚本，属于可复现性与文档卫生问题；没有生产路径或代码依赖它们，仓库内对应的引擎修复可独立验证。按量表为 low。
- **R4 修复建议评估**：adequate；更优修复：把这些内容移到单独的“开发者测试环境”附录并标明环境自备，正文的升级与回滚步骤改写为仓库内可执行的命令（docker stop、kvs3 serve、systemctl）；删除 KVS3_RELAY_* 表项；CI 增加一个文档链接与路径存在性检查（对文档中出现的仓库内路径、脚本名、环境变量名做 grep 断言）。
- **需实测**：无需运行时测量；文档存在性检查即可判定。
- **核验员证据**：
  - `docs/install-deploy.md:350`：`| SSH 中继（可选） | 无直连路由时使用 relay_client.py + relay_agent.py，远端监听 127.0.0.1:19200，转发到 <rustfs-host>:9000 |`
  - `docs/config-reference.md:392`：`| SSH 中继 env（测试环境 relay_client.py） | KVS3_RELAY_SSH、KVS3_RELAY_LISTEN、KVS3_RELAY_DEST_HOST、KVS3_RELAY_DEST_PORT |`
  - （不存在性）`.`：grep -rn "relay_client\\|relay_agent\\|stop_vllm\\|start_vllm\\|KVS3_RELAY\\|vllm-config.mock" --include="*.py" --include="*.sh" --include="*.rs" --include="*.toml" --include="*.json" --include="*.yml" . → 无输出（exit 1）；find . -name 'relay*' -o -name 'stop_vllm*
  - `docs/install-deploy.md:359`：`- 慢速中继链路仅用于功能 e2e/受限 benchmark；评估大模型收益必须按生产直连网络（100GbE/RDMA）假设与 T0.7 标定。`
  - `crates/kvs3-common/src/s3/http1.rs:303`：`if from_pool && attempt == 0 && retryable_stale_error(&e) {`
- **批复官结论**（同意核验员）：install-deploy.md 在 :350、:351、:357、:358、:410、:423、:436、:440 引用了中继脚本、启停脚本与一个 mock 配置文件，config-reference.md:392 列出四个 KVS3_RELAY_* 变量；全仓没有这些文件，也没有代码读取这些变量。中继在文档中标为可选且仅用于功能 e2e 与受限 benchmark，仓库内对应的引擎侧修复（池化连接失效后换新连接重试）存在；没有生产路径或代码依赖这些脚本。同意由 medium 下调为 low：属于文档卫生与可复现性问题。
- **批复官修正**：R4 行号准确，其中 :423 指向的是配置文件而非脚本。「事故结论不可验证」只对外部脚本那一半成立。文档引用缺失脚本背后真正的缺口——仓库没有交付任何 vLLM 进程的启停与监管工件——已由 G-ENG-12 单列。
- **批复官建议的修复**：把这些内容移到单独的「开发者测试环境」附录并标明环境自备；正文的升级与回滚步骤改写为仓库内可执行的命令（systemctl、docker stop、kvs3 serve），并随 G-ENG-12 交付受监管的启停工件；删除 KVS3_RELAY_* 表项；CI 增加文档检查，对文档中出现的仓库内路径、脚本名、环境变量名做存在性断言。
- **批复官证据**：
  - `docs/install-deploy.md:350`：`| SSH 中继（可选） | 无直连路由时使用 relay_client.py + relay_agent.py，远端监听 127.0.0.1:19200，转发到 <rustfs-host>:9000 |`
  - `docs/config-reference.md:392`：`| SSH 中继 env（测试环境 relay_client.py） | KVS3_RELAY_SSH、KVS3_RELAY_LISTEN、KVS3_RELAY_DEST_HOST、KVS3_RELAY_DEST_PORT |`
  - `docs/install-deploy.md:410`：`3. 停/启顺序建议：先停 vLLM 实例（stop_vllm.sh）`
  - （不存在性）`.`：命令 `grep -rn "relay_client\\|relay_agent\\|stop_vllm\\|start_vllm\\|KVS3_RELAY\\|vllm-config.mock" --include="*.py" --include="*.sh" --include="*.rs" --include="*.toml" --include="*.json" --include="*.yml" .` 无输出（exit 1）；`find . -name 'relay*' -o -name 'stop_v
  - `docs/install-deploy.md:359`：`- 慢速中继链路仅用于功能 e2e/受限 benchmark；评估大模型收益必须按生产直连网络（100GbE/RDMA）假设与 T0.7 标定。`
  - `crates/kvs3-common/src/s3/http1.rs:303`：`if from_pool && attempt == 0 && retryable_stale_error(&e) {`

### OR-36 — 批复通过（medium）

- **核实后的行为**：CI 只有 fmt、clippy、test、maturin、pytest 与 wheel 冒烟。build-image.sh 在 .build/docker/context 手工拼装上下文并以其为构建根，根目录的 .dockerignore 不会被读取；Dockerfile 不能脱离脚本直接构建。runtime 阶段把 artifacts 拷入后直接安装，provenance 目录只是原样拷贝，label 中的 sha256 来自脚本传入的 build-arg。
- **子论点**：
  - [CONFIRMED] CI 没有任何 docker 构建或冒烟任务 —— ci.yml 只有一个 job；.github、ci、tests 中无 docker、Dockerfile、build-image、verify_wheel 字样。
  - [CONFIRMED] 根目录 .dockerignore 对脚本化构建无效 —— 构建上下文是 .build/docker/context（build-image.sh:167-180、200、258），其中没有忽略文件。
  - [CONFIRMED] 直接按 Dockerfile 在仓库根构建会失败 —— COPY 源 scripts/、src/、artifacts/、rootfs/… 只存在于脚本拼装的上下文（Dockerfile:46-47、63、76-81）。
  - [CONFIRMED] runtime 阶段安装前不校验产物哈希 —— Dockerfile:93-97 直接 install 与解压；deploy 下没有任何 sha256sum -c。补充：builder 生成的 /out/SHA256SUMS 被导出但脚本从未比对（build-image.sh:201-204 只取三个产物）。
- **已排查的缓解因素**：脚本自带构建后冒烟（build-image.sh:260-274）与 wheel 形状校验，但只在人工执行时运行；哈希计算（:213-215）与拷入上下文（:241）之间没有再次校验，同机同次运行风险低，属纵深防御缺口。上下文是显式白名单拼装（tar 排除 *.so、dist、target），不会把凭据带进去。
- **量化复算**：无数值结论；基础镜像体积未测量。
- **级别判断**：镜像是交付载体，其构建链路完全不在门禁内，回归只能在人工构建时暴露；影响有界，无运行时后果。
- **R4 修复建议评估**：insufficient；更优修复：R4 的三项中有一项不起作用：把根 .dockerignore 拷进拼装上下文是空操作，因为其模式（*.whl、target、dist、python/kvs3/_native*.so）只匹配上下文根层，而拼装目录的对应内容都在 src/ 与 artifacts/ 之下。建议：1）删除失效的根 .dockerignore，或由脚本在拼装目录生成专用忽略文件，并在构建前断言上下文内容（不得出现 .git、*.so、凭据样文件）。2）CI 分两层：每个 PR 跑 bash -n、shellcheck、hadolint，用 CI 构建的 wheel 跑 verify_wheel.py，并只构建到 builder/export 目标以验证上下文拼装与 --locked 编译；完整 runtime 构建加冒烟放到 nightly 的自托管或大盘 runner（vLLM CUDA 基础镜像体积为多 GB 量级，标准托管 runner 磁盘是否够用需先实测）。3）runtime 阶段安装前执行 sha256sum -c，脚本同时比对 builder 导出的 SHA256SUMS。4）输出镜像 digest 与 SBOM/provenance 证明。
- **需实测**：docker manifest inspect 基础镜像得到压缩体积，判断托管 runner 是否可行；在仓库根执行 docker build -f deploy/docker/Dockerfile . 确认在 COPY 步骤失败。
- **核验员证据**：
  - （不存在性）`.github`：grep -rn "docker\\|Dockerfile\\|build-image\\|verify_wheel" .github ci tests → 无输出（exit 1）
  - `deploy/docker/build-image.sh:200`：`-f "$CTX/Dockerfile" "$CTX"`
  - `deploy/docker/Dockerfile:47`：`COPY src/ ./`
  - `deploy/docker/Dockerfile:56`：`sha256sum /out/wheels/kvs3-*.whl /out/kvcat /out/mocks3 > /out/SHA256SUMS`
  - （不存在性）`deploy`：grep -rn "sha256sum -c\\|SHA256SUMS" deploy → 仅 Dockerfile:56（生成）与 build-image.sh:219（另写一份），没有任何校验调用
  - `.dockerignore:8`：`*.whl`

### OR-37 — 修正后通过（medium → high）

- **核实后的行为**：segment 读路径（get.rs:824-1106）在长度与 xxh3 比对之后，仅当 mac_key 存在且 row.mac 非空时才比较 MAC。row.mac 为空时该行返回 FAIL_OK，数据此前已直接写入 vLLM 槽位。legacy 在用路径 validate_kv_headers 则是 fail-closed。不一致属实。

追踪发现它可被主动利用。segment 行的 seg（S3 对象 key）、seg_off、xxh3、mac、durability 全部来自 kvcat segmap（get.rs:1254-1265；state.rs:1807-1828），读端不校验 seg 前缀，也没有其它可信来源。kvcat /publish 原样接受 ObjMeta（api.rs:192-203），并可覆盖已 Present 的条目（state.rs:866-892）。

于是任何持有 data token 的实例都可以：
1. 向受害者所在桶 PUT 一个自造对象（模板 IAM 允许所有实例对 kv-*/kv/* PutObject）；
2. 对任意 ns 的任意 key 发布条目：seg 指向该对象，xxh3 为自造数据摘要，mac 为空。
开启了 MAC 且开启 segment 读（segment_max_chunks>=2 且 http）的读端会接受这行数据。没有 MAC 密钥的同一对手无法在 legacy 路径上这样做（V-CODE-2-A3 所述的 xxh3 弱点除外）。
- **子论点**：
  - [CONFIRMED] 配置 mac_key 时 segment 行仅在 row.mac 非空才校验 MAC —— get.rs:1040-1048
  - [CORRECTED] legacy 路径在配置 mac_key 时头缺失/不匹配即拒绝（http1.rs:718-733、verify.rs:78-88） —— http1.rs 的 validate_kv_headers 是在用路径且 fail-closed；verify.rs 的 verify_get 只被自身单测调用，是死代码
  - [CORRECTED] 触发场景为先写 segment 后开 MAC 或迁移丢字段 —— 还存在主动降级：持 data token 的任意实例可发布空 mac 条目绕过 MAC
  - [CONFIRMED] 破坏统一完整性边界 —— 实际为 MAC 控制在 segment 读路径上可被完全绕过
  - [CONFIRMED] 缺少“配置 MAC 但 segment 元数据缺 MAC”的测试 —— lib.rs:10656-10745 只断言坏 MAC 与好 MAC
- **已排查的缓解因素**：(1) 读端只有长度、xxh3（期望值同样来自 kvcat）与可选 MAC，没有 parent/ns 头校验，没有 seg key 解析校验。
(2) kvcat 不校验 publish 字段（与 OR-02 同源），也不要求先持有 claim。
(3) MAC 与 segment 默认都关闭，需两者同时开启，且对手持有 data token 或能篡改 engine↔kvcat 明文链路。
(4) 混合机群（部分写端未配 MAC）会自然产生空 mac 行。
(5) 现有测试未断言空 mac 行的处理。
- **对 R4 的修正**：1) 影响被低估：除“先写后开 MAC/迁移丢字段”外，持 data token 的任意实例可主动绕过 MAC，严重度应上调。
2) 证据更正：verify.rs:78-88 是死代码，legacy 依据应只引用 http1.rs:718-733。
3) 范围补充：读端信任 segmap 返回的 seg 并直接作为对象 key，攻击者不需要 seg/ 前缀的写权限。
4) get.rs:1040-1048 行号无误。
- **量化复算**：非性能类主张。修复后每行多一次约 100 字节输入的 keyed-BLAKE3，估计为亚微秒级，相对 16–20 MiB 行传输可忽略。
- **级别判断**：MAC 是项目自述中多租户部署必须开启的完整性控制。在 segment 读路径上它可被持 data token 的同机群实例绕过，后果是向其它实例的推理注入任意 KV。因需要非默认配置与机群内凭据，不定为 critical；但这是 R3 新特性使既有安全控制失效，且后续计划很可能开启 segment 打包。
- **R4 修复建议评估**：insufficient；更优修复：(1) 读端：mac_key 存在时空 mac 一律拒绝。原因码用独立的 seg_mac_missing，按本地 absent 加冷却处理并计数，不要当作 corrupt 上报；否则在 OR-20（segment 行核实查 legacy key，404 即确认缺失）修复之前会触发大面积误墓碑。
(2) 读端校验 seg 能被 parse_segment_object_key 解析且 ns 等于当前 ns。
(3) 把是否启用 MAC 及密钥指纹写入 namespace descriptor，register 时比对，不一致即 mismatch，杜绝混合机群写出空 mac。
(4) MAC 改为覆盖正文（V-CODE-2-A3）。
(5) kvcat 按 OR-02 校验 publish 的 key/seg/len/xxh3，并要求覆盖 Present 条目时调用方持有 claim。
(6) 负向测试：空 mac、错 mac、seg 指向其它 ns 或 kv/ 前缀对象、覆盖发布。
迁移用一次性离线重签工具，不提供运行期兼容开关。
- **需实测**：(1) 单测：配置 mac_key，segmap 条目 mac 为空且 xxh3 正确；按当前代码应返回 FAIL_OK，修复后应拒绝。
(2) 端到端：mocks3+kvcat，实例 A（无 MAC 密钥）PUT 自造对象并 publish 空 mac 条目，实例 B（MAC+segment）读取同一 key，检查槽位内容。
- **核验员证据**：
  - `crates/kvs3-engine/src/get.rs:1041-1042`：`if !row.mac.is_empty() {`
  - `crates/kvs3-common/src/s3/http1.rs:727-728`：`if raw_header_value(raw, "x-amz-meta-kv-mac") != Some(&expected_mac[..]) {`
  - `crates/kvs3-engine/src/put.rs:367-370`：`None => String::new(),`
  - `crates/kvs3-engine/src/get.rs:1260-1262`：`mac: entry.mac.clone(),`
  - `crates/kvs3-engine/src/get.rs:996`：`s3.get_range_into(&bucket, &span.seg, start, end, targets, timeout),`
  - `crates/kvs3-kvcat/src/state.rs:1882-1889`：`let inserted = st.insert_present(&meta.key, meta, now_ms, now_ms);`
  - `crates/kvs3-kvcat/src/state.rs:886`：`self.objs.insert(key.to_string(), new_obj.clone());`
  - `python/kvs3/__init__.py:6-8`：`deployments must enable the optional body MAC check (mac_key_file /`
- **批复官结论**（同意核验员）：两条路径的不一致属实，而且可被主动利用：持 data token 的一方只要为某 key 发布 mac 留空、xxh3 与自选数据一致的条目，开启 MAC 与 segment 的读端就会把该数据装入槽位并返回成功；legacy 路径做不到。后果是其它实例的推理被注入任意 KV，且没有任何报错。需要 segment 与 MAC 同时开启且持有 token，所以不是 critical；但这是新特性让多租户的既定安全控制失效，同意上调为 high。
- **批复官修正**：认可一审：verify.rs:78-88 是死代码，legacy 依据应引用 http1.rs:727；影响不限于“先写后开 MAC”，还包括主动降级；攻击者不需要 seg/ 前缀的写权限。注意修复顺序：在 OR-20 修好之前，空 mac 不能按 corrupt 上报，否则会触发大面积误墓碑。
- **批复官建议的修复**：mac_key 存在时空 mac 一律拒绝，用独立原因 seg_mac_missing 做本地冷却与计数，不上报删除；读端校验 seg 属于本 ns 前缀、偏移对齐且不越界；MAC 输入绑定 ns、key、len、seg、seg_off 与正文摘要；把是否启用 MAC 及密钥指纹写入描述符，register 时比对，杜绝混合机群；kvcat 拒绝用不同 xxh3 覆盖 Present 条目。修复开销是每行一次约百字节输入的 keyed-BLAKE3，可忽略。负向测试覆盖空 mac、错 mac、跨 ns seg 与覆盖发布。
- **批复官证据**：
  - `crates/kvs3-engine/src/get.rs:1042`：`if !row.mac.is_empty() {`
  - `crates/kvs3-common/src/s3/http1.rs:727`：`if raw_header_value(raw, "x-amz-meta-kv-mac") != Some(&expected_mac[..]) {`
  - `crates/kvs3-engine/src/get.rs:1262`：`mac: entry.mac.clone(),`
  - `crates/kvs3-engine/src/get.rs:996`：`s3.get_range_into(&bucket, &span.seg, start, end, targets, timeout),`
  - `crates/kvs3-kvcat/src/state.rs:886`：`self.objs.insert(key.to_string(), new_obj.clone());`
  - `crates/kvs3-engine/src/put.rs:369`：`None => String::new(),`

### OR-38 — 修正后通过（medium）

- **核实后的行为**：temp_bucket 在 engine 与 kvcat 两侧是互不相干的两个配置项，注册与心跳都不交换。两种错配方向后果不同：(a) engine 配了、kvcat 没配：temp 对象写入 temp 桶，kvcat 的 TTL 删除发往主桶（对不存在的 key 幂等成功），temp 桶对象不再被 kvcat 回收，只能靠 RustFS 侧生命周期策略兜底；kvcat 重建状态时也不会 LIST 该桶。(b) engine 没配、kvcat 配了：temp 对象留在主桶，kvcat 去 temp 桶删除，主桶对象永不释放且主桶没有生命周期兜底，磁盘使用率持续上升并触发对 durable 对象的额外淘汰；reconcile 还会按对象头把它们重新采纳为 temp，问题持续。两种情况下针对 absent/corrupt 报告的 verify 都会在错误的桶 HEAD 到 404 而直接确认。catalog_meta_bucket 不一致只影响 kvcat 不可用时 engine 的 S3 快照回退。
- **子论点**：
  - [CONFIRMED] engine 按自身 write_policy.temp_bucket 决定 temp 对象的 PUT 与 GET 回退桶 —— engine config.rs:148、390-396；lib.rs:852-869。
  - [CONFIRMED] kvcat 按自身 temp_bucket 决定 temp 对象的删除、verify 与 reconcile 的桶 —— state.rs:125-133；gc.rs:760-765；reconcile.rs:99-105。两侧唯一的关联是 Obj.durability。
  - [CORRECTED] register/heartbeat 不携带 bucket、temp_bucket、catalog_meta_bucket —— heartbeat 确实三者都不带（proto.rs:213-229）。register 的 descriptor 顶层带了 bucket，只是被 kvcat 丢弃（即 OR-12）；temp_bucket 与 catalog_meta_bucket 确实不带。
  - [CONFIRMED] 两侧 temp_bucket 不一致会造成孤儿泄漏或 404 被确认为缺失，且无任何提示 —— 方向性细化见 verified_behavior；默认两侧都不配置 temp_bucket，默认部署不触发。
  - [CONFIRMED] kvs3.tools.lint 没有跨文件预检 —— lint.py 不读取 kvcat.toml，也不涉及 temp_bucket。
- **已排查的缓解因素**：(1) 默认值：两侧 temp_bucket 默认都是空，默认与模板部署不触发。(2) 文档：install-deploy.md:191 要求 kvcat.toml 设置相同的 temp_bucket，deploy/README.md:35 要求 catalog_meta_bucket 与 kvcat 一致——只是文字要求。(3) engine 的 GET 会在主桶 404 后回退查 temp 桶，能掩盖部分读路径错配，但不影响回收路径。(4) 运行期校验与离线跨文件检查：均不存在。
- **对 R4 的修正**：1) “register 不携带 bucket”措辞不准：register 带了顶层 bucket，只是被丢弃（OR-12）；不带的是 temp_bucket 与 catalog_meta_bucket。2) 需注明默认两侧都未配置 temp_bucket，只有单侧配置时才触发。3) 两个错配方向后果不对称，“engine 未配而 kvcat 配了”更严重（主桶无生命周期兜底）。行号无漂移。
- **量化复算**：本条无数值声明。
- **级别判断**：维持 medium：需要非默认的单侧配置才触发，后果是有界到无界的存储泄漏与额外淘汰，不损坏数据正确性；修复成本低，应与 OR-12 的握手一并完成。
- **R4 修复建议评估**：adequate；更优修复：R4 的方案足够。可以更进一步减少配置面：让 kvcat 成为这些部署不变量的唯一来源——register 响应返回 bucket、temp_bucket、meta 桶、temp TTL 与格式版本，engine 以此校验本地配置，不一致即报配置错误并拒绝写入；离线侧在 lint 增加同时读取 vLLM 配置与 kvcat.toml 的预检，并把它加入部署契约测试。
- **需实测**：分别构造两种单侧配置，写入 temp 类对象并等待 temp_ttl_s 到期：统计两个桶的对象数变化与 kvcat 的 delete_objects_total，确认泄漏方向；再对其中一个 key 上报 corrupt，确认 verify 在错误桶 404 后直接 tombstone。
- **核验员证据**：
  - `crates/kvs3-engine/src/lib.rs:853-855`：`if durability == "temp" { ⏎ if let Some(b) = self.cfg.write_policy.temp_bucket.as_deref() { ⏎ return b;`
  - `crates/kvs3-kvcat/src/state.rs:127-131`：`Self::Temp => cfg ⏎ .temp_bucket ⏎ .as_deref()`
  - `crates/kvs3-common/src/proto.rs:214-216`：`pub struct HeartbeatRequest { ⏎ #[serde(default)] ⏎ pub ns: String,`
  - `crates/kvs3-kvcat/src/config.rs:126-127`：`#[serde(default, deserialize_with = "deserialize_temp_bucket")] ⏎ pub temp_bucket: Option<String>,`
  - `crates/kvs3-engine/src/config.rs:148`：`pub temp_bucket: Option<String>,`
  - （不存在性）`python/kvs3/tools/lint.py`：grep -n "temp_bucket\\|kvcat.toml\\|s3_bucket" python/kvs3/tools/lint.py → 无输出：lint 不做 vLLM 配置与 kvcat 配置之间的比对。
- **批复官结论**（同意核验员）：两侧 temp_bucket 是互不相干的配置项，协议不交换，lint 也不比对，核对成立。维持 medium：两侧默认都为空，只有单侧配置才触发；后果是存储泄漏与额外淘汰，不影响数据正确性。需要注意默认映射把 auto/session 都归为 temp，一旦单侧配置，受影响的是几乎全部流量。
- **批复官修正**：1) register 带了顶层 bucket，只是被丢弃（OR-12）；真正不带的是 temp_bucket 与 catalog_meta_bucket。2) 两个方向不对称。引擎配了而 kvcat 没配：temp 桶对象只能靠 RustFS 生命周期兜底。kvcat 配了而引擎没配：更严重，主桶对象永不释放，每小时又被 reconcile 重新采纳为 temp，300 s 后再次只删目录不删对象。3) 默认与模板部署不触发。
- **批复官建议的修复**：与 OR-12 合并为一次握手：kvcat 是 bucket、temp_bucket、meta 桶、temp TTL 与格式版本的唯一来源，register 响应下发；引擎以此校验本地值，不一致即 config_error 并拒绝写入，避免两侧各配一份。离线侧让 lint 同时读取 vLLM 配置与 kvcat.toml，并纳入部署契约测试。握手只发生在注册时，不增加热路径开销。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:853-855`：`if durability == "temp" { ⏎ if let Some(b) = self.cfg.write_policy.temp_bucket.as_deref() { ⏎ return b;`
  - `crates/kvs3-kvcat/src/state.rs:127-129`：`Self::Temp => cfg ⏎ .temp_bucket ⏎ .as_deref()`
  - `crates/kvs3-common/src/proto.rs:201-203`：`pub struct RegisterRequest { ⏎ pub instance: String, ⏎ pub descriptor: Value,`
  - `crates/kvs3-kvcat/src/reconcile.rs:56`：`let durability = hdr(head, "kv-durability").unwrap_or("").to_string();`
  - `docs/install-deploy.md:191`：`kvcat.toml 设置相同 'temp_bucket'、'temp_ttl_s'、'temp_grace_s'。`
  - （不存在性）`python/kvs3/tools/lint.py`：grep -n "temp_bucket\\|kvcat.toml\\|s3_bucket" python/kvs3/tools/lint.py → 无输出（exit=1）

### OR-39 — 修正后通过（medium）

- **核实后的行为**：kvcat 的状态与 WAL 是 zstd 压缩的 JSON，直接由结构体序列化，没有版本号，也没有“读者必须支持的特性”标记；读取端对未知字段静默忽略。R3 新增的 durability、seg、seg_off、mac 与 state_id 都以 serde 默认值方式加入。对照上一发布版本的源码，二进制回滚的实际过程是：旧 kvcat 把新布局下的状态对象当成一个名字含斜杠的 namespace 读入，丢掉它不认识的字段，在 300 s 内把缺字段的状态写回同一个 key；再升级后，这些对象被当成 legacy 对象（seg 为空），WAL 因 state_id 重新生成而全部作废，若开启过 segment，则对应 segment 在启动 reconcile 中被当作孤儿删除（与 OR-11 叠加）。snapshot 二进制格式有代际 magic 与未知 flags 拒绝；HTTP 路由有 /v1 前缀但没有能力协商；epoch 文件带 version 字段但不校验。
- **子论点**：
  - [CONFIRMED] state-latest（PersistedNsState/NsState）与 WAL（PersistedWal）没有格式版本字段 —— snapshot.rs:117-132、138-145；state.rs:199-268；全仓检索 format_version/schema_version 无结果。
  - [CONFIRMED] Obj 的 durability/seg/seg_off/mac 依赖 serde(default)，旧版本读新状态会静默丢弃这些字段并在下次持久化时覆盖 —— 用上一发布版本（32b6a4e）的源码坐实：其 Obj 没有这四个字段、全仓没有 deny_unknown_fields；其命名空间枚举不排除含 '/' 的名字，会把新布局的 kvcat-meta/<bucket>/<ns>/state-latest.zst 当成名为 <bucket>/<ns> 的 ns 加载，并在每 300 s 的 persist_all 中无条件写回同一个 key。写回的状态没有 seg/durability/mac，也没有 state_id，后者使再次升级后所有 WAL 段被当作异代丢弃。
  - [CORRECTED] snapshot 二进制只有 KVS3SNP2 magic —— 不止 magic：magic 自带代际，解码器对未知 flags 与未知 filter kind 直接报错（snapfmt.rs:183-186、32-34），具备基本的 fail-closed 能力。缺版本保护的是 state 与 WAL。
  - [CORRECTED] kvcat 与 engine 之间的 HTTP 协议没有版本与能力协商 —— 路由带 /v1 路径前缀（api.rs:23-37），缺的是能力协商：例如旧 kvcat 没有 /segmap 时，新 engine 的 segment GET 只能整 job 失败（install-deploy.md:324 已把这点写成升级顺序要求）。
  - [CONFIRMED] （复核补充）epoch 文件写入了 version 字段但读取时不校验 —— state.rs:2343-2348 写 "version": 1；parse_epoch_doc（:2268-2293）只读 bucket/epoch/generation/model_fp。
- **已排查的缓解因素**：(1) snapshot 二进制的 magic 与 flags 检查：存在，覆盖不到 state/WAL。(2) WAL 有 base_seq、base_state_id 连续性校验：防错位回放，不防格式不兼容。(3) 引擎侧对未知 claim 状态有兜底枚举、对缺省字段有默认值：属向前兼容的零散处理。(4) 文档：install-deploy.md:324 规定了 segment 的升级顺序与“回滚只需 segment_max_chunks=0”，没有禁止二进制降级，也没有降级预检。(5) 版本字段或降级拒绝逻辑：不存在。
- **对 R4 的修正**：1) “snapshot 仅有 magic”不准确：snapshot 二进制对未知 flags 与 filter kind 是 fail-closed 的。2) “HTTP 协议无版本”不准确：有 /v1 路径前缀，缺的是能力协商。3) 降级覆盖并非只是推测：已用上一发布版本源码确认会在 300 s 内改写新布局状态文件，并且连 state_id 一并丢失。4) 补充：epoch 文件的 version 字段写而不读。行号无漂移。
- **量化复算**：R4 本条无数值。复核补充：上一发布版本的持久化周期为 300 s（其 main.rs 的 persist 循环），即降级后最迟 300 s 内新布局状态文件被改写。
- **级别判断**：维持 medium：触发条件是二进制回滚这一边缘操作，默认（未开 segment）部署下的后果是 durability 分类与 WAL 丢失，影响有界。需注意升级条件：一旦开启 segment，回滚加再升级会导致全部 segment 被清扫，届时应按 high 处理；修复成本低，建议与 OR-11 同批完成。
- **R4 修复建议评估**：insufficient；更优修复：R4 的“加 format_version、读到更高版本拒绝且不写回”只能保护今后的版本，保护不了已经发布、不认识该字段的旧二进制。需要补两点：(1) 让旧二进制看不到新格式：新格式改用旧版本枚举规则匹配不到的对象名（例如不再以 /state-latest.zst 结尾，或迁到带版本号的前缀），并写一个清单对象记录当前格式版本与最低可读版本。(2) 采用特性位而非单一版本号：state 与 WAL 头部带“必须理解”的特性集合（如 segment、durability），读者遇到未知特性即拒绝加载并拒绝写回，沿用 snapshot 二进制已有的 flags 做法；已知结构体对持久化格式启用严格解析。协议侧在 register 响应中返回能力集合，engine 在 kvcat 不支持 segmap 时自动停用 segment 写入，而不是靠文档约定升级顺序。最后加一条升级与降级矩阵测试：用上一版本二进制读写当前状态后对象数与字段不丢失，或明确拒绝启动。
- **需实测**：用 32b6a4e 的 kvcat 二进制指向当前版本写出的 meta 桶启动，等待一个持久化周期后下载 state-latest.zst，检查 Obj 是否丢失 seg/durability/mac 与 state_id；再换回当前版本启动，统计 WAL 被忽略的告警与 seg_deleted。
- **核验员证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:139-140`：`pub struct PersistedWal { ⏎ pub base_seq: u64,`
  - `crates/kvs3-kvcat/src/snapshot.rs:118-119`：`struct PersistedNsState { ⏎ objs: HashMap<String, Obj>,`
  - `crates/kvs3-kvcat/src/state.rs:152-153`：`#[serde(default)] ⏎ pub seg: String,`
  - `crates/kvs3-kvcat/src/snapshot.rs:1116`：`let mut ns_state: NsState = match serde_json::from_slice(&raw) {`
  - `crates/kvs3-common/src/snapfmt.rs:184-185`：`if flags & !1 != 0 { ⏎ return Err("snapshot unknown flags".into());`
  - `crates/kvs3-kvcat/src/api.rs:25-26`：`.route("/v1/ns/{ns}/snapshot", get(snapshot)) ⏎ .route("/v1/ns/{ns}/delta", get(delta))`
  - `crates/kvs3-kvcat/src/state.rs:2344-2345`：`"version": 1, ⏎ "epoch": epoch,`
  - （不存在性）`crates/kvs3-kvcat/src`：grep -rn "format_version\\|schema_version\\|FORMAT_VERSION\\|SCHEMA_VERSION" crates/kvs3-kvcat/src crates/kvs3-common/src → 无输出。
- **批复官结论**（同意核验员）：state 与 WAL 是无版本 JSON，未知字段静默忽略。我核对了旧提交源码：旧 kvcat 会把 kvcat-meta/<bucket>/<ns>/state-latest.zst 当作名为 <bucket>/<ns> 的 ns 读入，丢掉不认识的字段，并在 300 s 内写回同一键，连 state_id 一并丢失。再升级时 WAL 因 state_id 不符全部作废。维持 medium：触发条件是二进制回滚，默认部署的损失有界；启用 segment 后，回滚再升级会叠加 OR-11 清扫全部 segment，届时按 high 处理。
- **批复官修正**：1) snapshot 二进制不止 magic，对未知 flags 与 filter kind 会拒绝。2) HTTP 路由有 /v1 前缀，缺的是能力协商。3) 首轮所称“上一发布版本”实为上一轮评审的提交 32b6a4e，项目没有正式发布记录。4) epoch 文件的 version 只写不读。5) R4 的“加 format_version、遇高版本不写回”保护不了已存在的旧二进制。
- **批复官建议的修复**：(1) 新格式换一个旧枚举规则匹配不到的对象名或版本化前缀，并写 manifest 记录当前版本与最低可读版本。(2) 用“必须理解的特性位”代替单一版本号，沿用 snapshot flags 的做法；遇到未知特性拒绝加载，也拒绝写回。(3) register 响应返回能力集，kvcat 不支持 segmap 时引擎自动停用 segment 写入。(4) CI 增加升级与降级矩阵：用上一版二进制读写当前状态后字段不丢失，或明确拒绝启动。建议与 OR-08 的流式/分片持久化一起改格式，只迁移一次。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:118-120`：`struct PersistedNsState { ⏎ objs: HashMap<String, Obj>, ⏎ child_count: HashMap<String, u32>,`
  - `crates/kvs3-kvcat/src/snapshot.rs:139-140`：`pub struct PersistedWal { ⏎ pub base_seq: u64,`
  - `crates/kvs3-kvcat/src/state.rs:152-153`：`#[serde(default)] ⏎ pub seg: String,`
  - `crates/kvs3-common/src/snapfmt.rs:184-185`：`if flags & !1 != 0 { ⏎ return Err("snapshot unknown flags".into());`
  - `crates/kvs3-kvcat/src/state.rs:2344-2345`：`"version": 1, ⏎ "epoch": epoch,`
  - `crates/kvs3-kvcat/src/state.rs:2282`：`let epoch = v.get("epoch").and_then(|x| x.as_u64()).unwrap_or(0);`

### OR-40 — 修正后通过（medium）

- **核实后的行为**：实例级读写开关只存在于 kvcat 进程内存的 instances 表。丢失途径有三条：kvcat 重启；实例停止心跳超过 300 s（被任意其它实例的心跳清理）；vLLM 进程重启（真实 vLLM 下缺省实例 ID 是每次启动新生成的 UUID，模板未固定 engine_id 或 instance_id）。三种情况下实例都会以读写全开的默认值重新注册，kvcat 侧没有日志或指标提示“曾被禁用的实例恢复了”。此外接口对未知实例返回 404，无法在实例上线前预置隔离。
- **子论点**：
  - [CONFIRMED] admin flags 接口只修改内存中的 instances 表 —— state.rs:2209-2219。
  - [CONFIRMED] instances 表不进入持久化；namespace 级 read/write_enabled 有持久化 —— state.rs:1282、1336；snapshot.rs:117-132（:129-130 为 ns 级开关）。
  - [CONFIRMED] kvcat 重启后 flags 丢失，实例以默认开启状态重新出现 —— heartbeat 对未知实例用 Instance::new 重建，默认 read_enabled/write_enabled 为 true（state.rs:2129-2131、987-988）。
  - [CORRECTED] 实例 ID 缺省为 hostname:pid:dp_rank，vLLM 重启换 pid 后旧标记失效 —— 真实 vLLM 0.35.0 下缺省 ID 不是这个：spec_instance_id 先取 OffloadingConfig.engine_id（compat.py:197-199），而 vLLM 在未显式配置时把 engine_id 设为每次进程启动新生成的 uuid4。hostname:pid:dp_rank 只是 engine_id 为空时的回退（mock 环境）。结论不变且更强：每次 vLLM 重启都会换 ID。
  - [CONFIRMED] （复核补充）实例静默超过 300 s 也会丢 flags，无需任何重启 —— 任一实例的 heartbeat 都会清除 300 s 未心跳的实例条目（state.rs:2128）；被禁用实例若因加载大模型或网络分区停跳超过 5 分钟，恢复后以默认开启重建。R4 未提。
  - [CONFIRMED] （复核补充）无法对尚未心跳的实例预置 flags —— set_flags 对未知实例返回 None，接口返回 404（api.rs:277）。
- **已排查的缓解因素**：(1) 本机开关文件 /run/kvs3/disable（engine 每秒轮询）在主机重启前一直有效，是文档列出的并行手段。(2) namespace 级 write_enabled 会持久化，但它由 GC 按水位自动改写，没有管理接口，不能替代实例级隔离。(3) 模板与文档中没有要求固定 instance_id 或 engine_id（grep -rn "engine_id\|\"instance_id\"" deploy/vllm 无输出）。(4) flags 的持久化、审计日志或默认策略配置：不存在。
- **对 R4 的修正**：1) 实例 ID 缺省值写错：真实 vLLM 0.35.0 下是 engine_id（未配置时为每进程 uuid4），hostname:pid:dp_rank 只是回退分支。2) 漏了第三条丢失路径：300 s 无心跳即清除实例条目。3) 漏了“未知实例无法预置”。4) R4 建议按“稳定 engine_id”持久化，其前提不成立（见 better_fix）。行号无漂移。
- **量化复算**：实例条目保留时间为 300,000 ms（state.rs:2128）；活跃判定窗口为 5,000 ms。R4 本条无数值声明。
- **级别判断**：维持 medium：这是事故处置手段的可靠性缺口，被隔离的实例会在无提示的情况下恢复读写；但影响限于单实例，且有本机开关文件可替代，不到 high。
- **R4 修复建议评估**：insufficient；更优修复：R4 的方案依赖“稳定的 engine_id”，而它缺省每次启动都变，照做会得到一张永远匹配不上的持久化表。建议：(1) 先解决身份：模板与配置工具强制写入稳定的 instance_id（例如主机名加 GPU 组或 DP rank，或 systemd 实例名），kvcat 对同一 ns 内出现的随机 UUID 形态 ID 给出告警。(2) flags 改为按选择器持久化（实例 ID、主机、namespace 任一维度），存入 kvcat 的元数据并随 WAL 落盘，匹配在心跳时进行，从而可以预置、可以跨重启、不受 300 s 清理影响。(3) 新实例与未知实例的默认策略可配置，并在“曾被禁用的身份重新出现”时打日志与指标。(4) 接口返回当前生效的规则列表，便于审计。
- **需实测**：对一个实例设置 write_enabled=false 后：(a) 重启 kvcat；(b) 暂停该实例心跳 6 分钟并保持另一实例心跳；(c) 重启 vLLM 进程。三种情况下分别读取该实例下一次心跳响应中的 write_enabled，预期均为 true。
- **核验员证据**：
  - `crates/kvs3-kvcat/src/state.rs:2209-2211`：`pub fn set_flags(&self, id: &str, flags: &FlagsRequest) -> Option<(bool, bool)> { ⏎ let mut map = self.instances.write().unwrap(); ⏎ let inst = map.get_mut(id)?;`
  - `crates/kvs3-kvcat/src/state.rs:2128`：`inst_map.retain(|_, i| now_ms.saturating_sub(i.last_heartbeat_ms) <= 300_000);`
  - `crates/kvs3-kvcat/src/state.rs:987-988`：`read_enabled: true, ⏎ write_enabled: true,`
  - `crates/kvs3-kvcat/src/snapshot.rs:129-130`：`read_enabled: bool, ⏎ write_enabled: bool,`
  - `python/kvs3/compat.py:197-199`：`engine_id = getattr(cfg, "engine_id", None) if cfg is not None else None ⏎ if engine_id: ⏎ return str(engine_id)`
  - `vllm-0.35.0:vllm/config/kv_transfer.py:132-133`：`if self.engine_id is None: ⏎ self.engine_id = str(uuid.uuid4())`
  - `crates/kvs3-kvcat/src/api.rs:277`：`Err(e) => json_error(404, "not_found", &e),`
  - `docs/config-reference.md:389`：`| /run/kvs3/disable | 实例级开关文件（引擎 1s 轮询；仅本地运维开关，不替代 kvcat flags） |`
- **批复官结论**（同意核验员）：核对成立。flags 丢失有三条路径：kvcat 重启；实例静默超过 300 s；vLLM 重启换 UUID。任一情况下被隔离的实例都会以读写全开重新出现，且没有日志或指标。维持 medium：影响限于单实例，且有本机开关文件可替代；但它是文档列出的事故处置手段，失效会误导运维。
- **批复官修正**：1) 实例 ID 缺省值写错：真实 vLLM 0.35.0 下是每进程 uuid4，hostname:pid:dp_rank 只是 engine_id 为空时的回退（mock 环境）。2) 漏了 300 s 无心跳清除这条路径，它不需要任何重启。3) 漏了无法对未上线实例预置。4) R4 建议按“稳定 engine_id”持久化，其前提不成立，照做会得到一张永远匹配不上的表。
- **批复官建议的修复**：(1) 先解决身份：instance_id = 配置前缀 + 主机名 + DP rank，由 tier 自动拼接，不直接采用配置原值；kvcat 拒绝同名并发注册。(2) flags 改为按选择器（实例、主机、namespace）持久化，随 WAL 落盘，在心跳时匹配。这样可预置，可跨重启，也不受 300 s 清理影响。(3) “曾被禁用的身份重新出现”时打日志并计数。(4) 增加列出实例与生效规则的只读接口。心跳本就每秒一次，匹配开销可忽略。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/state.rs:2209-2211`：`pub fn set_flags(&self, id: &str, flags: &FlagsRequest) -> Option<(bool, bool)> { ⏎ let mut map = self.instances.write().unwrap(); ⏎ let inst = map.get_mut(id)?;`
  - `crates/kvs3-kvcat/src/state.rs:2128`：`inst_map.retain(|_, i| now_ms.saturating_sub(i.last_heartbeat_ms) <= 300_000);`
  - `crates/kvs3-kvcat/src/state.rs:987-988`：`read_enabled: true, ⏎ write_enabled: true,`
  - `python/kvs3/compat.py:197-199`：`engine_id = getattr(cfg, "engine_id", None) if cfg is not None else None ⏎ if engine_id: ⏎ return str(engine_id)`
  - `vllm-0.35.0:vllm/config/kv_transfer.py:132-133`：`if self.engine_id is None: ⏎ self.engine_id = str(uuid.uuid4())`
  - `docs/install-deploy.md:415`：`- 实例级：kvcat 管理接口设置 flags（需 admin token），或 vLLM 主机 /run/kvs3/disable 开关文件（引擎 1s 轮询）：`

### OR-41 — 修正后通过（medium）

- **核实后的行为**：mocks3 的 S3 数据面只有两条路由：bucket 级的 LIST 与批量删除，对象级的 GET/HEAD/PUT。PUT 处理函数不读取任何条件头，也不读取 query；multipart 的三个控制请求没有对应方法。键名校验只拒绝空串、前导 /、// 与 NUL，真实 RustFS 1.1.0 还有长度、段长、点段和控制字符四类规则。客户端侧的 multipart 与条件写都已实现并被引擎的 RDMA PUT 路径（put.rs:558、605、657、710）和 kvcat 的 epoch 持久化（state.rs:2350）使用。引擎的清理路径用的是批量删除（put.rs:228-237），mocks3 支持。
- **子论点**：
  - [CONFIRMED] mocks3 路由只有 bucket 的 list/批删和对象的 get/head/put，没有 multipart —— api.rs:62-66。multipart 的 POST ?uploads=、POST ?uploadId=、DELETE ?uploadId= 会落到未注册的方法上；PUT ?partNumber=&uploadId= 会被当作普通 PutObject（处理函数不读取 query）。
  - [CONFIRMED] mocks3 不实现 If-Match —— put_object_inner 不读取任何条件头，带过期 ETag 的条件写永远返回 200。
  - [CONFIRMED] 键名校验过宽（只拒绝空串、前导 /、// 和 NUL） —— 已对照 RustFS 1.1.0 源码：真实服务端还拒绝总长超过 1024、任一段超过 255 字节、trim 后为 . 或 .. 的段，以及新对象中的 XML 非法控制字符。
  - [CONFIRMED] 客户端侧 multipart 存在（http1.rs:1845+） —— create_multipart 在 :1848，complete_multipart 在 :1982，abort_multipart 在 :2010；条件写在 :2064-2084 发送 if-match。
  - [CORRECTED] RDMA PUT 的 multipart 三阶段/Abort 无法在 tier-1 回归 —— 在 mocks3 上确实无法回归，但控制流在 Rust 单测层已有覆盖：kvs3-engine lib.rs:6559-6636 的脚本化假 S3 加假 RdmaTransport 支撑了 7 个 rdma_put_* 用例。缺的是有状态的端到端语义、Python/tier 级覆盖，以及对真实 RustFS 响应形状的取证。
  - [CONFIRMED] epoch 条件写的 412 路径无法在 tier-1 回归 —— 而且更糟：MemoryStore 实现了 If-Match→412，但 kvcat 的 3 处 412 分支（state.rs:2382、2413、2450）在任何层级都没有测试触发。
  - [CONFIRMED] 键名边界 bug 可能只在真实 RustFS 暴露 —— 机制成立。当前 kvs3 自己生成的对象键和段键是定长十六进制加受限字符，并经客户端校验，不会触发这些规则；风险在未经校验的外部输入（见 OR-02）和未来的键格式变更。
- **已排查的缓解因素**：(1) multipart 控制流是否在别处已有回归：有，引擎 lib.rs 中 7 个 rdma_put_* 单测（:6682、6793、6856、6897、6930、6977、7010）覆盖正常路径、拒绝回退、Complete 不确定或 4xx、Create 失败等；http1.rs:3290-3640 还有线格式单测。(2) 412 是否在别处可测：MemoryStore 实现了语义并自带单测（memory.rs:436），但 kvcat 没有任何测试触发自己的 412 分支。(3) mocks3 是否可能被 RDMA 模式真正打到：不能——没有 libnixl 时引擎直接走 HTTP；即使有，Create 得到错误也会回退到 HTTP PutObject，测试会“通过”但并没有覆盖 multipart。(4) kvs3 自己生成的键是否会触发 RustFS 更严的规则：不会（key.rs 中的格式是定长十六进制并经 validate_object_key 校验）。
- **对 R4 的修正**：1) “multipart 三阶段/Abort 无法在 tier-1 回归”需要收窄：控制流在 Rust 单测层已有 7 个用例，缺的是有状态的端到端语义（uploadId 生命周期、Complete 之后对象与元数据能被 GET 校验、Abort 清理、SigV4）和对真实 RustFS 的验证；脚本化假服务器返回的响应头形状（如 x-amz-rdma-reply）是开发者的假设，没有对真实 RustFS 取证。2) 412 一项更糟：不仅 mocks3 忽略 If-Match，kvcat 的 412 分支在任何层级都没有测试。3) 补充：mocks3 的“保真样本”是自证的，注释称来自真实 RustFS 1.1.0，实际内容是 mock 自己的输出。4) R4 行号准确。
- **量化复算**：mocks3 缺失而真实 RustFS 1.1.0 执行的键名规则 4 条；multipart 操作 4 个（Create、UploadPart、Complete、Abort）全部缺失；条件写头 2 个（If-Match、If-None-Match）被忽略；kvcat 中 3 处 412 分支没有任何测试触发。均为计数。
- **级别判断**：维持 medium：属于测试替身保真度缺口，影响有界——RDMA 是可选模式且有回退，epoch 写冲突需要两个并发写者，kvs3 自己生成的键不会触发更严的规则。但 mocks3 是 tier-1 的地基，它的偏差会让上层测试得出错误的“通过”。
- **R4 修复建议评估**：insufficient；更优修复：只让 mocks3 “实现最小 multipart/If-Match” 仍然是自己写、自己验，建议改为以真实 RustFS 为准：(1) 双后端一致性套件：同一组 S3 语义用例既跑 mocks3（PR），也跑真实 RustFS 1.1.0 容器（nightly，或作为 PR 的 service container），由真实响应自动生成 fixtures，替换现在由 mock 自己生成的 MS-06 样本。(2) mocks3 补齐语义：If-Match/If-None-Match 返回 412；有状态的 multipart（含 NoSuchUpload）；键名规则直接移植 RustFS 的 check_bucket_and_object_names 与 check_new_object_args。(3) RDMA 路径：用开启 nixl 特性的 RustFS，按其文档以 UCX_TLS=tcp,self 加 RUSTFS_NIXL_DEVICE_CHECK=false 做软件回环，在 nightly 跑 GET、分片 PUT、Abort 和拒绝回退的功能测试，不需要 RDMA 网卡。(4) kvcat 的 412 分支加注入式单测：包一层 ObjectStore，在读取与条件写之间改写 epoch 对象，断言重试、三次失败后的报错和内存 epoch 不回退。
- **需实测**：对真实 RustFS 1.1.0 运行同一组用例并记录状态码和响应体：带错误 If-Match 的 PUT（预期 412）；Create→UploadPart→Complete 和 Abort；超长键、超长段、含 . 段的键；再与 mocks3 的结果逐项对比。
- **核验员证据**：
  - `crates/kvs3-mocks3/src/api.rs:62-66`：`get(get_object).head(head_object).put(put_object),`
  - （不存在性）`crates/kvs3-mocks3/src`：命令 `rg -n -i 'if-match\|if_match\|if-none-match\|uploads\|uploadId\|partNumber\|multipart' crates/kvs3-mocks3/src` 无输出（exit 1）。
  - `crates/kvs3-mocks3/src/rustfs_rules.rs:2-13`：`if key.starts_with('/') || key.contains("//") {`
  - `rustfs-1.1.0:crates/ecstore/src/bucket/utils.rs:383-385`：`if object.len() > 1024 {`
  - `rustfs-1.1.0:crates/ecstore/src/bucket/utils.rs:468-471`：`if segment.len() > MAX_OBJECT_KEY_SEGMENT_BYTES {`
  - `rustfs-1.1.0:crates/ecstore/src/bucket/utils.rs:283-286`：`"." | ".." => return true,`
  - `crates/kvs3-common/src/s3/http1.rs:1848`：`pub async fn create_multipart(`
  - `crates/kvs3-common/src/s3/http1.rs:2082-2084`：`extra.insert("if-match".into(), etag.to_string());`
- **批复官结论**（同意核验员）：mocks3 的 S3 数据面只有 bucket 级 LIST 与批量删除、对象级 GET/HEAD/PUT；PUT 处理函数（api.rs:431 起）不读取任何条件头与 query，multipart 的三个控制请求没有对应方法；键名校验只拒绝空串、前导 /、// 与 NUL，而真实 RustFS 1.1.0 还有总长 1024、单段 255 字节、点段等规则。客户端侧的 multipart 与条件写都已实现并被引擎 RDMA PUT 与 kvcat epoch 持久化使用。kvs3 自己生成的对象键与段键是定长十六进制加受限字符并经 validate_object_key 校验，不会触发更严的规则。维持 medium：测试替身保真度缺口，影响有界，但 mocks3 是 tier-1 的地基。
- **批复官修正**：1) 「multipart 三阶段/Abort 无法在 tier-1 回归」需收窄：引擎 lib.rs 有 10 个 rdma_put_* 单测（:6682、6793、6856、6897、6930、6977、7010、9435、9610、11365；验证者只数到 7 个），对着脚本化假 S3 覆盖了控制流；缺的是有状态的端到端语义、Python/tier 级覆盖以及对真实 RustFS 响应形状（如 x-amz-rdma-reply）的取证。2) 412 一项更糟：不仅 mocks3 忽略 If-Match，kvcat 的 3 处 412 分支在任何层级都没有测试触发。3) mocks3 的「保真样本」是自证的（注释称来自真实 RustFS 1.1.0，内容是 mock 输出）。4) R4 行号准确。
- **批复官建议的修复**：以真实 RustFS 为准，而不是只让 mock 多实现几个接口：(1) 双后端一致性套件：同一组 S3 语义用例既跑 mocks3（PR）也跑真实 RustFS 1.1.0 容器（nightly 或 PR 的 service container），由真实响应自动生成 fixtures 替换 MS-06 自写样本。(2) mocks3 补齐语义：If-Match/If-None-Match 返回 412；有状态 multipart（含 NoSuchUpload、Abort）；DeleteObjects 逐键 Error 注入；键名规则直接移植 RustFS 的 check_bucket_and_object_names；按 access key 加载 deploy/iam 策略（与 OR-03 合并）。(3) RDMA 路径：用开启 nixl 特性的 RustFS 做软件回环，在 nightly 跑 GET、分片 PUT、Abort 与拒绝回退的功能测试。(4) kvcat 的 412 分支加注入式单测：包一层 ObjectStore，在读取与条件写之间改写 epoch 对象，断言重试、三次失败后的报错与内存 epoch 不回退。
- **批复官证据**：
  - `crates/kvs3-mocks3/src/api.rs:65`：`get(get_object).head(head_object).put(put_object),`
  - （不存在性）`crates/kvs3-mocks3/src`：命令 `rg -n -i 'if-match\|if_match\|if-none-match\|uploads\|uploadId\|partNumber\|multipart' crates/kvs3-mocks3/src` 无输出（exit 1）
  - `crates/kvs3-mocks3/src/rustfs_rules.rs:6`：`if key.starts_with('/') || key.contains("//") {`
  - `rustfs-1.1.0:crates/ecstore/src/bucket/utils.rs:383`：`if object.len() > 1024 {`
  - `rustfs-1.1.0:crates/ecstore/src/bucket/utils.rs:469`：`if segment.len() > MAX_OBJECT_KEY_SEGMENT_BYTES {`
  - `crates/kvs3-common/src/s3/http1.rs:2083`：`extra.insert("if-match".into(), etag.to_string());`

### OR-42 — 批复通过（medium）

- **核实后的行为**：多租户相关代码由三部分组成：网关侧的 rewrite（剥离客户端字段、按租户密钥注入 cache_salt、签发提示）、提示签名校验（hints.py）与请求侧解析（ReqState.parse）。仓库只提供函数，没有可运行的网关进程、部署模板或健康检查；租户密钥表默认为空。请求侧把 tenant 解析进 ReqState 后再无读取点。文档有三处与代码不符：两处把签名字段写成 gateway_sig，一处声称 kvs3.tenant 会写入元数据或 tenant 维度。租户间缓存隔离实际依靠 vLLM 的 cache_salt 进入块哈希，这要求所有请求都经过会注入盐的网关。
- **子论点**：
  - [CONFIRMED] gateway 只是库函数（rewrite/classify/choose_instance），仓库内没有可部署的网关 —— gateway/plugin.py:53-103、classify.py；TENANT_KEY 是空的模块级字典，需集成方自行填充；deploy/ 下无 gateway 文件。
  - [CONFIRMED] ReqState.tenant 被解析并保存，但没有任何策略或指标使用它 —— request_state.py:132、157；python/kvs3 中对 .tenant 属性的读取为零（仅 tools/warmup.py 的命令行参数同名）。
  - [CONFIRMED] 文档写的签名字段是 gateway_sig，代码里是 sig —— docs/config-reference.md:417、docs/migration-r3.md:63 对 hints.py:10、42。
  - [CONFIRMED] 不经网关直连时，租户隔离没有代码层面的保证 —— 隔离完全依赖网关注入 cache_salt；真实 vLLM 把 cache_salt 混入首块哈希（kv_cache_utils.py:699-702），没有网关时由客户端自行决定是否带盐。
- **已排查的缓解因素**：(1) trust_client_hints 默认 signed，未签名提示被忽略并计数——能防伪造的 class 提示，与租户隔离无关。(2) namespace.tenant_partition 进入 ns_id，可做部署级静态隔离，lint 在设置它时要求开启 MAC——是每实例固定的分区，不是请求级租户隔离。(3) 网关的单元测试存在（tests/unit/test_gateway_tools.py），覆盖的是函数行为。结论：没有可部署件，也没有强制所有请求经过网关的机制。
- **量化复算**：本条无数值声明。
- **级别判断**：维持 medium：属于功能宣称与可交付物之间的差距加文档错误，直连部署的隔离水平与原生 vLLM 相同，没有新增的直接危害，但会误导多租户部署与网关实现者。
- **R4 修复建议评估**：adequate；更优修复：R4 的方案可用，补充三点：(1) 文档修正应包含第三处（kvs3.tenant 的“写入 metadata/tenant 维度”说法），并在文档中写明没有网关时不提供租户隔离。(2) 若把 tenant 纳入指标，不要作为高基数标签放在调度线程的热路径上，建议做成采样审计日志或限定基数的分桶。(3) 若交付网关示例，同时提供“所有入口都注入 cache_salt”的端到端测试，以及密钥轮换说明。
- **需实测**：不需要运行即可定性。可选验证：两个租户不经网关发送相同前缀，观察第二个请求命中冷层（说明无隔离）；经 rewrite 注入不同 cache_salt 后不再命中。
- **核验员证据**：
  - `python/kvs3/gateway/plugin.py:53`：`def rewrite(body: dict, tenant: str, *, headers: Optional[dict] = None,`
  - `python/kvs3/gateway/plugin.py:14`：`TENANT_KEY: dict[str, bytes] = {}`
  - `python/kvs3/request_state.py:157`：`tenant=data["tenant"],`
  - `python/kvs3/hints.py:10`：`_REQUIRED_TYPES = ("class", "tenant", "persist", "max_offload_tokens", "ts", "nonce", "digest", "sig")`
  - `docs/migration-r3.md:63`：`- 'trust_client_hints' 默认 'signed'：没有网关签名（'kv_transfer_params.kvs3.gateway_sig'）`
  - `docs/config-reference.md:408`：`| kvs3.tenant | string/null | 写入 metadata/tenant 维度 |`
  - （不存在性）`deploy`：find deploy -iname '*gateway*' → 无输出。
  - （不存在性）`python/kvs3`：grep -rn "\.tenant\b" python/kvs3 → 仅 python/kvs3/tools/warmup.py:34 的 args.tenant（命令行参数），没有对 ReqState.tenant 的读取。

### OR-43 — 修正后通过（low）

- **核实后的行为**：reclaim_namespaces 的顺序是：读锁下选出空且空闲的 ns；无锁 await 对 meta 桶的 DeleteObjects（snap 与 state 两个键）；只判断 HTTP 状态是否为 200；写锁下无条件 map.remove 并清内存簿记。RustFS 1.1.0 在全部键被拒绝时仍返回 200 加逐键 AccessDenied，所以在模板 IAM（meta 桶没有 DeleteObject）下回收只在内存生效，state、snap、WAL 都留在桶里，下次重启该 ns 又被加载。legacy 发现逻辑与 R4 描述一致。
- **子论点**：
  - [CONFIRMED] reclaim_namespaces 只删 snap 与 state，不清理 wal/ 与 legacy wal-latest.zst —— gc.rs:320-326。
  - [CONFIRMED] forget_namespace_runtime 只清内存 —— state.rs:1713-1721。
  - [CORRECTED] 回收后 meta 桶残留孤儿 WAL 对象 —— 有条件成立。ns 被回收前至少空闲 3600 s，而最后一次 seq 变化之后不超过 300 s 的全量持久化已清掉全部 WAL 段（snapshot.rs:397），正常情况下回收时已没有 WAL。残留只出现在：WAL 清理失败（模板 IAM 对 meta 桶没有 DeleteObject，此时必然失败，见 OR-03）、persist_full_interval_s=0、或全量持久化失败。残留段因 state_id 绑定且没有 state-latest，不会被重放。
  - [CONFIRMED] list_persisted_namespaces_checked 仅当新布局列表为空才扫描 legacy —— snapshot.rs:960-989。
  - [CONFIRMED] 新旧布局并存时 legacy ns 不会被加载 —— 升级后第一次启动会从 legacy 加载全部 ns，但加载后被标记为已持久化（snapshot.rs:1164），只有发生变更的 ns 才写入新布局；第二次重启时新布局非空，未变更的 legacy ns 不再被加载，目录从空开始，靠启动 reconcile 逐对象 HEAD（并发 8）重新收编。
- **已排查的缓解因素**：state_id 绑定能防止残留 WAL 被重放到同名的新 ns（snapshot.rs:185-196、806-812）；ns 重新出现后的第一次全量持久化会清掉 wal/ 前缀下的全部残留；cleanup_wal_objects 自身检查逐键错误。没有找到：回收路径对 WAL 的清理、对逐键错误的检查、S3 await 之后对 ns 是否仍为空的复核、legacy ns 的一次性迁移写。
- **对 R4 的修正**：1) 残留 WAL 的前提需要写明（清理失败或关闭周期性全量持久化）；与 OR-03 叠加时不只是 WAL，连 state 与 snap 也删不掉。2) R4 未提：回收不检查 DeleteObjects 的逐键错误（gc.rs:328，对照 snapshot.rs:343）；S3 await 之后无条件移除 ns，与并发的 publish 和持久化存在竞态（见 V-CODE-1-A04）。3) WAL 清理失败后仍然 mark_wal_cleared，且状态没有变化时不会重试，注释里说的后续全量持久化会重试与代码不符。4) legacy 的后果应表述为目录被空目录取代并靠 reconcile 重建，而不是直到人工处理。
- **量化复算**：残留对象很小（单个 WAL 段是 KB 级的 zstd JSON）。模板 IAM 下 WAL 段无法删除，按每个 ns 每 30 s 至多 1 段计，上限为 2880 段/天/ns，启动时 LIST 该前缀的页数随之线性增长（估算）。
- **级别判断**：只涉及 meta 桶的小对象泄漏与一次性迁移边界，没有数据面影响。
- **R4 修复建议评估**：insufficient；更优修复：(1) 回收改为两阶段：写锁下把 ns 置为 Reclaiming 并复核仍为空、无活跃实例；持 persist_lock 依次删除 WAL、state、snap 并检查逐键错误；全部成功才从 map 移除，任一失败则恢复原状、退避重试并计数。(2) 读路径与持久化路径不再隐式建 ns，创建时即记录 last_active_ms。(3) legacy 发现改为两种布局都列出后合并去重；从 legacy 加载的 ns 不标记为已持久化，强制写一次新布局，成功后删除 legacy 键。(4) WAL 清理失败时不要 mark_wal_cleared，记录待清理标志，在下一次全量持久化 tick 无条件重试。(5) 契约测试：在只授予模板 IAM 的 mocks3 账号下执行回收与全量持久化，断言 meta 桶没有残留。
- **需实测**：在只授予模板 IAM 的账号下跑一次 ns 回收和一次全量持久化，检查 meta 桶残留与 namespaces_reclaimed_total；构造新旧布局并存的 meta 桶，验证第二次重启的加载结果。
- **核验员证据**：
  - `crates/kvs3-kvcat/src/gc.rs:318-326`：`state_key(&state.cfg.s3_bucket, &ns),`
  - `crates/kvs3-kvcat/src/gc.rs:327-340`：`Ok(r) if r.status == 200 => {}`
  - `crates/kvs3-kvcat/src/state.rs:1712-1721`：`pub fn forget_namespace_runtime(&self, ns: &str) {`
  - `crates/kvs3-kvcat/src/snapshot.rs:924-992`：`if out.is_empty() {`
  - `crates/kvs3-kvcat/src/snapshot.rs:336-356`：`Ok(Ok(res)) if res.status == 200 && res.errors.is_empty() => {}`
  - `crates/kvs3-kvcat/src/snapshot.rs:362-400`：`state.mark_wal_cleared(ns);`
  - `crates/kvs3-kvcat/src/snapshot.rs:1152-1168`：`state.mark_loaded_persisted(&ns, loaded_seq);`
  - `rustfs-1.1.0:rustfs/src/app/object/delete.rs:888-896`：`let _ = helper.complete_owned(&result, StatusCode::OK, &HeaderMap::new());`
- **批复官结论**（同意核验员）：回收不触碰 wal/ 与 legacy 发现条件偏窄都成立。正常情况下 ns 空闲 3600 s 之前全量持久化已清掉 WAL，所以残留只在清理失败时出现；模板 IAM 恰好让清理必然失败，而回收又把 200 加逐键 AccessDenied 当成功，结果是内存中移除、桶里保留、重启后复活。对象很小，无数据面影响，low。
- **批复官修正**：认可一审：残留 WAL 的前提是清理失败或关闭周期性全量持久化；legacy ns 丢失发生在升级后的第二次重启，后果是空目录加 reconcile 重建。
- **批复官建议的修复**：回收改为两阶段：写锁下置 Reclaiming 并复核仍为空，持 persist_lock 删除 WAL、state、snap 并检查逐键错误，全部成功才从 map 移除，否则恢复并退避重试。WAL 清理失败时保留待清理标志并在下一次全量周期无条件重试。legacy 发现改为两种布局合并去重，加载后强制写一次新布局。用只授予模板 IAM 的 mocks3 账号做契约测试。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/gc.rs:321`：`snap_key(&state.cfg.s3_bucket, &ns),`
  - `crates/kvs3-kvcat/src/gc.rs:328`：`Ok(r) if r.status == 200 => {}`
  - `crates/kvs3-kvcat/src/snapshot.rs:398`：`state.mark_wal_cleared(ns);`
  - `crates/kvs3-kvcat/src/snapshot.rs:960`：`if out.is_empty() {`
  - `rustfs-1.1.0:rustfs/src/app/object/delete.rs:894`：`let _ = helper.complete_owned(&result, StatusCode::OK, &HeaderMap::new());`
  - `deploy/iam/kvcat-policy.json:51`：`"arn:aws:s3:::kvcat-meta/kvcat-meta/*",`

### OR-44 — 修正后通过（low）

- **核实后的行为**：verify_hint 依次检查字段齐全与类型、|now−ts|<=300s、nonce/digest 非空、HMAC-SHA256 常量时间比较。nonce 不被记录，digest 不与任何请求内容比对。ReqState.parse 在 signed 模式下通过后直接采用 class/tenant/persist/max_offload_tokens（request_state.py:122-133），因此同一签名 hint 在 300s 内可用于其它请求。all 模式下字段非法只置 invalid，随后仍读取顶层 max_offload_tokens。
- **子论点**：
  - [CONFIRMED] verify_hint 只校验 ts 窗口、字段格式与 HMAC，无 nonce 去重 —— hints.py:46-78
  - [CONFIRMED] digest 未与请求绑定 —— digest 由网关对 tenant+正文文本计算，tier 的 ReqContext 中没有正文
  - [CONFIRMED] 300s 窗口内截获的 hint 可重放，影响 class/durability/persist/max_offload —— 前提是能在机群内明文链路截获，并把带 kvs3 字段的请求送达 vLLM
  - [CORRECTED] all 模式无效 hint 不置 rejected，客户端 max_offload_tokens 仍生效 —— 行为属实但非缺陷：该参数是 vLLM 原生请求参数，all 模式本就完全信任客户端，且它只会减少写入
- **已排查的缓解因素**：(1) 签名 hint 由网关生成并随请求发给 vLLM；网关对客户端自带 hint 要求验签通过且 tenant 等于已认证租户（plugin.py:34-50）。
(2) tier 无法校验 digest：vLLM 0.35.0 的 ReqContext 只有 req_id、kv_transfer_params、kv_hints 与 token 计数等（kv_offload/base.py:101-152）。
(3) 影响上界：只能改变对手自己请求的缓存策略，受写预算与 max_pending_bytes 约束。
- **对 R4 的修正**：1) “all 模式无效 hint 仍取客户端 max_off”行为属实但不是缺陷，建议降为说明。
2) 建议“引擎侧校验请求摘要”按现有 digest 定义无法实现。
3) R4 未提：signed 模式下未设置 KVS3_GATEWAY_HMAC_KEY 时，每个带 hint 的请求都会在调度线程上 open/read 一次密钥文件（request_state.py:32-44、122）。
4) R4 行号核对无误。
- **量化复算**：重放窗口 300s；nonce 为 8 字节随机但从不核对。密钥文件读取的每请求开销未实测，估计为十微秒量级。
- **级别判断**：需要机群内明文链路截获或绕过网关，且效果仅限于对手自身请求的缓存策略。
- **R4 修复建议评估**：insufficient；更优修复：(1) 把绑定对象从正文摘要改为 tier 可验证的字段：网关签入请求 ID，tier 校验 ctx.req_id 与之对应，无需 nonce 存储（需先确认网关指定的请求 ID 如何映射到 vLLM 的 req_id）。若仍要 nonce，用按 ts 分桶、容量有界的近期集合。
(2) 防截获的根本手段是传输层 TLS/mTLS（OR-33）。
(3) _load_hmac_key 按 mtime 缓存并低频刷新，去掉每请求文件 I/O。
(4) all 模式子项无需修改。
- **需实测**：单测：同一签名 hint 在 300s 内用于两个不同 req_id，确认两次都被接受；用 strace 或 py-spy 统计 on_new_request 中密钥文件读取次数与耗时。
- **核验员证据**：
  - `python/kvs3/hints.py:66-67`：`if abs(t_now - ts) > HINT_MAX_AGE_S:`
  - `python/kvs3/hints.py:71-72`：`if not isinstance(nonce, str) or not nonce or not isinstance(digest, str) or not digest:`
  - `python/kvs3/gateway/plugin.py:90-91`：`"digest": hints.request_digest(tenant, _body_text(body)),`
  - `python/kvs3/request_state.py:119-120`：`data, invalid = _validate_hint_fields(raw)`
  - `python/kvs3/request_state.py:150-151`：`max_off = _valid_max_off(params.get("max_offload_tokens"))`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/utils.py:79`：`raw = kv_transfer_params.get("max_offload_tokens") if kv_transfer_params else None`
  - `python/kvs3/request_state.py:122`：`ok, reason = hints.verify_hint(raw, _load_hmac_key(cfg))`
  - （不存在性）`python/`：grep -rn "nonce" python/ → 仅 hints.py:10,26,68,71 与 gateway/plugin.py:61,90；没有任何 nonce 存储或去重结构
- **批复官结论**（同意核验员）：无重放去重、摘要未绑定请求均属实，但重放只能改变对手自己请求的缓存策略，且受写预算与 pending 上限约束，前提还要能截获机群内明文链路。low。
- **批复官修正**：认可一审：all 模式仍读取顶层 max_offload_tokens 是预期行为而非缺陷；按现有 digest 定义引擎侧无法校验摘要；附带问题是 signed 模式在调度线程上每请求读一次密钥文件。
- **批复官建议的修复**：网关改签 tier 可验证的字段（请求 ID），tier 校验 ctx.req_id，与正文摘要脱钩，不需要 nonce 存储；密钥按 mtime 缓存并低频刷新，去掉调度线程上的文件 I/O；防截获靠 mTLS（OR-33）。
- **批复官证据**：
  - `python/kvs3/hints.py:66`：`if abs(t_now - ts) > HINT_MAX_AGE_S:`
  - `python/kvs3/hints.py:71`：`if not isinstance(nonce, str) or not nonce or not isinstance(digest, str) or not digest:`
  - `python/kvs3/gateway/plugin.py:91`：`"digest": hints.request_digest(tenant, _body_text(body)),`
  - `python/kvs3/request_state.py:122`：`ok, reason = hints.verify_hint(raw, _load_hmac_key(cfg))`
  - `vllm-0.35.0:vllm/v1/kv_offload/base.py:108`：`kv_transfer_params: dict[str, Any] | None = None`

### OR-45 — 修正后通过（low）

- **核实后的行为**：parse_amz_date（sigv4.rs:52-73）与 percent_decode（188-204）都按字节下标切 &str，切点落在多字节字符内部即 panic。parse_amz_date 只被 verify_request 调用（634 行）。percent_decode 被 canonical_query（173-174）以及 mocks3 的 authorize（api.rs:134，验签之前）、query_param（188-189）、get_admin_object（700）调用。engine 与 kvcat 只作为 S3 客户端使用签名函数，输入为自生成的纯 ASCII，不受影响。
- **子论点**：
  - [CONFIRMED] parse_amz_date 在 len==16 检查后按字节下标切片，非 ASCII 输入可 panic —— sigv4.rs:54、58
  - [CONFIRMED] percent_decode 的 &s[i+1..i+3] 在多字节字符跨界时 panic —— sigv4.rs:193-194
  - [CORRECTED] 远程可达性受 HeaderValue::to_str 与 URI 解析的 ASCII 约束（UNVERIFIED） —— 头部确被 to_str 挡住；但锁定的 http 1.6.0 允许 URI path/query 含 UTF-8，mocks3 在验签前即对 path 解码
  - [CONFIRMED] 主要风险在测试与未来调用方 —— engine/kvcat 只作为 S3 客户端，query 由 build_query→uri_encode 生成
- **已排查的缓解因素**：(1) 头部：to_str 失败变空串，不可达。
(2) URI：R4 设想的“URI 解析限 ASCII”在所锁定的 http 1.6.0 下不成立。
(3) sigv4.rs 中 grep is_ascii()/is_char_boundary 无结果。
(4) mocks3 是测试与 smoke 用的 mock，不在生产数据面。
- **对 R4 的修正**：1) 远程可达性需修正：头部路径不可达；URI 路径/查询在 http 1.6.0 下允许 UTF-8，mocks3 上很可能预认证可达（仍需运行确认 hyper/httparse 是否放行原始 UTF-8 字节）。
2) 影响面应写明仅限 mocks3 与未来的服务端调用方。
3) R4 行号核对无误。
- **量化复算**：无定量主张。
- **级别判断**：库内 panic 确定存在，但生产路径输入恒为 ASCII；可达面是测试用 mock 服务。
- **R4 修复建议评估**：adequate；更优修复：全程按字节解析：parse_amz_date 先要求 s.is_ascii()；percent_decode 在字节上做十六进制解码。补非 ASCII 负向单测与 fuzz 目标；mocks3 的 authorize 对非法路径返回 400。
- **需实测**：向 mocks3 发送 path 中 % 后紧跟多字节字符的原始请求，观察 handler panic 或连接重置；对 parse_amz_date、percent_decode、canonical_query 做 fuzz（任意 UTF-8 输入不得 panic）。
- **核验员证据**：
  - `crates/kvs3-common/src/s3/sigv4.rs:54`：`if s.len() != 16 || !s.ends_with('Z') || &s[8..9] != "T" {`
  - `crates/kvs3-common/src/s3/sigv4.rs:193-194`：`if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {`
  - `crates/kvs3-mocks3/src/api.rs:134`：`let raw_path = sigv4::percent_decode(uri.path());`
  - `crates/kvs3-mocks3/src/api.rs:91`：`let val = value.to_str().unwrap_or("").to_string();`
  - `Cargo.lock:374-375`：`version = "1.6.0"`
  - （外部）https://raw.githubusercontent.com/hyperium/http/master/CHANGELOG.md：Allow most UTF-8 characters in URI path and query.
- **批复官结论**（同意核验员）：库内 panic 条件确定存在。生产组件只作为 S3 客户端使用签名函数，输入由 uri_encode 生成，恒为 ASCII；服务端用法只在测试用的 mocks3。low。
- **批复官修正**：认可一审：R4 设想的“URI 解析限 ASCII”在锁定的 http 1.6.0 下不成立，但可达面只有 mocks3；是否真能送达还取决于 hyper/httparse 是否放行原始 UTF-8 字节，需运行确认。
- **批复官建议的修复**：全程按字节解析：parse_amz_date 先要求 s.is_ascii()，percent_decode 在字节上做十六进制解码；补非 ASCII 负向单测与模糊测试目标，mocks3 对非法路径返回 400。
- **批复官证据**：
  - `crates/kvs3-common/src/s3/sigv4.rs:54`：`if s.len() != 16 || !s.ends_with('Z') || &s[8..9] != "T" {`
  - `crates/kvs3-common/src/s3/sigv4.rs:194`：`if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {`
  - `crates/kvs3-mocks3/src/api.rs:134`：`let raw_path = sigv4::percent_decode(uri.path());`
  - `crates/kvs3-mocks3/src/api.rs:91`：`let val = value.to_str().unwrap_or("").to_string();`
  - （外部）https://raw.githubusercontent.com/hyperium/http/master/CHANGELOG.md：Allow most UTF-8 characters in URI path and query.

### OR-46 — 修正后通过（low）

- **核实后的行为**：WAL：代码写分段对象，legacy wal-latest.zst 只读兼容（snapshot.rs:25-30），全量持久化成功后删除全部分段与 legacy 键；文档 6 处仍描述单对象与“空 WAL 锚定”。槽位写入：HTTP GET 先校验 Content-Length 与 kv 头，随后把 body 直接写入目标槽位并流式计算 xxh3，最后才比对摘要，失败时槽位已被部分或完整覆盖；get.rs 的注释只说头校验在前，与实现一致。
- **子论点**：
  - [CONFIRMED] 文档仍把 WAL 写成单对象 wal-latest.zst —— 共 6 处、4 份文档：architecture.md:20、config-reference.md:343 与 365、install-deploy.md:182 与 282、ops-runbook.md:77。R4 漏列 install-deploy.md 的两处。
  - [CONFIRMED] 实现为 wal/{state_id}-{first}-{last}.zst 分段，全量持久化后删除全部 WAL 对象 —— snapshot.rs:45-56、610、397 与 333-339；与 config-reference.md:344 的“以空 WAL 锚定”不符。
  - [CONFIRMED] architecture.md:192 的“所有校验通过后才写槽位”与实现不符 —— http1.rs:969 先把已读前缀写入 dst，:972-983 边读边写，:984-987 才比对 xxh3；segment Range GET 与 RDMA GET 同样先写后验。
  - [REFUTED] get.rs:518-519 的注释同样不准确 —— 注释原文只说 header validation 先于写入，与 http1.rs:877-886（头校验）先于 :969（写入）一致，不需要改变其含义。
  - [CORRECTED] R4 列出的文档漂移清单完整 —— 另有一组同类漂移：docs/migration-r3.md:12-14、deploy/iam/README.md:27-28、docs/protocol.md:58-60 把 meta 布局写成 <meta>/<s3_bucket>/<ns>/…，代码实际是 <meta>/kvcat-meta/<s3_bucket>/<ns>/…（snapshot.rs:17-23）。
- **已排查的缓解因素**：检查了 ops-runbook.md:80-82 列出的日志关键字：只对应 legacy 单对象路径（ignoring WAL for ns），分段路径的关键字是 WAL segment for ns 与 stopping WAL replay，排障指引同样过期。失败的 GET 会让整个 job 失败，槽位内容不会被当作有效数据使用（属其它核验者范围，未在此展开）。
- **对 R4 的修正**：a）get.rs:518-519 的注释并无错误，R4/ARC-14 对它的指摘不成立；b）R4 漏列 install-deploy.md:182 与 282；c）meta 布局在 migration-r3、IAM README、protocol.md 中的描述与代码不一致，这正是 OR-03 中快照路径被误读的来源；d）ops-runbook 的 WAL 日志关键字也需同步。
- **量化复算**：wal-latest 字样：architecture.md 1 处、config-reference.md 2 处、install-deploy.md 2 处、ops-runbook.md 1 处，共 6 处。
- **级别判断**：文档与实现不一致，影响排障效率与对失败语义的理解，无运行时后果。
- **R4 修复建议评估**：adequate；更优修复：同步范围扩大到 4 份文档的 6 处 WAL 描述、ops-runbook 的日志关键字，以及 migration-r3、IAM README、protocol.md 的 meta 布局；architecture.md:192 改为“头校验通过后流式写入槽位，xxh3 或 MAC 不符则 job 失败，槽位内容视为无效”；get.rs 注释保持原意即可。为防再次漂移，把键布局写成 kvs3-common 中的常量与文档生成片段（与 OR-03 的单一事实源合并），CI 对文档中的键模式做断言。
- **需实测**：无需运行时测量。
- **核验员证据**：
  - `docs/architecture.md:192`：`and body xxh3 matches. Bytes are written to the slot only after all checks pass.`
  - `crates/kvs3-common/src/s3/http1.rs:969`：`dst[..prefix_len].copy_from_slice(prefix);`
  - `crates/kvs3-common/src/s3/http1.rs:985`：`if !header_xxh3.eq_ignore_ascii_case(&digest_buf) {`
  - `crates/kvs3-engine/src/get.rs:519`：`// validation happens inside get_into before any byte is written to dst.`
  - `docs/ops-runbook.md:77`：`'kvcat-meta/<s3_bucket>/<ns>/wal-latest.zst' every 'persist_interval_s' (default 30s, RPO ~30s)`
  - `crates/kvs3-kvcat/src/snapshot.rs:53`：`"{}{state_id}-{first_seq}-{last_seq}.zst",`
  - `docs/install-deploy.md:182`：`persist_interval_s = 30        # 增量 WAL 间隔（秒）；写 kvcat-meta/<bucket>/<ns>/wal-latest.zst，RPO ~30s`
  - `docs/migration-r3.md:12`：`- 持久化快照/状态：'<meta-bucket>/<s3_bucket>/<ns>/snap-latest' 与`
- **批复官结论**（同意核验员）：WAL：代码写分段对象 wal/{state_id}-{first}-{last}.zst，legacy wal-latest.zst 只读兼容，全量持久化成功后删除全部分段与 legacy 键；我 grep 到文档中 wal-latest 共 6 处、分布在 4 份文档（architecture.md:20、config-reference.md:343 与 365、install-deploy.md:182 与 282、ops-runbook.md:77）。槽位写入：HTTP GET 先校验 Content-Length 与 kv 头，随后把 body 直接写入目标槽位并流式计算 xxh3，最后才比对摘要；architecture.md:192 的「全部校验通过后才写槽位」不成立。get.rs:518-519 的注释只说头校验在前，与实现一致。维持 low。
- **批复官修正**：1) get.rs:518-519 的注释并无错误，R4 对它的指摘不成立。2) R4 漏列 install-deploy.md:182 与 :282。3) meta 布局在 migration-r3.md:12-14、deploy/iam/README.md:27-28、protocol.md:58-60 中的描述与代码不一致，这是 OR-03 中快照路径被误读的来源。4) ops-runbook.md:80-82 列出的 WAL 日志关键字只对应 legacy 单对象路径，也需同步。
- **批复官建议的修复**：同步 4 份文档的 6 处 WAL 描述、runbook 的日志关键字，以及 migration-r3、IAM README、protocol.md 的 meta 布局；architecture.md:192 改为「头校验通过后流式写入槽位，xxh3 或 MAC 不符则 job 失败，槽位内容视为无效」；get.rs 注释保持原意。为防再次漂移，把键布局写成 kvs3-common 中的常量并生成文档片段（与 OR-03 的单一事实源合并），CI 对文档中的键模式做断言。
- **批复官证据**：
  - `docs/architecture.md:192`：`and body xxh3 matches. Bytes are written to the slot only after all checks pass.`
  - `crates/kvs3-common/src/s3/http1.rs:969`：`dst[..prefix_len].copy_from_slice(prefix);`
  - `crates/kvs3-common/src/s3/http1.rs:985`：`if !header_xxh3.eq_ignore_ascii_case(&digest_buf) {`
  - `crates/kvs3-common/src/s3/http1.rs:886`：`let header_xxh3 = validate_kv_headers(raw, spec)?;`
  - `crates/kvs3-engine/src/get.rs:519`：`// validation happens inside get_into before any byte is written to dst.`
  - `docs/ops-runbook.md:77`：`'kvcat-meta/<s3_bucket>/<ns>/wal-latest.zst' every 'persist_interval_s' (default 30s, RPO ~30s)`

### OR-47 — 修正后通过（low）

- **核实后的行为**：legacy PUT：upload_one 为每个对象构造 10 项（配置 MAC 时 11 项）BTreeMap<String,String>，S3Store::put 再新建一张 map，对每项执行 to_ascii_lowercase、format! 前缀与 v.clone()，随后 signed_headers 追加 host、x-amz-date、x-amz-content-sha256、Authorization 并生成 canonical_request、string_to_sign、signature、auth 等字符串。路径被编码两次：canonical_uri(&raw_path) 用于请求行，签名内部 push_canonical_uri 再编码一次。GET 成功路径构造的 IntoResponse.xxh3 String 只有测试读取。segment GET 每行使用分配版 kv_mac_hex_with_key，perform_range 每行 format! 一个 16 位十六进制摘要，而 legacy GET 用的是栈缓冲版（http1.rs:719-727）。
- **子论点**：
  - [CONFIRMED] legacy PUT 每对象构造 10 项 BTreeMap，S3Store::put 再重建一张 x-amz-meta-* map —— put.rs:841-857；http1.rs:2045-2053。
  - [CONFIRMED] legacy PUT 每对象估 60+ 次小分配 —— 逐项计数约 85 次。
  - [CORRECTED] GET 约 14 次小分配 —— 逐项计数约 21 次（漏计 host 键值、BTreeMap 节点、signed_names、连接池归还 String 等）。
  - [CONFIRMED] 同一路径被编码两次 —— http1.rs:1709（请求行）与 sigv4.rs:357（签名内）。
  - [CONFIRMED] GET 成功路径仍构造未使用的 IntoResponse.xxh3 —— http1.rs:988；只有测试读取（2840、2986、3022）。
  - [CONFIRMED] segment 行级 MAC 用分配版，range 响应每行 format! 摘要 —— get.rs:1043；http1.rs:1183；栈缓冲版在 xxh3.rs:39-56。
- **已排查的缓解因素**：已有的优化：签名密钥按日期缓存（http1.rs:1530-1541）、全小写头走免拷贝分支（sigv4.rs:241-244、302-311）、GET 200 路径不建响应头 map（http1.rs:991）。未见带前缀元数据的快速路径或 encoded path 复用。
- **对 R4 的修正**：仅数字微调：GET 每对象约 21 次分配（R4 写约 14）；PUT 约 85 次（R4 的 60+ 成立）。所引行号全部核对无误。
- **量化复算**：逐项计数（估算）：legacy GET 约 21 次小分配/对象；legacy PUT 约 85 次（引擎头 map 约 22+put() 重建约 37+签名约 15+head/响应/连接池/ObjMeta 约 11）。按 50 ns/次：GET≈1 µs、PUT≈4 µs。PUT 速率受写预算约束（默认 125 MB/s÷20 MiB≈6 行/s），GET ≤700/s，合计 <1 ms/s CPU。
- **级别判断**：均为微秒级常数项，在 16-20 MiB 行与写预算约束下可忽略，low 合理。
- **R4 修复建议评估**：adequate；更优修复：按 R4 建议做即可，优先级最低；可与 OR-19 的多切片 body 接口改造合并：引擎直接产出小写 x-amz-meta-* 头的有序列表，签名与请求行共用同一份 encoded path；segment 行校验改用 kv_mac_hex_with_key_into 与 16 字节栈缓冲比较；IntoResponse.xxh3 改为 [u8;16] 或删除。
- **需实测**：无需专门实测；如要量化，可用 dhat 或 heaptrack 在 64 B 对象回环下统计每请求分配次数。
- **核验员证据**：
  - `crates/kvs3-engine/src/put.rs:842`：`headers.insert("kv-fmt".to_string(), "1".to_string());`
  - `crates/kvs3-common/src/s3/http1.rs:2050`：`format!("x-amz-meta-{}", k.to_ascii_lowercase())`
  - `crates/kvs3-common/src/s3/http1.rs:988`：`let xxh3 = String::from_utf8(digest_buf.to_vec()).unwrap_or_default();`
  - `crates/kvs3-common/src/s3/http1.rs:1183`：`row_xxh3.push(format!("{:016x}", xxhash_rust::xxh3::xxh3_64(row.dst)));`
  - `crates/kvs3-engine/src/get.rs:1043`：`let expected = kv_mac_hex_with_key(mk, &ns_id, &row.kid, &row.xxh3);`
  - `crates/kvs3-common/src/s3/sigv4.rs:357`：`push_canonical_uri(&mut canonical_request, path);`
  - `crates/kvs3-common/src/s3/http1.rs:1709`：`let encoded = sigv4::canonical_uri(&raw_path);`
- **批复官结论**（同意核验员）：所列分配点全部存在。都是微秒级常数项：GET 全舰队不超过约 700/s，PUT 受 125 MB/s 写预算约束（约 6 行/s），对总 CPU 可忽略。low 合理。
- **批复官修正**：只有计数需要修正：开发方自测 get_into 为 25 次、put（9 项元数据）为 60 次（dev-docs/R3_RESIDUAL_EVALUATION_2026-12-23.md 第 69 行），加上引擎自建头 map，PUT 合计约 80 余次；R4 的 GET“约 14 次”偏低。
- **批复官建议的修复**：优先级最低，与 OR-19 的多切片 body 改造一起做：引擎直接产出小写 x-amz-meta-* 有序列表；请求行与签名共用一份 encoded path；segment 行校验改用 kv_mac_hex_with_key_into 与 16 字节栈缓冲；IntoResponse.xxh3 改为定长数组或删除。
- **批复官证据**：
  - `crates/kvs3-engine/src/put.rs:842`：`headers.insert("kv-fmt".to_string(), "1".to_string());`
  - `crates/kvs3-common/src/s3/http1.rs:2050`：`format!("x-amz-meta-{}", k.to_ascii_lowercase())`
  - `crates/kvs3-common/src/s3/http1.rs:988`：`let xxh3 = String::from_utf8(digest_buf.to_vec()).unwrap_or_default();`
  - `crates/kvs3-common/src/s3/http1.rs:1183`：`row_xxh3.push(format!("{:016x}", xxhash_rust::xxh3::xxh3_64(row.dst)));`
  - `crates/kvs3-engine/src/get.rs:1043`：`let expected = kv_mac_hex_with_key(mk, &ns_id, &row.kid, &row.xxh3);`

### OR-48 — 修正后通过（low）

- **核实后的行为**：引擎：dispatcher_loop 每轮在 queue Mutex 内调用 expire_queued（把 reads 全部 drain 进新 Vec 再放回）与 select_next_job（线性计算每个排队读作业的 SRPT 加 aging 优先级，取最小者并 remove(i)）。由于读作业不受 active_reads 限制（该字段只增减，不参与任何判断），只要有排队读作业就会被立即 spawn，真正的并发控制在作业内部的字节预算与 get_sem；队列长度因此只反映瞬时突发。kvcat：heartbeat handler 同步执行，先取全局 namespaces 写锁做 touch，再持 instances 写锁完成 retain、active_ids 克隆、5 个 Vec、read_demand_shares 与 weighted_max_min，并回写全部活跃实例的 grant。
- **子论点**：
  - [CONFIRMED] expire_queued 每次把读队列 drain 重建为新 Vec，调用点为 dispatcher 每轮与 1Hz timer —— lib.rs:2331-2343、3273、3106
  - [CONFIRMED] select_next_job 线性扫描并用 remove(i) 平移 —— lib.rs:3227、3254
  - [CORRECTED] 队列满 1024 时每轮都做全量重建 + 线性扫描 + 平移 —— 代码路径属实，但前提基本不可达：读作业没有 job 级并发上限，select_next_job 只要队列非空且读熔断器闭合就立即出队并 spawn，队列只在突发入队的瞬间非空；一次性突发 K 个作业的总成本约为 K^2/2 次元素移动
  - [CONFIRMED] 引擎 heartbeat 每秒 O(n) 扫描排队读作业 —— lib.rs:2615-2626；n 通常为 0 到数个
  - [CONFIRMED] kvcat heartbeat 持 instances 写锁，每次心跳重建 active_ids 并对全实例重算份额：N 实例每秒 N×O(N) —— 补充：读需求超过链路时 read_demand_shares 内的 active.contains 使单次为 O(N^2)，另有 2×100 次 O(N) 的二分；heartbeat 还会先取全局 namespaces 写锁
- **已排查的缓解因素**：查找：读作业是否有活跃上限导致排队（无：grep -n 'active_reads' crates/kvs3-engine/src/lib.rs 仅有字段定义、自增、自减、初始化与一处测试断言）；队列上限（1024，超出直接返回 FAIL_TRANSIENT）；份额是否缓存或按节拍计算（否，每次心跳重算）；心跳频率（每实例 1Hz）。结论：dispatcher 部分在正常运行中成本接近 0；kvcat 份额重算在 100 实例以内可忽略。
- **对 R4 的修正**：(1)「队列满 1024」不是可持续状态：一次 1024 个作业的突发总计约 52 万次元素移动（估 30-75ms，一次性），常见突发 K 不超过 32 时约 500 次；由此 select_next_job 的 SRPT 加 aging 排序也只在同一瞬间有多个排队作业时才起作用；(2) kvcat 份额重算的最坏复杂度是单次 O(N^2)（需求超过链路时），每秒 O(N^3)，但 N=100 时仍只有约 3×10^6 次基本运算/s；(3) heartbeat 每次还取全局 namespaces 写锁，这是比份额重算更值得处理的点（见 V-EFF-1-A2）；(4) R4 引文行号无漂移。
- **量化复算**：dispatcher：突发 K 个读作业时第 i 轮处理 K−i 个元素，总计 K^2÷2：K=32 为 512，K=1024 为 524,288 次 GetJob 移动与优先级计算（约 30-75ms，估算）。kvcat heartbeat 单次：retain O(N)、N 次 id 克隆、5 个 Vec；不拥塞时份额为 O(N)，拥塞时为 active.contains 的 O(N^2) 加 2×100×N。每秒总量为 N×单次：16 实例约 16×(256+3200)，约 5.5×10^4 次运算/s；100 实例约 100×(10^4+2×10^4)=3×10^6 次/s（约 3-10ms/s）；1000 实例约 1.2×10^9 次/s（超过 1 核，且在 instances 写锁内串行）。
- **级别判断**：两处代码都属实，但在目标规模（100 实例以内、读队列不积压）下开销为微秒到毫秒级，维持 low。
- **R4 修复建议评估**：adequate；更优修复：R4 建议可行但优先级最低；更简单的做法：expire_queued 改为 retain 原地过期，并仅在最早的 deadline 到期时才扫描；读队列不积压，无需引入堆；kvcat 份额改为 1Hz 后台任务统一计算并缓存，heartbeat 只 O(1) 读取本实例的 grant，read_demand_shares 用布尔掩码替换 active.contains；heartbeat 的 last_active_ms 与开关改用原子量，不再取 namespaces 写锁。
- **需实测**：引擎：在 1024 个作业突发下采样 queue Mutex 的持有时间与 dispatcher 循环耗时；kvcat：以 16/100/1000 个模拟实例按 1Hz 心跳且总读需求大于 link_bytes_per_s，测 heartbeat handler 的 p50 与 p99 以及 CPU。
- **核验员证据**：
  - `crates/kvs3-engine/src/lib.rs:2331-2343`：`for j in q.reads.drain(..) {`
  - `crates/kvs3-engine/src/lib.rs:3273`：`expire_queued(&inner, Instant::now());`
  - `crates/kvs3-engine/src/lib.rs:3227`：`for (i, j) in q.reads.iter().enumerate() {`
  - `crates/kvs3-engine/src/lib.rs:3254`：`let job = q.reads.remove(i);`
  - `crates/kvs3-engine/src/lib.rs:3470`：`if q.reads.len() + q.puts.len() >= 1024 {`
  - `crates/kvs3-engine/src/lib.rs:3213`：`/// Pick the next queued job to dispatch. Reads have no job-level active cap;`
  - `crates/kvs3-kvcat/src/state.rs:2127`：`let mut inst_map = self.instances.write().unwrap();`
  - `crates/kvs3-kvcat/src/state.rs:2149`：`let active_ids: Vec<String> = inst_map`
- **批复官结论**（同意核验员）：两处代码属实，成本都很小。读作业没有作业级并发上限，「队列压满 1024」不是可持续状态，一次性突发 1024 个作业总共约 52 万次元素移动。份额重算在 100 实例时约 3×10^6 次基本运算/s，合计几毫秒。维持 low。
- **批复官修正**：(1)「队列满 1024 时每轮重建」的前提基本不可达，只在瞬时突发时出现。(2) 拥塞时单次份额计算为 O(N^2)，但在 100 实例以内仍可忽略。(3) heartbeat 真正值得改的是无谓地取全局 namespaces 写锁。
- **批复官建议的修复**：expire_queued 改为原地 retain，并只在最早 deadline 到期时扫描；份额改为 1 Hz 后台计算并缓存，heartbeat 只读取本实例结果；active.contains 换成布尔掩码；活跃时间与开关用原子量，不取写锁。优先级最低，可随锁改造一并完成。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:2335`：`let mut kept_reads = Vec::with_capacity(q.reads.len());`
  - `crates/kvs3-engine/src/lib.rs:3273`：`expire_queued(&inner, Instant::now());`
  - `crates/kvs3-engine/src/lib.rs:3213`：`/// Pick the next queued job to dispatch. Reads have no job-level active cap;`
  - `crates/kvs3-engine/src/lib.rs:3254`：`let job = q.reads.remove(i);`
  - `crates/kvs3-kvcat/src/state.rs:2175`：`let read_grants = read_demand_shares(&read_demands, &read_emas, &read_weights, link, 0.1);`
  - `crates/kvs3-kvcat/src/shares.rs:115`：`if active.contains(&i) {`

### OR-49 — 修正后通过（low → medium）

- **核实后的行为**：仓库没有任何依赖漏洞或许可证扫描、更新机器人、SBOM 与安全策略文件。Cargo.lock 为 v4，130 个包，来源全部是 crates.io。锁文件中的 pyo3 版本已有一条公开通告命中而无人知晓。
- **子论点**：
  - [CONFIRMED] .github 下只有 workflows/ci.yml，无 dependabot 或 renovate —— 目录列表与 find 均确认。
  - [CONFIRMED] 无 deny.toml、cargo-audit、pip-audit、SBOM、SECURITY —— 全仓库（排除 dev-docs）grep cargo audit/deny、pip-audit、cyclonedx、syft、trivy、grype、sbom、osv-scanner、dependabot、renovate 均无结果。
  - [CONFIRMED] Cargo.lock 为 v4 但无审计 —— 实证：锁定的 pyo3 0.23.5 落在 RUSTSEC-2025-0020（>=0.24.1 修复）的受影响范围内；受影响函数 PyString::from_object 在本仓库未被调用，属不可达但会被任何通告门禁报出的条目。
  - [CONFIRMED] Python 侧无锁定依赖清单 —— 无 requirements、约束或锁文件；构建与测试工具均为范围版本。
- **已排查的缓解因素**：检查了 CI 两个定义文件、deploy 脚本与文档中是否有任何扫描步骤（无）；确认受影响的 pyo3 函数在本仓库不可达；基础镜像以 digest 固定但没有镜像层面的漏洞扫描。
- **对 R4 的修正**：事实全部成立。严重度由 low 调为 medium：锁文件里已经存在公开通告命中的依赖，说明缺口已有实际后果；该组件运行在推理进程内并解析网络输入。
- **量化复算**：Cargo.lock 中 name 条目 130 个；已核实命中通告 1 条（pyo3 0.23.5 / RUSTSEC-2025-0020）；其余 129 个包未逐一对照通告库（无 cargo 环境），实际数量需 cargo audit 给出。
- **级别判断**：供应链门禁缺失是影响有界的成熟度缺口；已核实的一条通告不可达，因此不到 high，但也不只是可维护性问题。
- **R4 修复建议评估**：adequate；更优修复：R4 的四项保留，并具体化：立即把 pyo3 升到 0.24.1 以上并回归 FFI；cargo-deny 配置参照 RustFS 上游的 deny.toml（advisories、licenses、bans、sources 四类，yanked=deny），PR 与每日定时各跑一次；二进制用 cargo auditable 构建，使镜像扫描器能识别 kvcat、mocks3 与 _native.so 内的 crate；镜像构建后用 trivy 或 grype 扫描并以 buildx 生成 SBOM 证明；pip 构建依赖用带哈希的约束文件；Dependabot 覆盖 cargo、github-actions 与 docker 三个生态；SECURITY.md 写明报告渠道与受支持版本。
- **需实测**：在仓库根运行 cargo audit 与 cargo deny check advisories licenses，记录命中数；对构建出的镜像运行 trivy image。
- **核验员证据**：
  - （不存在性）`.`：grep -rniE 'cargo[ -](audit\|deny)\|pip-audit\|cyclonedx\|syft\|trivy\|grype\|sbom\|osv-scanner\|dependabot\|renovate' --exclude-dir=dev-docs . → 无输出；find . \( -iname 'deny.toml' -o -iname 'dependabot*' -o -iname 'renovate*' -o -iname 'audit.toml' -o -iname '*
  - `Cargo.lock:672`：`version = "0.23.5"`
  - （外部）https://rustsec.org/advisories/RUSTSEC-2025-0020.html：PyString::from_object took &str arguments and forwarded them directly to the Python C API without checking for terminating nul bytes.
  - （不存在性）`crates`：grep -rn "from_object" crates/kvs3-engine/src/*.rs → 无输出：受影响函数未被调用
  - `rustfs-1.1.0:.github/workflows/audit.yml:147`：`tool: cargo-deny@0.20.2`
- **批复官结论**（同意核验员）：仓库没有任何依赖漏洞或许可证扫描、更新机器人、SBOM 与安全策略文件；Cargo.lock 为 v4、130 个包。锁定的 pyo3 0.23.5 落在 RUSTSEC-2025-0020 的受影响范围内（修复版本不低于 0.24.1），受影响函数在本仓库未被调用，属于不可达但会被任何通告门禁报出的条目；其余 129 个包未逐一对照通告库（无 cargo 环境）。同意由 low 上调为 medium：锁文件里已经存在公开通告命中的依赖而无人知晓，且该组件运行在推理进程内并解析网络输入；唯一核实的通告不可达，因此不到 high。
- **批复官修正**：事实全部成立；严重度由 low 调为 medium。Python 侧同样没有任何锁定的依赖清单（构建与测试工具均为范围版本）。
- **批复官建议的修复**：把 pyo3 升到不低于 0.24.1 并回归 FFI；cargo-deny 配置参照 RustFS 上游的 deny.toml（advisories、licenses、bans、sources 四类，yanked=deny），PR 与每日定时各跑一次并作为必需检查；二进制用 cargo auditable 构建，镜像构建后用 trivy 或 grype 扫描并以 buildx 生成 SBOM 证明；pip 构建依赖用带哈希的约束文件并跑 pip-audit；Dependabot 覆盖 cargo、github-actions、docker 三个生态；SECURITY.md 写明报告渠道、受支持版本与高危通告的修复时限（如 7 天）。
- **批复官证据**：
  - （不存在性）`.`：命令 `grep -rniE 'cargo[ -](audit\|deny)\|pip-audit\|cyclonedx\|syft\|trivy\|grype\|sbom\|osv-scanner\|dependabot\|renovate' --exclude-dir=dev-docs .` 无输出（exit 1）；find 未发现 deny.toml、dependabot*、renovate*、audit.toml、*sbom*、SECURITY*；`ls -la .github` 下只有 workflows
  - `Cargo.lock:672`：`version = "0.23.5"`
  - `Cargo.toml:38`：`pyo3 = { version = "0.23", features = ["abi3-py312"] }`
  - （外部）https://raw.githubusercontent.com/rustsec/advisory-db/main/crates/pyo3/RUSTSEC-2025-0020.md：`PyString::from_object` took `&str` arguments and forwarded them directly to the Python C API without checking for terminating nul bytes.
  - （不存在性）`crates/kvs3-engine/src`：命令 `grep -rn "from_object" crates/kvs3-engine/src/*.rs` 无输出：受影响函数未被调用，当前不可达
  - `rustfs-1.1.0:.github/workflows/audit.yml:147`：`tool: cargo-deny@0.20.2`

### OR-50 — 修正后通过（low）

- **核实后的行为**：行数与测试起点全部属实：engine lib.rs 测试 7336/11710 行（62.6%）；gc.rs 1972/2998（65.8%）；snapshot.rs 1896/3074（61.7%）；state.rs 1210/3687（32.8%）；http1.rs 1762/4002（44.0%）。crate 级豁免出现在 4 个 crate 根，kvs3-common 没有。豁免确实掩盖了死代码：verify_get 与 pick_next_read 只被各自文件内的单测调用，生产路径分别由 http1.rs 的 validate_kv_headers 与 lib.rs 的 select_next_job 替代，即这部分单测在验证不在用的实现。
- **子论点**：
  - [CONFIRMED] engine lib.rs 11710 行，#[cfg(test)] 自 4375 行起（约 63%） —— 测试 7336 行，占 62.6%
  - [CONFIRMED] gc.rs 1027/2998、snapshot.rs 1179/3074、state.rs 2478/3687、http1.rs 2241/4002 —— 逐一用 wc 与 grep 核对
  - [CORRECTED] allow(dead_code) 为 3 个 crate 根而非 4 个（FACTS_R4 的修正） —— 实为 4 个 crate 根、3 个 package；原始 CM-19 的“四个”才正确
  - [CONFIRMED] constant_time_eq 在 sigv4.rs:695 与 kvcat api.rs:46 重复 —— 实现相同
  - [CONFIRMED] URL 解析在 sigv4.rs:677 与 http1.rs:1203 重复 —— parse_url_parts 无调用者且接受 https，与在用的 parse_url（拒绝 https）已漂移
  - [CONFIRMED] allow(dead_code) 掩盖废弃分支 —— 实例：verify::verify_get、sched::pick_next_read 只被单测调用
- **已排查的缓解因素**：CI 有 clippy -D warnings（.github/workflows/ci.yml:22），但在 crate 级 allow(dead_code) 下对死代码无约束力；各文件的测试是单个内嵌 mod tests 块。
- **对 R4 的修正**：1) FACTS_R4 把“四个 crate 根”更正为“3 个”是错的：实际 4 个 crate 根（kvcat 的 lib 与 bin 各一处）、3 个 package。
2) 可补充具体死代码实例：verify_get、pick_next_read、parse_url_parts。
3) 其余行号核对无误。
- **量化复算**：五个文件内嵌测试合计 7336+1972+1896+1210+1762=14176 行；engine lib.rs 非测试部分 4374 行。
- **级别判断**：纯可维护性问题，无运行期影响。
- **R4 修复建议评估**：adequate；更优修复：可操作顺序：
(1) 先把各大文件的 mod tests 原样外移为子模块文件，不改可见性，再按 ffi/dispatcher/control/publish 拆 engine lib.rs。
(2) 去掉 crate 级 allow(dead_code)，对需保留项逐个标注原因，让已有的 clippy -D warnings 生效；删除 verify_get、pick_next_read、parse_url_parts，并把测试改为覆盖在用实现。
(3) constant_time_eq 只保留 kvs3-common 中的一份。
- **需实测**：去掉四处 crate 级豁免后执行 cargo build 与 clippy，统计 dead_code 告警数；用 cargo build --timings 对比测试外移前后的编译时间。
- **核验员证据**：
  - `crates/kvs3-engine/src/lib.rs:1`：`#![allow(dead_code)]`
  - `crates/kvs3-kvcat/src/lib.rs:1`：`#![allow(dead_code)]`
  - `crates/kvs3-kvcat/src/main.rs:1`：`#![allow(dead_code)]`
  - `crates/kvs3-mocks3/src/main.rs:1`：`#![allow(dead_code)]`
  - `crates/kvs3-engine/src/lib.rs:4375-4376`：`mod tests {`
  - `crates/kvs3-common/src/s3/sigv4.rs:695`：`pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {`
  - `crates/kvs3-kvcat/src/api.rs:46`：`fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {`
  - `crates/kvs3-common/src/s3/sigv4.rs:677`：`pub fn parse_url_parts(url: &str) -> Option<(String, String, String)> {`
- **批复官结论**（同意核验员）：行数与测试起点我重新统计一致：engine lib.rs 11710 行、测试自 4375 行起；gc.rs 1027/2998；snapshot.rs 1179/3074；state.rs 2478/3687；http1.rs 2241/4002。豁免确实掩盖了死代码，部分单测在验证不在用的实现。无运行期影响，low。
- **批复官修正**：FACTS_R4 把“四个 crate 根”更正为三个是错的：实际 4 个 crate 根、3 个 package。
- **批复官建议的修复**：先把各大文件的 mod tests 原样外移为子模块文件，再按 ffi、dispatcher、control、publish 拆 engine lib.rs；去掉 crate 级豁免，让 CI 已有的 clippy -D warnings 生效；删除 verify_get、pick_next_read、parse_url_parts 并把测试改为覆盖在用实现；constant_time_eq 只留 kvs3-common 一份。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/main.rs:1`：`#![allow(dead_code)]`
  - `crates/kvs3-kvcat/src/lib.rs:1`：`#![allow(dead_code)]`
  - `crates/kvs3-engine/src/verify.rs:40`：`pub fn verify_get(`
  - `crates/kvs3-common/src/s3/sigv4.rs:677`：`pub fn parse_url_parts(url: &str) -> Option<(String, String, String)> {`
  - `crates/kvs3-kvcat/src/api.rs:46`：`fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {`
  - （不存在性）`crates/`：命令：grep -rn "allow(dead_code)" crates → kvs3-mocks3/src/main.rs:1、kvs3-engine/src/lib.rs:1、kvs3-kvcat/src/lib.rs:1、kvs3-kvcat/src/main.rs:1，共 4 处；grep -rn "parse_url_parts" crates → 仅定义一处

## 4. R4 之外的发现（缺口审查 + 对抗复核）

| 编号 | 维度 | 级别 | 状态 | 来源类别 | 标题 |
|---|---|---|---|---|---|
| G-ENG-01 | 工程成熟度 | high | 确认 | earlier_review_residual | 按交付的 kvcat IAM 做全新部署时 kvcat 启动必然 exit(2)：legacy `_epoch.json` 回退读取的 403 被当作致命错误（R2-10 以新形式复现；R4 的 OR-03 仅算作“legacy 升级场景”） |
| G-ENG-02 | 工程成熟度 | high | 确认 | missed_by_r4 | 模板/默认配置下全部写入为 temp 且 300 s 后被 kvcat 墓碑化：冷层有效保留期约 5 分钟，模板、lint、脚本都没有把这一点显式化 |
| G-ENG-03 | 工程成熟度 | high | 确认 | earlier_review_residual | “真实组件门禁”按 mock 的构造签名编写，在真实 vLLM 0.35.0 上必然 TypeError；自称 TS-1 的契约测试断言的是 vLLM main 才有的接口（R4 的 OR-04 只说“默认 skip”） |
| V-ENG-1-A1 | 工程成熟度 | high | 部分成立 | r4_understated | tests/real 真实组件门禁即使启用也无法对真实 vLLM 0.35.0 通过，且被测 tier 仍继承 mock 基类 |
| V-ENG-2-A1 | 工程成熟度 | high | 确认 | new_in_r3 | 写熔断半开探针 HEAD <bucket>/_kvs3_probe_write 不在实例 IAM 模板授权内：最小权限下写熔断一旦打开就无法闭合 |
| V-ENG-2-A2 | 工程成熟度 | high | 确认 | missed_by_r4 | 模板化 RustFS 部署落在公开默认 root 凭据上：rustfs.env 不含凭据项，文档流程也从未设置 |
| G-EFFD-01 | 执行效率·数据面 | high | 确认 | earlier_review_residual | 真实 native 引擎的 Completion.failures 是 bytes，Python 只认 list/tuple：FAIL_SKIPPED/FAIL_CANCELLED 全部退化为 FAIL_TRANSIENT 并以 success=False 报给 vLLM（R2-11 在生产形态未修复），截止期识别与 γ 反馈同时失效 |
| G-EFFD-02 | 执行效率·数据面 | high | 确认 | earlier_review_residual | 每个 GET 作业只有一个 tokio 任务：窗口内 32 个对象的 recv 拷贝与 xxh3 全部串行在同一时刻的一个核上，单请求加载吞吐被单核上限（估 3.2–4.6 GB/s，链路的 28–40%）封顶 |
| G-EFFD-03 | 执行效率·数据面 | high | 确认 | earlier_review_residual | 读准入的带宽估计 b_share 两头失真：空闲实例恒为 link/N_active（空闲实例也计入），开始读之后又等于自己上报的 demand——大行模型在 N≥4 时冷读永不准入，EF-5 的核心症状仍在 |
| V-EFF-2-A01 | 执行效率·数据面 | high | 确认 | earlier_review_residual | 单个 GET job 的全部对象仍在同一个 tokio task 内执行，内核拷贝与 xxh3 被串行在一个核上（第一轮 EF-3 的残留） |
| V-EFF-2-A02 | 执行效率·数据面 | high | 确认 | missed_by_r4 | tentative 键每次 RETRY 都清空整份 present_batch，而 vLLM 遇 RETRY 继续扫描，调度线程每个 step 付出 O(T·P) 重建且没有本地时限 |
| G-EFFC-01 | 执行效率·控制面 | high | 部分成立 | earlier_review_residual | kvcat 快照只有在“构建全程无写入”时才能提交：持续写入下 /snapshot 基本返回 503，snap-latest 停止刷新，引擎回到 410 循环 |
| G-EFFC-02 | 执行效率·控制面 | high | 部分成立 | r4_understated | state-latest 体积模型（实测格式）：约 136–196 B/对象、约 61 B/frontier 项，0.34–0.49M 对象或约 51 req/s×6 h 即越过 64 MiB 加载上限，kvcat 无法重启 |
| V-EFF-1-A1 | 执行效率·控制面 | high | 部分成立 | r4_understated | 快照构建要求全程无写入：持续写入下快照饥饿（/snapshot 返回 503、snap-latest 不更新），并触发引擎 presence 压缩的秒级重试风暴 |
| V-EFF-1-A3 | 执行效率·控制面 | high | 确认 | missed_by_r4 | frontier 表无容量上限（每个有 miss 的请求 1 条、6h 才过期）：GC 每个 tick 在全局写锁内全表 retain，并随 state-latest 深拷贝与持久化 |
| G-CODE-01 | 代码成熟度 | high | 确认 | earlier_review_residual | 引擎 frontier_counts 硬上限 4096 且无淘汰：默认 second_hit 准入在累计 4096 个不同 frontier 键后对新前缀永久失效 |
| G-CODE-02 | 代码成熟度 | high | 确认 | missed_by_r4 | 默认 durability 映射把 auto/session 写成 temp，kvcat 按 t_store 300 s 过期且访问不续期：默认部署的冷层只是 5 分钟缓存 |
| G-CODE-03 | 代码成熟度 | high | 确认 | missed_by_r4 | tentative claim 让其他实例的请求返回 RETRY：无上界、无 TTFT 判断、按整个 PUT 作业粒度发布，持有者崩溃时相关请求最长停滞 60 s |
| G-CODE-04 | 代码成熟度 | high | 确认 | earlier_review_residual | fenced 权重栅栏仍可被绕过：切换条件是「观察到新 epoch 之后发生过任意一次 drain」，进程启动不校验权重版本，weights_version_file 未被强制且其路径被算入 ns_id |
| G-CODE-07 | 代码成熟度 | high | 确认 | r4_understated | OR-20 被低估：segment chunk 的 absent/corrupt 上报实际未经复核，单个读实例的 MAC 密钥/temp_bucket 偏差或本机数据损坏即可批量墓碑并删除健康段 |
| V-CODE-1-A01 | 代码成熟度 | high | 确认 | missed_by_r4 | 默认配置下 auto/session 类 KV 写入 300 s 后即被 kvcat 按 t_store 过期删除，与访问热度无关，且从链头开始过期 |
| V-CODE-1-A02 | 代码成熟度 | high | 确认 | r4_understated | 启用 segment 读后，引擎完全信任 kvcat 返回的 seg/seg_off/xxh3，空 mac 跳过校验：持 data token 即可把任意 key 的读取替换成桶内其它数据 |
| G-ARCH-02 | 架构成熟度 | high | 确认 | new_in_r3 | 默认把 auto/session 映射为 temp，kvcat 按写入时间 300 s 过期：模板部署的冷层对默认类只是 5 分钟缓存，访问不续期，容量基本闲置 |
| G-ARCH-03 | 架构成熟度 | high | 确认 | new_in_r3 | tentative claim 返回 RETRY 没有等待上界，也不比较重算成本：写实例崩溃可把其他实例的同前缀请求推迟最长 60 s，且每步对每个 tentative 键重建整条前缀 |
| G-ARCH-04 | 架构成熟度 | high | 确认 | earlier_review_residual | 读准入仍用空闲份额 link/N_active 估算 ETA（EF-5 残留）：N_active≥8 时 ttft 模式拒绝 70B 级模型几乎全部 ≤128K token 的冷加载 |
| G-ARCH-05 | 架构成熟度 | high | 部分成立 | missed_by_r4 | 100 实例与多存储节点目标的硬阻断：fleet_size>28 没有合法配置；目录与存储各只有一个地址；kvcat 必须与唯一存储节点同机，移走后用量读数回落为 0，GC 与停写静默失效 |
| G-ARCH-06 | 架构成熟度 | high | 确认 | missed_by_r4 | 数据面没有按端点的健康状态，截止期取消不计入熔断：存储黑洞时每个冷命中请求白等一个截止期，多端点坏一个会拖垮整个冷层 |
| G-ARCH-07 | 架构成熟度 | high | 确认 | r4_understated | segment 读能力绑在写开关与 HTTP 模式上：按手册回滚 segment 或把任一实例切到 RDMA，会把其他实例写入的有效 segment 数据判为缺失并全舰队删除 |
| G-ARCH-08 | 架构成熟度 | high | 确认 | missed_by_r4 | model_fp 默认不含权重内容：同名原地更新权重后，按文档命令重算得到相同指纹与 ns_id，会静默复用旧权重的 KV |
| V-ARCH-A1 | 架构成熟度 | high | 确认 | missed_by_r4 | 默认把 auto/session 类映射为 temp，而 kvcat 默认 temp_ttl_s=300 且按写入时间硬过期：模板部署下默认类 chunk 在冷层只存活约 5 分钟，并且先过期前缀头 |
| G-ENG-04 | 工程成熟度 | medium | 确认 | missed_by_r4 | R3 新特性没有任何“真实 engine ↔ 真实 kvcat”的跨组件测试，全部自动化测试的行大小为 64 字节，RDMA 的 FFI 从未被执行 |
| G-ENG-05 | 工程成熟度 | medium | 部分成立 | missed_by_r4 | kvcat 的写寿命与容量保护在模板下静默失效：volumes 是挂载点却被原样传给 `nvme smart-log`（写计量恒为 0）；statvfs 取不到值时用量按 0 处理（不淘汰、不停写） |
| G-ENG-06 | 工程成熟度 | medium | 部分成立 | missed_by_r4 | 调度线程上的 tier 方法耗时没有任何度量（`method_seconds` 只定义、从不观测），引擎已计算的 21 个运行信号在真实 vLLM 路径上被丢弃，控制面 RPC 无逐操作指标 |
| G-ENG-07 | 工程成熟度 | medium | 确认 | missed_by_r4 | kvcat（单点控制面）的指标与健康检查不足以值守：伪直方图在 1024 个样本后失效，没有任何路由级指标，持久化失败只打印日志，healthz 恒为 ok，没有版本信息 |
| G-ENG-08 | 工程成熟度 | medium | 确认 | missed_by_r4 | 日志是无级别、无关联 ID 的 eprintln，错误路径逐对象无限流，且经阻塞管道输出；计划要求的结构化日志未实现 |
| G-ENG-09 | 工程成熟度 | medium | 确认 | missed_by_r4 | 告警规则、看板、SLO 度量全部缺失：计划列为交付物 D7 与 G3 准入条件，仓库内没有任何对应文件，且多条 SLO/告警在现有指标下无法计算 |
| G-ENG-10 | 工程成熟度 | medium | 确认 | r4_understated | 没有任何模糊测试、sanitizer、并发模型检查、混沌或 soak 测试，CI 没有定时触发；计划 §8.7/§9.2 明确要求，R4 的 OR-31 只提了覆盖率 |
| G-ENG-11 | 工程成熟度 | medium | 确认 | r4_understated | 没有任何性能回归门禁：计划的 PER-01…PER-05 未自动化，现有基准默认 64×1 MiB、取 3 轮最小值、无阈值；R4 的 OR-26 只指出结果过期与测量污染 |
| G-ENG-12 | 工程成熟度 | medium | 确认 | missed_by_r4 | 交付的部署形态里 vLLM 进程无人监管：容器 PID 1 是空转的 hold，vLLM 由 `docker exec -d` 或 nohup 启动，没有健康检查与自动重启，日志每次启动被截断且无轮转 |
| G-ENG-13 | 工程成熟度 | medium | 确认 | missed_by_r4 | 关键运维流程缺失：kvcat 令牌轮换需要全舰队重启；元数据 state-latest 原地覆盖且无备份/恢复流程；加载失败的 namespace 无处置手册 |
| V-ENG-1-A2 | 工程成熟度 | medium | 确认 | missed_by_r4 | CI 结果没有被当作合并门禁：main 无分支保护、无 PR，14 次 push 全部在红灯下直推；HEAD 的首个失败步骤已变成 clippy |
| V-ENG-1-A3 | 工程成熟度 | medium | 确认 | r4_understated | mocks3/MemoryStore 不能作为性能或 soak 后端：全局锁内做整对象拷贝和 MD5，覆盖写永久保留旧版本，--data-dir 模式每次写都全量 JSON 落盘 |
| V-ENG-1-A4 | 工程成熟度 | medium | 确认 | earlier_review_residual | “IAM 权限矩阵” 是测试文件内自写的策略求值器，路径硬编码；mocks3 不执行 IAM，tier-1 下引擎与 kvcat 共用同一个凭据 |
| V-ENG-2-A3 | 工程成熟度 | medium | 确认 | earlier_review_residual | IAM 契约覆盖是自证的：求值器不接入 mocks3，断言的 meta 路径代码并不使用；策略、README、迁移文档与测试共同描述了一个未实现的布局 |
| G-EFFD-04 | 执行效率·数据面 | medium | 确认 | earlier_review_residual | 读调度没有作业级排序与可行性判断：派发即 spawn、remaining_bytes 从不递减，FIFO 信号量把链路按处理器共享均分；准入的 q 只含在途字节——并发长加载被系统性过度准入并在截止期集体截断 |
| G-EFFD-05 | 执行效率·数据面 | medium | 确认 | missed_by_r4 | GET 没有对象级重试，首个非 OK 结果即停止整个作业：作业成功率随键数指数下降（PUT 对 503 有退避重试，GET 没有） |
| G-EFFD-06 | 执行效率·数据面 | medium | 确认 | earlier_review_residual | 写链仍会被「空洞」静默关闭：写预算按整作业全有或全无，L3 遇缺父即丢弃整个作业且 vLLM 不重提交——一次整作业 skip 之后该请求后续 store 全部空计划（EF-6/R2-33 残留） |
| G-EFFD-07 | 执行效率·数据面 | medium | 确认 | missed_by_r4 | segment 读路径丢掉了流式校验并放大读流量：每行收完后再对整行做一次 xxh3 冷遍历；间隙合并默认 4 行（64–80 MiB）且用 8 KiB 栈缓冲逐次 read 丢弃；整个 span 共用单对象的 5 s 超时与 2 s 熔断口径 |
| G-EFFD-08 | 执行效率·数据面 | medium | 部分成立 | missed_by_r4 | RDMA 路径是真实实现但未经硬件验证，并带四个结构性代价：启动时同步注册整个槽区；5 s 客户端超时即判 uncertain 并把整个作业的失败槽位隔离 65 s；PUT uncertain 时占着 put 许可睡 65 s；与 segment/prefetch 互斥且 PUT 每行 3 次往返 |
| V-EFF-2-A03 | 执行效率·数据面 | medium | 确认 | r4_understated | 调度线程每个 lookup 键经 read_ready() 获取引擎全局 control 与 breaker 互斥锁，后台任务长持锁会直接卡住 EngineCore |
| V-EFF-2-A05 | 执行效率·数据面 | medium | 确认 | missed_by_r4 | segment 读路径：默认跨 4 行 gap 合并（16-20 MiB 行时为 64-80 MiB）并用 8 KiB 缓冲丢弃，行校验为事后整行哈希，整个 span 共用 5 s 超时且全有或全无 |
| G-EFFC-03 | 执行效率·控制面 | medium | 确认 | new_in_r3 | 引擎快照重载与 presence 压实无退避且内联在 delta 循环：快照不可得时每实例持续重试并整份下载陈旧 snap-latest，seq 被回退，presence 增量无界增长 |
| G-EFFC-04 | 执行效率·控制面 | medium | 确认 | new_in_r3 | kvcat 冷启动在 bind 之前串行完成，且每重放一个 WAL 段就全量重建一次索引：恢复时间为 O((1+段数)·N log N) |
| G-EFFC-05 | 执行效率·控制面 | medium | 确认 | missed_by_r4 | Fuse16 实为 xor 过滤器，却按 1.15 倍容量并取 2 的幂：约一成的规模区间每次构建先失败两次再翻倍；l≥2^23 时第三个索引的哈希位不足 |
| G-EFFC-06 | 执行效率·控制面 | medium | 确认 | earlier_review_residual | kvcat 全局锁停顿与引擎超时的耦合：GC 每个 tick 在写锁内全表扫描 frontier 与 claims，claim 超时 1 s 即丢写；服务端没有任何超时、并发或隔离手段 |
| G-EFFC-07 | 执行效率·控制面 | medium | 确认 | new_in_r3 | GC 删除失败 10 次后的“隔离”等于永久搁置：不再重试、仍计入 tomb_phys、键被 claim 判为 tombstoned 不可重写；默认批量参数贴着超时 |
| G-EFFC-09 | 执行效率·控制面 | medium | 确认 | new_in_r3 | tentative（claim 提示）让对端请求无上界地 RETRY：claim 不随实例存活失效，写入方崩溃或 kvcat 不可达时最长卡到 claim TTL（60 s） |
| G-EFFC-10 | 执行效率·控制面 | medium | 确认 | earlier_review_residual | 目录的内存表示以十六进制字符串为主且多处重复：约 0.7–0.9 KB/对象，10M 对象常驻 7–9 GB，全量持久化时再翻倍 |
| G-EFFC-12 | 执行效率·控制面 | medium | 部分成立 | earlier_review_residual | DWPD 写量计量在模板配置下恒为 0，全局写令牌桶从不扣减；读写份额按每个 kvcat、每个 ns 各自分满整条链路 |
| V-EFF-1-A2 | 执行效率·控制面 | medium | 确认 | r4_understated | kvcat 全部 namespace 共用一把 std RwLock 且在 tokio worker 上同步持锁：写者优先加每实例每秒的心跳写锁，使任何 O(N) 读持锁都变成全服务停顿 |
| V-EFF-1-A4 | 执行效率·控制面 | medium | 确认 | missed_by_r4 | 启动 WAL 回放在每个段之后全量 rebuild_indexes：恢复时间为 O(段数×N)，而回放本身已增量维护索引 |
| V-EFF-1-A5 | 执行效率·控制面 | medium | 确认 | missed_by_r4 | 规模与并发相关的测试不具代表性：profile 用 12 字节顺序 key、测试存储不带 64MiB 上限、没有并发写入下的快照构建测试，CI 也不运行 profile |
| G-CODE-05 | 代码成熟度 | medium | 部分成立 | missed_by_r4 | RDMA uncertain GET 的延迟释放令牌在「先到期、后轮询」时丢失：drain 期间产生的 uncertain 完成会让 vLLM reset_cache 断言失败，槽位永久处于 deferred |
| G-CODE-06 | 代码成熟度 | medium | 确认 | missed_by_r4 | segment 打包没有段级活性核算与压实：GC 按逻辑字节记「已释放」，仍被引用的段不回收物理空间，statvfs 口径下持续过度淘汰、accounted 口径下低估占用 |
| G-CODE-08 | 代码成熟度 | medium | 确认 | earlier_review_residual | kvcat WAL 读取失败被静默忽略，且同一 state_id 下的时间线分叉会把旧时间线的 WAL 段拼接重放 |
| G-CODE-09 | 代码成熟度 | medium | 确认 | missed_by_r4 | Python store 合并与 vLLM 作业/背压契约不匹配：仅在轮询时 flush（实际多等一个引擎步）、把 N 行的耗时记到 1 行字节上、一次失败扇出为 N 次连续失败、L3 看不到缓冲中的父键 |
| G-CODE-10 | 代码成熟度 | medium | 确认 | earlier_review_residual | corrupt 复核在头部与目录一致时直接驳回、不读对象体：真实 body 损坏与更换 MAC 密钥后的对象成为永久毒对象；确定性读失败在 5xx 与 segment 路径上仍无冷却 |
| G-CODE-11 | 代码成熟度 | medium | 确认 | r4_understated | prefetch 状态机与真实加载竞态且只认 legacy 键：命中前的预取基本是重复下载，启用 segment 后全部 404 |
| G-CODE-12 | 代码成熟度 | medium | 确认 | missed_by_r4 | 写取消被记为写熔断错误，且 PUT 作业使用与 key 数无关的固定 20 s deadline：drain 或大作业会让写熔断误开 30 s |
| V-CODE-1-A03 | 代码成熟度 | medium | 确认 | missed_by_r4 | WAL 回放遇到段读取或 LIST 失败即静默截断且不重试，随后在同一 state_id 下复用 seq；下次重启会把被放弃时间线的后缀拼接进来，而 delta 协议没有代际标识 |
| V-CODE-2-A1 | 代码成熟度 | medium | 确认 | missed_by_r4 | drain 期间产生的 RDMA deferred-release 在 drain_jobs 返回后才登记且不会被 set，违反 vLLM drain 契约 |
| V-CODE-2-A2 | 代码成熟度 | medium | 确认 | r4_understated | kvcat 的 ensure_ns 与 get_mut(ns).unwrap() 之间存在 TOCTOU，与 namespace 回收竞争时持写锁 panic，kvcat 进程存活但全面不可用 |
| V-CODE-2-A3 | 代码成熟度 | medium | 确认 | earlier_review_residual | kv-mac 只覆盖 ns‖key‖xxh3 文本，正文仅经 64 位非密码学 xxh3 间接绑定（第一轮 SE-3 遗留，R3 的 segment 路径沿用） |
| G-ARCH-01 | 架构成熟度 | medium | 确认 | earlier_review_residual | vLLM main 契约三处断裂：locality 枚举使构造抛 ConfigError；ReqContext 位置接口已移除使首次 lookup 抛 AttributeError；finished_at 时钟域仍不一致 |
| G-ARCH-09 | 架构成熟度 | medium | 确认 | earlier_review_residual | R2-31 运行期校验仍无效；文档与 R4 推荐的“每桶一个 kvcat”会重复计算节点级资源：小模型的桶被清空，读链路与写预算按 K 倍超卖 |
| G-ARCH-10 | 架构成熟度 | medium | 确认 | r4_understated | 目录可恢复性缺口超出 OR-10/OR-11：持久化失败无指标；WAL 段读取失败即停止回放并上线；healthz 恒为 ok；delta 不带化身号；全量重建为小时级 |
| G-ARCH-11 | 架构成熟度 | medium | 确认 | earlier_review_residual | 实例身份是自报字符串：默认每次重启都变、显式配置会在 DP 与多机间重名、且不受认证；任一持有共享 data token 的主机可伪造心跳使全舰队读准入失败 |
| G-ARCH-12 | 架构成熟度 | medium | 部分成立 | missed_by_r4 | 未评估存储侧原生能力：RustFS 1.1.0 已内置 kv-cache 桶引擎（本地索引、prefix-query、segment 级淘汰），项目计划的评估未落地，仍以 EC 对象桶加外置单点目录承载 |
| V-ARCH-A2 | 架构成熟度 | medium | 部分成立 | missed_by_r4 | 容量水位、写预算、链路读份额三个全局资源控制器都按“本 kvcat、本 namespace 独占整台存储机”计算；多模型（每桶一个 kvcat，或一个 kvcat 多个 namespace）时被成倍超配或过度淘汰 |
| G-ENG-14 | 工程成熟度 | low | 确认 | earlier_review_residual | 模板与文档对 R3 可选特性不闭环：RDMA PUT 缺 `s3:AbortMultipartUpload` 权限且 abort 失败静默；IAM/文档描述的 meta 键布局与代码不一致；kvcat 模板监听回环而 vLLM 模板指向跨主机地址 |
| G-ENG-15 | 工程成熟度 | low | 确认 | earlier_review_residual | 卫生类残留：凭据结构仍派生 Debug（SE-5）；锁文件中的 pyo3 0.23.5 命中已知 RustSec 公告而无审计门禁；生产镜像内置无鉴权管理接口的 mocks3，违背计划自身的安全要求 |
| V-ENG-1-A5 | 工程成熟度 | low | 确认 | missed_by_r4 | 部署模板没有经过真实解析器校验：contract 测试只做键存在与字符串包含断言 |
| V-ENG-2-A4 | 工程成熟度 | low | 确认 | missed_by_r4 | kvcat 命名空间回收把 DeleteObjects 的“HTTP 200 + 逐 key 错误”当作成功：meta 对象泄漏，重启后已回收的 ns 复活 |
| V-ENG-2-A5 | 工程成熟度 | low | 确认 | missed_by_r4 | provenance 清单不能自证：--prebuilt 产物仍被记为同一 rust_version 且无来源标记，builder 导出的 SHA256SUMS 从未比对，无 .git 的源码包 cargo test 必失败 |
| G-EFFD-09 | 执行效率·数据面 | low | 确认 | earlier_review_residual | 交付构建仍是 SSE2 版 xxh3 与 glibc malloc：Dockerfile 与 CI 的 maturin build 都不带 target-cpu，jemalloc feature 默认关闭（BD-2/ZC-4 残留） |
| G-EFFD-10 | 执行效率·数据面 | low | 确认 | r4_understated | scratch prefetch 在 vLLM 0.35.0 的调用时序下几乎没有命中机会：lookup 命中与 submit_load 在同一调度步，预取与正式 GET 重复拉取同一批对象（R4 OR-15 只指出绕过预算与二次拷贝） |
| G-EFFD-11 | 执行效率·数据面 | low | 确认 | missed_by_r4 | 配置 temp_bucket 后 GET 恒先打主桶：temp 类（默认 auto/session）对象每次读取都多一次必然 404 的往返 |
| V-EFF-2-A04 | 执行效率·数据面 | low | 确认 | missed_by_r4 | prefetch（W8）在 vLLM 0.35.0“同一步内 lookup→submit_load”的流程下没有提前量：InFlight 不合并导致重复下载，且只支持 legacy 对象键 |
| G-EFFC-08 | 执行效率·控制面 | low | 部分成立 | new_in_r3 | segment 打包后按 chunk 淘汰、按整段回收：跨请求合并使死字节滞留，GC 的 freed、trash_pending、accounted 三个口径都高估已释放空间 |
| G-EFFC-11 | 执行效率·控制面 | low | 确认 | earlier_review_residual | reconcile 每小时对整个命名空间顺序全量 LIST，启动时 discover 再全桶 LIST 一遍（无 delimiter） |
| G-EFFC-13 | 执行效率·控制面 | low | 确认 | earlier_review_residual | 调度线程逐键 read_ready() 走全局 control 互斥锁，与 publish 去重、上报格式化等控制环路共锁 |
| G-CODE-13 | 代码成熟度 | low | 确认 | earlier_review_residual | 前序残留（低）：static 模式下 none_hash_fp 冲突无自愈、无管理端重置；前缀链仍依赖 vLLM 私有 _offload_key_positions |
| V-CODE-1-A04 | 代码成熟度 | low | 确认 | earlier_review_residual | 命名空间生命周期缺陷：读路径与持久化路径隐式建出的 ns 永不回收；回收在 S3 await 之后无条件移除，且不检查逐键删除错误 |
| V-CODE-1-A05 | 代码成熟度 | low | 确认 | missed_by_r4 | reconcile 把 LIST 可见但 HEAD 404 的对象记入待删列表，等整个 ns 扫描结束后盲删，期间重新写入的对象会被删掉 |
| V-CODE-2-A4 | 代码成熟度 | low | 确认 | missed_by_r4 | PUT 侧把 drain 导致的取消记为 write breaker 错误，drain 后可能误触发写熔断 |
| V-CODE-2-A5 | 代码成熟度 | low | 确认 | missed_by_r4 | write_policy.write_burst_bytes 三方漂移：文档与 Rust 引擎支持，Python 配置层既拒绝也不转发 |
| G-ARCH-13 | 架构成熟度 | low | 确认 | earlier_review_residual | 预取连接器的探测键写死 tokens_per_hash=32：vLLM block_size=16 或多组模型下探测恒不命中，预取失效（I-6 残留） |
| V-ARCH-A3 | 架构成熟度 | low | 部分成立 | missed_by_r4 | kvcat 状态回退对 engine 不可见：delta 对 since 大于当前 seq 的请求返回空增量与更小的 seq，engine 无条件接受；协议不暴露状态代际 |

### G-ENG-01 [high] 按交付的 kvcat IAM 做全新部署时 kvcat 启动必然 exit(2)：legacy `_epoch.json` 回退读取的 403 被当作致命错误（R2-10 以新形式复现；R4 的 OR-03 仅算作“legacy 升级场景”）

- **维度 / 类别 / 来源**：工程成熟度 / integration / earlier_review_residual；关联：OR-03、R2-10、R2-14、TS-3
- **结论**（确认）：成立。触发条件是分区 epoch 文件 `_epoch/<s3_bucket>.json` 尚不存在（全新部署、每新增一个数据桶）：kvcat 启动时先 LIST meta 桶并加载状态（空桶下成功），随后 load_epoch 读分区文件得 404，再读未授权的根级 `_epoch.json` 得 403，返回 Err 后 main 直接 exit(2)，systemd 每 5 秒无限重启。403 行为是对 RustFS 1.1.0 源码的静态结论，需在真实实例上确认。本条与 OR-03 的 `_epoch.json` 子项、R2-10 是同一问题，后续计划应合并为一条。
- **影响**：按 docs/migration-r3.md 与 deploy/README.md 用最小权限账号首次部署时，kvcat 可用性为 0，直到人工放宽 IAM 或手工预置 `_epoch/<bucket>.json`。kvcat 不在线期间：claim 全部失败，该桶的全部写入被跳过；fenced 实例永不 ready；开启 segment 时读整 job 失败（OR-10）；GC、持久化、对账全部停止。重启循环每 5 s 重做一次启动加载（LIST meta 桶并下载各 ns 状态）。属于“按模板部署默认即坏”。
- **业内做法**：对象存储周边组件通常把“真实后端 + 最小权限账号”的一致性测试作为合并门禁（如 ceph/s3-tests 在真实 RGW 上以多用户权限运行）；AWS 文档建议在发布前用 IAM Policy Simulator 验证策略覆盖（docs.aws.amazon.com/IAM/latest/UserGuide/access_policies_testing-policies.html）。
- **修复方向**：① read_epoch_doc 只在显式迁移开关开启时读取根级 `_epoch.json`；或在分区文件 404 且非迁移模式下把 legacy 的 403 当作“不存在”。② IAM 模板在迁移期显式加入 `arn:aws:s3:::kvcat-meta/_epoch.json` 的 GetObject，并与 OR-03 其余缺口一并修。③ mocks3 按 AK 加载并执行 deploy/iam/*.json，harness 用实例账号与 kvcat 账号分别启动两个组件。④ 新增合并门禁：RustFS 1.1.0 容器 + 模板 IAM 账号 + 模板 kvcat.toml 的“全新安装→kvcat 就绪→epoch bump→GC 删除→WAL 清理”冒烟。⑤ kvcat.service 增加 RestartPreventExitStatus=2；kvcat 提供 `--check`（配置与 IAM 预检）。
- **验证方式 / 待实测**：静态：逐行阅读 state.rs:2295-2334、2390-2423，main.rs:129-147，kvcat-policy.json 全文，RustFS object_read.rs:37-58 与 decision.rs:342-354、497-516，mocks3 main.rs 与 api.rs:130-150，tests/mocks3/test_mocks3.py:93-134。运行验证：在 RustFS 1.1.0 上用 deploy/iam/kvcat-policy.json 建账号，对空的 kvcat-meta 桶执行 `aws s3api get-object --bucket kvcat-meta --key _epoch.json /dev/null`（预期 403 AccessDenied），再用该账号启动 kvcat（预期 stderr 出现 `epoch load failed: epoch load status 403`，退出码 2）。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/state.rs:2309`：`.s3_timeout(store.get(&self.cfg.kvcat_meta_bucket, "_epoch.json"))`
  - `crates/kvs3-kvcat/src/state.rs:2317`：`return Err(format!("epoch load status {}", legacy.status));`
  - `crates/kvs3-kvcat/src/main.rs:139`：`if e.contains("403") || e.contains("belongs to bucket") || attempt == 11 {`
  - `deploy/iam/kvcat-policy.json:50`：`"arn:aws:s3:::kvcat-meta/_epoch/*",`
  - `rustfs-1.1.0:rustfs/src/storage/access_owned/object_read.rs:55`：`authorize_object_request(req, bucket, key, version_id, versioned_read_action(version_id)).await?;`
  - `rustfs-1.1.0:rustfs/src/storage/authorization/decision.rs:498`：`/// on a terminal read error, after the original object authorization succeeded.`
  - `deploy/kvcat/kvcat.service:5`：`StartLimitIntervalSec=0`
  - `crates/kvs3-mocks3/src/api.rs:148`：`Err(_) => Err(s3_error(403, "AccessDenied", None)),`
- **批复官复核**：我逐行读了 read_epoch_doc、load_epoch 与 main 的启动序列，并在 RustFS 1.1.0 源码中确认 GetObject 的鉴权先于对象查找、IAM 未命中且无桶策略时返回 AccessDenied。全新 meta 桶加模板账号的轨迹确定落在 exit(2)；分区文件只有在 legacy 读取返回 200/404 之后才会被写入，所以不会自愈。仓库测试无法发现：单测用 MemoryStore，mocks3 单账号且不执行 IAM，IAM「矩阵」是测试文件内对手挑键的断言。属于按模板部署默认即坏，high。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/state.rs:2309`：`.s3_timeout(store.get(&self.cfg.kvcat_meta_bucket, "_epoch.json"))`
  - `crates/kvs3-kvcat/src/state.rs:2317`：`return Err(format!("epoch load status {}", legacy.status));`
  - `crates/kvs3-kvcat/src/main.rs:139`：`if e.contains("403") || e.contains("belongs to bucket") || attempt == 11 {`
  - `deploy/iam/kvcat-policy.json:50`：`"arn:aws:s3:::kvcat-meta/_epoch/*",`
  - `rustfs-1.1.0:rustfs/src/storage/access_owned/object_read.rs:55`：`authorize_object_request(req, bucket, key, version_id, versioned_read_action(version_id)).await?;`
  - `rustfs-1.1.0:rustfs/src/storage/authorization/decision.rs:498`：`/// on a terminal read error, after the original object authorization succeeded.`

### G-ENG-02 [high] 模板/默认配置下全部写入为 temp 且 300 s 后被 kvcat 墓碑化：冷层有效保留期约 5 分钟，模板、lint、脚本都没有把这一点显式化

- **维度 / 类别 / 来源**：工程成熟度 / integration / missed_by_r4；关联：OR-22、OR-38、OR-42
- **结论**（确认）：成立，并补充四点：(1) 不只是签名校验失败才回落——不带 kvs3 hint 的普通请求本身就是 auto 类（request_state.py:113-116），所以没有网关时 100% 的写入都是 temp；(2) 同一对象重新 publish 不刷新 t_store（state.rs:851），访问也不续期，TTL 严格从首次写入起算 300 秒；(3) 文档对默认值有明确说明（config-reference.md:170、318，ops-runbook.md:104-122），这不是未文档化的 bug，而是默认值使冷层的跨实例复用窗口只有 5 分钟，且模板、lint、configure 工具都没有任何护栏；(4) 全部 e2e 用例都设置 trust_client_hints=all 并使用 class=shared，默认路径没有任何端到端覆盖。命中率损失的大小取决于请求到达间隔，需按原文给出的方法实测。
- **影响**：在仓库模板的默认组合下，写入冷层的任何块最多存活 300 s。量化：kvcat 默认全局写预算 w_avg = 20×7.68e12×1×0.7/(1.25×86400) ≈ 0.996 GB/s（config.rs:293），稳态保留量 ≤ 0.996 GB/s × 300 s ≈ 299 GB 逻辑（×1.25 ≈ 373 GB 物理），只占 20×7.68 TB = 153.6 TB 的 0.24%；hw=0.85 水位与 LRU GC 实际永不触发，而盘仍按 0.7 DWPD（约 107 TB/天物理写入）消耗。单实例按模板 static_rate_bytes_s=125 MB/s 计，保留量 ≤ 37.5 GB ≈ 1,788 个 20 MiB 行，是该实例自身 CPU 主层（cpu_bytes_to_use=480 GiB ≈ 24,576 行）的 7.3%。128K-token 前缀按 1024×20 MiB=21.5 GB 计，以 125 MB/s 写完需 172 s，头块 300 s 到期，完整前缀可被命中的窗口约 128 s；按 2048×20 MiB=42.9 GB 计需 344 s，超过 300 s，头块在尾块写完之前就已过期。跨实例复用被限制在“第二次命中后的几分钟内”。实际命中率损失取决于请求到达间隔，需实测。
- **业内做法**：缓存系统默认以容量水位与访问时间淘汰，TTL 是显式选择：Redis 的 maxmemory-policy（allkeys-lru / volatile-ttl，redis.io 文档 “Key eviction”）；RustFS 自己的 kv-cache 桶设计是“高水位淘汰最老段，读命中晋升，热前缀最后淘汰”（rustfs-1.1.0 docs/architecture/kv-cache-buckets.md:88-90：“so prefixes in use move forward and only cold prefixes age out”）。
- **修复方向**：① 模板显式写出 write_policy.durability_by_class 与 kvcat 的 temp_ttl_s，并给出与容量设计一致的默认值（例如模板用 `{}`/durable，由 hw/lw 水位与叶子优先 LRU 负责淘汰；temp 只在配置了 temp_bucket 时启用）。② 若保留 temp：TTL 按 t_access 滑动并按叶子优先过期，避免先删前缀头。③ lint/configure 在“signed + 无 gateway_hmac_key_file + 默认映射”时告警；register/heartbeat 互校 durability 摘要与 temp_ttl_s（与 OR-38 合并）。④ kvcat 导出 temp 过期计数与对象存活时长直方图。⑤ bucket-init.sh 增加 temp 桶参数。⑥ 增加“模板默认值”e2e：A 写入、等待 N 秒、B 命中。
- **验证方式 / 待实测**：静态：config.py:48、573-624、676，request_state.py:15-16、104-163，hints.py:46-48，policies.py:229，引擎 config.rs:104-111、154-158，put.rs:835-851，kvcat state.rs:98-106、807-828，config.rs:24-29，gc.rs:462-492；grep 确认 deploy/ 无相关设置。运行验证：用 deploy/vllm/llama31-70b.json 与 deploy/kvcat/kvcat.toml 原样启动，A 写入一个前缀后在 t=60 s、290 s、320 s 由 B 请求同一前缀，记录 kv_offload_tiering_chunk_hits_total、kvs3_kvcat_objects/tombstones 与 put_temp_objects。
- **发现者证据**：
  - `python/kvs3/config.py:48`：`_DEFAULT_DURABILITY_BY_CLASS = {"auto": "temp", "session": "temp", "shared": "durable"}`
  - `crates/kvs3-engine/src/config.rs:108`：`map.insert("auto".to_string(), "temp".to_string());`
  - `python/kvs3/config.py:676`：`trust_client_hints = cfg.get("trust_client_hints", "signed")`
  - `python/kvs3/hints.py:48`：`return False, "missing_key"`
  - `python/kvs3/request_state.py:16`：`return {"cls": "auto", "tenant": None, "persist": False}`
  - `python/kvs3/policies.py:229`：`out.cls = st.cls`
  - `crates/kvs3-engine/src/put.rs:838`：`.durability_for_class(meta.class.as_str())`
  - `crates/kvs3-kvcat/src/config.rs:24`：`fn d_temp_ttl_s() -> u64 {`
- **批复官复核**：轨迹逐段核实：模板不设 trust_client_hints、gateway_hmac_key_file、durability_by_class；请求无 hint 或 hint 被拒时类别为 auto；WritePolicy 把类别传给引擎，两侧默认映射都是 auto→temp；kvcat 把 temp 对象按 t_store 放入 temp_index，GC 每轮把早于 now-300s 的对象墓碑化，5 秒后物理删除。算术复核：默认全局写预算 20×7.68e12×1×0.7/(1.25×86400)≈0.996 GB/s，300 秒稳态保留不超过约 299 GB 逻辑，占 153.6 TB 的约 0.2%，水位与 LRU 淘汰实际不会触发；单实例按模板 125 MB/s 计保留不超过 37.5 GB，约 1,788 个 20 MiB 行，是其自身 CPU 主层 24,576 行的 7.3%；1024×20 MiB 的前缀写完需约 172 秒，可被整体命中的窗口约 128 秒，2048 行的前缀写完需约 344 秒，头块先于尾块过期。对持续超过 5 分钟的会话，头部块过期后整条前缀不可命中并被周期性重写。对应量表中的频繁缓存有效性损失，high。
- **批复官证据**：
  - `python/kvs3/config.py:48`：`_DEFAULT_DURABILITY_BY_CLASS = {"auto": "temp", "session": "temp", "shared": "durable"}`
  - `crates/kvs3-engine/src/config.rs:108`：`map.insert("auto".to_string(), "temp".to_string());`
  - `python/kvs3/request_state.py:16`：`return {"cls": "auto", "tenant": None, "persist": False}`
  - `python/kvs3/config.py:676`：`trust_client_hints = cfg.get("trust_client_hints", "signed")`
  - `python/kvs3/hints.py:48`：`return False, "missing_key"`
  - `python/kvs3/gateway/classify.py:72`：`return "auto", 0, False`

### G-ENG-03 [high] “真实组件门禁”按 mock 的构造签名编写，在真实 vLLM 0.35.0 上必然 TypeError；自称 TS-1 的契约测试断言的是 vLLM main 才有的接口（R4 的 OR-04 只说“默认 skip”）

- **维度 / 类别 / 来源**：工程成熟度 / test / earlier_review_residual；关联：OR-04、TS-1、TS-2
- **结论**（确认）：成立；与 OR-04、V-ENG-1-A1 是同一问题，应合并。本条关于「4 个用例中 3 个在 _req_ctx() 处失败，剩下的 fenced 用例跑的是继承 mock 基类的 tier」的表述是准确的。需更新的只有 vllm-main 的行号：按 2026-12-25 快照，parent_ctx 在 tiering/base.py:346，materialize 在 :107，start_background_init 在 :311（原文引用的是已被替换的 12-20 快照行号）。
- **影响**：仓库里没有任何一条自动化测试能在真实 vLLM 0.35.0（或 main）上通过；R4 建议的“real gate 进 nightly 并要求非零用例通过”在重写这些测试之前无法落地。vLLM 对 out-of-tree tier 的接口明确声明为实验性且会变（vllm-0.35.0 tiering/factory.py:131-132），而本项目唯一的兼容性证据是人工真机记录。接口漂移（构造签名、TransferJob 字段、抽象方法、stats API）会直接表现为 EngineCore 启动失败或调度线程异常，无法提前发现。
- **业内做法**：对实验性上游接口做版本固定的契约测试是通行做法（如 Kubernetes client 的版本兼容矩阵、消费者驱动契约测试 Pact）；vLLM 自身在加载 out-of-tree tier 时打印 “This API is experimental and subject to change”（vllm-0.35.0 tiering/factory.py:131-132）。
- **修复方向**：① tests/real 使用独立 rootdir 与 conftest，不把 mock 放入 sys.path，在子进程里先导入真实 vllm 再导入 kvs3；通过真实 SecondaryTierFactory.create_secondary_tier 构造 tier，用真实 ReqContext/TransferJob（含 is_promotion、np.ndarray chunk_ids）与真实 TieringOffloadingManager 驱动 lookup/store/load/drain。② 增加 CPU-only 的接口快照测试：对 0.35.0 与 main 各生成一份签名快照（inspect.signature + dataclasses.fields），与 mock 逐项比对；mock 拆成 0.35 与 main 两套。③ 门禁要求 real 套件通过数不少于 N 且 skipped 为 0。
- **验证方式 / 待实测**：静态：对照 tests/real/test_real_components.py:36-44、97-128、157-167，tests/conftest.py:10-36，tests/unit/test_mock_vllm_contract.py:46-86，mock tiering/base.py:57-108、134-145，与 vllm-0.35.0 的 base.py:100-141、tiering/base.py:83-91、209-216、tiering/factory.py:60-97，以及 vllm-main tiering/base.py:85-100、328-361。运行验证：在装有 vllm==0.35.0 的 CPU 环境执行 `KVS3_REAL_VLLM=1 ...（其余 KVS3_REAL_* 变量）pytest tests/real -m real_vllm -x`，预期首个用例报 `TypeError: ... unexpected keyword argument 'positions'`。
- **发现者证据**：
  - `tests/conftest.py:11`：`for p in [ROOT / "python", ROOT / "tests" / "mock_vllm", ROOT / "tests"]:`
  - `tests/conftest.py:35`：`import kvs3.vllm_tier as vllm_tier_mod  # noqa: E402`
  - `tests/real/test_real_components.py:160`：`return ReqContext(req_id, positions=pos,`
  - `vllm-0.35.0:vllm/v1/kv_offload/base.py:109`：`kv_hints: KvHintsEnvelope | None = None`
  - `tests/real/test_real_components.py:167`：`return TransferJob(jid, list(keys), list(slots), ctx)`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/base.py:90`：`is_promotion: bool`
  - `tests/real/test_real_components.py:117`：`except Exception:  # pragma: no cover - real vLLM field names vary; explicit adapter`
  - `tests/unit/test_mock_vllm_contract.py:48`：`assert "primary_kv_view" in sig.parameters and "parent_ctx" in sig.parameters`
- **批复官复核**：我对照 tests/real 的四个用例与真实 0.35.0 的 dataclass 定义逐一推演：dump_load、drain_close、two_instances 三个用例都会在 _req_ctx 处因未知关键字 positions 抛 TypeError；fenced 用例不经过该函数，但默认被三个环境变量条件跳过，且其被测 tier 仍继承 mock 基类。契约测试断言的 parent_ctx、start_background_init、materialize 在真实 0.35.0 源码中都不存在。仓库里没有任何一条自动化测试能在真实 vLLM 上验证 kvs3 与真实基类的结合。high。
- **批复官证据**：
  - `tests/conftest.py:35`：`import kvs3.vllm_tier as vllm_tier_mod  # noqa: E402`
  - `tests/real/test_real_components.py:160`：`return ReqContext(req_id, positions=pos,`
  - `vllm-0.35.0:vllm/v1/kv_offload/base.py:133`：`def num_prompt_tokens(self) -> int | None:`
  - `tests/real/test_real_components.py:167`：`return TransferJob(jid, list(keys), list(slots), ctx)`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/base.py:90`：`is_promotion: bool`
  - `tests/real/test_real_components.py:284`：`tier, view = _make_tier(row, cfg_overrides={`

### V-ENG-1-A1 [high] tests/real 真实组件门禁即使启用也无法对真实 vLLM 0.35.0 通过，且被测 tier 仍继承 mock 基类

- **维度 / 类别 / 来源**：工程成熟度 / test / r4_understated；关联：OR-04；第二轮 TS-1、TS-2
- **结论**（部分成立）：核心结论成立，一处事实需更正：不是「4 个用例都要经过 _req_ctx」。test_ts1_real_vllm_dump_load、test_ts2_drain_close_and_l5_truncation_next_job、test_ts2_two_instances_concurrent_same_prefix 三个用例在真实 0.35.0 上会在 _req_ctx 处 TypeError；test_ts2_fenced_switch_failure_and_kvcat_restart（:272-311）不调用 _req_ctx 与 _make_job，它默认还被 KVS3_REAL_FENCED、KVS3_REAL_KVCAT_ADMIN_TOKEN、KVS3_REAL_WEIGHTS_VERSION_FILE 三个条件跳过，满足后可以运行，但被测 tier 仍继承 mock 基类。因此准确说法是：启用后 3 个用例必然失败，剩下 1 个即使通过也没有验证 kvs3 与真实 vLLM 基类的结合。与 OR-04、G-ENG-03 是同一问题，应合并。
- **影响**：仓库中不存在任何能通过的真实 vLLM 自动化验证；文档里的真实环境结论只能来自手工操作。vLLM 升级或接口漂移（0.35.0 到 main 已把 primary_kv_view 换成 parent_ctx、把 TransferJob 改成抽象类，12-25 的 main 快照又新增了形参）不会被任何测试发现，问题会直接出现在 EngineCore 调度进程里。R4 的 OR-04 修复建议（把 real gate 放进 nightly）如果照做，得到的会是一个永远失败或者继续验证 mock 的任务。
- **业内做法**：vLLM 0.35.0 在加载 out-of-tree tier 时明确告警 “This API is experimental and subject to change”（vllm-0.35.0:vllm/v1/kv_offload/tiering/factory.py:130-134），这类插件的通行做法是对固定版本的真实接口做消费者契约测试，并对上游主干做定时的漂移探测。
- **修复方向**：(1) 真实模式使用独立的 conftest：不插入 mock 路径，不提前导入 kvs3；或者在子进程里用干净的 sys.path 运行。(2) 按真实 API 构造对象：ReqContext(req_id, kv_transfer_params=…) 之后用 set_offload_key_position 写位置，用子类提供 num_prompt_tokens（参照 vLLM 的 _VllmReqContext）；TransferJob 用关键字并带 is_promotion、chunk_ids 用 int32 的 ndarray。(3) 通过真实的 SecondaryTierFactory.create_secondary_tier 构造 tier，并断言 RustFSKVTier.__mro__ 含真实的 SecondaryTierManager。(4) 删除 except Exception 的 SimpleNamespace 兜底，导入失败就让用例失败。(5) 这部分只需要 CPU 版的 vLLM 加 mocks3/kvcat，可以进 PR 或 nightly 门禁，并要求 skipped 为 0。
- **验证方式 / 待实测**：静态：逐行对照 tests/real 的调用与真实 0.35.0 的 dataclass 定义、真实模块的导出名单，并核对 conftest 的导入顺序与 sys.modules 清除范围。运行时确认：在 vllm/vllm-openai:v0.35.0 镜像内设好 KVS3_REAL_* 后运行 tests/env/tier3_real.sh，预期在 _req_ctx 处 TypeError；在用例内打印 RustFSKVTier.__mro__。
- **发现者证据**：
  - `tests/real/test_real_components.py:160-162`：`return ReqContext(req_id, positions=pos,`
  - `vllm-0.35.0:vllm/v1/kv_offload/base.py:100-110`：`load_tier_filter: TierFilter = TierFilter.ALL`
  - `tests/real/test_real_components.py:167`：`return TransferJob(jid, list(keys), list(slots), ctx)`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/base.py:87-91`：`is_promotion: bool`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:890-896`：`is_promotion=True,`
  - `tests/real/test_real_components.py:117`：`except Exception:  # pragma: no cover - real vLLM field names vary; explicit adapter`
  - `tests/conftest.py:35`：`import kvs3.vllm_tier as vllm_tier_mod  # noqa: E402`
  - `tests/real/test_real_components.py:40-43`：`del sys.modules[name]`
- **批复官复核**：逐个用例对照真实 0.35.0 的 dataclass 定义推演得到上述更正。其余要点（_real_spec 的真实导入必然失败后被吞掉、被测类仍继承 mock 基类、R4 的「real gate 进 nightly」照做会得到永远失败或继续验证 mock 的任务）成立。high。
- **批复官证据**：
  - `tests/real/test_real_components.py:160`：`return ReqContext(req_id, positions=pos,`
  - `vllm-0.35.0:vllm/v1/kv_offload/base.py:108`：`kv_transfer_params: dict[str, Any] | None = None`
  - `tests/real/test_real_components.py:167`：`return TransferJob(jid, list(keys), list(slots), ctx)`
  - `tests/real/test_real_components.py:272`：`def test_ts2_fenced_switch_failure_and_kvcat_restart():`
  - `tests/real/test_real_components.py:276`：`pytest.skip("set KVS3_REAL_FENCED=1 (isolated fenced bucket/kvcat only)")`
  - `tests/real/test_real_components.py:42`：`if name == "vllm" or name.startswith("vllm."):`

### V-ENG-2-A1 [high] 写熔断半开探针 HEAD <bucket>/_kvs3_probe_write 不在实例 IAM 模板授权内：最小权限下写熔断一旦打开就无法闭合

- **维度 / 类别 / 来源**：工程成熟度 / availability / new_in_r3；关联：OR-03；第一、二轮 C-6、C-10（“读写熔断共用同一次 LIST 探针”残留的整改引入）
- **结论**（确认）：成立：timer_loop 每秒检查写熔断，半开时发一次 HEAD <bucket>/_kvs3_probe_write，只把 200 与 404 视为成功；实例策略对数据桶对象级只授权 kv/* 与 _ns/*，RustFS 1.1.0 的 HEAD 先按 GetObject 鉴权，未授权返回 403，探针恒失败，熔断回到 Open 再等 open_s。我补充核实了「探针是唯一闭合途径」在模板取值下成立：PUT 作业的截止期是提交时刻加 put_timeout_ms（模板 20 秒，lib.rs:3542），短于 open_s（30 秒），熔断打开时的在途 PUT 全部在 Open 状态内结束（record 在 Open 状态直接返回，breaker.rs:190），进入半开后没有在途 PUT，而新的 PUT 在非 Closed 状态下不会被放行。若把 put_timeout_ms 调到大于 open_s，在途 PUT 的成功结果有机会在半开窗口内闭合熔断。该结论是静态分析，403 行为需在真实 RustFS 上确认。
- **影响**：按模板最小权限部署的实例，写熔断第一次打开后就永久停止向冷层写入，直到进程重启；读路径不受影响，所以没有报错，只表现为该实例的 store 全部 skipped、breaker_write_state 在 1 与 2 之间摆动。触发门槛低：10 s 窗口内样本数不少于 20 且错误率超过 5%（模板 error_rate=0.05）即打开，而截止期到期与信号量等待超时也计为错误——一个多 key 的 PUT 作业在执行中途越过截止期，剩余 key 同时记错即可触发。集群内各实例会逐个失去写能力，冷层命中率随之衰减。
- **业内做法**：熔断器半开态通常放行有限个真实请求并以其结果决定闭合（resilience4j 的 permittedNumberOfCallsInHalfOpenState、Hystrix 的半开单请求试探）；S3 客户端健康探测一般用只需桶级权限的 HeadBucket 或 ListObjectsV2(max-keys=1)。
- **修复方向**：探针改用已授权且无副作用的操作：HEAD kv/_kvs3_probe/<instance_id>（在 kv/* 授权下得 404，代表可达且有权限），或与读熔断一样用 LIST，更好的做法是半开时放行 1 个真实 PUT 作为试探；403 归类为配置错误（record_config_error、指标、一次性日志），不计入存储不可用；探针失败要有日志。把探针键纳入 IAM 单一事实源与最小权限 e2e。截止期与取消不应计入写熔断错误。
- **验证方式 / 待实测**：静态：逐行阅读 lib.rs:3095-3187、breaker.rs:101-146 与 188-210、lib.rs:1283-1322、put.rs:782-820；全仓库搜索确认探针键只出现一次；RustFS 1.1.0 的 HEAD 鉴权路径 object_read.rs:96-116。运行时：实例账号绑定 instance-policy.json，对 RustFS 注入数秒 PUT 失败使写熔断打开，观察 RustFS 访问日志中每 30 s 一次对该键的 HEAD 返回 403，breaker_write_state 不再回到 0。
- **发现者证据**：
  - `crates/kvs3-engine/src/lib.rs:3173`：`s3.head(&inner.cfg.bucket, "_kvs3_probe_write"),`
  - `crates/kvs3-engine/src/lib.rs:3177`：`Ok(Ok(resp)) => resp.status == 200 || resp.status == 404,`
  - `crates/kvs3-engine/src/breaker.rs:143`：`self.state = BreakerState::Open;`
  - `crates/kvs3-engine/src/lib.rs:1322`：`self.read_breaker_closed() && self.write_breaker_closed()`
  - `crates/kvs3-engine/src/put.rs:787`：`inner.write_breaker.lock().unwrap().record_error(now_s, 0.0);`
  - `deploy/iam/instance-policy.json:30`：`"arn:aws:s3:::kv-*/_ns/*"`
  - `rustfs-1.1.0:rustfs/src/storage/access_owned/object_read.rs:111`：`authorize_request(req, versioned_read_action(version_id)).await?;`
  - （不存在性）`.`：grep -rn "_kvs3_probe_write" . \| grep -v crates/kvs3-engine/src/lib.rs → 无输出：docs、deploy/iam、tests 均未提及该键
- **批复官复核**：按模板最小权限部署的实例，写熔断第一次打开后就永久停止向冷层写入，直到进程重启；读路径不受影响，所以没有报错，只表现为 store 全部 skipped、breaker_write_state 在 1 与 2 之间摆动。触发门槛低：截止期到期与信号量等待超时也计为错误，一个多键 PUT 作业中途越过 20 秒截止期，剩余键同时记错即可触发。运维即使为了让 kvcat 启动而修了 kvcat 的策略，也不会碰到实例策略，这个问题会一直潜伏。对应量表中的频繁缓存有效性损失与默认即坏，high。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:3173`：`s3.head(&inner.cfg.bucket, "_kvs3_probe_write"),`
  - `crates/kvs3-engine/src/lib.rs:3177`：`Ok(Ok(resp)) => resp.status == 200 || resp.status == 404,`
  - `crates/kvs3-engine/src/breaker.rs:143`：`self.state = BreakerState::Open;`
  - `crates/kvs3-engine/src/breaker.rs:190`：`BreakerState::Open => return,`
  - `crates/kvs3-engine/src/lib.rs:1322`：`self.read_breaker_closed() && self.write_breaker_closed()`
  - `crates/kvs3-engine/src/lib.rs:3542`：`let deadline = now + Duration::from_millis(self.inner.cfg.io.put_timeout_ms);`

### V-ENG-2-A2 [high] 模板化 RustFS 部署落在公开默认 root 凭据上：rustfs.env 不含凭据项，文档流程也从未设置

- **维度 / 类别 / 来源**：工程成熟度 / security / missed_by_r4；关联：OR-33、OR-34、OR-37；第一轮 SE-5
- **结论**（确认）：成立：deploy/rustfs/rustfs.env 没有任何凭据项或占位提示，文档 6.2 的流程是把它原样拷到 /etc/default/rustfs 后直接启动；RustFS 1.1.0 在未配置时回落到默认的 rustfsadmin/rustfsadmin，启动时只打印告警，默认监听全部网卡的 9000 端口。需更正一处引用：RPC 密钥预检在 crates/ecstore/src/store/init.rs:61-97（不是 rustfs/src/init.rs），它只在拓扑含远端端点时才检查；模板的卷写成 http://stor01:9000/…的单主机形式，在 stor01 即本机时全部端点为本地，预检不拦截——若将来扩成多节点，RustFS 会因默认凭据无法派生 RPC 密钥而拒绝启动。严重度取 high：利用需要内网可达，且 bucket-init 要求显式提供管理员口令这一步有机会让运维察觉；若存储网络与不可信负载共用，应视为 critical。
- **影响**：按仓库模板与文档部署的存储机，任何能到达 9000/9001 端口的主机都能用公开口令获得 S3 全权与管理面：读取全部 KV 对象（内容由用户 prompt 派生）、整桶删除、创建账号；在未配置 MAC 密钥的默认情况下还可以替换 kv/ 对象（对象自带的 xxh3 头由写入者提供），即向推理注入被篡改的 KV。叠加 OR-33（明文 HTTP）与 OR-34（以 root 运行），防线只剩文档里“置于受信任内网”这一条假设（install-deploy.md:41）。严重度取 high 而非 critical 的理由：利用需要内网可达，且 bucket-init 需要管理员口令这一步有机会让运维察觉；若存储网络与不可信负载共用，按量表应视为 critical。
- **业内做法**：RustFS 上游自带模板 deploy/config/rustfs.env 第 1-4 行即要求替换默认凭据并注明不要使用公开默认值；MinIO 的部署文档同样要求生产环境修改 root 凭据，并用独立的最小权限用户访问数据。
- **修复方向**：rustfs.env 模板加入 RUSTFS_ACCESS_KEY_FILE/RUSTFS_SECRET_KEY_FILE（或照上游写明必须替换的占位值），rustfs.service 以上游 unit 为基线并用 LoadCredential 下发；bucket-init.sh、kvs3.tools.lint 与 tier2 检查在探测到端点接受默认口令时直接失败；install-deploy 6.2 增加“设置 root 凭据 → 创建两个最小权限 IAM 用户 → 此后不再使用 root”的步骤，并给出 RUSTFS_ADDRESS 绑定内网地址、关闭或隔离控制台的示例。
- **验证方式 / 待实测**：静态：rustfs.env 全文、install-deploy.md:241-263、RustFS 1.1.0 的凭据解析（config_struct.rs:254-268）、默认值（constants.rs:21、28）、启动告警（startup_server.rs:44、117-126）、默认地址与控制台开关（app.rs:78、334）。单节点卷配置下 RPC 密钥预检不会拦截（init.rs:69-77 仅在存在远端端点时检查）。运行时：按 6.2 原样部署后，用 rustfsadmin/rustfsadmin 执行 aws --endpoint-url http://<host>:9000 s3 ls，预期成功；RustFS 日志出现 default_credentials_detected。
- **发现者证据**：
  - （不存在性）`deploy/rustfs/rustfs.env`：grep -rn "RUSTFS_ACCESS_KEY\\|RUSTFS_SECRET_KEY\\|RUSTFS_ROOT_USER\\|rustfsadmin" deploy docs README.md tests → 无输出（exit 1）；rustfs.env 全文 16 行均为卷、纠删、线程等调优项
  - `docs/install-deploy.md:252`：`sudo cp deploy/rustfs/rustfs.env /etc/default/rustfs`
  - `docs/install-deploy.md:254`：`sudo systemctl daemon-reload && sudo systemctl enable --now rustfs`
  - `rustfs-1.1.0:crates/credentials/src/constants.rs:21`：`pub const DEFAULT_ACCESS_KEY: &str = "rustfsadmin";`
  - `rustfs-1.1.0:rustfs/src/config/config_struct.rs:259`：`DEFAULT_ACCESS_KEY,`
  - `rustfs-1.1.0:rustfs/src/startup_server.rs:117`：`if config.is_using_default_credentials() {`
  - `rustfs-1.1.0:crates/config/src/constants/app.rs:334`：`pub const DEFAULT_ADDRESS: &str = concat!(":", DEFAULT_PORT);`
  - `rustfs-1.1.0:deploy/config/rustfs.env:2`：`RUSTFS_ACCESS_KEY=REPLACE_WITH_UNIQUE_ACCESS_KEY`
- **批复官复核**：我在 RustFS 1.1.0 源码中核对了凭据解析的回落（config_struct.rs:254-268）、默认值、启动告警与默认监听地址，并确认仓库的 deploy、docs、README、tests 中没有任何一处提到设置 RustFS root 凭据。按模板与文档部署的存储机，任何能到达 9000/9001 端口的主机都能用公开口令获得 S3 全权与管理面：读取全部 KV 对象、整桶删除、创建账号；在未配置 MAC 密钥的默认情况下还可以替换 kv/ 对象。叠加 OR-33（明文 HTTP）与 OR-34（以 root 运行），防线只剩「置于受信任内网」这一条假设。
- **批复官证据**：
  - （不存在性）`.`：命令 `grep -rn "RUSTFS_ACCESS_KEY\\|RUSTFS_SECRET_KEY\\|RUSTFS_ROOT_USER\\|RUSTFS_ROOT_PASSWORD\\|rustfsadmin\\|ACCESS_KEY_FILE\\|SECRET_KEY_FILE" -r . \| grep -v '^./dev-docs/review_r4'` 无输出；rustfs.env 全文 16 行均为卷、纠删、线程等调优项
  - `deploy/rustfs/rustfs.env:2`：`RUSTFS_VOLUMES="http://stor01:9000/mnt/nvme{0...19}/rustfs"`
  - `docs/install-deploy.md:252`：`sudo cp deploy/rustfs/rustfs.env /etc/default/rustfs`
  - `docs/install-deploy.md:254`：`sudo systemctl daemon-reload && sudo systemctl enable --now rustfs`
  - `rustfs-1.1.0:crates/credentials/src/constants.rs:21`：`pub const DEFAULT_ACCESS_KEY: &str = "rustfsadmin";`
  - `rustfs-1.1.0:rustfs/src/startup_server.rs:117`：`if config.is_using_default_credentials() {`

### G-EFFD-01 [high] 真实 native 引擎的 Completion.failures 是 bytes，Python 只认 list/tuple：FAIL_SKIPPED/FAIL_CANCELLED 全部退化为 FAIL_TRANSIENT 并以 success=False 报给 vLLM（R2-11 在生产形态未修复），截止期识别与 γ 反馈同时失效

- **维度 / 类别 / 来源**：执行效率·数据面 / integration / earlier_review_residual；关联：R2-11、R2-22、I-3；R4 OR-04、OR-27
- **结论**（确认）：真实 _native 的 Completion.failures 以 Python bytes 暴露，_completion_failures 只认 list/tuple，所以生产形态下所有非 ok 键都退化为 FAIL_TRANSIENT，store 作业以 success=False 上报。补充：作业内只要有 1 个键 busy 或被跳过，整个作业就记失败，即使其余键已写成。load 侧的截止期识别同样永不成立。机制可静态确定，跳闸频率须实测。
- **影响**：每次误跳闸：EMA 被置为 4×0.05=0.2 s/MiB；模板用 ThrottledDropPolicy，2 s 半衰期下约 0.83 s 内 100% 丢弃（EMA≥3×高水位）、约 4 s 内按比例丢弃、约 6 s 后才退出压力态；期间被 vLLM 丢弃的级联写入又在请求写链上留下空洞（G-EFFD-06）。失败计数只有在出现 bytes>0 的成功 store 后才清零（backpressure.py 的 update() 对 num_bytes<=0 直接返回），跳闸后任何一次 skip 都会立即再次跳闸。
触发源是常态事件：second_hit 让多实例同时写同一热前缀（busy）；GC 宽限期内重写（tombstoned）；kvcat ≥1 s 的停顿（R4 OR-07/08）让全舰队同时跳闸；写预算边缘的整作业拒绝。指标同时失真（skipped 记成 failed，load_deadline_total 恒为 0）。机制确定，频率需实测。
- **业内做法**：vLLM 0.35.0 只对 fs/obj 层默认启用 failure_threshold，注释说明「Not applied to tiers such as p2p, whose store failures are per-request rather than tier health」（backpressure.py:239-242）。
- **修复方向**：引擎把 failures 显式导出为 list，或 Python 接受 bytes/bytearray；Completion 增加 outcome、queue_seconds、service_seconds，截止期判定改用 outcome；新增必须用真实 _native 运行的契约测试（busy/tombstoned、预算拒绝、claim 超时 → success is True 且 transfer_bytes==0；截断 → load_deadline_total+1）；模板去掉 failure_threshold，层健康交给引擎 write_breaker。
- **验证方式 / 待实测**：静态：Completion 定义、Cargo.lock、pyo3-0.23.5 的 getter 与字节集合转换源码、_completion_failures/_record_store_result、vLLM 的 _update_backpressure 与 on_store_failed。运行时一步定案：用真实 wheel 跑 tests/engine 的 busy 场景，打印 type(c.failures)（预期 bytes），再看经 get_finished_jobs() 得到的 JobResult.success（预期 False）。
- **发现者证据**：
  - `crates/kvs3-engine/src/lib.rs:3391-3392`：`#[pyo3(get)] ⏎ pub failures: Vec<u8>,`
  - `Cargo.lock:671-672`：`name = "pyo3" ⏎ version = "0.23.5"`
  - （外部）/tmp/claude-501/refsrc/scratch-review/F2/pyo3-dl/pyo3-0.23.5/guide/src/migration.md:137：This applies to `#[pyfunction]` and `#[pymethods]` return values and also fields accessed via `#[pyo3(get)]`.
  - （外部）/tmp/claude-501/refsrc/scratch-review/F2/pyo3-dl/pyo3-0.23.5/guide/src/migration.md:144-145：In their new `IntoPyObject` implementation these will now turn into `PyBytes` rather than a `PyList`.
  - `python/kvs3/vllm_tier.py:109-111`：`if isinstance(raw, (list, tuple)) and len(raw) == len(keys): ⏎ return [_norm_failure(x) for x in raw] ⏎ return [FAIL_OK if x else FAIL_TRANSIENT for x in ok]`
  - `python/kvs3/vllm_tier.py:43`：`_BAD_LAYER = (FAIL_CORRUPT, FAIL_TRANSIENT, FAIL_CONFIG)`
  - `python/kvs3/vllm_tier.py:495`：`success=not bad_layer,`
  - `crates/kvs3-engine/src/put.rs:1585-1586`：`// R2-11: busy/tombstoned is a skip, not a layer failure. ⏎ outcomes[i] = FAIL_SKIPPED;`
- **批复官复核**：逐层走通了 pyo3 0.23.5 源码：&Vec<u8> 实现 IntoPyObject，getter 选用引用版转换；经 as_slice 到 &u8 的 borrowed_sequence_into_pyobject，返回 PyBytes::new；pyo3 自带单测也断言这一结果。Python 侧没有适配层，poll() 直接返回 Completion。背压算术也复核通过：EMA 置为 0.2 后约 0.83 s 内 100% 丢弃，约 4 s 降到高水位，约 6 s 退出。0 字节的成功作业不会清零失败计数。既有单测用的是 list 型 mock，引擎测试写成 list(c.failures)，所以没有暴露。默认路径加模板阈值 3，维持 high。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:3391-3392`：`#[pyo3(get)] ⏎ pub failures: Vec<u8>,`
  - （外部）/tmp/claude-501/refsrc/scratch-review/F2/pyo3-dl/pyo3-0.23.5/guide/src/migration.md：This applies to `#[pyfunction]` and `#[pymethods]` return values and also fields accessed via `#[pyo3(get)]`.
  - `python/kvs3/vllm_tier.py:109-111`：`if isinstance(raw, (list, tuple)) and len(raw) == len(keys): ⏎ return [_norm_failure(x) for x in raw] ⏎ return [FAIL_OK if x else FAIL_TRANSIENT for x in ok]`
  - `python/kvs3/vllm_tier.py:43`：`_BAD_LAYER = (FAIL_CORRUPT, FAIL_TRANSIENT, FAIL_CONFIG)`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:712`：`detector.on_store_failed()`
  - `deploy/vllm/llama31-70b.json:25`：`"failure_threshold": 3`

### G-EFFD-02 [high] 每个 GET 作业只有一个 tokio 任务：窗口内 32 个对象的 recv 拷贝与 xxh3 全部串行在同一时刻的一个核上，单请求加载吞吐被单核上限（估 3.2–4.6 GB/s，链路的 28–40%）封顶

- **维度 / 类别 / 来源**：执行效率·数据面 / scalability / earlier_review_residual；关联：EF-3、R2-18；R4 OR-17、OR-26
- **结论**（确认）：每个 GET 作业只有一个 tokio 任务，窗口内 32 个对象的内核拷贝与 xxh3 在同一时刻只占一个核。单作业上限的合理估算区间是 3.2–7.5 GB/s（线速的 28%–65%），须实测。“4K–64K token 必然被截断”只在上限约 3.4 GB/s 时成立：4.6 GB/s 时 64K 及以上能按时完成，6 GB/s 时 32K 及以上能按时完成。
- **影响**：每个 20 MiB 对象的串行 CPU ≈ 内核拷贝 20.97 MB÷(4–6 GB/s)=3.5–5.2 ms + 流式 xxh3（SSE2）1.0–1.4 ms → 单作业 3.2–4.6 GB/s；单线程内存拷贝速率决定了它到不了 11.5 GB/s（那要求每对象 ≤1.82 ms）。
按 3.4 GB/s：128K 加载 12.6 s（线速 3.7 s，重算 14.75 s）。与模板截止期（70B，deadline=β·t_rec，β=1）组合更严重：要按时取完，单作业需要 L=4K:4.5、8K:6.0、16K:5.6、32K:5.0、64K:4.0、128K:2.9 GB/s；只有 3.4 GB/s 时，4K–64K token 的加载必然被截断并重算尾部，TTFT 为直接重算的 1.2–1.6 倍（32K：2.95 s 对 2.16 s），而准入按 b_share（单实例空闲时 11.5 GB/s）估 ETA 照样放行。速率为估算，结构性结论不依赖它。
- **业内做法**：tokio 文档（见证据）。Cai 等 SIGCOMM 2021《Understanding Host Network Stack Overheads》：单核处理一条长流约 42 Gbps，数据拷贝是接收侧最大开销。AWS CRT/Mountpoint-S3 把大对象拆成多连接并行分段，由事件循环线程组分摊。
- **修复方向**：对象级并行：每个对象（或 span）独立 tokio::spawn（JoinSet），或每作业开 K 条车道任务从共享原子游标取下标；failed 与截止期用 AtomicBool + abort_all，全部子任务 join 后才 push_completion（保持 JobResult 之后不再写槽位）；全局并发仍由 get_sem/budget 约束。验收：单个 512×20 MiB 作业 ≥10 GB/s 且 kvs3-io ≤4 核，基准进 nightly。
- **验证方式 / 待实测**：静态见证据。运行时：engine-only 基准提交 1 个 512 键作业，pidstat -t 确认只有 1 个 kvs3-io 线程接近 100% 并记录吞吐；再与 4 个 128 键作业并发对比。
- **发现者证据**：
  - `crates/kvs3-engine/src/get.rs:1454`：`let mut futs: FuturesUnordered<_> = FuturesUnordered::new();`
  - `crates/kvs3-engine/src/get.rs:1466-1467`：`futs.push(async move { ⏎ let (r, uncertain) = fetch_one(&inner2, &job2, idx).await;`
  - `crates/kvs3-engine/src/lib.rs:3313-3315`：`tokio::spawn(async move { ⏎ use futures::FutureExt; ⏎ let comp = std::panic::AssertUnwindSafe(get::run_get_job(inner2.clone(), job))`
  - `crates/kvs3-common/src/s3/http1.rs:973-974`：`let limit = (content_length - filled).min(1 << 20); ⏎ let n = read_timeout(stream, &mut dst[filled..filled + limit], timeout).await?;`
  - （不存在性）`crates/kvs3-engine/src/get.rs 与 crates/kvs3-common/src/s3/http1.rs`：grep -n 'tokio::spawn\\|JoinSet\\|spawn_blocking\\|block_in_place' crates/kvs3-engine/src/get.rs → 无输出；http1.rs 前 2240 行（非测试）同样无输出
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:898`：`tier.submit_load(job_metadata)`
  - `benches/loopback_bench.py:139`：`self.eng.submit_get(jid, [slot], [key], [4], [b""], self.row_bytes, 30.0)`
  - （外部）/tmp/claude-501/refsrc/ext-F3-tokio/tokio-1.55.0/src/macros/join.rs:26-31：By running all async expressions on the current task, the expressions are able to run **concurrently** but not in **parallel**.
- **批复官复核**：结构性结论完全可从代码复现。数值部分两份材料给出 3.2–4.6 与 4.8–7.5 GB/s，差异来自对内核拷贝速率的假设，静态分析无法裁定，因此合并为区间。即使取上限 7.5 GB/s，空闲链路上单请求仍浪费约 35% 线速，且仓库没有任何多键单作业基准，这个上限从未被测到。维持 high。与 V-EFF-2-A01 为同一问题。
- **批复官证据**：
  - `crates/kvs3-engine/src/get.rs:1466-1467`：`futs.push(async move { ⏎ let (r, uncertain) = fetch_one(&inner2, &job2, idx).await;`
  - `crates/kvs3-engine/src/lib.rs:3313-3315`：`tokio::spawn(async move { ⏎ use futures::FutureExt; ⏎ let comp = std::panic::AssertUnwindSafe(get::run_get_job(inner2.clone(), job))`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:898`：`tier.submit_load(job_metadata)`
  - `benches/loopback_bench.py:139`：`self.eng.submit_get(jid, [slot], [key], [4], [b""], self.row_bytes, 30.0)`
  - （不存在性）`crates/kvs3-engine/src/get.rs, crates/kvs3-common/src/s3/http1.rs`：对非测试行（get.rs<1532、http1.rs<2241）grep "tokio::spawn\\|JoinSet\\|spawn_blocking\\|block_in_place" → 均无输出（exit=1）
  - （外部）/tmp/claude-501/refsrc/ext-F3-tokio/tokio-1.55.0/src/macros/join.rs：able to run **concurrently** but not in **parallel**. This means all

### G-EFFD-03 [high] 读准入的带宽估计 b_share 两头失真：空闲实例恒为 link/N_active（空闲实例也计入），开始读之后又等于自己上报的 demand——大行模型在 N≥4 时冷读永不准入，EF-5 的核心症状仍在

- **维度 / 类别 / 来源**：执行效率·数据面 / efficiency / earlier_review_residual；关联：EF-5、EF-4；R4 OR-48
- **结论**（确认）：空闲实例的 b_share 恒为 link/N_active，活跃实例的 b_share 约等于自己最近的吞吐，两种情况都看不到链路空闲带宽。c=0 时最小可准入长度：70B 模板 N=2/4/8/16 为 7,808/97,856/298,048/699,520 token，32B 为 3,264/57,728/217,280/538,304，8B 在 N=8 为 56,704，dsv3 在 N=8 为 3,840。因此“冷读几乎不准入”适用于 70B/32B（N≥4）和 8B（N≥8），不适用于 MLA 小行模型。b_share 只是估计值，并不限制实际传输速率。
- **影响**：70B 模板（20 MiB/64 token，a=5.05e-5，b=4.73e-10，γ=1.2，t_fixed=0.05 s，H2D 25 GB/s，tp=8）c=0 的最小可准入长度：N_active=2→7,808 token，4→97,856，8→298,048（超过 128K，永不准入），16→699,520；16 MiB 行为 3,264 / 57,728 / 217,280 / 538,304。短前缀要被准入需要 b_share > B/(γ·a)：20 MiB 行 5.41 GB/s，16 MiB 行 4.33 GB/s。在 4–16 实例的舰队里，大行模型的冷层对绝大多数请求只写不读，与链路是否空闲无关。
活跃态：单作业吞吐 3.4 GB/s 时最小可准入长度为 67,264 token；心跳恰落在作业刚开始时 b_share=671 MB/s，随后 1 s 内的请求全部被拒。反方向也错：单实例空闲时按 11.5 GB/s 估算，而单作业实际只有约 3–4.6 GB/s（G-EFFD-02）。
- **业内做法**：工作守恒的带宽分配：未用容量应立即可被有需求方借用（如 Google BwE，SIGCOMM 2015；Linux HTB 的 borrow）。
- **修复方向**：把份额与可用带宽估计分开：kvcat 心跳返回 headroom（link 减其他实例近期实际用量）或 link/(有需求实例数+1)，空闲实例用它做准入，活跃实例用 max(grant, headroom 份额)；ETA 分母取 min(可用带宽, 本实例实测吞吐上限)；admitted=False 设有效期；更正 docs/architecture.md:17 的过期描述。
- **验证方式 / 待实测**：算术由 scratch-r4/geffd_calc.js 复算，N=4/8 的 97,856/298,048 与第一轮 EF-5 一致。运行时：8 实例只让 1 个有负载，读取 read_share_bytes_per_s 与 lookup_decisions_total{decision="admission"}；预期空闲实例 read_share=1.4375e9，70B c=0 请求全部被拒。
- **发现者证据**：
  - `crates/kvs3-engine/src/budget.rs:188-189`：`} else if read_link > 0.0 { ⏎ read_link / read_active.max(1) as f64`
  - `crates/kvs3-kvcat/src/shares.rs:91`：`let active: Vec<usize> = (0..n).filter(|&i| d[i] > 0.0 && w0[i] > 0.0).collect();`
  - `crates/kvs3-kvcat/src/state.rs:2152`：`i.ns == ns && now_ms.saturating_sub(i.last_heartbeat_ms) <= HEARTBEAT_ACTIVE_MS`
  - `crates/kvs3-kvcat/src/shares.rs:97-99`：`if total_demand <= cap { ⏎ for i in active { ⏎ out[i] = d[i];`
  - `crates/kvs3-engine/src/budget.rs:127`：`self.read_demand_bytes_per_s = batch_rate.max(self.ema);`
  - `crates/kvs3-engine/src/lib.rs:2620-2621`：`for j in &q.reads { ⏎ bytes = bytes.saturating_add(j.remaining_bytes.max(0.0) as u64);`
  - `python/kvs3/policies.py:84-85`：`q = float(self.engine.inflight_read_bytes()) ⏎ b_share = float(self.engine.b_share_bytes_per_s())`
  - `python/kvs3/policies.py:93`：`eta = (q + s_hit) / b_share + rp.t_fixed_s + s_hit / (tp * rp.h2d_bytes_per_s_per_gpu)`
- **批复官复核**：我用独立脚本重算了四个模板的最小准入长度，70B 数值与 G-EFFD 及第一轮 EF-5 一致。自举死锁也成立：被拒则不提交 load，demand 保持 0，下一次仍按 link/N 估算。kvcat 不可达时回退为 link/fleet_size（模板为 8），结果相同。这是默认模板下大行模型冷读能力基本失效，属频繁的缓存有效性损失，维持 high。
- **批复官证据**：
  - `crates/kvs3-engine/src/budget.rs:188-189`：`} else if read_link > 0.0 { ⏎ read_link / read_active.max(1) as f64`
  - `crates/kvs3-kvcat/src/state.rs:2152`：`i.ns == ns && now_ms.saturating_sub(i.last_heartbeat_ms) <= HEARTBEAT_ACTIVE_MS`
  - `crates/kvs3-kvcat/src/shares.rs:97-99`：`if total_demand <= cap { ⏎ for i in active { ⏎ out[i] = d[i];`
  - `crates/kvs3-engine/src/budget.rs:127`：`self.read_demand_bytes_per_s = batch_rate.max(self.ema);`
  - `python/kvs3/policies.py:93`：`eta = (q + s_hit) / b_share + rp.t_fixed_s + s_hit / (tp * rp.h2d_bytes_per_s_per_gpu)`
  - `python/kvs3/policies.py:66-68`：`if st.admitted is not None: ⏎ self.last_reason = st.admit_reason or ("hit" if st.admitted else "admission") ⏎ return st.admitted`

### V-EFF-2-A01 [high] 单个 GET job 的全部对象仍在同一个 tokio task 内执行，内核拷贝与 xxh3 被串行在一个核上（第一轮 EF-3 的残留）

- **维度 / 类别 / 来源**：执行效率·数据面 / efficiency / earlier_review_residual；关联：第一轮 EF-3（high）、第二轮 EF-3 状态 WORSE；OR-17；优势 1
- **结论**（确认）：与 G-EFFD-02 为同一问题，应合并。单作业上限取 3.2–7.5 GB/s 区间，须实测。segment 路径同样如此：run_get_group_task 也只是压入作业内的 FuturesUnordered。
- **影响**：估算（需实测）：每个 20 MiB 对象在 job 线程上的 CPU≈recv 拷贝 2.1-3.0 ms（按 7-10 GB/s）+流式 xxh3 0.7-1.4 ms（按 15-30 GB/s）=2.8-4.4 ms，单 job 吞吐上限≈4.8-7.5 GB/s，即 100GbE 线速 11.5 GB/s 的 41%-65%。当同时加载的实例少、该实例可用链路份额超过 5-7 GB/s 时，一条 1024 行（约 21.5 GB）的冷加载从线速下的约 1.9 s 变为 2.9-4.5 s，TTFT 多 1.0-2.6 s；读准入的 ETA 按 b_share 计算，不知道这个上限，会系统性低估大作业耗时。机群满载、每实例份额低于该上限时不受影响。RDMA 模式没有内核拷贝，不受此限（只剩事后 xxh3）。
- **业内做法**：tokio 官方文档对同任务并发的说明（join! 宏的 Runtime characteristics 一节）：同一 task 内的多个 future 只能并发不能并行，需要并行时应对每个 future 使用 tokio::spawn。AWS CRT S3 client 与 mountpoint-s3 采用多连接加线程组并行下载分片，以突破单核拷贝上限。（外部资料凭公开文档记忆引用，本次离线环境未重新抓取。）
- **修复方向**：对象级并行：run_get_job 保留窗口、失败即停与 deadline 逻辑，但每个 fetch_one（或每个 span）用 tokio::spawn/JoinSet 派发到 worker 池，job task 只做协调与结果汇总，取消用 AbortHandle；slot 的可变借用改在子任务内通过 Arc<SlotRegion> 加 slot 号获取（与现有 unsafe 契约等价）。配套：准入的吞吐估计取 min(b_share, 实测单实例可达速率)；新增“单 job 64/256 行”的引擎基准并断言多个 kvs3-io 线程同时活跃，作为线速达标门禁。
- **验证方式 / 待实测**：静态：get.rs 与 http1.rs 的非测试代码中没有 tokio::spawn/JoinSet/spawn_blocking；fetch future 经 futs.push 进入 job task；vLLM manager 每请求每步只提交一个 load job。运行时：对 RustFS 100GbE 分别提交 1 个 64 行 job 与 8 个 8 行 job（同样 64 行），比较吞吐并用 top -H 观察 kvs3-io 线程；若前者只有一个线程接近 100% 且吞吐显著低于后者，即可证实并得到实际上限。
- **发现者证据**：
  - `crates/kvs3-engine/src/get.rs:1454`：`let mut futs: FuturesUnordered<_> = FuturesUnordered::new();`
  - `crates/kvs3-engine/src/get.rs:1466`：`futs.push(async move {`
  - `crates/kvs3-engine/src/lib.rs:3315`：`let comp = std::panic::AssertUnwindSafe(get::run_get_job(inner2.clone(), job))`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:865`：`# each request's chunks are submitted as one batched job per tier.`
  - `benches/loopback_bench.py:139`：`self.eng.submit_get(jid, [slot], [key], [4], [b""], self.row_bytes, 30.0)`
  - （不存在性）`crates/kvs3-engine/src/get.rs`：命令：grep -n "tokio::spawn\\|spawn_blocking\\|block_in_place\\|JoinSet" crates/kvs3-engine/src/get.rs crates/kvs3-common/src/s3/http1.rs（仅统计非测试行：get.rs<1532、http1.rs<2241）→ 无输出。
- **批复官复核**：代码证据与 G-EFFD-02 一致。机群满载、每实例份额低于该上限时不构成瓶颈；空闲链路上的单请求 TTFT 与线速目标直接受其限制。
- **批复官证据**：
  - `crates/kvs3-engine/src/get.rs:1454`：`let mut futs: FuturesUnordered<_> = FuturesUnordered::new();`
  - `crates/kvs3-common/src/s3/http1.rs:974`：`let n = read_timeout(stream, &mut dst[filled..filled + limit], timeout).await?;`
  - `crates/kvs3-engine/src/lib.rs:3313-3315`：`tokio::spawn(async move { ⏎ use futures::FutureExt; ⏎ let comp = std::panic::AssertUnwindSafe(get::run_get_job(inner2.clone(), job))`

### V-EFF-2-A02 [high] tentative 键每次 RETRY 都清空整份 present_batch，而 vLLM 遇 RETRY 继续扫描，调度线程每个 step 付出 O(T·P) 重建且没有本地时限

- **维度 / 类别 / 来源**：执行效率·数据面 / efficiency / missed_by_r4；关联：OR-27（R4 未覆盖该路径）
- **结论**（确认）：连续 T 个 tentative 键会让调度线程在每一步重建约 T 次整前缀 present_batch，复杂度 O(T·P)。原估算的 T 偏小：70 GiB 以上显存（非 A100）的 GPU，vLLM 在线服务默认每步 8192 token，64 token/chunk 时一个作业就是 128 键；写侧 8 GiB pending 上限约束单个写者最多约 409 行。按开发方自测 343.1 µs/2048 键线性折算，T=128 时每个被延迟请求每步 22–44 ms，T=384 时 66–132 ms（P=1024–2048）。附带一个窄窗口缺陷：若 publish 恰好在请求的第一次与第二次 lookup 之间到达，陈旧的 present_batch 会使已发布的键被缓存为 MISS，此前的等待全部白费。
- **影响**：单次重建不少于约 0.17-0.34 ms（P=1024-2048；开发者自测 2048 键 343 µs，且测试时 presence 为空，生产态更高）。T 取决于写入方同时处于“已 claim 未 publish”的连续键数：活动 PUT 作业 ≤6 个×每作业 16-32 键（vLLM 默认每 step 2048 token）≈16-192。每个被延迟的请求每 step 额外消耗约 16×0.17≈2.7 ms 到 192×0.34≈65 ms 的调度线程时间；多个请求共享同一条正在被写入的新前缀时（跨实例共享前缀正是本系统的目标场景）按请求数叠加，可以把 20-40 ms 的 step 拉长数倍，拖慢该实例所有在跑请求。此外，请求的等待时长只受写入方进度约束。以上量级为估算。
- **修复方向**：① tentative 分支不要清空整份缓存：只对该键执行 st.present_batch.pop(key, None)，后续对该键走单键 maybe_present 兜底（现有代码已支持 present is None 分支），复杂度降为 O(T)；或者记录引擎 presence 的版本号，仅在版本变化时每 step 至多重建一次。② 给 RETRY 增加本地时限或次数上限，超过后按 MISS 处理并缓存，避免请求被其他实例的上传速率拖住。③ 引擎提供一次返回 present/absent/cooldown/tentative 位图的批量接口，Python 每请求每 step 一次 FFI。④ 补充“连续 N 个 tentative 键”的单测与 2048 键耗时断言。
- **验证方式 / 待实测**：静态：逐行跟踪 lookup()（vllm_tier.py:344-377）与 vLLM _maximal_prefix_lookup（scheduler.py:455-473）；确认 lookup()（320-390 行）范围内没有任何时间或次数判断（grep monotonic/deadline 的命中均在该函数之外）。运行时：两个实例先后收到同一条 64K-128K token 的新前缀，在后到的实例上用 py-spy 采样 EngineCore 线程，并统计 lookup_decisions_total{decision=tentative} 的增速与 step 时长；或用 FakeEngine 构造 P=2048、T=64 的请求直接计时一次扫描。
- **发现者证据**：
  - `python/kvs3/vllm_tier.py:371`：`st.present_batch = None`
  - `python/kvs3/vllm_tier.py:352`：`flags = packed.present_flags(self._eng, list(ordered))`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:468`：`# Don't break: keep scanning to let manager kick off`
  - `crates/kvs3-kvcat/src/state.rs:1786`：`.filter(|(k, c)| c.exp_ms > now_ms && !final_state.contains_key(*k))`
  - `tests/unit/test_vllm_tier.py:342`：`assert st.present_batch is None`
  - `dev-docs/R3_PROFILE_2026-12-23.md:35`：`| 真实 presence lookup 2048（旧逐键 wrapper → 新一次 batch+dict） | 1262.6 µs | **343.1 µs（3.67×）** |`
- **批复官复核**：我把 lookup() 与 _maximal_prefix_lookup 逐行移植成 JS 状态机仿真：P=2048、T=128 时每步稳定重建 128 次，T=384 时 384 次；publish 落在第一、二步之间时返回 0 命中。现有单测只有单键请求，看不到这两点。sync claim 是默认值，且没有任何配置能关闭 tentative。20–40 ms 的调度步会被拉长一倍以上，影响该实例所有在跑请求，窗口内吞吐损失超过 20%，故由 medium 上调为 high。该情形的出现频率取决于负载，须实测。
- **批复官证据**：
  - `python/kvs3/vllm_tier.py:371-373`：`st.present_batch = None ⏎ self._metrics.inc("lookup_decisions_total", {"decision": "tentative"}) ⏎ return LookupResult.RETRY`
  - `python/kvs3/vllm_tier.py:351-353`：`ordered = st.prefix_info(ctx, self._cfg)[0] ⏎ flags = packed.present_flags(self._eng, list(ordered)) ⏎ st.present_batch = dict(zip(ordered, flags))`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:468-470`：`# Don't break: keep scanning to let manager kick off ⏎ # async lookups (until a miss is detected). ⏎ defer_lookup = True`
  - `crates/kvs3-kvcat/src/state.rs:1786`：`.filter(|(k, c)| c.exp_ms > now_ms && !final_state.contains_key(*k))`
  - `dev-docs/R3_PROFILE_2026-12-23.md:35`：`| 真实 presence lookup 2048（旧逐键 wrapper → 新一次 batch+dict） | 1262.6 µs | **343.1 µs（3.67×）** |`

### G-EFFC-01 [high] kvcat 快照只有在“构建全程无写入”时才能提交：持续写入下 /snapshot 基本返回 503，snap-latest 停止刷新，引擎回到 410 循环

- **维度 / 类别 / 来源**：执行效率·控制面 / availability / earlier_review_residual；关联：EF-8, R2-21, OR-07, G-EFFC-03, G-EFFC-05
- **结论**（部分成立）：机制成立：快照只有在 gather 到 Fuse16::build 全程 seq 不变时才能提交，4 次失败后返回 503；snap-latest 走同一路径。触发条件需要修正：① 目录必须是 durable 的百万级；默认 temp TTL 下目录约 1.6 万对象，构建约 2-6 ms，单次调用成功率约 100%。② λ 是 publish 请求数与 GC 批次数，不是行数；模板为 offload_prompt_only=true，作业多为多行，估 1-10 次/s。按 14.34 ms/10 万键外推及其 2.5 倍计算单次调用成功率：1M 键在 λ=5 时 52-93%、λ=10 时 11-66%，属于间歇失败；3M 键在 λ=5 时 2-39%；5.5M 键在 λ=5 时不超过 7.5%；10M 键在 λ=5 时不超过 0.3%。因此「基本返回 503」适用于约 3M 键以上或 λ 不低于 25 的场景。③ 来源应为 R3 引入的回归：R2 版本的 snapshot() 在 seq 前进后仍返回已构建的快照，只是不写缓存。
- **影响**：在设计目标（1M–10M 键、16–100 实例）下，正常写入期间：① GET /snapshot 基本返回 503；② S3 上的 snap-latest 停在上一次写入空窗；③ 引擎回退到这份陈旧快照并把 control.seq 设成它的 seq，一旦落在 delta 日志之外（8000 条，λ=50/s 时约 160 s），下一次 delta 就是 410，之后每秒重复——第一轮 EF-8 的循环以新原因复现；④ 重启、滚动升级、扩容或落后的实例只能看到陈旧视图：新对象不可见（MISS 后重算，写入又被 claim 的 exists 跳过），已淘汰对象仍判 HIT 后 GET 404；⑤ kvcat 后台循环与各实例请求轮流做徒劳的 gather，长期占用约 1 核并持续分配、释放键副本。
- **业内做法**：Raft/etcd 的日志压缩：快照对应某个 index，落后的副本先装快照再回放其后的日志（Ongaro & Ousterhout, In Search of an Understandable Consensus Algorithm, §7）；RocksDB 用序列号提供时间点快照与 Checkpoint，不阻塞写入（https://github.com/facebook/rocksdb/wiki/Snapshot）；ARIES 模糊检查点在检查点期间不停写，由日志重做补齐（Mohan et al., ACM TODS 1992）；Redis RDB 通过 fork 加写时复制取一致视图（https://redis.io/docs/latest/operate/oss_and_stack/management/persistence/）。
- **修复方向**：① 取消“seq 必须相等”：记录 gather 起止 seq，把期间的 delta（日志里都有）重放到收集到的键集合上，得到 seq_end 的一致快照；② 缓存命中条件改为“快照 seq 仍在 delta 日志覆盖范围内”，引擎拿到后用 delta 追平；③ delta 日志按最近一次已持久化快照的 seq 保留，而不是固定 8000 条，保证 S3 回退快照始终可追平；④ 构建放进 spawn_blocking，并按增量大小或最小间隔限频；⑤ 增加 snapshot_build_failures_total、snapshot_age_seconds 指标与告警；⑥ 补“构建期间持续 publish”的并发测试。
- **验证方式 / 待实测**：静态：完整阅读 state.rs:1411-1571、main.rs:246-297、snapshot.rs:249-286、api.rs:100-132，引擎 lib.rs:904-916、1746-1822、2516-2600。成功率是泊松到达假设下的解析式；W 的下界来自仓库内开发者实测的线性外推，估计值另参考用 node 复刻的 peeling（1.25M 键 0.5 s、10M 键 6.3 s，JS 实现，只作量级参考）。机制确定，具体阈值取决于实测的 W 与 λ。需要运行确认：预灌 1M/3M/10M 键，以 5/10/25/50 次/s 持续 publish 10 min，统计 kvs3_kvcat_snapshot_build_seconds_count 的增量、stderr 中 “kept racing with writes” 的次数、/snapshot 的 503 比例与 snap-latest 的 seq 滞后；再重启一个引擎实例看是否进入 410 循环。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/state.rs:1435`：`if st.seq != seq {`
  - `crates/kvs3-kvcat/src/state.rs:1500`：`for _ in 0..4 {`
  - `crates/kvs3-kvcat/src/state.rs:1524`：`if current_seq != Some(seq) {`
  - `crates/kvs3-kvcat/src/state.rs:1550`：`Err(format!("snapshot build for {ns} kept racing with writes"))`
  - `crates/kvs3-kvcat/src/state.rs:485`：`self.seq += 1;`
  - `crates/kvs3-kvcat/src/state.rs:1889`：`let inserted = st.insert_present(&meta.key, meta, now_ms, now_ms);`
  - `crates/kvs3-kvcat/src/api.rs:129`：`Err(e) => json_error(503, "snapshot_failed", &e),`
  - `crates/kvs3-kvcat/src/snapshot.rs:264`：`let (body, built_seq) = state.snapshot_binary_with_seq(ns, now_ms).await?;`
- **批复官复核**：逐行复现了提交条件、503 映射、snap-latest 依赖与 410 循环。补充一点：按满写预算约 53 行/s，8000 条日志只覆盖约 151 s，短于 300 s 的全量持久化周期，所以即使 snap-latest 按时写出，约一半时间也追不上日志，S3 回退在结构上就不可靠。设计规模下快照服务不可用，维持 high。成功率是泊松到达假设下的解析值，W 由 10 万键自测外推，需要在 1M/3M/5.5M/10M 键与 1-50 次/s 下实测。测量时不要使用 snapshot_build_seconds_count，它在 1024 处封顶（见 A-EFFC-02）。与 V-EFF-1-A1 为同一问题，应合并。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/state.rs:1435-1436`：`if st.seq != seq {`
  - `crates/kvs3-kvcat/src/state.rs:1550`：`Err(format!("snapshot build for {ns} kept racing with writes"))`
  - `crates/kvs3-kvcat/src/api.rs:129`：`Err(e) => json_error(503, "snapshot_failed", &e),`
  - `crates/kvs3-kvcat/src/snapshot.rs:264`：`let (body, built_seq) = state.snapshot_binary_with_seq(ns, now_ms).await?;`
  - `crates/kvs3-engine/src/lib.rs:914`：`self.control.lock().unwrap().seq = seq;`
  - `crates/kvs3-kvcat/src/state.rs:1728`：`if !st.log.is_empty() && since < oldest.saturating_sub(1) {`

### G-EFFC-02 [high] state-latest 体积模型（实测格式）：约 136–196 B/对象、约 61 B/frontier 项，0.34–0.49M 对象或约 51 req/s×6 h 即越过 64 MiB 加载上限，kvcat 无法重启

- **维度 / 类别 / 来源**：执行效率·控制面 / scalability / r4_understated；关联：OR-08, OR-11, ZC-6, ST-2, G-EFFC-04, G-EFFC-10
- **结论**（部分成立）：体积模型成立，我的独立测量为 legacy 130.4 B/对象、segment 147.1 B、segment 加 MAC 184.5 B、frontier 64.7 B/条，对应 64 MiB 上限约 51.5 万、45.6 万、36.4 万对象，或约 104 万条 frontier（约 48 req/s 持续 6 h）。需要修正的是触发面：「模板在 hw=0.85 时预期约 498 万对象、2-3 小时即可写到阈值」不适用于默认或模板部署，因为 auto/session 对象 300 s 后过期，目录约 1.4-1.8 万、state 约 2 MB。对象路径需要 durable 配置；默认部署下可达的是 frontier 路径。
- **影响**：0.34–0.49M 个 20 MiB 对象约合 9.0–12.9 TB 物理占用，是模板容量 153.6 TB 的 5.9–8.4%，按约 1 GB/s 的写预算 2–3 小时就能写到；模板在 hw=0.85 时预期约 498 万对象，对应 state 约 0.68–0.98 GB，是上限的 10–15 倍。越线后运行中的 kvcat 一切正常，但任何一次重启都会加载失败并反复退出：claim 全部失败（默认 sync 模式下 PUT 作业整批 FAIL_SKIPPED），segmap 不可用（segment 读整作业失败）。恢复只能人工移走 state-latest：目录清零，legacy 对象靠 reconcile 逐个 HEAD 重新收编并丢失访问历史，segment 索引不可恢复且 1 h 后被孤儿清扫（OR-11）。R4 的 OR-08 把阈值估为 75–110 万对象（标注未验证）并排在 P1；实测阈值低 2–3 倍，frontier 还是一条与对象数无关的触发路径，应提到 P0。
- **业内做法**：检查点分片与增量化是通行做法：RocksDB 的 SST 按固定大小切分，Checkpoint 只做硬链接（https://github.com/facebook/rocksdb/wiki/Checkpoints）；etcd 的 Maintenance.Snapshot 以流的形式分块返回整个后端快照（https://etcd.io/docs/v3.5/dev-guide/api_reference_v3/）。
- **修复方向**：① 立即：kvcat-meta 的读取改流式（边收边解压边解析）或分片；写出前检查压缩体积，超过可加载上限时告警并保留上一份可加载版本。② frontier、claims 是可重建的软状态，不再持久化，并设数量上限。③ 状态格式改为按键前缀分片的二进制定长记录，加 manifest 与校验和，只重写脏分片。④ profile 测试改用随机 64 hex 键和链式 parent，并断言“写出的 state 能被自己加载”。⑤ 导出 state_bytes、state_load_seconds。
- **验证方式 / 待实测**：静态：http1.rs:116 与 1297-1302 的上限，snapshot.rs:1054-1177 的加载路径，main.rs:109-127 的退出路径，snapshot.rs:117-132 与 228-246 的持久化字段。体积模型来自 /tmp/claude-501/refsrc/scratch-r4/geffc/state_size.js：用 node 24 的 zlib.zstdCompressSync(level 3) 压缩合成 state。这是对格式的测量，不是对 kvcat 进程的测量，阈值误差估 ±15%。需要运行确认：向 kvcat 真实 publish 50 万个对象后触发持久化，读取 kvs3_kvcat_state_bytes_written_total 的增量，再重启 kvcat。
- **发现者证据**：
  - `crates/kvs3-common/src/s3/http1.rs:116`：`pub const MAX_RESPONSE_BODY: usize = 64 * 1024 * 1024;`
  - `crates/kvs3-common/src/s3/http1.rs:1300`：`if expected > MAX_RESPONSE_BODY {`
  - `crates/kvs3-kvcat/src/snapshot.rs:1070`：`match timed_get(state, &store, &state.cfg.kvcat_meta_bucket, &primary_key).await {`
  - `crates/kvs3-kvcat/src/main.rs:119`：`if load_err.contains("403") || attempt == 11 {`
  - `crates/kvs3-kvcat/src/snapshot.rs:122`：`frontier: HashMap<String, Frontier>,`
  - `crates/kvs3-kvcat/src/snapshot.rs:233`：`frontier: st.frontier.clone(),`
  - `crates/kvs3-kvcat/src/state.rs:21`：`pub const FRONTIER_TTL_MS: u64 = 6 * 3600 * 1000;`
  - `crates/kvs3-kvcat/src/state.rs:1978`：`let entry = st.frontier.entry(f.key.clone()).or_default();`
- **批复官复核**：脚本为 scratch-r4/approver-effc/state_size.js，独立编写，与 finder 结果相差 8% 以内；同法测开发者的顺序短键只有 8.6 B/对象，解释了问题为何没被发现。严重度维持 high：frontier 路径在默认配置下可达，对象路径在设计规模下可达，两者都让下一次重启失败。这是格式测量，不是对 kvcat 进程的测量。与 OR-08、V-EFF-1-A3 合并处理。
- **批复官证据**：
  - `crates/kvs3-common/src/s3/http1.rs:116`：`pub const MAX_RESPONSE_BODY: usize = 64 * 1024 * 1024;`
  - `crates/kvs3-kvcat/src/snapshot.rs:379`：`let compressed = encode_zstd_json(&view)?;`
  - `crates/kvs3-kvcat/src/snapshot.rs:233`：`frontier: st.frontier.clone(),`
  - `crates/kvs3-kvcat/src/state.rs:1978`：`let entry = st.frontier.entry(f.key.clone()).or_default();`
  - `crates/kvs3-kvcat/src/state.rs:21`：`pub const FRONTIER_TTL_MS: u64 = 6 * 3600 * 1000;`
  - `python/kvs3/config.py:48`：`_DEFAULT_DURABILITY_BY_CLASS = {"auto": "temp", "session": "temp", "shared": "durable"}`

### V-EFF-1-A1 [high] 快照构建要求全程无写入：持续写入下快照饥饿（/snapshot 返回 503、snap-latest 不更新），并触发引擎 presence 压缩的秒级重试风暴

- **维度 / 类别 / 来源**：执行效率·控制面 / availability / r4_understated；关联：OR-07
- **结论**（部分成立）：与 G-EFFC-01、G-EFFC-03 是同一问题，机制成立。需要修正：① 「三条路径都拿不到快照」只在约 3M 键以上或高 λ 时近似成立，1M 键、λ=5 时单次调用成功率为 52-93%。② 需要 durable 的大目录，默认配置下不会发生。③ 100 实例的无效流量上界应为约 0.5 GB/s，而不是 0.5-2.5 GB/s：每 ns 的单飞锁使请求排队，绝大多数实例会等满 5 s 超时，周期约 5 s。16 实例约 0.1-0.3 GB/s。
- **影响**：(1) kvcat 持续空转：每轮最多 4 次被放弃的 gather，并且每轮打印一条错误日志；(2) 新启动、重启或落后（410）的引擎只能拿到陈旧的 snap-latest，其 seq 多数情况下已超出 delta 日志窗口，于是陷入 410 后重载的循环，presence 长期陈旧，跨实例缓存命中下降；(3) 所有引擎的 delta overlay 无法压缩而持续增长；(4) 重试风暴：5.5M key 时 snap-latest 为 25.2MB，每个引擎每 1-5s 下载一次，16 实例约 80-400MB/s、100 实例约 0.5-2.5GB/s 的无效 S3 读流量（估算），与数据面共享 11.5GB/s 的网卡；(5) 没有任何失败指标，只能从 stderr 发现。按单次尝试成功概率 e^(-λT) 估算（T 取开发者自测外推的下界）：每秒 10 次 seq 变化时 1M key 为 24%，5.5M key 为 0.04%。
- **业内做法**：主流做法是用序列号或 MVCC 提供不阻塞写入的一致快照，并以「快照加自该序列号起的增量」同步副本：RocksDB Snapshot（github.com/facebook/rocksdb/wiki/Snapshot）、Redis 复制使用 RDB 快照加 replication backlog 做部分重同步（redis.io 文档的 Replication 章节）、etcd 使用快照加 raft 日志索引追赶。过滤器方面，Graf 与 Lemire 的 Binary Fuse Filters: Fast and Smaller Than Xor Filters（ACM JEA 2022，arXiv:2201.01174）给出 xor 需约 1.23n、binary fuse 约 1.125n 的槽位；RocksDB 采用按 SST 或分区的过滤器，只重建变更的部分。
- **修复方向**：kvcat：允许返回仍被 delta 日志覆盖的略旧快照（响应带 seq）；用分批模糊 gather 加日志回放构建一致快照，不再要求静默期；重建按落后量或时间节流并移出 async worker；增加构建失败与 503 计数、快照落后量 gauge。引擎：压缩与重载失败要指数退避（至少在失败时也更新 last_compact），S3 回退加最小间隔，并接受 seq 较旧但不早于上次基线的快照（overlay 中保留更新的 delta）。
- **验证方式 / 待实测**：静态：逐行确认缓存命中条件、gather 与构建后的 seq 检查、4 次上限、503 映射、persist_snapshot 复用同一路径，以及引擎压缩失败不更新 last_compact；仓库内没有并发写入下的快照测试。机制确定，发生频率需运行确认：在 N=1M/5.5M、2/10/50 次 publish/s 下统计 /snapshot 的 503 比例、kept racing 日志行数、snap-latest 的更新时间，以及引擎侧 presence-compaction 失败日志的速率与 S3 GET 流量。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/state.rs:1418`：`if c.seq == seq {`
  - `crates/kvs3-kvcat/src/state.rs:1435-1437`：`if st.seq != seq {`
  - `crates/kvs3-kvcat/src/state.rs:1500`：`for _ in 0..4 {`
  - `crates/kvs3-kvcat/src/state.rs:1550`：`Err(format!("snapshot build for {ns} kept racing with writes"))`
  - `crates/kvs3-kvcat/src/api.rs:129`：`Err(e) => json_error(503, "snapshot_failed", &e),`
  - `crates/kvs3-kvcat/src/snapshot.rs:264`：`let (body, built_seq) = state.snapshot_binary_with_seq(ns, now_ms).await?;`
  - `crates/kvs3-engine/src/lib.rs:181`：`pub(crate) const PRESENCE_COMPACT_MAX_AGE_S: u64 = 600;`
  - `crates/kvs3-engine/src/lib.rs:2462`：`if !should_compact_presence(delta_len, filter_keys, last_compact.elapsed()) {`
- **批复官复核**：代码事实全部复现，修正的是触发范围与流量上界。严重度与 G-EFFC-01 相同，合并后只计一次。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/state.rs:1500`：`for _ in 0..4 {`
  - `crates/kvs3-kvcat/src/snapshot.rs:425`：`if let Err(e) = persist_snapshot(state, &ns, now_ms).await {`
  - `crates/kvs3-engine/src/lib.rs:2465`：`match fetch_snapshot(inner, kvcat, s3, ns_id, true).await {`
  - `crates/kvs3-engine/src/kvcat_client.rs:11`：`pub const DEFAULT_TIMEOUT_MS: u64 = 5000;`
  - `crates/kvs3-kvcat/src/main.rs:292`：`eprintln!("snapshot build error for {ns}: {e}");`

### V-EFF-1-A3 [high] frontier 表无容量上限（每个有 miss 的请求 1 条、6h 才过期）：GC 每个 tick 在全局写锁内全表 retain，并随 state-latest 深拷贝与持久化

- **维度 / 类别 / 来源**：执行效率·控制面 / scalability / missed_by_r4；关联：OR-08, OR-16
- **结论**（确认）：成立，并应提级：在默认与模板配置下，frontier 是唯一能把 state-latest 推过 64 MiB 的路径。对象因 300 s TTL 只有约 1.6 万个，frontier 却保留 6 h 且无上限。独立测得 64.7 B/条，约 104 万条触顶，相当于全舰队约 48 req/s 持续 6 h：16 实例各 3 req/s 约 67 MB，100 实例各 0.5 req/s 约 70 MB，100 实例各 1 req/s 约 140 MB。越线后下一次重启即进入 OR-08 的重启循环。
- **影响**：条数 F 约为（每秒有 miss 的请求数）×21600：16 实例×1 请求/s 约 34.6 万条，100 实例×1 请求/s 约 216 万条（请求率为假设）。每条常驻内存约 0.35-0.44KB（80B 桶乘装载系数、80B key、128B 集合表、48B 请求 id），即约 0.12-0.15GB / 0.75-0.95GB。GC 的 retain 按 10-20ns/条估算为 3.5-7ms / 22-43ms 的全局写锁，每个 tick 一次。state-latest 中每条约 57B（合成实测），即 19.7MB / 123MB：100 实例时仅 frontier 一项就超过 64MiB 的读取上限，使 OR-08 的重启悬崖与对象数无关地提前出现；深拷贝每条 3 次分配，延长每 300s 的持锁时间。
- **业内做法**：准入频率统计的通行做法是 TinyLFU：用 Bloom doorkeeper 过滤首次出现的键，用 Count-Min Sketch 近似计数并周期衰减，每键仅需数 bit（Einziger、Friedman、Manes 的 TinyLFU: A Highly Efficient Cache Admission Policy，ACM Transactions on Storage 2017；Caffeine 与 moka 的 W-TinyLFU 实现）。
- **修复方向**：second_hit 准入只需要判断「是否第二次见到」：用有界的近似结构（Bloom doorkeeper 加 Count-Min/TinyLFU，或带容量上限的 LRU）替代精确表，内存固定在若干 MB；不要持久化（重启后重新学习即可）；过期改为按时间索引增量清理，而不是每个 tick 全表 retain；导出 frontier 条数指标并设上限。
- **验证方式 / 待实测**：静态：确认每请求一次登记、kvcat 侧建表与 6h TTL、GC 在写锁内 retain、持久化时克隆，以及没有配置上限。体积用与 serde 输出同构的合成数据经 zstd level 3 实测为 57.2B/条。真实条数需运行确认：在线上或回放流量下导出 frontier 表长度（目前没有指标），并测 gc_tick 中 retain 段的耗时与 state-latest 中 frontier 的占比。
- **发现者证据**：
  - `python/kvs3/policies.py:168`：`if st.frontier_key is None:`
  - `python/kvs3/policies.py:170`：`packed.note_frontier(self.engine, [key], st.req_id)`
  - `crates/kvs3-kvcat/src/state.rs:1978`：`let entry = st.frontier.entry(f.key.clone()).or_default();`
  - `crates/kvs3-kvcat/src/state.rs:21`：`pub const FRONTIER_TTL_MS: u64 = 6 * 3600 * 1000;`
  - `crates/kvs3-kvcat/src/gc.rs:558`：`let mut map = state.namespaces.write().unwrap();`
  - `crates/kvs3-kvcat/src/gc.rs:563-564`：`.retain(|_, f| now_ms.saturating_sub(f.last_ms) <= FRONTIER_TTL_MS);`
  - `crates/kvs3-kvcat/src/snapshot.rs:233`：`frontier: st.frontier.clone(),`
  - （不存在性）`crates/kvs3-kvcat/src/config.rs`：grep -rn 'frontier' crates/kvs3-kvcat/src/config.rs -> 无输出（exit=1）：没有任何 frontier 容量或 TTL 配置项
- **批复官复核**：finder 按「对象路径为主」评为 medium；核对默认 durability 后，主次关系反过来，这是默认部署下控制面不可用的实际触发器，因此提为 high。修复极小：不持久化并设上限，应最先做。它依赖 OR-08 的上限才有此后果，OR-08 修好后回落为 medium；与 OR-08、G-EFFC-02 合并，不重复计分。引擎侧另有相反的缺陷：frontier_counts 满 4096 条后拒收新键，使默认 second_hit 准入失效；我独立复现，代码维度已作为 G-CODE-01 报告，两侧应一起重新设计。请求率为假设，需导出 frontier 表长度确认。
- **批复官证据**：
  - `python/kvs3/vllm_tier.py:377`：`self._write.note_frontier(st, key, pos)`
  - `python/kvs3/policies.py:168`：`if st.frontier_key is None:`
  - `crates/kvs3-kvcat/src/state.rs:1978`：`let entry = st.frontier.entry(f.key.clone()).or_default();`
  - `crates/kvs3-kvcat/src/state.rs:21`：`pub const FRONTIER_TTL_MS: u64 = 6 * 3600 * 1000;`
  - `crates/kvs3-kvcat/src/snapshot.rs:233`：`frontier: st.frontier.clone(),`
  - `crates/kvs3-engine/src/config.rs:108`：`map.insert("auto".to_string(), "temp".to_string());`

### G-CODE-01 [high] 引擎 frontier_counts 硬上限 4096 且无淘汰：默认 second_hit 准入在累计 4096 个不同 frontier 键后对新前缀永久失效

- **维度 / 类别 / 来源**：代码成熟度 / correctness / earlier_review_residual；关联：ST-1（第一轮/R2 复核为 NOT_FIXED；R3 以硬上限方式整改引入本缺陷）；R4 未覆盖；与 G-CODE-02 叠加
- **结论**（确认）：成立。frontier_counts 满 4096 条后拒收新键，全仓唯一清理点是 fenced 切换；static 模式下进程生命周期内不恢复。补充：可观测性比原文更差——frontier_counts_len 不在 Python 指标定义表中，真实 vLLM 下不会导出，只剩 store_admission_total{L2,drop} 上升可见。
- **影响**：默认配置（模板 admission=second_hit、类 auto）下必现，与存储状态无关。填满时间 = 4096 / 每实例每秒带 MISS 的不同请求数：1 req/s → 68 min；5 req/s → 13.7 min；20 req/s → 3.4 min。此后该实例对所有新前缀（新对话、新文档）的冷层写入归零，只剩表中旧键的延续，直到进程重启；指标上只表现为 store_admission_total{level=L2,decision=drop} 上升与 frontier_counts_len 恒为 4096，无告警。叠加 G-CODE-02（auto 对象 300 s TTL），全舰队实例饱和后约 5 分钟冷层中 auto 类对象清空，冷层命中率趋近 0。
- **业内做法**：缓存准入的频次统计通常用带老化的定长近似结构，而不是「满即拒收」的精确表：TinyLFU 用 Count-Min Sketch 加周期性减半保持对新键的可见性（Einziger, Friedman, Manes, "TinyLFU: A Highly Efficient Cache Admission Policy", ACM TOS 2017；Caffeine 文档 https://github.com/ben-manes/caffeine/wiki/Efficiency）。
- **修复方向**：把 frontier_counts 改为有界 LRU（或与 kvcat FRONTIER_TTL 对齐的 TTL + 淘汰最久未更新项），满时淘汰旧键而不是拒收新键；或取消本地全量表，只缓存近 N 秒本实例上报键的计数。增加淘汰计数指标；单测：写满 4096 后第 4097 个键上报计数 2 必须可被 frontier_count 读到；e2e：长跑 >4096 个不同前缀后 second_hit 仍能准入。
- **验证方式 / 待实测**：静态：逐行读 lib.rs enqueue_frontier_count/frontier_count/report_loop、policies.py note_frontier/plan/_l2_allowed，并用 grep 确认 frontier_counts 无 remove/retain（仅 lib.rs:2175 clear）。运行期确认：单测先写入 4096 个键再 enqueue_frontier_count(new,2)，断言 frontier_count(new)==2（当前应失败）；真实或 mock vLLM 上先发 4100 个互不相同的长 prompt，再把一个新 prompt 连发 3 次，观察 stats frontier_counts_len=4096、该 prompt 的 store_admission_total{L2,drop} 持续增长且无 PUT。
- **发现者证据**：
  - `crates/kvs3-engine/src/lib.rs:147`：`pub(crate) const FRONTIER_COUNTS_CAP: usize = 4096;`
  - `crates/kvs3-engine/src/lib.rs:1271-1274`：`if ctrl.frontier_counts.contains_key(&key) ⏎ || ctrl.frontier_counts.len() < FRONTIER_COUNTS_CAP`
  - `crates/kvs3-engine/src/lib.rs:2175`：`ctrl.frontier_counts.clear();`
  - `crates/kvs3-engine/src/lib.rs:4203`：`fn frontier_count(&self, key: &[u8]) -> u32 {`
  - `crates/kvs3-engine/src/lib.rs:2871-2872`：`for c in resp.frontier_counts { ⏎ inner.enqueue_frontier_count(c.key, c.count);`
  - `python/kvs3/policies.py:200`：`st.frontier_admitted = self.engine.frontier_count(st.frontier_key) >= 2`
  - `python/kvs3/policies.py:276-277`：`if st.frontier_key is None: ⏎ return False`
  - `python/kvs3/policies.py:281`：`return st.frontier_admitted`
- **批复官复核**：逐行走通：每个有 MISS 的请求登记一个 frontier 键 → 1 Hz 上报 → kvcat 回传计数 → 入表；对话每推进一轮 frontier 键就换新，4096 个不同键后任何新键的计数恒为 0，_l2_allowed 对 auto 类返回 False。1/5/20 req/s 时约 68/13.7/3.4 分钟饱和。默认与模板配置必现，冷层从此只减不增，属于频繁且全局的缓存有效性损失，high。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:1272`：`|| ctrl.frontier_counts.len() < FRONTIER_COUNTS_CAP`
  - `crates/kvs3-engine/src/lib.rs:2175`：`ctrl.frontier_counts.clear();`
  - `crates/kvs3-engine/src/lib.rs:2872`：`inner.enqueue_frontier_count(c.key, c.count);`
  - `python/kvs3/policies.py:200`：`st.frontier_admitted = self.engine.frontier_count(st.frontier_key) >= 2`
  - `python/kvs3/config.py:217`：`admission: str = "second_hit"`
  - `crates/kvs3-engine/src/lib.rs:5833`：`inner.enqueue_frontier_count(format!("k{i}"), 1);`

### G-CODE-02 [high] 默认 durability 映射把 auto/session 写成 temp，kvcat 按 t_store 300 s 过期且访问不续期：默认部署的冷层只是 5 分钟缓存

- **维度 / 类别 / 来源**：代码成熟度 / correctness / missed_by_r4；关联：OR-22（仅提到重启后 TTL 重新起算）、OR-38（temp_bucket 握手）；R4 未评估默认映射与 TTL 语义本身
- **结论**（确认）：成立。默认 auto/session→temp，kvcat 按 t_store 300 s 过期，访问与 claim 都不续期；未配置 temp_bucket 时同样从主桶删除。与 V-CODE-1-A01 为同一问题，应合并。
- **影响**：默认/模板部署即触发。稳态存量上限 ≈ 舰队写入速率 × 305 s：按 kvcat 默认 W_avg=20×7.68e12×0.7/(1.25×86400)=0.9956 GB/s 计约 304 GB，仅为 20×7.68 TB=153.6 TB 的 0.20%（hw=0.85 的水位永远到不了，按 LRU 的淘汰路径实际不工作）；超过 5 分钟未被重写的前缀命中率为 0。持续被使用的热前缀每 ~305 s 被删除并重算、重写一次：86400/305≈283 次/天，100 GB 的热集合即 28.3 TB/天，占 86.0 TB/天写预算的 33%；每次过期后首个请求要重算前缀（按模板 prefill_cost，32K token ≈ 5.05e-5×32768+4.73e-10×32768² ≈ 2.16 s）。链上最早写入的祖先最先过期，后写的子块实际可用寿命更短。
- **业内做法**：通用缓存把「写后过期」与「访问后过期」区分为两种策略，热数据保活用后者：Caffeine expireAfterAccess（自最近一次读/写起计时）对比 expireAfterWrite（https://github.com/ben-manes/caffeine/wiki/Eviction#time-based）；Redis 以 maxmemory-policy（如 allkeys-lru）按空间压力而非固定寿命淘汰（https://redis.io/docs/latest/develop/reference/eviction/）。
- **修复方向**：默认映射改为全 durable（temp 只在显式配置 temp_bucket 且运维确认后启用）；temp 过期改为按最近访问滑动（以 t_access 或 max(t_store,t_access) 建索引），默认值提到小时级并可按类配置；容量低于 lw 时不做 TTL 淘汰，或把 TTL 仅作为 LRU 排序权重；保证 durability 闭包（durable 子块发布时提升祖先链，或 L3 拒绝 durable 挂 temp 父）；lint/启动日志对「默认映射含 temp 且 temp_ttl_s<3600」告警；e2e：写入后超过 temp_ttl_s 仍被访问的对象不得被删除。
- **验证方式 / 待实测**：静态：两侧默认值、publish→insert_present→temp_index、gc_tick 过期分支、report() 只改 t_access 均逐行核对；grep 确认 deploy/ 下无 temp_ttl_s/durability_by_class 覆盖、访问路径不写 t_store。运行期：默认配置写入一个 auto 前缀并每 30 s 命中一次，观察 kvs3_kvcat_objects 在约 300 s 后归零、gc_purged_total 增长、引擎 lookup 由 hit 变 miss。
- **发现者证据**：
  - `python/kvs3/config.py:48`：`_DEFAULT_DURABILITY_BY_CLASS = {"auto": "temp", "session": "temp", "shared": "durable"}`
  - `crates/kvs3-engine/src/config.rs:108-109`：`map.insert("auto".to_string(), "temp".to_string()); ⏎ map.insert("session".to_string(), "temp".to_string());`
  - `python/kvs3/request_state.py:16`：`return {"cls": "auto", "tenant": None, "persist": False}`
  - `crates/kvs3-engine/src/put.rs:838`：`.durability_for_class(meta.class.as_str())`
  - `crates/kvs3-kvcat/src/config.rs:24-25`：`fn d_temp_ttl_s() -> u64 { ⏎ 300`
  - `crates/kvs3-kvcat/src/state.rs:919`：`self.temp_index_add(key, new_obj.t_store);`
  - `crates/kvs3-kvcat/src/gc.rs:466`：`let cutoff = now_ms.saturating_sub(temp_ttl_ms);`
  - `crates/kvs3-kvcat/src/gc.rs:474-475`：`if t_store > cutoff { ⏎ break;`
- **批复官复核**：两侧默认值、publish→temp_index、gc_tick 过期分支、report 不改 t_store 逐行确认。按默认 W_avg 0.9956 GB/s 计稳态存量上限约 304 GB，占 153.6 TB 的 0.2%，水位与叶优先 LRU 实际不会生效；热前缀每约 305 s 被删一次、重算重写一次。它是文档化的默认值，但让冷层在默认部署下失去跨分钟复用的价值，high。
- **批复官证据**：
  - `python/kvs3/config.py:48`：`_DEFAULT_DURABILITY_BY_CLASS = {"auto": "temp", "session": "temp", "shared": "durable"}`
  - `crates/kvs3-engine/src/config.rs:108`：`map.insert("auto".to_string(), "temp".to_string());`
  - `crates/kvs3-kvcat/src/gc.rs:474`：`if t_store > cutoff {`
  - `crates/kvs3-kvcat/src/state.rs:1927`：`o.t_access = now_ms;`
  - `crates/kvs3-kvcat/src/gc.rs:2699`：`async fn temp_ttl_without_temp_bucket_deletes_from_main_bucket() {`
  - `dev-docs/vLLM-KV-FINAL_PLAN.md:1014`：`不以小时级 TTL（FIFO）作主淘汰`

### G-CODE-03 [high] tentative claim 让其他实例的请求返回 RETRY：无上界、无 TTFT 判断、按整个 PUT 作业粒度发布，持有者崩溃时相关请求最长停滞 60 s

- **维度 / 类别 / 来源**：代码成熟度 / availability / missed_by_r4；关联：R2-08（claim 未释放的后果被 tentative 放大）；OR-27 仅提到 lookup_probe 的重复探测开销
- **结论**（确认）：成立。跟随者遇到其他实例的在途 claim 时返回 RETRY，没有等待上限也不与重算时间比较；上界由持有方作业（≤20 s）或 claim TTL（≥60 s）决定。补充：每次 RETRY 还会清空整前缀的存在性批次，下一键重新整批查询，调度线程每步付出 O(T·P)（效率维度已单列）。
- **影响**：默认配置生效（claim_mode=sync、引擎提供 lookup_probe）。正常路径下跟随者的额外等待 = 持有者作业剩余时长（≤20 s）+ delta 轮询（≤1 s）+ publish RTT，而同样的前缀直接重算约 2.2 s/32K token；异常路径（持有者 OOM/重启/网络分区、release 丢失）下，共享热前缀的请求在其余全部实例上 TTFT 停滞最长 60 s。N=16–100 的舰队中任一实例重启都会波及所有正在访问其在途前缀的请求；RETRY 之后的可命中 chunk 仍被提升加载，占用读预算与主层槽位。可观测性只有 lookup_decisions_total{decision=tentative} 计数，没有等待时长。
- **业内做法**：请求合并（collapsed forwarding）在主流实现中都带等待上限：nginx proxy_cache_lock_timeout 默认 5s，超时后请求直接回源不再等待，proxy_cache_lock_age 限制持锁者占用时间（http://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_cache_lock_timeout）；分布式租约以短 TTL + keep-alive 续约判活（etcd lease，https://etcd.io/docs/v3.5/learning/api/#lease-api）。
- **修复方向**：把 tentative 等待变成有上界、按收益决策：每请求最多等待 min(预计剩余上传时间, γ·t_rec, 固定上限如 200–500 ms)，超时按 MISS 处理并记录等待直方图；claim 改为短租约（如 5 s）由持有者在上传期间续约，kvcat 结合实例心跳判活，心跳过期立即撤销其 claim；发布粒度改为每对象/每段完成即 publish；tentative 携带 owner 与进度；kvcat 不可达超过 2 个轮询周期时清空本地 tentative。
- **验证方式 / 待实测**：静态：kvcat state.rs delta() 的 tentative 生成、presence.rs is_tentative_key、vllm_tier.py lookup 两处 RETRY、vLLM scheduler.py 对 RETRY 的 defer 语义与无超时、put.rs 的 claim TTL 与作业末尾 publish 均逐行确认；grep 确认 Python 侧无重试计数/时限。运行期：两实例 A/B，A 取得 claim 后用 mocks3 故障注入让 PUT 挂起并 kill -9；B 立即请求相同前缀，测量 B 的 TTFT 与 lookup_decisions_total{tentative}，预期约 60 s 后才开始 prefill。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/state.rs:1786`：`.filter(|(k, c)| c.exp_ms > now_ms && !final_state.contains_key(*k))`
  - `crates/kvs3-engine/src/lib.rs:2510-2511`：`p.set_tentative_kids( ⏎ d.tentative.iter().map(|t| (t.key.as_str(), t.ttl_ms)),`
  - `crates/kvs3-engine/src/presence.rs:521`：`self.tentative.get(key).is_some_and(|exp| *exp > now_ms)`
  - `python/kvs3/vllm_tier.py:370`：`if not d and probe is not None and int(probe(key)) & 8:`
  - `python/kvs3/vllm_tier.py:373`：`return LookupResult.RETRY`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:467`：`case LookupResult.RETRY:`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:473`：`return hit_count if not defer_lookup else None`
  - `vllm-0.35.0:vllm/v1/core/sched/scheduler.py:1200-1204`：`if ext_tokens is None:`
- **批复官复核**：默认配置生效。正常路径下跟随者最长多等 20 s，而同样前缀直接重算约 2.2 s/32K token；持有实例被 OOM 或 SIGKILL 时最长停滞 60 s，且 kvcat 不用心跳判活。对应量表中的“秒级停滞”，high。实际频率取决于同前缀跨实例并发到达率，需要用两实例加 kill -9 的实验测 TTFT。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/state.rs:1786`：`.filter(|(k, c)| c.exp_ms > now_ms && !final_state.contains_key(*k))`
  - `python/kvs3/vllm_tier.py:373`：`return LookupResult.RETRY`
  - `python/kvs3/vllm_tier.py:371`：`st.present_batch = None`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:467`：`case LookupResult.RETRY:`
  - `vllm-0.35.0:vllm/v1/core/sched/scheduler.py:1200`：`if ext_tokens is None:`
  - `crates/kvs3-engine/src/put.rs:1224`：`let claim_ttl_s = CLAIM_TTL_S.max(inner.cfg.io.put_timeout_ms / 1000 + 10);`

### G-CODE-04 [high] fenced 权重栅栏仍可被绕过：切换条件是「观察到新 epoch 之后发生过任意一次 drain」，进程启动不校验权重版本，weights_version_file 未被强制且其路径被算入 ns_id

- **维度 / 类别 / 来源**：代码成熟度 / correctness / earlier_review_residual；关联：R2-28（PARTIALLY_FIXED）、R2-01/C-3（重启实例按 epoch 重算 ns）；R4 未覆盖
- **结论**（确认）：成立，限 weights_epoch=fenced（模板为 static，lint 要求 --allow-fenced）。(1) 未配置版本文件时，观察到新 epoch 之后的任意一次 drain 即可切换；(2) initial_init 直接采用当前 epoch，不校验本地权重；(3) 文档称版本文件必填，解析与 lint 都不检查；(4) 版本文件路径进入 ns_id。同一机制的反面见 A-CODE-02：与换权重无关的 drain 会让实例在同一 epoch 内一直保持 fenced。
- **影响**：仅影响 weights_epoch=fenced 部署（模板为 static）。后果是跨权重读写 KV：推理输出被静默污染且无任何校验信号（读校验只含 ns/key/xxh3/parent/MAC，不含权重标识），污染对象留在新 ns 中被全舰队命中，直到下一次 bump。触发面：滚动更新期间任何一次与换权重无关的 sleep/reset，或任何一次以重启方式进行的更新、回滚、崩溃重启。路径不一致导致的 ns 分裂表现为跨实例命中为 0、写入与容量翻倍。
- **业内做法**：fencing token 必须由被保护资源在每次读写时校验，而不是由持有方自证（Kleppmann, "How to do distributed locking", https://martin.kleppmann.com/2016/02/08/how-to-do-distributed-locking.html：存储服务拒绝携带旧 token 的写入）；对应到这里是数据对象/目录项携带并校验权重版本。
- **修复方向**：把「权重已就绪」从隐式 drain 改为显式声明：fenced 模式强制要求 weights_version_file 或 Engine.set_weights_version()（TierConfig.parse 拒绝缺失），initial_init 与 attempt_switch 都校验本地版本与目标 epoch 绑定的版本一致，不一致保持 fenced；ns 字段使用权重指纹/版本而非 kvcat 计数器，或在对象头/segmap 中写入 kv-weights 并在 GET 校验；把 weights_version_file 路径移出 ns fields；补测试：bump 后对未换权重实例调用 drain_jobs 断言保持 fenced；fenced 实例以旧版本文件重启断言不 ready。
- **验证方式 / 待实测**：静态：lib.rs fence()/can_switch_to_target/heartbeat_loop/initial_init 全文、vllm_tier.py drain_jobs、lint.py、namespace.py、ns.rs 逐行核对；grep 确认 weights_version 仅在心跳路径被读取、lint.py 无该字段。运行期：fenced + 无版本文件，两实例；bump 后对实例 Y 只调用 drain_jobs（不换权重），2 s 后比较 current_ns_id 与 stats fenced，预期 Y 已切换并解除栅栏；另测以旧版本文件重启实例是否直接 ready。
- **发现者证据**：
  - `crates/kvs3-engine/src/lib.rs:4270`：`c.drained_for = Some((c.observed_epoch, c.observed_generation.clone()));`
  - `crates/kvs3-engine/src/lib.rs:2697`：`ctrl.observed_epoch = r.epoch;`
  - `crates/kvs3-engine/src/lib.rs:3200`：`*e == target_epoch && (g.is_empty() || target_gen.is_empty() || g == target_gen)`
  - `crates/kvs3-engine/src/lib.rs:1904-1905`：`// Test/heuristic mode without a version file: drain observation is the ⏎ // confirmation.`
  - `python/kvs3/vllm_tier.py:691-692`：`if self._cfg.namespace.weights_epoch == "fenced": ⏎ self._eng.fence()`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1296`：`Called during sleep, weight update, or resume. Each secondary tier`
  - `crates/kvs3-engine/src/lib.rs:2081`：`let new_id = new_ns.recompute_for_epoch_gen(epoch, &generation);`
  - `crates/kvs3-engine/src/lib.rs:2105-2106`：`let keep_fence = ctrl.drain_counter != start_drain || ctrl.drained_for.is_some(); ⏎ ctrl.fenced = keep_fence;`
- **批复官复核**：代码路径逐行复现。后果是跨权重读写 KV，读校验不含权重标识，输出被静默污染且污染对象留在新 ns。因为仅限非默认且被 lint 标注为受限的模式，不定 critical；high 合适。原地换权重（RL 类负载）是主要受影响场景，靠重启换权重的部署应同时更换 model_fp。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:4270`：`c.drained_for = Some((c.observed_epoch, c.observed_generation.clone()));`
  - `crates/kvs3-engine/src/lib.rs:3200`：`*e == target_epoch && (g.is_empty() || target_gen.is_empty() || g == target_gen)`
  - `crates/kvs3-engine/src/lib.rs:2081`：`let new_id = new_ns.recompute_for_epoch_gen(epoch, &generation);`
  - `python/kvs3/namespace.py:93`：`fields["weights_version_file"] = cfg.namespace.weights_version_file`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1296`：`Called during sleep, weight update, or resume. Each secondary tier`
  - （不存在性）`python/kvs3/tools/lint.py`：命令：grep -n "weights_version" python/kvs3/tools/lint.py → 无输出（exit 1）；python/kvs3/config.py:493-496 只校验类型，没有 fenced 必填检查

### G-CODE-07 [high] OR-20 被低估：segment chunk 的 absent/corrupt 上报实际未经复核，单个读实例的 MAC 密钥/temp_bucket 偏差或本机数据损坏即可批量墓碑并删除健康段

- **维度 / 类别 / 来源**：代码成熟度 / safety / r4_understated；关联：OR-20（R4 定为 medium）、OR-37、OR-38；第一轮 C-1/C-2 在 segment 路径上的回归
- **结论**（确认）：成立，与 OR-20 同一根因，按 high 合并处理。四类上报（段 404、行长不符、seg_xxh3、seg_mac）对 segment 行全部被无条件确认。
- **影响**：前提：启用 segment。一个配置偏差或硬件故障的读实例即可删除它读到的全部 segment 缓存：复核每秒 64 条 ≈ 3840 chunk/min ≈ 75 GiB/min（20 MiB 行）被墓碑，durable 60 s、temp 5 s 后物理删除、不可恢复。这是第一轮 C-1/C-2（单实例误报清空全舰队热数据）在 segment 路径上的回归，按「可在可预期运维操作下造成数据丢失」应定为 high。
- **业内做法**：HDFS 中客户端上报的校验和错误只把该副本标记为损坏并从其他完好副本读取/重建，不会因单个读者的报告删除最后一份数据（Apache Hadoop HDFS Architecture「Data Integrity」，https://hadoop.apache.org/docs/stable/hadoop-project-dist/hadoop-hdfs/HdfsDesign.html#Data_Integrity）。
- **修复方向**：PendingVerify 携带 seg/seg_off/len/xxh3，segment 用 Range GET 读取该行并在 kvcat 侧重算 xxh3 后才确认；MAC 类失败不作为删除依据（kvcat 无密钥），改为要求 ≥2 个不同实例独立上报且 kvcat 侧复核失败；对单实例的 corrupt/absent 上报速率设阈值，超限则隔离该实例上报并告警；把固化错误语义的现有单测改为「段存在时必须 rejected」。
- **验证方式 / 待实测**：静态：get.rs fetch_segment_span 的各处 mark_absent_raw_key、gc.rs verify_pending_tombstones/verify_one 的键构造与 404 分支、批量参数逐行确认。运行期：mocks3 + 两个引擎，B 配置不同的 mac_key_file 后读取 A 写入的 segment 前缀，观察 kvcat verify_confirmed_total、tombstones 增长与 seg 对象被删除；legacy 对照组应为 verify_rejected_total 增长。
- **发现者证据**：
  - `crates/kvs3-engine/src/get.rs:1051`：`inner.mark_absent_raw_key(key, "seg_mac", true);`
  - `crates/kvs3-engine/src/get.rs:1036`：`inner.mark_absent_raw_key(key, "seg_xxh3", true);`
  - `crates/kvs3-engine/src/get.rs:1088`：`inner.mark_absent_raw_key(job.key(row.idx), "404", false);`
  - `crates/kvs3-engine/src/get.rs:964`：`let bucket = if first_row.durability == "temp" {`
  - `crates/kvs3-kvcat/src/gc.rs:202`：`let obj_key = object_key_for_kid(&item.ns, &item.key);`
  - `crates/kvs3-kvcat/src/gc.rs:129-130`：`if h.status == 404 { ⏎ return Some(true);`
  - `crates/kvs3-kvcat/src/gc.rs:237`：`.map(|st| st.tombstone(&item.key, now_ms))`
  - `crates/kvs3-kvcat/src/gc.rs:181`：`const BATCH: usize = 64;`
- **批复官复核**：与 OR-20 的独立复现一致。64 行/s × 20 MiB ≈ 75 GiB/min，durable 60 s、temp 5 s 后物理删除。默认关闭所以不是 critical，启用后单实例偏差即可触发，high。
- **批复官证据**：
  - `crates/kvs3-engine/src/get.rs:1036`：`inner.mark_absent_raw_key(key, "seg_xxh3", true);`
  - `crates/kvs3-engine/src/get.rs:1088`：`inner.mark_absent_raw_key(job.key(row.idx), "404", false);`
  - `crates/kvs3-engine/src/get.rs:964`：`let bucket = if first_row.durability == "temp" {`
  - `crates/kvs3-kvcat/src/gc.rs:202`：`let obj_key = object_key_for_kid(&item.ns, &item.key);`
  - `crates/kvs3-kvcat/src/gc.rs:181`：`const BATCH: usize = 64;`

### V-CODE-1-A01 [high] 默认配置下 auto/session 类 KV 写入 300 s 后即被 kvcat 按 t_store 过期删除，与访问热度无关，且从链头开始过期

- **维度 / 类别 / 来源**：代码成熟度 / efficiency / missed_by_r4；关联：OR-22
- **结论**（确认）：核心成立（与 G-CODE-02 合并）。量化更正：“按 125 MB/s 上传需 154.6 s、完整可用 145.4 s”与机制不符——写令牌桶只决定放行或丢弃，不限速；容量 4 GiB 加等量透支，一次突发最多放行约 8 GiB（约 455 个 18 MiB 行），超出部分被 skip 而不是排队慢传。因此长前缀的问题首先是写不全，其次才是链头先过期。
- **影响**：静态推算，需实测确认。一条 128K token 前缀按 1024 行 × 18 MiB = 19.33 GB，按模板的 static_rate_bytes_s 125 MB/s 上传需 154.6 s；首块在 300 s 过期，完整可用时间只有 145.4 s，占 48%。2048 行的前缀上传需 309 s，首块在上传完成前已过期，永远凑不齐。维持一条 1024 行的热前缀需要每约 305 s 重写一遍，折合 63 MB/s，占单实例写预算的 51%。全舰队可驻留的数据量不超过写入速率 × 300 s，按 kvcat 默认 w_avg ≈ 995.6 MB/s 约 299 GB，占 20 × 7.68 TB 裸容量的 0.19%，水位与叶优先 LRU 实际不会生效。每次过期还带来一次完整的冷未命中重算。未配置 temp_bucket 时，这些对象仍按主桶的 EC 与 file-sync 成本写入。
- **业内做法**：vLLM 0.35.0 的主层按容量做 ARC/LRU 淘汰，TTL 只用于保留租约（vllm/v1/kv_offload/cpu/policies/arc.py、cpu/retention.py）；本项目自己的设计文档明确否决以 TTL(FIFO) 作主淘汰，并规定叶优先（dev-docs/vLLM-KV-FINAL_PLAN.md:1014、665）。
- **修复方向**：(1) 默认把 auto 映射回 durable，temp 只用于显式声明的一次性数据（如 session 解码块）；或者把 temp 的过期改为空闲 TTL（按 max(t_store, t_access) 计）并把默认值放大到小时级。(2) 过期必须沿用叶优先：有 Present 子块的父块不得先过期，或者整条链同批过期。(3) 命中次数达到阈值，或 shared 类请求命中 temp 条目时，提升为 durable。(4) 模板与配置工具显式写出 durability_by_class、temp_ttl_s、temp_bucket，并加契约测试，断言模板的有效保留时间不低于目标复用周期。(5) 指标：按类别的 TTL 过期数、过期后重写的字节数、对象从写入到首次复用的时间分布，用于标定。
- **验证方式 / 待实测**：静态核对了默认映射在 Python 与引擎两侧的定义、class 到 durability 的解析与上报、kvcat 的默认 TTL 与过期循环、access 路径不触碰 t_store、模板没有覆盖项。影响数字为推算；需要在模板配置下跑带重复前缀的负载，观测 kvcat 的 tombstoned 与 purged 速率、put_temp_objects、同一前缀的重写次数，以及复用间隔超过 5 分钟时的命中率。
- **发现者证据**：
  - `python/kvs3/config.py:44-48`：`_DEFAULT_DURABILITY_BY_CLASS = {"auto": "temp", "session": "temp", "shared": "durable"}`
  - `crates/kvs3-engine/src/config.rs:104-112`：`map.insert("auto".to_string(), "temp".to_string());`
  - `python/kvs3/request_state.py:12-29`：`return {"cls": "auto", "tenant": None, "persist": False}`
  - `crates/kvs3-engine/src/put.rs:833-840`：`.durability_for_class(meta.class.as_str())`
  - `crates/kvs3-kvcat/src/config.rs:21-29`：`fn d_temp_ttl_s() -> u64 {`
  - `crates/kvs3-kvcat/src/gc.rs:464-493`：`if t_store > cutoff {`
  - `crates/kvs3-kvcat/src/gc.rs:464-493`：`match st.apply_tombstone(&key, now_ms) {`
  - `crates/kvs3-kvcat/src/state.rs:1915-1956`：`o.t_access = now_ms;`
- **批复官复核**：过期语义与默认映射已独立复现，TTL 先删链头使后续仍在桶里的块不可达也成立。限速模型有误但不影响结论，high。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/gc.rs:471`：`let Some((t_store, key)) = st.temp_index.first().cloned() else {`
  - `crates/kvs3-engine/src/budget.rs:234`：`if self.write_tokens - b >= -self.write_overdraft {`
  - `crates/kvs3-engine/src/put.rs:1282`：`if !inner.try_take_write_bytes(job_bytes) {`
  - `crates/kvs3-kvcat/src/config.rs:24`：`fn d_temp_ttl_s() -> u64 {`

### V-CODE-1-A02 [high] 启用 segment 读后，引擎完全信任 kvcat 返回的 seg/seg_off/xxh3，空 mac 跳过校验：持 data token 即可把任意 key 的读取替换成桶内其它数据

- **维度 / 类别 / 来源**：代码成熟度 / security / r4_understated；关联：OR-02、OR-37、OR-11、OR-33
- **结论**（确认）：成立，前提是启用 segment 读。未配置 MAC 时任何持 token 者可把任意 key 的读取重定向到桶内其它字节；配置 MAC 时靠 mac 留空同样成立（OR-37）。与 OR-02、OR-37 同批修复。
- **影响**：默认配置（segment 关闭）不受影响。启用 segment 后，问题从可删除缓存升级为可让其它实例加载错误的 KV：输出被错误的上下文条件化且没有任何报错，多租户下还可能把他人前缀的内容带进生成结果。所需能力只是 data token（全体实例共享，经明文 HTTP 传输），不需要 S3 写权限或 MAC 密钥。
- **业内做法**：同仓库的 legacy 读路径就是对照：对象自描述，配置密钥后 MAC 强制（crates/kvs3-engine/src/verify.rs:61-88）。
- **修复方向**：(1) MAC 同时绑定 ns、key、xxh3、seg 与 seg_off；配置了 mac_key 时空 mac 按损坏处理，与 legacy 对齐。(2) 引擎拒绝不以 seg/{本 ns}/ 开头、偏移未对齐或越界的 segmap 条目，并计数告警。(3) kvcat 落实 OR-02 的强类型校验与 xxh3 不可覆盖。(4) segment 自描述：在段尾写入逐行的 key、偏移、xxh3 索引并由写方 MAC，读方以段内索引而不是目录为准，同时解决 OR-11 的不可对账问题。(5) 增加端到端测试：篡改目录后读取必须失败，而不是返回数据。
- **验证方式 / 待实测**：静态走读了 run_get_job_segment 到 fetch_segment_span 的全部校验点，以及 kvcat 的 publish 与 segmap；没有运行。需要在启用 segment 的环境用 data token 发布伪造条目，确认另一实例读取 K 时返回成功且槽位内容等于另一行。
- **发现者证据**：
  - `crates/kvs3-engine/src/get.rs:1179-1188`：`if e.seg.is_empty() || !requested.contains(e.key.as_str()) {`
  - `crates/kvs3-engine/src/get.rs:1254-1265`：`entry.seg.clone(),`
  - `crates/kvs3-engine/src/get.rs:1024-1039`：`if !digest.eq_ignore_ascii_case(&row.xxh3) {`
  - `crates/kvs3-engine/src/get.rs:1040-1048`：`if !row.mac.is_empty() {`
  - `crates/kvs3-kvcat/src/state.rs:1807-1828`：`seg: o.seg.clone(),`
  - `crates/kvs3-kvcat/src/state.rs:866-892`：`self.objs.insert(key.to_string(), new_obj.clone());`
  - `crates/kvs3-kvcat/src/api.rs:64-82`：`check_token(st.state.cfg.auth_token.as_deref(), headers)`
  - `crates/kvs3-engine/src/get.rs:751-753`：`inner.cfg.io.segment_max_chunks >= 2 && inner.cfg.rdma.resolved_mode == TransportMode::Http`
- **批复官复核**：读端的全部校验（长度、xxh3、可选 MAC）的期望值都来自 kvcat 响应，对象本身不自描述，legacy 路径的 ns/key/parent 头校验在 segment 路径上没有对应物。后果是静默加载错误 KV；默认关闭，high。
- **批复官证据**：
  - `crates/kvs3-engine/src/get.rs:1182`：`if e.seg.is_empty() || !requested.contains(e.key.as_str()) {`
  - `crates/kvs3-engine/src/get.rs:1034`：`if !digest.eq_ignore_ascii_case(&row.xxh3) {`
  - `crates/kvs3-kvcat/src/state.rs:1818`：`seg: o.seg.clone(),`
  - `crates/kvs3-kvcat/src/api.rs:81`：`check_token(st.state.cfg.auth_token.as_deref(), headers)`
  - （不存在性）`crates/kvs3-engine/src/`：命令：grep -n "seg_prefix\\|parse_segment_object_key" crates/kvs3-engine/src/get.rs crates/kvs3-engine/src/kvcat_client.rs → 无输出（exit 1）

### G-ARCH-02 [high] 默认把 auto/session 映射为 temp，kvcat 按写入时间 300 s 过期：模板部署的冷层对默认类只是 5 分钟缓存，访问不续期，容量基本闲置

- **维度 / 类别 / 来源**：架构成熟度 / availability / new_in_r3；关联：OR-22, OR-38, OR-08
- **结论**（确认）：按模板部署时，无可信 hint 的请求都是 auto 类，auto/session 默认映射为 temp，kvcat 默认 temp_ttl_s=300。GC 每 tick 把写入满 300 s 的对象墓碑化，约 5 s 后物理删除。判断只看写入时间：访问不续期，同内容重发布也不更新 t_store，不看水位，不看是否仍有子 chunk。这是有文档的默认值，但违背项目自己的设计决策（不以小时级 TTL/FIFO 作主淘汰、叶优先、预期保留约 29 h）。
- **影响**：(a) 复用间隔超过约 5 分钟的 auto/session 前缀命中率为 0；32K token 前缀（512×20 MiB≈10.7 GB）每次都要重算重写。(b) 稳态冷数据 ≤ 1.0 GB/s×305 s≈305 GB，含 EC 约为 hw 容量 130 TB 的 0.3%，水位 LRU 不会触发。(c) 按写入时间升序过期，共享链头先于后代失效，后代提前不可达；水位淘汰路径则是叶子优先，两者相反。(d) 目录常驻仅万级，掩盖 OR-07/08/09/16 的百万级问题；关掉 TTL 后会直接碰到 OR-08。(e) 启用 temp_bucket 后，temp 行每次 GET 多一次主桶 404 往返。
- **业内做法**：RustFS kv-cache-buckets.md：“a read that hits an entry in an old segment may rewrite it into the open segment (promotion), so prefixes in use move forward and only cold prefixes age out”，max_age 默认不启用（rustfs/src/kvcache_engine/config.rs:50）；Mooncake Store 文档：命中会延长对象读租约，淘汰由高水位触发。
- **修复方向**：默认 durability_by_class={}，容量交给水位 LRU，temp 改为显式启用；TTL 从最近访问起算且只过期叶子；模板写明 temp_ttl_s 并在启动日志打印；presence 携带 durability 位，GET 直达正确的桶；加契约测试：usage<hw 时 auto 对象存活数小时。须先修复 G-ARCH-08，否则对象寿命变长会放大旧权重 KV 复用。
- **验证方式 / 待实测**：静态跟踪 request_state→policies→put.rs→publish→temp_index→gc_tick。运行确认：默认配置 publish 一个 auto 对象，310 s 后检查 kvs3_kvcat_objects 与 DeleteObjects。
- **发现者证据**：
  - `python/kvs3/config.py:48`：`_DEFAULT_DURABILITY_BY_CLASS = {"auto": "temp", "session": "temp", "shared": "durable"}`
  - `python/kvs3/request_state.py:16`：`return {"cls": "auto", "tenant": None, "persist": False}`
  - `crates/kvs3-engine/src/put.rs:838`：`.durability_for_class(meta.class.as_str())`
  - `crates/kvs3-kvcat/src/config.rs:24-25`：`fn d_temp_ttl_s() -> u64 { ⏎ 300`
  - `crates/kvs3-kvcat/src/gc.rs:471`：`let Some((t_store, key)) = st.temp_index.first().cloned() else {`
  - `crates/kvs3-kvcat/src/gc.rs:477`：`match st.apply_tombstone(&key, now_ms) {`
  - `crates/kvs3-kvcat/src/gc.rs:2713`：`// TTL expired and temp_grace=0 => tombstone and purge in one tick.`
  - `crates/kvs3-kvcat/src/state.rs:1927`：`o.t_access = now_ms;`
- **批复官复核**：沿 request_state→put.rs→publish→temp_index→gc_tick 复现，gc.rs:2699-2719 的单测在 usage=0.1、无 temp_bucket 时也断言对象被删。复算：0.996 GB/s×305 s≈304 GB，含 EC 约为 hw 容量的 0.29%；保留时间比设计预期短约 350 倍。复用间隔超过 5 分钟的前缀在冷层命中率为零，还要反复重写。维持 high（频繁的缓存失效）。与 V-ARCH-A1 同一根因，应合并计数。修复有两个前置：G-ARCH-08（对象寿命变长会放大旧权重 KV 复用）与 A-ARCH-03（关闭 TTL 后 segment 的回收缺陷才会显现）。
- **批复官证据**：
  - `python/kvs3/config.py:48`：`_DEFAULT_DURABILITY_BY_CLASS = {"auto": "temp", "session": "temp", "shared": "durable"}`
  - `crates/kvs3-kvcat/src/config.rs:24-25`：`fn d_temp_ttl_s() -> u64 { ⏎ 300`
  - `crates/kvs3-kvcat/src/gc.rs:477`：`match st.apply_tombstone(&key, now_ms) {`
  - `crates/kvs3-kvcat/src/state.rs:1927-1928`：`o.t_access = now_ms; ⏎ o.hits = o.hits.saturating_add(1);`
  - `crates/kvs3-kvcat/src/state.rs:858-859`：`if let Some(o) = self.objs.get_mut(key) { ⏎ o.durability = new_obj.durability;`
  - `dev-docs/vLLM-KV-FINAL_PLAN.md:1014`：`- **不以小时级 TTL（FIFO）作主淘汰，不做随机分片紧急清理**（P3/P5）：FIFO 会让热头部过期；`

### G-ARCH-03 [high] tentative claim 返回 RETRY 没有等待上界，也不比较重算成本：写实例崩溃可把其他实例的同前缀请求推迟最长 60 s，且每步对每个 tentative 键重建整条前缀

- **维度 / 类别 / 来源**：架构成熟度 / availability / new_in_r3；关联：I-5, OR-27, OR-40
- **结论**（确认）：对“不在 presence 且已被 claim”的键，lookup 返回 RETRY，既不计次也不比较重算成本，唯一上界是 claim TTL（≥60 s）。不只崩溃会触发：claim 在作业开始时一次性申请，整个作业上传完才 publish，所以写实例正常但较慢时，其他实例的同前缀请求也要等到该作业结束（最长 put_timeout 20 s）。RETRY 还会清空 present_batch，使同一步内每个 tentative 键都重做整条前缀的 FFI 与 dict 构造。
- **影响**：① 故障跨实例传播：A 在 claim 后崩溃，共享该前缀的其他实例把请求留在 waiting 队列，最长约 60 s；而 4K token 前缀重算约 0.2 s。A 只是变慢时，每个作业最多拖 put_timeout=20 s。② 调度线程开销：开发者实测 2048 键的一次批量查询加 dict 约 343 µs；T 个 tentative 键每步约 T×0.34 ms，T=64 约 22 ms，T=512（一个 32K frontier 窗口）约 0.17 s，多个同前缀请求再叠加，持续到 claim 发布或过期。
- **业内做法**：vLLM in-tree AsyncLookupManager 的 RETRY 只表示异步存在性探测未返回，后台线程每步批量收敛（vllm/v1/kv_offload/async_lookup.py）；Mooncake 读者只拿到可读副本，不等待写入者。
- **修复方向**：仅当预期等待小于 α×t_rec 时返回 RETRY；在 ReqState 记录首次 RETRY 时间，超过绝对上限（如 500 ms）即落 MISS；RETRY 路径不清空 present_batch；kvcat 在 owner 心跳丢失数秒后回收其 claim，delta 过滤请求方自己的 claim 并改为增量下发。
- **验证方式 / 待实测**：静态：delta()→set_tentative_kids→lookup_probe→lookup→vLLM _maximal_prefix_lookup/schedule。运行确认：两实例，A 在 claim 后 kill -9，测 B 同前缀请求的 TTFT 与 lookup_async_delay；py-spy 采样调度线程。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/state.rs:1786`：`.filter(|(k, c)| c.exp_ms > now_ms && !final_state.contains_key(*k))`
  - `python/kvs3/vllm_tier.py:370`：`if not d and probe is not None and int(probe(key)) & 8:`
  - `python/kvs3/vllm_tier.py:371`：`st.present_batch = None`
  - `python/kvs3/vllm_tier.py:373`：`return LookupResult.RETRY`
  - `python/kvs3/vllm_tier.py:352`：`flags = packed.present_flags(self._eng, list(ordered))`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:473`：`return hit_count if not defer_lookup else None`
  - `vllm-0.35.0:vllm/v1/core/sched/scheduler.py:1200`：`if ext_tokens is None:`
  - `crates/kvs3-engine/src/put.rs:1224`：`let claim_ttl_s = CLAIM_TTL_S.max(inner.cfg.io.put_timeout_ms / 1000 + 10);`
- **批复官复核**：全链路复现。按模板系数，4K token 重算约 0.215 s、32K 约 2.16 s，而等待可达 20–60 s，明显违反项目自定的通过标准“TTFT ≤ (1+β)·T_rec；调度步 p99 升幅 ≤5%”（dev-plan:1722）。调度线程开销：2048 键前缀上有 T 个 tentative 键时，每步约 T×0.34 ms；T=64 约 22 ms，T=512 约 0.18 s，对该实例所有请求生效。维持 high。该行为在 docs/ 中没有说明。修复要点：预期等待小于 α×t_rec 才 RETRY；设置绝对上限（如 500 ms）；RETRY 不清空批量结果；按键逐个 publish；owner 失联后数秒内回收其 claim。
- **批复官证据**：
  - `python/kvs3/vllm_tier.py:370-371`：`if not d and probe is not None and int(probe(key)) & 8: ⏎ st.present_batch = None`
  - `python/kvs3/vllm_tier.py:350-352`：`if st.present_batch is None: ⏎ ordered = st.prefix_info(ctx, self._cfg)[0] ⏎ flags = packed.present_flags(self._eng, list(ordered))`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:473`：`return hit_count if not defer_lookup else None`
  - `vllm-0.35.0:vllm/v1/core/sched/scheduler.py:1200`：`if ext_tokens is None:`
  - `crates/kvs3-kvcat/src/gc.rs:560`：`st.claims.retain(|_, c| c.exp_ms > now_ms);`
  - `crates/kvs3-engine/src/put.rs:1613-1614`：`let phase = perform_uploads(&inner, &job, &kids, &upload_indices, &mut outcomes, &mut ok).await; ⏎ if phase.ran {`

### G-ARCH-04 [high] 读准入仍用空闲份额 link/N_active 估算 ETA（EF-5 残留）：N_active≥8 时 ttft 模式拒绝 70B 级模型几乎全部 ≤128K token 的冷加载

- **维度 / 类别 / 来源**：架构成熟度 / scalability / earlier_review_residual；关联：EF-5, OR-48
- **结论**（确认）：R3 把份额改为按 backlog 分配，但空闲实例需求恒为 0，kvcat 给 0，引擎回退为 link/活跃实例数。准入发生在读入队之前，用的正是这个回退值。于是空闲实例永远按 1/N 估算 ETA，即使链路完全空闲；首个读进不来，需求就一直是 0。
- **影响**：按模板系数（a=5.05e-5、b=4.73e-10、γ=1.2、t_fixed=0.05、link=11.5 GB/s）和 70B 行密度 327,680 B/token、tp=8，空闲实例可被准入的最小前缀：N=1 约 1.6K，N=2 约 7.8K，N=4 约 97.9K，N=8 约 298K，N=16 约 700K token。qwen3-32b N=8 约 217K；llama31-8b N=8 约 57K。因此在 4–16 实例规模下，70B 级模型的冷层对空闲实例基本只写不读。数值与 R2 对 EF-5 的结论相同，R3 改动没有触及准入路径。
- **业内做法**：RustFS kv-cache-buckets.md：“Each owner limits concurrent RDMA transfers per NIC, and a client limits how many owners may push into it at once”，用在途准入而非静态 1/N。
- **修复方向**：kvcat 在心跳中返回可用余量（link 减去其他实例近期实际读速率，或假设本实例满需求时的 max-min 份额），引擎用 max(grant, 余量份额) 做准入；或按请求预约带宽；多端点时按端点建模；补“8 实例仅 1 个冷读”的准入用例；修正文档。
- **验证方式 / 待实测**：静态逐行；最小长度由脚本求解 eta ≤ γ·t_rec。运行确认：8 实例只让 1 个冷读 32K token，观察 lookup_decisions_total{decision="admission"} 与 read_share_bytes_per_s（预期约 1.44e9）。
- **发现者证据**：
  - `crates/kvs3-engine/src/budget.rs:117`：`self.read_demand_bytes_per_s = 0.0;`
  - `crates/kvs3-kvcat/src/shares.rs:75`：`/// Returns zero for instances with zero demand or zero weight.`
  - `crates/kvs3-engine/src/budget.rs:189`：`read_link / read_active.max(1) as f64`
  - `crates/kvs3-kvcat/src/state.rs:2152`：`i.ns == ns && now_ms.saturating_sub(i.last_heartbeat_ms) <= HEARTBEAT_ACTIVE_MS`
  - `python/kvs3/policies.py:93`：`eta = (q + s_hit) / b_share + rp.t_fixed_s + s_hit / (tp * rp.h2d_bytes_per_s_per_gpu)`
  - `python/kvs3/policies.py:96`：`ok = eta <= self.gamma * trec`
  - `deploy/vllm/llama31-70b.json:51`：`"fleet_size": 8`
  - `docs/architecture.md:17`：`weighted max-min bandwidth shares (heartbeat read_demand = configured link_bytes_per_s),`
- **批复官复核**：用模板参数独立求解 eta ≤ γ·t_rec 的最小前缀长度。70B：N=1 为 2,048（min_load 下限），N=2 为 7,808，N=4 为 97,856，N=8 为 298,048，N=16 为 699,520 token。qwen3-32b 在 N=8 约 22 万（tp=4），llama31-8b 约 6.5 万（tp=1），dsv3 约 4.4 千。结论与 EF-5 一致：模板规模 8 实例时，70B 级 ≤128K 的冷读对空闲实例基本不被准入，冷层只写不读。各模板的 prefill 系数相同，属占位值，实际阈值需按标定值重算，但结构性结论不变。维持 high。可作为临时缓解的是 read_policy.mode=throughput。
- **批复官证据**：
  - `crates/kvs3-engine/src/budget.rs:116-117`：`if total == 0 { ⏎ self.read_demand_bytes_per_s = 0.0;`
  - `crates/kvs3-engine/src/budget.rs:189`：`read_link / read_active.max(1) as f64`
  - `crates/kvs3-kvcat/src/state.rs:2193`：`let active_readers = active_ids.len().max(1) as u64;`
  - `python/kvs3/policies.py:93-95`：`eta = (q + s_hit) / b_share + rp.t_fixed_s + s_hit / (tp * rp.h2d_bytes_per_s_per_gpu) ⏎ trec = self.t_rec(L, c) ⏎ if rp.mode == "ttft":`
  - `deploy/vllm/llama31-70b.json:51`：`"fleet_size": 8`

### G-ARCH-05 [high] 100 实例与多存储节点目标的硬阻断：fleet_size>28 没有合法配置；目录与存储各只有一个地址；kvcat 必须与唯一存储节点同机，移走后用量读数回落为 0，GC 与停写静默失效

- **维度 / 类别 / 来源**：架构成熟度 / scalability / missed_by_r4；关联：OR-10, OR-13, OR-48, C-11
- **结论**（部分成立）：成立的部分：fleet_size≥29 时 28//N=0，构造即抛 ConfigError；引擎只有一个 catalog_url，kvcat 只有一个 s3_endpoint；默认 statvfs 要求 kvcat 与存储同机，accounted 模式未写入文档；挂载点全部读不到时 usage 按 0 处理，GC 与 ew 停写都不触发；delta 每次轮询都克隆并排序全部 claim；引擎控制环无抖动且补发积压 tick。需更正：① 引擎的 S3 endpoints 是列表，存储端并非只能配一个地址。② 用量回落并非完全静默，目录占用超过容量 5% 后每 tick 会在 stderr 打印 cross-check 警告，只是没有指标也不影响行为。③ 280 MB/s 是突发上界，稳态受写预算限制，会低约一个数量级。
- **影响**：100 实例无法按真实规模配置；谎报 fleet_size 会让 kvcat 不可达时的 C/fleet_size 回退份额超卖。为实现 OR-10 的 HA 而把 kvcat 移出存储节点时，usage=0，既不淘汰也不停写，直到盘满。claim 广播估算（假设 20 实例各 6 个活动作业×256 键≈3 万条，每条约 93 B）：每响应约 2.8 MB，100 次/s 约 280 MB/s 的序列化与排序，挤占 claim/publish 写锁。kvcat 黑洞 600 s 后恢复时，每环积压约 480 个 tick，100 实例×3 环约 14 万次闭环补发（并发约 300）。
- **业内做法**：RustFS s3-over-rdma-llm-serving.md：“Large-PUT admission stays at 32 per server; clients that offload KV in bursts should cap their own concurrent PUTs below it.” 这是每存储节点的约束。
- **修复方向**：写并发改为服务端动态租约；catalog_url 与 s3_endpoint 支持列表和健康路由；容量信号改走 RustFS 接口，读取失败时 fail-closed（停写并告警）而不是回落 0；tentative 增量下发；控制环设 Delay 加 ±20% 抖动；文档化 accounted 模式。
- **验证方式 / 待实测**：静态。运行确认：fleet_size=29 复现 ConfigError；让 volumes 指向不存在路径，确认 usage_ratio=0 且不停写；100 个模拟引擎压测 kvcat 的 p99 与锁等待。
- **发现者证据**：
  - `python/kvs3/config.py:515`：`if io.max_inflight_puts > 28 // io.fleet_size:`
  - `python/kvs3/tools/configure.py:561`：`raise ConfigureError("io.fleet_size > 28 leaves no valid io.max_inflight_puts")`
  - `crates/kvs3-engine/src/lib.rs:2063`：`let k = Arc::new(KvcatClient::new(&inner.cfg.catalog_url, token));`
  - `crates/kvs3-kvcat/src/main.rs:99`：`vec![cfg.s3_endpoint.trim_end_matches('/').to_string()],`
  - `crates/kvs3-kvcat/src/dwpd.rs:271`：`for vol in &cfg.volumes {`
  - `crates/kvs3-kvcat/src/gc.rs:54`：`dwpd::read_usage(&state.cfg).await.unwrap_or(0.0)`
  - `crates/kvs3-kvcat/src/state.rs:1792`：`tentative.sort_by(|a, b| a.key.cmp(&b.key));`
  - `crates/kvs3-engine/src/presence.rs:10`：`pub const TENTATIVE_CAP: usize = 16384;`
- **批复官复核**：对当前 4–16 实例影响有限，但按题设目标（约 100 实例）它是硬阻断：如实配置就无法启动，只能谎报 fleet_size，故保留 high。其中“单一目录地址”与 OR-10 重叠，不重复计数。容量信号 fail-open 对单机部署同样危险：volumes 写错或挂载丢失就会一直写到盘满。建议最先修两处低成本项：usage 读取失败时停写并告警；把 28 从舰队常量改为由 kvcat 下发的并发租约。
- **批复官证据**：
  - `python/kvs3/config.py:515`：`if io.max_inflight_puts > 28 // io.fleet_size:`
  - `crates/kvs3-engine/src/lib.rs:2063`：`let k = Arc::new(KvcatClient::new(&inner.cfg.catalog_url, token));`
  - `crates/kvs3-engine/src/config.rs:306`：`pub endpoints: Vec<String>,`
  - `crates/kvs3-kvcat/src/dwpd.rs:277-278`：`if total <= 0.0 { ⏎ Ok(0.0)`
  - `crates/kvs3-kvcat/src/gc.rs:418-420`：`if (usage - report.accounted_ratio).abs() > 0.05 { ⏎ report.cross_check_warning = true; ⏎ eprintln!(`
  - `crates/kvs3-kvcat/src/state.rs:1783-1785`：`let mut tentative: Vec<TentativeKey> = st ⏎ .claims ⏎ .iter()`

### G-ARCH-06 [high] 数据面没有按端点的健康状态，截止期取消不计入熔断：存储黑洞时每个冷命中请求白等一个截止期，多端点坏一个会拖垮整个冷层

- **维度 / 类别 / 来源**：架构成熟度 / availability / missed_by_r4；关联：R2-37, C-6, OR-17
- **结论**（确认）：S3 客户端对多端点只有轮询加失败后再取一次游标，没有按端点的失败计数、摘除或探活。作业截止期早于连接超时（3 s）或读超时（5 s）时，超时返回 FAIL_CANCELLED 且不记熔断样本。因此端点黑洞（无 RST）时，若没有更大的加载，读熔断不会打开，约 42K token 以下的每个冷命中请求都要先白等一个约等于 t_rec 的截止期再重算，持续整个故障期。两端点坏一个时，小加载几乎都会部分失败，大加载的 3 s 级成功样本又会触发全局熔断。
- **影响**：按模板系数，约 42K token 以下的加载截止期都小于 3 s（16K 约 0.95 s，32K 约 2.16 s）。① 端点黑洞（主机、网卡或交换机故障，没有 RST）：这类加载全部取消且不产生样本，若没有更大的加载就不会熔断；每个冷命中请求先等一个约等于 t_rec 的截止期再重算，TTFT 约 2 倍，持续整个故障期。② 两端点坏一个：K≥8 键的作业至少一键首发到坏端点的概率 ≥99.6%；大加载的 3 s 级“成功”样本把 p99 推过 2 s，触发全局熔断，半开探针约一半概率先打到坏端点而失败。
- **业内做法**：RustFS kv-cache-buckets.md：“A target that cannot be reached is skipped for writes and treated as a miss for reads until the view changes.” 端点级异常摘除是数据面代理的通行机制（具体参数待验证）。
- **修复方向**：按端点维护连续失败与 EWMA，连续失败即摘除并单探针恢复；局域网连接超时降到 200–500 ms；截止期前服务端未响应记为慢样本；熔断粒度改为端点级，读写解耦；补单端点 DROP、两端点坏一、整体降速的故障注入。
- **验证方式 / 待实测**：静态；截止期按 deadline_s 与模板系数计算。运行确认：对端点 iptables DROP，测 load_deadline_total、breaker_state 与冷命中 TTFT，并与关闭冷层对比。
- **发现者证据**：
  - `crates/kvs3-common/src/s3/http1.rs:1549`：`let i = self.rr.fetch_add(1, Ordering::Relaxed) % n;`
  - `crates/kvs3-common/src/s3/http1.rs:1713`：`let endpoint = self.endpoint();`
  - （不存在性）`crates/kvs3-common/src/s3/http1.rs`：grep -n -w "healthy\\|unhealthy\\|ejected\\|outlier\\|backoff\\|cooldown\\|blacklist" crates/kvs3-common/src/s3/http1.rs → 无输出（exit=1）
  - `crates/kvs3-engine/src/lib.rs:1710`：`connect_timeout: Duration::from_millis(get_ms.min(3000)),`
  - `crates/kvs3-engine/src/get.rs:525`：`let fetch_deadline = job.deadline.min(per_timeout);`
  - `crates/kvs3-engine/src/get.rs:642`：`return (FAIL_CANCELLED, uncertain);`
  - `crates/kvs3-engine/src/lib.rs:3153`：`Duration::from_millis(2000),`
  - `crates/kvs3-engine/src/breaker.rs:175`：`if BIN_UPPER_S[i] > self.cfg.p99_s {`
- **批复官复核**：复算截止期小于 3 s 的上限为 42,432 token。单端点黑洞时 TTFT≈截止期+重算≈2 倍 t_rec，超出项目 SLO S2（≤1.1 倍）。进程被杀（有 RST）的场景能正常熔断，问题限于黑洞、网卡或交换机故障、主机挂死。项目计划的混沌场景 CH-05（SIGSTOP RustFS）正好覆盖它，但仓库没有 tests/chaos。维持 high。最小修复：截止期内未收到任何响应字节的超时计为慢样本；熔断与摘除粒度改为端点；局域网连接超时降到 200–500 ms。
- **批复官证据**：
  - `crates/kvs3-common/src/s3/http1.rs:1549`：`let i = self.rr.fetch_add(1, Ordering::Relaxed) % n;`
  - `crates/kvs3-engine/src/get.rs:524-525`：`let per_timeout = Instant::now() + Duration::from_millis(inner.cfg.io.get_timeout_ms); ⏎ let fetch_deadline = job.deadline.min(per_timeout);`
  - `crates/kvs3-engine/src/get.rs:640-642`：`Err(StoreError::Timeout(_)) => { ⏎ if Instant::now() >= job.deadline { ⏎ return (FAIL_CANCELLED, uncertain);`
  - `crates/kvs3-engine/src/lib.rs:1710-1711`：`connect_timeout: Duration::from_millis(get_ms.min(3000)), ⏎ read_timeout: Duration::from_millis(get_ms),`
  - `crates/kvs3-engine/src/lib.rs:3152-3154`：`match tokio::time::timeout( ⏎ Duration::from_millis(2000), ⏎ s3.list(&inner.cfg.bucket, Some("kv/"), Some(1), None),`
  - `python/kvs3/policies.py:62`：`d = max(floor_s, min(cap_s, rp.deadline_beta * trec))`

### G-ARCH-07 [high] segment 读能力绑在写开关与 HTTP 模式上：按手册回滚 segment 或把任一实例切到 RDMA，会把其他实例写入的有效 segment 数据判为缺失并全舰队删除

- **维度 / 类别 / 来源**：架构成熟度 / correctness / r4_understated；关联：OR-20, OR-14, OR-03, ST-4
- **结论**（确认）：segment 读能力由写开关 segment_max_chunks≥2 与 http 模式共同决定，而 snapshot/delta 不区分键的存放形式。只要目录里有 segment chunk，任何未开该开关或处于 get/rdma 模式的实例都会判命中，再用 legacy 键 GET 得 404 并上报 absent。kvcat 复核仍查 legacy 键，404 即墓碑并广播到全舰队，末引用消失后删除整个 segment。灰度启用、按手册回滚、RDMA 金丝雀都会确定性触发。前提是启用 segment（默认关闭），且 IAM 放开 seg/*（模板当前未放开）。
- **影响**：一个配置不同的实例就能持续删除全舰队的 segment 缓存：每个冷命中作业在首个失败前最多已发出 32 个 GET，产生最多 32 条误报；kvcat 复核每秒处理 64 条，上限约 64×20 MiB≈1.3 GB/s，1 小时约 23 万个 chunk（约 4.8 TB 逻辑数据）。灰度启用、回滚与 RDMA 金丝雀都会触发。segment 默认关闭，且模板 IAM 目前不允许写 seg/*（OR-03），所以现状未暴露；修好 OR-03 并启用 segment 后即成立。另外 segment 打包与 RDMA 互斥，两项 R3 性能特性不能叠加。
- **业内做法**：RustFS NIXL 文档支持 ranged GET 直接落入注册缓冲区（reply 206），说明 segment 与 RDMA 可以共存；格式演进的通行做法是读能力先于写能力全量发布（待验证，未核对具体出处）。
- **修复方向**：读能力与写开关解耦：只要目录条目带 seg 就走 segmap 与 Range 读，任何传输模式都支持（RDMA 下可用 HTTP Range 或 RDMA ranged GET）；delta/snapshot 携带 seg 标志，不支持的实例对这类键返回 MISS 而不是发请求；kvcat 复核按 o.seg 检查；register 上报能力并在不匹配时拒绝；修正手册。应先于启用 segment 完成。
- **验证方式 / 待实测**：静态跟踪 run_get_job→fetch_one_inner→queue_absent→report→verify_one→tombstone→purge。运行确认：两实例，A 开 segment 写入，B 用 segment_max_chunks=0 或 KVS3_TRANSPORT_MODE=rdma 读同前缀，观察 kvcat 的 verify_confirmed_total 与 tombstones 上升、A 随后 MISS。
- **发现者证据**：
  - `crates/kvs3-engine/src/get.rs:752`：`inner.cfg.io.segment_max_chunks >= 2 && inner.cfg.rdma.resolved_mode == TransportMode::Http`
  - `crates/kvs3-engine/src/get.rs:1447`：`if segment_reads_enabled(&inner) {`
  - `crates/kvs3-kvcat/src/state.rs:1445`：`for k in st.present_keys.range((start, Bound::Unbounded)) {`
  - `crates/kvs3-engine/src/lib.rs:2505`：`p.apply_add(&a.key, d.seq);`
  - `crates/kvs3-engine/src/get.rs:678`：`inner.mark_absent_raw_key(key, "404", false);`
  - `crates/kvs3-kvcat/src/gc.rs:202`：`let obj_key = object_key_for_kid(&item.ns, &item.key);`
  - `crates/kvs3-kvcat/src/gc.rs:130`：`return Some(true);`
  - `crates/kvs3-kvcat/src/gc.rs:237`：`.map(|st| st.tombstone(&item.key, now_ms))`
- **批复官复核**：沿 run_get_job→fetch_one_inner→report→verify_one→tombstone→purge 完整复现。每作业首个失败前最多 32 个在途 GET；verify 每秒处理一批 64 条，上限约 64×20 MiB≈1.3 GB/s、每小时约 23 万 chunk，核算无误。手册已提醒旧引擎会误标 absent，却没说明新引擎关掉开关或切 RDMA 也一样。维持 high，与 OR-11 同为启用 segment 的发布门禁。它把 OR-20 的“一次误报”升级为配置不一致下的持续误报。修复顺序：先让 segment 读能力与写开关、传输模式解耦，再修 verify 按 o.seg 检查，最后才放开 seg/* 权限。
- **批复官证据**：
  - `crates/kvs3-engine/src/get.rs:751-752`：`fn segment_reads_enabled(inner: &EngineInner) -> bool { ⏎ inner.cfg.io.segment_max_chunks >= 2 && inner.cfg.rdma.resolved_mode == TransportMode::Http`
  - `crates/kvs3-engine/src/lib.rs:2504-2505`：`for a in &d.adds { ⏎ p.apply_add(&a.key, d.seq);`
  - `crates/kvs3-engine/src/get.rs:677-679`：`Some(code) if code.eq_ignore_ascii_case("NoSuchKey") => { ⏎ inner.mark_absent_raw_key(key, "404", false); ⏎ return (FAIL_NOT_FOUND, uncertain);`
  - `crates/kvs3-kvcat/src/gc.rs:202`：`let obj_key = object_key_for_kid(&item.ns, &item.key);`
  - `crates/kvs3-kvcat/src/gc.rs:129-130`：`if h.status == 404 { ⏎ return Some(true);`
  - `docs/ops-runbook.md:146-147`：`set 'io.segment_max_chunks=0' and restart engines (no data migration; legacy GET for ⏎ already-segment-published keys requires 'segmap'/segment reads or kvcat/GC to expire those`

### G-ARCH-08 [high] model_fp 默认不含权重内容：同名原地更新权重后，按文档命令重算得到相同指纹与 ns_id，会静默复用旧权重的 KV

- **维度 / 类别 / 来源**：架构成熟度 / correctness / missed_by_r4；关联：C-3, R2-01
- **结论**（确认）：model_fp 默认只含 revision、safetensors index 哈希、分片名与大小、量化、rope 等，不含权重内容。同架构同分片方式的新权重原地覆盖后，按文档命令（固定 --revision local）重算得到相同指纹，ns_id 不变，新实例会命中旧权重算出的 KV，xxh3 与 MAC 都无法发现。文档要求换权重必须更换 model_fp，但工具会返回原值。五个模板共用的占位指纹只有 configure check 会拦截，lint、容器预检与引擎都放行。
- **影响**：后果是推理输出静默错误，xxh3 与 MAC 都无法发现。触发条件是模型名或路径不变而权重改变，且 weights_epoch=static（模板默认）。滚动更新期间新旧实例共用命名空间、互相读取，不受 TTL 设置影响。全停再启时，默认 300 s TTL 会先清掉 auto/session 对象，但 shared 类、关闭 TTL，或采纳 G-ARCH-02 的修复后，旧 KV 会长期有效，因此本项应先于 G-ARCH-02 修复。后果属 critical 类，因需要原地换权重这一操作才触发而定为 high。
- **业内做法**：RustFS s3-over-rdma-llm-serving.md：“Clients should key KV objects by model ID, revision and KV dtype rather than a local path, and use a bucket per model.”
- **修复方向**：默认对权重内容做哈希（至少对每个分片的头部与若干抽样块，全量哈希可缓存到旁路文件）；输出中标明是否为内容哈希；文档去掉固定的 --revision local；引擎启动与 lint 拒绝占位指纹；启动时由 tier 自动重算抽样指纹并与配置比对，不一致即 miss-only。
- **验证方式 / 待实测**：静态：compute_fingerprint 的 payload、文档命令、namespace.build。运行确认：对两份同架构不同权重的 checkpoint 用文档命令计算指纹，预期相同；再起新旧实例做同 prompt 的 A/B logits 对比。
- **发现者证据**：
  - `python/kvs3/tools/fingerprint.py:33`：`entry = {"name": name, "size": size}`
  - `python/kvs3/tools/fingerprint.py:34`：`if full_hash and os.path.exists(p):`
  - `python/kvs3/tools/fingerprint.py:21`：`full_hash: bool = False) -> str:`
  - `docs/install-deploy.md:118`：`$PY -m kvs3.tools.fingerprint --model /path/to/model --revision local \`
  - `docs/install-deploy.md:411`：`4. RustFS 升级按 docs/ops-runbook.md 的 P0 门禁执行；升级模型权重必须更换 model_fp/namespace（weights_epoch=fenced 时走 epoch 栅栏）。`
  - `python/kvs3/namespace.py:83`：`"model_fp": cfg.namespace.model_fp,`
  - `vllm-0.35.0:vllm/v1/kv_offload/file_mapper.py:52`：`"model_name": model_name,`
  - `python/kvs3/tools/configure.py:962`：`if isinstance(ns_obj, dict) and ns_obj.get("model_fp") == PLACEHOLDER_FP:`
- **批复官复核**：逐项核对 payload 与 ns_id 来源，没有其他字段能区分权重。后果属 critical 类（静默错误输出），但要有“同名原地换权重且 weights_epoch=static”这一操作才触发，定 high。默认 300 s TTL 只在全停超过 5 分钟再启时才顺带清掉 auto/session 对象；滚动更新期间新旧实例共用 namespace，照样会互相污染。必须先于 G-ARCH-02 的修复落地。建议默认对每个分片的头尾与若干抽样块做哈希，启动时 tier 自动重算抽样指纹并比对，不一致即 miss-only；占位指纹直接拒绝启动。
- **批复官证据**：
  - `python/kvs3/tools/fingerprint.py:33-35`：`entry = {"name": name, "size": size} ⏎ if full_hash and os.path.exists(p): ⏎ entry["sha256"] = _sha256_file(p)`
  - `python/kvs3/tools/fingerprint.py:66`：`"weight_manifest": {"index_sha256": index_sha, "shards": shards},`
  - `docs/install-deploy.md:118`：`$PY -m kvs3.tools.fingerprint --model /path/to/model --revision local \`
  - `docs/install-deploy.md:411`：`升级模型权重必须更换 model_fp/namespace（weights_epoch=fenced 时走 epoch 栅栏）。`
  - `python/kvs3/namespace.py:57`：`self.ns_id = hashlib.sha256(canonical_json(self.fields).encode("utf-8")).hexdigest()[:16]`
  - `python/kvs3/config.py:482-483`：`if not isinstance(model_fp, str) or not _HEX16_RE.match(model_fp): ⏎ _fail("namespace.model_fp", "must be 16 hex characters", model_fp)`

### V-ARCH-A1 [high] 默认把 auto/session 类映射为 temp，而 kvcat 默认 temp_ttl_s=300 且按写入时间硬过期：模板部署下默认类 chunk 在冷层只存活约 5 分钟，并且先过期前缀头

- **维度 / 类别 / 来源**：架构成熟度 / efficiency / missed_by_r4；关联：OR-38（durability/temp_bucket 握手）、OR-22（WAL 回放重置 t_store 使 TTL 重新起算）
- **结论**（确认）：与 G-ARCH-02 同一根因：默认类对象写入满 300 s 即被删除，命中不续期，不看水位与子节点，先过期前缀头。额外成立的一点是：模板没有配置 temp_bucket，这些对象仍以主桶的 EC 与 file-sync 成本写入，付出全额写成本，只换来 5 分钟寿命。
- **影响**：按 kvcat 默认写预算 9.96e8 B/s 计，任意时刻存活的 temp 数据上限约为 9.96e8×305 ≈ 3.0e11 B（约 304 GB）；而默认容量 153.6 TB 在 hw=0.85、EC 1.25 下可容纳约 1.04e14 B 逻辑数据，对应约 29 小时的写入量。也就是默认类数据最多只用到可用容量的约 0.3%，保留时间比容量允许的短约 350 倍。复用间隔超过 5 分钟的前缀（长系统提示、RAG 文档、用户隔几分钟回来的会话）在冷层的命中率为零，需要重新经过二次命中准入并整段重写，既损失 TTFT 又增加 SSD 写入。以上为估算，实际幅度取决于负载的复用间隔分布。
- **业内做法**：容量受限的缓存层通常按访问新近度或频率淘汰（vLLM 自身的 CPU 主层在模板中就是 eviction_policy=arc，没有 TTL；Redis 的 allkeys-lru、memcached 的 LRU 同理），TTL 作为可选的每项属性且常用滑动过期。这里的默认值相当于在容量远未用满时按写入时间强制清空。
- **修复方向**：把“一次性数据少付写成本”和“数据活多久”拆成两个决定。(1) 保留时间默认交给容量水位加 LRU（已有 leaf-first 淘汰），temp TTL 默认关闭或改为按最近访问滑动续期，并保证淘汰顺序仍是叶子优先，不能先删前缀头。(2) 只有在两侧都配置了 temp_bucket 时才让默认映射生效（由 OR-38 的握手校验），否则 auto/session 按 durable 处理。(3) 若需要 TTL，按类分别配置，并提供命中率与写放大指标（按 durability 统计的命中、过期前命中次数、过期后重写字节）供调参。(4) 在模板与文档中给出推荐值及依据。
- **验证方式 / 待实测**：静态：逐行核对了两侧默认值、GC 的 TTL 分支（含 temp_ttl_without_temp_bucket_deletes_from_main_bucket 测试，gc.rs:2699-2719，使用率 10% 时仍按 TTL 删除）、访问上报路径、模板内容，以及真实 vLLM 的级联时机与连续命中语义。需运行确认的是影响幅度：用带真实复用间隔的请求回放，对比 temp_ttl_s=300 与 0 两组的冷层命中率、TTFT 分布、PUT 字节数与 kvcat 稳态对象数。
- **发现者证据**：
  - `crates/kvs3-engine/src/config.rs:108-110`：`map.insert("auto".to_string(), "temp".to_string()); ⏎ map.insert("session".to_string(), "temp".to_string()); ⏎ map.insert("shared".to_string(), "durable".to_string());`
  - `crates/kvs3-kvcat/src/config.rs:24-25`：`fn d_temp_ttl_s() -> u64 { ⏎ 300`
  - `crates/kvs3-kvcat/src/gc.rs:471-474`：`let Some((t_store, key)) = st.temp_index.first().cloned() else {`
  - `crates/kvs3-kvcat/src/state.rs:1927-1928`：`o.t_access = now_ms; ⏎ o.hits = o.hits.saturating_add(1);`
  - `python/kvs3/request_state.py:15-16`：`def _default_hint() -> dict: ⏎ return {"cls": "auto", "tenant": None, "persist": False}`
  - `crates/kvs3-engine/src/put.rs:835-838`：`let durability = inner ⏎ .cfg ⏎ .write_policy`
  - （不存在性）`deploy`：grep -rn "durability\\|temp_ttl" deploy/vllm deploy/kvcat → 无输出：模板没有覆盖这两个默认值，也没有配置 temp_bucket。
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1080-1082`：`This is where secondary tier cascading happens — after chunks are ⏎ confirmed to be in the primary tier, they are cascaded to secondary ⏎ tiers that accept stores for this request.`
- **批复官复核**：独立复现，数量级（约 304 GB、约 0.3% 容量、约 350 倍）复算一致。与 G-ARCH-02 合并为一条，不重复计数。“冷层副本通常早于 CPU 主层副本过期”取决于各实例 KV 产出速率：480 GiB 主层在 1 GB/s 时约驻留 515 s，在 3 GB/s 时约 170 s，因此应表述为“在中低产出率下”。
- **批复官证据**：
  - `crates/kvs3-engine/src/config.rs:108-110`：`map.insert("auto".to_string(), "temp".to_string()); ⏎ map.insert("session".to_string(), "temp".to_string()); ⏎ map.insert("shared".to_string(), "durable".to_string());`
  - `crates/kvs3-kvcat/src/gc.rs:471`：`let Some((t_store, key)) = st.temp_index.first().cloned() else {`
  - `python/kvs3/request_state.py:15-16`：`def _default_hint() -> dict: ⏎ return {"cls": "auto", "tenant": None, "persist": False}`
  - `dev-docs/vLLM-KV-FINAL_PLAN.md:665`：`- **叶优先 LRU**：在 parent 指针构成的前缀树上只淘汰叶子，先删尾部再删头部，被大量会话共享的头部最后才删。`

### G-ENG-04 [medium] R3 新特性没有任何“真实 engine ↔ 真实 kvcat”的跨组件测试，全部自动化测试的行大小为 64 字节，RDMA 的 FFI 从未被执行

- **维度 / 类别 / 来源**：工程成熟度 / test / missed_by_r4；关联：OR-05、OR-12、OR-20、OR-41、TS-2、TS-3
- **结论**（确认）：成立，一处表述需更正：行大小不是统一的 64 字节——Python 的 contract/engine/e2e/real 层为 64 字节（conftest.py:39），Rust 引擎单测为 8 字节（如 lib.rs:6535）；没有任何自动化用例使用 MiB 级行。其余成立：segment、durability 分级与 temp_bucket、WAL 恢复、RDMA 等 R3 特性在引擎侧与 kvcat 侧各自只对着手写的假对端做单测；真实 kvcat 二进制只出现在 e2e 夹具里（6 个用例全部 class=shared、不开 segment、不重启 kvcat）；RDMA 的约 20 个 C ABI 符号签名为手写，测试只覆盖库缺失时的回退。手写 ABI 是否与 NIXL 头文件一致本次同样无法核对。
- **影响**：跨组件协议与语义漂移只能靠人工真机发现；R4 自己找到的 OR-05、OR-12、OR-20 都属于这一类（单侧测试用假对端固化了错误语义）。生产行（16–20 MiB）比测试行大 262,144–327,680 倍（16 MiB/64 B、20 MiB/64 B），分片接收、超时、预算与内存压力路径从未在真实尺寸下自动执行。RDMA 一旦开启（rdma.mode=get|rdma 且主机上存在 libnixl_capi.so），手写 ABI 若与 NIXL 实际头文件不一致会在 EngineCore 进程内产生未定义行为；该一致性目前没有任何验证（是否一致本次未能核对，需要 NIXL 头文件）。
- **业内做法**：存储控制面普遍用真实进程的集成与故障注入测试守护协议（etcd 的 tests/integration 与 robustness 测试、TiKV 的 fail-rs failpoint 测试）；FFI 绑定用 bindgen 从头文件生成而非手写。
- **修复方向**：① tier-1 e2e 矩阵用真实 kvcat 二进制 + mocks3：{legacy, segment} × {durable, temp(+temp_bucket)} × {kvcat 正常重启, kill -9 后 WAL 回放}。② 行大小参数化（64 B、1 MiB、20 MiB），至少 nightly 跑 20 MiB。③ mocks3 实现 multipart、If-Match、x-rustfs-nixl-* 应答模拟。④ 提供桩 libnixl_capi.so 跑通 FFI 调用序列，并用 bindgen 从 NIXL 头文件生成签名与手写声明比对。
- **验证方式 / 待实测**：静态：上述 grep/ls/find 命令；阅读 tests/e2e/test_e2e_mock_vllm.py 夹具与 6 个用例、tests/engine/test_engine.py 的 harness、lib.rs:9843-9960、rdma.rs:118-182 与 570-650。运行验证：在开启 io.segment_max_chunks=8 的配置下用真实 kvcat 跑一次 store→kvcat 重启→load，并以 20 MiB 行重复。
- **发现者证据**：
  - （不存在性）`tests`：grep -rn "segment_max_chunks\\|segmap\\|temp_bucket\\|durability" tests/engine tests/e2e tests/contract tests/real tests/support → 仅 tests/contract/test_deploy_contract.py:32 一行（对脚本文本断言 bucket-durability），没有任何用例开启 segment 或 temp durability
  - （不存在性）`tests`：grep -rn "KVCat(" tests → 仅 tests/e2e/test_e2e_mock_vllm.py:17（真实 kvcat 二进制只在 e2e 夹具里启动一次，没有任何用例重启或 kill 它）
  - `crates/kvs3-engine/src/lib.rs:9858`：`async fn attach_segmap_kvcat(`
  - （不存在性）`tests/engine/fake_kvcat.py`：grep -n "segmap" tests/engine/fake_kvcat.py → 无输出（Python 引擎测试用的假 kvcat 不实现 segmap；test_engine.py:30 `self.fake = FakeKvcat()`）
  - `tests/conftest.py:39`：`ROW_BYTES = 64`
  - （不存在性）`crates`：ls crates/*/tests → 无匹配（没有 Rust 集成测试目录；引擎 crate 不依赖 kvcat crate）
  - `crates/kvs3-engine/src/rdma.rs:123`：`let lib = unsafe { libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };`
  - `crates/kvs3-engine/src/rdma.rs:642`：`// to HTTP; when the library is present we only verify no panic/abort.`
- **批复官复核**：grep 与逐文件阅读确认：没有任何用例在真实 kvcat 上开启 segment 或 temp durability，也没有用例重启或 kill kvcat；所有行大小都是字节级，生产行（16–20 MiB）比 Python 测试行大 262,144–327,680 倍，分片接收、超时、预算与内存压力路径从未在真实尺寸下自动执行。R4 自己找到的 OR-05、OR-12、OR-20 正属于单侧测试用假对端固化错误语义这一类。测试缺口，影响有界，medium。
- **批复官证据**：
  - （不存在性）`tests`：命令 `grep -rn "segment_max_chunks\\|segmap\\|temp_bucket\\|durability" tests/engine tests/e2e tests/contract tests/real tests/support` 仅输出 tests/contract/test_deploy_contract.py:32（对脚本文本的断言）；`grep -rn "KVCat(" tests` 仅输出 tests/e2e/test_e2e_mock_vllm.py:17；`grep
  - `tests/conftest.py:39`：`ROW_BYTES = 64`
  - `crates/kvs3-engine/src/lib.rs:6535`：`let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), rows, 8) });`
  - `crates/kvs3-engine/src/lib.rs:9858`：`async fn attach_segmap_kvcat(`
  - `tests/engine/test_engine.py:30`：`self.fake = FakeKvcat()`
  - `tests/e2e/test_e2e_mock_vllm.py:58`：`req = mgr_a.new_request("a-req", [k1, k2], kv_transfer_params={"kvs3": {"class": "shared"}},`

### G-ENG-05 [medium] kvcat 的写寿命与容量保护在模板下静默失效：volumes 是挂载点却被原样传给 `nvme smart-log`（写计量恒为 0）；statvfs 取不到值时用量按 0 处理（不淘汰、不停写）

- **维度 / 类别 / 来源**：工程成熟度 / operability / missed_by_r4；关联：I-10、OR-24
- **结论**（部分成立）：(1) 成立：模板把同一个 volumes（挂载点）列表同时用于 statvfs 与 nvme smart-log，后者对目录必然失败并被静默跳过，read_write_meter 返回 Ok(0)，DWPD 校准回路、kvs3_kvcat_write_bytes_total 与 kvs3_kvcat_dwpd_24h 在模板下恒为 0；文档（config-reference.md:323）也把 volumes 定义为两种来源共用的挂载点列表。(2) 部分成立：statvfs 全部失败或 volumes 为空时用量按 0 处理且不 fail-closed，validate() 不检查 volumes；但需更正两点——模板拓扑下 kvcat 与 RustFS 同机，statvfs 可用；并且并非完全没有日志信号，gc.rs:418-423 在用量与记账用量相差超过 5% 时每个 GC tick 打印一条告警（用量为 0 而记账超过 5% 时会触发）。(3) 需更正：容量在 statvfs 可用且未配置 total_bytes 时取实测值（gc.rs:64-70），硬编码的 20×7.68 TB 只是回退值；但 DWPD 校准与默认写预算 w_avg 仍使用硬编码的 total_capacity_bytes()（main.rs:367、config.rs:293）。
- **影响**：模板部署下 DWPD 校准回路、kvs3_kvcat_write_bytes_total、kvs3_kvcat_dwpd_24h 与“7 日写入超预算 20%”告警全部无效，开发计划的 SLO S6（月写入量 ≤ DWPD 预算，以 dwpd_24h 测量）不可测量；写预算退化为硬编码静态值 0.996 GB/s：若实际为 20×3.84 TB 的盘，同一预算对应 1.4 DWPD（2 倍）。用量为 0 时 hw/ew 水位永不触发：不淘汰、不停写，盘写满后 RustFS PUT 失败、写熔断打开，冷层停止接收新数据且没有任何指标或日志提示“用量来源不可用”。
- **业内做法**：存储系统对容量探测失败一律 fail-closed 并显式告警（Ceph 的 nearfull/full ratio 与 HEALTH_WARN/ERR）；SMART/NVMe 写入量采集以设备节点为对象（nvme-cli、smartmontools、node_exporter 的 nvme 采集）。
- **修复方向**：① 配置拆分为 usage_volumes（挂载点）与 smart_devices（设备节点），或从挂载点解析底层设备。② 启动时探测并 fail-closed：statvfs 全失败或 smart-log 全失败时拒绝启动（或 readyz 降级）并导出 usage_source_ok / write_meter_ok 指标。③ validate() 校验 usage_source=statvfs 时 volumes 非空且可 stat。④ 容量默认值取 statvfs 实测，不再硬编码；每次读数失败计数并限频告警。
- **验证方式 / 待实测**：静态：dwpd.rs:86-101、248-282，gc.rs:50-71，config.rs:286-295、326-405，main.rs:342-388，kvcat.toml:20-25，rustfs.env:2；nvme-cli v2.11 nvme.c:300-322。运行验证：在存储机执行 `nvme smart-log /mnt/nvme0; echo $?`（预期非 0），按模板启动 kvcat 后观察 /metrics 中 kvs3_kvcat_write_bytes_total 与 kvs3_kvcat_dwpd_24h 是否恒为 0；把 volumes 改成不存在的路径，观察 kvs3_kvcat_usage_ratio 是否为 0。
- **发现者证据**：
  - `deploy/kvcat/kvcat.toml:21`：`write_meter_source = "smart_log"`
  - `deploy/kvcat/kvcat.toml:22`：`volumes = ["/mnt/nvme0", "/mnt/nvme1", "/mnt/nvme2", "/mnt/nvme3", "/mnt/nvme4",`
  - `crates/kvs3-kvcat/src/dwpd.rs:253`：`let devices: Vec<String> = cfg.volumes.clone();`
  - `crates/kvs3-kvcat/src/dwpd.rs:90`：`.arg("smart-log")`
  - `crates/kvs3-kvcat/src/dwpd.rs:257`：`Ok(smart_log_bytes(&vals))`
  - （外部）https://raw.githubusercontent.com/linux-nvme/nvme-cli/v2.11/nvme.c：nvme_show_error("%s is not a block or character device", devstr);
  - `crates/kvs3-kvcat/src/gc.rs:54`：`dwpd::read_usage(&state.cfg).await.unwrap_or(0.0)`
  - `crates/kvs3-kvcat/src/dwpd.rs:266`：`if cfg.volumes.is_empty() {`
- **批复官复核**：写计量一项是模板默认缺陷：我在 nvme-cli v2.11 源码中确认 smart-log 对非设备路径报错退出，kvcat 忽略每个设备的失败并返回 0，main 的 60 秒校准循环据此把 dwpd_24h 记为 0、写桶速率恒为静态值，计划的 SLO S6 与「7 日写入超预算」告警在模板下不可测量。用量一项在非同机部署或挂载点写错时才出现，并有一条间接告警日志，原文「没有任何指标或日志提示」表述过重。影响有界，medium。
- **批复官证据**：
  - `deploy/kvcat/kvcat.toml:21`：`write_meter_source = "smart_log"`
  - `deploy/kvcat/kvcat.toml:22`：`volumes = ["/mnt/nvme0", "/mnt/nvme1", "/mnt/nvme2", "/mnt/nvme3", "/mnt/nvme4",`
  - `crates/kvs3-kvcat/src/dwpd.rs:253`：`let devices: Vec<String> = cfg.volumes.clone();`
  - `crates/kvs3-kvcat/src/dwpd.rs:94`：`if res.status.success() {`
  - `crates/kvs3-kvcat/src/dwpd.rs:257`：`Ok(smart_log_bytes(&vals))`
  - （外部）https://raw.githubusercontent.com/linux-nvme/nvme-cli/v2.11/nvme.c：nvme_show_error("%s is not a block or character device", devstr);

### G-ENG-06 [medium] 调度线程上的 tier 方法耗时没有任何度量（`method_seconds` 只定义、从不观测），引擎已计算的 21 个运行信号在真实 vLLM 路径上被丢弃，控制面 RPC 无逐操作指标

- **维度 / 类别 / 来源**：工程成熟度 / observability / missed_by_r4；关联：OR-27、OR-06
- **结论**（部分成立）：需更正第 (1) 点：lookup 的单次调用耗时并非没有度量——真实 vLLM 0.35.0 的 TieringOffloadingManager 自己对每个 secondary tier 的 lookup 计时（manager.py:787-789）并按 tier 标签输出 vllm:kv_offload_tiering_lookup_sync_delay_seconds 直方图（开发者的 R3_PROFILE §2.4 用的正是它）；没有度量的是 submit_load、submit_store、get_finished_jobs、on_new_request、get_stats 这些方法，以及 kvs3 自己定义却从不 observe 的 method_seconds 与 load_pred_over_actual。其余成立：(2) 真实 vLLM 路径只导出定义表中存在的引擎键，我用脚本复算得到 21 个被静默丢弃的键，与原文清单逐一相同（含 config_error、pending_publishes_len、none_hash_mismatch、switch_pending、write_tokens 等）；(3) 引擎的累计量一律按 gauge 导出；(4) requests_total 全仓只有 request_state.py:135 一个写入点，引擎到 kvcat 的 RPC 没有按操作的次数、错误与时延。
- **影响**：调度线程阻塞是这个组件对推理服务最直接的风险，却没有可观测信号：128K-token 请求有 1024–2048 个 key，每 key 1 µs 即每步 1–2 ms，若回归到 5 µs 就是 5–10 ms；计划要求的 P2 告警“调度步 p99 比基线升高 >5%”与 PER-03 在本层没有数据来源。IAM/凭据问题的唯一计数（config_error）、publish 积压（OR-06 的触发前提）、fenced 切换状态、NONE_HASH 不符（计划列为 P1 告警条件）都不在 /metrics 中。累计量用 gauge 导出，vLLM 重启后 rate()/increase() 不做 reset 处理。引擎视角的 kvcat 可用性只有 catalog_lag_seconds 一个 gauge。
- **业内做法**：Prometheus 命名与直方图实践：累计量用 counter 并以 _total 结尾，直方图 buckets 应与量级匹配（prometheus.io/docs/practices/naming、/practices/histograms）；Google SRE Book 第 6 章“四个黄金信号”（时延、流量、错误、饱和度）。
- **修复方向**：① 在 RustFSKVTier 的 lookup/submit_load/submit_store/get_finished_jobs/on_new_request 外层用 perf_counter_ns 计时，按方法聚合后输出 method_seconds 直方图（µs 级 buckets，1e-6 到 1e-2；真实 OffloadingHistogramMetadata 支持 buckets 参数），每次调用只读两次时钟并做一次累加。② 引擎累计量改为真正的 counter（按增量上报、命名加 _total），状态量保持 gauge；21 个被丢弃的键要么补进定义、要么删除。③ 引擎为每个 kvcat/S3 操作维护 ok/error/timeout 计数与时延直方图，导出 requests_total{op,result} 与 request_seconds{op}。④ 增加一致性单测：stats_map 的每个键必须在定义表或显式忽略清单中。
- **验证方式 / 待实测**：静态：metrics.py 全文、vllm_tier.py:320-390、425-460、591-666、739-755，lib.rs:1341-1650，vllm-0.35.0 offloading/metrics.py:323-373 与 base.py:263-286；键差集由脚本计算。运行验证：真实 vLLM 下抓取 /metrics，确认没有 vllm:kv_offload_rustfs_method_seconds 样本、没有 config_error；用 py-spy 或在方法外层临时计时，测 1024/2048 key 的 lookup 与 submit_load 的 p50/p99。
- **发现者证据**：
  - `python/kvs3/metrics.py:38`：`MetricDef("method_seconds", "histogram", ("method",), "Tier method latency"),`
  - （不存在性）`python`：grep -rn "method_seconds\\|load_pred_over_actual" python/ crates/ docs/ tests/ → 仅 metrics.py:37-38 的定义与 tests/unit/test_gateway_tools.py:275-276 的名称清单，没有任何 observe 调用
  - `dev-docs/kvs3-dev-plan.md:1851`：`| 'method_seconds' | histogram | 'method'（tier 的各个方法） |`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/base.py:170`：`IMPORTANT: All methods run in the Scheduler process and must be`
  - `python/kvs3/metrics.py:195`：`stats.set_gauge(PREFIX + k, float(v))`
  - `crates/kvs3-engine/src/lib.rs:1580`：`"config_error".into(),`
  - `crates/kvs3-engine/src/lib.rs:1618`：`map.insert("pending_publishes_len".into(), pending_publishes_len as f64);`
  - （不存在性）`python/kvs3/metrics.py`：对 lib.rs:1341-1650 的 stats_map 键与 metrics.py 的 MetricDef 名称做 comm -23：不在定义表中的引擎键共 21 个：adds_keys config_error frontier_counts_len inflight_read_bytes key_cooldown mac_enabled none_hash_mismatch numa_bind_failures own_writes_keys pending_publishes_len pending_r
- **批复官复核**：原文「调度线程上的 tier 方法耗时没有任何度量」对 lookup 不成立（上游管理器已计时并按 tier 输出），对其余方法成立。另外我确认 get_stats 会重置计数器与直方图并对 verify_fail 做差分，不存在重复累计；Python 侧使用的全部指标名都在定义表内，真实路径不会因 KeyError 失败。调度线程阻塞是该组件对推理服务最直接的风险，submit 与 poll 路径没有可观测信号，IAM 或凭据问题的唯一计数 config_error、publish 积压、NONE_HASH 不符都不在 /metrics 中。可观测性缺口，medium。
- **批复官证据**：
  - `python/kvs3/metrics.py:38`：`MetricDef("method_seconds", "histogram", ("method",), "Tier method latency"),`
  - （不存在性）`python`：命令 `grep -rn "method_seconds\\|load_pred_over_actual" python/ crates/ docs/ tests/` 仅输出 metrics.py:37-38 的定义与 tests/unit/test_gateway_tools.py:275-276 的名称清单
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:789`：`lookup_duration = time.monotonic() - start_time`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/metrics.py:335`：`TieringOffloadingMetrics.LOOKUP_SYNC_DELAY,`
  - `python/kvs3/metrics.py:194`：`elif k in defs:`
  - （不存在性）`python/kvs3/metrics.py`：对 lib.rs:1341-1650 的 stats_map 键（76 个）与 metrics.py 的 MetricDef 名称（72 个）做 comm -23，不在定义表中的引擎键共 21 个：adds_keys config_error frontier_counts_len inflight_read_bytes key_cooldown mac_enabled none_hash_mismatch numa_bind_failures own_writes_keys pending_publishes_l

### G-ENG-07 [medium] kvcat（单点控制面）的指标与健康检查不足以值守：伪直方图在 1024 个样本后失效，没有任何路由级指标，持久化失败只打印日志，healthz 恒为 ok，没有版本信息

- **维度 / 类别 / 来源**：工程成熟度 / observability / missed_by_r4；关联：OR-10、OR-11
- **结论**（确认）：成立：三个声明为 histogram 的指标只输出 _count 与 _sum，且取自最多 1024 个样本的滑动窗口（_count 到 1024 后不再增长，_sum 随窗口滑动，既无分位数也不能做 rate）；/metrics 是 30 个无标签全局标量加 3 个伪直方图，没有任何路由级请求数、状态码与时延，也没有持久化失败计数、最近成功时间、WAL 积压、后台循环心跳、build_info；持久化失败只打印 stderr；/v1/healthz 恒返回 ok；二进制只有 --config 与 --help。「gc_delete_seconds 约 128 秒后失效」是按每 500 ms 一轮、每轮 4 个批次推算的估算值。
- **影响**：kvcat 是全舰队的单点控制面（OR-10），但值守人员无法从指标判断它是否健康。runbook 指定观察的 gc_delete_seconds 在有积压时约 128 s 后失效（每 500 ms 一轮、每轮最多 2000/500=4 个批次即 8 批/s，1024/8≈128 s）。持久化持续失败时 RPO 无界增长而没有任何可告警信号；叠加 OR-11，下一次重启会丢失全部 segment 索引。无法回答“线上跑的是哪个版本的 kvcat”，升级/回滚无法从指标核对。N=100 实例时每秒数百次 RPC 的时延分布完全不可见，OR-07/08/13 这类锁内开销只能靠推测。
- **业内做法**：Prometheus 文本格式要求 histogram 输出累计的 _bucket{le=...}（含 +Inf）与单调的 _sum/_count（prometheus.io/docs/instrumenting/exposition_formats）；Kubernetes 区分 liveness 与 readiness 探针；etcd 导出 etcd_disk_wal_fsync_duration_seconds、etcd_server_has_leader 等用于告警的健康指标。
- **修复方向**：① 用累计直方图（固定桶 + 原子计数）替换滑动窗口。② axum 中间件按路由输出 requests_total{route,code} 与 request_duration_seconds。③ 增加 persist_last_success_timestamp_seconds、persist_errors_total{kind}、wal_segments、wal_bytes、pending_verify、claims、epoch、failed_namespaces、loop_last_tick_timestamp_seconds{loop}、build_info{version,commit}。④ 增加 /v1/readyz（状态已加载、最近一次 S3 探测成功、持久化未超期），healthz 只表示存活。⑤ 后台循环 panic 时退出进程交给 systemd，或启用 WatchdogSec 与 sd_notify。
- **验证方式 / 待实测**：静态：state.rs:997-1259 全文、api.rs:21-98、main.rs:176-477、gc.rs:870-880。运行验证：让 GC 执行超过 1024 个删除批次，抓取两次 /metrics 比较 kvs3_kvcat_gc_delete_seconds_count 是否停在 1024；停掉 mocks3/RustFS 后观察 /v1/healthz 是否仍返回 200 且 /metrics 无任何持久化失败信号。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/state.rs:1036`：`if v.len() > 1024 {`
  - `crates/kvs3-kvcat/src/state.rs:1230`：`out.push_str("# TYPE kvs3_kvcat_snapshot_build_seconds histogram\n");`
  - `docs/ops-runbook.md:37`：`'kvs3_kvcat_gc_delete_seconds_{count,sum}'. Failed deletes are retried with exponential`
  - `crates/kvs3-kvcat/src/api.rs:89`：`Json(json!({"status": "ok"}))`
  - `crates/kvs3-kvcat/src/main.rs:331`：`eprintln!("persist error: {e}");`
  - （不存在性）`crates/kvs3-kvcat/src/state.rs`：阅读 Metrics 结构体（997–1031 行）与 prometheus()（1042–1259 行）：30 个无标签标量 + 3 个伪直方图；没有 persist 错误/最近成功时间、epoch、verify 队列长度、claims 数、WAL 段数、后台循环心跳、请求计数、build/version 等字段
  - `crates/kvs3-kvcat/src/main.rs:36`：`println!("kvcat [--config /etc/kvs3/kvcat.toml]");`
- **批复官复核**：我通读了 Metrics 结构体（state.rs:997-1031）与 prometheus()（:1042-1259），字段计数与原文一致。kvcat 是全舰队的单点控制面（OR-10），值守人员却无法从指标判断它是否健康：持久化持续失败时 RPO 无界增长而没有可告警信号，各后台循环由 tokio::spawn 启动且无监管，目标规模下每秒数百次 RPC 的时延分布完全不可见，OR-07/08/13 这类锁内开销只能靠推测。可观测性缺口，medium。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/state.rs:1036`：`if v.len() > 1024 {`
  - `crates/kvs3-kvcat/src/state.rs:1230`：`# TYPE kvs3_kvcat_snapshot_build_seconds histogram`
  - `docs/ops-runbook.md:37`：`'kvs3_kvcat_gc_delete_seconds_{count,sum}'. Failed deletes are retried with exponential`
  - `crates/kvs3-kvcat/src/api.rs:89`：`Json(json!({"status": "ok"}))`
  - `crates/kvs3-kvcat/src/main.rs:331`：`eprintln!("persist error: {e}");`
  - `crates/kvs3-kvcat/src/main.rs:36`：`println!("kvcat [--config /etc/kvs3/kvcat.toml]");`

### G-ENG-08 [medium] 日志是无级别、无关联 ID 的 eprintln，错误路径逐对象无限流，且经阻塞管道输出；计划要求的结构化日志未实现

- **维度 / 类别 / 来源**：工程成熟度 / observability / missed_by_r4；关联：OR-23
- **结论**（确认）：成立：kvcat 与引擎的全部日志是 eprintln!/println!（非测试代码约 112 处），没有级别、时间戳与统一字段，没有日志级别开关，不记录 S3 请求 ID，也不向 kvcat 传递任何关联 ID；GET 遇 401/403 每对象打印并重读凭据；引擎 report 失败分支既无日志也无指标；Docker 形态下 stderr 经 tee 管道落盘。「管道写阻塞会停住 tokio worker」是合理的机制推断，是否实际发生取决于部署，需按原文方法验证。
- **影响**：一次失败的 GET 无法从 vLLM 请求追到引擎 job、S3 请求和 kvcat 侧的 claim/verify，现场排障只能靠时间相关性；N=16–100 实例时不可行。多模型共用存储机时 statvfs 用量与单桶记账用量相差 >5% 是常态，kvcat 会持续输出 12–120 行/分钟的同一条告警，淹没真正的错误。IAM 或凭据故障期间每个实例按 GET 速率刷日志（读熔断打开后才收敛，半开恢复后再次出现）。管道写阻塞时（磁盘慢或写满，日志无轮转见 G-ENG-12）tokio worker 会停在 write(2) 上；Python 的 logging 在调度线程上同样会阻塞。阻塞是否实际发生取决于部署，需按下述方法验证。
- **业内做法**：Rust 服务普遍使用 tokio-rs/tracing 与 tracing-appender 的 non_blocking 写入避免在运行时线程上同步写日志；跨组件关联采用 W3C Trace Context（traceparent）；RustFS 自身即用带 event/component/bucket 字段的结构化日志（rustfs-1.1.0 rustfs/src/admin/handlers/durability.rs:190-197）。
- **修复方向**：① 引入 tracing + tracing-subscriber（JSON 格式、统一字段），输出经非阻塞 appender（有界队列，溢出计数而不阻塞）。② 日志级别可由环境变量调整；错误事件按 (事件类型, 键类) 做令牌桶限频并附带被抑制条数。③ 生成并传递关联 ID：vLLM req_id 的哈希 + job_id → kvcat 请求头与 S3 请求（如 user-agent 后缀或自定义头），非 2xx 时记录 RustFS 的 x-amz-request-id。④ 必记事件按计划 §11.5 落地（熔断状态变化、MISS-only 进入与原因、栅栏进入与恢复、410 重拉、kvcat 不可达与恢复）。
- **验证方式 / 待实测**：静态：grep 统计与逐处阅读 get.rs:554-575、lib.rs:1146-1149、2806-2896，gc.rs:417-424，kvs3-serve:44-49。运行验证：给实例账号去掉 kv/* 的 GetObject，统计 60 s 内 stderr 行数；让 /var/log/kvs3 所在卷写满，观察引擎 GET 完成数与调度步时延是否停滞。
- **发现者证据**：
  - （不存在性）`Cargo.toml`：grep -n "tracing\\|^log\\|slog\\|env_logger" Cargo.toml crates/*/Cargo.toml → 无输出（log/tracing 只作为传递依赖出现在 Cargo.lock）
  - （不存在性）`crates`：grep -c "eprintln!\\|println!"：kvcat main.rs 30、snapshot.rs 21、gc.rs 3、reconcile.rs 2、state.rs 1；engine lib.rs 37、put.rs 14、get.rs 2、rdma.rs 1、numa.rs 1（合计约 110 处）
  - `crates/kvs3-engine/src/get.rs:560`：`"kvs3-engine: GET status {} code '{}'; reloading credentials and retrying once",`
  - `crates/kvs3-engine/src/lib.rs:1148`：`eprintln!("kvs3-engine: FAIL_CONFIG: {context}");`
  - `crates/kvs3-kvcat/src/gc.rs:421`：`"kvs3-kvcat warning: usage {usage:.3} differs from accounted {:+.3} by >5%",`
  - （不存在性）`crates`：grep -rn -i "request-id\\|request_id\\|x-amz-id-2\\|traceparent\\|trace_id" crates/*/src python/kvs3 → 无输出（不记录 RustFS 的 x-amz-request-id，也不向 kvcat 传递任何关联 ID）
  - `dev-docs/kvs3-dev-plan.md:1917`：`结构化日志，统一字段：'ts'、'level'、'instance_id'、'ns_id'、'req_id'（哈希后）、'job_id'、'key'（'k'）、'event'。`
  - `deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:47`：`exec > >(tee -a "$LOG") 2>&1`
- **批复官复核**：逐处阅读确认。一次失败的 GET 无法从 vLLM 请求追到引擎 job、S3 请求与 kvcat 侧的 claim/verify，现场排障只能靠时间相关性，在 16–100 实例规模下不可行；错误路径逐对象打印且无限流。可观测性缺口，medium。
- **批复官证据**：
  - （不存在性）`Cargo.toml`：命令 `grep -n "tracing\\|^log\\|slog\\|env_logger" Cargo.toml crates/*/Cargo.toml` 无输出（exit 1）；`grep -c "eprintln!\\|println!"`：kvcat main.rs 30、snapshot.rs 21、gc.rs 3、reconcile.rs 2、state.rs 1；engine lib.rs 37、put.rs 14、get.rs 2、rdma.rs 1、numa.rs 1
  - `crates/kvs3-engine/src/get.rs:560`：`"kvs3-engine: GET status {} code '{}'; reloading credentials and retrying once",`
  - `crates/kvs3-engine/src/lib.rs:1148`：`eprintln!("kvs3-engine: FAIL_CONFIG: {context}");`
  - `crates/kvs3-engine/src/lib.rs:2875`：`Err(_) => {`
  - （不存在性）`crates`：命令 `grep -rn -i "request-id\\|request_id\\|x-amz-id-2\\|traceparent\\|trace_id" crates/*/src python/kvs3 \| grep -v "RequestId>mocks3"` 无输出
  - `deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:47`：`exec > >(tee -a "$LOG") 2>&1`

### G-ENG-09 [medium] 告警规则、看板、SLO 度量全部缺失：计划列为交付物 D7 与 G3 准入条件，仓库内没有任何对应文件，且多条 SLO/告警在现有指标下无法计算

- **维度 / 类别 / 来源**：工程成熟度 / observability / missed_by_r4；关联：OR-32
- **结论**（确认）：成立：计划把「指标定义、Grafana 看板 JSON、告警规则、运维手册」定义为交付物 D7，G3 准入要求「告警与看板上线」；仓库中只有运维手册，没有任何告警规则、看板或 SLO 记录规则文件。其中 S6 依赖模板下恒为 0 的 dwpd_24h（G-ENG-05），NONE_HASH 不符对应的 none_hash_mismatch 未导出（G-ENG-06），kvcat 没有可用于可用性 SLO 的请求级指标（G-ENG-07）。需更正一点：「调度步 p99」并非完全没有数据来源，lookup 部分可用上游的 lookup_sync_delay 直方图（见 G-ENG-06 的更正）。
- **影响**：生产值守没有可直接导入的告警与看板，每个部署方需要自己从指标名反推阈值；P1 级条件（校验失败、宽限违例、用量超 92%）只能靠人工查看。SLO 没有记录规则，就无法用错误预算来约束发布节奏，也无法证明“业内领先的可用性”。
- **业内做法**：成熟基础设施组件随仓库交付可测试的告警与看板（kube-prometheus、etcd、Ceph 的 monitoring mixin，均带 promtool 规则单测）；SLO 告警采用 Google SRE Workbook 第 5 章的多窗口多燃烧率方法。
- **修复方向**：在 deploy/observability/ 提交 Prometheus 告警与记录规则（含 for、severity、runbook_url）和 Grafana 看板 JSON（收益、链路、正确性、健康四组）；CI 用 promtool check rules 与 promtool test rules 做规则单测；每条告警对应 ops-runbook 的小节与一次演练记录；SLO 采用多窗口多燃烧率告警；先补齐 G-ENG-05/06/07 中缺失的指标。
- **验证方式 / 待实测**：静态：find/grep 结果与 dev-plan §11（1820-1920 行）、G3 清单（2015-2020 行）对照。运行验证：不适用（文件缺失）；落地后以 promtool test rules 的通过与一次告警演练记录作为验收。
- **发现者证据**：
  - `dev-docs/kvs3-dev-plan.md:119`：`| D7 | 可观测性 | 指标定义、Grafana 看板 JSON、告警规则、运维手册 RB-1…RB-6 | T2.15、T4.3 |`
  - `dev-docs/kvs3-dev-plan.md:1901`：`| P1（立即处理） | 校验失败 >0；描述符或 NONE_HASH 不符；用量 >92%；宽限违例 >0 |`
  - `dev-docs/kvs3-dev-plan.md:1913`：`| S6 | 月写入量 ≤ DWPD 预算 | 'kvs3_kvcat_dwpd_24h' 的月累计 |`
  - `dev-docs/kvs3-dev-plan.md:1911`：`| S4 | 冷层可用性 ≥99.5%（不是服务可用的前提） | 'read_ready' 为真的时间占比 |`
  - （不存在性）`.`：find . -iname "*alert*" -o -iname "*grafana*" -o -iname "*dashboard*" -o -iname "*.rules*" -o -iname "*prometheus*"（排除 dev-docs）→ 无文件；docs/*.md 中 grep -i "alert\\|告警规则\\|SLO\\|dashboard\\|grafana" 无对应章节
- **批复官复核**：find 与 grep 确认文件缺失，对照 dev-plan §11.3、§11.4 与 G3 清单属实。生产值守没有可直接导入的告警与看板，P1 级条件只能靠人工查看，也没有记录规则来度量 SLO 与错误预算，无法证明可用性目标。成熟度缺口，medium。
- **批复官证据**：
  - `dev-docs/kvs3-dev-plan.md:119`：`| D7 | 可观测性 | 指标定义、Grafana 看板 JSON、告警规则、运维手册 RB-1…RB-6 | T2.15、T4.3 |`
  - `dev-docs/kvs3-dev-plan.md:1913`：`| S6 | 月写入量 ≤ DWPD 预算 | 'kvs3_kvcat_dwpd_24h' 的月累计 |`
  - （不存在性）`.`：命令 `find . -path ./dev-docs -prune -o \( -iname "*alert*" -o -iname "*grafana*" -o -iname "*dashboard*" -o -iname "*.rules*" -o -iname "*prometheus*" \) -print` 无输出；`grep -n -i "alert\\|告警规则\\|SLO\\|dashboard\\|grafana" docs/*.md` 没有对应章节（只有无关命中）
  - `crates/kvs3-engine/src/lib.rs:1565`：`"none_hash_mismatch".into(),`

### G-ENG-10 [medium] 没有任何模糊测试、sanitizer、并发模型检查、混沌或 soak 测试，CI 没有定时触发；计划 §8.7/§9.2 明确要求，R4 的 OR-31 只提了覆盖率

- **维度 / 类别 / 来源**：工程成熟度 / test / r4_understated；关联：OR-31、OR-23、OR-45、BD-1
- **结论**（确认）：成立：仓库只有例子驱动的单测，没有 cargo-fuzz 目标、proptest、Miri/ASAN/TSAN 作业、loom，也没有计划里的 CH-01…CH-11 混沌用例、1 h nightly soak 与 72 h soak；CI 只在 push 与 pull_request 触发，没有定时任务。unsafe 出现次数我复核为 engine lib.rs 31、rdma.rs 43、slots.rs 9、get.rs 4、numa.rs 4，kvcat dwpd.rs 2，common http1.rs 2，合计 95 处。
- **影响**：越界、数据竞争、解析崩溃、锁中毒一类缺陷没有自动发现手段：R4 自己找到的 OR-23（持锁 panic 使引擎永久失效）与 OR-45（SigV4 解析按字节切片可 panic）都属于模糊测试或 sanitizer 可以直接捕获的类型。kvcat 宕机、存储挂死、用量到 EW 等可用性场景没有回归，行为只能靠人工演练确认；长时间运行下的内存与句柄增长没有任何度量。
- **业内做法**：Rust 网络协议库普遍持续模糊测试（hyper、h2、rustls 在 OSS-Fuzz 上）；tokio 用 loom 做并发模型检查；TiKV 用 fail-rs failpoint、etcd 用 robustness 测试做故障注入；这些都与发布门禁绑定。
- **修复方向**：① cargo-fuzz 目标：HTTP/1.1 响应解析（含 Range/分块/截断）、ListObjects/DeleteObjects XML、SigV4 解析、snapfmt 解码、WAL/state 解码、kvcat 各路由 JSON；nightly 每目标至少 10 CPU 分钟并持久化语料。② slots.rs、presence、key 模块跑 Miri；引擎测试增加 ASAN 与 TSAN 作业；control/队列等锁序关键代码用 loom。③ tier-1 混沌套件实现 CH-01…CH-11（mocks3 故障规则 + 对真实 kvcat 进程 kill -9/SIGSTOP）。④ nightly 1 h soak（RSS、fd、线程数有界），发布前 72 h。⑤ ci.yml 增加 schedule 触发。
- **验证方式 / 待实测**：静态：ci.yml 全文、上述 grep/find、dev-plan §8.7（1705-1721 行）、§9.2（1752-1758 行）、G2 清单（2005-2012 行）。运行验证：不适用（缺失项）；落地后以 nightly 作业记录与语料库增长作为验收。
- **发现者证据**：
  - `.github/workflows/ci.yml:6`：`pull_request:`
  - （不存在性）`.github/workflows/ci.yml`：grep -n "schedule\\|cron\\|workflow_dispatch" .github/workflows/ci.yml → 无输出（没有 nightly）
  - （不存在性）`.`：grep -rn -i "proptest\\|quickcheck\\|loom\\|miri\\|criterion\\|cargo fuzz\\|libfuzzer\\|arbitrary" Cargo.toml crates/*/Cargo.toml .github ci → 无输出；find . -type d \( -name fuzz -o -name perf -o -name soak -o -name chaos \) → 无目录
  - `dev-docs/kvs3-dev-plan.md:1756`：`契约测试（main nightly）；'slots.rs' fuzz 10 min；`
  - `dev-docs/kvs3-dev-plan.md:1715`：`| CH-06 | kvcat 宕机 | 'kill -9' 或 'SIGSTOP' kvcat | 同左 | 读照常；claim 降级；GC 暂停；超过 10 min 自动停写 |`
  - （不存在性）`tests`：grep -rn -i "ch_\?0[0-9]\\|chaos\\|soak\\|PER-0" tests/ benches/（*.py、*.sh）→ 无输出（没有对应的自动化用例）
  - `crates/kvs3-engine/src/slots.rs:35`：`unsafe impl Sync for SlotRegion {}`
  - （不存在性）`crates`：grep -c "unsafe"：engine lib.rs 31、rdma.rs 43、slots.rs 9、get.rs 4、numa.rs 4；kvcat dwpd.rs 2；common s3/http1.rs 2（合计 95 处出现）
- **批复官复核**：引擎用裸指针直接写 vLLM 的主层共享内存并经 dlopen 调用 C API，同时维护约 4K 行的手写 HTTP/1.1 客户端、SigV4、二进制快照与 WAL 解码器；对这些代码没有任何模糊测试、sanitizer 或并发模型检查。R4 自己找到的 OR-23（持锁 panic）与 OR-45（SigV4 按字节切片可 panic）都属于这类工具可以直接捕获的缺陷。kvcat 宕机、存储挂死、用量到 EW 等可用性场景没有自动回归。medium。
- **批复官证据**：
  - `.github/workflows/ci.yml:6`：`pull_request:`
  - （不存在性）`.`：命令 `grep -n "schedule\\|cron\\|workflow_dispatch" .github/workflows/ci.yml` 无输出（exit 1）；`grep -rn -i "proptest\\|quickcheck\\|loom\\|miri\\|criterion\\|cargo fuzz\\|libfuzzer\\|arbitrary" Cargo.toml crates/*/Cargo.toml .github ci` 无输出（exit 1）；`find . -type d \
  - `dev-docs/kvs3-dev-plan.md:1756`：`契约测试（main nightly）；'slots.rs' fuzz 10 min；`
  - `dev-docs/kvs3-dev-plan.md:1715`：`| CH-06 | kvcat 宕机 | 'kill -9' 或 'SIGSTOP' kvcat | 同左 | 读照常；claim 降级；GC 暂停；超过 10 min 自动停写 |`
  - `crates/kvs3-engine/src/slots.rs:35`：`unsafe impl Sync for SlotRegion {}`

### G-ENG-11 [medium] 没有任何性能回归门禁：计划的 PER-01…PER-05 未自动化，现有基准默认 64×1 MiB、取 3 轮最小值、无阈值；R4 的 OR-26 只指出结果过期与测量污染

- **维度 / 类别 / 来源**：工程成熟度 / test / r4_understated；关联：OR-26、OR-32
- **结论**（确认）：成立：仓库没有任何带判定的性能测试——PER-01、PER-03、PER-05 没有自动化；g0_quick.sh 只执行连通性检查；run_g0.sh 是不带判定的命令模板；loopback_bench 默认 64 个 1 MiB 对象、对 mocks3 回环、取 3 轮最小值、只在有失败时返回非 0；kvcat 的规模 profile 默认 N=100k、4 个用例均 #[ignore] 且只断言功能正确、不设性能阈值；结果目录被忽略；ci.yml 不含任何 bench 或 perf 步骤。与 OR-26 属同一根因的两个侧面（数字无效、无门禁），应合并实施。
- **影响**：执行效率是本项目的第一优先级，但任何热路径回归（引擎每对象开销、Python 每 key 开销、kvcat 在百万对象下的快照与持久化）都不会被拦截。现有基准的统计意义也很弱：每轮只传 64 MiB，按 4–6 GiB/s 计约 11–16 ms，取 3 轮最小值，无法分辨 5% 量级的回归；行大小 1 MiB 与生产的 16–20 MiB 相差 16–20 倍；经 mocks3 的结果由服务端双重拷贝主导（R4 已指出）。“业内领先的性能”目前既无法证明也无法守住。
- **业内做法**：性能敏感的基础设施项目把基准作为持续门禁并归档历史（Rust 编译器的 perf.rust-lang.org、TiKV 与 ScyllaDB 的持续基准、criterion 的统计回归检测）；方法上要求稳态时长、分位数与固定环境。
- **修复方向**：① 引擎级基准：对进程内零拷贝的 sink/source 服务器（不是 mocks3），行大小 1/16/20 MiB，稳态至少 30 s，输出 GB/s、CPU 秒/GiB、p50/p99/p99.9、每对象分配次数。② 调度线程微基准：真实 _native 下 1024/2048 key 的 lookup、submit_load、get_finished_jobs 的 ns/key。③ kvcat 规模基准：1M 与 10M 对象下的快照构建、delta、report、持久化、重启恢复时间。④ 阈值入库（JSON），nightly 在固定裸机 runner（CPU 隔离、固定频率）上运行，超出经噪声标定的容差（如 3%）即失败；结果连同 commit 与配置哈希归档。⑤ 档位 2 nightly 用 warp 与真实 RustFS 判定 PER-01/PER-05。
- **验证方式 / 待实测**：静态：benches/ 全部 4 个文件、profile_tests.rs:1-125、ci.yml、dev-plan §8.6（1686-1692 行）。运行验证：对同一构建连续运行 loopback_bench 10 次，统计 get_gib_s 的变异系数，用以说明当前方法能分辨的最小回归幅度。
- **发现者证据**：
  - `dev-docs/kvs3-dev-plan.md:1688`：`| PER-01 | 单实例 GET 吞吐 | ≥10 GB/s |`
  - `dev-docs/kvs3-dev-plan.md:1690`：`| PER-03 | 调度步开销 | 调度步 p99 相对基线回归 <2%（档位 1 可初判，档位 2 判定） |`
  - `benches/loopback_bench.py:168`：`ap.add_argument("--row-bytes", type=int, default=1 << 20)`
  - `benches/loopback_bench.py:208`：`get_best = min(get_times)`
  - `benches/loopback_bench.py:234`：`return 0 if put_fail == 0 and get_fail == 0 else 1`
  - `benches/g0_quick.sh:5`：`exec "$ROOT/tests/env/tier2.sh" check`
  - `crates/kvs3-kvcat/src/profile_tests.rs:20`：`.unwrap_or(100_000)`
  - `.gitignore:9`：`benches/results/`
- **批复官复核**：执行效率是本项目的第一优先级，但任何热路径回归（引擎每对象开销、Python 每键开销、kvcat 在百万对象下的快照与持久化）都不会被拦截。现有基准每轮只传 64 MiB，按 4–6 GiB/s 计约 11–16 毫秒，取 3 轮最小值无法分辨 5% 量级的回归。业内领先的性能目前既无法证明也无法守住。medium。
- **批复官证据**：
  - `dev-docs/kvs3-dev-plan.md:1688`：`| PER-01 | 单实例 GET 吞吐 | ≥10 GB/s |`
  - `dev-docs/kvs3-dev-plan.md:1690`：`| PER-03 | 调度步开销 | 调度步 p99 相对基线回归 <2%（档位 1 可初判，档位 2 判定） |`
  - `benches/loopback_bench.py:234`：`return 0 if put_fail == 0 and get_fail == 0 else 1`
  - `benches/loopback_bench.py:208`：`get_best = min(get_times)`
  - `benches/g0_quick.sh:5`：`exec "$ROOT/tests/env/tier2.sh" check`
  - `crates/kvs3-kvcat/src/profile_tests.rs:20`：`.unwrap_or(100_000)`

### G-ENG-12 [medium] 交付的部署形态里 vLLM 进程无人监管：容器 PID 1 是空转的 hold，vLLM 由 `docker exec -d` 或 nohup 启动，没有健康检查与自动重启，日志每次启动被截断且无轮转

- **维度 / 类别 / 来源**：工程成熟度 / availability / missed_by_r4；关联：OR-34、OR-36
- **结论**（确认）：成立：仓库只为 kvcat 与 RustFS 提供了 systemd 单元。Docker 形态下容器 PID 1 是 kvs3 hold（只回收子进程并转发终止信号，不重启 vLLM），vLLM 由 docker exec -d 启动，容器的 --restart unless-stopped 只重启 hold；裸机形态用 nohup；镜像没有 HEALTHCHECK；kvs3-serve 每次启动截断日志（README 明示这是为了运行日志检查）且运行期间无限追加、无轮转。
- **影响**：EngineCore 崩溃（OOM、R4 的 OR-23 所述的 PanicException、驱动错误）后实例一直下线，直到有人手工再次执行 serve；恢复时间等于人工响应时间加模型加载时间。崩溃现场日志在重启时被清空，事后无法定位。日志无轮转，卷写满后还会触发 G-ENG-08 所述的阻塞。对 N=4–16（目标 100）实例的舰队，这种形态无法满足可用性目标。
- **业内做法**：生产推理服务由监管器运行并带探针：vLLM 官方的 Kubernetes/Helm 部署文档（docs.vllm.ai 的 deployment/k8s 与 production-stack）使用 liveness/readiness 探针；systemd 服务使用 Restart= 与 sd_notify 就绪通知。
- **修复方向**：① 提供受监管的部署工件：vLLM 实例的 systemd 模板单元（Restart=on-failure、ExecStartPre 运行 kvs3-lint、就绪探测）以及 Kubernetes 清单/Helm chart（liveness 与 readiness 探针、资源与 /dev/shm 配置、preStop 先 drain）。② 镜像提供前台模式：`kvs3 serve` 作为 PID 1（exec vllm），加入 HEALTHCHECK。③ 日志改为追加并带轮转（或直接输出到 stdout 交给容器运行时），保留崩溃前日志。
- **验证方式 / 待实测**：静态：Dockerfile:121-123，rootfs/usr/local/bin/kvs3 的 _cmd_hold，kvs3-serve 全文，docker/README.md:68-130，install-deploy.md:290-312，deploy/ 目录清单。运行验证：按 README 启动后 kill -9 vLLM 的 EngineCore，观察是否有任何机制将其拉起，并检查再次 serve 后上一轮日志是否还在。
- **发现者证据**：
  - `deploy/docker/Dockerfile:123`：`CMD ["hold"]`
  - `deploy/docker/README.md:122`：`docker exec -d kvs3-a kvs3 serve`
  - `deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:46`：`: > "$LOG"`
  - `deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:47`：`exec > >(tee -a "$LOG") 2>&1`
  - `docs/install-deploy.md:301`：`nohup /opt/deepseek/venv/bin/vllm serve /opt/deepseek/models/DeepSeek-R1-Distill-Qwen-1.5B`
  - （不存在性）`deploy`：grep -rn "HEALTHCHECK\\|healthcheck\\|logrotate\\|rotate" deploy/ docs/ → 无输出；deploy/vllm 下只有 JSON 模板，没有 vLLM 的 systemd 单元；find 未发现任何 k8s/helm/compose 清单（仓库内 YAML 只有两份 CI 文件）
- **批复官复核**：我读了 kvs3 CLI 的 _cmd_hold（只 waitpid 与信号转发）与 kvs3-serve 全文。EngineCore 崩溃后实例一直下线，直到有人手工再次执行 serve；崩溃现场日志在重启时被清空。对 4–16（目标 100）实例的舰队，这种形态无法支撑可用性目标。进程监管属于部署工件的职责，影响有界，medium。
- **批复官证据**：
  - `deploy/docker/Dockerfile:123`：`CMD ["hold"]`
  - `deploy/docker/README.md:122`：`docker exec -d kvs3-a kvs3 serve`
  - `deploy/docker/README.md:72`：`docker run -d --name kvs3-a --restart unless-stopped`
  - `deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:46`：`: > "$LOG"`
  - `docs/install-deploy.md:301`：`nohup /opt/deepseek/venv/bin/vllm serve /opt/deepseek/models/DeepSeek-R1-Distill-Qwen-1.5B`
  - （不存在性）`deploy`：命令 `grep -rn "HEALTHCHECK\\|healthcheck\\|logrotate\\|rotate" deploy/ docs/` 无输出（exit 1）；deploy/vllm 下只有 JSON 模板，没有 vLLM 的 systemd 单元或编排清单

### G-ENG-13 [medium] 关键运维流程缺失：kvcat 令牌轮换需要全舰队重启；元数据 state-latest 原地覆盖且无备份/恢复流程；加载失败的 namespace 无处置手册

- **维度 / 类别 / 来源**：工程成熟度 / operability / missed_by_r4；关联：OR-10、OR-11、OR-39、OR-08
- **结论**（确认）：成立：(1) kvcat 只接受一个数据面令牌（启动时从文件读入），引擎只在首次创建 KvcatClient 时读取一次且客户端对 401 没有任何重载处理，轮换令牌必须同时重启 kvcat 与全部 vLLM 实例；(2) 权威元数据 state-latest.zst 每次全量持久化都被原地覆盖，bucket-init 对 meta 桶只建桶、不开版本化，没有历史代，也没有备份与恢复手册；(3) 加载失败的 namespace 此后永不持久化，文档没有处置步骤；(4) 停机全量持久化固定 30 秒超时。「百万对象下 30 秒是否够用」未经测量。
- **影响**：令牌泄露或例行轮换意味着控制面中断加 N 个实例的模型重载（N=16 时即 16 次分钟级重启）；现实后果是令牌长期不换。一次写坏的 state（代码缺陷或 OR-39 所述的旧版本降级回写）没有上一代可回退：legacy 对象可由 LIST kv/ 重新收编，但 segment 内的块索引不可恢复（OR-11），等同于冷缓存整体丢失。加载失败的 namespace 会长期处于“只在内存、不落盘”的状态而无人知晓（指标只有 persisted_load_errors_total）。百万对象规模下 30 s 内完成全量持久化是否可行未经测量（OR-08）。
- **业内做法**：控制面存储提供快照备份与恢复演练（etcd 的 etcdctl snapshot save/restore 与灾备文档）；凭据轮换采用新旧并行窗口（Kubernetes ServiceAccount 令牌轮换、Vault 的滚动凭据）。
- **修复方向**：① kvcat 支持同时接受新旧两个数据面令牌（轮换窗口），引擎在 401 时重读 catalog_token_file 并重试一次，或按文件 mtime 定期重载（与 S3 凭据的做法一致）；文档给出不停机轮换步骤。② state 持久化保留最近 K 代（state-<seq>.zst + latest 指针）或开启 meta 桶版本化并配置非当前版本保留期；提供 `kvcat restore --ns --generation` 与演练记录，定义并测量 RTO（如 10M 对象重启 ≤30 s）。③ 为 failed-load namespace 提供处置手册与管理接口（隔离、从上一代恢复、从 LIST 重建），并导出 failed_namespaces 指标。④ 停机持久化超时按状态规模配置，并在 systemd 中设置匹配的 TimeoutStopSec。
- **验证方式 / 待实测**：静态：lib.rs:1824-1845、2055-2066，kvcat_client.rs:79-110，kvcat config.rs:315-324，api.rs:57-86，snapshot.rs:357-398、410-436、1054-1150，main.rs:449-477，bucket-init.sh:174-177，文档 grep。运行验证：替换 kvcat.token 后重启 kvcat，观察各实例 catalog_lag_seconds 是否持续增长直至重启 vLLM；向 state-latest.zst 写入损坏内容后重启 kvcat，记录恢复路径与数据损失。
- **发现者证据**：
  - `crates/kvs3-engine/src/lib.rs:2062`：`let token = load_catalog_token(&inner.cfg)?;`
  - `crates/kvs3-kvcat/src/config.rs:143`：`pub auth_token: Option<String>,`
  - （不存在性）`crates/kvs3-engine/src/kvcat_client.rs`：grep -n "401\\|Unauthorized\\|unauthorized" crates/kvs3-engine/src/kvcat_client.rs → 无输出（客户端对 401 没有重载令牌的处理）
  - `crates/kvs3-kvcat/src/snapshot.rs:383`：`&state_key(&state.cfg.s3_bucket, ns),`
  - `deploy/rustfs/bucket-init.sh:177`：`create_bucket "$META_BUCKET"`
  - `crates/kvs3-kvcat/src/snapshot.rs:365`：`"ns {ns} failed to load; refusing to overwrite persisted state"`
  - `docs/ops-runbook.md:85`：`persist rewrites state-latest and clears the WAL. Do not manually delete state-latest to`
  - （不存在性）`docs`：grep -n -i "restore\\|恢复流程\\|备份\\|rotat\\|轮换" docs/ops-runbook.md docs/install-deploy.md docs/migration-r3.md deploy/README.md → 只有 3 行无关命中（segmap 的 restore kvcat、测试环境配置备份、旧 _epoch.json 备份）；grep -n "failed-load\\|failed to load" docs/*.md → 无输出
- **批复官复核**：逐处核对成立。令牌泄露或例行轮换意味着控制面中断加 N 个实例的模型重载；一次写坏的 state 没有上一代可回退（legacy 对象可由 LIST 重新收编，segment 内的块索引不可恢复，见 OR-11）；加载失败的 namespace 会长期只在内存而无人知晓。运维成熟度缺口，medium。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:2062`：`let token = load_catalog_token(&inner.cfg)?;`
  - （不存在性）`crates/kvs3-engine/src/kvcat_client.rs`：命令 `grep -n "401\\|Unauthorized\\|unauthorized" crates/kvs3-engine/src/kvcat_client.rs` 无输出（exit 1）
  - `crates/kvs3-kvcat/src/config.rs:143`：`pub auth_token: Option<String>,`
  - `crates/kvs3-kvcat/src/snapshot.rs:383`：`&state_key(&state.cfg.s3_bucket, ns),`
  - `deploy/rustfs/bucket-init.sh:177`：`create_bucket "$META_BUCKET"`
  - `crates/kvs3-kvcat/src/snapshot.rs:365`：`"ns {ns} failed to load; refusing to overwrite persisted state"`

### V-ENG-1-A2 [medium] CI 结果没有被当作合并门禁：main 无分支保护、无 PR，14 次 push 全部在红灯下直推；HEAD 的首个失败步骤已变成 clippy

- **维度 / 类别 / 来源**：工程成熟度 / build / missed_by_r4；关联：OR-01；第二轮 BD-1
- **结论**（确认）：事实成立并经我独立复取：main 分支未受保护（protected 为 false，required_status_checks 的 enforcement_level 为 off），仓库没有任何 PR（pulls?state=all 返回空数组），14 次运行全部由 push 触发且全部失败；仅新增文档的 #14 在 clippy 失败而 Rust 代码相同的 #13 通过。严重度我定为 medium：这是仓库设置层面的强制缺口，其后果通过 OR-01（high）体现，两者应作为同一个 P0 工作包实施——只修 CI 而不加强制，红灯仍可被忽略。#14 失败的根因（新 stable 的 lint 或网络失败）未见日志，属推断。
- **影响**：即使按 R4 的建议修好 CI，没有强制机制它仍然可以被忽略；同时任何工具链或网络波动都会让 CI 再次变红并被习惯性无视。这是工程成熟度里杠杆最大的一个缺口：后续所有门禁（契约、覆盖率、基准回归）都依赖它。
- **业内做法**：RustFS 把必需检查收敛为一个聚合门禁，并让它 fail-closed：“`scripts/ci_gate.py verify` rejects missing jobs, unexpected jobs, failure, cancellation, and unexpected skips”（rustfs-1.1.0:docs/testing/ci-gates.md:27）；其 workflow 中的 action 以 commit SHA 固定（.github/workflows/nightly-rdma.yml）。
- **修复方向**：(1) 先让 CI 变绿（见 OR-01 的修复），固定 Rust 工具链并缓存依赖。(2) 对 main 启用分支保护：必须经 PR 合并，必须通过一个聚合的必需检查，禁止直推和强推。(3) 聚合检查对缺失的 job、非预期的 skip 一律判失败。(4) 加一个定时运行，监控门禁自身的健康（连续失败即告警），并用单独的非阻塞任务跟踪最新 stable 的 clippy。
- **验证方式 / 待实测**：运行时事实来自 GitHub 公共 API（分支保护状态、运行列表、各 job 的步骤结论、失败注解、PR 列表），于 2026-12-25 取得。未能确定的只有 #14 clippy 失败的具体原因，需要登录查看日志或在最新 stable 上本地复现。
- **发现者证据**：
  - （外部）https://api.github.com/repos/ipconfiger/pkvrfs/branches/main："protected": false
  - （外部）https://api.github.com/repos/ipconfiger/pkvrfs/actions/workflows/ci.yml/runs?per_page=10："event": "push"
  - （外部）https://api.github.com/repos/ipconfiger/pkvrfs/check-runs/159836474651/annotations：Process completed with exit code 101.
  - `.github/workflows/ci.yml:13`：`- uses: dtolnay/rust-toolchain@stable`
  - `dev-docs/kvs3-dev-plan.md:1748`：`合并需要至少 1 名评审人批准`
- **批复官复核**：分支保护与 PR 记录不在代码里，只能由 GitHub API 核实，我已逐项复取。从 2026-12-22 到 12-25 的全部功能提交（RDMA GET/PUT、kvcat WAL、segment 合并等）都是在 CI 失败的状态下直接进入 main 的。按量表它本身不直接造成运行时后果，故单列为 medium，但它是后续所有门禁（契约、覆盖率、基准回归）生效的前提。
- **批复官证据**：
  - （外部）https://api.github.com/repos/ipconfiger/pkvrfs/branches/main："protected":false
  - （外部）https://api.github.com/repos/ipconfiger/pkvrfs/pulls?state=all&per_page=5：[]
  - （外部）https://api.github.com/repos/ipconfiger/pkvrfs/actions/workflows/ci.yml/runs?per_page=30："total_count":14
  - （外部）https://api.github.com/repos/ipconfiger/pkvrfs/actions/runs/51705395655/jobs："name":"Rust clippy","status":"completed","conclusion":"failure"
  - `.github/workflows/ci.yml:13`：`- uses: dtolnay/rust-toolchain@stable`

### V-ENG-1-A3 [medium] mocks3/MemoryStore 不能作为性能或 soak 后端：全局锁内做整对象拷贝和 MD5，覆盖写永久保留旧版本，--data-dir 模式每次写都全量 JSON 落盘

- **维度 / 类别 / 来源**：工程成熟度 / test / r4_understated；关联：OR-26、OR-41
- **结论**（确认）：成立：mocks3 的整个存储是一把全局 Mutex；GET 与 HEAD 在锁内克隆整个对象；PUT 在锁内克隆旧版本、对整个 body 算 MD5、再克隆一次，并把每次写的旧版本留在 writes 里；带 --data-dir 时（tier1.sh 的默认方式，e2e 夹具也这样启动）每次 PUT 与 DELETE 都在请求路径上克隆全部对象、序列化成一个 JSON 文件并 fsync，body 是 Vec<u8>，按 JSON 数字数组输出。「20 MiB 对象约 71 MiB JSON、前 100 个对象累计约 350 GiB 写入」是按字节值均匀分布的算术估算（每字节约 3.57 个字符）。本条是 OR-26 的根因细化，应合并：性能与 soak 需要独立的零拷贝后端或真实 RustFS。
- **影响**：以 mocks3 为后端的任何吞吐数字都主要反映 mock 自身：PUT 被单线程 MD5 限制在约 0.5GiB/s（开发者文档自己也这样记录），GET 的并发被持锁 memcpy 串行化。带持久化时，每次写的代价与存储总量成正比：一个字节序列化成 JSON 平均约 3.57 个字符（1 位数 10 个、2 位数 90 个、3 位数 156 个，再加逗号），20MiB 的对象约 71MiB；存到第 N 个对象时一次 PUT 要写约 71×N MiB，前 100 个对象累计约 71×5050 MiB，约 350GiB。所以 tier-1 环境在真实行大小下无法承担计划 §8.8 要求的 soak 和混沌测试。覆盖写密集的基准还会让 mocks3 内存持续增长。
- **业内做法**：RustFS 用独立的每日基准 workflow 跟踪热点路径并与上一次结果对比（rustfs-1.1.0:.github/workflows/hotpath-recurring-benchmark.yml:15-16：“Each run is compared with the previous one; regressions are reported, not failed”），S3 端到端压测通常用 warp 这类专用工具对真实服务端进行（本仓库 benches/run_g0.sh 也是这个思路）。
- **修复方向**：(1) 把正确性 mock 和性能后端分开：性能基准使用零拷贝的专用服务器或真实 RustFS（见 OR-26）。(2) mocks3 自身改进：对象体用引用计数共享（GET 不拷贝）；按桶或键分片加读写锁；ETag 在锁外计算，并可切换为轻量算法；writes 改成只保留最近 N 条的有界环；持久化改成按对象的文件或追加日志，使用二进制或 base64，并移出请求路径。(3) 在 mocks3 的 /_mock/stats 里暴露服务端耗时分解，让基准能扣除 mock 的开销。
- **验证方式 / 待实测**：静态：逐行阅读 MemoryStore 的 put_sync/get_sync/snapshot、MockStore 的 put/save 和 persist::save_snapshot，确认锁的作用域和每一处拷贝。JSON 膨胀系数是按字节值均匀分布做的算术估算。运行时确认：对 mocks3 做 perf top；带 --data-dir 连续 PUT 20MiB 对象，记录单次 PUT 耗时随对象数的增长。
- **发现者证据**：
  - `crates/kvs3-common/src/s3/memory.rs:72-74`：`let prev = st.objects.get(&map_key).cloned();`
  - `crates/kvs3-common/src/s3/memory.rs:83-93`：`st.objects.insert(map_key, obj.clone());`
  - `crates/kvs3-common/src/s3/memory.rs:96-103`：`.cloned()`
  - `crates/kvs3-mocks3/src/store.rs:199-200`：`self.save();`
  - `crates/kvs3-mocks3/src/persist.rs:13-18`：`let data = serde_json::to_vec(snap).map_err(|e| e.to_string())?;`
  - `tests/env/tier1.sh:59`：`nohup "$MOCKS3" --listen "$MOCKS3_LISTEN" --data-dir "$DIR/data" --access-key "$AK" --secret-key "$SK" >"$DIR/mocks3.log" 2>&1 &`
- **批复官复核**：逐行阅读 MemoryStore 的 put_sync/get_sync/snapshot、MockStore 的 put/save 与 persist::save_snapshot，锁作用域与每一处拷贝属实。以 mocks3 为后端的任何吞吐数字都主要反映 mock 自身，带持久化时单次写的代价与存储总量成正比，tier-1 环境在真实行大小下无法承担计划要求的 soak 与混沌测试。它只影响测试与度量能力，medium。
- **批复官证据**：
  - `crates/kvs3-common/src/s3/memory.rs:74`：`let prev = st.objects.get(&map_key).cloned();`
  - `crates/kvs3-common/src/s3/memory.rs:84`：`etag: md5_hex(&obj.body),`
  - `crates/kvs3-common/src/s3/memory.rs:102`：`.cloned()`
  - `crates/kvs3-mocks3/src/store.rs:200`：`self.save();`
  - `crates/kvs3-mocks3/src/persist.rs:13`：`let data = serde_json::to_vec(snap).map_err(|e| e.to_string())?;`
  - `tests/env/tier1.sh:59`：`nohup "$MOCKS3" --listen "$MOCKS3_LISTEN" --data-dir "$DIR/data" --access-key "$AK" --secret-key "$SK" >"$DIR/mocks3.log" 2>&1 &`

### V-ENG-1-A4 [medium] “IAM 权限矩阵” 是测试文件内自写的策略求值器，路径硬编码；mocks3 不执行 IAM，tier-1 下引擎与 kvcat 共用同一个凭据

- **维度 / 类别 / 来源**：工程成熟度 / test / earlier_review_residual；关联：OR-03；第二轮 TS-3；优势 5
- **结论**（确认）：成立：所谓 IAM 权限矩阵是 tests/mocks3/test_mocks3.py 里的 Python 函数对 deploy/iam/*.json 求值，只检查测试作者手写的几条路径（没有 seg/、wal/、snap-latest、_epoch.json、_kvs3_probe_write）；mocks3 进程不加载策略、只接受一组凭据，harness 启动的 kvcat 与引擎使用同一个 TEST_AK。与 V-ENG-2-A3 是同一问题（第一轮 TS-3 的遗留），应合并为一条；R4 优势 5 中「mocks3 含 IAM 权限矩阵」的表述不准确。
- **影响**：IAM 模板与实际存储布局的任何漂移都不会被仓库测试发现。OR-03（模板缺 seg/*、缺 kvcat-meta 的 DeleteObject 等）就是这样漏掉的：引擎和 kvcat 实际会读写的键族没有一处在最小权限下被执行过，测试里的路径清单也不会随代码更新。
- **业内做法**：对象存储项目通常用同一套语义用例同时约束实现与替身，例如 RustFS 在 PR 上运行 S3 兼容性套件（rustfs-1.1.0:docs/testing/ci-gates.md 的 “S3 Implemented Tests” 一行）。
- **修复方向**：(1) 让 mocks3 支持多账号并按账号加载 deploy/iam 下的策略；harness 给引擎和 kvcat 分配不同账号，使 e2e（含 segment、WAL 清理、ns 回收路径）在最小权限下运行，越权即 403。(2) 路径矩阵由代码生成：从 kvs3-common 的键构造函数导出全部对象键族，测试逐族断言允许或拒绝；新增键族而没有对应策略时测试失败。(3) nightly 在真实 RustFS 上用模板创建账号，重跑同一套用例。
- **验证方式 / 待实测**：静态：通读 test_mocks3.py 确认第一个用例不使用 mocks3 fixture；grep mocks3 源码确认没有策略逻辑；阅读 main.rs 的参数解析与 harness 的 kvcat 配置。不需要运行时测量。
- **发现者证据**：
  - `tests/mocks3/test_mocks3.py:57-60`：`def policy_allows(policy: dict, action: str, resource: str, context: dict | None = None) -> bool:`
  - `tests/mocks3/test_mocks3.py:102-103`：`assert policy_allows(inst, "s3:GetObject", _arn("kv-tier1", "kv/ns/aa/bb/ab-g0.kv"))`
  - （不存在性）`crates/kvs3-mocks3/src`：命令 `rg -n -i 'iam\|policy' crates/kvs3-mocks3/src` 无输出（exit 1）。mocks3 只接受一组 --access-key/--secret-key（main.rs:34-35、56-67），鉴权只有 SigV4 验签（api.rs:123-150）。
  - `tests/support/harness.py:207-208`：`f'access_key = "{TEST_AK}"\n'`
- **批复官复核**：通读 test_mocks3.py 与 mocks3 源码确认。IAM 模板与实际存储布局的任何漂移都不会被仓库测试发现，OR-03 的全部缺口与写熔断探针键正是这样漏掉的。测试缺口，medium。
- **批复官证据**：
  - `tests/mocks3/test_mocks3.py:57`：`def policy_allows(policy: dict, action: str, resource: str, context: dict | None = None) -> bool:`
  - （不存在性）`crates/kvs3-mocks3/src`：命令 `rg -n -i 'iam\|policy' crates/kvs3-mocks3/src` 无输出（exit 1）
  - `crates/kvs3-mocks3/src/api.rs:148`：`Err(_) => Err(s3_error(403, "AccessDenied", None)),`
  - `tests/support/harness.py:264`：`"trust_client_hints": "all",`

### V-ENG-2-A3 [medium] IAM 契约覆盖是自证的：求值器不接入 mocks3，断言的 meta 路径代码并不使用；策略、README、迁移文档与测试共同描述了一个未实现的布局

- **维度 / 类别 / 来源**：工程成熟度 / test / earlier_review_residual；关联：OR-03、OR-04；第一、二轮 TS-3、R2-10、R2-12
- **结论**（确认）：成立，与 V-ENG-1-A4 是同一问题，应合并：权限矩阵在 Python 里对 JSON 求值，mocks3 不执行任何策略，engine 与 e2e 套件从不在最小权限下运行；矩阵断言的 meta 对象路径（kvcat-meta 桶下的 kv-tier1/ns-1/state-latest.zst）与代码实际写入的路径（kvcat-meta/kv-tier1/<ns>/state-latest.zst）不同；kvcat-policy.json:52、instance-policy.json:41、deploy/iam/README.md:27-28 与 docs/migration-r3.md:12-14 共同描述了一个代码未实现的布局，真实布局之所以可用，是因为被称作 legacy 的 kvcat-meta/kvcat-meta/* 通配恰好跨 / 覆盖了它。
- **影响**：任何键布局或动作的变更（R3 新增的 seg/、WAL 分段删除、写探针键、legacy epoch 回退）都不会被仓库测试拦截——OR-03 的全部缺口与 V-ENG-2-A1 正是这样漏出的。R4 优势 5 中“mocks3 含 IAM 权限矩阵”的表述因此偏乐观。策略中的死授权偏离最小权限。
- **业内做法**：AWS 提供 iam simulate-custom-policy 与 Access Analyzer 做策略回归；MinIO 与 RustFS 自身的 e2e 用真实受限用户跑 S3 测试，而不是对策略文档做文本断言。
- **修复方向**：mocks3 增加按 access key 绑定策略文件的鉴权，语义与 RustFS 对齐（通配跨 /、先鉴权后查对象、缺失对象的 404/403 规则、DeleteObjects 逐 key 报错）；harness 默认用实例与 kvcat 两个账号分别启动引擎与 kvcat；契约测试从 kvs3-common 的键构造函数枚举真实路径生成用例，不再手写路径；nightly 在真实 RustFS 上用 IAM 用户重放；清理死授权并把四处文档统一为代码中的布局。
- **验证方式 / 待实测**：静态：test_mocks3.py:23-134、test_deploy_contract.py:62-72、crates/kvs3-mocks3/src 全目录 grep、snapshot.rs:17-35 与 931、R3_REMEDIATION_2026-12-22.md:45-47。运行时：给 mocks3 接入策略后重跑 tests/engine 与 tests/e2e，预期在 kvcat 启动（_epoch.json）、全量持久化（WAL 删除）与写熔断恢复处失败。
- **发现者证据**：
  - `tests/mocks3/test_mocks3.py:131`：`assert policy_allows(kvcat, "s3:GetObject", _arn("kvcat-meta", "kv-tier1/ns-1/state-latest.zst"))`
  - `crates/kvs3-kvcat/src/snapshot.rs:22`：`format!("kvcat-meta/{bucket}/{ns}/state-latest.zst")`
  - `deploy/iam/kvcat-policy.json:52`：`"arn:aws:s3:::kvcat-meta/kv-*/*"`
  - `crates/kvs3-mocks3/src/api.rs:148`：`Err(_) => Err(s3_error(403, "AccessDenied", None)),`
  - （不存在性）`crates/kvs3-mocks3/src`：grep -rn "policy\\|Policy\\|iam" crates/kvs3-mocks3/src → 无输出（exit 1）：mock 服务端不加载、不执行任何策略
  - `tests/contract/test_deploy_contract.py:71`：`assert any("_epoch/" in r for r in resources)`
  - `dev-docs/R3_REMEDIATION_2026-12-22.md:46`：`bucket-init 脚本的 1.0.7 兼容分支与 IAM/最小权限契约由本地 'tests/mocks3'、'tests/contract'`
  - `docs/migration-r3.md:12`：`- 持久化快照/状态：'<meta-bucket>/<s3_bucket>/<ns>/snap-latest' 与`
- **批复官复核**：逐项核对属实。任何键布局或动作的变更（seg/、WAL 分段删除、写探针键、legacy epoch 回退）都不会被仓库测试拦截。测试缺口，medium。
- **批复官证据**：
  - `tests/mocks3/test_mocks3.py:131`：`assert policy_allows(kvcat, "s3:GetObject", _arn("kvcat-meta", "kv-tier1/ns-1/state-latest.zst"))`
  - `crates/kvs3-kvcat/src/snapshot.rs:22`：`format!("kvcat-meta/{bucket}/{ns}/state-latest.zst")`
  - `deploy/iam/kvcat-policy.json:52`：`"arn:aws:s3:::kvcat-meta/kv-*/*"`
  - （不存在性）`crates/kvs3-mocks3/src`：命令 `rg -n -i 'iam\|policy' crates/kvs3-mocks3/src` 无输出（exit 1）
  - `tests/contract/test_deploy_contract.py:71`：`assert any("_epoch/" in r for r in resources)`
  - `dev-docs/R3_REMEDIATION_2026-12-22.md:46`：`bucket-init 脚本的 1.0.7 兼容分支与 IAM/最小权限契约由本地 'tests/mocks3'、'tests/contract'`

### G-EFFD-04 [medium] 读调度没有作业级排序与可行性判断：派发即 spawn、remaining_bytes 从不递减，FIFO 信号量把链路按处理器共享均分；准入的 q 只含在途字节——并发长加载被系统性过度准入并在截止期集体截断

- **维度 / 类别 / 来源**：执行效率·数据面 / efficiency / earlier_review_residual；关联：EF-2、R2-18、R2-22；R4 OR-48
- **结论**（确认）：读作业派发即 spawn，remaining_bytes 只在入队时赋值，从不递减；服务顺序由公平信号量决定，近似处理器共享，与文档宣称的 SRPT 不符。修正：inflight_read_bytes 在取 get_sem 之前就已计入，上限是 min(活跃作业数×32 行, Q_max)，5 个活跃作业时可达 3.36 GB，不是 1.3 GB；结论不变，6 个 128K 作业仍会全部准入。
- **影响**：例：单实例、链路空闲，1 s 内到达 6 个 128K 冷请求（各 42.95 GB）。准入时 b_share=11.5 GB/s、q≤1.3 GB → eta≈4 s ≤ γ·t_rec=17.7 s，全部放行。6 个作业各得 1.92 GB/s，到截止期 14.75 s 各完成 65.8% 后被截断；尾部 44.8K token 重算约 6.87 s → TTFT≈21.6 s，比不走冷层（14.75 s）慢 46%。SRPT 顺序服务时前 3 个在 3.7/7.5/11.2 s 完成，其余应在准入时拒绝：平均 TTFT 约 11.1 s 对 21.6 s。触发条件是单实例 ≥5 个并发长加载或舰队级链路饱和，属有界场景，故定 medium；与 G-EFFD-02 叠加后门槛更低。
- **业内做法**：SRPT 使平均响应时间最小（Schrage 1968）；带截止期的调度通常配合可行性测试提前放弃不可能按时完成的任务。
- **修复方向**：用全局对象级就绪队列（SRPT，剩余字节随对象完成递减，叠加截止期松弛度）取代每作业 32 个 future 抢 FIFO 信号量；准入的 q 改为优先级排在该请求之前的全部未完成字节；派发与补位前做可行性检查，不可行则提前返回部分成功；引擎导出 outcome 让 γ 环闭合；更正文档。
- **验证方式 / 待实测**：静态见证据；算术见 scratch-r4/geffd_calc.js。运行时：单实例并发 6 个 128K 加载，记录完成比例、TTFT、load_deadline_total 与 gamma。
- **发现者证据**：
  - `crates/kvs3-engine/src/lib.rs:3213-3214`：`/// Pick the next queued job to dispatch. Reads have no job-level active cap; ⏎ /// object concurrency is enforced by get_sem/budget. Queued PUTs may start`
  - `crates/kvs3-engine/src/lib.rs:3254-3256`：`let job = q.reads.remove(i); ⏎ q.active_jobs += 1; ⏎ q.active_reads += 1;`
  - `crates/kvs3-engine/src/lib.rs:3505`：`remaining_bytes: total_bytes,`
  - （不存在性）`crates/kvs3-engine/src/`：grep -rn 'remaining_bytes' crates/kvs3-engine/src/*.rs（非测试）→ sched.rs:3-5,8、lib.rs:406、:2621、:3229、:3505，没有递减点；active_reads 只在 lib.rs:3256/3331 增减，从不参与比较
  - `python/kvs3/policies.py:84`：`q = float(self.engine.inflight_read_bytes())`
  - `docs/architecture.md:12`：`SRPT + aging across requests, deadline partial-success with cancellation ordering,`
  - （外部）/tmp/claude-501/refsrc/ext-F3-tokio/tokio-1.55.0/src/sync/semaphore.rs:19-20：This `Semaphore` is fair, which means that permits are given out in the order they were requested.
- **批复官复核**：active_reads 只增减，从不参与比较，确认没有作业级上限或可行性检查。需要单实例 5 个以上并发长加载或链路饱和才显现，影响有界，medium 合适。修好 G-EFFD-03 之后准入变宽，这个问题会更容易暴露，两者应一起设计。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:3254-3256`：`let job = q.reads.remove(i); ⏎ q.active_jobs += 1; ⏎ q.active_reads += 1;`
  - `crates/kvs3-engine/src/lib.rs:3505`：`remaining_bytes: total_bytes,`
  - `python/kvs3/policies.py:84`：`q = float(self.engine.inflight_read_bytes())`
  - `python/kvs3/vllm_tier.py:610-611`：`if (not deadline_hit and j.load and bad and j.ctx is not None ⏎ and all(code == FAIL_CANCELLED for code in codes)):`

### G-EFFD-05 [medium] GET 没有对象级重试，首个非 OK 结果即停止整个作业：作业成功率随键数指数下降（PUT 对 503 有退避重试，GET 没有）

- **维度 / 类别 / 来源**：执行效率·数据面 / availability / missed_by_r4；关联：R2-35、R2-23；R4 OR-17
- **结论**（确认）：对 5xx/408/429、超时和 IO 错误，引擎层没有对象级重试；首个非 OK 结果停止补位，截断其后的前缀。修正：S3Store 会在多个 endpoint 之间对传输类错误做故障切换（HTTP 状态码不切换），但所有模板只有一个 endpoint，不起作用。另外 RustFS 的磁盘许可等待超时为 5 s，与模板 get_timeout_ms=5000 相同，许可饱和时客户端多半先超时，而不是看到 503。
- **影响**：单对象瞬时失败率 p、作业 n 键时被截断概率为 1−(1−p)^n：p=1e-5 → n=2048 为 2.0%；p=1e-4 → 18.5%；p=1e-3 → 87.1%（n=512 为 40.1%）。被截断的作业平均丢掉后半段前缀，并给读熔断记 1 个错误。RustFS 1.1.0 的 GET 需要磁盘读许可（默认 64 个加等量降级通道，等待超 5 s 返回 503），EC 读 quorum 不足也返回 503——存储越忙 p 越高。p 的实际量级需实测。
- **业内做法**：AWS SDK standard 重试模式默认最多 3 次尝试并带抖动指数退避（docs.aws.amazon.com/sdkref/latest/guide/feature-retry-behavior.html）；aws-c-s3 对单个分段重试而不使整个请求失败。
- **修复方向**：对瞬时类错误（5xx/408/429、IO、未到作业截止期的单对象超时）做有上限的对象级重试：1–2 次、带抖动退避、受截止期松弛度与每作业重试预算约束，仍失败才置 failed；确定性错误不重试；重试计入独立指标。
- **验证方式 / 待实测**：静态：通读 get.rs 全部返回路径，无重试循环。运行时：mocks3 对 GET 注入 0.1% 的 503，2048 键作业的截断比例预期约 87%，加一次重试后约 0.2%。
- **发现者证据**：
  - `crates/kvs3-engine/src/get.rs:669-671`：`Err(_) => { ⏎ inner.breaker.lock().unwrap().record_error(now_s, elapsed); ⏎ return (FAIL_TRANSIENT, uncertain);`
  - `crates/kvs3-engine/src/get.rs:716-717`：`if resp.status >= 500 || resp.status == 408 || resp.status == 429 { ⏎ return (FAIL_TRANSIENT, uncertain);`
  - `crates/kvs3-engine/src/get.rs:1488-1490`：`if r != FAIL_OK { ⏎ // R2-35: first non-OK result stops issuing new batches. ⏎ failed = true;`
  - `crates/kvs3-engine/src/put.rs:989-991`：`if r.status == 503 && attempt <= 2 && Instant::now() < job_deadline { ⏎ let backoff = if attempt == 1 { 100 } else { 300 }; ⏎ tokio::time::sleep(Duration::from_millis(backoff)).await;`
  - `crates/kvs3-common/src/s3/http1.rs:523-524`：`fn retryable_stale_error(e: &HttpError) -> bool { ⏎ matches!(e, HttpError::Io(_)) || matches!(e, HttpError::ShortBody { got: 0, .. })`
  - `rustfs-1.1.0:crates/config/src/constants/object.rs:69`：`pub const DEFAULT_OBJECT_MAX_CONCURRENT_DISK_READS: usize = 64;`
  - `rustfs-1.1.0:crates/config/src/constants/object.rs:85`：`pub const DEFAULT_OBJECT_DISK_PERMIT_WAIT_TIMEOUT: u64 = 5;`
- **批复官复核**：通读了 fetch_one_inner 的全部返回路径，没有重试循环。截断概率公式 1−(1−p)^n 正确，p=1e-3、n=2048 时为 87.1%。真实 p 无法静态确定，需要故障注入测量，因此 medium。
- **批复官证据**：
  - `crates/kvs3-engine/src/get.rs:716-717`：`if resp.status >= 500 || resp.status == 408 || resp.status == 429 { ⏎ return (FAIL_TRANSIENT, uncertain);`
  - `crates/kvs3-engine/src/get.rs:1488-1490`：`if r != FAIL_OK { ⏎ // R2-35: first non-OK result stops issuing new batches. ⏎ failed = true;`
  - `crates/kvs3-engine/src/put.rs:989-991`：`if r.status == 503 && attempt <= 2 && Instant::now() < job_deadline { ⏎ let backoff = if attempt == 1 { 100 } else { 300 }; ⏎ tokio::time::sleep(Duration::from_millis(backoff)).await;`
  - `crates/kvs3-common/src/s3/http1.rs:1711-1712`：`let attempts = self.endpoints.len(); ⏎ for _ in 0..attempts {`
  - `rustfs-1.1.0:crates/config/src/constants/object.rs:85`：`pub const DEFAULT_OBJECT_DISK_PERMIT_WAIT_TIMEOUT: u64 = 5;`

### G-EFFD-06 [medium] 写链仍会被「空洞」静默关闭：写预算按整作业全有或全无，L3 遇缺父即丢弃整个作业且 vLLM 不重提交——一次整作业 skip 之后该请求后续 store 全部空计划（EF-6/R2-33 残留）

- **维度 / 类别 / 来源**：执行效率·数据面 / efficiency / earlier_review_residual；关联：EF-6、R2-33；R4 OR-05、OR-19
- **结论**（确认）：写预算按整作业全有或全无；L3 遇缺父返回空计划；vLLM 不重提交，因此一次整作业 skip 会让该请求后续 store 落空，直到缺失的父块出现。70B 模板满桶时 128 行的作业只能通过 3 个（384 行，128K 请求的 18.8%）。修正：busy 造成的空洞通常会在对方发布并经 delta 可见后自愈；预算不足、claim 超时或背压丢弃造成的空洞不会自愈。
- **影响**：70B 模板（20 MiB 行、125 MB/s、4 GiB 桶加 4 GiB 透支）：128K 请求按每步 128 行（2.68 GB）提交，满桶时只有前 3 个作业通过（384 行=18.8%）；第 4 个作业时余额只剩 0.54 GB（25 行）却需要 2.68 GB，被整体拒绝；此后 12 个作业全部 L3 空计划。写完该前缀还需约 279 s 的额度并由后续同前缀请求接力。预算本身是设计内约束；可避免的是整作业拒绝浪费的尾部额度与瞬时原因造成的整请求闭锁。与 G-EFFD-01 叠加时每次 skip 还被 vLLM 记为失败。
- **业内做法**：令牌桶通常支持部分授予或排队等待，而不是整批拒绝。
- **修复方向**：预算不足时按前缀截断到可负担的行数；L3 只丢弃缺父键之后的部分；瞬时原因（claim 超时、gate 抖动）在作业截止期内重试；Python 合并缓冲中的键纳入 L3 可见集合；用真实引擎补跨作业测试。
- **验证方式 / 待实测**：静态见证据；算术见 scratch-r4/geffd_calc.js。运行时：统计 store_admission_total{level="L3",decision="drop"}、write_budget_denied 与单个 128K 请求实际落盘行数。
- **发现者证据**：
  - `crates/kvs3-engine/src/put.rs:1282-1283`：`if !inner.try_take_write_bytes(job_bytes) { ⏎ let mut out = vec![FAIL_SKIPPED; n];`
  - `crates/kvs3-engine/src/budget.rs:40`：`(static_write * 4.0).max(4.0 * 1024.0 * 1024.0 * 1024.0)`
  - `python/kvs3/policies.py:247-249`：`if not prev_present: ⏎ _record_many(self.metrics, counts) ⏎ return self._empty("L3")`
  - `crates/kvs3-engine/src/put.rs:1523`：`if claim_failed && !inner.cfg.write_policy.allow_unclaimed_writes {`
  - `python/kvs3/vllm_tier.py:554-555`：`if self._segment_coalesce_enabled() and len(keys) == 1: ⏎ bucket = self._pending_stores.setdefault(plan.cls, [])`
  - （不存在性）`python/ crates/kvs3-engine/src/`：grep -rn 'try_take_write_bytes' → 调用点仅 put.rs:1282；grep -rn 'store_frontier_ok' → 仅 request_state.py:70 定义
- **批复官复核**：算术复核一致：8 GiB÷20 MiB=409 行，按 128 行一作业取整为 3 个作业。写入速率上限是设计约束，可避免的是尾部额度浪费与瞬时原因造成的整链关闭。影响有界，medium。
- **批复官证据**：
  - `crates/kvs3-engine/src/put.rs:1282-1283`：`if !inner.try_take_write_bytes(job_bytes) { ⏎ let mut out = vec![FAIL_SKIPPED; n];`
  - `crates/kvs3-engine/src/budget.rs:234`：`if self.write_tokens - b >= -self.write_overdraft {`
  - `python/kvs3/policies.py:247-249`：`if not prev_present: ⏎ _record_many(self.metrics, counts) ⏎ return self._empty("L3")`
  - `python/kvs3/vllm_tier.py:554-555`：`if self._segment_coalesce_enabled() and len(keys) == 1: ⏎ bucket = self._pending_stores.setdefault(plan.cls, [])`

### G-EFFD-07 [medium] segment 读路径丢掉了流式校验并放大读流量：每行收完后再对整行做一次 xxh3 冷遍历；间隙合并默认 4 行（64–80 MiB）且用 8 KiB 栈缓冲逐次 read 丢弃；整个 span 共用单对象的 5 s 超时与 2 s 熔断口径

- **维度 / 类别 / 来源**：执行效率·数据面 / efficiency / missed_by_r4；关联：ZC-4；R4 OR-14、OR-18、OR-47
- **结论**（确认）：segment 读在整行收完后才做 xxh3；默认允许跨 4 行间隙合并，并用 8 KiB 缓冲丢弃；整个 span 共用 5 s 超时，熔断样本按整个 span 计时。限定：行交错只来自单键 store 的跨请求合并（主要是 decode 块），多键作业的 segment 是同一请求的连续行。功能默认关闭。
- **影响**：(1) 二次遍历：冷读约 10–14 GB/s → 每行 1.5–2.1 ms；线速下约 0.8–1.15 核，并使单作业上限再降约 8–10%。(2) 每跨 1 行 = 20 MiB 无效流量（占满链路 1.8 ms，或单流 360 MB/s 下 58 ms）+ 2,560 次 read；跨 4 行 = 80 MiB + 10,240 次 read，只为少发一个亚毫秒的请求。R=3 个请求交错时读放大 2.3×（下载 7 行取 3 行），R=5 时约 3×（取第 0、5 行需下载 6 行），且计入 Q_max。(3) 256 MiB 的 span 需单流 ≥54 MB/s 才不超时、≥134 MB/s 才不落入 >2 s 的熔断桶。segment 默认关闭，故定 medium。
- **业内做法**：对象存储读取器的范围合并阈值通常是 KiB–MiB 级，如 Apache Arrow io::CacheOptions 默认 hole_size_limit=8 KiB、range_size_limit=32 MiB。
- **修复方向**：read_into 按 ≤1 MiB 分块并流式 Xxh3::update；间隙阈值改为字节（行 ≥1 MiB 时默认 0 或 ≤256 KiB），需要跨越时拆成多个 Range 请求；discard 用 ≥1 MiB 缓冲；span 超时按字节折算、熔断样本按行归一、超时时已完成的行仍上报成功；合并桶按请求或前缀聚合。
- **验证方式 / 待实测**：静态：perform_range、RangeBody 的 read_into/discard、span 合并条件。运行时：mocks3 上构造 3 个请求交错的 8 行 segment，回读其中一个请求，比较 rustfs_bytes_total{op="get"} 与 bytes_get（预期约 2.3×）及 strace -c 的 read 次数。
- **发现者证据**：
  - `crates/kvs3-common/src/s3/http1.rs:1181-1183`：`reader.read_into(row.dst).await?; ⏎ row_bytes.push(row.dst.len()); ⏎ row_xxh3.push(format!("{:016x}", xxhash_rust::xxh3::xxh3_64(row.dst)));`
  - `crates/kvs3-common/src/s3/http1.rs:1053-1055`：`let mut tmp = [0u8; 8192]; ⏎ while n > 0 { ⏎ let take = n.min(tmp.len());`
  - `crates/kvs3-engine/src/config.rs:31`：`pub const SEGMENT_GAP_MAX_ROWS_DEFAULT: u32 = 4;`
  - `crates/kvs3-engine/src/get.rs:1316-1317`：`let can_merge = gap_bytes % row_bytes == 0 ⏎ && gap_bytes / row_bytes <= max_gap`
  - `python/kvs3/vllm_tier.py:554-555`：`if self._segment_coalesce_enabled() and len(keys) == 1: ⏎ bucket = self._pending_stores.setdefault(plan.cls, [])`
  - `crates/kvs3-engine/src/get.rs:982`：`let timeout = Duration::from_millis(inner.cfg.io.get_timeout_ms.max(1)).min(remaining);`
  - `crates/kvs3-engine/src/get.rs:1065`：`inner.breaker.lock().unwrap().record_success(now_s, elapsed);`
- **批复官复核**：三处行为均已核实。读放大算例正确：3 个请求交错时取 3 行要下载 7 行，为 2.33×。20 MiB 行的 4 行间隙为 80 MiB，远高于少发一个请求的收益。只在启用 segment 后生效，medium。与 V-EFF-2-A05 为同一问题。
- **批复官证据**：
  - `crates/kvs3-common/src/s3/http1.rs:1181-1183`：`reader.read_into(row.dst).await?; ⏎ row_bytes.push(row.dst.len()); ⏎ row_xxh3.push(format!("{:016x}", xxhash_rust::xxh3::xxh3_64(row.dst)));`
  - `crates/kvs3-common/src/s3/http1.rs:1053-1055`：`let mut tmp = [0u8; 8192]; ⏎ while n > 0 { ⏎ let take = n.min(tmp.len());`
  - `crates/kvs3-engine/src/get.rs:1316-1317`：`let can_merge = gap_bytes % row_bytes == 0 ⏎ && gap_bytes / row_bytes <= max_gap`
  - `crates/kvs3-engine/src/config.rs:31`：`pub const SEGMENT_GAP_MAX_ROWS_DEFAULT: u32 = 4;`
  - `crates/kvs3-engine/src/get.rs:982`：`let timeout = Duration::from_millis(inner.cfg.io.get_timeout_ms.max(1)).min(remaining);`

### G-EFFD-08 [medium] RDMA 路径是真实实现但未经硬件验证，并带四个结构性代价：启动时同步注册整个槽区；5 s 客户端超时即判 uncertain 并把整个作业的失败槽位隔离 65 s；PUT uncertain 时占着 put 许可睡 65 s；与 segment/prefetch 互斥且 PUT 每行 3 次往返

- **维度 / 类别 / 来源**：执行效率·数据面 / availability / missed_by_r4；关联：ST-4；R4 优势 2、OR-25、OR-41
- **结论**（部分成立）：成立：RDMA 客户端绑定真实的 NIXL C API，但开发方自述只用模拟 transport 测过，deploy/ 无相关配置；Engine.start 内同步注册整个槽区；GET 仍用 5 s 单对象超时，uncertain 后该作业全部失败键（含从未发出的键）被隔离 65 s；PUT uncertain 时持有 put 许可睡 65 s；PUT 每行 3 次往返，GET 回复后仍整行哈希。不成立：prefetch 并不受 mode=http 限制，只有 segment 受限；prefetch_one 在任何模式下都走普通 HTTP。注册耗时 2–4 分钟是估算，必须实测。
- **影响**：(2) 一个 2048 键作业在第 100 键 uncertain：1,948 行×20 MiB=40.9 GB（480 GiB 主层的 7.9%）被隔离 65 s，12 个这样的作业即可占满主层。8 实例×32 并发对象即达到服务端默认 256 的原生传输上限，排队超过 5 s 就会成批 uncertain 并触发连续 5 次失败降级 HTTP 30 s。(3) 3 个 uncertain 的 UploadPart 即可让该实例全部 PUT 并发停 65 s。(1) 按 2–4 GiB/s 的 pin 速率估算，480 GiB 注册需 2–4 分钟并阻塞启动（估算，必须实测）。默认 mode=http，故定 medium；但 RDMA 是用最少核数跑满 100GbE 的唯一路径。
- **业内做法**：RustFS 文档：回复「is sent only after the last native transfer completed, so the client may read or reuse its buffer as soon as the response arrives」（nixl-s3-over-rdma.md:107）。大区域 MR 注册通常采用后台、分块或 ODP。
- **修复方向**：上线门禁：真实 RoCE/IB 加 RustFS nixl 构建的验证矩阵并归档；注册放后台线程并暴露就绪状态，或分块/按需注册；客户端超时与服务端传输超时对齐，get_sem 与服务端并发上限联动；只对确实发出过 RDMA 请求且结果不确定的键延迟释放；PUT uncertain 等待期间释放 put 许可；利用 RustFS 已支持的 RDMA ranged GET（reply 206）让 segment 与 RDMA 并用；补 deploy 模板。
- **验证方式 / 待实测**：静态：rdma.rs、lib.rs 的 start/register_rdma_release/await_rdma_releases、get.rs 与 put.rs 的 uncertain 分支、vLLM 的 defer_write_release、NIXL v1.6.0 的 meson.build 与 wrapper.h、RustFS 1.1.0 的 nixl 文档。运行时（真实硬件）：480 GiB register_mem 耗时；32 并发 RDMA GET 的 rdma_uncertain 比例；deferred_release_chunks 峰值。
- **发现者证据**：
  - （外部）https://raw.githubusercontent.com/ai-dynamo/nixl/v1.6.0/src/bindings/meson.build：shared_library('nixl_capi',
  - `crates/kvs3-engine/src/rdma.rs:356`：`(api.reg_dlist_add_desc)(h.reg_dlist, region_addr, region_len, 0, ptr::null(), 0)`
  - `crates/kvs3-engine/src/lib.rs:3747-3748`：`if inner.cfg.rdma.resolved_mode != crate::config::TransportMode::Http { ⏎ match rdma::create_transport(&inner.cfg, region_addr, region_bytes) {`
  - `crates/kvs3-engine/src/get.rs:524-525`：`let per_timeout = Instant::now() + Duration::from_millis(inner.cfg.io.get_timeout_ms); ⏎ let fetch_deadline = job.deadline.min(per_timeout);`
  - `crates/kvs3-engine/src/get.rs:105-107`：`// The timeout fired after request headers may have been sent; a ⏎ // native transfer could still land in dst later. ⏎ let attempted = rdma.is_some();`
  - `crates/kvs3-engine/src/get.rs:1516-1517`：`let release_token = if uncertain_flags.iter().any(|&u| u) { ⏎ inner.register_rdma_release()`
  - `crates/kvs3-engine/src/config.rs:292-293`：`transfer_timeout_ms: 60_000, ⏎ release_margin_ms: 5_000,`
  - `python/kvs3/vllm_tier.py:629`：`rel = self._release_event(c) if bad else None`
- **批复官复核**：隔离量复核为 1,948 行×20 MiB=40.9 GB，占 480 GiB 主层的 7.9%。默认 mode=http，因此 medium。但 RDMA 是以最少核数跑满 100GbE 的路径，这些代价须在上线前解决。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:3747-3748`：`if inner.cfg.rdma.resolved_mode != crate::config::TransportMode::Http { ⏎ match rdma::create_transport(&inner.cfg, region_addr, region_bytes) {`
  - `crates/kvs3-engine/src/get.rs:524-525`：`let per_timeout = Instant::now() + Duration::from_millis(inner.cfg.io.get_timeout_ms); ⏎ let fetch_deadline = job.deadline.min(per_timeout);`
  - `python/kvs3/vllm_tier.py:629`：`rel = self._release_event(c) if bad else None`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:594`：`chunk_ids = self.primary_tier.defer_write_release(failed_keys)`
  - `crates/kvs3-engine/src/put.rs:694`：`tokio::time::sleep(Duration::from_millis(wait_ms)).await;`
  - （不存在性）`crates/kvs3-engine/src/get.rs, crates/kvs3-engine/src/lib.rs`：对 prefetch_one（get.rs:132-301）与 submit_prefetch_batch（lib.rs:3586-3630）grep "resolved_mode\\|TransportMode" → 均无输出（exit=1）

### V-EFF-2-A03 [medium] 调度线程每个 lookup 键经 read_ready() 获取引擎全局 control 与 breaker 互斥锁，后台任务长持锁会直接卡住 EngineCore

- **维度 / 类别 / 来源**：执行效率·数据面 / availability / r4_understated；关联：OR-06、OR-17
- **结论**（确认）：调度线程每个 lookup 键在持有 GIL 时取 control 与 breaker 互斥锁，后台任务以非 O(1) 方式持有同一批锁。量级限定：常态下 access 上报每秒至多几百个键，持锁远低于 1 ms；几毫秒级停顿需要 kvcat 上报失败使缓冲积到 16,384 键，或全舰队 claim 数接近 16,384；几十毫秒以上只在 OR-06 的极端积压下出现。均为估算。
- **影响**：常态下每键只多 2 次无竞争互斥操作（2048 键约 0.2-0.3 ms，可忽略）；风险在尾部：report_loop 满缓冲时约 16,384×约 120 ns≈2 ms/秒的 control 持锁、tentative 满表时约 16,384×150-250 ns≈2.5-4 ms/秒的 presence 写锁，以及 OR-06 最坏 35-100 ms 的 control 持锁，都会原样变成调度线程停顿（均为估算）。这把后台批处理的复杂度问题升级成了推理调度的可用性问题。
- **业内做法**：读多写少的热路径句柄与开关通常用 RCU 式快照发布（例如 Rust 的 arc-swap），读者不会被写者阻塞；控制面批处理与数据面/调度面不共享粗粒度互斥是通用做法。（凭公开资料记忆引用。）
- **修复方向**：把调度线程会读到的状态全部改为无锁快照：closed/ready/miss_only 已是原子量，再把 fenced、switch_read_ok、read_enabled 与熔断器开闭状态发布为原子量（在状态变更处写入），read_ready() 只读原子量；s3 与 mac_key 用 ArcSwap；report_loop 先 take 出缓冲并读出 applied_seq、释放锁后再格式化；presence 的 tentative 表在锁外构建后整体替换。并增加一条约束（代码评审规则或测试）：PyO3 入口函数不得获取 control 锁。
- **验证方式 / 待实测**：静态：read_ready→is_read_ready 的调用链与三处长持锁点均已逐行核对。运行时：分别在 report_buf.access 满（16,384）与 pending_publishes 满（4,096）两种状态下，从 Python 线程循环调用 eng.read_ready() 记录最大耗时；用 perf lock 统计 control 的最长持有时间。
- **发现者证据**：
  - `python/kvs3/vllm_tier.py:328`：`if st is None or not st.load_enabled or not self._eng.read_ready():`
  - `crates/kvs3-engine/src/lib.rs:3783`：`self.inner.is_read_ready()`
  - `crates/kvs3-engine/src/lib.rs:1295`：`let ctrl = self.control.lock().unwrap();`
  - `crates/kvs3-engine/src/lib.rs:2845`：`let access = access_report_kids(&access_keys);`
  - `crates/kvs3-engine/src/lib.rs:2542`：`let mut p = inner.presence.write().unwrap();`
  - `crates/kvs3-engine/src/presence.rs:507`：`let mut next: HashMap<PresKey, u64> = HashMap::new();`
- **批复官复核**：耦合关系属实，也是 OR-06 仍保留 medium 的原因。平均成本可忽略，风险在尾部与优先级反转：持锁的 tokio 线程被抢占时，EngineCore 会随之等待。改为原子快照成本很低，应与 OR-06 一起修。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:3783`：`self.inner.is_read_ready()`
  - `crates/kvs3-engine/src/lib.rs:1295`：`let ctrl = self.control.lock().unwrap();`
  - `crates/kvs3-engine/src/lib.rs:2845`：`let access = access_report_kids(&access_keys);`
  - `crates/kvs3-engine/src/presence.rs:507`：`let mut next: HashMap<PresKey, u64> = HashMap::new();`

### V-EFF-2-A05 [medium] segment 读路径：默认跨 4 行 gap 合并（16-20 MiB 行时为 64-80 MiB）并用 8 KiB 缓冲丢弃，行校验为事后整行哈希，整个 span 共用 5 s 超时且全有或全无

- **维度 / 类别 / 来源**：执行效率·数据面 / efficiency / missed_by_r4；关联：OR-18、OR-14
- **结论**（确认）：与 G-EFFD-07 为同一问题，应合并。12 行 span 需 ≥48 MiB/s 才能在 5 s 内完成，而 legacy 单对象只需 ≥4 MiB/s；span 超时会让已收完的行一并作废。盈亏平衡点 4–10 MiB 是估算。
- **影响**：① 每个 4 行 gap 浪费 80 MiB 链路（线速下约 7 ms 的全机群带宽）、约 10,240 次 8 KiB read 及对应内核拷贝（估 10-16 ms CPU），而拆成两个 Range 请求只多一次请求往返（估 1-3 ms）；盈亏平衡点大约在 gap 为 4-10 MiB，对 16-20 MiB 行应当是 0 行。② 事后整行哈希按开发者自测 14 GiB/s（20 MiB 约 1.39 ms），相对缓存内流式约 25 GiB/s，每行多约 0.6 ms CPU。③ 12 行 span 需要 ≥48 MiB/s 才能在 5 s 内完成，而 legacy 每对象只需 ≥4 MiB/s；链路拥塞时失败粒度从 1 行放大到 12 行。segment 默认关闭，以上只在启用后生效，数值为估算。
- **业内做法**：对象存储读取库的区间合并阈值通常以字节计且远小于这里的单行大小：Rust object_store 的 OBJECT_STORE_COALESCE_DEFAULT 为 1 MiB，Apache Arrow 的 CacheOptions 默认 hole_size_limit 为 8 KiB。（凭公开文档记忆引用，本次离线环境未复核具体数值。）
- **修复方向**：gap 阈值改为字节（默认 1-4 MiB，或按请求往返时间×单流吞吐自适应），对 ≥4 MiB 的行默认为 0；discard 缓冲 ≥256 KiB；perform_range 对每行沿用 ≤1 MiB 分块读加流式 Xxh3（与 perform_into 共用代码）并返回 16 字节摘要；span 超时按字节数伸缩（基础超时+span 字节÷最低可接受速率），已完整接收并校验通过的行在后续行失败时仍记成功；大 span 按 2-4 行切分并行，避免单流串行。
- **验证方式 / 待实测**：静态核对 config.rs:31、get.rs:1282-1330、http1.rs:1016-1061 与 1170-1189、get.rs:981-1004。运行时：segment 模式下构造“取第 0、1、6、7 行”的 job，对比 segment_gap_max_rows=4 与 0 时的传输字节、耗时与 CPU；在限速链路上验证 span 超时导致的整 span 失败。
- **发现者证据**：
  - `crates/kvs3-engine/src/config.rs:31`：`pub const SEGMENT_GAP_MAX_ROWS_DEFAULT: u32 = 4;`
  - `crates/kvs3-engine/src/get.rs:1317`：`&& gap_bytes / row_bytes <= max_gap`
  - `crates/kvs3-common/src/s3/http1.rs:1056`：`self.read_into(&mut tmp[..take]).await?;`
  - `crates/kvs3-common/src/s3/http1.rs:1181`：`reader.read_into(row.dst).await?;`
  - `crates/kvs3-engine/src/get.rs:982`：`let timeout = Duration::from_millis(inner.cfg.io.get_timeout_ms.max(1)).min(remaining);`
- **批复官复核**：代码与算术均复核通过。默认关闭，medium。修复方向认可：间隙阈值改为字节，校验改流式，超时按字节折算，已完成的行单独上报成功。
- **批复官证据**：
  - `crates/kvs3-engine/src/config.rs:31`：`pub const SEGMENT_GAP_MAX_ROWS_DEFAULT: u32 = 4;`
  - `crates/kvs3-common/src/s3/http1.rs:1056`：`self.read_into(&mut tmp[..take]).await?;`
  - `crates/kvs3-engine/src/get.rs:1065`：`inner.breaker.lock().unwrap().record_success(now_s, elapsed);`

### G-EFFC-03 [medium] 引擎快照重载与 presence 压实无退避且内联在 delta 循环：快照不可得时每实例持续重试并整份下载陈旧 snap-latest，seq 被回退，presence 增量无界增长

- **维度 / 类别 / 来源**：执行效率·控制面 / scalability / new_in_r3；关联：G-EFFC-01, EF-8, R2-21
- **结论**（确认）：机制成立：压实失败不更新计时、没有退避，并且内联在 delta 循环中。两点修正：① 高写入速率下 kvcat 会很快返回 503（每次尝试在下一批检查时就放弃，4 次合计约 4/λ 秒），所以 16 实例的重试周期接近 1 s 而不是 5 s，5.5-10M 键（25.2 MB 快照）时无效 S3 流量约 0.1-0.3 GB/s；100 实例受单飞锁排队与 5 s 超时限制，约 0.5 GB/s。② 压实路径上的 S3 回退几乎必然白费：snap-latest 最多落后 300 s，其 seq 总小于当前 control.seq，下载完即被丢弃。
- **影响**：与 G-EFFC-01 叠加时：100 实例、10M 键（快照 25.2 MB），kvcat 端单飞排队使每个实例的一次尝试基本耗到 5 s 超时，随后各自下载一次 snap-latest，约 100/5.1 s × 25.2 MB ≈ 490 MB/s（链路的 4.3%），RustFS 多出约 20 次/s 的 25 MB GET；16 实例、1M 键约 16 MB/s。更直接的影响是 delta 轮询周期从 1 s 被拖到 5–6 s，跨实例可见性滞后放大约 5 倍。adds 按舰队发布速率增长：50/s 即 432 万项/天，每项约 55–110 B，每个实例（vLLM 进程内）每天多 0.24–0.47 GB；prune_delta 每秒在写锁内扫完整张表（432 万项约 200 MB，估 20–40 ms），期间调度线程的 lookup 被挡住。
- **业内做法**：失败重试用带抖动的指数退避（AWS Architecture Blog, Exponential Backoff And Jitter）；HTTP 条件请求（If-None-Match/ETag，RFC 9110 §13）用于避免重复下载未变化的对象；Kubernetes informer 在 watch 收到 410 Gone 后重新 list，并带退避。
- **修复方向**：压实改为独立任务，不阻塞 delta 轮询；失败后指数退避加抖动（1 s 到 60 s）；回退前先读一个只含 seq 的小对象，或用 HEAD/ETag 判断是否值得下载；不把 seq 回退到 delta 窗口之外的快照，保留现有视图并上报 degraded 指标；允许“seq 不高于当前、但仍在日志覆盖内”的快照后接 delta 追平；adds/removes 设内存上限与告警。
- **验证方式 / 待实测**：静态：lib.rs:188-194、2447-2498、2516-2600、1746-1822、3129-3133，presence.rs:214-224 与 332-339。流量数字是按 kvcat 单飞串行与 5 s 客户端超时推算的上界估计。需要运行确认：在 G-EFFC-01 的压测下观察每实例的快照请求数、snap-latest 的 GET 次数与字节数、delta 轮询间隔直方图，以及 stats 中 adds/removes 的增长。
- **发现者证据**：
  - `crates/kvs3-engine/src/lib.rs:181`：`pub(crate) const PRESENCE_COMPACT_MAX_AGE_S: u64 = 600;`
  - `crates/kvs3-engine/src/lib.rs:193`：`delta_len >= threshold || age >= Duration::from_secs(PRESENCE_COMPACT_MAX_AGE_S)`
  - `crates/kvs3-engine/src/lib.rs:2474`：`if snap.seq < old_seq {`
  - `crates/kvs3-engine/src/lib.rs:2590`：`let _ = maybe_compact_presence(`
  - `crates/kvs3-engine/src/lib.rs:2551`：`match fetch_snapshot(&inner, &kvcat, &s3, &ns_id, true).await {`
  - `crates/kvs3-engine/src/lib.rs:1775`：`format!("kvcat-meta/{}/{ns_id}/snap-latest", inner.cfg.bucket),`
  - `crates/kvs3-engine/src/kvcat_client.rs:11`：`pub const DEFAULT_TIMEOUT_MS: u64 = 5000;`
  - `crates/kvs3-engine/src/lib.rs:3131`：`p.prune_delta();`
- **批复官复核**：代码路径全部复现。它是 G-EFFC-01 的放大器：快照可用时每实例 600 s 只有一次加载，不成问题；默认小目录下也不会触发风暴。最多消耗约 4-5% 链路，并让跨实例可见性变慢，定为 medium。修复很小：失败退避、压实路径不走 S3 回退、压实移出 delta 循环。流量为推算上界，需实测。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:193`：`delta_len >= threshold || age >= Duration::from_secs(PRESENCE_COMPACT_MAX_AGE_S)`
  - `crates/kvs3-engine/src/lib.rs:2474`：`if snap.seq < old_seq {`
  - `crates/kvs3-engine/src/lib.rs:2484`：`*last_compact = Instant::now();`
  - `crates/kvs3-engine/src/lib.rs:2590`：`let _ = maybe_compact_presence(`
  - `crates/kvs3-engine/src/lib.rs:1775`：`format!("kvcat-meta/{}/{ns_id}/snap-latest", inner.cfg.bucket),`
  - `crates/kvs3-engine/src/lib.rs:3131`：`p.prune_delta();`

### G-EFFC-04 [medium] kvcat 冷启动在 bind 之前串行完成，且每重放一个 WAL 段就全量重建一次索引：恢复时间为 O((1+段数)·N log N)

- **维度 / 类别 / 来源**：执行效率·控制面 / availability / new_in_r3；关联：C-9, OR-08, OR-10, OR-22, G-EFFC-02
- **结论**（确认）：成立：回放函数已增量维护全部索引，apply_wal_to_ns 末尾的全量重建是多余的，默认配置下最多 9 个段、共 10 次重建，且全部在 bind 之前完成。补充：受 OR-08 的 64 MiB 上限约束，目前能加载的最大目录约 50 万对象，冗余部分估约 5-10 s；修掉上限后它会成为百万级目录重启时间的主要部分。persist_full_interval_s=0 时段数每 30 s 增加一个且无上限，但该值不是默认。
- **影响**：估算 rebuild_indexes 为 2–3 µs/对象（1M）到 3–4.5 µs/对象（10M，树与键都不在缓存内）：1M 对象 10 次约 20–30 s，而必要的解压、解析加一次重建只需 4–5 s；5M 约 100–200 s；10M 约 5–7.5 min。这段时间端口未监听，claim、segmap、delta、heartbeat 全部失败，冷层的写入与 segment 读取整体不可用。内存峰值是压缩体、原始 JSON、解析后结构三份同时存在（10M 对象约 1.4 + 4.3–5.8 + 7–9 GB）。目前受 G-EFFC-02 的 64 MiB 上限限制装不下 50 万以上对象，所以这一项在修掉上限后会立刻成为恢复时间的主项。
- **业内做法**：有界恢复时间靠“检查点 + 有上限的日志尾”：RocksDB 用 max_total_wal_size 限制需要回放的 WAL 总量（https://github.com/facebook/rocksdb/wiki/Write-Ahead-Log）；Redis 的 AOF 重写把日志压回基线（https://redis.io/docs/latest/operate/oss_and_stack/management/persistence/）。
- **修复方向**：去掉 apply_wal_to_ns 里的重建，或全部段重放完再做一次；索引批量构建（排序后一次建树，可并行）；流式解压解析；先 bind 并以 loading 状态应答（503 加 Retry-After，healthz 可用），多 ns 并行加载；WAL 的累计 ops/bytes 用持久化计数器而不是内存日志窗口，并限制段数；关停时若 WAL 已覆盖当前 seq 则跳过全量持久化；把“10M 对象重启不超过 10 s”写成基准测试。
- **验证方式 / 待实测**：静态：snapshot.rs:170-225（重放与末尾重建）、717-896（逐段循环）、1054-1177（加载），state.rs:403-461（rebuild_indexes）与 781-952（重放路径已维护索引），main.rs:109-128、412-428、454-470，snapshot.rs:490-577 与 config.rs:205-212。多余的重建是确定的；耗时是按数据结构与缓存行为的估算。需要运行确认：构造 1M 与 5M 对象加 9 个 WAL 段的 meta 桶，测 kvcat 从启动到 listening 的时间与 RSS 峰值，并对比去掉段内重建后的结果。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:223`：`ns_state.rebuild_indexes();`
  - `crates/kvs3-kvcat/src/snapshot.rs:1128`：`ns_state.rebuild_indexes();`
  - `crates/kvs3-kvcat/src/state.rs:426`：`self.present_keys.insert(k.clone());`
  - `crates/kvs3-kvcat/src/snapshot.rs:1107`：`let raw = match zstd::stream::decode_all(resp.body.as_slice()) {`
  - `crates/kvs3-kvcat/src/snapshot.rs:1116`：`let mut ns_state: NsState = match serde_json::from_slice(&raw) {`
  - `crates/kvs3-kvcat/src/main.rs:110`：`match snapshot::load_all_persisted_checked(&state).await {`
  - `crates/kvs3-kvcat/src/main.rs:415`：`let listener = tokio::net::TcpListener::bind(&cfg.listen)`
  - `crates/kvs3-kvcat/src/snapshot.rs:527`：`for d in st.log.iter().filter(|d| d.seq > base) {`
- **批复官复核**：三处调用关系与回放的增量维护均已核对。冗余确定，耗时为估算（每对象约 1-3 µs）。与 V-EFF-1-A4 为同一问题，应合并，并与 OR-08 的修复同批完成，否则放开上限后重启时间会立刻恶化。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:1128`：`ns_state.rebuild_indexes();`
  - `crates/kvs3-kvcat/src/snapshot.rs:223`：`ns_state.rebuild_indexes();`
  - `crates/kvs3-kvcat/src/state.rs:787`：`self.insert_present_impl(&meta.key, meta, now_ms, now_ms, false)`
  - `crates/kvs3-kvcat/src/snapshot.rs:1107`：`let raw = match zstd::stream::decode_all(resp.body.as_slice()) {`
  - `crates/kvs3-kvcat/src/main.rs:415`：`let listener = tokio::net::TcpListener::bind(&cfg.listen)`
  - `crates/kvs3-kvcat/src/snapshot.rs:527`：`for d in st.log.iter().filter(|d| d.seq > base) {`

### G-EFFC-05 [medium] Fuse16 实为 xor 过滤器，却按 1.15 倍容量并取 2 的幂：约一成的规模区间每次构建先失败两次再翻倍；l≥2^23 时第三个索引的哈希位不足

- **维度 / 类别 / 来源**：执行效率·控制面 / efficiency / missed_by_r4；关联：OR-07, G-EFFC-01
- **结论**（确认）：成立：结构是三段式 xor 过滤器却按 1.15 倍定容，n 落在 (2.455·l, 2.609·l] 时同一 l 的前两次尝试必然失败。补充影响面：若目录为 durable 且行为 18 MiB，模板容量在 lw 到 hw 之间约为 488-553 万对象，正好覆盖失败区间 515-547 万，稳态会长期处于 3 次构建、体积翻倍的状态。快照越过 64 MiB 的位置约在 1600-1750 万键，而不是 runbook 写的约 2200 万。
- **影响**：在上述区间内，每次快照构建耗时约为正常的 2.5 倍（两次失败各约占一次完整构建的 60%），快照与引擎内存翻倍（4.6–4.9 B/键），构建窗口变长又直接压低 G-EFFC-01 的成功率。10M 目标的边缘（10.30–10.94M）正好落在区间内。超出目标规模后，快照在约 16–17.5M 键处翻到 100.7 MB，超过引擎 64 MiB 的响应上限，而 runbook 写的是约 22M。2 的幂取整使每键字节在 2.44–4.9 之间浮动，binary fuse16 为 2.25。Fuse16::build 的失败被 .ok() 吞掉后，引擎会拿到没有过滤器的快照并全部判 MISS（正常键集合下未发现会触发，属潜在风险）。
- **业内做法**：Graf & Lemire, Binary Fuse Filters: Fast and Smaller Than Xor Filters（arXiv:2201.01174）：xor 过滤器距存储下界 23%，binary fuse 距下界 13%，构建速度可达 xor 的两倍以上。
- **修复方向**：换成真正的 binary fuse（3-wise，1.125n，分段局部哈希），或至少按 1.23n+32 的非 2 幂容量并用乘移位取模；三个索引使用互不重叠的哈希位；构建失败作为错误上报并保留上一份快照；对 n 的网格（含失败区间与 l≥2^23）做性质测试；导出 bytes_per_key 与 build_attempts 指标；更正 runbook 的上限数字。
- **验证方式 / 待实测**：静态：fuse16.rs:33-151。实验：/tmp/claude-501/refsrc/scratch-r4/geffc/fuse_sim.js 用均匀随机 64 位哈希复刻 indices、peeling 与 8 次重试策略（与 xxh3 的差别只在哈希来源），输出各 n 的尝试次数与最终段长，结果与阈值推导一致。需要运行确认：对 n ∈ {1.25M, 1.33M, 5.4M, 10M, 10.5M, 17.5M} 调用 Fuse16::build，记录尝试次数、segment_length 与耗时。
- **发现者证据**：
  - `crates/kvs3-common/src/fuse16.rs:49`：`let min = (n as f64 * 1.15 / 3.0).ceil() as u32;`
  - `crates/kvs3-common/src/fuse16.rs:43`：`let i1 = ((h >> 21) % l64) as usize + l as usize;`
  - `crates/kvs3-common/src/fuse16.rs:44`：`let i2 = ((h >> 42) % l64) as usize + 2 * l as usize;`
  - `crates/kvs3-common/src/fuse16.rs:71`：`if attempt % 2 == 1 {`
  - `crates/kvs3-kvcat/src/state.rs:1512`：`let filter = Fuse16::build(&keys).ok();`
  - `docs/ops-runbook.md:26`：`(limit reached around ~22M keys/ns)`
  - （外部）https://arxiv.org/abs/2201.01174：The xor filters are within 23% of the theoretical lower bound in storage as opposed to 44% for Bloom filters.
- **批复官复核**：我独立重写了索引与 peeling 模拟（scratch-r4/approver-effc/fuse_sim.js）：1.30M、1.33M、2.6M、5.2M、5.4M、10.5M 都是两次失败后翻倍成功，1.0M、1.25M、1.28M、1.4M、5.5M、10M 一次成功；17.5M 在 l=2^23 失败两次。结果与阈值推导一致。影响有界，定为 medium。模拟用随机 64 位哈希代替 xxh3，建议用 Rust 实现复测同一组 n。
- **批复官证据**：
  - `crates/kvs3-common/src/fuse16.rs:49`：`let min = (n as f64 * 1.15 / 3.0).ceil() as u32;`
  - `crates/kvs3-common/src/fuse16.rs:44`：`let i2 = ((h >> 42) % l64) as usize + 2 * l as usize;`
  - `crates/kvs3-common/src/fuse16.rs:71`：`if attempt % 2 == 1 {`
  - `crates/kvs3-kvcat/src/state.rs:1512`：`let filter = Fuse16::build(&keys).ok();`
  - `docs/ops-runbook.md:26`：`(limit reached around ~22M keys/ns); prefer retiring huge namespaces in batches. Note that`

### G-EFFC-06 [medium] kvcat 全局锁停顿与引擎超时的耦合：GC 每个 tick 在写锁内全表扫描 frontier 与 claims，claim 超时 1 s 即丢写；服务端没有任何超时、并发或隔离手段

- **维度 / 类别 / 来源**：执行效率·控制面 / scalability / earlier_review_residual；关联：EF-9, OR-08, OR-13, OR-16, OR-48, G-EFFC-02
- **结论**（确认）：成立，且默认配置下 frontier 扫描比原文更频繁：temp 对象 300 s 过期使每轮 GC 都有墓碑与清除，只要有持续写入，节拍就长期处于 500 ms，不必等到接近 hw。frontier 为 35 万条时每次约 3.5-7 ms，216 万条时约 22-43 ms，按 2 Hz 计约占全局写锁 1-9%。深拷贝造成的秒级停顿需要 durable 的百万级目录。
- **影响**：引擎一侧的超时把这些停顿放大成功能损失：claim 上限 1 s，默认 sync 模式下超时即整作业 FAIL_SKIPPED，vLLM 不重试，这些行不落盘；publish 2 s 超时后进入 0.5–30 s 退避；delta、heartbeat、report、segmap 为 5 s。按 0.5–0.65 µs/对象估算深拷贝，2M 对象起每 300 s 有一次超过 1 s 的停顿（丢一批 PUT 作业），10M 时为 5–6.5 s（心跳、增量、segmap 一并超时，segment 读失败）；frontier 扫描在 100 实例、每实例 5 req/s 时再叠加每 0.5–5 s 一次 0.1–0.3 s 的停顿。所有 worker 都堵在锁上时，/v1/healthz 也得不到执行。主因（深拷贝）R4 已定为 high，本条补充的是 frontier 扫描与超时耦合，定为 medium。
- **业内做法**：Tokio 文档要求把阻塞或 CPU 密集工作放到 spawn_blocking（https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html）；axum 文档：By default the limit of request body sizes ... is 2MB（https://docs.rs/axum/0.8.4/axum/extract/struct.DefaultBodyLimit.html）；读多写少的共享状态常用 RCU 或 ArcSwap 让读路径不取锁。
- **修复方向**：每个 ns 独立的 Arc 与分片或 RCU 读路径；claims、frontier 用到期索引或时间轮增量过期，单次持锁限时（不超过 1 ms）；重 CPU 工作进 spawn_blocking；加 tower 的超时、并发上限、过载丢弃层，并显式设置请求体上限（report 最坏约 2.0 MB，距 axum 默认 2MB 只有约 5% 余量）；heartbeat 用原子时间戳，不取写锁；引擎区分“kvcat 慢”与“kvcat 不可达”，慢时重试一次或改走 advisory；导出最长持锁直方图，目标 p99.9 不超过 5 ms。
- **验证方式 / 待实测**：静态：gc.rs:557-566、main.rs:185-222、state.rs:1279-1315 与 2103-2126、api.rs 全部 handler、put.rs:1306-1328 与 1501-1550、lib.rs:2932-2938、kvcat_client.rs:11。停顿时长是按结构体大小与内存带宽的估算。需要运行确认：灌入 2M/5M/10M 对象与 100 万/1000 万条 frontier，测量 gc_tick 各段与 persist 的持锁时间，以及同期 claim 的 p99、p99.9 与超时比例。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/state.rs:1281`：`pub namespaces: RwLock<HashMap<String, NsState>>,`
  - `crates/kvs3-kvcat/src/gc.rs:560`：`st.claims.retain(|_, c| c.exp_ms > now_ms);`
  - `crates/kvs3-kvcat/src/gc.rs:564`：`.retain(|_, f| now_ms.saturating_sub(f.last_ms) <= FRONTIER_TTL_MS);`
  - `crates/kvs3-kvcat/src/main.rs:215`：`report.due_backlog > 0 || report.purged > 0 || report.delete_errors > 0;`
  - `crates/kvs3-kvcat/src/state.rs:2119`：`let mut map = self.namespaces.write().unwrap();`
  - `crates/kvs3-kvcat/src/api.rs:227`：`Json(st.state.report(&ns, &req, real_now_ms())).into_response()`
  - `crates/kvs3-engine/src/put.rs:1506`：`.min(Duration::from_millis(1000));`
  - `crates/kvs3-engine/src/put.rs:1523`：`if claim_failed && !inner.cfg.write_policy.allow_unclaimed_writes {`
- **批复官复核**：锁范围、retain、claim 超时与服务端缺少超时和并发限制都已核对。与 V-EFF-1-A2 同根因，与 V-EFF-1-A3 共享 frontier 部分，计划中应合并为一个锁治理工作项。停顿时长为按结构体大小的估算。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/gc.rs:558`：`let mut map = state.namespaces.write().unwrap();`
  - `crates/kvs3-kvcat/src/gc.rs:564`：`.retain(|_, f| now_ms.saturating_sub(f.last_ms) <= FRONTIER_TTL_MS);`
  - `crates/kvs3-kvcat/src/gc.rs:477`：`match st.apply_tombstone(&key, now_ms) {`
  - `crates/kvs3-engine/src/put.rs:1506`：`.min(Duration::from_millis(1000));`
  - `crates/kvs3-engine/src/put.rs:1523`：`if claim_failed && !inner.cfg.write_policy.allow_unclaimed_writes {`
  - （不存在性）`crates/kvs3-kvcat/src`：grep -rnE "DefaultBodyLimit\|ConcurrencyLimit\|TimeoutLayer\|LoadShed\|\.layer\(" crates/kvs3-kvcat/src/ -> 无输出（exit=1）；grep -rnE "spawn_blocking\|block_in_place" crates/kvs3-kvcat/src/ -> 仅 dwpd.rs:254

### G-EFFC-07 [medium] GC 删除失败 10 次后的“隔离”等于永久搁置：不再重试、仍计入 tomb_phys、键被 claim 判为 tombstoned 不可重写；默认批量参数贴着超时

- **维度 / 类别 / 来源**：执行效率·控制面 / availability / new_in_r3；关联：OR-03, OR-16, OR-21
- **结论**（确认）：成立。两点补充：① 「重新发布恢复」并非绝对不可能，但默认的 sync 模式和 advisory 模式都会因 claim 返回 tombstoned 而跳过；只有 allow_unclaimed_writes=true 且 claim 请求本身失败时才会绕过，实际等同于只能重启。② 默认配置下容量压低并不明显（目录很小），主要后果是热前缀在一次约 20 min 的删除故障之后永久无法再写入，每次都重算，直到 kvcat 重启。
- **影响**：一次持续 20 min 以上的删除故障——RustFS 删除路径异常、过载导致批量持续超时，或 OR-03 中模板 IAM 缺少 seg/* 的删除权限——会把当时到期的墓碑成批隔离：空间不回收，淘汰需求被等量压低，usage 稳定在比 lw 高出“隔离字节/总容量”的位置；隔离量超过 (ew−lw)=17% 的容量时写入被关停，直到人工重启 kvcat。按模板 IAM 启用 segment 时，这条路径必然触发。
- **业内做法**：后台删除类任务的通行做法是带上限的退避持续重试并告警，而不是放弃：Kubernetes 控制器的 workqueue 对失败项做指数退避后持续重新入队（client-go util/workqueue 的 rate limiter）。
- **修复方向**：隔离改为“长退避继续重试并告警”（例如 5 min 到 1 h 封顶），并提供管理接口手动重试；隔离字节不计入 tomb_phys；对被隔离键的 claim 放行，允许覆盖写；整批超时属于结果未知，不计入逐键失败次数；批大小与并发按实测删除时延自适应，目标是 p99 批时延不超过超时的一半。
- **验证方式 / 待实测**：静态：state.rs:31-37 与 588-636（退避与隔离）、gc.rs:380-457（need 的口径）、683-727（重试入口只看 gc_retry_due）、872-1004（结果应用）、state.rs:1845-1848、put.rs:1424-1434 与 1576-1588。批时延 8.4 s 由开发者记录的饱和吞吐换算（500 ÷ (237/4)）。需要运行确认：让 DeleteObjects 对一批键持续返回 AccessDenied 25 min，观察 gc_poisoned_total、tombstones 与 usage 的走势，以及这些键随后的 claim 结果。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/state.rs:25`：`pub const GC_RETRY_MAX_FAILURES: u32 = 10;`
  - `crates/kvs3-kvcat/src/state.rs:606`：`if failures >= GC_RETRY_MAX_FAILURES {`
  - `crates/kvs3-kvcat/src/state.rs:614`：`next_at_ms: 0,`
  - `crates/kvs3-kvcat/src/gc.rs:412`：`let tomb_phys = tomb_bytes as f64 * ec;`
  - `crates/kvs3-kvcat/src/gc.rs:457`：`let need = (target_phys - tomb_phys - trash_pending_phys).max(0.0);`
  - `crates/kvs3-kvcat/src/state.rs:1847`：`ObjState::Tomb { .. } => "tombstoned",`
  - `crates/kvs3-engine/src/put.rs:1583`：`| Some(ClaimStatus::Tombstoned)`
  - `crates/kvs3-kvcat/src/gc.rs:912`：`if st.gc_record_delete_failure(k, now_ms) {`
- **批复官复核**：隔离、重试入口、claim 与容量口径均已逐行核对；reconcile 也会跳过 Tomb 状态的键，因此没有其他恢复途径。需要持续约 20 min 的删除故障才触发，影响有界，定为 medium。若同时存在 OR-08 的加载悬崖，唯一的恢复手段（重启）也会失效，应一并修复。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/state.rs:606`：`if failures >= GC_RETRY_MAX_FAILURES {`
  - `crates/kvs3-kvcat/src/state.rs:609`：`self.due_remove_for(key, old_at, dur);`
  - `crates/kvs3-kvcat/src/state.rs:1847`：`ObjState::Tomb { .. } => "tombstoned",`
  - `crates/kvs3-engine/src/put.rs:1583`：`| Some(ClaimStatus::Tombstoned)`
  - `crates/kvs3-kvcat/src/gc.rs:457`：`let need = (target_phys - tomb_phys - trash_pending_phys).max(0.0);`
  - `docs/ops-runbook.md:39`：`quarantined (counted in 'gc_poisoned_total', recovered by re-publish or kvcat restart).`

### G-EFFC-09 [medium] tentative（claim 提示）让对端请求无上界地 RETRY：claim 不随实例存活失效，写入方崩溃或 kvcat 不可达时最长卡到 claim TTL（60 s）

- **维度 / 类别 / 来源**：执行效率·控制面 / availability / new_in_r3；关联：OR-10, OR-14
- **结论**（确认）：成立，且不限于崩溃场景：正常情况下对端也要等写入方整个 PUT 作业完成并 publish，才会从 RETRY 变为 HIT，等待时间约为 PUT 时长加最多 1 s 的轮询延迟，可能超过重算时间（按模板系数，8192 token 约 0.45 s）。vLLM 每个调度步都会重新查询被推迟的请求。
- **影响**：写入方进程崩溃或被强杀时，它在途作业的 claim 不会被释放。此时被客户端重试、路由到其他实例的同一批会话，正好需要这些前缀键：lookup 得到 RETRY，请求被推迟，最长等到 claim 到期（60 s），而重算这几个 chunk 通常只需不到 1 s。kvcat 不可达期间引擎不再收到新的 delta，本地保留的提示同样要等到本地到期才消失。受影响的是与故障实例在途写入共享前缀的请求，数量有限，但首 token 延迟会多出几十秒。
- **业内做法**：协调服务把临时声明绑定到会话或租约的存活：etcd 的 lease 过期或撤销时，挂在其上的键全部删除（https://etcd.io/docs/v3.5/learning/api/#lease-api）；ZooKeeper 的 ephemeral 节点随会话结束而删除。
- **修复方向**：kvcat 侧让 claim 随持有者存活失效（超过两到三个心跳周期无心跳即视为释放），tentative 条目带上 owner 与起始时间；引擎侧给 RETRY 设等待上限（按预估重算时间，例如 1–2 s，超过即判 MISS）；delta 连续失败超过两个周期时清空本地提示；导出 RETRY 等待时长直方图。
- **验证方式 / 待实测**：静态：vllm_tier.py:320-390，presence.rs:499-534，kvcat state.rs:1774-1802 与 1830-1873，put.rs:1210-1234，vLLM 0.35.0 offloading/scheduler.py:443-473（并检索该文件无 lookup 推迟超时）。机制确定；实际触发频率取决于实例崩溃率与前缀共享程度。需要运行确认：实例 A 对一组键 claim 后 kill -9，立刻在实例 B 上发起共享该前缀的请求，测量首 token 延迟与 lookup_decisions_total{decision="tentative"} 的计数。
- **发现者证据**：
  - `python/kvs3/vllm_tier.py:370`：`if not d and probe is not None and int(probe(key)) & 8:`
  - `crates/kvs3-engine/src/presence.rs:512`：`let expiry = now_ms.saturating_add(ttl_ms);`
  - `crates/kvs3-kvcat/src/state.rs:1786`：`.filter(|(k, c)| c.exp_ms > now_ms && !final_state.contains_key(*k))`
  - `crates/kvs3-engine/src/put.rs:1224`：`let claim_ttl_s = CLAIM_TTL_S.max(inner.cfg.io.put_timeout_ms / 1000 + 10);`
  - `crates/kvs3-engine/src/config.rs:13`：`pub const CLAIM_TTL_S: u64 = 60;`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:467`：`case LookupResult.RETRY:`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:473`：`return hit_count if not defer_lookup else None`
  - `crates/kvs3-kvcat/src/state.rs:20`：`pub const HEARTBEAT_ACTIVE_MS: u64 = 5000;`
- **批复官复核**：kvs3 与 vLLM 两侧都没有等待上限，已核对。数据面核验者与代码、架构维度的 finder 也独立报告了 RETRY 问题，其中包括 tentative 分支清空整份 present_batch 导致调度线程重复探测整条前缀；计划中应合并为一项。影响限于与在途写入共享前缀的请求，定为 medium。正常路径下的等待时长需要实测。
- **批复官证据**：
  - `python/kvs3/vllm_tier.py:370`：`if not d and probe is not None and int(probe(key)) & 8:`
  - `crates/kvs3-kvcat/src/state.rs:1786`：`.filter(|(k, c)| c.exp_ms > now_ms && !final_state.contains_key(*k))`
  - `crates/kvs3-engine/src/put.rs:1224`：`let claim_ttl_s = CLAIM_TTL_S.max(inner.cfg.io.put_timeout_ms / 1000 + 10);`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:473`：`return hit_count if not defer_lookup else None`
  - `vllm-0.35.0:vllm/v1/core/sched/scheduler.py:1204`：`skip_request(request_queue)`

### G-EFFC-10 [medium] 目录的内存表示以十六进制字符串为主且多处重复：约 0.7–0.9 KB/对象，10M 对象常驻 7–9 GB，全量持久化时再翻倍

- **维度 / 类别 / 来源**：执行效率·控制面 / scalability / earlier_review_residual；关联：ZC-6, ST-2, OR-07, OR-08, G-EFFC-02
- **结论**（确认）：成立，约 0.7-0.9 KB/对象。仅在 durable 的百万级目录下有意义：5.5M 对象约 4-5 GB，10M 约 7-9 GB；默认 temp TTL 下约 1.6 万对象，十余 MB。默认配置下 temp 对象还会在 temp_index 中多存一份键，约 126 B。
- **影响**：10M 对象常驻约 7.1–9.2 GB，持久化与快照构建叠加时峰值约 15–19 GB；frontier 每项约 0.41–0.46 KB，500 req/s 时再加 4.4–5 GB。约 7000 万个小堆块在 glibc 下容易碎片化，瞬时深拷贝释放后 RSS 难以回落。kvcat 与 RustFS 同机，这部分内存直接挤占页缓存。体积也决定了持久化、深拷贝与重启的耗时（G-EFFC-02、G-EFFC-04、OR-08）。
- **业内做法**：元数据服务普遍用定长二进制键与紧凑记录控制每条目开销：JuiceFS 文档给出 Redis 元数据引擎约 300 B/文件的量级（Redis 最佳实践一节）；Redis 自身的 listpack、intset 等编码也是为降低每条目开销。
- **修复方向**：键用 36 字节定长二进制表示，parent 用对象索引（u32）代替字符串，xxh3 存 u64、MAC 存 [u8;32]，segment 用段表下标；对象放进 slab 或 arena，各索引只存 id；目标不超过 200 B/对象；kvcat 换用 jemalloc 或 mimalloc；导出 bytes_per_object 与 RSS 指标并在基准里断言。
- **验证方式 / 待实测**：静态：按 state.rs:137-160 的字段逐项计算 Obj 大小，按 state.rs:199-268 列出各索引；装载率与 malloc 对齐为常见取值的估算，误差约 ±20%。需要运行确认：灌入 1M 真实形态对象后读取 kvcat 的 RSS，并在一次全量持久化与一次快照构建期间采样峰值。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/state.rs:201`：`pub objs: HashMap<String, Obj>,`
  - `crates/kvs3-kvcat/src/state.rs:141`：`pub parent: String,`
  - `crates/kvs3-kvcat/src/state.rs:153`：`pub seg: String,`
  - `crates/kvs3-kvcat/src/state.rs:202`：`pub child_count: HashMap<String, u32>,`
  - `crates/kvs3-kvcat/src/state.rs:223`：`pub present_keys: BTreeSet<String>,`
  - （不存在性）`crates/kvs3-kvcat`：grep -rn 'global_allocator\\|jemalloc\\|mimalloc' crates/kvs3-kvcat/ crates/kvs3-common/ Cargo.toml 无命中：kvcat 使用 glibc 默认分配器（引擎在 crates/kvs3-engine/src/lib.rs:20 用了 jemalloc）
- **批复官复核**：我按字段重算：Obj 约 152 B，桶 176 B，键、parent、xxh3 堆块合计 192 B，加两份索引，约 0.71 KB，与原文一致。它同时决定深拷贝、持久化与重启的耗时，应作为 checkpoint 改造的一部分处理。装载率与分配器对齐为常见取值的估算，约 ±20%。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/state.rs:201`：`pub objs: HashMap<String, Obj>,`
  - `crates/kvs3-kvcat/src/state.rs:202`：`pub child_count: HashMap<String, u32>,`
  - `crates/kvs3-kvcat/src/state.rs:223`：`pub present_keys: BTreeSet<String>,`
  - `crates/kvs3-kvcat/src/snapshot.rs:230`：`objs: st.objs.clone(),`
  - （不存在性）`crates/kvs3-kvcat`：grep -rnE "global_allocator\|jemalloc\|mimalloc" crates/kvs3-kvcat/ crates/kvs3-common/ Cargo.toml -> 无输出（exit=1）：使用系统默认分配器

### G-EFFC-12 [medium] DWPD 写量计量在模板配置下恒为 0，全局写令牌桶从不扣减；读写份额按每个 kvcat、每个 ns 各自分满整条链路

- **维度 / 类别 / 来源**：执行效率·控制面 / operability / earlier_review_residual；关联：C-11, OR-12, OR-38
- **结论**（部分成立）：计量失效属实：把挂载点传给 nvme smart-log，失败被静默跳过，读数恒为 0，dwpd_24h 与 7 天告警永不生效，令牌桶的 try_take 只在测试中调用。但「写寿命保护在模板部署下不起作用」说得过重：kvcat 仍按静态的 1 DWPD 预算（约 995.6 MB/s）下发 write_grant，引擎默认 enforce_write_budget=true 会执行。失去的是按实际写放大校准与告警。更实际的风险是份额按每个 ns、每个 kvcat 各自分满：K 个模型共用一台存储时，写预算与链路份额都会放大到 K 倍，而计量为 0 使其不可见。
- **影响**：SSD 写寿命保护在模板部署下不起作用，且从指标上看不出来。多模型共用存储服务器时，读份额合计可达链路容量的 K 倍，准入基于的带宽假设失真，读作业相互挤压后表现为超时与熔断。第一轮 C-11 的结论仍然成立；HEAD 只新增了按桶核算容量的可选模式。
- **修复方向**：从挂载点解析出块设备（/sys/block 或 findmnt），零读数时告警并拒绝以 smart_log 模式启动；链路与写预算设成跨 ns、跨 kvcat 的单一份额域（由一个协调者分配，或在配置里显式给每个 kvcat 分配上限）；用模板配置做一条契约测试。
- **验证方式 / 待实测**：静态：dwpd.rs:85-101、170-191、247-259，deploy/kvcat/kvcat.toml:20-25，state.rs:2103-2207，main.rs:342-388。需要运行确认：按模板启动 kvcat 后查看 kvs3_kvcat_write_bytes_total 与 kvs3_kvcat_dwpd_24h 是否恒为 0；两个 ns 各有一个满需求实例时查看两者的 read_grant_bytes_per_s 之和。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/dwpd.rs:253`：`let devices: Vec<String> = cfg.volumes.clone();`
  - `crates/kvs3-kvcat/src/dwpd.rs:90`：`.arg("smart-log")`
  - `crates/kvs3-kvcat/src/dwpd.rs:94`：`if res.status.success() {`
  - `deploy/kvcat/kvcat.toml:21`：`write_meter_source = "smart_log"`
  - `deploy/kvcat/kvcat.toml:22`：`volumes = ["/mnt/nvme0", "/mnt/nvme1", "/mnt/nvme2", "/mnt/nvme3", "/mnt/nvme4",`
  - `crates/kvs3-kvcat/src/state.rs:2175`：`let read_grants = read_demand_shares(&read_demands, &read_emas, &read_weights, link, 0.1);`
  - （不存在性）`crates/kvs3-kvcat/src`：grep -rn "\.try_take(" crates/kvs3-kvcat/src/ 只命中 dwpd.rs:334-339（测试模块内）
- **批复官复核**：设备与挂载点混用、静默跳过、try_take 仅在测试中调用均已核对。静态预算的存在使后果减轻，但多模型共用存储时的成倍分配是真实的容量与寿命风险，保持 medium。nvme 命令对挂载点的行为需要在目标机上确认一次。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/dwpd.rs:253`：`let devices: Vec<String> = cfg.volumes.clone();`
  - `crates/kvs3-kvcat/src/dwpd.rs:94`：`if res.status.success() {`
  - `deploy/kvcat/kvcat.toml:22`：`volumes = ["/mnt/nvme0", "/mnt/nvme1", "/mnt/nvme2", "/mnt/nvme3", "/mnt/nvme4",`
  - `crates/kvs3-kvcat/src/config.rs:293`：`20.0 * 7.68e12 * self.dwpd_budget * 0.7 / (1.25 * 86400.0)`
  - `crates/kvs3-engine/src/config.rs:174`：`enforce_write_budget: true,`
  - `crates/kvs3-kvcat/src/state.rs:2175`：`let read_grants = read_demand_shares(&read_demands, &read_emas, &read_weights, link, 0.1);`

### V-EFF-1-A2 [medium] kvcat 全部 namespace 共用一把 std RwLock 且在 tokio worker 上同步持锁：写者优先加每实例每秒的心跳写锁，使任何 O(N) 读持锁都变成全服务停顿

- **维度 / 类别 / 来源**：执行效率·控制面 / scalability / r4_understated；关联：OR-08, OR-09, OR-10, OR-13, OR-14, OR-16
- **结论**（确认）：事实成立：全部 ns 共用一把写者优先的 std RwLock，且在 tokio worker 上同步持锁。但它自身的增量影响低于原评级：秒级停顿来自 OR-08、OR-09、OR-13 的 O(N) 持锁操作，已在那里计入；模板为每个模型桶部署一个 kvcat，通常只有一个活跃 ns，因此「每 ns 一把锁」单独做收益有限。首要原则应是锁内不做 O(N) 工作，其次才是拆锁。
- **影响**：每次长持锁期间，所有 ns 的 heartbeat/report/claim/publish/delta/segmap/snapshot 全部停顿；被阻塞的请求数达到 worker 数（等于核数）后，连 /v1/healthz 与 /metrics 也无响应。停顿时长即各项的持锁时长：全量持久化每 300s 一次，1M 约 0.3-0.75s、5.5M 约 1.7-4s；segment 模式的 sweep 每页 0.2-1.9s；retire 为 1.5-5s/1M（均为估算）。segment 模式下 GET job 同步依赖 segmap，停顿直接变成冷层加载的时延或失败（FAIL_TRANSIENT 后重算）；legacy 模式下影响 claim（PUT 启动）与 delta 的新鲜度。一个 ns 的 retire 或持久化会拖慢其他模型的 ns。
- **业内做法**：Tokio 官方教程的 Shared state 章节建议：锁竞争成为问题时改用分片锁或由专门任务管理状态；阻塞或 CPU 密集工作应放入 spawn_blocking（tokio.rs/tokio/tutorial/shared-state；docs.rs 的 tokio::task::spawn_blocking）。元数据服务通常采用 MVCC 使读不阻塞写（etcd 的 bbolt、RocksDB snapshot）或分片锁（如 DashMap）。
- **修复方向**：把锁粒度降到每 ns（如 HashMap<String, Arc<RwLock<NsState>>>），并可进一步按 key 分片；规定任何持锁段的元素或时间上限（如不超过 4096 个元素或 1ms）并在批间让出；克隆、编码、Fuse 构建、retire 等重段移入 spawn_blocking 或专用线程；heartbeat 改用原子量更新 last_active 与读取开关，不取写锁；为只读路径（delta/segmap/snapshot）提供 ArcSwap 只读视图或 MVCC 快照；引擎本地缓存 seg 映射，解除 GET 对 kvcat 的同步依赖。
- **验证方式 / 待实测**：静态：确认锁的定义、各持锁点的读写类型与作用域、handler 的同步调用方式、状态路径无 spawn_blocking，并对照 Rust std 1.83 的 futex RwLock 源码确认写者优先。停顿时长需运行确认：在 1M/5.5M 对象、16/100 个模拟实例下注入一次全量持久化、retire 或 sweep，采集各接口的 max 时延、tokio 被阻塞的 worker 数（tokio-console 或 runtime metrics）以及 /v1/healthz 探测结果。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/state.rs:1281`：`pub namespaces: RwLock<HashMap<String, NsState>>,`
  - `crates/kvs3-kvcat/src/state.rs:4`：`use std::sync::{Arc, Mutex, RwLock};`
  - （外部）https://raw.githubusercontent.com/rust-lang/rust/1.83.0/library/std/src/sys/sync/rwlock/futex.rs：state & MASK < MAX_READERS && !has_readers_waiting(state) && !has_writers_waiting(state)
  - `crates/kvs3-kvcat/src/state.rs:2119`：`let mut map = self.namespaces.write().unwrap();`
  - `crates/kvs3-kvcat/src/api.rs:260`：`Json(st.state.heartbeat(&id, &req, real_now_ms())).into_response()`
  - `crates/kvs3-kvcat/src/main.rs:16`：`let rt = tokio::runtime::Builder::new_multi_thread()`
  - （不存在性）`crates/kvs3-kvcat/src`：grep -rnE 'spawn_blocking\|block_in_place' crates/kvs3-kvcat/src/ -> 仅 dwpd.rs:254（读取 NVMe SMART），状态相关路径均无
  - `crates/kvs3-engine/src/get.rs:1160`：`match tokio::time::timeout(wait, kvcat.segmap(&ns_id, &kids_req)).await {`
- **批复官复核**：作为共同根因，它决定了其他 O(N) 操作的影响范围，必须在计划中统一治理。为避免与 OR-08 重复计分，定为 medium。与 G-EFFC-06 合并。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/state.rs:1281`：`pub namespaces: RwLock<HashMap<String, NsState>>,`
  - `crates/kvs3-kvcat/src/state.rs:2119`：`let mut map = self.namespaces.write().unwrap();`
  - `crates/kvs3-kvcat/src/api.rs:260`：`Json(st.state.heartbeat(&id, &req, real_now_ms())).into_response()`
  - `crates/kvs3-engine/src/get.rs:1160`：`match tokio::time::timeout(wait, kvcat.segmap(&ns_id, &kids_req)).await {`
  - （外部）https://raw.githubusercontent.com/rust-lang/rust/1.83.0/library/std/src/sys/sync/rwlock/futex.rs：state & MASK < MAX_READERS && !has_readers_waiting(state) && !has_writers_waiting(state)

### V-EFF-1-A4 [medium] 启动 WAL 回放在每个段之后全量 rebuild_indexes：恢复时间为 O(段数×N)，而回放本身已增量维护索引

- **维度 / 类别 / 来源**：执行效率·控制面 / availability / missed_by_r4；关联：OR-08, OR-10
- **结论**（确认）：成立，与 G-EFFC-04 是同一问题。默认最多 9 个冗余重建；在当前 64 MiB 上限内（不超过约 50 万对象）估约 5-10 s，百万级以上才显著。
- **影响**：kvcat（单点控制面）重启的不可用时间被放大：rebuild_indexes 对每个 Present 对象至少做 1 次 key 克隆、一次乱序的 BTreeSet<String> 插入和一次 child_count 哈希插入，估 1.5-3µs/对象，即 1M 约 1.5-3s/次、5.5M 约 8-17s/次、10M 约 15-30s/次；冗余部分（最多约 9 次）在 1M 时约 14-27s、5.5M 时约 1.2-2.6min、10M 时约 2.3-4.5min（估算）。在 OR-08 的 64MiB 问题修复后，这会成为大规模下重启耗时的主要部分之一。
- **业内做法**：日志结构存储的恢复通常只做增量重放：例如 RocksDB 启动时把 WAL 记录逐条写回 memtable，不在每个日志文件之后重建全量索引；ARIES 的 redo 阶段同样按记录增量应用。
- **修复方向**：去掉 apply_wal_to_ns 末尾的 rebuild_indexes（回放已增量维护），或在全部 WAL 段回放完成后只重建一次；进一步可在加载时先合并 WAL 再建索引，并以排序后的 key 批量构建 BTreeSet，而不是乱序逐条插入。
- **验证方式 / 待实测**：静态：确认三处调用关系以及回放函数对索引的增量维护。耗时需运行确认：以 1M/5.5M 对象加 9 个 WAL 段做冷启动，分别统计 state 解码、首次重建、每段回放与每段重建的耗时。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:1128`：`ns_state.rebuild_indexes();`
  - `crates/kvs3-kvcat/src/snapshot.rs:212`：`ns_state.replay_add_present(m, now_ms);`
  - `crates/kvs3-kvcat/src/state.rs:787`：`self.insert_present_impl(&meta.key, meta, now_ms, now_ms, false)`
  - `crates/kvs3-kvcat/src/snapshot.rs:223`：`ns_state.rebuild_indexes();`
  - `crates/kvs3-kvcat/src/snapshot.rs:801-876`：`for seg in segs {`
- **批复官复核**：调用关系与冗余性已确认。修复只需删除一行或移到全部段回放之后，与 OR-08 同批完成。耗时为估算。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:876`：`match apply_wal_to_ns(ns_state, &wal, now_ms) {`
  - `crates/kvs3-kvcat/src/snapshot.rs:223`：`ns_state.rebuild_indexes();`
  - `crates/kvs3-kvcat/src/snapshot.rs:212`：`ns_state.replay_add_present(m, now_ms);`
  - `crates/kvs3-kvcat/src/state.rs:426`：`self.present_keys.insert(k.clone());`

### V-EFF-1-A5 [medium] 规模与并发相关的测试不具代表性：profile 用 12 字节顺序 key、测试存储不带 64MiB 上限、没有并发写入下的快照构建测试，CI 也不运行 profile

- **维度 / 类别 / 来源**：执行效率·控制面 / test / missed_by_r4；关联：OR-07, OR-08
- **结论**（确认）：成立。补充：规模基准中的对象全部是 durable，而默认路径是 temp 加 300 s TTL，因此默认部署的稳态与 durable 的大目录都没有被测试覆盖。
- **影响**：开发者据此得到「100k 对象压缩后 1,147,004B」即 11.5B/对象的结论（dev-docs/R3_PROFILE_2026-12-23.md 第 62 行），比真实熵数据的 134-190B/对象小一个数量级，这直接导致 state-latest 的 64MiB 悬崖（OR-08）以及 R4 的阈值估计偏差未被发现；快照饥饿（A1）与全局锁停顿（A2）同样没有任何测试或基准能够暴露。后续优化若沿用这些基准，会系统性高估容量与性能。
- **业内做法**：存储系统的规模结论通常来自具有代表性键分布的专用基准并纳入回归，例如 RocksDB 的 db_bench、etcd 的 benchmark 工具；并发正确性常用确定性调度或仿真测试（Rust 生态的 loom、shuttle，FoundationDB 的确定性仿真）。
- **修复方向**：新增真实熵数据生成器（随机 32B hash、parent 链、可选 seg/mac/frontier）与 1M/5M/10M 规模基准，并设 CI 门禁：字节/对象、持久化与重启加载成功、最大持锁时长、并发写入下 /snapshot 的成功率；MemoryStore 增加可配置的响应体上限以复现 S3Store 的行为；增加「持续 publish 加并发 snapshot/persist/delta」的并发测试（可用 loom、shuttle 或多任务压测）；夜间任务运行被忽略的 profile 并归档结果。
- **验证方式 / 待实测**：静态：阅读 profile_tests.rs 全文、MemoryStore::get、相关单测与 CI 配置；grep 确认 kvcat 与 tests/ 中没有与 TooLarge 或 MAX_RESPONSE_BODY 相关的用例。体积差异由本次合成实测（134-190B/对象）与开发者文档数字（11.5B/对象）对比得出；可用真实部署的 state_bytes_written_total 与 kvs3_kvcat_objects 进一步确认。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/profile_tests.rs:184`：`format!("key-{i:08}"),`
  - `crates/kvs3-kvcat/src/profile_tests.rs:46`：`parent: "-".into(),`
  - `crates/kvs3-common/src/s3/memory.rs:227`：`async fn get(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError> {`
  - （不存在性）`crates/kvs3-kvcat`：grep -rnE 'TooLarge\|MAX_RESPONSE_BODY' crates/kvs3-kvcat/ tests/ -> 无输出（exit=1）
  - `crates/kvs3-kvcat/src/state.rs:3442`：`let (a, b) = tokio::join!(`
  - `.github/workflows/ci.yml:24`：`run: cargo test --workspace`
- **批复官复核**：同一压缩方法下，顺序短键为 8.6 B/对象，真实形态键为 130-185 B/对象，相差约 15-21 倍，直接解释了 OR-08 为何未被发现。它是其余各项回归验证的前提，保持 medium，应在改造开始前先补齐。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/profile_tests.rs:184`：`format!("key-{i:08}"),`
  - `crates/kvs3-kvcat/src/profile_tests.rs:46`：`parent: "-".into(),`
  - `crates/kvs3-common/src/s3/memory.rs:227`：`async fn get(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError> {`
  - `crates/kvs3-kvcat/src/state.rs:3442`：`let (a, b) = tokio::join!(`
  - `.github/workflows/ci.yml:24`：`run: cargo test --workspace`

### G-CODE-05 [medium] RDMA uncertain GET 的延迟释放令牌在「先到期、后轮询」时丢失：drain 期间产生的 uncertain 完成会让 vLLM reset_cache 断言失败，槽位永久处于 deferred

- **维度 / 类别 / 来源**：代码成熟度 / integration / missed_by_r4；关联：OR-25（close 不等待 RDMA release）；R4 强项 2 把 deferred release 列为已工程化设计
- **结论**（部分成立）：丢令牌的时序成立：drain 期间以 uncertain 结束的 RDMA GET，其令牌在 drain_jobs 返回后先于完成项被取走，vLLM 拿到永不置位的事件并触发 reset_cache 断言。需更正两点：断言在 vLLM 0.35.0 中作为该次 sleep/reset 调用的失败返回，不会使 EngineCore 崩溃；槽位也不是永久 deferred，下一次 drain_jobs 会置位并释放，重试即可成功。
- **影响**：仅 rdma.mode=get/rdma 生效（默认 http）。任何一次 reset_cache（sleep、reset_prefix_cache、权重更新）若与一个以 uncertain 结束的在途 RDMA GET 重叠，就会在 EngineCore 的 reset 路径抛 AssertionError；以 python -O 运行时断言被跳过，但对应主层 chunk 永久留在 deferred 集合不回收，tier 的 has_pending_work 因 self._rel 非空恒为 True（引擎无法进入空闲）。另外 drain 会在持有 vLLM 管理器锁的情况下阻塞最长 65 s。
- **业内做法**：vLLM v0.35.0 SecondaryTierManager.drain_jobs 契约（vllm/v1/kv_offload/tiering/base.py:422-424）：every JobResult.deferred_release event must be set before this returns；TieringOffloadingManager.reset_cache 以断言强制该契约。
- **修复方向**：让令牌与事件的配对与时序无关：get_finished_jobs 改为先 poll() 建事件、再处理 released_tokens()；保留「已释放但尚未配对」的令牌集合，建事件时若令牌已释放则立即 set；drain_jobs 在 await_releases 之后先消费引擎完成项（结果放入 _done）并对其事件立即 set 再返回；或在完成项中直接携带 ready_at，由 Python 自行判定。补单测：「先 released、后 poll」与「drain 期间产生带 release_token 的完成项」两种顺序。
- **验证方式 / 待实测**：静态：vllm_tier.py get_finished_jobs/drain_jobs/_release_event、lib.rs take_ready_rdma_releases/await_rdma_releases、get.rs call_get_into 超时分支与 release_token 生成、vLLM manager.py reset_cache/_complete_promotion/_complete_deferred_releases 逐行对照；仓库现有测试只覆盖「先 poll 后 released」。运行期：FakeEngine 中令 released=[7] 且 polled=[Completion(.., ok=[False], release_token=7)] 同时存在后调用 get_finished_jobs，断言返回的 deferred_release.is_set()（当前应为 False）；模拟 RDMA 服务端超时期间调用真实 vLLM 0.35.0 的 reset_cache 复现断言。
- **发现者证据**：
  - `python/kvs3/vllm_tier.py:594-595`：`for t in self._eng.released_tokens(): ⏎ ev = self._rel.pop(t, None)`
  - `python/kvs3/vllm_tier.py:599`：`for c in self._eng.poll():`
  - `python/kvs3/vllm_tier.py:629`：`rel = self._release_event(c) if bad else None`
  - `python/kvs3/vllm_tier.py:686-687`：`self._eng.drain(cancel_queued=True) ⏎ self._eng.await_releases()`
  - `crates/kvs3-engine/src/lib.rs:1114-1115`：`if r.ready_at_ms <= now { ⏎ ready.push(r.token);`
  - `crates/kvs3-engine/src/get.rs:107`：`let attempted = rdma.is_some();`
  - `crates/kvs3-engine/src/get.rs:1516-1517`：`let release_token = if uncertain_flags.iter().any(|&u| u) { ⏎ inner.register_rdma_release()`
  - `crates/kvs3-engine/src/config.rs:292-293`：`transfer_timeout_ms: 60_000, ⏎ release_margin_ms: 5_000,`
- **批复官复核**：仅 rdma.mode=get|rdma（非默认），且要求 drain 恰与超时或 5xx 的 RDMA GET 重叠。代价是调度线程阻塞最长 65 s 后本次重置失败、sleep 路径上引擎停在 paused 状态等待重试。有界、可重试，medium。与 V-CODE-2-A1 为同一问题，应合并。
- **批复官证据**：
  - `python/kvs3/vllm_tier.py:594`：`for t in self._eng.released_tokens():`
  - `python/kvs3/vllm_tier.py:629`：`rel = self._release_event(c) if bad else None`
  - `python/kvs3/vllm_tier.py:688`：`for ev in self._rel.values():`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1322`：`assert not self._deferred_releases, (`
  - `vllm-0.35.0:vllm/v1/engine/core.py:2135`：`output.failure_message = f"Call to {name} method failed: {str(e)}"`
  - `crates/kvs3-engine/src/config.rs:293`：`release_margin_ms: 5_000,`

### G-CODE-06 [medium] segment 打包没有段级活性核算与压实：GC 按逻辑字节记「已释放」，仍被引用的段不回收物理空间，statvfs 口径下持续过度淘汰、accounted 口径下低估占用

- **维度 / 类别 / 来源**：代码成熟度 / correctness / missed_by_r4；关联：OR-11（segment 元数据不自描述）、OR-16（GC 扫描开销）、R2-32（trash 核算）；R4 未评估段级空间回收
- **结论**（确认）：成立：墓碑时按逻辑字节计 freed，仍被引用的段只清元数据，且同样字节被当作待回收在 trash_grace_s 内从 need 扣除，全仓没有压实。严重度下调：statvfs 口径下的后果是过度淘汰（1/f 倍）而不是写满磁盘，且前提是 segment 开启并进入水位淘汰。
- **影响**：前提：io.segment_max_chunks>=2（默认关闭）且容量进入 hw 以上的稳态（缓存层的常态）。记 f 为被淘汰字节中随整段死亡而真正释放的比例：要让占用下降 X，GC 需要销毁 X/f 的缓存条目。按模板 hw=0.85、lw=0.75、153.6 TB：一轮目标约 15.4 TB 物理字节≈59 万个 20 MiB chunk（按 ec_factor=1.25）；f=0.5 时多销毁一倍，热前缀头部与冷尾部共段时 f 更低，极端情况下冷数据被逐轮清空而占用仍不降；被钉住的死空间永久占用容量，有效缓存容量随运行时间单调缩水。两种 usage 口径都得不到正确结果。
- **业内做法**：把多个值打包进大对象的存储都配有垃圾回收/压实：RocksDB BlobDB 在 compaction 中按 blob_garbage_collection_age_cutoff 重写最老 blob 文件里的存活值，并用 blob_garbage_collection_force_threshold 在垃圾比例过高时强制回收（https://github.com/facebook/rocksdb/wiki/BlobDB）；Bitcask merge、Haystack volume compaction 同理。
- **修复方向**：kvcat 为每个 segment 维护 live/dead 字节与最近访问时间；淘汰以段为粒度打分（整段最冷优先），或至少让 need/freed 只统计能物理释放的字节；对 dead 比例超过阈值的段在写预算内做压实（存活行重写到新段、更新放置后删除旧段），或改为按前缀链对齐、不跨请求混装的小段；导出 seg_dead_bytes、段存活率直方图并真正维护 usage_drop_stall_total；在 mocks3 上补「部分存活段在 GC 后占用不降」的回归测试。
- **验证方式 / 待实测**：静态：gc.rs 淘汰/到期/immediate_purge/trash 核算、state.rs seg_refs 仅统计 Present、reconcile.rs sweep 仅删未引用段、vllm_tier.py 按 class 合并均逐行确认；grep 确认无压实逻辑、usage_drop_stall_total 无递增点。运行期：mocks3 + mock usage，写入若干 8-chunk 段后只持续访问每段第 1 个 chunk，把 usage 置于 hw 以上，观察 gc tombstoned 持续增长而桶内字节数不变；在真实负载上统计 f。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/gc.rs:525`：`freed += len as f64 * ec;`
  - `crates/kvs3-kvcat/src/gc.rs:755-757`：`let refs = st.map(|st| st.seg_ref_count(seg)).unwrap_or(0); ⏎ if refs > 0 { ⏎ immediate_purge.push((gi, ki));`
  - `crates/kvs3-kvcat/src/gc.rs:809`：`push_trash_pending(state, now_ms, phys);`
  - `crates/kvs3-kvcat/src/gc.rs:457`：`let need = (target_phys - tomb_phys - trash_pending_phys).max(0.0);`
  - `crates/kvs3-kvcat/src/gc.rs:77-78`：`if now_ms.saturating_sub(front.purge_at_ms) >= grace_ms { ⏎ q.pop_front();`
  - `crates/kvs3-kvcat/src/gc.rs:396`：`(present_bytes.saturating_add(tomb_bytes)) as f64 * ec / total as f64`
  - `crates/kvs3-kvcat/src/state.rs:674`：`self.seg_ref_dec(&seg);`
  - `python/kvs3/vllm_tier.py:555`：`bucket = self._pending_stores.setdefault(plan.cls, [])`
- **批复官复核**：核算逻辑逐行确认。f 的取值未测：同一作业打包的是连续链，LRU 会把它们一起淘汰，f 接近 1；Python 跨请求合并的段冷热混杂，f 才会明显偏低。默认关闭，加上默认 300 s TTL 让水位淘汰几乎不会触发，当前影响有限，medium；若计划默认开启 segment，则是启用前的必备项。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/gc.rs:525`：`freed += len as f64 * ec;`
  - `crates/kvs3-kvcat/src/gc.rs:757`：`immediate_purge.push((gi, ki));`
  - `crates/kvs3-kvcat/src/gc.rs:809`：`push_trash_pending(state, now_ms, phys);`
  - `crates/kvs3-kvcat/src/gc.rs:457`：`let need = (target_phys - tomb_phys - trash_pending_phys).max(0.0);`
  - `crates/kvs3-kvcat/src/gc.rs:396`：`(present_bytes.saturating_add(tomb_bytes)) as f64 * ec / total as f64`
  - （不存在性）`crates/`：命令：grep -rn -i "compact\\|repack\\|dead_bytes\\|live_bytes" crates/kvs3-kvcat/src crates/kvs3-engine/src/put.rs → 仅 snapshot.rs:1884 一个测试函数名；grep -rn "usage_drop_stall_total.fetch_add" crates → 无输出

### G-CODE-08 [medium] kvcat WAL 读取失败被静默忽略，且同一 state_id 下的时间线分叉会把旧时间线的 WAL 段拼接重放

- **维度 / 类别 / 来源**：代码成熟度 / correctness / earlier_review_residual；关联：R2-30（PARTIALLY_FIXED：state 已 fail-closed，WAL 仍 fail-open）；OR-11、OR-22、OR-39、OR-43；第一轮 C-9（seq 时间线复用）
- **结论**（确认）：成立。WAL 的 LIST/GET/解码失败只打日志并以截断状态上线；state_id 跨重启不变，下一次重启会把被放弃时间线中 seq 更大的后缀接到新时间线之后。补充：若清理因模板 IAM 缺 meta 桶 DeleteObject 而失败，即使中间做过全量持久化，旧段仍会在其 last_seq 大于新 base 时被重放。
- **影响**：单次重启且 WAL 不可读：目录静默回退最多 persist_full_interval_s=300 s（引擎 control.seq 也被拉回）；其间发布的 segment chunk 元数据丢失并在 1 h 后被孤儿清扫——OR-11 的触发面由「非正常退出」扩大到「启动时一次瞬时 S3 错误」。两次重启叠加：旧时间线的 remove 被应用到新时间线 → 有效对象被墓碑并在 grace 后物理删除；被裁掉的新时间线 delta 对应的发布丢失。kvcat 与 RustFS 同机、节点重启后 RustFS 尚未就绪，正是 WAL LIST 失败与 kvcat 重启密集出现的时刻；按 R4 OR-03，随附 IAM 缺 kvcat-meta 的 DeleteObject 时 cleanup 永不成功，分叉窗口持续到新时间线的 seq 超过旧时间线最大值。不会导致错误命中，属于静默丢缓存与目录损坏。
- **业内做法**：PostgreSQL 用 timeline ID 区分恢复后的不同历史并把它编码进 WAL 段文件名，保证新时间线不会与旧时间线的 WAL 混用（https://www.postgresql.org/docs/current/continuous-archiving.html#BACKUP-TIMELINES）；Kafka 以 leader epoch 截断分叉日志（KIP-101）。
- **修复方向**：WAL 的 LIST/GET/解码错误与 state 同等对待：有界重试后拒绝启动，或把 ns 标记为降级（禁止 segment 孤儿清扫与持久化覆盖，并计入 persisted_load_errors_total）；为每次进程启动/每次 base 加载生成新的时间线 ID，写入 state-latest、WAL 键名与 PersistedWal，回放只接受时间线链一致的段；部分回放后在对外服务前先完成一次 full persist 并删除或改名隔离 seq 更大的旧段；state/WAL 写入使用条件写；所有改变对象放置的更新都进入 delta/WAL；delta 协议携带目录 incarnation，引擎发现变化时重拉快照。
- **验证方式 / 待实测**：静态：snapshot.rs replay_wal_for_ns/load_wal_at/load_all_persisted_checked/persist_incremental_ns_locked、state.rs state_id 与 insert_present_impl 的同内容重发布分支逐行推演上述序列；grep 确认回放路径无重试、无每次启动的标识。运行期：MemoryStore/mocks3 故障注入——第一次重启时让 wal/ 的 LIST 返回 503，写入若干 delta 后在 full persist 前再次重启，比较重启前后的 objs/seq；同时检查 persisted_load_errors_total 是否变化（预期不变）。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:756`：`"kvs3-kvcat warning: WAL list for ns {ns} failed: {e}; using base state only"`
  - `crates/kvs3-kvcat/src/snapshot.rs:816`：`"kvs3-kvcat warning: WAL segment for ns {ns} missing/corrupt: {}; stopping WAL replay",`
  - `crates/kvs3-kvcat/src/snapshot.rs:654-655`：`/// full persist clears it). All decode/GET failures are logged and ignored: ⏎ /// the WAL is an optimization, the base state remains authoritative.`
  - `crates/kvs3-kvcat/src/snapshot.rs:1164`：`state.mark_loaded_persisted(&ns, loaded_seq);`
  - `crates/kvs3-kvcat/src/snapshot.rs:512`：`let wal_seq = state.persisted_wal_seq(ns).unwrap_or(base);`
  - `crates/kvs3-kvcat/src/snapshot.rs:610`：`let key = wal_segment_key(&state.cfg.s3_bucket, ns, state_id, first_seq, last_seq);`
  - `crates/kvs3-kvcat/src/state.rs:213-214`：`#[serde(default = "fresh_state_id")] ⏎ pub state_id: u64,`
  - `crates/kvs3-kvcat/src/snapshot.rs:806`：`if seg.state_id != ns_state.state_id {`
- **批复官复核**：我按代码重推了 base=100、旧段 101-150/151-200、新段 101-130/131-170 的排序与裁剪，得到两条历史拼接的结论。单次读失败即可回滚最多 300 s 已持久化的变更，segment 行不可恢复；拼接需要 300 s 内二次非正常重启，或清理长期失败。后果限于缓存有效性（读路径有内容校验），medium。与 V-CODE-1-A03 合并。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:756`：`"kvs3-kvcat warning: WAL list for ns {ns} failed: {e}; using base state only"`
  - `crates/kvs3-kvcat/src/snapshot.rs:814`：`let Some(wal) = maybe_wal else {`
  - `crates/kvs3-kvcat/src/snapshot.rs:512`：`let wal_seq = state.persisted_wal_seq(ns).unwrap_or(base);`
  - `crates/kvs3-kvcat/src/snapshot.rs:850`：`.filter(|d| d.seq > ns_state.seq)`
  - `crates/kvs3-kvcat/src/snapshot.rs:806`：`if seg.state_id != ns_state.state_id {`
  - `crates/kvs3-engine/src/lib.rs:2546`：`ctrl.seq = d.seq;`

### G-CODE-09 [medium] Python store 合并与 vLLM 作业/背压契约不匹配：仅在轮询时 flush（实际多等一个引擎步）、把 N 行的耗时记到 1 行字节上、一次失败扇出为 N 次连续失败、L3 看不到缓冲中的父键

- **维度 / 类别 / 来源**：代码成熟度 / integration / missed_by_r4；关联：OR-05（R4 只覆盖 drain 取消合并写）；R2 I-3（模板背压水位与逐作业语义不符）
- **结论**（确认）：四点均成立（前提 segment_max_chunks>=2）。补充一个放大项：真实引擎的 failures 为 bytes，Python 识别不了，busy、预算不足等 skip 也按 FAIL_TRANSIENT 上报，所以一个含 ≥3 个 part 的合并作业只要被 skip（不必真失败）就会连续计 3 次失败并立即触发背压。
- **影响**：前提：segment_max_chunks>=2（默认关闭）。按模板水位 high=0.05、low=0.025 s/MiB 与 20 MiB 行，1-key 作业的耗时阈值为 1.0 s / 0.5 s。步长为 D 时非合并路径约 D，合并路径约 2D+上传：D=0.3 s → 0.6 s=0.03 s/MiB（高于 low，进不了 healthy 快路径）；D=0.5 s → 1.0 s=0.05 s/MiB，触发 ThrottledDropPolicy 按比例丢弃级联写入，而存储本身并不慢。failure_threshold=3 时，一个 ≥3 行的合并作业失败即置压：EMA 被抬到 0.2 s/MiB，按 2 s 半衰期降到 low 约需 6 s，其间写入全丢。L3 盲区在「同一链相邻两步各产出 1 个 chunk」时使该请求只存下第一个 chunk。具体幅度取决于引擎步长分布，需实测。
- **业内做法**：组提交类实现由 I/O 层自身的定时器驱动而不依赖上层轮询节拍：Kafka producer 的 linger.ms 由 sender 线程计时（https://kafka.apache.org/documentation/#producerconfigs_linger.ms）；vLLM v0.35.0 EMABackpressureDetector 以每作业 elapsed/num_bytes 归一并按连续失败数置压（vllm/v1/kv_offload/tiering/backpressure.py）。
- **修复方向**：把合并下沉到引擎：Python 立即 submit（pending_writes 随即可见，L3 正确），引擎用自身定时器在 5–10 ms 窗口内把排队的小作业拼段，并为每个原始作业单独产出完成项（各自的字节与服务时间）；失败扇出改为按段聚合只上报一次失败、其余记 skipped；若保留 Python 缓冲，至少在 submit_store 入口检查到期并把缓冲中的键并入 L3 的 present 判断；补真实 Engine + 步进式 mock vLLM 的测试，断言 store 时延与 EMA 不随合并倍增。
- **验证方式 / 待实测**：静态：vllm_tier.py submit_store/_flush_due_stores/get_finished_jobs/_record_store_result、policies.py plan 的 L3、lib.rs submit_put_items 的 pending_writes 登记点，以及 vLLM manager.py has_pending_work/_update_backpressure、backpressure.py update/on_store_completed/on_store_failed、scheduler.py update_connector_output 的调用顺序逐行确认。运行期：真实 vLLM 0.35.0 下记录 1-key store 从 create_store_job 到 JobResult 的时延分布（开/关合并各一组）与 backpressure_store_latency_ema、stores_dropped；注入一次段 PUT 失败观察 consecutive_store_failures。
- **发现者证据**：
  - `python/kvs3/vllm_tier.py:541`：`if total >= max_chunks or now - bucket[0].submitted_at >= SEGMENT_COALESCE_S:`
  - `python/kvs3/vllm_tier.py:591-592`：`def get_finished_jobs(self): ⏎ self._flush_due_stores()`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1274`：`bool(self._jobs)`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:1468-1469`：`if self._job_statuses or self._reset_fence: ⏎ return True`
  - `python/kvs3/vllm_tier.py:657`：`len(part_ok) * self._cfg.row_bytes,`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:710`：`detector.update(tj.submit_time, num_bytes)`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/backpressure.py:343`：`s_per_mib = elapsed_s / (num_bytes / self._MIB)`
  - `python/kvs3/vllm_tier.py:495`：`success=not bad_layer,`
- **批复官复核**：第 (4) 点是确定性的：第 i 步产出单 chunk 作业进入缓冲，第 i+1 步末尾提交其子块时 submit_store 不检查到期，L3 整作业丢弃，而 vLLM 不会再次提供这些 chunk，链条就此断开。(2)(3) 的幅度取决于步长分布，需在真实 vLLM 上测 EMA。默认关闭，medium。
- **批复官证据**：
  - `python/kvs3/vllm_tier.py:541`：`if total >= max_chunks or now - bucket[0].submitted_at >= SEGMENT_COALESCE_S:`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1274`：`bool(self._jobs)`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/backpressure.py:343`：`s_per_mib = elapsed_s / (num_bytes / self._MIB)`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/backpressure.py:378`：`if self._consecutive_failures < self._failure_threshold:`
  - `python/kvs3/policies.py:246`：`prev_present = present.get(parent_key, False) or parent_key in reserved`
  - `python/kvs3/vllm_tier.py:109`：`if isinstance(raw, (list, tuple)) and len(raw) == len(keys):`

### G-CODE-10 [medium] corrupt 复核在头部与目录一致时直接驳回、不读对象体：真实 body 损坏与更换 MAC 密钥后的对象成为永久毒对象；确定性读失败在 5xx 与 segment 路径上仍无冷却

- **维度 / 类别 / 来源**：代码成熟度 / correctness / earlier_review_residual；关联：R2-23（PARTIALLY_FIXED）、R2-07（复核只比对头部/正文的取舍反转）；OR-20 只覆盖 segment 的 404 误判
- **结论**（确认）：成立，量化需更正：MAC 不符在读响应头时即失败，不会下载整行，只多一次请求并作废一条连接；整行白下载只发生在 body 摘要不符时。默认映射下 auto/session 对象 300 s 过期，密钥更换后的毒对象主要是 durable（shared）类。
- **影响**：单个毒对象的代价：每个实例每 600 s 对每个命中它的请求白下载一行（20 MiB）并截断其后的整条前缀，N 个实例合计约 N×20 MiB/600 s，直到 LRU/TTL 淘汰（有子块的键不是叶子，要等子块先被淘汰）。更换 MAC 密钥是可预期的运维操作，会把整个存量变成毒对象而没有自愈或清理手段。永久返回 503 的对象/段被反复读取并累计读熔断错误（10 s 窗口内 ≥20 样本且错误率 >5% 即整条读路径熔断 30 s）。触发频率取决于真实损坏率，需线上统计 verify_rejected_total。
- **业内做法**：Ceph 以 deep scrub 读取对象数据并比对校验和来确认不一致，而不是只比对元数据（https://docs.ceph.com/en/latest/rados/configuration/osd-config-ref/#scrubbing：deep scrubbing reads the data and uses checksums to ensure data integrity）。
- **修复方向**：对 reason 为 xxh3/seg_xxh3 的 corrupt 上报，kvcat 在限速前提下读取对象体（或对应 Range）重算后再裁决，或要求两个不同实例一致上报；MAC 类失败单独分类并提供按 ns 的密钥轮换流程（双密钥验证期 + 管理端批量 retire）；增加与 absent 独立的按键失败冷却（5xx、416、403、parent 统一 60–600 s，含 segment 路径），同一键跨时间窗多次失败后以 suspect 上报；verify_rejected_total 按 reason 分桶导出。
- **验证方式 / 待实测**：静态：gc.rs verify_one 的 HEAD 捷径、http1.rs perform_into 的 body 摘要比较、get.rs 各失败分支的冷却与上报逐行确认。运行期：在 mocks3 中把某对象 body 改 1 字节但保留头部，观察引擎 verify_fail:xxh3 每 600 s 递增、kvcat verify_rejected_total 递增而 tombstones 不变；更换 mac_key_file 后读取旧对象观察同样现象。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/gc.rs:142`：`// Prefer HEAD metadata: only GET when the headers disagree or are unavailable.`
  - `crates/kvs3-kvcat/src/gc.rs:154-155`：`if len_match && xx_match { ⏎ return Some(false);`
  - `crates/kvs3-common/src/s3/http1.rs:985-986`：`if !header_xxh3.eq_ignore_ascii_case(&digest_buf) { ⏎ return Err(HttpError::VerifyHeader("xxh3".into()));`
  - `crates/kvs3-engine/src/get.rs:666-667`：`inner.mark_absent_raw_key(key, &reason, true); ⏎ return (FAIL_CORRUPT, uncertain);`
  - `crates/kvs3-engine/src/config.rs:12`：`pub const ABSENT_TTL_S: u64 = 600;`
  - `crates/kvs3-kvcat/src/state.rs:1846`：`ObjState::Present => "exists",`
  - `crates/kvs3-engine/src/get.rs:716-717`：`if resp.status >= 500 || resp.status == 408 || resp.status == 429 { ⏎ return (FAIL_TRANSIENT, uncertain);`
  - `crates/kvs3-engine/src/get.rs:1095`：`inner.breaker.lock().unwrap().record_error(now_s, elapsed);`
- **批复官复核**：复核捷径与引擎判据恰好互补，头部自洽而内容损坏的对象永远不会被确认，claim 又返回 exists，形成无自愈状态。真实损坏率未知（RustFS 自带位腐校验），主要的确定性触发是更换 MAC 密钥。有界，medium；需线上统计 verify_rejected_total 按原因分布。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/gc.rs:154`：`if len_match && xx_match {`
  - `crates/kvs3-common/src/s3/http1.rs:886`：`let header_xxh3 = validate_kv_headers(raw, spec)?;`
  - `crates/kvs3-common/src/s3/http1.rs:985`：`if !header_xxh3.eq_ignore_ascii_case(&digest_buf) {`
  - `crates/kvs3-kvcat/src/state.rs:1846`：`ObjState::Present => "exists",`
  - `crates/kvs3-kvcat/src/gc.rs:1261`：`// Tampered body confirms tombstone.`
  - `crates/kvs3-engine/src/get.rs:716`：`if resp.status >= 500 || resp.status == 408 || resp.status == 429 {`

### G-CODE-11 [medium] prefetch 状态机与真实加载竞态且只认 legacy 键：命中前的预取基本是重复下载，启用 segment 后全部 404

- **维度 / 类别 / 来源**：代码成熟度 / correctness / r4_understated；关联：OR-15（R4 只指出 prefetch 绕过预算与二次拷贝）、OR-14
- **结论**（确认）：成立（前提 prefetch_window>0，默认 0）。预取与正式加载在同一调度步内发起，InFlight 不合并；预取只构造 legacy 键。
- **影响**：前提：read_policy.prefetch_window>0（默认 0）。受 PREFETCH_MAX_BYTES=256 MiB 限制，20 MiB 行时最多 12 个并发预取：每个命中请求最多额外下载约 240 MiB 且不计入读预算与份额，在 11.5 GB/s 共享链路上直接挤占其他实例；与 segment 同开时预取命中率为 0，只增加 S3 的 404 请求。按现有触发方式，该功能的净收益接近负值。
- **业内做法**：主流预读实现让后到的读请求等待在途预读而不是重复发起 I/O：Linux page cache readahead 对已在读入中的页加锁等待（https://www.kernel.org/doc/html/latest/core-api/mm-api.html#readahead）。
- **修复方向**：预取只针对「本步不会被提交加载」的键，或取消 lookup 驱动的预取；真实 GET 遇到 InFlight 时等待并接管该预取（转移缓冲或让预取直接写入槽位），而不是并行重复下载；预取纳入同一读预算/信号量；候选先按 presence 过滤；segment 模式下经 segmap 取放置信息后做 Range 预取，或在启用 segment 时禁用预取并在配置校验中报错。
- **验证方式 / 待实测**：静态：vllm_tier.py _maybe_prefetch、lib.rs submit_prefetch_batch/PrefetchCache、get.rs prefetch_one 与 fetch_one_inner 的 take_ready 分支、vLLM manager.py lookup→_initiate_promotion→_flush_pending_promotions 的同步时序逐行确认；grep 确认 prefetch_one 中无 seg/segmap/range。运行期：prefetch_window=4 下对比 rustfs_bytes_total{op=get} 与 read_bytes_total、prefetch_hits/prefetch_requests；segment 开启时统计 mocks3 的 404 次数。
- **发现者证据**：
  - `python/kvs3/vllm_tier.py:411`：`k for k in ordered[idx + 1: idx + 1 + window]`
  - `python/kvs3/vllm_tier.py:388-389`：`if d: ⏎ self._maybe_prefetch(st, ctx, key)`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:798`：`promoted = self._initiate_promotion(i, key, req_context)`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:864-865`：`# Defer submit_load to on_schedule_end(). Group by (tier, request) so ⏎ # each request's chunks are submitted as one batched job per tier.`
  - `crates/kvs3-engine/src/get.rs:440`：`crate::PrefetchTake::InFlight | crate::PrefetchTake::Miss => {}`
  - `crates/kvs3-engine/src/get.rs:211`：`let obj_key: &str = match object_key_from_offload_into(&ns_id, &key, &mut obj_buf) {`
  - `crates/kvs3-engine/src/get.rs:246`：`s3.get_into_rdma(&inner.cfg.bucket, obj_key, &spec, &mut buf, None),`
  - `crates/kvs3-engine/src/lib.rs:164-165`：`pub(crate) const PREFETCH_MAX_ENTRIES: usize = 64; ⏎ pub(crate) const PREFETCH_MAX_BYTES: usize = 256 * 1024 * 1024;`
- **批复官复核**：时序与代码一致：lookup 循环把整条前缀在同一步内全部登记，预取领先不到一步。每个命中请求最多额外下载约 240 MiB 且不计入预算，开启后净收益接近负值；默认关闭，medium。
- **批复官证据**：
  - `crates/kvs3-engine/src/get.rs:440`：`crate::PrefetchTake::InFlight | crate::PrefetchTake::Miss => {}`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:798`：`promoted = self._initiate_promotion(i, key, req_context)`
  - `crates/kvs3-engine/src/get.rs:211`：`let obj_key: &str = match object_key_from_offload_into(&ns_id, &key, &mut obj_buf) {`
  - `crates/kvs3-engine/src/lib.rs:165`：`pub(crate) const PREFETCH_MAX_BYTES: usize = 256 * 1024 * 1024;`
  - `python/kvs3/config.py:212`：`prefetch_window: int = 0`

### G-CODE-12 [medium] 写取消被记为写熔断错误，且 PUT 作业使用与 key 数无关的固定 20 s deadline：drain 或大作业会让写熔断误开 30 s

- **维度 / 类别 / 来源**：代码成熟度 / availability / missed_by_r4；关联：第一轮 C-6（取消被计为错误）、R2-37（PUT 超时打不开写熔断，整改后矫枉过正）；OR-05
- **结论**（确认）：机制成立；“超过 1.2 GB 的作业必然尾部取消”不成立：写份额只限制准入，不对已放行的上传限速。正确的约束是模板允许 8 GiB 在途写、并发 3 个 PUT，要在 20 s 内写完需要单实例持续约 430 MB/s（每个 20 MiB PUT 不超过约 146 ms），达不到时活跃作业的剩余键全部过期并逐键记错。
- **影响**：每次与在途 PUT 重叠的 drain 之后 30 s 内该实例不写冷层；多实例争用写带宽时（舰队 W_avg≈1 GB/s，16 实例均摊约 62 MB/s），超过 62 MB/s×20 s≈1.2 GB（约 59 行）的作业必然尾部取消并触发熔断，形成「大作业→熔断 30 s→积压→再次大作业」的振荡。这些取消并不代表存储故障，却与真实 5xx 共用同一熔断器，混淆 runbook 中以熔断状态定位存储问题的判断。实际频率取决于作业大小分布与写带宽，需压测确认。
- **业内做法**：熔断器只统计被保护依赖的真实失败，调用方主动取消应被排除：resilience4j CircuitBreaker 通过 recordExceptions/ignoreExceptions 区分（https://resilience4j.readme.io/docs/circuitbreaker）。
- **修复方向**：取消（drain/close/未开始即过期）不计入熔断样本或单独计数；作业 deadline 按字节数与当前写份额伸缩（如 max(put_timeout, bytes/grant×k)），或改为每对象 deadline 加作业级软上限；大作业在准入时按可完成量截断并把剩余部分留给后续作业；补测试：drain 一个在途多 key 作业后 breaker_write_state 仍为 closed。
- **验证方式 / 待实测**：静态：put.rs upload_one/upload_segment_group/run_put_job 的取消分支、lib.rs submit_put_items 的 deadline 与 write_gate_ready、breaker.rs evaluate 阈值逐行确认。运行期：引擎测试中提交一个 64-key PUT 作业并在第 3 个对象后调用 drain(cancel_queued=True)，读取 stats breaker_write_state；16 实例并发写入压测时统计 FAIL_CANCELLED 比例与写熔断打开次数。
- **发现者证据**：
  - `crates/kvs3-engine/src/lib.rs:3542`：`let deadline = now + Duration::from_millis(self.inner.cfg.io.put_timeout_ms);`
  - `crates/kvs3-engine/src/put.rs:783-784`：`|| inner.draining.load(std::sync::atomic::Ordering::Relaxed) ⏎ || Instant::now() >= job_deadline`
  - `crates/kvs3-engine/src/put.rs:787`：`inner.write_breaker.lock().unwrap().record_error(now_s, 0.0);`
  - `crates/kvs3-engine/src/breaker.rs:166-167`：`let err_rate = errors as f64 / n as f64; ⏎ let mut should_open = err_rate > self.cfg.error_rate;`
  - `crates/kvs3-engine/src/config.rs:85-87`：`error_rate: 0.05, ⏎ p99_s: 2.0, ⏎ open_s: 30.0,`
  - `crates/kvs3-engine/src/lib.rs:1322`：`self.read_breaker_closed() && self.write_breaker_closed()`
- **批复官复核**：两条轨迹都可复现：drain 打断多键作业，或长提示一次写入数百行时尾部过期。单独看是 30 s 的写中断，medium。需要注意叠加效应：模板实例 IAM 未授权探针键，探针恒 403，误开之后写熔断不会自行闭合（已由工程维度 V-ENG-2-A1 单列为 high），所以本条应与它同批修复。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:3542`：`let deadline = now + Duration::from_millis(self.inner.cfg.io.put_timeout_ms);`
  - `crates/kvs3-engine/src/put.rs:787`：`inner.write_breaker.lock().unwrap().record_error(now_s, 0.0);`
  - `crates/kvs3-engine/src/breaker.rs:167`：`let mut should_open = err_rate > self.cfg.error_rate;`
  - `deploy/vllm/qwen3-32b.json:78`：`"max_pending_bytes": 8589934592`
  - `crates/kvs3-engine/src/lib.rs:3173`：`s3.head(&inner.cfg.bucket, "_kvs3_probe_write"),`
  - `rustfs-1.1.0:rustfs/src/storage/access_owned/object_read.rs:111`：`authorize_request(req, versioned_read_action(version_id)).await?;`

### V-CODE-1-A03 [medium] WAL 回放遇到段读取或 LIST 失败即静默截断且不重试，随后在同一 state_id 下复用 seq；下次重启会把被放弃时间线的后缀拼接进来，而 delta 协议没有代际标识

- **维度 / 类别 / 来源**：代码成熟度 / availability / missed_by_r4；关联：OR-11、OR-39、OR-10；第一轮 C-9 的 seq 时间线复用与第二轮 R2-30 的残留
- **结论**（确认）：成立，与 G-CODE-08 为同一问题，合并。
- **影响**：启动期间一次瞬时的 S3 抖动就会让目录回滚最多一个全量持久化周期（默认 300 s）的变更，而这些变更其实已经持久化在桶里，重试即可恢复；被回滚掉的 segment chunk 无法由 reconcile 收编（OR-11），1 小时后被清扫。二次重启后的时间线拼接会产生与任何真实历史都不对应的目录：拼接进来的 remove 会墓碑并删除新时间线里重新发布的有效对象，add 会指向已被删除的对象。引擎在 seq 回退后会漏掉新时间线中 seq 不大于回退点的 delta，直到下一次 presence 压实重拉快照。后果限于缓存有效性与短时不一致，不影响数据正确性，因为读路径有内容校验。
- **业内做法**：成熟的日志恢复实现把读错误与尾部不完整分开处理，并在每次恢复后推进代际，例如 RocksDB 的 WAL 恢复模式（kAbsoluteConsistency、kPointInTimeRecovery）与 Raft 的 term。
- **修复方向**：(1) 区分段不存在或损坏与瞬时错误：后者按 state-latest 的策略让加载失败并退避重试，不带着回滚状态上线。(2) 回放一旦被截断，立即轮换 state_id 并强制一次全量持久化之后再接受写入，使残留的旧段因 state_id 不符而被忽略。(3) 把 state_id 作为代际随 snapshot、delta、heartbeat 下发，引擎发现代际变化或 seq 回退时强制重拉快照。(4) 补测试：两次重启之间注入一次 WAL GET 失败，断言最终状态等于某条真实时间线。
- **验证方式 / 待实测**：静态核对了 replay_wal_for_ns 的全部错误分支、加载后的簿记、增量段的起始 seq、重叠段裁剪逻辑，以及引擎的 delta_loop。时间线拼接需要瞬时失败加 300 s 内二次重启，属于双故障，没有运行复现；可用 MemoryStore 桩让某个段的首次 GET 失败来确定性复现。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:813-820`：`let Some(wal) = maybe_wal else {`
  - `crates/kvs3-kvcat/src/snapshot.rs:744-753`：`"kvs3-kvcat warning: WAL list for ns {ns} status {}; using base state only",`
  - `crates/kvs3-kvcat/src/snapshot.rs:1152-1168`：`state.mark_wal_persisted(&ns, loaded_seq);`
  - `crates/kvs3-kvcat/src/snapshot.rs:564-570`：`first_seq: wal_seq.saturating_add(1),`
  - `crates/kvs3-kvcat/src/snapshot.rs:845-860`：`if wal.base_seq < ns_state.seq {`
  - `crates/kvs3-kvcat/src/main.rs:109-127`：`match snapshot::load_all_persisted_checked(&state).await {`
  - `crates/kvs3-kvcat/src/state.rs:1796-1801`：`seq: st.seq,`
  - `crates/kvs3-engine/src/lib.rs:2534-2548`：`ctrl.seq = d.seq;`
- **批复官复核**：错误分支与重叠裁剪逐行核对。引擎侧 seq 回退后会漏掉不大于回退点的 delta，直到最长 600 s 的 presence 压实。属于需要一次读失败或双故障的边缘场景，有内容校验兜底，medium。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/snapshot.rs:1159`：`state.mark_wal_persisted(&ns, loaded_seq);`
  - `crates/kvs3-kvcat/src/snapshot.rs:566`：`first_seq: wal_seq.saturating_add(1),`
  - `crates/kvs3-kvcat/src/main.rs:110`：`match snapshot::load_all_persisted_checked(&state).await {`
  - `crates/kvs3-common/src/proto.rs:108`：`pub removes: Vec<String>,`

### V-CODE-2-A1 [medium] drain 期间产生的 RDMA deferred-release 在 drain_jobs 返回后才登记且不会被 set，违反 vLLM drain 契约

- **维度 / 类别 / 来源**：代码成熟度 / integration / missed_by_r4；关联：OR-05（同一函数）；R4 优势 2 中的 RDMA deferred release
- **结论**（确认）：成立，与 G-CODE-05 为同一问题；本条对后果的描述（本次重置中止、可重试恢复）是准确的。
- **影响**：真实 vLLM 0.35.0 的 reset_cache 在 drain_jobs 之后处理结果并断言 not self._deferred_releases。断言失败会使本次 sleep/reset_prefix_cache/权重更新的缓存重置中止；此前调度线程已被 await_releases 阻塞最长约 60s+5s=65s（默认值），且 GPU 前缀缓存已清而 connector 的 primary 尚未重置，需要重试。重试之前对应槽位不可用，has_pending_work 持续为 True。仅影响 rdma.mode=get|rdma（非默认）。
- **业内做法**：vLLM 0.35.0 自带的 obj/fs tier 在 drain_jobs 内等待全部传输完成后才返回（obj/manager.py:452-474、fs/manager.py:325-327）。
- **修复方向**：drain_jobs 在 await_releases 之后立即取出引擎 completions，转成不带 deferred_release 的 JobResult 放入 _done（此时 RDMA 等待窗口已过）。get_finished_jobs 把 released_tokens() 的处理移到 poll 循环之后，并保留一个有界的“已到期但尚未登记”token 集合，_release_event 遇到这类 token 直接返回已 set 的 Event。用真实 vLLM 的 reset_cache 流程补契约测试。
- **验证方式 / 待实测**：静态逐行追踪 get.rs:1516-1520 → lib.rs:1097-1144 → vllm_tier.py:583-599、629、683-690 → vLLM manager.py:557-664、1316-1324。
运行验证：FakeEngine 单测中，drain_jobs() 之后令 released=[T]、polled 含 release_token=T 的失败 completion，断言 deferred_release.is_set()（按当前代码应为 False）；再用真实 vLLM 管理器调用 reset_cache 确认断言失败。
- **发现者证据**：
  - `python/kvs3/vllm_tier.py:594-597`：`ev = self._rel.pop(t, None)`
  - `python/kvs3/vllm_tier.py:629`：`rel = self._release_event(c) if bad else None`
  - `python/kvs3/vllm_tier.py:587-588`：`self._rel[int(tok)] = ev`
  - `python/kvs3/vllm_tier.py:688-690`：`for ev in self._rel.values():`
  - `crates/kvs3-engine/src/get.rs:1516-1517`：`inner.register_rdma_release()`
  - `crates/kvs3-engine/src/lib.rs:1113-1115`：`ready.push(r.token);`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/base.py:422-424`：`Likewise, every 'JobResult.deferred_release' event must be set`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1320-1324`：`assert not self._deferred_releases, (`
- **批复官复核**：时序独立复现，现有两个测试都只覆盖先 poll 后 released 的顺序。非默认传输模式下的故障路径，medium。修复建议：get_finished_jobs 先 poll 再处理令牌，并保留已到期但未配对的令牌集合；drain_jobs 在等待后立即消费完成项。
- **批复官证据**：
  - `python/kvs3/vllm_tier.py:595`：`ev = self._rel.pop(t, None)`
  - `crates/kvs3-engine/src/lib.rs:1115`：`ready.push(r.token);`
  - `crates/kvs3-engine/src/get.rs:107`：`let attempted = rdma.is_some();`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/base.py:422`：`Likewise, every 'JobResult.deferred_release' event must be set`

### V-CODE-2-A2 [medium] kvcat 的 ensure_ns 与 get_mut(ns).unwrap() 之间存在 TOCTOU，与 namespace 回收竞争时持写锁 panic，kvcat 进程存活但全面不可用

- **维度 / 类别 / 来源**：代码成熟度 / availability / r4_understated；关联：OR-23（CM-09）；OR-02（任意 ns 触发 ensure_ns）；OR-08（读锁内整表深拷贝）
- **结论**（确认）：成立，概率极低。补充：delta() 有同样的 ensure_ns 加 unwrap 模式，但持读锁 panic 不会使 RwLock 中毒，只丢失该次响应。
- **影响**：中毒后所有访问 namespaces 的处理函数与 GC、快照、持久化循环持续 panic：claim 失败使机群停止写入，segmap 失败使 segment GET 返回 FAIL_TRANSIENT，delta/heartbeat 失败使各引擎 presence 逐渐陈旧。进程不退出，/v1/healthz 仍返回 ok，systemd 不会重启，需人工介入。

即使不 panic 也有副作用：在 S3 await 窗口内重新活跃并 publish 的 ns 会被整体移除，刚发布的目录项丢失。

触发需要空闲超过 ns_reclaim_idle_s（默认 3600s）且为空的 ns 正在回收时，恰有该 ns 的写类请求。窗口通常为亚微秒级；若期间有长时间持读锁者（持久化整表克隆），两个写者同时排队，窗口可扩大到该读锁时长。概率低，但后果是整个控制面静默不可用。
- **业内做法**：带 WAL 的有状态服务通常采用 crash-only（进程级 abort、监督重启、日志回放），而不是带着可能半更新的内存状态继续服务。
- **修复方向**：把 ensure_ns+get_mut 合并为一次写锁内的 entry(ns).or_insert_with(...)。reclaim_namespaces 取得写锁后复核 objs/claims/frontier 为空且 last_active_ms 未变化再移除。kvcat 采用 panic 后 abort 加 WAL 回放的 crash-only 策略，并增加能反映锁与后台循环状态的 readyz。
- **验证方式 / 待实测**：静态确认两段代码的加锁序列与 unwrap 位置，并确认 heartbeat、release_claims 已用 map/let-else 处理 None。未运行。
运行验证：loom/shuttle，或把 ns_reclaim_idle_s 调到极小并在 ensure_ns 与 write() 之间注入 yield 的压力测试；观察中毒后 healthz 与数据面响应。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/state.rs:1838-1840`：`let st = map.get_mut(ns).unwrap();`
  - `crates/kvs3-kvcat/src/state.rs:1876-1878`：`let st = map.get_mut(ns).unwrap();`
  - `crates/kvs3-kvcat/src/state.rs:2037-2039`：`let st = map.get_mut(ns).unwrap();`
  - `crates/kvs3-kvcat/src/gc.rs:324-326`：`.s3_timeout(store.delete_objects(&state.cfg.kvcat_meta_bucket, &keys))`
  - `crates/kvs3-kvcat/src/gc.rs:343-344`：`let removed = map.remove(&ns).is_some();`
  - `crates/kvs3-kvcat/src/snapshot.rs:370-375`：`(st.seq, st.meta_dirty_gen, PersistedNsState::from_ns(st))`
  - （外部）https://doc.rust-lang.org/std/sync/struct.RwLock.html：An RwLock is poisoned whenever a writer panics while holding an exclusive lock.
- **批复官复核**：两次独立加锁之间的窗口真实存在，长时间读锁（持久化整表克隆）会把它放大到该读锁时长。需要空闲满 1 小时的空 ns 恰在回收时收到写类请求，概率很低，但后果是整个控制面静默不可用且需人工介入，按边缘缺陷定 medium。修复是一次写锁内的 entry().or_insert_with()，成本极低。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/state.rs:1840`：`let st = map.get_mut(ns).unwrap();`
  - `crates/kvs3-kvcat/src/state.rs:1878`：`let st = map.get_mut(ns).unwrap();`
  - `crates/kvs3-kvcat/src/gc.rs:344`：`let removed = map.remove(&ns).is_some();`
  - `crates/kvs3-kvcat/src/api.rs:89`：`Json(json!({"status": "ok"}))`
  - （外部）https://doc.rust-lang.org/std/sync/struct.RwLock.html：An RwLock is poisoned whenever a writer panics while holding an exclusive lock.

### V-CODE-2-A3 [medium] kv-mac 只覆盖 ns‖key‖xxh3 文本，正文仅经 64 位非密码学 xxh3 间接绑定（第一轮 SE-3 遗留，R3 的 segment 路径沿用）

- **维度 / 类别 / 来源**：代码成熟度 / security / earlier_review_residual；关联：OR-37；第一轮 SE-3（第二轮判定 NOT_FIXED）；OR-33
- **结论**（确认）：成立：MAC 输入只有 ns、key 与 xxh3 文本，正文仅经 64 位非密码学摘要间接绑定，segment 路径沿用同一构造。构造同摘要不同正文的可行性未经实验，属未验证部分。
- **影响**：即使修复 OR-37，MAC 的抗伪造强度仍取决于对 xxh3-64 构造第二原像的难度，而 xxHash 官方声明其不是密码学哈希。能写对象的对手一旦对某个已知 (kid, xxh3, mac) 构造出同 xxh3 的不同正文，即可在 MAC 开启的情况下替换内容。直接拼接在当前固定格式下未见可利用的歧义，但缺乏域分隔。
- **业内做法**：BLAKE3 提供 keyed_hash 与 Hasher::new_keyed，官方 README 将其作为 MAC 使用并支持增量计算；项目已依赖 blake3。
- **修复方向**：启用 MAC 时改为对正文做流式 keyed-BLAKE3：在 GET 直写槽位与 PUT 发送过程中增量 update，替代 xxh3 那一遍而不是再加一遍；MAC 输入以带长度前缀的编码绑定 ns、kid、len。未启用 MAC 时保持 xxh3 作为纯校验和。CPU 成本须先实测再定默认策略。
- **验证方式 / 待实测**：静态确认当前 HEAD 的 MAC 构造与第一轮 SE-3 描述一致，且 segment 路径沿用。未构造实际碰撞，可行性需密码分析或实验。性能需在目标机对 16–20 MiB 行做 blake3 与 xxh3 的对比基准。
- **发现者证据**：
  - `crates/kvs3-common/src/xxh3.rs:28-32`：`h.update(xxh3.as_bytes());`
  - `crates/kvs3-common/src/xxh3.rs:2-3`：`xxhash_rust::xxh3::xxh3_64(data)`
  - `crates/kvs3-engine/src/get.rs:1043`：`let expected = kv_mac_hex_with_key(mk, &ns_id, &row.kid, &row.xxh3);`
  - （外部）https://github.com/Cyan4973/xxHash/blob/dev/README.md：xxHash is not a cryptographic hash function.
- **批复官复核**：代码事实成立，第一轮 SE-3 的残留。MAC 是可选项，利用还需要对象写权限与摘要构造能力，medium。启用 MAC 时应改为对正文流式 keyed-BLAKE3 并替换 xxh3 那一遍，默认仍用 xxh3；是否达到线速需在目标机实测。
- **批复官证据**：
  - `crates/kvs3-common/src/xxh3.rs:32`：`h.update(xxh3.as_bytes());`
  - `crates/kvs3-common/src/xxh3.rs:3`：`xxhash_rust::xxh3::xxh3_64(data)`
  - `crates/kvs3-engine/src/get.rs:1043`：`let expected = kv_mac_hex_with_key(mk, &ns_id, &row.kid, &row.xxh3);`
  - （外部）https://github.com/Cyan4973/xxHash/blob/dev/README.md：xxHash is not a cryptographic hash function.

### G-ARCH-01 [medium] vLLM main 契约三处断裂：locality 枚举使构造抛 ConfigError；ReqContext 位置接口已移除使首次 lookup 抛 AttributeError；finished_at 时钟域仍不一致

- **维度 / 类别 / 来源**：架构成熟度 / integration / earlier_review_residual；关联：I-1, I-2, TS-1, OR-04
- **结论**（确认）：只针对 vLLM main（2026-12-25 快照）。① 工厂把配置中的 locality 换成普通 Enum，TierConfig.parse 用字符串元组比较，必然抛 ConfigError；配置里不写该键则不触发，但五个 kvs3 模板都写了。② ReqContext 不再提供 get_offload_key_position，引擎 ready 后首个落到冷层的 lookup 抛 AttributeError，上游 manager 直接调用 tier.lookup，没有兜底。③ finished_at 是引擎进程内相对秒，与 time.monotonic() 起点的 submit_time 相减得到大负数，延迟背压失效。v0.35.0 不受影响。
- **影响**：按模板在 main 上部署时，创建 tier 即失败，EngineCore 初始化失败。手工删掉 locality 后可构造，但引擎 ready 后首个冷层 lookup 在调度线程抛 AttributeError。再绕过后，store 样本 ≈ −(引擎启动时主机 uptime)：uptime 10 天即 −864000 s，16 MiB 作业折合 −54000 s/MiB，EMA 恒为负，延迟背压失效（连续失败触发的背压仍有效），PROMOTION_LATENCY 直方图写入负值。只影响 main；v0.35.0 不受影响。
- **业内做法**：vLLM main vllm/v1/kv_offload/ARCHITECTURE.md：“Each layer uses the other's public accessors, never its private fields.”
- **修复方向**：parse 前把枚举归一为 value；实现 on_request_keys 并优先用 job.positions，旧接口只在 compat 中作 0.35.0 回退；finished_at 在 poll 时换算到 time.monotonic()，或引擎直接返回 CLOCK_MONOTONIC 绝对秒；CI 用真实 0.35.0 与 main wheel 跑“构造+lookup+submit+poll”冒烟，mock 签名由真实源码生成。
- **验证方式 / 待实测**：静态逐行对照 vllm-main 快照（SNAPSHOT_NOTE 标注抓取于 2026-12-25）。运行确认：main wheel + CPU-only EngineCore + mocks3/kvcat，断言构造成功、lookup 不抛异常、backpressure_store_latency_ema ≥ 0。上游是否兜底 lookup 异常需运行确认。
- **发现者证据**：
  - `vllm-main:vllm/v1/kv_offload/tiering/factory.py:77`：`locality = config["locality"] = Locality(locality)`
  - `python/kvs3/vllm_tier.py:164`：`full.setdefault("locality", locality)`
  - `python/kvs3/config.py:414`：`if locality not in ("LOCAL", "REMOTE"):`
  - `deploy/vllm/llama31-70b.json:17`：`"locality": "REMOTE",`
  - `python/kvs3/vllm_tier.py:331`：`pos = ctx.get_offload_key_position(key) or 0`
  - （不存在性）`/tmp/claude-501/refsrc/vllm-main`：grep -rn "get_offload_key_position\\|_offload_key_positions\\|get_prefix_keys" /tmp/claude-501/refsrc/vllm-main → 无输出（exit=1）
  - `vllm-main:vllm/v1/kv_offload/tiering/base.py:536`：`def on_request_keys(`
  - `crates/kvs3-engine/src/lib.rs:52`：`START.get_or_init(Instant::now).elapsed().as_millis() as u64`
- **批复官复核**：三处断裂均逐行复现。严重度由 high 调为 medium：文档与镜像固定的是 v0.35.0，该版本不受影响；在 main 上是构造期即失败，不会静默损坏数据。它的性质是升级阻断加上 compat.py 自称兼容 main 的虚假保证。若计划跟进 main 或下一版 vLLM，应按 high 排期，并以真实 wheel 冒烟为门禁。mock 的 MainReqContext 仍带旧接口，所以单测全绿。
- **批复官证据**：
  - `vllm-main:vllm/v1/kv_offload/tiering/factory.py:77`：`locality = config["locality"] = Locality(locality)`
  - `vllm-main:vllm/v1/kv_offload/base.py:74-75`：`class Locality(Enum): ⏎ """Locality of a tier's storage relative to the publishing instance."""`
  - `python/kvs3/config.py:414-415`：`if locality not in ("LOCAL", "REMOTE"): ⏎ _fail("locality", "must be LOCAL or REMOTE", locality)`
  - `python/kvs3/vllm_tier.py:331`：`pos = ctx.get_offload_key_position(key) or 0`
  - `vllm-main:vllm/v1/kv_offload/tiering/manager.py:1070`：`result = tier.lookup(key, req_context)`
  - `vllm-main:vllm/v1/kv_offload/tiering/manager.py:981`：`detector.update(finished_at - tj.submit_time, num_bytes)`

### G-ARCH-09 [medium] R2-31 运行期校验仍无效；文档与 R4 推荐的“每桶一个 kvcat”会重复计算节点级资源：小模型的桶被清空，读链路与写预算按 K 倍超卖

- **维度 / 类别 / 来源**：架构成熟度 / scalability / earlier_review_residual；关联：R2-31, C-11, OR-12, OR-38
- **结论**（确认）：R2-31 的运行期校验仍是死代码，R3 只补了离线 lint。文档推荐的“每桶一个 kvcat”会让多个 kvcat 各自按整机资源决策：淘汰目标用全局 statvfs，只扣除自己的墓碑；读份额以整条链路为上限；写预算各拿整机一份。主要危害不是总量超淘汰，而是各 kvcat 近似等量淘汰，小桶被整桶清空，与冷热无关；读写合计承诺可达 K 倍。
- **影响**：对 4 个 kvcat 共用 20 盘、用量越过 0.85 的仿真（每 tick 2000 墓碑，1.0.7 实测删除速率 237 obj/s）：总体多淘汰约 9–22%；若删除更快而空间回收滞后 300 s，约 70–90%。更严重的是各 kvcat 近似等量淘汰，占用 2.6 TB 的小模型桶被 100% 清空，8 TB 的约损失 60%，与冷热无关。读链路：K 个模型各自按 11.5 GB/s 估算 ETA，同时繁忙时低估 K 倍。写入：K=4 时预算约 4 GB/s，折合约 2.8 DWPD，超过设计的 0.7–1。默认 300 s TTL 下用量到不了水位，淘汰部分在修复 G-ARCH-02 后才显现。
- **业内做法**：RustFS kv-cache-buckets.md 在存储层统一裁决份额：“per-model or per-tenant key prefixes may carry their own share of capacity; the evictor drops the over-share prefix's oldest segments first”。
- **修复方向**：把节点级资源与目录解耦：由一个节点级配额组件按桶下发淘汰配额和读写份额，或让单个 kvcat 支持 ns→桶映射并在 register 强校验；修正 bucket 字段位置；smart-log 解析挂载点到设备，失败时告警；短期先在文档与模板中给出按 1/K 切分的参数。
- **验证方式 / 待实测**：静态加离散事件仿真（仿真含等分删除速率等假设）。nvme-cli 不接受目录参数是依据其通行行为的判断，需实机确认。运行确认：两个 kvcat 共用 mock 用量，推到 0.86 后比较两侧墓碑字节与链路 grant 之和。
- **发现者证据**：
  - `crates/kvs3-engine/src/lib.rs:1931`：`"bucket": inner.cfg.bucket,`
  - `crates/kvs3-kvcat/src/state.rs:2048`：`.get("bucket")`
  - `python/kvs3/tools/lint.py:47`：`if prev is not None and prev[0] != label and prev[1] != ident:`
  - `deploy/vllm/dsv3.json:30`：`"bucket": "kv-dsv3",`
  - `deploy/vllm/dsv3.json:32`：`"catalog_url": "http://10.10.0.10:7070",`
  - `docs/model-adaptation.md:111`：`- 推荐：每模型独立 bucket + 独立 kvcat 部署（可同机不同端口/服务，或按容量单独节点）；`
  - `crates/kvs3-kvcat/src/gc.rs:457`：`let need = (target_phys - tomb_phys - trash_pending_phys).max(0.0);`
  - `crates/kvs3-kvcat/src/state.rs:2116`：`let link = self.cfg.link_bytes_per_s as f64;`
- **批复官复核**：我按 gc.rs 的 tick 逻辑独立仿真：4 个 kvcat 共用 153.6 TB，桶占用 80/40/8/2.6 TB，删除内联等待。删除 237 obj/s（项目在 1.0.7 上的实测值）时总体多淘汰 8%（空间立即回收）到 20%（回收滞后 300 s）；1000 obj/s 且滞后 300 s 时约 56%；4000 obj/s 时约 2.7 倍。2.6 TB 的桶在所有场景下都被 100% 清空，8 TB 的桶损失 58%–100%。与原结论一致。写预算 K=4 约折合 2.8 DWPD，核算无误。nvme-cli 不接受目录参数是依据其通行行为，需实机确认。维持 medium：单模型部署不受影响；默认 300 s TTL 下用量到不了水位，淘汰部分要在修复 G-ARCH-02 后才显现。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/gc.rs:457`：`let need = (target_phys - tomb_phys - trash_pending_phys).max(0.0);`
  - `crates/kvs3-kvcat/src/state.rs:2175-2176`：`let read_grants = read_demand_shares(&read_demands, &read_emas, &read_weights, link, 0.1); ⏎ let write_grants = weighted_max_min(&write_demands, &write_weights, write_rate);`
  - `crates/kvs3-kvcat/src/config.rs:292-293`：`// 20 x 7.68 TB x 1 DWPD x 0.7 / (1.25 x 86400) ~= 1.0 GB/s ⏎ 20.0 * 7.68e12 * self.dwpd_budget * 0.7 / (1.25 * 86400.0)`
  - `crates/kvs3-kvcat/src/dwpd.rs:253`：`let devices: Vec<String> = cfg.volumes.clone();`
  - `python/kvs3/tools/lint.py:47-48`：`if prev is not None and prev[0] != label and prev[1] != ident: ⏎ errors.append(`
  - （不存在性）`docs`：grep -rn -i "accounted" docs/ deploy/ README.md → 无输出（exit=1）：按桶记账的替代方案未写入文档

### G-ARCH-10 [medium] 目录可恢复性缺口超出 OR-10/OR-11：持久化失败无指标；WAL 段读取失败即停止回放并上线；healthz 恒为 ok；delta 不带化身号；全量重建为小时级

- **维度 / 类别 / 来源**：架构成熟度 / availability / r4_understated；关联：OR-10, OR-11, OR-22, OR-39, C-9
- **结论**（确认）：周期持久化失败只写 stderr，没有计数，也没有“距上次成功”的指标。启动时任一 WAL 段 GET 失败、超时或损坏，不重试就截断回放并照常上线，未回放的段在下次全量持久化后被删除。healthz 恒为 ok：监听在加载完成后才绑定，所以它能说明加载已结束，但反映不了 WAL 被截断或持久化持续失败。delta 不带状态代际。目录全丢后只能全桶 LIST 加 8 并发 HEAD 重建。
- **影响**：meta 桶写入持续失败（IAM 变更、盘满）时没有告警，重启即丢失上次成功持久化以来的全部变更。启动时一次瞬时 S3 错误可永久丢掉最多 300 s 的增量，segment chunk 随后按 OR-11 被清扫。重建时间按每次 HEAD 3–10 ms 估算：1M 对象约 6–21 分钟，10M 约 1–3.5 小时，期间命中率低并产生重复写。
- **业内做法**：Mooncake Store HA 文档：“Producer-view comparisons on batch writes provide an additional fence” 与 “prevent a candidate from serving until recovery and backend readiness checks succeed”；RustFS kv-cache-buckets.md：“There is no persistent metadata store and no write-ahead log.”，索引由 segment footer 重建。
- **修复方向**：增加 persist_errors_total、last_persist_success_age_seconds、wal_replay_stopped_total 与告警；新增 readyz；WAL 段有界重试，仍失败则降级启动并禁止清扫 segment；delta/snapshot/heartbeat 携带 state_id，变化即整表重载；reconcile 并发可配置、按前缀分片；中长期让元数据随对象自描述，或引入主备与租约。验收：kill -9 后 RTO<10 s，RPO 有明确上界且可观测。
- **验证方式 / 待实测**：静态。运行确认：对某个 WAL 段 GET 注入一次 503 后重启，比较前后 seq 与对象数；撤销 meta 桶写权限 10 分钟，确认 metrics 与 healthz 无变化；测 1M 对象重建耗时。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/main.rs:336`：`eprintln!("persist error: {e}");`
  - （不存在性）`crates/kvs3-kvcat/src/state.rs`：grep -n "persist_error\\|last_persist\\|persist_lag\\|persist_age\\|unpersisted" crates/kvs3-kvcat/src/state.rs → 无匹配：Metrics 没有持久化失败次数或距上次成功的时间
  - `crates/kvs3-kvcat/src/api.rs:89`：`Json(json!({"status": "ok"}))`
  - `crates/kvs3-kvcat/src/snapshot.rs:816`：`"kvs3-kvcat warning: WAL segment for ns {ns} missing/corrupt: {}; stopping WAL replay",`
  - `crates/kvs3-kvcat/src/state.rs:1728`：`if !st.log.is_empty() && since < oldest.saturating_sub(1) {`
  - `crates/kvs3-engine/src/lib.rs:2546`：`ctrl.seq = d.seq;`
  - `crates/kvs3-kvcat/src/reconcile.rs:86`：`const HEAD_CONCURRENCY: usize = 8;`
- **批复官复核**：均已核对。重建耗时复算：1M 对象、每次 HEAD 3–10 ms、并发 8，约 6–21 分钟；10M 约 1.0–3.5 小时。模板 IAM 缺 meta 桶 DeleteObject（OR-03）等权限错误会长期只体现在 stderr，与本条叠加后更难发现。维持 medium：它自身不丢数据，但让 OR-10/OR-11 的丢失不可观测。最先要做的是三项低成本指标（persist_errors_total、last_persist_success_age_seconds、wal_replay_truncated_total）和 WAL 段的有界重试。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/main.rs:334-336`：`let errs = snapshot::persist_incremental_all(&st, real_now_ms()).await; ⏎ for e in errs { ⏎ eprintln!("persist error: {e}");`
  - `crates/kvs3-kvcat/src/snapshot.rs:678-680`：`Err(_) => { ⏎ eprintln!("kvs3-kvcat warning: WAL get for ns {ns} timed out; ignoring WAL"); ⏎ (true, None)`
  - `crates/kvs3-kvcat/src/api.rs:88-89`：`async fn healthz() -> Json<Value> { ⏎ Json(json!({"status": "ok"}))`
  - `crates/kvs3-kvcat/src/main.rs:415-416`：`let listener = tokio::net::TcpListener::bind(&cfg.listen) ⏎ .await`
  - `crates/kvs3-kvcat/src/reconcile.rs:86`：`const HEAD_CONCURRENCY: usize = 8;`
  - （不存在性）`crates/kvs3-kvcat/src/state.rs`：grep -n "persist_error\\|last_persist\\|persist_lag\\|persist_age\\|unpersisted\\|wal_replay" crates/kvs3-kvcat/src/state.rs crates/kvs3-kvcat/src/main.rs → 无输出（exit=1）

### G-ARCH-11 [medium] 实例身份是自报字符串：默认每次重启都变、显式配置会在 DP 与多机间重名、且不受认证；任一持有共享 data token 的主机可伪造心跳使全舰队读准入失败

- **维度 / 类别 / 来源**：架构成熟度 / security / earlier_review_residual；关联：I-5, SE-1, OR-02, OR-33, OR-40, SE-3
- **结论**（确认）：实例身份是自报字符串。缺省取 vLLM engine_id，不配置时每次启动为新 UUID；显式 instance_id 原样使用，不附加主机名或 DP rank，而部署文档让多实例共用同一份 vllm-config.json，会重名。kvcat 只校验共享 data token，heartbeat 的路径 id 与 claim/publish/release 的 owner 都由请求方自报，也没有列出实例的接口。模板 IAM 允许任一实例写所有 kv-* 桶的 kv/*，MAC 默认关闭。
- **影响**：(a) 重名时多个引擎共用一个心跳条目：N_active 少计、份额互相覆盖，同键可同时被授予，产生重复写。(b) 运维无法枚举实例，下发的开关在重启后失效。(c) 一台被攻破的 GPU 主机持续发几个伪造心跳（间隔小于 5 s），就能把 N_active 抬到 8 以上，按 G-ARCH-04 的阈值使 70B 级 ≤128K 的冷加载全部被拒；也能释放他人 claim。(d) 实例 IAM 覆盖 kv-*/kv/*，而 MAC 默认关闭，任一实例凭据可用自洽的 xxh3 覆盖其他模型的对象，污染其输出。
- **业内做法**：Mooncake 架构文档：Master 统一管理 leases、tenant quota 与 segment membership；RustFS kv-cache 引擎对每个请求做 SigV4 与桶策略授权。
- **修复方向**：instance_id = 配置前缀 + 主机名 + DP rank，启动时向 kvcat 注册并拒绝重名；按实例签发 token 或 mTLS，kvcat 用认证主体覆盖自报的 id/owner；增加 GET /v1/admin/instances；IAM 模板按模型桶参数化；多租户强制 MAC。
- **验证方式 / 待实测**：静态。运行确认：DP=2 加显式 instance_id，检查 kvs3_kvcat_instances_active=1；用 data token 伪造 8 个心跳，观察真实实例 read_share_bytes_per_s 下降与 decision=admission 上升。
- **发现者证据**：
  - `python/kvs3/compat.py:195`：`return explicit`
  - `vllm-0.35.0:vllm/v1/engine/core.py:1716`：`f"{vllm_config.kv_transfer_config.engine_id}_dp{dp_rank}"`
  - `vllm-0.35.0:vllm/config/kv_transfer.py:133`：`self.engine_id = str(uuid.uuid4())`
  - `crates/kvs3-kvcat/src/api.rs:260`：`Json(st.state.heartbeat(&id, &req, real_now_ms())).into_response()`
  - `crates/kvs3-kvcat/src/state.rs:2130`：`.entry(id.to_string())`
  - `crates/kvs3-kvcat/src/state.rs:2229`：`let mine = st.claims.get(k).map(|c| c.owner == owner).unwrap_or(false);`
  - （不存在性）`crates/kvs3-kvcat/src/api.rs`：grep -rn "get(list_instances\\|list_instances" crates/kvs3-kvcat/src/api.rs crates/kvs3-kvcat/src/admin.rs → 无输出（exit=1）：没有列出实例的接口
  - `deploy/iam/instance-policy.json:11`：`"arn:aws:s3:::kv-*/kv/*"`
- **批复官复核**：逐项成立。伪造心跳能抬高活跃实例数，结合 G-ARCH-04 的阈值，约 8 个假实例就足以让 70B 级 ≤128K 的冷读准入归零。维持 medium：需要先持有 data token，单租户内网暴露面有限；多租户部署应按 high 处理。UUID 换新还带来一个可用性后果：重启后的实例把自己的旧 claim 当作他人占用，最长 60 s 内既写不进去，又会在 lookup 中 RETRY。
- **批复官证据**：
  - `python/kvs3/compat.py:193-195`：`def spec_instance_id(spec: Any, explicit: str = "") -> str: ⏎ if explicit: ⏎ return explicit`
  - `python/kvs3/vllm_tier.py:193-194`：`if not self._cfg.instance_id: ⏎ self._cfg.instance_id = compat.spec_instance_id(offloading_spec)`
  - `vllm-0.35.0:vllm/v1/engine/core.py:1716`：`f"{vllm_config.kv_transfer_config.engine_id}_dp{dp_rank}"`
  - `crates/kvs3-kvcat/src/api.rs:260`：`Json(st.state.heartbeat(&id, &req, real_now_ms())).into_response()`
  - `crates/kvs3-kvcat/src/state.rs:1854`：`Some(c) if c.exp_ms > now_ms && c.owner != owner => {`
  - `deploy/iam/instance-policy.json:11`：`"arn:aws:s3:::kv-*/kv/*"`

### G-ARCH-12 [medium] 未评估存储侧原生能力：RustFS 1.1.0 已内置 kv-cache 桶引擎（本地索引、prefix-query、segment 级淘汰），项目计划的评估未落地，仍以 EC 对象桶加外置单点目录承载

- **维度 / 类别 / 来源**：架构成熟度 / structure / missed_by_r4；关联：OR-07, OR-08, OR-10, OR-11, OR-16, OR-42
- **结论**（部分成立）：事实部分成立：RustFS 1.1.0 源码内已有可选 feature 的 kv-cache 桶引擎（单盘整存、内存索引由 footer 重建、按 segment 淘汰、prefix-query 与批量读），项目计划 T0.8/T3.2 要求给出替换结论，但至今未勾选且无产物，R4 未提及。需补充限制：默认构建不含；配置只实现了 1 副本；引擎接口不接收对象用户元数据，而 kvs3 的 GET 要求 x-amz-meta-kv-ns/key/parent/xxh3，不改造无法直接迁移；batch-write 请求体上限 1 MiB，16–20 MiB 的行只能走单键 PUT 或 RDMA 拉取。“现有主要成本多来自这一选型”是判断，静态分析无法证实。
- **影响**：现有架构的主要成本多来自这一选型：控制面单点与规模问题（OR-07/08/09/10/11/16）；存在性依赖 1 Hz delta 与概率过滤器，segment GET 另加一次 segmap 往返；空间回收靠逐对象删除，一次 hw→lw 回收约 58.6 万个 20 MiB 对象，按 1.0.7 实测 119–237 obj/s 约需 41–82 分钟（该实测用 1 KB 对象，大对象待测）。路由层缺少前缀感知，冷层要承担本可避免的加载。
- **业内做法**：RustFS kv-cache-buckets.md：“Deletion is bulk and local by construction, so it cannot fall behind writes the way per-object deletes do.” 该设计明确借鉴 3FS；NVIDIA Dynamo README 的 KV-aware routing 按负载与 KV 重叠选实例（其 2 倍 TTFT 为厂商引用数字，待验证）；Mooncake Conductor 维护全局前缀索引。
- **修复方向**：把该评估列为改进计划的 P0 决策项（RDMA 本来就需要自建 RustFS）：测 prefix-query 替代 presence 的延迟、单键与批量 GET/PUT 吞吐和尾延迟、淘汰行为、节点故障半径，再决定 kvcat 是退化为配额/epoch 服务还是保留完整目录。网关改用一致性哈希，并评估前缀感知路由。
- **验证方式 / 待实测**：静态核对两侧源码与项目计划；在 crates/kvcache 与 kvcache_engine 中检索 io_uring/promot 无命中。该引擎随 1.1.0 刚发布，成熟度与性能必须由 spike 基准决定。
- **发现者证据**：
  - `rustfs-1.1.0:rustfs/Cargo.toml:90`：`bucket-engines = ["dep:rustfs-kvcache"]`
  - `rustfs-1.1.0:rustfs/src/kvcache_engine/batch.rs:24`：`pub(crate) const PREFIX_QUERY: &str = "prefix-query";`
  - `rustfs-1.1.0:crates/kvcache/src/lib.rs:21`：`//! segments) at startup, so there is no metadata store and no write-ahead`
  - `dev-docs/kvs3-dev-plan.md:2025`：`- [ ] kv-cache 桶引擎：替换 / 不替换的结论`
  - （不存在性）`docs README.md deploy crates python benches tests`：grep -rn "bucket-engines\\|kvcache_engine\\|prefix-query\\|x-rustfs-engine-op" docs README.md deploy crates python benches tests → 无输出（exit=1）：没有评估结果或客户端代码
  - `deploy/rustfs/rustfs.env:4`：`RUSTFS_STORAGE_CLASS_STANDARD="EC:2"`
  - `python/kvs3/gateway/plugin.py:102`：`idx = int.from_bytes(digest[:8], "big") % len(instances)`
- **批复官复核**：这是决策缺口而非缺陷，故 PARTIAL。它对改进计划很重要：若引擎达标，kvcat 的 GC、水位、claim 去重与对账（OR-08/09/11/16 的主体）可以大幅缩减。建议把 1 人周 spike 列为 P0 决策项，用同一硬件比较 lookup 延迟、GET/PUT 吞吐与 p99、回收速率和故障半径。达标前主线不应停，也不要为将来可能被替换的部分做大规模重写。
- **批复官证据**：
  - `rustfs-1.1.0:rustfs/Cargo.toml:89-90`：`# Registers the 'kv-cache' bucket engine (rustfs-kvcache store core). ⏎ bucket-engines = ["dep:rustfs-kvcache"]`
  - `rustfs-1.1.0:rustfs/src/kvcache_engine/config.rs:27-28`：`/// Copies per entry. Only 1 is implemented. ⏎ pub replication: u8,`
  - `rustfs-1.1.0:crates/bucket-engine/src/engine.rs:72-74`：`pub struct ObjectWriteMeta { ⏎ pub content_length: u64, ⏎ pub rdma: Option<RdmaTransfer>,`
  - `crates/kvs3-common/src/s3/http1.rs:702-703`：`if raw_header_str(raw, "x-amz-meta-kv-ns") != Some(spec.ns_id) { ⏎ return Err(HttpError::VerifyHeader("ns".into()));`
  - `rustfs-1.1.0:rustfs/src/kvcache_engine/batch.rs:45`：`pub(crate) const MAX_WRITE_REQUEST_BYTES: u64 = 1 << 20;`
  - `dev-docs/kvs3-dev-plan.md:2025`：`- [ ] kv-cache 桶引擎：替换 / 不替换的结论`

### V-ARCH-A2 [medium] 容量水位、写预算、链路读份额三个全局资源控制器都按“本 kvcat、本 namespace 独占整台存储机”计算；多模型（每桶一个 kvcat，或一个 kvcat 多个 namespace）时被成倍超配或过度淘汰

- **维度 / 类别 / 来源**：架构成熟度 / scalability / missed_by_r4；关联：OR-12（修复方向为每模型独立 kvcat）、OR-38
- **结论**（部分成立）：机制成立：容量水位、写预算、链路份额三个控制器都按本 kvcat（份额还按本 namespace）独占整机计算，多 kvcat 或单 kvcat 多 namespace 时合计承诺可达 K 倍。需更正量级：“最多 4 倍过度淘汰”忽略了全局用量回落的反馈，以及 GC 内联等待删除的限速。在实测删除速率下总体多淘汰约 8%–20%；只有删除远快于空间回收时才接近数倍。更实际的危害是各 kvcat 等量淘汰，小桶被整桶清空。
- **影响**：以 K=4、默认容量 153.6 TB、hw=0.85、lw=0.75 估算：越过高水位时每个 kvcat 的淘汰目标都是 (0.85-0.75)×153.6 TB ≈ 15.4 TB，合计最多约 61 TB，而实际只需释放 15.4 TB，即最多 4 倍过度淘汰（受各桶实际存量与每 tick 墓碑上限约束）。读准入合计可承诺 4×11.5 GB/s，而网卡只有 11.5 GB/s，按份额估算加载时间的 TTFT 策略会低估实际耗时，导致截止时间内完不成而回退重算。写预算合计可达设计值的 K 倍（上限还受每实例静态速率约束），对应盘写入量按比例超出 DWPD 预算。单模型单 namespace 部署不受影响。以上为静态估算。
- **业内做法**：共享存储上的多租户系统通常由单一仲裁者或显式配额来划分全局资源，例如对象存储的集群级容量水位配合按桶配额，而不是让每个租户的控制器各自按整机容量决策。
- **修复方向**：选定一种资源模型并写进握手与配置校验。优先方案：一个 kvcat 管理多个桶，把 bucket 作为 namespace 的一等属性，删除、verify、reconcile 与持久化分区按 namespace 路由，容量水位、写预算、链路份额保持单点仲裁，并改为跨 namespace 统一分配。备选方案：保留每桶一个 kvcat，但强制每个实例配置容量配额（按桶记账）、链路份额与写预算份额，启动时校验各实例份额之和不超过整机值，并在模板中给出多实例示例。无论哪种，都应增加跨 namespace 的份额分配测试。
- **验证方式 / 待实测**：静态：核对了 heartbeat 的活跃实例筛选与两个分配函数的上限参数、shares.rs 中两个分配函数都以传入的 cap 为总量上限、写预算与总容量的默认推导、statvfs 使用率的取值范围、GC 淘汰量公式中只扣除本进程的墓碑与待回收字节。需运行确认：在同一组卷上起 2~4 个 kvcat（各管一个桶），把使用率推过 hw，统计各自的墓碑字节之和与实际需要释放量之比；同时让多个 namespace 并发读，比较心跳返回的读份额之和与链路带宽。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/state.rs:2151-2152`：`.filter(|(_, i)| { ⏎ i.ns == ns && now_ms.saturating_sub(i.last_heartbeat_ms) <= HEARTBEAT_ACTIVE_MS`
  - `crates/kvs3-kvcat/src/state.rs:2175-2176`：`let read_grants = read_demand_shares(&read_demands, &read_emas, &read_weights, link, 0.1); ⏎ let write_grants = weighted_max_min(&write_demands, &write_weights, write_rate);`
  - `crates/kvs3-kvcat/src/config.rs:292-293`：`// 20 x 7.68 TB x 1 DWPD x 0.7 / (1.25 x 86400) ~= 1.0 GB/s ⏎ 20.0 * 7.68e12 * self.dwpd_budget * 0.7 / (1.25 * 86400.0)`
  - `crates/kvs3-kvcat/src/dwpd.rs:271-274`：`for vol in &cfg.volumes { ⏎ if let Some((u, f)) = statvfs_ratio(vol) { ⏎ used += u;`
  - `crates/kvs3-kvcat/src/gc.rs:457`：`let need = (target_phys - tomb_phys - trash_pending_phys).max(0.0);`
  - `deploy/kvcat/kvcat.toml:20`：`usage_source = "statvfs"`
  - `docs/model-adaptation.md:111`：`- 推荐：每模型独立 bucket + 独立 kvcat 部署（可同机不同端口/服务，或按容量单独节点）；`
  - （不存在性）`docs`：grep -rn -i "accounted" docs/ deploy/ → 无输出：代码支持 usage_source=accounted 加 bucket_quota_bytes 的按桶记账（gc.rs:371-399），但文档与模板没有说明多 kvcat 时应如何划分容量。
- **批复官复核**：与 G-ARCH-09 同一根因，应合并。量级依据见该条的独立仿真。它独有的有效补充是：单个 kvcat 承载多个 namespace（含 fenced 切换期间新旧并存）时，读写份额同样按 namespace 各算一份；这不需要多 kvcat 就会发生。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/state.rs:2151-2152`：`.filter(|(_, i)| { ⏎ i.ns == ns && now_ms.saturating_sub(i.last_heartbeat_ms) <= HEARTBEAT_ACTIVE_MS`
  - `crates/kvs3-kvcat/src/dwpd.rs:271-273`：`for vol in &cfg.volumes { ⏎ if let Some((u, f)) = statvfs_ratio(vol) { ⏎ used += u;`
  - `crates/kvs3-kvcat/src/gc.rs:85-86`：`if usage + 1e-12 < prev_usage { ⏎ let mut dropped = (prev_usage - usage) * total as f64;`
  - `crates/kvs3-kvcat/src/gc.rs:457`：`let need = (target_phys - tomb_phys - trash_pending_phys).max(0.0);`

### G-ENG-14 [low] 模板与文档对 R3 可选特性不闭环：RDMA PUT 缺 `s3:AbortMultipartUpload` 权限且 abort 失败静默；IAM/文档描述的 meta 键布局与代码不一致；kvcat 模板监听回环而 vLLM 模板指向跨主机地址

- **维度 / 类别 / 来源**：工程成熟度 / integration / earlier_review_residual；关联：R2-26、I-10、OR-03、OR-46
- **结论**（确认）：四点事实成立：(1) rdma.mode=rdma 时的 abort 需要独立的 s3:AbortMultipartUpload 动作，实例策略没有该动作，abort_best_effort 丢弃结果；(2) migration-r3.md、protocol.md、deploy/iam/README.md 描述的 meta 布局与代码不一致，kvcat 策略的 kvcat-meta/kv-*/* 与实例策略的 16 个问号条目对应的布局在代码中不存在；(3) kvcat 模板监听回环而 vLLM 模板指向存储机地址（deploy/README 的必改项 5 有说明，契约测试 test_deploy_contract.py:18 还把模板固定为回环）；(4) tier2_check 在设置 KVS3_LOCKLESS_BUCKETS 时要求数据桶在 lockless 名单内，与 rustfs.env「使用普通桶」的结论相反。「每实例至多约 2,880 个未中止会话/天」是按自适应回退参数推出的上限估算，我没有复算。第 (1)、(2) 点与 OR-03、OR-46 重叠，应合并。
- **影响**：RDMA PUT 模式下每次拒绝或不确定的上传都会留下未中止的 multipart 会话；自适应回退（连续 5 次失败后降级，30 s 后半开探测）把速率限制在每实例约 2 次/分钟，即至多约 2,880 个/天，不确定场景下每个可能带一个 16–20 MiB 的分片（上限约 56 GiB/天·实例），依赖 bucket-init 的 1 天 AbortIncompleteMultipartUpload 规则回收（仅 kv/ 前缀、仅脚本初始化过的桶；temp 桶脚本不创建，因而无此规则）。布局漂移会让按文档写 IAM 或排障的人找错对象。监听地址不一致造成“启动成功但冷层静默不可用”的首次部署体验。
- **业内做法**：AWS 官方建议为使用 multipart 的主体同时授予 s3:AbortMultipartUpload 并配置 AbortIncompleteMultipartUpload 生命周期规则（docs.aws.amazon.com/AmazonS3/latest/userguide/mpu-abort-incomplete-mpu-lifecycle-config.html）。
- **修复方向**：① 实例策略为 kv/* 增加 s3:AbortMultipartUpload；abort 失败计数并限频记录；bucket-init 对 temp 桶同样设置 abort 规则。② 以代码为准统一 meta 布局描述，删除 IAM 中不存在布局的条目，并把“代码实际访问的键集合”做成契约测试（从 key 构造函数生成样例键，逐条用策略求值）。③ 提供成对的单机与跨主机模板（或用 configure 工具生成 kvcat.toml），lint 增加跨文件检查（catalog_url 与 kvcat listen、桶名、令牌）。④ 修正 tier2_check 的 lockless 逻辑。
- **验证方式 / 待实测**：静态：put.rs:536-560、570-760，http1.rs:2010-2021，instance-policy.json 全文，RustFS listing_multipart.rs:135-162 与 crates/policy action.rs:358-359，snapshot.rs:17-35、76-82，三份文档相应段落，tier2_check.py:114-123，rustfs.env:12-14。运行验证：在 RustFS 1.1.0（nixl 未启用）上以模板实例账号开启 rdma.mode=rdma 写入若干对象，用管理员账号 list-multipart-uploads 统计残留会话数。
- **发现者证据**：
  - `deploy/iam/instance-policy.json:8`：`"s3:PutObject"`
  - （不存在性）`deploy/iam`：grep -rn "AbortMultipartUpload\\|DeleteObject" deploy/iam/*.json → 仅 kvcat-policy.json:9 的 s3:DeleteObject；两份策略都没有 s3:AbortMultipartUpload
  - `rustfs-1.1.0:rustfs/src/storage/access_owned/listing_multipart.rs:157`：`authorize_request(req, Action::S3Action(S3Action::AbortMultipartUploadAction)).await?;`
  - `crates/kvs3-engine/src/put.rs:558`：`s3.abort_multipart(bucket, obj_key, upload_id),`
  - `docs/migration-r3.md:12`：`- 持久化快照/状态：'<meta-bucket>/<s3_bucket>/<ns>/snap-latest' 与`
  - `crates/kvs3-kvcat/src/snapshot.rs:18`：`format!("kvcat-meta/{bucket}/{ns}/snap-latest")`
  - `deploy/iam/kvcat-policy.json:52`：`"arn:aws:s3:::kvcat-meta/kv-*/*"`
  - `deploy/kvcat/kvcat.toml:5`：`listen = "127.0.0.1:7070"`
- **批复官复核**：均经代码与 RustFS 源码核对。影响限于非默认的 RDMA 模式、文档误导与首次部署体验，low。
- **批复官证据**：
  - `deploy/iam/instance-policy.json:8`：`"s3:PutObject"`
  - `rustfs-1.1.0:rustfs/src/storage/access_owned/listing_multipart.rs:157`：`authorize_request(req, Action::S3Action(S3Action::AbortMultipartUploadAction)).await?;`
  - `crates/kvs3-engine/src/put.rs:558`：`s3.abort_multipart(bucket, obj_key, upload_id),`
  - `docs/migration-r3.md:12`：`- 持久化快照/状态：'<meta-bucket>/<s3_bucket>/<ns>/snap-latest' 与`
  - `deploy/kvcat/kvcat.toml:5`：`listen = "127.0.0.1:7070"`
  - `deploy/vllm/llama31-70b.json:34`：`"catalog_url": "http://10.10.0.10:7070",`

### G-ENG-15 [low] 卫生类残留：凭据结构仍派生 Debug（SE-5）；锁文件中的 pyo3 0.23.5 命中已知 RustSec 公告而无审计门禁；生产镜像内置无鉴权管理接口的 mocks3，违背计划自身的安全要求

- **维度 / 类别 / 来源**：工程成熟度 / security / earlier_review_residual；关联：SE-5、OR-49、OR-34
- **结论**（确认）：成立：(1) Credentials、CredFile 与 kvcat Config 仍派生 Debug（Config 还派生 Serialize），当前代码未发现对它们的 {:?} 输出，属潜在风险；(2) 锁文件中的 pyo3 0.23.5 命中 RUSTSEC-2025-0020，引擎未调用受影响函数（与 OR-49 重叠）；(3) 计划 §12 要求生产镜像不包含 mocks3，而运行镜像把 mocks3 装进 /opt/kvs3/bin，其管理接口无鉴权且默认凭据硬编码。
- **影响**：均为低概率或潜在风险：密钥进入日志的隐患、依赖公告无人知晓的治理缺口、生产镜像多出一个可被误启动的无鉴权测试服务（配合 --network host 时监听地址若被改成 0.0.0.0 即对外暴露对象读写与故障注入接口）。
- **业内做法**：Rust 项目以 cargo-deny/cargo-audit 作为 PR 门禁并用 secrecy::SecretString 等类型防止密钥被格式化输出；生产镜像不含测试替身是通行的最小化原则（distroless、多阶段构建分离测试工件）。
- **修复方向**：① 为含密钥的结构手写 Debug（脱敏），kvcat Config 的令牌与密钥字段标注 #[serde(skip_serializing)]；用 secrecy 类封装。② 升级 pyo3 至 ≥0.24.1（或在 deny.toml 中带理由地忽略），把 cargo deny check advisories 设为 PR 门禁。③ 运行镜像去掉 mocks3（另出测试镜像或 build 参数控制）。
- **验证方式 / 待实测**：静态：sigv4.rs:8-13，lib.rs:1668-1674，kvcat config.rs:118-213，Cargo.toml:38，Cargo.lock:671-672，RustSec 公告原文，Dockerfile:93-98，docker/README.md:148-155，mocks3 main.rs:19-20。运行验证：在仓库根执行 cargo audit，预期报告 RUSTSEC-2025-0020。
- **发现者证据**：
  - `crates/kvs3-common/src/s3/sigv4.rs:8`：`#[derive(Debug, Clone, PartialEq, Eq)]`
  - `crates/kvs3-kvcat/src/config.rs:118`：`#[derive(Debug, Clone, Serialize, Deserialize)]`
  - `Cargo.toml:38`：`pyo3 = { version = "0.23", features = ["abi3-py312"] }`
  - （外部）https://raw.githubusercontent.com/rustsec/advisory-db/main/crates/pyo3/RUSTSEC-2025-0020.md：`PyString::from_object` took `&str` arguments and forwarded them directly to the Python C API without checking for terminating nul bytes.
  - （不存在性）`crates`：grep -rn "PyString::from_object\\|from_object_bound" crates/ → 无输出（引擎未调用受影响函数，当前不可利用；但 cargo audit / cargo deny 会报出该公告）
  - `dev-docs/kvs3-dev-plan.md:1932`：`| 测试组件隔离 | mocks3 的管理接口无鉴权，只监听本机地址，只随档位 1 环境分发；生产镜像不包含 mocks3 | T1.14、T4.5 |`
  - `deploy/docker/Dockerfile:94`：`install -m 0755 /tmp/kvs3-artifacts/mocks3 /opt/kvs3/bin/mocks3; \`
- **批复官复核**：三点均为低概率或潜在风险的卫生类残留，逐项核对属实，low。
- **批复官证据**：
  - `crates/kvs3-common/src/s3/sigv4.rs:8`：`#[derive(Debug, Clone, PartialEq, Eq)]`
  - `crates/kvs3-kvcat/src/config.rs:118`：`#[derive(Debug, Clone, Serialize, Deserialize)]`
  - `Cargo.lock:672`：`version = "0.23.5"`
  - `dev-docs/kvs3-dev-plan.md:1932`：`| 测试组件隔离 | mocks3 的管理接口无鉴权，只监听本机地址，只随档位 1 环境分发；生产镜像不包含 mocks3 | T1.14、T4.5 |`
  - `deploy/docker/Dockerfile:94`：`install -m 0755 /tmp/kvs3-artifacts/mocks3 /opt/kvs3/bin/mocks3;`
  - `crates/kvs3-mocks3/src/main.rs:19-20`：`pub const TEST_ACCESS_KEY: &str = "kvs3tier1";`

### V-ENG-1-A5 [low] 部署模板没有经过真实解析器校验：contract 测试只做键存在与字符串包含断言

- **维度 / 类别 / 来源**：工程成熟度 / test / missed_by_r4；关联：优势 5；OR-03
- **结论**（确认）：成立：kvcat 配置与 Python TierConfig 都是严格解析（拒绝未知字段），但随仓库交付的模板没有被任何测试用真实解析器读过——deploy 契约测试只用通用 TOML/JSON 解析加键存在断言，唯一用真实校验器检查模板的命令在不被执行的 ci/pipeline.yml 里且只覆盖 1 个模板。我用 jq 把 5 个 kvs3 的 vLLM 模板的全部键与 config.py 的允许键集合比对，未发现现存缺陷；问题在于没有回归保护。
- **影响**：模板或配置结构体任何一侧的改名、删除都会让默认部署在启动时失败，而测试不会报警。影响有界（启动即失败，容易发现），所以定为 low；但修复成本极低。
- **修复方向**：(1) 加一个 Rust 测试，用 include_str! 读入 deploy/kvcat/kvcat.toml 并调用 Config::from_toml_str。(2) 加一个参数化的 pytest，对 deploy/vllm/*.json 逐个调用 kvs3.tools.lint.lint_config 与 TierConfig.parse。(3) 让 docs/config-reference.md 的字段表与结构体定义互相校验。
- **验证方式 / 待实测**：静态：grep 确认没有任何测试用真实解析器读取模板；逐键比对 kvcat.toml 与 config.rs 的字段表（16 个键全部命中）。运行时确认只需把上述两个测试加上并运行。
- **发现者证据**：
  - `tests/contract/test_deploy_contract.py:14-19`：`assert data["s3_bucket"] and data["kvcat_meta_bucket"]`
  - `crates/kvs3-kvcat/src/config.rs:119`：`#[serde(default, deny_unknown_fields)]`
  - （不存在性）`crates/`：命令 `rg -n 'deploy/' crates tests/unit` 无输出（exit 1）：没有任何 Rust 测试用 Config::from_toml_str 解析 deploy/kvcat/kvcat.toml；tests 中引用 deploy/ 的只有 test_deploy_contract.py 和 test_mocks3.py，都不调用 TierConfig.parse 或 kvs3.tools.lint。
  - `ci/pipeline.yml:40`：`- PYTHONPATH=python python3 -m kvs3.tools.lint --config deploy/vllm/llama31-70b.json`
- **批复官复核**：模板或配置结构体任何一侧的改名、删除都会让默认部署在启动时失败而测试不会报警；启动即失败、容易发现，影响有界，修复成本极低，low。
- **批复官证据**：
  - `tests/contract/test_deploy_contract.py:14`：`data = tomllib.loads((DEPLOY / "kvcat" / "kvcat.toml").read_text(encoding="utf-8"))`
  - `crates/kvs3-kvcat/src/config.rs:119`：`#[serde(default, deny_unknown_fields)]`
  - （不存在性）`crates/`：命令 `rg -n 'deploy/\|"deploy"\|DEPLOY' crates tests --glob '!tests/env/**'` 只命中 tests/mocks3/test_mocks3.py 与 tests/contract/test_deploy_contract.py；`rg -n 'include_str!' crates` 只命中 mocks3 的两个 fixture；这两个测试文件都不调用 TierConfig.parse、lint_config 或 Config::from_tom
  - `ci/pipeline.yml:40`：`- PYTHONPATH=python python3 -m kvs3.tools.lint --config deploy/vllm/llama31-70b.json`

### V-ENG-2-A4 [low] kvcat 命名空间回收把 DeleteObjects 的“HTTP 200 + 逐 key 错误”当作成功：meta 对象泄漏，重启后已回收的 ns 复活

- **维度 / 类别 / 来源**：工程成熟度 / correctness / missed_by_r4；关联：OR-03、OR-43
- **结论**（确认）：成立：reclaim_namespaces 对 snap-latest 与 state-latest.zst 两个 meta 对象发 DeleteObjects 后只判断 status == 200，不检查 errors，随后就把 ns 从内存移除并计入 namespaces_reclaimed_total；而同仓库的 WAL 清理（snapshot.rs:343）与 GC 删除（gc.rs:879-918）都检查了逐键错误。RustFS 在全部条目被拒时仍返回 200 加逐键 AccessDenied。在模板 IAM 下（meta 桶无 Delete 授权）这是必现的静默假成功，重启后该 ns 会被重新发现并加载。
- **影响**：任何逐 key 失败（OR-03 中 meta 桶无 Delete 授权是必现场景，瞬时内部错误是偶发场景）都会留下两个 meta 对象且再无重试；kvcat 重启时会重新发现并加载该 ns，复活后再次等待空闲回收；引擎在 kvcat 不可用时走 S3 快照回退可能读到这份过期快照。单个 ns 的影响很小，但 namespaces_reclaimed_total 会虚高，掩盖权限问题。
- **业内做法**：AWS S3 DeleteObjects 的 API 文档明确说明：响应为 200 时仍可能包含逐 key 的 Error 元素，调用方必须逐项检查。
- **修复方向**：抽出统一的删除结果判定（不在 deleted 与 NoSuchKey 集合内的一律视为失败），回收、GC、WAL 清理、reconcile 共用；回收失败时保留 ns 并退避重试，同时复用 cleanup_wal_objects 一并删除 wal/ 前缀（与 OR-43 合并处理）。
- **验证方式 / 待实测**：静态：gc.rs:284-361、snapshot.rs:299-357、http1.rs:2106-2140 与 1330-1390、RustFS delete.rs:780-896。运行时：去掉 kvcat 账号对 meta 桶的 Delete 权限，等待一个空 ns 触发回收，观察 namespaces_reclaimed_total 增加而两个对象仍在，重启后加载的 namespace 数包含该 ns。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/gc.rs:325`：`.s3_timeout(store.delete_objects(&state.cfg.kvcat_meta_bucket, &keys))`
  - `crates/kvs3-kvcat/src/gc.rs:328`：`Ok(r) if r.status == 200 => {}`
  - `crates/kvs3-kvcat/src/snapshot.rs:343`：`Ok(Ok(res)) if res.status == 200 && res.errors.is_empty() => {}`
  - `rustfs-1.1.0:rustfs/src/app/object/delete.rs:894`：`let _ = helper.complete_owned(&result, StatusCode::OK, &HeaderMap::new());`
- **批复官复核**：代码与 RustFS 源码核对属实；客户端 http1.rs:2130-2139 已把逐键错误解析进 DeleteResult.errors，这里只是没有使用。单个 ns 的影响很小，但回收计数会虚高并掩盖权限问题，low。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/gc.rs:325`：`.s3_timeout(store.delete_objects(&state.cfg.kvcat_meta_bucket, &keys))`
  - `crates/kvs3-kvcat/src/gc.rs:328`：`Ok(r) if r.status == 200 => {}`
  - `crates/kvs3-kvcat/src/snapshot.rs:343`：`Ok(Ok(res)) if res.status == 200 && res.errors.is_empty() => {}`
  - `rustfs-1.1.0:rustfs/src/app/object/delete.rs:894`：`let _ = helper.complete_owned(&result, StatusCode::OK, &HeaderMap::new());`

### V-ENG-2-A5 [low] provenance 清单不能自证：--prebuilt 产物仍被记为同一 rust_version 且无来源标记，builder 导出的 SHA256SUMS 从未比对，无 .git 的源码包 cargo test 必失败

- **维度 / 类别 / 来源**：工程成熟度 / build / missed_by_r4；关联：OR-28、OR-30、OR-36；第二轮 BD-1
- **结论**（确认）：三点相互独立的事实成立：(1) 无论走 builder 还是 --prebuilt，脚本都把变量 RUST_VERSION 写进镜像内与 dist 下的两份清单，清单没有产物来源字段；(2) builder 阶段在容器内生成的 SHA256SUMS 随 export 导出，但脚本只拷三个产物后在宿主机重新计算哈希，导出的校验和文件从未被读取；(3) 引擎单测断言 build id 不为 unknown，而 build.rs 在没有 git 仓库时必回落 unknown，从源码归档构建时 cargo test 必有一例失败。
- **影响**：事故定位时清单可能给出错误的编译器版本；镜像内产物与 builder 输出之间缺一次比对；按源码包构建或打包的下游无法通过项目自带测试。均不影响运行时行为。
- **业内做法**：SLSA provenance 与 docker buildx 的 --provenance=mode=max、--sbom=true 由构建器生成并可签名的构建证明，记录真实的 builder、输入与材料摘要，而不是由脚本自述。
- **修复方向**：清单增加 artifact_source 字段，prebuilt 时 rust_version 置空或从产物读取，并强制校验 build id 等于当前 HEAD；脚本比对 export 下的 SHA256SUMS；build id 断言改为“发布构建必须注入，测试构建允许 unknown”。与 OR-28、OR-30、OR-36 合并实施。
- **验证方式 / 待实测**：静态：build-image.sh:182-240 与 295-314、Dockerfile:56-59、lib.rs:4743-4747、build.rs:6-24。运行时：执行 build-image.sh --prebuilt --no-save 后查看镜像内 /opt/kvs3/provenance/manifest.json 的 rust_version；在无 .git 的解压目录运行 cargo test -p kvs3-engine build_id_is_exported。
- **发现者证据**：
  - `deploy/docker/build-image.sh:184`：`cp "$WHEEL" "$BUILD_DIR/artifacts/wheels/"`
  - `deploy/docker/build-image.sh:229`：`"rust_version": "$RUST_VERSION",`
  - `deploy/docker/Dockerfile:56`：`sha256sum /out/wheels/kvs3-*.whl /out/kvcat /out/mocks3 > /out/SHA256SUMS`
  - `deploy/docker/build-image.sh:202`：`cp "$BUILD_DIR/export"/wheels/kvs3-*.whl "$BUILD_DIR/artifacts/wheels/"`
  - `crates/kvs3-engine/src/lib.rs:4746`：`assert_ne!(id, "unknown");`
  - `crates/kvs3-engine/build.rs:23`：`.unwrap_or_else(|| "unknown".to_string());`
- **批复官复核**：通读 build-image.sh:182-240、:295-314 与 Dockerfile:56-59 确认。事故定位时清单可能给出错误的编译器版本，镜像内产物与 builder 输出之间缺一次比对，源码包下游无法通过项目自带测试；均不影响运行时行为，low。与 OR-28、OR-30、OR-36 合并实施。
- **批复官证据**：
  - `deploy/docker/build-image.sh:229`：`"rust_version": "$RUST_VERSION",`
  - `deploy/docker/Dockerfile:56`：`sha256sum /out/wheels/kvs3-*.whl /out/kvcat /out/mocks3 > /out/SHA256SUMS`
  - `deploy/docker/build-image.sh:202`：`cp "$BUILD_DIR/export"/wheels/kvs3-*.whl "$BUILD_DIR/artifacts/wheels/"`
  - `crates/kvs3-engine/src/lib.rs:4746`：`assert_ne!(id, "unknown");`
  - `crates/kvs3-engine/build.rs:23`：`.unwrap_or_else(|| "unknown".to_string());`

### G-EFFD-09 [low] 交付构建仍是 SSE2 版 xxh3 与 glibc malloc：Dockerfile 与 CI 的 maturin build 都不带 target-cpu，jemalloc feature 默认关闭（BD-2/ZC-4 残留）

- **维度 / 类别 / 来源**：执行效率·数据面 / build / earlier_review_residual；关联：BD-2、ZC-4；R4 OR-29
- **结论**（确认）：镜像与 CI 的 wheel 构建都不带 target-cpu，xxhash-rust 0.8.21 在编译期选择 SIMD 实现，因此交付物使用 SSE2 版 xxh3；jemalloc 是默认关闭的可选 feature。+13% 单作业收益是估算。
- **影响**：SSE2 流式 xxh3 约 15–20 GB/s → 线速需 0.6–0.8 核；AVX2 约 2 倍速。在单作业单核结构下，哈希从 17 提到 34 GB/s 可把单作业上限从约 3.9 提到约 4.4 GB/s（+13%，按拷贝 5 GB/s 估）。量级不大但几乎零成本；数值为估算。
- **业内做法**：xxHash 官方基准（i7-9700K，缓存内）：XXH3 SSE2 约 31.5 GB/s，AVX2 约 59.4 GB/s。
- **修复方向**：镜像构建固定 RUSTFLAGS=-C target-cpu=x86-64-v3（启动时检查 CPUID），或改用运行时分派的 xxh3；分配器由基准决定；构建参数写入 build_id 与 manifest 并在 CI 断言。
- **验证方式 / 待实测**：静态见证据。运行时：对比两种构建的 20 MiB xxh3 微基准；objdump -d _native.abi3.so | grep -c ymm。
- **发现者证据**：
  - `deploy/docker/Dockerfile:52`：`/opt/build-venv/bin/maturin build --release --manifest-path crates/kvs3-engine/Cargo.toml --out /out/wheels; \`
  - `.github/workflows/ci.yml:28`：`maturin build --release --manifest-path crates/kvs3-engine/Cargo.toml --out target/wheels`
  - `crates/kvs3-engine/Cargo.toml:16`：`jemalloc = ["dep:tikv-jemallocator", "tikv-jemallocator/disable_initial_exec_tls"]`
  - （不存在性）`仓库根目录`：ls .cargo → No such file or directory；grep -rn 'RUSTFLAGS\\|target-cpu' .（排除 dev-docs）→ 仅 docs/install-deploy.md:67-71 与 docs/ops-runbook.md:158-159 的文字建议
  - （外部）/tmp/claude-501/refsrc/ext-F3-xxh/xxhash-rust-0.8.21/src/xxh3.rs:16：#[cfg(all(any(target_feature = "sse2", target_feature = "neon", all(target_family = "wasm", target_feature = "simd128")), not(any(target_feature = "avx2", target_feature = "avx512f"))))]
- **批复官复核**：文档只把 x86-64-v3 写成建议，交付流程没有落实。修复几乎零成本，但收益有限，low 合适。
- **批复官证据**：
  - `deploy/docker/Dockerfile:52`：`/opt/build-venv/bin/maturin build --release --manifest-path crates/kvs3-engine/Cargo.toml --out /out/wheels; \`
  - `.github/workflows/ci.yml:28`：`maturin build --release --manifest-path crates/kvs3-engine/Cargo.toml --out target/wheels`
  - （不存在性）`仓库根目录`：grep -rn "RUSTFLAGS\\|target-cpu" --exclude-dir=dev-docs --exclude-dir=docs . → 无输出（exit=1）；ls .cargo → No such file or directory
  - （外部）/tmp/claude-501/refsrc/ext-F3-xxh/xxhash-rust-0.8.21/src/xxh3.rs：#[cfg(all(target_feature = "avx2", not(target_feature = "avx512f")))]

### G-EFFD-10 [low] scratch prefetch 在 vLLM 0.35.0 的调用时序下几乎没有命中机会：lookup 命中与 submit_load 在同一调度步，预取与正式 GET 重复拉取同一批对象（R4 OR-15 只指出绕过预算与二次拷贝）

- **维度 / 类别 / 来源**：执行效率·数据面 / efficiency / r4_understated；关联：R4 OR-15
- **结论**（确认）：在 vLLM 0.35.0 中，lookup 命中与 submit_load 发生在同一调度步；20 MiB 行最多预取 12 个键，且都落在加载的首个 32 行窗口内，因此正式 GET 到达时条目几乎必为 InFlight，会重复下载。小行（如 1.8 MiB，上限 64 条）配合大窗口时可能有少量命中。默认关闭。
- **影响**：开启 prefetch_window（默认 0）后是净负收益：每个冷请求多拉约 12 行（≈252 MB，占满链路约 22 ms）并多分配约 240 MiB，命中数≈0。只有主层满导致本步晋升失败、下一步重试这类边角时序才可能命中；实际命中率需看 prefetch_hits/prefetch_requests。
- **修复方向**：移除该特性；或改为同键 InFlight 时等待并接管 scratch 结果，并只对 vLLM 本步不会提交的键预取。
- **验证方式 / 待实测**：静态：vLLM manager.lookup → _initiate_promotion → on_schedule_end 的顺序、take_ready 分支、make_room。运行时：prefetch_window=4 跑冷读，比较 prefetch_hits 与 prefetch_requests。
- **发现者证据**：
  - `python/kvs3/vllm_tier.py:388-389`：`if d: ⏎ self._maybe_prefetch(st, ctx, key)`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:798`：`promoted = self._initiate_promotion(i, key, req_context)`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1243`：`self._flush_pending_promotions()`
  - `crates/kvs3-engine/src/get.rs:440`：`crate::PrefetchTake::InFlight | crate::PrefetchTake::Miss => {}`
  - `crates/kvs3-engine/src/lib.rs:734`：`.filter(|(_, e)| matches!(e.state, PrefetchState::Ready { .. }))`
- **批复官复核**：时序已在 vLLM 源码中核对：_initiate_promotion 只登记，on_schedule_end 统一提交。默认关闭且无模板启用，low。与 V-EFF-2-A04 为同一问题。
- **批复官证据**：
  - `python/kvs3/vllm_tier.py:388-389`：`if d: ⏎ self._maybe_prefetch(st, ctx, key)`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1243`：`self._flush_pending_promotions()`
  - `crates/kvs3-engine/src/get.rs:440`：`crate::PrefetchTake::InFlight | crate::PrefetchTake::Miss => {}`
  - `crates/kvs3-engine/src/lib.rs:734`：`.filter(|(_, e)| matches!(e.state, PrefetchState::Ready { .. }))`

### G-EFFD-11 [low] 配置 temp_bucket 后 GET 恒先打主桶：temp 类（默认 auto/session）对象每次读取都多一次必然 404 的往返

- **维度 / 类别 / 来源**：执行效率·数据面 / efficiency / missed_by_r4；关联：R4 OR-38
- **结论**（确认）：配置独立 temp_bucket 后，legacy GET 总是先打主桶，收到 404 NoSuchKey 才改打 temp 桶；默认映射把 auto 与 session 归为 temp，因此这些对象每次读取都是两次请求。segment 读按 segmap 返回的 durability 直接选桶，不受影响。
- **影响**：线速 550–700 行/s 时多出同等数量的 404 请求；每对象多一次往返（局域网约 0.2–1 ms，占 58 ms 传输时间的 0.3–1.7%），服务端每个 404 要对 EC 集做一次元数据查找。temp_bucket 默认未配置，故 low。
- **修复方向**：presence 的 adds/own_writes 为每键保留 1 bit durability（delta 已携带）；无逐键信息时按多数类决定先打哪个桶并缓存结果。
- **验证方式 / 待实测**：静态见证据。运行时：配置 temp_bucket 后读取 auto 类对象，GET 404 计数应等于读取对象数。
- **发现者证据**：
  - `crates/kvs3-engine/src/get.rs:583-584`：`if temp_miss { ⏎ if let Some(temp_bucket) = inner.get_temp_bucket().map(str::to_string) {`
  - `crates/kvs3-engine/src/config.rs:108-109`：`map.insert("auto".to_string(), "temp".to_string()); ⏎ map.insert("session".to_string(), "temp".to_string());`
  - `crates/kvs3-engine/src/lib.rs:2504-2505`：`for a in &d.adds { ⏎ p.apply_add(&a.key, d.seq);`
- **批复官复核**：行为属实。temp_bucket 默认未配置，模板也没有，额外往返相对 20 MiB 传输很小，low。
- **批复官证据**：
  - `crates/kvs3-engine/src/get.rs:583-584`：`if temp_miss { ⏎ if let Some(temp_bucket) = inner.get_temp_bucket().map(str::to_string) {`
  - `crates/kvs3-engine/src/config.rs:108-109`：`map.insert("auto".to_string(), "temp".to_string()); ⏎ map.insert("session".to_string(), "temp".to_string());`
  - `crates/kvs3-engine/src/lib.rs:2504-2505`：`for a in &d.adds { ⏎ p.apply_add(&a.key, d.seq);`

### V-EFF-2-A04 [low] prefetch（W8）在 vLLM 0.35.0“同一步内 lookup→submit_load”的流程下没有提前量：InFlight 不合并导致重复下载，且只支持 legacy 对象键

- **维度 / 类别 / 来源**：执行效率·数据面 / integration / missed_by_r4；关联：OR-15
- **结论**（确认）：与 G-EFFD-10 为同一问题，应合并。默认关闭、无模板启用，严重度应为 low 而非 medium。
- **影响**：开启 prefetch_window 后，每个命中请求最多有 min(64, 256 MiB÷row_bytes) 个对象可能被重复下载：20 MiB 行为 12 个即 240 MiB，相当于一条 32 行加载（640 MiB）的约 37%；同时每个 HIT 键多一次 submit_prefetch FFI（两次 encode_keys 加引擎侧多次分配与 prefetch 锁），且缓存占满后的提交全部被丢弃。功能默认关闭，当前模板不受影响；但按现有设计它无法带来文档所述的预热收益。以上为静态推断，重复下载的实际比例需实测。
- **业内做法**：在途请求合并（request coalescing / singleflight）是缓存回源的通用做法，例如 Go 的 x/sync/singleflight：同键在途时后来者等待同一结果，而不是再发一次回源。（凭公开资料记忆引用。）
- **修复方向**：见 OR-15 的 better_fix：保持默认关闭并标注实验性或移除；若保留，真实 GET 对 InFlight 做在途合并（等待而不是重发），预取走可取消的低优先级许可，segment 模式下禁用。若目标是降低 TTFT，应优先做 job 内对象级并行（A01）与按前缀顺序的流水线调度，而不是 lookup 期预取。
- **验证方式 / 待实测**：静态：核对 vLLM manager 的 promotion 批处理时序（manager.py:823-900、1224-1251）与 kvs3 take_ready 的 InFlight 分支及注释（get.rs:406-444）。运行时：prefetch_window=8 下比较 S3 服务端 GET 字节数与引擎 bytes_get，并观察 prefetch_hits/prefetch_requests 的比值。
- **发现者证据**：
  - `python/kvs3/vllm_tier.py:389`：`self._maybe_prefetch(st, ctx, key)`
  - `python/kvs3/vllm_tier.py:411`：`k for k in ordered[idx + 1: idx + 1 + window]`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:864`：`# Defer submit_load to on_schedule_end(). Group by (tier, request) so`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1243`：`self._flush_pending_promotions()`
  - `crates/kvs3-engine/src/get.rs:440`：`crate::PrefetchTake::InFlight | crate::PrefetchTake::Miss => {}`
  - `crates/kvs3-engine/src/get.rs:246`：`s3.get_into_rdma(&inner.cfg.bucket, obj_key, &spec, &mut buf, None),`
- **批复官复核**：结论与 G-EFFD-10 相同。这是一个没有收益的可选特性，不影响任何现有部署。处置建议是移除或标注实验性。
- **批复官证据**：
  - `crates/kvs3-engine/src/get.rs:440`：`crate::PrefetchTake::InFlight | crate::PrefetchTake::Miss => {}`
  - `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1243`：`self._flush_pending_promotions()`
  - `python/kvs3/config.py:212`：`prefetch_window: int = 0`

### G-EFFC-08 [low] segment 打包后按 chunk 淘汰、按整段回收：跨请求合并使死字节滞留，GC 的 freed、trash_pending、accounted 三个口径都高估已释放空间

- **维度 / 类别 / 来源**：执行效率·控制面 / efficiency / new_in_r3；关联：OR-11, OR-19, OR-20, R2-32
- **结论**（部分成立）：核算缺陷属实：每墓碑一个 chunk 就计入 freed，段仍被引用时只清元数据却仍推入 trash_pending，且没有段级存活统计与压实。但影响面比原文小：① segment 默认关闭，模板未开启。② decode 阶段的 chunk 默认不写入冷层，只有 session 类且 session_decode_blocks=true 才写，仅 session-pool 模板如此，因此「合并的是互不相关请求的 decode chunk」不是普遍情况。③ 默认 temp TTL 按写入时间过期，同段成员几乎同时到期，段会整体回收。空间放大 1.5-2.7 倍只适用于 segment、durable 与跨请求合并三者同时成立。
- **影响**：K 个相互独立的 chunk 共享一个段时，段要等最后一个成员被淘汰才释放。若各成员寿命独立同分布（指数分布假设），段的物理寿命是单个 chunk 的 H_K 倍（K=2 为 1.5，K=4 为 2.08，K=8 为 2.72），这部分数据的空间放大 1.5–2.7 倍；换个角度，要物理释放其中 10% 的空间，需要墓碑 0.1^(1/K) 的 chunk（K=2 约 32%，K=4 约 56%）。GC 每轮都以为释放够了，要等 300 s 的 trash 宽限过期才发现 usage 没降，再淘汰下一轮：收敛慢，而且多删有效缓存。受影响的是跨请求合并的那部分（decode 阶段产生的 chunk，占比随负载变化，估 5–30%）；同一请求连续 chunk 组成的段基本按整段冷却，影响很小。accounted 模式下目录口径会低于真实占用。另外，段在第一个到期墓碑发现引用为 0 时即被删除，同段其他仍在宽限期内的墓碑得不到宽限保证。这类停滞目前没有指标可见。
- **业内做法**：打包或日志结构存储都按存活率回收：Bitcask 的 merge；RocksDB BlobDB 按垃圾比例触发 blob 文件 GC（https://github.com/facebook/rocksdb/wiki/BlobDB）；F2FS 等按冷热分离写入以降低回收代价。
- **修复方向**：① 合并只发生在同一请求或同一条链内，或按预期寿命（class 加最近访问）分组；② GC 以段为单位核算：freed 只在引用归零时计入，trash_pending 只记真实删除，accounted 口径按段的物理大小计到删除为止；③ 记录每段存活字节，存活率低于阈值时压实（若 RustFS 支持 UploadPartCopy 的范围拷贝，可在服务端拼出新段，需核实）或优先淘汰其余成员；④ 段删除要等全部成员墓碑到期；⑤ 接上 usage_drop_stall_total。
- **验证方式 / 待实测**：静态：gc.rs:462-537（freed 的口径）、746-820（immediate_purge 与 trash_pending）、394-399（accounted），state.rs:376-400 与 654-687（seg_refs 只统计 Present），vllm_tier.py:505-582（按 class 合并），vLLM 0.35.0 tiering/manager.py:1070-1118（每次 complete_store 提交一个作业）。H_K 是寿命独立同分布假设下的模型值，受影响字节占比未实测。需要运行确认：启用 segment_max_chunks=8，用多会话负载跑到触发淘汰，对比 seg/ 前缀的物理字节与目录 present_bytes，并统计部分存活段的比例。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/gc.rs:525`：`freed += len as f64 * ec;`
  - `crates/kvs3-kvcat/src/gc.rs:755`：`let refs = st.map(|st| st.seg_ref_count(seg)).unwrap_or(0);`
  - `crates/kvs3-kvcat/src/gc.rs:809`：`push_trash_pending(state, now_ms, phys);`
  - `crates/kvs3-kvcat/src/gc.rs:396`：`(present_bytes.saturating_add(tomb_bytes)) as f64 * ec / total as f64`
  - `crates/kvs3-kvcat/src/state.rs:674`：`self.seg_ref_dec(&seg);`
  - `python/kvs3/vllm_tier.py:555`：`bucket = self._pending_stores.setdefault(plan.cls, [])`
  - `python/kvs3/vllm_tier.py:66`：`SEGMENT_COALESCE_S = 0.05`
  - （不存在性）`crates/`：grep -rn -i 'compact\\|rewrite\\|repack\\|live_ratio\\|dead_bytes\\|garbage_ratio' crates/kvs3-kvcat/src/*.rs crates/kvs3-engine/src/put.rs crates/kvs3-engine/src/get.rs 除 presence 压实与 WAL 测试外无命中：没有 segment 压实或按段存活字节统计
- **批复官复核**：核算口径的错误确定，但需要多个非默认条件叠加才有可观影响，按与 OR-09 相同的尺度由 medium 降为 low。如果计划把 segment 作为小行模型的默认路径，应回升为 medium，并在开启前完成段级核算与压实。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/gc.rs:525`：`freed += len as f64 * ec;`
  - `crates/kvs3-kvcat/src/gc.rs:757`：`immediate_purge.push((gi, ki));`
  - `crates/kvs3-kvcat/src/gc.rs:809`：`push_trash_pending(state, now_ms, phys);`
  - `crates/kvs3-engine/src/config.rs:68`：`segment_max_chunks: 0,`
  - `python/kvs3/policies.py:270`：`return class_name == "session" and self.cfg.write_policy.session_decode_blocks`
  - `deploy/vllm/session-pool.json:75`：`"session_decode_blocks": true,`

### G-EFFC-11 [low] reconcile 每小时对整个命名空间顺序全量 LIST，启动时 discover 再全桶 LIST 一遍（无 delimiter）

- **维度 / 类别 / 来源**：执行效率·控制面 / scalability / earlier_review_residual；关联：C-9, OR-09
- **结论**（确认）：机制成立：每小时逐页 LIST 每个 ns，启动时 discover 再对 kv/ 与 seg/ 全量 LIST 一遍，且接口不支持 delimiter。但它始终只有一个在途 LIST，每页持读锁约 0.5 ms，是低强度后台负载；默认 temp TTL 下约 16-18 页。真正昂贵的是目录丢失后的重新收编（10M 次 HEAD、并发 8），那属于 OR-08 与 OR-11 的后果。
- **影响**：10M 个 legacy 对象是 1 万页/小时；按每页 50–200 ms 估（未实测），一轮 8–33 min，启动时翻倍；目录丢失后的重新收编是 10M 次 HEAD（并发 8）。对账几乎成为常驻的元数据负载，孤儿发现延迟至少 1 h。segment 模式下页数降到 1/K，但每页都会触发 R4 的 OR-09（O(N) 重扫）。
- **业内做法**：对象存储侧的对账通常依赖清单而不是高频全量 LIST：Amazon S3 Inventory 按日或周提供对象清单（https://docs.aws.amazon.com/AmazonS3/latest/userguide/storage-inventory.html）。
- **修复方向**：discover 用 delimiter 列出 ns 前缀；LIST 按哈希前缀分片并行，带游标断点续扫和限速，把全量扫描摊到 24 h；以发布记录做增量对账，只对“已上传未发布”的时间窗做定向检查；HEAD 并发可配置并受限速约束。
- **验证方式 / 待实测**：静态：reconcile.rs:80-273、280-396、400-501，main.rs:389-428。页数是确定的（N/1000），单页时延未实测。需要运行确认：在真实 RustFS 1.1.0 上对 1M 与 10M 对象的前缀测 ListObjectsV2 翻页时延，以及一轮 reconcile 的总时长和同期数据面 p99。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/reconcile.rs:110`：`.s3_timeout(store.list(&bucket, Some(&prefix), Some(1000), token.as_deref()))`
  - `crates/kvs3-kvcat/src/reconcile.rs:417`：`.s3_timeout(store.list(&bucket, Some("kv/"), Some(1000), token.as_deref()))`
  - `crates/kvs3-kvcat/src/reconcile.rs:439`：`.s3_timeout(store.list(&bucket, Some("seg/"), Some(1000), token.as_deref()))`
  - `crates/kvs3-kvcat/src/reconcile.rs:125`：`let k_id = key_id_from_object_key(obj_key).unwrap_or_else(|| obj_key.clone());`
  - `crates/kvs3-kvcat/src/reconcile.rs:86`：`const HEAD_CONCURRENCY: usize = 8;`
  - `crates/kvs3-kvcat/src/main.rs:394`：`let mut interval = tokio::time::interval(Duration::from_secs(3600));`
  - （不存在性）`crates/kvs3-common/src/s3`：grep -n 'delimiter' crates/kvs3-common/src/s3/*.rs 无命中：ObjectStore::list 不支持 delimiter
- **批复官复核**：事实成立，但后台、串行、几乎不占锁，因此由 medium 降为 low。单页 LIST 时延没有实测，如果在 RustFS 1.1.0 上 5M-10M 对象的翻页明显拖慢数据面 p99，应回升为 medium。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/reconcile.rs:110`：`.s3_timeout(store.list(&bucket, Some(&prefix), Some(1000), token.as_deref()))`
  - `crates/kvs3-kvcat/src/reconcile.rs:417`：`.s3_timeout(store.list(&bucket, Some("kv/"), Some(1000), token.as_deref()))`
  - `crates/kvs3-kvcat/src/reconcile.rs:86`：`const HEAD_CONCURRENCY: usize = 8;`
  - `crates/kvs3-kvcat/src/main.rs:394`：`let mut interval = tokio::time::interval(Duration::from_secs(3600));`

### G-EFFC-13 [low] 调度线程逐键 read_ready() 走全局 control 互斥锁，与 publish 去重、上报格式化等控制环路共锁

- **维度 / 类别 / 来源**：执行效率·控制面 / efficiency / earlier_review_residual；关联：EF-11, OR-06, OR-17, OR-27
- **结论**（确认）：成立，影响有界：稳态每键多一次 FFI 与两次无竞争加锁；只有 kvcat 不可达且 publish 队列积压到 4096 时，锁内去重（约 840 万次比较，估 40-150 ms）才会挡住调度线程，并按 0.5-30 s 的退避重复。
- **影响**：稳态下每键多一次 FFI 与两次无竞争加锁，2048 键约 0.4–0.6 ms。kvcat 不可达、publish 队列积压到 4096 时，每次 flush 的去重约 840 万次字符串比较（估 40–150 ms）都在 control 锁内完成，调度线程会被整段挡住；flush 按 0.5–30 s 退避重复。report 的锁内格式化最多约 1.6 ms/s。影响有界，定为 low。
- **修复方向**：read_ready 的结果每个调度步缓存一次，或把 fenced、开关、熔断状态放进原子量无锁读取；publish 去重与 report 格式化先把队列换出再在锁外处理（与 OR-06 的修复合并）。
- **验证方式 / 待实测**：静态：vllm_tier.py:320-330，lib.rs:1288-1301、2835-2857、2907-2917、3782-3784。去重耗时是按比较次数与缓存驻留的估算。需要运行确认：停掉 kvcat 并让 publish 队列积满，用 py-spy 观察调度线程在 read_ready 上的阻塞时长分布。
- **发现者证据**：
  - `python/kvs3/vllm_tier.py:328`：`if st is None or not st.load_enabled or not self._eng.read_ready():`
  - `crates/kvs3-engine/src/lib.rs:1295`：`let ctrl = self.control.lock().unwrap();`
  - `crates/kvs3-engine/src/lib.rs:2913`：`let orig = dedupe_publish_queue(std::mem::take(&mut ctrl.pending_publishes));`
  - `crates/kvs3-engine/src/lib.rs:2845`：`let access = access_report_kids(&access_keys);`
- **批复官复核**：锁的共享关系已核对。它补充了 OR-06 未提到的受害者，即 EngineCore 调度线程，修好 OR-06（锁外去重）后即消失。不单独立项，作为提高 OR-06 优先级的依据。
- **批复官证据**：
  - `python/kvs3/vllm_tier.py:328`：`if st is None or not st.load_enabled or not self._eng.read_ready():`
  - `crates/kvs3-engine/src/lib.rs:1295`：`let ctrl = self.control.lock().unwrap();`
  - `crates/kvs3-engine/src/lib.rs:2913`：`let orig = dedupe_publish_queue(std::mem::take(&mut ctrl.pending_publishes));`

### G-CODE-13 [low] 前序残留（低）：static 模式下 none_hash_fp 冲突无自愈、无管理端重置；前缀链仍依赖 vLLM 私有 _offload_key_positions

- **维度 / 类别 / 来源**：代码成熟度 / operability / earlier_review_residual；关联：R2-06、C-14（均 PARTIALLY_FIXED）
- **结论**（确认）：成立。更正一处：none_hash_mismatch 不在 Python 指标定义表中，真实 vLLM 下不导出，只有 miss_only 可见。另外 fenced 模式在 epoch 切换后也会丢失 fp 且不再补报（见 C-13 线索）。
- **影响**：全舰队合法更换 PYTHONHASHSEED 或错配实例先注册时，其余实例 miss_only，直到运维更换 tenant_partition 或清理 kvcat 状态；vLLM 小版本调整私有字段时前缀链计算会静默退化为空前缀。影响有界。
- **修复方向**：kvcat 增加管理端重置描述符 fp 的接口并在 409 响应中返回已存 fp；miss_only 实例按退避周期性重注册；对私有字段的依赖加契约测试（针对固定 vllm==0.35.0 的真实包），字段缺失时显式告警而不是静默回退。
- **验证方式 / 待实测**：静态：lib.rs register_descriptor_for 的 409 分支与 heartbeat_loop 的 nh_dirty 处理、engine config.rs recompute_for_epoch_gen、kvcat admin.rs/api.rs（grep none_hash 无结果）、compat.py/request_state.py 逐行确认。运行期：static 模式下两实例以不同 PYTHONHASHSEED 启动，观察后注册者 miss_only=1 且重启 kvcat 后不恢复。
- **发现者证据**：
  - `crates/kvs3-engine/src/lib.rs:1944-1945`：`Ok((409, resp)) => { ⏎ inner.miss_only.store(true, Ordering::Relaxed);`
  - `crates/kvs3-engine/src/lib.rs:2768`：`if inner.nh_dirty.swap(false, Ordering::SeqCst) {`
  - `crates/kvs3-engine/src/config.rs:516`：`obj.remove("none_hash_fp");`
  - `python/kvs3/compat.py:74-75`：`pos = getattr(ctx, "_offload_key_positions", None) ⏎ raw = sorted(pos, key=pos.__getitem__) if pos else []`
  - `python/kvs3/request_state.py:79`：`positions = getattr(ctx, "_offload_key_positions", None)`
  - （不存在性）`crates/kvs3-kvcat/src/`：grep -n 'none_hash' crates/kvs3-kvcat/src/admin.rs crates/kvs3-kvcat/src/api.rs → 无输出（exit 1）：管理端只有 flags/epoch bump/retire，没有重置描述符 fp 的接口
- **批复官复核**：NONE_HASH 不一致时块哈希本就不同，不会错误命中，影响是错配实例 miss-only 且需人工处理。有界，low。
- **批复官证据**：
  - `crates/kvs3-engine/src/lib.rs:1944`：`Ok((409, resp)) => {`
  - `crates/kvs3-engine/src/lib.rs:2768`：`if inner.nh_dirty.swap(false, Ordering::SeqCst) {`
  - `python/kvs3/compat.py:74`：`pos = getattr(ctx, "_offload_key_positions", None)`
  - （不存在性）`crates/kvs3-kvcat/src/`：命令：grep -n "none_hash" crates/kvs3-kvcat/src/admin.rs crates/kvs3-kvcat/src/api.rs → 无输出（exit 1）
  - （不存在性）`python/kvs3/metrics.py`：命令：grep -n "none_hash_mismatch" python/kvs3/metrics.py → 无输出

### V-CODE-1-A04 [low] 命名空间生命周期缺陷：读路径与持久化路径隐式建出的 ns 永不回收；回收在 S3 await 之后无条件移除，且不检查逐键删除错误

- **维度 / 类别 / 来源**：代码成熟度 / availability / earlier_review_residual；关联：OR-02、OR-43、OR-03、OR-16；第二轮 R2-34、第一轮 C-7
- **结论**（确认）：三点都成立，但影响应收窄：有活跃引擎的 ns 会在 1 s 内被心跳 touch，last_active_ms 长期为 0 的只有非引擎调用方或初始化中断留下的 ns；ns 数量在正常运维下是个位到两位数，“1 万个 ns 使重启不可用”只在 token 被滥用时出现（OR-02）。
- **影响**：ns 数量只增不减的路径仍然存在，第二轮 R2-34 的修复不完整。每个 ns 首次持久化固定消耗 4 次 S3 请求；重启时每个持久化过的 ns 需要 3 次串行 S3 请求，而监听在全部加载完成后才 bind，所以 ns 数量直接决定重启不可用时间（1 万个 ns × 3 × 2–5 ms 约 1–2.5 分钟，估算）。GC 每个 tick 对全部 ns 做约 8 轮遍历，其中 4 轮持写锁。回收竞态丢掉的 publish，legacy 对象可由 reconcile 重新收编，segment chunk 不可恢复。
- **修复方向**：(1) 创建 ns 时即记录 last_active_ms；读路径与持久化路径不再隐式建 ns，未知 ns 返回 404。(2) 回收改为两阶段：写锁下置 Reclaiming 状态并复核仍为空且无活跃实例；持 persist_lock 删除 WAL、state、snap 并检查逐键错误；全部成功后再移除，任一失败则恢复并退避重试、计数。(3) 启动加载并发化，并先 bind 再以只读降级方式对外。(4) 增加 max_namespaces 以及 ns 数量、回收失败数的指标。
- **验证方式 / 待实测**：静态核对了所有 ensure_ns 与 touch 的调用点、回收函数全流程、RustFS 批量删除的返回码。回收竞态窗口是一次 DeleteObjects 往返，命中率需运行测量；ns 数量对启动时间的影响为推算。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/state.rs:270-303`：`last_active_ms: 0,`
  - `crates/kvs3-kvcat/src/state.rs:1723-1727`：`self.ensure_ns(ns);`
  - `crates/kvs3-kvcat/src/gc.rs:298-312`：`&& st.last_active_ms > 0`
  - `crates/kvs3-kvcat/src/gc.rs:1811-1836`：`map.get_mut("empty").unwrap().last_active_ms = 1000;`
  - `crates/kvs3-kvcat/src/gc.rs:318-340`：`Ok(r) if r.status == 200 => {}`
  - `crates/kvs3-kvcat/src/gc.rs:342-350`：`let removed = map.remove(&ns).is_some();`
  - `crates/kvs3-kvcat/src/snapshot.rs:249-257`：`state.ensure_ns(ns);`
  - `crates/kvs3-kvcat/src/snapshot.rs:1125-1131`：`if ns_state.last_active_ms == 0 {`
- **批复官复核**：代码事实成立。回收竞态要求 ns 空闲满 1 小时后恰在一次 DeleteObjects 往返内重新活跃，丢失的是刚写入的少量目录项。概率与影响都小，我把严重度定为 low，与 OR-43 合并修复即可。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/gc.rs:305`：`&& st.last_active_ms > 0`
  - `crates/kvs3-kvcat/src/state.rs:2122`：`s.touch(now_ms);`
  - `crates/kvs3-kvcat/src/gc.rs:344`：`let removed = map.remove(&ns).is_some();`
  - `crates/kvs3-kvcat/src/gc.rs:328`：`Ok(r) if r.status == 200 => {}`
  - `crates/kvs3-kvcat/src/snapshot.rs:1129`：`if ns_state.last_active_ms == 0 {`

### V-CODE-1-A05 [low] reconcile 把 LIST 可见但 HEAD 404 的对象记入待删列表，等整个 ns 扫描结束后盲删，期间重新写入的对象会被删掉

- **维度 / 类别 / 来源**：代码成熟度 / correctness / missed_by_r4；关联：OR-21；第一轮 C-9
- **结论**（确认）：成立。对 HEAD 404 的键发删除没有任何收益，却留下从 HEAD 到整个 ns 对账结束的误删窗口。
- **影响**：窗口长度等于该 ns 余下的对账时间，百万到千万对象时为分钟级（按每页 1000 键、每页 10–50 ms 估算），远大于 OR-21 的单次删除往返；命中条件是被淘汰后很快又被重新写入的热键。后果与 OR-21 相同：一次读失败加一行重写，可自愈。
- **修复方向**：HEAD 404 的条目直接忽略，不进入删除列表；对确实需要删除的 Invalid 条目，删除前在写锁下确认孤儿墓碑仍在，并按页就近删除，而不是整轮结束后批量删除。补一条并发测试：对账期间重新发布同一键，断言对象仍在。
- **验证方式 / 待实测**：静态核对了 reconcile_ns 的 HEAD 结果分类、删除时机与删除后的状态处理。能否观察到 LIST 与 HEAD 的不一致，取决于 RustFS 列表与删除的一致性时序，需运行确认。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/reconcile.rs:145-149`：`Ok(head) if head.status == 404 => HeadOutcome::Missing,`
  - `crates/kvs3-kvcat/src/reconcile.rs:168-174`：`invalid_keys.push((k_id, obj_key));`
  - `crates/kvs3-kvcat/src/reconcile.rs:217-222`：`.s3_timeout(store.delete_objects(&main_bucket, &obj_keys))`
  - `crates/kvs3-kvcat/src/reconcile.rs:236-250`：`.map(|o| matches!(o.state, ObjState::Tomb { .. }))`
- **批复官复核**：只影响主桶 legacy 键，命中条件是被淘汰后在对账余下时间内又被重写；后果是一次读失败加一行重写，可自愈，low。修复只需忽略 Missing。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/reconcile.rs:147`：`Ok(head) if head.status == 404 => HeadOutcome::Missing,`
  - `crates/kvs3-kvcat/src/reconcile.rs:172`：`invalid_keys.push((k_id, obj_key));`
  - `crates/kvs3-kvcat/src/reconcile.rs:217`：`for chunk in invalid_keys.chunks(1000) {`

### V-CODE-2-A4 [low] PUT 侧把 drain 导致的取消记为 write breaker 错误，drain 后可能误触发写熔断

- **维度 / 类别 / 来源**：代码成熟度 / availability / missed_by_r4；关联：OR-05
- **结论**（确认）：成立，是 G-CODE-12 的子集，合并处理（以 G-CODE-12 的严重度计）。
- **影响**：breaker 使用 10s 窗口。一次 drain 若打断活跃 PUT 作业中 2 个尚未开始上传的 key，且窗口内另有 18–37 个样本，就会打开 write breaker。打开后 open_s（默认 30s）内该实例所有冷层写入被跳过，随后靠 HEAD 探测恢复。结果是 sleep/wake 或 reset_prefix_cache 之后出现一段无故的写不可用，并污染存储故障信号。
- **修复方向**：区分取消原因：draining/closed 导致的取消不计入 breaker，与 GET 路径一致。补单测断言 drain 后 breaker 仍为 Closed。
- **验证方式 / 待实测**：静态确认 record_error 位置与 breaker 打开条件（breaker.rs:148-185）。阈值推导：取消数 E、其它样本 S，条件为 E+S≥20 且 E/(E+S)>0.05；E=2 时 18≤S≤37 满足，E=1 时无解。
运行验证：真实引擎提交 6 个各含 8 个 key 的 store 后立即 drain，读取 write breaker 状态。
- **发现者证据**：
  - `crates/kvs3-engine/src/put.rs:296-301`：`inner.write_breaker.lock().unwrap().record_error(now_s, 0.0);`
  - `crates/kvs3-engine/src/put.rs:782-787`：`inner.write_breaker.lock().unwrap().record_error(now_s, 0.0);`
  - `crates/kvs3-engine/src/put.rs:1253-1259`：`if code == FAIL_CANCELLED {`
  - `crates/kvs3-engine/src/get.rs:304-307`：`return (FAIL_CANCELLED, false);`
  - `crates/kvs3-engine/src/breaker.rs:163-167`：`let mut should_open = err_rate > self.cfg.error_rate;`
  - `crates/kvs3-engine/src/lib.rs:1322`：`self.read_breaker_closed() && self.write_breaker_closed()`
- **批复官复核**：E=2 时其它样本 18–37 个即打开的推导正确。单独看影响有界，low。
- **批复官证据**：
  - `crates/kvs3-engine/src/put.rs:1253`：`if code == FAIL_CANCELLED {`
  - `crates/kvs3-engine/src/get.rs:307`：`return (FAIL_CANCELLED, false);`
  - `crates/kvs3-engine/src/breaker.rs:166`：`let err_rate = errors as f64 / n as f64;`

### V-CODE-2-A5 [low] write_policy.write_burst_bytes 三方漂移：文档与 Rust 引擎支持，Python 配置层既拒绝也不转发

- **维度 / 类别 / 来源**：代码成熟度 / integration / missed_by_r4；关联：OR-24
- **结论**（确认）：成立。同类的死配置还有 write_policy.prefix_closed：文档称可开关前缀链闭包，但两侧都只解析与转发，L3 无条件执行（第一轮 ST-3 的残留）。
- **影响**：按文档配置该字段会使 vLLM 启动时报 ConfigError。该旋钮在生产中不可达，引擎恒用自动值：容量 = max(4 GiB, 写速率×4)，另允许同等大小的透支。按默认 static_rate 125 MB/s 与 16–20 MiB 行，首次突发最多约 8 GiB ≈ 410–512 行；在未获得 kvcat 写授权、仅按静态速率补充时，之后约 6–7.5 行/秒，运维无法单独调整突发量。这也是 OR-24 所说“无跨语言配置契约”的一个已发生实例。
- **修复方向**：在 Python schema 中加入该字段并转发，或从文档与 Rust 中删除；随 OR-24 的单一 schema 加契约测试一起解决。
- **验证方式 / 待实测**：静态核对文档、Python、Rust 三处定义与 budget.rs 的容量/透支逻辑（35-66、201-240 行）。算术：2×4 GiB ÷ 20 MiB ≈ 410 行，÷ 16 MiB = 512 行；125e6 B/s ÷ 20 MiB ≈ 6.0 行/s，÷ 16 MiB ≈ 7.5 行/s。
运行验证：在 tier 配置中加入该字段，确认 ConfigError。
- **发现者证据**：
  - `docs/config-reference.md:165`：`| write_burst_bytes | 0（自动） | >= 0；写令牌桶容量/允许透支上限，0 选择 max(static_rate*4, 4GiB) |`
  - `python/kvs3/config.py:39-45`：`"session_decode_blocks", "prefix_closed", "static_rate_bytes_s",`
  - `crates/kvs3-engine/src/config.rs:128`：`pub write_burst_bytes: u64,`
  - `crates/kvs3-engine/src/budget.rs:204`：`self.write_capacity = self.write_burst_bytes.max(rate * 4.0);`
  - （不存在性）`python/`：grep -rn "write_burst_bytes" python/ → 无输出（exit=1）：Python 既不接受也不转发该字段
- **批复官复核**：按文档配置会在启动时报未知键，属于跨语言配置无契约的已发生实例，low，随 OR-24 的单一 schema 修复。
- **批复官证据**：
  - `docs/config-reference.md:165`：`| write_burst_bytes | 0（自动） |`
  - `crates/kvs3-engine/src/config.rs:128`：`pub write_burst_bytes: u64,`
  - `python/kvs3/config.py:41`：`"session_decode_blocks", "prefix_closed", "static_rate_bytes_s",`
  - （不存在性）`python/`：命令：grep -rn "write_burst_bytes" python → 无输出（exit 1）；grep -rn "prefix_closed" python crates --include=*.py --include=*.rs → 仅 config 解析与序列化，policies.py 无引用

### G-ARCH-13 [low] 预取连接器的探测键写死 tokens_per_hash=32：vLLM block_size=16 或多组模型下探测恒不命中，预取失效（I-6 残留）

- **维度 / 类别 / 来源**：架构成熟度 / integration / earlier_review_residual；关联：I-6
- **结论**（确认）：likely_cold_hit 用 tokens_per_chunk//32 计算哈希下标，而 vLLM 的键下标取决于 tokens_per_hash。取值 64（vLLM 默认）时落在第 2 个 chunk 末尾，仍是有效键；取 32 时正确；取 16 或更小公约数时落在 chunk 中间，探测恒不命中，预取静默失效。
- **影响**：仅影响可选的 P3 预取连接器：上述配置下 may_load_async 几乎恒为 False（仅剩过滤器约 1/65536 的假阳性），预取无收益，且没有告警。没有数据风险。
- **业内做法**：vLLM 0.35.0 offloading/state.py 的 register_boundary_key 即为规范算法。
- **修复方向**：保存 tph 并用 hpc = tokens_per_chunk // tph；探测 GPU 前缀命中之后的首个 chunk；单测覆盖 tokens_per_hash 为 16、32、64。
- **验证方式 / 待实测**：静态推导三种取值的下标。运行确认：--block-size 16 加载已在冷层的前缀，断言 likely_cold_hit 为 True。
- **发现者证据**：
  - `python/kvs3/vllm_tier.py:776`：`hpc = max(1, int(self._cfg.tokens_per_chunk) // 32)`
  - `python/kvs3/vllm_tier.py:197`：`tph = int(getattr(cache, "tokens_per_hash", 0) or 0) or self._cfg.tokens_per_chunk`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/state.py:376`：`hash_idx = boundary_tokens // self.config.tokens_per_hash - 1`
  - `vllm-0.35.0:vllm/config/cache.py:185`：`DEFAULT_BLOCK_SIZE: ClassVar[int] = 64`
- **批复官复核**：下标推导复核无误。只影响可选的 P3 预取连接器，无数据风险。修复是保存 tph 并改用 tokens_per_chunk//tph。
- **批复官证据**：
  - `python/kvs3/vllm_tier.py:776-777`：`hpc = max(1, int(self._cfg.tokens_per_chunk) // 32) ⏎ if len(block_hashes) < hpc:`
  - `python/kvs3/vllm_tier.py:197`：`tph = int(getattr(cache, "tokens_per_hash", 0) or 0) or self._cfg.tokens_per_chunk`
  - `vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/state.py:375-376`：`def register_boundary_key(self, group_idx: int, boundary_tokens: int) -> OffloadKey: ⏎ hash_idx = boundary_tokens // self.config.tokens_per_hash - 1`

### V-ARCH-A3 [low] kvcat 状态回退对 engine 不可见：delta 对 since 大于当前 seq 的请求返回空增量与更小的 seq，engine 无条件接受；协议不暴露状态代际

- **维度 / 类别 / 来源**：架构成熟度 / correctness / missed_by_r4；关联：OR-10、OR-11、OR-22
- **结论**（部分成立）：kvcat 状态回退后，delta(since>当前 seq) 返回空增量与更小的 seq，引擎无条件采纳，没有日志或指标，协议也不暴露 state_id，成立。但“seq 不超过回退前 seq 的新对象都送达不了”过宽：引擎首次轮询后就把自己的 seq 降到当前值，之后的增量正常送达；丢失的只是 kvcat 重启到该引擎首次轮询之间（约 1 s）发布的对象。残留的旧时间线条目在有本地增量时最长 600 s 内由快照重载纠正。
- **影响**：回退后的一段时间内（有本地增量时最长 600 s，直到下一次 presence 压缩重载快照；没有本地增量时会更久）跨实例共享变差：部分新发布的对象对已有实例不可见，部分已失效的条目仍被判为存在并在读取时失败回退重算。对 legacy 对象影响较小（对象仍在 S3，可读，且会被 reconcile 重新采纳）；对 segment chunk 则直接变成未命中。属于有界、可自愈的边缘情况，但它使 OR-10、OR-11 描述的状态丢失对整个车队“静默”。
- **业内做法**：日志复制类系统用“代际加位点”来识别历史分叉，例如 Kafka 以 leader epoch 配合 offset 检测截断（KIP-101），客户端或副本发现代际变化后回退重同步，而不是只比较位点。
- **修复方向**：在 snapshot、delta 与 heartbeat 响应中返回状态代际（现有的 state_id 或 OR-10 修复引入的写者 generation）；engine 记录代际，发现代际变化或 seq 倒退时立即丢弃本地增量并重载快照，同时计数并打日志。kvcat 侧对 since 大于当前 seq 的 delta 请求返回明确的重同步信号，而不是空增量。回放被截断后应换用新的 state_id 并立即做一次全量持久化，避免旧 WAL 段与新段使用相同的 seq 范围。
- **验证方式 / 待实测**：静态：核对了 kvcat delta() 的两个分支、engine delta_loop 对返回 seq 的处理、presence 压缩的触发条件与协议类型定义。需运行确认：让 engine 应用到 seq=S 后，用较旧的 state-latest 重启 kvcat 并在 engine 首次轮询前发布若干对象，检查该 engine 的 presence 是否缺少这些对象，以及多久后恢复。
- **发现者证据**：
  - `crates/kvs3-kvcat/src/state.rs:1728`：`if !st.log.is_empty() && since < oldest.saturating_sub(1) {`
  - `crates/kvs3-kvcat/src/state.rs:1738`：`let start = st.log.partition_point(|d| d.seq <= since);`
  - `crates/kvs3-engine/src/lib.rs:2545-2546`：`let mut ctrl = inner.control.lock().unwrap(); ⏎ ctrl.seq = d.seq;`
  - `crates/kvs3-common/src/proto.rs:103-104`：`pub struct Delta { ⏎ pub seq: u64,`
  - `crates/kvs3-kvcat/src/state.rs:213-214`：`#[serde(default = "fresh_state_id")] ⏎ pub state_id: u64,`
  - （不存在性）`crates/kvs3-engine/src`：grep -rn "state_id" crates/kvs3-common/src crates/kvs3-engine/src → 无输出：代际不出现在协议类型与 engine 中。
  - `crates/kvs3-engine/src/lib.rs:189-191`：`if delta_len == 0 { ⏎ return false; ⏎ }`
- **批复官复核**：机制核实，影响窗口收窄。恢复瞬间恰好是各引擎补发积压 publish 的时刻，丢失可能达数百条，但会自愈，legacy 对象仍可读，单独看为 low。价值在于它让 OR-10/OR-11 的状态丢失对舰队不可见，应并入那两条的 generation 改造：snapshot、delta、heartbeat 携带代际，变化或 seq 倒退即强制重载快照并计数。
- **批复官证据**：
  - `crates/kvs3-kvcat/src/state.rs:1728`：`if !st.log.is_empty() && since < oldest.saturating_sub(1) {`
  - `crates/kvs3-kvcat/src/state.rs:1738-1739`：`let start = st.log.partition_point(|d| d.seq <= since); ⏎ for d in st.log.iter().skip(start) {`
  - `crates/kvs3-engine/src/lib.rs:2545-2546`：`let mut ctrl = inner.control.lock().unwrap(); ⏎ ctrl.seq = d.seq;`
  - `crates/kvs3-engine/src/lib.rs:2473-2474`：`let old_seq = inner.control.lock().unwrap().seq; ⏎ if snap.seq < old_seq {`
  - （不存在性）`crates/kvs3-engine/src`：grep -rn "state_id" crates/kvs3-common/src crates/kvs3-engine/src → 无输出（exit=1）

### 未进入结论的条目

| 编号 | 状态 | 标题 | 说明 |
|---|---|---|---|
| A-ENG-01 | 批复官新增（单方） | model_fp 默认不绑定权重内容：按文档示例生成的指纹对同架构的不同权重相同，「权重变化必须重算 model_fp」的操作规程会静默失效，命名空间隔离不住新旧权重的 KV | 未经对抗复核，仅供参考 |
| A-ENG-02 | 批复官新增（单方） | 占位 model_fp 可通过运行时解析与启动前 lint：模板自带合法格式的占位指纹，只有 configure 子命令拒绝它，vLLM 启动路径上的两道检查都放行 | 未经对抗复核，仅供参考 |
| A-EFFD-01 | 批复官新增（单方） | tentative RETRY 在准入判断之前无条件挂起请求：无本地时限，不与重算成本比较，写入方崩溃时其他实例上同前缀请求最长 60 s 无法调度 | 未经对抗复核，仅供参考 |
| A-EFFD-02 | 批复官新增（单方） | 准入系数 γ=1.2 大于截止期系数 β=1.0：按自身模型必然超期的加载被准入后截断，而 γ 反馈恰好落在死区，无法纠正 | 未经对抗复核，仅供参考 |
| A-EFFD-03 | 批复官新增（单方） | 读预算把在途字节定为 1 s 份额，熔断器却以绝对 p99>2 s 判故障：链路饱和时正常排队只剩约 2 倍余量，触发后该实例读写同时停 30 s | 未经对抗复核，仅供参考 |
| A-EFFD-04 | 批复官新增（单方） | vLLM 每个调度步都调用 get_stats()，kvs3 每次重建并下发全部引擎指标（约 77 项），没有节流或增量 | 未经对抗复核，仅供参考 |
| A-EFFC-01 | 批复官新增（单方） | second_hit 准入依赖 1 Hz 上报往返，首个 store 作业常在计数返回之前到达，整条请求随后被 L3 放弃 | 未经对抗复核，仅供参考 |
| A-EFFC-02 | 批复官新增（单方） | kvcat 三个耗时指标用 1024 条滑动窗口冒充累计直方图：_count 封顶、_sum 不单调、没有分桶 | 未经对抗复核，仅供参考 |
| A-CODE-01 | 批复官新增（单方） | 读路径能否识别 segment 取决于写侧开关：滚动开启、按文档回滚或混用 RDMA 的机群会把读到的健康 segment 行判为缺失，并经无效复核后删除整段 | 未经对抗复核，仅供参考 |
| A-CODE-02 | 批复官新增（单方） | fenced 模式下与换权重无关的 drain 会让实例在同一 epoch 内一直停在 miss-only：没有任何同 epoch 的解除路径，只能全舰队 bump 或重启 | 未经对抗复核，仅供参考 |
| A-CODE-03 | 批复官新增（单方） | 舰队写并发上限写死为静态配置校验 28//fleet_size：如实填写 fleet_size>28 时 tier 拒绝启动，计划要求的按注册表实例数动态收敛未实现 | 未经对抗复核，仅供参考 |
| A-CODE-04 | 批复官新增（单方） | 预取命中时在持有全局 prefetch 互斥锁的情况下做整行 memcpy：match 被匹配式中的锁守卫存活到整个 match 结束 | 未经对抗复核，仅供参考 |
| A-ARCH-01 | 批复官新增（单方） | 二次命中准入的回执走 1 Hz report 轮询，常晚于首个 store 作业；叠加前缀闭包，整个请求都不会写入冷层 | 未经对抗复核，仅供参考 |
| A-ARCH-02 | 批复官新增（单方） | temp 类删除宽限只有 5 s，低于设计自定的 60 s 下限，在途加载会读到 404；守护该不变量的 grace_violation_total 从不递增，门禁恒为假绿 | 未经对抗复核，仅供参考 |
| A-ARCH-03 | 批复官新增（单方） | segment 没有压实，GC 却按 chunk 记“已释放”：部分死亡的 segment 不还空间，LRU 会持续淘汰健康数据；关闭 TTL 后才会显现 | 未经对抗复核，仅供参考 |

## 5. 前两轮独立评审遗留问题在 HEAD 的状态

| 编号 | 维度 | 状态 | 依据 | 说明 |
|---|---|---|---|---|
| BD-1 | 工程成熟度 | PARTIALLY_FIXED | finder+approver | 同意。已修：.so 移除并忽略、requires-python 一致、接入 GitHub Actions。残留：干净 runner 上 CI 跑不通且实际 14/14 失败、ruff/mypy 只在未执行的 ci/pipeline.yml、没有任何定时/nightly/发布流水线、陈旧扩展只告警（即 OR-01、G-ENG-10）。 |
| TS-1 | 工程成熟度 | PARTIALLY_FIXED | finder+approver | 同意。mock 补了 spec 形状、slots、num_prompt_tokens property、非零 NONE_HASH、连接器路径；但 TransferJob/ReqContext 构造签名与 SecondaryTierManager.__init__ 仍与真实 0.35.0 不同，mock 是 0.35 与 main 的混合体，契约测试自证（见 OR-04、G-ENG-03）。 |
| TS-2 | 工程成熟度 | NOT_FIXED | finder+approver | 同意。新增的 tests/real 是对本条的修复尝试，但它在真实 vLLM 上无法运行，且被测 tier 仍继承 mock 基类；生命周期与集成场景仍未在真实管理器和真实行大小（16–20 MiB）下自动化测试（见 G-ENG-03、G-ENG-04）。 |
| TS-3 | 工程成熟度 | PARTIALLY_FIXED | finder+approver | 同意。独立签名测试是实质改进；但 mocks3 不执行 IAM、无 multipart/If-Match（OR-41）、无 NoSuchBucket/SlowDownRead、无逐键删除错误、夹具非真实样本。IAM 不被执行是 G-ENG-01 与 V-ENG-2-A1 无法被发现的直接原因。 |
| R2-10 | 工程成熟度 | NOT_FIXED | finder+approver | 同意按效果判为 NOT_FIXED，并说明细节：epoch 主键已改为按桶分区且被 IAM 覆盖，分区文件已存在的存量部署与 bump 路径可用；但启动路径新增的 legacy 回退读取落在未授权键上，全新部署（分区文件尚不存在）时 kvcat 仍然启动即 exit(2)，与 R2-10 描述的失败模式相同。403 行为为静态结论，需在 RustFS 1.1.0 上确认（见 G-ENG-01、OR-03）。 |
| R2-12 | 工程成熟度 | FIXED | finder+approver | 同意。两份策略的 ListBucket 已无 s3:prefix 条件，kv/ 键缺失返回 404，absent 上报与 kvcat HEAD-404 复核链路在静态上可达，_ns/* 回退可写。范围外残留：seg/* 未授权（OR-03）、实例账号对 meta 桶无 ListBucket（缺失的 snap-latest 返回 403，仅影响 kvcat 不可达时的回退）。 |
| R2-13 | 工程成熟度 | FIXED | finder+approver | 同意（静态）。请求体、路径与回读字段名均与 RustFS 1.1.0 的处理器匹配。开发者记录自述未在真实 1.1.0 上运行过该脚本（R3_REMEDIATION:45-47），仍需一次真机冒烟。 |
| R2-14 | 工程成熟度 | FIXED | finder+approver | 同意。传输类错误改为有界退避重试，systemd 单元补了 RestartSec、StartLimit 与依赖，节点重启后 kvcat 会等待 RustFS。注意确定性错误（403）仍 exit(2) 并被 systemd 每 5 秒无限重启（G-ENG-01），建议加 RestartPreventExitStatus=2。 |
| R2-26 | 工程成熟度 | PARTIALLY_FIXED | finder+approver | 同意。我抽查了 R2-26 原列项中的 3 项（最小 kvcat.toml 含 token、默认监听 127.0.0.1:7070、snapshot curl 带 Bearer）均已同步，其余 6 项沿用原判断；同类漂移以新形式存在：meta 键布局、WAL 命名、引用不存在的脚本（OR-35、OR-46、G-ENG-14）。 |
| I-10 | 工程成熟度 | PARTIALLY_FIXED | finder+approver | 同意按类别判为 PARTIALLY_FIXED：原 4 个子项（obj-baseline、rustfs.service、bucket-init、_ns 权限）静态核对均已修复；但「模板与真实组件不符」这一类问题以新形式存在：kvcat.toml 的 volumes 同时充当 statvfs 挂载点与 nvme smart-log 设备（G-ENG-05）、kvcat IAM 与启动路径不符（G-ENG-01）、写熔断探针键未授权（V-ENG-2-A1）、rustfs.env 缺凭据项（V-ENG-2-A2）。 |
| SE-5 | 工程成熟度 | PARTIALLY_FIXED | finder+approver | 同意。文档内网地址已换占位符、默认口令已去、.so 已删。残留：凭据结构仍派生 Debug（当前未发现 {:?} 输出，属潜在风险，见 G-ENG-15）。另有一个同类但更严重的新问题：rustfs.env 模板不含 root 凭据项，按文档部署会落在公开默认口令上（V-ENG-2-A2）。 |
| ZC-1 | 执行效率·数据面 | FIXED | finder+approver | legacy GET 的 body 直接读入槽位，无中转 Vec。 |
| ZC-3 | 执行效率·数据面 | FIXED | finder+approver | 只剩随响应头一起读到的 ≤8 KiB 前缀拷贝；prefetch 命中仍整行拷贝，但默认关闭。 |
| ZC-4 | 执行效率·数据面 | PARTIALLY_FIXED | finder+approver | segment 读（http1.rs:1183）与 RDMA GET（http1.rs:853）也是收完再哈希；构建仍为 SSE2。 |
| ZC-7 | 执行效率·数据面 | PARTIALLY_FIXED | finder+approver | 键已改为 bytes 借用；整型列表仍逐元素提取，亚毫秒/请求。 |
| EF-2 | 执行效率·数据面 | NOT_FIXED | finder+approver | SRPT 只决定微秒级 spawn 次序，remaining_bytes 无递减点。见 G-EFFD-04。 |
| EF-3 | 执行效率·数据面 | PARTIALLY_FIXED | finder+approver | 锁步 join_all 已去除，窗口扩到 32；作业内 CPU 串行的根因未变。见 G-EFFD-02。 |
| EF-4 | 执行效率·数据面 | FIXED | finder+approver | 有 8 行下限，先注册唤醒再查预算，预算先于许可，tick 与心跳后 notify_waiters。推演饱和反馈未见收缩到零。 |
| EF-5 | 执行效率·数据面 | PARTIALLY_FIXED | finder+approver | 需求上报与按需分配已实现，但空闲实例仍是 link/N_active，70B 在 N=8 永不准入的症状原样保留。见 G-EFFD-03。 |
| EF-6 | 执行效率·数据面 | PARTIALLY_FIXED | finder+approver | 突发容量从 5–7 块提高到 409 行；残留整作业全有或全无。见 G-EFFD-06。 |
| R2-33 | 执行效率·数据面 | PARTIALLY_FIXED | finder+approver | 永久闭锁标志已无读写点（store_frontier_ok 只剩定义）；整作业 skip 后仍会使后续作业落空，直到父块出现。 |
| EF-12 | 执行效率·数据面 | FIXED | finder+approver | publish/release 已异步，作业内上传有并发窗口。sync claim 的一次往返（≤1 s）仍计入作业耗时，属设计内。 |
| EF-13 | 执行效率·数据面 | FIXED | finder+approver | 绑核在 kvs3-io 线程启动回调中执行；非测试代码无其他调用点，不再影响 EngineCore 主线程。 |
| EF-14 | 执行效率·数据面 | FIXED | finder+approver | 连接池大小取配置与并发需求的较大者，keepalive 已开启，单个错误不再清空整池。 |
| R2-11 | 执行效率·数据面 | NOT_FIXED | finder+approver | 引擎侧分类已有，但经真实 FFI 后全部丢失，生产形态等于未修复。见 G-EFFD-01。 |
| R2-18 | 执行效率·数据面 | PARTIALLY_FIXED | finder+approver | 队头阻塞与排队不过期已解决（expire_queued）；准入的 q 仍看不到活跃作业未发出的字节。 |
| R2-19 | 执行效率·数据面 | FIXED | finder+approver | 不再要求 active_reads==0，并有 1 s 老化。 |
| R2-22 | 执行效率·数据面 | PARTIALLY_FIXED | finder+approver | 时延口径与 γ 回升已修。但被截断加载的比值约为 1.0，落在 (1.0, 1.1] 死区，γ 仍不会收紧。见 A-EFFD-02。 |
| R2-35 | 执行效率·数据面 | FIXED | finder+approver | 首个失败后停止补位，补位前检查熔断；新缺口是没有对象级重试（G-EFFD-05）。 |
| BD-2 | 执行效率·数据面 | PARTIALLY_FIXED | finder+approver | opt-level=3、thin LTO、codegen-units=1 与签名密钥缓存已落实；交付构建仍无 target-cpu。 |
| I-3 | 执行效率·数据面 | PARTIALLY_FIXED | finder+approver | 高水位已与 vLLM NETWORK 默认 0.05 对齐；failure_threshold=3 仍在，并会被 G-EFFD-01 的误报触发。 |
| ZC-6 | 执行效率·控制面 | PARTIALLY_FIXED | finder+approver | 快照线路已修复；构建时逐键复制与持久化深拷贝加 JSON 仍在，由 OR-07、OR-08 覆盖。 |
| EF-7 | 执行效率·控制面 | FIXED | finder+approver | 抽查 FIXED 项：叶子索引在发布、访问、墓碑与父子变化时增量维护，O(N·E) 已消除。 |
| EF-8 | 执行效率·控制面 | PARTIALLY_FIXED | finder+approver | 锁内构建、200 ms 超时、1200 条日志三个原因已修。但 R3 引入了一处回归：R2 版本在写入期间仍返回构建好的快照，HEAD 则返回 503，因此大目录持续写入下 410 循环以新原因出现。 |
| EF-9 | 执行效率·控制面 | PARTIALLY_FIXED | finder+approver | 每轮对象全表扫描已去掉，其余锁内 O(N) 操作仍在，见 G-EFFC-06 与 OR-08。 |
| EF-10 | 执行效率·控制面 | FIXED | finder+approver | 抽查 FIXED 项：每次记录后的 evaluate 只汇总 10×15 个计数，为常数时间。 |
| EF-11 | 执行效率·控制面 | PARTIALLY_FIXED | finder+approver | 主要的逐键 FFI 已合并；残留由 OR-27 与 G-EFFC-13 覆盖。 |
| R2-04 | 执行效率·控制面 | FIXED | finder+approver | 抽查 FIXED 项：恢复为叶子约束下的全局 LRU，并有 hw 到 lw 的迟滞。 |
| R2-07 | 执行效率·控制面 | PARTIALLY_FIXED | finder+approver | 主问题已修，残留影响低；segment chunk 按 legacy 键复核的问题由 OR-20 覆盖。 |
| R2-20 | 执行效率·控制面 | FIXED | finder+approver | 抽查 FIXED 项：gc_tick 不再遍历 objs。 |
| R2-21 | 执行效率·控制面 | PARTIALLY_FIXED | finder+approver | 「墓碑冲掉日志」已修；410 之后的恢复路径见 G-EFFC-01。 |
| R2-27 | 执行效率·控制面 | FIXED | finder+approver | 抽查 FIXED 项：两个配置项都已接入。 |
| R2-32 | 执行效率·控制面 | FIXED | finder+approver | 抽查 FIXED 项：原机制已修。启用 segment 时会高估待回收字节，见 G-EFFC-08。 |
| R2-34 | 执行效率·控制面 | PARTIALLY_FIXED | finder+approver | 残留由 OR-02 与 OR-43 覆盖；frontier 的 6 h TTL 也会推迟回收。 |
| C-9 | 执行效率·控制面 | PARTIALLY_FIXED | finder+approver | 残留见 G-EFFC-04 与 G-EFFC-11。 |
| C-11 | 执行效率·控制面 | PARTIALLY_FIXED | finder+approver | 写量计量与多 kvcat 重复分配两项未修，见 G-EFFC-12。静态写预算仍由引擎执行，后果比原描述轻。 |
| C-8 | 代码成熟度 | FIXED | finder-only | 积压上限 4096、每批 ≤500 条/1 MiB、500 ms→30 s 退避、report 失败回填 absent/corrupt/access，413 与整批重发路径消失。残留（低）：kvcat_client.rs:279 丢弃 PublishResponse.skipped，被 kvcat 因他人 claim 跳过的发布引擎无感知；队列满丢弃的 segment 行不可恢复（已由 OR-11 覆盖）。 |
| C-10 | 代码成熟度 | FIXED | finder+approver | 我专门复核了第一轮的附注（客户端先写完整个 body 再读响应，提前的 403/503 可能丢失）：RustFS 1.1.0 会排空剩余请求体，客户端能读到状态码，对该版本不成立。注意 skip 码因 bytes 类型错配在 Python 侧仍被当作失败（见 OR-05 更正）。 |
| C-13 | 代码成熟度 | PARTIALLY_FIXED | approver-corrected | static 主路径已生效；但 epoch 切换后的新 ns 不再含 fp，且 Python 不会再次调用 verify_nonehash，跨实例核对从第一次切换起静默失效。NONE_HASH 不一致只导致零命中，low。 |
| C-14 | 代码成熟度 | PARTIALLY_FIXED | finder+approver | 主要后果已消除，残留为私有字段依赖与无显式告警，low。 |
| C-16 | 代码成熟度 | FIXED | finder+approver | 抽查通过。 |
| C-17 | 代码成熟度 | FIXED | finder-only | 网关仍只是库函数（OR-42 已覆盖）。 |
| SA-3 | 代码成熟度 | PARTIALLY_FIXED | finder+approver | 锁中毒与后台循环无监督由 OR-23 覆盖。补充：panic 兜底分支返回的 release_token 恒为 0，RDMA 模式下不经隔离窗口就归还槽位。 |
| ST-1 | 代码成熟度 | PARTIALLY_FIXED | finder+approver | 内存无界问题解决，但 frontier 的整改方式比原问题更严重：把缓慢增长换成了默认准入策略在数分钟到一小时后失效（G-CODE-01，high）。 |
| ST-2 | 代码成熟度 | FIXED | finder+approver | 不再无界。frontier 只有 6 小时 TTL、没有条数上限，体积随带 MISS 的请求速率线性增长，由效率维度跟踪。 |
| SE-2 | 代码成熟度 | FIXED | finder-only | 重放与请求绑定的残留已由 OR-44 覆盖。 |
| SE-3 | 代码成熟度 | PARTIALLY_FIXED | finder+approver | 残留由 OR-33、OR-37、V-CODE-2-A3 覆盖。 |
| R2-01 | 代码成熟度 | FIXED | finder-only | bump/加载使用 If-Match 条件写（RustFS 1.1.0 rustfs/src/storage/options.rs:320 支持 PUT 的 If-Match）。权重栅栏的其余缺口见 G-CODE-04。 |
| R2-02 | 代码成熟度 | FIXED | finder+approver | 抽查通过：失败会带退避重试。 |
| R2-03 | 代码成熟度 | FIXED | finder-only | 注意 5 s 统一超时也作用于 GET 热路径上的 segmap（R4 OR-14 已覆盖）。 |
| R2-05 | 代码成熟度 | FIXED | finder-only | 初始化不再无条件解除栅栏。 |
| R2-06 | 代码成熟度 | PARTIALLY_FIXED | finder+approver | none_hash_mismatch 并未进入 Python 指标定义表，“已导出为 gauge”只对 miss_only 成立。 |
| R2-08 | 代码成熟度 | FIXED | finder+approver | 抽查通过。进程被杀时仍靠 60 s TTL，其后果由 G-CODE-03 覆盖。 |
| R2-09 | 代码成熟度 | FIXED | finder-only | DeleteObjects 结果不再按位置解析。 |
| R2-15 | 代码成熟度 | FIXED | finder-only | 补充：引擎的 write_policy.write_burst_bytes 仍不在 Python _WRITE_KEYS/to_json 中，无法配置（低）。 |
| R2-16 | 代码成熟度 | FIXED | finder+approver | 点名的几个指标已闭环；但引擎另有 21 个键（含 frontier_counts_len、pending_publishes_len、none_hash_mismatch）不在定义表中而被丢弃。 |
| R2-17 | 代码成熟度 | FIXED | finder-only | 并在 ns 变化时打日志（_note_ns）。 |
| R2-23 | 代码成熟度 | PARTIALLY_FIXED | finder+approver | segment span 的非 404 错误同样无冷却（get.rs:1093-1103），见 G-CODE-10。 |
| R2-25 | 代码成熟度 | FIXED | finder-only | 其余响应受 MAX_RESPONSE_BODY=64 MiB 限制（http1.rs:116）。 |
| R2-28 | 代码成熟度 | PARTIALLY_FIXED | finder+approver | 见 G-CODE-04。整改还带来反向问题：同一 epoch 内的 drain 之后没有任何解除栅栏的路径（A-CODE-02）。 |
| R2-30 | 代码成熟度 | PARTIALLY_FIXED | finder+approver | 见 G-CODE-08。 |
| I-1 | 架构成熟度 | FIXED | finder+approver | 代码层面已修，且有 _bg_started 幂等保护。但在当前 main 上构造会先因 locality 枚举失败（G-ARCH-01），端到端效果尚未得到验证。 |
| I-2 | 架构成熟度 | PARTIALLY_FIXED | finder+approver | 不再传 UNIX 秒，不会再误丢几乎全部写入；但起点是进程内首次调用，与 CLOCK_MONOTONIC 不同域，样本为大负数，延迟背压失效。只影响 main。 |
| I-4 | 架构成熟度 | FIXED | finder+approver | tp_size、replicated_layout、tokens_per_chunk 都读自 v0.35.0 的真实属性；tp_size 缺失时抛错，其余告警后回退。 |
| I-5 | 架构成熟度 | PARTIALLY_FIXED | finder+approver | 不再使用对象地址，但缺省值每次重启都变，显式值在 DP 与多机间重名；重启后的实例还会被自己的旧 claim 挡住最长 60 s。见 G-ARCH-11。 |
| I-6 | 架构成熟度 | PARTIALLY_FIXED | finder+approver | 导入与键格式已修，哈希下标仍写死 32。见 G-ARCH-13。 |
| I-8 | 架构成熟度 | FIXED | finder+approver | 普通桶、去掉 30 天过期、claim 不可用时不写，三点均核实。 |
| I-11 | 架构成熟度 | FIXED | finder+approver | 两个原问题已修；priority 需要 vLLM 开启优先级调度才生效，文档未说明，属文档补充项。 |
| R2-29 | 架构成熟度 | PARTIALLY_FIXED | approver-corrected | 新部署已修复，互相覆盖也已消除。但多模型共用旧 meta 桶首次升级时，每个 kvcat 都会把所有模型的旧 ns 载入。这些 ns 有任何变更后就被持久化进自己的分区，污染从此固化：它们参与本桶的全局 LRU 与容量记账，删除又打在错误的桶上。这正是 R2-29 原本的场景，迁移文档没有说明，故改判部分修复。 |
| R2-31 | 架构成熟度 | PARTIALLY_FIXED | finder+approver | 只有离线检查且需同时传入多份配置；容器启动预检（kvs3-serve）只 lint 单份配置；运行期校验不可达。 |
| R2-37 | 架构成熟度 | FIXED | finder+approver | 截止期从提交起算，排队作业按期清理，写不就绪时快速失败，put_sem 等待超时计入写熔断。 |
| ST-4 | 架构成熟度 | FIXED | finder+approver | 占位实现已替换为真实实现。尚无真实 RDMA 硬件验证，且与 segment 打包互斥（G-ARCH-07）。 |
| SE-1 | 架构成熟度 | PARTIALLY_FIXED | finder+approver | 原 critical 场景已消除。残留是明文 HTTP 与共享 token 不绑定实例身份：任意持有者可创建活跃实例、冒充 owner。 |
| R2-24 | 架构成熟度 | FIXED | finder+approver | 三项要求均落实；main.rs 先加载 token 文件再 validate，文件形式的相同 token 也会被拒绝。 |

## 6. R4 所列“成熟度优势”核验

| 优势 | 结论 | 说明 |
|---|---|---|
| 1 | OVERSTATED | 成立的部分：legacy HTTP GET 的 200 路径把 body 直接 recv 进 slot（每次 read ≤1 MiB），对刚收到的分块做流式 xxh3，响应头用 httparse 借用切片校验、不建 BTreeMap（http1.rs:781-895、991）；key、kid、parent 与 MAC 用栈缓冲（get.rs:317-324、456-487；http1.rs:719-727）；present_flags_packed 等把整前缀的 presence 查询合并为一次 FFI。逐字节路径：首次 recv ≤8 KiB 进栈 tmp→拷到堆 buf→其中的 body 前缀再拷入 slot；其余全部 body 由 recv 直接写入 slot，随后对该分块 update 哈希，结束时比对摘要。需要收窄的部分：① “真零拷贝”实为“无用户态 body 拷贝”——仍有一次内核 socket→slot 拷贝（TCP 固有），另有最多 8 KiB 的 body 前缀在用户态被拷贝两次；真正的零拷贝只有可选的 RDMA GET，而它在传输后要对整行再做一遍非流式 xxh3。② 流式校验只存在于 legacy 200 路径：segment range 路径不是零拷贝加流式——行虽直接读入 slot，但摘要是整行收完后再整行哈希（两趟内存），gap 经 8 KiB 栈缓冲 |
| 2 | CONFIRMED | 四项机制都存在，位置与 R4 所引基本一致，属实；但各自的保证有明确边界。① WAL：段键编码 state_id 与 seq 范围，回放前校验 base_seq、state_id 与 seq 连续性，并有损坏、缺口、重叠的单测（snapshot.rs:2557 起）。不保证的部分：不记录时间戳（OR-22），purge 与就地元数据更新不入日志，段读取失败时静默截断并随后复用 seq（V-CODE-1-A03）。② epoch：更新路径确实带 If-Match 并处理 412；首次创建与 legacy 回退路径是无条件写；state、WAL、snap 的写入没有任何条件或 fencing；mocks3 不实现 If-Match，412 分支没有 HTTP 级测试。③ RDMA 延迟释放：按 transfer_timeout_ms + release_margin_ms 的时间余量延后可见，并已接到 Python 侧（vllm_tier.py:583-597）；它是基于时间的保守等待，不是传输层的完成或取消确认，是否足够需要真机验证。④ 槽位封装：越界与超长检查集中在 SlotRegion，单测覆盖 write_slot、read_slot、slot_slice 的越界；封装只保证边界，不保证独占，slot_mut 从 &self 返回 &mut，独占性靠调用约定。R4 引用的 sl |
| 3 | CONFIRMED | 逐项核对均成立。main.rs 先 load_token_files 再 validate（54、58 行），所以文件 token 也参与 data≠admin 比较；admin token 缺省即拒绝启动；数据面路由用 check_auth，三条 admin 路由用 check_admin_auth（api.rs:269、282、295）；engine 对 catalog_token_file、mac_key_file 也校验 0600（lib.rs:1824-1871）。 保留意见（不改变结论）： (1) engine 的 EngineConfig 自身不拒绝未知字段，依赖 Python 层（OR-24）。 (2) 这里的 fail-closed 只指配置与凭据文件；传输只有明文 HTTP，bearer token 在链路上不受保护（OR-33）。 (3) kvcat 允许在 kvcat.toml 内联 token 与 access_key/secret_key，且不检查该文件权限；token 文件只查 mode 不查属主；insecure=true 且未配 token 时管理面也放开。 (4) 完整性侧存在一处 fail-open（OR-37）。 |
| 4 | OVERSTATED | 成立的部分：crate 依赖方向干净——kvs3-common 不依赖任何内部 crate，engine、kvcat、mocks3 只依赖 common，PyO3 只在 engine 出现；kvcat 负责目录、认领、GC 与配额，engine 直连 S3，职责划分清楚；claim/publish/delta/report/heartbeat/segmap 的主要请求响应类型确实集中在 proto.rs 并被两端共用。夸大的部分是“协议类型集中”：注册 descriptor 无类型且由 engine 手工拼 JSON；engine 自带一组与 proto.rs 平行的线上结构，其中还有一个服务端从不发送的字段；写在 S3 对象头里的数据面契约完全是散落的字符串字面量；segment 模式又让数据面在每个读作业上同步依赖控制面。结论：边界清晰属实，协议集中只做到一半，且 R4 自己的 high 级发现 OR-12 就出在未集中的那一半。 |
| 5 | OVERSTATED | 分项结论：(1) 数量成立——Rust 367、Python 177，分布与 R4 完全一致（其中 7 个 Rust 测试带 #[ignore]，4 个 real 用例默认 skip）。(2) “Python unit 100% 行/分支覆盖率” 无法静态核实，而且在 CI 中从未被计算出来：该步骤 13 次执行全部失败，只能算本地数字。(3) “部署契约测试直接解析真实模板” 字面成立（6 个用例读取 kvcat.toml、kvcat.service、bucket-init.sh、deploy/vllm/*.json、deploy/iam/*.json、tier1.sh），但断言很浅，模板没有经过真实解析器（kvcat 的 deny_unknown_fields Config、TierConfig.parse、kvs3.tools.lint），也没有按代码实际使用的键路径逐条核对 IAM。(4) “mocks3 含 IAM 权限矩阵” 不成立：矩阵是 tests/mocks3/test_mocks3.py 里的 Python 求值器加硬编码路径，mocks3 进程不加载也不执行任何 IAM 策略，只支持一个凭据；这正是第二轮 TS-3 的原样遗留。(5) R4 引用的 ci.yml:19-44 门禁在 GitHub 上 14 次运行全部失败。总体：测试的数量和针对性是真实的优势， |
| 6 | OVERSTATED | 成立的部分：基础镜像以 digest 固定且脚本默认强制（除非显式 --allow-tag-base）；默认路径下 wheel、kvcat、mocks3 在以该镜像为底的 builder 阶段编译，kvcat/mocks3 带 --locked（Dockerfile:50），rustc 固定为 1.98.0；导出的 wheel 在 builder 内与宿主机各校验一次形状（Dockerfile:53、build-image.sh:210）；默认输出 tar.gz、.sha256 与 manifest（build-image.sh:278-314），并在构建后做冒烟（:260-274）。夸大的部分：“固定 builder”只固定了底座、rustc 与 Cargo.lock，apt 包、rustup 安装脚本、maturin 都是浮动输入；“校验 wheel”不含内容或来源校验；--prebuilt 路径完全绕开 builder，清单却无法区分；清单与 label 没有源码提交；builder 导出的 SHA256SUMS 从未比对；整条链路不在 CI 中。digest 是否与 v0.35.0 tag 对应无法离线核实。结论：可以作为交付基础，但目前不可复现、不可自证，规划时不应把它当作已具备可审计发布能力。 |

## 7. 热链路追踪（当前 HEAD）

### G-EFFD / LOOKUP

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `vllm-0.35.0 offloading/scheduler.py:443-473；tiering/manager.py:724-812` | vLLM 在持 manager 锁与 GIL 的调度线程上逐 chunk 调 tier.lookup，命中即分配主层槽位 | scan | 128K 请求 2048 次，vLLM 自身约数 µs/键 |  |
| 2 | `python/kvs3/vllm_tier.py:320-331` | 每键：read_ready()（FFI，control 与 breaker 两把 Mutex）、get_offload_key_position | lock | 约 0.3–0.5 µs/键 |  |
| 3 | `python/kvs3/vllm_tier.py:350-353；request_state.py:78-90` | 请求首键：prefix_info 构建（O(P)）+ present_flags_packed 一次 FFI | py_conversion | 2048 键约 2–4 ms（一次） | R4 OR-27 |
| 4 | `python/kvs3/policies.py:65-102` | 首个 present 键：3 次 FFI 取在途字节与 b_share，ETA 结论缓存到请求结束 | lock | O(1)/请求 | G-EFFD-03/04 |
| 5 | `python/kvs3/vllm_tier.py:335-389` | 每个 HIT 键：metrics.inc、decided 写入、_maybe_prefetch；已判定键再做 lookup_probe FFI | py_conversion | 约 1 µs/键 | R4 OR-27 |

### G-EFFD / SUBMIT

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `vllm-0.35.0 tiering/manager.py:877-898` | 步末每 (tier, request) 一个 TransferJob → submit_load | none | 128K 冷前缀 = 1 个 2048 键作业 |  |
| 2 | `python/kvs3/vllm_tier.py:425-460；crates/kvs3-engine/src/lib.rs:4012-4046` | 列表构建、chunk_ids 逐个 int()、encode_keys×2；submit_get_packed 逐元素提取 4 个整型列表并入队 | py_conversion | 约 0.6–1.2 µs/键；2048 键约 1–2.5 ms | ZC-7 残留 |

### G-EFFD / COMPLETE

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `python/kvs3/vllm_tier.py:591-666；crates/kvs3-engine/src/lib.rs:4141-4148` | 每步 3–4 次 FFI（poll 等）；每个 Completion：ok→list、failures→bytes（G-EFFD-01）、两次 zip 推导 | py_conversion | 约 1–2 µs/步 + 0.3–0.5 µs/键 | 等待远端 KV 时 EngineCore 约每 1 ms 空转一步 |
| 2 | `python/kvs3/vllm_tier.py:739-755；crates/kvs3-engine/src/lib.rs:1341-1651` | get_stats（每个执行了模型的步）：stats_map 取 5 把锁、约 85 项 BTreeMap → PyDict | alloc | 约 50–100 µs/次（估算） |  |
| 3 | `python/kvs3/vllm_tier.py:683-692；crates/kvs3-engine/src/lib.rs:4217-4260` | drain_jobs：engine.drain 阻塞调度线程到活跃作业结束，再 await_releases | lock | 最长为作业截止期；RDMA 另加最长 65 s | R4 OR-05；G-EFFD-08 |

### G-EFFD / GET-legacy

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/lib.rs:3268-3336` | dispatcher：过期清理、若干锁、线性选择；每个读作业立即 tokio::spawn 一次 | lock | 每作业数 µs | G-EFFD-04 |
| 2 | `crates/kvs3-engine/src/get.rs:1446-1506` | FuturesUnordered 滑动窗口 32，全部对象 future 在同一 task 内轮询 | none | — | 结构性单核（G-EFFD-02） |
| 3 | `crates/kvs3-engine/src/get.rs:303-453` | 每对象：读熔断、presence 读锁、slot_region、budget Mutex（Q_max）、get_sem、ns、prefetch、control 共约 9 次锁操作 | lock | 约 0.5–1 µs | R4 OR-17 |
| 4 | `crates/kvs3-engine/src/get.rs:456-523` | 栈上格式化对象键与父键、GetSpec 借用、slot_mut | none | 0 分配 |  |
| 5 | `crates/kvs3-common/src/s3/http1.rs:1700-1733,370-377` | format! 路径、BTreeMap 头、SigV4、build_head；连接池取连接；write_all 请求头 | alloc | 约 15 次小分配 + 1 次 write | R4 OR-47 |
| 6 | `crates/kvs3-common/src/s3/http1.rs:601-629,780-896` | read_head；httparse 与 kv 头借用校验（ns/key/parent/xxh3/MAC/长度），失败不写槽位 | syscall | 1–2 次 read，约 1 µs |  |
| 7 | `crates/kvs3-common/src/s3/http1.rs:967-983` | 循环 read（每次 ≤1 MiB）直接写槽位 = 内核→用户拷贝 | kernel_copy | 20,971,520 B/对象；单核约 3.5–5.2 ms（估算） | 唯一的载荷拷贝，落在作业的那一个线程上 |
| 8 | `crates/kvs3-common/src/s3/http1.rs:981-986` | 流式 Xxh3::update（数据仍在 L2）+ digest 比对 | hash_pass | SSE2 约 1.0–1.4 ms/20 MiB | G-EFFD-09 |
| 9 | `crates/kvs3-engine/src/get.rs:574-635` | 仅当配置独立 temp_bucket：主桶 404 后对 temp 桶重发 | rtt | +1 次往返/temp 对象 | G-EFFD-11 |
| 10 | `crates/kvs3-engine/src/get.rs:730-748` | breaker 记录、budget 结算 + notify_one、access 入队（control 锁）；归还连接 | lock | 约 0.3 µs |  |
| 11 | `crates/kvs3-engine/src/get.rs:1485-1529` | 任一对象非 OK 即停止补位（无重试，G-EFFD-05）；CompletionData 入队并唤醒 | lock | 每作业一次 |  |

### G-EFFD / GET-segment

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/get.rs:1136-1177` | 每键 kid String；同步 segmap RTT（失败则整作业 FAIL_TRANSIENT） | rtt | 每作业 1 次 kvcat 往返 | R4 OR-14 |
| 2 | `crates/kvs3-engine/src/get.rs:1179-1346,885-941` | 分组排序；间隔 ≤4 行的目标行合并为 span；每个 span 预留含间隙的预算并取 1 个 get_sem | scan | O(n log n) |  |
| 3 | `crates/kvs3-common/src/s3/http1.rs:1175-1180,1052-1060` | 间隙丢弃：8 KiB 栈缓冲逐次 read | syscall | 每跨 1 行 = 2,560 次 read + 20 MiB 无效下载 | G-EFFD-07 |
| 4 | `crates/kvs3-common/src/s3/http1.rs:1181,1017-1050` | 行体直接 read 入槽位 | kernel_copy | row_bytes/行 |  |
| 5 | `crates/kvs3-common/src/s3/http1.rs:1183` | 整行收完后 xxh3_64 二次遍历（非流式，不让出） | hash_pass | 冷读约 1.5–2.1 ms/20 MiB | G-EFFD-07 |
| 6 | `crates/kvs3-engine/src/get.rs:1024-1066` | 与 segmap 的 xxh3/MAC 比对、指标、breaker（整个 span 记 1 个样本）、budget 结算 | lock | 每行约 0.3 µs |  |

### G-EFFD / GET-prefetch-hit

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `python/kvs3/vllm_tier.py:392-423；crates/kvs3-engine/src/lib.rs:3586-3630` | 每个 HIT 键提交后续 W 个键的预取；登记 InFlight；每键 tokio::spawn | lock | 每键 1 个任务 |  |
| 2 | `crates/kvs3-engine/src/get.rs:234-247` | vec![0u8; row_bytes]；不经 budget/get_sem 的 HTTP GET 写入 scratch | alloc | 20 MiB 分配清零 + 20 MiB 内核拷贝/行 | R4 OR-15 |
| 3 | `crates/kvs3-engine/src/get.rs:411-437` | 取到 Ready：scratch → 槽位 memcpy；取到 InFlight 则照常再发一次 S3 GET | user_memcpy | 20 MiB/行，约 2–4 ms | G-EFFD-10 |

### G-EFFD / GET-RDMA

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/lib.rs:3744-3760；rdma.rs:251-384` | Engine.start 内同步 dlopen NIXL、建 agent、把整个槽区 register_mem | syscall | 一次性；480 GiB 的 pin 耗时未测 | G-EFFD-08 |
| 2 | `crates/kvs3-engine/src/get.rs:497-517；crates/kvs3-common/src/s3/http1.rs:1714-1720` | 每对象 3 个 NIXL 头（metadata clone 两次）并纳入 SigV4；发送请求头 | alloc | 约 6 次分配 |  |
| 3 | `crates/kvs3-common/src/s3/http1.rs:374-377,826-863` | 服务端 NIXL WRITE 直写槽位；空体响应到达后校验头并对整行 xxh3_64（冷内存，不让出） | hash_pass | 载荷不经客户端拷贝；哈希约 1.5–1.75 ms/20 MiB |  |
| 4 | `crates/kvs3-engine/src/get.rs:537-553,104-115,1516-1520` | decline → 普通 HTTP 重发；5 s 超时或 5xx → uncertain → 作业带 release_token | rtt | uncertain 时失败槽位隔离 65 s | G-EFFD-08 |

### G-EFFD / PUT-legacy

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `python/kvs3/vllm_tier.py:544-578；policies.py:177-261` | plan()：prefix_info、逐键循环、一次 packed presence FFI、L0–L5 | py_conversion | 约 1–2 µs/键 | L3 缺父整作业空计划（G-EFFD-06） |
| 2 | `crates/kvs3-engine/src/lib.rs:4107-4139,3512-3580` | submit_put_typed：每键 get_item 与 to_vec；budget/queue 锁；presence 写锁登记 pending | py_conversion | 约 0.2 µs/键 |  |
| 3 | `crates/kvs3-engine/src/lib.rs:3237-3262；put.rs:1222-1304` | 无排队读即出队并 spawn；整作业一次性 try_take_write_bytes（不足则整作业 FAIL_SKIPPED） | lock | 每作业数 µs |  |
| 4 | `crates/kvs3-engine/src/put.rs:1503-1519` | 同步 claim RTT（默认 sync，上限 1 s） | rtt | 每作业 1 次 kvcat 往返 |  |
| 5 | `crates/kvs3-engine/src/put.rs:795-834` | slot_slice 借用（零拷贝）、put_sem、xxh3_hex(body) 整行遍历 | hash_pass | 冷读约 1.5–1.75 ms/20 MiB |  |
| 6 | `crates/kvs3-engine/src/put.rs:841-857；crates/kvs3-common/src/s3/http1.rs:2045-2054` | 两层 BTreeMap 头、SigV4（UNSIGNED-PAYLOAD） | alloc | 约 60 次小分配 | R4 OR-47 |
| 7 | `crates/kvs3-common/src/s3/http1.rs:218-232,1225-1328` | write_all(body)：用户→内核拷贝整行；等待 200 取 ETag（503 最多重试 2 次） | kernel_copy | 20,971,520 B/对象 + 1 次往返 |  |
| 8 | `crates/kvs3-engine/src/put.rs:1620-1647；lib.rs:1240-1258,3031-3078` | presence 写锁、CompletionData、预算结算；publish 入队后异步批量发送 | lock | 作业路径外 1 次异步 RTT | EF-12 已修；R4 OR-06 |

### G-EFFD / PUT-segment

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `python/kvs3/vllm_tier.py:554-569,533-542` | 单键 store 进 _pending_stores（跨请求），满 segment_max_chunks 或 ≥50 ms 且有轮询时 flush | none | 最多延迟 50 ms + 一个调度步 | G-EFFD-06 |
| 2 | `crates/kvs3-engine/src/put.rs:322-385` | put_sem；Vec::with_capacity(row×k)；每行 xxh3_hex + extend_from_slice，同步不让出 | user_memcpy | 8×20 MiB：哈希约 12 ms + 拷贝与缺页约 16–30 ms | R4 OR-19 |
| 3 | `crates/kvs3-engine/src/put.rs:392-428,492-517` | S3 PUT 整段（第 3 次遍历）；成功后每行 ObjMeta{seg, seg_off} 异步 publish；失败则删除（≤1 s）后串行逐键回退 | kernel_copy | k×row_bytes | R4 OR-19 |

### G-EFFD / PUT-RDMA-multipart

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/put.rs:816-834,603-607` | 取 put_sem；xxh3_hex(body) 遍历；CreateMultipartUpload（HTTP） | rtt | 往返 #1 + 哈希约 1.5 ms |  |
| 2 | `crates/kvs3-engine/src/put.rs:655-659；crates/kvs3-common/src/s3/http1.rs:1885-1977` | UploadPart（空体 + NIXL 头），服务端 NIXL READ 槽位；校验 reply、bytes、ETag | rtt | 往返 #2；载荷不经客户端 CPU |  |
| 3 | `crates/kvs3-engine/src/put.rs:708-711,671-701` | CompleteMultipartUpload；decline → Abort + HTTP PUT 回退；uncertain → 持 put 许可 sleep 65 s 后 Abort | rtt | 往返 #3；uncertain 时每键 65 s | G-EFFD-08 |

### G-EFFC / kvcat.snapshot_build

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-kvcat/src/main.rs:246-297` | 后台循环：500 ms tick，或 snapshot_notify 后再等 500 ms 防抖；逐 ns 查缓存，未命中即 refresh | lock | 每 ns 2 次短锁 | 缓存只在 seq 完全相等时命中，持续写入下几乎每轮都重建（OR-07） |
| 2 | `crates/kvs3-kvcat/src/state.rs:1489-1499` | 每 ns 一把 tokio Mutex 做单飞，拿到后再查一次缓存 | lock | O(1) | 请求方与后台循环排同一把锁 |
| 3 | `crates/kvs3-kvcat/src/state.rs:1425-1476` | gather_present_keys：每批 4096 键在 namespaces 读锁内 to_vec()，批间 yield；seq 变化即返回 changed | alloc | N 次 malloc+memcpy(67 B)，约 104 B/键瞬时；10M 约 1.04 GB | 任何写入都会让已收集的批次作废（G-EFFC-01） |
| 4 | `crates/kvs3-kvcat/src/state.rs:1512 → crates/kvs3-common/src/fuse16.rs:57-150` | Fuse16::build：全键 xxh3，degree/xorfp/xorid 三个数组，items 32 B/键，peel 与回填；在 async worker 上同步执行 | hash_pass | 1M 约 0.15–0.3 s，10M 约 2–6 s（估）；失败区间内多两次尝试 | G-EFFC-05 |
| 5 | `crates/kvs3-kvcat/src/state.rs:1513-1519 → crates/kvs3-common/src/snapfmt.rs:68-98` | 逐个 u16 写入 Vec，再转成 Bytes | user_memcpy | 2 B×(3l+8)：1M 为 3.15 MB，10M 为 25.2 MB | 已无 base64 与 JSON |
| 6 | `crates/kvs3-kvcat/src/state.rs:1520-1526` | 构建后再比较 seq，不等则丢弃重来，最多 4 次 | scan | 浪费最多 4×W | 活锁点（G-EFFC-01） |
| 7 | `crates/kvs3-kvcat/src/state.rs:1532-1546` | 写入 snapshot_caches；取 namespaces 写锁移动 filter 句柄 | lock | O(1) | 最优 |

### G-EFFC / snapshot.serve_and_engine_apply

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-kvcat/src/api.rs:100-132` | 鉴权后调用 snapshot_binary；缓存命中时返回 Bytes | none | 0 拷贝 | 最优（仅当 seq 相等） |
| 2 | `crates/kvs3-kvcat/src/state.rs:1565-1571` | 未命中则在请求内构建，最多 4 次，失败返回 503 | scan | 最多 4×min(W, 1/λ) | 引擎侧超时 5 s |
| 3 | `crates/kvs3-engine/src/kvcat_client.rs:197-209；crates/kvs3-common/src/s3/http1.rs:1297-1320` | 引擎整体缓冲响应体（按 Content-Length 预分配，上限 64 MiB） | kernel_copy | 1×快照字节 |  |
| 4 | `crates/kvs3-common/src/snapfmt.rs（decode_snapshot_bytes）` | 响应体转成 Vec<u16> | user_memcpy | 1×快照字节 | 可原地转换省去这次拷贝 |
| 5 | `crates/kvs3-engine/src/lib.rs:904-916；crates/kvs3-engine/src/presence.rs:214-224` | into_filter 移动缓冲；presence 写锁内替换 filter 并 retain adds/removes/own_writes；control.seq 设为快照 seq | lock | O(adds+removes+own_writes) | 写锁期间调度线程的 lookup 被挡住 |
| 6 | `crates/kvs3-engine/src/lib.rs:1773-1821` | kvcat 失败时整份 GET S3 上的 snap-latest（两个键依次尝试）并解码 | rtt | 1–2 RTT 加整份下载 | 没有 seq 或 ETag 预检，陈旧也整份下载（G-EFFC-03） |

### G-EFFC / delta_poll

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/lib.rs:2516-2534` | 每秒一次：读 control.seq，GET /delta?since | rtt | 1 RTT/s/实例 |  |
| 2 | `crates/kvs3-kvcat/src/state.rs:1723-1733` | ensure_ns（读锁快路径），取 namespaces 读锁，判断 410 | lock | O(1) |  |
| 3 | `crates/kvs3-kvcat/src/state.rs:1735-1773` | partition_point 定位；合并进 HashMap（键与 ObjMeta 各 clone 一次）、排序、再 clone 输出 | alloc | 每个 add 约 2×7 个 String | 超过 delta_resync_max_keys（10 万）返回 410；OR-13 |
| 4 | `crates/kvs3-kvcat/src/state.rs:1777-1795` | 每次轮询遍历全部 claims，clone 并排序生成 tentative（since 等于 seq 时也做） | scan | O(C log C)/轮询，C 通常为在途 PUT 的键数 | 全量重发，不是增量；不看持有者存活（G-EFFC-09） |
| 5 | `crates/kvs3-kvcat/src/api.rs:150-152` | axum Json 序列化 | serialization | 约 450 B/add，约 70 B/remove |  |
| 6 | `crates/kvs3-engine/src/kvcat_client.rs:211-223` | 整体缓冲后 serde_json 解析成 String | serialization | 同上 |  |
| 7 | `crates/kvs3-engine/src/lib.rs:2503-2514、2540-2547` | presence 写锁内 apply_add/remove（kid 解析成 36 B 内联键，无堆分配），并重建整张 tentative 表；随后 control 锁内写 seq | lock | 约 0.2–0.3 µs/键；tentative 最多 16384 项 | 写锁期间调度线程的 lookup 被挡住 |
| 8 | `crates/kvs3-engine/src/lib.rs:2590-2598` | 内联 await maybe_compact_presence：每 600 s 拉一次整份快照，失败无退避 | rtt | 整份快照下载 | G-EFFC-03 |

### G-EFFC / heartbeat_shares

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/lib.rs:2602-2654` | 每秒一次：queue 锁内遍历排队的读作业，budget 锁两次，control 锁，读 weights_version 文件 | lock | O(排队读作业) 加 1 次文件读 |  |
| 2 | `crates/kvs3-kvcat/src/state.rs:2103-2126` | ensure_ns；write_bucket 锁；取 namespaces 写锁只为更新 last_active | lock | 每次心跳 1 次全局写锁 | 可改为原子时间戳（G-EFFC-06） |
| 3 | `crates/kvs3-kvcat/src/state.rs:2127-2189` | instances 写锁：retain、克隆活跃 id、5 个 Vec、read_demand_shares 与 weighted_max_min（100 轮二分×I），回写全部活跃实例的 grant | scan | O(I)/心跳，合计 O(I²)/s；I=100 约 3–5 ms/s | OR-48；份额按 ns 各自分满链路（G-EFFC-12） |
| 4 | `crates/kvs3-engine/src/lib.rs:2655-2666` | 引擎更新 budget 并 notify_budget | lock | O(1) | 心跳失败时回退到 link/fleet_size |

### G-EFFC / report

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/lib.rs:1156-1173` | GET 成功后 queue_access_raw：control 锁内 push 36 B 内联键 | lock | 每次 GET 1 次全局锁 | 上限 16384，溢出计数 |
| 2 | `crates/kvs3-engine/src/lib.rs:2835-2857` | 每秒一次：control 锁内取走缓冲并格式化全部 kid 字符串 | alloc | 最多 16384×约 0.1 µs，约 1.6 ms 持 control 锁 | 可先取走再在锁外格式化（G-EFFC-13） |
| 3 | `crates/kvs3-engine/src/kvcat_client.rs:315-329` | serde_json::to_vec 后 POST | serialization | 约 70 B/access；最坏约 2.0 MB | 距 axum 默认 2MB 请求体上限约 5%，未显式配置 |
| 4 | `crates/kvs3-kvcat/src/api.rs:218-228` | Json 提取成 Vec<String>，同步调用 state.report | serialization | 每键 1 个 String |  |
| 5 | `crates/kvs3-kvcat/src/state.rs:1909-1956` | namespaces 写锁：每个 access 键查 gc_retry、objs.get_mut、key.clone，叶子则 leaf_index 先删后插 | lock | 约 0.35–0.4 µs/键（开发者实测） | OR-13；舰队 GET 速率下总量很小 |
| 6 | `crates/kvs3-kvcat/src/state.rs:1957-1973` | absent/corrupt 进入复核队列，或在关闭复核时直接墓碑 | alloc | O(k) |  |
| 7 | `crates/kvs3-kvcat/src/state.rs:1977-1990` | frontier.entry(key.clone()).or_default()：无数量上限，TTL 6 h | alloc | 每项常驻约 410–460 B | G-EFFC-02、G-EFFC-06 |
| 8 | `crates/kvs3-kvcat/src/state.rs:1997-2022` | pending_verify 锁（上限 4096）；instances 写锁更新 applied_seq | lock | O(k) |  |

### G-EFFC / claim

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/put.rs:1501-1550` | sync 模式：上传前同步 claim 全部键，最多等 1000 ms；失败且不允许无 claim 写入时整作业 FAIL_SKIPPED | rtt | 每个 PUT 作业 1 RTT | kvcat 停顿超过 1 s 即丢写（G-EFFC-06） |
| 2 | `crates/kvs3-kvcat/src/state.rs:1830-1873` | namespaces 写锁：逐键查 objs，查或插 claims（key.clone 加 owner.to_string），结果为 Vec<String> | lock | 约 2–3 次分配/键 |  |

### G-EFFC / publish

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/lib.rs:1240-1258` | 入队：control 锁内线性合并 | scan | O(k×Q)，Q 最多 4096 | OR-06 |
| 2 | `crates/kvs3-engine/src/lib.rs:3031-3078、2907-2917` | 200 ms tick 或 notify；publish_mu；control 锁内去重（O(Q²)）并选批（最多 500 个或 1 MiB） | scan | Q=4096 时约 840 万次比较 | OR-06；同时挡住调度线程的 read_ready（G-EFFC-13） |
| 3 | `crates/kvs3-engine/src/kvcat_client.rs:277-291；crates/kvs3-engine/src/lib.rs:2932-2938` | JSON POST，超时 2000 ms；失败回队并按 0.5–30 s 退避 | rtt | 约 450 B/对象 | 有界队列加退避，设计合理 |
| 4 | `crates/kvs3-kvcat/src/state.rs:1875-1902、807-935` | namespaces 写锁：逐对象克隆旧值、构造新 Obj（4 个 String）、再克隆一份插入，维护 present_keys/leaf_index/child_count/seg_refs，add_obj_meta（再 7 个 String）后 append_delta | alloc | 约 20 次小分配加 3–5 次索引操作/对象 | 每个对象一条 delta，seq 加 1 |
| 5 | `crates/kvs3-kvcat/src/state.rs:1898-1900` | snapshot_notify.notify_waiters() | none | O(1) |  |

### G-EFFC / segmap

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/get.rs:1136-1177` | 每个 segment GET 作业在本地检查之前同步调用；失败则整作业 FAIL_TRANSIENT | rtt | 每个作业 1 RTT | OR-14 |
| 2 | `crates/kvs3-kvcat/src/state.rs:1807-1828` | 读锁内逐键查 objs 并克隆 5 个字段 | alloc | 约 5 次分配/键 |  |

### G-EFFC / wal_append

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-kvcat/src/main.rs:298-341` | 每 30 s 一次增量；到 300 s 改走全量 | none |  | RPO 约 30 s；publish 的应答不等待落盘 |
| 2 | `crates/kvs3-kvcat/src/snapshot.rs:461-473` | 持 persist_lock 逐 ns 处理 | lock |  |  |
| 3 | `crates/kvs3-kvcat/src/snapshot.rs:496-577` | namespaces 读锁内遍历保留的日志统计 ops/bytes，并克隆新增的 delta | alloc | O(日志条数，不超过 capacity) | 阈值只看内存日志窗口（G-EFFC-04） |
| 4 | `crates/kvs3-kvcat/src/snapshot.rs:604-609` | PersistedWal 序列化为 JSON 再 zstd-3（内存内） | serialization | 约 450 B/add |  |
| 5 | `crates/kvs3-kvcat/src/snapshot.rs:610-627` | PUT wal/{state_id}-{first}-{last}.zst，超时 10 s | rtt | 每 ns 每 30 s 一次 PUT | 分段追加，写放大为 O(增量) |

### G-EFFC / full_persist

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-kvcat/src/main.rs:326-332` | 每 300 s 执行 persist_all，persist_lock 贯穿全部 ns | lock |  |  |
| 2 | `crates/kvs3-kvcat/src/snapshot.rs:249-286` | persist_snapshot：需要当前 seq 的快照，成功后 PUT snap-latest | rtt |  | 写入期构建失败，snap-latest 不更新（G-EFFC-01） |
| 3 | `crates/kvs3-kvcat/src/snapshot.rs:369-376` | namespaces 读锁内 from_ns 深拷贝 objs、child_count、claims、frontier、log | alloc | 约 0.5–0.65 µs/对象，瞬时约 590–780 B/对象 | OR-08 |
| 4 | `crates/kvs3-kvcat/src/snapshot.rs:147-151、379` | serde_json::to_writer 直接进 zstd-3 编码器，得到压缩后的 Vec | serialization | JSON 427–582 B/对象，压缩后 136–196 B/对象 | 每 300 s 全量重写 |
| 5 | `crates/kvs3-kvcat/src/snapshot.rs:380-388` | 整体 PUT，超时 10 s | rtt | 1M 对象约 136–196 MB | 写出不设上限，读回有 64 MiB 上限（G-EFFC-02） |
| 6 | `crates/kvs3-kvcat/src/snapshot.rs:299-357、397` | LIST wal/ 后 DeleteObjects 清理旧段 | rtt | 1–2 RTT |  |

### G-EFFC / startup_load_replay

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-kvcat/src/main.rs:109-127` | 在 bind 之前加载；失败重试 12 次后 exit(2) | none |  | 端口未监听 |
| 2 | `crates/kvs3-kvcat/src/snapshot.rs:1058-1064` | LIST kvcat-meta/{bucket}/ 找出 ns | rtt | 每 1000 个 meta 对象 1 RTT |  |
| 3 | `crates/kvs3-kvcat/src/snapshot.rs:1069-1078；crates/kvs3-common/src/s3/http1.rs:1300` | 整对象缓冲 GET state-latest，上限 64 MiB | kernel_copy | 压缩体 1 份 | G-EFFC-02 |
| 4 | `crates/kvs3-kvcat/src/snapshot.rs:1107` | zstd decode_all 得到完整原始 JSON | user_memcpy | 427–582 B/对象 |  |
| 5 | `crates/kvs3-kvcat/src/snapshot.rs:1116` | serde_json::from_slice 物化 NsState | serialization | 约 7 次堆分配/对象 |  |
| 6 | `crates/kvs3-kvcat/src/snapshot.rs:1126-1128；crates/kvs3-kvcat/src/state.rs:403-461` | rebuild_indexes：按乱序逐键 clone 后插入 BTreeSet，重建 child_count 与叶子索引 | scan | O(N log N)，估 2–4.5 µs/对象 |  |
| 7 | `crates/kvs3-kvcat/src/snapshot.rs:1133-1142、717-896、180-225` | LIST wal/；逐段 GET、解码、重放；每段末尾再做一次 rebuild_indexes | scan | 段数×O(N log N)，默认最多 9 段 | G-EFFC-04 |
| 8 | `crates/kvs3-kvcat/src/main.rs:130-174` | load_epoch；foreign_partition_buckets 对 kvcat-meta/ 全量 LIST | rtt | 数次 RTT |  |
| 9 | `crates/kvs3-kvcat/src/main.rs:415-428` | bind；后台启动 reconcile（discover=true） | rtt | 全桶 LIST 两遍 | G-EFFC-11 |

### G-EFFC / gc_eviction

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-kvcat/src/main.rs:185-222` | tick：空闲 5 s；有 backlog、purge 或错误时 500 ms | none |  |  |
| 2 | `crates/kvs3-kvcat/src/gc.rs:380-393` | 读锁内汇总各 ns 的计数器 | none | O(M) | 最优（增量计数） |
| 3 | `crates/kvs3-kvcat/src/gc.rs:394-402；crates/kvs3-kvcat/src/dwpd.rs:261-283` | usage：逐卷 statvfs，或 accounted 模式按目录字节 | syscall | 每 tick 20 次 statvfs | segment 下 accounted 口径偏低（G-EFFC-08） |
| 4 | `crates/kvs3-kvcat/src/gc.rs:434-443` | 写锁内设置各 ns 的 write_enabled | lock | O(M) |  |
| 5 | `crates/kvs3-kvcat/src/gc.rs:462-493` | temp TTL：写锁内从 temp_index 弹出过期项 | lock | 每 tick 最多 2000 个 | 有索引，无全表扫描 |
| 6 | `crates/kvs3-kvcat/src/gc.rs:495-537` | 淘汰：整段循环持写锁；每个受害者扫描全部 ns 取最小叶子并克隆元组，再 apply_tombstone | scan | O(M + log N)/个，每 tick 最多 2000 个 | OR-16；segment 下 freed 被高估（G-EFFC-08） |
| 7 | `crates/kvs3-kvcat/src/gc.rs:542-548` | 每个 ns 追加一条合并 delta | alloc | 每 ns 每 tick 1 条 | 最优 |
| 8 | `crates/kvs3-kvcat/src/gc.rs:557-566` | 写锁内对 claims 与 frontier 全表 retain | scan | O(C+F)/tick；F=108 万估 10–30 ms，1080 万估 0.1–0.3 s | G-EFFC-06 |

### G-EFFC / gc_purge

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-kvcat/src/gc.rs:574-616` | 读锁内遍历全部到期索引统计 backlog | scan | O(backlog)/tick | OR-16 |
| 2 | `crates/kvs3-kvcat/src/gc.rs:617-732` | 写锁内弹出最多 2000 个到期墓碑（含到期的重试项） | lock | O(log N)/个 | 被隔离的键不在任何索引里，永远弹不出来（G-EFFC-07） |
| 3 | `crates/kvs3-kvcat/src/gc.rs:746-782` | 读锁内解析删除目标；段仍被引用时只清元数据 | alloc | 每键 2 个 String |  |
| 4 | `crates/kvs3-kvcat/src/gc.rs:785-820` | immediate_purge：清元数据并把字节推入 trash_pending | lock | O(k) | 字节并未释放（G-EFFC-08） |
| 5 | `crates/kvs3-kvcat/src/gc.rs:858-871` | DeleteObjects：500 键/批、4 并发，超时 10 s；tick 等全部批次返回 | rtt | 开发者实测饱和约 237 obj/s，单批约 8.4 s | 距超时只有 16% 余量（G-EFFC-07） |
| 6 | `crates/kvs3-kvcat/src/gc.rs:872-1004` | 逐批在写锁内应用结果；失败记退避，10 次后隔离 | lock | O(批大小) | OR-21 的版本复核缺失也在这里 |
| 7 | `crates/kvs3-kvcat/src/gc.rs:284-361、1010` | reclaim_namespaces | lock | O(I+M)/tick |  |

### G-EFFC / reconcile

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-kvcat/src/main.rs:389-410、422-428` | 每小时一轮；启动后一轮（discover=true） | none |  |  |
| 2 | `crates/kvs3-kvcat/src/reconcile.rs:400-460` | discover：对 kv/ 与 seg/ 全量 LIST（无 delimiter），线性 contains 去重 | rtt | N/1000 次 LIST | G-EFFC-11 |
| 3 | `crates/kvs3-kvcat/src/reconcile.rs:106-135` | 每 ns 逐页 LIST；每页一次读锁；每条目十六进制解码、再编码、format 后查表 | rtt | N/1000 次 LIST，约 3 次分配/条 | G-EFFC-11 |
| 4 | `crates/kvs3-kvcat/src/reconcile.rs:136-164` | 对未知键 HEAD，并发 8 | rtt | 每个未知键 1 RTT |  |
| 5 | `crates/kvs3-kvcat/src/reconcile.rs:187-208` | 写锁内收编，或写入孤儿墓碑 | lock | O(页) |  |
| 6 | `crates/kvs3-kvcat/src/reconcile.rs:217-261` | 无效对象分批 DeleteObjects | rtt | 每 1000 个 1 RTT |  |
| 7 | `crates/kvs3-kvcat/src/reconcile.rs:280-394` | sweep_segments：每页 LIST 之后在读锁内 O(N) 重建 referenced 集合 | scan | O(N)/页 | OR-09 |

### G-EFFC / verify_queue

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/lib.rs:1208-1238` | 引擎 mark_absent 后进入 absent/corrupt 缓冲（各上限 4096），随 report 上报 | lock | 每键 2 个 String |  |
| 2 | `crates/kvs3-kvcat/src/state.rs:1997-2017` | 进入 pending_verify：上限 4096，按 (ns, key) 去重，满则丢弃并计数 | lock | O(k) |  |
| 3 | `crates/kvs3-kvcat/src/main.rs:224-245；crates/kvs3-kvcat/src/gc.rs:181-186` | 每秒取 64 项（HashMap 顺序），并发 4 | none | 最多 64 项/s | 非 FIFO，无按实例配额（R2-07 残留） |
| 4 | `crates/kvs3-kvcat/src/gc.rs:203-213` | 逐项取读锁读出期望的 len 与 xxh3 | lock | 每项 1 次读锁 |  |
| 5 | `crates/kvs3-kvcat/src/gc.rs:115-168` | HEAD（5 s 超时）比较 content-length 与 kv-xxh3，不一致才整对象 GET 并算 xxh3 | rtt | 1 RTT；偶发 16–20 MiB 的 GET | segment chunk 用 legacy key（OR-20） |
| 6 | `crates/kvs3-kvcat/src/gc.rs:230-246` | 确认项逐个取写锁墓碑 | lock | 每项 1 条 delta |  |

### G-EFFC / namespace_lifecycle

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-kvcat/src/state.rs:1363-1377` | ensure_ns：读锁快路径；任何带 ns 的请求都会创建条目 | lock | O(1) | OR-02 |
| 2 | `crates/kvs3-kvcat/src/state.rs:2036-2101` | register：写锁内比较 descriptor | lock | O(1) | bucket 校验为死代码（OR-12） |
| 3 | `crates/kvs3-kvcat/src/state.rs:2463-2475` | retire：写锁内克隆全部 present_keys 并批量墓碑，产生单条 delta | scan | O(N) | OR-13 |
| 4 | `crates/kvs3-kvcat/src/gc.rs:284-361` | reclaim：objs、claims、frontier 皆空且空闲至少 3600 s、无活跃实例时，删除 snap/state 后移除 | rtt | 每个 ns 1 RTT | frontier 的 6 h TTL 推迟回收；WAL 残留（OR-43） |

### G-EFFC / engine_control_loops

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/lib.rs:3095-3133` | timer 每秒一次：expire_queued 重建队列；presence 写锁内 prune_delta 与 prune_expired 全表 retain | scan | O(adds+removes+absent+cooldown+tentative)/s | 压实失败时无界增长（G-EFFC-03）；队列重建见 OR-48 |
| 2 | `python/kvs3/vllm_tier.py:328 → crates/kvs3-engine/src/lib.rs:1288-1301` | 调度线程每键调用 read_ready()：control 锁加读熔断锁，持 GIL | lock | 每键 2 次全局锁 | 与 publish 去重、report 格式化共用 control 锁（G-EFFC-13） |
| 3 | `python/kvs3/vllm_tier.py:368-373 → crates/kvs3-engine/src/presence.rs:520-526` | tentative 键返回 RETRY，vLLM 推迟整个请求 | lock | 最长等到 claim TTL（60 s） | G-EFFC-09 |
| 4 | `crates/kvs3-engine/src/lib.rs:148-157、2880-2896` | 各控制队列有界：publish 4096、release 4096、access 16384、absent/corrupt/frontier 各 4096，溢出计数 | none | O(1) | 最优：内存有界，失败回队不放大 |

### G-CODE / LOOKUP（调度线程，持 GIL 与管理器锁）

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `python/kvs3/vllm_tier.py:352` | present_flags 批量查询（每请求一次） | lock | 1 次 FFI + presence 读锁 | 正常 |
| 2 | `python/kvs3/vllm_tier.py:370` | 未命中键再调用 lookup_probe 判断 tentative；为真则返回 RETRY | lock | 每个未命中键 1 次 FFI；RETRY 使请求整体推迟到下一步 | G-CODE-03：等待无上界（≤60 s） |

### G-CODE / STORE 准入（调度线程）

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `python/kvs3/policies.py:200` | frontier_count(frontier_key)>=2 判定 second_hit | lock | 1 次 FFI + control 锁 | G-CODE-01：表满后恒为 0 |
| 2 | `python/kvs3/vllm_tier.py:554` | 单 chunk 作业进入 Python 合并缓冲，等待下一次 get_finished_jobs | none | 多等约 1 个引擎步 | G-CODE-09 |

### G-CODE / PUT segment（tokio）

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/put.rs:366` | 对槽位行计算 xxh3 | hash_pass | 每行 1 次整行哈希 |  |
| 2 | `crates/kvs3-engine/src/put.rs:384` | 把行拷入段缓冲 | user_memcpy | 每行 row_bytes（R4 OR-19 已列） |  |
| 3 | `crates/kvs3-engine/src/put.rs:1665` | 整个作业结束后才 enqueue_publishes | rtt | 作业内所有键在此之前都是 tentative | G-CODE-03 |

### G-CODE / GET segment（tokio）

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/get.rs:1160` | 每个作业先同步调用 kvcat segmap | rtt | 1 RTT/作业，超时上限为作业 deadline（R4 OR-14 已列） |  |
| 2 | `crates/kvs3-common/src/s3/http1.rs:1183` | 整行收完后再做一遍 xxh3_64(row.dst) | hash_pass | 每行多一遍 DRAM 读（legacy 路径为接收中流式哈希） | 非流式；量级需实测 |

### G-CODE / GET legacy temp 对象（配置 temp_bucket 时）

| 步 | 位置 | 操作 | 成本类别 | 每次成本 | 备注 |
|---:|---|---|---|---|---|
| 1 | `crates/kvs3-engine/src/get.rs:577` | 主桶 404 NoSuchKey 后再读临时桶 | rtt | 每个 temp 对象多 1 次 404 往返 |  |

