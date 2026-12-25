# 架构成熟度 独立评审报告
- Repo: /home/alex/Projects/KVS3
- HEAD: 7def267（main，2026-12-23；工作区仅多出未跟踪的 dev-docs/review/、dev-docs/review_r2/）
- 日期: 2026-12-25
- 方法与局限: 只读静态审查。使用 `git rev-parse/status`、`rg -n`、`nl -ba`、`sed`、`python3` 读取 JSON/算术核对；未运行 cargo build/test 或 pytest，未读取 dev-docs/review*、dev-docs/R3_*。所有行号来自当前 HEAD；测试数量为 `rg` 静态计数（Rust `#[test]` 367 个、Python `def test_` 177 个），不等于运行结果。依赖“编译/压测/真实 vLLM/RustFS”的结论列于第 4 节。

## 0. 成熟度评分
**总体：3 / 5**。组件拆分、协议类型集中、测试与文档体系明显超过原型水平，但控制面仍是单进程单桶、无 HA/写 fencing，segment 元数据与部署 IAM/拓扑存在可导致功能失效或缓存元数据丢失的高风险缺口，尚不足以直接作为多模型/多租户生产架构定稿。

| 子领域 | 分数 | 依据 |
|---|---|---|
| 组件边界与依赖 | 4 | `kvs3-common` 为叶依赖，engine/kvcat/mocks3 仅依赖 common；PyO3 边界单点（`crates/kvs3-engine/Cargo.toml:13-29`），但 engine 未使用 `ObjectStore` 抽象（见 ARC-11） |
| 数据一致性与状态所有权 | 3 | claim/publish/tombstone/segmap 设计完整、WAL 校验严格；但 segment 元数据不可自描述、verify 走错 key、flags 不持久化（ARC-03/06/07） |
| 可扩展性与故障模式 | 2 | kvcat 单实例单 `s3_bucket`、全局多命名空间锁、单片 state 64MiB 上限、无状态写 fencing（ARC-02/04/05） |
| 可演进性与扩展点 | 3 | configure/lint/fingerprint 与 compat 探测较完整、配置严格拒绝未知键；但状态/协议无版本化，降级会丢字段（ARC-08） |
| 部署与运维架构 | 2 | Docker 构建可复现；IAM 未覆盖 `seg/*` 与部分 meta 对象、bucket 校验失效、模板同端口多桶（ARC-01/02/10） |
| 文档与架构决策 | 3 | docs 覆盖面广、runbook 细；但存在“写槽前校验”、“WAL 命名”等与实现不符的断言（ARC-14） |

## 1. Claims index（供事实核查）

| ID | Severity | Title | Primary evidence (file:line) | Confidence |
|---|---|---|---|---|
| ARC-01 | high | IAM/存储布局漂移：缺 `seg/*`、meta DeleteObject、legacy `_epoch.json`、新 snap 路径 | `deploy/iam/instance-policy.json:10-12,38-42`; `kvcat-policy.json:11-13,44-53`; `crates/kvs3-common/src/key.rs:311-320`; `crates/kvs3-kvcat/src/snapshot.rs:336-341` | high |
| ARC-02 | high | bucket 绑定校验为死代码；模板把多模型桶接到同一 kvcat | `crates/kvs3-engine/src/lib.rs:1928-1935`; `crates/kvs3-kvcat/src/state.rs:2046-2057`; `crates/kvs3-kvcat/src/api.rs:239-243`; `crates/kvs3-common/src/ns.rs:74-82`; `deploy/vllm/*.json`（:30-32）; `deploy/kvcat/kvcat.toml:18` | high |
| ARC-03 | high | segment 分块元数据不自描述；WAL 回滚后 reconcile 无法恢复，1h 后被当孤儿清掉 | `crates/kvs3-engine/src/put.rs:371-383,393-398`; `crates/kvs3-kvcat/src/reconcile.rs:34-68,279-360`; `crates/kvs3-kvcat/src/main.rs:298-340`; `crates/kvs3-engine/src/get.rs:1153-1177,1193-1196` | high |
| ARC-04 | high | kvcat 单片 state 全量克隆并在 64MiB 响应上限处触发启动硬失败 | `crates/kvs3-kvcat/src/snapshot.rs:227-245,369-379`; `crates/kvs3-common/src/s3/http1.rs:112-116,1300`; `crates/kvs3-kvcat/src/main.rs:109-127` | medium（阈值 [UNVERIFIED]） |
| ARC-05 | high | 单 kvcat 控制面 SPOF，无 HA/租约/条件写；segmap 故障整 job 失败 | `crates/kvs3-kvcat/src/main.rs:412-452`; `crates/kvs3-kvcat/src/state.rs:1279-1315`; `crates/kvs3-kvcat/src/snapshot.rs:380-386,611-619`; `crates/kvs3-engine/src/get.rs:1153-1177`; `docs/migration-r3.md:26` | high |
| ARC-06 | medium | `verify_pending_tombstones` 对 segment key 仍 HEAD legacy `kv/...`，404 即确认删除 | `crates/kvs3-kvcat/src/gc.rs:202,206-213,115-133`; `crates/kvs3-kvcat/src/state.rs:151-159` | high |
| ARC-07 | medium | instance 级开关（read/write enabled）仅内存，kvcat 重启后恢复默认开启 | `crates/kvs3-kvcat/src/state.rs:954-993,1336,2129-2135,2209-2219`; `crates/kvs3-kvcat/src/snapshot.rs:117-132` | high |
| ARC-08 | medium | state/WAL/协议无 schema 版本与降级保护，旧版本静默丢字段 | `crates/kvs3-kvcat/src/snapshot.rs:117-151`; `crates/kvs3-kvcat/src/state.rs:138-159`; `crates/kvs3-common/src/snapfmt.rs:14` | high |
| ARC-09 | medium | segment GET 的 MAC 校验在 `entry.mac` 为空时 fail-open，与 legacy fail-closed 不一致 | `crates/kvs3-engine/src/get.rs:1040-1054`; `crates/kvs3-common/src/s3/http1.rs:718-733`; `crates/kvs3-engine/src/verify.rs:78-87` | high |
| ARC-10 | medium | 跨进程配置不变量（temp_bucket、meta bucket、bucket）无握手校验 | `crates/kvs3-engine/src/config.rs:143-155,390-396`; `python/kvs3/config.py:601-623`; `crates/kvs3-kvcat/src/config.rs:126-133`; `crates/kvs3-kvcat/src/state.rs:2103-2206` | high |
| ARC-11 | medium | 数据面绕过 `ObjectStore` 抽象，TLS 不支持，`put_conditional` 默认无条件写 | `crates/kvs3-common/src/s3/mod.rs:190-227`; `crates/kvs3-engine/src/lib.rs:15,1721-1730`; `crates/kvs3-common/src/s3/http1.rs:27,1207`; `crates/kvs3-engine/src/config.rs:414-419` | high |
| ARC-12 | medium | mocks3 未实现 multipart/If-Match，键名校验过宽，tier-1 无法覆盖 RDMA PUT/epoch CAS | `crates/kvs3-mocks3/src/api.rs:44-68`; `crates/kvs3-mocks3/src/rustfs_rules.rs:2-13`; `crates/kvs3-common/src/s3/http1.rs:1848-2092` | high |
| ARC-13 | medium | 多租户 gateway 仅库函数无部署件；`ReqState.tenant` 未被策略消费；文档字段名漂移 | `python/kvs3/gateway/plugin.py:53-95`; `python/kvs3/request_state.py:132,157`; `docs/config-reference.md:417`; `python/kvs3/hints.py:10` | high |
| ARC-14 | low | 文档/注释与实现漂移：槽位“校验后才写”、WAL 文件名 | `docs/architecture.md:192`; `crates/kvs3-engine/src/get.rs:518-520`; `crates/kvs3-common/src/s3/http1.rs:960-986`; `docs/config-reference.md:343,365`; `crates/kvs3-kvcat/src/snapshot.rs:45-56` | high |

## 2. 主要成熟度优势（带证据）
1. **清楚的 crate 依赖方向与共享协议层**：`Cargo.toml:2-8` 的 workspace 中 `kvs3-common` 不依赖内部 crate；engine/kvcat/mocks3 仅依赖 common，kvcat/engine 共享 `proto.rs` 的 `ObjMeta/Delta/Heartbeat` 等类型（`crates/kvs3-common/src/proto.rs:32-160`），PyO3 仅在 engine 出现。
2. **控制面/数据面职责分离明确**：kvcat 只维护目录/claim/publish/GC/份额，engine 直连 S3 并可切 RDMA；协议路由集中（`crates/kvs3-kvcat/src/api.rs:21-39`），测试有 `tests/engine/fake_kvcat.py` 独立仿真。
3. **WAL/state 恢复细节扎实**：WAL 分段键含 `state_id` 与 seq 范围、校验连续 seq 与 `base_state_id`，失败时忽略 WAL 保底（`crates/kvs3-kvcat/src/snapshot.rs:37-74,170-225`）；epoch 使用 If-Match 条件写并与 descriptor 最大 `fenced:N` 取单调 max（`crates/kvs3-kvcat/src/state.rs:2336-2457`）。
4. **槽位安全与 RDMA 不确定结果隔离**：所有 unsafe 指针访问收口 `SlotRegion` 且带边界单测（`crates/kvs3-engine/src/slots.rs:36-160`）；不确定 RDMA 用 deferred release 等待 transfer timeout+margin（`crates/kvs3-engine/src/lib.rs:1094-1144,4255-4260`），job 有 `catch_unwind` 防任务 panic 拖垮调度（`crates/kvs3-engine/src/lib.rs:3313-3327`）。
5. **测试/CI 纪律**：Rust 367 个测试、Python 177 个测试；CI 执行 fmt/clippy/cargo test、100% 分支覆盖率门槛及 contract/engine/e2e/mocks3（`.github/workflows/ci.yml:19-44`）。
6. **配置与凭据 fail-closed**：kvcat `deny_unknown_fields`（`crates/kvs3-kvcat/src/config.rs:118-120`）、token 文件强制 0600 且 data/admin 不同（`:326-355,408-425`）；engine 拒绝 https 或非法 transport mode（`crates/kvs3-engine/src/config.rs:414-419,437-456`）。
7. **部署工件可复现**：Docker base 镜像 digest 固定、builder 内编译 wheel/kvcat/mocks3 并输出 sha256、runtime 做导入/CLI smoke（`deploy/docker/Dockerfile:1,48-56,65-78`）；bucket-init 对 RustFS 1.0.7/1.1.0 做 admin 能力探测而非硬编码失败（`deploy/rustfs/bucket-init.sh:131-162`）。

## 3. 发现清单（按严重度排序）

### ARC-01 [high] IAM 策略与存储布局不一致（缺 `seg/*`、meta DeleteObject、legacy epoch、新 snap 路径）
- Evidence: 实例策略对象资源只有 `kv-*/kv/*`（`deploy/iam/instance-policy.json:10-12`），kvcat 策略也仅 `kv-*/kv/*`（`deploy/iam/kvcat-policy.json:11-13`）；而 segment 对象写在 `seg/{ns}/...`（`crates/kvs3-common/src/key.rs:311-320`, `crates/kvs3-engine/src/put.rs:335-343`）。kvcat-policy 对 meta 仅 Get/Put（`:44-48`），但 cleanup_wal_objects 要 DeleteObjects（`crates/kvs3-kvcat/src/snapshot.rs:336-341`）、namespace 回收要删 meta（`crates/kvs3-kvcat/src/gc.rs:324-325`）。legacy epoch 读取 `_epoch.json`（`crates/kvs3-kvcat/src/state.rs:2307-2317`）未被 `_epoch/*` 覆盖。
- Impact: 开启 segment packing 后所有 segment PUT/GET/GC 删除返回 403：PUT 走一次失败+凭据重载后回退逐 key（功能失效、写放大）；publish 丢弃的孤儿 segment 永远无法清理。WAL 清理/命名空间回收持续失败，`wal/` 对象随时间累积；从旧版本升级且存在 `_epoch.json` 时 kvcat 在最小权限下启动失败。另实例策略只授权 legacy `kvcat-meta/????????????????/snap-latest`，不覆盖新布局 `kvcat-meta/<bucket>/<ns>/snap-latest`（engine 回退键 `crates/kvs3-engine/src/lib.rs:1774-1777`），kvcat 故障时 S3 快照回退必得 403。
- Recommendation: 两份策略对象资源同时加 `kv-*/seg/*`（实例 Get/Put；kvcat Get/Put/Delete）；kvcat meta 资源增加 `s3:DeleteObject`、精确增加 `kvcat-meta/_epoch.json`；实例增加 `kvcat-meta/kv-*/.../snap-latest` 或统一 meta 只读前缀；在 `tests/contract/test_deploy_contract.py` 增加逐路径断言。
- Confidence: high

### ARC-02 [high] bucket 绑定校验为死代码，模板拓扑把多模型桶指向同一 kvcat
- Evidence: engine 在 descriptor 顶层写 `"bucket"`（`crates/kvs3-engine/src/lib.rs:1928-1935`），但 kvcat 反序列化为 `Descriptor`（`crates/kvs3-kvcat/src/api.rs:239-243`），该结构无 `bucket` 字段（`crates/kvs3-common/src/ns.rs:74-82`），未知顶层字段被 serde 丢弃；`register()` 实际检查的是 `descriptor.fields.get("bucket")`（`crates/kvs3-kvcat/src/state.rs:2046-2057`），而 Python `Namespace.build` 的 fields 从不含 bucket（`python/kvs3/namespace.py:68-84`）。同时 `deploy/vllm/qwen3-32b.json:30-32`、`dsv3.json:30-32`、`llama31-70b.json:30-34` 等不同 bucket 全部指向 `catalog_url ...:7070`，kvcat 模板只有一个 `s3_bucket = "kv-llama31-70b"`（`deploy/kvcat/kvcat.toml:18`）。
- Impact: 预期中的 409 `bucket mismatch` 永远不会触发（单测用人工 `fields.bucket` 覆盖了真实路径）；错配的实例会成功注册并把 namespace/claim/publish 写入 kvcat，而 kvcat 的 GC/reconcile/持久化分区始终操作自己的 `s3_bucket`；若两个集群共享相同 ns_id，GC 可能按一个实例的报告去删除另一桶中的同名对象（缓存污染/误淘汰），且 meta 状态写到错误 `<bucket>` 分区，后续拆分为独立 kvcat 时状态断裂。
- Recommendation: 把 bucket 放入 engine 的 `fields`（或让 `Descriptor` 显式承载 `bucket` 并在 `register` 校验），增加真实 engine→kvcat 注册的单测；在 heartbeat/register 中一并校验 `catalog_meta_bucket`；部署模板为每模型独立 kvcat 端口并提供多实例 unit/示例，而非共享 7070。
- Confidence: high

### ARC-03 [high] segment 元数据不自描述：kvcat WAL 回滚/丢失后无法对账，1h 后 segment 被清掉
- Evidence: segment 对象头只有 `kv-seg/ns/writer/row/chunks/durability`（`crates/kvs3-engine/src/put.rs:393-398`），每 chunk 的 `seg_off/xxh3/mac` 只存在于 kvcat 的 `Obj`（`crates/kvs3-kvcat/src/state.rs:151-159`）与 publish/segmap；WAL 默认 30s 落盘（`crates/kvs3-kvcat/src/main.rs:298-340`）。启动对账只从 `kv/` 解析 legacy 对象并采纳（`crates/kvs3-kvcat/src/reconcile.rs:34-68,149-205`），`seg/` 仅做孤儿清扫：1 小时后删除所有未被当前 state 引用的 segment（`:279-360`）。GET 时 kvcat state 无条目则 segmap 为空并走 legacy fetch（`crates/kvs3-engine/src/get.rs:1153-1177,1193-1196`）。
- Impact: segment 模式下 kvcat 非正常退出或 WAL 被忽略（RPO 默认 ~30s）会丢失最近已 publish 的 segment chunk 索引；这些 key 无法由 S3 对象自愈（reconcile 不采纳），重新 GET 会落到 legacy 404 并被上报 absent；1 小时后物理 segment 被清扫，表现为静默冷缓存丢失/语义不一致。若期间有新实例，错误报告还可能触发 tombstone。影响范围随写入速率线性放大。
- Recommendation: 最小可行是让 WAL 失效时阻止 segment orphan 清扫（reconcile 遇 segment 对象未能校对时只隔离不删）并把 RPO 写入启动告警；更彻底的是把每 chunk 元数据写入对象（清单/索引对象或 segment 内嵌元数据）并支持 reconcile 采纳 segment，或让 segment 模式默认依赖更强的同步持久化。
- Confidence: high

### ARC-04 [high] kvcat 单片 state 全量克隆 + 64MiB 响应上限 → 规模硬悬崖
- Evidence: 全量持久化 `PersistedNsState::from_ns` 在 namespaces 读锁内克隆全部 `objs/child_count/frontier/log`（`crates/kvs3-kvcat/src/snapshot.rs:227-245,369-379`），随后整个 zstd 结果缓冲在 `Vec`（`:147-151`）；却通过同一个带 `MAX_RESPONSE_BODY = 64MiB` 的 buffered HTTP client 读取（`crates/kvs3-common/src/s3/http1.rs:112-116,1300`）。读取失败在 `load_all_persisted_checked` 记为 namespace error（`snapshot.rs:1069-1107`），main 重试 12 次后 `exit(2)`（`crates/kvs3-kvcat/src/main.rs:109-127`）。
- Impact: 以 Obj JSON 约 250–300B/条、zstd 后约 60–90B/条估算（假设），约 75万–110万对象即逼近 64MiB；超过后 kvcat 无法加载自身 state 并拒绝启动（不是降级而是整目录宕机）。即使未超限，每 300s 全量持久化的整表克隆会短时翻倍内存并阻塞该 ns 写锁；当前 runbook 只提示 snapshot 在 ~22M keys 触及 64MiB，未覆盖 state-latest（阈值 [UNVERIFIED]）。
- Recommendation: 先将 state 读取/写入从 64MiB buffered 路径改为流式/分片（按对象分片或分 namespace 分块存储），并去掉读锁内深拷贝（快照式增量构建或持短锁序列化）；在持久化前对压缩后大小做预检并输出明确告警与上限，避免静默到启动时才发现。
- Confidence: medium

### ARC-05 [high] 单 kvcat 控制面无 HA/写 fencing；全局状态与 segmap 故障放大
- Evidence: 单个 `kvcat` 进程监听并持有全部 namespace（`crates/kvs3-kvcat/src/main.rs:412-452`, `crates/kvs3-kvcat/src/state.rs:1279-1315`），状态/快照/WAL 均是无条件 PUT（`snapshot.rs:380-386,611-619`，仅 epoch 使用条件写）；docs 也声明迁移期只能单写者（`docs/migration-r3.md:26`）。segment GET 的 segmap 是整 job 原子依赖，失败/超时才返回 `FAIL_TRANSIENT`（`crates/kvs3-engine/src/get.rs:1152-1177`）。
- Impact: kvcat 重启/宕机/OOM 期间，所有实例无法 claim/publish/report，segment 模式整批 GET 直接失败（即使数据在 RustFS 中）；不存在可接管的只读副本或 leader lease，任何“双活”尝试都会因无条件覆盖 state 导致静默 seq 回退（最坏丢 WAL 之后的全部目录）。单进程内存与单一全局 `RwLock<HashMap>` 也限制跨 namespace/模型扩展。
- Recommendation: 至少明确文档化“单写者+快速重启”的 SLO，并为 state/WAL 写引入条件写/租约对象（与 epoch 类似），让第二个 kvcat 启动时拒绝接管而非覆盖；读取面可将 segmap/snapshot 做多副本只读缓存；把 segment GET 的 segmap 失败降级为 legacy 路径作为可选开关。
- Confidence: high

### ARC-06 [medium] tombstone 校验对 segment key 检查了错误的 legacy 对象
- Evidence: `verify_pending_tombstones` 对每个待验证 key 固定生成 `object_key_for_kid(ns, key)`（`crates/kvs3-kvcat/src/gc.rs:202`），取 `Obj` 时只取 `len/xxh3/durability`，不使用 `o.seg`（`:206-213`）；`verify_one` 只要 HEAD 返回 404 就 `Some(true)` 确认（`:124-131`）。segment chunk 的物理对象是 `seg/...`，不存在对应的 `kv/...` 对象。
- Impact: 对 segment chunk 的 absent/corrupt 报告，HEAD legacy key 恒为 404，直接被“确认”并 tombstone，而从未检查 segment 对象/行内容；`verify_enabled` 的保护对 segment 路径失效，可能让错误或过期报告直接删掉健康 chunk 元数据（若为该 segment 最后一个引用，进而删除整个 segment 对象），也违背 runbook “absent/corrupt 经 HEAD/GET 验证”。
- Recommendation: 在 `PendingVerify` 解析时带上 `Obj.seg/seg_off`，对 segment chunk 使用 Range GET/HEAD（校验长度/行 xxh3，最好含 MAC）验证对应行，404 在 legacy 与 segment 路径分别处理；补一条 segment absent/corrupt 的 verify 单测。
- Confidence: high

### ARC-07 [medium] instance 故障开关与控制面运行态不持久化且实例 ID 不稳定
- Evidence: `Instance.read_enabled/write_enabled` 默认 true（`state.rs:967-988`），`set_flags` 只改内存 map（`:2209-2219`），`instances` 为纯内存 `RwLock<HashMap>`（`:1282,1336`），`PersistedNsState` 不含 instances（`snapshot.rs:117-132`）；heartbeat 对新实例自动重新插入（`state.rs:2129-2135`），实例 ID 缺省为 `host:pid:dp_rank`（`config.py` 兼容层 `compat.spec_instance_id`）。
- Impact: 运维在事故中用 admin flags 关闭某实例读/写后，kvcat 重启即丢失该限制；vLLM 进程重启后因 pid 变化得到新 ID，旧 ID 的禁用标记自然失效，默认重新开放读写。与本地 `/run/kvs3/disable` 相比，控制面开关不具备跨重启的持久语义。
- Recommendation: 将 instance flags 按稳定身份（显式 `engine_id`/配置固定 instance_id）持久化到 meta（或至少 kvcat 启动时从 meta 加载并给出默认策略），并使 admin 404/新实例加入时的默认值可配置（fail-closed 或内核期保留策略）。
- Confidence: high

### ARC-08 [medium] 持久化格式与跨组件协议无版本/降级护栏
- Evidence: `PersistedWal` 只有 `base_seq/base_state_id/deltas` 无 `schema_version`（`snapshot.rs:138-151`）；`PersistedNsState`（`:117-132`）同样无版本；`Obj` 的 `durability/seg/seg_off/mac` 依赖 `#[serde(default)]`（`state.rs:148-159`），未知字段会被旧版本 serde 静默忽略；snapshot 二进制只有 `KVS3SNP2` magic（`snapfmt.rs:14`）。kvcat/engine 的 HTTP 协议也没有版本号或能力协商，只有路由缺失即失败的隐式行为。
- Impact: 从含 segment/durability 状态回滚到旧 kvcat 时，旧版本能读入并忽略新字段，下一次 persist 会以无 `seg/durability` 的 state 覆盖，造成 segment 索引永久丢失（结合 ARC-03 物理对象随后被清扫）；未来再增加不兼容字段/语义时无法提前拒绝旧版本或触发显式迁移，滚动升级/回滚只能靠部署手册约束。
- Recommendation: 为 state/WAL/snapshot 添加显式 `format_version` 并在读取时拒绝高于自身支持的版本（旧版至少“读到新版本则 fail closed，不写回”）；为 kvcat API 增加能力/版本字段（可放 register/heartbeat 响应）并在 engine 记录兼容矩阵；把不支持降级写入文档与 preflight 检查。
- Confidence: high

### ARC-09 [medium] segment GET 的 MAC 校验在空 `mac` 时 fail-open
- Evidence: 配置了 `mac_key` 时，segment 路径只有 `!row.mac.is_empty()` 才校验（`crates/kvs3-engine/src/get.rs:1040-1047`）；legacy 路径要求必须有匹配的 `x-amz-meta-kv-mac`（`crates/kvs3-common/src/s3/http1.rs:718-733`，`verify.rs:78-82`）。
- Impact: 先写 segment（旧版本/未配置 MAC）后开启 `mac_key_file`，或 state 迁移丢字段导致 `mac` 为空时，legacy 对象会拒绝读取，而 segment 对象被静默接受，破坏“多租户开启 MAC 后所有路径统一完整性”的安全边界；与 `lint.py` 建议开启 MAC 的多租户部署组合时容易形成不易察觉的缺口。
- Recommendation: `mac_key` 存在时对 segment 要求 `row.mac` 非空且匹配，空值按 `seg_mac`/`FAIL_CORRUPT` 处理（与 legacy 对齐）；迁移期可提供显式兼容开关，并补测试覆盖“配置 MAC 但 segment 元数据缺 MAC”。
- Confidence: high

### ARC-10 [medium] temp_bucket / meta bucket 等跨进程配置无握手，错配静默
- Evidence: 引擎按自身 `write_policy.temp_bucket` 路由 PUT/GET（`crates/kvs3-engine/src/config.rs:143-155,390-396`, `python/kvs3/config.py:601-623`），kvcat 按自身 `Config.temp_bucket` 做 TTL 删除、verify/reconcile（`crates/kvs3-kvcat/src/config.rs:126-133`）；对应关系只存在于 `Obj.durability`，heartbeat/register 不携带 `temp_bucket` 或 `catalog_meta_bucket`（`state.rs:2103-2206`，descriptor 仅顶层 `bucket` 且见 ARC-02）。
- Impact: vLLM 配置了 temp 桶而 kvcat 未配置（或反之）时，PUT 写到 A 桶而 TTL/GC 去 B 桶删、verify 在 B 桶 HEAD 404 直接把对象当 absent 确认；S3 侧表现为孤儿对象泄漏或误 tombstone，且没有任何配置期/注册期错误提示。`catalog_meta_bucket` 不一致会使快照回退路径无效。
- Recommendation: 在 register/heartbeat 中上报并校验 `bucket`、`temp_bucket`、`catalog_meta_bucket` 与 `durability_by_class` 摘要，kvcat 返回 409/mismatch（或 `miss_only` 并告警）而不是静默接受；把三处配置比对加入 `python -m kvs3.tools.lint` 的跨文件 preflight。
- Confidence: high

### ARC-11 [medium] 数据面未抽象为可替换存储/TLS，条件写默认语义不安全
- Evidence: `ObjectStore` trait 只有 buffered `get/put/put_conditional/head/delete/list`（`crates/kvs3-common/src/s3/mod.rs:190-227`），engine 直接持有 `Arc<S3Store>` 并调用 trait 之外的 `get_into`/`get_range_into`/RDMA/multipart API（`crates/kvs3-engine/src/lib.rs:15,1721-1730`；`get.rs`/`put.rs`），HTTPS 明确不支持（`http1.rs:27,1207`，配置期拒绝 `config.rs:414-419`）。`put_conditional` 的 trait 默认实现忽略 `if_match` 直接无条件 PUT（`s3/mod.rs:210-213`）。
- Impact: 无法在不改 engine 的情况下替换/S3 兼容后端（MinIO/Ceph、带 TLS 的网关）或注入不同传输；当前所有 control token 与数据在明文 HTTP 上传输，安全边界只能依赖内网隔离（systemd 单元也未降权，`deploy/kvcat/kvcat.service:7-12`）。未来若新增只实现 trait 基础方法的 store 而未覆写 `put_conditional`，epoch CAS 会静默变成无条件覆盖，破坏 ARC-05 中唯一的 fencing 机制。
- Recommendation: 将 engine 需要的流式/range/RDMA/multipart 能力扩展进 `ObjectStore`（或定义独立 `DataPlaneStore` trait），提供 no-TLS 的模拟 store 以便替换验证；把 `put_conditional` 默认实现改为返回 `StoreError`（未实现）而非无条件写；明确规划 TLS 传输或 mTLS 边界。
- Confidence: high

### ARC-12 [medium] mocks3 与真实 RustFS 语义差距削弱 tier-1 置信度
- Evidence: mocks3 路由只有 bucket list/delete 与 key get/head/put（`crates/kvs3-mocks3/src/api.rs:44-68`），没有 multipart 路由、`If-Match` 条件语义（对比 `crates/kvs3-common/src/s3/http1.rs:1848-2092` 的 Create/Upload/Complete/Abort 与 `put_conditional`）、也没有真实 RustFS 的长度/分段命名规则（`rustfs_rules.rs:2-13` 仅拒绝空、前导 `/`、`//`、NUL）。
- Impact: RDMA PUT 的 multipart 三阶段、Abort 回退、epoch bump 的条件 ETag 失败路径无法在 tier-1/CI 回归；键名边界 bug 可能只在真实 RustFS 暴露。代码库已有单测覆盖部分 HTTP client 编解码，但 mocks3 作为集成层无法承载这些语义。
- Recommendation: 在 mocks3 实现最小 multipart upload（Create/Upload/Complete/Abort 的 uploadId 状态与 part 合并）、If-Match 412 语义，以及更接近 RustFS 的键名校验；把 RDMA PUT 的 HTTP 控制流测试放到 mocks3 集成层，真实 RustFS 测试只保留 NIXL 传输差异。
- Confidence: high

### ARC-13 [medium] 多租户 gateway 只有库函数、请求 tenant 未被消费、文档字段名不一致
- Evidence: `gateway/plugin.py` 仅提供 `rewrite/classify/choose_instance` 库函数，`deploy/` 下没有网关服务/模板（`find deploy -iname '*gateway*'` 无结果）；`ReqState` 解析并保存 `tenant`（`python/kvs3/request_state.py:132,157`），但全仓无任何策略/指标消费该字段；文档宣称客户端提示使用 `kvs3.gateway_sig`（`docs/config-reference.md:417`, `docs/migration-r3.md:63`），代码签名在 `kvs3.sig`（`hints.py:10`, `plugin.py:93`）。
- Impact: 多租户隔离实际上依赖外部自行接入网关并正确调用 `rewrite()` 注入 `cache_salt`；若直连部署未部署网关，`trust_client_hints=signed` 只能阻止未签名 `class` 提示，真正的 tenant 隔离（cache_salt、请求维度审计）无代码保证，tenant 元数据也未进入日志/指标。文档字段名漂移会误导排查与网关实现。
- Recommendation: 明确多租户支持的部署拓扑并随仓库提供可运行的 gateway 集成示例/健康检查（或把租户强制下沉到 bucket/namespace 生成层级而非仅 cache_salt）；把 `ReqState.tenant` 纳入指标标签/审计或删除；统一文档字段名为 `sig`（或兼容解析 `gateway_sig`）。
- Confidence: high

### ARC-14 [low] 文档断言与实现不一致，易误导安全/升级判断
- Evidence: `docs/architecture.md:192` 宣称 “Bytes are written to the slot only after all checks pass”，但 HTTP GET 在读完整个 body 并计算 xxh3 之前就已 `copy_from_slice` 写入目标槽位，校验失败后才返回错误（`crates/kvs3-common/src/s3/http1.rs:960-986`）；`crates/kvs3-engine/src/get.rs:518-520` 注释也声称 `get_into` 在写任何字节前完成校验，实际仅头部校验先于写入，xxh3 在写入后校验。另 `docs/config-reference.md:343,365`/`ops-runbook.md:77` 仍描述 WAL 为 `wal-latest.zst`，实际增量写入 `wal/{state_id}-{first_seq}-{last_seq}.zst`（`snapshot.rs:45-56,610`）。
- Impact: 评审/运维可能误以为槽位在失败时保持原值或不存在部分覆盖，影响异常恢复/重试设计判断；WAL 文件定位与损坏排查文档路径错误，增加事故定位时间。
- Recommendation: 修正文档为“头部校验后流式写入目标槽位，xxh3/MAC 校验失败则整个 job 失败（槽位可能已被部分/完整覆盖，vLLM 丢弃该 slot）”，并同步 WAL 分段路径/清理语义；在代码注释注明与 `perform_into` 一致。
- Confidence: high

## 4. 需运行/外部环境验证的声明
- **真实 vLLM 0.35.0 兼容性**：`compat.py` 通过属性探测适配 `OffloadingEvent/JobResult/SecondaryTierManager.kv_cache_utils` 等内部符号（`python/kvs3/compat.py:11-12,90`），`vllm_tier.py`/`connector.py` 直接 import `vllm.*` 内部模块；需真实 vLLM 0.35.0 与目标 main 版本跑 e2e，确认 `tolerates_off_thread_polling`、`materialize`、`config_info_keys` 与 `lookups` 生命周期无回归。[UNVERIFIED]
- **RDMA/NIXL 路径**：mocks3 无 multipart/If-Match，RDMA GET/PUT 需真实 RustFS 1.1.0 `--features nixl` + NIXL/UCX + 支持 RDMA 的 NIC 验证 decline/uncertain/deferred release、multipart fallback 与 64s 级释放窗口；`tests/engine/test_engine.py:513-554` 仅覆盖库缺失/HTTP 降级。[UNVERIFIED]
- **state-latest 64MiB 规模阈值**：需生成 ~75万/100万/150万对象风格（含真实 key/parent/xxh3 分布）state，实际测量 zstd 压缩大小与 kvcat 启动行为，确认 ARC-04 的阈值估计。[UNVERIFIED]
- **segment 合并窗口 liveness**：`_flush_due_stores()` 只在 `get_finished_jobs()`/`has_pending_work()` 被调用时执行（`python/kvs3/vllm_tier.py:533-542,591-592,679-681`），没有独立定时器；需在真实 vLLM 调度循环中验证无活跃请求/低调度频率时 store job 不会被延迟到超时，以及 50ms 合并对完成性的影响。[UNVERIFIED]
- **单 kvcat 故障与 WAL 回滚**：建议在 tier-2/真实环境做 kill -9 于 publish 后（尤其是 segment 模式）验证 RPO、启动 reconcile 与 segment 孤儿清扫的时间窗，确认 ARC-03/05 的实际丢失窗口与日志。[UNVERIFIED]
- **RustFS 条件写/IAM 评估**：真实 RustFS 1.1.0 对 If-Match 的 ETag 语义（epoch CAS）、IAM 对 `seg/*`/meta Delete/`_epoch.json` 的拒绝行为、`ListBucket` 无 prefix 条件下 404 自愈链路，需实机验证；本次只按模板与代码静态核对。
- **Docker/部署流程与 IAM 策略**：`deploy/docker/build-image.sh`、多模型多 kvcat 端口模板、systemd 在目标机的实际启动/权限（当前单元无 `User=`/`NoNewPrivileges`）未执行验证。

## 5. 总体结论 + Top 5 优先项
**结论**：架构成熟度 **3/5**。项目已经具备较 clean 的 crate/协议分层、丰富的故障注入与单测、较细的 WAL/epoch 恢复逻辑和可复现构建流程，是从原型向生产收敛的良好基础；但当前架构仍把最关键的目录状态与协调能力压在**单 kvcat、单桶、单片内存 state、无版本化持久化**上，同时新引入的 segment 打包在部署 IAM、对账恢复、tombstone 验证与 MAC 校验四处存在未闭环路径。若以多模型/多租户/长期运行为目标，需先补齐以下优先级：

1. **先修部署级一致性（ARC-01/02）**：补齐 IAM 的 `seg/*`、meta `DeleteObject`、`_epoch.json` 与新 snap 路径；把 bucket/meta/temp_bucket 校验做成真正可达的 409 握手，并提供每桶独立 kvcat 的可部署模板（避免多模型共用 7070 + 单 `s3_bucket`）。
2. **让 segment 元数据可恢复（ARC-03/06/09）**：在 reconcile 中支持 segment 元数据采纳/校验、跳过未知 segment 的孤儿清扫，修复 verify 对 `seg` 的 HEAD/GET 以及 `mac` 为空时的 fail-open；选择“自描述对象元数据”或“同步持久化+版本化”作为长期方案。
3. **解决 kvcat 单片状态与无 fencing（ARC-04/05/08）**：把 state 持久化改为流式/分片并移除锁内深拷贝，消除 64MiB 启动悬崖；为 state/WAL 引入条件写或 leader lease，拒绝双写者；为 state/WAL/snapshot 增加版本号与降级 fail-closed。
4. **补齐控制面运行态持久化（ARC-07/10）**：持久化 instance flags 并使用稳定实例身份；对跨进程配置不变量做注册期校验，避免错桶/错 temp_bucket 的静默泄漏或误删。
5. **收敛安全与可扩展边界（ARC-11/12/13/14）**：把数据面 store 能力收进抽象并明确 TLS/内网边界，`put_conditional` 默认改为报错而非无条件写；补齐 mocks3 的 multipart/If-Match/键名规则以覆盖 RDMA PUT 与 epoch 回归；整理多租户 gateway 部署面、`tenant` 语义与文档中的安全断言。