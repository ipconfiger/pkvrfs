# pkvrfs（kvs3）评审改进实施计划（方案 D）

- 基线：`/home/alex/Projects/KVS3`，commit `5018d01`（`dev-docs/review/` 为未跟踪评审材料）
- 依据：`dev-docs/review/REVIEW_REPORT.md`（结论摘要、修复优先级、§1.6、§二、§三、§四）、`FACTS.md`、`findings.json`；已抽查 `crates/kvs3-*`、`python/kvs3`、`tests/`、`deploy/` 当前源码，行号均按 `5018d01` 标注
- 目标：一次集中实施，修完全部 P0 与核心 P1、选定 P2；在 A/B GPU VM + 真实 RustFS host245（当前 1.0.7，基线 1.1.0）+ 真实 vLLM 0.35.0 上完成回归后提交并推送 `origin main`
- 验证约束：Python 单测维持 100% 行+分支覆盖；Rust 通过 `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --workspace`；设计/运维文档与实现同步

---

## 1. 范围、排除项与理由

### 1.1 纳入范围

| 优先级 | 问题 | 工作包 |
|---|---|---|
| P0 | C-1、C-2、I-7（+ Python `mark_absent` 删除） | WP1 |
| P0 | C-4 + EF-7，附带 C-7、SE-4、C-9 的 HEAD/超时/复活子项、EF-9 的计数与索引子项 | WP2 |
| P0 | C-3，附带 C-13、C-15、C-16、epoch/seq 代际 | WP3 |
| P0 | SE-1，附带 SE-5 | WP4 |
| P0 | C-5，附带 ST-2、EF-9 的状态清理子项 | WP5 |
| P0 | C-6，附带 EF-10、读写熔断分离 | WP6 |
| P0 | SA-1、SA-2，附带 C-12、SA-3、C-10、I-8 的 claim 续期/释放 | WP7 |
| P1 | ZC-1～ZC-5、EF-1、EF-2、EF-3、EF-4 | WP8 |
| P1 | EF-5、EF-6、EF-12 的写入策略与预算部分 | WP9 |
| P1/P2 | I-1、I-2、I-4、I-5、I-6、I-11、EF-13、EF-14、ST-1 | WP10 |
| P1/P2 | EF-8、I-9、C-8、EF-12（异步 publish）、C-9 的 gen_id | WP11 |
| P2/交付 | I-10、BD-1、TS-1/TS-2 最小集、文档同步、CI 与测试脚本 | WP12 |

**纳入零拷贝与调度的理由**：评审 §1.6 已逐条核对 vLLM v0.35.0 的晋升/存储 pin 契约，ZC-1～ZC-5 在 SA-1/SA-2 修复后是安全的；ZC 与 EF-2/EF-3/EF-4 同处 GET 路径，一起重写比二次返工风险更低。本轮必须把它们作为独立提交（可单独 revert），且先通过 WP1/WP7 全部回归后再进入 WP8。

### 1.2 明确不纳入（本轮不做，写入文档/后续路线）

| 项 | 理由 |
|---|---|
| ZC-6（控制面 JSON+base64 多拷贝）、ZC-7（PyO3 元数据零拷贝/批量 FFI）、EF-11（Python 调度线程逐键开销） | 无正确性影响、收益依赖大规模与 100GbE 直连实测；改动面大且会显著增加 Python 分支覆盖成本；本轮仅做 EF-8 的锁外快照与引擎超时，FFI 批量接口留待专门性能轮 |
| C-14（`_offload_key_positions` 私有字段/滑窗组） | 模板（llama/qwen/dsv3）不受影响；彻底修复需按 vLLM main 的 `get_prefix_keys` 与组配置做版本分支；本轮只记录并在启动日志打印 group 数与滑窗组，不改父链语义 |
| C-11（DWPD/多 kvcat 共盘重复计算） | 属部署拓扑与运维计量问题；WP2 只修 GC 的 `total_bytes` 来源与物理/逻辑单位，DWPD 设备解析与多桶协调留待部署方案 |
| SE-2（客户端自设 class/persist 信任边界）、C-17（网关分词） | 需要网关签名密钥/租户配额体系；本轮将 `docs/install-deploy.md` 明确“多租户必须部署网关”，不改变现有字段信任行为 |
| SE-3 完整改造（payload SHA-256、keyed-BLAKE3 MAC、TLS/kTLS） | I-7 已拒绝 https 误配；GET 头预校验/长度上限随 WP8 落地；密码学载荷校验需重新标定吞吐与密钥分发，单列后续安全轮 |
| C-9 启动对账阻塞监听、reconcile 全量并发化、EF-9 分片锁 | 本轮只修“HEAD 非 200 不删除、不收编 Tomb、S3 调用超时、snapshot/epoch gen_id”；启动后台对账需改变启动语义与运维流程，单独验证 |
| I-3（模板背压水位标定）、I-8 全量解决（去 lockless/ILM） | I-3 需真机逐作业 EMA 实测再定值；I-8 本轮通过 claim 续期/释放 + 失败不静默 + 模板去除 lockless/30 天 ILM 降低风险，lockless 原子性仍需 RustFS 1.1.0 竞争实测 |
| ST-3/ST-4（移除 crate 级 `allow(dead_code)`、RDMA 标注）、BD-2 部分（LTO/target-cpu） | 死代码清理牵连面大；仅做文档标注与 `profile.release` 的 `opt-level=3`（可回退），target-cpu 不在默认构建启用 |
| 新 RDMA/io_uring、deferred_release 异步路径 | 仍属 P3；文档明确未实现，不触碰 |

### 1.3 全局约束

- 不引入不必要的新 crate；常量时间比较可手写，XML 解析沿用 `quick-xml`。
- 每个工作包独立提交（或 1～2 个原子提交），保证可以单独 `git revert`；P0 之间按 WP1→WP7 顺序落地，WP8 必须在 WP7 之后。
- 所有新配置项同时改 Python `TierConfig`（严格未知键校验）、Rust `EngineConfig`/kvcat `Config`、`docs/config-reference.md`、`deploy` 模板与单测；保持旧配置缺省兼容（新字段全部可选/默认值）。
- 真实 RustFS host245 为 1.0.7：不调用 1.1.0 才有的 admin API（durability/etag），不依赖 lockless 桶行为；测试只用普通桶与标准 S3 操作（GET/HEAD/PUT/DeleteObjects/ListObjectsV2）。

---

## 2. 关键设计决策

### D1 错误分类与失败码契约（C-1/C-2）

- `CompletionData` 增加逐键 `failures: Vec<u8>`（`Completion` 暴露 `#[pyo3(get)] failures`），`ok` 保留为兼容字段；失败码：`0=ok, 1=not_found, 2=corrupt, 3=transient, 4=cancelled, 5=local_fault, 6=skipped`。
- 引擎 GET 分类表：

| 观测 | 失败码 | 本地 absent/冷却 | 上报 kvcat | 熔断 |
|---|---|---|---|---|
| 完整 200 响应，头部/长度/ns/key/parent/xxh3/MAC 校验失败 | corrupt | 本地 absent 600 s | 仅 `reason` 白名单：`xxh3/len/meta/parent/mac/ns/key` | 否 |
| 404 且 XML `Code=NoSuchKey` | not_found | 本地 absent 600 s | `absent:404` | 否 |
| 404 其他码（NoSuchBucket 等） | local_fault | 无 | 否 | 是（读熔断） |
| 400/401/403/408/429/3xx；含 SignatureDoesNotMatch、InvalidAccessKeyId、ExpiredToken、RequestTimeTooSkewed、AccessDenied | local_fault | 无 | 否 | 是；401/403 鉴权/时钟类立即强制打开读熔断并告警 |
| 5xx（含 503 SlowDown） | transient | 60 s 本地冷却（非 absent） | 否 | 是 |
| 503 `SlowDownRead`（lockless 读 quorum 丢失） | transient | 60 s 本地冷却 | 否 | 否（I-8：对象暂不可读） |
| Chunked / MissingContentLength / ShortBody / 连接错误 / 读超时 | transient | 60 s 本地冷却 | 否 | 是 |
| 作业截止期到达、drain/close 取消、线程中止 | cancelled | 无 | 否 | 否 |
| https、槽位越界、编码错误 | local_fault | 无 | 否 | https 在配置层已拒绝 |

- Python `_on_load_failed` **删除 `self._eng.mark_absent(bad)`**，只做 `cut_pos`/`decided` 失效与 `load_fail_total{reason}` 指标；Rust 内部 `mark_absent_key` 只负责一次性的本地 absent + 上报入队（同键同 seq 去重，report 缓冲去重）。
- 只有完整 200 响应才做 `verify_get`；长度在响应头阶段先比 `row_bytes`（随 WP8 `get_into` 在写槽位前完成），错误响应体最多读 64 KiB 以解析 XML 错误码。
- 配置层拒绝 https：Python `_ENDPOINT_RE`/`_CATALOG_RE` 改为仅 `http://`；Rust `EngineConfig::parse` 与 `KvcatClient` 构造校验 http；报错信息指向“当前仅支持明文 HTTP，合规用 kTLS”。
- 设计文档同步：`FINAL_PLAN §5.2`、`dev-plan §5.3.5` 中“全部失败键 mark_absent 并上报”改为上述契约，明确截止期截断不删除对象。

### D2 kvcat 墓碑复核（C-1/C-2）

- `POST /v1/ns/{ns}/report` 改为异步处理，按三阶段执行，不在持锁期间 `await`：
  1. 取 `namespaces` 写锁：应用 access、更新 frontier、收集候选（去重、每实例每次最多 128 个 absent + 64 个 corrupt，超出计数丢弃并告警），校验 `reason` 白名单与实例/ns 归属；
  2. 锁外复核：按 `object_key_for_kid` 并发 ≤4、超时 2 s：
     - absent：`HEAD`；404 → 确认；200 → 若元数据 `kv-ns/kv-key/kv-len/kv-xxh3` 与目录记录不符 → 确认，否则拒绝并 `report_rejected_total++`；403/5xx/超时 → 不确定，不墓碑；
     - corrupt 且 reason 为 `meta/parent/ns/key`：`HEAD` 元数据不符即确认；
     - corrupt 且 reason 为 `xxh3/mac/len`：`GET` 对象并复算 `xxh3` 或按长度比较（每实例每分钟最多 16 次，全局并发 2）；404 或 200 但校验失败 → 确认；200 且校验通过 → 拒绝；
  3. 再取 `namespaces` 写锁：仅对状态仍为 Present、`seq` 未变且复核确认的键 `tombstone`；最后单独取 `instances` 写锁记录 `applied_seq`。
- 单实例复核即可生效，不依赖多实例佐证；`report()` 同步接口保留给旧测试但改为内部调用同一复核核心（无 store 时仅测试可放行）。
- 真机负向：错误 secret 的实例读失败 → breaker 打开、kvcat tombstones 不增长；损坏注入（元数据保留、body 篡改）仍能通过 GET 复算被正确墓碑。

### D3 GC 修复与索引（C-4/EF-7/C-7）

- 目标量：`evict_target_physical = max(0, (usage - lw) * capacity - pending_tomb_physical)`；`pending_tomb_physical = Σ Tomb.len × ec_factor`；`freed_physical += len × ec_factor`。每 tick 只在 `usage > hw` 且 target>0 时淘汰；已墓碑未删除的字节自动扣除，宽限期重复 tick 不再重复淘汰。
- 容量：`capacity = min(configured_total, statvfs_total)`（两者都有时）；`usage_source=statvfs` 且无 `total_bytes` 时用 `statvfs_total`；`total_bytes` 与 statvfs 偏差 >10% 打印警告并以较小者为准；无任何可用容量时跳过淘汰并告警。测试保留 `mock_usage_override`，新增 `mock_total_override`。
- 索引与 O(1) 计数：`NsState` 增加（`serde(skip)`，加载/收编后 `rebuild_indexes()`）：
  - 计数：`present_count/present_len/tomb_count/tomb_len`；
  - `leaf_index: BTreeSet<(class_order, t_access, key)>`：在 `insert_present`（父节点 0→1 时移出叶子）、`tombstone`（移除自身，父 child_count→0 时加入叶子）、`purge`、`report access`（更新 `t_access` 时删旧插新）中增量维护；
  - `tomb_index: BTreeSet<(at_ms, key)>`：墓碑、access 延期、purge 时更新；到期删除直接按 `at_ms <= now_ms - grace_ms` 弹出，不再全表扫描。
- 淘汰循环：每 tick 一次拿目标量；每次写锁最多批量弹出 `max_evict_per_tick=2000` 个可用叶子（无候选即停止），释放锁后 `yield_now().await`；单 tick 总淘汰量不超过 `evict_target_physical`。删除阶段独立执行、每个 tick 都评估 `ew/hw` 写开关。
- DeleteObjects：`DeleteResult` 增加 `errors: Vec<(String,String)>`；用 `quick-xml` 解析 `<Deleted>` 与 `<Error>`（含 `Code`）；GC 只 purge `Deleted` 与 `Error Code=NoSuchKey` 的键，其余保留墓碑下 tick 重试；`delete_objects_total` 只计真正删除数，`delete_errors_total` 计逐键失败。
- reconcile：`HEAD !=200` 只把 404 视为不能收编，5xx/403/超时跳过并继续；已有 `Tomb` 状态的键**不收编**（仅 Present 或不存在时 adopt）；所有 kvcat S3 调用套 `timeout(s3_timeout_ms=10000)`（GC 删除 30 s），`HttpClient` 新建连接设置 `SO_KEEPALIVE=60s`。
- SE-4：`parse_object_key` 在切片前检查 `hex_hash.len()>=4`（`get(0..2)/get(2..4)`），不满足返回 `Err`；kvcat 对外部数据解析统一返回错误并计日志。
- 测试用 `gc_tick_at(state, now_ms)` 做 0/5s/…/60s 连续 tick 回归并加随机不变量检查：`leaf_index`/`tomb_index` 与 `objs/child_count` 一致。
- 设计文档：`dev-plan`/`FINAL_PLAN` 的 GC 语义改为“物理字节、扣除待删、单轮目标、批量弹出”，删除“宽限期内重复淘汰”描述。

### D4 epoch 持久化与栅栏（C-3/C-13/C-15/C-16）

- kvcat 增加 `GET /v1/epoch` 返回 `{epoch, gen_id}`；`epoch` 与 `gen_id` 持久化于 `cfg.kvcat_meta_bucket/_epoch.json`：
  - 启动先读取（无则 `epoch=0` 并写入新随机 `gen_id`），载入完成后再绑定监听；
  - `bump_epoch` 改为 async：先写 `_epoch.json`（新 epoch+1，保留 gen_id）成功后再切换原子量并返回；写入失败返回 503，不推进；
  - 所有 `Snapshot`/`Delta`/`HeartbeatResponse` 增加 `gen_id`（serde default）；`delta` 检测到 `gen_id` 不同直接返回 410；引擎发现 gen 变化强制重拉快照并告警。
- 引擎 fenced 模式（`namespace.weights_epoch` 以 `fenced` 开头）：
  - 构造即 `fenced=true`；`initial_init` 先请求 `/v1/epoch`，失败则直接返回错误进入退避，**禁走 S3 回退**；成功后 `recompute_for_epoch(epoch)`、重置 Presence、拉快照、注册，注册成功才 `ready=true`，并清除 `fenced`（新进程未服务过旧权重；在 VM 上核对 vLLM 创建调度器时权重已加载）；
  - 心跳：`r.epoch > local_epoch` 时，仅当 `ctrl.fenced == true` 才采纳（替换 NL 命名空间、清空 Presence/frontier/absent、重新注册、拉快照、`local_epoch=r.epoch`、`fenced=false`）；若未栅栏则置 `fenced=true`（只 MISS/停写）并打印告警，等待 drain；`r.epoch < local_epoch` 或 gen 不一致则置 `fenced=true` 并告警；
  - 切换时用新的 `Presence::new()` 替换；跨切换的 PUT 发布使用作业开始时的 `ns_id`，若 `ns_id` 已变化则丢弃该批 publish（C-16）；
  - 新增 `stats`：`epoch`, `gen_id`，未栅栏即收到更高 epoch 时 `epoch_lag=1` 并告警日志；
  - 不自动 retire 旧 ns；文档明确 reset 无权重变化时保持 fenced 直到下一次 bump（显式限制）。
- C-15：Python `Namespace` 计算 `ns_id` 时从 fields 剔除 `none_hash_fp`；Rust `ns_id_from_fields` 与 `recompute_for_epoch` 同样排除 `none_hash_fp`，新增“有无 none_hash_fp 时 recompute 结果相同”单测。
- C-13：`verify_nonehash` 在首次请求拿到 fp 后触发重新 register（ControlState `nh_registered`，由 report/heartbeat loop 调用 `register_descriptor`）；kvcat `diff_fields` 对两边都非空的 `none_hash_fp` 做比较，不一致返回 409；引擎收到 409 置 `miss_only` 并告警。

### D5 鉴权（SE-1）

- kvcat：默认 `listen = "127.0.0.1:7070"`；`auth_token`/`auth_token_file` 与 `admin_token`/`admin_token_file`（文件必须 0600）；新增 `insecure: bool=false`；`validate()` 中若 `listen` 非 loopback 且无 token 且 `!insecure` 直接报错退出；admin 路由使用 admin token（未配置则回退 auth token）；`/v1/healthz` 保持匿名，`/metrics` 需 auth；token 比较改常量时间（手写逐字节 xor 不短路）。
- 引擎：`TierConfig` 与 `EngineConfig` 增加 `catalog_token_file`（可选；文件 0600 校验）；`KvcatClient::new(base, token: Option<String>)`，每个请求带 `Authorization: Bearer <token>`；未配置时仍可连接 insecure kvcat（兼容测试），但文档和模板默认配置 token 文件。
- 部署模板：`deploy/kvcat/kvcat.toml` 改用 token 文件路径、显式内网监听；`deploy/iam` 增加 `s3:ListBucket`（探针用，见 D7）；文档与 runbook 说明生成 token 文件。
- SE-5：`bucket-init.sh` 去掉 `admin/admin-secret` 默认值，缺少 `RUSTFS_ADMIN_AK/SK` 直接退出；`docs/install-deploy.md` 内网 IP/主机名改占位符；`Credentials`/`CredFile` 手写 `Debug` 隐藏 secret；README 删除凭据文档指向。

### D6 锁顺序与 kvcat 状态（C-5/ST-2）

- 统一锁顺序：**先 `namespaces`，后 `instances`，且绝不跨 `await` 持锁**；`report` 按 D2 三阶段在阶段间释放；`heartbeat` 先读 `ns_flags` 后释放 namespaces，再取 instances 更新份额并计算返回，不再嵌套；所有 handler 的同步临界区保持短小，长操作（快照重建、批量 GC、HEAD/GET 复核）在锁外或 `spawn_blocking`。
- ST-2：
  - `claims` 增加释放接口 `POST /v1/ns/{ns}/claim/release`（owner 匹配才删），`publish` 成功后删除对应 claim；引擎 PUT 失败调用 release；claim 增加同 owner 续期；GC tick 清扫 `exp_ms < now-60s` 的条目；`claims` 标记 `#[serde(skip)]` 不持久化；
  - `child_count` 计数到 0 即 `remove`，`purge` 清理；加载旧状态时重算并删除 0 值；
  - `instances` 在 heartbeat/gc 中清理 `now-last_heartbeat > 300s` 的条目；新增 `GET /v1/admin/instances`（含 id/ns/epoch/last_heartbeat/flags）配合 I-5；
  - `frontier`：只保存最近 2 个 req（判断 `>=2` 即可），不持久化（`#[serde(skip)]`）；TTL 清理移到 GC tick；`report()` 不再全表 retain；
  - `snapshot_build_seconds` 改为固定环形桶/计数器；GC 统计改用 D3 计数。
  - `ensure_ns` 先读锁 `contains_key`，不存在再写锁插入（快路径）。

### D7 熔断器与探针（C-6/EF-10）

- 读写分离：`EngineInner` 拆为 `read_breaker` 与 `write_breaker`（`Mutex<Breaker>`）；`read_ready` 仅看读熔断，`write_ready` 要求都闭合；GET 错误记读熔断，PUT 错误/成功记写熔断；`stats` 返回读状态并附写状态。
- 探针：`list` bucket（`prefix="kv/"`、`max_keys=1`、HTTP 200 算成功；超时/连接/5xx/403 失败）替代 `HEAD _ns/<ns>.json`；失败仅对处于 HalfOpen 的熔断重新 Open；成功关闭两个 HalfOpen 熔断；IAM 模板增加 `s3:ListBucket`；真机 host245 的 admin 凭据可 List，验证通过；文档注明实例策略必须含 ListBucket。
- 数据面：`is_read_ready` 保持 Closed 才放行；`allow_probe` 只允许一个在途探针，探针结果无论成功失败都清除占用。
- 样本与判定：`record` 只做 O(1) 入队、错误计数与裁剪；`evaluate(now)` 由 `timer_loop` 每 100 ms 与 `record` 节流（≥100 ms）调用；p99 在 `n>=100` 时才参与判定，用 `select_nth_unstable_by` 计算；错误率仍要求 `n>=20`；仅错误率或 p99 越限时 Open。截止期/取消不调用 `record_error`；PUT 每次尝试单独计时，成功调用 `record_success`。
- 半开恢复测试必须覆盖：注入超时打开 → 探针 503 保持 Open → 探针 200 恢复 Closed；`run_get_job` 在熔断打开后不再发起新键（每对象前检查 `is_read_ready`）。
- `Engine` 新增轻量 `ready_status()`（原子码：0 ready/1 not_ready/2 breaker/3 fenced/4 miss_only/5 draining）；Python `_ready_denial_label` 改用它，不再调用 `stats()` 取四把锁。

### D8 drain/close 生命周期（SA-1/SA-2）

- `EngineInner` 增加 `draining`、`closing` 原子标志；`QueueState` 增加 `active_read_jobs`、`active_put_jobs`。
- `drain(cancel_queued)`：置 `draining=true`；取消排队作业并按失败码 `cancelled` 推送完成（PUT 同时清 `pending_writes`）；等待 `active_jobs==0`，**不设 21 s 硬超时**；每个作业自身受截止期约束，最长 ≤ `max(get deadline, put_timeout + claim/pub timeout)`；超过 60 s 仅打印告警继续等（不返回）。`await_releases` 保持为真实等待（当前无异步释放，返回即可）。
- `close()`：置 `closing=true` 与 `draining=true`，取消排队、等待 `active_jobs==0`（同样不放弃），再 `slot_region.write().unwrap().take()` 清空，`shutdown_timeout(2s)`，`rt_handle.take()`；之后任何 pymethod 直接返回空/错误，不触碰已关闭 runtime。
- Job 生命周期 RAII：dispatcher 为每个 spawn 的任务包 `AssertUnwindSafe(...).catch_unwind()`；`ActiveJobGuard` 在 Drop 中保证只推送一次完成（正常结果或失败完成）并递减 `active_jobs/active_*_jobs`；锁获取统一用 `unwrap_or_else(PoisonError::into_inner)` 或 `parking_lot`（优先后者替换 engine 内部锁以消除毒化）。
- `run_get_job`/`fetch_one` 在每个对象开始前检查 `draining/closing/deadline/breaker`；`run_put_job` 在每个键 `read_slot` 前检查 `draining/deadline`；PUT 整体 `job_deadline` 约束 `put_sem.acquire` 与每次尝试（`min(now+put_timeout, job_deadline)`），503 重试次数 ≤2 且指数退避 100/300 ms；`put_sem` 使用 `timeout_at(job_deadline)`。
- 槽位生命周期：`SlotRegion` 去掉 `Copy`，`slot_region: RwLock<Option<Arc<SlotRegion>>>`，作业持有 `Arc` 直到完成；`close` 在 active==0 后才清空；`Engine.start(region_addr, rows, total_len)` 增加 `total_len` 校验 `total_len >= rows*row_bytes` 且 `rows>0`；Python `start_background_init` 保存 `self._kv_view`/`self._kv_addr`，`shutdown()` 先 `drain_jobs()` 再 `self._eng.close()`，最后释放 `self._kv_view=None`（保持到 close 返回，异常时 vLLM 走 BufferError 分支保留映射）。
- C-12：`submit_put` 累加 `inflight_write_bytes += n*row_bytes`，`ActiveJobGuard`/取消时扣减；dispatcher 活跃 PUT 作业上限 `2*max_inflight_puts`，其余留队列。

### D9 零拷贝 GET/PUT（ZC-1～5）

- HTTP 层：把 `http1.rs:211-297` 的 `read_response` 拆为 `read_head(stream) -> (status, headers, body_prefix)` 与 `read_body_into(stream, dst, expected, prefix, on_chunk)`；错误响应体最多读 64 KiB 供 XML 分类；保留原 `request` 给控制面与 kvcat。
- `S3Store::get_into(bucket, key, expected_len, pre_check, dst: &mut [u8]) -> Result<GetOutcome, StoreError>`：
  1. 读头后先校验：`status==200`、非 chunked、`content-length==row_bytes`、`kv-ns/kv-key/kv-parent` 与期望一致、`kv-xxh3` 为 16 hex、若启用 MAC 用头部声明的 xxh3 预校验 MAC（与现有 `kv_mac_hex` 输入等价）；任一项失败在触碰槽位前返回分类错误并关闭连接；
  2. 把 `body_prefix` 拷入 `dst[0..k]`，循环 `stream.read(&mut dst[off..off+min(1MiB, remaining)])`，每段立即 `xxhash_rust::xxh3::Xxh3::update(&dst[off..off+n])`；
  3. 恰好读满后比对 digest 与头部 `kv-xxh3`；只有完整校验成功才把连接放回池；失败/取消直接 drop 连接；
  4. 截止期/`draining` 由 future 取消终止，future 释放后不再写槽位（满足 vLLM 失败槽位立即回收语义，无需 deferred_release）。
- `fetch_one` 改用 `get_into`，槽位通过 `SlotRegion::slot_mut(slot) -> Result<&mut [u8]>` 写入；先做槽位边界/截止期检查，再取预算（EF-4）后取 `get_sem`；成功后才 `record_success`/`on_get_bytes`/`queue_access`。
- PUT（ZC-5）：先拿 `put_sem`（受截止期约束）→ `slot_slice(slot)` 借用，直接在切片上算 xxh3 并交给 `s3.put`；删除 `read_slot` 的整行 `to_vec` 及拷贝先于许可的顺序（`read_slot` 仅保留给测试或删除）。
- ZC-2 随之消失；控制面 `Vec` 响应仍改为按 `Content-Length` `with_capacity`（小改）。
- 构建：`profile.release` 改 `opt-level=3`；文档记录可选 `RUSTFLAGS=-C target-cpu=x86-64-v3`（不在默认构建强加）。
- 提交独立：WP8 单独 commit，若真机出现数据校验或吞吐回退可直接 revert 回旧缓冲路径。

### D10 调度与预算（EF-1～6）

- EF-1：`Presence` 查询改 `&self` 读锁（`is_absent/maybe_present/maybe_present_for_write/absent_count`），过期清理移到 `timer_loop` 每 1 s `prune_expired(now)`；absent 容量上限 20000（超出按 `at_ms` 最旧淘汰，用 VecDeque 索引）；`contiguous_present` 单次读锁循环、只处理 `keys[start..]`，Python 传 `keys[idx:]` + start=0，Rust 侧 `py.allow_threads` 释放 GIL；`stats` 导出 `absent_keys/adds/removes/own_writes/frontier_counts/pending_publishes` 长度。C-1 修复后 absent 自然大幅减少。
- EF-2：dispatcher 活跃作业上限：`max_active_reads = max(1, max_inflight_reads/K_WAY)`（默认 32/8=4），`max_active_puts = 2*max_inflight_puts`（默认 6）；只有 `queued_reads` 为空且 `active_reads==0` 才启动 PUT（读严格优先）；SRPT 在排队作业上继续生效；`GetJob` 增加 `unfinished_bytes: AtomicU64`/QueueState 全局 `unfinished_read_bytes`，submit 时累加、每对象结束（含失败）扣减，Python 准入 `q` 改为 `inflight_read_bytes + queued_read_bytes`（新增 FFI `unfinished_read_bytes()`）。
- EF-3：`run_get_job` 取消 `K_WAY` 批次屏障，改为 `stream::iter(0..n).map(fetch_one).buffer_unordered(min(n, max_inflight_reads))`；每对象独立预算/许可，完成一个补一个；deadline/draining 后的对象在 `fetch_one` 入口直接失败不发起 IO。
- EF-4：`Q_max = min( max(b_share, K_WAY*row_bytes), max_inflight_reads*row_bytes )`，空窗口 EMA=0 仍用 grant；只有本实例确实受限（`inflight_read_bytes + row > q_max` 或有预算等待者）时 `sample_tick` 才用 EMA 收紧，否则按 grant；`sample_tick`/`on_heartbeat_ok` 后调用 `notify_budget.notify_waiters()`；`fetch_one` 先申请字节预算（成功即由 `ReadGuard` 持有，失败/取消释放），再取 `get_sem` 许可（以 `timeout_at(deadline)`），消除“占许可等预算”。
- EF-5：引擎在 `Budget` 统计最近 1 s 的读需求（新发起的对象字节 + 排队未完成字节的速率，下限 `row_bytes/2 per s`，上限 link），心跳上报真实需求；kvcat `weighted_max_min` 改为带需求上限的工作守恒分配：需求为上限，未用完的链路带宽按剩余需求再分配，空闲实例最低 1 MiB/s 保底；`b_share` 使用 `min(max(ema, floor), grant)` 且 `floor = row_bytes/1s`（防止轻载 EMA 导致准入拒绝）；Python `st.admitted=False` 的缓存加 1 s TTL（`admit_until`），到期重新评估，避免长期拒绝。
- EF-6：写令牌桶容量 = `max(rate * write_burst_s(默认5.0), frontier_window 行字节)`, 上限 2 GiB；允许一次整作业预留并承受最多 `0.5*capacity` 的短时欠账（平均速率不变）；Python `WritePolicy.plan` 改为两阶段：先按 L2/L3/L4 选出候选键并确认父链（父在 `reserved` 或 present），再一次性 `try_take_write_bytes(总字节)`，不足则整作业 L5 drop（**不设置 `store_frontier_ok=False`**）；L0 只检查 `write_ready` 的开关状态（不在令牌 <1 行时拒绝）；L3 真正缺父时仍关闭该请求写链（语义正确）。文档同步 `dev-plan §5.2.12`、`FINAL_PLAN §6.2` 的 L5 与 burst 规则。

### D11 kvcat 快照/发布/引擎状态（EF-8/I-9/C-8/EF-12/ST-1）

- 快照锁外构建：`snapshot()` 在 `namespaces` 读锁内复制 Present 键（或直接克隆当前键列表）和 `seq` 后释放锁；用每 ns 构建互斥（`Mutex<HashSet<String>>` 构建中集合）合并并发请求，在 `spawn_blocking` 中排序、`Fuse16::build`、base64；完成后写锁内按 seq 缓存最近快照，若 seq 已变则返回已构建结果并标记下次重建。`/snapshot` handler 保持 async；`persist_snapshot` 复用缓存。
- 引擎快照：新增 `catalog_snapshot_timeout_ms`（默认 5000）用于 snapshot 请求与 S3 回退；`catalog_meta_bucket`（默认 `kvcat-meta`）替代硬编码桶名（I-9），key 仍为 `kvcat-meta/{ns}/snap-latest`；410 重拉失败时设置 `catalog_down_start`、打印错误并指数退避（1→30 s），不静默；`initial_init` 使用同一超时与配置。
- delta 日志：`publish` 一个批次只追加**一条** delta（adds 为该批全部对象）；日志保留 `max(50000 条, 600 s)`（配置 `delta_log_max_entries`/`delta_log_ttl_s`），append 时裁剪；`delta` 返回 `gen_id`；too far behind 仍 410。
- C-8：`pending_publishes` 改为 `VecDeque<PendingPublish{ns, owner, ObjMeta}>`，按条数 2000/字节 4 MiB 上限，超限丢弃最旧并计数 `publish_dropped_total`（由 reconcile 收编）；`report_loop` 按 ≤500 条/≤256 KiB 分块发送，指数退避 1→30 s，413 时对半拆分重试；report 请求失败时回填 absent/corrupt（access 可丢弃）并按同样分块上限。
- EF-12：`CompletionData` 携带 `publishes: Vec<ObjMeta>` 与 `ns_id`；`run_put_job` 不再 `await publish`，先完成并推送 Completion，dispatcher 在 `push_completion` 之后把发布项入队并通知 report loop（`notify_dispatcher` 或专门 `Notify`）；作业耗时只计 claim + PUT，kvcat publish 不再计入 vLLM 背压；drain 不等待已完成的 publish 队列。
- ST-1：`Presence` 增加周期性快照刷新（`timer_loop` 记录上次刷新，每分钟检查，达到 `catalog_snapshot_refresh_s=600` 且 `adds+removes > 10000` 时触发一次 fetch+apply，失败下次重试）；`frontier_counts` 改为 `HashMap<String,(u32,u64 last_ms)>`，`timer_loop` 清理超过 6 h 条目；`adds/removes` 条目仍以 `HashMap<String,u64>` 保存，后续性能轮再改二进制键。

### D12 vLLM 兼容与配置

- I-1：`if not compat.HAS_BG_INIT_HOOK or not getattr(offloading_spec, "async_init", False): self.start_background_init()`；`start` 幂等已存在。
- I-2：`compat.job_result` 在 `JobResult` 有 `finished_at` 字段时将 UNIX 秒转为 `time.monotonic() - (time.time() - finished_at)`（或直接传 `None` 若 vLLM main 接受 Optional；优先转换），单测用固定 `time.time/monotonic` mock。
- I-4：`tp_size` 取 `spec.config.parallel.tp_size`（回退旧 getattr）；`mla_single_copy` 取 `spec.replicated_layout`；`tokens_per_chunk` 取唯一 group 的 `tokens_per_block × spec.blocks_per_chunk`，多组不一致则构造报错；背压只从 detector 实际属性读取并做版本兼容；文档改 `docs/model-adaptation.md:75`。
- I-5：`instance_id` 优先 `TierConfig` 新增顶层 `instance_id` 字段，其次 `spec.config.engine_id`，最后 `inst-{hostname}-{pid}-{uuid4().hex[:8]}`；在 `layout` 日志与启动日志打印；kvcat 新增实例列表接口。
- I-6：`connector.py` 导入路径改为 `vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector`；`likely_cold_hit` 用 `blocks_per_chunk` 取首个 chunk 的最后一个 block hash 并拼 4 字节 group（首个非滑窗组），无法构造时返回 False；mock 路径与单测同步。
- I-11：`warmup.py` 请求 `priority: 10`，`max_offload_tokens: 0` 移入 `kv_transfer_params`；文档注明调度策略需 `priority`。
- EF-13：`Engine.start` 使用 `Builder::on_thread_start` 在每个 kvs3-io worker 启动时绑 `cpu_list`（核数足够时按线程轮转单核，否则共享掩码），不修改调用线程；失败打印一次日志；`numa.rs` 暴露 `bind_current_thread` 返回错误给日志。
- EF-14：`EngineConfig.io.connections` 传入 `S3Store::with_pool(..., max_idle)`（默认 `max(connections, max_inflight_reads+max_inflight_puts+8)`）；池化连接失败只用新连接重试一次，不清空该 host 全部健康连接；可选 `SO_KEEPALIVE`。
- 配置 schema 汇总新增键：`catalog_token_file`、`catalog_meta_bucket`、`catalog_snapshot_refresh_s`、`catalog_snapshot_timeout_ms`、`write_burst_s`（`write_policy`）、`instance_id`；Rust/kvcat 对应：`auth_token_file/admin_token_file/insecure`、`delta_log_max_entries/delta_log_ttl_s`、`s3_timeout_ms`、`ec_factor`、`max_evict_per_tick`、`mock_total_override`、`total_bytes` 语义；全部补 Python `_TOP_KEYS`/`_WRITE_KEYS`/`_IO_KEYS` 等白名单与校验。

---

## 3. 分阶段工作包

> 顺序即实施顺序；每个包内先改代码与单测、跑本包测试，再进入下一包。除特别说明外，行号基于 `5018d01`。

### WP0 基线与环境准备（0.25 天）

- 确认 `git status` 仅 `?? dev-docs/review/`；新建工作分支 `fix/review-p0-p1`（最终快进 main）。
- 记录基线命令：`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --workspace`、`PYTHONPATH=tests/mock_vllm pytest tests/unit --cov=kvs3 --cov-branch --cov-report=term`。
- 备份本地 `python/kvs3/_native.abi3.so` 到 `/tmp/opencode/kvs3-baseline/`（供对比），记录当前 Rust/Python 测试数。
- 依赖：无。风险：低。

### WP1 读失败分类与上报契约（P0-1；2 天）

- 问题：C-1、C-2、I-7；消除 Python 的二次 `mark_absent`。
- 涉及文件：
  - `crates/kvs3-engine/src/get.rs:28-162,165-195`（分类、失败码、deadline 区分）
  - `crates/kvs3-engine/src/lib.rs:50-68,232-244,870-897,1218-1234`（`CompletionData.failures`、去重上报、移除 Python mark_absent 路径）
  - `crates/kvs3-engine/src/metrics.rs`（`load_failures_total{class}`）
  - `crates/kvs3-common/src/s3/mod.rs`、`http1.rs:211-297`（`StoreError` 增加 `HttpStatus{status, code}`/保留分类；错误体解析 `Code`）
  - `python/kvs3/vllm_tier.py:266-328`（删除 `_eng.mark_absent`，读取 `c.failures` 更新 cut_pos/decided/指标）
  - `python/kvs3/config.py:12-13,348-350`、`python/kvs3/tools/configure.py`（拒绝 https）
  - `crates/kvs3-engine/src/config.rs:94-133`（拒绝 https 端点）
  - `tests/unit/test_vllm_tier.py`、`tests/contract/*`、`tests/engine/test_engine.py`、`tests/mock_vllm/**`（按新失败码与错误契约更新）
  - `crates/kvs3-engine/src/kvcat_client.rs`（错误上报 reason 保留）
- 设计：D1；`fetch_one` 内返回 `(bool, FailCode)`；`run_get_job` 填 `failures`；deadline 触发用 `now >= job.deadline` 判断为 `Cancelled`，不记读熔断；401/403 鉴权/时钟类强制打开读熔断（调用 `Breaker::open(now)` 或 `force_open`，`state` 由熔断器统一）。
- 依赖：无（与 WP6 的 `record_error` 接口通过 `classify` 返回“是否记熔断”解耦；WP6 可后续替换为读写熔断）。
- 风险：分类遗漏导致部分真实错误不记熔断；缓解：分类函数穷举单测（每个 StoreError/状态码/verify reason 分支），以及 mocks3 故障注入覆盖 503/403/断连/延迟。
- 回滚：`git revert` 本包提交；Python 与 Rust 需同时回退（失败码字段为新增，旧 Python 忽略即可向前兼容）。

### WP2 GC 正确性、索引与墓碑复核（P0-2；3 天）

- 问题：C-4、EF-7、C-7、C-9（HEAD/复活/超时）、EF-9（计数/索引）、SE-4；以及 D2 的 kvcat 墓碑复核（与 WP1 契约配套）。
- 涉及文件：
  - `crates/kvs3-kvcat/src/state.rs:63-288,488-553,623-671`（NsState 计数/索引、async report/复核、publish/claim 钩子、`ensure_ns` 快路径）
  - `crates/kvs3-kvcat/src/gc.rs:27-216`（目标量、物理字节、批量弹出、tomb_index、实时 `now`、DeleteResult 逐键）
  - `crates/kvs3-kvcat/src/api.rs:21-56,131-141`（report handler 异步；`report` 签名变更）
  - `crates/kvs3-kvcat/src/reconcile.rs:63-190,210-239`（HEAD 语义、不 adopt Tomb、跳过错误）
  - `crates/kvs3-kvcat/src/config.rs:42-139`（`total_bytes` 校验、`ec_factor/max_evict_per_tick/s3_timeout_ms/mock_total_override`）
  - `crates/kvs3-common/src/s3/mod.rs`、`http1.rs:502-544`（`DeleteResult.errors`、quick-xml 解析 Deleted/Error、`HttpClient` SO_KEEPALIVE）
  - `crates/kvs3-common/src/key.rs:102-116`（负数/短 hash 切片保护）
  - `crates/kvs3-mocks3/src/api.rs:435-481`（DeleteObjects 注入逐键 Error 用于测试）
  - `tests/unit` 无需大改，Rust 单测 + mocks3 测试更新
- 设计：D2、D3；`gc_tick_at(state, now_ms)` 与 `gc_tick(state)`（后者取 `real_now_ms()`）。
- 依赖：WP1（report reason 白名单与失败码）；若并行，接口先冻结。
- 风险：索引维护漏项导致不淘汰或淘汰已删对象；用 `rebuild_indexes` 随机不变量测试 + 连续 12 tick 复现原 C-4 算例，断言累计墓碑 ≤ 目标量/物理单价；复核 HEAD/GET 增加延迟，需限速与超时。
- 回滚：GC 与 report 复核拆成两个提交，可分别回退；若复核导致生产故障可临时配置 `tombstone_verify=false`（默认 true，仅测试/应急，文档标注）。

### WP3 Epoch 持久化、栅栏与命名空间（P0-3；2 天）

- 问题：C-3、C-13、C-15、C-16、C-9 的 gen_id 子项。
- 涉及文件：
  - `crates/kvs3-kvcat/src/state.rs:445-481,724-838`（`load_epoch/persist_epoch`、gen_id、bump async、register none_hash 比较）
  - `crates/kvs3-kvcat/src/main.rs:95-100,180-187`（载入 epoch 后再 bind）
  - `crates/kvs3-kvcat/src/api.rs`（`GET /v1/epoch`；bump handler 返回 503 on persist fail）
  - `crates/kvs3-kvcat/src/snapshot.rs:19-27,76-89,126-139`（epoch 文件持久化辅助、旧状态加载兼容）
  - `crates/kvs3-common/src/proto.rs`（Snapshot/Delta/HeartbeatResponse/RegisterResponse 新增 gen_id/epoch 字段）
  - `crates/kvs3-common/src/ns.rs:95-125`、`crates/kvs3-engine/src/config.rs:150-178`（ns_id 排除 none_hash_fp、epoch 重算）
  - `crates/kvs3-engine/src/lib.rs:366-501,605-669,946-970,1236-1251`（fenced 启动、epoch 采纳、Presence reset、verify_nonehash 重注册）
  - `crates/kvs3-engine/src/presence.rs`（`reset`）
  - `python/kvs3/namespace.py:51-92`、`python/kvs3/vllm_tier.py:114,174-177,333-340`、`python/kvs3/config.py:377-380`
  - `crates/kvs3-kvcat/src/reconcile.rs:210-240`（发现旧 ns 时按代际/epoch 过滤，避免复活旧权重 ns）
- 设计：D4；关键单测：重启 kvcat 后 epoch 不归零；fenced 实例仅 drain 后采纳；未 drain 实例拒绝采纳并停写；同 epoch 下调用/未调用 verify_nonehash 的实例 ns_id 相同；跨 epoch PUT 不发布到新 ns。
- 依赖：WP2（kvcat snapshot/report 重构后接口稳定）、WP4（register 鉴权不改变语义）。
- 风险：fenced 启动依赖完整权重加载时序；在 VM 上用真实 vLLM 启动验证 `current_ns_id`；若时序不成立，改为首次 `on_new_request` 或显式 `weights_ready` 后才解除 fenced（预留 Python 钩子，不改变协议）。
- 回滚：namespace 排除 none_hash_fp 会改变 fenced ns_id 算法，回滚后旧实例需同版本重启；部署回滚需同时回退 wheel 与 kvcat；文档提供迁移说明（本轮真实环境为 static 模式，风险仅测试分支）。

### WP4 鉴权、令牌与安全基线（P0-4；1.5 天）

- 问题：SE-1、SE-5；I-7 的配置部分。
- 涉及文件：
  - `crates/kvs3-kvcat/src/config.rs:3-5,42-139`（默认 listen、auth_token_file/admin_token_file/insecure、0600 校验）
  - `crates/kvs3-kvcat/src/api.rs:21-56,176-215`（数据/管理路由分离、常量时间比较、healthz/metrics）
  - `crates/kvs3-kvcat/src/main.rs`（token 读取、启动失败退出）
  - `crates/kvs3-engine/src/kvcat_client.rs:15-50`（Bearer header）
  - `crates/kvs3-engine/src/config.rs:60-133`、`lib.rs:329-335,466-501`（`catalog_token_file`）
  - `python/kvs3/config.py:16-21,301-345`（`catalog_token_file` 校验 0600）
  - `crates/kvs3-common/src/s3/sigv4.rs:8-13`、`crates/kvs3-engine/src/lib.rs:337-364`（Debug 脱敏）
  - `deploy/kvcat/kvcat.toml`、`deploy/kvcat/kvcat.service`、`deploy/iam/instance-policy.json`、`deploy/rustfs/bucket-init.sh:1-16`、`docs/install-deploy.md`、`docs/config-reference.md:255`
- 设计：D5；Rust api 测试覆盖：无 token 401、错误 token 401、数据 token 访问 admin 401（配置独立 admin token 时）、文件权限非 0600 启动拒绝、insecure 才允许无 token 非 loopback；KvcatClient 单测断言 Authorization 头。
- 依赖：无。风险：真实环境若未同步 token 文件则引擎不工作；部署步骤先写 token 文件再启 kvcat/vLLM，并保留旧配置备份。
- 回滚：回退代码并把 kvcat 配置恢复旧模板（无 token）；旧 kvcat 二进制与配置一起恢复。

### WP5 锁顺序与 kvcat 状态生命周期（P0-5；1.5 天）

- 问题：C-5、ST-2、EF-9 的状态清理；与 WP2 的 report 三阶段重构合并验证。
- 涉及文件：
  - `crates/kvs3-kvcat/src/state.rs:88-288,555-621,623-671,724-808,810-845`（claims 释放/续期/清扫/不持久化、child_count 清理、instances 清理、frontier 精简、ensure_ns 读快路径、snapshot_build_seconds 环形桶）
  - `crates/kvs3-kvcat/src/api.rs`（`/v1/ns/{ns}/claim/release`、`/v1/admin/instances`）
  - `crates/kvs3-kvcat/src/gc.rs`（每 tick 清扫过期 claim/instances）
  - `crates/kvs3-engine/src/kvcat_client.rs`（release/instances 客户端方法）
  - `crates/kvs3-engine/src/put.rs`（PUT 失败 release，WP7 接入）
  - `crates/kvs3-engine/src/lib.rs:688-746`（report 失败回填，WP11 完成分块）
- 设计：D6；增加 Rust 多线程压力测试：8 线程各 5000 次 heartbeat+report+claim+publish+snapshot，2 s 内完成无死锁；单测校验 claims 在 publish 后移除、过期 GC 后移除、instances 超时移除、frontier reqs ≤2 且不序列化。
- 依赖：WP2（report/复核结构）、WP1。风险：改动 `NsState` 序列化（skip 字段默认空）导致旧持久化反序列化需兼容；用 `#[serde(default)]` 并加载后 `rebuild_indexes`。
- 回滚：state 字段均为运行时派生，回滚二进制可加载新格式（未知字段被 serde 忽略需加 `#[serde(deny_unknown_fields)]` 检查——当前无 deny，安全）。

### WP6 熔断器、探针与读写分离（P0-6；1.5 天）

- 问题：C-6、EF-10；`_ready_denial_label` 轻量化。
- 涉及文件：
  - `crates/kvs3-engine/src/breaker.rs:1-120`（读写 Breaker 共用类型、O(1) record、每 100ms evaluate、p99 样本阈值 100、select_nth、force_open）
  - `crates/kvs3-engine/src/lib.rs:118-145,246-274,764-802,1359-1366`（read/write breaker、probe list、timer 100ms、ready_status、stats）
  - `crates/kvs3-engine/src/get.rs:94-133`（按分类记读熔断、取消不记）
  - `crates/kvs3-engine/src/put.rs:143-165`（写熔断，WP7 完善单次计时与成功记录）
  - `python/kvs3/vllm_tier.py:186-192`、`python/kvs3/policies.py:144-148`（ready_status 标签）
  - `deploy/iam/instance-policy.json`（`s3:ListBucket`）
  - `crates/kvs3-mocks3`（测试 list/503 注入）
- 设计：D7；探针实现调用 `s3.list(bucket, Some("kv/"), Some(1), None)`；`record_probe` 只影响处于 HalfOpen 的熔断；`timer_loop` 改为 100 ms tick，内部每 1 s 做 sample_tick/probe、每 100 ms evaluate。
- 依赖：WP1 分类；WP7 的 PUT 计时可共用接口。
- 风险：探针权限（ListBucket）在真实 RustFS 1.0.7 上需要验证（host245 凭据为管理员，预期 200）；若真实环境凭据无 ListBucket，文档明确 IAM 要求并提供 `probe_mode=head_ns` 兼容开关？本轮直接要求 ListBucket，配置校验不阻断启动，探针 403 时日志明确提示。
- 回滚：单提交 revert；探针失败只影响恢复时间，不影响数据。

### WP7 drain/close、作业生命周期与 PUT 状态（P0-7；2.5 天）

- 问题：SA-1、SA-2、SA-3、C-12、C-10；为 WP8 零拷贝提供安全前提。
- 涉及文件：
  - `crates/kvs3-engine/src/lib.rs:50-68,760-866,1104-1216,1281-1382`（draining/closing、ActiveJobGuard、catch_unwind、drain/close 等待、active 计数、submit_put 记账、start 长度校验）
  - `crates/kvs3-engine/src/get.rs:28-51,165-195`（draining/deadline 检查、RAII 未完成字节）
  - `crates/kvs3-engine/src/put.rs:18-202`（job deadline、put_sem timeout、503 退避、状态映射、claim 续期/释放、inflight_write_bytes）
  - `crates/kvs3-engine/src/slots.rs:24-93`（SlotRegion 去 Copy、Arc 使用、边界与写入接口；`slot_mut` 在 WP8 使用）
  - `python/kvs3/vllm_tier.py:155-169,333-340,351-356`（drain 等待、shutdown 顺序、持有 memoryview）
  - `crates/kvs3-engine/src/config.rs`（put_timeout 等校验）
  - `tests/engine/test_engine.py`（drain/close 用例，WP12 加真实生命周期）
- 设计：D8 + D9 的槽位安全前置；C-10：PUT 4xx 记录 `put_status_total{status}` 并按分类计入写熔断（401/403/400 立即 force_open 写熔断并告警），503 指数退避（100/300 ms，最多 2 次重试，受 `job_deadline` 约束）；`exists` → ok=true；`busy/tombstoned` → ok=false（failures=`skipped`），不是成功；claim 在每键 PUT 前若距上次 claim 超过 `CLAIM_TTL_S/2` 则同 owner 重 claim 刷新；失败键调用 release。I-8 风险显著降低；模板仍按 WP12 去除 lockless/ILM。
- 依赖：WP6（熔断接口）、WP5（claim release API）；WP8 必须在合并后开始。
- 风险：drain 无上限等待可能被异常 PUT 卡住；通过 job 全链路 deadline（put_sem 等待、每键 HTTP、重试）保证最长约 20 s；若仍有 bug，日志中输出 active_jobs 与作业 id 便于排查。close 在 Python 侧先 drain 再 close 以防 vLLM 等待。
- 回滚：单提交 revert；本包不改协议，真实环境回滚只需恢复旧二进制/配置。

### WP8 GET/PUT 零拷贝与调度/预算/absent（P1；4 天）

- 问题：ZC-1、ZC-2、ZC-3、ZC-4、ZC-5、EF-1、EF-2、EF-3、EF-4。
- 涉及文件：
  - `crates/kvs3-common/src/s3/http1.rs:66-183,211-297,341-395`（read_head/read_body_into、get_into、pool 复用规则）
  - `crates/kvs3-common/src/s3/mod.rs`（`GetOutcome`/`StoreError` 扩展）
  - `crates/kvs3-engine/src/get.rs:13-26,28-162,165-195`（直接写槽位、流式 xxh3、预算/许可顺序、滑动窗口）
  - `crates/kvs3-engine/src/slots.rs:27-93`（`slot_mut`、Arc、无 Copy）
  - `crates/kvs3-engine/src/lib.rs:95-108,804-866,1037-1101,1104-1200`（dispatcher 限流/读优先、unfinished bytes、presence 读锁入口、submit_get/put）
  - `crates/kvs3-engine/src/presence.rs:25-130`（读锁查询、prune_expired、absent 上限、stats）
  - `crates/kvs3-engine/src/budget.rs:57-122`（Q_max 下限/饱和判定/EMA floor、notify 调用）
  - `crates/kvs3-engine/src/config.rs`（K_WAY 相关常量、预算参数）
  - `python/kvs3/vllm_tier.py:194-226,228-245`（contiguous_present 传 `keys[idx:]`、失败码）、`python/kvs3/policies.py:59-98`（q 用 unfinished bytes、admit TTL）
  - `crates/kvs3-engine/src/verify.rs`（保留头部/内容校验；新增头预校验调用顺序）
  - `crates/kvs3-common/src/xxh3.rs`（流式 Xxh3 包装 helper）
- 设计：D9、D10（EF-1～4）；`S3Store::get_into` 先由 `MemoryStore`/测试扩展或只作为 S3Store 固有方法（engine 使用具体 `S3Store`）。
- 依赖：WP7（SA-1/SA-2 与槽位 Arc/D8）、WP1（分类错误复用）。
- 风险：最高风险包。缓解：
  - HTTP 层单测：头字段不匹配时槽位前后哨兵字节不变；body 中途断连不写 `ok`；`get_into` 恰好写满且 digest 正确；连接只在校验完成后回池；
  - engine 测试：1.8 MB 行真实 mocks3 GET→槽位字节比对；deadline 触发后任务返回且不再写槽位；
  - 保留单提交，出问题整体 revert 回旧缓冲路径；
  - 真机只验证正确性/一致性（SSH 中继 ~5 MiB/s 无法体现吞吐），吞吐收益以本地 mocks3/VM 直接 loopback 基准辅助记录。
- 回滚：单独 revert WP8 提交（依赖 WP7 保留）；无需数据迁移。

### WP9 读写预算、份额与写策略（P1；2 天）

- 问题：EF-5、EF-6。
- 涉及文件：
  - `crates/kvs3-engine/src/budget.rs:1-162`（读需求统计、EMA floor、写 burst/欠账）
  - `crates/kvs3-kvcat/src/shares.rs:1-66`、`state.rs:724-808`（带需求上限的工作守恒 max-min，最低保底）
  - `python/kvs3/policies.py:144-222`（两阶段 plan、L3/L5 语义、L0 判定、admit 缓存 TTL）
  - `python/kvs3/config.py:180-193,440-465`（`write_burst_s`）
  - `dev-docs/vLLM-KV-FINAL_PLAN.md:612`、`dev-docs/kvs3-dev-plan.md:799-803,931`（Q_max 下限与 L5 规则）
- 设计：D10（EF-5/EF-6）；Rust 单测复算 70B c=0 准入（N_active=1 时准入，空闲实例保底份额不抢占）与写桶 burst/欠账/整批预留；Python 单测覆盖 L5 整批失败不关闭写链、L3 缺父关闭、L0 令牌 0 仍 ready。
- 依赖：WP8（预算/FFI 接口已定稿）。
- 风险：份额策略变化影响真实多实例 e2e 截止期；测试配置 `link_bytes_per_s`、deadline 覆盖值保持不变，先在 VM 上用 A/B 负载复核 read_share。
- 回滚：单提交 revert；设计文档变更同提交，回滚文档同步。

### WP10 vLLM 兼容、配置识别与引擎资源项（P1/P2；2 天）

- 问题：I-1、I-2、I-4、I-5、I-6、I-11、EF-13、EF-14、ST-1。
- 涉及文件：
  - `python/kvs3/vllm_tier.py:57-143,155-169,391-401`（spec 属性、instance_id、start 条件）
  - `python/kvs3/compat.py:12-55`（finished_at 时钟域、hook 判定）
  - `python/kvs3/namespace.py`、`python/kvs3/config.py:16-21,290-301`（instance_id）
  - `python/kvs3/connector.py:1-20`、`python/kvs3/tools/warmup.py:11-20`
  - `crates/kvs3-engine/src/lib.rs:988-1026`（on_thread_start 绑核、无调用线程绑核）、`numa.rs`
  - `crates/kvs3-common/src/s3/http1.rs:46-63,113-180`、`crates/kvs3-engine/src/lib.rs:466-500,553-603`（connections 传递；S3Store 构造参数）
  - `crates/kvs3-engine/src/lib.rs:553-603,764-802`（周期快照刷新、frontier TTL、stats 导出）
  - `crates/kvs3-engine/src/presence.rs`（stats）
  - `tests/mock_vllm`（同步真实 spec 属性/JobResult 字段/导入路径，TS-1 最小集）
- 设计：D12、D11（ST-1）；`EngineConfig.io.connections` 生效；`presence` 复核阈值与周期可配置；I-5 同步 kvcat 实例列表。
- 依赖：WP3（none_hash 重注册）、WP9（policy 文件已改）。
- 风险：真实 vLLM 属性访问有版本差异，用 getattr 回退并记录 warning；单测用 mock 两种形态（v0.35、main 字段）覆盖。
- 回滚：独立提交可 revert；配置字段缺省兼容。

### WP11 kvcat 快照规模化、publish 队列与异步发布（P1/P2；3 天）

- 问题：EF-8、I-9、C-8、EF-12、C-9 的 gen_id/超时/错误日志。
- 涉及文件：
  - `crates/kvs3-kvcat/src/state.rs:148-197,488-526,599-621`（锁外快照缓存/合并、批量 publish 单 delta、delta 日志 TTL/上限）
  - `crates/kvs3-kvcat/src/snapshot.rs:15-57,73-139`（复用缓存、gen_id、epoch 文件旁路）
  - `crates/kvs3-kvcat/src/main.rs:96-126`（持久化周期使用缓存）
  - `crates/kvs3-kvcat/src/config.rs`（delta_log 参数）
  - `crates/kvs3-common/src/proto.rs`（PendingPublish 协议无需暴露；gen_id）
  - `crates/kvs3-engine/src/put.rs:167-202`（不 await publish，返回 publishes/ns）、`lib.rs:688-746`（分块发送/退避/上限/回填）、`lib.rs:366-389,553-603`（超时、bucket 配置、410 退避）
  - `crates/kvs3-engine/src/config.rs`、`python/kvs3/config.py:16-21,52-57`（catalog_meta_bucket、snapshot timeout）
  - `crates/kvs3-engine/src/kvcat_client.rs:21-27,104-113`（可配置超时、publish 返回 413 识别）
  - `crates/kvs3-engine/src/lib.rs:581-600`（catalog down 日志）
its- 设计：D11；快照构建设 `snapshot_building: Mutex<HashSet<String>>`，同 seq 并发请求合并等待同一结果；`spawn_blocking` 执行 `Fuse16::build`+base64；缓存 `(seq, Snapshot)` 每 ns 一份，无需每次 `snap.clone()` 两次（直接 Arc/共享返回）。
- 依赖：WP3（gen_id/epoch）、WP5（state 结构）、WP7（PUT 完成顺序）。
- 风险：快照构建期间若 seq 持续变化，缓存可能总是过期；策略：构建开始记录 seq，完成后若当前 seq 已前进 > `delta_log` 窗口容量则允许返回旧快照并记 stale 日志，引擎通过 delta 补齐；单测用 10k 键验证并发 claim 延迟不被快照阻塞（在测试 store 加可控延迟）。
- 回滚：快照缓存与 publish 队列分两个提交；若出现快照不一致可先回退快照部分，保留 C-8/EF-12。

### WP12 交付：部署模板、构建、mock/CI、文档与测试收口（1.5 天）

- 问题：I-10、BD-1、TS-1/TS-2 最小集、SE-5 收尾、文档同步。
- 涉及文件：
  - `deploy/vllm/obj-baseline.json:14-30`（删除 `client: nixl-obj`；注明 T0.6 用 readwrite）
  - `deploy/rustfs/rustfs.service:8`（`ExecStart=/usr/local/bin/rustfs server`）、`deploy/rustfs/bucket-init.sh`（curl≥8 检查、显式 `x-amz-content-sha256`/失败即退出、GET 回读 durability/etag、默认桶列表加 kv-baseline）、`deploy/rustfs/rustfs.env:12`（移除 KV 桶出 lockless 列表，文档写明 I-8）、lifecycle 规则去掉 30 天（改用 kvcat 对账）
  - `deploy/iam/instance-policy.json`（ListBucket；`_ns/*` PutObject 仅在保留静态 S3 回退时授予；文档明确 fenced 不走回退）
  - `pyproject.toml`（`requires-python = ">=3.12"` 与 abi3-py312 对齐）、`.gitignore`/`.dockerignore`（`*.so`、`dist/`、`target/`）、`Cargo.toml`（opt-level=3）
  - `ci/pipeline.yml`（删除不存在的 fuzz/perf 目标或改为已存在测试；构建 wheel 后装包再跑 Python 测试；`|| true` 删除）
  - `tests/mock_vllm/**`（按真实 v0.35 OffloadingSpec/ReqContext/JobResult 字段与导入路径对齐；至少新增真实签名契约测试夹具）
  - `tests/env/` 新增/更新可重复脚本（真实 vLLM import 冒烟、mocks3 故障注入矩阵、双实例 e2e 汇总）——脚本只依赖环境变量，不写死凭据
  - 文档：`docs/architecture.md`、`docs/config-reference.md`、`docs/install-deploy.md`、`docs/model-adaptation.md`、`docs/ops-runbook.md`、`docs/protocol.md`；`dev-docs/kvs3-dev-plan.md`、`dev-docs/vLLM-KV-FINAL_PLAN.md` 按 D1/D3/D4/D5/D7/D8/D9/D10/D11 同步
  - 删除已提交 `python/kvs3/_native.abi3.so`（从 git 移除，本地构建产物忽略）；`tests/conftest.py` 无需改路径但增加断言 `_native.__file__` 来自当前构建（可选项，避免 CI 测旧 .so）
- 设计：TS-1 最小集只对齐签名/模块路径/字段（不追求完整框架）；TS-2 在本轮通过 `tests/env` 脚本在 VM 上执行真实 vLLM 0.35 生命周期/故障验证，不纳入无 vLLM 的默认 pytest。
- 依赖：前面所有 WP。风险：删除 .so 后若测试环境未构建 wheel 测试失败；在 README/CI 明确 `maturin build`/`maturin develop` 前置。回滚：单提交 revert 或保留本地 .so 备份。

---

## 4. 测试矩阵

### 4.1 层次与通过标准

| 层次 | 范围/新增用例 | 通过标准 |
|---|---|---|
| Rust 单测（`cargo test --workspace`） | `StoreError`/状态分类穷举；GET 头预校验失败不写槽位；流式 xxh3 正确性；`get_into` 中途断连/长度不符；PUT 槽位借用与 xxh3；`Presence` 读锁/过期/上限/压缩；`Budget` Q_max 下限/EMR/写 burst/欠账；Breaker O(1) 记录/p99 样本阈值/读写分离/probe 恢复；`gc_tick_at` 连续 12 tick 与索引不变量；`NsState` 计数/索引/tomb 到期；`epoch` 持久化/回滚/单调；`report` 复核（MemoryStore：404 确认、200 不删、5xx 跳过、corrupt GET 复算）；`parse_object_key` 边界；kvcat 多线程锁压测（无死锁）；`KvcatClient` Bearer；`TLS/https` 拒绝配置；`SlotRegion`/close 等待；`drain` 等 active==0；`put` 状态映射/退避/claim release；`S3Store::get_into` HTTP mock | 全部通过；`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings` 0 警告 |
| Python 单测（`--cov=kvs3 --cov-branch --cov-fail-under=100`） | 新失败码不调用 `mark_absent`、`_on_load_failed` 仅失效；`compat.job_result` 时钟域（main 形态）；`HAS_BG_INIT_HOOK` + `async_init=False` 启动；`tp_size/mla/tokens_per_chunk/instance_id` 真实属性；`likely_cold_hit` 键构造与 import；`Namespace` 排除 none_hash_fp；配置新增键/拒绝 https/文件权限；`WritePolicy` 两阶段 L5 不永久关闭、L3 缺父关闭；`ReadPolicy` admit TTL；`warmup` 字段位置；`connector` 路径 | 74+ 原测试全过，**行与分支 100%**；`ruff`、`mypy` 如环境具备则执行 |
| 契约测试（`tests/contract`） | 新 mock_vllm 与真实 v0.35 签名对齐；`JobResult`/`ReqContext`/`OffloadingSpec` 属性契约；auth 开启下 KvcatClient 契约 | 全部通过；真实 vLLM 0.35 冒烟脚本（VM `/opt/deepseek/venv`）`import kvs3.connector` 成功 |
| 引擎测试（`tests/engine`，mocks3） | C-1：延迟/503/断连下 `Completion` 失败码正确、kvcat tombstones 不增长；C-2：错误凭据/时钟类 4xx 不删除；C-7：DeleteObjects 逐键 Error 保留墓碑；C-6：超时打开→探针恢复；SA-1：慢 PUT 下 drain 等 active==0；SA-2：GET 在途 close 等结束；ZC：1.8 MB 行 GET 字节逐位一致、头错误不写槽位、PUT 直接借用；EF-6：整批 L5 预留/不闭锁；EF-5：单实例读准入 | 全部通过，覆盖 P0/P1 行为 |
| mocks3 测试 | 新增故障：延迟、连接中断、401/403/400、503 SlowDownRead、DeleteObjects 逐键 Error、head 404/403、list 行为 | 通过 |
| e2e mock_vllm（`tests/e2e`） | 失败场景 + 生命周期（drain/close） + 身份/状态清理 | 通过 |
| 真机负向用例 | 见 4.2 | 全部满足不变量：无未确认墓碑、breaker 可恢复、无 SIGSEGV/SIGBUS、A/B 输出逐 token 一致 |
| 回归 | 真实 RustFS + vLLM 0.35.0 双实例写入/冷读/重启复用/损坏注入/降级（按 memory 与 `dev-docs/rustfs-host245.md` 流程） | A/B 输出一致；`tombstones` 仅出现在确认损坏对象；`verify_fail` 与预期一致；`absent_keys` 不因超时/503/断连增长 |

### 4.2 真机负向用例（VM + host245，经 SSH 中继）

1. **C-1 传输中断不删除**：mocks3 或中继注入 ≥2 s 延迟/停止中继 10 s，对已存在前缀发起加载；预期作业部分失败为 `transient/cancelled`，kvcat `tombstones_total` 不增长，恢复后重读命中。
2. **C-2 鉴权/时钟 4xx 不删除**：给单个 vLLM 实例配置错误 S3 secret（或临时错误 token 文件），发起对 32 个已存在键的加载；预期 `load_failures_total{local_fault}` 增加、读熔断打开、kvcat tombstones 不增长；恢复正确凭据并等待 `open_s` + 探针后 `breaker_state` 回到 0（无需重启进程，或记录需重启的限制）。
3. **C-1 损坏仍可删除**：篡改一个对象 body 保留元数据（按 memory 的 P3 流程），加载提示 UUID 化请求；预期 `verify_fail{xxh3}=1`、GET 复核确认后 kvcat 墓碑 +1，其他对象正常。
4. **C-6 探针恢复**：停止 SSH 中继使 GET/PUT 5xx/超时，观察 breaker Open；恢复中继，等待 `open_s`(30 s) + 探针周期，预期 HalfOpen→Closed 且新请求冷读成功；记录 `list` 探针返回码。
5. **SE-1 鉴权**：未带 token 调 `/v1/ns/.../retire`、`/v1/admin/epoch/bump`、`/snapshot` 均 401；带数据 token 调 admin 仍 401（若配置独立 admin token）；引擎正常注册/心跳/读写。
6. **C-3/C-15**：static 环境验证 `NS` 不变；另起一个临时 fenced 配置实例（使用测试桶，不碰生产桶），调 `POST /v1/admin/epoch/bump`，重启 kvcat，验证 `/v1/epoch` 不回退、新起实例 ns_id 随 epoch 且同一 epoch 下不分裂。
7. **SA-1/SA-2**：真实 vLLM 0.35 下用 mocks3 延迟 25 s 提交 PUT，调用 `reset_prefix_cache(reset_connector=True)`，预期不再出现 `AssertionError`（drain 等作业完成/截止）；持续加载时发送 SIGTERM 后进程正常退出（无 SIGSEGV/SIGBUS 非零退出）。
8. **EF-8/EF-9 规模**（可选，测试桶）：kvcat 灌 10 万～100 万小对象，验证 `/snapshot` 期间 claim/delta p99 不出现秒级（记录数据）；连续 GC tick 使用 `mock_usage_override` 的小型测试配置验证不超删（本地 Rust 测试为主）。
9. **A/B 功能回归**：使用 memory 当前 Qwen3.5-35B 配置（测试覆盖值：`deadline_floor_ms=50000`、`cap=50000`、`ttft_budget_s=300`、`breaker.p99_s=120`、`get/put_timeout_ms=60000`、`read_policy.mode=throughput`）和真实 RustFS 1.0.7（经 relay）；A 写、B 冷读、B 重启复用、kvcat 重启后复用、损坏注入、kvcat 停机/恢复；通过标准与 memory 既有记录一致：输出逐 token 一致、`verify_fail=0`（除注入）、`chunk_hits` 正确、`tombstones` 仅含注入对象。

### 4.3 通过标准补充

- 所有 P0 回归测试先红后绿（在修复前用 mocks3 注入可复现旧行为，保存在 `tests/engine`/脚本中）。
- 性能项不作硬性验收（SSH 中继无法测 10 GB/s）：记录本地/VM loopback 的 `get_into` 前后 CPU/吞吐对比数据到 `dev-docs/review/` 之外的临时报告（不提交大二进制），硬性标准为正确性、校验失败为 0、无额外拷贝路径的单测断言（槽位哨兵、头校验前不写槽位）。
- 覆盖率：`pytest --cov=kvs3 --cov-branch --cov-fail-under=100` 必须 100%；新增 Python 代码不允许 `# pragma: no cover` 滥用。

---

## 5. 真机验证与部署步骤、回滚

### 5.1 构建与产物（本机）

1. `cargo fmt --check`；`cargo clippy --all-targets -- -D warnings`；`cargo test --workspace`。
2. `maturin build --release --manifest-path crates/kvs3-engine/Cargo.toml`（或按现有 Docker/构建脚本），确认 `kvs3/_native.abi3.so` 为新构建且 `pytest` 导入它。
3. `PYTHONPATH=tests/mock_vllm pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100`；`pytest tests/contract tests/engine tests/e2e`（按环境可用服务）。
4. 构建 `kvs3-kvcat`、`kvs3-mocks3` release 二进制；记录 sha256。

### 5.2 部署前备份（A/B VM 与 host245 只读检查）

- 在 VM A（`vm-000000000006m`）与 B（`vm-000000000006q`）：
  - 备份 `/opt/kvs3` 下当前 wheel site、`kvs3-kvcat`/`kvs3-mocks3` 二进制、`/opt/kvs3/env/*.json`、`*.sh`、`README.txt`、pid 文件到 `/opt/kvs3/backup-pre-review-YYYYMMDD/`；
  - 备份 kvcat 配置（含 token 文件路径）与当前 `kvcat-meta-*` 元数据桶对象列表（只读 `list-objects-v2`）。
- host245：**不执行任何 admin 写入/升级**；仅确认：版本 1.0.7、测试桶存在、admin/实例凭据可用、`HEAD` 不存在键的返回码、`ListObjectsV2 max-keys=1` 返回 200、`DeleteObjects` 行为。所有改动只在测试桶（如 `kv-kvs3-*`/新建 `kv-kvs3-fix-*`）上验证，生产桶不动。
- 中继：确认 `/tmp/opencode/relay.pid`、`relay_q.pid` 及远端 `relay_agent.py` 正常运行；记录重启命令；确认 relay_client `settimeout(None)` 版本已部署。

### 5.3 部署顺序（先测试桶，后现有 e2e 桶）

1. **host245/桶准备**：创建新的测试桶 `kv-kvs3-fix-e2e` 与 meta 桶 `kvcat-meta-fix-e2e`（使用管理员凭据），确认普通桶（如 host245 1.0.7 不支持 lockless 配置则无需处理）；确认 IAM/凭据可用。
2. **VM 上 kvcat**：写入 `/etc/kvs3/kvcat.token`、`/etc/kvs3/kvcat.admin.token`（0600）；更新 kvcat 配置：新 `listen`、`auth_token_file`、`admin_token_file`、`s3_endpoint=http://127.0.0.1:19200`（A 本机中继）、`s3_bucket=kv-kvs3-fix-e2e`、`kvcat_meta_bucket=kvcat-meta-fix-e2e`、`total_bytes` 按测试池实际容量或留空（statvfs）；启动 kvcat；健康检查 `GET /v1/healthz` 200；未带 token 请求 `/snapshot` 401；`GET /v1/epoch` 带 token 正常。
3. **VM 上 vLLM 配置**：为 A/B 更新 `secondary_tiers[0]`：`endpoints=["http://127.0.0.1:19200"]`、`bucket`/`catalog_meta_bucket` 新桶、`catalog_url`（A 本机 kvcat、B 指向 A 的 vm IP 或经端口转发）、`catalog_token_file=/etc/kvs3/kvcat.token`；保留测试覆盖值（deadline/timeouts 等）；新增配置项如 `write_burst_s` 用默认。
4. **A/B 启动与功能验证**（按 memory 的 P1/P2 流程）：
   - 构造 1500 token 提示（Qwen3.5 35B GPTQ 现有启动参数，A :8001 / B :8002），A 写 → 检查 kvcat `/metrics` objects 与 RustFS 对象；B 冷读 → 检查 `chunk_hits`、`read_bytes`、`promotion success`、`verify_fail=0`、`tombstones=0`；A/B 贪心输出一致；
   - B 重启后复用；kvcat 重启后 `load_all_persisted` 与 reconcile 复用；kvcat 停机/恢复：引擎降级期间不错误删除（C-1），恢复后目录可用。
5. **负向用例**（4.2 的 1～7，使用独立测试桶与临时实例，避免污染正式缓存）：
   - 中继停/恢复测 C-1/C-6；
   - 临时实例错误 secret 测 C-2（不共享 ns 或使用临时桶）；
   - 篡改一个测试对象 body 测损坏复核；
   - 真实 vLLM `reset_prefix_cache(reset_connector=True)` + mocks3 延迟测 SA-1；持续加载 SIGTERM 测 SA-2；
   - 鉴权 401/越权 401；
   - 记录 `snapshots` 延迟/指标。
6. **恢复现网 e2e 配置**：若测试桶验证通过，按同样配置方式切换到现有 `kv-kvs3-2host-final`/当前 e2e 桶（保留旧数据与备份）；或保留旧配置直到验收后切换；确认 `GET /metrics` 指标正常与 `Engine.stats()` 新字段。
7. **清理**：删除临时测试桶/测试对象（使用管理员凭据批删，确认测试桶为空）；保留测试报告摘要；不动 `kv-kvs3-*` 旧桶除非确认。

### 5.4 回滚

- **触发条件**：A/B 输出不一致、verify_fail 非注入增长、kvcat tombstones 非预期增长、breaker 无法恢复、进程崩溃/挂死、Python 覆盖率/CI 失败（后者不部署）。
- 步骤（A/B 与 kvcat 同步）：
  1. 停止 A/B vLLM 与 A kvcat（按现有 start 脚本/pid 文件）；
  2. 从 `/opt/kvs3/backup-pre-review-YYYYMMDD/` 恢复旧 wheel、旧 kvcat/mocks3 二进制、旧 env 配置与 pid 脚本；移除新增 token 配置（或恢复旧 kvcat 配置无 auth）；
  3. 恢复中继脚本到验证过的状态；
  4. 启动旧 kvcat，等 `/v1/healthz` 200；启动 A/B vLLM；执行一次 A 写/B 冷读验证输出一致；
  5. 若新版本写入了新格式数据（epoch/状态 skip 字段），旧 kvcat 可读取（字段忽略）；测试桶可丢弃，正式桶保留只读检查。
- 本地代码回滚：按 WP 提交粒度 `git revert`；不重写已推送历史，使用新增 revert 提交或在新分支修复。

---

## 6. 提交与推送策略

1. **分支**：从 `main`（`5018d01`）切 `fix/review-p0-p1`；所有实施、测试、文档提交在此分支；本地 `dev-docs/review/` 保留为用户/评审材料，是否提交单独决定（建议单独一个 docs 提交，不混入代码提交）。
2. **提交粒度**（按 WP，便于 revert）：
   - `fix(engine,kvcat): classify read failures and verify tombstones (C-1/C-2/I-7)`
   - `fix(kvcat): correct GC accounting and add leaf/tomb indexes (C-4/EF-7/C-7)`
   - `fix(kvcat,engine): persist epoch and enforce fenced namespace (C-3/C-13/C-15/C-16)`
   - `feat(auth): bearer tokens for kvcat and admin separation (SE-1/SE-5)`
   - `fix(kvcat): unify lock order and bound state growth (C-5/ST-2)`
   - `fix(engine): separable read/write breaker and reachability probe (C-6/EF-10)`
   - `fix(engine): drain/close lifecycle, bounded PUT and slot safety (SA-1/SA-2/C-12/C-10)`
   - `perf(engine): direct-to-slot GET/PUT and GET scheduling/budget (ZC1-5/EF1-4)`
   - `fix(engine,kvcat): work-conserving read shares and write burst (EF-5/EF-6)`
   - `fix(python,engine): vLLM main/config compatibility and resource items (I-1/I-2/I-4/I-5/I-6/I-11/EF-13/EF-14/ST-1)`
   - `perf(kvcat,engine): out-of-lock snapshot, publish backlog and async publish (EF-8/I-9/C-8/EF-12)`
   - `chore(deploy,docs,ci): templates, remove bundled .so, tests and docs sync (I-10/BD-1/TS-1/TS-2)`
   （可按实际合并相近提交，但 WP1、WP2、WP7、WP8 必须各自独立。）
3. **禁止提交**：`python/kvs3/_native.abi3.so`、`dist/`、`target/`、token/凭据文件、`dev-docs/rustfs-host245.md`（已 gitignore）、任何真实 AK/SK 或内网敏感信息；提交前 `git diff --cached --stat` 与 `grep -R` 检查 secret。
4. **门禁**：每个提交或最终合并前跑完 4.1 全部自动测试；真机验证结果写入提交说明（日期、环境、A/B 输出一致、负向用例摘要、host245 版本 1.0.7 兼容说明）。未通过真机验证前不推送。
5. **合并与推送**：真机验证通过后，本地 `git switch main && git merge --ff-only fix/review-p0-p1`（若 main 无新提交），`git push origin main`；若远端有分叉，先 rebase 到 `origin/main` 重跑自动测试再 push；不 force push。推送后在 `docs/ops-runbook.md` 记录版本与回滚路径。

---

## 7. 工作量、依赖与风险排序

| 顺序 | 工作包 | 估计 | 依赖 | 主要风险（等级） | 回滚难度 |
|---|---|---|---|---|---|
| 0 | WP0 基线 | 0.25 天 | — | 低 | 易 |
| 1 | WP1 失败分类与契约 | 2 天 | 无 | 中（分类遗漏/漏报） | 易（单提交，Python/Rust 同时） |
| 2 | WP2 GC/索引/复核 | 3 天 | WP1 | 高（GC 误删/索引漏项、HEAD/GET 复核影响延迟） | 中（拆分提交，可关复核开关） |
| 3 | WP3 epoch/栅栏 | 2 天 | WP2 | 高（fenced 时序、ns_id 变更、kvcat 重启） | 中（static 环境无影响，fenced 需同步重启） |
| 4 | WP4 鉴权 | 1.5 天 | 无 | 中（部署漏配 token 导致不可用） | 中（kvcat/vLLM 联合回滚） |
| 5 | WP5 锁顺序/状态 | 1.5 天 | WP2 | 中（状态序列化兼容、清理误删活动 claim） | 易 |
| 6 | WP6 熔断/探针 | 1.5 天 | WP1 | 中（探针权限、阈值行为变化） | 易 |
| 7 | WP7 drain/close/PUT | 2.5 天 | WP5,WP6 | 高（drain 卡住、槽位生命周期） | 易（但需回退到 WP6 依赖） |
| 8 | WP8 零拷贝/调度/预算 | 4 天 | WP7,WP1 | 最高（数据校验/取消安全/并发） | 中（独立提交整体回滚） |
| 9 | WP9 份额/写策略 | 2 天 | WP8 | 中（准入行为变化影响 e2e 截止期） | 易 |
| 10 | WP10 兼容/资源项 | 2 天 | WP3,WP9 | 中（真实 vLLM 属性差异、绑核） | 易 |
| 11 | WP11 快照/队列/异步 publish | 3 天 | WP3,WP5,WP7 | 中高（快照一致性、publish 队列丢数据风险） | 中（分提交） |
| 12 | WP12 交付/部署/测试/文档 | 1.5 天 | 全部 | 中（模板/CI/删除 .so 影响构建） | 易 |
| — | **合计** | **约 26 人日** | | | |

**关键路径**：WP1 → WP2 → WP5 → WP7 → WP8 → WP9 → 真机验证（WP3/WP4/WP6 可与 WP2–WP5 并行准备，但必须在 WP7 前完成；WP10/WP11 在 WP8 后并行，WP12 收口）。

**风险控制原则**：
- P0 先全部合入并跑通模拟/引擎测试，再启用真机；
- 任何 P0 修复不得依赖尚未上线的配置：新字段全部可缺省，旧配置可直接启动（鉴权改为显式配置，模板与真机同步生成 token 文件）；
- GC 正确性（WP2）与零拷贝（WP8）是两处最需要“先写失败用例再修”的模块，必须保留可回退提交；
- 真机验证以“不误删、可恢复、输出一致”为硬门槛，吞吐仅记录不设硬指标；host245 1.0.7 与基线 1.1.0 的差异只通过标准 S3 操作规避，不尝试升级或改写 host245 配置。