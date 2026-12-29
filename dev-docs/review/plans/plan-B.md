# pkvrfs（kvs3）评审整改实施计划（方案 B）

- 整改基线：`/home/alex/Projects/KVS3`，commit `5018d01`
- 依据：`dev-docs/review/REVIEW_REPORT.md`、`dev-docs/review/FACTS.md`、`dev-docs/review/findings.json`，并抽查了当前源码
- 目标环境：vLLM `0.35.0`，A/B 两台 GPU VM，真实 RustFS host245（当前 `1.0.7`，设计基线 `1.1.0`）
- 约束：不修改评审文档中的事实结论；Python 单测保持 100% 行覆盖和分支覆盖；Rust 通过 `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --workspace`；设计文档与实现同步；真实机验证使用隔离桶，不改动已有数据桶。

---

## 1. 范围与排除项

### 1.1 本轮纳入范围

| 工作包 | 问题编号 | 纳入理由 |
|---|---|---|
| A1 错误分类、失败上报与目录复核 | C-1、C-2、I-7、C-10（最小修复）、C-14（父链安全子集）、SE-4 | 先阻止有效对象被误墓碑/误删除；建立可信的失败语义 |
| A2 GC 正确性与索引 | C-4、EF-7、C-7 | GC 的过度淘汰和性能问题必须一起修，否则 EF-7 修快后会在宽限期内整库清空 |
| A3 fenced epoch 与权重隔离 | C-3、C-15、C-16 | 防止加载错误权重 KV；解决 epoch 重启归零和 ns 分裂 |
| A4 鉴权与锁顺序 | SE-1、C-5 | 关闭未认证删除/改 epoch 的入口；消除 kvcat ABBA 死锁 |
| A5 熔断器、探针与样本语义 | C-6、EF-10（排序/histogram 部分） | 保证熔断可恢复；截止期取消不再误计错误；读写故障分离 |
| A6 drain/close 生命周期与写侧在途字节 | SA-1、SA-2、SA-3（最小健壮性）、C-12 | 满足 vLLM drain 契约；也是零拷贝改造的前置条件 |
| B1 kvcat 快照/日志/发布与状态治理 | EF-8、I-9、C-8、EF-12、ST-1、ST-2、C-9（安全子集） | 消除 410 循环、同步 publish 进入背压、状态无界增长 |
| B2 零拷贝数据面 | ZC-1、ZC-2、ZC-3、ZC-4、ZC-5 | 在 A6 完成后可安全落地；显著降低 GET/PUT CPU 与内存带宽 |
| B3 调度与预算 | EF-1、EF-2、EF-3、EF-4、EF-5、EF-6 | 解决 absent 全表 prune、伪 SRPT/无界 spawn、批屏障、Q_max 冻结、读份额退化、写链永久闭锁 |
| C1 vLLM 0.35 契约、资源与构建/部署清理 | I-4、I-5、EF-13、EF-14、BD-1、I-10、I-8（部署侧）、I-3（模板标定）、SE-5（文档脱敏） | 修正真实 vLLM 属性回落、绑核/连接池配置失效、预编译二进制和部署模板问题 |
| 验证与文档 | 全量测试矩阵、真实机正/负向用例、设计/运维文档同步 | 确保整改可验证、可回滚、可复现 |

### 1.2 明确不纳入本轮

| 项目 | 理由 / 后续处理 |
|---|---|
| I-1、I-2（vLLM main 兼容） | 本轮验证目标是 vLLM 0.35.0；main 不在真机测试矩阵，避免引入无法验证的双版本分支。代码保留兼容层，文档标注“仅 0.35 验证”。 |
| ZC-6、ZC-7（控制面 JSON/base64、FFI 零拷贝接口） | 与核心数据面相比收益较低、改动面广（Python/PyO3/测试全链路），本轮不纳入。 |
| EF-9 的完整分片锁/全量锁重构、EF-11 Python 调度线程微优化 | B1 仅做快照锁外构建、frontier 清理、批处理 delta 等局部修复；完整分片锁和 Python 批量 API 留待后续。 |
| C-9 的启动后后台对账全量改造 | 本轮纳入安全修复：仅 404 删除、不收编 Tomb、S3 调用超时、删除结果逐键确认、启动对账异步化；不做完整的 LIST 优化和 600 万对象专项压测。 |
| C-11（DWPD/NVMe 设备解析、多模型共盘） | 需要真实 NVMe/smart-log 环境与部署拓扑决策；本轮在文档标注限制，GC 正确性先依赖 `total_bytes`/statvfs 修正。 |
| C-13（NONE_HASH 跨实例复核）、C-14 完整边界键过滤、C-17（网关分词） | 不影响 P0；C-13 需重新注册协议，C-14 涉及混合模型边界策略，单独 PR 处理。A1 仅将父链不一致从“corrupt 上报”降级为本地 MISS。 |
| SE-2（客户端写入提示签名/信任开关）、SE-3（payload 签名/MAC 重构） | 属于多租户信任模型和密码学设计，需要网关协同与基准；本轮只补 IAM/部署说明，不改变协议。 |
| I-6（预取连接器）、I-11（warm-up）、ST-3、ST-4、BD-2 | 可选功能或低收益清理。`target-cpu=x86-64-v3` 不作为默认构建参数，避免破坏旧 CPU 兼容性。 |
| I-8 的代码级 lockless 桶并发写彻底解决 | 本轮部署侧将生产模板改为普通桶并移除 30 天 ILM/默认 lockless 前提，代码仍保留 claim；文档明确普通桶为推荐模式。 |
| TS-1/TS-2 的完整真实 vLLM CI 作业 | 真机增加真实 vLLM 负向验证；不把完整 vLLM 0.35/main 矩阵接入本轮本地单测。 |

**降级顺序**（仅在时间不足时，且不得影响 P0）：先保 A1–A6 与真实机负向验证；再保 B1；最后按 B3 的高级调度（EF-2/EF-3）→ B2（零拷贝）顺序拆分为后续 PR，但不得把未完成的 P0 合入 main。

---

## 2. 分阶段工作包

### Phase A：P0 阻断项（必须全部完成）

#### A1 错误分类、Completion 逐键原因、kvcat 复核

- **问题**：C-1、C-2、I-7、C-10（最小修复）、C-14（父链安全子集）、SE-4
- **依赖**：无；A2 的删除逻辑依赖本包给出的“可信 absent/corrupt”语义
- **涉及文件与行**：
  - `crates/kvs3-common/src/s3/mod.rs`（`StoreError`/`GetObject`/`DeleteResult`，当前约 1-60 行）
  - `crates/kvs3-common/src/s3/http1.rs:211-297`（响应读取/错误体）、`:502-544`（DeleteObjects，C-7 由 A2 改）
  - `crates/kvs3-common/src/key.rs:102-116`（SE-4 越界切片）
  - `crates/kvs3-engine/src/lib.rs:58-66, 232-244, 688-747, 860-897, 1228-1234`
  - `crates/kvs3-engine/src/get.rs:18-202`
  - `crates/kvs3-engine/src/put.rs:18-202`
  - `crates/kvs3-engine/src/verify.rs:40-90`
  - `python/kvs3/vllm_tier.py:271-328`
  - `python/kvs3/config.py:12-21, 340-355`（I-7）
  - `crates/kvs3-kvcat/src/state.rs:623-671`（改为收集复核候选）
  - `crates/kvs3-kvcat/src/api.rs:131-141`
  - 新增 `crates/kvs3-kvcat/src/tombstone.rs`（或 `verify.rs`）及 `main.rs` 后台复核任务
- **具体改动**：
  1. 定义逐键结果枚举 `KeyOutcome`，用 `u8` 序列化到 `CompletionData`/Python `Completion`：
     - `Ok=0`：完整成功；
     - `NotFound=1`：仅 HTTP 404 且 XML 错误码为 `NoSuchKey`；
     - `Corrupt=2`：完整 200 响应且达到可判定的内容校验失败（CL==row、长度/元数据/xxh3/MAC 不符）；
     - `Transient=3`：超时、5xx、408、429、SlowDownRead、连接/IO、ShortBody、Chunked、MissingContentLength、非 NoSuchKey 的 4xx/3xx；
     - `Cancelled=4`：作业截止期、drain/close、排队取消；
     - `LocalFault=5`：槽位/键非法、未就绪、breaker 打开、队列满；
     - `ConfigFault=6`：认证/IAM/NoSuchBucket/https 等配置类错误。
  2. `get.rs` 分类规则：
     - 删除“非 200/404 即 corrupt”与“ShortBody/Chunked/MissingContentLength 即 corrupt”的现有逻辑（`get.rs:105-132`）；
     - 404 解析响应 XML `<Code>`；`NoSuchBucket` 不报 absent；
     - 401/403/400/408/429/5xx 计入 breaker/告警指标，不上报 kvcat；
     - 只有完整 200 且 `Content-Length==row_bytes` 的元数据/正文校验失败才产生 `Corrupt`；
     - `VerifyReason::Parent` 按 C-14 安全子集降级为本地 MISS（记 `verify_fail:parent`，不 queue corrupt）；`Slot` 为 `LocalFault`；
     - 作业截止期、`get_timeout` 触发但作业未过期时区分 `Cancelled` 与 `Transient`；`Cancelled` 不调用 `breaker.record_error`；
     - 每次失败写 `CompletionData.outcomes[i]`；`ok` 仅 `Ok=true`；PUT 的 `exists` 视为成功、`busy/tombstoned` 不再伪装成功（C-10 最小修复）。
  3. Python `get_finished_jobs`/`_on_load_failed`：
     - 删除 `_on_load_failed` 中的 `self._eng.mark_absent(bad)`（`vllm_tier.py:319-328`）；
     - 仅保留 `cut_pos`/`decided` 失效与指标统计；Rust 已负责真正的 absent/corrupt 上报；
     - 暴露 `Completion.outcomes` 供诊断/指标使用；新增 outcome 计数的分支测试。
  4. `Engine.mark_absent` PyO3 方法删除或改为仅内部测试使用，禁止 Python 上报路径再调用；`mark_absent_key` 只负责本地 absent + 排入 `ReportBuffer`。
  5. kvcat 复核（先不墓碑）：
     - `ReportRequest.absent/corrupt` 仅登记到有界 `pending_verify`（每键去重、记录实例/时间/类型，容量上限如 4096，TTL 300 s；满时丢弃并计数，安全侧宁可漏墓碑）；
     - 后台复核任务每次取有限批次：
       - `absent`：对对象键执行 HEAD；仅 `status==404` 才墓碑；200/403/5xx/超时均拒绝并计数；
       - `corrupt`：HEAD 404 直接墓碑；HEAD 200 时执行 GET，校验状态 200、长度、`kv-ns`/`kv-key`/`kv-xxh3` 与目录存储的 `Obj` 一致且正文 xxh3 等于存储值；只有明确不一致才墓碑；GET 失败/超时拒绝并计数；
       - 复核前不持有 `namespaces` 锁；复核后用短写锁确认对象仍为 Present 再 tombstone；
     - 新增指标：`tombstone_verified_total{reason}`、`tombstone_rejected_total{reason}`、`verify_queue_dropped_total`。
  6. I-7：Python `TierConfig.parse` 与 Rust `EngineConfig::parse` 均只接受 `http://` 端点/catalog（拒绝 https）；`tools/configure.py` 保持一致的 `E_HTTP_SCHEME`；错误信息明确“未实现 TLS”。
  7. SE-4：`parse_object_key` 切片前检查 `hex_hash.len() >= 4`，并补畸形键测试。
- **验证**：引擎负向测试（503、403、超时、截止期、ShortBody、损坏对象、404 NoSuchKey）断言 kvcat 墓碑数；Python 单测覆盖所有 outcome 分支；kvcat 复核单测。
- **风险/回滚**：主要风险是复核 GET 放大读流量；通过每 tick 速率限制、队列上限、仅 corrupt 做 GET 控制。若复核性能异常，可临时将复核队列上限调低；不可回退到内联墓碑。

#### A2 GC 正确性、候选索引与 DeleteObjects 错误处理

- **问题**：C-4、EF-7、C-7
- **依赖**：A1 的“仅可信墓碑”不阻塞本包；GC 必须与 EF-7 同包上线
- **涉及文件与行**：
  - `crates/kvs3-kvcat/src/gc.rs:35-216`
  - `crates/kvs3-kvcat/src/state.rs:88-288`（`NsState` 计数/索引）
  - `crates/kvs3-kvcat/src/config.rs:99-118`（容量/EC 系数/校验）
  - `crates/kvs3-kvcat/src/dwpd.rs:242-278`（statvfs 总量）
  - `crates/kvs3-common/src/s3/mod.rs`、`http1.rs:502-544`（DeleteResult 逐键结果）
  - `crates/kvs3-kvcat/src/reconcile.rs:163-193`（消费逐键删除结果）
- **具体改动**：
  1. 物理/逻辑统一：使用物理字节 `len * EC_FACTOR`（默认 1.25，可配置并写入文档）；`target_phys=(usage-lw)*effective_total`；`to_evict=max(0,target_phys - pending_tomb_phys)`，其中 `pending_tomb_phys` 包含所有尚未 purge 的 Tomb 对象；`freed_phys` 按被淘汰对象的物理字节累加。
  2. 容量来源：`current_usage` 同时返回 usage 与 statvfs total；`effective_total = min(cfg.total_bytes if Some, statvfs_total if 可用)`；偏差 >5% 打警告；mock 测试使用配置值。
  3. 索引：
     - 每个 `NsState` 维护 `gc_index: BTreeSet<(class.order, t_access, key)>`（仅叶子 Present）和 `tomb_index: BTreeSet<(at_ms, key)>`；字段 `#[serde(skip)]`，加载后调用 `rebuild_indexes()`；
     - `insert_present`/`tombstone`/`purge`/`report` 更新索引与 `child_count`（归零即 remove）；
     - 淘汰时在一次短写锁内批量取候选（如 256 个/批），释放锁 `yield_now().await`，再继续；O(N) 全表扫描降为 O(log N) 更新/取出。
  4. 时序：每个 tick 都重新评估 `ew/hw` 写开关；`tomb_index` 按传入 `now_ms`（生产为 `real_now_ms()`）弹出到期项；不使用 tick 开始时刻重复判定本 tick 新墓碑。若测试需要模拟时间，继续使用可注入 `now_ms`。
  5. DeleteObjects：
     - `DeleteResult` 增加 `errors: Vec<DeleteError{key, code}>`；请求保留 `Content-MD5`，解析 `<Deleted>` 与 `<Error>`，不使用忽略错误的字符串 find；
     - GC 只 purge `deleted` 中的键及 `Error.Code=="NoSuchKey"` 的键；其余保留 Tomb、计入 `delete_errors`，下个 tick 重试（可加简单退避计数，不做无界爆发）；
     - `reconcile` 同步改用逐键结果，不因 HTTP 200 直接清空整批。
  6. 补测试：连续 12 个 tick（now=0..60000）灌入 1 万/10 万对象，断言累计墓碑物理字节不超过 target + 容差的合理范围；验证 pending 扣除、索引一致性、部分删除错误不会 purge。
- **风险/回滚**：索引失配风险高；所有修改入口统一走 helper，并加随机化操作一致性测试（insert/tombstone/purge/access 后重建索引对比）。保留旧 `gc.rs` 单 tick 语义测试作回归。

#### A3 fenced 权重 epoch、启动顺序与 ns 状态切换

- **问题**：C-3、C-15、C-16
- **依赖**：A4 的锁顺序（epoch 持久化与启动读取也涉及 kvcat）、A1 的启动失败处理
- **涉及文件与行**：
  - `crates/kvs3-kvcat/src/state.rs:445, 822-839`
  - `crates/kvs3-kvcat/src/snapshot.rs:15-57, 76-148`
  - `crates/kvs3-kvcat/src/main.rs:96-99, 164-187`
  - `crates/kvs3-kvcat/src/api.rs:21-56, 194-200`
  - `crates/kvs3-kvcat/src/admin.rs`
  - `crates/kvs3-engine/src/lib.rs:605-686, 466-500, 943-970, 1236-1251, 1355-1357`
  - `crates/kvs3-engine/src/config.rs:161-177`
  - `crates/kvs3-common/src/ns.rs:51-55`
  - `python/kvs3/namespace.py:51-92`
  - `python/kvs3/vllm_tier.py:114, 333-340`
- **具体改动**：
  1. kvcat epoch 持久化：在 `kvcat_meta_bucket` 写 `kvcat-meta/_epoch.json`（`{"epoch": n}`）。
     - 启动时先 `load_all_persisted`，读取 `_epoch.json`；若为 404，从已加载命名空间 descriptor 的 `weights_epoch=fenced:N` 取最大值；若读取出错则启动失败/不对外 ready；
     - `bump_epoch` 改为 async：先以条件写/正常 PUT 持久化新 epoch，成功后再更新内存并返回；持久化失败返回 503，内存不变；
     - 新增 `GET /v1/epoch`（数据面鉴权），返回当前 epoch；heartbeat 仍返回 epoch/epoch_ok。
  2. ns_id 排除 `none_hash_fp`（C-15）：`ns_id_from_fields` 计算前移除顶层 `none_hash_fp`；Python `Namespace` 继续保持其不参与 ns 字段哈希；`recompute_for_epoch` 只替换 `weights_epoch`（并确保剔除 none_hash_fp 后计算）。
  3. 引擎状态机（fenced 配置）：
     - `initial_init` 在 fenced 配置下先从 kvcat `GET /v1/epoch` 取当前 epoch；失败时不走 S3 回退、不 ready，按退避重试；
     - 取到 epoch 后 `recompute_for_epoch`，再 fetch snapshot/register，成功后设置 `local_epoch`；启动过程中初始 `fenced=true`（禁读写），完成 register 后才解除初始栅栏；
     - heartbeat 规则：
       - `r.epoch > local_epoch` 且 `ctrl.fenced==true`：允许 adopt：重置 Presence、seq、report buffer、pending_publishes、frontier_counts，重新计算 ns、register、fetch snapshot、apply_snapshot，再清 `fenced=false`、`stale_epoch=None`；
       - `r.epoch > local_epoch` 且 `ctrl.fenced==false`：不 adopt，设置 `stale_epoch=Some(r.epoch)`，`read_ready/write_ready` 为 false（只 MISS、禁写），等待自身 `drain_jobs` 置 fence；
       - `r.epoch < local_epoch`：保持 fenced/stale 并告警，不回退、不复用旧 ns；
     - `drain_jobs` 对 fenced 配置仍置 `fenced=true`；只有 epoch 变化可在后续 heartbeat 解除；
     - ns 切换时清空旧 Presence 而不是 `retain`（修复 C-16）；PUT 作业捕获开始时的 ns_id，若完成时当前 ns 已变化则丢弃 publish（计入指标），避免旧路径对象发布到新 ns。
  4. 加测试：调用/不调用 `verify_nonehash` 后同 epoch recompute 结果一致；bump 持久化失败不前进；kvcat 重启后 epoch 不归零；fenced 实例未 drain 不 adopt、drain 后 adopt；ns 切换清空 presence/旧 publish。
- **风险/回滚**：epoch 元数据丢失是高风险场景；启动时若 `_epoch.json` 缺失必须从持久化 descriptor 推导并立即补写，禁止从 0 直接继续 fenced 部署。回滚需同时回退 kvcat/engine 二进制，避免新旧协议混跑。

#### A4 kvcat 鉴权与锁顺序

- **问题**：SE-1、C-5
- **依赖**：A3（admin bump 需要管理员凭据）；A1（report 不再内联墓碑）
- **涉及文件与行**：
  - `crates/kvs3-kvcat/src/config.rs:3-5, 42-46, 99-118`
  - `crates/kvs3-kvcat/src/api.rs:21-56, 58-56, 194-207`
  - `crates/kvs3-kvcat/src/state.rs:623-671, 724-808`
  - `crates/kvs3-engine/src/kvcat_client.rs:29-50, 104-113`
  - `crates/kvs3-engine/src/config.rs:168-177`
  - `crates/kvs3-engine/src/lib.rs:329-421, 466-500`
  - `python/kvs3/config.py:16-21, 52-57, 301-480`
  - `deploy/kvcat/kvcat.toml`、`deploy/vllm/*.json`、`docs/*`
- **具体改动**：
  1. 引擎配置新增 `catalog_token_file`（默认无；真实部署设为 `/etc/kvs3/catalog.token`）：
     - Python `TierConfig.parse` 校验文件常规、0600、属主；读取 token 后由 Rust `KvcatClient` 在每个请求加 `Authorization: Bearer <token>`（不在日志/错误中打印）；
     - 支持环境变量作为测试/开发后备时必须显式，文档注明生产用文件。
  2. kvcat 配置新增 `admin_token`、`insecure`（默认 false）：
     - `auth_token` 与 `admin_token` 均缺失且 `insecure=false` 时 `Config::validate` 直接拒绝启动；
     - 数据面路由（snapshot/delta/claim/publish/report/register/heartbeat/epoch）用 `auth_token`；admin 路由（flags/bump/retire）用 `admin_token`；`/v1/healthz` 保持公开，`/metrics` 走数据面鉴权；
     - token 比较改为常量时间实现；两 token 同时配置时要求不同；
     - 默认 `listen` 从 `0.0.0.0:7070` 改为 `127.0.0.1:7070`，部署模板改为内网/占位地址。
  3. 修复 C-5：统一加锁顺序，禁止嵌套：
     - `report()` 在释放 `namespaces` 写锁后再更新 `instances`；`heartbeat()` 先读取 `ns_flags` 并释放 namespaces 读锁，再获取 `instances` 写锁；新复核/清理路径同样遵守“先 namespaces，释放后再 instances/pending_verify”；
     - 加并发压力单测：多线程循环 heartbeat/report，超时断言不挂死。
  4. 测试夹具：`tests/support/harness.py`、`tests/env/tier1.sh` 的测试 kvcat 用 `insecure=true` 保持旧测试兼容；另加鉴权专项测试覆盖 401/403、数据 token 不能调 admin、错误 token 引擎不 ready。真实部署必须配置 token，禁止生产 `insecure=true`。
- **风险/回滚**：配置不兼容；提供迁移文档和 `insecure=true` 仅测试逃生口。真实机先备份旧 config，失败可恢复旧 config/二进制，但旧 config 不应继续用于生产。

#### A5 熔断器、半开探针与样本语义

- **问题**：C-6、EF-10（移除每样本全量排序/最小样本 p99 问题）
- **依赖**：A1 的 outcome 分类；A4 的 register/锁；A3 的 ns/epoch
- **涉及文件与行**：
  - `crates/kvs3-engine/src/breaker.rs:44-106`
  - `crates/kvs3-engine/src/lib.rs:246-274, 764-802, 276-319`
  - `crates/kvs3-engine/src/get.rs:94-103, 151-163`
  - `crates/kvs3-engine/src/put.rs:144-164`
  - `crates/kvs3-kvcat/src/api.rs:143-162`、`state.rs:681-722`
  - `deploy/iam/instance-policy.json`
- **具体改动**：
  1. Breaker 改为读写分离：`read_breaker` 与 `write_breaker`；`is_read_ready` 只查读，`is_write_ready` 查读+写（或仅写按访问语义明确）；GET 只记录读 breaker，PUT 只记录写 breaker；`stats()` 同时返回 `breaker_state`、`write_breaker_state`。
  2. 样本结构改为 10 个 1 秒桶 + 固定对数延迟直方图，O(1) 更新；错误率至少 20 样本判定，p99 至少 100 样本才判定（避免小样本最大值）；移除每样本 `Vec` 排序。
  3. 截止期/取消/本地槽位错误不记 breaker；非 404 4xx、传输/5xx 记 breaker；PUT 成功按单键网络耗时记录 `record_success`，失败按单键 attempt 耗时记录（不再用整个作业累计时间）。
  4. 半开探针：
     - kvcat `register` 成功时把 descriptor 写入模型桶 `_ns/<ns_id>.json`（通过 kvcat 的 S3 客户端，带超时；失败则 register 返回 503/重试，保证探针对象存在）；IAM 保持实例对 `_ns/*` 的 Get，kvcat 对 `_ns/*` 有 Put；
     - `timer_loop` 对 HalfOpen 的读/写 breaker 执行 HEAD `_ns/<ns>.json`，仅 `status==200` 成功；传输错误/5xx/403 失败；不再依赖“只在 kvcat 注册失败才写”的对象；
     - 探针成功后对应 breaker 回到 Closed；保留 HalfOpen 数据面禁止触发新的样本（避免再次误判），如需额外真实 GET 探针可作为后续增强。
  5. `stats()`/Python `_ready_denial_label` 同时识别读/写 breaker 状态。
- **风险/回滚**：`_ns` 写失败会导致熔断无法恢复；register 将其作为注册成功条件，测试覆盖 PUT 失败重试；若 kvcat S3 权限缺失，启动/注册显式失败而不是静默 ready。

#### A6 drain/close 生命周期、槽位生命周期与写侧在途字节

- **问题**：SA-1、SA-2、SA-3（最小）、C-12
- **依赖**：A1 outcome；A5 breaker 分类；A4/C-5 锁顺序
- **涉及文件与行**：
  - `crates/kvs3-engine/src/lib.rs:804-868, 1281-1382`
  - `crates/kvs3-engine/src/get.rs:35-51, 165-202`
  - `crates/kvs3-engine/src/put.rs:18-202`
  - `crates/kvs3-engine/src/slots.rs:24-93`
  - `crates/kvs3-engine/src/budget.rs:13, 25-162`
  - `python/kvs3/vllm_tier.py:161-169, 330-356`
- **具体改动**：
  1. 引入调度状态（`Accepting` / `DrainingCancel` / `DrainingDrain` / `Closing` / `Closed`）或等价原子状态：
     - `drain(cancel_queued=true)`：停止接受新提交；取消排队作业并以 `Cancelled` 完成、清理 pending write；运行中的 GET 在下一对象前停止、PUT 在下一键前停止；等待 `active_jobs==0` 才返回，**取消 21 秒硬上限**；
     - `drain(cancel_queued=false)`：不再接受新提交，但允许已有队列继续派发直至清空并等待全部完成；
     - drain 结束后恢复 `Accepting`（fenced 配置仍由 `fence()` 保持权重栅栏）；
     - `close`：置 Closing，先等待 active_jobs==0（或用 drain 同逻辑），再 `shutdown_timeout`，清空 `rt_handle`；关闭后调用 drain/接口返回错误而非 panic。
  2. PUT 作业有界：`job_deadline = start + put_timeout_ms`；claim/publish/`put_sem.acquire`/每次 HTTP 尝试都使用剩余 deadline；`put_sem` 必须 `timeout_at`；503 重试受 job_deadline 限制；作业内先拿 `put_sem` 再做槽位读取/发送（与 B2 对齐）。
  3. C-12：`submit_put` 按 `n*row_bytes` 增加 `inflight_write_bytes`，完成/取消/失败用 RAII guard 扣减；写侧 active job 上限与队列限制；使 Python L5 `max_pending_bytes` 真正生效。
  4. 槽位安全：
     - `SlotRegion` 去掉 `Copy`，改由 `Arc<SlotRegion>` 或受保护的 guard 使用；`start` 接收 buffer 长度参数并校验 `rows * row_bytes <= len`；
     - Python `start_background_init` 保存 `memoryview` 导出（自 tier 生命周期持有），`shutdown()` 先 `drain_jobs()` 再 `close()`，最后释放导出；
     - 引擎 close 等 active_jobs==0 后才释放 runtime，保证 vLLM munmap 前无槽位访问；
     - 作业任务使用 RAII completion guard，确保 panic/取消也 push 失败完成并递减 active_jobs；关键 FFI 入口将 panic 转为 PyRuntimeError；锁中毒尽量 `into_inner`。
  5. `await_releases` 保留真实等待语义：无 deferred token 时立即返回；有 token 时等待对应释放队列清空（当前 RDMA 未实现，写测试锁定行为）。
- **风险/回滚**：drain 可能因作业内部 bug 挂住；通过所有作业 deadline、put_sem/HTTP/claim/publish 超时上限、测试中短超时覆盖，避免无限等待。回滚需同时回退 Python/Rust，槽位导出生命周期不能半新半旧。

---

### Phase B：高价值 P1 / 安全问题

#### B1 kvcat 快照/增量日志/发布流水线与状态治理

- **问题**：EF-8、I-9、C-8、EF-12、ST-1、ST-2、C-9（安全子集）
- **依赖**：A2（GC/state）、A3（epoch/ns）、A4（锁/token）、A5（register）
- **涉及文件与行**：
  - `crates/kvs3-kvcat/src/state.rs:125-288, 483-671`
  - `crates/kvs3-kvcat/src/snapshot.rs:15-148`
  - `crates/kvs3-kvcat/src/main.rs:96-187`
  - `crates/kvs3-kvcat/src/gc.rs:141-216`
  - `crates/kvs3-kvcat/src/reconcile.rs:63-265`
  - `crates/kvs3-engine/src/lib.rs:182-192, 366-389, 553-603, 688-747`
  - `crates/kvs3-engine/src/put.rs:167-187`
  - `crates/kvs3-engine/src/config.rs`、`python/kvs3/config.py`（catalog_meta_bucket/超时）
  - `crates/kvs3-common/src/s3/http1.rs`（删除 XML 已完成于 A2）
- **具体改动**：
  1. I-9：`TierConfig`/`EngineConfig` 新增 `catalog_meta_bucket`（默认 `kvcat-meta`），`fetch_snapshot` 回退 bucket 使用该字段；kvcat 写入端与文档/IAM/模板同步。快照请求超时独立（如 `catalog_snapshot_timeout_ms` 默认 15s），delta/claim 等仍短超时；410 失败设置 `catalog_down_start`、记录日志并指数退避，不静默冻结。
  2. EF-8：
     - `/snapshot` 与持久化重建拆成“锁内克隆 keys/seq → 锁外排序/Fuse16/base64 → 短写锁安装”；缓存快照满足 `snap.seq` 仍在 delta 日志窗口内时直接返回缓存（可略旧，引擎用 delta 补齐），避免每次请求在全局写锁内重建；
     - 后台每 5 分钟持久化前重建缓存；无缓存或缓存已超出日志窗口时异步重建；
     - delta 日志容量从 1200 提高到受控上限（如 100000 条），`publish`/`retire`/GC 批量删除/`reconcile` 合并为一次 `append_delta`，避免每个对象一条日志；必要时记录日志最老 seq 供 410；
     - `Fuse16` 段长暂时保持现有格式（不做非 2 次幂格式变更）。
  3. C-8/EF-12：
     - PUT 作业不再同步等待 `publish`：成功对象先进入 `pending_publishes`（带 ns 校验/切换时丢弃），随后立即 push completion；
     - `report_loop` 按 ≤256 条或 ≤256 KiB 分块发送，失败指数退避、不每 tick 整批重发；积压按条数/字节上限（如 4096 条/4 MiB）丢弃并计数，依赖 reconcile 收编泄漏对象；
     - report 失败时保留/回填 absent/corrupt 证据与 frontier（有界），避免静默丢失；
     - kvcat `/publish` 显式 `DefaultBodyLimit`（如 2 MiB）并对批量 publish 合并一条 delta；413 时客户端按分片重试。
  4. ST-2：
     - `publish` 成功后删除对应 claim；GC tick 清扫过期 claim；`claims` 不再持久化（`#[serde(skip)]`）；
     - `child_count` 降为 0 时 remove，purge 清理自身计数；
     - 清理长期无心跳实例（如 >5 分钟）；`frontier.reqs` 只保留最多 2 个不同 req id（满足 ≥2 判定即可），frontier TTL 清理由 GC tick 处理而非每次 report 全表 retain；
     - `snapshot_build_seconds`/`reconcile_seconds` 改为计数器+sum 或有界，避免 Vec 无界。
  5. ST-1：
     - 引擎 presence 增加周期/阈值压缩：每 10 分钟或 `adds+removes > 200_000` 时通过 delta_loop 重拉缓存快照并 apply，使本地集合有界；`frontier_counts` 增加更新时间并按 6h TTL 清理；`stats()` 导出各表大小；
     - 依赖 B1 的快照缓存与更长 delta 日志，避免压缩引入 410。
  6. C-9 安全子集：
     - `reconcile` 跳过已有 Tomb 对象，不收编 Tomb；HEAD 仅 404 视为 invalid，其他非 200 跳过并记录；使用 A2 的逐键删除结果，仅 purge Deleted/NoSuchKey；
     - kvcat S3Store 增加请求超时（如配置 `s3_timeout_s` 默认 30s）；启动时 load 持久化状态/epoch 后先 `bind` 监听，将 `reconcile_all` 放到后台任务，避免启动期间完全不可用；healthz 可及时响应；保留单测覆盖。
- **风险/回滚**：快照 stale + delta 窗口是核心不变量；测试必须覆盖“返回旧快照后 delta 能补齐且不 410”。若日志放大导致内存问题，降低上限并至少覆盖持久化周期；不得再回退 1200 条。发布异步化改变时序，需在真实机确认 vLLM store completion/backpressure 正常。

#### B2 零拷贝 GET/PUT 数据面

- **问题**：ZC-1、ZC-2、ZC-3、ZC-4、ZC-5
- **依赖**：A6（drain/close/槽位生命周期）；A1（错误分类）；A5（breaker）
- **涉及文件与行**：
  - `crates/kvs3-common/src/s3/http1.rs:189-297, 362-484`
  - `crates/kvs3-common/src/s3/mod.rs`
  - `crates/kvs3-common/src/xxh3.rs`
  - `crates/kvs3-engine/src/get.rs:18-169`
  - `crates/kvs3-engine/src/put.rs:75-136`
  - `crates/kvs3-engine/src/slots.rs:68-93`
  - `crates/kvs3-engine/src/verify.rs:40-90`
- **具体改动**：
  1. 拆分 HTTP 响应头/正文读取：新增响应流/`get_into` 路径（保留普通 `get` 供 kvcat 快照/小对象使用）：
     - 先只读响应头并处理 8 KiB 预读 body 前缀；不分配完整 body；
     - 在写槽位前校验 status==200、无 chunked、`Content-Length==row_bytes`、`kv-ns/kv-key/kv-parent`、`kv-xxh3` 格式与 MAC（若启用，MAC 可基于头部 xxh3 前置校验）；
     - 头校验失败按 A1 分类（不可读状态/长度不符不写槽位；仅完整 200 的元数据/正文校验失败才 Corrupt）；
     - 校验通过后把预读前缀拷入槽位，再循环 `read` 到 `slot[off..row_bytes]`，每次读取后立即 `Xxh3::update`，单次读块限制 1–4 MiB 控制 poll 时长；
     - 恰好读满后比对流式 digest 与 `kv-xxh3`；失败按 Corrupt；连接仅在完整消费后放回池，错误/中断关闭连接；
     - 连接池首次 stale 错误仍只丢弃该连接并在新连接重试（EF-14 一并调整）。
  2. `get.rs`：`fetch_one` 使用 `get_into` 直接写入 `slot_mut`，不再 `verify_get` 后 `write_slot`；`SlotRegion` 增加受控 `slot_mut`（仅在本作业独占槽位且持有 Arc guard 时调用）；不再预分配 body Vec，不再单独整对象 xxh3。
  3. `put.rs`：先拿 `put_sem`，再 `slot_slice(slot)` 借用槽位，直接对切片计算 xxh3 并传给 `s3.put`；去掉 `read_slot().to_vec()`；发送期间槽位 pin 由 vLLM 契约保证，drain/close 等待确保安全。
  4. 失败/取消安全：future 被截止期/drain 丢弃后不再继续写槽位；失败上报只来自完整结果；在 A6 的 active_jobs 等待保护下，vLLM 不会在作业完成前复用槽位。
  5. 测试：本地 TCP mock 服务覆盖 header 预检、流式读取、超长/过短/截断、错误体、连接池复用；槽位边界/未写保护；流式 xxh3 与旧实现已知向量一致；Zero-copy 前后 e2e 校验字节一致。
- **风险/回滚**：这是核心数据路径中风险最高的一项；保留旧 `get`/`read_slot` 单元测试作参考，B2 单独 commit，若真实机出现校验/竞态问题可在 A6 之后单独回退 B2，不影响 P0。不得在 A6 未完成时提前启用 B2。

#### B3 调度与预算修复

- **问题**：EF-1、EF-2、EF-3、EF-4、EF-5、EF-6
- **依赖**：A6（drain/active job）、B2（零拷贝降低单对象 CPU 后再调并发）；EF-5 依赖 A4/A3 heartbeat
- **涉及文件与行**：
  - `crates/kvs3-engine/src/presence.rs:69-120`
  - `crates/kvs3-engine/src/lib.rs:246-260, 804-868, 1037-1090, 1104-1216`
  - `crates/kvs3-engine/src/get.rs:28-83, 165-202`
  - `crates/kvs3-engine/src/budget.rs:25-162`
  - `crates/kvs3-engine/src/config.rs:1-140`
  - `crates/kvs3-kvcat/src/state.rs:724-808`
  - `python/kvs3/policies.py:59-98, 144-245`
  - `python/kvs3/config.py`（`write_burst_s` 等）
- **具体改动**：
  1. EF-1：
     - `Presence` 查询改为 `&self`（`is_absent`/`maybe_present`/`maybe_present_for_write`/`absent_count` 按时间检查单条 TTL，不做全表 retain）；新增显式 `prune_absent(now)`，仅在 `timer_loop` 每秒调用；
     - `lib.rs` PyO3 查询使用 `presence.read()`；`contiguous_present` 一次读锁、循环前释放 GIL（`py.allow_threads`），只对 `keys[start..]` 检查；
     - absent 集合容量上限（如 65536），满时 prune 后丢弃新写入并计数；C-1 修复后 absent 规模应显著下降。
  2. EF-2：
     - `QueueState` 增加 `active_read_jobs`/`active_write_jobs`；dispatcher 限制活跃读作业数 `max(1, ceil(max_inflight_reads/K_WAY))`（默认 4），活跃写作业数 ≤ `max_inflight_puts`；
     - 读队列非空或活跃读作业非空时不派发写作业（维持严格读优先）；队列 1024 上限保持；
     - SRPT 继续基于 `sched::priority`；记录/更新排队作业剩余字节，避免仅微秒级排序；新提交在 draining 时按 A6 失败处理；
     - 准入用的在途读字节新增 `pending_read_bytes`（含排队/活跃未完成字节），Python `ReadPolicy.admit` 改用 `inflight_read_bytes + pending_read_bytes`。
  3. EF-3：
     - `run_get_job` 从 `join_all` 批次改为 `FuturesUnordered`/`buffer_unordered(K_WAY)` 滑动窗口：完成一个对象立即补下一个，取消批屏障；drain/deadline/breaker 打开后不再补发新对象，剩余键标为 `Cancelled`；
     - 在 B2 后单对象 CPU 已大幅下降，仍保持一个作业单 tokio task 执行，但不再有批内慢对象拖住整批。
  4. EF-4：
     - `q_max = max(b_share, K_WAY * row_bytes as f64)`（若 grant 很低至少允许 K_WAY 行推进）；`b_share` 为 0/不可达时按 `link/fleet_size` 回退；
     - `ReadGuard::drop`、`sample_tick`、`on_heartbeat_ok` 使用 `notify_waiters()`；
     - `fetch_one` 改为先预留预算字节（RAII guard），再以 deadline 获取 `get_sem`；等待失败则释放预留；避免等待者长期占用许可冻结路径。
  5. EF-5：
     - 引擎 heartbeat 的 `read_demand` 不再恒为 `link_bytes_per_s`：若 `QueueState` 有排队/活跃读作业上报 `link_bytes_per_s`，空闲上报 `0`；kvcat `weighted_max_min` 自然只给有需求实例分配（多实例共享）；
     - `Budget::b_share`：reachable 且 grant>0 时使用 grant，不再与受需求限制的 EMA 取 min；grant==0 且新请求刚到达时回退 `link/fleet_size` 允许进入，下一次 heartbeat 获得真实 grant；EMA 仅保留观测/统计；
     - heartbeat/kvcat 清理失活实例，避免空闲实例永久参与分母（ST-2 联动）。
  6. EF-6：
     - Python `WritePolicy.plan` 中 L5 令牌不足只截断当前作业（`break`），**不设置 `store_frontier_ok=False`**；L3 仅对真正缺父闭锁；下一作业可从已写父块继续；
     - 引擎/配置增加写令牌桶突发 `write_burst_s`（默认 4s，容量 = rate × max(1, burst_s)）；同步修订 dev-plan/FINAL_PLAN 中 L5 规则和配置文档；
     - 保持 `inflight_write_bytes`/`max_pending_bytes`（A6 已修）与按作业截断的语义一致。
  7. 测试：absent 2 万条下 2048 键 lookup 不出现 O(N) 全表扫描；dispatcher 并发上限/读优先/队列；滑动窗口无批屏障；Q_max 不低于 K_WAY 行且释放唤醒；单活跃实例在多实例中拿到接近全链路 grant；写链令牌不足后下一作业可继续。
- **风险/回滚**：EF-2 严格读优先可能使写作业在持续读压下饥饿；保留写作业 deadline/队列上限并监控，必要时后续加写老化阈值（本轮不引入复杂抢占）。EF-5 改变份额反馈，需真机观测读准入与 write 背压指标；可单独回滚 B3 的某个子提交。

---

### Phase C：契约、资源、构建与部署清理

#### C1 vLLM 0.35 属性、绑核/连接池、构建与部署模板

- **问题**：I-4、I-5、EF-13、EF-14、BD-1、I-10、I-8（部署侧）、I-3（模板）、SE-5（文档）
- **依赖**：A4/B1 的新配置字段、A5 register
- **涉及文件与行**：
  - `python/kvs3/vllm_tier.py:63-113, 130-145, 186-226, 391-401`
  - `python/kvs3/config.py:16-21, 226-300`
  - `crates/kvs3-engine/src/lib.rs:988-1027`
  - `crates/kvs3-common/src/s3/http1.rs:46-63, 113-180, 340-354`
  - `deploy/vllm/*.json`、`deploy/kvcat/kvcat.toml`、`deploy/rustfs/*`、`deploy/iam/*`、`deploy/README.md`
  - `pyproject.toml`、`.gitignore`、`deploy/docker/*`、`tests/conftest.py`、`tests/mock_vllm`（必要字段）
- **具体改动**：
  1. I-4/I-5：
     - `tp_size` 从 `offloading_spec.config.parallel.tp_size` 读取；`mla_single_copy` 从 `getattr(offloading_spec, "replicated_layout", False)`；`instance_id` 优先 `config.engine_id`（vLLM 0.35 唯一 uuid），回落旧属性/`inst-{id}`，并在布局日志打印；
     - `_resolve_tokens_per_chunk` 优先使用实际 `groups` 的 `tokens_per_block*blocks_per_chunk`（若各组不一致则明确报错/降级，不能静默算错）；同步更新 `docs/model-adaptation.md` 和 mock/vLLM 测试夹具的 spec 字段。
  2. EF-13：`Engine.start` 不再对调用线程 `sched_setaffinity`；改为 `rt_builder.on_thread_start` 给每个 kvs3-io worker 绑定 `io.cpu_list` 中的核（可用原子序号轮转分配，失败打日志/计数），不修改 EngineCore 主线程；测试/文档给出 `/proc/<pid>/task/*/status Cpus_allowed_list` 检查步骤。
  3. EF-14：`S3Store` 使用 `cfg.io.connections` 设置 `HttpClient::new(max_idle)`（至少 `max_inflight_reads + max_inflight_puts`）；连接池出错只丢弃当前失败连接并换新重试，不清空该 host 全部健康空闲连接；设置 SO_KEEPALIVE/文档建议 `tcp_slow_start_after_idle=0`。
  4. BD-1：`git rm --cached python/kvs3/_native.abi3.so`，`.gitignore`/`.dockerignore` 忽略 `python/kvs3/_native*.so`、`dist/`；`requires-python` 改为与 `abi3-py312`/vLLM 0.35 一致的 `>=3.12,<3.15`；测试前统一 `maturin develop` 或在 wheel 环境运行，`tests/conftest.py` 对缺少/旧 native 给出明确错误；不提交预编译二进制。
  5. I-10 / 部署：
     - `obj-baseline.json` 删除 `client: "nixl-obj"`（vLLM 0.35 不接受），`access_mode` 文档明确 baseline 读写验证需 `readwrite`；
     - `rustfs.service` 的 `ExecStart` 改为 `/usr/local/bin/rustfs server`，避免位置参数覆盖 `RUSTFS_VOLUMES`；
     - `bucket-init.sh` 检查 curl >=8.0 或显式补 `x-amz-content-sha256`；去掉吞错误的 `|| true`，对 create-bucket/durability/etag 校验 HTTP 状态并回读确认；默认桶列表补 `kv-baseline`（或文档说明 KVS3_BUCKETS）；
     - I-8 部署侧：生产模板不默认启用 lockless 兼容桶（清空 `RUSTFS_LOCKLESS_CACHE_BUCKETS` 或注释推荐普通桶），去掉 KV 桶上的 30 天过期规则，改由 kvcat reconcile 防泄漏；文档写明 claim 并发写/普通桶前提；
     - `instance-policy.json` 增加 `_ns/*` 的 `s3:PutObject`（S3 注册回退）并保留 Get；kvcat 策略与 meta bucket 参数化一致；
     - `kvcat.toml`/所有 `deploy/vllm/*.json` 加 `catalog_token_file`、`catalog_meta_bucket`；backpressure 模板按 I-3 调整到接近 vLLM 默认（如 `high_water_s=0.05, low_water_s=0.025`）并注明需实测标定；
     - 文档去除内网 IP/主机名/默认管理员口令（SE-5），脚本缺少管理员口令时退出；`Credentials` 手写 Debug 隐去 secret。
  6. 文档同步：`dev-docs/vLLM-KV-FINAL_PLAN.md`、`dev-docs/kvs3-dev-plan.md`、`docs/{config-reference,install-deploy,ops-runbook,protocol,architecture,model-adaptation}.md`、`deploy/README.md`、`deploy/docker/README.md`；覆盖失败上报契约、L5 规则、drain 契约、Q_max 下限、auth/token、epoch 持久化、GC 公式/索引、snapshot 语义、I-7 https、I-8 普通桶、RDMA 未实现等。

---

## 3. 关键设计决策

### 3.1 错误分类与墓碑规则

- **Rust 负责唯一权威上报**：Python 不再调用 `mark_absent`；Rust `get.rs` 根据 `KeyOutcome` 决定本地 absent 与上报。
- **只有两类不可逆墓碑来源**：
  1. `404 NoSuchKey`（404 但错误码为 `NoSuchBucket`/无 XML/403 一律不上报）；
  2. 完整 200 响应且内容校验失败：`Content-Length==row_bytes` 且非 chunked，验证 `kv-ns/kv-key/kv-xxh3/kv-mac` 或正文长度/xxh3 失败；`VerifyReason::Parent` 仅本地 MISS（C-14 安全子集），`Slot` 本地故障。
- **瞬时错误绝不上报**：截止期、`get_timeout`、drain/close、连接拒绝、ShortBody、Chunked、MissingContentLength、5xx、408/429/SlowDownRead、普通 4xx 均为 `Transient/Cancelled`；计入 breaker/metrics（截止期取消除外）。
- **配置类错误**：401/403 认证/IAM、NoSuchBucket、https 误配记 `ConfigFault`，触发 breaker/告警，不 tombstone；需要重启/修正配置，本轮不做动态凭据刷新。
- **kvcat 复核**：报告先入有界证据队列，后台异步复核；absent 用 HEAD 404 确认，corrupt 用 HEAD 404 或 GET 正文/元数据校验确认；无法复核时保留对象（安全优先），并导出 verified/rejected 指标。
- **Design 文档同步**：删除“全部失败键 mark_absent”的矛盾表述，明确部分成功、deadline 截断不上报；报告协议增加 outcome/复核说明。

### 3.2 GC 公式与索引

- 所有容量与释放量统一为物理字节：`physical = logical * EC_FACTOR`；
- `effective_total = min(configured_total, statvfs_total)`，禁止配置明显大于实际卷时继续按大总量计算；
- `target = (usage - lw) * effective_total`；
- 已 tombstone 未删除的物理字节计入 `pending_tomb_phys`，本轮新增淘汰量 `max(0, target - pending_tomb_phys)`；
- `gc_index` 按 `(class.order, t_access, key)` 选叶子；`tomb_index` 按 `at_ms` 弹出到期删除；
- 删除阶段每批 ≤1000，解析逐键 `<Deleted>/<Error>`；只 purge 确认删除或 `NoSuchKey` 的键；失败保留 Tomb 下轮重试；
- 每个 tick 重新评估 `ew/hw` 写开关；GC 与删除分离但仍同 tick 执行，分批释放锁和 `yield`。

### 3.3 fenced epoch/栅栏状态机

- **kvcat**：epoch 持久化到 meta 桶 `kvcat-meta/_epoch.json`；bump 先落盘后生效；启动从持久化状态/descriptor 推导最大 epoch；`GET /v1/epoch` 供引擎初始化读取；只允许单调递增。
- **引擎**：
  - 启动（fenced 配置）先从 kvcat 取 epoch → 计算 ns → snapshot/register → 才 ready；kvcat 不可达时不使用 S3 回退；
  - `fenced`：权重更新栅栏，drain 后置位，只有 epoch 变化才解除；
  - `stale_epoch`：未 drain 时发现更高 epoch，立即 MISS-only + 禁写，不 adopt；
  - adopt 时原子重置 Presence、seq、report buffer、pending_publishes、frontier_counts，并重新 register/snapshot；旧 ns 的 PUT publish 丢弃；
  - ns_id 不含 `none_hash_fp`，修复 C-15 分裂；旧 ns 不自动 retire，可由运维/GC 处理，文档说明。

### 3.4 鉴权与锁顺序

- 引擎 `catalog_token_file`；kvcat 数据 token + 独立 `admin_token`；`insecure=true` 仅测试/显式。
- token 比较常量时间；默认监听 `127.0.0.1`；healthz 公开，其余（含 metrics）鉴权；admin 路由与数据路由分离。
- kvcat 锁顺序：**禁止持有 `instances` 时取 `namespaces`**；需要两者时先短持 namespaces 取/改状态并释放，再取 instances；`pending_verify` 不嵌套在 namespaces 内；写压测单测验证。

### 3.5 熔断器与探针

- 读/写 breaker 分离；GET/PUT 分别记录；成功/失败按单次请求/单键耗时采样；
- 10×1s 桶 + 固定直方图 O(1)，错误率 ≥20 样本，p99 ≥100 样本；
- 截止期/取消不记录错误；
- 半开探针 HEAD `_ns/<ns>.json`，由 kvcat register 保证对象存在；仅 200 成功；403/5xx/超时失败重开；探针对象不再依赖 `_ns` 回退写入。

### 3.6 drain/close 与槽位生命周期

- `drain` 返回条件 = 队列清空 + `active_jobs==0`；取消所有硬编码 21s 上限；所有作业有 deadline，drain 可以等真实完成；
- 新提交在 drain 期间以 `Cancelled` 完成；运行中作业在对象/键边界停止，不中止正在进行的槽位访问；
- PUT job deadline 覆盖 claim、`put_sem` 等待、HTTP 尝试、503 重试、publish（publish 移出关键路径后不阻塞）；
- `close`：先等 active_jobs==0，再 shutdown runtime；Python 持有 buffer 导出直到 close 返回后释放；`start` 校验区域长度；
- `SlotRegion` 去 `Copy`，改 Arc/guard；RAII completion 防止 panic 丢完成；`await_releases` 保留真实契约。

### 3.7 是否纳入零拷贝与调度

- **纳入 ZC-1..5**：在 A6 后实施；GET 先验头部、直写槽位、边收边流式 xxh3；PUT 拿许可后直接借用槽位切片并计算 xxh3/发送；目标是去掉 body Vec、扩容、二次 memcpy 和 DRAM 二次扫描。
- **纳入调度/预算 EF-1..6**：EF-1 只做 absent 读路径/定时清理与 GIL 释放；EF-2 采用有界活跃 job + 严格读优先 + SRPT，不做完整中心对象调度；EF-3 采用 K_WAY 滑动窗口，不做 per-object spawn 架构；EF-4 做 Q_max 下限/唤醒/预留顺序；EF-5 用“空闲 0、有读工作上报 link”的工作守恒需求 + grant 优先；EF-6 去掉永久闭锁并扩大写桶突发。
- **不纳入 ZC-6/7、Python 批量 FFI、完整分片锁**，避免本轮无法验证的跨层重构。

### 3.8 快照/增量/发布

- 快照缓存允许略旧，但必须满足“快照 seq 仍在 delta 日志窗口内”；快照构建在锁外进行，锁内只克隆 keys/seq/安装；
- delta 日志上限提高并批量合并写操作，解决 1200 条导致 410；
- `catalog_meta_bucket` 配置化，快照回退不再写死桶名；
- publish 与 completion 解耦，先完成作业、后异步分块 publish；积压有上限和退避；413 分片重试；
- ST-1 依赖“周期重拉缓存快照 + 长 delta 日志”做有界压缩；ST-2 清理 claims/child_count/instances/frontier。

---

## 4. 测试矩阵与通过标准

### 4.1 Rust 测试

| 层 | 新增/更新测试 | 通过标准 |
|---|---|---|
| common/HTTP | 响应头/正文流、`get_into` 成功/超长/截断/错误体、连接池 stale 只丢弃当前连接、DeleteObjects 逐键 Error、畸形对象键不 panic | `cargo test --workspace` 全绿；新增单测覆盖分支 |
| engine error | 503/403/401/404/ShortBody/Chunked/过期/损坏/MAC 失败/截止期/取消/槽位非法 → `KeyOutcome` 与上报队列 | 仅 NotFound/完整 200 Corrupt 入 report；Transient/Cancelled 不入；deadline 不录 breaker |
| breaker | 读/写分离、20/100 样本门限、histogram p99、HalfOpen 探针成功/失败、PUT 成功采样 | 状态转换与指标断言；无每样本排序 |
| slots/lifecycle | 区域长度校验、Arc/guard 访问、drain 等 active jobs、close 等待、RAII 完成、panic 捕获 | 无丢失完成/active_jobs 归零；不 panic |
| GC | 12 tick 连续模拟、pending 字节扣除、EC 物理字节、索引与重建一致、部分 DeleteObjects 错误、容量 min(statvfs,config) | 累计淘汰不超过 target 合理容差；错误键保留 Tomb；无全表 O(N) 候选扫描 |
| state/epoch/auth | claims 清理与不持久化、instances/frontier 清理、epoch 落盘失败/重启恢复、token 常量时间/401/403、report/heartbeat 并发无死锁 | 超时并发测试通过；epoch 单调；鉴权矩阵正确 |
| snapshot/publish/scale | 锁外快照构建、stale snapshot + delta、长时间日志、分块 publish/积压上限、410 回退 | 无 410 循环；不阻塞 namespaces 长锁；发布失败可重试 |
| budget/presence | absent 查询不 prune、timer prune、q_max 下限/唤醒、读需求空闲/活跃、grant 优先、写桶突发/截断恢复 | 单元断言符合 3.x 规则 |

### 4.2 Python 测试（必须 100% 行+分支）

- `pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100`
- 新增分支覆盖：
  - `TierConfig` 新字段（`catalog_token_file` 0600/缺失/非普通文件、`catalog_meta_bucket`、`write_burst_s`、https 拒绝、非法枚举）；
  - `Completion.outcomes` 各枚举值和失败处理；`_on_load_failed` 不再调用 `mark_absent`；
  - I-4/I-5 的真实 `config.parallel.tp_size`/`replicated_layout`/`engine_id` 解析和回退分支；
  - EF-6 L5 不永久闭锁、L3 仍闭锁分支；EF-1/4/5 的 budget/presence 调用分支；
  - `Namespace` 排除 none_hash_fp、fenced epoch 初始化分支；
  - `start_background_init` 保存 view、`shutdown` 先 drain 后 close 分支；
  - `tools/configure.py`/`lint.py`/模板校验新字段。
- `pytest tests/contract tests/engine tests/e2e` 使用构建出的新 `_native`（禁止旧 `.so`）。
- `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --workspace` 全部通过；`bash -n` 检查部署脚本。

### 4.3 契约/引擎/e2e（mocks3 + kvcat）

新增用例：
1. **C-1/C-2 负向**：注入 503、403、连接中断、ShortBody、作业超时；断言 kvcat `tombstones` 不增长、60s 后对象仍在。
2. **真实损坏**：篡改对象正文保留元数据 → 仅该键被 Rust 报 corrupt → kvcat 复核 GET 确认后 Tomb，其他键不受影响。
3. **404 NoSuchKey**：对象缺失 → 复核 HEAD 404 → Tomb；NoSuchBucket/无权限不墓碑。
4. **C-3**：fenced 启动取得 epoch；bump 后未 drain 实例只 MISS，drain 后 adopt 新 ns；重启 kvcat epoch 不归零；none_hash 不导致 ns 分裂。
5. **C-6**：故障打开 breaker → `_ns` 对象存在 → HalfOpen 探针后恢复 Closed；deadline 截断不打开 breaker。
6. **SA-1/SA-2**：慢 PUT/GET 下 drain 等待 active_jobs 归零；reset 后无 AssertionError/无迟到槽位写入；close 不崩溃。
7. **SE-1**：无 token/错误 token/数据 token 调 admin 返回 401/403；错误 token 引擎不 ready。
8. **GC**：连续 tick 断言不整库淘汰；DeleteObjects 部分 Error 不 purge 全部；Tomb 不被 reconcile 复活。
9. **B1**：snapshot 使用旧缓存 + delta 补齐；大 delta 日志不 410；publish 失败退避/分片/积压上限。
10. **B2/B3**：零拷贝字节一致；流式 hash 与旧路径一致；滑动窗口无批屏障；预算低水位不冻结；多实例读授予符合需求。

### 4.4 真机正/负向用例

见第 5 节；通过标准另行列出，必须全部满足才推送 main。

---

## 5. 真机验证、部署与回滚（A/B VM + 真实 RustFS host245）

### 5.1 环境与兼容性

- A：`vm-000000000006m`，192.168.189.21，vLLM `:8001`，kvcat 原 `:17070`；B：`vm-000000000006q`，192.168.189.105，vLLM `:8002`。
- 本地经 `/tmp/opencode/relay.pid`、`/tmp/opencode/relay_q.pid` 和远端 `127.0.0.1:19200` 中继访问 `172.16.29.245:9000`；凭据从 `dev-docs/rustfs-host245.md` 读取（该文件不提交）。
- 真实 RustFS 当前 `1.0.7`，不是基线 `1.1.0`：
  - 不依赖 1.1.0 的 admin bucket-durability/etag 接口、lockless 配置或 `SlowDownRead` 差异；测试桶为普通桶；
  - DeleteObjects 带 `Content-MD5`，逐键解析 `Deleted/Error`；
  - 缺失对象在无 ListBucket 权限时可能返回 403；A1 只把 404 NoSuchKey 报 absent；kvcat 复核 HEAD 非 404 不墓碑；
  - 配置文件、令牌文件、二进制全部放 `/etc/kvs3` 或 `/opt/kvs3`，权限 0600。
- 新建隔离桶：`kv-kvs3-review`、`kvcat-meta-review`，可选 fenced 桶 `kv-kvs3-review-fenced`、`kvcat-meta-review-fenced`；不改动现有 `kv-kvs3-2host-final`、`kv-kvs3-bench4` 等数据。

### 5.2 部署前备份

在 A/B 上：
1. 记录当前进程、pid、配置：`/opt/kvs3/README.txt`、`/opt/kvs3/env/*`、`/opt/kvs3/start_vllm_*.sh`、`/etc/kvs3/kvcat.toml`、`/opt/kvs3/bin/*`、wheel 安装目录。
2. 备份到 `/opt/kvs3/backup-review-20261222/`（含旧 wheel、kvcat、vLLM 配置、kvcat 配置、当前 relay 状态；tar 保留权限）。
3. 停止 A kvcat 与 A/B vLLM（按现有脚本顺序）；确认 relay 进程仍存活，必要时重启两条中继并验证 `127.0.0.1:19200` 到 RustFS 的 TCP/S3 健康。
4. 创建测试桶与令牌文件：
   - 用 host245 管理凭据对 `kv-kvs3-review`、`kvcat-meta-review` 做 CreateBucket（普通桶，不设置 30 天生命周期）；
   - A/B 写 `/etc/kvs3/catalog.token`（0600 root:root，内容为 kvcat `auth_token`）；管理员另存 `/etc/kvs3/kvcat-admin.token`；
   - 确认旧桶未被修改。

### 5.3 构建与安装

1. 本地运行完整门禁：`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --workspace`、`maturin develop`/`maturin build --release`、`pytest tests/unit --cov=... --cov-fail-under=100`、`pytest tests/contract tests/engine tests/e2e`、`bash -n`。
2. 生成 wheel 与 `kvcat` 二进制；核对 wheel 内 `_native` 为本次构建、无提交的预编译 `.so`；记录 SHA256。
3. 拷贝到 A/B 的 `/opt/kvs3` 临时目录；按 `/opt/kvs3/README.txt` 的既有虚拟环境方式强制安装 wheel（`/opt/deepseek/venv/bin/pip install --force-reinstall --no-deps <wheel>`），替换 `/opt/kvs3` 下 kvcat；保留旧文件在备份目录。
4. 配置：
   - kvcat（A 或独立测试端口）：`listen="0.0.0.0:17070"`、`s3_endpoint=http://127.0.0.1:19200`、`s3_bucket=kv-kvs3-review`、`kvcat_meta_bucket=kvcat-meta-review`、`auth_token`/`admin_token`、`usage_source="statvfs"`（测试可用 mock 仅限 mocks3 本地，不用真实机 mock）、`grace_s=60`、`s3_timeout_s` 配置；
   - vLLM 配置：在现有 Qwen3.5 配置基础上增加 `catalog_token_file=/etc/kvs3/catalog.token`、`catalog_meta_bucket=kvcat-meta-review`；保留真实慢链路需要的测试覆盖值（`deadline_floor_ms=30000`、`deadline_cap_ms=50000`、`ttft_budget_s=60`、`breaker.p99_s=120`、`read_policy.mode=throughput`、`io.get/put_timeout_ms=60000`），并确认 `io.link_bytes_per_s >= row_bytes * fleet_size`；不要把这些测试覆盖值写回生产模板；
   - B 的 `catalog_url` 指向 A 的内网 `192.168.189.21:17070`（或本机中继可达地址）；A 指向本机。
5. 启动 kvcat：检查 `/v1/healthz`、`/v1/epoch`、无 token 访问返回 401、admin token 才能 bump/retire；确认启动日志无 S3 超时，`_ns/...` 对象在 register 后出现在 `kv-kvs3-review`。
6. 启动 A/B vLLM；检查日志 layout 中的 `tokens_per_chunk=1088`、`row_bytes=22,282,240`、`instance_id` 为 config.engine_id、kvs3-io 线程 CPU 亲和性；`GET /health` 正常，`Engine` metrics 显示 `ready=1`。

### 5.4 真机正向验收

1. 使用 Qwen3.5 既有测试提示（约 1 个 chunk 略多、`max_tokens=8`、`temperature=0`，模型路径 `/mnt/qwen35-35b-gptq`），A 写入、B 冷读、B 重启后冷读。
2. 通过：
   - A/B 贪心输出逐 token 一致；
   - B `chunk_hits>0`、`read_bytes` 与实际行数一致、`verify_fail=0`、`absent_keys=0`、promotion success>=1；
   - kvcat `objects` 与桶对象数一致、`tombstones=0`、`tombstone_rejected_total=0`、`delete_objects_total=0`；
   - 快照加载不出现 410 循环，kvcat `delta`/`heartbeat` 延迟正常。
3. 运行零拷贝真实正确性：B 冷读同一提示，确认输出一致、`verify_fail=0`；比较内存/RSS 与 CPU（可选 `pidstat -t`/`ps` 记录），即使链路仍约 5 MiB/s 不做性能结论，必须确认无槽位错写/崩溃。

### 5.5 真机负向验收（必须记录命令与指标）

| 用例 | 操作 | 通过标准 |
|---|---|---|
| SE-1 鉴权 | 无 token 调 `/v1/admin/ns/.../retire`；数据 token 调 admin；错误 token 启动实例 | 401/403；不误删；错误 token 实例不 ready，无墓碑 |
| C-1/C-2 误删 | 在 B 冷读期间临时停本地 relay 或给测试实例配置错误 secret，使 GET 超时/403；恢复后重读 | 加载失败但 kvcat tombstones 不增长，RustFS 对象仍存在；恢复后 B 再次冷读成功且输出一致 |
| C-6 熔断恢复 | 通过上述故障使 breaker 打开，等待 `open_s`+探针周期；查看 `stats` 与 `_ns/<ns>.json` | `breaker_state` 0→1→2→0；探针对象存在；恢复后 lookup 重新命中 |
| A1 损坏复核 | 对测试桶中 1 个对象篡改正文保留 `x-amz-meta-*`；B 冷读；等待复核和 `grace_s` | 仅该键 `verify_fail{reason=xxh3}`；kvcat tombstone 经复核后 +1；宽限期后仅该对象删除；其他键正常，输出仍与 A 一致（重算） |
| C-4/C-7 GC | 第二个 kvcat 进程（隔离端口/桶，`grace_s=1`）对测试对象执行 admin retire，等待 GC tick；或本地 mocks3 连续 12 tick 模拟 | 真实短测仅删除 Deleted 键、无 delete_errors；本地模拟累计淘汰不超 target 容差；不整库清空 |
| A6 drain/reset | 停 relay/慢链路下发起加载，调用 vLLM `reset_prefix_cache(reset_external=true)`（或等价 Python API），观察日志与请求返回 | 请求等待在途作业完成/取消后返回；无 AssertionError、无迟到槽位写入；之后新请求正常；`active_jobs=0` |
| C-3 fenced | 用独立 fenced 桶/第二 kvcat 端口，配置 `weights_epoch=fenced` 启动一个实例；写入旧 epoch 前缀；admin bump；重启 kvcat；重启/新建实例；检查桶内 ns 路径与 lookup | epoch 重启后单调不归零；新实例使用新 ns；旧 epoch 前缀不被新实例命中；无旧 ns 被复用 |
| SA-2 close | 持续冷读期间发送 SIGTERM 停止 vLLM | 进程干净退出，无 SIGSEGV/SIGBUS，kvcat/桶无异常删除 |

### 5.6 回滚

- **测试期间失败**：停止 A/B vLLM 与测试 kvcat → 从 `/opt/kvs3/backup-review-20261222/` 恢复旧 wheel、kvcat、vLLM 配置和 `/etc/kvs3/kvcat.toml` → 启动旧 kvcat 与 vLLM → 检查 `/v1/healthz`、B 冷读旧桶、输出一致；relay 不变；隔离测试桶可保留或清理，绝不影响原桶。
- **代码回滚**：未 push 前 `git reset --hard 5018d01`（保留备份）；已 push 后使用普通 `git revert` 该提交，禁止 force-push/重写 main。
- **数据回滚**：真实验证只用新隔离桶；如需清理，使用 admin 凭据删除测试桶内对象和桶，不删除旧桶/旧 meta。

---

## 6. 提交与推送策略

1. 从 `5018d01` 创建本地分支 `fix/review-p0-p1`；不修改/不提交 `dev-docs/review/` 与 `dev-docs/rustfs-host245.md`；实现期间按 WP 做小提交，便于定位和回滚：
   - `fix: make failure classification and catalog tombstones safe (C-1/C-2)`
   - `fix: correct GC accounting, delete result handling and index (C-4/EF-7/C-7)`
   - `fix: persist fenced epochs and reset namespace state (C-3/C-15/C-16)`
   - `fix: enforce catalog auth and remove lock order inversion (SE-1/C-5)`
   - `fix: make breaker probes recoverable and sample-correct (C-6)`
   - `fix: honor drain/close lifecycle and slot lifetime (SA-1/SA-2/C-12)`
   - `perf: scale catalog snapshots/publish pipeline (EF-8/I-9/C-8/EF-12)`
   - `perf: zero-copy GET/PUT data path (ZC-1..5)`
   - `perf: bound scheduling, budgets and presence pruning (EF-1..6)`
   - `chore: align vLLM 0.35 config, resources, build and deploy templates`
2. 所有提交前执行：`git status` 检查无 `.so`/`dist`/凭据/令牌；`cargo fmt --check`；`cargo clippy --all-targets -- -D warnings`；`cargo test --workspace`；Python 100% 覆盖；contract/engine/e2e；真实机验证记录。
3. 推送前最后合并/整理：分支通过全部门禁后 `git checkout main && git merge --ff-only fix/review-p0-p1 && git push origin main`；若团队要求单提交，可先在分支 `git rebase -i` squash 为一条总提交（保留验证记录），再 fast-forward main。禁止 force push。
4. 推送后核对 `git log -1`、远端 `main` SHA 与提交文件列表；不在仓库提交运行日志、真实凭据或主机私有文件。

---

## 7. 工作量、风险排序与执行顺序

| 顺序 | 工作包 | 估算（工程师日） | 风险等级 | 关键依赖 / 备注 |
|---|---|---|---|---|
| 1 | A1 错误分类与复核 | 2.0 | 高 | 先止血；Python 覆盖率同步补齐 |
| 2 | A2 GC 正确性+索引 | 1.5 | 高 | 必须与 EF-7 同提交；索引一致性测试 |
| 3 | A3 epoch/fenced | 1.5 | 高 | 依赖 A4 锁顺序与 kvcat 持久化 |
| 4 | A4 鉴权与锁顺序 | 1.5 | 中高 | 阻断 SE-1；token 配置迁移 |
| 5 | A5 熔断/探针 | 1.0 | 中 | 依赖 `_ns` 注册对象写入 |
| 6 | A6 lifecycle/C-12 | 1.5 | 高 | 零拷贝前置；drain 协议风险 |
| 7 | B1 kvcat 规模化/状态 | 2.5 | 高 | 依赖 A2/A3/A4；快照不变量测试 |
| 8 | B2 零拷贝 | 2.0 | 高 | 必须在 A6 后；单独 commit |
| 9 | B3 调度/预算 | 2.0 | 中高 | 依赖 A6/B2；EF-5 需真机观测 |
| 10 | C1 契约/资源/部署/文档 | 1.5 | 中 | 与 A/B 配置字段联动 |
| 11 | 全量测试/真机验证/提交 | 2.0 | 中 | 真实机链路慢，预留等待和回滚时间 |

**总计约 18 工程师日**（不含 A/B VM 上模型重启和大规模压测的等待时间）。执行顺序按上表；A1–A6 全部完成并跑通本地门禁后才进入 B2/B3；真机验证阶段只部署通过本地门禁的产物。时间不足时按第 1.2 节降级顺序裁剪 B 类，不得削减 P0 或跳过真机负向验证。