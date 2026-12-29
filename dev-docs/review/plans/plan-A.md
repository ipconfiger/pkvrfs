# pkvrfs（KVS3）评审整改实施计划（方案 A）

- 仓库：`/home/alex/Projects/KVS3`，基线 commit `5018d01`（`main`，origin `https://github.com/ipconfiger/pkvrfs.git`）
- 依据：`dev-docs/review/REVIEW_REPORT.md`、`FACTS.md`、`findings.json`，并已抽查 `crates/`、`python/kvs3/`、`tests/`、`deploy/` 确认现状
- 目标：一次性集中实施修复全部 P0 阻断项，并纳入本轮能安全落地、可验证的高价值 P1/P2；真机（A/B GPU VM + host245 真实 RustFS 1.0.7 + vLLM 0.35.0）验证后提交并推送 `origin main`
- 硬约束：Python 单测保持 100% 行+分支覆盖；Rust 通过 `cargo fmt --check` / `cargo clippy --all-targets -- -D warnings` / `cargo test --workspace`；设计文档与实现同步；验证兼容 RustFS 1.0.7，不依赖 1.1.0 才有的 lockless / bucket-admin 配置

---

## 1. 范围与排除项

### 1.1 纳入范围（本轮必做）

| 阶段/工作包 | 问题编号 | 内容摘要 |
|---|---|---|
| W0 构建与模板卫生 | BD-1、BD-2、I-10（模板部分）、SE-5（文档/脚本部分） | 移除提交的 `_native.abi3.so`、修正 `.gitignore`/`pyproject.toml`/CI 定义/release profile；修 `rustfs.service`、`obj-baseline.json`、`bucket-init.sh` 显式失败；清理文档内网信息与默认口令、Credentials Debug |
| W1 失败语义与墓碑规则 | C-1、C-2、I-7、C-14（仅 parent 本地化部分）、SE-4 | Completion 逐键失败原因码；仅 404 NoSuchKey 与完整 200 校验失败才上报；4xx/传输错误归瞬时/配置故障并计入熔断；Python 取消 `_on_load_failed` 的 `mark_absent`；拒绝 `https://`；parent 不匹配仅本地 MISS；`parse_object_key` 短 hash 不再 panic；实例 IAM 增加 `s3:ListBucket`（prefix `kv/*`）使缺失对象返回可判别的 404 |
| W2 kvcat 复核（墓碑前校验） | C-1、C-2（kvcat 侧） | `/report` 的 absent/corrupt 进入异步复核队列，HEAD 元数据比对 + corrupt 时 GET 校 xxh3，确认后才 tombstone；按实例限速、去重、上限、指标/告警 |
| W3 GC 修复与删除语义 | C-4、EF-7、C-7、C-11（最小校验部分） | 重写 `gc_tick`：扣除已墓碑未删物理字节、物理字节计量、一次扫描排序分批墓碑、宽限期使用实时时钟、总容量取 statvfs/配置交叉校验、DeleteObjects 逐键解析（只 purge Deleted/NoSuchKey）、NVMe 设备缺失校验与告警 |
| W4 epoch 持久化与栅栏 | C-3、C-15、C-16、C-13 | kvcat 持久化 `epoch + generation`，bump 先落盘再返回；新增 `/v1/epoch`；fenced 启动先取 epoch 后 ready、kvcat 不可达不回退；未栅栏实例见新 epoch 进 MISS-only 等待本地 drain；`ns_id` 排除 `none_hash_fp`；epoch 切换重置 Presence/frontier 并丢弃跨 epoch publish；NONE_HASH 回注 kvcat 重新 register |
| W5 kvcat 鉴权 | SE-1 | kvcat 数据 token 与 admin token 分离文件、常量时间比较、默认绑定 `127.0.0.1:7070`、未配置 token 且非 `insecure` 拒绝启动；引擎 `catalog_token_file` 与 `Authorization: Bearer`；admin 路由独立凭据；鉴权测试与 harness 适配 |
| W6 kvcat 锁/状态/启动 | C-5、ST-2、EF-8（核心缓解）、C-9（核心） | 消除 report/heartbeat 嵌套双锁；claims 发布/释放/过期清扫、child_count 归零删除、instances 回收集、指标改计数；publish 合并单条 delta、日志扩容可配、snapshot 缓存 + 后台重建、引擎快照超时放宽与 410 退避；启动先加载持久化状态并绑定监听再后台对账、S3 调用超时、reconcile 不收编 Tomb/仅 404 判无效；新增 admin 实例列表 |
| W7 熔断器 | C-6、EF-10 | 探针改为 200/404 即成功（403 视为配置故障并告警）；截止期/取消不计错误；PUT 成功也采样、按单次请求记录；错误率 ≥20 样本、p99 ≥100 样本；读写熔断分离（写侧故障不门控读）；HalfOpen 恢复测试 |
| W8 生命周期、PUT 与调度 | SA-1、SA-2、C-12、C-10、ZC-5、EF-2、EF-3、EF-4、EF-12、C-8、EF-13、EF-14、I-8（claim 严格化部分） | `draining` 标志 + 等 `active_jobs==0`；PUT 全程 job deadline、`put_sem` 超时、claim TTL 覆盖作业时长、失败 release、busy/tombstoned 判失败、exists 判成功；先拿 `put_sem` 再借槽位切片算 xxh3 直发（ZC-5）；`inflight_write_bytes` RAII 计数与引擎侧 L5 上限；publish 移入 report_loop 分块/有界/退避/413 分片、report 失败回填；dispatcher 活动读/写作业上限、读严格优先、剩余字节驱动 SRPT；GET 作业改滑动窗口（去批次屏障）；Q_max 下限 + 唤醒 + 许可顺序；claim 失败默认不写（`allow_unclaimed_writes` 显式开启）；`io.cpu_list` 绑到 kvs3-io worker；`io.connections` 生效、stale 连接只丢自身 |
| W9 读路径与引擎状态 | EF-1、ST-1（最小） | absent 过期清理移出热路径（timer/有界队列 + 读锁查询）、`contiguous_present` 单次清理；`stats` 读锁；periodic/threshold 快照刷新折叠 adds/removes、`frontier_counts` TTL 清理与 stats 导出 |
| W10 vLLM 兼容与策略 | I-1、I-2、I-4、I-5、I-6、I-9、I-11、EF-6、TS-1、TS-2、TS-3（最小） | main 下启动钩子与 `finished_at` 时钟域；spec 属性正确来源；`instance_id` 用 `engine_id`；连接器导入路径与 `likely_cold_hit` 键域；`catalog_meta_bucket` 配置化；warmup priority/参数位置；写令牌桶容量可配（默认覆盖数秒）并取消 L5/L3 永久闭锁；mock_vllm 对齐真实 v0.35.0 形状；真实 vLLM 冒烟脚本放在 VM；mocks3 支持逐键 Delete Error 注入 |
| W11 文档与收尾 | 设计文档缺陷修正（C-1、EF-6、SA-1、I-8、EF-4、C-14 等）、ops/config 文档 | 同步 `dev-docs/` 与 `docs/`、模板、README；全量测试与真机验证收尾 |

### 1.2 明确不纳入（及理由）

| 不纳入项 | 理由 / 后续 |
|---|---|
| ZC-1、ZC-2（完整）、ZC-3、ZC-4、ZC-6、ZC-7：GET 直写槽位+流式 xxh3、二进制快照、FFI 零拷贝 | 需要重写 HTTP 读路径、槽位 unsafe 不变量、快照协议；本轮的 SA-1/SA-2/C-1/C-2 已为其扫清前置条件。真机链路仅 ~5 MiB/s（SSH 中继），无法验证 10 GB/s 收益；留给下一轮配 ASAN/微基准。本轮仅纳入低风险子项：ZC-2 预分配 body、ZC-5 PUT 零拷贝、ZC-4 文档注明 AVX2 构建选项 |
| EF-5 读份额/真实需求上报 | 需按模板与生产链路重新标定准入，改错会放大超期与误拒；本轮保持 `read_demand=link` 并在文档给出 `link_bytes_per_s/fleet_size` 配置注意，下一轮配合 T0.7 基准一起改 |
| EF-8/EF-9 彻底方案（per-ns 锁分片、无锁快照构建、零拷贝快照二进制） | 需要把 `RwLock<HashMap<String, NsState>>` 重构为 per-ns 锁，触及 GC/对账/持久化全部调用点，风险高且需大数据量压测；本轮做缓解（合并 delta、日志扩容、快照缓存+后台重建、超时/退避），下一轮单独立项 |
| EF-11 Python 逐键/逐作业 FFI 与调度开销 | 与 ZC-7 FFI 零拷贝同批处理 |
| C-14 完整修复（私有 `_offload_key_positions` 过滤、滑窗/混合组旁路） | 当前 Qwen3.5 混合模型 e2e 依赖现有行为，改动需真机回归多模型；本轮仅做“parent 不匹配不墓碑”止血 |
| C-17 网关分词器/覆盖 class、SE-2 客户端自设 class 与签名信任、SE-3 MAC/HTTPS/TLS | 属于网关与传输安全设计；本轮拒绝 https、强鉴权、IAM 收紧即可阻断 P0；多租户信任模型单独立项 |
| I-8 完整方案（lockless 桶条件写验证、改普通桶/去 ILM 的架构决策） | 本轮采取可安全落地的部分：默认模板取消 lockless 桶列表、去掉 30 天 ILM、claim 失败默认不写、claim TTL 覆盖作业；不依赖未证实的 `If-None-Match:*` 原子语义 |
| C-11 完整多 kvcat/多桶协调、NVMe smart-log 设备解析 | 本轮仅做容量/设备校验与“一台存储一个 kvcat”约束文档；多桶协调需要运维拓扑变更 |
| ST-3 全量死代码清理/`lib.rs` 拆分、ST-4 RDMA 实现 | 仅移除明显无效配置（`connections` 生效、`prefix_closed` 标记废弃说明）；RDMA 仅文档标注未实现 |
| SE-1 的实例身份与 ns 归属强校验（report/claim/publish 防伪造实例） | 依赖 register/heartbeat 时序与多租户身份模型；本轮先完成数据/admin token 分离与限速 |

### 1.3 总验收门槛

1. P0 全部问题（C-1/C-2/I-7、C-4+EF-7、C-3、SE-1、C-5、C-6、SA-1/SA-2）均有单元/集成回归用例，且真机负向场景全部通过（见 §4、§5）。
2. 注入截止期、503、断连、错误 secret/时钟偏移、kvcat 重启、RustFS 暂停后：`kvcat` 的 `tombstones` / `delete_objects_total` 不因非数据原因增长；实例可自动恢复（熔断回到 Closed）。
3. `cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；`pytest --cov=kvs3 --cov-branch --cov-fail-under=100` 全绿；contract/engine/e2e 全绿。
4. 设计/运维/配置文档与实现一致；公开文档不再含内网主机/口令/凭据路径；仓库不再跟踪 `.so`。
5. 真机 A/B 两实例 + host245（RustFS 1.0.7）+ vLLM 0.35.0 端到端输出逐 token 一致、`verify_fail=0`、重启/恢复场景通过（§5）。
6. 最终提交并 `git push origin main` 成功。

---

## 2. 关键设计决策

### D1 读失败分类与墓碑规则（C-1、C-2）

新增引擎内部逐键失败原因码（Rust `u8`，Python 以 `bytes` 暴露）：

| 码 | 名称 | 触发条件 | 本地处理 | 是否上报 kvcat | 是否计入熔断 |
|---|---|---|---|---|---|
| 0 | OK | 200 完整校验通过 | 写槽位、access 上报 | 否 | 记录成功样本 |
| 1 | NOT_FOUND | 404 且响应 XML `<Code>` 为 `NoSuchKey`（解析失败按瞬时） | 本地 absent（TTL 600s） | 是（absent，reason=404） | 不计错误 |
| 2 | CORRUPT | 仅完整 200 且 `Content-Length==row_bytes`、实际收到 `row_bytes`，并校验 `len/ns/key/xxh3/mac` 失败 | 本地 absent | 是（corrupt，reason 为具体校验项） | 不计错误（数据问题非服务故障） |
| 3 | TRANSIENT | 5xx/503、429、408、I/O 错误、ShortBody/Chunked/MissingContentLength、单对象超时（未到作业截止期）、404 其它 Error 码 | 本地短冷却集合（默认 10s，可配 `io.local_cooldown_s`） | **否**（绝不墓碑） | 记录错误 |
| 4 | CANCELLED | 作业 deadline 到期、drain、closed、槽位越界/无效键 | 本地短冷却（可选） | 否 | **否** |
| 5 | CONFIG | 401/403、400、3xx、404 NoSuchBucket、`https://`、凭据/时钟类签名错误 | 立即 `miss_only` 或熔断打开、告警指标 | 否 | 立即记为错误并快速打开熔断（见 D8） |

- `VerifyReason::Parent` 与 `VerifyReason::Slot` 不判 corrupt：parent 不一致仅记本地 MISS + 指标（C-14 止血）；slot 越界为 CANCELLED。
- Python 侧合同：`get_finished_jobs` 读取 `c.completion reasons`，只对本地 `cut_pos`/`decided` 做失效处理；**删除 `_on_load_failed` 中的 `self._eng.mark_absent(bad)`**（Rust 已自行决定上报）。`mark_absent` 保留兼容但在 Python 不再调用或一并删除。
- **不再把截止期部分成功当作失败上报**：截止期只是 CANCELLED，kvcat 无墓碑。
- 同步修正设计文档自相矛盾处（FINAL_PLAN §5.2、§5.3.5 与 dev-plan §5.3.5/§1350）。

### D2 kvcat 墓碑复核（C-1、C-2 kvcat 侧）

采用**权威复核**而非“2 实例投票”，因为单实例确实可能发现真实损坏/缺失：

1. `report()` 不再直接 tombstone Present 对象，而是把 absent/corrupt 键放入 `KvcatState` 的复核队列（`VecDeque<VerifyItem>`，按 `(ns,key)` 去重），并在队列积压超上限（默认 10000）或每实例每分钟超过阈值（默认 500 键）时丢弃并计数/告警。
2. 新增后台复核任务（kvcat 主循环，每 500 ms，并发上限 16）：
   - `HEAD kv/<ns>/...`（kvcat 账号已有 `GetObject`/`ListBucket`）：
     - 404（NoSuchKey）→ tombstone（宽限期照旧）。
     - 200 → 比较响应头 `x-amz-meta-kv-len`、`x-amz-meta-kv-key`、`x-amz-meta-kv-ns`、`x-amz-meta-kv-xxh3` 与 kvcat 记录的 `ObjMeta`：
       - 元数据不一致 → tombstone（真实损坏/覆盖）；
       - 元数据一致且上报类型为 absent → 丢弃并计 `false_report_total{kind=absent}`；
       - 元数据一致且上报类型为 corrupt → 对对象做一次完整 GET（并发上限 4、超时 10 s）重算 xxh3，不一致才 tombstone，一致则丢弃并计 false_report。
     - 403/5xx/超时/传输错误 → 保留条目带退避重试（最多 5 次），不计墓碑，指标告警。
3. `retire` 管理接口仍直接墓碑（显式破坏性操作，仅 admin token 可调）。
4. 复用 `kvs3-common` 的 `xxh3`；`KvcatState` 增加复核统计指标（`report_deferred_total`、`verify_confirmed_total`、`verify_false_total`、`verify_errors_total`）。测试可直接调用复核单元函数，无需起服务。

### D3 GC 修复与索引策略（C-4、EF-7、C-7、C-11 最小项）

**决策：不引入持久 BTree 索引**（访问会更新 `t_access`，索引同步复杂且引入新一致性 bug）；改用“每 tick 一次收集 + 排序 + 批量墓碑”，把 O(N·E) 降为 O(N log N)（只在 usage>hw 时执行一次），并配合合并 delta。

`gc_tick` 新逻辑：
1. `usage = current_usage()`（statvfs 或 mock），`measured_total = cfg.read_total_bytes()`；`total = cfg.total_bytes.unwrap_or(measured_total)`。若配置值与实测偏差 >20%，启动校验告警/拒绝（配置校验）并在 tick 记录交叉校验。
2. 单次读锁扫描所有 ns：统计 `total_len`、`tomb_phys`（Tomb 对象的 `len × ec_factor`，仍占盘）、`tombstones`、`present`；`ec_factor` 新配置默认 1.25（与现有 `accounted_ratio` 一致，可配以匹配 RustFS 1.0.7/1.1.0）。
3. 淘汰目标：`target_phys = max(0, (usage - lw) * total - tomb_phys)`，仅 `usage > hw` 时执行；`freed` 以物理字节 `len × ec_factor` 累加。
4. 候选：一次读锁收集所有 `Present && child_count==0` 的叶子，结构 `(class_order, t_access, ns_id, key, phys_len)`；按 `(order, t_access, key)` 升序排序；取到 `freed >= target_phys` 为止（允许单对象超出）。
5. 墓碑：一次写锁批量执行（再次校验仍 Present 且叶子），生成**一条**合并 Delta（见 EF-8）；每 tick 只推进一层，父节点成为叶子留到下轮（避免同轮链式过度淘汰）。
6. 宽限期扫描使用“tick 开始时间 + 实际已耗时”作为当前时间（测试等价于传入 `now_ms`）；到期判断不变，access 延期逻辑保留。
7. DeleteObjects：`DeleteResult` 增加 `errors: Vec<(key, code)>`；HTTP 客户端改用 `quick-xml` 分别解析 `<Deleted><Key>` 与 `<Error><Key><Code>`（不再 substring 搜索），请求体保持 Content-MD5；只对出现在 Deleted 或 Error.Code 为 `NoSuchKey` 的键 purge；其余保持 Tomb 下轮重试；指标区分成功/失败键数。
8. 删除不存在的 `Error` 键不重试（NoSuchKey 直接 purge）。
9. `dwpd.rs`：`smart_log` 读取失败时记录指标/告警，配置校验要求 `volumes` 存在且为块设备（或明确允许挂载点并打印告警）；多 kvcat 约束写入文档（一个存储主机一个 kvcat，共享时显式配置 `total_bytes`）。
10. 加 `gc_tick_seconds` 指标；若实测 >1 s（大桶）下一轮再引入索引。

### D4 epoch 持久化与栅栏（C-3、C-15、C-16、C-13）

- kvcat：
  - 新状态 `epoch.json` 写于 `kvcat_meta_bucket` 下键 `kvcat-meta/_epoch.json`，内容 `{"epoch": N, "generation": "<uuid>"}`；`bump_epoch()` 先 PUT 成功再更新内存原子量并返回，失败返回 500 不改内存；启动时必须在加载命名空间之前读取，读取失败/不存在则生成新 generation 并写入（写失败退出启动）。
  - 新增 `GET /v1/epoch`（数据 token 鉴权）返回 `{epoch, generation}`；`HeartbeatResponse`、`Snapshot` 增加 `generation: String`（serde default 兼容旧版），`RegisterResponse` 不变。
  - epoch 单调：加载值不得小于 0；bump 并发用 `Mutex` 串行。
- 引擎：
  - `weights_epoch=="fenced"` 时构造即 `fenced=true`；`initial_init` 在 fenced 下先 `GET /v1/epoch`，`recompute_for_epoch(epoch)`（见下）后再取快照/注册；kvcat 不可达直接失败重试，**不允许 S3 回退**。static 模式保留 S3 快照/注册回退（配合 D14 的 `catalog_meta_bucket`）。
  - 心跳：
    - `r.generation != local_generation` → 强制重拉快照并重置 seq/状态；此时若 fenced 且 `r.epoch < local_epoch` 或无法确认，保持 fenced 并告警。
    - fenced 配置且 `r.epoch > local_epoch`：只有本地 `ctrl.fenced==true`（已执行过 drain/fence）才采纳：重算 ns、替换 `Presence::new()`、清空 `frontier_counts`/absent/cooldown、`register_descriptor`、拉快照、清 fenced/miss_only；未 fence 时置 `ctrl.miss_only=true` + 告警并等待本地 drain（不得因下一 tick 自动采纳）。
  - `fence()`（由 `drain_jobs` 调用）只置本地 fenced；心跳标记 `drain_fenced` 状态供上述判断。
  - `NsInfo::recompute_for_epoch` 与 Python `Namespace` 计算 `ns_id` 时显式剔除 `none_hash_fp`（字段仍保留在 descriptor 供比较）；增加“是否调用过 verify_nonehash，epoch 重算结果一致”的单测。
  - `verify_nonehash` 首次写入 fp 后置 `pending_register`，由心跳循环重新 register；kvcat `diff_fields` 对 `none_hash_fp` 双方非空时参与比较，冲突 409 → 引擎 `miss_only` + 告警；`fill_none_hash` 保留。
  - 跨 epoch PUT：`PutJob` 记录提交时 `ns_id`；publish 队列条目携带 ns_id，report_loop 只发布与当前 ns 一致的条目，否则丢弃并计 `stale_epoch_publishes_dropped` 指标；epoch 切换后旧 ns 的 publish/absent 不进入新 ns。
  - 运维文档给出显式“解除栅栏”仅通过 epoch bump + 新权重加载流程；`retire` 旧 ns 由管理员用 admin token 执行。

### D5 鉴权 token（SE-1）

- kvcat 配置：
  - 新增 `auth_token_file: Option<String>`、`admin_token_file: Option<String>`、`insecure: bool`（默认 false）；移除/废弃 `auth_token` 字符串项。
  - `validate()`：非 insecure 时两个文件都必须存在、为普通文件、属主当前用户、权限 0600、内容非空（trim 换行）；默认 `listen` 改为 `127.0.0.1:7070`（模板显式写内网地址如 `192.168.89.21:7070` 或受安全组保护的地址）。
  - 数据路由（snapshot/delta/claim/publish/report/register/heartbeat）校验 `Authorization: Bearer <data token>`；admin 路由（flags/epoch bump/retire/instances 列表）校验 admin token（不与数据 token 互通）；`/v1/healthz` 公开，`/metrics` 用数据 token（或 admin 二选一），比较用常量时间逐字节比较。
- 引擎：`TierConfig` 新增 `catalog_token_file`（允许但必须 0600 校验，与 credentials 一致），传给 `EngineConfig`；Rust 启动读取，`KvcatClient` 所有请求带 `Authorization: Bearer`。`credentials_file` 与 `catalog_token_file` 互相独立。
- 测试/工具：`tests/support/harness.py` 的 `KVCat` 写 token 文件并注入配置；`tier_cfg_dict`/`make_cfg` 增加 `catalog_token_file`；`tests/env/tier1.sh` 同步；部署模板 `deploy/kvcat/kvcat.toml`、`deploy/vllm/*.json`、Docker rootfs 默认配置生成 `kvs3 configure` 同步。
- `kvcat.toml` 里保留注释说明如何生成 token（`openssl rand -hex 32 > /etc/kvs3/kvcat.token; chmod 600`）。

### D6 锁顺序（C-5）

- 决策：**kvcat 任何函数不得同时持有 `namespaces` 与 `instances` 两把锁**。
  - `report()`：先在 `namespaces` 写锁内完成 access/absent 入复核队列/frontier 处理并取出 `(instance, applied_seq)`，释放锁后再在 `instances` 写锁更新 `applied_seq`。
  - `heartbeat()`：先 `namespaces.read()` 读取 ns flags 后释放；再获取 `instances.write()` 完成 grant/实例更新；不再在持有 `inst_map` 时锁 namespaces。
- 其他新函数（复核 tombstone、epoch 等）同上；GC 写锁只在同步段内持有，不在持锁期间 await。
- 加并发压测单测（多线程反复 report/heartbeat，带整体超时，避免回归）并保留注释说明锁序。

### D7 熔断器与探针（C-6、EF-10）

- 探针：`HEAD <bucket>/_ns/<ns>.json`，**200 或 404 均算成功**，403 记配置故障（告警/指标，不算成功），5xx/超时/传输错误算失败。维持 Open `open_s` → HalfOpen 由一个探针结果关闭/重开。
- 样本：
  - 截止期到期（`fetch_deadline == job.deadline`）、drain/closed 取消 → 不调用 `record_error`。
  - 单对象超时（per-get timeout 先于作业截止期）、5xx、传输错误 → 记错误。
  - 401/403/签名/时钟类错误 → 记错误 + `config_errors_total`，并立即 `open()`（快速止血，避免持续误请求）且设置 `miss_only` 直到半开探测成功或凭据重载。
  - PUT 每次尝试结束记录单次请求耗时样本（成功记 success，5xx/传输/403 记 error，busy/exists 跳过不记）；不再用从作业开始累计耗时。
  - 错误率评估从 ≥20 样本开始；p99 仅在窗口内样本 ≥100 时评估（或改固定桶直方图），不足 100 只用错误率。
- 读写熔断分离：`EngineInner` 增加 `write_breaker`；`is_read_ready` 只看读熔断与 control 状态；`is_write_ready` 不因读熔断而关闭，但 `write_ready` 仍需 budget/权限；PR 与测试覆盖两路独立 Open/Close。
- 凭据/时钟故障恢复：S3 返回签名/凭据类错误时，若 `credentials_file` 存在且 mtime 变化则重载 `Credentials` 重建 `S3Store`（尝试一次），否则等半开探测；`initial_init` 末尾增加 `HEAD bucket/_ns/<ns>.json` 要求 200/404（403/5xx 失败，使实例不就绪），保证错误凭据不会正常 serve（需 W1 的 IAM ListBucket）。
- `stats()` 导出 `breaker_state`、`write_breaker_state`、`breaker_open_count`、`config_errors`。

### D8 drain/close 生命周期（SA-1、SA-2）

- 引擎：
  - `draining: AtomicBool` + `closing: AtomicBool`（`closed` 保留为不可再启动）。`drain(cancel_queued)`：置 `draining=true`；取消队列中作业（因 dispatcher 现在限制活动数，队列里会有真实排队作业）并给 CANCELLED Completion；运行中的 GET/PUT 在每个键/每个 fetch 前检查 `draining`，置位后不再发起新对象 I/O，剩余键以 CANCELLED 结束；等待 `active_jobs==0`（基于 `notify_job_done`，安全上限 = `max(deadline_cap_ms, put_timeout_ms)+5000ms`，超限记录错误日志/指标但按契约仍应在其前完成，因为所有作业有界）；结束时清 `draining=false`（以便 sleep/reset 恢复后继续服务）。`await_releases` 保留为空操作但写明依赖 `active_jobs==0` 语义（无 release token 路径）。
  - `close()`：置 `closing=true`、`closed=true`、停止 dispatcher/loops；等待 `active_jobs==0`（同上上限，不取消已有拷贝但阻止新对象）；将 `slot_region` 置 `None`；`rt.shutdown_timeout(Duration::from_secs(2))`；清空 `rt_handle`。之后所有方法调用检测 closed 返回空/错误，不创建 timer。
  - `SlotRegion` 改为 `Arc<SlotRegion>` 存放在 `RwLock<Option<Arc<SlotRegion>>>`，去掉 `Copy`；`start(addr, rows, region_len)` 校验 `region_len >= rows*row_bytes` 与 `rows>0`。
  - 任务 RAII：作业任务用 guard 保证 `active_jobs` 递减与完成上报（即使 panic 也推送失败完成）；锁改用 `poison` 容忍 `unwrap_or_else(|e| e.into_inner())`。
- Python：
  - `start_background_init` 保存 `self._view_export = v`（memoryview）直到 `shutdown()` 完成（确保异常路径 vLLM 走 BufferError 保留映射），调用 `start(addr, rows, len(v))`；幂等 `_bg_started`。
  - `shutdown()` 先 `drain_jobs()`（幂等，忽略异常记录日志）再 `close()`、最后释放导出；保留 `_closed` 幂等。
  - `drain_jobs` 保持 `fence()`（fenced 配置）与 `_rel` Event 处理。

### D9 调度/预算（EF-1、EF-2、EF-3、EF-4、EF-6）

- **纳入**并明确边界：
  - dispatcher 只派发有限并发：`max_active_reads = max(2, ceil(max_inflight_reads / K_WAY))`（默认 4），`max_active_puts = max(1, 2*max_inflight_puts)`（默认 6）；其余留在队列中使 SRPT/老化、drain 取消、队列 1024 上限真正生效。
  - 读严格优先于写：`q.reads` 非空或 `active_reads>0` 时不派发新 PUT 作业（已有 PUT 作业继续，受 job deadline 约束）。
  - SRPT：`GetJob.remaining` 用 `Arc<AtomicUsize>`/计数器随对象完成递减，调度按 `remaining*row_bytes` 与等待老化计算。
  - GET 作业滑动窗口：`run_get_job` 用 `futures::stream::iter(0..n).map(fetch_one).buffer_unordered(window)`，`window = K_WAY`（或配置 `get_window` 默认 8），去掉批次屏障；结果按索引写回 `ok/reasons`；deadline 后剩余索引直接 CANCELLED。
  - Q_max：`q_max(row_bytes) = max(b_share, K_WAY * row_bytes)`（避免低于一行）；`b_share` 中 EMA 仅在上个窗口确实受限（记录过 Q_max 等待或信号量排队/饱和）时参与 min，空闲回到 grant；`sample_tick` 与 `on_heartbeat_ok` 后 `notify_waiters()`；先预留 Q_max 再取 `get_sem`（或等 permit 不占预算），RAII 归还。
  - 写令牌桶：新增 `write_policy.write_burst_s`（默认 5.0，范围 1–60）；容量 = `write_rate * write_burst_s`；`plan()` 在 L5 不足时**只截断当前作业并 break，不置永久关闭标志**；移除 `store_frontier_ok` 的永久闭锁（L3 每次按父键缺失截断当前作业即可）；同步更新配置文档与设计文档 L5 规则。`prefix_closed` 字段保留解析但标注废弃/语义改为“按作业截断”。
- **不纳入**：EF-5（见 §1.2）。

### D10 零拷贝范围（ZC-5 + ZC-2 预分配）

- **纳入**：PUT 先 `put_sem`（用 `timeout_at(job_deadline)`）再 `slot_slice(slot)`，在切片上算 xxh3 并直接 `s3.put(&body_slice)`，不再 `to_vec`；作业结束/取消由 guard 归还许可与 inflight 计数。
- **纳入**：`read_response` 在知道 Content-Length 后用 `Vec::with_capacity(min(expected, 64MiB))` 预分配，消除倍增扩容/缺页。
- **不纳入**：GET 直写槽位、流式 xxh3、二进制快照、FFI 零拷贝（理由见 §1.2；前置条件本轮已满足，下一轮实施 1.6.1/1.6.2 方案）。

### D11 kvcat 启动、快照与增量（EF-8 核心缓解、C-9 核心）

- 启动顺序：`init_epoch()` → `load_all_persisted()`（带超时/重试）→ **绑定监听并 serve** → spawn 后台 import reconcile（与每小时对账）；`/v1/healthz` 立即可用。对账任务不再阻塞启动。
- S3 客户端超时：`S3Store` 支持 `request_timeout_ms`（kvcat 配置 `s3_timeout_ms` 默认 15000；引擎沿用各调用外层超时），connect/read/write 全部受控；`HttpClient` 的 `connect` 已有 10 s，增加整体 timeout 包裹。补 `SO_KEEPALIVE` 可选（若实现成本高可留到后续，但必须有请求超时）。
- reconcile：跳过 `Tomb` 记录（不重新 adopt，也不在 reconcile 删除）；HEAD 非 200 只有 404 进入 invalid 删除，403/5xx/超时跳过并计数；DeleteObjects 只对 Deleted/NoSuchKey 记账；`discover_namespaces` 失败不 panic。
- 合并 delta：`publish()` 批量更新后只 `append_delta` 一次（含全部 adds）；`tombstone_batch`/GC/retire 同样合并；日志容量配置 `delta_log_capacity` 默认 8000（原 1200）；`delta()` 合并逻辑保持。
- 快照：`NsState.snapshot` 缓存最新构建；`snapshot()` 若 `seq` 未变直接返回缓存；若变则同步重建但放到 `tokio::task::spawn_blocking` 之外用独立锁？本轮受限于全局 map 锁——决策：保持全局锁但**先返回旧缓存快照（若存在）并标记 dirty**，由后台任务每 1 s 重建一个 dirty ns 并更新缓存（首次无缓存时同步重建）；引擎 `fetch_snapshot` kvcat 超时 200ms→2000ms，失败/410 时指数退避（1→5 s）重试并保留现有 presence/seq；`report_loop` 失败时把 `report_buf` 回填（至少保留 absent/corrupt/access）避免丢失。
- 已知局限写入文档与注释：彻底无锁/分片在下一轮；本轮保证旧快照 + delta 追赶（日志容量扩大防止立即 410）。

### D12 lockless 与 claim（I-8 部分）

- 默认部署模板：`deploy/rustfs/rustfs.env` 注释掉/移除 `RUSTFS_LOCKLESS_CACHE_BUCKETS`（使用普通桶语义）；`bucket-init.sh` 移除 `kv/` 前缀的 30 天 `Expiration` 规则（保留 `AbortIncompleteMultipartUpload`，泄漏由 reconcile 处理）；文档说明若启用 lockless 必须满足单写者前提。
- 引擎：`write_policy.allow_unclaimed_writes` 默认 `false`；kvcat `claim` 调用失败/超时/长度不符时不再用本地 presence 回退写，而是整作业剩余键按 TRANSIENT 失败（不写、不 publish）。`CLAIM_TTL_S` 使用 `max(60, put_timeout_ms/1000 + 10)`。
- claim 结果语义：`granted` 写入；`exists` 视为成功跳过（不发 publish，ok=true）；`busy`/`tombstoned` 视为失败（TRANSIENT/CANCELLED，ok=false），不再报成功。
- 新增 `POST /v1/ns/{ns}/claim/release`（数据 token）：请求 `{owner, keys}`，仅删除该 owner 的 claim；PUT 作业结束时对 granted 但未成功写入的键批量 release（200 ms 超时、失败仅记日志/指标）。
- kvcat `publish()` 成功后删除对应 keys 的 claims；GC tick 清扫过期 claims；claims 不参与持久化（`#[serde(skip)]` 或加载时清空）。

### D13 vLLM 兼容层与策略（W10）

- I-1：`RustFSKVTier.__init__` 改为 `if not compat.HAS_BG_INIT_HOOK or not getattr(offloading_spec, "async_init", False): self.start_background_init()`（`start_background_init` 幂等）。
- I-2：`compat.job_result`：若 `JobResult` 有 `finished_at` 字段，则把引擎 UNIX 秒转换为 monotonic：`time.monotonic() - (time.time() - finished_at)`（或直接传 `None` 让 manager 使用轮询时刻；二选一，优先传 None 若字段允许 Optional）；单测覆盖两个时钟域。
- I-4：`tp_size = spec.config.parallel.tp_size`；`mla_single_copy = spec.replicated_layout`；`tokens_per_chunk` 取唯一 `group.tokens_per_block * spec.blocks_per_chunk`（多组不一致则报错/降级为 miss-only 并告警）；backpressure 仅当 detector 类名为 `EMABackpressureDetector` 时读取公开属性并保留 `_high/_low/_failure_threshold` 兼容回退，加版本守卫。
- I-5：`instance_id` 取 `spec.config.engine_id`（否则 `<hostname>-<pid>-<rand>`），布局日志打印；kvcat 新增 `GET /v1/admin/instances`（admin token）返回实例表用于定位。
- I-6：`connector.py:6` 改为 `from vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector import OffloadingConnector`；`likely_cold_hit` 按 `tokens_per_chunk/tokens_per_hash` 计算 chunk 末块 hash + 首个非滑窗 group 构造 `OffloadKey`（无法确定时返回 False），单测用真实键域。
- I-9：`TierConfig` 新增 `catalog_meta_bucket`（默认 `kvcat-meta`），`EngineConfig` 透传，`fetch_snapshot` S3 回退使用该桶；IAM/模板/文档参数化。
- I-11：`warmup.py` 增加 `priority=10`（文档要求 `--scheduling-policy priority`），把 `max_offload_tokens: 0` 移入 `kv_transfer_params`。
- I-7：Python `TierConfig.parse` 拒绝 `https://` 的 `endpoints` 和 `catalog_url`（错误信息指向 kTLS 未实现）；`configure` 已有检查保持一致。
- TS-1：把 `tests/mock_vllm` 的 `TieringOffloadingSpec` 改成真实 v0.35.0 形状（`config.groups/parallel/engine_id/cache`，去掉 fake 顶层 `tokens_per_chunk/tp_size/mla_single_copy/instance_id/backpressure`；`SecondaryTierManager` 与 `JobResult` 保持 v0.35.0 无 `start_background_init/finished_at`；单独用 monkeypatch 测试 main 分支）；`ReqContext` 保留 `_offload_key_positions` 并加 `slots` 语义对齐。
- TS-2：新增 `tests/real_vllm/test_real_vllm_contract.py`（无真实 vllm 时 skip），在 VM 上以真实 vllm==0.35.0 构造 `TieringOffloadingSpec`/`TieringOffloadingManager` 驱动 tier，覆盖：lookup/submit/store 基本流、`reset_cache` 时有在途作业、`shutdown`、缺省生产参数 smoke；附运行脚本说明。
- TS-3 最小：mocks3 的 DeleteObjects 支持按 key 注入 Error（faults），并支持返回 403/404/SlowDownRead 的故障，供 W1/W2/W3 测试。

---

## 3. 分阶段工作包

> 约定：所有工作包必须带文档同步提交；每个包完成后先跑本地门禁再提交一个 commit。依赖图：W0 → W1 → W2 → W3 → W4 → W5 → W6 → W7 → W8 → W9 → W10 → W11。W2/W3/W5/W6 都改 kvcat 状态/路由，按此顺序串行可减少冲突；W7/W8/W9 主要在引擎，可在 W4 后交错但建议按序。每个包可独立 `git revert`，配置层保持旧配置可解析（新字段有默认值，新密钥文件要求除外——部署前备份配置）。

### W0 构建、工具链与部署模板卫生（0.5 人日，风险 L）

问题：BD-1、BD-2、I-10（模板部分）、SE-5（文档/脚本部分）。

改动：
- `git rm --cached python/kvs3/_native.abi3.so` 并删除工作区文件；`.gitignore` 增加 `*.so`、`dist/`、`python/kvs3/_native*`；`.dockerignore` 同样忽略；`tests/conftest.py:10-13` 不再依赖源码树 `.so`（导入已安装 wheel/`maturin develop` 产物；测试开始打印 `kvs3._native.__file__`）。
- `pyproject.toml:9` `requires-python = ">=3.12"`（与 `abi3-py312` 一致；文档说明 VM venv 为 3.12）。
- `Cargo.toml:41-43` `[profile.release]` 改 `opt-level=3, lto="fat", codegen-units=1`（构建时间可接受；文档注明可选 `RUSTFLAGS=-C target-cpu=x86-64-v3` 以启用 AVX2 xxh3）。
- `ci/pipeline.yml`：删除不存在的目标（`tests/mocks3` 改为实际新增路径、移除不存在的 `tests/perf`/fuzz 或明确注释未实现、`dist/*.whl` 改为 `target/wheels/*.whl`、去掉末尾 `|| true`、补 `pytest tests/engine` 和 `maturin develop` 前置）；说明目前无托管 CI，作为自托管脚本参考。
- `deploy/rustfs/rustfs.service:8` 改 `ExecStart=/usr/local/bin/rustfs server`；`deploy/vllm/obj-baseline.json:17` 删除 `client` 字段，删除 `kv-baseline` 或加入 bucket-init 默认列表，T0.6 说明 `access_mode=readwrite`；`deploy/rustfs/bucket-init.sh`：缺少 `RUSTFS_ADMIN_AK/SK` 报错退出（去掉默认 `admin/admin-secret`），检测 curl 版本 <8.0.0 时报警退出，去掉 `|| true`（create-bucket 对 BucketAlreadyOwnedByYou 容忍），admin PUT 后 GET 回读校验。
- `crates/kvs3-common/src/s3/sigv4.rs:8-13` 手写 `Debug` 隐藏 `secret_access_key`/`session_token`；清理 `docs/install-deploy.md`、`README.md`、`docs/*` 中真实内网 IP/主机名/凭据路径（改用占位符）；`deploy/README.md` 同步。
- `tests/env/tier1.sh`、`tests/support/harness.py` 保持在新构建产物路径（`target/debug`, wheel 安装）下可运行。

文件：`.gitignore`、`.dockerignore`、`pyproject.toml`、`Cargo.toml`、`ci/pipeline.yml`、`deploy/...`、`docs/...`、`README.md`、`crates/kvs3-common/src/s3/sigv4.rs:8`、`tests/conftest.py:10-13`、`tests/engine` 前置脚本。

测试：`cargo test -p kvs3-common`（Debug 隐藏 secret 断言）；`pytest tests/unit`（conftest 仍 100% 覆盖）；`bash -n deploy/rustfs/bucket-init.sh`；`maturin build --release` 后 `python -c "import kvs3._native"`。

### W1 读失败语义、Completion 原因码与上报止血（1.5 人日，风险 M）

问题：C-1（引擎/Python）、C-2（引擎）、I-7、C-14（parent 本地化）、SE-4；部署：实例 IAM 增加 ListBucket。

改动：
1. 协议与 PyO3：
   - `crates/kvs3-engine/src/lib.rs:58-68` `CompletionData` 增加 `reasons: Vec<u8>`；`lib.rs:870-887` `Completion` 增加 `#[pyo3(get)] pub reasons: Vec<u8>`（`ok` 保留给既有调用；或增加 `fail_reason(index)` 方法，选一并在 Python 使用）。
   - 定义 `const OK/NOT_FOUND/CORRUPT/TRANSIENT/CANCELLED/CONFIG: u8`（`get.rs`/`put.rs` 共用，放在新 `mod fail` 或 `config.rs`）。
2. `get.rs:28-163` `fetch_one` 返回 `(bool, u8)`：
   - deadline/closed/draining → CANCELLED，不记 breaker；
   - `get_sem`/Q_max 超时 → CANCELLED（若因 draining）或 TRANSIENT（记录无 breaker）；
   - 超时分支：`fetch_deadline == job.deadline` → CANCELLED 不记错误；`per_timeout` 先到 → TRANSIENT + `record_error`；
   - `StoreError::Chunked/MissingContentLength/ShortBody` → TRANSIENT + `record_error`（不再 `mark_absent_key`）；
   - 其它 `StoreError` → TRANSIENT + `record_error`；
   - 404：解析响应体 XML `<Code>`（小解析函数，考虑无 body/HEAD）：`NoSuchKey` → NOT_FOUND，`mark_absent_key(kid,"404",false)`；`NoSuchBucket`/无法解析 → CONFIG/TRANSIENT，告警指标，不上报；
   - 非 200：≥500/429/408 → TRANSIENT + breaker；401/403/400/3xx → CONFIG：`config_errors_total` 指标 + `breaker.record_error`（并触发 D7 快速打开/凭据重载），**不上报**；
   - `verify_get` 失败：仅 `Ns/Key/Len/Xxh3/Mac`（且已确认完整 200）→ CORRUPT + `mark_absent_key(..., true)`；`Parent` → 本地 MISS + `verify_fail("parent")` 指标，不上报不墓碑；`Slot` → CANCELLED。
3. `get.rs:165-195` `run_get_job` 写 `ok` 与 `reasons`；继续抑制 closed/deadline 之外不做决定；调用方 `lib.rs:804-866` 与 `submit_get` 队列满（`lib.rs:1104-1165` 1024 满分支）补 `reasons: vec![CANCELLED; n]`。
4. `put.rs:14-203` 增 `reasons` 字段（失败键按 C-10 的设计在 W8 细化，本包先提供默认 TRANSIENT/CANCELLED，确保 Completion 结构一致）。
5. `lib.rs:1218-1234` `mark_absent(keys)` 改为不再由 Python 调用（保留方法或删除；删除后 Python 对应调用点一起删）。
6. Python `vllm_tier.py:271-328`：
   - `get_finished_jobs` 读取 `c.reasons`（兼容旧 FakeEngine：`getattr(c, "reasons", None)`）；`bad` 仍用于 JobResult；`_on_load_failed(ctx, bad)` 改为只做 `cut_pos`/`decided` 失效，**不调用 `self._eng.mark_absent`**；对 TRANSIENT/CANCELLED 的键无需额外本地处理（引擎 cool-down 管理）；
   - `lookup` 的 `is_absent` 保持；`_ready_denial_label` 读取新 stats（见 W7）。
7. `presence.rs` 增加 `cooldown: HashMap<String,u64>`（TTL 由 `io.local_cooldown_s` 默认 10 s）：`mark_cooldown(key, now)`，`maybe_present` 若在冷却返回 false，`maybe_present_for_write` 忽略冷却；`prune` 同 EF-1 统一处理（W9 完善），本包先做简单按查询键比较过期；
   `lib.rs` 的 `mark_cooled`/`mark_absent_key` 区分写入 absent（NOT_FOUND/CORRUPT，上报）与 cooldown（TRANSIENT/CANCELLED，不上报）。
8. 配置：`python/kvs3/config.py:12-13` 将 `_ENDPOINT_RE`/`_CATALOG_RE` 改为仅 `http://`（拒绝 https，错误信息说明不支持 TLS）；Rust `EngineConfig::parse`/`config.rs:90-132` 校验 `endpoints`/`catalog_url` 以 `http://` 开头（或 Python 已拒绝，Rust 防御）。新增 `io.local_cooldown_s`（默认 10，范围 0–300）对应 `IoCfg`。
9. `key.rs:102-116` `parse_object_key`：先检查 `hex_hash.len() >= 4` 再切片（或用 `get(0..2)/get(2..4)`），异常返回 `Err(InvalidObjectKey)`；`key.rs` 增补短 hash 单测；kvcat `reconcile.rs:24-27` 对无效键记日志跳过。
10. `initial_init`（`lib.rs:466-500`）末尾：`s3.head(bucket, format!("_ns/{}.json"))` 超时 2s，200/404 通过，403/5xx 返回 Err（不 ready）；`deploy/iam/instance-policy.json` 增加 `s3:ListBucket`（Resource `arn:aws:s3:::kv-*`，Condition prefix `kv/*` 与 `_ns/*` 视需要；至少允许 `kv/*` 下 HeadBucket/ListBucket 以区分 404）。
11. 文档：`docs/protocol.md`（失败原因与上报契约）、`docs/config-reference.md`、dev-docs FINAL_PLAN/dev-plan 失败规则矛盾处。

文件：`crates/kvs3-engine/src/get.rs:28-195`、`lib.rs:58-68,182,232-244,466-500,870-887,1104-1165,1218-1234`、`put.rs:14-203`、`presence.rs:69-120`、`config.rs:27-37,90-132`、`verify.rs:40-90`、`crates/kvs3-common/src/key.rs:102-116`、`python/kvs3/vllm_tier.py:271-328`、`python/kvs3/config.py:12-13,29-33,385-397`、`deploy/iam/instance-policy.json`、`tests/mock_vllm/...`（FakeEngine/Completion 增加 reasons）、单元测试。

依赖：W0。风险：M（分类错会影响缓存自愈）；回滚：revert 本包；测试详见 §4（core_c1/c2 系列）。禁止在本包后仍存在任何 `_on_load_failed → mark_absent` 路径。

### W2 kvcat 复核队列与指标（1 人日，风险 M-H）

问题：C-1/C-2 kvcat 侧。

改动：
- `crates/kvs3-kvcat/src/state.rs:623-680` `report()`：absent/corrupt 不再直接 `st.tombstone`；改为对 `ObjState::Present` 的键调用新 `state.enqueue_verify(ns, key, kind, instance, now_ms)`（独立 `Mutex<VerifyState>`，不能在 `namespaces` 写锁内做耗时操作）；保留 access/frontier 逻辑（并把 instances 更新移出锁，顺手为 W6 的 C-5 打基础或本包直接改锁序——**决策：C-5 在本包一并改**，避免同函数二次改动；若需要可把 C-5 提前到 W2）。
- 新文件 `crates/kvs3-kvcat/src/verify.rs`：
  - `VerifyState { queue: VecDeque<VerifyItem>, pending: HashSet<(String,String)>, per_instance: HashMap<String, (u64, u32)>, ... }`；常量/配置上限（新增 kvcat 配置 `verify_max_queue=10000`, `verify_per_instance_per_min=500`, `verify_concurrency=16`, `verify_retries=5`）。
  - `verify_one(store, cfg, item, now_ms) -> VerifyOutcome`：HEAD + 元数据比对 + corrupt 时 GET 校 xxh3（复用 `kvs3_common::xxh3::xxh3_hex`）；返回 `ConfirmTombstone`, `DropFalseReport`, `Retry`, `Gone`。
  - `run_verify_batch(state)` 由 main.rs 后台循环调用（每 500ms，对有 store 的条目执行；测试直接调用批次函数）。
- `state.rs` 增加 `confirm_tombstone(ns, key, now_ms)`（调用 tombstone，锁内短操作）与指标；`Metrics`（`state.rs:331`）增加对应计数器。
- 复核结果指标并写入 `/metrics`（`state.rs:341` 起 `prometheus()`）。
- 测试：复核单元（404→tombstone、200 元数据不一致→tombstone、200 一致 absent→false、corrupt+200 一致+GET xxh3 不一致/一致、403/5xx 重试上限、去重与限速）；更新既有 `state.rs:1007` report 单测语义。

文件：`crates/kvs3-kvcat/src/state.rs:331,623-680`、新 `verify.rs`、`main.rs:101-111`、`config.rs`、`api.rs:131-141`、`Cargo.toml`（如需复用 xxh3 已在 common）、`docs/...`。

依赖：W1（引擎不再乱上报；但 kvcat 独立可用）。风险：M-H（复核逻辑误删/漏删）；回滚：revert；最坏以 `verify_max_queue=0` 临时关闭复核会退回旧行为（不推荐，仅应急）。

### W3 GC 与删除语义重写（1.5 人日，风险 M）

问题：C-4、EF-7、C-7、C-11 最小项。

改动：
- `crates/kvs3-common/src/s3/mod.rs`/`memory.rs`/`http1.rs:502-544`/`mocks3`：`DeleteResult` 增加 `errors: Vec<(String,String)>`；`delete_objects` 用 `quick-xml` 解析 Deleted/Error（`quick-xml` 已在 workspace deps）；`<Quiet>false`（默认）保持；`MemoryStore` 不产生 errors；mocks3 支持按 key 注入 Error（TS-3）。
- `crates/kvs3-kvcat/src/gc.rs:35-216` 按 D3 重写：
  - `GcReport` 增加 `target_bytes`, `pending_tomb_bytes`, `delete_errors`
  - 单次候选收集+排序+批量墓碑；使用新 `NsState::tombstone_batch(&[String], now)`（`state.rs:210-228` 附近）合并一条 Delta；
  - due 用 `now_ms + elapsed_ms`；
  - `delete_objects` 结果只 purge Deleted/NoSuchKey，错误计数并保留下轮；
  - `current_usage` 支持 `usage_source="statvfs"` 返回 `(usage, total)`，`cfg.total_bytes()` 与实测校验；`ec_factor` 配置（`kvcat.toml` 默认 1.25）。
- `crates/kvs3-kvcat/src/config.rs:99-108`：
  - 增加 `ec_factor: Option<f64>`（默认 1.25）、`s3_timeout_ms`（W6 用）、`gc_tick_seconds` 指标；
  - `validate()`：`total_bytes` 若配置且与 statvfs 差异超过阈值在启动检查（能读取时）；
  - `main.rs` GC 循环传入新参数；`dwpd.rs:86-101,228-262`：smart_log 读取失败返回错误并在 main 记录指标/告警；`volumes` 校验存在（配置校验/启动检查）。
- `mocks3` DeleteObjects 逐键 Error 注入用于测试；`tests/engine` 或 kvcat 测试验证 purge 语义。
- 文档：`docs/model-adaptation.md`、`docs/ops-runbook.md` RB-3、`docs/config-reference.md`、dev-plan GC/DWPD 章节；部署文档明确单 kvcat 约束。

依赖：W2（共享 state.rs，顺序改动）；可与 W2 合并提交点但建议独立 commit。风险：M（容量算法错误会删数据）；回滚：revert；测试必须覆盖连续多 tick 过度淘汰回归（§4）。

### W4 epoch 持久化、栅栏与 ns 修正（1.5 人日，风险 H）

问题：C-3、C-15、C-16、C-13。

改动（按 D4）：
- `crates/kvs3-common/src/proto.rs`：`HeartbeatResponse`、`Snapshot` 加 `#[serde(default)] generation: String`；新增 `EpochInfo { epoch: u64, generation: String }`；`Delta` 可选保持不变。
- `crates/kvs3-kvcat/src/state.rs:449,473,822-824`：
  - 新 `epoch_state: Mutex<EpochState>` 替代裸 AtomicU64（或在 state 上持久化函数）；`load_epoch_and_generation(store, meta_bucket, now)`、`persist_epoch`；
  - `bump_epoch()` 返回 `Result<u64,String>`：先 PUT `kvcat-meta/_epoch.json` 成功再更新内存；失败返回 500；
  - `heartbeat()` 返回 generation；`snapshot()`/`delta()` 的 `Snapshot` 附带 generation；`api.rs` 增加 `GET /v1/epoch`（数据 token）。
  - `main.rs:32-99`：启动早期（绑定监听前）调用 epoch 加载；失败退出或重试（带日志）。
  - `diff_fields`（`crates/kvs3-common/src/ns.rs:95-125`）：`none_hash_fp` 双方非空时参与比较，一方为空跳过（保持时序兼容）。
- `crates/kvs3-engine/src/config.rs:137-179`：`recompute_for_epoch(epoch, generation?)`：计算 ns_id 时从 fields 的临时副本剔除 `none_hash_fp`；`NsInfo::parse` 不变；`EngineConfig` 增加 `catalog_meta_bucket: String`（默认 `kvcat-meta`，来自 TierConfig）。
- `lib.rs`：
  - `ControlState` 增加 `generation: String`, `pending_epoch: Option<u64>`, `drain_fenced: bool`（或复用 `fenced` + `pending` 状态机按 D4）；
  - `Engine::new` fenced 配置 → `fenced=true`；
  - `initial_init`（466-500）：fenced 时先 `kvcat.epoch()`（`kvcat_client.rs` 新增）取 `{epoch,generation}`，`recompute_for_epoch`，设置 `local_epoch/generation`，再做 snapshot/register；不可达/非 200 → Err；static 保持原流程，S3 回退桶用 `cfg.catalog_meta_bucket`；
  - `heartbeat_loop`（605-686）：按 D4 状态机处理 epoch/generation；采纳时 `self.presence.write().unwrap().reset_for_epoch()`（新增方法/直接替换 `Presence::new()`）、清 `frontier_counts`、register、fetch_snapshot；`miss_only` 状态同步；
  - `verify_nonehash`（1236-1251）：设置 fp 后置 `pending_register`；`heartbeat_loop` 中处理 pending register，409 → `miss_only`+告警；
  - `put.rs:25,167-187`：PutJob 增加 `ns_id`（在 `submit_put` 时由 `current_ns_id()` 写入；`lib.rs:1167-1216`），publish 队列元素改为 `(ns_id, ObjMeta)`，`report_loop` 仅发送当前 ns 匹配的条目；不匹配计数。
  - `presence.rs` 增加 `reset()`（清 snapshot/adds/removes/own_writes/pending/absent/cooldown）。
- Python `namespace.py:51-92`：`Namespace.__init__` 计算 ns_id 前剔除 `none_hash_fp`（防御性；Python 构造时本来没有）；单测覆盖“带/不带 none_hash_fp 重算 ns_id 相同”。
- 文档：`dev-docs/kvs3-dev-plan.md:476,1057` epoch 行为、`docs/protocol.md`、`docs/ops-runbook.md` 新增 fenced 操作节（bump、drain、restart kvcat、显式 retire）。

依赖：W2（kvcat 状态/API）、W1（initial_init 探针与 fails）。风险：H（权重错配会污染推理）；回滚：revert；配置上 fenced 部署在验证未过前不启用（文档已有）。

### W5 kvcat/引擎鉴权（1 人日，风险 L-M）

问题：SE-1。

改动（按 D5）：
- `crates/kvs3-kvcat/src/config.rs:3-5,55,110-133`：新增 `auth_token_file/admin_token_file/insecure`，移除 `auth_token`（或 serde alias 警告）；默认 listen 改 `127.0.0.1:7070`；validate 强制文件权限 0600/非空；测试更新（`api.rs:220-235`、`config.rs:141-178`）。
- `api.rs:43-56` `check_auth` 改为 `check_data_auth` + `check_admin_auth`（常量时间相等比较函数）；路由分别应用（`api.rs:21-36`, `176-207`）；`metrics` 鉴权；新增 `GET /v1/admin/instances`（admin token，列表来自 instances）。
- `crates/kvs3-engine/src/config.rs:70-87`、`python/kvs3/config.py:16-21`：新增 `catalog_token_file`；Rust `load_credentials` 旁新增 `load_catalog_token(cfg)`（读文件 trim，校验权限可选由 Python 做）；`KvcatClient::new(base, token: Option<String>)`（`kvcat_client.rs:14-50`）每次 raw 请求加 `authorization` 头（用 `BTreeMap`）；`lib.rs:466-500` 构造 client 时传 token；`tests/...` fake/mock 与 harness 更新。
- 部署：`deploy/kvcat/kvcat.toml`、`deploy/vllm/*.json` 增加 `catalog_token_file`（如 `/etc/kvs3/kvcat.token`）、`kvcat` 增加 token 文件说明；`deploy/docker/rootfs` 配置生成模板/`python/kvs3/tools/configure.py` 的生成器与 lint 检查同步（`configure.py` 需检查 token 文件路径非空与权限，lint 校验）。
- 兼容：`tests/env/tier1.sh`、`harness.py` 生成 `kvcat.token`/`kvcat-admin.token`（0600）并写入配置；`FakeEngine` 不受影响。
- 文档：`docs/config-reference.md:255` 重写鉴权章节；`docs/install-deploy.md` token 分发与权限；`docs/ops-runbook.md`。

依赖：W4 新增的 `/v1/epoch` 路由也要鉴权，故在 W4 实现路由时先用占位 `check_auth`，W5 统一替换；顺序 W4→W5。风险：L-M（漏路由/测试配置）；回滚：revert，临时 `insecure=true` 仅限无不可信网络环境。

### W6 kvcat 锁、状态回收与启动/快照缓解（1.5 人日，风险 M）

问题：C-5、ST-2、EF-8（缓解）、C-9（核心）、I-5 的 admin 列表路由（在 W5/W6 完成）。

改动：
- C-5 锁序（若 W2 未提前改，在此必改）：`state.rs:623-680` report 先释放 namespaces 再更新 instances；`state.rs:724-808` heartbeat 先读 ns flags 再锁 instances；新增复核/GC/epoch 代码遵守不复锁。
- ST-2：
  - `claims` 不持久化（在 `NsState` 序列化时 `#[serde(skip)]` 或 `load_state` 清空）；`publish` 成功删除 claim；`claim()` 过期条目惰性删除；GC tick 清扫过期 claim；
  - `child_count`：tombstone/purge 后若计数为 0 则 `remove`；`purge` 删除自身作为父键的条目（在 `state.rs:230-237,239-288`）；
  - `instances`：heartbeat 时清理 `now_ms - last_heartbeat_ms > 10*HEARTBEAT_ACTIVE_MS` 的实例；新增 `GET /v1/admin/instances`（见 W5）；
  - `Metrics.snapshot_build_seconds/reconcile_seconds` 改为 `(count,sum)` 计数或保留短窗口 Vec（`state.rs:331-430`）。
  - 新增 `claim release` 接口（`proto.rs` 加 `ReleaseRequest/ReleaseResponse`，`api.rs` 路由，`kvcat_client.rs` 方法），供 W8 PUT 失败释放；本包实现并测试（W8 调用）。
- EF-8 缓解：
  - `state.rs:179-208,599-621`：`publish` 批量合并单条 delta（`insert_present` 改为内部 `insert_present_no_delta` + 返回是否新增；publish 收集所有 adds 后 `append_delta` 一次）；`append_delta` 容量改 `cfg.delta_log_capacity`（默认 8000）；
  - `state.rs:488-514` snapshot：若缓存快照存在且 seq 落后，先返回缓存（或在无缓存时构建）并标记 dirty；`main.rs` 增加后台 1s 循环检查 dirty ns 重建（首次请求无缓存仍同步）；`api.rs:70-79` handler 可继续直接调用（构建在锁内，先用单任务时延）；缓存实现放在 `NsState::snapshot_cache`（serde skip）。
  - 引擎 `lib.rs:366-389` `fetch_snapshot` timeout `200ms` → `2000ms`（可配置 `catalog_timeout_ms`？先常量 2000）；`delta_loop` 410 分支加指数退避、失败计数日志限流，且保留旧 presence 直到成功。
  - `report_loop`（`lib.rs:688-749`）失败时把 `report_buf` 回填（尤其 absent/corrupt/access），不能 `mem::take` 丢弃。
- C-9 核心：
  - `main.rs:96-99,177-187`：`load_all_persisted` 之后先 `TcpListener::bind` + 起服务，再 spawn `reconcile_all` 后台任务（加 `reconcile_running` 防重入）；load_all_persisted 本身加总超时/错误处理；
  - S3 超时：`S3Store` 增加 `request_timeout_ms` 字段和构造 `with_timeout`/`new_with_options`（保持旧 `new` 兼容），`call/call_bucket` 内 `tokio::time::timeout` 包裹 `client.request`；引擎创建 S3Store 用默认外层超时（0=无额外或明确大值），kvcat 用 `cfg.s3_timeout_ms`（默认 15000）；`HttpClient::request` 可选加 keepalive（若时间允许用 libc setsockopt，否则跳过记录）；
  - `reconcile.rs:91-108`：跳过 `Tomb`；HEAD 仅 404 入 invalid；其它状态记录 error 计数并 continue；`reconcile.rs:210-239` discover 对 parse 错误跳过（W1 已修 parse）。
- 测试：并发 report/heartbeat 无死锁（多线程 `tokio::test` + 超时）；claims/child/instances 清理；delta 合并与 410；snapshot 缓存在写入后下一次请求可见；reconcile 跳过 tomb 与 403 不删；S3 超时（mock server 不响应）。

依赖：W2（state.rs）、W4（epoch 状态/路由）、W5（鉴权路由）。风险：M；回滚：revert；快照缓存若发现陈旧快照导致风险，可将 `snapshot` 改回每次重建（配置/代码小回退）。

### W7 熔断器与探针（0.75 人日，风险 L）

问题：C-6、EF-10。

改动：
- `crates/kvs3-engine/src/breaker.rs`：
  - 增加 `record_success/record_error` 语义保持；增加 `min_p99_samples`（默认 100）配置内部常量/字段；错误率样本阈值保持 20；p99 只在 `n>=100` 时参与；`record()` 的 p99 计算可用 `select_nth_unstable` 或小顶堆（降低 EF-10 排序开销）；暴露 `force_open(now)`。
- `crates/kvs3-engine/src/lib.rs`：
  - `EngineInner` 增加 `write_breaker: Mutex<Breaker>`（或 `breakers: Mutex<Breakers>`）；`is_read_ready`/`is_write_ready` 分离；`stats_map` 输出两个状态与计数；
  - `timer_loop:764-802` 探针对 `_ns/<ns>.json`：`Ok(Ok(resp)) => matches!(resp.status, 200|404)`；403 记录配置告警并判失败；探测使用 `write_breaker`/`read_breaker` 分别处理（HalfOpen 各自探测或同一探测结果分别应用，设计：一次 HEAD 结果更新两个处于 HalfOpen 的 breaker）；
  - 截止期取消（W1 分类）不调用 breaker；`put.rs:157-164` 改为按单次尝试时长与成功/失败记录对应 breaker；`get.rs:157` 用读 breaker 记录成功；
  - CONFIG 类错误快速 `open()` 并设置 `miss_only`（或仅 breaker open；`is_read_ready` 本就看 breaker closed；`is_write_ready` 写侧独立）；
  - `initial_init` 的 S3 HEAD 探针（W1）结果可作为就绪门槛。
- `python/kvs3/vllm_tier.py:186-192` `_ready_denial_label` 优先读 `stats()["breaker_state"]`/`["write_breaker_state"]` 与缓存标签，避免重复调用；单测更新。
- 配置：`breaker` 增加可选 `min_p99_samples`（默认 100，范围 20–10000）→ Python `BreakerConfig` 与 Rust `BreakerCfg` 同步（可选；若不加常量也可，加则文档同步）。
- 测试：Open→HalfOpen→Closed 在 HEAD 200/404/403/500 下的状态；deadline 取消不打开；PUT 成功样本参与；p99 100 样本门槛；读故障不影响写（反之亦然）。

依赖：W1/W8（取调用点）。风险：L；回滚：revert（探针 200/404 兼容 1.0.7 无 ListBucket 时 403 归配置故障，测试覆盖）。

### W8 生命周期、PUT 与调度（2 人日，风险 H）

问题：SA-1、SA-2、C-12、C-10、ZC-5、EF-2、EF-3、EF-4、EF-12、C-8、EF-13、EF-14、I-8（claim 严格化）。

改动（按 D8/D9/D10/D12）：

A. 生命周期与槽位（SA-1/SA-2）：
- `lib.rs` 增 `draining/closing`、`drain` 重写（等 `active_jobs==0`，安全上限，清 draining）、`close` 重写（置 closing/closed、等 active、清 slot_region、`shutdown_timeout(2s)`、清 rt_handle）；`fetch_one`/`run_get_job`/`run_put_job` 每对象前检查 `draining||closed`。
- `slots.rs:24-94` 去 `Copy`、`slot_region: RwLock<Option<Arc<SlotRegion>>>`；`start(addr, rows, region_len)` 校验长度（`lib.rs:988-1034`）；任务用 guard（`lib.rs:835-859` 的 spawn 体）保证递减/完成上报，捕获 panic（`AssertUnwindSafe`/`catch_unwind`）；锁 unwrap 替换为 poison 容忍。
- Python `vllm_tier.py:161-169,351-356`：保存 memoryview 导出、`start` 传长度、`shutdown` 先 `drain_jobs` 再 close、释放导出；幂等 `_bg_started`。

B. PUT（C-10、C-12、ZC-5、ST-2 release、I-8）：
- `put.rs:14-203` 重写：
  - 作业开始 `job_deadline = start + put_timeout_ms`；claim TTL `max(60, put_timeout_ms/1000+10)`；`ns_id` 固定（W4）；
  - `claim` 失败/超时/长度不符：若 `allow_unclaimed_writes=false`（默认）整作业失败（reasons TRANSIENT），不写；为 true 才本地 presence 判重（旧行为）；
  - `granted`：循环检查 `draining/closed/now>=job_deadline`；`slot_slice` 校验后，先计算 xxh3（在 grant 之后）再**先获取 `put_sem`（`timeout_at(job_deadline)`）**，再次校验 deadline/ns，直接以切片发送 `s3.put`（若需要跨 await 可先持有 `Arc<SlotRegion>` 的切片引用；Rust 借用跨 await 在 `Send` 约束下成立；若编译器限制可复制到 `Bytes` 作为降级，记录设计变更）；发送超时 = `min(now+put_timeout, job_deadline)`；
  - 503：指数退避（100ms 起，至多 2 次）且 `now<deadline` 且仍在 claim TTL 内；401/403 → 失败+不计入写成功，记录 config error/写熔断；`4xx` 记指标；
  - `exists` → ok=true 跳过；`busy`/`tombstoned` → ok=false（TRANSIENT/CANCELLED）；失败 grant 键在作业末批量 release（200ms 超时）；
  - 成功对象写入 `publish_objs`（带 ns_id）后**不在此 await publish**：直接追加到 `ControlState.pending_publishes`（或新 `publish_queue`），由 `report_loop` 分批发送（见 C-8/EF-12）；Completion 立即返回（满足 vLLM 背压按实际 PUT 时长计算，不被 publish 拖慢）；
  - `inflight_write_bytes`：`submit_put` 时按 `n*row_bytes` 累加（`lib.rs:1167-1216`）并用 RAII guard 在作业任务结束/取消/队列满失败时扣减；`submit_put` 也检查 `cfg.write_policy.max_pending_bytes`，超出立即失败；`stats` 导出；
  - 取消/失败键 `remove_pending_write` 已有；补 reasons。
- `write_policy` 新键 `allow_unclaimed_writes`（默认 false），Python `config.py:35-39,184-192,445-457`、Rust `WritePolicyCfg`/`EngineConfig` 同步。

C. 调度（EF-2、EF-3、EF-4）：
- `lib.rs:804-868` dispatcher：QueueState 增加 `active_reads/active_puts`（或从计数器）；活动上限常量/配置 `max_active_reads`、`max_active_puts`（可由 `io` 派生，不新增配置或新增 `io.max_active_reads/puts` 可选）；选择规则：未达上限的排队读按 SRPT（`remaining` 递减）选一个；仅当无排队读且 `active_reads==0` 才可选 PUT（未达写上限）；`remaining_bytes` 在 `fetch_one` 完成时递减（`GetJob` 增加 `remaining: Arc<AtomicUsize>` 或任务内共享）。
- `get.rs:165-195` 改滑动窗口 `stream::iter(0..n).map(...).buffer_unordered(window)`，window=`K_WAY`（可后续配置）；结果按索引回填 `ok/reasons`；截止期/取消后剩余索引置 CANCELLED；`fetch_one` 增加 `draining` 检查。
- `budget.rs:57-101,103-116`：`q_max(row_bytes)` 下限 `K_WAY*row_bytes`；`sample_tick` 依据 `limited` 标志决定是否用 EMA 参与 `b_share`（空闲回到 grant）；`on_heartbeat_ok`/`sample_tick` 后调用 `inner.notify_budget.notify_waiters()`（需在 lib 调用点）；`get.rs:47-82` 调换为先预算后许可（或等待许可不占预算）并 RAII 归还；`ReadGuard::drop` notify_waiters。
- `budget.rs:25-47,123-161` 写桶：容量 `rate * write_burst_s`；新配置 `write_policy.write_burst_s`（默认 5.0）；Python `policies.py:144-222` 去掉 `store_frontier_ok` 永久关闭（L3/L5 只截断本作业），保留每次作业从当前前沿继续的逻辑；更新 L5 相关单测。

D. publish 队列与报告（C-8、EF-12）：
- `lib.rs:688-749,109-145`：`pending_publishes` 改为有界 `VecDeque<(String, ObjMeta)>` 或 `Vec` 上限（条数/字节，配置 `publish_max_objs=50000`/`publish_max_bytes=32MiB`）；`report_loop` 每 tick 按 ≤500 条或 ≤256KiB 分块发送（带退避、失败回填剩余）；413 时二分/逐半重试；`pending_publishes` 超限丢弃最旧并计数（reconcile 兜底）；`report_buf` 失败回填；`ReportRequest` 的 `absent/corrupt` 在 W1 已不会乱产生，仍限制大小。
- `PublishRequest` 一个大批量每次调用在 kvcat 合并为一条 delta（W6）且 `DefaultBodyLimit` 明确设置（如 4 MiB）返回 413 JSON。

E. cpu 绑核与连接池（EF-13、EF-14）：
- `lib.rs:988-1008`：`rt_builder.on_thread_start` 绑定 `numa::bind_current_thread(&cpus)`（每个 worker 继承该 CPU 集合；失败打印日志，不再绑调用线程）；新增/更新测试检查不修改主线程 affinity（可通过读取 `Cpus_allowed_list` 的集成测试或单元检查 numa 函数调用顺序）。
- `http1.rs:46-63,331-354`：`HttpClient::new(max_idle)`，`S3Store` 增加带 `max_idle` 的构造函数；引擎构造 S3Store 使用 `cfg.io.connections`；stale pooled 连接失败只丢弃该连接并新建（不清空整个 pool），保留重试一次语义；`tests` 更新/新增。
- `deploy/vllm/*.json` 的 `io.connections` 实际生效文档；`config-reference.md`。

依赖：W1（原因码）、W4（PutJob ns_id）、W6（claim release、publish 合并）、W7（两个 breaker 记录）；与 W7 有交叉调用，建议 W7 先或同批验证。风险：H（并发/生命周期/unsafe 槽位与作业取消）；回滚：revert；实现时严格保持“槽位访问只发生在作业 active 期间且 close 等待 active==0”不变量，配 ASAN/TSAN 不可用的条件下以单元/集成压力测试覆盖。

### W9 读路径 absent 清理与引擎状态（0.5 人日，风险 L）

问题：EF-1、ST-1 最小。

改动：
- `presence.rs:69-120`：
  - 新增 `prune_expired(now_ms)`（absent/cooldown 一次清理，timer_loop 每 1s 调用；或维护按时间排序队列，阈值触发）分数上限 `absent_max_keys`（默认 200k，淘汰最旧）与 `cooldown_max`；
  - `is_absent`/`maybe_present`/`maybe_present_for_write` 改为只比较被查键的 `at_ms` 是否过期（清理由 timer 负责），不再全表 `retain`；签名可改为 `&self` + `now`（写锁→读锁）并在需要时由 timer 写锁清理；`contiguous_present`（`lib.rs:1068-1080`）一次锁只传 `keys[start..]` 并在锁内只做查询；pymethod 长循环在外层 `allow_threads`（若保持借用安全可只释放 GIL 于单键查询间，或依赖 Python 调用批量小规模；至少 `contiguous_present` 单次锁内不做全表清理）。
  - `stats_map`（`lib.rs:276-332`）`absent_count` 用读锁 + 不触发全表 retain（或 timer 已清）。
  - Python `lookup` 调 `is_absent`/`maybe_present` 次数不变。
- ST-1 最小：
  - `delta_loop`（`lib.rs:553-604`）记录 `|adds|+|removes|` 估算（Presence 暴露 `delta_set_len()`），超过阈值（配置/常量 50 万）或距上次快照 >10 分钟 → 主动调用 `fetch_snapshot` 并在锁外构建/替换前准备 Fuse16，然后持写锁 `apply_snapshot`（短暂），重置计数；失败则下次重试；
  - `frontier_counts`（`lib.rs:740-745,1275-1279`）：改为存 `(count, last_ms)` 并在 timer 周期按与 kvcat 一致的 `FRONTIER_TTL_MS`（6 h）清理；
  - `stats_map` 导出 `adds`,`removes`,`frontier_counts` 大小（便于真机观察）。
- 测试：插入大量 absent 后调用查询不 O(N²)；TTL 后清理；snapshot 刷新折叠；frontier 清理；Python FakeEngine 接口保持兼容。

依赖：W1（cooldown）、W4（presence reset）。风险：L；回滚：revert。

### W10 vLLM 兼容、写策略与测试基建（1.5 人日，风险 M）

问题：I-1、I-2、I-4、I-5、I-6、I-9、I-11、EF-6、TS-1、TS-2、TS-3。

改动按 D13；另外：
- `python/kvs3/config.py` 新字段：`catalog_meta_bucket`（默认 `kvcat-meta`，正则同 bucket）、`write_policy.write_burst_s`、`write_policy.allow_unclaimed_writes`、`io.local_cooldown_s`、`breaker.min_p99_samples`（若 W7 加）；`to_json` 与 `TierConfig.parse` 同步；`python/kvs3/tools/configure.py` 的生成/check 支持新字段（`catalog_meta_bucket` 从 kvcat 配置继承、token 文件路径检查、写策略默认值），`lint.py` 检查 https 与 token 文件。
- `python/kvs3/request_state.py`/`vllm_tier.py`：`instance_id` 来源、日志；`request_state.py` 的 `req_id`/`num_prompt_tokens` 兼容保持。
- `python/kvs3/tools/warmup.py` 按 I-11。
- `tests/mock_vllm/...` 对齐 v0.35.0 形状（见 D13）；`conftest.py`/`harness.py` 随之更新（`make_spec` 改为真实形态并构造 `config`）；`tests/unit/test_config.py`、`test_vllm_tier.py`、`test_compat.py` 适配并保持 100% 分支覆盖；新增 `tests/real_vllm/test_real_vllm_contract.py`（无 vllm 则 skip，VM 上运行）；`scripts/run_real_vllm_contract.sh` 或文档命令。
- mocks3（TS-3 最小）：faults 支持 DeleteObjects 逐键 Error 与对象不存在返回 403/404 切换（按配置）；补 Rust 单测。
- 文档：`docs/model-adaptation.md:75`（I-4 正确来源）、`docs/config-reference.md`（新字段/写策略/容量）、`docs/ops-runbook.md`（RB-4、fenced、warmup）、`dev-docs` L5 与兼容章节。

依赖：W1（protocol/FakeEngine reasons）、W5（token 配置）、W8（新配置语义）。风险：M（mock 形状改动会改大量单测；需保持 100% 覆盖）；回滚：revert；兼容旧 v0.35 通过属性回退与 mock 双形态测试。

### W11 文档收尾与全量门禁（1 人日，风险 L）

- 全量审校文档：
  - `dev-docs/vLLM-KV-FINAL_PLAN.md`：失败上报规则（333-334、540-541、798-799）、L5（612）、drain（128、813）、lockless（666）、新增实现说明；
  - `dev-docs/kvs3-dev-plan.md`：L5（803、931）、失败规则（683、694-695、880、1350）、Q_max（799-802）、epoch 初始化（476、1057）、drain；
  - `docs/config-reference.md`（新增/废弃字段、鉴权、https、connections、local_cooldown、write_burst_s、catalog_meta_bucket、verify 配置项）；
  - `docs/ops-runbook.md`（RB-1 探针 200/404、RB-3 GC 新语义、RB-4 客户端提示风险、fenced 流程、token 任务）；
  - `docs/install-deploy.md`（无内网 IP；token 文件、IAM ListBucket、一存储一 kvcat、RustFS 1.0.7 兼容说明）；
  - `docs/protocol.md`（generation、epoch endpoint、claim release、复核队列、失败码）；
  - `deploy/README.md`、模板；`docs/architecture.md` 更新 `GET 直写/流式 hash 未实现公告`。
- 运行全部门禁、生成测试报告与真机日志摘要；检查 `git grep` 无密钥/内网地址/生成物；确认 `dev-docs/review/` 不进入提交（公开仓库，含内部信息，保留本地未跟踪）。

---

## 4. 测试矩阵

### 4.1 Rust 单元测试（每包新增/更新）

| 包 | 用例（示例名） | 通过标准 |
|---|---|---|
| W1 | `get_classifies_failures`（404NoSuchKey、404NoSuchBucket、403、5xx、ShortBody、deadline、per-timeout、bad xxh3、bad parent）；`put_meta_short_hash_no_panic`；`config_rejects_https`；`presence_cooldown_is_local_only`；`initial_init_requires_s3_probe` | 仅 NOT_FOUND/CORRUPT 调用 `mark_absent_key`/队列；deadline 不记 breaker；parent 不墓碑；cooldown 不出现在 ReportRequest |
| W2 | `verify_head_404_tombstones`、`verify_metadata_mismatch_tombstones`、`verify_false_absent_dropped`、`verify_corrupt_get_xxh3`、`verify_retry_limit`、`verify_rate_limit_and_dedupe` | 复核前不 tombstone；确认后才 tombstone；403/5xx 不删 |
| W3 | `gc_pending_tomb_bytes_excluded`、`gc_consecutive_ticks_no_overevict`（12 个 5s tick 累计墓碑 ≈ target）、`gc_physical_byte_accounting`、`gc_delete_only_deleted_keys`、`delete_xml_parses_deleted_and_error`、`parse_key_age`、`usage_total_cross_check`、`gc_single_pass_batch_delta` | 累计墓碑物理字节不超过 `(usage-lw)*total - pending` 容差；Error 键保留 Tomb 重试；N=1e4~1e5 单 tick 不重复全表扫描（可用计数/耗时断言） |
| W4 | `epoch_persisted_before_reply`、`epoch_load_restart`、`fenced_start_waits_kvcat_epoch`、`unfenced_instance_bumps_to_miss_only`、`fenced_drain_then_adopt_new_epoch`、`ns_id_excludes_none_hash_fp`、`epoch_recompute_idempotent`、`presence_reset_on_epoch`、`stale_epoch_publish_dropped`、`nonehash_reregister_conflict` | 所有状态机分支覆盖；ns_id 计算一致 |
| W5 | `kvcat_rejects_start_without_tokens_unless_insecure`、`data_token_required_on_data_routes`、`admin_token_separate`、`constant_time_compare`、`engine_sends_bearer`（mock server 断言 header） | 401/403 正确；健康检查开放；旧 `auth_token` 行为测试更新 |
| W6 | `report_heartbeat_concurrent_no_deadlock`、`claims_cleaned_on_publish_release_expire`、`claims_not_persisted`、`child_count_cleanup`、`instances_pruned`、`publish_merges_single_delta`、`snapshot_cache_returns_old_then_refresh`、`reconcile_skips_tomb_and_403`、`s3_request_timeout`、`release_endpoint` | 并发 1000 轮 <2s；无泄漏；超时触发 |
| W7 | `probe_head_200_or_404_closes`、`probe_403_fails`、`deadline_cancel_not_error`、`put_success_samples`、`p99_requires_100_samples`、`read_write_breakers_independent` | 状态机测试覆盖所有转移 |
| W8 | `drain_waits_active_puts`（注入慢 S3/大超时，断言 drain 不早返回且 active==0）、`close_waits_active_and_clears_region`、`slot_region_start_length_check`、`put_sem_timeout_and_deadline`、`put_slot_slice_zero_copy_path`、`claim_failure_no_write`、`claim_busy_tombstone_failed`、`inflight_write_bytes_accounting`、`dispatcher_active_limits_srpt`、`get_sliding_window_no_batch_barrier`、`qmax_floor_and_wakeup`、`write_bucket_burst_no_permanent_close`、`pending_publishes_bounded_chunked`、`io_threads_affinity`、`connections_pool_limit`、`stale_connection_only_self_discard` | 所有取消/失败路径 reasons 正确；内存/许可计数归零；无永久闭锁 |
| W9 | `absent_no_full_scan_and_prune`、`cooldown_prune`、`presence_snapshot_refresh_threshold`、`frontier_ttl_cleanup` | 2 万 absent 下查询 O(1)；清理后长度正确 |
| W10 | `compat_main_bg_init`、`finished_at_monotonic_conversion`、`spec_attrs_from_real_sources`、`instance_id_engine_id`、`connector_import_path`（可 mock 路径）、`likely_cold_hit_chunk_key`、`catalog_meta_bucket_used`、`warmup_priority_and_param`、`write_burst_capacity` | 分支全覆盖（Python 侧） |

### 4.2 Python 单测（强制 100% 行+分支）

- 命令：`pytest tests/unit --cov=kvs3 --cov-branch --cov-report=term-missing --cov-fail-under=100`（以及 `tests/contract`/`tests/engine`/`tests/e2e` 中涉及 Python 的新分支也要被单测覆盖）。
- 必测：
  - `test_vllm_tier.py`：`_on_load_failed` 不再调用 `mark_absent`；`reasons` 缺失/存在两种兼容路径；`drain_jobs`/`shutdown` 新调用顺序与导出释放；`start_background_init` 幂等与 main 分支；
  - `test_config.py`：拒绝 https、`catalog_token_file` 校验（缺失/权限/内容）、新字段默认值与非法值、`catalog_meta_bucket` 校验、`write_burst_s`/`allow_unclaimed_writes`/`local_cooldown_s`；
  - `test_policies.py`：L5/L3 不再永久关闭、L5 截断后后续作业可继续、写桶容量变化；
  - `test_compat.py`：main `finished_at` 转换、`start_background_init` 分支、真 shape spec 属性来源；
  - `test_gateway_tools.py`：`configure` 新字段生成/检查、`lint` token/https 检查、warmup 参数；
  - `test_request_state.py`、`test_namespace.py`：none_hash_fp 不影响 ns_id、instance_id。
- 不允许用 `# pragma: no cover` 规避新分支（除确实不可达的环境探测，需注释理由并评审）。

### 4.3 契约与集成测试（mocks3 + kvcat 二进制）

| 场景 | 步骤/注入 | 通过标准 |
|---|---|---|
| 截止期截断不墓碑 | mocks3 对部分键延迟 > 作业 deadline，发起加载 | Completion 含 CANCELLED/TRANSIENT；kvcat `tombstones` 不增；`delete_objects_total` 不增；后续可重载（cooldown 后） |
| 503/SlowDown 不墓碑 | 注入 503 / SlowDownRead | 不产生 absent/corrupt 上报；熔断按阈值开关；恢复后可读 |
| 传输截断/断连不墓碑 | 对象返回 ShortBody/中断 | 不上报 corrupt；熔断记录；不删除对象 |
| 错误凭据/403 | 实例使用错误 secret 或 mocks3 返回 SignatureDoesNotMatch/RequestTimeTooSkewed | kvcat tombstones 保持 0；`config_errors_total` 增长；breaker 打开后恢复（修凭据/重启后 HalfOpen 200/404 关闭） |
| 真损坏仍可墓碑 | 篡改对象 body（保留元数据）或元数据 xxh3 不一致 | 引擎报 corrupt；kvcat 复核确认（GET xxh3 或 HEAD 不一致）后 tombstones+1；60s+ 后 DeleteObjects 删除 |
| 伪造 absent 被复核拒 | 直接向 kvcat `/report` 报存在的 key absent | 复核 HEAD 200 丢弃；无墓碑 |
| kvcat 重启/410 | 写超 1200（现 8000）日志或强制 log 清理触发 410；重启 kvcat | Snapshot 重建不阻塞；日志合并后不频繁 410；旧 Tomb 不被 reconcile 收编 |
| GC 连续 tick | mock usage=0.86，按 0,5s…60s 连跑 12 轮 | 累计墓碑物理量 ≈ 目标，不整库清空；Delete 错误键保留重试 |
| 鉴权 | 未带/错 token/数据 token 调 admin 路由/正确 token 全流程 | 401/403/200 符合设计 |
| fenced | 模拟 bump → 未 drain 实例 MISS-only → drain 后采用新 epoch → 重启 kvcat + 新实例 | ns_id 一致、epoch 单调、旧 ns 不被新实例读取 |
| drain/close | PUT 延迟 25s，提交作业后 `drain(cancel_queued=True)`；GET 大对象时 `close()` | drain 等待到 active==0 再返回（不早于作业结束或取消）；close 不 SIGSEGV/不返回后仍有槽位访问（可用 ASAN/子进程检查） |
| PUT 状态与 claim | busy/tombstoned/exists/403/503/claim 超时 | 失败键 ok=false；exists ok=true；release 被调用；无并发重复写 |
| 调度/预算 | 3 长作业 + 1 短作业；Q_max 低 EMA；连续读饥饿写 | 短作业先完成；不冻结到截止期；写在有读时让路、有界 |
| publish 积压 | kvcat 停 10min，小行高写速，恢复 | 无 413 死积压（分片+上限），恢复后自动清空；report 失败不丢 |
| vLLM 真实契约（VM） | 真实 vllm==0.35.0 创建 tier/manager，跑 reset_cache、shutdown、默认参数 smoke | 无异常、无断言错误、JobResult 字段完全匹配 |

### 4.4 真机负向验证（A/B VM + host245 RustFS 1.0.7 + vLLM 0.35.0）

见 §5.2 的 R1–R10。核心判据统一为：排除 `verify_fail` 的真实数据损坏后，`kvcat` `/metrics` 的 `kvs3_kvcat_tombstones`、`kvs3_kvcat_delete_objects_total` 在任何注入故障期间不得因瞬时原因上升；故障恢复后 `breaker_state/write_breaker_state` 回到 0 且冷读再次命中；A/B 贪心输出逐 token 一致；`verify_fail=0`。

---

## 5. 真机验证与部署步骤、回滚

### 5.1 部署前构建与环境

1. 本机（alex）：
   - `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
   - `maturin build --release --manifest-path crates/kvs3-engine/Cargo.toml --out target/wheels`（构建 wheel 后安装到测试 venv；Python 单测用同一 venv，覆盖率门禁）
   - `cargo build --release -p kvs3-kvcat -p kvs3-mocks3`
   - `pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100`、`pytest tests/contract tests/engine tests/e2e`（需先构建 wheel 与 debug 二进制，`tests/support/harness.py` 使用 `target/debug`）
   - `bash -n deploy/rustfs/bucket-init.sh tests/env/*.sh`
2. 准备回滚材料：
   - 记录 `git rev-parse HEAD`（应 `5018d01`）并打本地 tag `pre-review-fix`。
   - 在 VM 备份 `/opt/kvs3` 下现有 wheel/site、kvcat 二进制、`/opt/kvs3/env/vllm-config*.json`、kvcat 配置与 token（旧配置无 token 字段）、start 脚本与 pid 文件到 `/opt/kvs3/backup-pre-review-<date>/`（参照 memory 中 2026-12-21 的备份约定）。
   - 保留现有运行态桶（`kv-kvs3-2host-final`/`kvcat-meta-2host-final` 等）与 relay（`/tmp/opencode/relay.pid`、`relay_q.pid`；远端 `relay_agent` 19200 → 本机 → `172.16.29.245:9000`）。
3. 已知环境限制：host245 RustFS **1.0.7**（不支持 `RUSTFS_LOCKLESS_CACHE_BUCKETS`/bucket-durability/bucket-etag admin 新路由；不要运行 `bucket-init.sh` 的 1.1.0 admin 步骤）；验证只用普通桶和 S3 基础 API（SigV4、HEAD/GET/PUT、DeleteObjects+Content-MD5、ListObjectsV2），这些 1.0.7 均支持；`usage_source="mock"`/`total_bytes` 保持以禁用真实 GC 删除（避免误删已有测试桶）；`weights_epoch=static` 的常规 e2e 为主，fenced 用独立测试 bucket。
4. 依赖变更部署（A=vm-000000000006m 192.168.189.21，B=vm-000000000006q 192.168.189.105）：
   - 停止 B/A vLLM 与 kvcat（保留 relay）；拷贝新 `kvs3` wheel 到 `/opt/kvs3/site`（解压/覆盖）与 `kvcat` 二进制到 `/opt/kvs3/bin` 或 `/usr/local/bin`；同步新 `kvs3.tools.configure` 与模板。
   - 生成 token 文件（0600）：`/opt/kvs3/etc/kvcat.token`、`/opt/kvs3/etc/kvcat-admin.token`；更新 kvcat 配置：`listen="192.168.189.21:17070"`（或 0.0.0.0，仅 VM 内网）、`auth_token_file`、`admin_token_file`、`insecure=false`、`s3_timeout_ms=15000`、`delta_log_capacity=8000`、`verify_*` 默认、`s3_endpoint=http://127.0.0.1:19200`、`s3_bucket`/`kvcat_meta_bucket` 维持测试桶、`usage_source="mock"`、`total_bytes` 按测试桶容量值、`grace_s=60`。
   - 更新 A/B 的 `vllm-config.json`（及 tool 报告）：tier 增加 `catalog_token_file=/opt/kvs3/etc/kvcat.token`、`catalog_meta_bucket=<meta bucket>`；保留现有测试覆盖（`deadline_floor_ms=50000` 等 benchmark 值仅限 VM）；B 的 `catalog_url=http://192.168.189.21:17070`；`io.cpu_list` 可保留或置空（VM 无 NUMA 约束，避免影响现有性能）；`io.connections` 生效为 48。
   - 注意：真实真机为 root/管理员凭据，`s3:ListBucket` 天然具备；W1 的 IAM 模板变更在 mocks3/策略测试中验证，真机不重配 IAM（除非 host245 admin 支持）。
   - 依次启动 kvcat（确认 `/v1/healthz` 200、token 401 生效）、A/B vLLM（`start_vllm_a.sh`/`start_vllm_b.sh`），检查 `RustFSKVTier layout ...` 日志中的 `instance_id`、`ns_id`、`row_bytes`、`tokens_per_chunk` 与模型配置一致。

### 5.2 真机场景与通过标准

| # | 场景 | 步骤要点 | 通过标准 |
|---|---|---|---|
| R0 | 基础双实例读写 | A 发送固定 prompt（现有 Qwen3.5 配置），B 冷读同一 prompt | A/B 输出逐 token 一致；B `chunk_hits` 增加、`verify_fail=0`；kvcat `tombstones=0` |
| R1 | 鉴权 | 无 token 调 `/v1/ns/<ns>/snapshot`；数据 token 调 `/v1/admin/ns/<ns>/retire`；错 token 启动引擎 | 分别 401、403；引擎不 ready 且日志显示鉴权失败，不产生墓碑；正确 token 恢复 |
| R2 | 截止期/超时不墓碑 | 冷读过程中暂停 relay（或临时把 `get_timeout_ms` 调小/用大 prompt 使其超截止期）→ 恢复 relay | 期间 kvcat `tombstones` 不增、`delete_objects_total` 不增；B 重试/下一请求可命中；`verify_fail` 无异常增长 |
| R3 | 错误凭据/时钟（403） | 备份 B 的 `creds.json`，换成错误 secret 后重启 B；对已存在前缀发一次请求；恢复 creds 并等待半开探测（≤30s×若干）或重启 B | B 日志出现签名/配置错误；`breaker_state` 变 1 后经探针恢复为 0；kvcat `tombstones` 保持 0；对象仍在桶中（`aws s3 ls`/ListObjectsV2） |
| R4 | 假 absent 复核 | 用 admin/数据 token 直接 POST `/v1/ns/<ns>/report` 对随机不存在的 key 报 absent/对存在的 key 报 absent | 复核后不存在 key 不计墓碑（kvcat 只对 Present 键队列）；存在 key 报 absent 被 HEAD 200 丢弃；`false_report_total` 增加，tombstones 不变 |
| R5 | 真实损坏仍删除 | 在测试桶篡改一个对象 body（保留元数据）或改元数据 xxh3，B 冷读该前缀 | B 报 `verify_fail{xxh3}` 或 corrupt；kvcat 复核（GET/HEAD）后 tombstone+1；60 s+ 后对象被 DeleteObjects 删除；B 重算后输出与 A 一致 |
| R6 | kvcat 重启与 epoch/generation | 记录 A/B 的 `current_ns_id()`（可通过 stats/log），重启 kvcat，观察 A/B 心跳恢复并继续冷读；fenced 测试：独立 bucket 上设 `weights_epoch=fenced`，启动实例→bump epoch（admin token）→观察未 drain 实例 MISS-only→调用 reset/drain 或重启后采用新 epoch；再重启 kvcat 并启动新实例比较 ns_id | static：重启后无 410 循环、对象仍在、冷读命中；`kvcat` epoch 文件存在且单调；fenced：ns_id 按 epoch 变化且重启后新实例与旧实例一致（同 epoch），无旧权重命中 |
| R7 | drain/close | B 冷读进行中触发 `reset_prefix_cache(reset_connector=True)`（或等价 pause/reset）；另一次请求中向 B 发送 SIGTERM | reset 不抛 `assert not self._jobs`；网络/日志显示 drain 等待作业结束；SIGTERM 退出码 0，无 SIGSEGV/SIGBUS/core，无挂起 |
| R8 | 写路径/claim/publish | 写入新前缀（admission=always 测试配置），期间短暂停止 kvcat 5–10 s 再恢复；对 busy 场景（双实例同前缀）观察 | 无未捕获异常；恢复后对象在 kvcat 可见且冷读命中；无重复/僵尸 claim；`pending_publishes` 不无限增长 |
| R9 | 大对象/16–20 MiB 行 smoke | 若模型行大小允许（Qwen3.5 row≈21.25 MiB），记录每对象 CPU/内存（可选 `perf stat`），确认预分配与 PUT 零拷贝路径无回归 | 无内存增长异常、PUT/GET 校验通过；记录基线供下一轮零拷贝对比 |
| R10 | 回归周边 | 跑 `tests/env/tier2_check.py`（endpoint 指向 relay，bucket 测试桶），检查 key 拒绝规则与 20 MiB GET/PUT | 全部 `[ok]`；`tombstones` 不变 |
| R11 | 可选 fenced/重启压力 | 重复 R6 + R7 2–3 次 | 无死锁、无崩溃、无墓碑误增 |

说明：host245 为 RustFS 1.0.7，以上场景不依赖 1.1.0 lockless/ETag/durability admin 特性；1.1.0 专属参数（`xxh3` ETag、file-sync）在单元/模板层验证，未来 1.1.0 环境再复跑 R0–R11。所有测试桶在验证后清理，保留既有 e2e 桶不动或按运维确认后清理。

### 5.3 回滚

1. 构建/代码级：每个 W 独立 commit；出问题 `git revert <commit>`（或 `git reset --hard pre-review-fix` 仅在未推送前），重跑门禁。
2. 部署级（单包/整体）：
   - 停止 A/B vLLM 与 kvcat；
   - 恢复 `/opt/kvs3` 备份的旧 wheel/site、旧 kvcat 二进制、旧 `vllm-config*.json` 与旧 kvcat 配置（旧版无 token 字段可启动，但**旧版存在 C-1 等风险，仅作紧急回退**）；启动服务并按 memory 中命令确认 `/v1/healthz` 与 vLLM 端口；
   - 若新 kvcat 已写 `kvcat-meta/_epoch.json` 或新协议字段：旧 kvcat 忽略未知字段/键即可（`_epoch.json` 不影响旧版读取；如旧 kvcat 版本无法解析 state-latest.zst 新字段——新字段均带 `#[serde(default)]`，旧版可读；如遇不兼容，恢复部署前备份的 kvcat-meta 对象/桶快照）；
   - relay 与静态网络配置通常无需改动；回滚 token 后确认 B 的旧配置不含 `catalog_token_file`。
3. 数据级回滚：本轮不引入破坏性格式变化（proto 新字段带默认值）；新 tombstone 复核只减少误删；如出现异常批量墓碑，保留 `kvcat-meta` 备份桶/暂停 GC（停 kvcat 即可）后人工核查。

---

## 6. 提交与推送策略

1. 从 `5018d01` 创建本地分支 `fix/review-2026-12`（或直接在 main 上按包提交，推荐分支）；本地打 tag `pre-review-fix` 指向 `5018d01`。
2. 提交粒度：每个工作包一个（或两个：代码+文档）commit，消息引用问题编号，例如：
   - `chore(build): remove committed native binary, fix ignores and release profile (BD-1,BD-2,I-10)`
   - `fix(engine,kvcat): classify load failures and stop tombstoning transient errors (C-1,C-2,I-7)`
   - `fix(kvcat): verify absent/corrupt reports before tombstone (C-1,C-2)`
   - `fix(kvcat): rewrite GC accounting and DeleteObjects handling (C-4,EF-7,C-7)`
   - `fix(epoch): persist epoch generation and enforce fenced adoption (C-3,C-15,C-16,C-13)`
   - `feat(auth): separate kvcat data/admin tokens and bearer client (SE-1)`
   - `fix(kvcat): unify lock order, reclaim state, degrade startup reconcile (C-5,ST-2,EF-8,C-9)`
   - `fix(engine): breaker probe, error policy and read/write split (C-6,EF-10)`
   - `fix(engine): bounded drain/close, PUT lifecycle, scheduling and budget (SA-1,SA-2,C-10,C-12,EF-2,EF-3,EF-4,EF-12,C-8)`
   - `perf(engine): move absent pruning off hot path and bound presence state (EF-1,ST-1)`
   - `feat(compat): align vLLM main/v0.35.0 contract and write policy (I-1,I-2,I-4,I-5,I-6,I-9,I-11,EF-6,TS-1..3)`
   - `docs: sync design, config, ops and deployment docs with review fixes`
3. 每次提交前本地门禁：
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - 重新构建 wheel（`maturin build`/安装到 venv）后：
     - `pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100`
     - `pytest tests/contract tests/engine tests/e2e`
   - `git diff --check`；确认不含 `dev-docs/review/`、`dev-docs/rustfs-host245.md`、`*.so`、`dist/`、token/凭据、内网 IP/真实主机名/默认口令。
4. 真机验证通过后：
   - 在分支完成最后文档/版本记录 commit（可在 `docs/ops-runbook.md` 记录验证日期/环境/结果摘要，不写凭据）；
   - `git checkout main && git merge --ff-only fix/review-2026-12`；
   - 复核 `git log --oneline 5018d01..HEAD`、`git status` 干净；
   - `git push origin main`（不 force）；不推送 `dev-docs/review/` 等本地未跟踪文件，不创建远程标签除非主代理明确要求。
5. 若推送后发现严重问题：追加修复 commit 并重新验证推送；避免改写已推送历史；必要时发布 revert commit 并执行 §5.3 部署回滚。

---

## 7. 工作量与风险排序

| 顺序 | 工作包 | 估算（人时） | 主要风险 | 风险点 / 缓解 |
|---|---|---|---|---|
| 1 | W1 失败语义与墓碑规则 | 12h | 中 | 分类错误导致不删除真实损坏或误报；以完整 200 校验为 corrupt 的唯一来源 + 单测覆盖全部原因码 |
| 2 | W2 kvcat 复核 | 8h | 中高 | 复核队列/异步任务状态机复杂；用纯函数化的 `verify_one` + 队列测试覆盖，限速/上限保底 |
| 3 | W3 GC 重写 | 12h | 中 | 容量算法影响删数据；保留现有 GC 行为单测并新增连续 tick/物理字节/错误键测试，评审逐行核对公式 |
| 4 | W5 鉴权 | 8h | 中低 | 漏路由导致未保护或误伤；路由全表测试与 harness 全链路验证 |
| 5 | W4 epoch/栅栏 | 12h | 高 | 权重错配污染推理；严格状态机、单测覆盖与独立真机 fenced 场景；验证前不启用 fenced 部署 |
| 6 | W8 生命周期/PUT/调度 | 18h | 高 | drain/close 与槽位 unsafe、调度改动影响并发；按不变量设计、压力/负向测试、分阶段 commit 可单包回滚 |
| 7 | W6 kvcat 锁/状态/启动 | 14h | 中高 | 快照缓存一致性、锁顺序回归；并发压测 + 保留旧快照 delta 追赶；必要时可退回同步重建小改动回滚 |
| 8 | W7 熔断器 | 5h | 中低 | 探针语义、读写分离；状态机与探针响应矩阵测试 |
| 9 | W9 读路径/状态 | 5h | 低 | 锁语义改动影响 lookup；读锁化与 prune 单测、性能断言 |
| 10 | W10 vLLM 兼容/策略 | 12h | 中 | mock 形状变化与 100% 覆盖率；双形态兼容测试 + 真实 vLLM 契约脚本在 VM |
| 11 | W0 构建/模板 | 3h | 低 | 构建脚本/文档清理；无运行时逻辑风险 |
| 12 | W11 文档/收尾 | 8h | 低 | 文档遗漏；对照 review §3.8 与问题清单逐项勾选 |

总计约 **117 人时 ≈ 14–15 人日**（单代理连续实施，含测试与文档；不含真机等待时间）。建议执行顺序按表中优先级，先提交 W1 以“止血”，再 W2/W3/W4/W5/W6 完成 kvcat 侧闭环，随后 W7/W8/W9 引擎侧，最后 W10 兼容与 W11 收尾；每完成 2–3 个包即跑一次全量 Rust/Python 门禁与 mocks3/kvcat 集成测试，降低集中返工风险。