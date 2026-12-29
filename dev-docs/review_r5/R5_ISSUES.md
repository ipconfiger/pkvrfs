# R5 规范问题清单

本清单由 R4 复核台账合并去重得到：R4 的 50 条（OR）、R4 之外已确认的 113 条（G-/V-/A-）与前两轮未修复的 44 条，共 207 个成员编号，每个恰好归入一条规范问题。它是各份改进计划及其覆盖检查的权威输入；逐条证据见 `R4_VERIFICATION_LEDGER.md`。

- 代码基线：pkvrfs `7cf9893e36`；外部对照为 vLLM 0.35.0（main 取 2026-12-25 快照）与 RustFS 1.1.0 源码。
- 数量：102 条。按级别：critical 0、high 23、medium 56、low 23。按领域：DP 24、CP 15、EN 22、CS 16、AV 14、SE 11。
- 口径：“默认部署”指仓库模板与默认值（单对象 legacy 读写、`segment_max_chunks=0`、`rdma.mode=http`、auto/session 映射为 temp 且 TTL 300 s）。未注明“实测”的数值为静态推导或估算。“待实测”中的标准，项目已有目标的沿用，其余为建议值。`path:line` 相对仓库根。
- 领域：DP 数据面性能；CP 控制面性能与规模；EN 工程成熟度；CS 正确性与数据安全；AV 可用性与架构；SE 安全与多租户。

| 编号 | 级别 | 领域 | 标题 | 成员数 |
|---|---|---|---|---|
| RC-01 | high | DP | 读准入按 link/N_active 估算可用带宽：大行模型在多实例下冷读基本不被准入 | 3 |
| RC-02 | high | DP | 引擎 frontier_counts 满 4096 条后拒收新键：默认 second_hit 准入对新前缀永久失效 | 2 |
| RC-03 | high | DP | tentative 键返回 RETRY 没有等待上界、不比较重算成本，且每键清空整份 present_batch | 5 |
| RC-04 | high | DP | 每个 GET 作业只有一个 tokio 任务：全部对象的内核拷贝与 xxh3 串行在一个核上 | 3 |
| RC-05 | medium | DP | second_hit 的计数回执走 1 Hz report，常晚于首个 store 作业，整条请求随后被 L3 放弃 | 2 |
| RC-06 | medium | DP | 写预算按整作业全有或全无，叠加 L3 前缀闭包：一次 skip 后该请求后续 store 全部落空 | 3 |
| RC-07 | medium | DP | 读调度没有作业级排序与可行性判断：并发长加载被过度准入并在截止期集体截断 | 3 |
| RC-08 | medium | DP | 准入系数 γ=1.2 大于截止期系数 β=1.0：自己预测会超期的加载被准入后截断，反馈落在死区 | 2 |
| RC-09 | medium | DP | 读熔断以固定 p99>2 s 判故障：链路饱和时的正常排队即可触发，读写同停 30 s | 1 |
| RC-10 | medium | DP | 写取消与作业过期计入写熔断，且 PUT 作业使用与大小无关的固定 20 s 截止期 | 2 |
| RC-11 | medium | DP | GET 没有对象级重试：首个瞬时失败即截断整个作业的后续前缀 | 1 |
| RC-12 | medium | DP | 调度线程每个 lookup 键都取引擎全局 control 锁，后台在同一把锁内做 O(Q²) 去重与 O(n) 格式化 | 3 |
| RC-13 | medium | DP | segment 读路径收完整行后才哈希、跨 4 行间隙合并并用 8 KiB 缓冲丢弃、整个 span 共用 5 s 超时 | 3 |
| RC-14 | medium | DP | segment GET 每个作业先同步调用 kvcat `/segmap`：多一次往返，并使冷读硬依赖单点 kvcat | 1 |
| RC-15 | medium | DP | segment PUT 在持许可的同步循环里整组 memcpy 加哈希，失败后先等删除再串行逐键回退 | 1 |
| RC-16 | medium | DP | Python 层 store 合并缓冲与 vLLM 的作业、背压、前缀语义不匹配 | 1 |
| RC-17 | medium | DP | RDMA 数据路径未经真实硬件验证，且带有同步全区注册、整作业隔离 65 s、占许可等待等结构性代价 | 1 |
| RC-18 | low | DP | 调度线程上的 Python/FFI 固定开销：每键标签构造、全量计数与每步重建约 77 项指标 | 4 |
| RC-19 | low | DP | 交付构建仍是 SSE2 版 xxh3 与 glibc malloc：镜像与 CI 的 wheel 都不带 target-cpu | 2 |
| RC-20 | low | DP | GET/PUT 每对象的锁 fan-out 与小分配：微秒级常数项 | 2 |
| RC-21 | low | DP | scratch 预取（prefetch_window）在 vLLM 0.35.0 时序下几乎不命中，反而重复下载、绕过预算并持全局锁拷贝 | 5 |
| RC-22 | low | DP | 配置 temp_bucket 后 GET 恒先打主桶：temp 类对象每次读取多一次必然 404 的往返 | 1 |
| RC-23 | low | DP | Range 被忽略（返回 200）时每个 span 都读完整个 segment 对象 | 1 |
| RC-24 | low | DP | 预取连接器的探测键写死 tokens_per_hash=32，block_size=16 等配置下探测恒不命中 | 2 |
| RC-25 | high | CP | state-latest 单片整表持久化：越过 64 MiB 后 kvcat 无法重启，默认部署由无上限的 frontier 表触发 | 4 |
| RC-26 | high | CP | 快照只有在构建全程无写入时才能提交：大目录持续写入下空转重建、`/snapshot` 返回 503、410 循环复现 | 5 |
| RC-27 | medium | CP | kvcat 全部 namespace 共用一把 std RwLock 且锁内做 O(N) 工作，与引擎 1 s claim 超时耦合成丢写 | 3 |
| RC-28 | medium | CP | kvcat 冷启动在 bind 之前串行完成，且每重放一个 WAL 段就全量重建一次索引 | 3 |
| RC-29 | medium | CP | 引擎快照重载与 presence 压实没有退避且内联在 delta 循环，失败时每秒重试并整份下载陈旧快照 | 1 |
| RC-30 | medium | CP | GC 删除失败 10 次后永久搁置：不再重试、键不可重写、字节仍计入待回收 | 1 |
| RC-31 | medium | CP | segment 没有段级活性核算与压实：GC 按 chunk 记“已释放”，部分死亡的段不还空间 | 3 |
| RC-32 | medium | CP | retire 在全局写锁内逐键处理整个 namespace，report 与 delta 有锁内冗余克隆 | 1 |
| RC-33 | medium | CP | 目录内存表示以十六进制字符串为主且多处重复：约 0.7–0.9 KB/对象 | 1 |
| RC-34 | medium | CP | Fuse16 实为 xor 过滤器却按 1.15 倍加 2 的幂定容：约一成规模区间先失败两次再翻倍，大规模哈希位不足 | 1 |
| RC-35 | medium | CP | reconcile `sweep_segments` 每个 LIST 页与每批孤儿都在全局读锁内重扫全部对象 | 1 |
| RC-36 | low | CP | 命名空间回收与隐式创建不成体系：读路径建 ns、回收无条件移除、逐键删除错误被当作成功 | 4 |
| RC-37 | low | CP | GC 每个 tick 全量遍历到期积压以更新 gauge，淘汰时逐条扫描全部 namespace | 1 |
| RC-38 | low | CP | reconcile 每小时对每个 namespace 顺序全量 LIST，启动时再全桶 LIST 一遍 | 1 |
| RC-39 | low | CP | dispatcher 每轮重建排队读列表，heartbeat 每次重算全体份额并取全局写锁 | 1 |
| RC-40 | high | EN | CI 从未变绿且不构成合并门禁：干净环境缺测试依赖与二进制，main 无分支保护 | 3 |
| RC-41 | high | EN | 随附最小权限 IAM 与代码实际访问的键不符：kvcat 全新部署起不来，写熔断打开后永不闭合 | 5 |
| RC-42 | high | EN | 与真实 vLLM 的契约从未被自动验证：契约测试断言 mock 自身，真实组件门禁启用后也无法通过 | 5 |
| RC-43 | medium | EN | 没有可信基准与性能回归门禁：现有数字主要测到 mock 自身，kvcat 规模测试不具代表性 | 4 |
| RC-44 | medium | EN | 真实引擎与真实 kvcat 之间没有 R3 特性的端到端测试，行大小只有 8–64 字节，RDMA FFI 从未执行 | 1 |
| RC-45 | medium | EN | mocks3 与 RustFS 1.1.0 语义不一致且不执行 IAM，“权限矩阵”与夹具都是自证 | 4 |
| RC-46 | medium | EN | 没有模糊测试、sanitizer、并发模型检查、混沌与 soak，CI 没有定时触发 | 1 |
| RC-47 | medium | EN | kvcat 指标与健康检查不足以值守：伪直方图 1024 样本后失效，无路由级指标，healthz 恒 ok | 2 |
| RC-48 | medium | EN | 引擎与调度线程的关键信号不可见：method_seconds 从不观测，21 个引擎指标在真实 vLLM 下被丢弃 | 1 |
| RC-49 | medium | EN | 告警规则、看板与 SLO 记录规则全部缺失，且部分计划中的 SLO 用现有指标无法计算 | 1 |
| RC-50 | medium | EN | 日志是无级别、无关联 ID 的 eprintln，错误路径逐对象不限流且经阻塞管道输出 | 1 |
| RC-51 | medium | EN | 交付的部署形态中 vLLM 进程无人监管：PID 1 是空转的 hold，无健康检查、无自动重启、日志每次启动清空 | 1 |
| RC-52 | medium | EN | Docker 构建链路不在任何门禁内，根 `.dockerignore` 对实际构建无效 | 1 |
| RC-53 | medium | EN | 工具链与构建工具未固定：CI 与镜像用不同编译器，wheel 构建不带 `--locked` | 1 |
| RC-54 | medium | EN | 发布产物无法溯源到源码：镜像内 `__build_id__` 必为 unknown，provenance 清单不能自证 | 2 |
| RC-55 | medium | EN | 发布合规与版本治理缺失，`--prebuilt` 可把旧提交的同版本 wheel 打进镜像 | 1 |
| RC-56 | medium | EN | 没有依赖漏洞与许可证扫描、更新机器人与 SBOM，锁文件已命中一条公开通告 | 1 |
| RC-57 | medium | EN | “100% 覆盖率”只统计 Python unit 加 FakeEngine，Rust 覆盖率从未测量 | 1 |
| RC-58 | medium | EN | 文档声称的真机与 benchmark 验证在仓库内没有任何可追溯证据 | 1 |
| RC-59 | low | EN | 配置没有跨语言单一 schema：未知字段吸收、枚举与 NaN 未校验、文档字段在 Python 层被拒 | 2 |
| RC-60 | low | EN | 文档与模板同代码漂移且无机器校验：WAL 命名、meta 布局、缺失脚本、回环监听 | 5 |
| RC-61 | low | EN | 超大单体文件、crate 级 dead_code 豁免与重复 helper | 1 |
| RC-62 | high | CS | model_fp 不绑定权重内容且占位值能通过运行时：同名原地换权重后静默复用旧权重的 KV | 3 |
| RC-63 | high | CS | 默认映射把 auto/session 写成 temp，kvcat 按写入时间 300 s 过期：默认部署的冷层只是 5 分钟缓存 | 5 |
| RC-64 | high | CS | 真实引擎的 Completion.failures 是 bytes，Python 只认 list/tuple：正常 skip 全部被报成层失败 | 3 |
| RC-65 | high | CS | fenced 用“发生过 drain”代表“权重已更换”：既会误放行旧权重，也会误关闭正常实例 | 3 |
| RC-66 | high | CS | register 不校验桶等跨进程配置：bucket 绑定校验是死代码，模板把多个模型桶指向同一 kvcat | 3 |
| RC-67 | high | CS | segment chunk 的 absent/corrupt 复核查的是 legacy 键：404 恒被当作确认，单个读实例即可批量删除健康段 | 3 |
| RC-68 | high | CS | segment 读能力绑在写开关与 HTTP 模式上：灰度、回滚或混用 RDMA 的实例会把健康行判为缺失 | 2 |
| RC-69 | high | CS | segment 不自描述，kvcat 状态是唯一索引：状态丢失或回退后健康段被当作孤儿批量删除 | 1 |
| RC-70 | medium | CS | temp 类删除宽限只有 5 s，低于设计自定的 60 s 下限，守护该不变量的指标从不递增 | 1 |
| RC-71 | medium | CS | corrupt 复核在头部与目录一致时不读对象体即驳回：真实损坏与换 MAC 密钥后的对象成为永久毒对象 | 2 |
| RC-72 | medium | CS | GC 与 verify 在发出删除或应用墓碑前不复核对象代际，与重新发布存在窄窗口竞态 | 1 |
| RC-73 | medium | CS | RDMA uncertain GET 的延迟释放令牌先到期、后登记时丢失，使 vLLM reset_cache 断言失败 | 2 |
| RC-74 | low | CS | drain_jobs 先 flush 合并写再以 cancel_queued 取消，缓冲中的行不会进入冷层 | 1 |
| RC-75 | low | CS | reconcile 把 HEAD 404 的对象记入待删列表，整轮结束后盲删，期间重写的对象会被删掉 | 1 |
| RC-76 | low | CS | NONE_HASH 指纹冲突无自愈与管理端重置，epoch 切换后停止核对；前缀链仍依赖 vLLM 私有字段 | 4 |
| RC-77 | low | CS | Engine::start/close 不是原子状态机：并发 start 会互相覆盖，close 不等待 RDMA 释放窗口 | 1 |
| RC-78 | high | AV | 单 kvcat 控制面没有 HA 与写者 fencing：误起第二实例即静默互相覆盖唯一的目录副本 | 1 |
| RC-79 | high | AV | 数据面没有端点级健康状态，截止期取消不计入熔断：存储黑洞时每个冷命中请求白等一个截止期 | 1 |
| RC-80 | high | AV | 约 100 实例目标的硬阻断：fleet_size>28 没有合法配置，写并发靠静态除法，控制环无抖动 | 2 |
| RC-81 | medium | AV | 启动时 WAL 读取失败被静默截断后照常上线，同一 state_id 下时间线分叉，且回退对引擎不可见 | 5 |
| RC-82 | medium | AV | 任何持锁 panic 都会让组件静默永久失效：全仓 std 锁加 unwrap，无 panic 边界与循环监督 | 3 |
| RC-83 | medium | AV | 模板下写量计量恒为 0、用量读取失败按 0 处理：写寿命与容量保护静默失效 | 3 |
| RC-84 | medium | AV | 容量水位、写预算与链路份额都按“独占整机”计算：多 kvcat 或多 namespace 时成倍超配，小模型的桶被清空 | 2 |
| RC-85 | medium | AV | state、WAL 与协议没有 schema 版本和降级护栏：回滚二进制会静默丢字段并写回 | 1 |
| RC-86 | medium | AV | 关键运维流程缺失：令牌轮换需全舰队重启，state 原地覆盖且无备份恢复，加载失败的 ns 无处置手册 | 1 |
| RC-87 | medium | AV | 实例级读写开关只存在内存且绑定易变 ID：被隔离的实例重启后以读写全开重新出现 | 1 |
| RC-88 | medium | AV | vLLM main 契约三处断裂：locality 枚举、ReqContext 位置接口、finished_at 时钟域 | 2 |
| RC-89 | medium | AV | 未评估 RustFS 1.1.0 已内置的 kv-cache 桶引擎，外置单点目录加 EC 对象桶的选型缺少决策依据 | 1 |
| RC-90 | low | AV | WAL 重放重置 temp t_store、墓碑 at_ms 与 LRU t_access，purge 与就地更新不进 WAL | 1 |
| RC-91 | low | AV | 多模型共用的旧 meta 桶首次升级时，每个 kvcat 都会载入所有模型的旧 namespace 并固化到自己的分区 | 1 |
| RC-92 | high | SE | 按模板与文档部署的 RustFS 落在公开默认 root 凭据上 | 1 |
| RC-93 | high | SE | kvcat 数据面 API 对请求体没有信任边界：持 data token 即可诱导 GC 删除任意 kv/ 对象、无界建 ns、污染记账 | 1 |
| RC-94 | high | SE | segment 读完全信任 kvcat 返回的放置信息，且空 mac 跳过校验：可把任意 key 的读取替换成其他数据 | 2 |
| RC-95 | medium | SE | 实例身份是自报字符串且共享一个 data token：重启即变、可重名、可冒充，能让全舰队读准入归零 | 3 |
| RC-96 | medium | SE | RustFS、kvcat 与运行镜像都以 root 运行，没有沙箱加固 | 1 |
| RC-97 | medium | SE | 三条链路全部明文 HTTP，对象存储抽象不可替换，`put_conditional` 默认静默退化为无条件写 | 1 |
| RC-98 | medium | SE | kv-mac 只经 64 位非密码学 xxh3 间接绑定正文，且输入直接拼接、没有域分隔 | 2 |
| RC-99 | medium | SE | 多租户能力只有库函数：没有可运行网关，tenant 解析后无人消费，文档字段名与代码不符 | 1 |
| RC-100 | low | SE | 签名 hint 没有重放去重，digest 未绑定请求，且每请求在调度线程读一次密钥文件 | 1 |
| RC-101 | low | SE | 凭据结构派生 Debug，生产镜像内置无鉴权管理接口的 mocks3 | 2 |
| RC-102 | low | SE | SigV4 解析按字节下标切 `&str`，非 ASCII 输入可 panic（可达面仅 mocks3） | 1 |

## DP 数据面性能

### RC-01 [high] 读准入按 link/N_active 估算可用带宽：大行模型在多实例下冷读基本不被准入
- 领域：DP
- 成员：G-EFFD-03, G-ARCH-04, EF-5
- 根因与现状：kvcat 只给上报了需求的实例分配读份额，空闲实例需求恒为 0、grant 为 0（`crates/kvs3-kvcat/src/shares.rs:91`），引擎回退为 `link/活跃实例数`（`crates/kvs3-engine/src/budget.rs:189`）。准入发生在读入队之前，`eta=(q+s_hit)/b_share+…` 用的正是这个回退值（`python/kvs3/policies.py:93`）；被拒则需求一直为 0，形成自举死锁，与链路是否空闲无关。按 70B 模板（20 MiB 行、γ=1.2、tp=8）c=0 的最小可准入长度为 N=2/4/8/16 → 7,808/97,856/298,048/699,520 token。活跃后份额又约等于自己最近的吞吐，同样看不到余量。默认与模板部署必现；dsv3 这类小行模型基本不受影响。
- 影响：模板规模（fleet_size=8）下 70B 级 ≤128K 的冷读几乎全部被拒，冷层只写不读；32B 在 N=8 的门槛约 22 万 token，8B 约 5.7–6.5 万（视 tp）。
- 修复方向：把“公平份额”与“可用带宽”分开：心跳返回 headroom（link 减去其他实例近期实际读速率，或假设本实例满需求时的 max-min 份额），准入取 `max(grant, headroom)`，并以本实例实测吞吐上限封顶（与 RC-04 联动）。`admitted=False` 设有效期；只有 kvcat 不可达时才用 `link/fleet_size`。`read_policy.mode=throughput` 仅作临时缓解；更正 `docs/architecture.md:17`。准入放宽会暴露 RC-07 与 RC-09，须一起设计。
- 待实测：8 实例中仅 1 个发起冷读时 16K/32K/128K 的准入率与 TTFT；标准：链路空闲时 ≥8K token 的 70B 冷读被准入，且 TTFT ≤ 直接重算的 1.1 倍。

### RC-02 [high] 引擎 frontier_counts 满 4096 条后拒收新键：默认 second_hit 准入对新前缀永久失效
- 领域：DP
- 成员：G-CODE-01, ST-1
- 根因与现状：`enqueue_frontier_count` 只在键已存在或表长小于 `FRONTIER_COUNTS_CAP=4096` 时写入（`crates/kvs3-engine/src/lib.rs:1272`），没有淘汰；全仓唯一清理点是 fenced 切换（`crates/kvs3-engine/src/lib.rs:2175`）。auto 类写准入要求 `frontier_count(key) >= 2`（`python/kvs3/policies.py:200`），表满后新键计数恒为 0，L2 一律拒绝，static 模式下直到进程重启都不恢复。这是第一轮 ST-1（无界增长）以硬上限整改时引入的。默认与模板配置（`admission=second_hit`，`python/kvs3/config.py:217`）必现；`frontier_counts_len` 不在 Python 指标定义表中，真实 vLLM 下看不到。
- 影响：每实例每秒 1/5/20 个带 MISS 的不同请求时约 68/13.7/3.4 分钟饱和，此后该实例对新前缀的冷层写入归零；叠加 RC-63，全舰队饱和约 5 分钟后 auto 类冷缓存清空。唯一信号是 `store_admission_total{level=L2,decision=drop}` 上升。
- 修复方向：改为有界 LRU 或带 TTL 的计数结构，满时淘汰最久未更新项而不是拒收新键，增加淘汰计数并导出表长。与 RC-05（回执竞态）和 RC-25（kvcat 侧 frontier 无上限）合并重新设计时，首选把准入判断移到 claim 请求、由 kvcat 原子计数，引擎不再保留全量表。补单测：写满 4096 后第 4097 个键的计数 2 必须可读到。
- 待实测：长跑 >10,000 个不同前缀，统计第二次出现的前缀写入率；标准：不随累计前缀数下降。

### RC-03 [high] tentative 键返回 RETRY 没有等待上界、不比较重算成本，且每键清空整份 present_batch
- 领域：DP
- 成员：A-EFFD-01, G-CODE-03, G-ARCH-03, V-EFF-2-A02, G-EFFC-09
- 根因与现状：键被其他实例 claim、尚未 publish 时，`lookup()` 直接返回 RETRY（`python/kvs3/vllm_tier.py:373`），不经过 `admit()`，也没有本地时限；vLLM 每步重试且无超时。claim 覆盖整个 PUT 作业，全部上传完才 publish，等待上界是作业剩余时长（≤20 s）或 claim TTL（≥60 s，`crates/kvs3-engine/src/put.rs:1224`）；kvcat 只按到期回收 claim，不看持有者心跳（`crates/kvs3-kvcat/src/gc.rs:560`）。返回前还执行 `st.present_batch = None`（`python/kvs3/vllm_tier.py:371`），连续 T 个 tentative 键使每步重建 T 次整前缀批次，复杂度 O(T·P)；publish 恰在两次 lookup 之间到达时，陈旧批次还会把已发布的键缓存为 MISS，等待白费。默认的 sync claim 即生效，没有开关可关闭。
- 影响：写入方崩溃时，其他实例上共享该前缀的请求最长 60 s 不能调度；正常时也常比重算慢（70B 重算 8K token 约 0.45 s，delta 轮询平均就要 0.5 s），发布后还可能被准入拒绝。T=128、P=1024–2048 时每个被延迟请求每步多占调度线程 22–44 ms，拖慢该实例的所有请求。
- 修复方向：仅当“预计剩余等待+加载 ETA < α·t_rec 且预计可准入”时返回 RETRY，否则按 MISS；每请求设绝对上限（min(0.5·t_rec, 200–500 ms)）并记录等待直方图。RETRY 不清空批次，只剔除该键、以 `lookup_probe` 为准。kvcat 在持有者心跳过期（约 5 s）后撤销其 claim，tentative 携带 owner、过滤请求方自己的 claim 并增量下发；按键或按段完成即 publish；delta 连续失败两个周期时清空本地提示。提供关闭开关。
- 待实测：两实例同前缀并 `kill -9` 写入方，测跟随者 TTFT 与调度步 p99；标准：TTFT ≤ 重算的 1.1 倍，2048 键含 384 个 tentative 键时 lookup 增量 ≤1 ms/步。

### RC-04 [high] 每个 GET 作业只有一个 tokio 任务：全部对象的内核拷贝与 xxh3 串行在一个核上
- 领域：DP
- 成员：G-EFFD-02, V-EFF-2-A01, EF-3
- 根因与现状：`run_get_job` 把窗口内最多 32 个对象 future 放进作业内的 `FuturesUnordered`（`crates/kvs3-engine/src/get.rs:1454`），整个作业由一次 `tokio::spawn` 承载（`crates/kvs3-engine/src/lib.rs:3313`），因此 socket 拷贝与流式 xxh3（`crates/kvs3-common/src/s3/http1.rs:973`）同一时刻只占一个核；segment 路径同样只压入作业内队列。第一轮 EF-3 去掉了锁步 join_all，CPU 串行的根因未变。默认 HTTP 模式必现；RDMA 没有内核拷贝，不受此限。现有基准每作业 1 个键，从未测到该上限。
- 影响：单作业吞吐上限估 3.2–7.5 GB/s（线速 11.5 GB/s 的 28%–65%，取决于内核拷贝速率）。1,024 行（21.5 GB）冷加载由 1.9 s 变为 2.9–6.7 s；准入 ETA 不知道该上限，取 3.4 GB/s 时 4K–64K token 的加载会被截止期截断；机群满载、每实例份额低于上限时不受影响。
- 修复方向：对象级（或 span 级）并行：每个 `fetch_one` 用 `JoinSet` 派发到 worker 池，作业任务只负责窗口、失败即停、截止期与汇总。取消用 AbortHandle，全部子任务 join 后才 `push_completion`，保证完成后不再写槽位；全局并发仍由 `get_sem` 与读预算约束。准入 ETA 取 `min(可用带宽, 实测单实例吞吐)`。
- 待实测：单作业 512×20 MiB 在 100GbE 上的吞吐与核数；标准：≥10 GB/s 且 kvs3-io 占用 ≤4 核，纳入 nightly 门禁。

### RC-05 [medium] second_hit 的计数回执走 1 Hz report，常晚于首个 store 作业，整条请求随后被 L3 放弃
- 领域：DP
- 成员：A-ARCH-01, A-EFFC-01
- 根因与现状：lookup 首次 MISS 时登记 frontier 键，要等下一次 1 Hz `report_loop` 往返（`crates/kvs3-engine/src/lib.rs:2823`、`crates/kvs3-engine/src/lib.rs:2872`）本地计数才可能 ≥2。首个 store 作业到达时回执未到，L2 丢弃该作业全部 chunk；此后即使回执到达，后续作业也因父块缺失在 L3 返回空计划（`python/kvs3/policies.py:249`），而 vLLM 不会再次提供这些 chunk。首个作业约在前两个引擎步之后到达（vLLM 0.35.0 把 GPU→CPU 拷贝推迟到下一步开始时提交）。默认配置（auto 类加 second_hit）即触发；请求排队超过 1 s 时不受影响。
- 影响：迟到概率 ≈ 1−min(1, 前两步时长/1 s)。按 70B 模板系数，每步 8192 token 时 4K/8K/≥16K 提示约 77%/53%/5%，每步 2048 token 时不论长度约 79%；第二次出现的前缀多半没有写入，计数又由每实例各自维护，跨实例共享被推迟；没有指标区分“未达两次”与“回执未到”。
- 修复方向：首选服务端准入：在 claim 请求中携带 frontier 键与 req 标识，kvcat 原子计数并直接返回是否准入，不增加往返。备选是随 delta 下发有界计数草图由引擎本地判断（无往返，但增加下发量并有 1 Hz 滞后）。过渡方案是 `note_frontier` 立即触发 report（合并窗口 ≤10 ms），或把首批 chunk 放入有界待定队列（≤1 s、≤N 行）等待回执。准入指标增加“回执未到”原因。与 RC-02、RC-25 的 frontier 改造合并设计。
- 待实测：两实例低负载依次发送 4K/8K/32K 提示，统计第二次请求的 L2/L3 丢弃比例；标准：第二次出现的写入率 ≥95%。

### RC-06 [medium] 写预算按整作业全有或全无，叠加 L3 前缀闭包：一次 skip 后该请求后续 store 全部落空
- 领域：DP
- 成员：G-EFFD-06, EF-6, R2-33
- 根因与现状：`run_put_job` 一次为整个作业申请令牌，不足则全部 FAIL_SKIPPED（`crates/kvs3-engine/src/put.rs:1282`、`crates/kvs3-engine/src/budget.rs:234`）；L3 遇缺父即返回空计划（`python/kvs3/policies.py:249`），vLLM 不重提交。前轮整改已把突发容量提到 4 GiB 加等量透支（约 409 个 20 MiB 行）并删除永久闭锁标志，但空洞仍会传导。busy 造成的空洞在对方发布后可自愈；预算不足、claim 超时、背压丢弃造成的不会。默认部署写入长提示时触发。
- 影响：70B 模板满桶时 128 行的作业只能通过 3 个（384 行，128K 请求的 18.8%）；第 4 个作业因余额只够 25 行被整体拒绝，其后 12 个作业全部落空。写完该前缀约需再积累 279 s 额度，并依赖后续同前缀请求接力。
- 修复方向：预算不足时按前缀截断到可负担的行数后照常提交；L3 只丢弃缺父键之后的部分；claim 超时、gate 抖动等瞬时原因在作业截止期内重试；Python 合并缓冲中的键并入 L3 可见集合（见 RC-16）。补真实引擎的跨作业测试。写入速率上限本身是设计约束，不改。
- 待实测：128K 请求在满桶与空桶下的落盘行数；标准：落盘行数 ≥ 可用额度折算行数的 95%，且始终是连续前缀。

### RC-07 [medium] 读调度没有作业级排序与可行性判断：并发长加载被过度准入并在截止期集体截断
- 领域：DP
- 成员：G-EFFD-04, EF-2, R2-18
- 根因与现状：读作业派发即 spawn，`active_reads` 只增减、不参与任何判断（`crates/kvs3-engine/src/lib.rs:3256`）；`remaining_bytes` 只在入队时赋值、从不递减（`crates/kvs3-engine/src/lib.rs:3505`），SRPT 只决定微秒级的 spawn 次序。实际服务顺序由 FIFO 的 `get_sem` 决定，近似处理器共享，与 `docs/architecture.md:12` 宣称的 SRPT 不符。准入的 q 只含在途字节（`python/kvs3/policies.py:84`，上限为活跃作业数×32 行与 Q_max 中的较小者），看不到活跃作业尚未发出的字节。触发需要单实例 ≥5 个并发长加载或链路饱和，修好 RC-01 后更易出现。
- 影响：1 s 内到达 6 个 128K 冷请求（各 42.95 GB）时全部放行，各得约 1.9 GB/s，到 14.75 s 截止期各完成约 66%，再重算尾部，TTFT 约 21.6 s，比不走冷层慢 46%。
- 修复方向：用全局对象级就绪队列替代每作业 32 个 future 抢 FIFO 信号量，优先级为剩余字节（随对象完成递减）加截止期松弛度。准入的 q 改为优先级排在该请求之前的全部未完成字节；派发与补位前做可行性检查，不可行则提前返回部分成功。引擎导出 outcome 供 γ 反馈使用（RC-08）。同步更正文档。
- 待实测：单实例并发 1/3/6 个 128K 冷加载的 TTFT 分布与截断率；标准：平均 TTFT 不高于直接重算，被准入作业截断率 <5%。

### RC-08 [medium] 准入系数 γ=1.2 大于截止期系数 β=1.0：自己预测会超期的加载被准入后截断，反馈落在死区
- 领域：DP
- 成员：A-EFFD-02, R2-22
- 根因与现状：准入条件是 `eta <= γ·t_rec`（`python/kvs3/policies.py:96`），截止期是 `β·t_rec`（`python/kvs3/policies.py:62`），模板取 γ=1.2、β=1（`deploy/vllm/llama31-70b.json:60`）。预测耗时落在 (1.0, 1.2]·t_rec 的加载按自身模型必然被截断；截断后 seconds/t_rec 约为 1.0 加很小余量，落在 γ 不调整的 (1.0, 1.1] 死区（`python/kvs3/policies.py:123`）。本应把比值抬到 10 的 truncated 标志在真实引擎下因 RC-64 永不置位，所以 γ 恒为 1.2。默认与模板部署即触发。
- 影响：该区间内的加载 TTFT 预测为直接重算的 1.18–1.23 倍（32K：2.56 s 对 2.16 s；128K：18.1 s 对 14.7 s），同时白占链路。N_active=4 时 70B 可准入的 97,856–131,072 token 全部落在该区间。
- 修复方向：配置解析时强制 γ ≤ β×(1−余量)，如 γ=0.8、β=1.0。截止期与准入使用同一估算口径（都含 t_fixed 与 H2D）。引擎导出 outcome 与完成比例，截断样本按完成比例外推真实耗时再反馈；去掉死区。若有意用 TTFT 换 GPU 时间，应单列配置并按该目标放宽截止期。
- 待实测：32K/128K 加载在 γ=0.8 与 1.2 下的截断率与 TTFT 比值；标准：被准入加载的 p95 TTFT ≤ 重算的 1.1 倍。

### RC-09 [medium] 读熔断以固定 p99>2 s 判故障：链路饱和时的正常排队即可触发，读写同停 30 s
- 领域：DP
- 成员：A-EFFD-03
- 根因与现状：读预算把在途字节上限定为 1 s 份额（`q_max = b_share`，`crates/kvs3-engine/src/budget.rs:154`）。按 Little 定律，单对象平均耗时约等于在途字节除以份额：20 MiB 行、链路饱和时 N=8/16/24–54 约 0.47/0.93/0.96–0.99 s。熔断器却用 10 s 窗口内整对象耗时的 p99 与固定 2 s 比较（`crates/kvs3-engine/src/breaker.rs:175`，`deploy/vllm/llama31-70b.json:55`），N≥16 时只剩约 2.1 倍余量；写入门控又要求读熔断闭合（`crates/kvs3-engine/src/lib.rs:1322`），读侧拥塞连带停写。N≥55 时窗口样本不足 100，p99 不参与判定。目前被 RC-01 的过严准入掩盖，dsv3 类小行模型现在就可能触发。
- 影响：打开后 30 s 内该实例冷读全部 MISS、排队读被清空、写入被跳过；拥塞持续时 N=16 约 3 s 即可再次积满样本，读层可能大部分时间关闭。
- 修复方向：熔断依据改为错误率加首字节时延，不用整对象传输时间；若保留时延判据，按在途字节与份额归一化（实际/预期耗时比）。读拥塞只收缩并发窗口，不触发熔断；写入门控只看写熔断器。与 RC-79 的端点级健康判定一并设计，混沌测试增加“仅饱和、无故障”场景。
- 待实测：16 实例压满链路且不注入故障，统计熔断打开次数与单对象耗时 p99/均值；标准：10 分钟内打开 0 次。

### RC-10 [medium] 写取消与作业过期计入写熔断，且 PUT 作业使用与大小无关的固定 20 s 截止期
- 领域：DP
- 成员：G-CODE-12, V-CODE-2-A4
- 根因与现状：PUT 截止期固定为提交时刻加 `put_timeout_ms`（`crates/kvs3-engine/src/lib.rs:3542`）；作业过期、drain 或 close 时，未开始的键逐键向写熔断 `record_error`（`crates/kvs3-engine/src/put.rs:787`、`crates/kvs3-engine/src/put.rs:1253`），GET 对同类取消不记样本（`crates/kvs3-engine/src/get.rs:304`）。阈值为 10 s 窗口 ≥20 样本且错误率 >5%（`crates/kvs3-engine/src/breaker.rs:167`），一次 drain 打断 2 个键加 18–37 个其他样本即可打开。模板允许 8 GiB 在途写、3 个并发 PUT，20 s 内写完需单实例持续约 430 MB/s，达不到时剩余键全部过期并记错。默认部署可触发。
- 影响：sleep/wake、reset_prefix_cache 或长提示写入后，该实例约 30 s 跳过全部冷层写入，并污染存储故障信号。模板 IAM 下写探针恒 403，误开后不会自行闭合（RC-41），30 s 变为直到进程重启。
- 修复方向：drain/close/未开始即过期不计入熔断样本，单独计数；截止期按字节数与当前写份额伸缩（如 `max(put_timeout, bytes/grant×k)`），或改为每对象截止期加作业级软上限；超出可完成量的部分在准入时截断、留给后续作业。与写探针修复同批落地。补测试：drain 在途多键作业后写熔断仍为 Closed。
- 待实测：真实负载下写熔断打开次数及当时取消与真实错误的占比；标准：仅由 drain 或过期引起的打开次数为 0。

### RC-11 [medium] GET 没有对象级重试：首个瞬时失败即截断整个作业的后续前缀
- 领域：DP
- 成员：G-EFFD-05
- 根因与现状：对 5xx/408/429、超时与 IO 错误，`fetch_one_inner` 直接返回 FAIL_TRANSIENT（`crates/kvs3-engine/src/get.rs:716`），作业收到首个非 OK 结果即停止补位（`crates/kvs3-engine/src/get.rs:1488`）；PUT 对 503 有两次退避重试（`crates/kvs3-engine/src/put.rs:989`），GET 没有。S3Store 只对传输类错误在多个 endpoint 间切换（`crates/kvs3-common/src/s3/http1.rs:1711`），所有模板只有一个 endpoint，不起作用。RustFS 1.1.0 的磁盘读许可等待上限 5 s 与模板 `get_timeout_ms=5000` 相同，许可饱和时客户端多半先超时而看不到 503。默认部署即如此。
- 影响：单对象瞬时失败率 p、作业 n 键时被截断概率为 1−(1−p)^n：n=2048 时 p=1e-5/1e-4/1e-3 对应 2.0%/18.5%/87.1%。被截断的作业平均丢掉后半段前缀，并给读熔断记 1 个错误；存储越忙 p 越高。
- 修复方向：对瞬时类错误做有上限的对象级重试：1–2 次、带抖动退避，受截止期松弛度与每作业重试预算约束，仍失败才置 failed。确定性错误（404/403/校验失败）不重试；重试计入独立指标，不重复计入熔断。多端点时优先换端点（与 RC-79 合并实施）。
- 待实测：真实 RustFS 上 p 的量级，并注入 0.01%/0.1% 的 503；标准：p=1e-4、n=2048 时作业截断率 <0.1%。

### RC-12 [medium] 调度线程每个 lookup 键都取引擎全局 control 锁，后台在同一把锁内做 O(Q²) 去重与 O(n) 格式化
- 领域：DP
- 成员：OR-06, V-EFF-2-A03, G-EFFC-13
- 根因与现状：`lookup()` 每键调用 `read_ready()`（`python/kvs3/vllm_tier.py:328`），持 GIL 依次取 `control` 与 `breaker` 互斥锁（`crates/kvs3-engine/src/lib.rs:1295`）。同一把 `control` 锁内，publish 入队与失败重排对最多 4096 条的队列逐条线性查找（`crates/kvs3-engine/src/lib.rs:231`），flush 前又做 O(Q²) 的 `dedupe_publish_queue`（`crates/kvs3-engine/src/lib.rs:2913`）——入队已保证 (ns,key) 唯一，该去重是纯冗余；report 循环也在锁内格式化最多 16,384 个键（`crates/kvs3-engine/src/lib.rs:2845`）。默认 sync claim 下 Q 为 10² 量级，单次亚毫秒；Q 到 4096 需要 claim 成功而 publish 持续失败约 683 s 以上，或开启 `allow_unclaimed_writes`。
- 影响：常态下每 2048 键约多 0.2–0.6 ms；极端积压时单次持锁约 35–150 ms（估算），调度线程连同 GIL 整段停顿，并按 0.5–30 s 退避重复出现。
- 修复方向：删除冗余去重（保留 `debug_assert`）；`pending_publishes` 改为带哈希索引的有序结构并移出 `ControlState`；report 先换出缓冲再在锁外格式化；fenced、开关与熔断开闭状态发布为原子量，s3 句柄与 mac_key 用 ArcSwap，`read_ready()` 只读原子量。立一条约束：PyO3 入口函数不得获取 control 锁。导出该锁的持有时间直方图。
- 待实测：Q=4096 时去重、500 条重排与并发 `read_ready()` 的最大阻塞；标准：control 锁持有 p99.9 <100 µs，`read_ready()` 最大阻塞 <50 µs。

### RC-13 [medium] segment 读路径收完整行后才哈希、跨 4 行间隙合并并用 8 KiB 缓冲丢弃、整个 span 共用 5 s 超时
- 领域：DP
- 成员：G-EFFD-07, V-EFF-2-A05, ZC-4
- 根因与现状：`perform_range` 在整行收完后才计算 xxh3（`crates/kvs3-common/src/s3/http1.rs:1183`），丢掉了 legacy GET 的流式校验（RDMA GET 同样如此，`crates/kvs3-common/src/s3/http1.rs:853`）。`segment_gap_max_rows` 默认 4（`crates/kvs3-engine/src/config.rs:31`），对 16–20 MiB 行意味着为少发一个请求而下载并丢弃最多 64–80 MiB，且经 8 KiB 栈缓冲逐次 read（`crates/kvs3-common/src/s3/http1.rs:1056`）。整个 span 共用单对象的 `get_timeout_ms`（`crates/kvs3-engine/src/get.rs:982`），超时后已收完的行一并作废，熔断样本也按整个 span 计时。前提是 `segment_max_chunks>=2` 且为 http 模式，默认关闭。
- 影响：每行多一次冷遍历约 0.6–2.1 ms；跨 4 行间隙多约 10,240 次 read；3 个请求的行交错时读放大约 2.3 倍。12 行 span 需 ≥48 MiB/s 才不超时（legacy 只需 ≥4 MiB/s），拥塞时失败粒度从 1 行变为 12 行。
- 修复方向：`read_into` 按 ≤1 MiB 分块并流式更新 `Xxh3`，与 `perform_into` 共用代码。间隙阈值改为字节，行 ≥4 MiB 时默认 0，需要跨越时拆成多个 Range 请求；丢弃缓冲 ≥256 KiB。span 超时按字节伸缩，熔断样本按行归一，已完整接收并校验通过的行单独上报成功；大 span 按 2–4 行切分并行。
- 待实测：启用 segment（8×20 MiB）后的单作业吞吐与 CPU/GiB，对比 legacy；标准：吞吐不低于 legacy 的 95%，间隙丢弃字节占比 <1%。

### RC-14 [medium] segment GET 每个作业先同步调用 kvcat `/segmap`：多一次往返，并使冷读硬依赖单点 kvcat
- 领域：DP
- 成员：OR-14
- 根因与现状：`run_get_job_segment` 在冷却、槽位等一切本地检查之前，为全部键格式化 kid 并 await `kvcat.segmap`（`crates/kvs3-engine/src/get.rs:1160`），等待上限是作业剩余截止期与 5,000 ms 中的较小者；失败则所有键置 FAIL_TRANSIENT 返回（`crates/kvs3-engine/src/get.rs:1175`），不进读熔断。kvcat 已在 delta 中下发 seg 信息，引擎应用时只保留 key 而丢弃位置（`crates/kvs3-engine/src/lib.rs:2505`）。kvcat 侧在全局读锁内逐键克隆（`crates/kvs3-kvcat/src/state.rs:1808`）。前提为启用 segment（默认关闭）；legacy 读不依赖 kvcat。
- 影响：每作业增加 0.2–1 ms（单行作业约 +11%–55%，32 行作业约 +0.3%–1.7%）；kvcat 宕机时全部 segment 冷读失败，主机黑洞时每作业白等至多 5 s。若计划默认启用 segment，应按 high 处理。
- 修复方向：引擎应用 delta 与自身 publish 时缓存 kid→{seg, off, len, xxh3, mac, durability}，快照附带紧凑位置表，GET 不再同步 RPC；只对本地缺失的键做 50–100 ms 短超时的批量 segmap。失败时未缓存的键返回瞬时失败且不上报 absent，不可降级为 legacy GET（segment chunk 没有 legacy 对象，404 会触发误墓碑，见 RC-67）。连续失败后短路并单独计数。
- 待实测：对 segmap 注入 0/50/200/1000 ms 延迟与拒绝连接；标准：稳态 ≥99% 的键在本地命中位置，kvcat 宕机时已缓存键的命中率不下降。

### RC-15 [medium] segment PUT 在持许可的同步循环里整组 memcpy 加哈希，失败后先等删除再串行逐键回退
- 领域：DP
- 成员：OR-19
- 根因与现状：`upload_segment_group` 取得 `put_sem` 许可后，在没有让出点的循环里对每行做 `xxh3_hex` 并 `extend_from_slice` 拼成整段 Vec（`crates/kvs3-engine/src/put.rs:350`、`crates/kvs3-engine/src/put.rs:384`），再用一次 PUT 发送；legacy 路径直接借用槽位切片，没有用户态拷贝。失败时先 await 最多 1 s 的 `delete_object_best_effort`（`crates/kvs3-engine/src/put.rs:516`），再由 `fallback_upload_members` 组内串行逐键上传并重算 xxh3（`crates/kvs3-engine/src/put.rs:206`）；401/403 还会先把整段重传一次。前提为启用 segment，默认关闭。
- 影响：8×20 MiB 一组约 60–90 ms 同步 CPU（缺页、清零、拷贝与 8 次整行哈希，估算）占住一个 tokio worker；最多 3 组并发时额外占用 480–768 MiB 内存；失败回退有秒级尾延迟。
- 修复方向：签名为 UNSIGNED-PAYLOAD，不需要预先哈希 body：给 HttpClient 增加多切片 body 接口，按行直接写各槽位切片，去掉拼装缓冲。行级 xxh3 改为 ≤1 MiB 分块流式计算并在行间让出。回退时删除转后台，成员复用已算好的 xxh3/mac 并按正常窗口并发；403 等确定性失败置标志停用 segment 并告警。
- 待实测：8×20 MiB 组 PUT 时的缺页与 memcpy 占比、同 worker 上 GET 任务的调度延迟；标准：单次 poll 阻塞 <2 ms，额外内存 <32 MiB。

### RC-16 [medium] Python 层 store 合并缓冲与 vLLM 的作业、背压、前缀语义不匹配
- 领域：DP
- 成员：G-CODE-09
- 根因与现状：`segment_max_chunks>=2` 时单 chunk 作业先进入 `_pending_stores`。(1) 50 ms 到期只在轮询时检查（`python/kvs3/vllm_tier.py:541`、`python/kvs3/vllm_tier.py:592`），vLLM 的 `has_pending_work` 又会短路，实际多等一个引擎步；(2) 合并作业的总耗时记到每个 part 自己的 1 行字节上（`python/kvs3/vllm_tier.py:657`）；(3) 一次失败扇出为 N 次连续失败；(4) L3 只查引擎的 present/pending，看不到缓冲中的父键（`python/kvs3/policies.py:246`），同一链相邻两步各产出 1 个 chunk 时后一作业必然整体丢弃且不再重试。前提为启用 segment，默认关闭。
- 影响：步长 0.3/0.5 s 时 EMA 样本为 0.03/0.05 s/MiB，后者达到模板高水位，存储并不慢却按比例丢弃写入；≥3 个 part 的合并作业失败（或因 RC-64 被误报）一次即触发 `failure_threshold=3`，约 6 s 写入全丢；受影响的 decode 链只存下第一个 chunk。
- 修复方向：把合并下沉到引擎：Python 立即 submit（pending_writes 随即可见，L3 正确），引擎用自身定时器在 5–10 ms 窗口内拼段，并为每个原始作业单独产出完成项（各自的字节与服务时间）；失败按段只上报一次，其余记 skipped。若保留 Python 缓冲，至少在 `submit_store` 入口检查到期并把缓冲键并入 L3 判断。该改造同时消除 RC-74。
- 待实测：真实 vLLM 0.35.0 下 1-key store 的时延与背压 EMA，对比合并开关；标准：EMA 不随合并倍增，连续 decode chunk 全部落盘。

### RC-17 [medium] RDMA 数据路径未经真实硬件验证，且带有同步全区注册、整作业隔离 65 s、占许可等待等结构性代价
- 领域：DP
- 成员：G-EFFD-08
- 根因与现状：客户端真实绑定 NIXL C API，但开发方自述只用模拟 transport 测过，deploy/ 没有任何 NIXL/UCX/memlock 配置。代码上：`Engine.start` 内把整个槽区同步注册为一个描述符（`crates/kvs3-engine/src/lib.rs:3748`）；RDMA GET 仍用 5 s 单对象超时（`crates/kvs3-engine/src/get.rs:524`），超时即判 uncertain，随后该作业全部失败键（含从未发出的键）共用一个延迟释放事件、隔离 65 s（`python/kvs3/vllm_tier.py:629`）；PUT uncertain 时持 `put_sem` 许可睡 65 s（`crates/kvs3-engine/src/put.rs:694`）；PUT 每行 3 次往返；与 segment 互斥。`rdma.mode` 默认 http，不触发。
- 影响：2,048 键作业在第 100 键 uncertain 即隔离 40.9 GB（480 GiB 主层的 7.9%），12 个这样的作业占满主层；3 个 uncertain 的 UploadPart 使该实例全部 PUT 停 65 s；480 GiB 注册估需 2–4 分钟并阻塞启动。RDMA 是用最少核数跑满 100GbE 的路径，这些代价须在上线前解决。
- 修复方向：设上线门禁：真实 RoCE/IB 加 RustFS nixl 构建的验证矩阵并归档。注册移到后台线程并暴露就绪状态，或分块、按需注册。客户端超时与服务端传输超时对齐，`get_sem` 与服务端并发上限（默认 256）联动；只对确实发出且结果不确定的键延迟释放；PUT 等待期间释放许可。用 RustFS 已支持的 RDMA ranged GET 让 segment 与 RDMA 并用；补 deploy 模板。
- 待实测：480 GiB `register_mem` 耗时、32 并发 RDMA GET 的 uncertain 比例与隔离峰值、单实例 GB/s 与核数；标准：uncertain <0.01%，≥11 GB/s 且 ≤2 核。

### RC-18 [low] 调度线程上的 Python/FFI 固定开销：每键标签构造、全量计数与每步重建约 77 项指标
- 领域：DP
- 成员：OR-27, EF-11, ZC-7, A-EFFD-04
- 根因与现状：主要的逐键 presence FFI 已合并，残留为按键、按步重复做可预计算或可节流的工作：每个 HIT 键一次 `metrics.inc`，经 `_labels_key` 做 `tuple(sorted(...))`（`python/kvs3/metrics.py:211`）；`_count_inflight` 对全部作业求和（`python/kvs3/vllm_tier.py:581`）；`prefix_info` 以字典长度为缓存签名，长度一变就整体重算（`python/kvs3/request_state.py:80`）；FFI 的 4 个整型列表逐元素提取。另外 vLLM 每个调度步都调用 `get_stats()`，每次都依次取 5 把锁、重建并下发全部引擎指标（`python/kvs3/vllm_tier.py:740`、`crates/kvs3-engine/src/lib.rs:4299`）。默认部署存在。
- 影响：一条 2048 键请求首轮约 2–4 ms，属一次性成本；`get_stats` 每步约 0.1–0.3 ms，占 20–40 ms 步长的 0.3%–1.5%，与是否有冷层流量无关（均为估算）。R4 的 O(P²) 放大论点在真实调用序列下不成立；真正的超线性成本在 RC-03。
- 修复方向：热计数器用模块级预计算 key 直接自增；维护整型 inflight 计数；`prefix_info` 改为增量追加；整型列表改传定长缓冲。gauge 类指标按 ≥1 s 节流、只在变化时下发，无变化时返回 None，引擎侧用预分配定长数组代替每次构造 String 键。与 `read_ready()` 无锁化（RC-12）同批完成。
- 待实测：真实 vLLM 0.35.0 加 `_native` 下 1024/2048 键 lookup、submit、poll 的 ns/key 与空闲步开销；标准：≤1 µs/key，`get_stats` ≤20 µs/步。

### RC-19 [low] 交付构建仍是 SSE2 版 xxh3 与 glibc malloc：镜像与 CI 的 wheel 都不带 target-cpu
- 领域：DP
- 成员：G-EFFD-09, BD-2
- 根因与现状：`opt-level=3`、thin LTO、`codegen-units=1` 与 SigV4 密钥缓存已落实，但镜像（`deploy/docker/Dockerfile:52`）与 CI（`.github/workflows/ci.yml:28`）的 `maturin build` 都不设 `target-cpu`；xxhash-rust 0.8.21 在编译期选择 SIMD 实现，交付物因此使用 SSE2 版。jemalloc 是默认关闭的可选 feature（`crates/kvs3-engine/Cargo.toml:16`）。文档只把 x86-64-v3 写成建议，流程没有落实。默认部署存在。
- 影响：SSE2 流式 xxh3 约 15–20 GB/s，线速需 0.6–0.8 核；AVX2 约快 2 倍，在单作业单核结构下可把单作业上限提高约 13%（估算）。RC-04 完成后收益转为省核。
- 修复方向：镜像构建固定 `RUSTFLAGS=-C target-cpu=x86-64-v3` 并在启动时检查 CPUID，或改用运行时分派的 xxh3 实现（无需放弃旧 CPU，优先）。分配器由基准决定。构建参数写入 build id 与 manifest（RC-54）并在 CI 断言，防止再次漂移。
- 待实测：目标 CPU 上 20 MiB 流式 xxh3 的 GB/s 与端到端 CPU 秒/GiB，对比 SSE2/AVX2 与 glibc/jemalloc；标准：每 GiB 的哈希 CPU 至少下降 30%，否则不引入构建复杂度。

### RC-20 [low] GET/PUT 每对象的锁 fan-out 与小分配：微秒级常数项
- 领域：DP
- 成员：OR-17, OR-47
- 根因与现状：legacy GET 每对象约 18 次锁或信号量操作（breaker、budget、control、prefetch、连接池、签名缓存等，如 `crates/kvs3-engine/src/get.rs:309`、`crates/kvs3-engine/src/get.rs:415`、`crates/kvs3-common/src/s3/http1.rs:155`），开发方自测 25 次分配。legacy PUT 为每对象构造 10–11 项 `BTreeMap`（`crates/kvs3-engine/src/put.rs:842`），S3Store 再重建一次并小写化（`crates/kvs3-common/src/s3/http1.rs:2050`），路径编码两次，合计约 80 次分配。segment 行校验使用分配版 `kv_mac_hex_with_key`（`crates/kvs3-engine/src/get.rs:1043`）。默认部署存在。
- 影响：GET 固定开销约 3–6 µs/对象，占每对象数据面 CPU 的 0.1%–0.2%；全机群线速只有 550–700 个 20 MiB 对象/秒，PUT 受写预算约束约 6 行/s，竞争与 CPU 均可忽略。只有 <1 MiB 小行高 QPS 负载才值得优化。
- 修复方向：只做两件有可用性价值的事：s3 句柄、mac_key、就绪与熔断状态改为 ArcSwap 加原子量（随 RC-12 完成）；`prefetch_window=0` 时跳过全局 prefetch 锁。其余与 RC-15 的多切片 body 改造一起顺手完成：引擎直接产出小写有序头列表、请求行与签名共用一份 encoded path、segment MAC 改用栈缓冲版。不单独立项。
- 待实测：无（如需量化，可在 64 B 对象回环下用 dhat 统计每请求分配次数）。

### RC-21 [low] scratch 预取（prefetch_window）在 vLLM 0.35.0 时序下几乎不命中，反而重复下载、绕过预算并持全局锁拷贝
- 领域：DP
- 成员：OR-15, G-CODE-11, G-EFFD-10, V-EFF-2-A04, A-CODE-04
- 根因与现状：vLLM 在同一调度步内完成 lookup 命中与 `submit_load`，预取领先不到一步，正式 GET 到达时条目几乎必为 InFlight，而代码不合并、直接再发一次（`crates/kvs3-engine/src/get.rs:440`）。预取不经过读预算、`get_sem` 与熔断（`crates/kvs3-engine/src/get.rs:246`），只构造 legacy 键（`crates/kvs3-engine/src/get.rs:211`），启用 segment 后全部 404；命中 Ready 时 match 守卫使整行 memcpy 在持有全局 prefetch 锁期间完成（`crates/kvs3-engine/src/get.rs:415`）。前提 `prefetch_window>0`，默认 0（`python/kvs3/config.py:212`）且无模板启用；据此由成员中的 medium 降为 low。
- 影响：开启后每个命中请求多下载约 240 MiB（20 MiB 行 12 个；256 MiB 总上限，64 路只在行 ≤4 MiB 时成立），占满链路约 22 ms，命中数约为 0，净收益为负。关闭时只剩每对象一次短暂持锁。
- 修复方向：首选移除该特性，或标注实验性并在配置校验中禁止与 segment 同开。降低 TTFT 应优先做作业内对象级并行（RC-04）。若保留：真实 GET 遇到同键 InFlight 时在截止期内等待并接管结果；预取经 `get_sem.try_acquire` 并计入在途读字节，拿不到就放弃；`clear_req` 与过期时用 AbortHandle 取消；先释放锁再拷贝，并启用 clippy `significant_drop_in_scrutinee`。
- 待实测：仅在决定保留时：`prefetch_window=8` 与 0 对比 S3 侧字节、命中率与 TTFT；标准：重复下载率 <1% 且 TTFT 改善 ≥5%，否则移除。

### RC-22 [low] 配置 temp_bucket 后 GET 恒先打主桶：temp 类对象每次读取多一次必然 404 的往返
- 领域：DP
- 成员：G-EFFD-11
- 根因与现状：配置独立 `temp_bucket` 后，legacy GET 总是先请求主桶，收到 404 NoSuchKey 才改打 temp 桶（`crates/kvs3-engine/src/get.rs:583`）；默认映射把 auto 与 session 归为 temp（`crates/kvs3-engine/src/config.rs:108`），因此这些对象每次读取都是两次请求。delta 已携带 durability，但引擎应用时只保留 key（`crates/kvs3-engine/src/lib.rs:2505`）。segment 读按 segmap 返回的 durability 直接选桶，不受影响。默认与模板都未配置 temp_bucket，不触发。
- 影响：每对象多一次往返约 0.2–1 ms（占 20 MiB 行传输时间的 0.3%–1.7%）；线速时服务端每秒多 550–700 次必然失败的元数据查找。
- 修复方向：presence 的 adds/own_writes 为每键保留 1 bit durability，GET 直达正确的桶；只来自快照过滤器、没有逐键信息的键按该 ns 的多数类决定先后，并缓存结果。可与 RC-14 的本地位置缓存共用同一结构。若 RC-63 把默认映射改为 durable，收益面进一步缩小，优先级随之降低。
- 待实测：配置 temp_bucket 后压测 temp 类读取，统计主桶 404 数与 GET p50；标准：稳态下多余 404 <1%。

### RC-23 [low] Range 被忽略（返回 200）时每个 span 都读完整个 segment 对象
- 领域：DP
- 成员：OR-18
- 根因与现状：`perform_range` 接受 200 或 206；收到 200 时把 stream_origin 置 0，逐行以 8 KiB 缓冲丢弃到目标偏移（`crates/kvs3-common/src/s3/http1.rs:1179`、`crates/kvs3-common/src/s3/http1.rs:1056`），读完目标行后还会把剩余部分全部丢弃以复用连接，因此每个 span 都会传输整个对象。引擎只递增 `get_seg_range_ignored` 后照常完成（`crates/kvs3-engine/src/get.rs:1012`）。直连 RustFS 1.1.0 不触发（源码确认单区间 Range 返回 206），segment 又默认关闭，只剩不合规的中间代理这一种入口。
- 影响：放大倍数不超过每段行数：`segment_max_chunks=8` 时单行 span 放大 8 倍，20 MiB 行在 256 MiB 上限下最多 12 倍；5 s 内读完 256 MiB 需 ≥51 MiB/s，否则整个 span 超时。
- 修复方向：把“带 Range 的请求收到 200”视为能力缺失：首次出现即中止读取并丢弃该连接，置进程级 `range_unsupported` 标志，停止新的 segment 打包并告警。读侧对该 segment 改为一次整对象 GET 服务全部 span。引擎启动时做一次 Range 能力探测；丢弃缓冲随 RC-13 一并加大。
- 待实测：对目标 RustFS 版本及任何 L7 代理做带 SigV4 的 Range GET 冒烟；标准：返回 206 与正确的 Content-Range，线上 `get_seg_range_ignored` 恒为 0。

### RC-24 [low] 预取连接器的探测键写死 tokens_per_hash=32，block_size=16 等配置下探测恒不命中
- 领域：DP
- 成员：G-ARCH-13, I-6
- 根因与现状：第一轮 I-6 指出的导入路径与键格式已修，但 `likely_cold_hit` 仍用 `tokens_per_chunk // 32` 计算哈希下标（`python/kvs3/vllm_tier.py:776`），而 vLLM 的键下标取决于 `tokens_per_hash`（tier 初始化时已能读到，`python/kvs3/vllm_tier.py:197`）。取 64（vLLM 默认）时落在第 2 个 chunk 末尾，仍是有效键；取 32 时正确；取 16 或更小公约数时落在 chunk 中间，探测恒不命中。只影响可选的 P3 预取连接器，默认部署不触发。
- 影响：上述配置下 `may_load_async` 几乎恒为 False（仅剩过滤器约 1/65536 的假阳性），预取静默无收益，没有告警；没有数据风险。
- 修复方向：保存 `tokens_per_hash` 并改用 `tokens_per_chunk // tokens_per_hash`；探测 GPU 前缀命中之后的首个 chunk，而不是固定位置。单测覆盖 tokens_per_hash 为 16、32、64；增加探测次数与命中计数，便于发现静默失效。若 RC-21 决定移除预取能力，应一并评估该连接器是否保留。
- 待实测：block_size=16 与 64 各跑一次冷命中请求，确认 `may_load_async` 为 True；标准：探测命中率与实际冷命中率之差 <1%。

## CP 控制面性能与规模

### RC-25 [high] state-latest 单片整表持久化：越过 64 MiB 后 kvcat 无法重启，默认部署由无上限的 frontier 表触发
- 领域：CP
- 成员：OR-08, G-EFFC-02, V-EFF-1-A3, ZC-6
- 根因与现状：每 300 s 在全局读锁内深拷贝整个 ns（`crates/kvs3-kvcat/src/snapshot.rs:375`），编码为 zstd JSON 后不检查大小就 PUT；重启时用缓冲式 GET 读回，上限 64 MiB（`crates/kvs3-common/src/s3/http1.rs:116`），超限即加载失败，重试 12 次后 exit(2)、systemd 无限拉起，一个 ns 超限拖垮全部。实测格式：legacy 130 B/对象、segment 147 B、加 MAC 185 B、frontier 65 B/条，对应约 51.5/45.6/36.4 万对象或 104 万条 frontier。默认 300 s TTL 下对象仅 1.4–1.8 万、不会越线；但 frontier 每个带 MISS 的请求一条、6 h 才过期、无条数上限（`crates/kvs3-kvcat/src/state.rs:1978`、`crates/kvs3-kvcat/src/state.rs:21`）且随 state 持久化，全舰队约 48 req/s 持续 6 h 即触发。
- 影响：运行中毫无异常，下一次任何重启即控制面不可用直至人工处理；改用 durable 后按满写预算约 2.7 h 越线。durable 5.5M 对象时每 300 s 一次约 1.7–4 s 全局停顿（估算）；frontier 216 万条约占 0.75–0.95 GB 内存。
- 修复方向：止血先行：frontier 与 claims 不再持久化；frontier 改为有界结构（doorkeeper 加计数草图，或带上限 LRU），按时间索引增量过期并导出条数；meta 读取改流式解压解析并取消 64 MiB 限制；写出体积达可加载上限 50% 告警、超限保留上一份；单 ns 失败只隔离该 ns。结构性改造：按键前缀分片的二进制 checkpoint 加 manifest，只重写脏分片，每批 ≤4096 对象持锁、锁外编码、用 WAL 补齐。越线后数据未丢，处置时不要先删 state-latest。
- 待实测：随机 64 hex 键、链式 parent 的 1M/5M/10M 对象与 2M 条 frontier，写出后用 S3Store 重新加载；标准：加载成功，单次持锁 ≤5 ms，持久化期间 claim p99 <10 ms。

### RC-26 [high] 快照只有在构建全程无写入时才能提交：大目录持续写入下空转重建、`/snapshot` 返回 503、410 循环复现
- 领域：CP
- 成员：OR-07, G-EFFC-01, V-EFF-1-A1, EF-8, R2-21
- 根因与现状：缓存命中要求快照 seq 与当前 seq 严格相等（`crates/kvs3-kvcat/src/state.rs:1418`），任何 publish 都使其失效；后台循环每 500 ms 重建，逐键拷贝并在 tokio worker 上同步执行 `Fuse16::build`（`crates/kvs3-kvcat/src/state.rs:1512`），期间 seq 一变即作废（`crates/kvs3-kvcat/src/state.rs:1435`），4 次失败后报错、接口返回 503（`crates/kvs3-kvcat/src/state.rs:1550`），`snap-latest` 走同一路径也停止刷新。这是 R3 的回归：旧版在写入期间仍返回已构建的快照。触发需要 durable 的百万级目录；默认 temp TTL 下约 1.6 万对象、单次构建 2–6 ms，成功率约 100%，不触发。
- 影响：单次调用成功率（λ 为每秒 seq 变化数）：1M 键 λ=5/10 为 52%–93%/11%–66%，3M 键 λ=5 为 2%–39%，5.5M 键 λ=5 不超过 7.5%。重启或落后的引擎只能拿到陈旧快照（8000 条日志在满写预算下只覆盖约 151 s，短于 300 s 持久化周期），随后每秒 410 重载；约 3M 键以上 kvcat 长期占满一核；引擎侧的重试放大单列为 RC-29。
- 修复方向：分批模糊 gather 并记录起止 seq，把区间内 delta 重放到键集合，得到终点 seq 的一致快照，不再要求静默期；缓存命中改为“快照 seq 仍被 delta 日志覆盖”，请求路径永不触发全量构建；delta 日志按最近已持久化快照的 seq 保留；构建按落后量或 30–60 s 最小间隔节流并移入 `spawn_blocking`；每键只缓存 64 位指纹。增加构建尝试、作废、失败计数与快照落后量。只加门控不够：命中条件仍要求相等，会把构建推到请求路径。
- 待实测：1M/3M/5.5M/10M 键、1–50 次 publish/s 持续 10 分钟的 `/snapshot` 成功率、时延与 CPU（不能用 1,024 封顶的 `snapshot_build_seconds_count`，见 RC-47）；标准：成功率 100%，p99 <200 ms，CPU <0.3 核。

### RC-27 [medium] kvcat 全部 namespace 共用一把 std RwLock 且锁内做 O(N) 工作，与引擎 1 s claim 超时耦合成丢写
- 领域：CP
- 成员：V-EFF-1-A2, G-EFFC-06, EF-9
- 根因与现状：`namespaces: RwLock<HashMap<…>>` 是唯一的目录锁（`crates/kvs3-kvcat/src/state.rs:1281`），写者优先，在 tokio worker 上同步持锁；每个实例每秒的 heartbeat 也取写锁（`crates/kvs3-kvcat/src/state.rs:2119`），使任何 O(N) 读持锁都变成全服务停顿。GC 每个 tick 在写锁内对全部 claims 与 frontier 做 retain（`crates/kvs3-kvcat/src/gc.rs:560`）；默认 temp 过期使 GC 长期以 500 ms 节拍运行，frontier 35 万/216 万条时每次约 3.5–7/22–43 ms。引擎 claim 只等 1 s（`crates/kvs3-engine/src/put.rs:1506`），超时即整作业跳过。服务端没有超时、并发上限或过载保护。默认部署存在；秒级停顿来自 durable 大目录下的 RC-25、RC-35、RC-32。
- 影响：默认规模下 GC 扫描约占写锁 1%–9%；2M 对象起每 300 s 有一次 >1 s 停顿并丢一批 PUT 作业；被阻塞请求达到 worker 数后连 `/v1/healthz` 也不响应；一个 ns 的重操作会拖慢其他 ns。
- 修复方向：首要是锁内不做 O(N) 工作：单次持锁 ≤4096 个元素或 1 ms，批间让出；claims 用到期索引或时间轮增量过期；重 CPU 段进 `spawn_blocking`；heartbeat 的活跃时间与开关改为原子量，不取写锁。其次才是拆锁：每 ns 一个 `Arc<RwLock<…>>`，只读路径用 ArcSwap 视图。加 tower 的超时、并发上限与过载丢弃层，显式设置请求体上限；引擎区分“慢”与“不可达”，慢时重试一次。导出最长持锁直方图。
- 待实测：1M/5.5M 目录下 GC、持久化与 retire 同时进行时 claim/heartbeat/segmap 的 p99 与最大持锁；标准：持锁 p99.9 ≤5 ms，claim 超时率 <0.01%。

### RC-28 [medium] kvcat 冷启动在 bind 之前串行完成，且每重放一个 WAL 段就全量重建一次索引
- 领域：CP
- 成员：G-EFFC-04, V-EFF-1-A4, C-9
- 根因与现状：启动时逐 ns 串行 GET、解压、解析并 `rebuild_indexes`（`crates/kvs3-kvcat/src/snapshot.rs:1128`），再逐段重放 WAL；`apply_wal_to_ns` 末尾又全量重建一次（`crates/kvs3-kvcat/src/snapshot.rs:223`），而回放函数已增量维护全部索引（`crates/kvs3-kvcat/src/state.rs:787`），属纯冗余。默认最多 9 个段，即最多 10 次重建；端口在全部加载完成后才 bind（`crates/kvs3-kvcat/src/main.rs:415`）。第一轮 C-9 的 S3 超时与墓碑复活已修，其余残留为全量 LIST（RC-38）与 seq 时间线复用（RC-81）。默认小目录下影响为毫秒级。
- 影响：加载期间 claim、segmap、delta、heartbeat 全部失败。受 64 MiB 上限约束目前最多约 50 万对象，冗余约 5–10 s；RC-25 修好后 1M/10M 对象约 20–30 s/5–7.5 分钟（估算），成为恢复时间主项；内存峰值为压缩体、JSON、结构体三份同存；`persist_full_interval_s=0` 时段数无上限。
- 修复方向：删除 `apply_wal_to_ns` 内的重建，或全部段重放完只做一次；索引用排序后的键批量构建；流式解压解析。先 bind 并以 loading 状态应答（503 加 Retry-After，readyz 未就绪），多 ns 并行加载。WAL 累计 ops/bytes 用持久化计数器并限制段数；关停时若 WAL 已覆盖当前 seq 则跳过全量持久化。与 RC-25 的格式改造同批完成。
- 待实测：1M/5M/10M 对象加 9 个 WAL 段的冷启动到可服务时间与 RSS 峰值；标准：10M 对象 ≤10 s，bind ≤1 s。

### RC-29 [medium] 引擎快照重载与 presence 压实没有退避且内联在 delta 循环，失败时每秒重试并整份下载陈旧快照
- 领域：CP
- 成员：G-EFFC-03
- 根因与现状：`maybe_compact_presence` 内联在 delta 轮询循环（`crates/kvs3-engine/src/lib.rs:2590`），失败时不更新 `last_compact`（只在成功路径 `crates/kvs3-engine/src/lib.rs:2484` 更新），下一秒原样重试。kvcat 快照不可得时回退到 S3 的 `snap-latest`（`crates/kvs3-engine/src/lib.rs:1775`），其 seq 总小于当前 seq，下载完即被丢弃（`crates/kvs3-engine/src/lib.rs:2474`）；410 重载路径则可能把 seq 回退到 delta 窗口之外。失败期间 adds/removes 无上限，`prune_delta` 每秒在写锁内扫全表（`crates/kvs3-engine/src/lib.rs:3131`）。需要快照长时间不可得（RC-26 或 kvcat 故障）加大目录；默认小目录下每实例 600 s 只加载一次，不触发。
- 影响：5.5–10M 键（快照 25.2 MB）时 16 实例约 0.1–0.3 GB/s、100 实例约 0.5 GB/s 的无效 S3 读，占链路 1%–5%；delta 轮询从 1 s 拖到 5–6 s，跨实例可见性滞后约 5 倍；每实例每天增长 0.24–0.47 GB，扫描时挡住调度线程 20–40 ms（估算）。
- 修复方向：压实与重载移到独立任务，失败指数退避加抖动（1 s 到 60 s）；压实路径不走 S3 回退，或先用只含 seq 的小对象判断是否值得下载。不把 seq 回退到日志之外，保留现有视图并上报 degraded；接受“seq 不高于当前但仍被日志覆盖”的快照后接 delta 追平。adds/removes 设内存上限与告警；控制环改用 `MissedTickBehavior::Delay` 加 ±20% 抖动。
- 待实测：令 `/snapshot` 持续 503 30 分钟，测 S3 回退流量、delta 周期与 RSS；标准：回退流量 <1 MB/s，delta 周期 p99 <1.5 s。

### RC-30 [medium] GC 删除失败 10 次后永久搁置：不再重试、键不可重写、字节仍计入待回收
- 领域：CP
- 成员：G-EFFC-07
- 根因与现状：单键删除失败累计 10 次（含整批超时，约 20 分钟）即“隔离”：从到期索引移除且不再安排重试（`crates/kvs3-kvcat/src/state.rs:606`），对象保持 Tomb。`claim` 对 Tomb 一律返回 tombstoned（`crates/kvs3-kvcat/src/state.rs:1847`），引擎当作跳过（`crates/kvs3-engine/src/put.rs:1583`），所以 runbook 所称“重新发布即可恢复”在默认 sync 与 advisory 模式下都走不通，只能重启 kvcat。被隔离字节仍计入 `tomb_phys`，永久压低淘汰需求（`crates/kvs3-kvcat/src/gc.rs:457`）。默认批量 500 键、并发 4 的批时延约 8.4 s，贴着 10 s 超时。需要持续约 20 分钟的删除故障才触发；模板 IAM 下启用 segment 时必然触发（RC-41）。
- 影响：故障窗口内到期的热前缀此后永久无法写入、每次重算；空间不回收，隔离量超过 (ew−lw)=17% 容量时写入被关停；默认小目录下容量影响不明显。若同时存在 RC-25，重启这一唯一恢复手段也失效。
- 修复方向：隔离改为长退避继续重试并告警（5 min 到 1 h 封顶），提供管理接口手动重试。隔离字节不计入 `tomb_phys`；对被隔离键的 claim 放行、允许覆盖写。整批超时属于结果未知，不计入逐键失败次数；批大小与并发按实测删除时延自适应，目标是 p99 批时延不超过超时的一半。更正 runbook。
- 待实测：令 DeleteObjects 对一批键返回 AccessDenied 25 分钟后恢复；标准：恢复后 1 h 内全部删除，期间重新发布成功，无需重启。

### RC-31 [medium] segment 没有段级活性核算与压实：GC 按 chunk 记“已释放”，部分死亡的段不还空间
- 领域：CP
- 成员：G-CODE-06, A-ARCH-03, G-EFFC-08
- 根因与现状：墓碑化一个 chunk 即把其逻辑字节计入 `freed`（`crates/kvs3-kvcat/src/gc.rs:525`）；若段仍被引用，只清元数据却照样推入 `trash_pending` 并在 300 s 内抵扣淘汰需求（`crates/kvs3-kvcat/src/gc.rs:757`、`crates/kvs3-kvcat/src/gc.rs:809`），磁盘并未释放；`accounted` 口径同样低估占用（`crates/kvs3-kvcat/src/gc.rs:396`）。没有段存活率指标，也没有压实。前提为启用 segment（默认关闭）且进入水位淘汰；默认 300 s TTL 下同段成员几乎同时过期，因此目前不显现，成员中有一条据此定为 low。维持 medium：RC-63 关闭 TTL 后会直接决定有效容量，是启用 segment 的前置项。
- 影响：各行寿命独立时，从 hw 降到 lw 需释放约 11.8% 的数据，4/8/16 行的段要淘汰约 59%/76%/88% 的行。同一请求链的连续行会一起变冷，放大接近 1 倍；明显放大只来自跨请求合并的段（目前主要是 session 类 decode 块）。
- 修复方向：kvcat 为每段维护 live/dead 字节与最近访问；淘汰以段为单位打分，`freed`、`trash_pending`、`accounted` 只统计确定会物理释放的字节，部分死亡单列为碎片；段删除须等全部成员墓碑到期。合并只发生在同一请求链的连续行。存活率低于阈值（如 50%）时压实，优先由引擎在读命中时把热行改写进新段，避免 kvcat 搬数据。导出段存活率与“记账释放/statvfs 实际释放”之比，并真正维护 `usage_drop_stall_total`。
- 待实测：mocks3 上构造 8 行段、存活率 50% 并越过 hw，观察占用与淘汰量；标准：淘汰字节/实际释放字节 ≤1.3，占用降到 lw 以下。

### RC-32 [medium] retire 在全局写锁内逐键处理整个 namespace，report 与 delta 有锁内冗余克隆
- 领域：CP
- 成员：OR-13
- 根因与现状：`retire` 取全局写锁后克隆全部 present key，再逐键 `apply_tombstone`、克隆进 removed 并整体克隆进 delta 日志才释放锁（`crates/kvs3-kvcat/src/state.rs:2468`、`crates/kvs3-kvcat/src/state.rs:2469`）。`report` 在写锁内为每个 access key 克隆一次以更新叶子索引（`crates/kvs3-kvcat/src/state.rs:1925`）；`delta` 在读锁内合并、排序、克隆日志，并把全部未过期 claims 克隆排序后随每个响应下发（`crates/kvs3-kvcat/src/state.rs:1783`）。三者都在 async handler 中同步执行，锁是全局的，会停住所有 ns 的接口。默认 temp TTL 下 retire 只需几十毫秒，秒级停顿需要 durable 大目录。
- 影响：retire 在 1M/5.5M 对象时持全局写锁约 1.5–5 s/8–28 s（估算），是 runbook 中的常规容量操作。report 按 16–20 MiB 行全舰队 ≤700 键/s，占写锁 <1 ms/s；delta 最坏约 10–30 ms，属次要项；claims 达 3 万条时每响应约 2.8 MB。
- 修复方向：retire 优先处理并做成 O(1)：锁内只标记 ns 为 retired、禁写，把旧 `NsState` 整体换出，发 reset 标记让引擎走 410 重载；物理删除由后台按每批约 2000 键推进、批间释放锁。report 只对叶子克隆，用借用比较避免逐键分配；delta 合并时直接借用日志项序列化，claims 增量下发（与 RC-03 一并改）。不做按 (ns, since) 缓存 delta，收益很小。
- 待实测：1M/5.5M 对象 ns 的 retire 接口耗时，以及同时段另一 ns 的 claim/heartbeat 最大时延；标准：retire 持锁 ≤5 ms，其他 ns p99 不受影响。

### RC-33 [medium] 目录内存表示以十六进制字符串为主且多处重复：约 0.7–0.9 KB/对象
- 领域：CP
- 成员：G-EFFC-10
- 根因与现状：`Obj` 自身约 152 B，含 parent、xxh3、seg、mac 等 `String` 字段（`crates/kvs3-kvcat/src/state.rs:141`）；键在 `objs`、`child_count`、present/leaf/due 等索引中各存一份 67 B 十六进制字符串（`crates/kvs3-kvcat/src/state.rs:201`、`crates/kvs3-kvcat/src/state.rs:202`），temp 对象还在 `temp_index` 多存约 126 B。合计约 0.7–0.9 KB/对象、每对象多个小堆块。只有 durable 的百万级目录才有意义；默认 temp TTL 下约 1.6 万对象、十余 MB。
- 影响：5.5M 对象常驻约 4–5 GB，10M 约 7–9 GB，全量持久化与快照构建叠加时峰值约 15–19 GB；kvcat 与 RustFS 同机，直接挤占页缓存。它同时决定深拷贝、持久化与重启耗时（RC-25、RC-28）。
- 修复方向：键用 36 字节定长二进制（32 字节哈希加 u32 组号），parent 用对象索引（u32），xxh3 存 u64，MAC 存 `[u8;32]`，segment 用段表下标；对象放进 slab/arena，各索引只存 id，目标 ≤200 B/对象。换用 jemalloc 或 mimalloc 减少碎片，导出 bytes_per_object 与 RSS。与 RC-25 的分片 checkpoint 同批改格式，并与 RC-93 的边界强类型解析共用键类型。若 RC-89 的评估决定由 RustFS 承担目录，本项不做。
- 待实测：1M/10M 真实熵键下的 RSS 与 bytes_per_object；标准：≤200 B/对象（另计分配器开销 ≤20%），10M 对象 RSS ≤2.5 GB。

### RC-34 [medium] Fuse16 实为 xor 过滤器却按 1.15 倍加 2 的幂定容：约一成规模区间先失败两次再翻倍，大规模哈希位不足
- 领域：CP
- 成员：G-EFFC-05
- 根因与现状：结构是三段式 xor 过滤器，却按 1.15 倍估算容量并向上取 2 的幂（`crates/kvs3-common/src/fuse16.rs:49`），n 落在 (2.455·l, 2.609·l] 时同一 l 的前两次构建必然失败，之后才翻倍（`crates/kvs3-common/src/fuse16.rs:71`）。失败区间包括 515–547 万与 1,030–1,094 万键；durable 且 18 MiB 行时模板容量在 lw–hw 之间约 488–553 万对象，正好覆盖前者。第三个索引只剩 22 位哈希（`crates/kvs3-common/src/fuse16.rs:44`），l≥2^23 时位数不足。构建失败被 `.ok()` 吞掉（`crates/kvs3-kvcat/src/state.rs:1512`），引擎会得到没有过滤器的快照并全部判 MISS。默认小目录不触发。
- 影响：区间内每次快照构建约 2.5 倍耗时、快照与引擎内存翻倍（4.6–4.9 B/键），并压低 RC-26 的提交成功率；约 1,600–1,750 万键时快照达 100.7 MB，越过引擎 64 MiB 响应上限，早于 runbook 所写的约 2,200 万（`docs/ops-runbook.md:26`）。
- 修复方向：换成真正的 3-wise binary fuse（约 1.125n，分段局部哈希），或至少按 1.23n+32 的非 2 幂容量并用乘移位取模。三个索引使用互不重叠的哈希位；构建失败作为错误上报并保留上一份快照。对 n 的网格（含失败区间与 l≥2^23）做性质测试；导出 bytes_per_key 与 build_attempts；更正 runbook。快照格式变更须走 flags 协商（RC-85）。
- 待实测：Rust 实现上 n=1.3M/2.6M/5.2M/10.5M/17.5M 的构建次数、耗时与假阳性率；标准：一次成功，≤2.4 B/键，假阳性 ≤1/65536×1.2。

### RC-35 [medium] reconcile `sweep_segments` 每个 LIST 页与每批孤儿都在全局读锁内重扫全部对象
- 领域：CP
- 成员：OR-09
- 根因与现状：每小时与启动时对每个 ns 执行：每拿到一页（1000 条）就取全局读锁遍历全部 `objs`，把每个 Present 对象的 seg 字符串克隆进新建的 `HashSet`（`crates/kvs3-kvcat/src/reconcile.rs:317`、`crates/kvs3-kvcat/src/reconcile.rs:319`），删除前每 1000 个孤儿再整体重建一次；孤儿列表是 Vec，`contains` 为线性查找（`crates/kvs3-kvcat/src/reconcile.rs:332`）。已有的 `seg_refs` 引用计数索引（`crates/kvs3-kvcat/src/state.rs:242`）未被使用。O(对象数×页数) 的成本需要同时满足启用 segment 与 durable 百万级目录；默认部署每小时每桶只扫一次约 1.6 万对象。
- 影响：8 行/段、1M/5.5M 对象时每页持锁约 0.2–0.35/1.1–1.9 s，每轮累计 25–44 s/12.6–22 min（估算），超过引擎 1 s claim 上限并拖慢 segment GET 依赖的 segmap；10M 时一轮已超过 1 小时周期。列为启用 segment 前的必修项。
- 修复方向：每页在一次短读锁内对 ≤1000 个 key 调用 `seg_ref_count(key) > 0`，不再构造集合。孤儿按页即删或改用 HashSet，删除前在同一短锁内复核；LIST 为空且 `seg_refs` 为空时直接返回；增加 sweep 耗时与扫描量指标。清扫的安全前提（有证据才删）由 RC-69 决定，两者一起改。
- 待实测：`segment_max_chunks=8`、1M/5.5M chunk 下的 reconcile 耗时与同时段 segmap/heartbeat p99；标准：单次持锁 ≤2 ms，整轮 CPU <5 s。

### RC-36 [low] 命名空间回收与隐式创建不成体系：读路径建 ns、回收无条件移除、逐键删除错误被当作成功
- 领域：CP
- 成员：OR-43, V-ENG-2-A4, V-CODE-1-A04, R2-34
- 根因与现状：`reclaim_namespaces` 先无锁 await 删除 meta 桶的 snap 与 state 两个键，只判断 HTTP 200（`crates/kvs3-kvcat/src/gc.rs:328`），RustFS 在逐键 AccessDenied 时仍返回 200；随后无条件 `map.remove`（`crates/kvs3-kvcat/src/gc.rs:344`），不复核 ns 是否重新活跃，也不清 `wal/`。`last_active_ms` 为 0 的 ns 被排除在回收之外（`crates/kvs3-kvcat/src/gc.rs:305`），由读路径或非引擎调用方隐式建出的 ns 因此永不回收。另外旧布局只在新布局为空时才被发现（`crates/kvs3-kvcat/src/snapshot.rs:960`），未改写的旧 ns 在升级后第二次重启时丢失。模板 IAM（meta 桶无 Delete）下回收必现静默假成功。
- 影响：每个 ns 泄漏少量 KB 级 meta 对象，重启后已回收的 ns 复活，`namespaces_reclaimed_total` 虚高并掩盖权限问题；回收竞态可能丢失刚发布的少量条目（legacy 可重新收编，segment 不可恢复）。正常运维下 ns 只有个位到两位数，影响小；大量 ns 只在 token 被滥用时出现（RC-93）。
- 修复方向：回收改两阶段：写锁下置 Reclaiming 并复核仍为空且无活跃实例，持 `persist_lock` 删除 WAL、state、snap 并检查逐键错误，全部成功才移除，否则恢复并退避重试。抽出统一的删除结果判定供回收、GC、WAL 清理、reconcile 共用。创建 ns 时即记录 `last_active_ms`，读路径对未知 ns 返回 404，不隐式创建；增加 `max_namespaces` 与回收失败计数。旧布局发现改为两种布局合并去重（须带归属过滤，见 RC-91）。
- 待实测：用模板 IAM 账号跑一次回收、全量持久化与两次重启；标准：失败时 ns 保留并计数，成功后 meta 桶该前缀为空且不复活。

### RC-37 [low] GC 每个 tick 全量遍历到期积压以更新 gauge，淘汰时逐条扫描全部 namespace
- 领域：CP
- 成员：OR-16
- 根因与现状：每个 tick 在读锁内遍历各 ns 到期索引的已到期前缀来统计 backlog（`crates/kvs3-kvcat/src/gc.rs:580`），调度下一轮其实只需要知道“是否有积压”（`crates/kvs3-kvcat/src/main.rs:215`）；淘汰循环每条墓碑都遍历全部 ns 取 `leaf_index` 最小元素以选全局最优（`crates/kvs3-kvcat/src/gc.rs:502`）。只有整 ns retire 或删除长期失败才形成大积压；稳态与默认部署下不超过一轮的量，ns 数通常为个位。
- 影响：1M 积压时每轮扫描约 10–20 ms，而一轮 2000 条的 DeleteObjects 约 8.4 s（开发者在 RustFS 1.0.7 上实测约 237 obj/s，1M 条约需 70 min，而非 R4 估计的 250 s），占空比 0.1%–0.2%；10M 时约 1%–2%，单次读锁 50–150 ms。真正的瓶颈是删除吞吐。
- 修复方向：`has_backlog` 只看各到期索引的首元素（O(1)）；gauge 改为数到 `gc_max_purges_per_tick+1` 即停的带上限计数，或每 30–60 s 采样一次精确值。不引入全局堆。精力放在按实测延迟自适应删除批大小与并发（与 RC-30 合并），以及去掉同一 tick 内对 claims/frontier 的全表 retain（RC-27）。
- 待实测：retire 1M 对象 ns 后各 tick 的 backlog 统计耗时、下降曲线与其他 ns 的 p99，并在 RustFS 1.1.0 上重测大对象删除吞吐；标准：统计段持锁 <1 ms。

### RC-38 [low] reconcile 每小时对每个 namespace 顺序全量 LIST，启动时再全桶 LIST 一遍
- 领域：CP
- 成员：G-EFFC-11
- 根因与现状：周期 3,600 s（`crates/kvs3-kvcat/src/main.rs:394`）逐页 LIST 每个 ns（`crates/kvs3-kvcat/src/reconcile.rs:110`）；启动时 `discover` 又对 `kv/` 与 `seg/` 全量 LIST（`crates/kvs3-kvcat/src/reconcile.rs:417`），接口不支持 delimiter；收编时 HEAD 并发固定为 8（`crates/kvs3-kvcat/src/reconcile.rs:86`）。始终只有一个在途 LIST，每页持读锁约 0.5 ms，属低强度后台负载；默认 temp TTL 下只有 16–18 页。
- 影响：10M 个 legacy 对象为 1 万页/小时，按每页 50–200 ms（未实测）一轮约 8–33 分钟，启动时翻倍；孤儿发现至少滞后 1 h。真正昂贵的是目录丢失后的重新收编：1M 对象约 6–21 分钟，10M 约 1–3.5 小时（每次 HEAD 3–10 ms），属 RC-25 与 RC-81 的后果；若 5M–10M 对象翻页明显拖慢数据面 p99，应回升为 medium。
- 修复方向：`discover` 用 delimiter 只列 ns 前缀。LIST 按哈希前缀分片并行，带游标断点续扫与限速，把全量扫描摊到 24 h。以发布记录做增量对账，只对“已上传未发布”的时间窗做定向检查。HEAD 并发可配置并受限速约束，以缩短灾后重建时间。
- 待实测：RustFS 1.1.0 上 1M/10M 对象的单页 LIST 时延与对数据面 GET p99 的影响；标准：对账期间 GET p99 升幅 <5%，10M 重建 ≤30 分钟。

### RC-39 [low] dispatcher 每轮重建排队读列表，heartbeat 每次重算全体份额并取全局写锁
- 领域：CP
- 成员：OR-48
- 根因与现状：引擎 `dispatcher_loop` 每轮在 queue 锁内 `expire_queued`，把全部排队读移入新 Vec 再放回（`crates/kvs3-engine/src/lib.rs:2335`、`crates/kvs3-engine/src/lib.rs:3273`），随后线性选优并 `remove(i)`；由于读作业没有作业级并发上限，队列只反映瞬时突发，“长期压满 1024”不是可持续状态。kvcat 的 heartbeat 每次重算全体活跃实例份额，拥塞时 `active.contains` 使其为 O(N²)（`crates/kvs3-kvcat/src/shares.rs:115`），并且为更新活跃时间取一次全局 namespaces 写锁（`crates/kvs3-kvcat/src/state.rs:2119`）。默认部署存在。
- 影响：1024 个作业的一次性突发总共约 52 万次元素移动（约 30–75 ms，估算）；100 实例时份额重算约 3–10 ms/s，1,000 实例才超过 1 核。真正值得改的是无谓的全局写锁，它使读持锁变成全服务停顿（RC-27）。
- 修复方向：heartbeat 的活跃时间与开关改用原子量，不取写锁（随锁治理先做）。份额改为 1 Hz 后台计算并缓存，heartbeat 只读本实例结果，`contains` 换成布尔掩码。引擎侧 `expire_queued` 改为原地 retain，且只在最早截止期到期时扫描；若按 RC-07 引入对象级就绪队列，该循环整体被替换，不必单独优化。
- 待实测：16/100/1,000 个模拟实例 1 Hz 心跳且总需求大于链路时的 handler p99 与 CPU；标准：100 实例 p99 <1 ms，CPU <1% 核。

## EN 工程成熟度

### RC-40 [high] CI 从未变绿且不构成合并门禁：干净环境缺测试依赖与二进制，main 无分支保护
- 领域：EN
- 成员：OR-01, BD-1, V-ENG-1-A2
- 根因与现状：GitHub Actions 14 次运行全部失败：#1–#13 停在 Python unit 步骤（未安装 `tests/unit/test_mock_vllm_contract.py:9` 需要的 numpy），#14（仅新增文档）停在更早的 clippy，最可能是浮动 `@stable`（`.github/workflows/ci.yml:13`）引入新 lint。下一个失败点是缺二进制：流程中没有任何步骤构建 `kvcat`/`mocks3`，而 harness 直接从 `target/debug` 启动它们（`tests/support/harness.py:19`、`tests/support/harness.py:153`）。ruff/mypy 只写在不被任何 runner 执行的 `ci/pipeline.yml`。main 没有分支保护、没有 PR，14 次全部在红灯下直推。
- 影响：Python 集成层 38 个用例在 CI 中执行 0 次，修好前序后缺二进制还会使其中 19 个报错。RDMA、segment、WAL 等 R3 特性全部未经门禁进入 main；契约、覆盖率、性能等后续门禁都以此为前提。
- 修复方向：先变绿：增加 `rust-toolchain.toml`，cargo/maturin 全部加 `--locked`，pyproject 增加 test extra（pytest、pytest-cov、numpy）并用带哈希约束安装，pytest 前显式构建两个二进制并设 `KVS3_BIN_DIR`，harness 在缺二进制或 native 扩展陈旧（目前只告警）时直接失败并给出构建命令。再变严：拆分 lint/rust-test/wheel/py-unit/py-integration，聚合 required check（上游全部 success、用例数与清单一致、白名单外 skipped 为 0）。最后强制：main 必须经 PR 且通过聚合检查，禁止直推；`ci/pipeline.yml` 删除或同源生成；同一骨架承载 nightly 的契约、最小权限、性能与 fuzz。
- 待实测：查看 #14 的 clippy 日志定因；标准：无缓存的全新 runner 一次通过，连续 30 天绿灯率 ≥99%，PR 门禁 p95 ≤15 分钟。

### RC-41 [high] 随附最小权限 IAM 与代码实际访问的键不符：kvcat 全新部署起不来，写熔断打开后永不闭合
- 领域：EN
- 成员：OR-03, G-ENG-01, V-ENG-2-A1, R2-10, I-10
- 根因与现状：策略与代码的 S3 键布局没有单一事实源，测试又从不在最小权限下运行（RC-45；I-10 的其余同类残留见 RC-83、RC-92）。(1) kvcat 首次启动时分区 epoch 文件 404 后读取未授权的根级 `_epoch.json`（`crates/kvs3-kvcat/src/state.rs:2309`），RustFS 1.1.0 先鉴权后查对象返回 403，随即 exit(2)（`crates/kvs3-kvcat/src/main.rs:139`）并每 5 s 重启；全新部署与每个新数据桶必经，并非只在旧版升级时。(2) 写熔断半开探针 HEAD `_kvs3_probe_write`（`crates/kvs3-engine/src/lib.rs:3173`）不在实例策略的 `kv/*` 授权内（`deploy/iam/instance-policy.json:11`），恒 403，而模板取值下探针是唯一闭合途径。(3) meta 桶无 DeleteObject，WAL 清理与 ns 回收静默失败。(4) `seg/*` 全未授权（仅启用 segment 时），rdma 模式缺 `AbortMultipartUpload` 且 abort 失败被静默丢弃。
- 影响：按模板部署 kvcat 可用性为 0，直到人工放宽 IAM；此后写熔断第一次打开即永久停写至进程重启且无报错；WAL 对象至多累积 2,592 个/天/ns。403 行为为 RustFS 源码静态结论。
- 修复方向：在 kvs3-common 建键布局注册表，声明每个键的角色与动作，由它生成两份 IAM、文档片段与契约用例。kvcat：legacy `_epoch.json` 改为显式迁移开关（默认关），启动自检逐动作探测并在 readyz 给出缺失授权，unit 加 `RestartPreventExitStatus=2`。引擎：探针改用已授权的 `kv/` 键（404 即可达）或半开时放行 1 个真实 PUT；403 归为配置错误，凭据重载限频。模板补 meta Delete、`seg/*` 读写与 Abort；`seg/*` 的 Delete 须等 RC-67、RC-68、RC-69 修复后才放开，它是目前唯一挡住误删的屏障。
- 待实测：RustFS 1.1.0 容器加模板账号跑“全新安装→就绪→epoch bump→GC→WAL 清理→熔断恢复”；标准：全程 0 个 403，写熔断 30 s 后自动闭合。

### RC-42 [high] 与真实 vLLM 的契约从未被自动验证：契约测试断言 mock 自身，真实组件门禁启用后也无法通过
- 领域：EN
- 成员：OR-04, G-ENG-03, V-ENG-1-A1, TS-1, TS-2
- 根因与现状：`tests/conftest.py:11` 把手写 mock 插到 sys.path 最前并在收集期导入 tier（`tests/conftest.py:35`），所有层级（含 tests/real）的 `RustFSKVTier` 基类都绑定到 mock；mock 是 0.35.0 与 main 的混合体，契约测试断言真实 0.35.0 不存在的 `parent_ctx`（`tests/unit/test_mock_vllm_contract.py:48`）。tests/real 默认全 skip 且退出 0；启用后 4 个用例中 3 个在 `_req_ctx` 处 TypeError（`tests/real/test_real_components.py:160`），剩下的 fenced 用例另需 3 个环境变量，且被测 tier 仍继承 mock 基类。引擎测试与生产代码都用 `hasattr` 静默跳过或回退。唯一弱缓解是镜像构建时在真实 vLLM 内 import 一次，但不在 CI。
- 影响：mock 与真实 0.35.0 已知 7 类差异；没有任何自动化用例能在真实 vLLM 上通过，接口漂移会直接表现为 EngineCore 启动失败或调度线程异常。生产路径上尚未发现已坐实的不兼容；把现有 real gate 照搬进 nightly 只会永远失败或继续验证 mock。
- 修复方向：(1) 在固定 digest 的 0.35.0 镜像内内省所用符号（模块路径、签名、dataclass 字段、抽象方法）生成快照入库，PR 校验 mock 与快照一致，nightly 重新生成并 diff，main 单独一套。(2) CPU-only 真实契约套件：独立 rootdir、不注入 mock，经真实 `SecondaryTierFactory` 与 `TieringOffloadingManager` 驱动 lookup/store/load/drain/reset_cache，断言 `__mro__` 含真实基类，行大小覆盖 64 B/1 MiB/20 MiB。(3) skip 一律 fail-closed，删除 hasattr 跳过与静默回退。
- 待实测：在 `vllm/vllm-openai:v0.35.0` 容器（仅 CPU）跑新套件；标准：通过数 ≥ 清单、skipped 为 0，0.35.0 快照 diff 为 0。

### RC-43 [medium] 没有可信基准与性能回归门禁：现有数字主要测到 mock 自身，kvcat 规模测试不具代表性
- 领域：EN
- 成员：OR-26, G-ENG-11, V-ENG-1-A3, V-EFF-1-A5
- 根因与现状：(1) 后端污染：mocks3 是一把全局 Mutex，GET 在锁内克隆整个对象（`crates/kvs3-common/src/s3/memory.rs:102`），PUT 在锁内算 MD5（`crates/kvs3-common/src/s3/memory.rs:84`）并永久保留旧版本，`--data-dir` 每次写都全量 JSON 落盘。(2) 负载失真：loopback 默认 64×1 MiB、每作业 1 键、批同步、取 3 轮最小值（`benches/loopback_bench.py:208`），只在有失败时返回非 0。(3) kvcat profile 用 12 字节顺序键（`crates/kvs3-kvcat/src/profile_tests.rs:184`）、N=10 万，测试存储不带 64 MiB 上限，没有并发写入，且全部 `#[ignore]`。(4) 仓库内没有任何结果文件，自述数字来自旧提交 adf7b34；计划的 PER-01…05 均未自动化。
- 影响：PUT 约 0.5 GiB/s 测到的是单线程 MD5；合成键测得 11.5 B/对象，比真实熵的 130–185 B 低一个数量级，直接掩盖了 RC-25。任何热路径回归都不会被拦截，性能目标既无法证明也无法守住。
- 修复方向：分级基准：进程内零拷贝 sink/source 服务器测引擎上限，真实 RustFS 测端到端，mocks3 只用于正确性（对象体改引用计数、ETag 移出锁、旧版本有界、按对象持久化）。驱动用 packed/typed 接口、滑动窗口与引擎侧时间戳，行 16/20 MiB、每作业 1/64/1024 键，输出 GB/s、CPU 秒/GiB、p50/p99/p99.9 与调度线程 ns/key。kvcat 用真实熵生成器测 1M/5M/10M 的构建、持久化、重启与持锁。结果带 commit、配置哈希与硬件，固定裸机 nightly 稳态 ≥30 s，超过噪声标定的容差（约 3%）即失败。应先于性能改造完成。
- 待实测：同一构建连续 10 次运行的变异系数；标准：<1.5%，能可靠检出 5% 回归。

### RC-44 [medium] 真实引擎与真实 kvcat 之间没有 R3 特性的端到端测试，行大小只有 8–64 字节，RDMA FFI 从未执行
- 领域：EN
- 成员：G-ENG-04
- 根因与现状：segment、durability 分级与 temp_bucket、WAL 恢复、RDMA 在引擎侧与 kvcat 侧各自对着手写假对端做单测（如 `crates/kvs3-engine/src/lib.rs:9858`）；真实 kvcat 二进制只出现在 e2e 夹具，6 个用例全部 `class=shared`（`tests/e2e/test_e2e_mock_vllm.py:58`）、不开 segment、不重启 kvcat，因此默认的 temp 路径也没有端到端覆盖。Python 层行大小 64 字节（`tests/conftest.py:39`），Rust 引擎单测 8 字节，没有 MiB 级用例。RDMA 约 20 个 C ABI 签名为手写，经 dlopen 加载（`crates/kvs3-engine/src/rdma.rs:123`），测试只覆盖库缺失时的回退；库名与配置结构已和 NIXL 1.6.0 头文件比对一致，其余函数签名未核对。
- 影响：跨组件语义漂移只能靠人工真机发现，RC-66、RC-67、RC-74 都属于单侧测试固化错误语义。生产行比测试行大 26 万倍以上，分片接收、超时、预算与内存压力路径从未在真实尺寸下自动执行；ABI 若不一致会在 EngineCore 进程内产生未定义行为。
- 修复方向：tier-1 e2e 矩阵用真实 kvcat 加 mocks3：{legacy, segment}×{durable, temp(+temp_bucket)}×{正常重启, kill -9 后 WAL 回放}，并包含“模板默认值”用例。行大小参数化（64 B/1 MiB/20 MiB），nightly 至少跑 20 MiB。提供桩 `libnixl_capi.so` 跑通 FFI 调用序列，用 bindgen 从 NIXL 头文件生成签名与手写声明比对。
- 待实测：矩阵全部用例的通过率与时长；标准：PR 子集 ≤5 分钟，nightly 全矩阵通过且 skipped 为 0。

### RC-45 [medium] mocks3 与 RustFS 1.1.0 语义不一致且不执行 IAM，“权限矩阵”与夹具都是自证
- 领域：EN
- 成员：OR-41, V-ENG-1-A4, V-ENG-2-A3, TS-3
- 根因与现状：mocks3 数据面只有 LIST/批量删除与对象级 GET/HEAD/PUT（`crates/kvs3-mocks3/src/api.rs:65`）：PUT 忽略 If-Match，multipart 四个操作缺失，键名规则少 4 类（`crates/kvs3-mocks3/src/rustfs_rules.rs:6`），没有 NoSuchBucket/SlowDownRead 与逐键删除错误，“保真样本”是 mock 自己的输出。它只接受一组凭据、不加载策略（`crates/kvs3-mocks3/src/api.rs:148`），harness 让引擎与 kvcat 共用同一 AK；所谓 IAM 矩阵是测试文件内的 Python 求值器，只检查手写路径（`tests/mocks3/test_mocks3.py:57`），断言的 meta 路径还是代码未使用的布局（`tests/mocks3/test_mocks3.py:131`）。
- 影响：RC-41 的全部缺口都因此漏过；kvcat 的 3 处 412 分支在任何层级都没有测试触发；mocks3 是 tier-1 的地基，偏差会让上层测试得出错误的“通过”。引擎有 10 个 rdma_put 单测对脚本化假 S3 覆盖了控制流，缺的是有状态语义与真实响应形状。
- 修复方向：同一组 S3 语义用例双后端运行：PR 跑 mocks3，nightly 跑真实 RustFS 1.1.0 容器，由真实响应自动生成夹具。mocks3 补 If-Match/If-None-Match 412、有状态 multipart、逐键错误注入与 RustFS 键名规则，并按 access key 加载 `deploy/iam` 策略（通配跨 `/`、先鉴权后查对象、404/403 规则、DeleteObjects 逐键报错）；harness 默认用实例与 kvcat 两个最小权限账号。路径矩阵改由 kvs3-common 的键注册表枚举，新增键族而无策略即失败。kvcat 的 412 分支加注入式单测。
- 待实测：双后端逐项对比状态码与响应体；标准：差异清单为 0 或全部登记豁免。

### RC-46 [medium] 没有模糊测试、sanitizer、并发模型检查、混沌与 soak，CI 没有定时触发
- 领域：EN
- 成员：G-ENG-10
- 根因与现状：仓库只有例子驱动的单测；没有 cargo-fuzz、proptest、Miri/ASAN/TSAN、loom，也没有计划要求的 CH-01…CH-11 混沌用例（`dev-docs/kvs3-dev-plan.md:1715`）、每晚 1 h soak 与 fuzz（`dev-docs/kvs3-dev-plan.md:1756`）；CI 只在 push 与 pull_request 触发（`.github/workflows/ci.yml:3`）。而引擎用裸指针直接写 vLLM 主层共享内存（`crates/kvs3-engine/src/slots.rs:35`），经 dlopen 调用 C API，并维护约 4,000 行手写 HTTP/1.1 客户端、SigV4、快照与 WAL 解码器；全仓 unsafe 约 95 处。
- 影响：越界、数据竞争、解析崩溃、锁中毒类缺陷没有自动发现手段，RC-82 与 RC-102 正属于可被直接捕获的类型；kvcat 宕机、存储黑洞（RC-79）、用量到 EW 等场景没有回归；长时间运行下的内存、fd 与任务增长没有度量。
- 修复方向：(1) cargo-fuzz 目标：HTTP 响应解析（含 Range/分块/截断）、LIST/Delete XML、SigV4、snapfmt、WAL/state 解码、kvcat 路由 JSON；PR 60 s，nightly 每目标 ≥10 CPU 分钟并持久化语料。(2) slots、presence、key 跑 Miri；引擎测试跑 ASAN/TSAN；control 与队列锁序用 loom。(3) tier-1 混沌套件实现 CH-01…CH-11（mocks3 故障规则加对真实 kvcat 的 kill -9/SIGSTOP）。(4) nightly 1 h soak，发布前 72 h。前提是 RC-40 先变绿。
- 待实测：首轮 fuzz 与 sanitizer 的发现数，soak 期间 RSS/fd/线程曲线；标准：已知崩溃为 0，1 h soak 的 RSS 斜率 <1%/h。

### RC-47 [medium] kvcat 指标与健康检查不足以值守：伪直方图 1024 样本后失效，无路由级指标，healthz 恒 ok
- 领域：EN
- 成员：G-ENG-07, A-EFFC-02
- 根因与现状：snapshot_build、reconcile、gc_delete 三个耗时指标声明为 histogram，实为 1024 条滑动窗口（`crates/kvs3-kvcat/src/state.rs:1036`）：`_count` 封顶 1024，`_sum` 不单调，没有 `_bucket`；快照计时不含 gather，失败的构建不计。`/metrics` 是约 30 个无标签全局标量，没有路由级请求数、状态码与时延，没有持久化失败计数、最近成功时间、WAL 积压、循环心跳与 build_info；持久化失败只打印 stderr（`crates/kvs3-kvcat/src/main.rs:331`）；`/v1/healthz` 恒返回 ok（`crates/kvs3-kvcat/src/api.rs:89`），只能说明加载已结束。默认部署存在。
- 影响：快照约 0.5–1 s 一次时 9–17 分钟即封顶，有积压时 gc_delete 约 128 s 封顶，`rate()` 随后恒为 0，与“构建饥饿”无法区分。持久化持续失败时 RPO 无界增长而无告警；各类锁内开销只能靠推测。
- 修复方向：换成固定分桶的原子累计直方图（应先于其他 kvcat 改造完成，否则前后数据不可比）。axum 中间件输出 `requests_total{route,code}` 与 `request_duration_seconds`。增加 persist 最近成功时间与错误计数、`wal_replay_truncated_total`、wal_segments/bytes、claims、frontier、pending_verify、failed_namespaces、loop 心跳、快照尝试/作废/失败与落后量、`build_info{version,commit}`。新增 `/v1/readyz`（状态已加载、最近一次 S3 成功、持久化未超期、锁未中毒）。
- 待实测：连续运行 24 h 后 `_count` 仍递增；注入 meta 桶写失败；标准：60 s 内 readyz 变红且告警可触发。

### RC-48 [medium] 引擎与调度线程的关键信号不可见：method_seconds 从不观测，21 个引擎指标在真实 vLLM 下被丢弃
- 领域：EN
- 成员：G-ENG-06
- 根因与现状：上游 vLLM 只为 lookup 按 tier 输出 sync_delay 直方图；`submit_load`、`submit_store`、`get_finished_jobs`、`on_new_request`、`get_stats` 没有任何度量，自己定义的 `method_seconds`（`python/kvs3/metrics.py:38`）与 `load_pred_over_actual` 从不 observe。真实路径只导出定义表中存在的引擎键（`python/kvs3/metrics.py:194`），21 个键被静默丢弃，含 `config_error`（`crates/kvs3-engine/src/lib.rs:1580`）、`pending_publishes_len`（`crates/kvs3-engine/src/lib.rs:1618`）、`none_hash_mismatch`、`switch_pending`、`frontier_counts_len`；累计量一律按 gauge 导出。引擎到 kvcat/S3 的 RPC 没有按操作的次数、错误与时延。默认部署存在。
- 影响：调度线程阻塞是该组件对推理最直接的风险，却只有 lookup 可见；IAM/凭据错误的唯一计数、publish 积压、NONE_HASH 不符与 RC-02 的表长都看不到；gauge 形式的累计量在重启后 `rate()` 失真。
- 修复方向：在 tier 各方法外层用 `perf_counter_ns` 计时，按方法聚合为 µs 级分桶直方图，每次调用只读两次时钟并做一次累加。引擎累计量改为按增量上报的 counter（命名加 `_total`），状态量保持 gauge；为每个 kvcat/S3 操作导出 `requests_total{op,result}` 与 `request_seconds{op}`。增加一致性单测：`stats_map` 的每个键必须在定义表或显式忽略清单中。
- 待实测：真实 vLLM 0.35.0 下抓取 /metrics 核对键集合；标准：丢弃键为 0，计时自身开销 <0.2 µs/次。

### RC-49 [medium] 告警规则、看板与 SLO 记录规则全部缺失，且部分计划中的 SLO 用现有指标无法计算
- 领域：EN
- 成员：G-ENG-09
- 根因与现状：开发计划把“指标定义、Grafana 看板 JSON、告警规则、运维手册”列为交付物 D7（`dev-docs/kvs3-dev-plan.md:119`），G3 准入要求告警与看板上线；仓库内只有运维手册，没有任何规则或看板文件。多条指标缺数据来源：S6 依赖模板下恒为 0 的 `dwpd_24h`（`dev-docs/kvs3-dev-plan.md:1913`，RC-83）；P1 告警中的 NONE_HASH 不符未导出、宽限违例恒为 0（`dev-docs/kvs3-dev-plan.md:1901`，RC-48、RC-70）；kvcat 没有请求级指标可用于可用性 SLO（RC-47）。“调度步 p99”中 lookup 部分可用上游直方图。
- 影响：部署方需自己从指标名反推阈值，P1 级条件只能人工查看；没有记录规则就无法用错误预算约束发布，也无法证明可用性目标。
- 修复方向：在 `deploy/observability/` 提交 Prometheus 告警与记录规则（含 for、severity、runbook_url）和四组看板 JSON（收益、链路、正确性、健康）；CI 用 `promtool check rules` 与 `promtool test rules` 做单测。每条告警对应 ops-runbook 小节与一次演练记录；SLO 采用多窗口多燃烧率告警。先补齐上述缺失指标再写规则，避免恒绿的假告警。
- 待实测：对每条 P1/P2 告警做一次故障注入演练；标准：全部触发且误报 <1 次/周。

### RC-50 [medium] 日志是无级别、无关联 ID 的 eprintln，错误路径逐对象不限流且经阻塞管道输出
- 领域：EN
- 成员：G-ENG-08
- 根因与现状：kvcat 与引擎非测试代码约 112 处 `eprintln!/println!`，没有级别、时间戳与统一字段，不记录 S3 请求 ID，也不向 kvcat 传递关联 ID。GET 遇 401/403 时每对象打印一次并同步重读凭据、重建 S3Store 连接池（`crates/kvs3-engine/src/get.rs:560`、`crates/kvs3-engine/src/lib.rs:1736`）；report 失败分支既无日志也无指标（`crates/kvs3-engine/src/lib.rs:2875`）；statvfs 与记账用量相差 >5% 时每个 GC tick 打印同一告警（`crates/kvs3-kvcat/src/gc.rs:421`）。Docker 形态下 stderr 经 tee 管道落盘（`deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:47`）。计划要求的结构化日志未实现。
- 影响：一次失败的 GET 无法从 vLLM 请求追到引擎 job、S3 请求与 kvcat 的 claim/verify，16–100 实例下不可排障；多模型共用存储机时每分钟 12–120 行重复告警淹没真正的错误；管道写阻塞会停住 tokio worker 或调度线程（是否发生取决于部署）。
- 修复方向：引入 tracing 与 JSON 输出，经有界非阻塞 appender（溢出计数而不阻塞）；级别可由环境变量调整。错误事件按（事件类型, 键类）令牌桶限频并附被抑制条数。生成 vLLM req_id 哈希加 job_id，随 kvcat 请求头与 S3 请求传递，非 2xx 时记录 `x-amz-request-id`。凭据重载按 mtime 或令牌桶限频且不丢弃连接池；熔断变化、miss-only 原因、栅栏、410 重拉、kvcat 失联与恢复列为必记事件。
- 待实测：注入 403 风暴与磁盘写满，测日志速率与 GET 时延；标准：≤10 行/s/事件，数据面 p99 不变。

### RC-51 [medium] 交付的部署形态中 vLLM 进程无人监管：PID 1 是空转的 hold，无健康检查、无自动重启、日志每次启动清空
- 领域：EN
- 成员：G-ENG-12
- 根因与现状：仓库只为 kvcat 与 RustFS 提供 systemd 单元。镜像默认 `CMD ["hold"]`（`deploy/docker/Dockerfile:123`），只回收子进程并转发信号，vLLM 由 `docker exec -d … kvs3 serve` 启动（`deploy/docker/README.md:122`），`--restart unless-stopped` 只会重启 hold；裸机形态用 nohup。镜像没有 HEALTHCHECK；`kvs3-serve` 每次启动截断日志（`deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:46`），运行期间无限追加、无轮转。按文档部署即为此形态。
- 影响：EngineCore 因 OOM、PanicException（RC-82）或驱动错误退出后实例一直下线，恢复时间等于人工响应加模型加载；崩溃现场日志在重启时被清空；日志写满卷后还会触发管道阻塞（RC-50）。
- 修复方向：提供受监管的部署工件：vLLM 实例的 systemd 模板单元（`Restart=on-failure`、`ExecStartPre` 运行完整校验、就绪探测），以及 Kubernetes 清单或 Helm chart（liveness/readiness、资源与 /dev/shm、preStop 先 drain）。镜像提供前台模式：`kvs3 serve` 作为 PID 1 并 exec vllm，加入 HEALTHCHECK。日志改为追加加轮转，或直接输出 stdout 交给运行时，保留崩溃前日志。文档中缺失的启停脚本（RC-60）以这些工件替代。
- 待实测：`kill -9` EngineCore 与 OOM 注入；标准：自动拉起，恢复时间 ≈ 模型加载时间 +10 s，崩溃前日志可取回。

### RC-52 [medium] Docker 构建链路不在任何门禁内，根 `.dockerignore` 对实际构建无效
- 领域：EN
- 成员：OR-36
- 根因与现状：CI 只有 fmt、clippy、test、maturin、pytest 与 wheel 冒烟，没有任何步骤构建镜像或检查脚本。`build-image.sh` 在 `.build/docker/context` 手工拼装上下文并以其为构建根（`deploy/docker/build-image.sh:200`），根目录 `.dockerignore` 不会被读取；其模式（如 `*.whl`，`.dockerignore:8`）也只匹配上下文根层，把它拷进拼装目录同样是空操作。Dockerfile 依赖拼装出的 `src/` 布局（`deploy/docker/Dockerfile:47`），不能脱离脚本直接构建。
- 影响：镜像是交付载体，上下文拼装、`--locked` 编译、wheel 校验的任何回归只能在人工构建时暴露；失效的忽略文件给出“敏感文件已排除”的错误安全感。没有运行时后果。
- 修复方向：删除根 `.dockerignore`，或由脚本在拼装目录生成专用忽略文件，并在构建前断言上下文内容（不得出现 .git、*.so、凭据样文件）。CI 分两层：每个 PR 跑 `bash -n`、shellcheck、hadolint，用 CI 产出的 wheel 跑 `verify_wheel.py`，并只构建到 builder/export 目标；完整 runtime 镜像加冒烟放 nightly 的自托管或大盘 runner。runtime 阶段安装前校验产物哈希（与 RC-54 一并实施），输出镜像 digest 与 SBOM。
- 待实测：用 `docker manifest inspect` 测基础镜像压缩体积，判断托管 runner 是否可行；标准：PR 层 ≤10 分钟，nightly 完整构建通过率 ≥99%。

### RC-53 [medium] 工具链与构建工具未固定：CI 与镜像用不同编译器，wheel 构建不带 `--locked`
- 领域：EN
- 成员：OR-29
- 根因与现状：没有 `rust-toolchain.toml`，workspace 未声明 `rust-version`；CI 用浮动 stable（`.github/workflows/ci.yml:13`），镜像固定 1.98.0（`deploy/docker/Dockerfile:2`），按发布节奏推算已相差 2–3 个版本。rustup 经 curl 管道安装、无校验和（`deploy/docker/Dockerfile:33`）；maturin 在三处都是范围版本；apt 包未固定；`--locked` 全仓只出现一次（`deploy/docker/Dockerfile:50`）。镜像路径上锁文件由这一次 `--locked` 实际兜住，真正无保护的是 CI：锁文件过期的提交会在 CI 通过、到镜像构建才失败。actions 以 `@v4/@v5/@stable` 引用。
- 影响：构建不可复现，二进制差异难以归因；已有可观察后果：仅新增文档的提交在 clippy 步骤失败（RC-40）。
- 修复方向：`rust-toolchain.toml` 与镜像同值，workspace 声明 `rust-version`；clippy、test、maturin 全部加 `--locked`。actions 以 commit SHA 固定并由 Dependabot 更新；builder 改用带 digest 的预制构建镜像（内含固定的 rustup、rustc、maturin），日常构建不联网取工具。pip 构建依赖用带哈希约束文件；设置 `SOURCE_DATE_EPOCH` 与 `--remap-path-prefix` 向可复现构建靠拢。另设每周非阻塞 canary 跟踪最新 stable 的新 lint。
- 待实测：在 CI 与镜像日志中记录 rustc/cargo/maturin 版本，并人为使锁文件过期；标准：两侧版本一致，过期锁文件在 CI 即失败，同一提交两次构建的 wheel 内容哈希一致。

### RC-54 [medium] 发布产物无法溯源到源码：镜像内 `__build_id__` 必为 unknown，provenance 清单不能自证
- 领域：EN
- 成员：OR-28, V-ENG-2-A5
- 根因与现状：`build.rs` 只执行 `git rev-parse --short HEAD`，失败即回落 `unknown`（`crates/kvs3-engine/build.rs:23`），不读任何环境变量；`build-image.sh` 拼装的上下文没有 `.git`（`deploy/docker/build-image.sh:177`），也不传 build id，因此默认镜像内的 build id 必为 unknown。清单与 label 只有版本、base digest、built_at 与三个 sha256，没有提交号；`--prebuilt` 产物也被记为同一 `rust_version` 且无来源标记（`deploy/docker/build-image.sh:229`）；builder 导出的 SHA256SUMS（`deploy/docker/Dockerfile:56`）从未被比对。单测断言 build id 不为 unknown（`crates/kvs3-engine/src/lib.rs:4746`），在无 `.git` 的源码包上必失败。短哈希且无 dirty 标记。
- 影响：回滚、事故定位、基准归因与滚动升级期间的版本混跑都无法核对；事故时清单可能给出错误的编译器版本。不影响运行时行为。
- 修复方向：`build.rs` 优先读 `KVS3_BUILD_ID` 与 `SOURCE_DATE_EPOCH` 并声明 `rerun-if-env-changed`；发布构建在未注入时直接失败，仅测试构建允许 unknown。提交号用完整 40 位加 `-dirty`，写入 OCI label 与清单，并在镜像内读取比对；清单增加 `artifact_source`，脚本与 runtime 阶段执行 `sha256sum -c`。kvcat、mocks3 增加 `--version`，kvcat 暴露 `build_info`，引擎 register 上报 build id。用 buildx provenance/SBOM 并签名替代手写清单。
- 待实测：默认脚本构建后读取镜像内 `__build_id__()`；标准：等于 HEAD 的 40 位提交，无 `.git` 目录下 `cargo test` 通过。

### RC-55 [medium] 发布合规与版本治理缺失，`--prebuilt` 可把旧提交的同版本 wheel 打进镜像
- 领域：EN
- 成员：OR-30
- 根因与现状：声明 Apache-2.0（`Cargo.toml:13`）却没有 LICENSE、CHANGELOG 与 SECURITY 文件，pyproject 没有 license 与 classifiers。版本号 0.1.0 硬编码在 5 个文件 8 处，构建脚本还直接断言该值（`deploy/docker/build-image.sh:117`）。`verify_wheel.py` 只做形状检查，不读 METADATA 内容（`deploy/docker/scripts/verify_wheel.py:43`）；`--prebuilt` 取 dist 下通配的最后一个 wheel（`deploy/docker/build-image.sh:133`）与 target/release 下现成的 kvcat/mocks3，不核对来源；镜像内用 zipfile 展开（`deploy/docker/Dockerfile:97`），`Requires-Python` 不被任何环节强制。
- 影响：法务与下游无法合规使用；旧提交的同版本产物可进入镜像且与新构建无法区分，但只在运维显式使用 `--prebuilt` 时发生；升一次版本要改 8 处。
- 修复方向：以 workspace 版本为唯一来源：pyproject 用 dynamic version 由 maturin 取 Cargo 版本，`__version__` 改为 `importlib.metadata` 读取，Dockerfile 与脚本从 `cargo metadata` 推导，加一致性测试，发布由 tag 驱动。`--prebuilt` 必须校验 wheel 的 build id 等于当前 HEAD（依赖 RC-54），否则默认拒绝；`verify_wheel.py` 解析 `Requires-Python` 并校验 RECORD 哈希。补 LICENSE/NOTICE、CHANGELOG、SECURITY 并随 wheel 与镜像分发。
- 待实测：在 dist/ 放一个旧提交构建的同版本 wheel 执行 `--prebuilt`；标准：构建被拒绝并指出 build id 不符。

### RC-56 [medium] 没有依赖漏洞与许可证扫描、更新机器人与 SBOM，锁文件已命中一条公开通告
- 领域：EN
- 成员：OR-49
- 根因与现状：仓库没有 cargo-deny/cargo-audit/pip-audit、Dependabot、SBOM 与安全策略文件。Cargo.lock 有 130 个包，锁定的 pyo3 0.23.5（`Cargo.lock:672`，约束见 `Cargo.toml:38`）落在 RUSTSEC-2025-0020 受影响范围，修复版本 ≥0.24.1；引擎未调用受影响函数，属不可达，但任何通告门禁都会报出。其余 129 个包未逐一对照。Python 侧没有任何锁定的依赖清单。
- 影响：引擎运行在推理进程内并解析网络输入，新披露的漏洞无人知晓；RustFS 上游已有四类 deny 配置可直接参照。唯一已核实的通告不可达，因此不到 high。
- 修复方向：把 pyo3 升到 ≥0.24.1 并回归 FFI——升级会触及 `failures` 等 getter 的类型映射，应与 RC-64 的显式导出一起做。cargo-deny 覆盖 advisories、licenses、bans、sources 四类（yanked=deny），PR 与每日定时各跑一次并列入 required check。二进制用 cargo-auditable，镜像构建后用 trivy 或 grype 扫描并生成 SBOM；pip 构建依赖用带哈希约束文件并跑 pip-audit；Dependabot 覆盖 cargo、github-actions、docker。SECURITY.md 写明渠道、受支持版本与高危修复时限（如 7 天）。
- 待实测：`cargo audit` 与 `cargo deny check` 的命中数、镜像扫描的高危数；标准：未豁免命中为 0，新通告 24 h 内出现在 CI。

### RC-57 [medium] “100% 覆盖率”只统计 Python unit 加 FakeEngine，Rust 覆盖率从未测量
- 领域：EN
- 成员：OR-31
- 根因与现状：覆盖率门禁只跑 `pytest tests/unit`（`.github/workflows/ci.yml:40`），被测对象是 `python/kvs3` 的 22 个文件 4,637 行，unit 层把 `_native.Engine` 换成 FakeEngine（`tests/conftest.py:341`），因此不含任何 Rust 代码，也不含 contract/engine/e2e 层；该步骤在 CI 执行 13 次、失败 13 次，“100%”只能是本地数字。Rust 侧 46 个 .rs 文件约 44,649 行（含测试）、367 个测试属性（7 个 ignore）没有任何覆盖率工具，而计划要求 `python/kvs3` 与 `crates/` 行覆盖率都 ≥80%（`dev-docs/kvs3-dev-plan.md:1755`）。
- 影响：数据面与 kvcat 的回归没有覆盖率保护，“100%”的说法容易让人误以为整体已被覆盖。属度量口径与门禁缺口，影响有界。
- 修复方向：前提是 RC-40 变绿。Rust 用 `cargo llvm-cov nextest` 按 crate 设基线并采用只升不降的棘轮，对 slots、verify、sigv4、WAL、GC、HTTP 响应解析设更高地板（如行覆盖率 90%）；Python 用 coverage 并行模式跨 unit/contract/engine/e2e 合并，同时报告“unit-only（FakeEngine）”与合并后两个口径；README 与文档改用合并口径。模糊测试与 sanitizer 由 RC-46 承担，不在此重复。
- 待实测：装好 numpy 后的 Python 真实覆盖率与各 crate 行/分支基线；标准：基线入库，任何 PR 不得使任一 crate 下降超过 0.2 个百分点。

### RC-58 [medium] 文档声称的真机与 benchmark 验证在仓库内没有任何可追溯证据
- 领域：EN
- 成员：OR-32
- 根因与现状：`docs/install-deploy.md:3` 称包含 2026-12-21 的真实 vLLM e2e 与 benchmark 验证，README 指向该文档（`README.md:45`）；仓库内对应的报告、日志与结果文件数为 0，基准脚本把输出写到被忽略的目录（`.gitignore:9`），tests/real 默认全 skip 且启用后无法通过（RC-42）。`dev-docs/R3_PROFILE_2026-12-23.md:8` 有一段真机 A/B 数字，但没有 commit、镜像 digest、命令与原始日志，两处文档的真机模型还不一致；实测 RustFS 为 1.0.7，方案基线是 1.1.0。
- 影响：声明的验证日期早于有记录的全部 14 次 push，其后的 RDMA、kvcat WAL、segment 合并等没有可追溯的真机记录；与 RC-43 叠加后，当前没有任何可核验的真实环境或性能证据。
- 修复方向：nightly 真机任务自动生成 `docs/reports/<日期>-<commit>/`：manifest（commit、wheel sha256、镜像 digest、vLLM/RustFS 版本、硬件、命令行）、指标摘要（TTFT p50/p99、命中率、GET GB/s、调度步 p99）与脱敏日志节选，作为发布门禁记录。文档中每句“实测/tested”必须链接到具体报告；CI 文档检查在报告缺失或其 commit 落后 HEAD 超过设定数量的数据面提交时失败。汇总 JSON 入库，原始大文件作为 artifact 归档并设保留期。
- 待实测：无（验收为 nightly 产出带 commit 的报告并通过文档检查）。

### RC-59 [low] 配置没有跨语言单一 schema：未知字段吸收、枚举与 NaN 未校验、文档字段在 Python 层被拒
- 领域：EN
- 成员：OR-24, V-CODE-2-A5
- 根因与现状：生产配置由 Python `TierConfig` 严格解析后经 `to_json` 传给 Rust，而 Rust `EngineConfig` 忽略未知字段；`to_json` 会发送 6 个引擎未声明的顶层键（如 `python/kvs3/config.py:308`），直接加 `deny_unknown_fields` 会使每次启动失败。已发生的漂移：`write_burst_bytes` 在文档（`docs/config-reference.md:165`）与 Rust（`crates/kvs3-engine/src/config.rs:128`）都支持，Python 键集合却没有（`python/kvs3/config.py:41`），按文档配置会启动报错；`prefix_closed` 声称可关闭但 L3 无条件执行。范围判断对 NaN 恒为 False（`python/kvs3/config.py:92`）。kvcat 不校验 `write_meter_source`、`verify_max_queue=0` 与浮点有限性。R4 所称“空 endpoints 运行时 panic”不成立：4 个调用点都有保护。
- 影响：多数在启动期 fail-closed 但报错不可读；写突发量不可调，引擎恒用自动值（4 GiB 加等量透支）。默认部署不触发。
- 修复方向：以 Python schema 为唯一权威并带 `schema_version`，`to_json` 只输出引擎消费的字段，之后 Rust 侧再加 `deny_unknown_fields`、非空与上界校验。CI 用构建出的 wheel 做键集合一一对应的契约测试，并与 `docs/config-reference.md` 互校；`write_burst_bytes` 补齐转发，`prefix_closed` 删除。`_get_float` 加 `math.isfinite`，`json.dumps(allow_nan=False)`；kvcat 补枚举与下限校验并提供 `--check-config`。
- 待实测：无（契约测试即可判定；标准：两侧键集合差集为 0）。

### RC-60 [low] 文档与模板同代码漂移且无机器校验：WAL 命名、meta 布局、缺失脚本、回环监听
- 领域：EN
- 成员：OR-46, OR-35, R2-26, G-ENG-14, V-ENG-1-A5
- 根因与现状：第二轮列出的 9 项已同步，同类漂移以新形式存在：4 份文档 6 处仍写单对象 `wal-latest.zst`（如 `docs/ops-runbook.md:77`）；`docs/architecture.md:192` 称“全部校验通过后才写槽位”，实际是流式写入后再比对摘要；`docs/migration-r3.md:12` 与 IAM README 描述的 meta 布局代码未实现；`docs/install-deploy.md:350` 等 7 行引用 5 个不存在的脚本或文件，`docs/config-reference.md:392` 列出 4 个无实现的 `KVS3_RELAY_*`；kvcat 模板监听回环而 vLLM 模板指向跨主机地址（`deploy/kvcat/kvcat.toml:5`）；tier2_check 的 lockless 断言与 rustfs.env 相反。模板从未被真实解析器测试（`tests/contract/test_deploy_contract.py:14` 只断言键存在）。`get.rs` 的注释与实现一致，R4 对它的指摘不成立。
- 影响：误导排障与首次部署（“启动成功但冷层静默不可用”）；模板或结构体任一侧改名会让默认部署启动失败而测试不报警。没有运行时数据风险。
- 修复方向：以代码为准同步文档。中继内容移入“开发者测试环境”附录，正文改用仓库内可执行命令；键布局常量生成文档片段（与 RC-41 的注册表合并）。CI 增加检查：文档中的仓库路径、脚本名、环境变量必须存在；Rust 测试用 `include_str!` 解析 kvcat.toml，pytest 对 `deploy/vllm/*.json` 逐个跑 lint 与 `TierConfig.parse`；lint 增加跨文件检查（catalog_url 与 listen、桶名、令牌）；提供单机与跨主机成对模板。
- 待实测：无（CI 文档与模板检查通过即可判定）。

### RC-61 [low] 超大单体文件、crate 级 dead_code 豁免与重复 helper
- 领域：EN
- 成员：OR-50
- 根因与现状：engine `lib.rs` 11,710 行、`gc.rs` 2,998、`snapshot.rs` 3,074、`state.rs` 3,687、`http1.rs` 4,002 行，内嵌测试合计 14,176 行。4 个 crate 根（分属 3 个 package）带 `#![allow(dead_code)]`（`crates/kvs3-engine/src/lib.rs:1`、`crates/kvs3-kvcat/src/main.rs:1`），掩盖了真实死代码：`verify_get`（`crates/kvs3-engine/src/verify.rs:40`）与 `pick_next_read` 只被各自单测调用，生产路径由 `validate_kv_headers` 与 `select_next_job` 替代，即部分单测在验证不在用的实现。`constant_time_eq` 另有重复实现（`crates/kvs3-kvcat/src/api.rs:46`）。
- 影响：纯可维护性问题，没有运行期影响；会拖慢评审与编译，并让人误判测试覆盖。
- 修复方向：先把各大文件的 `mod tests` 原样外移为子模块文件（纯移动、单独提交），再按 ffi、dispatcher、control、publish 拆 engine `lib.rs`，拆分须与 RC-12、RC-04 的改造协调，避免冲突。去掉 crate 级豁免，让 CI 已有的 `clippy -D warnings` 生效。删除 `verify_get`、`pick_next_read`、`parse_url_parts` 并把测试改为覆盖在用实现；`constant_time_eq` 只在 kvs3-common 保留一份。
- 待实测：去掉豁免后的 dead_code 告警数与外移前后的增量编译时间；标准：告警为 0，增量编译不变慢。

## CS 正确性与数据安全

### RC-62 [high] model_fp 不绑定权重内容且占位值能通过运行时：同名原地换权重后静默复用旧权重的 KV
- 领域：CS
- 成员：A-ENG-01, G-ARCH-08, A-ENG-02
- 根因与现状：`compute_fingerprint` 默认只含 revision 字符串、index 哈希、分片名与大小、量化与 rope 等，不加 `--full-hash` 就不读任何权重内容（`python/kvs3/tools/fingerprint.py:33`），而全部文档示例固定用 `--revision local`（`docs/install-deploy.md:118`）。同架构、同分片方式的新权重因此得到相同 model_fp，命名空间其他字段也不随权重变化；文档要求“换权重必须更换 model_fp”（`docs/install-deploy.md:411`），照做得到的仍是原值。五个模板共用的占位指纹格式合法，`TierConfig.parse`（`python/kvs3/config.py:482`）与启动前 lint 都放行，只有 configure 会拒绝（`python/kvs3/tools/configure.py:962`）。触发条件是名称或路径不变而权重改变，或漏改占位值；`weights_epoch=static`（模板默认）下没有其他防线。
- 影响：新实例加载旧权重算出的 KV（反之亦然），推理输出静默错误，xxh3 与 MAC 都无法发现。滚动更新期间新旧实例共用命名空间，不受 TTL 影响；durable 对象长期有效；后果属 critical 类，因需运维操作才触发而定为 high。
- 修复方向：(1) 指纹默认绑定内容：每个 safetensors 分片取 header 加固定偏移抽样块做秒级哈希（全量哈希可缓存旁路文件）；revision 为常量且未启用内容摘要时报错。(2) tier 初始化时用同一算法重算并与配置比对，不一致即 miss-only 并告警；register 携带权重摘要由 kvcat 校验。(3) 占位值改为不合法格式，`parse` 直接拒绝，lint 与 configure 共用同一规则集。(4) 更正文档流程。必须先于 RC-63 落地：对象寿命变长会放大该问题。
- 待实测：同架构不同权重的两个目录比较指纹，以及 70B 模型抽样耗时；标准：指纹与 ns_id 必不相同，抽样 ≤10 s，模板原样启动必失败。

### RC-63 [high] 默认映射把 auto/session 写成 temp，kvcat 按写入时间 300 s 过期：默认部署的冷层只是 5 分钟缓存
- 领域：CS
- 成员：G-ENG-02, G-CODE-02, V-CODE-1-A01, G-ARCH-02, V-ARCH-A1
- 根因与现状：引擎与 Python 两侧默认 `auto/session → temp`（`python/kvs3/config.py:48`、`crates/kvs3-engine/src/config.rs:108`），kvcat 默认 `temp_ttl_s=300`（`crates/kvs3-kvcat/src/config.rs:24`）；没有可信 hint 的请求都是 auto 类，无网关时 100% 的写入都是 temp。GC 每 tick 把 `t_store` 满 300 s 的对象墓碑化（`crates/kvs3-kvcat/src/gc.rs:477`），约 5 s 后物理删除：访问不续期，同内容重发布也不更新 `t_store`，不看水位，也不看是否仍有子 chunk，因此链头最先过期，与水位淘汰的叶子优先相反。未配置 `temp_bucket` 时仍按主桶的 EC 与落盘成本写入。这是有文档的默认值，但违背项目自己的设计（预期保留约 29 h），模板、lint、configure 与 e2e 都没有护栏。默认与模板部署必现。
- 影响：稳态存量 ≤ 0.996 GB/s×305 s ≈ 304 GB，约为裸容量的 0.2%，水位 LRU 永不触发；复用间隔 >5 分钟的前缀命中率为 0；持续使用的热前缀每约 305 s 被删除、重算、重写一次（100 GB 热集合即 28 TB/天，占写预算约 33%）。
- 修复方向：默认 `durability_by_class={}`（全 durable），容量交给水位加叶子优先 LRU；temp 只在两侧都显式配置 `temp_bucket` 时启用（由 RC-66 的握手校验）。保留 temp 时 TTL 按 `max(t_store, t_access)` 滑动、只过期叶子、默认提到小时级并可按类配置，命中达阈值提升为 durable。模板显式写出该策略，补契约测试与按类过期、过期后重写指标。前置：RC-62、RC-25、RC-26（目录变大后立即触发）；启用 segment 时还需 RC-31。
- 待实测：按模板部署写入后 10 min/1 h 复用的命中率与每日写入量，对比 temp 与 durable；标准：容量低于 lw 时 1 h 后命中率 ≥95%。

### RC-64 [high] 真实引擎的 Completion.failures 是 bytes，Python 只认 list/tuple：正常 skip 全部被报成层失败
- 领域：CS
- 成员：G-EFFD-01, R2-11, I-3
- 根因与现状：`Completion.failures` 为 `Vec<u8>`（`crates/kvs3-engine/src/lib.rs:3392`），在 pyo3 0.23.5 下转成 Python `bytes`；`_completion_failures` 只接受 list/tuple（`python/kvs3/vllm_tier.py:109`），真实引擎的全部失败码因此退化为 FAIL_TRANSIENT，而它属于 `_BAD_LAYER`（`python/kvs3/vllm_tier.py:43`）。busy、tombstoned、预算不足、claim 超时等正常 skip 都以 `success=False` 上报，作业内 1 个键被跳过即整个作业记失败；load 侧的截止期识别同样永不成立。单测与引擎测试使用 list 型 mock，所以没有暴露。模板的 `failure_threshold=3`（`deploy/vllm/llama31-70b.json:25`）把它放大为背压。默认与模板部署必现。
- 影响：连续 3 次 skip 即误跳闸：EMA 被置为 0.2 s/MiB，约 0.83 s 内 100% 丢弃级联写入，约 6 s 后才退出；0 字节的成功作业不清零失败计数，之后任何一次 skip 会立即再次跳闸。多实例同写热前缀、kvcat 停顿 ≥1 s、写预算边缘都会触发；`store_jobs_total` 与 `load_deadline_total` 失真，γ 反馈失效（RC-08）。
- 修复方向：引擎把 failures 显式导出为 list，或 Python 同时接受 bytes/bytearray；Completion 增加 outcome、queue_seconds、service_seconds，截止期判定改用 outcome。模板去掉 `failure_threshold`，层健康交给引擎写熔断。必须补用真实 `_native` 运行的契约测试：busy/tombstoned、预算拒绝、claim 超时应为 `success=True` 且 `transfer_bytes==0`；截断应使 `load_deadline_total` 加 1。
- 待实测：真实 vLLM 加两实例同写同一前缀，统计修复前后的误跳闸频率；标准：仅由 skip 引起的背压次数为 0。

### RC-65 [high] fenced 用“发生过 drain”代表“权重已更换”：既会误放行旧权重，也会误关闭正常实例
- 领域：CS
- 成员：G-CODE-04, A-CODE-02, R2-28
- 根因与现状：fenced 模式下每次 `drain_jobs` 都调用 `fence()`（`python/kvs3/vllm_tier.py:692`），记录 `drained_for` 为当前观察到的 epoch（`crates/kvs3-engine/src/lib.rs:4270`）。误放行：未配置 `weights_version_file` 时，观察到新 epoch 之后的任意一次 drain 就满足切换条件（`crates/kvs3-engine/src/lib.rs:3200`）；进程启动直接采用当前 epoch，不校验本地权重（`crates/kvs3-engine/src/lib.rs:2081`）；文档称版本文件必填，但解析与 lint 都不检查，其路径还被算入 ns_id（`python/kvs3/namespace.py:93`）。误关闭：sleep/wake 或前缀缓存重置后 fenced 保持为真，心跳只在 epoch 变新时解除（`crates/kvs3-engine/src/lib.rs:2716`）。仅影响 `weights_epoch=fenced`，模板为 static，lint 标为受限。
- 影响：误放行时跨权重读写 KV，输出静默污染，污染对象留在新 ns 被全舰队命中，直到下一次 bump；误关闭时该实例冷层在进程剩余生命周期内关闭，唯一在线恢复手段 bump 会作废全舰队缓存；版本文件路径不一致使 ns 分裂、跨实例命中为 0。
- 修复方向：把权重就绪改为显式状态：fenced 强制要求 `weights_version_file` 或 `set_weights_version()`，`parse` 拒绝缺失；启动与切换都校验本地版本与目标 epoch 绑定的版本一致，不一致保持 fenced。drain 只置临时栅栏：版本未变且 kvcat epoch 等于本地 epoch 时，下一次心跳即解除。ns 字段使用权重指纹或版本，移除版本文件路径。补两组测试：bump 后未换权重的实例 drain 仍保持 fenced；同 epoch 下 drain 后恢复。
- 待实测：两实例滚动换权重，期间插入 sleep/reset 与旧版本重启；标准：跨权重命中为 0，同 epoch drain 后 2 s 内恢复 read_ready。

### RC-66 [high] register 不校验桶等跨进程配置：bucket 绑定校验是死代码，模板把多个模型桶指向同一 kvcat
- 领域：CS
- 成员：OR-12, OR-38, R2-31
- 根因与现状：引擎在 descriptor 顶层发送 `bucket`（`crates/kvs3-engine/src/lib.rs:1931`），但 kvcat 的 `Descriptor` 没有该字段、反序列化时静默丢弃（`crates/kvs3-common/src/ns.rs:75`），校验代码却去读 `fields["bucket"]`（`crates/kvs3-kvcat/src/state.rs:2046`），真实路径上永不进入：错桶实例得到 200 并正常写入，而 kvcat 的删除、verify、reconcile 都打到自己的桶。5 个模板涉及 4 个桶却共用同一 catalog_url，按模板部署两个模型即触发。`temp_bucket` 两侧各自配置、协议不交换（`crates/kvs3-kvcat/src/state.rs:127`），单侧配置即错配，默认都为空不触发。文档与 lint 只有离线检查，且须同时传入多份配置。
- 影响：错桶对象约 5 分钟后从目录消失，但本体永不删除；泄漏速率等于写入速率，上界约 10.8 TB/天/实例，按写预算约 29 h 写到 hw。此后 GC 只能淘汰桶正确的模型且永不收敛，两个模型的冷缓存都被清空，直到 ew 全局停写；kvcat 配了 temp_bucket 而引擎没配时，主桶对象同样永不释放。
- 修复方向：给 `Descriptor` 增加带 `serde(default)` 的顶层 `bucket` 并在 register 校验，不一致返回 409；不要放进 `fields`，否则会改变 ns_id。握手扩展为 kvcat 下发权威配置（bucket、temp_bucket、meta 桶、temp TTL、row_bytes、格式版本与能力位），引擎比对不一致即 config_error 并拒绝写入。取舍：优先让单个 kvcat 把 bucket 作为 namespace 的一等属性，保留容量、链路与写预算的单点仲裁；若坚持每桶一个 kvcat，必须同时下发配额（RC-84）。补真实二进制的错桶用例与模板一致性契约测试。
- 待实测：引擎桶 B、kvcat 桶 A 的注册与写入；标准：修复后返回 409、写入被拒，两桶对象数不再单向增长。

### RC-67 [high] segment chunk 的 absent/corrupt 复核查的是 legacy 键：404 恒被当作确认，单个读实例即可批量删除健康段
- 领域：CS
- 成员：OR-20, G-CODE-07, R2-07
- 根因与现状：kvcat 复核用 key 推导 `kv/…` 对象键（`crates/kvs3-kvcat/src/gc.rs:202`），segment chunk 没有这个对象，HEAD 必得 404 即 `Some(true)`（`crates/kvs3-kvcat/src/gc.rs:129`），所以段 404、行长不符、`seg_xxh3`、`seg_mac` 四类上报全部无条件确认。引擎对 range GET 的任何 404（含 NoSuchBucket）都上报 absent（`crates/kvs3-engine/src/get.rs:1088`），MAC 不符按 corrupt 上报（`crates/kvs3-engine/src/get.rs:1051`）。于是 MAC 密钥滚动不一致、temp 桶配错或本机数据损坏的单个读实例，会把读到的每个健康 chunk 送去墓碑；同样故障落在 legacy 对象上会被正确驳回。现有单测还固化了该错误语义。前提为启用 segment（默认关闭）；R2-07 的主问题已修，残留即此。
- 影响：复核上限 64 行/s，即 23 万 chunk/小时、约 4.4–4.8 TB/小时逻辑数据；durable 60 s、temp 5 s 后物理删除，不可恢复。这是第一轮 C-1/C-2 在 segment 路径上的回归。
- 修复方向：PendingVerify 携带 seg/seg_off/len/xxh3；同批按 (bucket, seg) 去重后 HEAD：404 且桶存在才确认该段的全部上报行，200 且长度覆盖则驳回 absent；corrupt 才对该行做限速 Range GET 并重算 xxh3。MAC 类失败不作为删除依据；引擎侧区分 NoSuchKey 与 NoSuchBucket。应用结果时在写锁内比较放置未变；按上报实例的驳回率隔离异常上报方并告警。替换现有单测断言。须与 RC-68 同批，且先于放开 `seg/*` Delete（RC-41）。
- 待实测：两实例配置不同 mac_key 与错误 temp_bucket 读同一 segment；标准：健康行墓碑数为 0，真实缺失段一次 HEAD 确认全部行。

### RC-68 [high] segment 读能力绑在写开关与 HTTP 模式上：灰度、回滚或混用 RDMA 的实例会把健康行判为缺失
- 领域：CS
- 成员：A-CODE-01, G-ARCH-07
- 根因与现状：segment 读只在本实例 `segment_max_chunks>=2` 且 transport 为 http 时启用（`crates/kvs3-engine/src/get.rs:752`），而 delta 与快照不区分键的存放形式（引擎应用时只保留 key，`crates/kvs3-engine/src/lib.rs:2505`）。目录里一旦有 segment chunk，任何未开开关或处于 get/rdma 模式的实例都会判 HIT，再用 legacy 键 GET 得 404 并上报 absent（`crates/kvs3-engine/src/get.rs:678`），经 RC-67 的无效复核墓碑并广播，末引用消失后整段删除。不需要任何配置错误或硬件故障：灰度启用、按 runbook 回滚（`docs/ops-runbook.md:146`）、RDMA 金丝雀都会确定性触发。segment 默认关闭且模板 IAM 未授权 `seg/*`，现状未暴露。
- 影响：每个失败作业最多 32 条误报，复核上限 64 行/s，10 分钟滚动窗口最多销毁 38,400 行（约 0.72 TB）；HTTP 与 RDMA 实例共用 ns 时持续发生。即使修好 RC-67，这些实例仍对每个 segment 行发必然 404 的 GET，跨实例命中为 0。
- 修复方向：读能力与写开关解耦：`segment_max_chunks` 只控制写；只要条目带 seg 就按放置信息读，非 http 模式回退 HTTP Range（或 RDMA ranged GET）；delta/快照携带 seg 标志，不支持的实例返回 MISS 而不是发请求。register 上报 `segment_read` 能力，kvcat 仅在 ns 内全部活跃实例具备时才接受 segment 发布，否则写端回退逐行 PUT。runbook 改为先全量开读、再逐步开写、回滚只关写。应先于启用 segment 完成。
- 待实测：两实例一开一关、一 http 一 rdma 的端到端用例；标准：健康行墓碑数为 0，跨模式命中率一致。

### RC-69 [high] segment 不自描述，kvcat 状态是唯一索引：状态丢失或回退后健康段被当作孤儿批量删除
- 领域：CS
- 成员：OR-11
- 根因与现状：segment 对象头只有行长与行数（`crates/kvs3-engine/src/put.rs:396`），每行对应的 key、parent、class、mac 只存在于 kvcat 的内存、state 与 WAL。reconcile 能凭对象头收编 `kv/` 对象，对 `seg/` 只清扫：凡当前内存没有 Present 引用且创建早于 1 h 的段一律删除（`crates/kvs3-kvcat/src/reconcile.rs:316`、`crates/kvs3-kvcat/src/reconcile.rs:329`），清扫前不检查状态是否完整，启动时立即执行一次（`crates/kvs3-kvcat/src/main.rs:425`）。丢索引途径：普通崩溃丢 ≤30 s 的 publish；启动时 WAL LIST 失败或段损坏丢 ≤300 s（RC-81）；空状态或旧状态启动（更换 meta 桶、版本降级 RC-85）；publish 被丢弃或迟到超过 1 h。前提为启用 segment（默认关闭）。
- 影响：普通崩溃最多丢约 27.8 GiB（约 1,400–1,800 行），WAL 被忽略时 ×10；空状态或旧状态启动时，全部历史段在启动清扫中立即成批删除，且没有任何错误级信号。
- 修复方向：(1) 止血：改为“有证据才删”——持有该段全部 chunk 的墓碑或丢弃记录才物理删除，其余只计数并隔离保留数天；ns 不在内存或本次 WAL 回放被截断时跳过清扫。(2) 自描述：段尾追加定长索引（magic、版本、行数、每行 key/pos/parent/class/xxh3/mac、CRC，约 120 B/行），行偏移不变、GET 热路径零开销，reconcile 用一次后缀 Range GET 收编。(3) publish 先落 WAL 再 ACK（group-commit），RPO 降到批窗级。(4) 完成后才放开 `seg/*` Delete（RC-41）。
- 待实测：kill -9、清空 meta 桶、WAL 段 5xx 三种故障后等待清扫；标准：`seg/` 对象数不减少，空目录下可从段尾索引收编 ≥99% 的行。

### RC-70 [medium] temp 类删除宽限只有 5 s，低于设计自定的 60 s 下限，守护该不变量的指标从不递增
- 领域：CS
- 成员：A-ARCH-02
- 根因与现状：默认 `temp_grace_s=5`（`crates/kvs3-kvcat/src/config.rs:27`），temp 墓碑满 5 s 即进入物理删除（`crates/kvs3-kvcat/src/gc.rs:573`）；默认映射把 auto/session 全归为 temp，默认部署中几乎所有对象都按 5 s 删除。设计要求宽限不小于增量传播上界加截止期上限加余量，即 60 s（`dev-docs/vLLM-KV-FINAL_PLAN.md:653`），而单次加载截止期可达 20 s。kvcat 只对已读完并上报访问的键顺延宽限，排队中的键不会顺延。用于发现违例的 `grace_violation_total` 只有定义与导出（`crates/kvs3-kvcat/src/state.rs:1003`），没有任何递增点，部署文档还把它列为健康检查项。
- 影响：每个前缀每 300 s 过期瞬间的在途长加载会部分得到 404：4 实例时 70B 可准入的最短加载 97,856 token 约需 11 s，已是宽限的两倍多。xxh3 与重算兜底，不产生错误输出；更大的问题是 P1 告警与 soak 门禁恒为假绿。
- 修复方向：各类宽限下限统一为 delta 传播上界+舰队最大 deadline_cap+余量，register 上报 deadline_cap，kvcat 校验不低于该值，否则拒绝启动或自动抬高。若要更快回收，用读租约代替固定宽限：准入时批量登记在途键，删除前检查。指标改为真实可用：保留最近清理键的有界集合，收到其 absent 或 access 上报且距墓碑小于宽限时递增。与 RC-63 同批评审。
- 待实测：TTL 到期前 1 s 发起限速 >10 s 的 200 行加载；标准：修复后 not_found 为 0，故意缩短宽限时违例计数 >0。

### RC-71 [medium] corrupt 复核在头部与目录一致时不读对象体即驳回：真实损坏与换 MAC 密钥后的对象成为永久毒对象
- 领域：CS
- 成员：G-CODE-10, R2-23
- 根因与现状：kvcat 对 corrupt 上报先 HEAD，content-length 与 `x-amz-meta-kv-xxh3` 都与目录相符即驳回（`crates/kvs3-kvcat/src/gc.rs:154`），不读对象体；引擎恰恰是在头部自洽、body 摘要不符时上报（`crates/kvs3-common/src/s3/http1.rs:985`），两边判据互补，真实 body 损坏永远不会被确认，而 claim 又返回 exists、不允许重写。更换 MAC 密钥后全部存量 MAC 不符，同样没有自愈或清理手段。确定性读失败（永久 5xx、416、403）在 legacy 5xx 与 segment 路径上仍无按键冷却（`crates/kvs3-engine/src/get.rs:716`、`crates/kvs3-engine/src/get.rs:1093`）。默认部署可触发，但真实损坏率未知（RustFS 自带位腐校验）。
- 影响：每个毒对象使每实例约每 600 s 白下载一行（仅 body 不符时；MAC 不符在响应头即失败，只多一次请求并作废一条连接）并截断其后整条前缀，直到 LRU/TTL 淘汰；永久 503 的对象累计读熔断错误，可使整条读路径停 30 s。默认 TTL 下换密钥的影响主要落在 shared（durable）类。
- 修复方向：对 reason 为 xxh3/seg_xxh3 的上报，kvcat 在限速前提下读取对象体或对应 Range 重算后裁决，或要求两个不同实例一致上报。MAC 类失败单独分类，提供按 ns 的密钥轮换流程（双密钥验证期加批量 retire）。增加与 absent 独立的按键失败冷却（5xx/416/403/parent 统一 60–600 s，含 segment 路径）；`verify_rejected_total` 按 reason 分桶导出。
- 待实测：注入头部正确而 body 损坏的对象、更换 MAC 密钥各一次；标准：损坏对象 ≤2 min 内被确认并可重写，换密钥期间命中率不归零。

### RC-72 [medium] GC 与 verify 在发出删除或应用墓碑前不复核对象代际，与重新发布存在窄窗口竞态
- 领域：CS
- 成员：OR-21
- 根因与现状：GC 在写锁内取出到期墓碑（`crates/kvs3-kvcat/src/gc.rs:651`），随后在读锁内解析删除目标时不再检查 state（`crates/kvs3-kvcat/src/gc.rs:753`），最后无锁发出 DeleteObjects（`crates/kvs3-kvcat/src/gc.rs:864`，超时默认 10 s）。这段时间内 publish 可使 Tomb→Present（`crates/kvs3-kvcat/src/state.rs:895`），结果目录为 Present 而对象已删；返回时发现已是 Present 只跳过 purge，没有计数或补偿。verify 整批完成后才应用，同样不比较代际。默认 sync claim 下标准引擎不会在墓碑期重写，只剩 claim 过期后迟到的发布重试或 `allow_unclaimed_writes`；只影响 legacy 键，segment 键按作业唯一。
- 影响：命中一次的代价是一次读失败加一行 16–20 MiB 的重写，可自愈；每 tick 最多 2,000 键暴露在窗口内，长度上界 10 s。放开 `allow_unclaimed_writes` 会明显扩大命中面。
- 修复方向：零成本的一步先做：解析目标时丢弃 state 已不是同一墓碑（`at_ms` 变化）的键。再引入 Deleting 中间态，期间 publish 返回需重试；删除超时视为结果未知，至少隔离两个 `s3_timeout` 周期后才放开重写；应用结果时若条目已变，计数并 HEAD 一次补偿。verify 逐项完成即应用，并在写锁内比较每条目的发布代际（比较 xxh3 对内容寻址键无效）。长期让对象键按写入化身唯一，从结构上消除竞态。
- 待实测：可注入延迟的 ObjectStore 桩，在取出墓碑与 DELETE 返回之间 publish；标准：不发出该键 DELETE 或事后补偿，目录 Present 而 HEAD 404 的键数为 0。

### RC-73 [medium] RDMA uncertain GET 的延迟释放令牌先到期、后登记时丢失，使 vLLM reset_cache 断言失败
- 领域：CS
- 成员：G-CODE-05, V-CODE-2-A1
- 根因与现状：RDMA GET 结果不确定时，完成项携带 `release_token`，Python 登记一个事件并在 `released_tokens()` 返回该令牌时置位。`get_finished_jobs` 先处理 `released_tokens()`、后 `poll()`（`python/kvs3/vllm_tier.py:594`、`python/kvs3/vllm_tier.py:599`）；`drain_jobs` 等待释放窗口结束后只置位当时已登记的事件（`python/kvs3/vllm_tier.py:687`），不消费引擎完成项。因此 drain 期间才产生的 uncertain 完成，其令牌先被取走、事件后登记，永不置位。仅 `rdma.mode=get|rdma` 触发（默认 http），且要求 drain 恰与超时或 5xx 的 RDMA GET 重叠。
- 影响：调度线程被阻塞最长 65 s 后，vLLM 的 reset_cache 断言 `not _deferred_releases` 失败，本次 sleep、权重更新或缓存重置中止，但不会使 EngineCore 崩溃；对应槽位在下一次 `drain_jobs` 时释放，重试即可成功，期间 `has_pending_work` 恒为真。
- 修复方向：令牌与事件的配对与时序无关：`get_finished_jobs` 先 `poll()` 建事件再处理令牌；保留有界的“已到期但尚未登记”令牌集合，建事件时若已到期立即置位。`drain_jobs` 在 `await_releases` 之后立即消费引擎完成项，转成不带延迟释放的结果放入 `_done`（此时等待窗口已过）。补“先 released、后 poll”与“drain 期间产生带令牌完成项”两种顺序的单测，并在真实 vLLM 的 reset_cache 流程中验证。
- 待实测：注入 RDMA GET 超时并同时触发 reset_cache 1,000 次；标准：断言失败 0 次，槽位无泄漏。

### RC-74 [low] drain_jobs 先 flush 合并写再以 cancel_queued 取消，缓冲中的行不会进入冷层
- 领域：CS
- 成员：OR-05
- 根因与现状：`drain_jobs` 对每个合并桶调用 `_flush_bucket` 把作业压入引擎队列，紧接着 `drain(cancel_queued=True)`（`python/kvs3/vllm_tier.py:686`）取走整个 PUT 队列（`crates/kvs3-engine/src/lib.rs:4224`）；即使作业已出队，上传前各处的 draining 检查也会取消它（`crates/kvs3-engine/src/put.rs:1236`）。这不违反 vLLM 契约（排队未开始的传输允许取消），flush 对“让合并窗口内的作业产生结果”也是必需的；真正的问题是这些行必然不落盘，而单测给出“flush 即落盘”的虚假保证。前提为 `segment_max_chunks>=2`，默认与模板不触发。
- 影响：单次 drain 的损失上界为 3×(segment_max_chunks−1) 行，8 行段约 336–420 MiB，只发生在 sleep/reset/shutdown；没有错误数据、没有记账泄漏。真实引擎上这些取消会被记为失败而非 skipped（RC-64），reset_cache 末尾会重置背压检测器，因此无持续影响。
- 修复方向：把 drain 做成三态 Running→Flushing(deadline)→Draining：Flushing 停止接收新作业并把排队 PUT 发完，预算 1–2 s（可配 0）用尽后才取消。fenced 换权重时不把待合并桶送进引擎，直接在本地生成 skipped。若按 RC-16 把合并下沉到引擎，本项随之简化为引擎侧的 drain 语义。取消不计入写熔断（RC-10）。修正误导性的单测。
- 待实测：提交 2 个单 chunk store 后立即 drain，重复 1,000 次；标准：Flushing 预算内落盘率 ≥99%，drain 增加耗时 ≤ 预算。

### RC-75 [low] reconcile 把 HEAD 404 的对象记入待删列表，整轮结束后盲删，期间重写的对象会被删掉
- 领域：CS
- 成员：V-CODE-1-A05
- 根因与现状：对账时 LIST 可见但 HEAD 返回 404 的键被归为 Missing（`crates/kvs3-kvcat/src/reconcile.rs:147`），与确实无效的对象一起放入 `invalid_keys`（`crates/kvs3-kvcat/src/reconcile.rs:172`），等整个 ns 扫描结束后才批量 DeleteObjects（`crates/kvs3-kvcat/src/reconcile.rs:217`），删除前不复核。对已经 404 的键发删除没有任何收益，却留下从 HEAD 到整轮结束的误删窗口。只影响主桶 legacy 键，且要求键在被淘汰后、对账余下时间内又被重新写入。默认部署存在，默认小目录下窗口为秒级。
- 影响：窗口等于该 ns 余下的对账时间，百万到千万对象时为分钟级，远大于 RC-72 的单次往返；命中一次的代价是一次读失败加一行 16–20 MiB 重写，可自愈。
- 修复方向：HEAD 404 的条目直接忽略，不进入删除列表。对确实需要删除的 Invalid 条目，按页就近删除，删除前在写锁下确认孤儿墓碑仍在且代际未变，与 RC-72 共用同一个“删除前复核”辅助函数和统一的逐键结果判定（RC-36）。补并发测试：对账期间重新发布同一键，断言对象仍在。
- 待实测：mocks3 注入 LIST 可见而 HEAD 404 的键，并在扫描中途重写；标准：重写后的对象存活率 100%。

### RC-76 [low] NONE_HASH 指纹冲突无自愈与管理端重置，epoch 切换后停止核对；前缀链仍依赖 vLLM 私有字段
- 领域：CS
- 成员：G-CODE-13, R2-06, C-13, C-14
- 根因与现状：static 模式以首个注册者的 `none_hash_fp` 为准并持久化，其余实例收到 409 后进入 miss-only（`crates/kvs3-engine/src/lib.rs:1944`），没有重试或管理端重置；`none_hash_mismatch` 不在 Python 指标定义表，真实 vLLM 下只有 `miss_only` 可见。C-13：fenced 模式首次 epoch 切换后的新 ns 不再含 fp，Python 也不再次核对，跨实例核对从此静默失效。C-14：前缀与父链仍取自 ReqContext 私有 `_offload_key_positions`（`python/kvs3/compat.py:74`、`python/kvs3/request_state.py:79`），字段缺失时静默退化为空前缀。需要更换 PYTHONHASHSEED 或错配实例先注册才触发。
- 影响：全舰队合法更换 hash seed 后，除首个注册者外的实例 miss-only，直到更换 tenant_partition 或清理 kvcat 状态。NONE_HASH 不同则块哈希本就不同，只导致零命中，不会错误命中。
- 修复方向：kvcat 增加管理端重置描述符 fp 的接口，409 响应返回已存 fp；miss-only 实例按退避周期重新注册。epoch 切换后重新上报 fp 并再次核对；导出 `none_hash_mismatch`（RC-48）。私有字段依赖加针对固定 `vllm==0.35.0` 真实包的契约测试（RC-42），字段缺失时显式告警并计数，优先改用公开的位置接口。
- 待实测：一个实例以不同 PYTHONHASHSEED 先注册，再用重置接口恢复；标准：其余实例 ≤60 s 内恢复，指标可见。

### RC-77 [low] Engine::start/close 不是原子状态机：并发 start 会互相覆盖，close 不等待 RDMA 释放窗口
- 领域：CS
- 成员：OR-25
- 根因与现状：`start` 只读一次 `started` 标志（`crates/kvs3-engine/src/lib.rs:3724`），直到末尾才置位（`crates/kvs3-engine/src/lib.rs:3776`）；两个线程并发 start 都能通过检查，后写者覆盖 `rt_handle` 与 `slot_region` 并 drop 掉先前的 Runtime，若后台循环恰好 spawn 在被 drop 的 runtime 上则永久消失。`startup_probe` 失败时只清 `rt_handle`，残留 `slot_region` 与 RDMA transport。`close` 有幂等保护，但清除 transport 与 region 时不等待 RDMA 窗口（`crates/kvs3-engine/src/lib.rs:4351`）。仓内唯一调用方只 start 一次、shutdown 先 drain，默认与模板部署没有可达触发路径。
- 影响：属内部 API 健壮性：误用时后台循环丢失或失败后状态不一致；RDMA 模式下直接 close 理论上可能有迟到写入落到已释放缓冲。`close` 最坏阻塞约为活跃作业截止期加 3 s，补等待后默认再加至多 65 s。
- 修复方向：单一原子状态机 Created→Starting→Started→Closing→Closed，`compare_exchange` 进入 Starting，失败统一回滚全部字段，重复 start 且 region 不同时返回错误。close 内有界等待 RDMA 窗口并注销注册后再清 region；Drop 只做非阻塞兜底。Python `shutdown` 用 try/finally，保证 PanicException 时也会 close 并释放视图。
- 待实测：loom 或多线程压测并发 start/close；RDMA 环境下构造 uncertain GET 后立即 close，用 ASAN 检查迟到写入；标准：无循环丢失、无越界写。

## AV 可用性与架构

### RC-78 [high] 单 kvcat 控制面没有 HA 与写者 fencing：误起第二实例即静默互相覆盖唯一的目录副本
- 领域：AV
- 成员：OR-10
- 根因与现状：kvcat 是单进程，引擎只有一个 `catalog_url`（`crates/kvs3-engine/src/config.rs:313`）。`snap-latest`、`state-latest.zst` 与 WAL 段全部无条件 PUT（`crates/kvs3-kvcat/src/snapshot.rs:381`、`crates/kvs3-kvcat/src/snapshot.rs:610`），唯一的条件写是 epoch 文件（`crates/kvs3-kvcat/src/state.rs:2350`），且首次创建时仍无条件；没有 lease、选主或 create-only 写。两个 kvcat 以同一 s3_bucket 启动会加载同一 state_id、各自接受 claim/publish 并按 last-writer-wins 互相覆盖，双方都不报错。默认 legacy 部署下单次崩溃影响有限：systemd 5 s 拉起，存量冷读凭本地 presence 继续，引擎已有降级（读份额回退 `link/fleet_size`、写速率回退静态值、600 s 后自动停写），停掉的是新写入与新共享；启用 segment 后冷读随 kvcat 一起失效（RC-14）。
- 影响：普通崩溃丢 ≤30 s 的 publish，WAL 不可读时 ≤300 s；宕机每秒最多阻塞约 59 行（16 MiB）冷写。滚动重启或编排误起双实例这类常见操作即可损坏唯一目录。
- 修复方向：(1) 读路径去掉对 kvcat 的同步依赖（RC-14）。(2) 写者 fencing：meta 桶放 lease 对象，`If-None-Match:*` 创建、`If-Match` 续租；WAL 段 create-only；state 改为新键加 manifest CAS；丢租约立即停写。RustFS 1.1.0 源码已支持这两种条件头。(3) publish 做 10–50 ms group-commit，先落 WAL 再 ACK，RPO 从 30 s 降到批窗级。(4) 只读热备尾随 WAL，引擎支持多个 catalog 端点。
- 待实测：kill -9、iptables 黑洞、双写者三种演练，并在真实 RustFS 上验证 412 行为；标准：RTO <10 s，双写者下 0 次覆盖，legacy 冷命中率不下降。

### RC-79 [high] 数据面没有端点级健康状态，截止期取消不计入熔断：存储黑洞时每个冷命中请求白等一个截止期
- 领域：AV
- 成员：G-ARCH-06
- 根因与现状：S3 客户端对多端点只有轮询加失败后再取一次游标（`crates/kvs3-common/src/s3/http1.rs:1549`），没有按端点的失败计数、摘除或探活；连接超时为 `min(get_timeout, 3 s)`（`crates/kvs3-engine/src/lib.rs:1710`）。作业截止期早于连接或读超时时，超时返回 FAIL_CANCELLED 且不记熔断样本（`crates/kvs3-engine/src/get.rs:642`）。按模板系数，约 42K token 以下的加载截止期都短于 3 s，因此端点黑洞（主机、网卡或交换机故障，没有 RST）时这类加载全部取消而读熔断不打开。进程被杀（有 RST）能正常熔断；熔断是全局粒度，半开探针也走同一游标。默认单端点部署即存在黑洞问题。
- 影响：黑洞持续期间每个冷命中请求先等约 1 倍 t_rec 再重算，TTFT 约 2 倍，超出项目 SLO（≤1.1 倍）。两端点坏一个时，≥8 键的作业至少一键首发到坏端点的概率 ≥99.6%，大加载的 3 s 级“成功”样本又触发全局熔断，整个冷层被拖垮。
- 修复方向：按端点维护连续失败与 EWMA 时延，连续失败即摘除并单探针恢复；局域网连接超时降到 200–500 ms。截止期内未收到任何响应字节的超时计为慢样本；熔断粒度改为端点级，读写解耦。判据与 RC-09（饱和不得误触发）统一设计为“首字节时延加错误率”；GET 重试时优先换端点（RC-11）。
- 待实测：单端点 DROP、两端点坏一、整体降速三种注入（计划 CH-05）；标准：故障 3 s 内停止派发到坏端点，TTFT ≤ 重算的 1.1 倍，坏一端点时吞吐 ≥ 健康端点容量的 90%。

### RC-80 [high] 约 100 实例目标的硬阻断：fleet_size>28 没有合法配置，写并发靠静态除法，控制环无抖动
- 领域：AV
- 成员：G-ARCH-05, A-CODE-03
- 根因与现状：`TierConfig.parse` 要求 `max_inflight_puts <= 28 // fleet_size` 且最小为 1（`python/kvs3/config.py:515`）：fleet_size≥29 时必抛 ConfigError，10–28 时默认值 3 也不合法、须手工下调。计划要求 kvcat 可达后按注册表实例数动态收敛，两侧都没有实现。运维只能谎报 fleet_size，而 kvcat 不可达时的读份额回退正是 `link/fleet_size`（`crates/kvs3-engine/src/budget.rs:138`）。另外 delta 每次轮询都在读锁内克隆并排序全部 claims（`crates/kvs3-kvcat/src/state.rs:1792`）；引擎各控制环无抖动，且默认补发积压 tick（`crates/kvs3-engine/src/lib.rs:2517`）；kvcat 只接受一个 `s3_endpoint`（`crates/kvs3-kvcat/src/main.rs:99`，引擎侧 endpoints 是列表），默认 statvfs 还要求它与存储同机（RC-83）。4–16 实例基本不受影响。
- 影响：把 fleet_size 填 28 而实际 100 时，kvcat 不可达期间读份额合计约 41 GB/s（链路的 3.6 倍），舰队并发 PUT 远超设计上限 28。kvcat 黑洞 600 s 恢复时约 14 万次请求闭环补发。
- 修复方向：舰队写并发改为 kvcat 下发的动态额度：心跳按活跃实例数与存储侧延迟下发 put_concurrency，不足 1 时用跨实例轮转令牌；引擎用可调信号量并按 PUT 延迟做 AIMD。fleet_size 退化为不可达时的保守默认，校验只告警不拒绝，最近一次心跳得到的实例数优先用于回退份额。tentative 增量下发；控制环设 `MissedTickBehavior::Delay` 加 ±20% 抖动；`catalog_url` 与 kvcat 的 `s3_endpoint` 支持列表（随 RC-78）。
- 待实测：100 个模拟引擎加一个 kvcat 的稳态与 600 s 黑洞恢复；标准：fleet_size=100 可启动，实例数 8→64 时舰队 PUT 并发 5 s 内收敛到上限的 1.2 倍以内，kvcat RPC p99 <20 ms。

### RC-81 [medium] 启动时 WAL 读取失败被静默截断后照常上线，同一 state_id 下时间线分叉，且回退对引擎不可见
- 领域：AV
- 成员：G-CODE-08, V-CODE-1-A03, R2-30, G-ARCH-10, V-ARCH-A3
- 根因与现状：state-latest 的读取已 fail-closed，但 WAL 的 LIST/GET/解码失败只打日志，便以截断后的状态上线（`crates/kvs3-kvcat/src/snapshot.rs:756`、`crates/kvs3-kvcat/src/snapshot.rs:814`），不重试也不留标记。`state_id` 随 state 持久化、跨重启不变，上线后复用已被放弃的 seq；残留旧段按 seq 排序并裁剪重叠后接到新时间线之后（`crates/kvs3-kvcat/src/snapshot.rs:850`）。拼接需要首次全量持久化前（300 s 内）再次异常重启，或模板 IAM 缺 meta Delete 使清理永不成功（RC-41）。delta/快照/心跳不带代际，引擎无条件采用更小的 seq（`crates/kvs3-engine/src/lib.rs:2546`），也无日志。kvcat 与 RustFS 同机重启时最易发生；默认部署可触发。
- 影响：一次瞬时 S3 错误即可丢掉最多 300 s 已持久化的变更，其中 segment 行随后被清扫（RC-69）；拼接会墓碑新时间线中的有效对象；引擎侧约 1 s 内发布的对象不可见，最长 600 s 后纠正。目录全丢时收编 1M/10M 对象约 6–21 分钟/1–3.5 小时；读路径有内容校验，不产生错误命中。
- 修复方向：WAL 错误与 state 同等对待：有界退避重试，仍失败则拒绝上线，或降级启动并禁止 segment 清扫与覆盖持久化。每次加载生成新的时间线 ID，写入 state、WAL 键名与内容，回放只接受链一致的段；回放被截断时先换新 ID 并完成一次全量持久化再接受写入。snapshot/delta/heartbeat 携带代际，引擎发现变化或 seq 倒退即丢弃本地增量、重载快照并计数；`since` 大于当前 seq 时返回明确的重同步信号。相应指标见 RC-47。
- 待实测：两次重启之间注入一次 WAL GET 失败与一次 LIST 超时；标准：最终状态等于某条真实时间线，已持久化变更丢失为 0，引擎 2 s 内重载。

### RC-82 [medium] 任何持锁 panic 都会让组件静默永久失效：全仓 std 锁加 unwrap，无 panic 边界与循环监督
- 领域：AV
- 成员：OR-23, V-CODE-2-A2, SA-3
- 根因与现状：engine 约 219 处、kvcat 约 110 处非测试锁调用直接 `.unwrap()`，中毒处理点为 0；后台循环由裸 spawn 启动、无监督（`crates/kvs3-engine/src/lib.rs:2264`）。已知触发点：(1) `submit_get` 在持 queue 锁时执行 `Duration::from_secs_f64(deadline)`（`crates/kvs3-engine/src/lib.rs:3503`），约 9.2e18 s 以上溢出 panic，随附调用方上限 50 s，不可达；(2) kvcat 的 `ensure_ns` 与随后的 `get_mut(ns).unwrap()` 分两次加锁（`crates/kvs3-kvcat/src/state.rs:1840`、`crates/kvs3-kvcat/src/state.rs:1878`），与 ns 回收竞争时持写锁 panic，概率极低但真实存在。PyO3 把 panic 转成 BaseException 子类，会越过 vLLM 的 `except Exception`。SA-3 残留：作业 panic 兜底返回的 `release_token` 恒为 0，RDMA 下不经隔离即归还槽位，也不清理 pending_writes。
- 影响：引擎侧一次中毒的结果是 EngineCore 退出而不是冷层降级为 MISS；kvcat 侧进程存活、`/v1/healthz` 仍为 ok、systemd 不介入，整个控制面静默不可用直至人工处理。
- 修复方向：引擎：取锁前用 `try_from_secs_f64` 加 `checked_add` 校验并夹取截止期；换无中毒语义的 parking_lot；所有 `#[pymethods]` 入口加统一 panic 边界，panic 时置 engine_failed 并让 lookup 走 MISS。后台循环由监督器重启并计数；兜底分支走 RDMA 隔离并清理 pending_writes。kvcat：有 WAL 的有状态服务采用 crash-only，panic hook 直接 abort 由 systemd 重启回放，不用 `into_inner` 带半更新状态继续。`ensure_ns` 与取用合并为一次写锁内的 `entry().or_insert_with`；readyz 反映锁与循环心跳（RC-47）。
- 待实测：分别在持 control 锁与 namespaces 写锁处注入 panic；标准：EngineCore 存活且冷层降级为 MISS，kvcat ≤10 s 内自动恢复服务。

### RC-83 [medium] 模板下写量计量恒为 0、用量读取失败按 0 处理：写寿命与容量保护静默失效
- 领域：AV
- 成员：G-ENG-05, G-EFFC-12, C-11
- 根因与现状：模板的 `volumes` 是挂载点列表（`deploy/kvcat/kvcat.toml:22`），却同时被当作设备传给 `nvme smart-log`（`crates/kvs3-kvcat/src/dwpd.rs:253`），对目录必然失败且被静默跳过（`crates/kvs3-kvcat/src/dwpd.rs:94`），写计量恒为 0；`dwpd_24h`、DWPD 校准与 7 天超预算告警在模板下永不生效，令牌桶的 `try_take` 只在测试中调用；C-11 中多 kvcat 重复分配的一半见 RC-84。用量侧 fail-open：挂载点全部读不到或 volumes 为空时返回 0（`crates/kvs3-kvcat/src/dwpd.rs:277`），既不淘汰也不停写；模板拓扑 kvcat 与 RustFS 同机，statvfs 可用，只在卷写错、挂载丢失或把 kvcat 移出存储机时触发，此时目录占用超过 5% 后仅有 stderr 告警。
- 影响：静态写预算（约 0.996 GB/s，按 20×7.68 TB 硬编码）仍由引擎执行，因此写寿命保护并非完全失效，失去的是按实际写放大校准与告警；实际为 20×3.84 TB 盘时折合 1.4 DWPD。用量恒 0 时一直写到盘满、PUT 失败、写熔断打开。
- 修复方向：拆分 `usage_volumes`（挂载点）与 `smart_devices`，或从挂载点解析块设备并改读 `/sys/block/<dev>/stat`（无需 root，配合 RC-96）。启动时探测，全部失败则拒绝启动或 readyz 降级；运行中读数失败时停写并告警，不回落 0。导出 `usage_source_ok`/`write_meter_ok`；容量默认取 statvfs 实测，不再硬编码。`validate()` 校验 volumes 非空且可 stat；文档写明 accounted 模式。
- 待实测：目标机上对挂载点与设备节点各执行一次 smart-log，并把 volumes 指向不存在路径；标准：模板下 dwpd_24h 与 iostat 误差 <5%，读数失败 60 s 内停写并告警。

### RC-84 [medium] 容量水位、写预算与链路份额都按“独占整机”计算：多 kvcat 或多 namespace 时成倍超配，小模型的桶被清空
- 领域：AV
- 成员：G-ARCH-09, V-ARCH-A2
- 根因与现状：文档与 R4 推荐“每桶一个 kvcat”，但三个节点级控制器都按本实例独占整机计算：淘汰目标取全局 statvfs 用量、只扣除自己的墓碑（`crates/kvs3-kvcat/src/gc.rs:457`）；读份额以整条链路为上限，并按 namespace 各算一份（`crates/kvs3-kvcat/src/state.rs:2175`），因此单 kvcat 多 ns（含 fenced 切换期间新旧并存）也会重复；写预算每个 kvcat 各拿整机一份（`crates/kvs3-kvcat/src/config.rs:293`）。单模型单 namespace 不受影响；默认 300 s TTL 下用量到不了水位，淘汰部分在修复 RC-63 后才显现。
- 影响：4 个 kvcat 共用 153.6 TB 的独立仿真：总体多淘汰约 8%–20%（删除远快于空间回收时才接近 2.7 倍，“最多 4 倍”忽略了用量回落反馈）；更严重的是各 kvcat 近似等量淘汰，2.6 TB 的小桶被 100% 清空，8 TB 的损失 58% 以上，与冷热无关。读链路 ETA 低估 K 倍；K=4 时写预算约 4 GB/s，折合 2.8 DWPD。
- 修复方向：选定一种资源模型并写进握手与校验。首选单 kvcat 管理多个桶（bucket 为 namespace 一等属性，与 RC-66 同一改造），删除、verify、reconcile 与持久化按 ns 路由，水位、写预算、链路份额跨 ns 单点仲裁、按 ns 用量与访问热度分配淘汰额。备选为每桶一个 kvcat，但强制按桶记账配额、链路与写预算份额，启动时校验各份额之和不超过整机。短期先在文档与模板给出按 1/K 切分的参数。
- 待实测：两桶（大小 10:1）共用一台存储并越过 hw；标准：小桶淘汰量与其占用成比例（±20%），读写份额合计 ≤ 整机上限的 1.05 倍。

### RC-85 [medium] state、WAL 与协议没有 schema 版本和降级护栏：回滚二进制会静默丢字段并写回
- 领域：AV
- 成员：OR-39
- 根因与现状：状态与 WAL 是结构体直接序列化的 zstd JSON（`crates/kvs3-kvcat/src/snapshot.rs:118`、`crates/kvs3-kvcat/src/snapshot.rs:139`），没有版本号或“读者必须支持”的特性标记，未知字段静默忽略；R3 的 durability、seg、mac、state_id 都以 serde 默认值加入（`crates/kvs3-kvcat/src/state.rs:152`）。对照旧提交 32b6a4e：旧 kvcat 会把新布局对象当作名为 `<bucket>/<ns>` 的 namespace 读入，丢掉不认识的字段，并在 300 s 内写回同一键；再升级后 WAL 因 state_id 重新生成而全部作废。快照二进制有 magic 并拒绝未知 flags，HTTP 有 `/v1` 前缀但没有能力协商，epoch 文件的 version 只写不读。只有回滚二进制时触发。
- 影响：默认部署丢失 durability 分类与最近 300 s 的 WAL，影响有界；启用 segment 时叠加 RC-69，回滚再升级会清扫全部段，届时按 high 处理。
- 修复方向：新格式换一个旧枚举规则匹配不到的对象名或版本化前缀，并写 manifest 记录当前版本与最低可读版本（单纯“加 format_version、遇高版本不写回”保护不了已发布的旧二进制）；用“必须理解的特性位”，遇未知特性拒绝加载也拒绝写回；register 响应返回能力集，kvcat 不支持 segmap 时引擎自动停用 segment 写。CI 增加升级/降级矩阵。与 RC-25 的分片 checkpoint、RC-90 的 WAL 记录格式同批改，只迁移一次。
- 待实测：用 32b6a4e 二进制指向新 meta 桶运行一个周期再升级；标准：字段不丢失或旧版本明确拒绝启动。

### RC-86 [medium] 关键运维流程缺失：令牌轮换需全舰队重启，state 原地覆盖且无备份恢复，加载失败的 ns 无处置手册
- 领域：AV
- 成员：G-ENG-13
- 根因与现状：(1) kvcat 只接受一个数据面令牌（`crates/kvs3-kvcat/src/config.rs:143`），引擎只在首次创建 KvcatClient 时读一次（`crates/kvs3-engine/src/lib.rs:2062`），对 401 没有重载处理。(2) 权威元数据 `state-latest.zst` 每次全量持久化都覆盖同一键（`crates/kvs3-kvcat/src/snapshot.rs:383`），meta 桶只建桶、不开版本化（`deploy/rustfs/bucket-init.sh:177`），没有历史代，手册只有“不要手工删除”一句。(3) 加载失败的 namespace 此后只在内存、永不落盘（`crates/kvs3-kvcat/src/snapshot.rs:365`），文档没有处置步骤。(4) 停机全量持久化固定 30 s 超时，与状态规模无关。默认部署存在。
- 影响：例行轮换意味着控制面中断加 N 个实例的分钟级模型重载，现实后果是令牌长期不换。写坏一次 state（代码缺陷或 RC-85 的降级回写）没有上一代可回退：legacy 对象可重新收编，segment 索引不可恢复（RC-69）。
- 修复方向：kvcat 同时接受新旧两个数据面令牌；引擎遇 401 重读令牌文件并重试一次，或按 mtime 重载；文档给出不停机轮换步骤（与 RC-95 的按实例令牌兼容）。state 保留最近 K 代（带 seq 的键加 latest 指针）或开启 meta 桶版本化，提供 `kvcat restore --ns --generation` 与演练记录，定义并测量 RTO。failed ns 提供隔离、从上一代恢复、从 LIST 重建的管理接口与指标。停机超时按状态规模配置并匹配 `TimeoutStopSec`。
- 待实测：不停机轮换一次令牌；写入损坏的 state 后按手册恢复；标准：轮换期间 0 次请求失败，恢复 RTO ≤10 分钟。

### RC-87 [medium] 实例级读写开关只存在内存且绑定易变 ID：被隔离的实例重启后以读写全开重新出现
- 领域：AV
- 成员：OR-40
- 根因与现状：开关保存在 kvcat 内存的 instances 表（`crates/kvs3-kvcat/src/state.rs:2209`），丢失途径有三：kvcat 重启；实例停止心跳超过 300 s，被其他实例的心跳清理（`crates/kvs3-kvcat/src/state.rs:2128`）；vLLM 重启——真实 0.35.0 下缺省实例 ID 是每进程新 UUID，`hostname:pid:dp_rank` 只是 engine_id 为空时的回退（`python/kvs3/compat.py:197`）。重新注册时默认读写全开（`crates/kvs3-kvcat/src/state.rs:987`），没有日志或指标提示；对未知实例设置开关返回 404，无法预置隔离。默认部署存在。
- 影响：这是文档列出的事故处置手段（`docs/install-deploy.md:415`），失效会误导运维；影响限于单实例，且有本机 `/run/kvs3/disable` 开关文件可替代。
- 修复方向：先解决稳定身份（RC-95）：R4 建议的“按稳定 engine_id 持久化”前提不成立，照做会得到永远匹配不上的表。开关改为按选择器（实例、主机、namespace）的规则，随 WAL 落盘并在心跳时匹配，可预置、可跨重启、不受 300 s 清理影响；被禁用的身份重新出现时打日志并计数；增加只读接口列出实例与生效规则。心跳本就每秒一次，匹配开销可忽略。
- 待实测：对一实例置 `write_enabled=false` 后分别重启 kvcat、停心跳 6 分钟、重启 vLLM；标准：三种情况下仍为 false。

### RC-88 [medium] vLLM main 契约三处断裂：locality 枚举、ReqContext 位置接口、finished_at 时钟域
- 领域：AV
- 成员：G-ARCH-01, I-2
- 根因与现状：只针对 vLLM main（2026-12-25 快照），v0.35.0 不受影响。(1) 工厂把配置中的 locality 换成普通 Enum，`TierConfig.parse` 用字符串元组比较（`python/kvs3/config.py:414`），必抛 ConfigError；5 个模板都写了该键。(2) `ReqContext` 不再提供 `get_offload_key_position`，首个落到冷层的 lookup 抛 AttributeError（`python/kvs3/vllm_tier.py:331`），上游 manager 没有兜底。(3) I-2 残留：`finished_at` 是引擎进程内相对秒（`crates/kvs3-engine/src/lib.rs:330`），`compat` 只识别 >1e9 的 UNIX 秒（`python/kvs3/compat.py:46`），与 `time.monotonic()` 起点相减得到大负数。mock 的 main 变体仍带旧接口，所以单测全绿，`compat.py` 自称兼容 main 是虚假保证。
- 影响：按模板在 main 上部署时 EngineCore 初始化失败；绕过后调度线程抛异常；再绕过后 EMA 恒为负，延迟背压失效（连续失败触发的背压仍有效）。性质是升级阻断，不会静默损坏数据；若计划跟进 main 或下一版 vLLM，应按 high 排期。
- 修复方向：parse 前把枚举归一为 value。实现 `on_request_keys` 并优先使用 `job.positions`，旧接口只在 compat 中作 0.35.0 回退。引擎直接返回 CLOCK_MONOTONIC 绝对秒，或在 poll 时换算到 `time.monotonic()`。CI 用真实 0.35.0 与 main wheel 跑“构造+lookup+submit+poll”冒烟，mock 签名由真实源码生成（RC-42）；文档明确支持版本矩阵。
- 待实测：main wheel 上跑冒烟并检查 EMA 符号；标准：两个版本全部通过，store 时延样本 ≥0。

### RC-89 [medium] 未评估 RustFS 1.1.0 已内置的 kv-cache 桶引擎，外置单点目录加 EC 对象桶的选型缺少决策依据
- 领域：AV
- 成员：G-ARCH-12
- 根因与现状：RustFS 1.1.0 源码含可选 feature 的 kv-cache 桶引擎：单盘整存、索引由 segment footer 重建、按 segment 淘汰、支持 prefix-query 与批量读写。项目计划要求给出“替换/不替换”结论，至今未勾选且无产物（`dev-docs/kvs3-dev-plan.md:2025`），R4 也未提及；当前仍以 EC:2 对象桶（`deploy/rustfs/rustfs.env:4`）加 kvcat 目录承载。限制：默认构建不含该 feature；只实现 1 副本；接口不接收对象用户元数据，而引擎 GET 要求 `x-amz-meta-kv-*`（`crates/kvs3-common/src/s3/http1.rs:702`）；batch-write 请求体上限 1 MiB，16–20 MiB 行只能走单键 PUT 或 RDMA 拉取。这是决策缺口而非代码缺陷。
- 影响：若引擎达标，kvcat 的 GC、水位、claim 去重与对账（RC-25、RC-37、RC-69 的主体）可大幅缩减；一次 hw→lw 回收约 58.6 万个对象，按 1.0.7 实测 119–237 obj/s 需 41–82 分钟，按 segment 淘汰可避免逐对象删除。“现有主要成本多来自这一选型”是判断，静态分析无法证实。
- 修复方向：把约 1 人周的 spike 列为 P0 决策项：同一硬件比较 prefix-query 与本地 presence 的 lookup 延迟、单键与批量 GET/PUT 吞吐和 p99、回收速率、重启重建时间与节点故障半径，据此决定 kvcat 退化为配额加 epoch 服务，还是保留完整目录。结论出来前主线照常推进，但不对可能被替换的部分（如 RC-33）做大规模重写。网关选实例改一致性哈希，并评估前缀感知路由。
- 待实测：上述对比矩阵；标准：GET 吞吐 ≥ 现路径的 95%、p99 不劣化、回收速率 ≥10 倍，且能承载 ns/key/xxh3 校验，才考虑替换。

### RC-90 [low] WAL 重放重置 temp t_store、墓碑 at_ms 与 LRU t_access，purge 与就地更新不进 WAL
- 领域：AV
- 成员：OR-22
- 根因与现状：WAL 复用客户端协议的 `Delta`，结构上不带时间戳；重放以加载时刻作为 `t_store`、`t_access` 与墓碑 `at_ms`（`crates/kvs3-kvcat/src/snapshot.rs:212`、`crates/kvs3-kvcat/src/snapshot.rs:215`、`crates/kvs3-kvcat/src/state.rs:787`）。同源的另一半问题是 purge（`crates/kvs3-kvcat/src/state.rs:741`）、就地放置更新与访问热度都不进 WAL，重放不等价于原历史。基态对象的时间戳随 state-latest 持久化，因此只影响最近一次全量持久化（≤300 s）之后的增量，且只在非正常退出后出现；运维手册已有说明。
- 影响：每次崩溃使少量 temp 对象与墓碑多存活至多 300 s 加停机时长（全舰队 ≤299 GB，占裸容量 0.19%），被 purge 的键可能重复出现并重复删除；不丢数据、不影响正确性。反复崩溃或关闭周期性全量持久化时会被反复重置，接近 medium。
- 修复方向：WAL 改用内部记录格式而不是客户端 Delta：每条记录带 8 字节 `at_ms`，回放取 `min(at_ms, now)`；为 purge 与就地元数据更新各加一种记录；访问热度按持久化周期合并为一条批量记录。测试断言：回放后时间戳等于原值、回放两次与一次等价、purge 过的键不再出现。随 RC-85/RC-25 的格式改造一并完成，只迁移一次。
- 待实测：kill -9 前后对比同一批键的 `t_store` 与实际过期时刻；标准：偏差 ≤1 s。

### RC-91 [low] 多模型共用的旧 meta 桶首次升级时，每个 kvcat 都会载入所有模型的旧 namespace 并固化到自己的分区
- 领域：AV
- 成员：R2-29
- 根因与现状：第二轮 R2-29 的互相加载与覆盖在新布局下已修复，外部分区只告警、不加载（`crates/kvs3-kvcat/src/main.rs:161`）。残留在迁移路径：本桶分区为空时，枚举回退到旧布局 `kvcat-meta/<ns>/state-latest.zst` 且没有按桶归属过滤（`crates/kvs3-kvcat/src/snapshot.rs:960`），多模型共用旧 meta 桶时，每个 kvcat 都会载入全部模型的 ns；这些 ns 一有变更就被写入自己的分区（`crates/kvs3-kvcat/src/snapshot.rs:22`），污染从此固化。旧 descriptor 不含可信的 bucket 字段（RC-66），程序无法自行判断归属；迁移文档没有说明。仅在旧布局、多模型、首次升级三个条件同时成立时触发，新部署不受影响。
- 影响：外来 ns 参与本桶的全局 LRU 与容量记账，对它们的删除打在错误的桶上（对不存在的键幂等成功、不释放空间），使淘汰目标短期落空；外来条目被淘汰或空闲回收后自愈，正确桶的 kvcat 仍持有自己的副本，不丢数据，据此定为 low。
- 修复方向：旧布局加载改为显式迁移步骤：对每个旧 ns 抽样 HEAD 本桶的若干 `kv/{ns}/` 对象或 LIST 一页判断归属，不属于本桶的跳过并列出；归属确认后强制写一次新布局并记录迁移完成标记。它与 RC-36 的“两种布局合并去重”修改同一枚举函数，必须先有归属过滤再合并，否则会扩大污染。迁移文档补充多模型场景与核对步骤。
- 待实测：两模型共用旧 meta 桶升级一次；标准：每个 kvcat 只载入自己桶的 ns，第二次重启结果一致。

## SE 安全与多租户

### RC-92 [high] 按模板与文档部署的 RustFS 落在公开默认 root 凭据上
- 领域：SE
- 成员：V-ENG-2-A2
- 根因与现状：`deploy/rustfs/rustfs.env`（卷与 EC 等配置，`deploy/rustfs/rustfs.env:2`）没有任何凭据项或占位提示，文档流程是原样拷到 `/etc/default/rustfs` 后直接启动（`docs/install-deploy.md:252`），`rustfs.service` 也只引用该文件（`deploy/rustfs/rustfs.service:8`）；全部部署文档没有一处提到设置 root 凭据。RustFS 1.1.0 未配置时回落到公开的 rustfsadmin/rustfsadmin，只打印告警，默认监听全部网卡的 9000 端口。RPC 密钥预检只在拓扑含远端端点时才拦截，单机模板不触发；将来扩成多节点反而会因默认凭据拒绝启动。`bucket-init.sh` 要求显式提供管理员口令（`deploy/rustfs/bucket-init.sh:5`），是唯一可能让运维察觉的一步。按模板部署即触发。
- 影响：任何能到达 9000/9001 端口的主机都可获得 S3 全权与管理面：读取全部由用户 prompt 派生的 KV、整桶删除、创建账号；默认未配置 MAC 时还能替换 `kv/` 对象、向推理注入被篡改的 KV。叠加明文 HTTP（RC-97）与 root 运行（RC-96），防线只剩“置于受信任内网”；若存储网络与不可信负载共用，应按 critical 处理。
- 修复方向：模板加入 `RUSTFS_ACCESS_KEY_FILE`/`RUSTFS_SECRET_KEY_FILE`（或必须替换的占位值，未替换即拒绝启动），`rustfs.service` 以上游 unit 为基线并用 LoadCredential 下发。`bucket-init.sh`、lint 与 tier2 检查探测到端点接受默认口令时直接失败。文档增加“设置 root 凭据→创建两个最小权限 IAM 用户→此后不再使用 root”的步骤，并给出 `RUSTFS_ADDRESS` 绑定内网地址、关闭或隔离控制台的示例。属当天可完成的止血项。
- 待实测：按文档全新部署后用默认口令访问 S3 与控制台；标准：修复后一律 403，lint 与 tier2 对默认口令报错退出。

### RC-93 [high] kvcat 数据面 API 对请求体没有信任边界：持 data token 即可诱导 GC 删除任意 kv/ 对象、无界建 ns、污染记账
- 领域：SE
- 成员：OR-02
- 根因与现状：publish/report/segmap/claim 只校验 Bearer，随后把 key、seg、len、durability 原样交给状态层（`crates/kvs3-kvcat/src/api.rs:201`、`crates/kvs3-kvcat/src/state.rs:1889`）。verify 默认开启、模板 IAM 下仍有三条删除链路：(A) publish `durability=temp` 且 seg=任意 `kv/…` 键，约 305 s 后 GC 按 seg 原串删除（`crates/kvs3-kvcat/src/gc.rs:760`），不需要 report；(B) 同上但 durable，再报 absent，复核查 legacy 键得 404 即确认；(C) key 本身写成 `kv/…` 原串，解析失败回退原串（`crates/kvs3-kvcat/src/gc.rs:19`），再报 corrupt。读写接口还会隐式建 ns，durability 非法值静默回退，claim TTL 无上限。默认部署可触发，前提是持有全舰队共享、明文传输的 data token。
- 影响：模板已允许每个实例覆盖写 `kv-*/kv/*`，增量风险是把实例本没有的 DeleteObject 经 kvcat 放大到全部模型的对象，以及目录、claim、记账被单个有缺陷的客户端污染：约 2.4 万条 `len=u32::MAX` 的伪条目即可让 accounted 越过 hw；10 万个 ns 使重启不可用 10–25 分钟。被删内容可重算，默认（segment 关闭）不产生错误输出，故不到 critical。
- 修复方向：边界处一次性解析成强类型：key 为 32 字节哈希加 u32 组号，seg 经 `parse_segment_object_key` 且 ns 必须等于 URL 中的 ns，解析在取写锁前完成（顺带省内存，见 RC-33）。GC、verify、reconcile 只从强类型生成对象键，发送前断言前缀属于本 ns。ns 必须先 register、读路径不建 ns、设数量上限；len 必须等于该 ns 的 row_bytes；durability/class 严格枚举；claim TTL 夹到 [1,600] s 并用饱和运算；显式请求体与条目上限；token 绑定实例与 ns（RC-95）。
- 待实测：mocks3 加 kvcat 复现三条链路并抓取 DeleteObjects 请求体，再加属性测试；标准：任意请求序列都不产生本 ns 前缀之外的删除。

### RC-94 [high] segment 读完全信任 kvcat 返回的放置信息，且空 mac 跳过校验：可把任意 key 的读取替换成其他数据
- 领域：SE
- 成员：OR-37, V-CODE-1-A02
- 根因与现状：segment 行的 seg、seg_off、xxh3、mac 全部来自 `/segmap`，读端不校验 seg 前缀与归属（`crates/kvs3-engine/src/get.rs:1254`），长度与 xxh3 的期望值也来自同一响应；配置了 mac_key 但 `row.mac` 为空时直接跳过 MAC（`crates/kvs3-engine/src/get.rs:1042`），与 legacy 的 fail-closed（`crates/kvs3-common/src/s3/http1.rs:727`）不一致。kvcat 又允许 publish 覆盖已 Present 的条目（`crates/kvs3-kvcat/src/state.rs:886`）。因此持 data token 者为任意 key 发布“seg 指向自选字节、xxh3 自洽、mac 留空”的条目，读端就会把它装入槽位并返回成功；未配置 MAC 时同样成立。前提为启用 segment 读，默认关闭；legacy 路径做不到。
- 影响：其他实例加载错误的 KV，输出被错误上下文条件化且无任何报错，多租户下可能带入他人内容；使 MAC 这一多租户必备控制失效。所需能力只是 data token，不需要 `seg/` 写权限或 MAC 密钥。
- 修复方向：配置 mac_key 时空 mac 一律拒绝该行，用独立原因 `seg_mac_missing` 做本地冷却与计数，不按 corrupt 上报（否则在 RC-67 修好前会触发大面积误墓碑）。读端校验 seg 属于 `seg/{本 ns}/`、偏移对齐且不越界。MAC 输入绑定 ns、key、len、seg、seg_off 与正文摘要（构造见 RC-98）。是否启用 MAC 与密钥指纹写入描述符，register 时比对。kvcat 拒绝用不同 xxh3 覆盖 Present 条目（RC-93）；长期以段尾自描述索引为准（RC-69）。每行多一次亚微秒级 keyed-BLAKE3，可忽略。
- 待实测：单测与端到端覆盖空 mac、错 mac、跨 ns seg、越界偏移、覆盖发布五种篡改；标准：全部拒绝，槽位内容不被当作有效。

### RC-95 [medium] 实例身份是自报字符串且共享一个 data token：重启即变、可重名、可冒充，能让全舰队读准入归零
- 领域：SE
- 成员：G-ARCH-11, I-5, SE-1
- 根因与现状：缺省 `instance_id` 取 vLLM 的 engine_id，每次启动为新 UUID；显式配置原样使用（`python/kvs3/compat.py:193`），不附加主机名或 DP rank，而部署文档让多实例共用同一份 `vllm-config.json`（`docs/install-deploy.md:294`），必然重名。kvcat 只校验共享 data token，heartbeat 的路径 id 与 claim/publish/release 的 owner 都由请求方自报（`crates/kvs3-kvcat/src/api.rs:260`、`crates/kvs3-kvcat/src/state.rs:1854`），也没有列出实例的接口。模板 IAM 允许任一实例写全部模型桶的 `kv/*`（`deploy/iam/instance-policy.json:11`），MAC 默认关闭。第一轮 SE-1 的无鉴权场景已消除，残留即此（明文传输见 RC-97）。默认部署存在。
- 影响：重名时多个引擎共用一个心跳条目，份额互相覆盖、同键重复授予；重启后的实例把自己的旧 claim 当作他人占用，最长 60 s 既写不进又在 lookup 中 RETRY；一台被攻破的主机伪造约 8 个心跳即可按 RC-01 的门槛使 70B 级 ≤128K 冷读准入归零，也能释放他人 claim 或用自洽 xxh3 覆盖其他模型的对象。单租户内网暴露面有限，多租户应按 high 处理。
- 修复方向：`instance_id` = 配置前缀+主机名+DP rank，由 tier 自动拼接，启动时向 kvcat 注册并拒绝并发重名；同名实例换代时立即撤销旧 claim。按实例签发 token 或 mTLS，kvcat 用认证主体覆盖自报的 id/owner；增加 `GET /v1/admin/instances`。IAM 模板按模型桶参数化，多租户强制 MAC。该身份是 RC-87 与 RC-03 中 claim 回收的前提。
- 待实测：DP=2 加两机同配置启动，以及伪造心跳；标准：实例数准确，重启后自有 claim 立即可重写，伪造请求被拒。

### RC-96 [medium] RustFS、kvcat 与运行镜像都以 root 运行，没有沙箱加固
- 领域：SE
- 成员：OR-34
- 根因与现状：两个 systemd unit 没有 `User=` 与任何沙箱指令（`deploy/kvcat/kvcat.service:8`、`deploy/rustfs/rustfs.service:8`），镜像显式 `USER root` 且不再切换（`deploy/docker/Dockerfile:73`），README 要求凭据 root:root 0600；而 RustFS 上游 unit 使用专用用户加多项沙箱，vLLM 基础镜像自带非 root 用户。直接加 `User=` 会被三处卡住：凭据校验要求模式严格 0600 且属主为当前用户（`python/kvs3/config.py:732`，引擎与 kvcat 同样检查 0600）；`nvme smart-log` 需要特权（`crates/kvs3-kvcat/src/dwpd.rs:89`）；镜像内目录属主。默认部署存在。
- 影响：进程被攻破即获得宿主或容器 root 与全部挂载凭据；本身不构成漏洞，影响取决于其他缺口（如 RC-92、RC-93）是否被利用。
- 修复方向：`rustfs.service` 以上游 unit 为基线叠加所需环境变量。`kvcat.service` 用专用用户或 DynamicUser，以 LoadCredential 下发 token 与 S3 凭据，配置 `ProtectSystem=strict`、空 CapabilityBoundingSet、RestrictAddressFamilies、SystemCallFilter、IPAddressAllow 白名单。写量计量改读 `/sys/block/<dev>/stat`，去掉 root 依赖（RC-83）。凭据校验放宽为“无 group/other 位”，接受 0400 与 root 属主加进程属组可读，否则 LoadCredential 与 K8s Secret 都无法使用。镜像提供基于上游 vllm 用户（UID 2000）的非 root 变体与 `--cap-drop=ALL` 示例。
- 待实测：改造前后的 `systemd-analyze security` 评分，UID 2000 下 lint 与引擎初始化；标准：两个 unit 评分 ≤3.0，非 root 镜像全功能可用。

### RC-97 [medium] 三条链路全部明文 HTTP，对象存储抽象不可替换，`put_conditional` 默认静默退化为无条件写
- 领域：SE
- 成员：OR-33
- 根因与现状：引擎到 RustFS、引擎到 kvcat、kvcat 到 RustFS 都是手写 HTTP/1.1 明文，配置校验与 URL 解析两处拒绝 https（`crates/kvs3-engine/src/config.rs:414`、`crates/kvs3-common/src/s3/http1.rs:1206`）；healthz 与 metrics 与数据路由同端口免鉴权（`crates/kvs3-kvcat/src/api.rs:23`）。SigV4 只签请求头（UNSIGNED-PAYLOAD），响应无签名，完整性靠对象自带的 xxh3 头与默认关闭的 HMAC。`ObjectStore::put_conditional` 的默认实现丢弃 `if_match` 后做普通 put（`crates/kvs3-common/src/s3/mod.rs:211`），未来任何未覆写的实现都会让 epoch CAS 静默失效。默认部署存在。
- 影响：同网段可窃听由 prompt 派生的 KV 与全舰队共享的 data token，后者又是 RC-93、RC-94、RC-95 的入口；利用需处于存储网络路径上，专网是此类系统的常规前提，故不升级。
- 修复方向：数据面（线速 11.5 GB/s）不走 TLS 代理，保持专网明文或 RDMA，把对象 MAC 设为多主机部署的默认要求。控制面流量小，直接给 kvcat 客户端与服务端加 rustls 或 mTLS，顺带保护 token。`put_conditional` 去掉默认实现、改为必须实现，让遗漏在编译期暴露，并增加 If-None-Match 供 fencing 使用（RC-78）。数据面抽象用泛型静态分发的独立 trait，避免热路径动态分发；metrics 与 healthz 提供独立监听地址。
- 待实测：控制面启用 TLS 前后的 claim/delta/heartbeat 时延，数据面启用 MAC 的 CPU 增量；标准：控制面 p99 增加 <1 ms，GET 吞吐下降 <2%。

### RC-98 [medium] kv-mac 只经 64 位非密码学 xxh3 间接绑定正文，且输入直接拼接、没有域分隔
- 领域：SE
- 成员：V-CODE-2-A3, SE-3
- 根因与现状：`kv_mac_hex_with_key` 对 ns、key、xxh3 三段文本直接拼接做 keyed-BLAKE3（`crates/kvs3-common/src/xxh3.rs:28`），正文只通过 64 位 xxh3 间接绑定；segment 路径沿用同一构造（`crates/kvs3-engine/src/get.rs:1043`）。xxHash 官方声明其不是密码学哈希。第一轮 SE-3 中长度前置校验与 `mac_key_file` 已落地，MAC 不覆盖 body 是其核心残留；明文传输与桶通配授权由 RC-97、RC-95 承担。仅在启用 MAC 时相关，默认关闭；对既有 xxh3 构造不同正文的可行性未经实验。
- 影响：即使修复 RC-94，能写对象的对手一旦对某个已知 (key, xxh3, mac) 构造出同摘要的不同正文，就能在 MAC 开启时替换内容。当前固定格式下未见可利用的拼接歧义，但缺少长度前缀与域分隔。
- 修复方向：启用 MAC 时改为对正文做流式 keyed-BLAKE3，在 GET 直写槽位与 PUT 发送过程中增量 update，替代 xxh3 那一遍，而不是再加一遍；输入用带长度前缀的编码绑定 ns、key、len（segment 另加 seg 与偏移），并带版本与域标签；头部携带密钥 ID，支持双密钥轮换（RC-71）。未启用 MAC 时保持 xxh3 作纯校验和。新旧 MAC 格式并存期由描述符声明，不做静默回退。默认策略须待 CPU 实测后再定。
- 待实测：目标 CPU 上 20 MiB 流式 keyed-BLAKE3（AVX2/AVX-512，单线程与多线程）的 GB/s 与端到端影响；标准：对象级并行后仍可达 ≥10 GB/s，否则仅在多租户强制。

### RC-99 [medium] 多租户能力只有库函数：没有可运行网关，tenant 解析后无人消费，文档字段名与代码不符
- 领域：SE
- 成员：OR-42
- 根因与现状：仓库只提供 `rewrite`（剥离客户端字段、按租户密钥注入 cache_salt、签发提示，`python/kvs3/gateway/plugin.py:53`）、签名校验与解析函数，没有可运行的网关进程、部署模板或健康检查；租户密钥表默认为空（`python/kvs3/gateway/plugin.py:14`）。tenant 解析进 `ReqState` 后再无读取点（`python/kvs3/request_state.py:157`）。文档三处不符：两处把签名字段写成 `gateway_sig`（代码为 `sig`，`python/kvs3/hints.py:10`），一处称 `kvs3.tenant` 会写入 metadata 或 tenant 维度（`docs/config-reference.md:408`）。租户隔离实际只依靠所有请求都经过会注入盐的网关。直连部署即无隔离。
- 影响：没有新增的直接危害（直连的隔离水平与原生 vLLM 相同），但会误导多租户部署与网关实现者：按文档字段名签发的提示会被拒，请求全部落为 auto 类。
- 修复方向：先更正三处文档，并明确写出“没有网关时不提供租户隔离”。若交付网关：提供示例进程、部署模板与“所有入口都注入 cache_salt”的端到端测试，以及密钥轮换说明；选实例改一致性哈希（与 RC-89 的路由评估一致）。tenant 若进指标，用采样审计日志或限定基数的分桶，不在调度线程热路径上打高基数标签；否则从 `ReqState` 移除该字段，避免虚假承诺。多租户部署同时要求 RC-95 的按实例令牌与 MAC。
- 待实测：两个租户发送相同前缀，经网关与直连各一次；标准：经网关跨租户命中为 0，文档示例可直接通过签名校验。

### RC-100 [low] 签名 hint 没有重放去重，digest 未绑定请求，且每请求在调度线程读一次密钥文件
- 领域：SE
- 成员：OR-44
- 根因与现状：`verify_hint` 检查字段、|now−ts|≤300 s（`python/kvs3/hints.py:66`）、nonce/digest 非空（`python/kvs3/hints.py:71`）与 HMAC，但 nonce 不记录、digest 不与任何请求内容比对；按现有 digest 定义（租户加正文），引擎侧也无从校验。同一签名 hint 在 300 s 内可用于其他请求，直接采用其 class/tenant/persist/max_offload_tokens。signed 模式下每个请求都在调度线程上重新读取密钥文件（`python/kvs3/request_state.py:122`）。R4 所列“all 模式仍取客户端 max_off”是预期行为而非缺陷。默认模式为 signed，但未配置密钥时提示一律被拒。
- 影响：重放只能改变对手自己请求的缓存策略，且受写预算与 pending 上限约束，前提还要能截获机群内明文链路；密钥文件读取估为每请求十微秒量级。
- 修复方向：网关改签 tier 可验证的字段（请求 ID），tier 校验 `ctx.req_id`，与正文摘要脱钩，因此不需要 nonce 存储；时间窗可缩到分钟级。密钥按 mtime 缓存并由后台低频刷新，支持新旧双密钥以便轮换，去掉调度线程上的文件 I/O。防截获依靠控制面 TLS（RC-97）。与 RC-99 的字段名更正同批修改，避免协议变两次。
- 待实测：同一签名 hint 用于两个不同 req_id，并统计 `on_new_request` 中的文件读取次数；标准：第二次被拒，热路径文件读取为 0。

### RC-101 [low] 凭据结构派生 Debug，生产镜像内置无鉴权管理接口的 mocks3
- 领域：SE
- 成员：G-ENG-15, SE-5
- 根因与现状：第一轮 SE-5 的内网地址、默认口令与已提交 .so 均已清理；残留：`Credentials`（`crates/kvs3-common/src/s3/sigv4.rs:8`）与 kvcat `Config`（`crates/kvs3-kvcat/src/config.rs:118`，还派生 Serialize）仍派生 Debug，当前未发现 `{:?}` 输出，属潜在泄露。运行镜像把 mocks3 装进 `/opt/kvs3/bin`（`deploy/docker/Dockerfile:94`），其 `/_mock` 管理接口无鉴权、测试凭据硬编码（`crates/kvs3-mocks3/src/main.rs:19`），违背计划自身“生产镜像不包含 mocks3”的要求（`dev-docs/kvs3-dev-plan.md:1932`）。pyo3 通告由 RC-56 处理，rustfs.env 缺凭据由 RC-92 处理。
- 影响：均为低概率：密钥可能随未来的调试日志外泄；镜像内多出一个可被误启动的服务，配合 `--network host` 与 0.0.0.0 监听会对外暴露对象读写与故障注入接口。
- 修复方向：为含密钥的结构手写脱敏 Debug（或用 secrecy 类型封装），kvcat `Config` 的令牌与密钥字段标注 `#[serde(skip_serializing)]`，并加单测断言 Debug 与 JSON 输出不含明文。运行镜像默认去掉 mocks3，另出测试镜像或用构建参数控制；镜像冒烟检查断言生产镜像中不存在该文件。引入结构化日志（RC-50）时把凭据字段列入禁止清单。
- 待实测：无（单测与镜像内容断言即可判定）。

### RC-102 [low] SigV4 解析按字节下标切 `&str`，非 ASCII 输入可 panic（可达面仅 mocks3）
- 领域：SE
- 成员：OR-45
- 根因与现状：`parse_amz_date`（`crates/kvs3-common/src/s3/sigv4.rs:54`）与 `percent_decode`（`crates/kvs3-common/src/s3/sigv4.rs:194`）按字节下标切字符串，切点落在多字节字符内部即 panic。mocks3 在验签之前就对请求路径调用 `percent_decode`（`crates/kvs3-mocks3/src/api.rs:134`），未鉴权输入即可到达；引擎与 kvcat 只作为 S3 客户端使用签名函数，输入为自生成的纯 ASCII，不受影响。R4 设想的“URI 解析限 ASCII”在锁定的 http 1.6.0 下不成立，是否真能送达还取决于 hyper/httparse 是否放行原始 UTF-8 字节。生产默认部署不触发（除非误启动镜像内的 mocks3，见 RC-101）。
- 影响：单个测试请求处理任务 panic 或连接重置，不影响数据面；价值主要在于它是模糊测试可直接捕获的样本。
- 修复方向：全程按字节解析：`parse_amz_date` 先要求 `is_ascii()`，`percent_decode` 在字节切片上做十六进制解码、非法序列原样保留。补非 ASCII 负向单测，并把 `parse_amz_date`、`percent_decode`、`canonical_query` 列为 RC-46 的首批 fuzz 目标；mocks3 对非法路径返回 400。改动不触碰签名结果，用既有签名向量回归即可。
- 待实测：向 mocks3 发送 `%` 后紧跟多字节字符的原始请求，并 fuzz 上述三个函数；标准：任意 UTF-8 输入不 panic。

## 附录 A 成员之间矛盾的裁定

1. RC-26：一审称默认配置必然触发，finder 称 `/snapshot`“基本返回 503”。裁定：需要 durable 的百万级目录，默认约 1.6 万对象不触发；成功率随键数与写入频率变化（1M 键 λ=5 为 52%–93%，5.5M 键 ≤7.5%）；100 实例的无效 S3 流量上界取约 0.5 GB/s，而非 0.5–2.5 GB/s。
2. RC-25：state 触顶阈值有 75–110 万（R4）、34–49 万、36–51 万等多组，并有“模板部署 2–3 小时即写到”之说。裁定：按实测格式为 51.5/45.6/36.4 万对象（legacy/segment/加 MAC）或 104 万条 frontier；默认 TTL 下对象路径不可达，只有 frontier 路径可达，V-EFF-1-A3 因此由 medium 升为 high 并合并于此。
3. RC-04：单作业吞吐上限 3.2–4.6 与 4.8–7.5 GB/s 两组，差异来自内核拷贝速率假设。裁定：取 3.2–7.5 GB/s，列为必测项；串行于一核的结构性结论不受影响。
4. RC-01：G-EFFD-03 标题称 N≥4 时大行模型冷读永不准入。按 `policies.py` 与模板系数重算：N=4 时 ≥97,856 token 仍可准入，N≥8 时 128K 以内才全部拒绝。
5. RC-05：回执迟到概率 A-EFFC-01 估 55%–89%（只计首个预填充步），A-ARCH-01 估 77%/53%/约 10%。核对 vLLM 0.35.0：store 拷贝推迟到下一步开始才提交、该步结束才回报，应按前两步时长计算；8192 预算下为 77%/53%/5%，2048 预算下约 79%。
6. RC-14：OR-14 的修复建议 segmap 失败时降级为逐键 legacy GET，OR-10 判其不可采用。核对 `get.rs`：segment chunk 的 legacy GET 必得 404 并上报 absent，进而被误墓碑。裁定采用 OR-10：瞬时失败、不上报 absent、不降级。
7. RC-94：V-CODE-1-A02 建议空 mac 按损坏处理，OR-37 要求不得按 corrupt 上报。裁定：拒绝该行，但只用独立原因做本地冷却与计数，直到 RC-67 修复。
8. RC-41：R4 把 `_epoch.json` 归为旧版升级场景并称 snap-latest 回退 403。核对代码与策略：全新部署必经 `_epoch.json`，默认即坏；snap-latest 的两种键均已被实例策略覆盖，该子项不成立。
9. RC-42：启用后 real 用例“4 个全部 TypeError”与“3 个”不一致。裁定：3 个在 `_req_ctx` 处失败，fenced 用例不经过它，但被测 tier 仍继承 mock 基类。
10. RC-10：成员称写熔断误开 30 s 后由 HEAD 探针恢复，V-ENG-2-A1 称不会闭合。裁定：探针键被授权时约 30 s 恢复，模板 IAM 下恒 403、直到进程重启；“超过 1.2 GB 的作业必然尾部取消”不成立，正确约束是单实例需持续约 430 MB/s。
11. RC-83：G-EFFC-12 称写寿命保护不起作用，G-ENG-05 称用量为 0 时没有任何日志。裁定：静态写预算仍由引擎执行，失去的是校准与告警；用量与记账相差超过 5% 时有 stderr 告警；模板同机拓扑下 statvfs 可用。
12. RC-84：过度淘汰量有“最多 4 倍”、70%–90%、9%–22% 三种。裁定：实测删除速率下总体约 8%–20%，删除远快于空间回收时才接近 2.7 倍；主要危害是各 kvcat 等量淘汰使小桶被清空。
13. RC-66：R4 与文档推荐每桶一个 kvcat，G-ARCH-09/V-ARCH-A2 指出这会把整机资源重复计算 K 次。裁定：优先单 kvcat 多桶，保留单点仲裁；坚持每桶一个时必须同时下发配额。
14. RC-63：V-CODE-1-A01 把写令牌桶当作限速，得出“上传 154.6 s”。裁定：令牌桶只决定放行或跳过；长前缀首先是写不全，其次才是链头先过期。
15. RC-21：G-CODE-11 终审为 medium，OR-15、G-EFFD-10、V-EFF-2-A04、A-CODE-04 为 low；并发上限有 64 与 12–16 两说。裁定：默认关闭且无模板启用，定 low；生产行大小下为 12–16 路，64 路只在行 ≤4 MiB 时成立。
16. RC-31：G-EFFC-08 终审为 low，G-CODE-06 与 A-ARCH-03 为 medium。裁定 medium：当前不显现只因 segment 关闭且 TTL 为 300 s，关闭 TTL 并启用 segment 后直接决定有效容量。
17. RC-73：一说断言使 EngineCore 出错且槽位永久 deferred，一说仅本次重置中止。裁定后者：下一次 `drain_jobs` 会释放，重试可恢复。
18. RC-02：成员称可由 `frontier_counts_len` 恒为 4096 观察到。核对指标定义表：该键不导出，真实 vLLM 下只剩 L2 drop 计数上升可见。
19. RC-44 与 RC-17：NIXL 手写 ABI“无法核对”与“和 1.6.0 头文件一致”不同。裁定：库名与配置结构已比对一致，其余约 20 个函数签名仍未核对。
20. RC-36 与 RC-91：前者要求新旧布局合并去重，后者指出旧布局枚举没有归属过滤。裁定：先按桶归属过滤，再合并，否则会扩大跨模型污染。
21. RC-74：一审称被取消的行以 skipped、success=True 上报。裁定：真实引擎因 failures 为 bytes 会记为 failed（RC-64）；不违反 vLLM 契约、损失有上界，级别为 low。
22. RC-48：成员称调度线程上的 tier 方法耗时没有任何度量。裁定：lookup 已由上游 vLLM 直方图覆盖，缺的是其余方法。
23. RC-37：1M 墓碑排空时间 R4 估约 250 s。裁定：未计入 S3 删除时延，按开发者实测约 237 obj/s 约需 70 min，瓶颈是删除吞吐而非遍历，级别 low。
24. RC-20：每对象锁或信号量操作次数有 9–12、16、约 18 三种。逐行计数后取约 18 次，仍是微秒级常数项，级别 low。

## 附录 B 跨条目的顺序约束

1. 启用 segment 之前：先完成 RC-67、RC-68、RC-69、RC-94，再处理 RC-31 与 RC-35；RC-41 中给 kvcat 放开 `seg/*` Delete 必须排在最后，它是目前唯一挡住误删的屏障。
2. 默认映射改为 durable（RC-63）之前：先完成 RC-62（否则放大旧权重 KV 复用）、RC-25 与 RC-26（目录变大后立即触发）。
3. 放宽读准入（RC-01）须与 RC-07、RC-08、RC-09 同批设计；写熔断误触发（RC-10）须与 RC-41 的探针修复同批。
4. 性能与控制面改造之前：先有 RC-40（CI 变绿）、RC-43（可信基准）与 RC-47（真直方图），否则前后数据不可比。
5. state/WAL 格式只迁移一次：RC-25、RC-33、RC-81、RC-85、RC-90 合并设计。
