# 目录分册：内存内核、持久化、快照协议、删除与对账

> 受 `R5_DEV_PLAN.md` 第 2、3 节约束，代码基线 `7cf9893e36`，`path:line` 均指该提交；标“新”的文件或类型尚不存在。
> 数字标注沿用主文档：**实测**、**引用**、**推导**、**【待实测】**。标“实测（Node 仿真）”的数字来自本分册编写时在 Apple M4 上跑的 JavaScript 原型，只证明算法与量级，最终以 Rust 测试为准。单独出现的 HEAD 指代码基线；HTTP 方法一律写作“HEAD 请求”。

## 1. 范围与现状

### 1.1 范围

归属契约：主文档 §3.2（4）–（6）（`LEASE` 与 FENCE 的流程除外）、kvcat 侧 `features`。17 个工作项、68 人日。

| 阶段 | 合入次序（箭头为硬依赖） |
|---|---|
| P0（9.5 人日） | CP-01 → CP-02；CP-03 与它们并行，只依赖 EN-02 |
| P2（51 人日） | CP-07 → CP-08；CP-04 → CP-05、CP-06；SE-02 → CP-10；SE-02、CP-07 → CP-09；CP-09、CP-10 → CP-11；CP-07、SE-02 → CP-12 → CP-13、CS-03 |
| P5（7.5 人日） | CP-13、CS-03、CS-06 → CS-09；CS-07、CS-08、CS-09 → CS-10 |

CP-10 不依赖 CP-09，因此持久化层不能直接读内核内部结构：两者只通过 SE-02 交付的 `Commit` 收口与 `ObjRec`（§1.4 G-5）相接。取锁与遍历统一经 `NsCell`，它与 `Env` 都由 CP-09、CP-10、CP-12（`Env` 另含 AV-03）中先合入者建立；CP-09 之前，`NsCell` 只是旧内核上的一层门面（CP-10 设计 2）。因此这几项谁先合入都成立。

### 1.2 今天的代码做了什么，坏在哪里

kvcat 是单进程：一张 `RwLock<HashMap<String, NsState>>`（`crates/kvs3-kvcat/src/state.rs:1281`）装下全部命名空间，六个后台循环和全部 HTTP 处理函数共用它。

| 位置 | 今天的行为 | 可度量的后果 | 消除它的工作项 |
|---|---|---|---|
| `crates/kvs3-kvcat/src/snapshot.rs:375`、`crates/kvs3-kvcat/src/snapshot.rs:381` | 每 300 s 在读锁内深拷贝整个 ns，写成一个对象；写出时不看大小 | 压缩后 >64 MiB 即读不回来（`crates/kvs3-common/src/s3/http1.rs:116`）；5.5M 对象停顿 1.7–4 s（引用 RC-25） | CP-02 止血，CP-07 去长锁，CP-10、CP-11 换格式 |
| `crates/kvs3-kvcat/src/main.rs:110`、`crates/kvs3-kvcat/src/main.rs:121`、`crates/kvs3-kvcat/src/main.rs:415` | 逐 ns 串行加载，任一失败重试 12 次后退出；加载完才监听 | 一个 ns 损坏拖垮全部；10M 对象约 5–7.5 分钟不可用（引用 RC-28） | CP-02、CP-11 |
| `crates/kvs3-kvcat/src/snapshot.rs:756`、`crates/kvs3-kvcat/src/snapshot.rs:814` | WAL 列举或读取失败只打日志，带着残缺状态上线 | 一次瞬时错误丢失 ≤300 s 已落盘变更（引用 RC-81） | CP-02、CP-11 |
| `crates/kvs3-kvcat/src/state.rs:1728` | 只检查 `since` 过旧；`since` 大于服务端 seq 或日志为空时返回空增量 | 重启后引擎静默停在旧视图，最长 600 s | CP-02、CP-11 |
| `crates/kvs3-kvcat/src/state.rs:1418`、`crates/kvs3-kvcat/src/state.rs:1435`、`crates/kvs3-kvcat/src/state.rs:1550` | 快照命中要求 seq 相等，构建期间有一次变更即作废 | 5.5M 键、每秒 5 次变更时成功率 ≤7.5%（推导） | CP-04 |
| `crates/kvs3-common/src/fuse16.rs:44`、`crates/kvs3-common/src/fuse16.rs:49` | xor 结构按 1.15 倍加 2 的幂定容，第三个下标只剩 22 位哈希 | 2.44–4.9 B/键；约一成规模区间先失败两次（引用 RC-34） | CP-05 |
| `crates/kvs3-engine/src/lib.rs:2590`、`crates/kvs3-engine/src/lib.rs:2474` | 压实内联在增量循环，失败后每秒整份重下 | 100 实例约 0.5 GB/s 无效读，增量周期拖到 5–6 s（推导） | CP-06 |
| `crates/kvs3-kvcat/src/state.rs:2119`、`crates/kvs3-kvcat/src/gc.rs:560` | 心跳取目录写锁；GC 每个 tick 在写锁内全表扫描 claims 与 frontier | 任何 O(N) 读锁都变成全服务停顿，引擎 claim 1 s 超时丢整作业 | CP-07 |
| `crates/kvs3-kvcat/src/state.rs:2468` | retire 在写锁内逐键处理 | 5.5M 对象停 8–28 s（推导） | CP-08 |
| `crates/kvs3-kvcat/src/state.rs:141`、`crates/kvs3-kvcat/src/state.rs:201`、`crates/kvs3-kvcat/src/state.rs:223` | 67 字节的十六进制键在五个以上的索引里各存一份 | 0.7–0.9 KB/对象（推导） | SE-02 先换键类型，CP-09 换内核 |
| `crates/kvs3-kvcat/src/snapshot.rs:139`、`crates/kvs3-kvcat/src/snapshot.rs:212` | WAL 复用客户端 `Delta`，无时间戳、无版本；重放一律用当前时间 | TTL、宽限、LRU 每次重启被重置；旧二进制静默丢字段 | CP-10、CP-11 |
| `crates/kvs3-kvcat/src/gc.rs:651`、`crates/kvs3-kvcat/src/gc.rs:864` | 取出到期墓碑后无锁发删除，不复核；失败 10 次永久搁置（`crates/kvs3-kvcat/src/state.rs:606`） | 重写的健康对象可被删；搁置键永远不可重写 | CP-12 |
| `crates/kvs3-kvcat/src/gc.rs:19`、`crates/kvs3-kvcat/src/gc.rs:760` | 解析失败的键、上报的段名都按原串删除 | 持 data token 即可删任意对象 | CP-01 断言，SE-02 强类型 |
| `crates/kvs3-kvcat/src/reconcile.rs:172`、`crates/kvs3-kvcat/src/reconcile.rs:217`、`crates/kvs3-kvcat/src/reconcile.rs:417` | HEAD 请求回 404 的键整轮后盲删；每小时逐 ns 全量 LIST，启动再全桶 LIST | 误删窗口＝整轮剩余时间 | CP-13 |
| `crates/kvs3-kvcat/src/gc.rs:154` | corrupt 上报在头部一致时不读正文即驳回 | 正文损坏的对象永久毒化 | CS-03 |
| `crates/kvs3-kvcat/src/reconcile.rs:316`、`crates/kvs3-kvcat/src/reconcile.rs:329` | 内存无引用且超过 1 h 的段一律删除 | 目录状态丢失即批量删除健康段 | CP-01 关闭，CS-09 重做 |
| `crates/kvs3-kvcat/src/state.rs:1036`、`crates/kvs3-kvcat/src/api.rs:89` | “直方图”是 1,024 条滑动窗口；`healthz` 恒为 ok | 9–17 分钟后计数封顶（引用 RC-47），改造前后不可比 | CP-03 |

### 1.3 目标结构

```text
 HTTP (axum)
   │  中间件：MatchedPath 计量(CP-03) → 鉴权 → 过载分道(CP-07) → 强类型解析(SE-02) → 加载门(CP-02)
   ▼
 NsRegistry ── ns16 → Arc<NsCell>
                 ├ NsMeta        原子量：活跃时间、读写开关、seq、durable_seq、加载态；wake
                 └ core: 每 ns 一把读写锁
                     ├ Slab 96 B/对象 + 4,096 个索引子表            (CP-09)
                     ├ 时间轮：叶子 LRU×3 类 / temp TTL / 墓碑到期   (CP-09)
                     ├ ChangeLog  按键变更数限额，floor 为下界       (CP-04)
                     └ Commit 收口：状态 + 日志 + WAL 记录 + 分片摘要 (SE-02)
        │短锁分批复制         │mem::take                 │到期墓碑
        ▼                     ▼                          ▼
   快照构建(CP-04/05)    WAL 冲刷 ≤1 s(CP-10)      删除状态机(CP-12)
   bf16 / fuse16         checkpoint 256 片          意图落盘→复核→DELETE→PURGE
        │                 MANIFEST If-Match              ▲
        ▼                     │                          │ 孤儿、损坏、缺失
   /snapshot + /delta         ▼                    对账(CP-13) 复核(CS-03/CS-09)
        │              kvcat-meta/{bucket}/{ns16}/v2/
        ▼                     │ 恢复、时间线(CP-11)
   引擎 presence(CP-06) ◄─────┘
```

### 1.4 贯穿全部工作项的规则

- **G-1 键**：`KeyId([u8;36])` ＝ 32 B 哈希 ‖ 组号 u32 **大端**，与 vLLM `OffloadKey`（`crates/kvs3-common/src/key.rs:21`）和引擎 `PresKey::Raw`（`crates/kvs3-engine/src/presence.rs:24`）逐字节相同，内存、磁盘、段索引共用。`KeyId::NONE`＝全零，表示无父键。checkpoint 片号＝`key[0]`；索引子表号＝`key[0]<<4 | key[1]>>4`。
- **G-2 序号与批**：每 ns 一个 u64 `seq`。一次 `Commit` 是一批，占一个 seq；批内键互不相同，≤1,024 键。WAL 段只在批边界切开。于是“重放跳过 `seq ≤ mod_seq`”对单键是精确的，恢复点也不会落在半批上（否则引擎的本地 seq 等于 `fork_seq` 却多见了半批变更，永远不会重载）。
- **G-3 日志下界**：`ChangeLog.floor` 的定义是“所有 seq > floor 的存在性变更都在日志里”。`since < floor` 或 `since > seq` 一律 410，日志为空时同样判断。
- **G-4 锁**：次序固定为 registry → ns core → 叶子锁（指标、信号）。core 锁内不得 await、不得做 I/O、不得做编解码与建过滤器；单次持锁 ≤512 个随机槽访问或 ≤4,096 个连续元素，目标 ≤1 ms。10M 对象时一次随机槽访问约 0.6 µs（实测，Node 仿真），512 次约 0.3 ms。
- **G-5 收口**：目录的一切变更只经 `Commit`（SE-02）。它在同一临界区内完成五件事：改状态、写 ChangeLog、追加 WAL 记录、更新分片摘要、登记 v1 脏键。任何绕过它的写法由可见性（字段私有）阻止。
- **G-6 可注入环境**：时钟、随机数、派生任务与 CPU 密集计算只经 `Env`（CP-10 设计 11，由先用到它的工作项建立，接口与 `verification` 分册 EN-20 一致），存储只经 `ObjectStore`，容器用 `Map`、`Set` 别名。`Env` 是具体类型而非泛型参数。`persist2`、删除状态机、对账中不得出现 `SystemTime::now()`、`tokio::spawn`、`spawn_blocking`，由 EN-20 的仿真直接驱动。
- **G-7 删除**：kvcat 对 S3 的删除只有一个调用点 `deleter::delete_on`（CP-01），参数类型是只能由断言函数构造的 `DeletableKey`；业务代码一律经它的外层 `delete_checked`。
- **G-8 写者守卫**：所有改变桶内容的调用都经 `KvcatState.store` 发出，任何模块不得另建或缓存底层存储。AV-03 把它换成 `LeasedStore`：无有效租约即拒绝，删除还要求租约至少剩 2 s。数据桶删除另须先问 `deletes_allowed()`：CP-12 交付时恒为 true，AV-04 起在接管后 20 s 内为 false。

### 1.5 契约变更记录（已并入主文档）

以下各条已全部并入主文档，本表只作追溯；正文以 X-*n* 引用。每个工作项的 PR 同时更新 `ci/features.toml` 与 `docs/config-reference.md`（GP-04 检查）。

| 编号 | 主文档位置 | 变更 | 理由 |
|---|---|---|---|
| X-1 | §3 总规则、§3.2 | 键的 36 字节中组号为**大端**，是“整数一律小端”的唯一例外 | 与 vLLM 键逐字节相同，引擎零转换；同 `data-plane` 分册变更 8 |
| X-2 | §3.4 HeartbeatRequest | 增加 `caps:[string]`（[]） | `snapshot_mode=auto` 要知道每个活跃引擎的能力；kvcat 重启后实例表为空，只靠注册会把全舰队判成旧引擎 |
| X-3 | §3.2（4）MANIFEST | 增加 `role:"shadow"或"primary"`、`history:[{t:u64,f:u64}]`（≤16，与 `fleet` 分册变更 3 是同一字段）、`row_bytes:u64`、`life:"active"、"frozen"或"purging"`、`frozen_at_ms:u64`、`truncated:bool` | 防止把陈旧影子当权威加载；引擎错过两次以上分叉时仍能判定；行大小、冻结态与截断标记须跨重启，清除中断后能续做 |
| X-4 | §3.2（4）PURGE、ObjRec | `status`：0 已删除，1 本不存在，2 键不合规仅清目录，3 被明确拒绝、退回 Tomb，4 同 3 但此前有过未知结果；ObjRec `flags` bit2＝“不可复活”（墓碑来自 v1，或删除结果曾未知），bit3＝“待复核”（无 claim 的发布，对象是否存在尚未核对），bit4–6＝墓碑原因（1 LRU，2 TTL，3 缺失，4 损坏，5 孤儿，6 管理；0＝未知，按不可复活处理）；TOMB 记录 `flags` bit0＝“不可复活” | 原文只给了字段；X-7 的应答取决于墓碑原因与这些标志，而 ObjRec 没有存放原因的位置，重启后就无从判断 |
| X-5 | §3.4 Snapshot 参数、§3.2（6） | 增加 `newer_than:u64`，服务端快照不更新时回 304；flags bit1 置位的格式在末尾追加 crc32 | 避免重复下载同一份 24 MB；S3 回退读到的副本可校验 |
| X-6 | §3.2（5） | v1 状态的 `child_count` 同样写空表 | HEAD 加载后必重算（`crates/kvs3-kvcat/src/state.rs:452`）；体积降 26%，HEAD 可读上限从约 50 万升到约 67 万对象（实测，Node 仿真，zstd-3） |
| X-7 | ADR-15 | 增加两条 claim 语义：Tomb 原因为 LRU 或 TTL 且从未发出过删除时，claim 直接复活并回答 `exists`；原因为缺失、损坏、孤儿时回答 `granted`。两条只在 `delete_mode=on` 时生效，`legacy`、`audit` 下 Tomb 仍一律答 `tombstoned` | 前者省一次整行重写，后者是 CS-03“≤60 s 可重写”的前提；两个取值 HEAD 引擎都认识。旧执行器不标记在途的删除，若提前放行，会把正在删除的对象当作存在 |
| X-8 | §3.6、§3.7 | `segment_v1_unsafe` 注明两侧都有；kvcat 新增参数 `reconcile_pages_per_s`（u32，默认 5，范围 1–1,000）与 `ckpt_round_s`（u64，默认 4,096，范围 60–86,400，同 `verification` 分册差异 D5） | 互锁必须在服务端也生效；重建、压测与混沌用例需要调速 |
| X-9 | §3.8 | 追加 §1.6 的指标 | 现清单没有持久化失败、发布拒绝、隔离等值守必需的信号 |
| X-10 | §3.4 | `RetireResponse` 增加 `seq:u64`、`durable:bool` | retire 即时返回，运维工具需要知道何时已落盘 |
| X-11 | CP-05 验收 | “≤2.4 B/键”限 n ≥350,000；更小的 n ≤4.0 B/键 | 小规模下单次成功率要求更宽的段（最差在约 1,000 键，3.93 B/键），绝对大小 <0.9 MB |
| X-12 | §3.4 新增路由 | 规定 `GET /v1/readyz` 的应答体：`ready:bool`、`reasons:[string]`、`degraded:[string]`；AV-03 起另有 `role`、`holder`、`addr`、`writer_epoch`，AV-05 起 `writes:bool`，AV-08 起 `buckets[]`，均可缺省。`ready=true` 回 200，否则 503 | 原文只列了路由；四个分册都读它，字段须有一处定义 |
| X-13 | ADR-11 | 与 `verification` 分册差异 D2 合并写入：时钟、随机数、派生任务之外，CPU 密集计算也只经 `Env`（`cpu(f)`：生产为 `spawn_blocking`，仿真就地执行） | 编解码若直接进阻塞池，仿真的调度次序不可重现 |
| X-14 | §3.4 Delta、HeartbeatRequest | 带 `timeline` 的增量请求得到 200，即表示 `since` 在两条时间线的公共前缀内，引擎须在同一临界区采用应答的 `timeline` 与 `seq`；注册与心跳的 `timeline` 填引擎已完成重放与重新注册的那一条 | 只推进 `seq` 而保留旧时间线，下一次请求就会越过 `fork_seq`，得到多余的 410 与整份重载；重放所需的 `fork_seq` 则必须按旧时间线计算 |
| X-15 | ADR-10 正确性 | 补一句：`state_format=v2` 时，标为 seq0 的模糊快照须等 `durable_seq` 不小于收集结束时的 seq 才对外给出（含 `snap-latest`） | 原证明假定历史不分叉。未落盘的变更随崩溃消失后，这份快照会把它们留在引擎视图里，而引擎的 seq ≤ `fork_seq`，按协议不重载 |
| X-16 | ADR-15 | “失败按 5→300 s 退避”限于被明确拒绝的键，结果未知的按 1→30 s 重发；`gen` 由“发布即加一”改为取自 ns 级计数器；v1 期间的“落盘”改为等待覆盖该墓碑的那一段 WAL，不强制冲刷 | 结果未知的键对 claim 恒答 `busy`，间隔过长会一直挡住重写；对象被清除后槽内的计数随之消失，逐槽加一会让新旧化身同号；墓碑宽限 ≥60 s 而 v1 WAL 周期 30 s，几乎总已覆盖 |

### 1.6 新增指标与日志事件

前缀 `kvs3_kvcat_`，除注明外为 counter。既有名称不变。

| 名称 | 工作项 | 说明 |
|---|---|---|
| `publish_rejected_total{reason}` | CP-01、SE-02、CS-07 | `segment_v1`、`bad_key`、`bad_len`、`conflict`、`needs_claim`、`deleting`、`over_limit`、`bad_seg` |
| `strict_would_reject_total{route}` | SE-02 | `strict_parse=false` 时本应 400 的请求 |
| `persist_total{kind,result}` | CP-03、CP-10 | kind：`v1_state`、`v1_wal`、`snapshot`、`wal`、`ckpt`、`manifest`；result：`ok`、`error`、`conflict`、`oversize` |
| `persist_lag_ms{ns}`（gauge） | CP-03 | 最老一条未落盘变更的年龄 |
| `loop_age_ms{loop}`（gauge） | CP-03 | 各后台循环距上次完成的时间 |
| `process_resident_bytes`（gauge） | CP-03 | 常驻内存；灰度闸门与 KPI-26 的读数来源 |
| `overload_rejected_total{lane}` | CP-07 | 因过载返回 503 的请求 |
| `snapshot_builds_total{ns,result}` | CP-04 | `ok`、`raced`、`filter_failed`、`not_durable` |
| `shadow_mismatch_shards{ns}`（gauge） | CP-11 | 影子摘要不一致的分片数 |
| `quarantined_keys{ns}`（gauge） | CP-12 | 暂不授予 claim 的键 |
| `verify_total{kind,verdict}` | CS-03 | 复核裁决 |
| `reporters_isolated`（gauge） | CS-03 | 被隔离的上报实例数 |
| `reconcile_pages_total{result}` | CP-13 | 对账 LIST 页 |
| `seg_objects{ns,state}`、`seg_dead_bytes{ns}`（gauge） | CS-09、CS-10 | 段数与碎片字节 |

tier 侧（前缀 `vllm:kv_offload_rustfs_`，CP-06）：`resync_total{reason,result}`、`presence_entries{kind}`（gauge）。

## 2. 工作项

### CP-01 kvcat 特性容器、段互锁与删除键断言

**目标与关联问题**

RC-59（kvcat 侧）、RC-41、RC-67、RC-69、RC-93。完成后：新开关不会让回滚的二进制起不来；无论请求内容、无论目录状态是否丢失，kvcat 只会对 `kv/{本 ns}/` 的规范键发出删除；全新部署不再因 `_epoch.json` 的 403 退出。

**现状**

- 未知配置键是致命错误（`crates/kvs3-kvcat/src/config.rs:119`），校验不含 `write_meter_source` 取值、`verify_max_queue=0` 与浮点有限性（`crates/kvs3-kvcat/src/config.rs:326`）。
- 键解析失败时按原串删除（`crates/kvs3-kvcat/src/gc.rs:17-22`）；段行用上报的 `seg` 原串作删除目标（`crates/kvs3-kvcat/src/gc.rs:760`）；publish 不校验 `seg`（`crates/kvs3-kvcat/src/state.rs:1889`）。
- S3 删除有五个调用点：`crates/kvs3-kvcat/src/gc.rs:325`、`crates/kvs3-kvcat/src/gc.rs:864`、`crates/kvs3-kvcat/src/reconcile.rs:220`、`crates/kvs3-kvcat/src/reconcile.rs:362`、`crates/kvs3-kvcat/src/snapshot.rs:339`；其中 ns 回收只看 HTTP 200（`crates/kvs3-kvcat/src/gc.rs:328`），而 RustFS 对逐键拒绝仍回 200（`rustfs-1.1.0:rustfs/src/app/object/delete.rs:834`）。
- 段清扫无条件执行（`crates/kvs3-kvcat/src/reconcile.rs:262`），启动时立即跑一轮（`crates/kvs3-kvcat/src/main.rs:425`）。
- 分区 epoch 文件 404 后读根级 `_epoch.json`（`crates/kvs3-kvcat/src/state.rs:2309`），403 即退出（`crates/kvs3-kvcat/src/main.rs:139`）。

**设计**

1. **特性容器**（新 `features.rs`）。`Config` 增加 `#[serde(default)] features: toml::Table`，解析后得到强类型 `Features`。规则：未知键告警并计数；已知键类型不符则启动失败；枚举键出现本版本不认识的取值时用默认值并告警（新版本配置可能带新取值，ADR-19）。

```rust
pub enum Kind { Bool, U64 { min: u64, max: u64 }, F64 { min: f64, max: f64 }, Enum(&'static [&'static str]), StrList, Table }
pub struct FeatureSpec {
    pub name: &'static str, pub kind: Kind, pub default: &'static str,
    pub item: &'static str, pub flip_gate: &'static str, pub remove_by: &'static str,
}
/// 唯一登记处；后续工作项各加一行。`kvcat --print-features` 输出它的 JSON，GP-04 与 ci/features.toml、文档三方比对。
pub const SPECS: &[FeatureSpec] = &[
    FeatureSpec { name: "segment_v1_unsafe",   kind: Kind::Bool, default: "false", item: "CP-01", flip_gate: "-", remove_by: "R5.5" },
    FeatureSpec { name: "legacy_epoch_import", kind: Kind::Bool, default: "false", item: "CP-01", flip_gate: "-", remove_by: "R5.4" },
];
pub fn parse(t: &toml::Table) -> Result<(Features, Vec<String>), String>;   // 第二项是告警
```

2. **删除键断言**。`DeletableKey` 的字段私有，只能由下面三个函数构造；`deleter::delete_on` 是 kvcat 内唯一调用 `ObjectStore::delete_objects` 的地方，用 `crates/kvs3-kvcat/clippy.toml` 的 `disallowed-methods` 禁止别处调用（引擎另有一处，只删自己刚写的段，`crates/kvs3-engine/src/put.rs:235`，不在此列）。

```rust
// crates/kvs3-common/src/key.rs
pub struct DeletableKey(String);
pub fn deletable_row_key(ns: &str, object: &str) -> Result<DeletableKey, KeyError> {
    let (got, hash, group) = parse_object_key(object)?;
    if got != ns || ns.starts_with('_') || hash.len() != 32 { return Err(KeyError::InvalidObjectKey(object.into())); }
    let canon = object_key(ns, &hash, group)?;            // 重编码比对：挡住大写十六进制、前导零组号
    if canon != object { return Err(KeyError::InvalidObjectKey(object.into())); }
    Ok(DeletableKey(canon))
}
/// 只允许 kvcat-meta/{bucket}/{ns}/ 下的 snap-latest、state-latest.zst、wal-latest.zst、wal/*.zst；
/// CP-10 起加 v2/*，CP-11 起加 kvcat-meta/{bucket}/v1-frozen/{ns}/*。
pub fn deletable_meta_key(bucket: &str, ns: &str, key: &str) -> Result<DeletableKey, KeyError>;
/// kvcat-meta/{bucket}/_probe/{nonce:016x}：AV-02 的自检清理探测对象用。
pub fn deletable_probe_key(bucket: &str, nonce: u64) -> DeletableKey;

// crates/kvs3-kvcat/src/deleter.rs（新）
pub enum KeyOutcome { Deleted, Missing, Denied(String), Unknown }
/// kvcat 内唯一调用 ObjectStore::delete_objects 的函数。AV-02 的自检在取得租约之前运行，直接用它；其余一律经 delete_checked。
pub(crate) async fn delete_on(store: &dyn ObjectStore, timeout: Duration, bucket: &str, keys: &[DeletableKey]) -> Vec<KeyOutcome>;
pub async fn delete_checked(st: &KvcatState, bucket: &str, keys: &[DeletableKey]) -> Vec<KeyOutcome>;   // store＝st.store
```

   | 应答 | 判定 |
   |---|---|
   | 200，键在 `Deleted` 中 | Deleted |
   | 200，逐键错误 `NoSuchKey`、`NoSuchVersion` | Missing |
   | 200，逐键错误 `AccessDenied`、`InvalidArgument`、`InvalidRequest`、`MethodNotAllowed`；整批 401、403 | Denied：执行之前就被拒绝，对象必然还在 |
   | 200，其他逐键错误；两处都没有该键；超时、连接错误、其他状态码 | Unknown：可能已经删除 |

   RustFS 把执行阶段的失败也作为逐键错误放进 200 应答（`rustfs-1.1.0:rustfs/src/app/object/delete.rs:628-649`），例如写仲裁不足对应 `ServiceUnavailable`（`rustfs-1.1.0:rustfs/src/error.rs:1218`）。此时对象可能已在部分磁盘上删掉，不能算作“被拒绝”：CP-12 据 Denied 判断对象还在，才允许墓碑复活。

   断言失败的目录条目：不发 S3 请求，只从目录移除并计 `delete_key_rejected_total`，否则它会在到期队列里无限循环。对账 LIST 到的非规范键只计入 `isolated`，不删除。
3. **段互锁**。`segment_v1_unsafe=false` 时：`seg` 非空的发布整行记 `skipped` 并计 `publish_rejected_total{reason="segment_v1"}`；旧状态里的段行到期后只清目录；`sweep_segments` 与 `seg/` 前缀的发现 LIST（`crates/kvs3-kvcat/src/reconcile.rs:439`）都不执行。
4. **epoch**。`legacy_epoch_import=false` 时分区文件 404 直接视为不存在，不读旧键；为 true 时读旧键，403 只告警。从 R3 之前的布局升级需临时置 true 启动一次，写入迁移文档。
5. **校验**。补 `write_meter_source ∈ {smart_log, mock}`、`verify_max_queue ≥1`、全部浮点有限；新增 `kvcat --check-config [--strict]`：配置有误，或 `--strict` 时出现任何告警，都以 78 退出（`delivery` 分册 1.3 节的退出码约定），供 CI 与上线前检查。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/features.rs`（新） | `Features`、`SPECS`、`parse` | 特性容器 |
| `crates/kvs3-kvcat/src/config.rs` | `Config`、`from_toml_str`、`validate` | `features` 表；补校验 |
| `crates/kvs3-common/src/key.rs` | `DeletableKey` 及三个构造函数 | 新增 |
| `crates/kvs3-common/src/s3/memory.rs` | `MemoryStore::delete_objects` | 与 S3 一致，请求的键全部列入 `deleted`。现在只回显存在的键（`crates/kvs3-common/src/s3/memory.rs:105-118`），重发删除会永远判为 Unknown；mocks3 的同一问题由 EN-12 修 |
| `crates/kvs3-kvcat/src/deleter.rs`（新） | `delete_on`、`delete_checked`、`KeyOutcome` | 五个调用点全部改走这里 |
| `crates/kvs3-kvcat/src/gc.rs` | `object_key_for_kid`、`gc_tick`、`reclaim_namespaces` | 删除原串回退；按逐键结果判定 |
| `crates/kvs3-kvcat/src/reconcile.rs` | `reconcile_ns`、`sweep_segments`、`discover_namespaces` | 断言；互锁 |
| `crates/kvs3-kvcat/src/snapshot.rs` | `cleanup_wal_objects` | 走 `deletable_meta_key` |
| `crates/kvs3-kvcat/src/state.rs` | `publish`、`read_epoch_doc` | 互锁；迁移开关 |
| `crates/kvs3-kvcat/src/main.rs` | 参数解析 | `--check-config`、`--strict`、`--print-features` |

**配置、指标、日志**

- `[features] segment_v1_unsafe=false`、`legacy_epoch_import=false`。
- 指标：`config_unknown_total`、`delete_key_rejected_total`、`publish_rejected_total{reason="segment_v1"}`。
- 日志事件：`config_unknown_feature{key}`、`delete_key_rejected{ns,key16}`、`epoch_legacy_denied`。

**兼容、开关与回滚**

HEAD 不认识 `[features]`，回滚到 HEAD 必须换回旧配置文件（ADR-19）。HEAD 引擎若开着 segment，其段发布会被跳过：引擎得到 `skipped`，行为等同未写入；`seg/*` 本就不在授权内。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CP-01-T1 | unit | 含 `[features] foo=1` 的 TOML | 加载成功，`unknown=["foo"]`，HEAD 报错；`--check-config` 退出 0，加 `--strict` 退出 78 |
| CP-01-T2 | unit | 已知键给错类型；枚举给新取值 | 前者启动失败；后者取默认并告警 |
| CP-01-T3 | unit | 10⁵ 个随机串与变异后的规范键 | `deletable_row_key` 成功当且仅当重编码相同 |
| CP-01-T4 | contract | 对记录型存储重放 RC-93 的三条链路：`durability=temp`＋`seg="kv/…"`；同上＋absent；键写成 `kv/…` 原串＋corrupt；推进时钟 400 s 跑 GC | DELETE 请求体中没有任何非本 ns 规范键。**HEAD 上三条都红** |
| CP-01-T5 | contract | `seg/{ns}/` 放 100 个 2 h 前的段，分别 kill -9、清空元数据桶、WAL GET 回 500 后重启并对账 | 段对象数不变。HEAD 归零 |
| CP-01-T6 | contract | `_epoch/{b}.json` 404、`_epoch.json` 403 | `load_epoch` 返回 0 并创建分区文件；HEAD 退出 |
| CP-01-T7 | real（GN-02） | 最小权限账号全新部署；EN-12 使 mocks3 执行 IAM 之后，GP-05 用同一用例 | 60 s 内就绪，403 为 0 |
| CP-01-T8 | unit | 上表每种应答各一例；另对 `MemoryStore` 删除一个不存在的键 | 判定逐格一致；后者为 Deleted |

**验收标准**

未知 features 键只告警；CP-01-T4、T5、T6 由红变绿；kvcat 中 `delete_objects` 的生产调用点恰好 1 个；KPI-62 的 kvcat 部分在 GN-02 达标。

**任务拆分**

1. 特性容器、校验、`--check-config`（0.75 天）。
2. `DeletableKey`、`delete_on` 与五个调用点改造；`gc.rs`、`reconcile.rs` 中以短键断言物理删除的单测改用规范键（0.75 天）。
3. 段互锁、清扫开关、epoch 迁移开关与契约用例（0.5 天）。

**风险**

`disallowed-methods` 对 trait 方法路径的写法首日以编译验证，不支持时改为测试内扫描源码调用点。从 R3 之前升级而忘开迁移开关会使 epoch 回到 descriptor 中的最大值：`load_epoch` 已取两者较大值（`crates/kvs3-kvcat/src/state.rs:2401`），因此不会低于任何已注册 ns 用过的代次。

### CP-02 v1 状态止血：写空表、限额、先 bind 与单 ns 隔离

**目标与关联问题**

RC-25（止血）、RC-28（先监听、去冗余重建）、RC-81（失败可见、重同步）。完成后：R5.0 写出的状态必能被 R5.0 重新加载；≤64 MiB 时也能被 HEAD 加载；监听 ≤1 s；一个 ns 出错只影响它自己。

**现状**

- `PersistedNsState::from_ns` 整份克隆 claims、frontier、child_count（`crates/kvs3-kvcat/src/snapshot.rs:228-236`）；frontier 无条数上限、6 h 过期（`crates/kvs3-kvcat/src/state.rs:21`）。
- 读回上限是编译期常量（`crates/kvs3-common/src/s3/http1.rs:116`、`crates/kvs3-common/src/s3/http1.rs:1300`），整段解压到内存后再解析（`crates/kvs3-kvcat/src/snapshot.rs:1107-1116`）。
- 每重放一个 WAL 段全量重建一次索引（`crates/kvs3-kvcat/src/snapshot.rs:223`），而回放函数已增量维护（`crates/kvs3-kvcat/src/state.rs:786-793`）。
- WAL 失败静默截断（`crates/kvs3-kvcat/src/snapshot.rs:745-762`、`crates/kvs3-kvcat/src/snapshot.rs:814-820`），随后沿用同一 `state_id` 与 seq 上线，残留旧段会被裁剪后接到新历史之后（`crates/kvs3-kvcat/src/snapshot.rs:845-860`）。

**设计**

1. **写出瘦身**：`claims`、`frontier`、`child_count` 写 `{}`，`snapshot` 写 `null`，`log` 只写最近 8,000 个键变更（按键计而不是按条计：SE-02 起一条可含 256 个键）。字段全部保留（HEAD 的前三者无 serde 默认值，`crates/kvs3-kvcat/src/state.rs:201-205`）；`child_count` 在 HEAD 加载后必重算（`crates/kvs3-kvcat/src/state.rs:452`）。体积由 135 降到 100 B/对象（实测，Node 仿真，20 万个随机键、链长 512、zstd-3）。
2. **按调用设上限**。`ObjectStore` 增加必须实现的 `get_opts`、`put_opts`，不给默认实现，避免静默忽略限额：

```rust
#[derive(Clone, Copy)] pub struct CallOpts { pub max_body: usize, pub timeout: Option<Duration> }
impl Default for CallOpts { fn default() -> Self { Self { max_body: MAX_RESPONSE_BODY, timeout: None } } }  // 64 MiB，沿用 total_timeout
async fn get_opts(&self, bucket: &str, key: &str, o: &CallOpts) -> Result<GetObject, StoreError>;
async fn put_opts(&self, bucket: &str, key: &str, body: &[u8], meta: &BTreeMap<String, String>, o: &CallOpts) -> Result<PutObjectResult, StoreError>;
```

   读状态用 `max_body=1 GiB`；读写状态的超时取 `10 s + 字节数 ÷ 50 MB/s`，读取时字节数取自 LIST 返回的 `Size`。解析改为 `zstd` 流式解码器外套 1 MiB 的 `BufReader`，再喂 `serde_json::from_reader`（它逐字节读取，不加缓冲时每字节进一次解压器），不再同时持有压缩体、JSON 与结构体三份，并放进 `spawn_blocking`。
3. **写出限额**：压缩后 >48 MiB 告警 `v1_state_near_head_limit`；>960 MiB 拒绝写出、保留上一份并计 `persist_total{kind="v1_state",result="oversize"}`。拒绝期间 WAL 不清理，增量段照写且不受 20 万次操作与 32 MiB 的限制（`crates/kvs3-kvcat/src/snapshot.rs:14-15`）：HEAD 超限即改走全量，全量又被拒绝，持久化就会整个停住。
4. **启动编排**（新 `boot.rs`）。先 `bind`，再在后台加载；路由层按 ns 查加载门：

```rust
pub enum Gate { Loading, Ready, ReadOnly(&'static str), Failed }
pub struct NsLoad { pub gate: Gate, pub truncated: Option<String>, pub attempts: u32, pub next_at_ms: u64 }
pub struct Boot { pub listed: AtomicBool, pub epoch_ready: AtomicBool, pub ns: RwLock<HashMap<String, NsLoad>> }
```

   | 情形 | 处理 |
   |---|---|
   | LIST 元数据桶失败（含 403） | 进程不退出；1→30 s 退避重试；全部数据路由 503，`readyz` 给出原因 |
   | 状态 GET 超时、5xx、连接错误、403 | 该 ns 保持 Loading，退避重试不设上限；绝不当作空状态 |
   | 解压或解析失败 | 该 ns 置 Failed；每 60 s 重取一次，人工修复对象后自动恢复；禁止覆盖写 |
   | WAL LIST 或 GET 的瞬时错误 | 每步以 0.5→30 s 退避重试，累计 5 分钟，期间保持 Loading；仍失败按“截断”处理。截断会丢掉已落盘的变更，而同机的 RustFS 重启本身就要几十秒，所以不能几次失败就放弃 |
   | WAL 段损坏、缺口、LIST 有而 GET 404 | `last_seq ≤ state.seq` 的陈旧段忽略，其余按“截断”处理 |
   | 未列出的 ns | LIST 完成前 503；完成后按现状创建 |
   | 分区 epoch 文件 | 存在即采用；404 时须等全部 ns 加载完，取 descriptor 中的最大值首建，其间有 ns 为 Failed 则不首建并告警（首建值可能偏小）；属于别的桶按配置错误以 78 退出；其余错误 1→30 s 退避重试 |

   不同 ns 并行加载（4 路）。后台循环按 ns 生效：某个 ns 一离开 Loading，持久化、复核、对账、TTL 与到期删除就开始处理它，不等其他 ns。只有水位淘汰要等全部 ns 离开 Loading（它在各 ns 间挑最冷的，缺席者会让其余 ns 多淘汰），最多等 10 分钟。心跳在 ns 为 Failed 或 ReadOnly 时照常 200，但 `write_enabled=false`，使 HEAD 引擎继续用本地视图读、停止写。

   `epoch_ready` 之前，心跳与 `/v1/epoch` 一律 503。改为先监听之后这一条必不可少：HEAD 引擎把更小的 epoch 或陌生的 `generation` 当作换代信号而自我隔离（`crates/kvs3-engine/src/lib.rs:2711-2744`），此后收到正确的值也不会解除，要等引擎重启或下一次真正的换代。
5. **截断上线**：已应用的前缀保留，依次执行：生成新 `state_id`；置 ReadOnly（快照、增量、segmap 可用，claim、publish 回 503）；立即全量持久化一次；成功后转 Ready。`truncated` 标记随全量状态以可选字段写出（HEAD 忽略；v2 存于 MANIFEST，X-3），重启不丢，保留到该 ns 完成一轮对账收编，期间不做段清扫、不做水位淘汰、不做 temp 过期，也不发起任何物理删除：丢失的日志里可能有对某个墓碑键的重写，按旧墓碑删除会误删健康对象。旧 `state_id` 的 WAL 段不删，留作人工恢复，7 天后清理；年龄取自 LIST 的 `LastModified`，应答里没有该字段时视为未满 7 天。
6. **换号段**：每次加载完成后令 `seq = max(seq+10⁹, now_ms×1000)`、清空日志并令 `floor = seq`。HEAD 引擎拿旧 seq 来问必得 410，于是恰好重载一次快照（`crates/kvs3-engine/src/lib.rs:2549-2567`），不会把两段历史拼在一起。首份快照在转 Ready 之前建好；此后 10 s 内 `/snapshot` 只要求缓存的 seq ≥ `floor`，不要求与当前 seq 相等。否则全舰队同时来取快照时，持续涌入的发布会让构建反复作废（RC-26），引擎回退到 S3 上的旧 `snap-latest`，随即又得 410。这段时间来取快照的都是刚被要求重载的引擎，稍旧但仍可续增量的快照对它们是正确的。`now_ms×1000` 约 1.8×10¹⁵，小于 2⁵³，且增长快于任何可能的变更速率，因此重复崩溃也不会复用号段；重启时墙钟若被回拨，由 `seq+10⁹` 兜底：崩溃前已发给引擎而未落盘的变更远少于这个数。换号后 `persisted_state_seq` 为空，下一个持久化周期自动走全量。经 API 新建的 ns（注册，或 HEAD 引擎注册前取快照时的隐式创建）同样从 `now_ms×1000` 起号，避免同名 ns 清除后重建时复用旧号。两处都放在 `boot.rs` 与 API 层，不改 `load_all_persisted_checked` 与 `NsState::default`，现有断言 seq 原值的单测不受影响。AV-03 合入后，换号后的这次全量写出即其“换代持久化”：更换 `state_id`，以加载时记下的 ETag 条件写出，成功之前该 ns 只读。
7. **增量边界**：`NsState` 增加 `log_floor`，弹出日志时前移；`delta()` 按 G-3 判断，410 应答体仍带 `error`、`oldest_seq`。
8. 删除 `apply_wal_to_ns` 末尾的 `rebuild_indexes`；debug 构建下重放结束后重建一份并比对，防止增量维护漂移。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/s3/mod.rs` | `CallOpts`、`ObjectStore::{get_opts,put_opts}`、`ListEntry.last_modified`（毫秒，可缺省） | 新增 |
| `crates/kvs3-common/src/s3/http1.rs` | `read_response`、`request_parts_inner`、`S3Store::send_raw`、`XmlContent` | 上限与超时改为参数；解析 `LastModified` |
| `crates/kvs3-common/src/s3/memory.rs` | `MemoryStore` | 实现新方法，超限返回 `TooLarge` |
| `crates/kvs3-kvcat/src/boot.rs`（新） | `Boot`、`load_all`、`load_ns` | 启动编排 |
| `crates/kvs3-kvcat/src/main.rs` | `async_main` | 先监听；删除两处 `exit(2)` 重试环 |
| `crates/kvs3-kvcat/src/snapshot.rs` | `PersistedNsState::from_ns`、`persist_state_inner`、`replay_wal_for_ns`、`apply_wal_to_ns`、`cleanup_wal_objects` | 见设计 1、2、3、5、8 |
| `crates/kvs3-kvcat/src/state.rs` | `NsState.log_floor`、`append_delta`、`delta` | 见设计 6、7 |
| `crates/kvs3-kvcat/src/api.rs` | 加载门中间件；`epoch_info`、`heartbeat` | 503＋`Retry-After`；后两者先查 `epoch_ready` |
| `tests/support/harness.py`、`tests/env/tier1.sh` | 等待 kvcat 就绪处（现查 `/v1/healthz`，`tests/support/harness.py:217`、`tests/env/tier1.sh:67`） | 先监听后 `healthz` 不再代表已加载：改查 `/v1/readyz`，CP-03 未合入时改查带令牌的 `/v1/epoch` |
| `tests/golden/v1/`（新）、`ci/build_prev.sh`（新） | 黄金样本、上一发布二进制 | GP-07 |

**配置、指标、日志**

无新配置。指标：`ns_load_state{ns}`、`state_bytes{ns,kind="v1_state"}`、`persist_total`。事件：`ns_load_retry`、`ns_load_failed`、`ns_truncated{reason,last_seq}`、`v1_state_near_head_limit`。

**兼容、开关与回滚**

无开关：格式对 HEAD 双向可读。回滚到 HEAD：状态 ≤64 MiB 时直接换二进制，seq 变大对 HEAD 无影响。重启丢弃 claims 的后果只是同一内容可能重复上传一次。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CP-02-T1 | contract | 50 万个随机键、链长 512，另加 104 万条 frontier，写出后以真实 `S3Store` 重启 | 加载成功；压缩体 ≤51 MB。HEAD 写出约 116 MB，重启后重试约 211 s 再退出 |
| CP-02-T2 | contract（GP-07） | HEAD 二进制加载 R5.0 写出的状态与 WAL；R5.0 加载 HEAD 的黄金样本 | 对象数、seq、墓碑一致 |
| CP-02-T3 | contract | 两个 ns，其一状态写坏；另一组改为其一的状态 GET 恒回 503 | 1 s 内监听；好 ns 全部接口可用，持久化与到期删除照常进行；坏 ns 503；其对象字节不被改写 |
| CP-02-T4 | contract | 重启期间 WAL GET 连续 500，超出重试时限（测试中缩为 2 s） | 标记 truncated；新 `state_id`；不清扫、不淘汰、DELETE 请求 0；全量持久化后可写 |
| CP-02-T5 | contract | WAL GET 前两次 500 后恢复 | 不截断，变更全在 |
| CP-02-T6 | unit | `since` 大于 seq、日志为空且 `since` 落后；另把墙钟回拨 1 h 后重启 | 410，HEAD 返回空增量；回拨后新号段仍大于崩溃前发出过的任何 seq |
| CP-02-T7 | e2e | HEAD 引擎在线，kvcat kill -9 后重启并立即涌入 5,000 条发布 | 引擎恰好重载一次且不回退到 S3；2 s 内新发布全部可见 |
| CP-02-T8 | unit | 每条 WAL 段重放前后计数 `rebuild_indexes` | 9 段共 1 次；HEAD 10 次 |
| CP-02-T9 | e2e | `fenced` 模式的 HEAD 引擎在线，重启 kvcat 并把 epoch 文件的 GET 延迟 5 s | 其间心跳得 503；加载完成后引擎仍可读。去掉这条 503 的变异体会使引擎停在隔离态，用例必须失败 |

**验收标准**

CP-02-T1…T9 通过；KPI-20 的 v1 部分（1M 对象可自加载）；监听 ≤1 s（KPI-21 首项）；HEAD 回滚用例进入 GP-07。

**任务拆分**：1. `CallOpts` 与流式解析（1 天）；2. 写出瘦身、限额、去冗余重建（0.5 天）；3. `log_floor`、换号段与增量边界（0.5 天）；4. `boot.rs`、加载门与 epoch 次序（0.75 天）；5. 截断流程及其用例（0.5 天）；6. 黄金样本、HEAD 二进制构建与回滚用例（0.75 天）。

**风险**

加载门漏掉某条路由会让请求落到空状态上：路由表驱动的单测逐条断言 Loading 时回 503。`from_reader` 比 `from_slice` 慢约一倍（推导），50 万对象约 2–3 s，可接受，v2 上线后消失。

### CP-03 真直方图、路由级指标与 readyz

**目标与关联问题**

RC-47。必须先于其余目录改造完成，否则改造前后的数字不可比。

**现状**

三个耗时“直方图”是 1,024 条滑动窗口（`crates/kvs3-kvcat/src/state.rs:1034-1040`、`crates/kvs3-kvcat/src/state.rs:1228-1257`），没有 `_bucket`，失败的构建不计；15 条路由（`crates/kvs3-kvcat/src/api.rs:21-39`）没有任何时延与状态码指标；`healthz` 恒 ok（`crates/kvs3-kvcat/src/api.rs:88`）；持久化失败只写 stderr（`crates/kvs3-kvcat/src/main.rs:331`）。

**设计**

1. **直方图**（新 `metrics.rs`）：固定桶、原子累加、无锁。

```rust
pub const BUCKETS_US: [u64; 14] = [500, 1_000, 2_000, 5_000, 10_000, 20_000, 50_000, 100_000, 250_000, 500_000,
                                   1_000_000, 2_500_000, 5_000_000, 10_000_000];
#[derive(Default)] pub struct Histogram { b: [AtomicU64; 15], sum_us: AtomicU64 }
impl Histogram {
    pub fn observe(&self, d: Duration) {
        let us = d.as_micros() as u64;
        let i = BUCKETS_US.partition_point(|&b| b < us);          // le 语义：us ≤ 桶上界
        self.b[i].fetch_add(1, Relaxed); self.sum_us.fetch_add(us, Relaxed);
    }
    pub fn render(&self, out: &mut String, name: &str, labels: &str);   // 累计桶、_sum（秒）、_count＝各桶之和
}
```

   `snapshot_build_seconds`、`reconcile_seconds`、`gc_delete_seconds` 名称不变，换成它；快照计时覆盖收集、建过滤器、编码全程。
2. **路由计量**：最外层中间件从扩展中取 `MatchedPath` 作 `route` 标签（模板路径，基数有界，未匹配记 `other`），状态码限定为已知集合，其余记 `other`。存储为启动时按路由表建好的数组，热路径只做两次原子加。
3. **持锁计量**：`TimedRwLock<T>` 包一层 `std::sync::RwLock`，守卫 `Drop` 时把持有时长记入 `lock_hold_seconds{lock}`；`read()`、`write()` 仍返回可 `unwrap()` 的结果，生产代码 50 个取锁点只改字段类型。每次多两次 `Instant::now()`，约 50 ns（推导）。`lock` 取值：`ns_read`、`ns_write`、`instances`。
4. **ns 级量**：`ns_objects`、`state_bytes`、`ns_load_state`、`snapshot_lag_seq`、`wal_unflushed_records`、`persist_lag_ms` 由变更时更新的原子量提供，抓取 `/metrics` 不取目录锁。ns 超过 64 个时，其余并入 `other`。`process_resident_bytes` 在抓取时读 `/proc/self/status` 的 `VmRSS`，非 Linux 不输出。
5. **循环心跳**：每个后台循环持有一个 `LoopBeat{ last_done_ms, expect_ms }`。
6. **readyz**（无需令牌），应答 `{"ready":bool,"reasons":[…],"degraded":[…]}`：

   | 进入 `reasons`，503 | 只进入 `degraded`，200 |
   |---|---|
   | `loading`：LIST 未完成，或有 ns 首次加载未满 60 s | `ns_loading:{ns}`（重试已超过 60 s）、`ns_failed:{ns}`；全部 ns 都处于这两种状态时升为 503 |
   | `epoch_unloaded` | `ns_truncated:{ns}` |
   | `persist_stalled:{ns}`：最老未落盘变更的年龄超过 `max(45 s, 1.5×persist_interval_s)` 加上次全量持久化的耗时 | `config_unknown` |
   | `loop_stalled:{loop}`：超过 `max(10×expect, 60 s)` 未完成 | `fencing_degraded`（AV-02 接入） |
   | `standby`、`lease_expired`、`draining`（AV-03、AV-07 接入） | |

   单个 ns 迟迟加载不了只降级，不让整个进程显示未就绪，与 CP-02 的隔离口径一致。其他工作项只能追加字段（X-12），不得改变这三个字段的含义。`healthz` 语义不变，只表示进程存活。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/metrics.rs`（新） | `Histogram`、`HttpStats`、`TimedRwLock`、`LoopBeat`、`render` | 新增；`Metrics` 从 `state.rs` 迁入 |
| `crates/kvs3-kvcat/src/api.rs` | `router` | 计量中间件；`/v1/readyz` |
| `crates/kvs3-kvcat/src/state.rs` | `Metrics`、`KvcatState.namespaces`、`.instances` | 换类型；删除 `record_window` |
| `crates/kvs3-kvcat/src/gc.rs`、`reconcile.rs`、`snapshot.rs`、`main.rs` | 各耗时与失败点 | 接入直方图、`persist_total`、心跳 |

**配置、指标、日志**

无新配置。指标：`http_requests_total{route,status}`、`http_request_seconds{route}`、`lock_hold_seconds{lock}`、`build_info{build_id,version}`（取 `option_env!("KVS3_BUILD_ID")`，EN-03 注入）、`persist_total`、`persist_lag_ms`、`loop_age_ms`、`process_resident_bytes`、`ns_objects`、`state_bytes`、`ns_load_state`。

**兼容、开关与回滚**：既有指标名与标签不变，只有三个伪直方图由截断变为单调；无开关，回滚即换二进制。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CP-03-T1 | unit | 观测 2,000 个样本 | `_count`=2000，桶单调，`_sum` 精确到 µs。HEAD 停在 1,024 |
| CP-03-T2 | contract | 逐条打 15 条路由，含 401、404、410 | 每条路由都有计数与时延；标签集合固定 |
| CP-03-T3 | contract | 注入元数据桶 PUT 500 并持续写入 | ≤60 s `readyz` 变 503，原因 `persist_stalled`；恢复后变 200 |
| CP-03-T4 | contract | 持有目录写锁 3 s 时抓 `/metrics`、`readyz` | 200 ms 内返回 |
| CP-03-T5 | unit | 暂停一个循环 | `loop_stalled` 出现；其余原因为空 |

**验收标准**

CP-03-T1…T5 通过；EN-07 用它在 HEAD 等价配置上录得基线后，CP-04、CP-07 才可合入（ADR-01）。

**任务拆分**：1. 直方图与三处伪直方图替换（0.5 天）；2. `TimedRwLock` 与 50 个取锁点（0.75 天）；3. 路由计量中间件（0.5 天）；4. ns 级原子量与渲染（0.5 天）；5. readyz、循环心跳、持久化失败计数（0.75 天）；6. 用例（0.5 天）。

**风险**

`MatchedPath` 只在匹配到路由后可取，404 必须走 `other`，由 T2 覆盖。计量自身开销以 `claim` 单键处理的指令数增幅 ≤2% 为界，由 GP-09 判定；它在 EN-10 才建立，此前用本机微基准核对。

### CP-04 快照模糊构建与按覆盖命中

**目标与关联问题**

RC-26。完成后：10M 键、每秒 600 次变更时 `/snapshot` 成功率 ≥99.9%、服务端 p99 ≤50 ms、构建 <0.3 核（KPI-24）；请求路径不做 O(N) 工作。

**现状**

`gather_present_keys` 每批 4,096 键短读锁复制，但每批都检查 seq，一变即作废（`crates/kvs3-kvcat/src/state.rs:1435`、`crates/kvs3-kvcat/src/state.rs:1471`）；过滤器在 tokio worker 上同步构建（`crates/kvs3-kvcat/src/state.rs:1512`），建完再查一次 seq（`crates/kvs3-kvcat/src/state.rs:1524`）；4 次后报错，接口回 503（`crates/kvs3-kvcat/src/state.rs:1550`）。命中要求 seq 相等（`crates/kvs3-kvcat/src/state.rs:1418`），任何发布都使缓存失效。增量日志按条数限 8,000 条（`crates/kvs3-kvcat/src/config.rs:60`），与每条含多少键无关。

**设计**

1. **ChangeLog**：

```rust
pub struct ChangeLog {
    q: VecDeque<(u64 /*seq*/, u64 /*cum：到本条为止的累计键变更数*/, Arc<Delta>)>,
    pub floor: u64, pub cum: u64, cap_changes: u64,          // delta_log_max_changes，默认 131,072
}
impl ChangeLog {
    fn push(&mut self, seq: u64, d: Delta);                  // cum += adds+removes；超限（键变更数 >cap，或条数 >4×cap）从头弹出，floor = 弹出项的 seq
    fn reset(&mut self, seq: u64) -> VecDeque<(u64, u64, Arc<Delta>)>;   // retire、换号段、恢复截断：清空，floor = seq；旧队列由调用方移到锁外释放
    fn covers(&self, seq: u64) -> bool { seq >= self.floor }
    fn slice(&self, since: u64, max: usize) -> Vec<Arc<Delta>>;   // 二分定位；只克隆 Arc
}
```

   覆盖时长：稳态淘汰时删除与写入等量，16 MiB 行约 118 次变更/s，覆盖约 18 分钟；1.75 MiB 行约 1,080 次/s，覆盖约 2 分钟（推导，与 ADR-10 一致）。
2. **模糊构建**，每 ns 单飞，全局同时只建一个：

```rust
async fn build_fuzzy(&self, ns: &NsRef, want: Want) -> Result<SnapshotCache, BuildErr> {
    let (seq0, cum0, timeline, n) = ns.read(|st| (st.seq, st.log.cum, st.timeline, st.present_count));
    let mut keys: Vec<KeyId> = Vec::with_capacity(n + n / 64);
    let mut cur = ns.key_cursor();                                   // v1 内核：BTreeSet 的排他下界；CP-09 后：索引子表号
    while ns.read(|st| st.copy_present(&mut cur, 4_096, &mut keys)) { tokio::task::yield_now().await; }
    let end = ns.read(|st| st.seq);
    let built = spawn_blocking(move || encode_filters(keys, want)).await??;   // 失败上报 filter_failed，保留上一份
    ns.wait_durable(end).await?;                                     // 仅 state_format=v2（CP-10 起），见第 3 条；不占全局构建名额，≤5 s，超时上报 not_durable、保留上一份
    if !ns.read(|st| st.log.covers(seq0)) { return Err(BuildErr::Raced); }     // 期间发生 retire 等 reset
    Ok(SnapshotCache { seq0, cum0, timeline, built })
}
```

3. **正确性**。设 v(K,s) 为键 K 在 seq s 的存在性，快照在 s_K（seq0 ≤ s_K ≤ 构建结束时的 seq）读到 K。引擎视图＝快照(seq0) 叠加 (seq0,S] 的增量：
   - K 在 (seq0,S] 有变更：增量最后一次变更决定结果，正确；
   - 无变更且 s_K ≤ S：v(K,s_K)=v(K,seq0)=v(K,S)，正确；
   - 无变更且 s_K > S：快照可能已含 S 之后的变更，引擎对 K 的看法只是提前，等于服务端某个更晚时刻的真实状态，且该变更仍会随后续增量到达，重复应用无副作用；
   - 以上假定历史不分叉。副本可能含 seq0 之后、尚未落盘的变更；若 kvcat 此时崩溃，这些变更在新时间线里从未发生，引擎却已把它们装进基线，又因本地 seq ≤ `fork_seq` 而不重载，会一直漏键或多键到下次压实。所以 v2 下要等 `durable_seq` 不小于收集结束时的 seq，才把快照放出（通常 ≤1 s，`snap-latest` 同此）；v1 不需要，重启必换号段，全体引擎都会重载（CP-02 第 6 条）。随机模型各 20 万轮：不等待时有 10 轮引擎视图与目录不一致，等待后为 0（实测，Node 仿真）。

   游标单调，因此同一键至多复制一次；构建期间在游标之前新增的键由增量补上。SE-02 合入前 v1 内核的键仍是字符串，锁外解析为 36 字节，非规范键跳过并计数；只需要 `bf16` 时收集 64 位哈希即可（8 B/键）。引擎侧保留 seq 更大的增删由 `apply_snapshot` 保证（`crates/kvs3-engine/src/presence.rs:214-224`）。
4. **重建时机**（后台循环，取代每 500 ms 无条件重试）：无缓存；或 `cum − cum0 ≥ max(4,096, 键数/16)`；或 `cum − cum0 > cap/2`；同一 ns 两次构建间隔 ≥5 s。10M 键、600 次/s 时约每 109 s 重建一次；单次收集约 1.5 s、建过滤器约 1–2 s（推导），折合 <0.04 核；重建完成时剩余覆盖仍有约 105 s 供引擎追平。
5. **服务**：

   | 条件 | 应答 |
   |---|---|
   | 缓存被日志覆盖，且 `cum − cum0 ≤ delta_resync_max_keys`（配置为 0 表示不限，此时只看覆盖） | 200，`Bytes` 共享，不复制 |
   | `newer_than ≥ seq0`（X-5） | 304，无正文 |
   | 无缓存且键数 ≤100,000 | 就地单飞构建后 200 |
   | 无缓存且更大 | 等待在建任务 ≤2 s，否则 503＋`Retry-After: 2` |
   | 缓存不满足第一行 | 503＋`Retry-After: 1`，唤醒构建循环 |

   第一行的第二个条件不可省：合并后的增量超过 100,000 个键时服务端回 410（`crates/kvs3-kvcat/src/state.rs:1741`），若此时仍给出旧快照，引擎会在“快照→410”之间空转。未知 ns 不再隐式创建：返回 seq=0 的空快照，增量按 G-3 判断（`since>0` 即 410）；SE-02 的 `strict_ns` 打开后两者改 404。
6. **模式**：`exact` 保留 HEAD 算法，只把命中条件由 seq 相等放宽为 `cum` 相等并改写头部的 seq，使不改变存在性的批（访问热度、清除）不会令缓存失效；重启后 10 s 内按覆盖命中的规则（CP-02 第 6 条）照旧；`fuzzy` 恒用新算法；`auto` 仅当该 ns 全部活跃实例（≤5 s 有心跳）的 `caps` 都含 `snap_fuzzy` 时用新算法，没有活跃实例时也用新算法。能力随心跳上报（X-2），kvcat 重启后 1–2 s 内即可恢复判断；此前 HEAD 引擎即使拿到模糊快照也是正确的，它的重复下载只发生在压实时，而压实至少要攒够 4,096 条变更或 600 s。HEAD 引擎不带 `caps`，因此有它在场时退回 `exact`，不会触发其“每秒整份重下”（`crates/kvs3-engine/src/lib.rs:2474`）。
7. `snap-latest` 直接写缓存中的快照，标 seq0；seq0 未变则跳过。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/snapcache.rs`（新） | `SnapshotCache`、`build_fuzzy`、`builder_loop` | 新增；旧算法移入 `build_exact` |
| `crates/kvs3-kvcat/src/state.rs` | `ChangeLog`、`append_delta`、`replay_log_delta`、`delta`、`snapshot_*` | 换日志结构；删除读路径 `ensure_ns`（`crates/kvs3-kvcat/src/state.rs:1724`、`crates/kvs3-kvcat/src/state.rs:1566`、`crates/kvs3-kvcat/src/state.rs:1578`） |
| `crates/kvs3-kvcat/src/api.rs` | `snapshot`、`heartbeat` | 应答表；记录 `caps` |
| `crates/kvs3-kvcat/src/snapshot.rs` | `persist_snapshot`、`persist_incremental_ns_locked` | 用缓存；遍历新日志 |
| `crates/kvs3-common/src/proto.rs` | `HeartbeatRequest.caps` | 可选字段 |
| `crates/kvs3-sync/src/snap_cursor.rs`（新） | 复制游标、覆盖判断 | 与内核类型无关，生产代码与 loom 模型共用（EN-08 建立该 crate） |

**配置、指标、日志**

`[features] snapshot_mode="exact"`（R5.2 翻 `auto`）、`delta_log_max_changes=131072`（≥16,384；`exact` 时仍用 `delta_log_capacity`）。指标：`snapshot_requests_total{ns,result}`（`ok`、`not_modified`、`building`、`stale`）、`snapshot_lag_seq{ns}`、`snapshot_builds_total{ns,result}`（`ok`、`raced`、`filter_failed`、`not_durable`）、`snapshot_build_seconds`。事件：`snapshot_build{ns,keys,ms,attempts}`。

**兼容、开关与回滚**

`snapshot_mode=exact` 即回到 HEAD 行为，无数据迁移。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CP-04-T1 | unit（属性、loom） | 随机增删与构建交错，按 seq0 起追增量重建视图；另以 loom 穷举 4 键、2 次提交、2 批复制的全部交错 | 与真值集合一致，漏键 0、多键仅限过滤器误判 |
| CP-04-T2 | unit | 同 T1，但把快照错标为结束时的 seq | 必须失败，证明用例有鉴别力 |
| CP-04-T3 | contract | 100 万键，每秒 50 次变更持续 60 s，反复取快照 | 200 或 304；HEAD 出现 503（主文档 §5.4 存档断言） |
| CP-04-T4 | contract | 构建中途 retire | 旧构建作废，返回空快照，无旧键 |
| CP-04-T5 | contract | 1 万键，一个带 `caps`、一个不带的引擎混跑 | 走 `exact`；不带者每 600 s 至多一次整份下载；后者离线 5 s 后改走新算法 |
| CP-04-T6 | perf | ① 进程内直接构造 10M 键的目录，每秒 600 次变更下持续重建；② GN-04 以 5M 键、100 实例跑 10 分钟，CP-11 合入后加 10M 档（10M 的 v1 状态约 954 MiB，已贴近 960 MiB 的写出上限） | ① 构建 CPU <0.3 核，持锁 p99.9 ≤5 ms；② 成功率 ≥99.9%，p99 ≤50 ms |
| CP-04-T7 | contract（CP-11 合入后） | v2 下在收集期间提交变更，未落盘即 kill -9；引擎在重启前后各装一次快照 | 视图与目录一致。去掉落盘等待的变异体必须失败 |

**验收标准**

T1–T6 通过，T7 随 CP-11 判定；请求处理栈上没有 O(N) 构建（以 T6 期间 `http_request_seconds{route="/v1/ns/{ns}/snapshot"}` 的最大桶判定）。

**任务拆分**：1. `ChangeLog` 与 410 边界（1 天）；2. `build_fuzzy` 与游标（0.75 天）；3. 构建循环与缓存（0.75 天）；4. 应答表、`caps`、`auto` 判定（1 天）；5. 属性测试（0.5 天）；6. 规模压测与调参（0.5 天）。

**风险**

v1 内核下 10M 键的常驻内存约 7–9 GB（推导），T6 须在 ≥64 GB 的机器上跑；CP-09 合入后重录。单 ns 变更速率超过约 13,000 次/s 时构建间隔会撞上 5 s 下限（65,536 ÷ 5 s，推导），此时返回 503 而不是给出过期数据；设计负载为 600 次/s。

### CP-05 三路二元熔丝过滤器与格式协商

**目标与关联问题**

RC-34。快照由 2.44–4.9 B/键降到 2.25–2.46 B/键（n ≥131,072），构建一次成功率 ≥99%，消除 515–547 万与 1,030–1,094 万键两个必然失败区间。

**现状**

`segment_for_keys` 按 1.15 倍取 2 的幂（`crates/kvs3-common/src/fuse16.rs:48-55`），同一段长先试两次再翻倍（`crates/kvs3-common/src/fuse16.rs:71-73`）；三个下标取自同一哈希的重叠位段（`crates/kvs3-common/src/fuse16.rs:43-45`）。`into_filter` 只认 `fuse16`（`crates/kvs3-common/src/snapfmt.rs:47`），解码器拒绝未知标志（`crates/kvs3-common/src/snapfmt.rs:184`）。

**设计**

1. **结构**（新 `bf16.rs`，Graf 与 Lemire 的三路二元熔丝）：输入为 36 字节 `KeyId`，不再格式化成十六进制。

```rust
pub struct Bf16 { pub seed: u64, pub segment_length: u32, segment_count_length: u32, pub fps: Vec<u16> }
#[inline] fn mix(k: u64, seed: u64) -> u64 { /* murmur3 finalizer(k ^ seed) */ }
#[inline] fn slots(&self, h: u64) -> [u32; 3] {
    let a = ((h as u128 * self.segment_count_length as u128) >> 64) as u32;
    let (l, m) = (self.segment_length, self.segment_length - 1);
    [a, (a + l) ^ ((h >> 18) as u32 & m), (a + 2 * l) ^ (h as u32 & m)]
}
pub fn contains(&self, key: &[u8; 36]) -> bool {
    let h = mix(xxh3_u64(key), self.seed);
    let [a, b, c] = self.slots(h);
    self.fps[a as usize] ^ self.fps[b as usize] ^ self.fps[c as usize] == (h ^ (h >> 32)) as u16
}
```

   键的 `xxh3` 只算一次，换种子只重做 `mix`，因此重试不需要重新收集键。
2. **定容规则**。令 `e = ln n / ln 3.33`，`s = max(1.125, 0.875 + 0.25·ln 10⁶ / ln n)`，n ≤1 按 2 计：

   | n | `segment_length` | 容量系数 | 单次成功率 | B/键 |
   |---|---|---|---|---|
   | <131,072 | 2^⌊e+3.25⌋ | s+0.10 | ≥99.2%（1,000 键附近最差） | ≤3.93（约 1,044 键最差；1 万键以上 ≤3.1） |
   | 131,072–2,097,151 | 2^⌊e+2.5⌋ | s+0.03 | ≥99.2%（约 30.6 万键最差） | ≤2.46；n ≥350,000 时 ≤2.40 |
   | ≥2,097,152 | 2^⌊e+2.25⌋，上限 262,144 | s（即 1.125） | ≥99.2%（约 458 万键最差） | 2.25–2.27 |

   成功率下限按下述失败公式推导，体积上限由规则逐点算出；二者以 Node 仿真核对（随机 64 位哈希）：小规模每点 800–4,000 次，中等 100–400 次，大规模 3–800 次，其中 455 万键 800 次失败 4 次；假阳性率 1.3–1.9×10⁻⁵、假阴性 0（实测）。沿用原论文的通用系数时，1,000、14 万与 105 万键的单次成功率只有 97.1%、97.5% 与 93.6%（同一仿真），所以中小规模必须加宽。失败主因是两键三槽全同，概率约 `n²/(2·scl·segment_length²)`。
3. **构建**：种子序列固定为 `seed_i = mix(0x9E37_79B9_7F4A_7C15·(i+1), 0)`，至多 6 次；第 3 次起先排序去重 64 位哈希。全部失败则返回错误，调用方保留上一份快照。剥离队列、异或数组与逆序表合计约 24 B/键的临时内存（10M 约 240 MB，推导），构建后释放。
4. **线上格式**。仅当请求带 `?filter=bf16` 且 `filter_bf16=true` 时使用（小端）：

   | 顺序 | 字段 | 说明 |
   |---:|---|---|
   | 1 | `"KVS3SNP2"`、flags u8 | bit0 有过滤器，bit1 本格式 |
   | 2 | seq u64、keys u64、built_at_ms u64、ns_len u32、ns | 同现状 |
   | 3 | timeline u64 | bit1 时存在 |
   | 4 | seed u64、segment_length u32、kind_len u32=4、`"bf16"`、fp_len u32、fp_len×u16 | `segment_count_length = (fp_len/segment_length − 2)×segment_length`，解码时校验整除与 2 的幂 |
   | 5 | crc32 u32 | 覆盖之前全部字节（X-5），bit1 时存在 |

5. **选择**：服务端按需各建一份；某 ns 10 分钟内没有未声明 `bf16` 的实例、且不需要写 v1 `snap-latest` 时，不再建 `fuse16`。R5.4 之前 v1 `snap-latest` 一直要写（主文档 §3.2（6）），所以建 `fuse16` 的内存也得压下来：`Fuse16::build` 接收 `&[Vec<u8>]`（`crates/kvs3-common/src/fuse16.rs:57`），10M 键时瞬时约 1.7 GB，会突破 KPI-26；新增入口 `build_ids(&[KeyId])`，kid 在栈上格式化，只存 64 位哈希与 u32 下标，约 0.7 GB，产出与原入口逐字节相同（推导）。只为 v1 `snap-latest` 而建时每 10 分钟至多一次。引擎 `Presence` 持有 `enum Filter { Fuse16, Bf16 }`；`bf16` 路径直接用 `PresKey::Raw` 的 36 字节，省去 `maybe_present` 里的格式化（`crates/kvs3-engine/src/presence.rs:466`）；非规范键恒不命中。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/bf16.rs`（新） | `Bf16::{build, contains, from_raw}` | 新增 |
| `crates/kvs3-common/src/fuse16.rs` | `Fuse16::build_ids` | 新增，省内存的构建入口 |
| `crates/kvs3-common/src/snapfmt.rs` | `DecodedSnapshot`、编解码、`Filter` | 新增标志、时间线、crc |
| `crates/kvs3-kvcat/src/snapcache.rs`、`api.rs` | `encode_filters`、`snapshot` | 按参数选择 |
| `crates/kvs3-engine/src/presence.rs`、`kvcat_client.rs`、`lib.rs` | `Presence.snapshot`、`snapshot_timeout`、`apply_decoded_snapshot` | 换枚举；请求带参数；能力 `bf16` |

**配置、指标、日志**：`[features] filter_bf16=false`（R5.2 翻 true）。`snapshot_build` 事件带 `kind`、`bytes_per_key`、`attempts`；`state_bytes{ns,kind="snapshot"}`。

**兼容、开关与回滚**：HEAD 引擎不发参数，得到的字节与今天相同；服务端关开关后，新引擎收到 `fuse16` 也能用。S3 上 v1 的 `snap-latest` 在 R5.4 前仍是 `fuse16`。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CP-05-T1 | unit | n 取 0、1、2、3、10、100 与 1K–20M 的 40 点网格，含 515–547 万、1,030–1,094 万及各段长切换点两侧 | 假阴性 0；≤3 次成功；体积满足上表 |
| CP-05-T2 | unit | 每个 ≤1M 的网格点 1,000 个固定种子，网格含上表各段的最差点 | 每点失败 ≤18 次（真实失败率 1% 时的 99% 分位）；全部网格合计失败率 ≤1% |
| CP-05-T3 | unit | 2×10⁷ 个非成员 | 误判率 ≤2×10⁻⁵ |
| CP-05-T4 | contract（GP-07） | 固定键集的 `bf16`、`fuse16` 黄金字节；`build_ids` 与 `Fuse16::build` 对同一键集 | 逐字节一致；HEAD 解码器读默认响应成功、读 bf16 报错 |
| CP-05-T5 | fuzz | 任意字节喂解码器 | 不 panic，不分配超过输入 2 倍 |
| CP-05-T6 | contract | 截断、翻转一字节 | crc 不符即拒绝，引擎保留旧视图 |

**验收标准**：T1–T6；KPI-24 的字节项；10M 键在目标 CPU 上单核构建 ≤2 s【待实测，GN-04】。

**任务拆分**：1. 过滤器实现（0.75 天）；2. 网格测试与定容校准（0.5 天）；3. 编解码、黄金样本、fuzz（0.75 天）；4. 服务端选择（0.25 天）；5. 引擎接入与联调（0.75 天）。

**风险**：定容规则来自仿真，若 Rust 网格未达 99%，先把中段系数加到 s+0.05（B/键 ≤2.50），不改格式：解码端只依赖 `segment_length` 与 `fp_len`。

### CP-06 引擎重同步独立化、退避与时间线感知

**目标与关联问题**

RC-29、RC-81（引擎侧）。完成后：快照接口失败 10 分钟内请求 ≤30 次；增量轮询不受影响；服务端历史分叉时引擎恰好重载一次；`presence` 内存有上限。

**现状**

- 压实与 410 重载内联在 `delta_loop`（`crates/kvs3-engine/src/lib.rs:2549`、`crates/kvs3-engine/src/lib.rs:2590`）；失败不更新 `last_compact`，下一秒重试（`crates/kvs3-engine/src/lib.rs:2484` 只在成功路径）。
- kvcat 不可用时回退下载 S3 `snap-latest`（`crates/kvs3-engine/src/lib.rs:1775`），而它总旧于当前 seq，下载完即丢弃（`crates/kvs3-engine/src/lib.rs:2474`）。
- 增量直接采用服务端 seq，哪怕更小（`crates/kvs3-engine/src/lib.rs:2546`）；`prune_delta` 每秒在写锁内扫全表（`crates/kvs3-engine/src/lib.rs:3131`）；快照超时与普通调用同为 5 s（`crates/kvs3-engine/src/kvcat_client.rs:11`）。

**设计**

1. **版本并入视图**。`Presence` 自带 `applied: (timeline, seq)` 与 `base_seq`（过滤器的 seq），由同一把写锁保护；`control.seq` 只是供上报的副本。增量应答（包括 410）仅在请求时的 `(ns, timeline, since)` 仍等于 `applied` 时处理，否则丢弃。拆成两个任务后必须这样做：若快照先把视图推进到 seq0，再应用以旧 `since` 取得的增量，会把已删除的键重新加回。应答带来更新的时间线时，应用增量与 `applied ＝ (d.timeline, d.seq)` 在同一临界区完成（X-14）：服务端只对仍属公共前缀的 `since` 回 200，若只推进 seq 而保留旧时间线，下一次请求就会越过 `fork_seq`，换来一次多余的 410 与整份重载。

```rust
impl Presence {
    /// 返回 false 表示响应已过时。增删都以 d.seq 打标，清掉已被确认的自写，最后置 applied = (d.timeline, d.seq)。
    pub fn apply_delta(&mut self, req: (u64, u64), d: &Delta, now: u64) -> bool;
    /// 同一时间线：seq0 < base_seq 拒绝；否则换过滤器、丢弃 seq ≤ seq0 的增删，applied.1 = max(applied.1, seq0)。
    /// replay（仅 Overflow）：增删全部清空，applied.1 = seq0，由服务端重发其后的增量，补回被丢弃的 adds。
    /// 不变量：视图里每条增删的 seq ≤ applied.1。只退回 seq 而留着较新的增删，随后一旦分叉，引擎按 seq0 判断不必重载，
    /// 已被放弃的历史就留在视图里（随机模型 20 万轮中 48 轮不一致，清空后为 0；实测，Node 仿真）。
    pub fn install(&mut self, s: SnapView, replay: bool) -> Installed;
    /// 时间线改变：整体替换，清空增删与 tentative；absent 的 seq 归零，使后续 add 能解除；保留 pending 与未确认自写。
    pub fn rebase(&mut self, s: SnapView);
}
```

   `apply_add_key` 同时从 `own_writes` 移除该键：自写一旦出现在增量里就由 `adds` 负责。否则 retire 之后，引擎会长期相信自己写过的键仍在（HEAD 只在过滤器命中时清理，`crates/kvs3-engine/src/presence.rs:220-223`）。反过来，`add_own_write` 对已在 `adds` 中或被过滤器命中的键不再登记：逐行发布（DP-11）之后，增量可能先于作业收尾到达，此时登记的自写再也等不到清除它的 add。
2. **重同步任务**：

```rust
enum Why { Init, TooFarBehind, Timeline { to: u64, fork_seq: u64 }, Compact, Overflow }   // 由 410 timeline_changed 触发时 to 取 u64::MAX、fork_seq 取 0
async fn resync_loop(inner: Arc<EngineInner>) {
    loop {
        inner.resync.wait_due().await;                                   // 有请求且到达 next_at
        let why = inner.resync.peek(); let id = inner.presence_ident();
        if matches!(why, Why::Timeline { to, fork_seq } if id.timeline == to || id.seq <= fork_seq) {
            inner.adopt_timeline().await; continue;                      // 视图已在新时间线上，或本地历史是它的前缀：不重载，见第 4 条
        }
        let newer = matches!(why, Why::Compact).then_some(id.base_seq);
        match inner.fetch_snapshot_for(why, newer, Duration::from_secs(30)).await {
            Ok(Fetched::NotNewer) => inner.resync.done(Duration::from_secs(60)),
            Ok(Fetched::Snap(s)) if inner.presence_ident().ns == id.ns => inner.install(s, why),
            Ok(_) => inner.resync.done(Duration::ZERO),
            Err(e) => inner.resync.backoff(e),                           // 1→60 s，±20% 抖动
        }
    }
}
```

   10 分钟内请求数约 6＋(600−63)/60 ≈15 次（推导）。410 期间增量仍每秒轮询一次：应答约 100 字节，兼作存活信号。
3. **来源规则**：

   | 场景 | kvcat 快照 | S3 `snap-latest` |
   |---|---|---|
   | `Init` | 首选 | kvcat 不可达或 503 时用；先试 `v2/snap-latest`，再试 v1 键 |
   | `TooFarBehind`、`Timeline` | 唯一来源，失败则保留旧视图并退避 | 不用：它几乎必在日志覆盖之外 |
   | `Compact`、`Overflow` | 唯一来源；`Compact` 带 `newer_than` | 不用 |

4. **时间线**。引擎记两个值：增量请求带视图的 `applied.0`；注册与心跳带 `adopted`，即已完成重放与重新注册的那一条，只在换代期间二者不同。服务端由 MANIFEST 的 `history` 按请求方的时间线算出 `safe_seq`（CP-11），作为应答中的 `fork_seq`；增量请求的 `since > safe_seq` 时回 410 `timeline_changed`。三处应答出自同一函数，引擎无论先看到哪一个，都只向本任务登记一次 `Timeline`。登记时立即把需要重放的发布重新入队（AV-07 起；按 `adopted` 对应的 `fork_seq`，取自心跳或注册应答，由 410 触发而不知道时按 0），不等快照与抖动，否则已应答而未落盘的发布会多丢几秒。随后，视图仍在旧时间线且本地 seq 大于 `fork_seq` 才重载快照（先抖动 0–2 s，期间沿用旧视图）；否则本地历史是新时间线的前缀，或视图已随增量换过去，都不重载。最后一律执行 `adopt_timeline`：重新注册一次，把 `adopted` 推进到新值（次序与 AV-07 相同）。
5. **压实与上限**：条目数 ≥65,536，或 ≥4,096 且距上次 ≥600 s 时压实（HEAD 为键数的 1/4，10M 时 250 万条约 200 MB）。增删合计超过 262,144 条时丢弃新的 `adds`（只损失命中）并请求 `Overflow`；`removes` 不在此时丢弃，到安装快照时才随 `adds` 一起清空，≤1 s 后由重发的增量补回，其间个别已删的键读到 404，按未命中处理。
6. **维护开销**：`prune_delta` 移出每秒定时器，只在 `install` 时执行；`absent` 按插入次序建队列，每次只处理已到期的队头。
7. **初始化次序**：由“快照→注册”（`crates/kvs3-engine/src/lib.rs:2086-2087`）改为“注册→快照”，为 `strict_ns` 做准备。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/presence.rs` | `applied`、`apply_delta`、`install`、`rebase`、`prune_expired` | 新增与改写 |
| `crates/kvs3-engine/src/lib.rs` | `delta_loop`、`maybe_compact_presence`、`fetch_snapshot`、`initial_init`、`attempt_switch`、`timer_loop` | 拆出 `resync_loop`；删除内联压实 |
| `crates/kvs3-engine/src/kvcat_client.rs` | `snapshot_timeout`、`delta` | 新参数、304、`Gone` 两种原因 |

**配置、指标、日志**：无新配置；声明能力 `snap_fuzzy`、`timeline`。指标见 §1.6，另有主文档已列的 `catalog_timeline`。事件 `resync{reason,result,seq,timeline,ms}`。

**兼容、开关与回滚**：对 HEAD 服务端，`timeline` 恒为 0、不支持 `newer_than`（忽略未知参数），行为退化为“按 seq 判断”，仍优于今天。回滚引擎即可。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CP-06-T1 | engine | `/snapshot` 持续 503 十分钟（加速时钟），条目已超压实阈值 | 快照请求 ≤30，S3 GET 0，增量周期 p99 <1.5 s。HEAD 每轮循环都重试并整份下载 S3 副本 |
| CP-06-T2 | engine | 服务端换时间线后立即继续写入，本地 seq 大于 / 小于 `fork_seq` | 前者重载恰好 1 次；后者 0 次。应用增量而不采纳应答时间线的变异体，在后一情形必须失败 |
| CP-06-T3 | engine | 连续两次分叉且引擎错过中间一次 | 重载 1 次，最终视图与服务端一致 |
| CP-06-T4 | unit（loom，模型在 `crates/kvs3-sync`） | `install` 与 `apply_delta` 并发 | 任何交错下不出现“已删键复活” |
| CP-06-T5 | unit | 快照 seq0 小于本地 seq 而不早于基线 | 接受，漏键 0。HEAD 丢弃 |
| CP-06-T6 | engine | retire 后重载空快照；另一组让增量先于作业收尾确认自写 | 自写键不再判为存在 |
| CP-06-T7 | e2e | 真实 `_native`×真实 kvcat，持续写入中反复重启 kvcat 20 次 | 每次重启后 ≤2 s 视图一致 |
| CP-06-T8 | unit | 增删越过 262,144 条、丢弃部分 adds 后安装快照；另一组在安装之后、续增量之前让服务端分叉，`fork_seq` 不小于 seq0 而小于安装前的 seq | `applied` 回到 seq0；续增量后被丢弃的 adds 全部补回；两组的视图都与服务端一致，保留较新增删的变异体在后一组必须失败 |

**验收标准**：T1–T8；KPI-25 不劣化。

**任务拆分**：1. `Presence` 版本化与 loom 用例（1 天）；2. `resync_loop`、来源规则、退避（1 天）；3. 初始化次序、参数、e2e（1 天）。

**风险**：DP-11 的长轮询与本项都改 `delta_loop`；DP-11 先合入，本项只在其循环内替换 410 与压实两处分支。

### CP-07 锁内去 O(N)、心跳原子化与过载保护

**目标与关联问题**

RC-27、RC-37、RC-39（kvcat 侧）。5M 对象、100 实例时单次持锁 p99.9 ≤5 ms（KPI-22），claim p99 <10 ms、p99.9 <50 ms（KPI-23）；过载时快速回 503，而不是让引擎等到 1 s 超时后丢整作业（`crates/kvs3-engine/src/put.rs:1506`）。

**现状**

| 位置 | 锁内工作 | 改后单次持锁 |
|---|---|---|
| `crates/kvs3-kvcat/src/state.rs:1839-1872` claim | 整个请求的全部键 | ≤512 键 |
| `crates/kvs3-kvcat/src/state.rs:1877-1896` publish | 全部对象 | ≤256 个对象 |
| `crates/kvs3-kvcat/src/state.rs:1910-1992` report | 全部 access 键，每键两次 BTreeSet 操作与一次克隆 | ≤512 键，只对叶子改索引 |
| `crates/kvs3-kvcat/src/state.rs:1725-1801` delta | 读锁内合并、排序、克隆全部未过期 claims | 只取 `Arc<Delta>` 切片，≤4,096 条；合并在锁外 |
| `crates/kvs3-kvcat/src/state.rs:2119` 心跳 | 取目录写锁更新活跃时间 | 不取目录锁 |
| `crates/kvs3-kvcat/src/gc.rs:466-493`、`crates/kvs3-kvcat/src/gc.rs:498-537` | 一次最多 2,000 个墓碑；每条墓碑遍历全部 ns | ≤256 个；k 路堆选优 |
| `crates/kvs3-kvcat/src/gc.rs:559-565` | claims、frontier 全表 retain | 到期堆，≤1,024 项 |
| `crates/kvs3-kvcat/src/gc.rs:577-616` | 遍历全部到期积压 | 数到 `gc_max_purges_per_tick+1` 即停 |
| `crates/kvs3-kvcat/src/snapshot.rs:370-376` | 整个 ns 深拷贝 | ≤512 个对象，见设计 3 |
| `crates/kvs3-kvcat/src/reconcile.rs:189-207` | 一页 1,000 个收编 | ≤256 个 |

**设计**

1. **`NsMeta` 扩充**：DP-07 与本项中先合入者建立每 ns 的 `Arc<NsMeta>`（行大小、读写开关、活跃时间、`wake`）和只在 ns 增删时写的登记表。本项再加 `seq`、`floor`、`durable_seq`、对象数与字节数，全部为原子量，在变更的同一次持锁内更新，放锁后才触发 `wake`（DP-11 的长轮询据此醒来）。心跳、GC 写开关（`crates/kvs3-kvcat/src/gc.rs:434-443`）、`/metrics`、快照命中判断都只读写它。目录内对应字段删除，v1 序列化时取自 `NsMeta`。
2. **分批**：批间释放锁并 `yield_now`。claim、publish 的语义本就是逐键的，分批不改变结果；同一次请求的应答仍按原序拼接。淘汰与 TTL 过期把“置墓碑”和“写日志”放进同一次持锁（HEAD 分两次，`crates/kvs3-kvcat/src/gc.rs:542-549`）。
3. **v1 全量持久化改为“分批复制＋补拷脏键”**，得到结束时刻的精确状态（HEAD 的重放要求 WAL 从状态 seq 严格连续，不能用模糊副本）：

```text
① 写锁：st.touched = Some(∅)                       之后每次变更都登记键
② 读锁×多次：按游标遍历 present_keys、due_index、gc_retry、inflight，每次克隆 ≤512 个对象
③ 写锁×多次：从 touched 取 ≤512 个键重新克隆（已不存在的记为删除），直到剩余 ≤512
④ 写锁一次：拷完剩余脏键；取 seq、meta_dirty_gen、最近 8,000 条日志的 Arc、descriptor；touched = None
⑤ 锁外 spawn_blocking：合并 → 流式 JSON → zstd → PUT
```

   四个集合合起来须恰好覆盖 `objs`：`gc_retry` 改用 `BTreeMap` 以便游标；`inflight` 为新增，收纳已从到期索引取出、删除尚未结算的墓碑（`crates/kvs3-kvcat/src/gc.rs:651`）。HEAD 里它们此时不在任何索引中，漏拷会使写出的状态缺键。debug 构建核对条数。
   ②之后未变更的对象等于④时刻的值，变更过的都在 touched 中被重拷，因此结果等于④时刻的快照。脏键产生速率 ≤7,500/s（写入与淘汰约 1,100，其余是访问热度：1.75 MiB 行满速读约 6,300 行/s，推导），每批不到 1 ms 处理 512 个，③必收敛。逐键补拷覆盖不了 retire 这样的整体变更（CP-08）：它把 `touched` 置为作废，本次持久化放弃并立即重来。任务中途失败由守卫 `Drop` 清空 touched。周期改为 `max(persist_full_interval_s, 20×上次耗时)`，使编码 CPU 占比 ≤5%。
4. **claims 到期**：表结构归 DP-11 的 `ClaimTable`。本项给它的 `expire` 加按批的 `BinaryHeap<Reverse<(exp_ms, 批号)>>`，惰性删除：取出时比对该批当前的 `exp_ms`，不等即丢弃，每次持锁 ≤1,024 项。DP-11 未合入时，同样的堆先作用于现有 `claims`。frontier 已由 DP-02 换成两代有界表，本项删除残余 retain。
5. **份额**：份额计算、`instances` 表及其过期清理归 DP-07 的 `Arbiter`。若本项先合入，则先把 `active.contains`（`crates/kvs3-kvcat/src/shares.rs:115`）换成布尔掩码，并把过期清理（`crates/kvs3-kvcat/src/state.rs:2128`）移入后台任务。
6. **过载分道**（新中间件，位于鉴权之后、读取请求体之前，未鉴权的连接占不到名额）：

   | 分道 | 路由 | 并发 | 排队上限 | 最长等待 |
   |---|---|---:|---:|---|
   | write | claim、release、publish、report、register | 64 | 256 | 200 ms |
   | read | delta、segmap、epoch、heartbeat | 1,024 | 1,024 | 200 ms |
   | bulk | snapshot，许可随正文发完释放 | 8 | 64 | 1 s |
   | admin | 管理接口 | 4 | 16 | 1 s |
   | 直通 | healthz、readyz、metrics | — | — | — |

```rust
pub struct Lane { sem: Arc<Semaphore>, waiting: AtomicUsize, max_waiting: usize, max_wait: Duration }
impl Lane {
    async fn enter(&self) -> Option<OwnedSemaphorePermit> {
        if let Ok(p) = self.sem.clone().try_acquire_owned() { return Some(p); }
        if self.waiting.fetch_add(1, AcqRel) >= self.max_waiting { self.waiting.fetch_sub(1, AcqRel); return None; }
        let r = tokio::time::timeout(self.max_wait, self.sem.clone().acquire_owned()).await;
        self.waiting.fetch_sub(1, AcqRel);                       // 取消安全：用守卫实现，此处从略
        r.ok()?.ok()
    }
}
```

   未取得许可回 503＋`Retry-After: 1`。对端卡住时不得长期占用许可：请求体 5 s 内未收完回 408，快照正文 60 s 内未发完即断开，两者都归还许可，否则几十个半开连接就能停掉一条分道。许可放在请求扩展中，长轮询的增量在进入等待前取出并释放：等待名额由 DP-11 另计（每实例 1 个，全局 256 个）。快照并发 8 与 AV-11 的口径一致：100 台引擎同时重载 23 MB 快照，合计 5 GB/s 时约 0.5 s 发完（推导）。请求体上限 `DefaultBodyLimit::max(8 MiB)`；axum 默认 2 MB，HEAD 上超过约 3 万键的 claim 会被 413 拒绝（每键约 70 字节，推导）。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/state.rs` | `NsMeta`、`claim`、`publish`、`report`、`delta`、`heartbeat`、`NsState.touched` | 见设计 1、2 |
| `crates/kvs3-kvcat/src/claims.rs` | `ClaimTable::expire` | 按批到期堆 |
| `crates/kvs3-kvcat/src/gc.rs` | `gc_tick` 拆为 `expire_temp`、`evict`、`expire_claims`、`backlog_capped` | 分批 |
| `crates/kvs3-kvcat/src/snapshot.rs` | `persist_state_inner`、`copy_exact`（新） | 见设计 3 |
| `crates/kvs3-kvcat/src/shares.rs` | `read_demand_shares` | 掩码；DP-07 先合入则无改动 |
| `crates/kvs3-kvcat/src/overload.rs`（新）、`api.rs` | `Lanes`、`admit` 中间件 | 新增 |

**配置、指标、日志**：分道参数为常量，不新增配置。指标 `overload_rejected_total{lane}`、`lock_hold_seconds{lock}`。事件 `overload{lane,waiting}`、`long_lock_hold{lock,ms}`（>20 ms）。

**兼容、开关与回滚**：无开关、无格式变化。HEAD 引擎把 503 当作 claim 失败并跳过该作业，与今天超时的后果相同；DP-14 起按 `Retry-After` 重试一次。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CP-07-T1 | unit | 随机操作（含 GC 已取出而未结算的墓碑）与 `copy_exact` 并发 1,000 轮 | 结果逐对象等于④时刻的克隆 |
| CP-07-T2 | unit | 心跳期间由另一线程持有目录写锁 | 心跳 ≤1 ms 返回。HEAD 阻塞 |
| CP-07-T3 | contract | 1,000 并发 claim | 成功请求 p99 <50 ms，其余 503 带 `Retry-After`；`healthz` ≤10 ms |
| CP-07-T4 | unit | claims 插入、续期、释放、过期的随机序列 | 与朴素 retain 模型一致 |
| CP-07-T5 | perf（GN-04） | 5M 对象、100 实例，GC、v1 持久化、对账同时运行 | KPI-22、KPI-23 达标；HEAD 出现秒级停顿 |
| CP-07-T6 | contract | 64 个带令牌的连接只发请求头；另有 200 个不带令牌的连接 | 前者的许可 5 s 后全部归还；后者不占名额 |

**验收标准**：T1–T6；GP-09 中 claim 的指令数不高于基线 1.02 倍。

**任务拆分**：1. `NsMeta` 扩充与心跳（1 天）；2. claim、publish、report、delta 分批（0.75 天）；3. GC 各段分批、claims 到期堆、积压计数（0.75 天）；4. `copy_exact`（1 天）；5. 分道与请求体上限（0.75 天）；6. 规模压测（0.75 天）。

**风险**：分批后，淘汰与发布之间出现新的交错；所有批都以“锁内重新读取当前状态再决定”书写，不携带跨批的结论。全局锁仍在，一个 ns 的长队列仍会影响其他 ns，由 CP-09 拆锁解决。

### CP-08 retire 常数时间化与后台分批删除

**目标与关联问题**

RC-32。5M 对象的 ns 调用 retire ≤10 ms 返回，期间其他 ns 的 claim p99 劣化 ≤10%；删除受 GC 限速，重启后继续。

**现状**

写锁内克隆全部键、逐键 `apply_tombstone`、再把整批键克隆进一条增量（`crates/kvs3-kvcat/src/state.rs:2468-2469`、`crates/kvs3-kvcat/src/state.rs:699-709`）。

**设计**

1. **化身号**：`Obj` 增加 `#[serde(skip)] ep: u32`，`NsState` 增加 `ep: u32` 与 `retired: Vec<Retired>`。`o.ep != st.ep` 的对象一律视为“retire 时刻的墓碑”。

```rust
struct Retired { ep: u32, at_ms: u64, keys: BTreeSet<Key>, count: u64, bytes: u64 }   // ep：这批对象的化身号
pub fn retire(&mut self, now: u64) -> Option<(u64, u64)> {
    if self.present_count == 0 { return None; }
    let ep = self.ep; self.ep += 1; self.seq += 1;
    let keys = mem::take(&mut self.present_keys);
    let log = self.log.reset(self.seq);             // 引擎得到 410 → 重载空快照
    self.trash.push(Box::new((log, mem::take(&mut self.leaf_index), mem::take(&mut self.temp_index),
                              mem::take(&mut self.child_count), mem::take(&mut self.seg_refs))));
    self.retired.push(Retired { ep, at_ms: now, keys, count: self.present_count, bytes: self.present_bytes });
    self.tomb_count += self.present_count; self.tomb_bytes += self.present_bytes;
    let n = mem::take(&mut self.present_count); self.present_bytes = 0;
    if let Some(t) = &mut self.touched { t.abort(); }          // 进行中的 copy_exact 作废（CP-07）
    Some((n, self.seq))
}
```

   全部是指针移动，O(1)。CP-04 尚未合入时，`log.reset` 即换出队列并令 `log_floor=seq`（CP-02）。`trash` 由后台线程释放：500 万个小堆块的析构要数秒，日志队列里至多 131,072 个键变更的析构也要约 10 ms，都不能在锁内，也不能在 tokio worker 上。
   作废进行中的 `copy_exact` 不可省：副本里先拷到的对象仍是 Present，而写出的 seq 已越过 retire，重启后已退役的对象会整批复活，指向已被删除的正文。
2. **读点收口**：27 处对 `o.state` 的直接读取改为 `st.state_of(&Obj) -> ObjState`，对旧化身按 `o.ep` 找到对应的 `Retired`，返回 `Tomb{at_ms}`；清扫完成前可能又 retire 一次，所以不能只看最近一次。claim 因此回答 `tombstoned`，迟到的发布按“墓碑上重写”处理，并把该键从 `retired.keys` 移除。
3. **后台清扫**：GC 每轮从最早的 `Retired.keys` 弹出 ≤256 个键/次持锁，仍是旧化身的转成真正的墓碑（`at_ms` 取 retire 时刻）并进到期索引，之后走正常宽限与限速删除。旧化身不做父子计数。
4. **持久化**：v1 状态按 `state_of` 序列化，旧化身写成 `Tomb`，HEAD 可读；`copy_exact` 另遍历各 `Retired.keys`；重启后它们是普通墓碑，删除自然继续。日志已清空，下一个持久化周期必走全量。完成前崩溃会丢失这次 retire，因此应答增加可选字段 `seq`、`durable`（此时为 false），运维工具轮询 `durable_seq ≥ seq`。CP-10 之后改为写 RESET 记录，≤1 s 落盘。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/state.rs` | `Obj.ep`、`Retired`、`retire`、`state_of` 及全部读点 | 见设计 1、2 |
| `crates/kvs3-kvcat/src/gc.rs` | `sweep_retired`（新） | 见设计 3 |
| `crates/kvs3-kvcat/src/admin.rs`、`crates/kvs3-common/src/proto.rs` | `retire_ns`、`RetireResponse` | 可选字段 |

**配置、指标、日志**：无新增键；`ns_objects{state="tomb"}` 立即反映 retire；事件 `ns_retired{ns,objects,seq}`。

**兼容、开关与回滚**：接口路径与既有字段不变；无开关。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CP-08-T1 | perf | 5M 对象 retire，同时另一 ns 100 实例 claim | 接口 ≤10 ms；另一 ns p99 劣化 ≤10%。HEAD 持锁数秒 |
| CP-08-T2 | unit（属性） | 随机操作中插入 retire（含清扫完成前连续两次），与“逐键墓碑”的参考模型比对 | claim 结果、存在集、墓碑时刻、计数一致 |
| CP-08-T3 | contract | 清扫到一半 kill -9（状态已落盘） | 重启后继续，最终 S3 对象数归零 |
| CP-08-T4 | contract | retire 后同键重新发布，再推进清扫与 GC | 新对象不被删除 |
| CP-08-T5 | contract | v1 全量持久化拷到一半时 retire，写出完成后 kill -9 并重启 | 被退役的对象无一复活 |

**验收标准**：T1–T5。

**任务拆分**：1. 化身号、读点收口、属性测试（1 天）；2. 清扫、持久化、压测（0.5 天）。

**风险**：漏改一个读点会把旧化身当成存在；`Obj.state` 改为模块私有，编译期保证只能经 `state_of` 读取。

### SE-02 kvcat 请求强类型边界与写入归属

**目标与关联问题**

RC-93。持有 data token 的客户端无论发什么，都不能让 GC 触碰规范键以外的对象，不能覆盖他人已发布的行，不能无界创建 ns。同时交付后续工作项共用的三样东西：`KeyId`、`ObjRec`、`Commit` 收口。

**现状**

请求体只经 serde 反序列化就进状态层（`crates/kvs3-kvcat/src/api.rs:156-169`、`crates/kvs3-kvcat/src/api.rs:192-203`）；读写接口隐式建 ns（`crates/kvs3-kvcat/src/state.rs:1363`、`crates/kvs3-kvcat/src/state.rs:1724`、`crates/kvs3-kvcat/src/state.rs:1838`、`crates/kvs3-kvcat/src/state.rs:2109`）；同键不同内容直接覆盖 Present（`crates/kvs3-kvcat/src/state.rs:886`）；claim TTL 只有下限（`crates/kvs3-kvcat/src/state.rs:1841`）；未知 `durability`、`class` 静默取默认（`crates/kvs3-kvcat/src/state.rs:57-64`、`crates/kvs3-kvcat/src/state.rs:100-106`）。

**设计**

1. **类型**（`crates/kvs3-common/src/key.rs`）：

```rust
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)] #[repr(transparent)] pub struct KeyId([u8; 36]);
impl KeyId {
    pub const NONE: KeyId = KeyId([0; 36]);
    pub fn parse_kid(s: &str) -> Result<Self, KeyError>;      // 仅 64 位小写十六进制 + "-g" + 无前导零的 u32；由 presence.rs 的解析器迁入
    pub fn from_offload(b: &[u8]) -> Result<Self, KeyError>;  // 必须恰为 36 字节
    pub fn write_kid<'a>(&self, buf: &'a mut [u8; 76]) -> &'a str;
    pub fn shard(&self) -> u8 { self.0[0] }
}
#[derive(Clone, Copy, PartialEq, Eq, Hash)] pub struct NsId([u8; 8]);   // 16 位小写十六进制
```

2. **边界解析**：在取锁之前把请求一次性转成强类型；正文 >256 KiB 时放进 `spawn_blocking`。

   | 字段 | 规则 |
   |---|---|
   | 路径 ns | `NsId`；不符 → 400 |
   | key、parent | `KeyId`；parent 允许 `"-"` |
   | len | 等于该 ns 的 `row_bytes`；取自注册请求（AV-01）或持久化的值；都没有时取存量对象中占多数的长度，再没有才取首个被接受的发布，后两种标记 `learned` |
   | xxh3 | 16 位小写十六进制 → u64 |
   | class、durability | 严格枚举；temp 仅当两侧配置同一 `temp_bucket`（CS-04 起） |
   | seg、seg_off、mac | 必须为空；seg2 放置字段由 CS-06 定义 |
   | owner、instance | 1–128 字符 `[A-Za-z0-9._:-]`（冒号与长度兼容 HEAD 的 `主机名:pid:dp`） |
   | ttl_s | 夹取到 1–600，全程饱和运算 |
   | 条目数 | claim、release ≤65,536；publish ≤4,096；access ≤16,384；absent、corrupt 各 ≤4,096 |

   `strict_parse=true`：任一元素不合规则整请求 400，状态不变。`false`（混跑期）：不合规元素按 `skipped` 处理并计 `strict_would_reject_total{route}`。**两种模式下非规范键都不会进入目录**。
3. **发布归属**：

   | 当前状态 | 持有本键有效 claim | 无人持有有效 claim | 他人持有 |
   |---|---|---|---|
   | 不存在 | 接受 | 接受（迟到的发布；CP-12 起，20 s 内刚清除的键回 `needs_claim`） | skipped |
   | Present，内容相同 | 幂等 skipped；temp→durable 就地更新，写一条 `gen` 不变的 PUT 记录，不产生增量；durable→temp 忽略 | 同左 | 同左 |
   | Present，内容不同 | 拒绝 `conflict` | 拒绝 `conflict` | 拒绝 `conflict` |
   | Tomb | 接受 | 原因为缺失、损坏、孤儿时回 `needs_claim`，其余接受；墓碑“不可复活”时另进复核队列（CP-12 第 4 条） | skipped |
   | Deleting | 拒绝 `deleting`；接管隔离期内例外，见 CP-12 第 4 条 | 同左 | 同左 |

   键是内容哈希链，内容不同只可能是客户端缺陷或伪造；真正损坏的对象由 CS-03 先摘除再重写。durable→temp 不予执行：它会让他人的持久行改按 TTL 过期，还会使 kvcat 到另一个桶去删除。缺失、损坏、孤儿类墓碑要求先 claim 再写，因为没有 claim 的发布无法证明对象是在裁决之后重写的。
4. **ns 生命期入口**：`register` 创建 ns，总数上限 256，超出回 409（引擎进入 miss-only）。`strict_ns=true`：其余数据路由对未知 ns 回 404 `unknown_ns`。`false`：快照与增量回空结果（增量的 `since>0` 时按 G-3 回 410）且不建 ns；写路由仍会创建，受同一上限约束并计数。
5. **内部键类型**：`NsState` 的全部 `String` 键换成 `KeyId`，`xxh3` 换成 u64；v1 JSON 经自定义 serde 仍写 kid 字符串，格式不变。加载到的非规范键跳过并计数。仅此一步，每对象内存约由 0.8 KB 降到 0.45 KB（推导：索引键 67 B 堆串 → 36 B 内联）。单测里的短键经辅助函数 `kid("k1") = sha256("k1")` 转换。
6. **Commit 收口**（G-5）：

```rust
pub struct ObjRec { /* 主文档 §3.2（4）的 128 B 布局，repr(C)，全部字段对齐，无填充；墓碑原因在 flags bit4–6（X-4） */ }
pub enum TombReason { Lru = 1, Ttl = 2, Absent = 3, Corrupt = 4, Orphan = 5, Admin = 6 }
pub struct Commit<'a> { st: &'a mut NsState, seq: u64, at_ms: u64, delta: Delta }
impl NsState { pub fn commit(&mut self, at_ms: u64) -> Commit<'_>; }
impl Commit<'_> {
    pub fn put(&mut self, k: &KeyId, m: &RowMeta) -> PutOutcome;
    pub fn tomb(&mut self, k: &KeyId, why: TombReason) -> bool;   // Orphan 可作用于目录中没有的键，建一个只有键的条目
    pub fn intent(&mut self, keys: &[(KeyId, u32)]);           // CP-12
    pub fn purge(&mut self, k: &KeyId, gen: u32, status: u8);  // CP-12
    pub fn heat(&mut self, k: &KeyId);                         // ≥60 s 才产生记录
    pub fn finish(self) -> Option<u64>;                        // 产生了任何持久化记录即推进 seq 并返回新值；空批返回 None
}
```

   `finish` 依次更新 ChangeLog、脏键集、（CP-10 起）WAL 缓冲与分片摘要。每批都必须独占一个 seq，包括只含热度、意图或清除的批：若它们沿用上一个 seq，重放时会因 `seq ≤ mod_seq` 被误跳过。`state_format=v1` 时这三类批不产生记录，也不推进 seq，与 HEAD 一致；v1 WAL 仍在写而批内无存在性变更时，向日志放一条空 `Delta` 占位，满足 HEAD 重放对 seq 严格连续的要求。每次发布给对象写入新的 `gen`，取自 ns 级计数器（`wrapping_add`；u32 在每秒 600 次发布时约 83 天回绕，推导），只作相等比较：同一键的不同化身相隔不到 2³² 次发布，在途的删除与复核至多存续几分钟，不会撞号。`gen`、`mod_seq` 在 v1 内核里以 `#[serde(skip)]` 存放。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/key.rs` | `KeyId`、`NsId` | 新增；`presence.rs` 改用 |
| `crates/kvs3-common/src/proto.rs` | 各请求的 `TryFrom` 强类型视图 | 新增 |
| `crates/kvs3-kvcat/src/api.rs` | 全部数据路由 | 解析、错误码、`strict_*` |
| `crates/kvs3-kvcat/src/state.rs` | `NsState` 键类型、`Commit`、`publish`、`register`、`ensure_ns` | 见设计 3–6 |
| `crates/kvs3-kvcat/src/gc.rs`、`reconcile.rs`、`snapshot.rs` | 所有变更点 | 改走 `Commit`；对象键只由 `KeyId` 生成 |

**配置、指标、日志**：`[features] strict_parse=false`（R5.2 翻 true）、`strict_ns=false`（R5.3 翻 true）。指标 `publish_rejected_total{reason}`、`strict_would_reject_total{route}`。事件 `request_rejected{route,reason,instance}`。

**兼容、开关与回滚**：HEAD 引擎只发规范键（`hash_algo` 只允许 `sha256_cbor`，`python/kvs3/config.py:485`），`strict_parse` 对它无影响；它先取快照后注册，所以 `strict_ns` 须等 HEAD 引擎退役。两个开关都可单独退回。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| SE-02-T1 | unit（属性，10⁶ 例） | 随机请求序列（含畸形键、越界 len、伪造 seg、跨 ns）与 GC、复核、对账交错 | 每个 DELETE 键都是本 ns 规范键，且该键曾处于 Tomb |
| SE-02-T2 | contract | 合法与非法元素混合的请求 | strict：400 且目录摘要不变；非 strict：只跳过非法元素 |
| SE-02-T3 | unit | 遍历发布归属表 5×3 格 | 与表一致；HEAD 会覆盖 Present |
| SE-02-T4 | contract | 对 10 万个不存在的 ns 发 GET；`strict_ns=true` 时再发 POST | 内存与 ns 数不增长；HEAD 逐个创建 |
| SE-02-T5 | contract（GP-07） | v1 黄金样本经 `KeyId` 往返 | JSON 语义相等，HEAD 可加载 |
| SE-02-T6 | fuzz | 各请求体解码 | 不 panic；8 MiB 正文解析 ≤100 ms |
| SE-02-T7 | contract | 1 万个 20 MiB 对象的 ns 重启后，首个注册者声明 1.75 MiB | 409；目录与对象不变 |

**验收标准**：T1–T7；`grep` 不到 `Commit` 以外对 `objs` 的写入（字段私有）。

**任务拆分**：1. `KeyId`、`NsId`、边界解析与 fuzz（1 天）；2. 内部键类型替换（0.75 天）；3. 测试辅助函数与既有用例迁移（0.5 天）；4. `Commit` 收口与归属表（1 天）；5. ns 入口、开关、属性测试（0.75 天）。

**风险**：替换面大，先以“纯类型替换、行为不变”的提交合入，再合入行为变更。`learned` 行大小可能被首个错误发布者带偏：注册声明的值与它不同时，不符条目 ≤1% 就采用声明值并把这些条目置 `Tomb(Corrupt)`，超过 1% 则拒绝该次注册（409，`fields=["row_bytes"]`）并告警。不能无条件听从声明值：v1 状态不存行大小，重启后每个 ns 都处于 `learned`，一个配置错误的实例抢先注册就会清空整个目录。

### CP-09 紧凑目录内核

**目标与关联问题**

RC-33。10M 对象 ≤200 B/对象、RSS ≤2.5 GB（KPI-26）；每 ns 独立锁，一个 ns 的批量操作使其他 ns 的 p99 劣化 ≤10%。开工前须有 EN-16 的结论：若决定由 RustFS 承担目录，本项取消，CP-10、CP-11 仍以 SE-02 的内核交付。

**现状**

对象在 `HashMap` 中，`child_count` 与六个有序索引按对象状态再各存一份键（`crates/kvs3-kvcat/src/state.rs:201-242`）；SE-02 之后约 0.45 KB/对象。全部 ns 共用一把锁（`crates/kvs3-kvcat/src/state.rs:1281`）。

**设计**

1. **槽**，96 B，`repr(C)`，无 `unsafe`：

   | 偏移 | 类型 | 字段 |
   |---:|---|---|
   | 0 | [u8;36] | key |
   | 36 | u32 | parent：父槽下标，`u32::MAX`＝无 |
   | 40 / 48 | u64×2 | xxh3；mod_seq |
   | 56 / 60 | u32×2 | pos；gen |
   | 64 / 68 | u32×2 | t_store_s；t_access_s（Tomb、Deleting 时存墓碑时刻） |
   | 72 | u32 | children：Present 子节点数 |
   | 76 / 80 / 84 | u32×3 | prev；next；所在链表号（空闲槽的 next 串成空闲链） |
   | 88 | u32 | seg_ref，0＝无 |
   | 92 | u8 | state：0 空闲，1 Present，2 Tomb，3 Deleting，4 Ghost |
   | 93 | u8 | class 2 位、durability 1 位、墓碑原因 3 位 |
   | 94 | u8 | flags：bit0 行长与 ns 不同（长度在旁路表），bit1 删除结果曾未知，bit2 不可复活（来自 v1，或重启前 bit1 为 1），bit3 恢复期父键待解析，bit4 待复核（CP-12 第 4 条） |
   | 95 | u8 | seg_row |

   `len` 不占槽：同一 ns 行长唯一（SE-02），记在 ns 上。slab 由容量恰为 65,536 的 `Vec<Slot>` 组成，按需追加且从不超过容量，因此槽地址与下标终身稳定，扩容不搬移、不产生长停顿。
2. **索引**：每 ns 4,096 个 `hashbrown::HashTable<u32>`，只存槽下标，键比较回查槽。`hashbrown` 0.17.2 已在锁文件中，`find`、`entry(hash, eq, hasher)` 的用法与 RustFS 相同（`rustfs-1.1.0:crates/scanner/src/raw_page_index/writer.rs:45`）。子表号取键前 12 位，表内哈希取 `mix(键第 4–11 字节 ^ 进程随机种子)`。每子表在 10M 时约 2,441 项，因此一次扩容只搬约 2,400 个下标，约 1 ms；若用一张大表则是整表搬移。
3. **时间轮**：桶是槽内双向链表的头，任一槽同时至多在一个链表里，进出 O(1)。

   | 轮 | 成员 | 粒度×桶数 |
   |---|---|---|
   | LRU×3（auto、session、shared） | children=0 的 durable Present | 60 s × 43,200（30 天） |
   | TTL | temp Present，按 `t_store + temp_ttl_s` | 60 s × 1,440，更远的先放末桶再重挂 |
   | DUE | Tomb，按 `墓碑时刻 + 宽限` | 60 s × 128 |

   每个轮配一张非空位图；取最老桶＝扫描位图，LRU 为 675 个 u64，<1 µs。DUE 桶只在整桶时间都已过去后处理，因此实际宽限 ≥配置值，最多晚 60 s；取出时按当时的有效宽限复核（CS-04 的 `grace_eff` 随注册的实例变化），未到期则重挂。LRU 转满一圈时，把 30 天前的残留并入次老桶。temp 对象不进 LRU：它们先于任何 durable 叶子被淘汰。
4. **父子关系**：发布时查父键，不存在则建 Ghost 槽（只有 key 与 children）。父先于子被清除时，槽转为 Ghost 而不释放；`children` 归零即释放。children 由 1 变 0 且自身为 Present 时，按其 `t_access_s` 挂回 LRU，因此父节点可能直接进入很老的桶，这正是叶子优先 LRU 的语义。
5. **主要操作**：

```rust
pub struct Core { slab: Slab, idx: Box<[HashTable<u32>; 4096]>, lru: [Wheel; 3], ttl: Wheel, due: Wheel,
                  claims: ClaimTable, log: ChangeLog, seq: u64, gen_next: u32, reset: Option<(u64, u32)>, digest: [u64; 256], /* 计数 */ }
impl Core {
    pub fn claim(&mut self, who: OwnerId, ttl_ms: u64, est_ms: u32, keys: &[KeyId], now: Now, out: &mut Vec<Verdict>);
    pub fn evict(&mut self, want_bytes: u64, max: usize, now: Now) -> Evicted;   // class 升序、桶升序
    pub fn copy_ids(&self, sub: u16, out: &mut Vec<u32>);                         // 只读连续内存
    pub fn copy_recs(&self, sub: u16, ids: &[u32], out: &mut Vec<ObjRec>);        // 槽已易主或已换子表则跳过
    pub fn reset(&mut self, now: Now) -> u64;                                     // retire
}
```

   对象数水位（`max_objects`，CS-04）与字节水位调用同一个 `evict`。`copy_ids`＋`copy_recs` 是快照、checkpoint、v1 导出共用的遍历方式：先一次持锁取子表的下标清单，再每 512 个一批复制。实测（Node 仿真，10M）整子表连父键一起复制平均 1.5 ms、最差 5.1 ms，会越过持锁上限，所以必须再分批。清单取得之后才占用这些槽的同子表键可能被多复制一次，加载端按 `mod_seq` 取大者。
6. **retire 用水位代替换表**：`reset=(R, at)`，凡 `mod_seq < R` 的 Present 一律按“at 时刻的 Tomb(Admin)”解释；后台按子表逐批改写为真正的 Tomb。O(1)，且与 WAL 的 RESET 记录语义完全一致。所有写槽入口先调用 `materialize(slot)`：落在水位之下的先改写为 Tomb 再继续，否则一次访问热度更新就会抬高 `mod_seq`，把已退役的对象复活。`copy_recs` 输出的是解释后的状态。水位之下的旧子对象仍计在父对象的 `children` 里，改写时才递减，所以重新发布的父对象只会推迟、不会提前进入 LRU。CP-08 的化身号随之删除。
7. **槽引用规则**：槽下标不得跨锁保存；跨锁一律保存 `(KeyId, gen)` 并重新查找。唯一例外是 `copy_ids` 的清单，它靠复核子表号兜底。
8. **登记表与锁**：`NsRegistry { RwLock<BTreeMap<NsId, Arc<NsCell>>> }`，`NsCell { meta: Arc<NsMeta>, core: TimedRwLock<Core> }`。请求取得 `Arc` 后立即放开登记表锁。跨 ns 的操作（水位淘汰）逐 ns 取锁：先读各 ns 的 `(class, 最老桶)`，选最小者淘汰 ≤256 个，再比较下一轮。
9. **日志条目**改为 96 B 定长记录（seq、键、父键、pos、xxh3、类别、操作），响应时才编成 JSON；131,072 条共 12.6 MB。
10. **v1 编解码**改为直接在 `Core` 上流式进行：写出用 `copy_exact`（CP-07）按子表分批；读入用 serde 的 map visitor 边解析边插入，不再先建 `HashMap<String, Obj>`。

**内存核算**（10M 对象，单 ns）

| 部分 | 每对象 | 合计 |
|---|---:|---:|
| 槽 | 96 B | 960 MB |
| 索引（控制字节 1 B＋下标 4 B，装载率随规模 0.44–0.875） | 5.7–11.4 B；10M 时 8.4 B | 84 MB |
| 时间轮、位图、日志、claims（≤10 万条） | — | 约 30 MB |
| `bf16` 快照 | 2.25 B | 23 MB |
| **常驻** | **约 110 B** | **约 1.1 GB** |
| 构建 `bf16` 的瞬时量（64 位哈希 80 MB＋剥离 240 MB） | 32 B | 约 0.32 GB |
| R5.4 之前另建 `fuse16` 的瞬时量（键 360 MB＋哈希与剥离约 320 MB，CP-05 第 5 条） | 68 B | 约 0.7 GB |

索引项为实测（Node 仿真），其余为推导。两种过滤器不同时构建，取较大者后距 2.5 GB 仍有约 0.7 GB 给分配器与 S3 缓冲。KPI-26 在 `state_format=v2` 下判定：v1、shadow 的全量写出要先攒齐一份副本，另需约 128 B/对象，而 10M 对象本就接近 v1 的写出上限（CP-04-T6）。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/catalog/{mod,slab,index,wheel,core,log}.rs`（新） | 见设计 | 新增 |
| `crates/kvs3-kvcat/src/claims.rs` | `ClaimTable`（DP-11） | 键类型换成 `KeyId` |
| `crates/kvs3-kvcat/src/registry.rs`（新） | `NsRegistry`、`NsCell` | 取代 `KvcatState.namespaces` |
| `crates/kvs3-kvcat/src/state.rs` | `NsState` 及其索引维护函数 | 删除；`Commit` 改为作用于 `Core` |
| `crates/kvs3-kvcat/src/v1_format.rs`（新） | `Obj`、`PersistedNsState`、`PersistedWal`、`apply_wal_to_ns` | 由 `state.rs`、`snapshot.rs` 移出，只作 v1 编解码；`export-v1`、EN-07 的 `gen-state` 与审计、差分测试的参考内核继续引用，不能随 `NsState` 一起删 |
| `crates/kvs3-kvcat/src/{gc,reconcile,snapshot,snapcache,api}.rs` | 取锁点 | 改为经 `NsCell` |
| `Cargo.toml`、`crates/kvs3-kvcat/Cargo.toml` | 依赖 | `hashbrown = "0.17"` |

**配置、指标、日志**：无新配置。`lock_hold_seconds{lock="core_read"或"core_write"}`；`state_bytes{ns,kind="kernel"}`；`ns_objects{state="ghost"}`。

**兼容、开关与回滚**

不设运行时双内核开关：两套内核并存会使每个上层改动做两遍。替代保障是差分测试与 `state_format=shadow` 期间的摘要比对。回滚＝退回上一二进制；持久化格式不变。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CP-09-T1 | unit（差分属性，10⁷ 步） | 同一随机操作序列喂给 v1 内核（保留在 `tests/` 下作参考模型）与 `Core`；时间戳取 60 s 整数倍 | claim 结果、存在集、叶子集、计数、durable 对象的淘汰次序（按 class 与分钟）逐步一致；temp 对象先行淘汰是有意的差异，单独断言 |
| CP-09-T2 | unit | 每 10⁴ 步做全量自检 | 链表双向一致、位图与桶一致、children 等于实数、空闲链无环、索引与槽互逆 |
| CP-09-T3 | unit | 父先删、子后删；子先到、父后到；清除后重发 | Ghost 生命周期正确，最终槽数归零 |
| CP-09-T4 | unit | 时钟推进 31 天 | 残留桶合并，无漏淘汰 |
| CP-09-T5 | perf | 10M 随机键 | ≤200 B/对象，RSS ≤2.5 GB；512 键 claim 持锁 p99.9 ≤1 ms；吞吐不低于 v1 |
| CP-09-T6 | perf | ns A 做 5M retire、checkpoint 与淘汰，ns B 承受 claim | B 的 p99 劣化 ≤10% |

**验收标准**：T1–T6；KPI-26；GP-02 对 `catalog/` 的行覆盖 ≥90%。

**任务拆分**：1. slab、索引、自检（1 天）；2. 时间轮（0.75 天）；3. 父子关系与 Ghost（0.5 天）；4. claim、发布、墓碑、清除（0.75 天）；5. reset 水位与日志条目（0.5 天）；6. 登记表与调用点迁移（1 天）；7. v1 编解码（0.5 天）；8. 差分测试（0.5 天）；9. 压测（0.5 天）。

**风险**

侵入式链表写错会静默漏淘汰：T2 的自检同时编入 debug 构建，每次 GC 后抽查一个子表。随机访问受 TLB 限制，可对 slab 块启用透明大页，收益【待实测，GN-04】，不作为达标前提。

### CP-10 v2 持久化写路径：WAL、分片 checkpoint 与 MANIFEST

**目标与关联问题**

RC-25、RC-85、RC-90。写出的状态必能被自身加载（10M，KPI-20）；变更 ≤1 s 落 WAL；checkpoint 期间持锁 p99.9 ≤5 ms；旧二进制看不见、也改不了新格式。

**现状**

WAL 是 `Vec<Delta>` 的 zstd JSON（`crates/kvs3-kvcat/src/snapshot.rs:139-145`），无版本、无时间戳，purge 与就地更新不入日志；每 30 s 一段，≥20 万次操作或 32 MiB 就退回全量写（`crates/kvs3-kvcat/src/snapshot.rs:14-15`、`crates/kvs3-kvcat/src/snapshot.rs:555-560`）；所有写入都是无条件 PUT（`crates/kvs3-kvcat/src/snapshot.rs:381`、`crates/kvs3-kvcat/src/snapshot.rs:612`）。

**设计**

1. **编解码**（新 `persist2/codec.rs`，纯函数，布局见主文档 §3.2（4））。补充约定：
   - WAL 与 checkpoint 尾部 crc32 覆盖其前全部字节（含 64 B 头）；`prev_crc`＝上一段的尾部 crc32，首段为 0；`wal_floor` 处的第一段不校验 `prev_crc`。
   - 记录 `len` 只计载荷；DEL_INTENT 与 PURGE 每条 ≤1,000 键（40,010 与 41,010 B），HEAT 每条 ≤1,000 键；DESCRIPTOR ≤32 KiB，注册时即检查。
   - 载荷：SEG_NEW＝`seg_ref:u32, name_len:u16, name, rows:u16, bytes:u32`；RESET＝`{"op":"retire","grace_s":n}`；DESCRIPTOR 为完整新值而非增量。type 8 保留，读到即报错：规则改存 `kvcat-meta/{bucket}/RULES`（`fleet` 分册变更 4）。
   - 解压上限 64 MiB（`zstd::stream::read::Decoder` 外套 `Read::take`）；任何计数与长度先校验再分配。
   - 头部 `features` 与 MANIFEST `features` 分别是“必须理解”的位与名称；出现未知项即拒绝，不降级解析。
2. **WAL 写入**。`Commit::finish` 在锁内把记录追加到 `Journal.buf`；冲刷任务取走整个缓冲（`mem::take`，O(1)），锁外编码。下文代码写作 CP-09 之后的形态。CP-09 尚未合入时，`NsCell` 是建在旧内核上的门面：`core.read()`、`core.write()` 取全局锁后定位到该 ns；`copy_ids(sub)` 从 `present_keys` 与新增的 `tomb_keys: BTreeSet<KeyId>` 取同一前缀的键，返回不透明的 `SubIds`（CP-09 后为槽下标），`copy_recs` 据此编出 `ObjRec`。CP-09 只换门面内部，`persist2/` 不改。

```rust
// crates/kvs3-kvcat/src/persist2/io.rs（新）：一个 ns 的全部元数据 I/O，AV-04、AV-07、AV-12 共用
pub struct NsIo { env: Env, store: Arc<dyn ObjectStore>, meta: String, paths: NsPaths }
pub struct FrozenSeg { pub wal_id: u64, pub key: String, pub bytes: Bytes, pub nonce: u64, pub crc: u32, pub last_seq: u64 }
pub enum Append { Durable, Occupied(Segment), Unconfirmed }

async fn wal_loop(cell: Arc<NsCell>, io: Arc<NsIo>) -> Result<(), Fenced> {
    loop {
        cell.flush_wanted.wait(Duration::from_secs(1)).await;               // 1 s、缓冲 ≥4 MiB、或 flush_now，先到先触发
        let Some(raw) = cell.core.write().unwrap().journal.take() else { continue };
        let hdr = cell.wal_head();                                           // writer_epoch、wal_id、nonce、prev_crc，只由本任务推进
        let seg = io.env.cpu(move || FrozenSeg::encode(raw, hdr)).await;     // 此后任何重试都发送相同字节
        loop {
            match io.append(&seg).await {                                    // 同一时刻只有一段在途
                Append::Durable => break,
                Append::Occupied(_) => return Err(Fenced),                   // 该 ns 停写；AV-04 起整个进程以退出码 3 结束
                Append::Unconfirmed => tokio::time::sleep(Duration::from_millis(200)).await,   // 租约挂起，原样重发
            }
        }
        cell.wal_advance(&seg);                                              // wal_id+1、prev_crc；watch 推进 durable_seq
    }
}
```

   `append` 对 `put_if_absent`（AV-02）各结果的处理如下。本项交付的版本没有租约检查，从不返回 `Unconfirmed`；AV-04 只在同一函数内补上发出前与成功后的两次检查，不另写一份。

   | 结果 | 处理 |
   |---|---|
   | `Written` | `Durable` |
   | `Conflict` | 读回该对象：`nonce` 与 crc 都是自己的 → 先前超时的写已生效，按 `Durable` 处理；否则 `Occupied` |
   | 超时、409、5xx、连接错误 | 0.1→2 s 退避，以相同 `wal_id`、相同字节重试；不得跳号 |
   | 403 | 同上，且 readyz 置 `persist_stalled` |

   `fencing_mode=degraded` 时拒绝 `state_format=v2`（ADR-12），停在 shadow 并告警。

   一次取走的缓冲超过 16 MiB 时按批边界切成多段依次写。未落盘缓冲超过 64 MiB 时发布回 503；`persist_lag_ms` 反映积压。负载（推导）：16–20 MiB 行满写时每秒约 60 行，写入、墓碑、意图、清除合计约 18 KB/s；访问热度每键 60 s 内至多记一次、每次 40 B，16–20 MiB 行满速读约 25 KB/s，1.75 MiB 行约 6,300 键/s 即 250 KB/s，后一情形由下一条的“存活字节”项把一轮 checkpoint 缩到约 1,000 s，写入约 0.9 MB/s。
3. **checkpoint**。256 片轮转，间隔 `ckpt_round_s/256 × min(1, 4096/存活段数, 256 MiB/存活字节)`，默认 16 s；后两项加速时以 1 s 为下限：

```rust
async fn checkpoint_shard(cell: &NsCell, io: &NsIo, shard: u8) -> Result<ShardEntry, PersistErr> {
    let base = cell.core.read().unwrap().seq;                               // 此前的变更都已反映在随后的复制中；base 等于本片现有的 s 则直接返回
    let mut recs = Vec::new();
    for sub in ((shard as u16) << 4)..((shard as u16 + 1) << 4) {
        let ids = cell.copy_ids(sub);
        for chunk in ids.chunks(512) { cell.copy_recs(sub, chunk, &mut recs); io.env.yield_now().await; }
    }
    let need = cell.core.read().unwrap().seq;                               // 收集结束时的 seq：不低于任何 mod_seq，也覆盖期间被清除、因而不在副本里的键
    let body = io.env.cpu(move || encode_ckpt(shard, base, recs)).await;
    io.put_new(&io.paths.ckpt(shard, cell.epoch(), base), &body).await?;     // put_if_absent
    cell.wait_durable(need).await?;                                          // 先日志后清单
    Ok(ShardEntry { e: cell.epoch(), s: base, n, l, c })
}
```

   键名含 `writer_epoch` 与 `base`，所以分片得到 `Conflict` 只可能是自己先前超时的写已生效：取新的 `base` 重做本片；seq 未变时内容必然相同，直接采用。
   `wait_durable(need)` 不可省：副本可能反映了 seq 大于 `base` 的变更，若清单先引用它而对应 WAL 丢失，恢复后新时间线会重用这些 seq，新记录将因 `seq ≤ mod_seq` 被跳过。10M 对象时每片约 39,000 条、5.0 MB，压缩后约 3.5 MB；一轮 4,096 s，平均 ≤0.31 MB/s（推导）。
4. **MANIFEST**。只由持有该 ns 的提交任务串行更新：读改写内存副本 → `put_if_match` → 成功后替换；`generation` 每次加一，保证内容不同（AV-02 的使用规则）。`Conflict` 时读回：`writer_epoch` 与 `generation` 等于本次要写的值 → 先前超时的写已生效；`writer_epoch` 更大 → `Fenced`；其余视为损坏并告警。`Missing`（被外部删除）时以 `put_if_absent` 重建当前内容并告警；首次创建同样用它。新增字段见 X-3。新 ns 在注册应答前完成创建，256 片 `n=0`；创建前先 LIST `v2/manifest/`：有副本说明 MANIFEST 是被误删的，按 CP-11 第 5 条恢复，不当作新 ns。再 LIST `v2/wal/`：为空时 `wal_floor=1`，有残段则取最大 id＋1，因为同名 ns 清除之后，迟到的旧写会留下残段，首段若撞上它，会被误判为失去写者身份。每小时把当前内容以只创建方式写入 `manifest/{generation:016x}.json`，保留 4 份。
5. **`wal_floor`** ＝ 含有 `min(各片 s)+1` 的最小 `wal_id`，只增不减。
6. **清理**（每 10 分钟）：保留集合＝当前 MANIFEST 与 4 份副本各自引用的分片，以及 `wal_id ≥ min(各自 wal_floor)` 的段。不在集合内、且被取代已满 1,800 s 的对象才删除（取代时刻记在内存，重启后从启动时刻重新计），按 `boot_ms` 计时，经 `deletable_meta_key`；这个下限防止僵尸写者的迟到写落在已清空的位置上而显得成功（ADR-12）。因此元数据占用约 5 轮 checkpoint（10M 时约 5 GB）与 ≥4 小时 WAL。每日 LIST 一次 `v2/`，清掉崩溃留下的无主分片。
7. **writer_epoch**：`lease=off` 时启动即以 CAS 把 MANIFEST 的 `writer_epoch` 加一；AV-03 之后取自 `LEASE`。`nonce` 每次进程启动随机。
8. **等待落盘**：`wait_durable(seq)` 供删除（CP-12）、checkpoint 与快照放出（CP-04 第 3 条，由本项接入 `build_fuzzy`）使用，只等每秒一次的常规冲刷，不催促：否则稳态淘汰时每批删除要多写意图、清除两个小对象，600 键/s、每批 200 键时由每秒 1 个增到 7 个（推导）。停机、冻结（CP-13）与影子比对用 `flush_now(seq)` 立即冲刷，典型 ≤20 ms（一次小对象 PUT，【待实测，GN-04】）。发布先应答后落盘。
9. **分片摘要**：`digest[key[0]] ^= H(旧) ^ H(新)`，`H＝xxh3_64(key‖parent‖pos‖len‖xxh3‖t_store_s‖state‖class‖durability)`。只取 v1 与 v2 都能表达、且任何变化都会产生记录的字段，否则 CP-11 的影子比对与晋升判定永远不等：`gen` 不在 v1 JSON 里；Deleting 在 v1 中写成 Tomb，按 Tomb 计；访问时间与墓碑时刻会被访问上报和旧执行器的退避改动而不产生记录，不计入；Ghost 不计。每次变更两次散列，约 30 ns。取走 WAL 缓冲的同一临界区内复制 256 个摘要，即得到 `last_seq` 处的一致摘要，供 CP-11 比对。
10. **影子模式**：`state_format=shadow` 时 v1 全量与 JSON WAL 照写且仍是权威，v2 同步写出，MANIFEST `role="shadow"`；写 v2 失败只计数，不影响服务。
11. **运行环境**（G-6）。`env.rs` 按 EN-20 给出的定义建立 `EnvOps`、`Env`、`Map`、`Set`；新代码只用 `now()`、`boot_ms()`、`rand_u64()`、`spawn()`、`cpu()`、`yield_now()`。`runtime.rs` 收纳 `main.rs` 的后台循环（`runtime::run(state, env)`），`main` 只剩参数解析与监听；AV-06 的监督器挂在同一入口。`run_cpu` 的生产实现在 AV-06 合入后用它的 `contain` 包住闭包，否则可恢复的 panic 会被 panic 钩子当成无人接管而中止进程。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/persist2/{codec,journal,io,wal,ckpt,manifest,gc}.rs`（新） | 见设计 | 新增 |
| `crates/kvs3-kvcat/src/{env,runtime}.rs`（新） | `EnvOps`、`Env`、`Map`、`Set`、`run` | 设计 11 |
| `crates/kvs3-kvcat/src/state.rs` | `Commit::finish`、`digest` | 写 Journal 与摘要 |
| `crates/kvs3-kvcat/src/snapcache.rs` | `build_fuzzy` | v2 下等待落盘后才放出 |
| `crates/kvs3-kvcat/src/main.rs`、`boot.rs` | 后台循环 | 移入 `runtime::run`；持久化按 `state_format` 选择 |
| `crates/kvs3-common/src/key.rs` | `deletable_meta_key` | 允许 `v2/*` |
| `crates/kvs3-kvcat/Cargo.toml` | 依赖 | `crc32fast.workspace = true` |
| `tests/golden/v2/`（新） | WAL、checkpoint、MANIFEST 样本 | GP-07 |

**配置、指标、日志**

`[features] state_format="v1"`（取值 v1、shadow、v2）、`ckpt_round_s=4096`（60–86,400，X-8；GN-07 用较小值加速轮转）。指标 `wal_flush_seconds{ns}`、`wal_unflushed_records{ns}`、`persist_total{kind="wal"|"ckpt"|"manifest"}`、`state_bytes{ns,kind="ckpt"|"wal"}`。事件 `ckpt_shard{ns,shard,n,bytes,ms}`、`manifest_commit{ns,generation,wal_floor}`、`fenced{ns,wal_id}`。

**兼容、开关与回滚**

HEAD 只枚举以 `/state-latest.zst` 结尾且中间不含 `/` 的键（`crates/kvs3-kvcat/src/snapshot.rs:948-949`），看不到 `v2/`。`shadow` 可随时退回 `v1`；再次进入 shadow 时以内存状态重写全部分片，不复用旧影子。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CP-10-T1 | unit、fuzz | 各记录往返；截断、位翻转、未知 `features`、未知记录类型 | 往返相等；损坏全部报错而非忽略 |
| CP-10-T2 | contract | PUT 已生效但应答超时 | 重试得 `Conflict`，读回为自己的写，不跳号、不重复 |
| CP-10-T3 | contract | 另一写者抢占下一 `wal_id` | 本进程 ≤1 s 停写该 ns，不再更新 MANIFEST |
| CP-10-T4 | contract | 在每个 S3 写点注入 kill -9，随机 1,000 次；用测试内的顺序读取器恢复（之后作 CP-11 并行装载的参照实现） | 恢复状态等于真实历史的某个前缀，且该前缀不短于崩溃时的 `durable_seq` |
| CP-10-T5 | unit | 去掉 `wait_durable(need)` 的变异体跑 T4 | 必须失败 |
| CP-10-T6 | contract | 逐字节篡改分片 | 加载拒绝该片 |
| CP-10-T7 | perf（CP-11 后并入 GN-04） | 进程内构造 10M 键，600 次/s，`ckpt_round_s=256`（1 s/片） | KPI-22 达标；变更到落盘 p99 ≤1.2 s；写入 ≤4 MB/s |
| CP-10-T8 | contract | MANIFEST 不存在时注册该 ns：（a）`v2/wal/` 留有旧段；（b）`manifest/` 副本与分片都在 | （a）从最大 id＋1 起号，不触发 `fenced`；（b）恢复原目录（CP-11 合入后判定） |

**验收标准**：合入条件为 T1–T8。KPI-20 的 10M 档与 `shadow` 连续 3 晚摘要差异 0 要用到 CP-11 的加载器与比对器，在 CP-11 合入后判定。

**任务拆分**：1. `env.rs`、`runtime.rs` 与循环迁移（0.5 天）；2. 编解码（0.75 天）；3. 黄金样本与 fuzz（0.5 天）；4. Journal 与 WAL 循环（0.75 天）；5. `append` 的应答处理与 `wait_durable`（0.5 天）；6. checkpoint（1 天）；7. MANIFEST 与 `wal_floor`（0.75 天）；8. 旧文件清理（0.5 天）；9. 影子模式接线（0.5 天）；10. 故障注入（0.75 天）；11. 压测（0.5 天）。

**风险**

每 ns 每秒一个 WAL 对象，一天 86,400 个 PUT；RustFS 对小对象的开销【待实测，EN-13】，偏高时可把间隔放宽到 2 s，RPO 随之变为 2 s。元数据桶必须与数据桶同等冗余，且不得为 lockless（ADR-12 自检）。

### CP-11 v2 恢复、时间线、影子比对与迁移导出

**目标与关联问题**

RC-28、RC-81、RC-85、RC-91。10M 对象 ≤10 s 可服务，RSS 峰值 ≤常驻 1.2 倍（KPI-21）；损坏只影响所在 ns 并让引擎可见；从 v1 单向可证明地切到 v2，并能导出回去。

**现状**

逐 ns 串行 GET、解压、解析（`crates/kvs3-kvcat/src/snapshot.rs:1067-1128`）；重放把 `t_store`、墓碑时刻、`t_access` 全置为当前时间（`crates/kvs3-kvcat/src/snapshot.rs:212`、`crates/kvs3-kvcat/src/snapshot.rs:215`、`crates/kvs3-kvcat/src/state.rs:787`）；新布局为空时枚举旧布局且不辨归属（`crates/kvs3-kvcat/src/snapshot.rs:960-988`），多模型共用旧元数据桶时互相载入。

**设计**

1. **恢复流程**（每 ns 一个任务，全进程共享 16 路 GET 与 8 个解码线程）：

```text
0 发现 ns：LIST prefix=kvcat-meta/{bucket}/ & delimiter=/ 得到 ns 前缀 → 每个 ns GET v2/MANIFEST，并以 HEAD 请求查 state-latest.zst 是否存在
A MANIFEST → 校验 format、min_reader、features、bucket、ns
B 分片：16 路并行 GET；每片：crc → 解码 → 叠加本片 WAL → 直接写入本片专属的 slab 块与 16 个索引子表 → 立即释放缓冲
C WAL：从 wal_floor 起 64 路预取，按 id 次序校验链；记录按 key[0] 分桶，RESET 等全局记录作为屏障广播给每一片
  （B 等待 C 完成后才叠加；两者并行读取）
D 解析父键 → children → 挂时间轮；重建 ChangeLog
E seq = max(末条记录, 全部 mod_seq)；gen_next = max(gen) wrapping_add 1；提交新时间线；gate=Ready；后台建首份快照
```

```rust
/// 全仓唯一的重放实现：围栏（AV-04）、备机跟读（AV-07）、按代恢复（AV-12）只调用下面四个入口。
pub struct Loaded { pub manifest: Manifest, pub etag: String, pub last_seq: u64, pub next_wal: u64, pub prev_crc: u32 }
pub async fn load_ns(io: &NsIo, cell: &NsCell) -> Result<Loaded, Halt>;          // 读 MANIFEST，再 recover
impl NsCell {
    /// 返回下一个 wal_id。瞬时错误在内部无限退避；只有取消与“未知必须理解特性”才返回 Err；日志损坏记入加载态。
    pub async fn recover(&self, man: &Manifest, io: &NsIo) -> Result<u64, Halt>;
    pub fn apply_segment(&self, seg: &Segment) -> Result<(), Halt>;               // 校验 wal_id 与 prev_crc，逐条 apply
    pub fn apply(&self, rec: &Record);                                             // 幂等；装载期的按片重放走同一套规则
    /// 写进 FENCE 与 history 的分叉点。正常恢复时等于末条记录的 seq；截断后为最后完好的 seq（小于 last_seq），有分片置空时为 0
    pub fn fork_seq(&self) -> u64;
}
// 内部
enum WalEnd { Clean { next_id: u64 }, Damaged { last_good: u64, max_seen: u64, reason: &'static str } }
async fn read_wal(io: &NsIo, floor: u64) -> Result<(ShardLogs, Vec<GlobalRec>, WalEnd), Halt>;
struct ShardPart { chunks: Vec<(u32 /*块号*/, Vec<Slot>)>, tables: [HashTable<u32>; 16], max_mod_seq: u64, max_gen: u32 }
async fn load_shard(io: &NsIo, e: &ShardEntry, log: ShardLog, globals: &[GlobalRec]) -> Result<ShardPart, ShardErr>;
```

   第 0 步只取规范 `NsId` 的前缀，`_probe/`、`v1-frozen/` 与直接位于该前缀下的 `LEASE`、`RULES` 一律忽略。这一步不能沿用 HEAD 的做法：后者的枚举与外部分区扫描会翻遍前缀下的全部键（`crates/kvs3-kvcat/src/snapshot.rs:930-959`、`crates/kvs3-kvcat/src/snapshot.rs:1007-1047`），而 v2 下每个活跃 ns 留存约 1.8 万个 WAL 段（≥4 小时、每秒至多一段），64 个 ns 就是约 1,150 页，仅列举就要分钟级。两处都改用 `delimiter`。
   AV-12 的“重放到某一时刻”是 `recover` 的同一实现加一个 `at_ms` 截止参数；所选清单须在该时刻之前提交，否则分片里已有其后的变更。重放规则：`rec.seq ≤ obj.mod_seq` 跳过；时间取 `min(at_ms, now)`；PURGE 按 `status` 分流，0–2 移除条目，3 退回 Tomb，4 退回 Tomb 并置“不可复活”；DEL_INTENT 置 Deleting 并标记“结果未知”（前一进程可能已发出请求），恢复后由 CP-12 重发删除；TOMB 遇到目录中没有的键时，原因为孤儿则建条目，否则忽略；DEL_INTENT、PURGE 遇到没有的键一律忽略；RESET 按 CP-09 第 6 条处理，并把 ChangeLog 的 `floor` 提到该 seq；HEAT 只在更大时更新访问时间；FENCE 向 `history` 追加 `{新 writer_epoch, fork_seq}`，已有则跳过。
2. **并行写入不需要锁**：每片预先分得独占的 slab 块号，槽下标在片内即可确定；工作线程返回 `(slab 块, 16 个子表)`，主线程只做 256 次移动。块按 65,536 槽预留容量，未触及的页不占常驻内存。不足 100 万对象时走单线程顺序插入。
3. **父键暂存**：解析父键要等全部分片就位，而把 36 B 父键留在内存要多占 0.36 GB，会突破 1.2 倍上限。载入时把父键的组号与前 12 字节写进槽内此刻空闲的 `parent、prev、next、所在链表号` 四个 u32，并置 flags bit3；载入完成后按前缀查索引（子表号与表内哈希只用到前 12 字节）。96 位前缀在 10M 键下的碰撞概率约 6×10⁻¹⁶（推导）。查不到的父键属于已被清除的父对象，数量少：重读其子对象所在分片取完整父键并建 Ghost。
   父键解析要并行又不用 `unsafe`，做法是两遍：第一遍全部分片只读，各线程查出本片各条目的父槽号，写入自己的数组（4 B/条，共 40 MB）；第二遍按父槽所在分片分组，每个线程独占一片，写 `parent` 并累加 `children`。
4. **预算**（10M，推导，括号内为依据）：读 0.9 GB ≥1 GB/s 约 1 s；槽与索引写入 160 ns/条、8 线程约 0.2 s（单线程速率实测，Node 仿真）；父键解析 640 ns/条约 0.8 s（同上）；WAL ≤4,096 段、≤256 MiB，读约 0.4 s；重放在满写时约 50 万条 0.5 s，满速读小行时热度条目至多约 600 万、再加约 0.6 s；其余 <0.5 s。合计约 4 s，目标 10 s。瞬时内存为在途分片 16×(3.5＋5.0) MB ＝0.14 GB，占常驻 1.1 GB 的 12%；WAL 记录至多 256 MB，但它在装载开始时最大，那时 slab 还是空的，随分片逐个装入而释放，不叠加在峰值上。
5. **损坏与错误**：

   | 现象 | 处理 |
   |---|---|
   | GET 超时、5xx、连接错误、403 | 退避重试，ns 保持 Loading；永不据此截断 |
   | id n 为 404 且其后 64 个 id 都是 404 | 日志正常结束（写者一次只有一段在途，不会跳号） |
   | n 为 404 而其后存在；段的 crc、链或头不符 | 截断在 n−1 |
   | 分片损坏 | 从保留的 4 代清单找同片旧副本，自该代 `wal_floor` 起只对此片重放；仍不行则此片置空，由对账收编 |
   | MANIFEST 损坏，或缺失而 `manifest/` 副本仍在 | 用最近一份 `manifest/{generation}` |
   | 未知 `features` 或 `min_reader` 过高 | 该 ns 置 Failed 并写明缺少的特性；不回退读 v1 |

   截断后：新时间线；`fork_seq`＝最后完好的 seq，有分片置空时为 0；日志清空并令 `floor=seq`，全体引擎重载。只让本地 seq 大于 `fork_seq` 的引擎重载是不够的：晚于截断点写出的分片已含更大的 seq，对应的日志却已丢失，本地 seq 较小的引擎若从残存的日志续接，就会一直缺少这些变更。ReadOnly 期间以 8 路并行重写 256 片，`wal_id` 从现存最大 id＋1 继续，一次 MANIFEST 提交同时更新全部分片与 `wal_floor`；随后 Ready。损坏段保留 7 天。`truncated` 标记的含义与 CP-02 相同。
6. **时间线**。`timeline` 取 `writer_epoch`；每次接管向 `history` 追加 `{t,f}`（X-3），f 为恢复到的最后 seq。AV-04 合入前，尾部重放完成后以一次 CAS 把 `timeline`、`fork_seq`、`history` 写入 MANIFEST，然后才对外服务；这段过渡期没有围栏，旧进程在途的 WAL PUT 可能在新进程判定末尾之后才落下，使首段得到 `Conflict` 而停写该 ns，所以此时 `state_format=v2` 只用于测试，上线到 shadow 为止；合入后 FENCE 落盘即生效，`history` 先在内存追加、随下一次 checkpoint 写入，其间再次接管时由重放 FENCE 得到同一条历史。增量判定：

```rust
fn check_since(&self, since: u64, tl: Option<u64>) -> Result<(), Gone> {
    if let Some(t) = tl.filter(|&t| t != 0 && t != self.timeline) {
        // t 之后的每次分叉都必须发生在 since 之后，本地历史才是当前时间线的前缀
        if since > safe_seq(&self.history, t) { return Err(Gone::TimelineChanged); }
    }
    if since > self.seq || since < self.log.floor { return Err(Gone::TooFarBehind); }
    Ok(())
}
```

   `safe_seq` 返回该引擎的时间线之后各次切换中 f 的最小值，时间线早于 `history` 最老一项时返回 0（整体重载）。只比较最近一次 `fork_seq` 是不够的：引擎若错过中间一次分叉，其 `since` 可能小于最新 `fork_seq` 却含有已被放弃的历史。该函数由本项放入 `persist2/fence.rs`，AV-04 直接使用；心跳与注册应答的 `fork_seq` 即它的返回值。ChangeLog 由 WAL 尾部重建（最近 131,072 条），因此正常切换后引擎不需要重载快照。
7. **影子比对**，每小时及停机前各一次：在一次写锁内取走 WAL 缓冲并复制 256 个摘要（得到 seq=X 的基准）；等待 X 落盘；以同一时刻的 MANIFEST 为准，从它引用的分片与 WAL 独立重放到 X（其后提交的分片可能已含 X 之后的变更，不能用），逐片计算摘要并比较。v1 一侧在 `copy_exact` 的最后一次持锁中同样复制摘要，用写出的对象重算比较。不一致时计 `shadow_mismatch_shards`，对首个不一致的分片逐键求差并记录 ≤20 个 `key16`。比对按片串行，额外内存 ≤ WAL 尾部＋一片。retire 的后台改写未完成时跳过本轮：摘要按已改写的状态增量维护，此时两侧进度不同而不可比。
8. **格式切换**：

   | `state_format` | MANIFEST | 启动动作 |
   |---|---|---|
   | v1 | 无，或 `role=shadow` | 只读写 v1 |
   | v1、shadow | `role=primary` | 该 ns 置 Failed：提示先执行 `export-v1`，防止用过期 v1 覆盖 |
   | shadow | 无，或 `role=shadow` | 加载 v1，按内存状态重写全部分片，然后双写 |
   | v2 | `role=primary` | 加载 v2 |
   | v2 | `role=shadow` | 两侧都加载；换号段之前的 seq 相同且 256 个摘要全等 → CAS 为 primary → 冻结 v1；否则继续影子模式并告警 `promote_refused` |
   | v2 | 无 | 有 v1：先按 shadow 运行；没有：新 ns 直接 primary |

   晋升要求上一次是正常停机（两侧都落到同一 seq）。冻结＝把 `state-latest.zst` 复制到 `kvcat-meta/{bucket}/v1-frozen/{ns16}/`，用 HEAD 请求核对长度后删除原件与 v1 WAL，14 天后清除。晋升之后、冻结完成之前崩溃时，下次启动见到 `role=primary` 而原位仍有 v1，先续做冻结再开放写入，否则旧二进制会读到过期状态。该位置含多级路径，HEAD 的两种枚举都会忽略它（`crates/kvs3-kvcat/src/snapshot.rs:949`、`crates/kvs3-kvcat/src/snapshot.rs:1033`）。
9. **旧布局归属**：仅当本桶分区既无 v1 也无 v2 时考虑 `kvcat-meta/{ns}/`。每个旧 ns 取至多 8 个 Present 键，对本数据桶发 HEAD 请求：命中 ≥1 才导入；全部 404 则跳过并写入报告 `legacy_ns_unowned`，不自动收编。
10. **`kvcat export-v1 --ns <ns>|--all [--target r5.1|head]`**：要求 `LEASE` 已释放；`--force` 可跳过，但须同时给出与配置一致的 `--confirm-bucket <桶名>`。加载 v2，写出 HEAD 全部必填字段（`hits=0`、三张空表、`snapshot=null`、新 `state_id`），`target=head` 且压缩体 >64 MiB 时拒绝；成功后把 MANIFEST 置回 `role=shadow`，使 v1 重新成为唯一权威。它与 `kvcat verify-shadow --ns <ns>|--all`（离线执行第 7 条的比对）都不读标准输入，每个 ns 向 stdout 输出一行 JSON，退出码按 `delivery` 分册 1.3 节：

   | 码 | 情形 |
   |---:|---|
   | 0 | 全部 ns 导出成功；影子与权威的摘要全等 |
   | 70 | 导出后读回自检不符；影子有差异（JSON 列出分片号） |
   | 75 | 存储不可达；`LEASE` 未释放 |
   | 78 | 参数或配置有误；`--confirm-bucket` 不符；超出目标版本的读取上限；MANIFEST 含未知特性 |

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/persist2/recover.rs`（新） | `load_ns`、`NsCell::{recover, apply_segment, apply}`、`load_shard`、`resolve_parents` | 设计 1–5 |
| `crates/kvs3-kvcat/src/persist2/fence.rs`（新） | `safe_seq` | 设计 6；AV-04 在同一文件补 FENCE |
| `crates/kvs3-kvcat/src/persist2/shadow.rs`、`export.rs`、`migrate.rs`（新） | 比对、导出、切换与旧布局 | 设计 7–10 |
| `crates/kvs3-kvcat/src/state.rs`、`api.rs` | `check_since`、心跳与注册应答 | `timeline`、`fork_seq`、`durable_seq` |
| `crates/kvs3-common/src/s3/{mod,http1,memory}.rs`、`crates/kvs3-mocks3/src/api.rs` | `ListOpts`、`ListResult.common_prefixes` | 与 CP-13 中先合入者加入（定义见 CP-13 第 3 条） |
| `crates/kvs3-kvcat/src/snapshot.rs` | `list_persisted_namespaces_checked`、`foreign_partition_buckets` | 改用 `delimiter` |
| `crates/kvs3-kvcat/src/main.rs` | 子命令 | `export-v1`、`verify-shadow`，非交互 |
| `docs/ops-runbook.md`、`docs/migration-r5.md`（新） | 恢复与切换步骤 | 重写 WAL 恢复一节 |

**配置、指标、日志**：无新键。指标 `shadow_mismatch_shards{ns}`、`ns_load_state{ns}`、`writer_epoch{bucket}`。事件 `ns_recovered{ns,objects,wal_segments,ms,fork_seq}`、`wal_truncated{ns,wal_id,reason}`、`promote_refused`、`legacy_ns_unowned`。

**兼容、开关与回滚**：`state_format` 按桶逐个翻转；v2→v1 一律经 `export-v1`。HEAD 引擎不带 `timeline`，只受 `since` 上下界保护，剩余风险是重启后 1 s 内的历史拼接，后果为最长 600 s 的多余 MISS。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CP-11-T1 | unit（属性） | 随机历史（含五种 PURGE 结果、孤儿墓碑、RESET）→ 写出 → 恢复 | 摘要、父子、轮成员、seq 与内存完全一致；重放两次等于一次 |
| CP-11-T2 | contract | kill -9 前后比对同一批键的 `t_store`、墓碑时刻 | 偏差 ≤1 s。HEAD 重置为重启时刻 |
| CP-11-T3 | contract | 两次重启之间注入 WAL GET 500、LIST 超时、一段损坏、一段缺失；后两者的坏段之后已有分片写出，引擎分别停在坏段之前与之后 | 前两者已落盘变更丢失 0；后两者只截断该 ns，两种引擎都在 2 s 内重载，视图与目录一致 |
| CP-11-T4 | contract | 逐个损坏分片与 MANIFEST | 用旧代恢复；仍缺的片由对账收编 |
| CP-11-T5 | unit | 三次分叉与任意 `since` 的组合 | 与“是否为前缀”的定义逐一相符 |
| CP-11-T6 | contract | 影子期人为改动一片；以及陈旧影子直接切 v2 | 均被发现；不晋升 |
| CP-11-T7 | contract（GP-07、GN-10） | v1→shadow→v2→`export-v1`→R5.1 与 HEAD 加载 | 目录摘要一致 |
| CP-11-T8 | contract | 两个模型共用旧布局元数据桶升级 | 各自只载入自己的 ns，重启后不变 |
| CP-11-T9 | perf（GN-04） | 10M 对象＋4,096 段 WAL；另一组 WAL 为 256 MiB，以热度记录为主 | ≤10 s 可服务，RSS 峰值 ≤1.2 倍 |
| CP-11-T10 | contract | 64 个 ns，元数据桶内各有 1.8 万个 WAL 段 | 发现全部 ns 的 LIST ≤2 页 |

**验收标准**：T1–T10；KPI-21；影子比对连续 3 晚差异 0 才允许在任何环境置 v2。

**任务拆分**：1. WAL 读取与错误分类（0.75 天）；2. 重放（0.5 天）；3. 并行装载（0.75 天）；4. 父键解析与 Ghost（0.5 天）；5. 时间线与 ChangeLog 重建（0.75 天）；6. 影子比对（1 天）；7. 格式切换与冻结（0.5 天）；8. 旧布局归属与 `export-v1`（0.75 天）；9. 规模与故障用例（0.5 天）。

**风险**

恢复代码只在故障时运行，平时缺乏锻炼：影子比对使用同一套 `load_shard` 与 `read_wal`，等于每小时演练一次。`--force` 导出可能与在线写者并发，所以命令先把 `LEASE` 内容写到 stderr，并强制要求 `--confirm-bucket`。

### CP-12 删除状态机、代际复核与持续重试

**目标与关联问题**

RC-30、RC-72、RC-75。意图落盘后才物理删除；重新发布与删除竞态 10⁵ 次健康对象丢失 0；永久搁置 0，“目录有而对象无” 0（KPI-27）。

**现状**

GC 在写锁内弹出到期墓碑（`crates/kvs3-kvcat/src/gc.rs:651`），读锁内解析目标时不看状态（`crates/kvs3-kvcat/src/gc.rs:751-753`），无锁发出删除（`crates/kvs3-kvcat/src/gc.rs:864`，超时 10 s），返回后只对仍是墓碑的键清目录（`crates/kvs3-kvcat/src/gc.rs:924`）。整批超时按失败逐键计数（`crates/kvs3-kvcat/src/gc.rs:983-993`），累计 10 次即移出索引（`crates/kvs3-kvcat/src/state.rs:606-618`），键从此对 claim 恒答 `tombstoned`（`crates/kvs3-kvcat/src/state.rs:1847`），字节仍计入待回收量（`crates/kvs3-kvcat/src/gc.rs:457`）。

**设计**

1. **状态与记录**：

   | 变迁 | 触发 | WAL 记录 |
   |---|---|---|
   | Present → Tomb | LRU、TTL、缺失、损坏、孤儿、管理 | TOMB（retire 为 RESET） |
   | Tomb → Present | 重新发布，或复活（第 3 条） | PUT，`gen` 换新 |
   | Tomb → Deleting | 宽限已过、无有效 claim | DEL_INTENT |
   | Deleting → 移除 | 已删除、本不存在 | PURGE status 0、1 |
   | Deleting → Tomb | 逐键明确拒绝（如 AccessDenied） | PURGE status 3 |
   | Deleting → Present | 仅接管隔离期内的发布（AV-04） | PUT，`gen` 换新 |
   | Tomb → 移除 | 键不合规 | PURGE status 2 |

   宽限内收到访问上报时，墓碑时刻顺延为当前（沿用 HEAD，`crates/kvs3-kvcat/src/state.rs:1929-1941`），以 HEAT 记录落盘。
2. **一轮删除**（每桶独立任务，不再占用 GC 循环）：

```rust
/// 一轮 ≤512 键；`gc_delete_concurrency` 条车道并行。每条车道在上一轮的 DELETE 在途时就为下一轮落意图，≤1 s 的等待因此与删除重叠。
async fn delete_round(st: &KvcatState, cell: &NsCell) -> Result<(), Halt> {
    if !st.deletes_allowed() { return Ok(()); }                               // 接管隔离（AV-04）；此前恒为 true
    let plan = cell.core.write().unwrap().take_due(512, st.env.now());        // Tomb→Deleting，同批一条 DEL_INTENT，batch = 该批 seq
    if plan.keys.is_empty() { return Ok(()); }
    cell.wait_durable(plan.seq).await?;                                       // 意图先落盘，随常规冲刷，≤1 s
    let live = cell.core.read().unwrap().still_deleting(&plan);               // state==Deleting 且 gen 未变
    let out = deleter::delete_checked(st, &plan.bucket, &live.deletable()).await;   // LeasedStore 要求租约至少剩 2 s（AV-03）
    cell.core.write().unwrap().settle(&live, &out, st.env.boot_ms());         // 隔离与退避按 BOOTTIME 计
    Ok(())
}
```

   重发（结算为 Unknown 的，以及恢复出的 Deleting）不写新意图，从 `still_deleting` 一步开始。租约不足时请求没有发出，仍按 Unknown 结算：多等一轮，不会出错。HTTP 客户端遇到失效的池连接会自动重发一次（`crates/kvs3-common/src/s3/http1.rs:303-309`），对删除必须关闭：首发可能仍在服务端执行，重发成功却会让它被当作已有定论。关闭后这种情形记 Unknown，由状态机重发。

   | 结果 | 结算 |
   |---|---|
   | Deleted、Missing | PURGE，键进入隔离表：该记录落盘之前 claim 恒答 `busy`；flags bit1 或 bit2 为 1 的再加 20 s（2×`s3_timeout`）。条目保留 20 s，供第 4 条判断“刚被清除” |
   | Denied | 退回 Tomb（曾有未知结果的记 status 4），按 5→300 s 退避重试，不设次数上限 |
   | Unknown（判定见 CP-01） | 保持 Deleting，置 flags bit1，按 1→30 s 重发；整批未知时逐次减半直至单键，使一个卡住的键不拖累同批 |

   等 PURGE 落盘的理由：若提前放行，键被重写后本进程崩溃，恢复出的状态仍是 Deleting，重发的删除会打掉新对象；AV-04 的安全性论证也依赖这一条。v1、shadow 没有 PURGE 记录，不适用这一条：崩溃后恢复出的是墓碑，至多丢掉一次尚未落盘的发布，不会出现“目录有而对象无”，因为重放到刚清除之键的发布得 `needs_claim`（第 4 条）。再加 20 s 的理由：客户端超时后，服务端仍可能执行那次删除（RustFS 把变更放进独立任务执行，不随连接断开而取消，`rustfs-1.1.0:rustfs/src/app/object/delete.rs:701`、`rustfs-1.1.0:rustfs/src/storage/helper.rs:154`），若立刻允许重写，迟到的删除会打掉新对象。
   隔离、退避与第 4 条的 20 s 一律按 `boot_ms` 计，重启后从启动时刻重新起算：若按墙钟，时钟向前一跳就会让隔离提前结束。墓碑宽限要跨重启，仍按墙钟，跳变的后果只是正在读的实例提前遇到 404。
3. **claim 应答**（X-7）。下表与第 4 条只在 `delete_mode=on` 时生效；`legacy`、`audit` 下物理删除仍由旧执行器发出，它不标记在途的键，Tomb 必须照旧一律答 `tombstoned`，否则正在删除的对象会被复活成 Present。旧执行器删除前也不落意图，所以这两种模式下产生或加载的墓碑一律置“不可复活”（由 TOMB 记录的 flags bit0 带出），切到 `on` 之后仍然有效：

   | 目录状态 | 条件 | 应答 |
   |---|---|---|
   | 任意 | 写闸门任一位非零（AV-05），或命中停写规则（AV-10） | busy |
   | Tomb、Deleting，或接管前 60 s 内有过意图、清除 | 接管隔离期内（AV-04） | busy |
   | 不存在 | 他人持有有效 claim，或键在隔离表 | busy |
   | 不存在 | 其余 | granted |
   | Present | — | exists |
   | Tomb | 原因 LRU 或 TTL，且 flags bit1、bit2 均为 0 | 复活为 Present，`t_store`、`t_access` 取当前，应答 exists |
   | Tomb | 原因缺失、损坏、孤儿 | granted，允许覆盖写 |
   | Tomb | 其余（管理删除、来自 v1、曾有未知结果） | tombstoned |
   | Deleting | — | busy |

   复活安全的依据：v2 中 bit1、bit2 均为 0 的 Tomb，要么从未有意图落盘、也就从未发出删除，要么上一次删除被明确拒绝，两种情况下对象都还在。v1 状态没有这项保证（崩溃前可能已发出删除），所以从 v1 加载的墓碑置 bit2，不复活。
   `take_due` 跳过持有有效 claim 的键，否则会删掉正在覆盖写入的对象。
4. **发布补充规则**，均指发布者没有有效 claim：键 20 s 内刚被清除 → `needs_claim`；键不存在，或墓碑“不可复活”（bit1、bit2 任一为 1，对象可能已不在）→ 接受，但条目带“待复核”标记，由复核队列做一次 HEAD 请求，404 即置墓碑，200 才清除标记。二者共同堵住“对象先写入、后被删除、再发布”的窗口。对 Deleting 键的发布一律拒绝 `deleting`。接管隔离期内（AV-04）例外：本进程还没有发出过删除，claim 表也没有随接管迁移，因此 Deleting 与刚清除的键都照收并转为 Present，同样待复核，隔离期满后再核对，因为旧主在途的删除可能稍后才生效。
   复核有三点不能省：HEAD 请求不早于该键最近一次未知结果之后 20 s，否则迟到的删除会在核对之后才生效；标记随 PUT 记录落盘（v1 JSON 为可选字段，HEAD 忽略），重启后重新入队；带标记的条目被淘汰时，墓碑置“不可复活”，否则它被 claim 复活后化身号改变，在途的核对作废，此后再也没有人核对它。
   以上规则用单键随机模型核对过（写入、淘汰、迟到的发布、删除超时、逐键错误、崩溃，各 15 万轮；实测，Node 仿真）：结束时“目录有而对象无”为 0 轮；把逐键 `ServiceUnavailable` 当作 Denied 时为 2,359 轮，去掉“待复核”标记时为 53 轮，旧执行器配合墓碑复活时为 680 轮。
5. **节奏**：并发 `gc_delete_concurrency`（默认 4）；批大小从 100 起自适应，批时延 <2.5 s 加 50，>5 s 减半，范围 20–`gc_delete_batch_keys`（对 Unknown 的重发可到 1）。目标是批 p99 ≤超时的一半；HEAD 固定 500 键约 8.4 s，紧贴 10 s 超时（引用 RC-30）。按实测上沿 237 键/s（引用 KPI-27），是 16–20 MiB 行写入速率的约 4 倍；落意图若不与删除重叠，每轮多等约 1 s，2.5 s 一批时只剩约 170 键/s，按实测下沿 119 键/s 则只有约 85 键/s，达不到 KPI-27（推导）；1.75 MiB 行约 540 行/s，要靠 CS-10 的整段删除，此前由对象数水位与写闸门兜底（CS-04）。连续 3 批 Unknown 或整批 Denied 时整桶暂停 5→60 s，避免对故障存储施压，也避免权限错误期间反复写意图与清除记录。
6. **告警与人工**：首次失败起 30 分钟未成功计入 `gc_parked_keys`，这些字节从 `tomb_phys` 扣除，不再压低淘汰需求；`POST /v1/admin/gc/retry` 清零全部退避。
7. **以权威格式为准**：`state_format` 为 v1 或 shadow 时，`wait_durable` 的实现是“若该墓碑的 seq 尚未被 v1 WAL 覆盖，则等下一段 v1 WAL”；为 v2 时看 `durable_seq`。墓碑宽限 ≥60 s 而 v1 WAL 周期 30 s，通常已覆盖。Deleting 只在内存，写出时记为 Tomb，HEAD 可读。
8. **审计模式**：`delete_mode=audit` 时旧路径照常删除；新逻辑每轮用只读版 `take_due` 算出“应删集合”，逐键检查旧路径是否也认为到期（同一墓碑、同一宽限）。新逻辑要删而旧路径不认可的计入 `delete_audit_mismatch_total`；旧路径删除而新逻辑反对的（即 RC-72 的竞态）只记事件 `delete_audit_legacy_only`。
9. **孤儿**：对账发现的无效对象以 `Tomb(Orphan)` 进入同一流程，取代整轮后的批量盲删（`crates/kvs3-kvcat/src/reconcile.rs:217`）；HEAD 请求回 404 的条目直接忽略。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/gc.rs` | `gc_tick` 的到期收集与删除段 | 移出；旧实现留作 `legacy` 执行器 |
| `crates/kvs3-kvcat/src/deleter.rs` | `delete_round`、`DeletePacer`、审计 | 新增 |
| `crates/kvs3-common/src/s3/http1.rs` | `S3Store::delete_objects` | 关闭失效连接上的自动重发 |
| `crates/kvs3-kvcat/src/state.rs`（或 `catalog/core.rs`） | `take_due`、`still_deleting`、`settle`、`claim`、`publish`、隔离表、`deletes_allowed` | 见设计 1–4；删除 `GC_RETRY_MAX_FAILURES` |
| `crates/kvs3-kvcat/src/reconcile.rs` | `reconcile_ns` | 设计 9 |
| `crates/kvs3-kvcat/src/api.rs` | `POST /v1/admin/gc/retry` | 新路由 |
| `docs/ops-runbook.md` | “GC backlog”一节 | 删除“重新发布即可恢复”的错误说明 |

**配置、指标、日志**：`[features] delete_mode="legacy"`（legacy→audit→on）。指标 `gc_deletes_total{result}`（`deleted`、`missing`、`denied`、`unknown`、`rejected`）、`gc_parked_keys`、`delete_audit_mismatch_total`、`quarantined_keys{ns}`；`gc_poisoned_total` 保留但恒为 0。事件 `delete_batch{bucket,keys,ms,result}`、`gc_parked{key16,code}`。

**兼容、开关与回滚**：`busy`、`exists`、`tombstoned`、`granted` 都是 HEAD 引擎认识的取值（`crates/kvs3-engine/src/kvcat_client.rs:18-25`）。`on`→`legacy` 时，Deleting 的键按 Tomb 继续处理。R5.3 删除旧执行器。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CP-12-T1 | contract（属性，10⁵ 次） | 可注入延迟的存储；在取墓碑、意图、发送、应答各点插入 claim、覆盖写、发布 | 目录 Present 而对象 404 的键为 0。HEAD 出现误删 |
| CP-12-T2 | contract | DELETE 超时但稍后在服务端生效；其间墙钟向前跳 60 s | 隔离期内 claim 为 busy；之后写入的对象存活 |
| CP-12-T3 | contract | 在意图落盘前后、删除成功而 PURGE 未落盘时各 kill -9；最后一处先对该键发 claim | 该 claim 得 `busy`；恢复后终态相同，无对象泄漏，无误删 |
| CP-12-T4 | contract | DeleteObjects 对一批键回 AccessDenied 25 分钟后恢复 | 期间这些键可经 claim 复活；恢复后 ≤10 分钟全部删除，无需重启。HEAD 永久搁置 |
| CP-12-T5 | unit | 遍历 claim 应答表与变迁表，`delete_mode` 三个取值各一遍；另以 `audit` 运行后改 `on` 重启 | 逐格一致；`legacy`、`audit` 下 Tomb 一律为 `tombstoned`，其间产生的墓碑在 `on` 下也不复活 |
| CP-12-T6 | contract | 审计模式跑 RC-72 竞态 | `delete_audit_mismatch_total`=0，`delete_audit_legacy_only`>0 |
| CP-12-T7 | sim（EN-20） | 10,000 种子，随机崩溃与分区 | 不变量：每个 DELETE 之前都有已落盘且代际相同的意图 |
| CP-12-T8 | contract | DeleteObjects 回 200，对部分键报 `ServiceUnavailable`，其中一半其实已删除 | 这些键保持 Deleting、claim 为 `busy`，重发后全部收敛，“目录有而对象无”为 0。把这类错误当作 Denied 的变异体必须失败 |
| CP-12-T9 | contract | 无 claim 地发布一个对象已不存在的键；在核对之前（a）先淘汰再 claim，（b）kill -9 后重启 | 两种情形最终都是墓碑，不残留 Present |

**验收标准**：合入条件为 T1–T6 与 T8、T9；T7 由 EN-20 判定（它依赖本项，不能反过来作本项的合入条件）；KPI-27；`audit` 连续 3 晚零误判后翻 `on`。

**任务拆分**：1. 状态、记录与变迁（0.75 天）；2. claim 与发布规则（0.5 天）；3. `delete_round`、结算、隔离（0.75 天）；4. 节奏与告警（0.5 天）；5. 落盘口径与旧执行器（0.5 天）；6. 审计模式（0.5 天）；7. 管理接口与指标（0.5 天）；8. 竞态与崩溃用例（1 天）。

**风险**

复活会把正在淘汰的对象拉回，水位持续偏高时可能抵消淘汰：仅对有真实写入请求的键生效，且淘汰每轮按实际用量重新计算需求。存储整体不可删时 Deleting 键一直 busy，热前缀无法重写，但此时写入本身也会失败。

### CP-13 对账分片限速与命名空间生命周期

**目标与关联问题**

RC-36、RC-38。10M 对象一轮对账 ≤1 h、默认 ≤5 页/s、前台 claim p99 劣化 ≤5%；ns 只由注册创建，删除前冻结且 7 天内可恢复；逐键删除错误不再被当作成功。

**现状**

每 3,600 s 对每个 ns 逐页全量 LIST（`crates/kvs3-kvcat/src/main.rs:394`、`crates/kvs3-kvcat/src/reconcile.rs:110`），启动时再对 `kv/`、`seg/` 全桶 LIST 一遍以发现 ns（`crates/kvs3-kvcat/src/reconcile.rs:417`、`crates/kvs3-kvcat/src/reconcile.rs:439`）；收编时 HEAD 请求的并发写死为 8（`crates/kvs3-kvcat/src/reconcile.rs:86`）。ns 回收先删两个元数据键，只看 HTTP 200，随后无条件移除（`crates/kvs3-kvcat/src/gc.rs:325-344`），不清 `wal/`；`last_active_ms=0` 的 ns 永不回收（`crates/kvs3-kvcat/src/gc.rs:305`）。

**设计**

1. **分片对账**。一个 ns 按键的首字节分 256 片，前缀为 `kv/{ns}/{h0h1}/`；不足 25 万对象的 ns 按首个十六进制位分 16 片（前缀 `kv/{ns}/{h0}`），不足 1.6 万的整个作一片，否则 64 个小 ns 光是近乎空白的页就要列约 55 分钟（推导）。全局一个令牌桶（`reconcile_pages_per_s`，默认 5）。10M 对象为 1 万页，约 33 分钟；每轮起始间隔 1 h，未跑完则顺延。游标 `(ns, 片号)` 只在内存，重启后从随机片号开始。

```rust
/// `Reconciler` 持有 env、store、令牌桶 pace，以及收编、复核两个有界队列。
async fn reconcile_shard(&self, cell: &NsCell, bucket: &BucketRef, shard: u8) -> Result<ShardReport, StoreErr> {
    let started = self.env.now(); let mut seen: Set<KeyId> = Set::default();
    let mut page = self.list(bucket, &prefix(cell.ns, shard), None).await?;
    loop {
        self.pace.take(1).await;
        let (known, unknown) = cell.classify(&page.keys);                   // 读锁，≤1,000 次查找，分两批
        seen.extend(known);
        for k in unknown { if started.saturating_sub(k.last_modified_ms) >= 15 * MIN { self.adopt_q.push(k); } }
        let Some(t) = page.next else { break }; page = self.list(bucket, &prefix(cell.ns, shard), Some(t)).await?;
    }
    // 反向检查：整片列举成功后，目录中早于本轮开始 15 分钟、却未列出的 Present 键进入复核队列（由 HEAD 请求裁决）。
    // 只看应在本桶的键：配置了 temp_bucket 时，temp 与 durable 对象分属两桶，不过滤会把另一桶的键全部当作缺失
    for k in cell.present_not_in(bucket, shard, &seen, started - 15 * MIN) { self.verify_q.push(Absent(k)); }
    Ok(..)
}
```

   反向检查是恢复截断之后清除“目录有而对象无”的唯一途径；每片约 39,000 键，`seen` 约 2 MB。任一页失败则整片作废，不做反向检查。
2. **收编**：HEAD 请求并发 8、限速 50 次/s。

   | HEAD 请求结果 | 动作 |
   |---|---|
   | 404 | 忽略（基线版本会在整轮后盲删，`crates/kvs3-kvcat/src/reconcile.rs:172`） |
   | 200，元数据完整且与键一致 | 键不存在、无有效 claim、不在隔离表 → 收编，`t_store`、`t_access` 取 `LastModified` |
   | 200，元数据无效 | `Tomb(Orphan)`，走 CP-12 状态机 |
   | 键不规范 | 只计数 |
   | 其他 | 计数，下一轮再试 |

   temp 桶只收编。对象总数达 `max_objects` 时停止收编。ns 处于截断恢复时，LIST 到的键若在目录中是 Tomb 而 `LastModified` 晚于墓碑时刻，说明丢失的日志里有一次重写，经 HEAD 请求核对后转回 Present；本片完成即把片号记入完成位图，全部分片齐全后清除 `truncated`，恢复物理删除。
3. **LIST 接口**：`ListOpts { prefix, delimiter, token, max_keys }` 与 `ListResult.common_prefixes`，由 CP-11 与本项中先合入者加入；`ListEntry.last_modified` 已由 CP-02 加入。HEAD 的接口不支持 delimiter 且丢弃修改时间（`crates/kvs3-common/src/s3/mod.rs:176-188`、`crates/kvs3-common/src/s3/http1.rs:1478`）；RustFS 支持（`rustfs-1.1.0:rustfs/src/app/bucket_usecase/listing.rs:99-101`）。mocks3 与 `MemoryStore` 同步补齐。
4. **发现无主 ns**：每 24 h 以 `prefix=kv/&delimiter=/` 列出 ns 前缀（一页即够）。规范 `NsId` 而登记表与加载门（CP-02）里都没有的，建为 `Orphan` 状态并按上述流程收编，使旧模型留下的对象能被水位淘汰。加载中或加载失败的 ns 不算无主，否则新建的空目录会覆盖它待修复的状态。`Orphan` 对数据路由等同未注册，注册后转为 Active；`_` 开头的前缀忽略。
5. **生命周期**：

```text
        register                     空、空闲 ≥ ns_reclaim_idle_s、无活跃实例
 (无) ───────────► Active ───────────────────────────────────────► Frozen(at)
                     ▲  ▲                                             │  at + 7 天
                     │  └── register 或 POST /admin/ns/{ns}/restore ──┤
                     └────────── 任一键删除失败：退回，1 h 后重试 ◄── Purging ──► (无)
```

   - 冻结：同一把写锁内复核“仍为空且 60 s 内无心跳”，置 `life=frozen` 并落盘（v2 为 MANIFEST，v1 为状态中的可选字段，HEAD 忽略）；数据路由按未注册处理，`strict_ns=false` 时写路由使它解冻。
   - 清除：持有该 ns 的持久化锁，先置 `life=purging` 并落盘，再 LIST `kvcat-meta/{bucket}/{ns}/` 全部键，经 `deletable_meta_key` 与 `delete_checked` 删除，`MANIFEST` 与 `state-latest.zst` 留到最后一批；全部为 Deleted 或 Missing 才从登记表移除，否则退回 Frozen（MANIFEST 仍在，descriptor 不丢，分片本就为空）。先删 MANIFEST，中途崩溃就会留下无主的 WAL 段。启动时见到 `purging` 直接续删，不加载。
   - 创建时即记录 `last_active_ms`，消除永不回收的 ns。
   - retire 不属于生命周期：它是立即释放空间的操作，宽限（≥60 s）一过即不可恢复。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/reconcile.rs` | `reconcile_ns`→`reconcile_shard`、`reconcile_all`、`discover_namespaces` | 重写 |
| `crates/kvs3-kvcat/src/lifecycle.rs`（新） | `freeze`、`purge`、`restore` | 取代 `reclaim_namespaces` |
| `crates/kvs3-common/src/s3/{mod,http1,memory}.rs`、`crates/kvs3-mocks3/src/api.rs` | `ListOpts`、`common_prefixes`、`last_modified` | 新增 |
| `crates/kvs3-kvcat/src/api.rs` | `POST /v1/admin/ns/{ns}/restore` | 新路由 |
| `crates/kvs3-kvcat/src/main.rs` | 对账循环、启动对账 | 改为单一常驻任务 |

**配置、指标、日志**：`[features] reconcile_pages_per_s=5`（1–1,000，X-8）。指标 `reconcile_pages_total{result}`、`reconcile_seconds`（整 ns 一轮）、`orphans`、`namespaces_reclaimed_total`（仅在真正清除后递增）。事件 `reconcile_round{ns,pages,adopted,orphaned,missing,ms}`、`ns_frozen`、`ns_purged`、`ns_restored`。

**兼容、开关与回滚**：无开关；把 `reconcile_pages_per_s` 设为 1 即近似停用。清空元数据桶后的快速重建不走这里，由 AV-12 的 `kvcat rebuild` 全速执行。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CP-13-T1 | contract | LIST 可见而 HEAD 请求回 404 的键，扫描中途重写 | 重写后的对象存活率 100%。基线版本误删 |
| CP-13-T2 | contract | 目录中有 100 个对象已被外部删除；另一 ns 处于 `truncated`，其中 100 个墓碑键的对象在墓碑之后被重写过 | 一轮后前者全部置墓碑，后者全部转回 Present，其余不变 |
| CP-13-T3 | contract | 元数据删除对一个键回 AccessDenied | ns 退回 Frozen，计数不增；修复权限后清除，前缀为空，重启不复活 |
| CP-13-T4 | contract | 冻结后第 6 天注册；第 8 天查询 | 前者恢复且 descriptor 不变；后者已清除 |
| CP-13-T5 | contract | 冻结判定与并发注册、发布交错 1,000 次 | 无丢失的发布 |
| CP-13-T6 | perf（GN-04） | 10M 对象一轮，同时施加前台负载 | ≤1 h；claim p99 劣化 ≤5%；GET p99 劣化 <5%【待实测】 |
| CP-13-T7 | contract | 清除到一半 kill -9 并重启，随后同名 ns 注册并发布 | 续删至前缀为空；注册与发布正常，不触发 `fenced` |
| CP-13-T8 | contract | 配置 `temp_bucket`，两桶各 1,000 个健康对象，另有一个加载失败的 ns；对账一轮 | 复核请求 0，墓碑 0；加载失败的 ns 不被当作无主，其状态对象不变 |

**验收标准**：T1–T8；KPI-27 的“目录有而对象无”由 T2 与双向审计（EN-29）判定。

**任务拆分**：1. LIST 接口与 mocks3（0.75 天）；2. 分片对账与收编（0.75 天）；3. 反向检查与无主 ns（0.5 天）；4. 生命周期与接口（1 天）；5. 用例与压测（0.5 天）。

**风险**：带前缀的 LIST 在千万级桶上的单页时延未知【待实测，EN-13】；若每页 >200 ms，5 页/s 需要并发 1–2，仍不超过全局限速。反向检查依赖 LIST 的写后可见性，所以留 15 分钟余量，且只产生复核而不直接改目录。

### CS-03 损坏裁决读正文、按键冷却与上报方隔离

**目标与关联问题**

RC-71。正文翻转 1 字节的对象被上报后 ≤60 s 摘除且可重写；单个密钥错配的实例持续上报时，健康对象墓碑为 0，该实例被隔离并告警。

**现状**

复核先发 HEAD 请求，长度与头部 `xxh3` 都与目录一致即驳回（`crates/kvs3-kvcat/src/gc.rs:154`）；而引擎恰在头部自洽、正文不符时上报（`crates/kvs3-common/src/s3/http1.rs:985`、`crates/kvs3-engine/src/get.rs:659-667`），两边判据互补，真实损坏永远不被确认。MAC 不符也按 corrupt 上报。5xx、416 等逐键确定性失败没有冷却（`crates/kvs3-engine/src/get.rs:713-717`）。

**设计**

1. **分类**。引擎上报的 `reason`（`404`、`len`、`ns`、`key`、`xxh3`、`mac`）决定裁决方法（新 `verify.rs`，从 `gc.rs` 拆出）：

   | reason | 取证 | 确认条件 | 其余 |
   |---|---|---|---|
   | `404` | HEAD 请求；404 时再对桶做一次 `LIST max-keys=1`（每轮至多一次） | 键 404 且桶可列举 | 200 驳回；桶不可列举则不裁决并告警（kvcat 自身的配置或权限问题） |
   | `len`、`ns`、`key` | HEAD 请求 | 头部与目录或对象键不符 | 驳回 |
   | `xxh3` | GET 正文并重算 | 正文摘要 ≠ 头部 `kv-xxh3`，或长度不符 | 驳回（上报方读坏） |
   | `mac` | 不取证 | 永不确认 | 计为驳回 |
   | 5xx、超时 | — | 不裁决，重试至多 5 次 | 放弃并计数 |

   确认后以 `Tomb(Absent)` 或 `Tomb(Corrupt)` 摘除；按 CP-12 的应答表，下一次 claim 即得 `granted`，覆盖写不必等宽限。
2. **限速**：正文复核并发 2、全局 200 MB/s（20 MiB 行约 10 个/s）；复核队列按 `(ns, key)` 去重，上限沿用 `verify_max_queue`。逐项完成即应用，不再等整批（`crates/kvs3-kvcat/src/gc.rs:199-227`）。
3. **代际复核**：入队时记录 `gen`，应用时在写锁内比对；不等则丢弃结论。按内容比对对内容寻址键无效，必须比化身号。同代而已是 Tomb 的，把墓碑原因改为裁决结果并写一条 TOMB 记录，使已知缺失或损坏的对象不会被 claim 复活。
4. **上报方隔离**：每实例保留最近 64 次裁决；样本 ≥20 且驳回 >50% → 隔离 10 分钟，期间忽略其 absent 与 corrupt 上报（access 照收）；到期后清零重新评估。

```rust
struct Reporter { ring: u64 /* 1=驳回 */, n: u8, until_ms: u64 }
fn on_verdict(&mut self, rejected: bool, now: u64) -> bool {
    self.ring = self.ring << 1 | rejected as u64; self.n = (self.n + 1).min(64);
    let bad = (self.ring & mask(self.n)).count_ones();
    if self.n >= 20 && bad * 2 > self.n as u32 { self.until_ms = now + 600_000; self.n = 0; self.ring = 0; return true; }
    false
}
```

5. **引擎侧冷却**：`CooldownEntry` 增加 `fails`，时长 60→120→240→480→600 s；用于对象级重试（DP-05）用尽后的 5xx、416 与 `mac`。成功读取或收到该键更新的 add 时清除（后者已有，`crates/kvs3-engine/src/presence.rs:233`）。`mac` 失败只冷却本地，不再放入 `absent`，也不影响其他实例。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/verify.rs`（新） | `verify_one`、`verify_loop`、`Reporter` | 由 `crates/kvs3-kvcat/src/gc.rs:115-282` 迁出并改写 |
| `crates/kvs3-kvcat/src/state.rs` | `PendingVerify`、`report` | 携带 `gen` 与分类；隔离检查 |
| `crates/kvs3-engine/src/presence.rs` | `CooldownEntry`、`mark_cooldown_key` | 指数冷却 |
| `crates/kvs3-engine/src/get.rs` | 失败分支 | `mac` 单独处理；5xx、416 冷却 |

**配置、指标、日志**：无新键。指标 `verify_total{kind,verdict}`、`reporters_isolated`；既有 `verify_confirmed_total` 等保留。事件 `verify_verdict{ns,key16,kind,verdict}`、`reporter_isolated{instance_id,rejected,samples}`。

**兼容、开关与回滚**：HEAD 引擎的 `reason` 取值相同，直接生效；无开关。换 MAC 密钥的流程写入运维手册：旧密钥对象不会被摘除，由 LRU 自然淘汰，或对该 ns 执行 retire。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CS-03-T1 | contract | 头部正确、正文翻转 1 字节；真实引擎读取 | ≤60 s 摘除；随后 store 覆盖成功并可读。HEAD 永久毒化 |
| CS-03-T2 | contract（CH-19） | 一实例 MAC 密钥错配，读 1,000 个健康对象 | 墓碑 0；≤25 次裁决后被隔离；正文 GET 0 次 |
| CS-03-T3 | contract | 复核在途时对象被清除并重新发布 | 旧结论被丢弃 |
| CS-03-T4 | contract | 桶不存在或无权限 | 不产生任何墓碑 |
| CS-03-T5 | engine | 某键持续 503 | 冷却按 60→600 s 增长，成功后清零 |

**验收标准**：T1–T5；主文档 CH-08、CH-19 的目录侧断言。

**任务拆分**：1. `verify.rs` 与分类（1 天）；2. 上报方隔离与代际（0.5 天）；3. 引擎冷却（0.5 天）；4. 用例（0.5 天）。

**风险**：正文复核占用链路，200 MB/s 为上限的 1.7%；大面积损坏时队列会溢出丢弃（已有计数），由后续上报补上。

### CS-09 段级复核、有证据才删与收编

**目标与关联问题**

RC-35、RC-67、RC-69。面向 `seg2/`（CS-06 定义）。kill -9、清空元数据桶、WAL 5xx 三种故障后健康段误删 0；空目录可收编 ≥99% 的行；清扫不持目录锁做 O(N) 工作。

**现状**

复核按普通对象键发 HEAD 请求，段行必得 404 并被确认（`crates/kvs3-kvcat/src/gc.rs:202`、`crates/kvs3-kvcat/src/gc.rs:129`）；清扫每页在读锁内重建“被引用段”集合（`crates/kvs3-kvcat/src/reconcile.rs:313-324`、`crates/kvs3-kvcat/src/reconcile.rs:342-352`），已有的引用计数未用（`crates/kvs3-kvcat/src/state.rs:398`）；内存无引用且超过 1 h 即删（`crates/kvs3-kvcat/src/reconcile.rs:329`）。

**设计**

1. **段表**：`Core` 增加 `segs: SegSlab`，每段 128 B：

```rust
#[repr(C)] pub struct SegMeta {
    ts_ms: u64, inst16: [u8; 8], boot8: [u8; 4], n: u32, h: [u8; 2], rows: u8, live: u8, state: u8, bucket: u8, _r: [u8; 2],  // 名称要素与计数，32 B
    row_bytes: u32, t_access_s: u32, ext_children: u32, prev: u32, next: u32, list: u32, mod_seq: u64,                        // 32 B
    slots: [u32; 16],                                                                                                         // 行槽下标，u32::MAX＝死行或空
}
```

   `seg_ref` 即段下标；按名称散列另建 `HashTable<u32>`。对应 WAL 记录 SEG_NEW、PLACE；checkpoint 中，段表项写入首键所在片的扩展区，编码同 SEG_NEW，`seg_ref` 跨重启不变，全部分片载入后统一解析。10M 行、每段 8 行时约增加 17 B/行（推导）。
2. **复核**：引擎对段对象的 404 以原因 `seg404` 上报（CS-06），其余原因沿用 CS-03 的取值。凡目录中属于某个段的键一律走本节，不按普通对象键取证。同批上报按 `(桶, 段)` 去重，每段一次 HEAD 请求。

   | 结果 | 裁决 |
   |---|---|
   | 404 且桶可列举 | 该段全部存活行置 `Tomb(Absent)` |
   | 200，`kv-idx` 完好且含该行 | 驳回 absent；对 `xxh3` 类上报做该行的 Range GET 并与索引中的 `xxh3` 比较，不符只摘除该行 |
   | 200，`kv-idx` 缺失或 crc 不符 | 不删；段进入隔离名单并告警 |

3. **清扫只收编、不直接删**。沿用 CP-13 的分片 LIST，前缀 `seg2/{ns}/{h0h1}/`，每页一次短读锁按名称查段表（≤1,000 次）：

   | LIST 到的段 | 动作 |
   |---|---|
   | 已在段表 | 跳过 |
   | 创建不足 1 h | 跳过（可能尚未发布） |
   | 未知，`kv-idx` 完好 | 收编：建段；逐行处理，目录无该键 → Present；已有其他副本，或该键处于 Tomb、Deleting → 该行记为死行 |
   | 未知，收编后存活行为 0 | 证据齐全（每行都有别处副本）→ 进入整段删除流程 |
   | 未知，索引损坏 | 隔离，计 `seg_quarantined`，≥7 天后仅由管理命令清理 |

   **物理删除一个段的必要条件**：它在段表中，且每一行都有 TOMB、RESET 或“已有其他副本”的记录，并在锁内复核仍然成立。没有任何路径会因为“目录里找不到”而删除。
4. ns 处于 Loading、Failed、ReadOnly、`truncated`、冻结，或接管隔离期内时，只收编，不产生删除。存在未声明 `seg2_read` 的存活实例时暂不收编，留到下一轮（与拒收段发布是同一条规则，检查由 CS-07 接入）。
5. 反向检查（CP-13 第 1 条）以段为单位：段表中有而 LIST 没有 → 由 HEAD 请求裁决。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/catalog/segs.rs`（新） | `SegSlab`、`SegMeta` | 新增 |
| `crates/kvs3-kvcat/src/reconcile.rs` | `reconcile_seg_shard`（新）；删除 `sweep_segments` | 设计 3–5 |
| `crates/kvs3-kvcat/src/verify.rs` | 段级分支 | 设计 2 |
| `crates/kvs3-kvcat/src/persist2/codec.rs` | SEG_NEW、PLACE；checkpoint 扩展区写段表 | 格式已在主文档 §3.2 |

**配置、指标、日志**：无新键。指标 `seg_objects{ns,state}`（`live`、`partial`、`dead`、`quarantined`）。事件 `seg_adopted{ns,rows,dup}`、`seg_quarantined{ns,reason}`。

**兼容、开关与回滚**：只处理 `seg2/`；v1 `seg/` 仍由 CP-01 的互锁关闭，`segment_v1_unsafe` 在本项合入时删除。此时尚无 `seg2/*` 删除授权，任何缺陷都不会造成物理删除。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CS-09-T1 | contract（CH-18） | 8 行段 10,000 个；分别 kill -9、清空元数据桶、WAL GET 500 后重启并完成一轮 | 段对象数不减；收编行 ≥99%；读出内容正确 |
| CS-09-T2 | contract | 单实例对 1,000 个健康段批量上报 absent、corrupt | 墓碑 0，实例被隔离。HEAD 全部确认 |
| CS-09-T3 | contract | 真实删除一个段 | 一次 HEAD 请求即摘除其全部行 |
| CS-09-T4 | unit | 重复副本、部分重复、索引损坏的收编 | 存活计数正确；损坏段只隔离 |
| CS-09-T5 | perf | 5M 行、8 行/段一轮清扫 | 单次持锁 ≤2 ms，整轮 CPU <5 s |

**验收标准**：T1–T5。

**任务拆分**：1. 段表（0.75 天）；2. 段表持久化（0.5 天）；3. 段级复核（1 天）；4. 收编（0.75 天）；5. 清扫与反向检查（0.5 天）；6. 故障用例（0.5 天）；7. 压测（0.5 天）。

**风险**：收编要对每个未知段发一次 HEAD 请求，1.25M 段按 50 次/s 约 7 h；清空元数据桶后的重建改由 `kvcat rebuild` 用带元数据的 LIST 完成（AV-12）。

### CS-10 段级核算、整段淘汰与删除授权放开

**目标与关联问题**

RC-31、RC-41（`seg2/*` 部分）。淘汰以整段为单位，回收字节与磁盘用量变化相差 ≤5%，部分死亡段的空间放大 ≤1.3；删除授权在连续 7 晚零误判后才下发。

**现状**

每摘除一行就把其字节计入已释放（`crates/kvs3-kvcat/src/gc.rs:525`），段仍被引用时照样推入待回收量（`crates/kvs3-kvcat/src/gc.rs:757`、`crates/kvs3-kvcat/src/gc.rs:809`），`accounted` 口径同样低估占用（`crates/kvs3-kvcat/src/gc.rs:396`）。

**设计**

1. **核算口径**：段的物理占用＝整段字节，直到段对象确认删除。`present_bytes` 改为“存活行字节”，另设 `seg_dead_bytes`＝仍存在的段中死行字节；用量与淘汰需求使用两者之和。`freed`、`trash_pending` 只在整段删除成功后增加。
2. **淘汰单位**：段行不进行级 LRU，由段进入同一组时间轮，`t_access`＝各行最近值。可淘汰条件：段外子节点数为 0。段外子节点计数在子行发布、摘除时更新，仅当父行与子行不在同一段。
3. **选择次序**：先按 class、分钟桶；当某 ns 的放大系数 `(存活＋死行)/存活` >1.3 时，改为先取存活率最低的段，直到系数 ≤1.25；部分死亡的段另入按死行数分的 16 个集合，取最大非空组即可，不需要扫描。段内各行来自同一条链的连续行，寿命接近；放大主要来自分叉点所在的段（推导：平均链长 512 行、8 行/段时约 1.4%）。因此不做在线压实。
4. **删除**：一次 `Commit` 把整段的存活行全部置 TOMB；宽限过后再以一条 DEL_INTENT 列出各行，两步不能并成一批，否则正在读该段的实例没有宽限。取到期段时在锁内复核各行都仍是 Tomb：其间有行经 claim 复活，该段就转回部分存活，不删除。目标对象为段键，经新增的 `deletable_seg2_key`（校验前缀 `seg2/{本 ns}/`、各要素格式与重编码相等）。成功后 PURGE 全部行并释放段表项。
5. **授权次序**：

   | 步骤 | 条件 |
   |---|---|
   | `seg2_delete=audit`：计算并记录将删的段，逐段发 HEAD 请求，核对索引中每个键在目录中确为非 Present 或另有副本 | CS-09 达标 |
   | 审计连续 7 晚零误判 | GN-11、EN-33 |
   | `ci/keyspace.toml` 中 `seg2` 族的 `kvcat` 列加 `Delete`，由 `ci/gen_iam.py` 重新生成策略后下发（EN-25；手改 `deploy/iam/kvcat-policy.json` 会被 GP-04 判红） | 上一行 |
   | `seg2_delete=on` | 授权生效并经 GP-05 验证 |

   次序不可颠倒：在授权之前，IAM 是最后一道防线。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/gc.rs`、`catalog/core.rs` | `evict`、用量计算 | 段级 |
| `crates/kvs3-common/src/key.rs` | `deletable_seg2_key` | 新增 |
| `crates/kvs3-kvcat/src/deleter.rs` | 段目标、审计 | 扩展 |
| `ci/keyspace.toml`、`deploy/iam/kvcat-policy.json`（生成物）、`docs/ops-runbook.md` | 授权与放开步骤 | 最后一个 PR |

**配置、指标、日志**：`[features] seg2_delete="audit"`。指标 `seg_dead_bytes{ns}`、`gc_deletes_total`（段按 1 计）、`usage_drop_stall_total` 在“删除成功 10 分钟后用量下降不足记账值一半”时递增。事件 `seg_evicted{ns,rows,bytes}`、`seg_audit_mismatch`。

**兼容、开关与回滚**：撤销授权即可停止一切段删除，无需改代码；`seg2_delete` 退回 `audit` 后，段停留在 Tomb，读不受影响。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CS-10-T1 | contract | 8 行段、存活率 50%，越过 `hw` | 淘汰字节 ÷ 实际释放 ≤1.05；放大系数回到 ≤1.3。HEAD 约 2 倍 |
| CS-10-T2 | unit（属性） | 随机发布、摘除、重复副本、宽限内复活单行 | 存活、死行、段外子节点计数恒等于逐行重算；仍有存活行的段不出现在删除请求中 |
| CS-10-T3 | real（GN-02） | 审计模式全流程 | DELETE 请求 0，误判 0 |
| CS-10-T4 | real | 放开授权后跑 24 h | 回收字节与 `statvfs` 变化相差 ≤5%；健康行误删 0 |

**验收标准**：T1–T4；准出由 EN-33 汇总。

**任务拆分**：1. 核算口径（0.5 天）；2. 段级时间轮与选择次序（0.75 天）；3. 整段删除与审计（1 天）；4. 授权、手册与真机用例（0.75 天）。

**风险**：段外子节点计数漂移会让段永远不可淘汰或过早淘汰：T2 之外，checkpoint 载入时重算并比对，不一致计入事件。

## 3. 覆盖与门禁对照

| 问题 | 关闭它的工作项 | 判定处 |
|---|---|---|
| RC-25 | CP-02（止血）、CP-10 | GP-07、GN-04 |
| RC-26 | CP-04 | GN-04 |
| RC-27、RC-37、RC-39（kvcat 侧） | CP-07、CP-09 | GN-04、GP-09 |
| RC-28、RC-81 | CP-02、CP-06、CP-11 | GN-04、CH-17 |
| RC-29 | CP-06 | GP-05、GN-06 |
| RC-30、RC-72、RC-75 | CP-12 | GN-08（仿真）、GN-02 |
| RC-31、RC-41（段） | CS-10 | EN-33 |
| RC-32 | CP-08 | GN-04 |
| RC-33 | CP-09 | GN-04 |
| RC-34 | CP-05 | GP-02、GP-07 |
| RC-35、RC-67、RC-69 | CP-01（关闭路径）、CS-09 | CH-18 |
| RC-36、RC-38 | CP-13 | GN-02、GN-04 |
| RC-41（epoch） | CP-01 | GP-05、GN-02 |
| RC-47 | CP-03 | GP-04 |
| RC-59（kvcat 侧） | CP-01 | GP-04 |
| RC-71 | CS-03 | CH-08、CH-19 |
| RC-85、RC-90、RC-91 | CP-10、CP-11 | GP-07、GN-10 |
| RC-93 | CP-01（断言）、SE-02 | GP-02、GP-10 |

**跨分册接口**

| 方向 | 接口 | 对方 |
|---|---|---|
| 使用 | `put_if_match`、`put_if_absent`、`CondPut` | AV-02 |
| 使用 | `LeasedStore`；`deletes_allowed()`、FENCE、接管隔离 | AV-03、AV-04 |
| 使用 | `NsMeta`、`Arbiter`；`ClaimTable`、`wake`、长轮询；两代 frontier 表 | DP-07、DP-11、DP-02 |
| 使用 | 负载器与 `gen-state`；`crates/kvs3-sync` | EN-07、EN-08 |
| 提供 | `Env`、`Map`、`Set`、`runtime::run` | CP-10 → EN-20、AV-03、AV-06 |
| 提供 | `NsIo::append`、`FrozenSeg`、段编解码；`load_ns`、`recover`、`apply_segment`、`apply`、`fork_seq`、`safe_seq` | CP-10、CP-11 → AV-04、AV-07、AV-12；全仓只有这一份实现 |
| 提供 | PURGE 落盘前 claim 恒为 `busy` | CP-12 → AV-04 的安全性论证 |
| 提供 | “待复核”标记：带标记的 Present 尚未核对对象，不计入“目录有而对象无” | CP-12 → EN-20 的 INV-2、EN-29 的审计 |
| 提供 | `DeletableKey` 与 `delete_checked`；`delete_on`、`deletable_probe_key`；`--check-config`、`export-v1`、`verify-shadow` 的退出码 | CP-01、CP-11 → AV-02、EN-25、EN-28、EN-31 |
| 提供 | `CallOpts`、`ListEntry.last_modified`；`ListOpts` | CP-02；CP-11 或 CP-13 → AV-02、AV-07、AV-12 |

