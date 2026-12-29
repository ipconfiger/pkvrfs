# pkvrfs（kvs3）第 1 轮改进实施计划

- 基线：`dev-docs/review/REVIEW_REPORT.md`、`FACTS.md`、`findings.json`，源码提交 `5018d01a28`（当前工作树）
- 目标版本：vLLM 0.35.0（同时修复 I-1/I-2 等 main 兼容项）+ 真实 RustFS host245 1.0.7（兼容基线 1.1.0）+ A/B GPU VM
- 实施原则：**P0 全部落地并真机通过是硬门槛；P1/P2 只纳入本轮能被单测、契约测试、真实机负向用例覆盖的项**。每项改动都保留可回滚边界；协议扩展一律使用 `#[serde(default)]` 保持滚动/回退兼容。

---

## 1. 范围与排除项

### 1.1 纳入范围

#### P0（全部纳入，Phase A，上线阻断）

| 工作包 | 问题编号 | 摘要 |
|---|---|---|
| A1 失败分类与上报契约 | C-1、C-2、I-7（附带 A6 的截止期分类） | 引擎区分 not_found/corrupt/transient/cancelled/config；Python 不再 `mark_absent`；kvcat 只有 HEAD 复核确认 404、元数据不符，或 2 个实例独立上报损坏后才墓碑；配置拒绝 https |
| A2 GC 与删除语义 | C-4、EF-7、C-7、C-9（部分） | 修正淘汰字节/单位/pending_tomb、total 容量、实时 due 时钟；叶子索引 + 批量释放锁；解析 DeleteObjects 逐键 Error；reconcile 只对 404 删除且不复活 Tomb，S3 调用加超时 |
| A3 fenced epoch 栅栏 | C-3、C-16 | kvcat 持久化单调 epoch；引擎 fenced 启动先从 kvcat 取 epoch 才 ready；仅 fenced 实例采纳新 epoch；切换重建 Presence，publish 固定作业起始 ns |
| A4 鉴权与信任边界 | SE-1 | 引擎每请求发送 Bearer；kvcat 无 token 默认拒绝启动；admin 独立凭据；默认监听回环；常量时间比较 |
| A5 kvcat 锁顺序与状态收敛 | C-5、ST-2 | 消除 namespaces/instances 嵌套；报告先放 namespaces 锁再取 instances；claims 清理/不持久化、child_count 归零删除、过期实例剔除、frontier 限容 |
| A6 熔断器 | C-6、EF-10 | 探针改为与对象存在性无关的 HEAD 桶；截止期/取消不计错误；PUT 成功也记样本；最小样本数与直方图 p99；读写熔断分离；Open→HalfOpen→Closed 可恢复 |
| A7 drain/close/槽位生命周期 | SA-1、SA-2、SA-3、C-12 | draining 标志 + 等 active_jobs==0；PUT 作业总 deadline、`put_sem` 超时、PUT 在途字节 RAII、活跃 PUT 上限；close 等在途槽位访问；Python 持有 memoryview 导出直到 close 完成；作业 RAII guard 防 panic 卡死 |

#### P1（选择性纳入）

| 工作包 | 问题编号 | 结论 |
|---|---|---|
| B1 热链路零拷贝 | ZC-1、ZC-2、ZC-3、ZC-4、ZC-5；BD-2 的 release profile | **纳入**。GET 拆 `open_get` → 头校验 → `read_into` 直写槽位 + 流式 Xxh3；PUT 直接借用槽位切片计算哈希并发送。前置条件 A1/A7。 |
| B2 调度与预算 | EF-1、EF-2、EF-3、EF-4、EF-5、EF-6 | **纳入**。absent 清理移出查询热路径；dispatcher 限制活跃读作业 + SRPT 有效化 + 读严格优先写；GET 每对象滑动窗口和按对象 spawn；Q_max 下限与唤醒、先预算后许可；真实读需求上报与 grants；写令牌桶容量扩大且不再永久关闭写链。同步修订设计文档 §5.2/§5.3。 |
| B3 可靠性与契约收敛 | EF-8（部分）、EF-9（部分）、EF-12、C-8、C-10、ST-1、I-9、EF-13、EF-14、I-1、I-2、I-4、I-5、I-6、SE-4、BD-1、I-10、I-11 | **纳入**。kvcat 快照/增量只做低风险收敛（批量 publish 合并 delta、日志扩大、410 退避、引擎快照超时独立、meta 桶可配）；不改全局锁架构。PUT 完成先上报后异步 publish + 分块积压；claim release；兼容 main 与真实属性读取。 |
| 测试与文档 | TS-1、TS-2、TS-3（针对本轮修复点） | 更新 mock_vllm/mocks3 与新增真实 vLLM 契约测试；设计文档、运维/配置/部署文档同步。 |

### 1.2 明确不纳入本轮（及理由）

| 编号 | 不纳入理由 | 本轮缓解 |
|---|---|---|
| ZC-6、ZC-7 | 控制面 JSON+base64 与 FFI 元数据批量协议改造量大，且不影响正确性；会显著扩大 Python 100% 覆盖的改动面 | 保持现有协议；B1 仅去除载荷拷贝 |
| EF-8、EF-9 全量改造 | 锁外快照构建、按 ns 分锁、增量过滤器缓存需要千万级数据与专门基准，本轮真机无法充分验证；贪大风险高 | B3 只做批量 publish 合并 delta、日志 1200→10000、引擎快照超时/410 退避、frontier 清理与限容 |
| EF-11 | Python 逐键/批量 API 重写会改动几乎所有 lookup/plan 分支，100% 行+分支覆盖成本高，需单独迭代 | 只做无风险缓存/常量（若做，严格在 Python 单测覆盖内） |
| C-11 | DWPD 与多模型共盘涉及部署拓扑（单 kvcat 管多桶 vs 每模型独立容量）决策，需现场标定 | 文档标注限制；不改部署拓扑 |
| C-13、C-14、C-15 | none_hash 重注册、`_offload_key_positions` 私有字段、fenced ns 分裂需要跟随 vLLM 内部变化并重新定义命名空间契约 | C-16 随 A3 修复；其余下一轮 |
| C-17、SE-2 | 网关信任模型与分词器属部署策略问题，需产品裁定 | 文档说明网关必选/风险 |
| SE-3 全量 | 端到端 SHA-256/MAC 与 HTTPS/TLS 属设计取舍与性能预算变化 | B1 头部长度前置校验；文档补充 MAC 启用 |
| C-9 全量启动对账重排/代际 | 启动期后台降级只读与新代际字段需要协议变更和大规模 LIST/HEAD 实测 | A2 修 reconcile 误删/复活与 S3 超时；保留启动顺序现状 |
| I-3、I-8 | 背压水位需真实逐作业 p50 标定；桶 lockless/ILM 策略需运维裁定 | 文档列出标定步骤；I-8 在 IAM/部署文档中提示 |
| ST-3、ST-4、TS-3 其余 | dead code/RDMA 占位与 mocks3 全量独立验签不阻塞上线 | 移除部分 crate 级 `allow(dead_code)`（随涉及文件清理） |

### 1.3 判定纳入零拷贝与调度的理由

- **零拷贝**是项目核心目标，评审已给出可执行方案（报告 §1.6），且 `FACTS.md` 事实 18/19 已确认 vLLM 0.35.0 的 pin/失败释放契约支持“直写槽位、流式校验、PUT 借用槽位”。风险主要在 SA-1/SA-2，因此放在 A7 之后。
- **调度/预算**中的 EF-1～EF-6 多数会直接放大 C-1 的误删（截止期截断、读份额全拒、写链闭锁），属于“修完 P0 后仍会持续制造失败”的根因，纳入本轮并配套真机负向用例。
- 若 Phase A 未通过真实机基线，**不进入 Phase B 部署**（见 §5 门槛）。

---

## 2. 关键设计决策

### 2.1 错误分类与墓碑规则（C-1、C-2、I-7）

1. **Completion 带逐键原因**：`CompletionData` / `Completion` 新增 `reasons: Vec<u8>`，与 `ok` 等长。编码固定为：
   - `0=ok`、`1=not_found`、`2=corrupt`、`3=transient`、`4=cancelled`、`5=config`。
   - Python 侧只消费 `ok` 与 `cut_pos/decided`；**删除 `_on_load_failed` 中的 `self._eng.mark_absent(bad)`**（`python/kvs3/vllm_tier.py:319-320`）。
2. **引擎分类表**（`crates/kvs3-engine/src/get.rs`）：

| 观测 | 分类 | 本地动作 | 上报 kvcat | 熔断 |
|---|---|---|---|---|
| 完整 200 响应，Content-Length/xxh3/ns/key/parent/MAC 校验失败 | corrupt | 本地 absent | `corrupt` | 否（内容错误不是服务不可用） |
| 404 且 S3 XML `<Code>` 为 `NoSuchKey` | not_found | 本地 absent | `absent` reason=`404` | 否 |
| 404 但 `<Code>` 为 `NoSuchBucket` / `AccessDenied` | config | 本地不写 absent；`miss_only/config_error` 告警；计数 | 不上报 | 否（配置错误需人工/重载） |
| 400/401/403/408/429/3xx（含 `SignatureDoesNotMatch`、`InvalidAccessKeyId`、`ExpiredToken`、`RequestTimeTooSkewed`、`AccessDenied`） | config/transient | 不写 absent；重载凭据（限频）；设置 config 告警 | 不上报 | **计入**（401/403 等配置错误打开后靠探针恢复） |
| 5xx（含 SlowDown） | transient | 不写 absent | 不上报 | 计入 |
| 503 `SlowDownRead`（lockless 读 quorum 丢失） | transient-read | 不写 absent；仅本地短冷却（5 s） | 不上报 | **不计** |
| Chunked/MissingContentLength/ShortBody/Io/Connect/Parse | transient | 不写 absent | 不上报 | 计入 |
| 单对象 `get_timeout` 超时 | transient | 不写 absent | 不上报 | 计入 |
| 作业截止期到达导致的未开始/截断/取消 | cancelled | 不写 absent | 不上报 | **不计** |
| 熔断已打开后未发起的键 | transient（不再发 I/O） | 不写 absent | 不上报 | — |

3. **避免过度上报**：Python 对 Rust 已分类的键不再二次 `mark_absent`；Rust 侧 `mark_absent_key` 只保留给 `not_found` 与完整 200 内容校验失败。
4. **配置层拒绝 https**：`python/kvs3/config.py` 的 `_ENDPOINT_RE`/`_CATALOG_RE` 改为仅 `http://`；`configure.py` 检查保持一致；文档写明当前仅支持明文 HTTP，TLS 待后续（I-7）。

### 2.2 kvcat 墓碑复核（C-1、C-2）

- **不采用单一实例报告即墓碑**。`ReportRequest.absent/corrupt` 先进入 kvcat 的 `pending_tombstones`（有界队列，按实例限速，例如每实例每轮最多 100 条），由 kvcat 后台复核任务处理（`tokio::spawn`，每 1 s 扫描，HEAD 并发 8，单次超时 2 s）：
  1. `not_found`：对对象做 `HEAD`。仅 `404` 才 `tombstone`；`200` 说明对象实际存在，拒绝并计数 `tombstone_rejected_total{reason="exists"}`；`403/5xx/传输错误` 不动作并重试（最多 3 次）。
  2. `corrupt`：同样先 HEAD。若 `200` 且 `content-length` 不等于 `kv-len`、或缺少 `kv-xxh3/kv-key` 等头 → 属于元数据不符，可墓碑；若头完整则需**第二台不同实例**在窗口内（10 min）对同一键上报 corrupt 才墓碑；单实例重复上报只累计不墓碑。
  3. 熔断打开期间实例不上报 absent/corrupt；kvcat 对同一实例的连续报告做限速。
- 设计文档同步：废弃 FINAL_PLAN:333-334、540-541 与 dev-plan:880、1350 的“全部失败键 mark_absent”；明确“只有 404 NoSuchKey 与完整 200 内容校验失败进入 absent/corrupt 上报”。

### 2.3 GC 修复与索引（C-4、EF-7、C-7）

1. **字节口径统一为物理字节**：
   - `EC_FACTOR` 配置项（默认 `1.25`，与现有 `gc.rs:64` 一致）。
   - `present_physical_bytes = Σ(len × EC_FACTOR)`；`pending_tomb_physical = Σ(Tomb.len × EC_FACTOR)`，由 `insert_present`/`tombstone`/`purge` 增量维护（新增 `NsState` 字段，`#[serde(default)]`）。
   - `target = max(0, (usage − lw) × total)`（物理）；`need = target − pending_tomb_physical`；`need ≤ 0` 时本轮不淘汰。
   - 淘汰累计 `freed += len × EC_FACTOR`，达到 `need` 停止；每次 tick **只淘汰一轮**，不因 statvfs usage 未变重复全量淘汰。
   - 到期删除后下一 tick 再评估；`ew/hw` 每 tick 重新评估（保持）。
2. **total 容量来源**：`dwpd::read_usage` 增加返回 `(ratio, total_from_statvfs)`；`total_bytes` 未配置时使用 statvfs 实测总量（非 20×7.68 TB 缺省）；配置了 `total_bytes` 且与实测偏差 >5% 时启动失败并报错。`usage_source="mock"` 时必须显式配置 `total_bytes`。
3. **叶子索引**（解决 O(N·E)）：
   - `NsState` 增加 `#[serde(skip)] leaf_index: BTreeSet<(u8 /*class order*/, u64 /*t_access*/, String /*key*/)>`，反序列化/首次使用时 `ensure_index()` 一次性 O(N) 重建。
   - 维护点：`insert_present`（新对象或重写）、`tombstone`（子被墓碑导致父 child_count→0 时把父加入；自己移出）、`purge`（移出并清理 child_count 零项）、`report` 更新 `t_access`（先移除旧 tuple 再插入新 tuple）。
   - GC 每批在写锁内弹出至多 1000 个候选并 tombstone，释放锁后 `yield_now().await`，再取下一批；单批持锁时间受控。
4. **DeleteObjects 逐键结果**（C-7）：
   - `DeleteResult` 增加 `errors: Vec<DeleteError { key, code }>`；`http1.rs` 用 `quick-xml` 分别解析 `<Deleted><Key>` 与 `<Error><Key><Code>`（不再 `find("<Key>")`）。
   - `gc.rs`/`reconcile.rs` 只对 `deleted` 中的键（以及 `Error.Code == NoSuchKey` 的键）执行 `purge`；其他 Error 保留 Tomb/待删除状态，下个 tick 重试；status !=200 不 purge。指标区分 `delete_objects_ok_total`/`delete_errors_total`。
5. **reconcile/C-9 修剪**：HEAD 仅 `404` 判为无效并删除；`403/5xx` 跳过并重试；传输错误只记日志不中止整个 ns；状态为 `Tomb` 的对象不再被 adopt 为 Present；所有 S3 调用（LIST/HEAD/Delete/持久化 PUT/GET）包 `s3_timeout_ms`（默认 10000）超时；不重排启动顺序/不做代际 ID（明确排除，见 §1.2）。

### 2.4 epoch 持久化与栅栏（C-3、C-16）

1. **kvcat epoch 持久化**：新增 `kvcat-meta/<epoch_key>`（默认 `kvcat-meta/epoch.json`，放现有 `kvcat_meta_bucket`），内容 `{"epoch":N}`。
   - 启动时在绑定监听前读取：404 视为 0；其他错误拒绝启动（防止误判归零复用旧命名空间）。旧 kvcat 持久化文件无此键，升级首启按 0 并写入。
   - `bump_epoch`：先在内存中计算 `new=old+1`，`PUT epoch.json` 成功后再 `epoch.store(new)` 并返回；失败返回 500、不推进。并发 bump 用互斥串行化。
   - `Snapshot`、`RegisterResponse`、`HeartbeatResponse` 增加 `#[serde(default)] epoch: u64`；新增 `GET /v1/epoch` 返回 `EpochResponse`（供 fenced 启动查询）。
2. **引擎启动**：
   - 配置 `weights_epoch=fenced` 时：初始 `fenced=true`；`initial_init` 先从 kvcat 取当前 epoch（失败则初始化失败，**禁止走 S3 回退**）；`NsInfo::recompute_for_epoch(epoch)` 得到 ns_id；按该 ns 拉快照、注册 descriptor；全部成功后才 `ready=true`、清 `fenced=false`。
   - 非 fenced 配置保持现有 static 行为，但新增 epoch 回退防护：heartbeat 返回 `r.epoch < local_epoch` 时告警并保持 fenced（防止 kvcat 回退）。
3. **运行时心跳**：
   - `r.epoch > local_epoch` 时：若 `ctrl.fenced == false` → 立即 `fenced=true`（`is_read_ready` 变假，进入 MISS-only/停写）并告警，不切换 ns；
   - 仅当 `ctrl.fenced == true` 才采纳：重算 ns、`presence` 整体替换为新 `Presence::new()`、清空 `frontier_counts/absent`、重新 register + snapshot，成功后设 `local_epoch`、`fenced=false`。
   - `fence()` 只置位；另提供显式 `unfence` 不在本轮加入（保持“只有 bump 后才解除”的既有语义，文档说明）。
4. **PUT 跨切换**：`run_put_job` 在作业开始捕获 `ns_id`，PUT 对象键与 publish 都用该 ns；若当前 ns 已变化则丢弃 publish 并告警（C-16）。`kvcat.publish` 仍按传入 ns 记账。
5. **纵深**：本轮不新增 `kv-weights-epoch` 对象头（避免扩大协议面，列为后续项）。

### 2.5 鉴权 token（SE-1）

1. **kvcat 配置**：`auth_token`（保留）、新增 `auth_token_file`（优先，0600 校验）、`admin_token`/`admin_token_file`（可选；未设时 admin 复用 auth_token）、`insecure: bool`（默认 false）。
   - `validate()`：`auth_token`/`auth_token_file` 都没有且 `insecure=false` → 启动失败。
   - 默认监听改为 `127.0.0.1:7070`；部署模板需要跨机时显式写 `0.0.0.0:7070` 并必须配 token。
   - 数据接口（snapshot/delta/claim/publish/report/register/heartbeat/epoch）用数据 token；`/v1/admin/*` 用 admin token；`/v1/healthz` 保持无鉴权（供探活）；`/metrics` 允许鉴权可选。
   - token 比较用常量时间实现（逐字节 XOR 累积；不提前返回）。未知/过期 token 返回 401。
2. **引擎配置**：`TierConfig` 新增 `catalog_token_file`（`_TOP_KEYS`），与 credentials_file 一样校验普通文件、0600、属主一致；`EngineConfig` 新增同名字段并传给 `KvcatClient`。`KvcatClient` 每个请求加 `Authorization: Bearer <token>`；token 不存在时行为与现状一致（用于旧测试/回退），但真实部署模板必须配置。
3. **部署/测试配置全量更新**：`deploy/kvcat/kvcat.toml`、全部 `deploy/vllm/*.json`、`python/kvs3/tools/configure.py` 生成器、`tests/support/harness.py` KVCat 启动参数、`tests/conftest.py` 的 `tier_cfg_dict`、`tests/env/tier1.sh`、`tests/env/tier2*`、`deploy/README.md`、`docs/config-reference.md:255`、`docs/install-deploy.md`。测试 harness 生成 0600 token 文件并注入 `catalog_token_file`。

### 2.6 锁顺序（C-5）

- **全局规则**：任何路径不得同时持有 `namespaces` 与 `instances` 两把锁；必须先释放其一再取另一把。`write_bucket`/`dwpd_tracker` 不嵌套在 namespaces 锁内。
- `report()`（`state.rs:623-671`）：在更新完 frontier_counts 后显式 `drop(map)`，再取 `instances.write()` 更新 `applied_seq`。
- `heartbeat()`（`state.rs:724-808`）：在取 `instances.write()` 之前先读取 ns 的 `read_enabled/write_enabled`（读锁短暂持有后释放），或在构造返回值前 `drop(inst_map)` 再读 ns flags。
- `ensure_ns` 增加读锁快路径：先 `read()` 判断存在直接返回，不存在才 `write().entry()`（降低热点写锁）。
- 新增 Rust 并发单测：多线程循环 report/heartbeat/snapshot + 超时断言不再挂起；真机并发脚本验证（§5）。
- 设计文档记录锁序；后续若做分片锁（排除项）沿用该规则。

### 2.7 熔断探针与分类（C-6、EF-10）

1. **探针与对象无关**：`timer_loop` 在任一 breaker HalfOpen 时调用 `S3Store::head_bucket(bucket)`（`HEAD /<bucket>`），超时 2 s：
   - `200` 成功；`404` 桶不存在/`403` 鉴权失败视为失败并告警；`405/501`（RustFS 1.0.7 兼容探测）回退 `list(bucket, None, Some(0), None)`，`200` 成功。
   - IAM `instance-policy.json` 增加桶资源 `arn:aws:s3:::kv-*` 的 `s3:ListBucket`（仅桶级，不读对象数据）；kvcat/引擎文档同步说明。
2. **状态机**：保留 Closed/Open/HalfOpen；Open 到期 CAS 进 HalfOpen，只允许一个探针；探针成功→Closed，失败→Open 重新计时。
3. **读写分离**：`EngineInner` 拆为 `breaker_read: Mutex<Breaker>`、`breaker_write: Mutex<Breaker>`；`read_ready` 看读熔断，`write_ready` 看读+写；GET 成功/失败记读，PUT 每键请求成功/失败记写（成功也记，`put.rs` 目前缺失）；`stats()` 增加 `breaker_write_state`，`breaker_state` 保持读状态兼容 Python。
4. **错误分类**：截止期到达/作业取消（`cancelled`）不计任何 breaker；`SlowDownRead` 不计；其余 transient/config 计入；`get_timeout` 单对象超时计入。
5. **p99/样本**：重写 `Breaker` 为固定 1 s 桶环形结构（10 桶）：每桶记录错误数、总数、延迟直方图（按延迟秒线性分桶，覆盖 `[0, 2×p99_s]`）；`record` O(1)；错误率基于 ≥20 样本，p99 基于 ≥100 样本才触发，避免小样本 p99=最大值；`is_closed` 只读缓存状态并处理 Open→HalfOpen。
6. **half-open 数据面**：本轮由 timer 探针恢复；data-plane 成功也可关闭（保留 `record` 在 HalfOpen 调 `record_probe` 的语义，但 `is_read_ready` 在 HalfOpen 返回 false，不主动放 GET，避免放大风险）。

### 2.8 drain / close 生命周期（SA-1、SA-2、SA-3、C-12）

1. **draining 标志**：`EngineInner.draining: AtomicBool`。
   - `drain(cancel_queued)`：置 `draining=true`；取消队列中作业并生成失败 Completion（reason=cancelled）；运行中的 GET 在每次取下一对象前、PUT 在每个键开始前检查 `draining/closed`，剩余键以 `cancelled` 结束，**不中断已开始的槽位拷贝/网络流**；等待 `active_jobs == 0` 后再返回。等待不设 21 s 截断；用配置 `drain_hard_timeout_ms`（默认 `2*put_timeout_ms + 2*get_timeout_ms`，仅用于优于永久挂死的告警，正常不触发）。
   - PUT 作业总 `job_deadline = start + put_timeout_ms`；`put_sem.acquire` 用 `timeout_at(job_deadline)`；每键 `call_deadline = min(job_deadline, now+put_timeout_ms)`；503 退避重试（见 C-10）仍受 job_deadline 约束。
   - `active_jobs` 与 `active_puts` 分项计数；dispatcher 只在 `active_puts < 2*max_inflight_puts` 时启动 PUT（其余留队列，drain 可取消）。
2. **槽位访问 guard**：
   - `SlotRegion` 改为 `Arc<SlotRegion>` 内部 `closed: AtomicBool`、`accesses: AtomicUsize`；新增 `SlotAccess` RAII（获取时 `closed` 检查并 +1，Drop -1 并 notify）。`slot_slice/slot_mut/write_slot/read_slot` 都要求先拿 `SlotAccess`。
   - `close()`：置 `closed/draining`，停止派发，等待 `active_jobs==0` 与所有 `SlotAccess` 退出（受作业 deadline 约束），`rt.shutdown_timeout(2s)`，清空 `rt_handle`；后续 pymethod 直接返回错误/空。
   - `start()` 校验区域长度：Python 传入 `region_len`，Rust 校验 `rows*row_bytes <= region_len` 且非 0；`rows` 可由 Python 用 `len(v)//row_bytes` 计算并双重校验。
3. **Python 侧**：
   - `start_background_init` 保存 `self._primary_view = v`（memoryview 导出）直到 `shutdown`，使 vLLM 在异常路径释放 mmap 时触发 `BufferError` 回退保留映射；`shutdown()` 顺序：`if closed return` → `engine.drain(...)` → `engine.close()` → `self._primary_view.release(); self._primary_view=None` → `registry.clear()`。
   - `drain_jobs` 保留 fenced 时 `fence()`；移除 `await_releases` 空转依赖（保留接口兼容）。
4. **健壮性（SA-3）**：作业包装为 `JobGuard`，Drop 时若未推 completion 则推失败 completion 并递减 active_jobs/通知；`run_get_job/run_put_job` 用 `AssertUnwindSafe(...).catch_unwind()` 将 panic 转为失败完成；锁访问统一 `unwrap_or_else(PoisonError::into_inner)`（或换 parking_lot，二选一，计划采用标准库 helper 最小改动）。
5. **PUT 在途字节（C-12）**：`submit_put` 时 `budget.inflight_write_bytes += n*row_bytes`，作业完成/取消用 RAII `WriteBytesGuard` 扣减；L5 检查读取该真实值；`pending_writes` 同样清理。

### 2.9 零拷贝设计（ZC-1～ZC-5，纳入）

1. **HTTP 客户端拆分**（`crates/kvs3-common/src/s3/http1.rs`）：
   - 抽出 `read_head(stream, is_head) -> (status, headers, prefix /*≤8 KiB*/, header_end)`，不把 body 读进大 Vec。
   - `HttpClient::open_request(method,url,headers,body)` 返回 `OpenedResponse { status, headers, prefix, content_length, stream, from_pool, authority }`；`OpenedResponse::read_into(&mut dst, &mut Xxh3, chunk_limit=1 MiB)` 将 prefix 与后续 `read` 直接写入 `dst` 并增量哈希；读满后 `finish()` 把连接归还池；错误/提前 drop 不归还连接（关闭）。
   - `S3Store::open_get(bucket,key)` 复用 SigV4/连接池；保持现有 `get()` 供 kvcat/reconcile/快照与测试使用。
2. **GET 流程**（`get.rs`）：
   - 前置检查（槽位边界、deadline、预算/许可）后 `open_get`；
   - 头部校验（不碰槽位）：status==200、无 chunked、有 Content-Length 且 == `row_bytes`、`kv-ns/kv-key/kv-parent` 与预期一致、`kv-xxh3` 为 16 hex、启用 MAC 时先用头部声明的 xxh3 计算 MAC 比对；
   - 任一失败：不写槽位；分类为 corrupt/transient/not_found（按 §2.1）；提前关闭连接；
   - 校验通过：拿 `SlotAccess` + `slot_mut`，`read_into` 直写槽位 + `Xxh3::update`（数据仍在缓存）；读满后比对 `Xxh3::digest` 与 `kv-xxh3`；一致才 `finish()` 归还连接、`record_success`；
   - 截止期/取消发生在读循环中：future 被丢弃即停止写槽位，`OpenedResponse` Drop 关闭连接；**不上报成功，不产生 deferred_release**（FACTS 事实 19：失败槽位由 vLLM 立即释放）。
3. **PUT**（`put.rs`）：先 `put_sem.acquire`（带 job deadline 超时）→ `SlotAccess` + `slot_slice` 借用整行 → 对切片算 `xxh3_hex` → 直接传 `&[u8]` 给 `s3.put`；移除 `read_slot` 的 `to_vec` 路径（保留 `read_slot` 仅测试或删除）。槽位由 vLLM pin 直到 Completion 返回，安全性依赖 A7。
4. **流式哈希与构建**：使用 `xxhash_rust::xxh3::Xxh3`（`update/digest`）；`Cargo.toml` release profile 改 `opt-level=3`、`lto="thin"`、`codegen-units=1`；`deploy/docker/Dockerfile:52` 与 `ci/pipeline.yml` 说明可选 `RUSTFLAGS=-C target-cpu=x86-64-v3`（仅部署 CPU 确认支持时启用，不做默认硬编码）。
5. **验收点**：mocks3 增加/使用慢响应、截断响应、Content-Length 不符响应；断言失败路径槽位保持 sentinel、作业不上报成功、连接被关闭不污染池；正常路径哈希与对象体一致；真实 RustFS 上 A/B 冷读结果逐 token 一致。

### 2.10 调度与预算设计（EF-1～EF-6，纳入）

1. **EF-1 absent 清理**：`Presence` 增加过期队列（`VecDeque<(at_ms,key)>` 或按 at_ms 的最小堆）；`is_absent/maybe_present/maybe_present_for_write/absent_count` 不再 prune，仅按被查键判断 `now - at_ms < TTL`；`timer_loop` 每秒 prune 一次；`contiguous_present` 一次持读锁不 prune（`lib.rs:1066-1081`）；absent 上限（如 200k，超限丢最旧）；查询路径用 `presence.read()`。
2. **EF-2 dispatcher**：
   - `QueueState` 增加 `active_reads`、`active_puts`；常量/配置 `max_active_read_jobs = max(1, max_inflight_reads / K_WAY)`（默认 4），`max_active_put_jobs = 2*max_inflight_puts`。
   - SRPT 只从队列选读作业；仅当无排队读且无活跃读（`active_reads==0`）且活跃 PUT 未达上限时才派发写；否则排队等待。`GetJob.remaining_bytes` 改 `Arc<AtomicU64>`，每个键完成/取消递减，使排队 SRPT 使用真实剩余量。
   - 队列上限保留 1024 但触发计数包含 active；准入 Python 的 `q` 用 `inflight_read_bytes + 排队剩余字节`（引擎新增 `queued_read_bytes()`）。
3. **EF-3 每对象滑动窗口**：`run_get_job` 改为 `JoinSet`：维护窗口 `W = min(n, max(1, K_WAY))`（可配置 `get_window`，默认 8），完成一个补一个；每个 `fetch_one` 作为独立 tokio task 在不同 worker 执行；截止期/draining 后停止补位，`abort_all()` 并 `join_next` 等待所有已启动任务结束（保证不再写槽位）后生成 Completion；按索引汇总 ok/reasons。
4. **EF-4 读预算**：
   - `q_max() = b_share().max(min(max_inflight_reads as f64, 32.0) * row_bytes)`（构造时存 row_bytes；或至少 `K_WAY*row_bytes`，取二者较大）；`sample_tick`/`on_heartbeat_ok` 后 `notify_budget.notify_waiters()`。
   - `fetch_one` 顺序改为：先申请字节预算（RAII 增加 inflight），再 `timeout_at(deadline, get_sem.acquire())`；等许可超时释放预算并 notify；避免持有许可等待预算。
   - EMA 只在窗口确实受限时有意义：保持 `min(EMA, grant)` 但 Q_max 下限保证至少能启动一个窗口；空闲窗口回归 grant。
5. **EF-5 读需求与服务分配**：
   - 引擎新增 `note_read_interest()`（Python 在 `lookup` 命中候选或 `submit_load` 时调用），`Budget` 记录最近 2 s 有读兴趣；心跳 `read_demand_bytes_per_s` = 若近期有读兴趣或 `inflight_read_bytes/queued_read_bytes>0` 则上报 `link_bytes_per_s`，否则上报下限 `row_bytes`（每秒一行，可配置 `read_demand_floor_bytes_s`）。
   - kvcat 仍用 `weighted_max_min(read_demands, weights, link)`；活跃实例中空闲实例只拿 floor，有需求实例可拿到接近整条链路（解决 link/N 退化）；`HEARTBEAT_ACTIVE_MS` 不变。
   - Python `ReadPolicy.admit`：只缓存肯定结论（`st.admitted=True`）；否定结论不永久缓存（最多缓存 100 ms 或每次重算），避免空闲瞬间低 grant 导致请求终身拒绝；`b_share` 估计改用当前 grant/EMA 上限。
6. **EF-6 写令牌桶**：
   - `write_policy` 增 `token_bucket_seconds`（默认 4，可配置 0.5–10），`EngineConfig::parse` 传布尔/数值；`Budget` 容量 = `rate * max(1, token_bucket_seconds)`，心跳改速时容量同步。
   - `policies.py` 中 L5 拿不到令牌时只结束本作业（break），**不再设置 `store_frontier_ok=False`** 永久关闭整请求写链；L3 缺父仍停止本作业（可保留 `store_frontier_ok` 仅用于真正链断裂，或改为每请求“已断链”标志但允许后续独立前缀继续——设计选取：L3 缺少父块时标记 `store_frontier_ok=False`（因链已断），L5 不足绝不置位）。
   - 设计文档修订：dev-plan §5.2.12（:803、:931）与 FINAL_PLAN §6.2（:612）的 L5 规则同步为“作业级截断 + 桶容量覆盖典型 cascade 作业”。

### 2.11 其他纳入项的关键决策

1. **PUT 完成与 publish 解耦（EF-12、C-8）**：`run_put_job` 写完对象后立即把 `ObjMeta` 放入 `control.pending_publishes`（带作业 ns），构造 Completion 返回；`report_loop` 取出最多 500 条或 256 KiB 分块 publish，成功才移除；失败指数退避（1 s→30 s），413 时二分更小分片；积压上限（如 100k 条/32 MiB）丢弃最旧并计数。`report` 失败时回填 absent/corrupt 缓冲（限容），access 可丢。`claim` 在 publish 成功后删除；新增 `POST /v1/ns/{ns}/release` 释放失败 PUT 的 claim（C-10）；`busy`/`tombstoned` 报 `ok=false`（不谎报成功），`exists` 可报 `ok=true` 不重写。
2. **C-10 PUT 状态**：4xx 记 `put_status_4xx_total`；401/403/400 认证类触发凭据重载与写熔断；503 用 `Retry-After`（若有）或指数退避（0.1 s 起，最多 3 次且不超 job deadline）；PUT 失败调用 release；不实现 `Expect: 100-continue`（后续）。
3. **ST-1**：`timer_loop` 每 5 min 或当 `|adds|+|removes| > 200k` 时触发一次快照重载（通过 `fetch_snapshot`，在锁外解码后整体替换 `Presence`）；`frontier_counts` 改为 `HashMap<String,(u32,u64 updated_at)>`，prune 超过 `FRONTIER_TTL_MS`；`stats()` 导出 `adds/removes/own_writes/frontier_counts/pending_publishes` 长度。
4. **EF-13**：`tokio::runtime::Builder::on_thread_start` 中对每个 `kvs3-io` worker 绑定 `io.cpu_list`（失败 `eprintln!` + 计数），**绝不修改调用线程亲和性**；启动后可通过 `Engine.stats()` 返回 `io_cpus_bound` 标志或日志断言；测试用独立线程检查 `/proc/self/task/*/status`。
5. **EF-14**：`EngineConfig.io.connections` 传入 `S3Store`（`HttpClient::new(max_idle_per_host)` 取 `max(connections, max_inflight_reads+max_inflight_puts)`）；池化连接失败时只丢弃当前连接并 `force_fresh` 重试，不再 `pool.remove(authority)` 清空全部健康连接。
6. **I-9**：`TierConfig`/`EngineConfig` 新增 `catalog_meta_bucket`（默认 `kvcat-meta`）；引擎 `fetch_snapshot` 的 S3 回退与 `register_descriptor` 不再写死桶名；kvcat 配置/
configure 生成器/IAM 模板同步参数化；快照超时独立为 `snapshot_timeout_ms`（默认 5000，单调 200 ms 仅用于 delta/claim/heartbeat），410 重拉失败设置 `catalog_down_start` 并打日志，连续 410 指数退避（上限 30 s）。
7. **vLLM 兼容**：
   - I-1：`if not compat.HAS_BG_INIT_HOOK or not getattr(offloading_spec, "async_init", False): self.start_background_init()`。
   - I-2：`compat.job_result` 对含 `finished_at` 的版本统一换算为 monotonic：`time.monotonic() - (time.time() - value)`（Rust 保持 UNIX 秒）；新增时钟域单测。
   - I-4：`tp_size = spec.config.parallel.tp_size`；`mla_single_copy = bool(getattr(spec, "replicated_layout", False))`；`tokens_per_chunk` 取唯一 group 的 `tokens_per_block * blocks_per_chunk`，不唯一时报错/降级；背压仅当 detector 为 `EMABackpressureDetector` 时读取公开属性。
   - I-5：`instance_id = getattr(spec.config, "engine_id", None)` 优先，其次显式配置，最后回退 `inst-{id(self)}`；启动日志打印 instance_id。
   - I-6：connector 导入改为 `vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector`；`likely_cold_hit` 用 `compat`/`make_offload_key` 构造真实 `OffloadKey`（首个全注意力组、正确 chunk 末尾 hash），并更新 mock_vllm 路径与测试。
   - SE-4：`crates/kvs3-common/src/key.rs:111` 改用 `get(0..2)/get(2..4)`，过短/非法返回 `Err`；reconcile/parse 对错误只记日志跳过。
8. **BD-1/BD-2**：删除已提交 `python/kvs3/_native.abi3.so`（`git rm`），`.gitignore`/`.dockerignore` 增加 `*.so`、`dist/`；`requires-python = ">=3.12"`（与 `abi3-py312`、vLLM 0.35 蓝图一致）；测试从已安装 wheel/build 目录导入并断言 `_native.__file__` 存在；更新 `ci/pipeline.yml` 去掉不存在目标与 `|| true`（本轮至少修正 Python 单测/Rust 测试命令，CI 接入在提交说明中注明需外部 runner）。release profile 按 B1 更新。
9. **kvcat 快照/增量收敛（部分 EF-8/EF-9）**：`insert_present` 增加“静默”内部版本用于批量 publish：`publish()` 一次锁内插入所有对象后只 `append_delta(adds, [])` 一条；`tombstone`/`purge` 在批量 GC 中可按批合并 delta（可选，至少 publish 合并）；`log` 上限由 1200 提到 `10000` 并保留按时间覆盖至少 10 min（取两者较大或按 entries）；`snapshot_build_seconds` 改为只保留最近 100 个样本；`report` 中 frontier retain 移到 GC tick，`reqs` 最多存 2 个 id；`frontier` 不持久化（`#[serde(skip)]` 但需在加载后为空，由后续 report 重建）。`ensure_ns` 读快路径（§2.6）。

---

## 3. 分阶段工作包

### Phase A（P0，硬门槛）

#### A1 失败分类、Completion 原因与 kvcat 复核
- **问题**：C-1、C-2（附带 I-7）
- **改动**：
  - `crates/kvs3-engine/src/lib.rs:50-65` `CompletionData` 增加 `reasons: Vec<u8>`；`Completion` pyclass (:868-900) 暴露 `reasons: Vec<u8>`；`submit_get/submit_put` 队列满失败路径填 `reasons=vec![3;n]`；`drain` 取消填 `vec![4;n]`。
  - `crates/kvs3-engine/src/get.rs:28-163` 重写结果分类为 `KeyOutcome { ok, reason }`；`resp.status` 分类与 XML 错误码解析（新增 `kvs3-common/src/s3/http1.rs` 或 `s3/mod.rs` 的 `parse_error_code`）；`run_get_job:165-195` 填 `reasons`，熔断打开/截止后剩余键填 `cancelled/transient`。
  - `crates/kvs3-engine/src/put.rs:14-203` 失败/取消填对应原因（`exists` ok，`busy/tombstoned` fail transient，4xx config/transient）。
  - `crates/kvs3-engine/src/lib.rs:232-244` `mark_absent_key` 仅接受 not_found/corrupt；新增 `mark_config_error`/指标。
  - `python/kvs3/vllm_tier.py:277-328` 删除 `_on_load_failed` 里的 `mark_absent`；按 `c.reasons` 记录指标/仅更新 `cut_pos/decided`。
  - `python/kvs3/config.py:12-13` 拒绝 https；`configure.py:948-951` 同步。
  - kvcat（`crates/kvs3-kvcat/src/state.rs:623-671`、`api.rs:131-141`、`main.rs`）：`pending_tombstones` 有界队列 + 后台复核任务（HEAD 404 才墓碑；corrupt 需 2 实例佐证或头不符；限速/重试）；新增指标 `tombstones_total{reason}`、`tombstone_rejected_total`。
  - `deploy/iam/instance-policy.json:5-12` 增加桶 `s3:ListBucket`；`deploy/iam/kvcat-policy.json` 确保 kvcat 可 HEAD/GET kv/*。
- **依赖**：完成 kbcat 复核队列后 A6 可用其分类；无其他前置。
- **测试**：Rust `get.rs` 分类单测（每状态→reason/上报/熔断）；Python `_on_load_failed` 单测（不再调用 mark_absent）；kvcat 复核单测（单实例 corrupt 不墓碑、第二实例墓碑、HEAD 200 拒绝、HEAD 404 墓碑）；mocks3 注入 404/403/503/ShortBody。
- **风险/回滚**：协议新增字段用 `serde(default)`；若 kvcat 复核回调出问题，可先将 `pending_verify` 关闭（HEAD 仅拒绝误删）回滚到旧上报行为需同时恢复 Python 行为；建议保留 feature 开关 `verify_tombstones`（默认 true）便于应急关闭，但默认必须开启。

#### A2 GC 修正、叶子索引与 DeleteObjects
- **问题**：C-4、EF-7、C-7、C-9（部分）
- **改动**：
  - `crates/kvs3-kvcat/src/state.rs:87-104` `NsState` 增加 `present_physical_bytes`、`pending_tomb_physical_bytes`、`#[serde(skip)] leaf_index`（并可 `#[serde(default)]` 兼容）；:178-289 更新计数/索引维护（insert/tombstone/purge 及 `report` 的 t_access 更新在 :627-637）。
  - `crates/kvs3-kvcat/src/gc.rs:35-216`：重写 `gc_tick` 淘汰与 due 逻辑；使用配置 `ec_factor`；`current_usage` 返回 `(usage,total)`；`target`/`need` 公式；批量弹出（1000/批）并 yield；删除解析使用 `DeleteResult.deleted/errors`；`now_ms` 使用实时毫秒；防止单轮重复淘汰。
  - `crates/kvs3-kvcat/src/config.rs:40-133` 增加 `ec_factor`（默认 1.25）、`s3_timeout_ms`（默认 10000）；`total_bytes` 校验与 statvfs 交叉校验在 `main.rs` 启动。
  - `crates/kvs3-kvcat/src/dwpd.rs:242-278` 新增返回 total 的读取函数。
  - `crates/kvs3-common/src/s3/mod.rs:47-51` `DeleteResult` 增加 `errors`；`http1.rs:502-544` 用 quick-xml 解析 Deleted/Error；`memory.rs` 与 `mocks3/src/api.rs` 同步结构。
  - `crates/kvs3-kvcat/src/reconcile.rs:63-193`：仅 404 删除；跳过 Tomb；使用 DeleteResult 结果；`:210-238` discover parse error 不 panic（SE-4 部分）；所有 store 调用包 timeout。
  - 文档：`docs/model-adaptation.md:78,207` 更新 GC 口径。
- **依赖**：无（可与 A1 并行），但 A1 的墓碑减少会降低 GC 压力。
- **测试**：Rust 单测连续 tick（now=0,5000…60000）累计墓碑 ≤ target；pending_tomb 不重复淘汰；物理/逻辑换算；索引在 insert/tombstone/purge/re-publish/access 后与全表计算结果一致；DeleteObjects XML 含 Error 时只 purge 成功键；reconcile 404/403/Tomb 用例。
- **风险/回滚**：`leaf_index` 为运行时索引不序列化，回退旧版本安全；`ec_factor` 默认保持 1.25；若新 GC 异常可立即通过配置 `hw/lw` 调高或回退旧二进制（持久化字段 default 兼容）。

#### A3 fenced epoch 持久化与启动/切换栅栏
- **问题**：C-3、C-16
- **改动**：
  - `crates/kvs3-common/src/proto.rs:22-30、132-137、160-169` 增加 `epoch` 字段；新增 `EpochResponse` 已有（:177-180）。
  - `crates/kvs3-kvcat/src/config.rs` 增加 `epoch_key`（默认 `kvcat-meta/epoch.json`）；`state.rs:449,473,731,822-824` epoch 载入/持久化互斥；`snapshot.rs` 增加 `load_persisted_epoch`/`persist_epoch`（带超时）；`main.rs:96-99` 启动前加载（404→0，错误退出）；`admin.rs:5-12` bump 调持久化版本；`api.rs` 新增 `GET /v1/epoch`。
  - `crates/kvs3-engine/src/config.rs` 增加/复用 `weights_epoch` 信息；`lib.rs:466-499` `initial_init` fenced 先 `kvcat.epoch()` → `recompute_for_epoch` → fetch/register → ready；`lib.rs:605-669` heartbeat 采纳规则（仅 fenced 采纳，非 fenced 设 fenced=true）；`:654-669` Presence 重建；`:946-970` 初始 state。
  - `crates/kvs3-engine/src/put.rs:25,167-187` publish 使用捕获的 ns_id，跨 ns 丢弃。
  - `python/kvs3/namespace.py:79-81` 保持 fenced 字段格式；测试适配。
  - 文档：dev-plan:476、1057 与 FINAL_PLAN:128、675 同步。
- **依赖**：A1 的 proto 变更可并行合并；B3 的 snapshot epoch 字段可复用。
- **测试**：kvcat 持久化 epoch 单测（重启恢复、bump PUT 失败不推进）；引擎 fenced 初始 ns 与 bump 后一致；非 fenced 实例看到更高 epoch 转 miss-only；kvcat 重启后新实例 ns 不回到旧代；切换后 Presence/frontier 清空；PUT 跨切换不串 ns。
- **风险/回滚**：旧数据无 epoch.json 时视为 0（与现状兼容）；若回退旧 kvcat 需删除 epoch.json 或忽略；回退旧引擎在 bump 后仍可能读旧 ns，需同时回退并清空/重建临时桶。

#### A4 鉴权 token
- **问题**：SE-1
- **改动**：`crates/kvs3-kvcat/src/config.rs:3-5、55、110-133`（默认监听、token/admin/insecure 校验与文件 0600）；`api.rs:21-56`（路由鉴权分离、常量时间比较、`/v1/epoch`）；`crates/kvs3-common/src/s3/http1.rs` 或 kvcat_client（新增 Authorization header；`KvcatClient` 构造传 token）；`crates/kvs3-engine/src/kvcat_client.rs:14-27、29-50`；`crates/kvs3-engine/src/config.rs`、`lib.rs:404-421`（构造 client）；`python/kvs3/config.py:16-21、52-57、357-365` 增加 `catalog_token_file` 校验；`vllm_tier.py` 传 json。
  部署/测试配置全量修改：`deploy/kvcat/kvcat.toml`、`deploy/vllm/*.json`、`python/kvs3/tools/configure.py`、`tests/conftest.py:28-77`、`tests/support/harness.py:96-119,143-173`、`tests/env/tier1.sh`、`tests/env/tier2_check.py`、`deploy/README.md`、`docs/config-reference.md:255`、`docs/install-deploy.md:299-312`；`deploy/iam/kvcat-policy.json`。
- **依赖**：A1 的 kvcat 队列不冲突；与真实机配置变更强耦合。
- **测试**：kvcat 无 token 启动失败/insecure 允许；错误 token 401（数据与 admin）；admin 用 admin_token 与数据 token 分离；引擎带 token 通过、无 token 被拒；Python 文件权限错误单测覆盖；Rust 单元测试常量时间比较（行为测试）。
- **风险/回滚**：滚动升级需同时更新引擎与 kvcat 配置（计划用维护窗口/停止 A/B 后一起切换）；应急回退可临时启 `insecure=true` + 旧配置，但仅限测试环境并记录。

#### A5 kvcat 锁顺序与状态收敛
- **问题**：C-5、ST-2（并顺带 EF-9 的 frontier 限容、C-8 的 batch delta 准备）
- **改动**：
  - `state.rs:623-671` report 先 drop namespaces 再 instances；`state.rs:724-808` heartbeat 先读 ns flags 再取 instances 或先 drop inst_map 再取 namespaces；`state.rs:483-486` ensure_ns 读快路径。
  - `state.rs:87-104` `claims` 加 `#[serde(skip)]`/default；`publish:599-621` 成功后移除 owner 的 claim；`claim:555-597` 过期条目清理/覆盖；`gc_tick` 开头清扫过期 claim；`child_count` 归零 remove（`tombstone:219-224`、`insert_present:263-283`、`purge:230-237`）；`instances` 超过 10 min 无心跳剔除；`snapshot_build_seconds` 改有界；`frontier` report 中 `reqs` 最多 2 个并移 prune 到 GC tick；`frontier` `#[serde(skip)]`（或持久化兼容但启动清空）。
  - `crates/kvs3-kvcat/src/api.rs` 增加 `POST /v1/ns/{ns}/release`（ReleaseRequest/Response 在 `proto.rs`）；`kvcat_client.rs` 增加 `release`；`put.rs` 失败/结束时调用（见 B3/C-10；A5 先实现接口与状态）。
  - 测试：并发 report/heartbeat/snapshot 循环 1000 次超时检测；claims/child_count/instances 清理单测；publish 批量 delta 单测。
- **依赖**：A2/A4 可并行；B3 使用 release API。
- **风险/回滚**：claims 不持久化在回退旧版本后旧版本会重新加载旧 claims（无新 claims 文件或字段 default）；对在途 60 s 影响可接受。锁顺序改动小但需并发测试，若死锁复现可单独回退本包。

#### A6 熔断器修复
- **问题**：C-6、EF-10
- **改动**：`crates/kvs3-engine/src/breaker.rs:1-211` 重写为固定桶 + 直方图/最小样本 + 状态机；`lib.rs:246-260` 拆 read/write breaker、`stats_map`；`lib.rs:764-802` timer 探针改 `s3.head_bucket`（新增 `http1.rs` 方法）及 405/501 回退；`get.rs:94-104` 错误分类与取消区分；`put.rs:144-164` 成功记录写 breaker、失败按 request 计时；`lib.rs:246-274` 熔断打开后 `run_get_job` 停止发新键；`lib.rs`/`policies.py:186-192` denial label 读取轻量状态（不取 stats 四把锁）；`deploy/iam/instance-policy.json` 桶 ListBucket。
- **依赖**：A1 的 reason 分类（cancelled/transient）；A4 凭据重载接口（可先 stub）。
- **测试**：Open→HalfOpen→Closed 端到端（探针 HEAD 200/403/5xx）；截止期截断不打开；PUT 成功样本计入；p99 最小 100 样本；读写熔断分离；探针路径不需要 `_ns` 对象存在；最低权限 IAM 下 HEAD 桶行为（mocks3 按策略模拟）。
- **风险/回滚**：`breaker_state` 对 Python 保持语义；新增 `breaker_write_state` 可忽略；回退 breaker 文件即可恢复旧行为（但 C-6 缺陷回归，仅紧急）。

#### A7 drain/close、槽位 guard、PUT 在途控制
- **问题**：SA-1、SA-2、SA-3、C-12
- **改动**：
  - `crates/kvs3-engine/src/lib.rs:1321-1353` drain 重写（draining、无 21 s 截断、等 active_jobs、取消队列原因）；`:1371-1382` close 等待；`:804-866` dispatcher 活跃计数；`get.rs:43-51、165-195` 检查 draining、join 等；`put.rs:18-165` 总 deadline、put_sem timeout、draining 检查、503 退避。
  - `crates/kvs3-engine/src/budget.rs:13,37` inflight_write 维护由 `lib.rs::submit_put:1167-1216` 与作业 RAII。
  - `crates/kvs3-engine/src/slots.rs:24-94` 改为 `Arc<SlotRegion>`+`SlotAccess`；`get.rs:35-40,154`、`put.rs:75-83` 接入；`lib.rs:988-1009` start 增加 region_len 校验与 `on_thread_start` 绑核移到 B3/EF-13。
  - `python/kvs3/vllm_tier.py:161-169、333-356` 保存 memoryview、shutdown 先 drain 再 close 再 release；`compat.py:53-62` 适配。
  - 线程/任务 RAII：`lib.rs:834-860` 作业 spawn 包装 Guard；锁 poison helper（新增 `lock_util.rs` 或内联函数）；`run_get_job/run_put_job` catch_unwind。
  - 文档：FINAL_PLAN:128、813 与 dev-plan 的 drain 超时表述改为“等待所有作业完成/取消，绝不带在途作业返回”。
- **依赖**：A6 分类、A1 reasons；B1/B2 强依赖。
- **测试**：慢 PUT（mocks3 delay 25s）下 drain 等待直至完成（不提前返回）；`put_sem` 等待在 job deadline 失败；`inflight_write_bytes` 增减与 L5 拦截；关闭期间 direct memcpy/槽位访问统计为 0 后 runtime 停止；panic 注入任务仍生成失败 completion 且 active_jobs 归零；真实 vLLM 下 `reset_prefix_cache(reset_connector=True)`/shutdown 断言不失败。
- **风险/回滚**：若 drain 等待导致异常挂起，可缩短作业 deadline/通过心跳停止；此包是 B1 前置，不能与 B1 同时回滚（先回退 B1）。

### Phase B（P1/P2，A 真机通过后实施）

#### B1 GET/PUT 零拷贝
- **问题**：ZC-1、ZC-2、ZC-3、ZC-4、ZC-5；BD-2（profile）
- **改动**：
  - `crates/kvs3-common/src/s3/http1.rs:211-297` 拆 `read_head`/`open_get`/`read_into`；`:454-464` `S3Store::get` 可复用新实现保持兼容；`ObjectStore` 不变（新增 inherent 方法）；`crates/kvs3-common/src/xxh3.rs` 暴露流式 `Xxh3` wrapper。
  - `crates/kvs3-engine/src/get.rs:28-163` 直写槽位 + 流式校验 + `reasons`；`crates/kvs3-engine/src/verify.rs:40-90` 拆出头部校验（不读 body）供 `get.rs` 调用；`slots.rs` 增加 `slot_mut`（`SlotAccess` 保护）。
  - `crates/kvs3-engine/src/put.rs:75-124` 先许可后借用 `slot_slice`、切片 xxh3、直接发送；删除 `to_vec`。
  - `Cargo.toml:41-43` release profile；`ci/pipeline.yml:13`/`deploy/docker/Dockerfile:52` 文档化 `RUSTFLAGS`。
  - 测试辅助：`mocks3` 支持慢速/截断/超长 Content-Length/虚假头响应。
- **依赖**：A1、A7 必须先完成并真机通过；B2 的每对象任务化会在 B2 后进一步并行，但 B1 可先保持 K_WAY 批次。
- **风险/回滚**：直接写槽位在取消/超时后残留半写数据，依赖 vLLM 失败释放槽位语义（FACTS 19）；若出现回归，回退 `fetch_one` 到旧 `get()` 缓冲路径（保留旧代码分支一个 commit 周期）且保留 A1/A7 修复。

#### B2 调度、预算与写策略
- **问题**：EF-1、EF-2、EF-3、EF-4、EF-5、EF-6
- **改动**：
  - `presence.rs:69-120` + `lib.rs:1037-1081` absent 队列/读锁/contiguous 只 prune 一次；`timer_loop:764-802` prune；Python `policies.py:59-68` 不再重复全量 `contiguous_present` 前缀（可缓存 prefix 结果于 `ReqState`，小改）。
  - `lib.rs:804-866` dispatcher 活跃作业上限/读优先写/`Arc<AtomicU64>` remaining_bytes；`lib.rs:1121-1140` submit 初始化；新增 `queued_read_bytes` pymethod；`policies.py:80` 使用 q+queued。
  - `get.rs:165-195` JoinSet 滑动窗口 + `abort_all/join`；`config.rs:4` K_WAY 保留为窗口默认。
  - `budget.rs:57-101` Q_max 下限、notify_waiters、read_demand floor/兴趣；`get.rs:46-78` 预算先于许可；`lib.rs` 新增 `note_read_interest`；心跳 `lib.rs:605-637` 用新 demand；`policy.py:88-98` admit 否定不缓存。
  - `budget.rs:24-47,123-162` 写桶容量按配置；`policies.py:149-153,190-208` 去掉 L5 永久闭锁；`config.py:35-39,184-193` 新配置项及校验。
  - 文档：dev-plan:799-803、931；FINAL_PLAN:612；docs/config-reference.md:145。
- **依赖**：A1（reason/cancel）、A6（breaker 状态）、A7（调度/队列）；B3 的 release 不阻塞。
- **测试**：absent 20k 条时 2048 键 lookup 不随 absent 增长（基准单测/计时断言）；dispatcher 队列顺序与 SRPT/老化、读阻塞写；JoinSet 截断后全部子任务结束才 completion；Q_max 在一行以下时自动提升与唤醒；8 实例中 1 个活跃的 read_share 接近 link（kvcat 单测 + Rust 单测）；写桶容量/不永久关闭（Python 单测）；Python 行/分支 100%。
- **风险/回滚**：调度改动用 feature 常量或可配置开关（`max_active_read_jobs`、`get_window`），可调回旧行为；read share 改动用 `read_demand_floor_bytes_s=0` 回退到旧恒定 demand。

#### B3 可靠性、兼容与部署卫生
- **问题**：EF-12、C-8、C-10、ST-1、I-9、EF-13、EF-14、I-1/I-2/I-4/I-5/I-6、SE-4、BD-1/2、I-10/I-11、EF-8/EF-9 部分
- **改动**：
  - `crates/kvs3-engine/src/put.rs:167-187` publish 移入 outbox；`lib.rs:688-747` report_loop 分批/退避/上限/report 回填；`policies.py`/`vllm_tier.py` 相关无改动除 IS。
  - `kvcat_client.rs:104-113`、`proto.rs` ReleaseRequest；`put.rs` claim 结果映射与 release；`http1.rs` 503 处理（与 A7 协调）。
  - `lib.rs:745-760`/`timer_loop` 快照刷新、frontier TTL；`lib.rs:377-380` 使用 `catalog_meta_bucket`、快照超时/410 退避；`config.rs` 新字段；`python/kvs3/config.py` 新字段/`_TOP_KEYS`、`namespace` 不涉及。
  - `crates/kvs3-engine/src/lib.rs:990-1007` `on_thread_start` 绑核；`crates/kvs3-common/src/s3/http1.rs:58-63,340-354` `S3Store` 接受 connections 参数、错误只丢弃当前连接；`crates/kvs3-engine/src/put.rs`/`get.rs` 不受影响。
  - Python 兼容：`compat.py:12、24-27、53-62`；`vllm_tier.py:96-145、391-401`；`connector.py:6`；新增单测（I-1 async_init 分支、I-2 monotonic 换算、I-4 真实属性/缺省、I-5 engine_id、I-6 key 构造）；mock_vllm 同步模块路径/签名/属性（TS-1）。
  - `key.rs:102-116` 边界修复；`reconcile.rs` 错误跳过。
  - kvcat 批量 publish 合并 delta（A5/B3 协调）、`log` 上限提升、`snapshot_build_seconds` 有界、`frontier` 不持久化、request 相关清理。
  - 部署/文档：删 `python/kvs3/_native.abi3.so`、更新 `.gitignore/.dockerignore`、`pyproject.toml:9`、`ci/pipeline.yml`、`deploy/vllm/obj-baseline.json:17` 删 `client`、`deploy/rustfs/rustfs.service:8` 改 `rustfs server`、`deploy/rustfs/bucket-init.sh`（curl 版本检查/失败退出/添加 `kv-baseline`/默认口令改必填）、`python/kvs3/tools/warmup.py:11-20`（priority/max_offload_tokens 位置）、`docs/*` 脱敏（SE-5）、update IAM `_ns` PutObject 与 `catalog_meta_bucket`。
- **依赖**：A1-A7；B1/B2 的接口稳定后完成。
- **风险/回滚**：outbox 分块/退避需单测覆盖全部失败分支；兼容改动分支多，必须每个 Python 新增分支配单测达到 100%；配置遍历用 `grep` 检查所有 configs/tests。回退时保持新字段 default，旧 kvcat/engine 可读。

#### C 测试基础设施与文档同步（横跨，随包提交）
- **TS-1/TS-2/TS-3 部分**：
  - 更新 `tests/mock_vllm/vllm/...` 路径（`vllm/distributed/kv_transfer/kv_connector/v1/offloading_connector.py` 或 mock 模块镜像真实路径）、`OffloadingSpec` 属性（保留 mock 兼容与新增真实形态两种 fixture）、`start_background_init`/drain 断言、JobResult 时钟字段。
  - 新增 `tests/contract/test_real_vllm_contract.py`（环境变量 `KVS3_REAL_VLLM=1` 在真机运行）：真实 `TieringOffloadingSpec`/`TieringOffloadingManager` 驱动 RustFSKVTier、reset_cache 期间在途作业、shutdown、熔断恢复、真实 16–20 MiB 行、kvcat 无墓碑断言；本地无真实 vLLM 时 skip 且不影响 100% Python 覆盖（新测试不计入 `kvs3` 覆盖分母，但 `kvs3` 新分支由 unit 覆盖）。
  - mocks3 增加 DeleteObjects 逐键 Error 故障注入、`SlowDownRead`、HEAD 桶状态、策略加载/缺失对象 404 vs 403（TS-3 部分）。
- **文档**：同步所有设计矛盾点（§3.8 列表）及新配置字段：`dev-docs/kvs3-dev-plan.md`（:683、694-695、799-804、880、931、1057、1350 等）、`dev-docs/vLLM-KV-FINAL_PLAN.md`（:128、333-334、540-541、612、666、798-799、813、875）、`docs/config-reference.md`（:145、:255）、`docs/ops-runbook.md`（:6-8、27-28、34、36-37）、`docs/install-deploy.md`、`docs/model-adaptation.md`、`docs/architecture.md`、`deploy/README.md`。

---

## 4. 测试矩阵与通过标准

### 4.1 单元测试（Rust + Python）

| 模块 | 必测用例 | 通过标准 |
|---|---|---|
| `kvs3-engine/get.rs` | 每个 HTTP 状态/错误码→reason；截断/超长/短包；头部校验失败不写槽位；截止期取消不记 breaker；熔断打开停止发新键；JoinSet 取消等待全部子任务 | `cargo test --workspace` 全绿；无新 `#[allow(dead_code)]` 掩盖失败 |
| `kvs3-engine/put.rs` | 4xx/5xx/503/超时原因；claim busy/tombstoned/exists；release 调用；job deadline 与 put_sem 超时；`inflight_write_bytes` RAII；写入后立即 completion（outbox） | 同上 |
| `kvs3-engine/breaker.rs` | 最小样本、p99 最小 100、读写分离、HalfOpen 单探针、探针 200/403/500、截止期不计 | 同上 |
| `slots.rs`/`lib.rs` | `SlotAccess` 计数与 closed 拒绝；close 等待；drain 等 active_jobs==0（慢 PUT 场景）；panic guard 产生失败 completion；region_len 校验 | 同上 |
| `presence.rs`/`budget.rs`/`config.rs` | absent 过期队列与查询不 prune；Q_max 下限/唤醒；demand floor/兴趣；写桶容量/不闭锁 | 同上 |
| `kvs3-kvcat` | epoch 持久化与重启；GC 连续 tick 不重复淘汰、物理字节、索引一致性、DeleteObjects Error；reconcile 404/Tomb/403；锁并发压测不死锁；claims/child_count/instances 清理；token/admin 鉴权 | 同上 |
| `kvs3-common` | `DeleteResult` XML 解析；`open_get/read_into` 流式与截断；`parse_s3_error_code`；`head_bucket`；key 短 key 不 panic | 同上 |
| Python unit（`tests/unit`） | C-1 `_on_load_failed` 不 mark_absent；FakeEngine/Completion reasons；I-1/I-2/I-4/I-5/I-6 分支；EF-6 L5 不闭锁；EF-5 admit 否定不缓存；token 文件校验；https 拒绝；memoryview shutdown 顺序；outbox 相关（如涉及） | `pytest tests/unit --cov=kvs3 --cov-branch` **行+分支 100%** |
| mocks3 | 逐键 Delete Error、SlowDownRead、慢/截断/虚假头响应、HEAD 桶 | mocks3 单测全绿 |

### 4.2 契约测试

- `tests/contract/test_contract_mock.py`：更新 mock_vllm 后验证所有接口签名/JobResult/时钟域、drain 契约（FakeEngine/真实引擎两种）、tombstone 上报契约。
- `tests/contract/test_real_vllm_contract.py`（真机/CI 有 vLLM 0.35 时）：
  1. 真实 `TieringOffloadingManager` 触发 store→load→reset_cache 时有在途作业，不抛 AssertionError，不产生墓碑。
  2. 真实 `shutdown` 在持续 load 时无 SIGSEGV/SIGBUS。
  3. 真实 `LikelyColdHit`/connector import、I-1 async_init=False（main 形态）能启动引擎。
  4. 真实 16–20 MiB 行下零拷贝读写 body 校验一致、RSS 不出现每对象大缓冲（采样）。

### 4.3 引擎/端到端（mocks3 + kvcat）

| 场景 | 注入/操作 | 断言 |
|---|---|---|
| C-1/C-2 回归 | 加载中 mocks3 延迟/断连/503/403/错误 secret/404 对象 | 仅真实 NoSuchKey 与完整 200 损坏导致 kvcat 墓碑；等待 60+ s 后仅这些键被 delete；`delete_objects_total` 不因 transient 增长；`absent_keys` 不因 transient 增长 |
| kvcat 复核 | 单实例报 corrupt；第二实例再报；HEAD 200 存在对象 | 单实例不墓碑；第二实例或头不符才墓碑；HEAD 200 拒绝并计数 |
| GC | 灌入链式对象，`mock_usage_override=0.86`，连续 12 个 tick；DeleteObjects 注入逐键 Error | 累计 tombstone ≤ target+容差；pending 不重复淘汰；失败键不 purge、下 tick 重试 |
| 锁并发 | 8 线程循环 report/heartbeat/snapshot/delta 60 s | 全部返回，无挂起，`/v1/healthz` 200 |
| 鉴权 | 无 token/错 token/admin token 调各接口 | 401/200 符合预期；引擎正常工作 |
| epoch | fenced 配置 bump→重启 kvcat→新实例 | ns_id 与 bump 后一致；旧代 ns 对象不命中；重启后 epoch 单调不回退 |
| 熔断 | 注入超过 job deadline 延迟 / 停 mocks3 / 恢复 | 截止期不打开；停服务 Open；恢复后探针 HEAD 桶成功回到 Closed；PUT 成功样本计入 |
| drain/close | 慢 PUT 3 键 + drain；持续 GET + close | drain 不提前返回；close 后无槽位访问；任务全部产出 completion |
| 零拷贝 | 截断/超长 Content-Length/头不匹配；正常 1.8 MiB/20 MiB 行 | 失败路径槽位保持哨兵、无 completion 成功；正常哈希/内容一致；无额外读拷贝代码路径（可通过代码审查+`strace` 核对页拷贝） |
| 调度/预算 | absent 2 万条、多作业 SRPT、8 实例单活跃、L5 桶耗尽后续作业 | lookup 延迟不随 absent 线性;短作业优先；单活跃实例 grant 接近 link；后续 store 作业不永久拒绝 |
| 兼容 | main 形态 spec/JobResult、connector import、likely_cold_hit 正确键 | 不抛异常、不误判；真实 OffloadKey 命中/未命中正确 |

### 4.4 真机负向用例与通过标准

见 §5.6；总通过标准：
- 所有 Rust：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 通过（含新回归测试）。
- Python：`pytest tests/unit --cov=kvs3 --cov-branch` 行+分支 **100%**；`pytest tests/contract tests/engine tests/e2e` 全部通过。
- 真实 VM + host245：A/B 输出逐 token 一致；`verify_fail=0`、`tombstones` 只在预期负向用例增长；所有负向用例后对象数量与目录状态可解释；进程退出干净。
- 真机若发现吞吐/延迟指标未达预期，记入 §5.7 测量报告，不作为功能阻断（本轮真机链路为 SSH 中继，约 5–8 MiB/s，不能代表生产 100GbE）。

---

## 5. 真机验证、部署与回滚

### 5.1 环境与前提

- A = `vm-000000000006m@z1.do.top`（192.168.189.21，vLLM :8001，kvcat :17070，relay_agent :19200）
- B = `vm-000000000006q@z1.do.top`（192.168.189.105，vLLM :8002，relay_agent :19200）
- 真实 RustFS：`http://172.16.29.245:9000`（host245，版本 **1.0.7**，基线 1.1.0）；通过本机 `relay_client.py` + 远程 `relay_agent.py` 访问（远程监听 127.0.0.1:19200）。
- 现有 `/opt/kvs3` 含 wheel 安装、二进制、配置、启动脚本、README。模型为当前部署的 `Qwen/Qwen3.5-35B-A3B-GPTQ-Int4`（或按 README 当前模型）。
- **前 10 分钟必须做**：确认当前实际运行配置、备份到 `/opt/kvs3/env/backup-pre-plan-<date>/`（A/B 的 env/configs/scripts、kvcat toml、README）；记录当前 git commit；创建专用测试桶 `kv-kvs3-plan-<date>` 与 `kvcat-meta-plan-<date>`，**不要复用生产/旧 e2e 桶**；记录 host245 上桶初始为空。

### 5.2 构建与部署步骤

1. 在实施机执行完整静态门禁（§4.4），生成新 wheel、`kvcat`、`mocks3` 二进制并记录 SHA256。
2. 通过 scp/rsync 到 A（及 B 所需二进制），保留旧版本为 `/opt/kvs3/backup-<date>/`；新 wheel 安装到 `/opt/kvs3` 对应 venv site。
3. 生成 kvcat 配置（A）：
   - `listen = "0.0.0.0:17070"`（仅内网可达或确认防火墙策略）
   - `auth_token_file = "/etc/kvs3/kvcat-token"`（0600），`admin_token_file` 可选
   - `kvcat_meta_bucket = "kvcat-meta-plan-<date>"`，`s3_bucket = "kv-kvs3-plan-<date>"`
   - `s3_endpoint = "http://127.0.0.1:19200"`（经 relay），`usage_source="statvfs"`，`total_bytes` 或自动 statvfs；`write_meter_source="smart_log"`（若设备路径不存在会告警；本轮不作为阻断但记录）
   - `grace_s=60`，水位按测试配置；如需做小规模 GC 真机验证可另起临时 kvcat 配置（独立端口/临时 meta 桶、`grace_s=5`、小 `total_bytes` 与 mock/statvfs 注意）。
4. 更新 A/B vLLM 配置（备份后）：
   - `endpoints = ["http://127.0.0.1:19200"]`，bucket/meta 使用计划测试桶
   - 新增 `catalog_token_file`（与 kvcat token 同内容，0600；注意挂在 vLLM 进程可读路径）
   - `catalog_meta_bucket = "kvcat-meta-plan-<date>"`
   - `namespace.weights_epoch = "static"`（fenced 另用临时配置验证）
   - 测试链路保留必要 benchmark 覆盖（`read_policy`/`breaker` 宽限、`read_policy.mode=throughput`、`io.get/put_timeout_ms`）但新增配置项必须在 test config 中与代码 schema 对齐（`configure.py check` 通过）。
5. 启动顺序（维护窗口内）：
   - 停 A/B vLLM（记录停止前状态），启动新 kvcat（A），`curl /v1/healthz` 200；无 token curl 数据接口 401；带 token 查询 `/v1/epoch` 200。
   - 本地验证 host245 上 `HEAD /kv-kvs3-plan-*` 返回 200（若 1.0.7 不支持 HEAD 桶，验证 fallback LIST 返回 200；结果记入报告；必要时调整探针实现后再继续）。
   - 启动 A vLLM，等待 ready（日志/`metrics` `ready=1`）；启动 B vLLM。
   - 确认 `configure check` 与 `/opt/kvs3` 脚本无参数错误。
6. 若改动涉及旧 `deploy/rustfs` 模板只改仓库不直接改 host245 系统（host245 是共享真实服务，只操作专用测试桶与 relay；不重启 RustFS 1.0.7）。

### 5.3 基线正向用例

1. A 写 P1（约 1.5 个 chunk 以上，使 chunk0 含完整 attention KV；沿用 README 当前模型示例或 Qwen1.5B 若仍可用），等待对象在 host245 可见；记录 kvcat snapshot keys、RustFS 对象数与字节、A 输出。
2. B 冷读（首次/重启后）：记录 `chunk_hits`、`read_bytes`、`promotion success`、`verify_fail=0`、`absent_keys=0`、`tombstones=0`；对比 A/B 贪心输出逐 token 一致。
3. 复测 B 重启后复用；kvcat 重启后 reconcile 收编与 epoch 恢复（static 下 ns 不变）。
4. 若做性能估算：在 VM 本地直连/relay 链路记录 TTFT 与有效吞吐（明确中继瓶颈），并与改造前记录对比；不作为 100GbE 结论。

### 5.4 真机负向用例（必须全部执行）

| 编号 | 操作 | 预期/通过标准 |
|---|---|---|
| N1 读失败不误删 | 加载过程中断开 relay 10–20 s 或恢复后注入 503（可在 relay 侧/特殊对象不好注入时用本地 mocks3 同用例先过；真机至少做 relay 断开） | 期间 `tombstones` 不增长，`delete_objects_total` 不增长；恢复后请求成功或 MISS 重算；breaker Open→Closed 可恢复 |
| N2 真实 404 | 用 host245 admin 凭据删除一个计划桶中对象（记录 key），让 B 冷读该前缀 | 该键 GET 404 NoSuchKey → kvcat HEAD 404 → tombstone；其余键不误删；`tombstone_rejected` 不异常 |
| N3 损坏对象 | 篡改一个计划桶对象 body（保留元数据，沿用既有耗材式测试），单实例读 | verify_fail=xxh3；单实例不导致 kvcat 墓碑（若只有一台实例上报）；用第二实例/第二次独立实例上报或直接构造元数据不符对象验证墓碑规则；输出不加载损坏 KV（回退重算，输出仍一致） |
| N4 鉴权 | 无 token 调用 `/v1/ns/.../retire`、`/snapshot`、`/v1/admin/epoch/bump`；用错误 token；用数据 token 调 admin | 401/403；带正确 token 通过；审计日志/指标记录 |
| N5 锁并发 | 脚本 8 并发循环 `heartbeat` + `report` + `snapshot` 60 s（使用 token） | `/v1/healthz` 持续 200，无超时/挂死；日志无死锁 |
| N6 epoch 持久化 | 临时 kvcat 配置（独立端口/桶）bump 记录 epoch；重启 kvcat；`GET /v1/epoch` | 重启后 epoch 不回退；新起实例 fenced ns_id 与 bump 后相同；旧 ns 不命中（用临时配置和 mocks3/小对象） |
| N7 GC 小规模 | 临时 kvcat（`grace_s=5`，小 `total_bytes`，计划桶），发布若干链式对象使其超 hw；观察多个 5 s tick 与 60 s 删除 | 只淘汰到 target；不为每对象全表扫描长阻塞（请求 p99 可接受）；最终对象数符合公式；重试错误不丢目录 |
| N8 drain/close | A 上在 slow load/store 期间调用 `reset_prefix_cache(reset_connector=True)`（真实 vLLM）；另一轮在 load 中 SIGTERM | 无 AssertionError；进程正常退出（无 SIGSEGV/SIGBUS）；无 vLLM 误判 |
| N9 零拷贝正确性 | 正常 A→B 冷读 20 MiB 级别行（按当前模型行大小）；用 mocks3 注入短包/长 Content-Length 用例在本地覆盖 | 输出一致、对象字节 SHA/xxh3 一致；失败不推进、不写坏槽位；strace/perf 仅作记录 |
| N10 RustFS 1.0.7 兼容 | 验证 HEAD 桶/ListBucket、DeleteObjects 解析、auth token 经 relay、`SlowedDownRead` 若可触发 | 所有操作成功或按预期降级；记录 1.0.7 与 1.1.0 差异 |

### 5.5 测量与记录

- 本地/真机上记录：修改前后 GET 每对象 CPU/页故障（若做得到：`perf stat -e page-faults`、`strace -f -c -e read,mmap,munmap,mremap`）、RSS、lookup 延迟、`read_share_bytes_per_s`、`store_admission_total` 等；记录到 `dev-docs/`（例如新增 `IMPLEMENTATION_VALIDATION.md`，不写凭据）。
- 性能不达预期时只记录事实与后续项，不临时放宽安全修复硬编码。

### 5.6 回滚步骤

1. **触发条件**：A/B 无法启动、输出不一致、数据误删、kvcat 不可用、进程崩溃、鉴权/配置阻塞。
2. **立即回滚**：
   - 停 A/B vLLM、停新 kvcat；
   - 恢复 `/opt/kvs3/env/backup-pre-plan-<date>/` 配置/脚本与旧 wheel/二进制，恢复旧 kvcat.toml（旧二进制不识别新字段但配置回退到旧 schema）；
   - 启动旧 kvcat（旧 meta 桶/旧配置），启动 A/B；
   - 如需要可将计划桶中误删对象从备份/重建前缀恢复（计划桶数据仅测试数据；不影响生产桶）。
3. **代码回滚**：`git revert` 对应 commit（按工作包原子提交，见 §6）；协议字段均 `serde(default)`，旧代码可读新持久化文件；若旧 kvs3 不能读新 `state-latest.zst` 需使用备份 meta 文件/清空计划桶重新起步。
4. **数据保护**：本轮绝不使用生产桶做负向用例；临时桶用完清理；不重启 host245 RustFS/不改系统配置。

---

## 6. 提交与推送策略

1. **分支与工作区**：在主仓 `/home/alex/Projects/KVS3` 从 `5018d01` 开始工作；如需隔离创建分支（如 `fix/review-p0-p1`），所有测试通过后合并到 `main`。
2. **原子提交顺序**（每个 commit 必须自身 fmt/clippy/test/覆盖通过，便于 `git revert`）：
   - `fix(p0): classify load failures and verify tombstones (C-1,C-2,I-7)` — A1
   - `fix(p0): fix kvcat GC eviction and delete accounting (C-4,EF-7,C-7)` — A2
   - `fix(p0): persist and fence weight epoch (C-3,C-16)` — A3
   - `fix(p0): require auth token between engine and kvcat (SE-1)` — A4 + 配置模板
   - `fix(p0): unify kvcat lock order and bound state (C-5,ST-2)` — A5
   - `fix(p0): repair breaker probe and classification (C-6,EF-10)` — A6
   - `fix(p0): honor drain/close contracts and bound PUT (SA-1,SA-2,SA-3,C-12)` — A7
   - `perf(p1): zero-copy GET/PUT with streaming verify (ZC-1..5)` — B1
   - `perf(p1): fix scheduling and budget policies (EF-1..6)` — B2
   - `fix(p1): harden publish outbox, compatibility and deploy hygiene (B3)` — B3
   - `test/docs: update contract tests, design docs and review evidence` — C + `dev-docs/review/` 是否纳入（建议纳入审计文档，体积可接受；`dev-docs/rustfs-host245.md` 继续被 gitignore，不提交）
   - 若某包由多个提交组成，仍保持每提交可独立通过门禁；不允许中途推送失败状态。
3. **推送**：所有静态门禁 + 真机验证 + 回滚演练准备完成后 `git push origin main`；推送前 `git status` 确认没有凭据/临时 relay 文件/构建产物/`*.so` 未跟踪文件（BD-1 修复后）；记录最终 commit hash 与真机验证报告位置到 README/PR 描述/交付说明。
4. **禁止**：不提交 `/home/alex/.local/share/.../KVS3.md` 内容、host245 凭据、token、ssh key、`dev-docs/rustfs-host245.md`；不把 `dist/*.whl`、`target/` 提交。

---

## 7. 工作量与风险排序

| 顺序 | 工作包 | 估算（人日） | 主要风险 | 风险等级 | 依赖 |
|---|---|---:|---|---|---|
| 1 | A1 失败分类/上报 kvcat 复核 | 2.5–3 | 跨 Rust/Python/kvcat 协议与测试；漏分类导致误删回归 | 高 | 无 |
| 2 | A7 drain/close/槽位 guard/PUT 控制 | 2–2.5 | 生命周期与 unsafe 槽位；真实 vLLM 关闭/reset 行为 | 高 | A1（reasons） |
| 3 | A2 GC/索引/Delete 解析 | 2–2.5 | GC 过度淘汰若与索引/单位不同步会删库；全表索引维护边界 | 高 | 无 |
| 4 | A3 epoch 持久化/栅栏 | 1.5–2 | 命名空间切换与 Presence/publish 竞态；kvcat 重启 | 中高 | A1（proto） |
| 5 | A4 鉴权 | 1–1.5 | 全量配置/测试/真机配置遗漏导致启动失败 | 中 | 与 A1 配置协调 |
| 6 | A6 熔断 | 1.5–2 | 状态机与探针兼容 1.0.7；影响面广但可开关 | 中 | A1 |
| 7 | A5 锁顺序/状态清理 | 1–1.5 | 并发死锁回归；claims 持久化兼容 | 中低 | 无 |
| 8 | B1 零拷贝 | 2.5–3.5 | HTTP 流式/取消/槽位写半包；vLLM 契约依赖 A7 | 高 | A1、A7 |
| 9 | B2 调度/预算/写策略 | 2–3 | 调度改动影响吞吐/公平性；EF-5 需 2 实例真机验证 | 高 | A1、A6、A7 |
| 10 | B3 可靠性/兼容/部署卫生 | 2–2.5 | 兼容改动分支多、100% Python 覆盖；outbox 积压 | 中 | A1-A7 |
| 11 | C 测试/文档/真机验证 | 2–3 | 测试矩阵与真机配置耗时；SSH 中继链路慢 | 中 | 全部 |

- 合计约 **20–24 人日**（不含真机等待/环境审批）；**6–8 个迭代日**为“一次集中实施”的合理窗口。
- **关键风险排序**：数据误删（A1/A2/A3 若测试不充分） > 生命周期崩溃/污染（A7/B1） > 真机配置/鉴权阻塞（A4） > 调度策略退化（B2） > 兼容/部署漂移（B3）。
- **建议实施顺序**：先做 A1+A2 的 Rust/Python 单元与 mocks3 回归并先在本地/模拟真机环境验证；再做 A7→B1；A3/A4/A5/A6 并行推进；B2 在 A1/A6/A7 稳定后进入；B3 最后；每完成一个 Phase A 包即提交 commit，Phase A 全部真机通过后才开始 Phase B 真机部署。

---

## 8. 实施前检查清单（给执行代理）

1. 先 `git status`/`git log` 记录基线；阅读 `REVIEW_REPORT.md` 的 C-1/C-2/C-4/C-3/SE-1/C-5/C-6/SA-1/SA-2 与 §1.6、§2 EF-1..14、§3.8（文档矛盾）。
2. 先改 proto/新增字段并保持 `#[serde(default)]`；每新增字段列出一张“生产/测试/配置/文档”四列更新清单（token、meta bucket、reasons、epoch、ReleaseRequest、DeleteError）。
3. Python 任何新增 if/分支必须有 unit 测试；Rust 每个新分支有单测或既有测试更新；不要用 `#[allow(dead_code)]` 掩盖新无效字段。
4. 真机前先在 A/本机用 mocks3+kvcat 跑完整 §4.3 矩阵；真机只做 §5 的专用桶与备份操作；任何失败先回滚到备份再分析。
5. 保留旧路径可编译（至少 B1 保留旧 `get()` 供 kvcat/快照/回退），确保单包 revert 可行。
6. 最终提交前执行：
   - `cargo fmt --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `pytest tests/unit --cov=kvs3 --cov-branch`（100%）
   - `pytest tests/contract tests/engine tests/e2e`
   - 真实机验证报告归档（不提交凭据）
7. 记录最终 commit hash、部署版本 SHA256、回滚点与遗留排除项（§1.2）到交付说明。