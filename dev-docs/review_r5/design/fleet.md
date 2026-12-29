# 舰队协调与高可用：份额、许可、租约围栏、热备、身份

> 本分册细化 `R5_DEV_PLAN.md` 第 2、3 节，归属契约为 §3.4、§3.5 的身份与令牌、`LEASE` 与 `FENCE`。代码基线 commit `7cf9893e36`，所有 `path:line` 指该提交。
> 数字标注沿用主文档：实测、引用、推导、【待实测】、【待核实】。标“模型”的是离散事件或流体模型的运行结果，只证明算法，不代表真机性能。
> 契约变更记录见第 3 节，已全部并入主文档。

## 1. 范围与现状

### 1.1 今天的行为

| 路径 | 现状（HEAD） | 可度量的后果 | 工作项 |
|---|---|---|---|
| 注册 | 引擎把 `bucket` 放在描述符顶层（`crates/kvs3-engine/src/lib.rs:1931`），`Descriptor` 没有该字段（`crates/kvs3-common/src/ns.rs:75-82`），kvcat 去读 `fields["bucket"]`（`crates/kvs3-kvcat/src/state.rs:2046-2051`） | 错桶实例得到 200；其对象在目录过期后永不删除 | AV-01 |
| 读份额 | 只给上报了需求的实例分配（`crates/kvs3-kvcat/src/shares.rs:91`），空闲实例回退为 `link/活跃数`（`crates/kvs3-engine/src/budget.rs:186-189`）；每个 ns 各按整条链路算一份（`crates/kvs3-kvcat/src/state.rs:2149-2175`） | 8 实例时 70B 最小可准入 298,048 token（推导，RC-01）；两个 ns 同时满载时授予之和为链路的 2 倍 | DP-07 |
| 并发 | `get_sem`、`put_sem` 在构造时定死（`crates/kvs3-engine/src/lib.rs:3694-3695`） | 16 实例 512 路在途对服务端 64 个许可；`fleet_size` 超过 28 无合法配置（`python/kvs3/config.py:515`） | DP-07、AV-11 |
| claim | 只按到期回收（`crates/kvs3-kvcat/src/gc.rs:560`）；整作业结束才发布（`crates/kvs3-engine/src/put.rs:1650-1667`）；delta 每次克隆并排序全部 claim（`crates/kvs3-kvcat/src/state.rs:1783-1795`） | 写入方被杀后跟随者最长等 60 s；100 实例各持 409 个 claim 时每次 delta 3.8 MB，全舰队 380 MB/s，占链路 3.3%（推导） | DP-11 |
| 写者身份 | `state-latest`、WAL、快照都是无条件 PUT（`crates/kvs3-kvcat/src/snapshot.rs:269`、`crates/kvs3-kvcat/src/snapshot.rs:381`、`crates/kvs3-kvcat/src/snapshot.rs:612`）；`put_conditional` 的默认实现丢弃条件（`crates/kvs3-common/src/s3/mod.rs:203-213`） | 误起第二实例即静默互相覆盖 | AV-02…AV-04 |
| 计量 | 挂载点被当作设备传给 `nvme smart-log`（`crates/kvs3-kvcat/src/dwpd.rs:253`）；用量读失败按 0（`crates/kvs3-kvcat/src/gc.rs:54`） | 写量恒为 0；盘读不到时继续写到满 | AV-05 |
| 可用性 | 单进程；引擎只有一个 `catalog_url`（`crates/kvs3-engine/src/config.rs:313`）；关停全量持久化最长 30 s（`crates/kvs3-kvcat/src/main.rs:454`） | 崩溃丢 ≤30 s 发布；升级期间无法写入 | AV-07 |
| 整机资源 | 桶写死为 `cfg.s3_bucket`（生产代码 24 处，如 `crates/kvs3-kvcat/src/state.rs:125-134`） | 每桶一个 kvcat，水位、写预算、链路各按独占整机计算 | AV-08 |
| 身份 | 缺省取 vLLM `engine_id`（`python/kvs3/compat.py:193-202`），它是每次启动新生成的 UUID（`vllm-0.35.0:vllm/config/kv_transfer.py:132-133`）；owner 与路径 id 都由请求方自报（`crates/kvs3-kvcat/src/api.rs:251-261`） | 重启后把自己的旧 claim 当成别人的；可重名、可冒充 | AV-09 |
| 开关 | 只在内存，300 s 无心跳即删（`crates/kvs3-kvcat/src/state.rs:2128`、`crates/kvs3-kvcat/src/state.rs:2209-2219`） | 被隔离的实例重启后读写全开 | AV-10 |
| 控制环 | `tokio::time::interval` 无抖动，补发积压 tick（`crates/kvs3-engine/src/lib.rs:2517`、`crates/kvs3-engine/src/lib.rs:2603`、`crates/kvs3-engine/src/lib.rs:2823`） | 同时启动时每 100 ms 请求数峰均比 10（模型） | AV-11 |
| 运维 | 令牌只在首次建客户端时读一次（`crates/kvs3-engine/src/lib.rs:2057-2067`）；状态无历史代 | 轮换须全舰队重启；目录写坏后无法回退 | AV-12 |
| 传输 | 两侧拒绝 https（`crates/kvs3-engine/src/config.rs:414`、`crates/kvs3-common/src/s3/http1.rs:1206`）；管理与数据同端口（`crates/kvs3-kvcat/src/api.rs:21-39`）；凭据类型派生 `Debug`（`crates/kvs3-common/src/s3/sigv4.rs:8`、`crates/kvs3-kvcat/src/config.rs:118`） | 同网段可窃听全舰队令牌 | SE-03 |

### 1.2 目标结构

```text
 vLLM EngineCore 进程（×N）                              存储主机
┌───────────────────────────┐   控制面 HTTP/1.1（可选 TLS）  ┌──────────── kvcat 主（writer_epoch=e）─────────────┐
│ CatalogRing  多端点、时间线 │ ─ register / heartbeat ─────► │ RoleGate  Loading│Standby│Active│Suspended          │
│ HbPacer      1 Hz / 4 Hz   │ ◄ offer、许可、timeline ───── │ Arbiter   份额、GET/PUT 账本、写预算（跨桶、跨 ns）  │
│ PermitGate   GET、PUT      │ ─ claim(est_ms) / publish ──► │ ClaimTable 归属、ETA、失联撤销                      │
│ PublishLoop  32 行/50 ms   │ ─ delta?wait_ms ────────────► │ NsMeta.wake 长轮询                                │
│ ReplayRing   4,096 条      │ ◄ 发布后 ≤300 ms 可见 ─────── │ Identity / Rules / WriteGate（水位、计量、租约）     │
└───────────────────────────┘                               │ Catalog（catalog 分册）                            │
          │ GET/PUT 数据                                     └───────┬───────────────────────────────────────────┘
          ▼                                                          │ 所有写经 LeasedStore：无有效租约即拒绝
   RustFS 数据桶 ◄──────────────────────────────────────────────────┤
   RustFS 元数据桶  LEASE(If-Match) MANIFEST(If-Match) wal/{id}(If-None-Match) RULES(If-Match)
                                                                     │ 每 500 ms 跟读 WAL，每 1 s 看 LEASE，每 200 ms 试 flock
                                                             ┌───────┴──── kvcat 备（同机）────┐
                                                             │ 只应答 healthz、readyz、metrics、421 │
                                                             └─────────────────────────────────┘
```

**角色与路由门**（AV-03 引入，AV-07 用全）。`RoleCell` 是一个 `AtomicU8`，由 axum 中间件在进入处理函数前读取：

| 角色 | snapshot、delta、segmap、epoch | register、heartbeat | claim、publish、release、report、管理写 | readyz |
|---|---|---|---|---|
| Loading | 503＋`Retry-After: 1` | 503 | 503 | 503 `loading` |
| Standby | 421 | 421 | 421 | 503 `standby`，附持有者 |
| Active | 正常 | 正常 | 正常 | 200 |
| Suspended（租约过期但未证实丢失） | 正常 | 正常，`write_enabled=false` | 503 | 503 `lease_expired` |
| Draining（收到 SIGTERM） | 正常 | 503 | 503 | 503 `draining` |

`readyz` 沿用 CP-03 的应答格式，上表的值写入 `reasons[]`。`Suspended` 不单独存储，由“`Active` 且租约已过期”推出（AV-03）。

### 1.3 模型结果

设计中的协议先用模型检查过，落地时以 Rust 用例重写（编号见各工作项测试表）。

| 模型 | 条件 | 结果 |
|---|---|---|
| offer 算法 | 20,000 组随机需求与权重，共 410,741 个实例，对照 200 次二分 | 最大相对误差 3.3×10⁻¹⁶；JS 单线程 100 实例 60 µs/次 |
| GET 许可账本 | 2–100 实例，每组 20 个种子×60 s；单向时延 0.2–1.7 ms，1% 为 50–300 ms，0.5% 丢失，1% 的心跳晚于其后一次才被处理 | Σ许可 ≤56 恒成立；链路利用率 0.92–0.97；16 实例以内首个许可 p50 3 ms。去掉 `hb_seq` 后，100 实例的 20 轮中有 18 轮越过 56，4 实例时最高到 72 |
| 同上，叠加 50 ms 本地兜底 | 迟到改为 0.3%；仅当已知读者 ≤28 时兜底 | 在途最多 61（服务端许可 64），越过 56 的时间占比 ≤0.45% |
| 同上，比较有无 `get_permits_cap` 与 100 ms 重问 | 本地上限 32；每实例每秒 0.25 个加载作业，各 128–1,027 行 | 2、4、8、16 实例时首个许可的 p90：都没有为 279、266、258、242 ms；都有为 4、9、20、102 ms |
| `PermitGate` | 3–5 个任务，穷举取得、归还、取消、改上限、唤醒延迟的全部交错，约 40 万个状态 | 不超限，有余量时队首必被唤醒；去掉“接力唤醒”或“取消时转交唤醒”任一条即被发现 |
| 在途行分段 | 20 万组随机批次：两个组号、乱序完成、中途分叉 | 读取方高估在途行数 0 次；偏保守 1.8% |
| 租约加围栏 | 3 个写者，随机 SIGSTOP ≤60 s 与崩溃，2% 响应丢失（可能已生效），每组 3,000 轮 | 全部规则启用：24,179 次接管、568,490 次落盘确认，丢失 0。关闭租约只留围栏：66,093 次接管，丢失 0 |
| 同上，去掉规则 | 同一位置重试时换内容；留存 1,800 s 改 5 s 并去掉“200 后复查租约”；留存 5 s 且无租约 | 出现丢失的轮次分别为 112/3,000、1,783/3,000、2,497/3,000 |
| 同上，只去掉一条 | 只把留存改为 5 s；只去掉复查 | 丢失均为 0/3,000 |
| 同上，暂停期间本机时钟不走（虚拟机被宿主机挂起） | 复查仍在，留存分别为 1,800 s 与 5 s | 丢失 0/1,500 与 1,134/1,500 |
| 旧主迟到的删除 | 旧主停在“查租约”与“发出删除”之间 0–60 s 后恢复；新主隔离期满即放行，键在 5 s 内被重写；服务端单批执行 ≤5 s；40 万轮 | 请求头签名：误删 44%；10 s 有效期的预签名：0，单批执行放宽到 13 s 仍为 0，放宽到 30 s 时 0.16% |
| 控制环抖动 | 100 实例×3 个 1 Hz 环，±20%，同时启动 | 含首拍的 60 s 窗口峰均比 9.9；启动 10 s 后的窗口 p50 1.57、p99 1.8 |
| 引擎端点切换 | 主崩溃、挂死（接受连接但不应答）、正在关停，备机 1.5–8 s 后成为主；各 400 轮，单次调用预算 1 s | 备机可用后 ≤0.30 s 改道；改为“逐个端点等到预算用完”时，挂死情形 400/400 轮从未改道 |
| 集中放行 | 16 实例、70B 系数、泊松到达、负载率 0.3–1.5 的流体模型 | 见 DP-18：预期平均 TTFT 只改善 4.5%–6.4% |

围栏部分的结论：冻结字节单独就不可缺；“200 后复查”与“留存 1,800 s”在普通暂停下互为冗余，同时失效才丢数据；时钟在暂停期间不走时，复查会误判通过，只剩留存兜底。所以三条都保留。

### 1.4 依赖其他分册的接口

| 接口 | 提供方 | 本分册的用法 |
|---|---|---|
| `NsMeta`（每 ns 的轻量登记：行大小、开关、活跃时间原子量、`wake`） | DP-07 与 CP-07 中先合入者新建，CP-07 扩充字段 | DP-11、AV-08 复用，不再为此取 `namespaces` 锁 |
| 读执行器每次取对象前 `gate.acquire()`；上限只经 `set_read_limit()` 写入 | DP-03、DP-06 | 取代 `get_sem`；取得许可后才选对象 |
| `crates/kvs3-sync`（不依赖 tokio、可由 loom 检查）与其中的 `Lock<T>` | EN-08、DP-03 | `PermitGate` 放在其中 |
| `put_sync_if`、mocks3 的条件头与 `ignore_conditions` | EN-12 | AV-02 的内存实现与反例 |
| `CallOpts`（单次调用的正文上限与超时） | CP-02 | AV-02 的条件写同样接受它；AV-04 给它加签名有效期，用于删除 |
| `KvcatState.store` 是唯一的写出口；数据桶删除前先问 `deletes_allowed()` | CP-10、CP-12（catalog 分册 G-8） | AV-03 把前者换成 `LeasedStore`；AV-04 实现后者 |
| `Env`（墙钟、`boot_ms`、随机数、`spawn`、`spawn_isolated`、`cpu`） | CP-10，签名见 EN-20 | 租约、围栏、隔离只经它取时间与派生任务，EN-20 才能仿真 |
| `Budget::server_share(now)` 返回 grant、offer、读者数、是否新鲜 | DP-07 提供 | DP-08 合成 `b_admit` |
| `persist2` 的段编解码、`NsIo::append`、`FrozenSeg` | CP-10 | AV-04 在 `append` 内补两次租约检查；AV-07、AV-12 共用 |
| `load_ns`（返回 `last_seq`、下一 `wal_id`、前段 crc、MANIFEST 与其 ETag）、`recover`、`apply_segment`、`apply`、`safe_seq` | CP-11 | AV-04 围栏、AV-07 跟读、AV-12 恢复；全仓只有这一份重放实现 |
| PURGE 记录落盘之前，该键留在隔离表，对 claim 答 `busy`；接管后重放的发布接受并做一次 HEAD 复核 | CP-12 | AV-04 证明“接管后不会删掉重新写入的对象”、AV-07 的“重放后丢失 0”需要它 |
| `ListOpts`（`delimiter` 等）、`ListEntry.last_modified` | CP-13 | AV-07 发现 ns；AV-12 在其上增加 `metadata` |

## 2. 工作项设计

### AV-01 注册握手 v1：桶绑定校验与权威配置

**目标与关联问题**：RC-66。错桶实例注册得到 409 并停止读写；kvcat 下发权威配置，引擎据此发现单侧错配的 `temp_bucket`。

**现状**
- `KvcatState::register`（`crates/kvs3-kvcat/src/state.rs:2036-2101`）先 `ensure_ns` 再校验，被拒的注册也会留下一个空 ns；桶校验读错位置。现有单测把 `bucket` 塞进 `fields`（`crates/kvs3-kvcat/src/state.rs:3313-3333`），所以一直是绿的。
- 引擎 409 时置 `miss_only`（`crates/kvs3-engine/src/lib.rs:1944-1951`），但它是单个布尔量：`initial_init` 在 `none_hash_mismatch` 为真时会把它清掉（`crates/kvs3-engine/src/lib.rs:2100-2103`），等于放行刚被拒绝的实例。被拒后也没有重试，修好 kvcat 仍要重启 vLLM。

**设计**

1. `Descriptor` 增加顶层 `bucket`，`#[serde(default, skip_serializing_if = "String::is_empty")]`。不进入 `fields`，`ns_id_from_fields`（`crates/kvs3-common/src/ns.rs:51`）与 `diff_fields` 都不读它。HEAD kvcat 读回 R5.0 状态时忽略该键。
2. `RegisterRequest`、`RegisterResponse` 按 §3.4 增加字段；两者派生 `Default`，全部新字段 `serde(default)`。`boot_id` 在引擎构造时取 64 位系统随机数，本项起随注册发送，DP-07、DP-11 沿用，据它判重在 AV-09。

```rust
// crates/kvs3-common/src/proto.rs
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Authority {
    pub bucket: String, pub temp_bucket: String, pub meta_bucket: String,
    pub temp_ttl_s: u64, pub grace_s: u64, pub temp_grace_s: u64,
    pub row_bytes: u64,          // 0 = 未知
    pub state_format: String,    // "v1" | "shadow" | "v2"
}

// crates/kvs3-kvcat/src/state.rs
pub fn register(&self, ns: &str, req: &RegisterRequest, d: &Descriptor) -> RegisterResponse {
    let auth = self.authority();
    let reject = |f: &str| RegisterResponse {
        status: "mismatch".into(), fields: vec![f.into()], authority: Some(auth.clone()), ..Default::default()
    };
    if d.ns_id != ns { return reject("ns_id"); }
    let declared = if d.bucket.is_empty() {
        d.fields.get("bucket").and_then(|v| v.as_str()).unwrap_or("")   // 保留旧位置，兼容手工客户端
    } else { d.bucket.as_str() };
    if !declared.is_empty() && declared != self.cfg.s3_bucket { return reject("bucket"); }
    self.ensure_ns(ns);          // 全部静态校验通过后才建 ns
    /* 其余沿用现有 descriptor 比对；成功与失败都带 authority 与 caps */
}
```

3. 引擎把 `miss_only: AtomicBool` 换成原因位图 `block: AtomicU32`（与 CS-01 共用，先合入者建立）：`NONE_HASH=1`、`DESCRIPTOR=2`、`BUCKET=4`、`DUPLICATE=8`（AV-09 用）。读写就绪判断改为 `!= 0`，各处只清自己的位。另设 `write_block: AtomicU32`，`TEMP_BUCKET=1`，只挡写。
4. 引擎收到响应后的动作：

| 响应 | 动作 |
|---|---|
| 200 | 清 `DESCRIPTOR`、`BUCKET`、`DUPLICATE`；若带 `authority` 且 `temp_bucket` 与本地不一致（空串视为“同主桶”），置 `TEMP_BUCKET` 并 `record_config_error`；`meta_bucket` 不一致只告警（仅影响 kvcat 不可达时读 `snap-latest`） |
| 409 | 按 `fields` 置位，计数加一，日志打印双方的桶名 |
| 其他 | 沿用现有回退（`crates/kvs3-engine/src/lib.rs:1952-2005`） |

5. 有拒绝位时，心跳循环每 60 s（±20%）重新注册一次，成功即自动恢复。
6. 引擎注册前会先取快照（`crates/kvs3-engine/src/lib.rs:2084-2087`），`snapshot`、`delta` 仍会隐式建出空 ns；这条路径由 SE-02 的 `strict_ns` 收口，本项不改。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/ns.rs` | `Descriptor` | 顶层 `bucket`；`new()` 置空 |
| `crates/kvs3-common/src/proto.rs` | `RegisterRequest`、`RegisterResponse`、`Authority` | 增加可选字段 |
| `crates/kvs3-kvcat/src/state.rs`、`api.rs` | `register`、`authority()` | 校验前移；传入整个请求 |
| `crates/kvs3-engine/src/lib.rs` | `register_descriptor_for`、`initial_init`、`attempt_switch`、`verify_nonehash`、`is_read_ready`、`write_gate_ready`、`stats_map` | 原因位图、权威比对、周期重注册 |
| `crates/kvs3-engine/src/metrics.rs`、`python/kvs3/metrics.py`、`python/kvs3/vllm_tier.py` | `register_rejected` 计数 | 引擎以 `register_rejected:{reason}` 导出，Python 与 `verify_fail:` 同样按差值上报 |

**配置、指标、日志**：无新配置。指标 `register_rejected_total{reason}`，`reason` 取 `bucket`、`descriptor`、`ns_id`、`duplicate_instance`。日志事件 `register_rejected`，字段 `ns`、`fields`、`want_bucket`、`got_bucket`。

**兼容、开关与回滚**：HEAD 引擎早已发送顶层 `bucket`，升级 kvcat 即受保护；它忽略响应里的新字段。新引擎对 HEAD kvcat 收不到 `authority`，跳过比对。无开关，回滚即换回旧二进制。
部署影响：5 个模板指向同一 `catalog_url` 却涉及 4 个桶，升级后第二个模型会得到 409。AV-08 之前每个桶须有自己的 kvcat 端口，写入 `docs/install-deploy.md`。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| AV01-C1 | contract | 经 HTTP 注册，描述符顶层 `bucket="other"` | 409、`fields=["bucket"]`、`namespaces` 不增加；**HEAD 上返回 200，变红** |
| AV01-C2 | contract | HEAD 的请求体（无新字段） | 200；响应能被 HEAD 的结构反序列化 |
| AV01-E1 | engine | fake kvcat 返回 409，随后预置 `none_hash_mismatch` 并完成初始化 | `miss_only` 仍为 1；`submit_put` 全部 `SKIPPED`；**HEAD 上被清零，变红** |
| AV01-E2 | engine | 409 后改为 200，把重注册周期缩到 200 ms | 自动恢复可读可写 |
| AV01-E3 | engine | `authority.temp_bucket` 与本地不同 | 读正常、写跳过、`config_error` 加一（CS-04 合入后写入改为按 durable 进主桶，本条的写断言随其翻转 PR 改写） |

**验收标准**：上表全部通过；权威字段齐全；桶不一致时数据桶的 PUT 次数为 0（mocks3 统计）。

**任务拆分**：① 协议、`Descriptor` 与 kvcat 侧 0.4 天；② 引擎原因位图与比对 0.4 天；③ 用例与文档 0.2 天。合计 1 天。

**风险**：有人用自定义客户端把 `bucket` 写错但一直“能用”，升级后变成 409。处理：先看 `register_rejected_total`，再改其配置。

### DP-07 读份额 offer 与舰队 GET 许可

**目标与关联问题**：RC-01（服务端半边）、RC-39、RC-80（读侧）。空闲链路上单个有负载实例的 offer 等于整条链路；全舰队在途 GET ≤56；心跳不再取全局写锁。支撑 KPI-02、KPI-07、KPI-45。

**现状**：`KvcatState::heartbeat`（`crates/kvs3-kvcat/src/state.rs:2103-2207`）每次取 `namespaces` 写锁更新活跃时间（`crates/kvs3-kvcat/src/state.rs:2119`），再持 `instances` 写锁重算本 ns 全部份额；`read_demand_shares` 内 `active.contains` 使其为 O(N²)（`crates/kvs3-kvcat/src/shares.rs:115`）。引擎侧并发由固定信号量控制（`crates/kvs3-engine/src/get.rs:382`、`crates/kvs3-engine/src/get.rs:930`）。

**设计**

**（1）仲裁器**。新结构 `Arbiter` 独占一把 `Mutex`，不与 `namespaces` 嵌套；心跳处理只碰它与 `NsMeta` 的原子量。`now` 取进程内单调毫秒（CP-10 之后改经 `Env::boot_ms`），不用墙钟：墙钟回拨会使 `now − calc_ms` 下溢，前跳会让全部成员同时“失联”。

```rust
// crates/kvs3-kvcat/src/shares.rs（新增；weighted_max_min、jain 保留）
pub struct Member {
    ns: Arc<str>, last_ms: u64, row_bytes: u64,
    boot: String, hb_seq: u64,      // 识别迟到的旧心跳
    demand: f64,                    // max(上报需求, 积压字节/1 s, 实际速率)，B/s
    weight: f64, write_demand: f64, write_weight: f64, ema: f64,
    grant: f64, offer: f64, write_grant: f64,
    get: LedgerRow, put: LedgerRow, // put 由 AV-11 启用
}
#[derive(Default)]
pub struct LedgerRow { need: u32, cap: u32, held: Option<u32>, committed: u32 }
pub struct Arbiter {
    cfg: ArbCfg,                    // link、write_rate、get_total、put_total
    members: HashMap<Arc<str>, Member>,
    calc_ms: u64, dirty: bool, born_ms: u64, round: Round,
}
impl Arbiter {
    pub fn on_heartbeat(&mut self, h: &HbIn, now: u64) -> HbOut {
        if self.is_stale(h) { return self.output(h.id, now); } // 同一 boot、hb_seq 不增：不改账面，按 committed 应答
        self.upsert(h, now);                                   // 需求变化 ≥2 倍、出现或消失时置 dirty
        if now - self.calc_ms >= 1000 || (self.dirty && now - self.calc_ms >= 20) { self.recalc(now); }
        self.settle_permits(h.id, now);                        // （3）的账本：每次心跳都算，不受 20 ms 限制
        self.output(h.id, now)
    }
}
```

`recalc` 删除 6 s 无心跳的成员，跨全部 ns 计算 `grant`（沿用 `read_demand_shares`，`contains` 换成布尔掩码）、`write_grant` 与 `offer`。它最多每 20 ms 跑一次；100 成员时 offer 部分约 60 µs（模型，JS），整个 `recalc` 目标 ≤100 µs【待实测，EN-07】。许可账本不受这个间隔限制，每次心跳都算（O(N) 整数循环），否则新读者会拿到上一次的旧结果。
实例级开关（`set_flags`）从 `Instance` 移到单独的 `flags: HashMap<实例, (读, 写, 最后心跳)>`，清理时限仍为 HEAD 的 300 s：若跟着成员表走，被隔离的实例停 6 s 心跳就会重新放开。AV-10 再换成持久规则。

**（2）offer**：假设本实例需求无限、其余按上报需求时的加权最大最小份额。令断点 t=d/w 升序排列，`pd` 为需求前缀和、`sw` 为权重后缀和，水位函数 `f_i(θ)=Σmin(d_j,w_jθ)+max(0,w_iθ−d_i)` 单调，逐实例二分即可，总计 O(N log N)：

```rust
pub fn read_offers(d: &[f64], w: &[f64], cap: f64) -> Vec<f64> {
    let mut idx: Vec<usize> = (0..d.len()).filter(|&i| w[i] > 0.0).collect();
    idx.sort_by(|&a, &b| (d[a] / w[a]).total_cmp(&(d[b] / w[b])));
    let m = idx.len();
    let t: Vec<f64> = idx.iter().map(|&i| d[i] / w[i]).collect();
    let (mut pd, mut sw) = (vec![0.0; m + 1], vec![0.0; m + 1]);
    for k in 0..m { pd[k + 1] = pd[k] + d[idx[k]]; }
    for k in (0..m).rev() { sw[k] = sw[k + 1] + w[idx[k]]; }
    let mut out = vec![0.0; d.len()];
    if cap <= 0.0 { return out; }
    for p in 0..m {
        let i = idx[p];
        let f = |k: usize| pd[k] + t[k] * sw[k] + (w[i] * t[k] - d[i]).max(0.0);
        let (mut k, mut hi) = (0, m);                          // 二分：首个 f(k) > cap 的下标
        while k < hi { let mid = (k + hi) / 2; if f(mid) > cap { hi = mid } else { k = mid + 1 } }
        let theta = if p < k { (cap - pd[k] + d[i]) / (sw[k] + w[i]) } else { (cap - pd[k]) / sw[k] };
        out[i] = w[i] * theta;
    }
    out
}
```

性质：满需求实例的 offer 等于其最大最小份额；空闲实例的 offer 是“若现在开始读能拿到多少”，各实例 offer 之和可以大于链路，只用于准入判断。

**（3）GET 许可账本**。整数分配 `alloc(needs, budget)`：每个有积压的实例先给 `min(need, 2)`，余量按最大最小原则补到各自 `need`；`need = min(⌈积压字节 ÷ 行大小⌉, cap)`。积压指全部未完成读作业的剩余字节，**含在途行**：只算排队部分时，作业收尾阶段的 `need` 会小于在途数，许可被提前收走，剩余的行要等在途数降下来才能发出。`cap` 是引擎上报的“此刻最多用得上多少”（`get_permits_cap`＝本地上限与 DP-06 拥塞窗口的较小者）。读者数 ×2 超过总额时，每 1 s 按环形次序选 `总额÷2` 个各给 2，其余给 0。
“总和恒 ≤56”不能靠直接下发目标值实现：增加的一方会早于减少的一方生效。规则是**先收后放**，前提是引擎在请求中回报自己此刻最多占用多少（`get_permits_held`），并给心跳编号（`hb_seq`，均见契约变更 1）。编号不可省：客户端 1 s 超时后会换连接重发，服务端卡顿时旧请求可能在新请求之后才被处理，按旧值改账就会少记占用。
`cap` 同样不可省。一个加载作业通常有几百行，没有 `cap` 时唯一的读者会被记上全部 56 个，而它本地上限只有 32；第二个读者须等它下一次心跳（≤300 ms）才拿得到许可，2 实例时首个许可的 p90 为 279 ms，有 `cap` 时为 4 ms（模型）。拥塞窗口收缩后用不上的额度也靠它让给别人。

```text
收到实例 i 的心跳：
  committed[i] := held[i]                         # 引擎已处理完上一个响应，这是它此刻的真实上界
  need[i] := min(⌈积压 ÷ 行大小⌉, cap[i])          # 旧引擎不带 cap 时按 56
  budget := 56；读者 ≥2 时改为 min(56, max(48, 2×读者数))   # 留 8 个给新到的读者，不必等别人归还
  target := alloc(...)[i]
  若 target ≤ committed[i]：give := target        # 收缩立即下发，账面等下次回报再减
  否则：give := committed[i] + min(target − committed[i], 56 − Σ committed)
  committed[i] := max(held[i], give)
```

响应丢失时账面只会偏大，不会超发。成员 6 s 无心跳才释放其账面（引擎侧 5 s 即 `share_ttl_s` 后转入退化口径，见（4））。账面之外只有两种情形会短暂多占：（4）的 50 ms 兜底，模型中在途最多 61；个别实例单独与 kvcat 失联，最多再多 `56÷读者数`。超过服务端 64 个许可的请求先排队 5 s（ADR-05），不会立即失败。48 路时单对象平均 88 ms（推导：48×20 MiB÷11.5 GB/s），足以压满链路。
kvcat 刚启动或刚接管时不知道别人占用多少：前 5 s 内已有持有量的实例只保不增，新读者各给 2，合计不超过 8（56＋8＝64，不越过服务端许可）。自身停顿后恢复也按此处理：后台每 500 ms 记一次时刻（DP-11 的撤销任务也用它），处理心跳时发现它已落后 1.5 s 以上，说明进程刚被暂停过，于是重新计这 5 s，并把全部成员的 6 s 清理时限从此刻起算；否则首个心跳会把其余成员当作失联，把整份额度发给一个实例。

**（4）引擎侧**。`PermitGate` 取代 `get_sem`。不用 tokio 的 `Semaphore`：下游 crate 以 `--cfg loom` 构建时，它内部仍是标准库原语（核对 tokio 1.55.0 源码），loom 看不到它的交错。自写的状态机只有一把锁和一个先进先出队列，只有队首能拿到许可：

```rust
// crates/kvs3-sync/src/gate.rs（新增；Lock 见 data-plane 分册 1.4，由 shim 的 Mutex 构成，先合入者建立）
pub struct PermitGate { st: Lock<St> }
struct St { limit: u32, in_use: u32, next_id: u64, q: VecDeque<(u64, Waker)> }
impl St {
    fn kick(&self) -> Option<Waker> {                              // 有余量时取队首的 Waker，放锁后再唤醒
        if self.in_use < self.limit { self.q.front().map(|e| e.1.clone()) } else { None }
    }
}
fn wake(w: Option<Waker>) { if let Some(w) = w { w.wake() } }
impl PermitGate {
    pub fn acquire(&self) -> Acquire<'_> { Acquire { gate: self, id: None } }               // 与 HEAD 的 Semaphore::acquire 同形
    pub fn set_limit(&self, n: u32) { let w = { let mut s = self.st.lock(); s.limit = n; s.kick() }; wake(w) }
    pub fn held(&self) -> u32 { let s = self.st.lock(); s.limit.max(s.in_use) }             // 回报给 kvcat 的占用上界
}
pub struct GateGuard<'a> { gate: &'a PermitGate }
pub struct Acquire<'a> { gate: &'a PermitGate, id: Option<u64> }   // id：已排队时的队位
impl<'a> Future for Acquire<'a> {
    type Output = GateGuard<'a>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<GateGuard<'a>> {
        let gate = self.gate;
        let mut s = gate.st.lock();
        let head = match self.id { None => s.q.is_empty(), Some(id) => s.q.front().is_some_and(|e| e.0 == id) };
        if head && s.in_use < s.limit {
            if self.id.take().is_some() { s.q.pop_front(); }
            s.in_use += 1;
            let w = s.kick(); drop(s); wake(w);                    // 仍有余量：接力唤醒下一个
            return Poll::Ready(GateGuard { gate });
        }
        if let Some(id) = self.id {
            if let Some(e) = s.q.iter_mut().find(|e| e.0 == id) { e.1.clone_from(cx.waker()); }
        } else {
            let id = s.next_id; s.next_id += 1;
            s.q.push_back((id, cx.waker().clone())); self.id = Some(id);
        }
        Poll::Pending
    }
}
impl Drop for Acquire<'_> {                                        // 排队中被取消：让出队位，并把可能已收到的唤醒转给下一个
    fn drop(&mut self) {
        let Some(id) = self.id else { return };
        let w = { let mut s = self.gate.st.lock(); s.q.retain(|e| e.0 != id); s.kick() };
        wake(w)
    }
}
impl Drop for GateGuard<'_> {
    fn drop(&mut self) { let w = { let mut s = self.gate.st.lock(); s.in_use -= 1; s.kick() }; wake(w) }
}
```

上限下调时不收回已借出的许可，等归还时自然降到新值。
心跳节拍 `HbPacer`：有积压或 `held > limit` 时 250 ms，否则 1 s，均加 ±20% 抖动；有积压却只拿到 0、且读者 ≤28 时 100 ms 后再问。同一时刻只有一个心跳在途，单次超时 1 s（现为 5 s，`crates/kvs3-engine/src/kvcat_client.rs:11`）。另有两类事件触发，全部合计 ≤10 次/s，额度不足时先推迟“变化”类：
- **开始读**（积压由 0 变正，来自 `enqueue_get`，`crates/kvs3-engine/src/lib.rs:3456`）：立即发送。
- **变化**（需求变化 ≥2 倍，或空闲满 100 ms 主动归还，此时先 `set_limit(0)`）：≤20 ms 内发送。

许可的生效值：

| 情形 | 上限 |
|---|---|
| 响应带 `get_permits=Some(p)` | `min(max_inflight_reads, p, 拥塞窗口)`；`p=0` 且心跳时已有积压＝暂无额度或本轮轮空 |
| 开始读后 50 ms 仍无应答（从 `enqueue_get` 起算，含等待上一个在途心跳的时间），且最后已知读者 ≤28 | 暂按 2（超过 28 时本就轮转，兜底会使在途升到 68，模型） |
| 5 s 未收到心跳响应 | `clamp(56 ÷ 最后已知读者数, 2, max_inflight_reads)`；从未连上时除以 `fleet_size` |
| 响应无该字段（HEAD kvcat）或 `get_permits_total=0` | 不设舰队上限：`read_exec=v1` 用 `max_inflight_reads`，v2 按 `b_share` 换算（DP-03 第 6 条） |

带宽份额写入 `Budget`：`offer`、`offer_at_ms`、`readers`。kvcat 失联时 `server_share` 返回 `link ÷ max(1, readers)`，从未连上时返回 `link ÷ fleet_size`（ADR-04）。

**（5）`NsMeta`**。`RwLock<HashMap<Arc<str>, Arc<NsMeta>>>`，只在 ns 增删时写；与 CP-07 用的是同一类型，先合入者建立，CP-07 再加 `seq`、`floor`、计数等字段。本项的字段：`row_bytes`、`last_active_ms`、`read_enabled`、`write_enabled`（全部原子量）与 `wake`（DP-11）。`row_bytes` 取注册请求的同名字段；HEAD 引擎不带时取首个被接受的发布的 `len`，两者都没有则按 16 MiB。描述符的 `worker_kv_bytes_per_block` 是单个 worker 的字节数（`python/kvs3/namespace.py:68-86`、`vllm-0.35.0:vllm/v1/kv_offload/config.py:120-121`），TP8 时只有行大小的 1/8，不能代用。`gc_tick` 把活跃时间并回 `NsState::touch`，并把水位结果写到 `write_enabled`。心跳遇到未知 ns 不再创建它。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/shares.rs` | `read_offers`、`alloc`、`Arbiter`、`read_demand_shares` | 新增；去 O(N²) |
| `crates/kvs3-kvcat/src/state.rs` | `KvcatState`、`heartbeat`、`set_flags`、`NsMeta` | `instances` 表并入 `Arbiter`，开关表单列；心跳不取 `namespaces` 锁 |
| `crates/kvs3-kvcat/src/gc.rs` | `gc_tick`、`reclaim_namespaces` | 从 `NsMeta` 读活跃时间，写 `write_enabled` |
| `crates/kvs3-common/src/proto.rs` | `HeartbeatRequest`、`HeartbeatResponse` | §3.4 字段及契约变更 1、2 |
| `crates/kvs3-sync/src/gate.rs`、`shim.rs` | `PermitGate` | 新增；`shim` 补出 `Mutex`，供 `Lock<T>` 使用 |
| `crates/kvs3-engine/src/budget.rs` | `HbPacer`、`server_share` | 新增 |
| `crates/kvs3-engine/src/get.rs`、`lib.rs` | `get_sem` 两处取用、`heartbeat_loop`、`enqueue_get` | 换成 `PermitGate`；事件触发 |

**配置、指标、日志**
- kvcat `features.get_permits_total`：整数 0 或 2–1,024，默认 56；0＝不下发。同机有 K 个 kvcat 时各设 `56/K`，由 `kvs3 doctor` 核对总和。
- 指标：kvcat `read_offer_bytes_per_s{instance}`、`permits{op="get",kind}`（`total`、`committed`、`readers`）；tier `read_permits{kind}`、`admit_bandwidth_bytes_per_s{kind}` 的 `grant` 与 `offer` 两个取值。
- 日志：`permits_rebalance`（读者数变化时一条）、`permits_fallback`（引擎进入退化口径）。

**兼容、开关与回滚**：HEAD 引擎不带 `get_permits_held`，按“不受控”处理：继续得到 `read_grant`，不进账本；混跑期总和承诺不成立，靠先升级读流量大的实例缩短窗口。offer 只有 `admission_bw=v2` 的引擎使用。回滚：`get_permits_total=0`。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP07-U1 | unit | 固定种子随机需求与权重 20,000 组，对照二分 | 相对误差 <1e-9 |
| DP07-U2 | unit | 8 实例 1 个满需求；N 个同时满需求 | 前者 offer ＝链路；后者各为 `link/N`、和 ≤链路 |
| DP07-U3 | unit | 两个 ns 各一个满需求实例 | `read_grant` 之和 ≤链路；**HEAD 上为 2 倍，变红** |
| DP07-U4 | unit | 账本随机模型：丢响应、旧心跳迟到、实例死亡 | 任意时刻 Σ`held` ≤56；去掉 `hb_seq` 判断后必须越界；无丢包且读者集合不变时 1 s 内收敛到 target |
| DP07-U5 | unit | 墙钟回拨 1 h、前跳 1 h；整个进程停顿 10 s 后恢复；对一实例关写后停心跳 60 s 再恢复 | 前两者成员表与分配不变；停顿恢复后其余成员的账面仍在，首个心跳不增发；最后者仍为关写 |
| DP07-C1 | contract | HEAD 的 `HeartbeatWire` 解析新响应；新引擎连 HEAD kvcat | 前者忽略新字段；后者 `PermitGate` 上限为 `max_inflight_reads` |
| DP07-L1 | loom | 取得、归还、排队中取消、`set_limit` 并发 | 只在 `in_use<limit` 时借出；有余量时队首必被唤醒；去掉接力唤醒或取消时的转交，用例必须失败 |
| DP07-E1 | engine | fake kvcat 先给 28、再给 2，期间保持 28 路在途 | 不取消在途；`held` 单调降到 2；不再新增 |
| DP07-E2 | e2e | 8 引擎＋真实 kvcat，1 个提交 512 行读作业 | offer ≥0.9 倍链路；首个许可 ≤50 ms |
| DP07-E3 | e2e | 一个实例持续读，另一个反复“空闲→开始读”200 次 | 后者首个许可 p90 ≤50 ms；去掉 `get_permits_cap` 后约 280 ms |
| DP07-P1 | perf | EN-07 负载器，100 实例 4 Hz | 处理时间 p99 ≤1 ms；期间另一线程持 `namespaces` 写锁 200 ms，心跳 p99 不变 |

**验收标准**：上表通过；GN-03 中 16 实例压满时 RustFS 503 与降级准入次数为 0（KPI-02、KPI-45）。

**任务拆分**：① `read_offers`、`alloc` 与随机模型 1 天；② `Arbiter`、`NsMeta`、心跳改造 1 天；③ `PermitGate`、`HbPacer` 与 loom 1 天；④ e2e 与 100 实例基准 0.5 天。合计 3.5 天。

**风险**：控制往返叠加在读起步上。空闲实例每次开始读要等一次心跳往返，中位数约 3 ms（模型）；应答迟到由 50 ms 兜底限损。应答及时但额度已被占满时要等别人归还，16 个实例持续争用时 p90 约 0.1 s（模型）；读者超过 28 个后按秒轮转，这部分等待不计入首字节预算（ADR-03），由停止规则决定是否改为重算。

### DP-11 claim 归属与失联撤销、分批发布、delta 长轮询

**目标与关联问题**：RC-03（服务端与写入方半边，等待上界由 DP-10 负责）。写入方被杀后 claim ≤5 s 撤销；有等待者时发布到可见 p99 ≤300 ms，无等待者 ≤2 s（KPI-25、KPI-46）。

**现状**
- `Claim` 只有 owner 与到期时刻（`crates/kvs3-kvcat/src/state.rs:162-166`），TTL ≥60 s（`crates/kvs3-engine/src/put.rs:1224`）；重启后的实例换了 ID，自己的旧 claim 也得等到期。
- `delta` 在 `namespaces` 读锁内克隆、过滤、排序全部 claim（`crates/kvs3-kvcat/src/state.rs:1783-1795`）；引擎每次整表替换（`crates/kvs3-engine/src/presence.rs:503-518`），期间持 presence 写锁，挡住 lookup。
- 一个作业的全部行传完才入发布队列；引擎固定 1 Hz 轮询（`crates/kvs3-engine/src/lib.rs:2516-2521`）。

**设计**

**（1）`ClaimTable`**，按批保存，替换 `NsState.claims`（持久化仍写空表，见 §3.2（5））：

```rust
// crates/kvs3-kvcat/src/claims.rs（新增）
pub struct ClaimBatch {
    owner: Arc<str>, boot: String, granted_ms: u64, exp_ms: u64, est_ms: u64,   // est_ms=0：未知
    keys: Vec<String>, open: Vec<u64>, n_open: u32,        // keys 为请求中的全部键，保持次序；open 只对授予且未完成的置位
    n_granted: u32,
}
#[derive(Default)]
pub struct ClaimTable {
    batches: HashMap<u32, ClaimBatch>, next_id: u32,
    by_key: HashMap<String, (u32, u32)>,                   // 键 -> (批, 下标)
    by_owner: HashMap<Arc<str>, Vec<u32>>,
    ver: u64, gone_ver: u64,                               // gone_ver：未发布即消失（释放、撤销、到期）时加一
    segs: Option<(u64, Arc<Vec<SegDue>>)>,                 // 在途段缓存；SegDue 存绝对时刻 due_ms、exp_ms，编码时才换算
}
impl ClaimTable {
    pub fn grant(&mut self, req: &ClaimRequest, present: impl Fn(&str) -> Option<&'static str>, now: u64) -> Vec<&'static str>;
    pub fn on_published(&mut self, key: &str);
    pub fn release(&mut self, owner: &str, keys: &[String]) -> u64;
    pub fn revoke(&mut self, owner: &str, boot: Option<&str>) -> u64;   // O(该 owner 的 claim 数)
    pub fn expire(&mut self, now: u64) -> u64;
}
```

`ttl_s` 夹取到 1–600；时刻同 DP-07，取进程内单调毫秒（claim 不持久化，无须墙钟）。同一 owner 对自己已持有的键再次 claim 仍答 `granted`（DP-14 会重试），`grant` 先清掉旧批里的位再记入新批，使一个键只属于一批，否则发布后旧批仍把它报成在途。键类型在 CP-09 换成 `KeyId` 时只改这一处。

**（2）失联撤销**。后台任务每 500 ms：先在 `Arbiter` 锁内取出在世集合（最近 4 s 内有心跳的实例）并放锁；再逐 ns 以读锁查 `by_owner`，有“不在世且该批授予已满 4 s”的 owner 时才取写锁调用 `revoke`。按“不在世”而不是“刚失联”判断，成员表已先行清理时也不会漏。最坏 4＋0.5＝4.5 s。两把锁不嵌套。距上一轮超过 1 s（kvcat 自身被暂停或过载）时，从此刻起重新计 4 s，否则恢复后的第一轮会撤销全舰队的 claim。
误撤（写入方仍活着但控制面卡顿 4 s）是安全的：其后续发布在无人重新 claim 时照常接受；若已被别人 claim，则本次发布被跳过，两边上传的是同键同内容，只浪费一次写。

**（3）按段下发，并带 ETA**（契约变更 2）。段＝同一批内、请求中相邻、同一组号、都在途的一串行。DP-10 只对首个 tentative 键判断等待，但要知道等到的是 1 行还是 128 行，所以每段下发一条：

| 字段 | 含义 |
|---|---|
| `key`、`eta_ms`、`owner16` | 首行的键、预计剩余时间、写入方；引擎据 `owner16` 丢弃自己的条目 |
| `rows`、`last16`、`last_eta_ms` | 行数、末行键的前 16 位十六进制、末行预计剩余时间 |

带 `instance` 参数的请求（R5.1 起的引擎）得到分段表，条数约等于活跃写作业数；不带的（HEAD）仍逐键得到全部，保持其语义。请求中未授予的行（已存在、他人在写）不置 `open`，段在此断开，不会把它们算进行数。多组模型的各组在同一作业里前后排列，按组号断开后每组各有自己的段首。

```text
due(行) = granted_ms + est_ms × (该行在已授予行中的序号) / n_granted        # 序号从 1 起
eta_ms  = due > now ? due − now : max(1, now − due)      # 已超期则按“还要再等同样久”估计；est_ms=0 时下发 0＝未知
```

段表缓存为 `Arc<Vec<SegDue>>`，`ver` 变化且距上次 ≥20 ms 才重建，所有请求共用。缓存里只放绝对时刻，`eta_ms`、`ttl_ms` 在编码时按当前时刻换算：一个作业上传十几秒，其间可能没有任何变更，若缓存换算后的值，读取方会反复拿到同一个过时的 ETA。
写入方的 `est_ms = clamp(字节 ÷ max(近 10 s PUT 速率, 50 MB/s), 50, ttl_s×1000)`，尚无样本时用写授予速率。

**（4）分批发布**。`perform_uploads`（`crates/kvs3-engine/src/put.rs:1078-1208`）在 sync 模式下每行 PUT 成功即调用 `enqueue_publish_row`，并把该行从待释放表中去掉；`publish_loop`（`crates/kvs3-engine/src/lib.rs:3031-3078`）攒满 32 行或首行满 50 ms 后发送。失败重试、去重与有界队列沿用现有实现。
advisory 模式仍等 claim 结果确定后整批发布。入队前比对 `job.ns_id` 与当前 ns，不同则计入 `dropped_publish_stale_ns`。

**（5）delta 长轮询**。每个 ns 一个 `tokio::sync::watch::Sender<WakeVer{seq, gone, timeline}>`；`publish`、`release`、撤销、到期、墓碑在放锁后以 `send_modify` 更新它，三个字段各取较大者。不能直接覆盖：两个发布者放锁后的通知次序可能与 seq 相反，较小的 seq 盖住较大的，等待者就会白等到超时。处理函数：

```rust
let mut rx = meta.wake.subscribe();                 // 先订阅再读，不丢唤醒
let (gone0, tl0) = { let v = rx.borrow_and_update(); (v.gone, v.timeline) };
let d = state.delta(&ns, since, &who)?;
if wait_ms == 0 || d.seq > since { return ok(d); }
let Some(_slot) = polls.enter(&who.instance) else { return ok(d) };   // 每实例 1 个、全局 256 个，超出即退化为普通轮询
let end = Instant::now() + Duration::from_millis(wait_ms.min(1000));
loop {
    tokio::select! {
        r = rx.changed() => { if r.is_err() { break } }
        _ = tokio::time::sleep_until(end) => break,
        _ = shutdown.changed() => break,            // 关停时立即返回，不拖慢切换
    }
    let v = *rx.borrow_and_update();
    if v.seq > since || v.gone != gone0 || v.timeline != tl0 {
        tokio::time::sleep_until(end.min(Instant::now() + COALESCE)).await;   // 100 ms 合并窗口
        break;
    }
}
ok(state.delta(&ns, since, &who)?)
```

客户端断开时 future 被丢弃，槽位随之释放。进入等待前先归还 CP-07 的并发许可，等待期间只占这里的名额。
同一 `(ns, since, seq, ver, 是否分段, 当前时刻÷50 ms)` 的响应字节缓存最近 8 份，100 个引擎同时醒来时至多编码两次，ETA 误差 ≤50 ms。

**（6）引擎 delta 循环**。`tentative_probe`（DP-10）返回的行数 >0 时置 `tent_interest_until = now+500 ms` 并唤醒循环。有兴趣期间 `wait_ms=1000` 且返回后立即再发，否则 1 s ±20% 发普通轮询。连续两次失败即清空本地 tentative 表。新表在锁外建好后再换入，写锁只做一次指针交换。

时延预算（推导）：攒批 50＋发布往返 2＋合并 100＋应答与应用 5 ≈157 ms，对 300 ms 留近一倍余量。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/claims.rs` | `ClaimTable` | 新增 |
| `crates/kvs3-kvcat/src/state.rs` | `claim`、`publish`、`release_claims`、`delta` | 改用 `ClaimTable`；返回 `seq`；更新 `wake` |
| `crates/kvs3-kvcat/src/gc.rs`、`main.rs` | claim 清理处（`crates/kvs3-kvcat/src/gc.rs:560`）、新任务 `claim_reaper` | 到期与失联统一处理 |
| `crates/kvs3-kvcat/src/api.rs` | `delta` 处理函数 | 长轮询与响应缓存 |
| `crates/kvs3-common/src/proto.rs` | `ClaimRequest`、`TentativeKey`、`PublishResponse` | §3.4 字段 |
| `crates/kvs3-engine/src/put.rs`、`lib.rs`、`presence.rs`、`kvcat_client.rs` | `run_put_job`、`perform_uploads`、`publish_loop`、`delta_loop`、`set_tentative_kids` | 逐行入队、`est_ms`、长轮询、ETA |

**配置、指标、日志**：无新配置键。`permits{op="long_poll",kind="in_use"}`；日志事件 `claims_revoked`（`instance_id`、`boot_id`、条数、原因 `lost`、`new_boot`、`expired`）。

**兼容、开关与回滚**：HEAD 引擎不带 `wait_ms`、`instance`，行为不变（claim 撤销对它同样有利）。新引擎对 HEAD kvcat：未在注册响应中见到能力 `long_poll` 就不发 `wait_ms`，`eta_ms` 恒为 0，DP-10 按“未知即不等待”处理。
客户端不等待由 `tentative_wait_ms=0` 实现，此时也不会产生长轮询。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP11-U1 | unit | 随机授予（含未授予行、两个组号、同一 owner 重复授予）、乱序发布、释放、撤销、到期 | `by_key`、`by_owner`、位图、`n_open` 一致；分段等于暴力扫描结果，且读取方按段推算的行数从不高估 |
| DP11-U2 | unit | 实例停止心跳 4.5 s | 其 claim 全部撤销，另一实例立即 `granted`；**HEAD 上 60 s 内为 `busy`，变红** |
| DP11-U3 | unit | 一批 `est_ms`=10 s，其间无任何变更，每 500 ms 取一次段表 | `eta_ms` 逐次减少 500±50；超期后按上式增大；`ttl_ms` 同步减少 |
| DP11-C1 | contract | 同一 `since` 开 100 个长轮询，发布一行 | 全部在 ≤150 ms 返回且含该行；编码次数 ≤2；进程 RSS 增量 ≤6.4 MB |
| DP11-C2 | contract | 两个发布者并发、订阅与发布交错 10,000 次 | 无一次等满 1 s（无丢唤醒）；把“取较大者”改成直接覆盖后必须失败 |
| DP11-E1 | engine | 128 行作业，每行 PUT 注入 50 ms 延迟 | 首个 publish 在首行成功后 ≤60 ms 发出；**HEAD 上在作业末尾，变红** |
| DP11-C3 | contract | kvcat 进程 SIGSTOP 10 s 后恢复，实例全部在世 | 撤销数为 0；其中一个实例在此期间被杀，其 claim 在恢复后 ≤4.5 s 撤销 |
| DP11-X1 | e2e | A 上传中 `kill -9`，B 同前缀请求 | claim ≤5 s 撤销；B 的额外等待 ≤300 ms 加一个调度步（CH-15，KPI-46） |
| DP11-P1 | perf | 100 实例、25,600 个在途键、10 次发布/s | delta 响应 ≤64 KiB；claim p99 <10 ms；kvcat CPU <0.5 核 |

**验收标准**：上表通过；KPI-25、KPI-46 达标。

**任务拆分**：① `ClaimTable`、撤销任务与随机用例 1 天；② 分段、ETA、长轮询与缓存 1 天；③ 引擎逐行入队、攒批、`est_ms` 1 天；④ 引擎 delta 循环与 e2e、性能 1 天。合计 4 天。

**风险**：逐行发布使 publish 请求数上升。满写预算约 59 行/s（16 MiB 行），每批至少 1 行，所以全舰队 ≤59 次/s（推导），可忽略；1.75 MiB 小行约 542 行/s，此时攒批生效，单实例 ≤20 次/s。

### AV-02 条件写原语与启动自检

**目标与关联问题**：RC-97（条件写部分）、RC-78。遗漏实现条件写会编译失败；不支持时明确报错，不再静默退化为无条件写。

**现状**：`ObjectStore::put_conditional` 默认实现丢弃 `if_match`（`crates/kvs3-common/src/s3/mod.rs:203-213`），没有“只创建”。`MemoryStore` 的版本先取锁比对、放锁后再写（`crates/kvs3-common/src/s3/memory.rs:266-277`），并发时可有两个赢家。mocks3 的 PUT 不读条件头（`crates/kvs3-mocks3/src/api.rs:431-472`）。

**设计**

```rust
// crates/kvs3-common/src/s3/mod.rs：删除 put_conditional，新增两个没有默认实现的方法
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CondPut { Written { etag: String }, Conflict, Missing }
// StoreError 新增变体 Unsupported(String)
async fn put_if_match(&self, bucket: &str, key: &str, body: &[u8],
                      meta: &BTreeMap<String, String>, etag: &str, o: &CallOpts) -> Result<CondPut, StoreError>;
async fn put_if_absent(&self, bucket: &str, key: &str, body: &[u8],
                       meta: &BTreeMap<String, String>, o: &CallOpts) -> Result<CondPut, StoreError>;
```

`CallOpts` 由 CP-02 提供。超时必须逐次给出：`LEASE` 为 1.5 s（AV-03），WAL 段与 MANIFEST 为 10 s，v1 状态为 10 s＋字节数÷50 MB/s；沿用客户端的统一超时，租约会来不及重试，大状态又会写不完。

| 服务端应答 | 映射 | 依据 |
|---|---|---|
| 200 | `Written`；响应缺 ETag 时按“结果未知”返回 `Err`，由调用方读回判断。不能补一次 HEAD：取回的可能已是别人随后写入的 ETag，下一次 `If-Match` 就会覆盖对方 | — |
| 412 | `Conflict` | `rustfs-1.1.0:crates/e2e_test/src/reliant/conditional_writes.rs:119-131` |
| 404 `NoSuchKey`（仅 If-Match） | `Missing`；注意不是 412 | `rustfs-1.1.0:crates/e2e_test/src/reliant/conditional_writes.rs:172-181` |
| 501 或 `NotImplemented` | `Err(Unsupported)` | RustFS 的写请求只接受 `If-None-Match: *`（`rustfs-1.1.0:crates/e2e_test/src/reliant/conditional_writes.rs:133-145`） |
| 409、5xx、超时、断连 | `Err(..)`，结果未知，由调用方重试 | — |

两条使用规则写进 trait 文档，AV-03、AV-04 依赖它们：
- **`Conflict` 不等于输掉竞争**。HTTP 客户端遇到失效的池连接会自动重发（`crates/kvs3-common/src/s3/http1.rs:295-311`），首发可能已经生效。调用方必须读回对象，按 nonce 与内容判断是不是自己写的。
- **内容必须每次不同**。同一内容重写后 ETag 不变（`rustfs-1.1.0:crates/ecstore/src/set_disk/tests.rs:9226-9266`），仅凭 ETag 分不清是否有人写过。`LEASE` 的 `renewed_at_ms`、MANIFEST 的 `generation`、`RULES` 的 `rev` 因此必须严格递增。

`MemoryStore` 的两个方法直接调用 EN-12 的 `put_sync_if`，比对与写入在同一次加锁内。`crates/kvs3-kvcat` 测试里 14 个 `ObjectStore` 替身逐一补实现（转发到内层）。`_epoch/{bucket}.json` 的首次创建与旧文件迁移（`crates/kvs3-kvcat/src/state.rs:2404-2412`）改用 `put_if_absent`。

**启动自检** `probe_fencing(store, meta, bucket)`，对象键 `kvcat-meta/{bucket}/_probe/{nonce16}`，总预算 2 s：
1. `put_if_absent` → 须 `Written(e1)`；再来一次 → 须 `Conflict`。
2. `put_if_match(错误 ETag)` → 须 `Conflict`。
3. 4 个并发 `put_if_match(e1)`，内容各异 → 恰好一个 `Written`，读回内容等于赢家。
4. 删除探测对象（失败只告警），经 CP-01 的 `deleter::delete_on` 与 `deletable_probe_key`，不直接调用 `ObjectStore::delete_objects`。

全部满足为 `ok`；出现“本应冲突却写入”或 `Unsupported` 为 `degraded`；仅因超时或 5xx 未完成为 `unknown`，继续重试且不得写入。竞争测试只能以概率发现 lockless 桶，所以 `kvs3 doctor` 另查 `RUSTFS_LOCKLESS_CACHE_BUCKETS` 不含元数据桶（模板已置空，`deploy/rustfs/rustfs.env:14`）。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/s3/mod.rs` | `ObjectStore`、`CondPut`、`StoreError` | 换接口 |
| `crates/kvs3-common/src/s3/http1.rs` | `S3Store` 的 `put_conditional`（`crates/kvs3-common/src/s3/http1.rs:2064-2092`） | 拆为两个方法，发送 `if-match` 或 `if-none-match: *`，按上表映射；超时取自 `CallOpts` |
| `crates/kvs3-common/src/s3/memory.rs` | 同上 | 改为调用 `put_sync_if` |
| `crates/kvs3-kvcat/src/state.rs` | `conditional_put_epoch` 及其 3 个调用点 | `Option<&str>` 换成“有则匹配、无则只创建” |
| `crates/kvs3-kvcat/src/lease.rs` | `probe_fencing` | 新增 |

**配置、指标、日志**：指标 `fencing_mode{bucket}`：0 未知、1 正常、2 降级。日志 `fencing_probe`，字段 `step`、`status`、`latency_ms`。

**兼容、开关与回滚**：对外协议不变。RustFS 1.0.7 的条件写语义未核实，由自检决定，不通过即 `degraded`（ADR-12）。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| AV02-U1 | unit | `MemoryStore`，64 任务×1,000 轮竞争同一键（两种方法各一组） | 每轮恰好 1 个 `Written`；**HEAD 的 `put_conditional` 出现多赢家，变红** |
| AV02-U2 | unit | 桩服务返回 200、200 而无 ETag、404、409、412、501、断连；另有一例延迟 3 s 应答而 `timeout`=1.5 s | 映射与上表一致；超时例在 1.5±0.1 s 返回 `Err` |
| AV02-C1 | contract | 同一套件跑 mocks3（条件头由 EN-12 实现）与 RustFS 1.1.0 | 状态码与赢家数一致 |
| AV02-R1 | real | RustFS 1.1.0 容器，64 路×1,000 轮 | 赢家数恒为 1；GN-02 每晚运行 |
| AV02-C2 | contract | mocks3 注入“忽略条件头”与“PUT 恒 503” | 分别得到 `degraded` 与 `unknown`；自检 ≤2 s |

**验收标准**：上表通过；全仓不再有返回成功却忽略条件的实现。

**任务拆分**：① 接口、两个实现、替身 0.5 天；② 自检与指标 0.5 天；③ 竞争套件与 GN-02 接入 0.5 天。合计 1.5 天。

**风险**：无。改动集中，编译器保证没有遗漏的实现。

### AV-03 写者租约（v1 与 v2 通用）

**目标与关联问题**：RC-78。任一时刻只有一个写者；误起的第二实例 ≤1 s 进入 Standby 并说明原因；主进程被暂停后恢复，在写出任何东西之前先停写。

**现状**：没有任何互斥。`load_all_persisted_checked`（`crates/kvs3-kvcat/src/snapshot.rs:1054`）读到状态后直接成为写者；两个实例加载同一 `state_id`，WAL 段名只含 `state_id` 与 seq 区间（`crates/kvs3-kvcat/src/snapshot.rs:45-56`），区间不同就不会撞名，所以“WAL 只创建”单独并不能发现双写。

**设计**

**（1）状态与门**

```rust
// crates/kvs3-kvcat/src/lease.rs（新增）
pub struct LeaseDoc { format: u16, writer_epoch: u64, holder: String, addr: String,
                      renewed_at_ms: u64, nonce: String, state: String }      // §3.2，字段不增
pub struct LeaseState { env: Env, valid_until: AtomicU64, epoch: AtomicU64, base: AtomicU8 /* 不含 Suspended */, mode: LeaseMode }
impl LeaseState {
    fn valid(&self, margin_ms: u64) -> bool { self.env.boot_ms() + margin_ms < self.valid_until.load(Acquire) }
    /// 每次写出前调用；margin 为要求的剩余有效期。只有 enforce 才拦截，off、warn 恒放行。
    pub fn check(&self, margin_ms: u64) -> Result<u64 /*epoch*/, NotWriter> {
        if self.mode != LeaseMode::Enforce || self.valid(margin_ms) { Ok(self.epoch.load(Relaxed)) } else { Err(NotWriter) }
    }
    /// 路由门与 readyz 用。Suspended 每次现算，不落成状态：否则检查方可能在续租线程写回 Active 之后又盖上 Suspended，
    /// 删除所需的 2 s 余量不足也会让整个目录停止接受发布。
    pub fn role(&self) -> Role {
        match Role::from(self.base.load(Acquire)) {
            Role::Active if self.mode == LeaseMode::Enforce && !self.valid(0) => Role::Suspended,
            r => r,
        }
    }
}
/// 除自检与租约循环外，进程内所有写都经过它；KvcatState.store 换成此类型，新增代码也无法绕过。
pub struct LeasedStore { raw: Arc<dyn ObjectStore>, lease: Arc<LeaseState> }
```

`LeasedStore` 对 `get`、`get_opts`、`head`、`list` 透传；`put`、`put_opts`、`put_if_match`、`put_if_absent` 先 `check(0)`，不通过即返回新变体 `StoreError::NotWriter`，不发请求；`delete_objects` 先 `check(2000)`，因为删除没有围栏保护，要求发出时租约至少还剩 2 s（另有签名有效期，见 AV-04（7））。
时间取自 `Env::boot_ms`（CP-10 与本项先合入者建立），EN-20 的仿真靠它冻结与偏移时钟。生产实现读 `CLOCK_BOOTTIME`（经 `libc::clock_gettime`），主机挂起的时间也计入；非 Linux 开发机退化为 `CLOCK_MONOTONIC`。

**（2）续租**。循环本体 `async fn lease_loop(env, store, …)` 由 `Env::spawn_isolated` 派生：生产中是独立 OS 线程加单线程 runtime，自带 S3 连接池，主 runtime 被大对象编码占满时不受影响；仿真中等同 `spawn`。

```text
每 2 s：t0 = boot_ms()；renewed_at_ms = max(墙钟, 上次值+1)；记下 (renewed_at_ms → t0)
  put_if_match(LEASE, doc, etag)，单次超时 1.5 s，失败后 200 ms 重试
    Written            → etag 更新；valid_until = t0 + 5000
    Conflict 或 Missing → 读回：nonce 与 writer_epoch 都是自己 → 先前超时的那次已生效：
                              采用其 ETag，valid_until = 该次的 t0 + 5000
                          否则 → Lost：记日志，以退出码 3 结束进程，由 systemd 拉起后以备机身份重来
    超时、5xx          → 保持原 ETag 重试；valid_until 不变
```

有效期从**请求发出时刻**算起，备机从**首次看到该 ETag** 算起等 6 s，前者必早于后者，两机不比较时钟；1 s 差额容许约 16% 的时钟速率误差。
租约到期而未被证实丢失时进入 Suspended，不退出：RustFS 重启等短暂不可写的情况下，没有别人接管，续租成功即原地恢复，避免重新加载 10M 目录。能这样做是因为续租本身就是对原 ETag 的条件写：期间若有人接管，它必得 `Conflict` 而转为 Lost，不会恢复成 Active。

**（3）取得租约**

```text
观察循环（每 1 s 一次 GET，超时 800 ms）：
  404                                   → put_if_absent(writer_epoch=当前 Unix 秒)
  state == "released"                    → 立即接管
  本机 flock 已取得且锁文件内 nonce == LEASE.nonce → 持有者进程已退出，立即接管
  同一 ETag 自首次看到起已满 6 s，且刚刚这次 GET 仍是它 → 接管
  GET 失败                              → 不推进判断
接管 = put_if_match(etag, {writer_epoch: 旧值+1, 新 nonce})；Conflict → 重新观察
```

锁文件 `/run/kvcat/kvcat-{bucket}.lock`。它不能放进 `/run/kvs3`：那里有引擎的停用开关（`crates/kvs3-engine/src/config.rs:11`），而 systemd 会接管 `RuntimeDirectory` 的属主并在停服时删除它。主取得租约后持 `flock` 并写入 `{nonce, writer_epoch}`；锁仍被旧进程占着时每 200 ms 重试，直到写入为止，否则此后这台主崩溃时没有快速路径。备每 200 ms 试锁，拿到后先比对 nonce，不符就放开。只看“锁能否拿到”不够：主若是经 6 s 超时接管而来，旧进程可能还占着锁，等它退出时第三个进程会误以为现任主已死。
`writer_epoch` 同时是引擎看到的时间线，必须只增不减，否则引擎会把新主当成旧主拒绝。每次接管加一；`LEASE` 不存在（首次部署或被误删）时以 Unix 秒起步，必大于此前任何值。恢复 MANIFEST 时若仍发现其中的值不小于自己的，以“该值＋1”重新 CAS `LEASE` 后再继续。

**（4）v1 状态的围栏**（`state_format` 为 `v1` 或 `shadow` 时，契约变更 9）
- **权威加载**。取得租约之前读到的状态只用来缩短等待，取得租约之后必须逐 ns 再核对一次：`state-latest` 的 ETag 变了就整体重载；没变也要重新 LIST 它的 `wal/`，补放新增的段。v1 的增量段不改变 `state-latest`，只比对 ETag 会丢掉旧主最后约 30 s 已落盘的变更。CP-02 的换号段放在这一步之后。
- **换代持久化**。权威加载后更换 `state_id`，以记下的 ETag `put_if_match` 全量写出一次（新 ns 用 `put_if_absent`）。得到 `Conflict` 说明旧主在我们加载之后又写过，重做该 ns 的权威加载再试，而不是退出。
- 换代成功之前该 ns 只读：claim 答 `busy`；publish、release、report 答 503，因为重新加载会冲掉已收进内存的变更，而引擎会把失败的发布放回有界队列退避重试（`crates/kvs3-engine/src/lib.rs:2940-2957`）；也不写增量段。盘上的旧基线与旧段原样保留，此间崩溃不丢已落盘的内容。64 MiB 的状态预计秒级【待实测，EN-07】。
- 换代之后旧写者再也影响不了目录：加载器按 `state_id` 过滤 WAL 段（`crates/kvs3-kvcat/src/snapshot.rs:806`），它写出的段不会被重放；它的 `state-latest` 必得 `Conflict`。这弥补了上面“段名不撞”的缺口，HEAD 也能照常加载。
- WAL 段与 `_epoch` 首建用 `put_if_absent`。段写成功后再查一次租约，已失效则不算落盘，不推进 `durable_seq`：它可能落在新主换代之后而不被重放。
- 此后再遇 `Conflict`：读回比对上次尝试的 `xxh3(body)`（JSON 由 HashMap 序列化，两次编码字节不同，不能重新编码后比较）。相同即成功；不同说明有人绕过租约写入（例如旧版二进制），记 `foreign_write_detected` 并按 Lost 处理。

v1 的 RPO 不因租约而变，仍是增量持久化的周期（30 s）。

**（5）启动与关停**：监听（CP-02）→ 自检 → 观察租约（同时预读状态；`ha=false` 而观察到 `LEASE` 仍在被续租时放弃预读，接管时再加载）→ 取得租约 → 权威加载 → Active → 逐 ns 换代（v1）或围栏（v2），完成一个开放一个的写入。关停时先落盘再写 `state="released"`：v1、shadow 沿用 HEAD 的全量持久化（≤30 s，`crates/kvs3-kvcat/src/main.rs:454`），v2 只冲刷 WAL（AV-07）。次序反过来，接管者会漏掉最后一批变更。
自检为 `degraded` 时：必须拿到 `flock`，否则以退出码 4 退出；`flock` 此时是唯一的互斥，`LEASE` 与（4）的条件写都退回无条件写，`LEASE` 仅作告示；启动时若 6 s 内看到它被别人更新，保持 Standby。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/lease.rs` | `LeaseDoc`、`LeaseState`、`LeasedStore`、`lease_loop`、`FlockFile` | 新增 |
| `crates/kvs3-kvcat/src/snapshot.rs` | `persist_state_inner`、`persist_incremental_ns_locked`、`load_all_persisted_checked` | 条件写、ETag 跟踪、换 `state_id` |
| `crates/kvs3-kvcat/src/state.rs` | `KvcatState::new`、`forget_namespace_runtime` | `store` 换型；清 ETag |
| `crates/kvs3-kvcat/src/api.rs`、`main.rs` | `RoleGate` 中间件、启动序列、`readyz` | 见 §1.2 |
| `deploy/kvcat/kvcat.service` | `RuntimeDirectory=kvcat`、`RuntimeDirectoryPreserve=yes`、`RestartSec=1` | 同步改 `tests/contract/test_deploy_contract.py:24` 的断言 |

**配置、指标、日志**
- `features.lease`：`off`、`warn`、`enforce`。`warn`：照常续租与比对，租约过期、丢失与条件写冲突都只告警并计数，不停写、不退出，随后按 HEAD 方式无条件写。
- 指标：`lease_state{bucket}`（0 关闭、1 备、2 主、3 挂起、4 丢失）、`writer_epoch{bucket}`。
- 日志：`lease_acquired`、`lease_suspended`、`lease_lost`、`foreign_write_detected`，均带 `writer_epoch`、`holder`。
- `readyz` 示例：`{"ready":false,"reasons":["standby"],"degraded":[],"role":"standby","holder":"stor01/kvcat-a","addr":"http://10.10.0.10:7070","writer_epoch":1798000007}`。

**兼容、开关与回滚**：R5.2 先以 `warn` 发布，观察 ≥24 h 无误报后改 `enforce`。退回 R5.1 前先停掉 R5.2 进程：旧版不认识 `LEASE`，两者并存时旧版会无条件覆盖，R5.2 侧能发现并告警退出，但不能阻止它。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| AV03-U1 | unit | 假时钟与可注入延迟的内存存储 | 有效期从发出时刻算；超时但已生效的续租被认领；Conflict 且 nonce 不符 → Lost |
| AV03-U2 | unit | `LeasedStore` 在有效、临期（剩 1.5 s）、过期三态下调用全部方法；`warn` 再跑一遍 | 过期时写方法一律返回错误，内层调用次数为 0；临期只拒绝删除，`role()` 仍为 Active；`warn` 全部放行 |
| AV03-U3 | unit | 新主预读之后、换代之前，旧主写出：（a）只有一个 WAL 段；（b）一份 `state-latest` 加一个 WAL 段 | 两种情形下新主换代成功，双方已落盘的对象都在；换代前该 ns 的 claim 全为 `busy`、publish 全为 503，之后重试成功 |
| AV03-U4 | unit | v1、shadow 下写入后立即 SIGTERM，另一实例接管 | 接管者含全部已应答的发布；`released` 的写入晚于最后一次状态写入 |
| AV03-X1 | e2e | 对同一桶启动两个 kvcat，各接 100 次发布 | 第二个 ≤1 s 返回 421、`readyz` 含持有者；重启后目录含全部被确认的发布；**HEAD 上互相覆盖，变红** |
| AV03-X2 | e2e | 主 SIGSTOP 10 s 后 SIGCONT，无备机 | 恢复后首个写请求前已是 Suspended；≤2 s 内原地恢复，`writer_epoch` 不变 |
| AV03-X3 | e2e | 同上但有备机接管 | 旧主退出码 3；mocks3 记录中旧主恢复后的成功写入为 0 |
| AV03-X4 | e2e | `kill -9` 后同机重启 | 经 `flock` 路径 ≤1.5 s 成为主；清空锁文件后改走 6 s 路径 |
| AV03-G1 | contract | R5.2 写出的 v1 状态由 HEAD 二进制加载 | 成功且对象数一致（GP-07） |

**验收标准**：上表通过；GN-03 压满链路时续租 p99 ≤500 ms（KPI-45）。

**任务拆分**：① 续租循环、`flock`、`LeaseState` 与假时钟用例 1 天；② `LeasedStore`、v1 条件写、换 `state_id` 1 天；③ 角色门、`readyz`、启动序列与 e2e 1 天。合计 3 天。

**风险**：RustFS 元数据桶写入变慢导致频繁 Suspended。续租流量走本机回环，不经网卡；仍发生时 `lease_state` 与续租时延直方图可区分“慢”与“被抢占”。

### AV-04 日志位置围栏、留存与接管隔离

**目标与关联问题**：RC-78。写者安全不再依赖时钟：旧主无论何时恢复，都不能改写新主的目录，也不能让已确认的变更消失；接管后不误删健康对象（KPI-42）。

**现状**：v1 没有位置概念，段名由写者自取；回放遇到 LIST、GET 失败就当作“没有更多日志”照常上线（`crates/kvs3-kvcat/src/snapshot.rs:744-762`、`crates/kvs3-kvcat/src/snapshot.rs:814-820`）；清理时一次删光 `wal/` 下全部对象（`crates/kvs3-kvcat/src/snapshot.rs:299-357`），没有留存期。

**设计**

**（1）FENCE 记录**（WAL 段内 type 11，段头见 §3.2（4））。FENCE 段只含这一条记录，`first_seq=last_seq=fork_seq`，不消耗新 seq：

| 记录内偏移 | 类型 | 字段 |
|---:|---|---|
| 0 / 1 / 2 | u8 / u8 / u16 | type＝11；flags＝0；载荷长度 |
| 4 / 12 | u64×2 | seq＝fork_seq；at_ms |
| 20 / 28 | u64×2 | 新 writer_epoch；nonce（与段头一致） |
| 36 | UTF-8 | holder，占满剩余载荷，≤256 B |

**（2）接管时的围栏**

```rust
// crates/kvs3-kvcat/src/persist2/fence.rs（新增）
pub enum FenceErr { Superseded(u64), NeedHigherEpoch(u64), Retry(StoreError) }

pub async fn fence_ns(cx: &NsIo, cell: &NsCell, me: &Writer) -> Result<Fenced, FenceErr> {
    // ① 先占住 MANIFEST：旧主的 checkpoint 从此提交不了
    let man = loop {
        let (m, etag) = cx.get_manifest().await?;                       // 404：以 put_if_absent 建空 MANIFEST
        if m.writer_epoch >= me.epoch && !me.wrote(&m) { return Err(FenceErr::NeedHigherEpoch(m.writer_epoch)); }
        let next = m.with_writer(me.epoch);                             // generation+1；不改 timeline、fork_seq
        match cx.cas_manifest(&next, &etag).await? { CondPut::Written { .. } => break next, _ => continue }
    };
    // 热备已跟读到 next（AV-07）时只补尾部；冷启动从 checkpoint 与 wal_floor 重放。末尾的判据见 CP-11。
    // covers：MANIFEST 的 history 各项本地都有；缺项说明该 ns 被恢复或重建过（AV-12），内存里的状态作废，清空后重来
    let hot = cell.next_wal() >= man.wal_floor && { cx.tail_to_end(cell).await?; cell.covers(&man.history) };
    let mut pos = if hot { cell.next_wal() } else { cell.recover(&man, cx).await? };
    // ② 在日志末尾落下 FENCE；同一位置只构造一次，重试发送相同字节
    // 分叉点取 fork_seq() 而不是 last_seq()：截断恢复后前者为最后完好的 seq，用错会使引擎少重放一段发布（CP-11）
    let mut seg = me.fence_segment(pos, cell.fork_seq(), cell.prev_crc());
    loop {
        match cx.append(&seg).await {
            Append::Durable => break,
            Append::Occupied(other) => {                                 // 旧主在我们判定末尾之后又写入一段
                if other.writer_epoch > me.epoch { return Err(FenceErr::Superseded(other.writer_epoch)); }
                cell.apply_segment(&other)?; pos += 1;                   // 这段可能已向引擎确认，必须收下
                seg = me.fence_segment(pos, cell.fork_seq(), cell.prev_crc());
            }
            Append::Unconfirmed => tokio::time::sleep(ms(200)).await,
        }
    }
    Ok(Fenced { timeline: me.epoch, fork_seq: cell.fork_seq(), next_wal: pos + 1 })
}
```

除 404 外的任何读错误都按退避重试，绝不当作日志末尾；段头 `prev_crc` 或 crc 不符判 `truncated`，该 ns 只读不清扫（CP-11）。各 ns 并行执行，并发 16。

**（3）追加规则**。每 ns 同一时刻只有一个 WAL PUT 在途。`append` 由 CP-10 交付，本项给 `NsIo` 加上 `lease` 字段与下面的两次检查：

```rust
impl NsIo {
    /// seg.bytes 一经发出即冻结：同一位置的任何重试都发送相同字节。
    pub async fn append(&self, seg: &FrozenSeg) -> Append {
        loop {
            if self.lease.check(0).is_err() { return Append::Unconfirmed; }        // 规则 1：发出前查租约
            match self.store.put_if_absent(&self.meta, &seg.key, &seg.bytes, &NO_META, &WAL_CALL).await {   // LeasedStore；单次 10 s
                Ok(CondPut::Written { .. }) => break,
                Ok(_) => match self.read_back(seg).await {
                    ReadBack::Mine => break,                                        // nonce 与 crc 都相同：先前超时的那次已生效
                    ReadBack::Other(s) => return Append::Occupied(s),
                    ReadBack::Unknown => backoff().await,
                },
                Err(_) => backoff().await,                                          // 结果未知：同键同字节重试
            }
        }
        // 规则 2：200 之后再查一次。若进程恰好停在“检查”与“发出”之间，恢复后写成功也不算数
        if self.lease.check(0).is_ok() { Append::Durable } else { Append::Unconfirmed }
    }
}
```

- `Durable` 才推进 `durable_seq`；`Unconfirmed` 保留冻结段，续租恢复后原样重发，读回是自己的即转为 `Durable`。
- Active 状态下得到 `Occupied` 即 Lost：立即停止一切写，退出码 3。
- nonce 相同而 crc 不同说明本进程违反了冻结规则，直接 abort。
- 三道防线各管一种情形（§1.3）：冻结字节防止“先前超时的那次其实已生效”时把另一份内容当成已落盘，去掉就会丢；成功后复查防止暂停过久的旧主确认一次无人会读的写；留存（见（5））使旧位置仍被占着，在复查因时钟停走而失准时兜底。

**（4）时间线**。`timeline=writer_epoch`，`fork_seq` 为接管时恢复到的最后 seq。引擎可能错过中间某次切换，只比较最近一次的 `fork_seq` 会漏判，所以 MANIFEST 保留最近 16 次切换（契约变更 3），服务端按请求方声明的时间线计算（函数随 CP-11 交付，本项与它共用）：

```rust
/// history 按 timeline 升序，元素为 (timeline, 切换到它时的 fork_seq)
pub fn safe_seq(history: &[(u64, u64)], client_tl: u64) -> u64 {
    match history.first() {
        Some(&(oldest, _)) if client_tl >= oldest =>
            history.iter().filter(|h| h.0 > client_tl).map(|h| h.1).min().unwrap_or(u64::MAX),
        _ => 0,                                   // 太旧或未知：整体重载
    }
}
```

FENCE 落盘即生效：历史先在内存追加，随下一次 checkpoint 写入 MANIFEST；其间若再次接管，重放 FENCE 记录即可得到同一条历史。
`delta`：`since > safe_seq` 时返回 410 `timeline_changed`；请求未声明时间线（HEAD 引擎）时不做此判断。心跳与注册响应里的 `fork_seq` 就是对该引擎算出的 `safe_seq`。

**（5）留存**。清理由 CP-10 第 6 条实现，本项的安全性依赖它的两个条件：段不被当前 MANIFEST 与 4 份保留副本引用；被取代已满 1,800 s（按 `boot_ms` 计，重启后从启动时重新计）。1,800 s 的来历：签名时间与服务端相差超过 900 s 的请求会被拒绝，而旧主的时钟至多快 900 s（再快则当场被拒），所以 1,800 s 以前签出的请求无论何时送达都已失效。
量级（推导）：每 ns 每秒至多一段，满写预算约 18 KB/s（CP-10）。每小时一代、保留 4 代使实际留存约 4–5 h，即每个持续有变更的 ns 约 1.8 万个小对象、320 MB。恢复按位置 GET，不依赖 LIST，对象数多不影响启动。

**（6）接管隔离**。从接管完成起 20 s（2×`s3_timeout_ms`）：
- 不发起任何数据桶删除，包括 GC、清扫、对账；
- Tomb、Deleting，以及最后一条 WAL 记录之前 60 s 内出现过 DEL_INTENT 或 PURGE 的键，claim 答 `busy`；
- 此期间对处于 Deleting 的键收到 publish（引擎重放）时转回 Present，`gen` 换新，不再续做删除；隔离期满后对它做一次 HEAD 复核，因为旧主在途的删除可能晚于重放才生效（CP-12 第 4 条）。隔离期过后本主可能已发出删除，改为拒绝该 publish（`deleting`）；
- 重放的 publish 落在目录里没有的键上（包括刚 PURGE 的）时照收，隔离期满后同样复核，不答 `needs_claim`：claim 表不随接管迁移，要求 claim 等于丢弃已应答的发布。

**（7）删除请求的有效期**。查租约与发出请求之间不是原子的：旧主恰好停在中间、30 s 后恢复时隔离期已过，这次删除会打掉新主放行后重写的对象，CH-14 在该处注入暂停必然碰到（模型见 §1.3）。因此删除改用 10 s 有效期的预签名查询串，签名时刻取自查租约**之前**：

```rust
// crates/kvs3-kvcat/src/lease.rs；CallOpts 增加 sign_window: Option<(u64 /*签名时刻，Unix 秒*/, u32 /*有效秒数*/)>
async fn delete_objects(&self, bucket: &str, keys: &[String], o: &CallOpts) -> Result<DeleteResult, StoreError> {
    let o = CallOpts { sign_window: Some((self.lease.env.now() / 1000, 10)), ..*o };   // 先定签名时刻
    self.lease.check(2000).map_err(|_| StoreError::NotWriter)?;                        // 再查租约
    self.raw.delete_objects(bucket, keys, &o).await                                    // 停在此后任何一处，恢复时签名都已过期
}
```

RustFS 对过期的预签名请求回 403，上游以 GET 覆盖（`rustfs-1.1.0:crates/e2e_test/src/presigned_negative_test.rs:212-229`）；`POST ?delete` 是否同样处理【待核实，AV04-R1】，不支持时退回请求头签名，此窗口按 ADR-12 保留。因过期被整批拒绝的请求没有执行，退避后重签重发。主备与 RustFS 同机，没有时钟差。

**安全性说明**
1. 位置写一次：只要对象未被删除，位置 n 的内容唯一。旧主确认过的段都在 FENCE 之前，新主逐一重放，不会丢。
2. 旧主在 FENCE 之后的写必得 `Conflict`；若该位置已过留存期被删，请求要么签名超过 900 s 被拒（`rustfs-1.1.0:crates/e2e_test/src/negative_sigv4_test.rs:1407-1428`），要么在规则 2 处被判无效，且新主从 `wal_floor` 之后读取，看不到它。唯一例外是 kvcat 所在虚拟机被挂起超过 1,800 s、恢复时墙钟已校正而 `CLOCK_BOOTTIME` 没有补走；部署文档要求 kvcat 不放在会被挂起或热迁移的虚拟机上。
3. 旧主在途的删除：服务端最迟在查租约后 10 s 还会接受它，而隔离期满不早于查租约后 23 s（租约余量 2＋接管等待 1＋隔离 20），留给服务端执行一批删除的时间 ≥13 s；经 `flock` 或 `released` 立即接管时旧进程已不再发送，余量 20 s。要覆盖的是服务端的执行时间而不是客户端的 10 s 超时：RustFS 把删除放进独立任务，连接断开也会做完（`rustfs-1.1.0:rustfs/src/app/object/delete.rs:701`）。CP-12 按批时延自适应，单批约 ≤5 s；旧执行器 500 键约 8.4 s（引用 RC-30）。服务端在高负载下的上沿【待实测，EN-13】。
   旧主“删除→PURGE→重新授予→再次写入”这一串中，PURGE 落盘前键仍为 `busy`（CP-12），所以新主若看到 Deleting，就没有人在旧主那里重新写过它。
4. 剩余窗口：一批删除在服务端执行超过 13 s。后果是误删个别健康对象，读侧按 miss 处理，由 absent 上报纠正；CH-14 单独计数。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/persist2/fence.rs` | `fence_ns`、`FenceErr` | 新增（`safe_seq` 已由 CP-11 放在此文件） |
| `crates/kvs3-kvcat/src/persist2/io.rs` | `NsIo::append`、`tail_to_end`、`NsCell::covers` | 加两次租约检查；新增追尾（内部只调用 `apply_segment`）与 `history` 比对 |
| `crates/kvs3-kvcat/src/gc.rs`、`reconcile.rs` | 所有数据桶删除的入口 | 统一经 `deletes_allowed()` |
| `crates/kvs3-kvcat/src/claims.rs`、`state.rs` | `grant`、`publish` | 隔离判断；Deleting 上的 publish |
| `crates/kvs3-common/src/s3/{mod,sigv4,http1,memory}.rs`、`crates/kvs3-mocks3/src/api.rs` | `CallOpts.sign_window`、`presign_query`、`delete_objects` | 预签名删除；内存实现与 mocks3 检查有效期 |
| `crates/kvs3-kvcat/src/api.rs` | `delta` | `timeline` 参数与 410 |

**配置、指标、日志**：无新配置，时限为常量。指标 `wal_unflushed_records{ns}`、`writer_epoch{bucket}`；日志 `fence_placed`（`ns`、`wal_id`、`fork_seq`）、`fence_superseded`、`takeover_quarantine_end`。

**兼容、开关与回滚**：只在 `state_format=v2` 且 `fencing_mode=ok` 时启用，没有单独开关：v2 的正确性依赖它，关闭等于回到无围栏。回退走 `export-v1`。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| AV04-M1 | unit | §1.3 的随机模型以 Rust 重写，直接驱动 `fence_ns` 与 `append`；3 写者，10,000 种子 | 丢失确认记录 0。以下变体（测试专用编译开关）必须出现丢失：不冻结字节；不复查且留存 5 s；暂停期间时钟停走且留存 5 s |
| AV04-U1 | unit | `safe_seq`：相邻、跳过一代、跳过多代且后代 fork 更小、超出历史 | 与“完整历史求公共前缀”的暴力结果一致 |
| AV04-U2 | unit | 重放中途 GET 返回 503、超时、错误 crc | 分别为重试、重试、`truncated`；均不当作末尾。**同一注入下 HEAD 丢弃其后各段照常上线，变红** |
| AV04-C1 | contract | FENCE 段黄金样本 | 字节一致（GP-07） |
| AV04-R1 | real | RustFS 1.1.0：预签名 `POST ?delete` 在有效期内与过期后各发一次 | 前者删除成功；后者 403 且对象仍在 |
| AV04-X1 | chaos | 两个真实 kvcat，主在三处“查租约后、发出前”（WAL 段、MANIFEST、删除）轮流 SIGSTOP 30 s 后恢复（测试钩子），1,000 轮；期间持续重写刚被淘汰的键 | 目录摘要等于恰好一条合法时间线；健康对象误删 0；旧主退出码 3（CH-14、KPI-42）；**HEAD 上旧主恢复后覆盖新状态，变红** |
| AV04-X2 | e2e | 接管后立即对墓碑键 claim、触发 GC；对一个 Deleting 键重放 publish，再让旧主发出的删除在 15 s 时才在 mocks3 生效 | 20 s 内答 `busy`、新主发出的数据桶 DELETE 为 0；该键先为 Present，隔离期满经 HEAD 复核后变为墓碑，不残留“目录有而对象无” |
| AV04-X3 | e2e | 把留存改为 5 s，暂停旧主 60 s 后恢复 | 旧主的写不进入新时间线 |

**验收标准**：上表通过；1,000 轮中目录覆盖 0、误删 0。

**任务拆分**：① `append` 的两次租约检查与 `tail_to_end` 0.25 天；② `fence_ns` 与随机模型 1 天；③ 时间线接线与接管隔离 0.75 天；④ 预签名删除 0.25 天；⑤ 注入钩子与 1,000 轮混沌 0.75 天。合计 3 天。

**风险**：与 CP-10、CP-11 共同定义恢复路径，两边各写一份重放逻辑会走样。约定 `recover` 与 `apply_segment` 只有 catalog 分册一份实现，本项与 AV-07 只调用。

### AV-05 用量与写量计量失败关闭

**目标与关联问题**：RC-83。读不到用量或写量时 ≤60 s 停写并告警，读不受影响（KPI-47）；默认部署下写量读数非 0。

**现状**：`current_usage` 对错误取 0（`crates/kvs3-kvcat/src/gc.rs:54`），`volumes` 为空或全部读失败也返回 0（`crates/kvs3-kvcat/src/dwpd.rs:266-279`），部分盘读失败被静默略过。写量对挂载点执行 `nvme smart-log`，失败即跳过（`crates/kvs3-kvcat/src/dwpd.rs:86-101`）。`statvfs` 在异步任务里同步调用，坏盘挂起会卡住 runtime 线程。写预算与容量按 20×7.68 TB 硬编码（`crates/kvs3-kvcat/src/config.rs:286-295`）。

**设计**

**（1）数据来源**

| 计量 | 来源 | 周期 |
|---|---|---|
| 用量 | 对 `usage_volumes` 每个挂载点 `statvfs` | 5 s |
| 写量 | `/sys/dev/block/{major}:{minor}/stat` 第 7 列（写扇区数，每扇区 512 B），无需 root，也不依赖 `nvme` 命令 | 10 s |

设备默认由挂载点推导：`stat(volume).st_dev` 即文件系统所在块设备号（XFS、ext4 成立；overlay、btrfs 等为匿名设备号，推导失败）。推导不出时必须显式给出 `smart_devices`，元素为 `/dev/nvme0n1` 或 `nvme0n1`。
挂载点被卸载后，`statvfs` 返回父文件系统的数值而不报错。所以每次读数同时核对 `st_dev`：与启动时不同，或启动时就与 `/` 同设备而列表中其他项不同（开机时该盘未挂上），都按读取失败计。
计数器在重启或换盘后归零：新值小于旧值时，本次增量取新值。`nvme smart-log` 只保留在诊断子命令 `kvcat meter --smart`。

**（2）判定**

```rust
// crates/kvs3-kvcat/src/dwpd.rs（改写）
pub enum Verdict<T> { Ok(T), Degraded { value: T, failed: usize }, Failed { reason: String } }
pub struct SourceHealth { last_ok: u64, err: Option<String> }        // 每个挂载点或设备一项，boot_ms

fn judge(total: usize, failed: usize, stale_ms: u64) -> State {
    if total == 0 { State::Failed }                                   // 一个来源都没有＝读不到，不是“没有失败”
    else if failed == 0 { State::Ok }
    else if failed <= total / 10 { State::Degraded }                  // 20 盘容忍 2 盘
    else if stale_ms >= 30_000 { State::Failed } else { State::Degraded }
}
```

单盘故障不应让整层停写：RustFS 每 10 盘一组、EC:2（`deploy/rustfs/rustfs.env:3-4`），坏 1–2 盘仍正常写入，其余 18 盘的占用率足以判断水位。所以失败数不超过 10% 时只告警、用其余盘计算；超过且持续 30 s 才判失败。这放宽了 ADR-13 的“任一读数失败即停写”（契约变更 5）。
推导不出设备的挂载点计入写量来源的总数与失败数。每个来源有一个专用阻塞线程，上一次调用未返回就不再发起，直接按失败计；挂死的盘最多占一个线程。

**（3）停写**。整机一个 `WriteGate(AtomicU32)`：`WATERMARK=1`、`METER_USAGE=2`、`METER_WRITE=4`、`LEASE=8`、`OBJECTS=16`（CS-04 用）。非 0 时心跳下发 `write_enabled=false`，claim 全部答 `busy`。水位逻辑从逐 ns 的 `write_enabled`（`crates/kvs3-kvcat/src/gc.rs:434-443`）改为写这个位。HEAD 的 claim 从不检查写开关（`crates/kvs3-kvcat/src/state.rs:1830-1873`），越过水位后只能等引擎在下次心跳后自行停写，本项在服务端补上。管理员对单个实例的开关另存（DP-07、AV-10），与它叠加。
两个计量位在进程启动时即为 1，首次读数成功后才清除，避免“还没读过”被当成“读到了 0”；首次读取为毫秒级，不拖慢启动。
最坏时延（推导）：30 s 判定＋10 s 周期＋1.2 s 心跳 ≈41 s。用量失败期间不做水位淘汰（没有可信目标），TTL 到期照常。

**（4）容量与预算**。总容量取 `statvfs` 实测与 `total_bytes` 的较小者；`w_avg` 未显式配置时按实测容量计算 `总容量×dwpd×0.7÷(ec×86400)`，20×7.68 TB 得 0.996 GB/s，与现值一致，20×3.84 TB 减半。

**（5）异机备机**。`usage_source=accounted` 时用量 ＝ `标定用量 +（当前记账字节 − 标定时记账字节）×ec`。标定值由主机每次写 MANIFEST 时附带（契约变更 3 的 `meter` 字段）。备机读不到本机挂载点且未设 `accounted` 时，接管后 `METER_USAGE` 置位，只读。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/dwpd.rs` | `read_usage`、`read_write_meter`、`statvfs_total` | 返回 `Verdict`；sysfs 读取；逐来源线程 |
| `crates/kvs3-kvcat/src/gc.rs` | `current_usage`、`effective_total`、`gc_tick` | 失败不再取 0；写 `WriteGate` |
| `crates/kvs3-kvcat/src/config.rs`、`main.rs` | `w_avg`、`validate`、计量循环 | 实测容量；周期 60 s 改 10 s |
| `deploy/kvcat/kvcat.toml`、`docs/config-reference.md` | `[features]` 示例 | 说明默认推导 |

**配置、指标、日志**
- `features.usage_volumes`：[string]，缺省取 `volumes`。`usage_source=statvfs` 而两者都为空时照常启动、读不受影响，但 `METER_USAGE` 保持置位，`--check-config` 给出告警。不拒绝启动：那会让原本能用的读路径随升级一起失效。
- `features.smart_devices`：[string]，缺省由挂载点推导；推导失败按“写量计量失败”处理。
- `features.usage_source`：`statvfs`、`accounted`，给出时覆盖顶层同名键（`crates/kvs3-kvcat/src/config.rs:135`）；测试用的 `mock` 只能由顶层键给出。
- 指标：`meter_failures_total{source}`（`usage`、`write`）、`usage_ratio`；另加 `write_gate`（位图）与 `meter_sources{source,state}`。
- 日志：`meter_failed`、`meter_degraded`、`write_gate_changed`（旧值、新值、原因）。`readyz` 仍为 200，因为读照常；原因 `meter_usage`、`meter_write` 写入 CP-03 的 `degraded[]`，并附 `writes=false`。

**兼容、开关与回滚**：沿用旧配置升级后，写量计量自动从挂载点推导，不会因缺新键而停写。`mock` 来源保持不变。误判时可临时设 `usage_source=accounted`。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| AV05-U1 | unit | 假来源：共 20 个时 0、1、2、3、20 个失败，时长跨过 30 s；共 0 个 | 依次为 Ok、Degraded、Degraded、Failed、Failed；Failed |
| AV05-U2 | unit | sysfs 样本：正常、归零、少列 | 增量正确；少列按失败 |
| AV05-U3 | unit | 某来源阻塞不返回 | 其余来源照常；线程数不增长 |
| AV05-U4 | unit | 一项的 `st_dev` 中途变成父文件系统的；一项启动时就未挂载 | 都按失败计并计入 `meter_failures_total`；**HEAD 把系统盘的占用计入，变红** |
| AV05-U5 | contract | `volumes` 为空启动；另一例在首次读数完成前发 claim | 两例的 claim 都为 `busy`，delta、snapshot 正常；`degraded` 含 `meter_usage`；**HEAD 把用量当作 0 一直允许写，变红** |
| AV05-X1 | e2e | 把 `usage_volumes` 全部指向不存在的目录 | ≤60 s 内心跳 `write_enabled=false`、告警计数增加、读命中不变；**HEAD 上持续允许写，变红** |
| AV05-R1 | real | 目标机以随附服务单元运行，`fio` 写 10 GiB | 读数非 0，与注入量相差 ≤10%；**HEAD 恒为 0，变红** |

**验收标准**：上表通过；CH-07 达标（KPI-47）。

**任务拆分**：① sysfs 与逐来源线程 1 天；② 判定、`WriteGate`、容量与预算 1 天；③ 部署文件、真机校准与告警演练 1 天。合计 3 天。

**风险**：容器内看不到宿主机 `/sys`。镜像内运行 kvcat 须挂载 `/sys` 只读与数据盘挂载点；启动日志列出每个挂载点推导出的设备，便于核对。

### AV-07 同机热备、引擎多端点切换与发布重放

**目标与关联问题**：RC-78（可用性部分）。主 kvcat 崩溃、挂死或升级时，RTO ≤10 s（计划内 ≤2 s），已应答的发布经重放后丢失 0，请求失败 0（KPI-40、KPI-41、KPI-49）。

**现状**：单进程；加载完成才监听（`crates/kvs3-kvcat/src/main.rs:415`）；关停要先等 axum 优雅退出、再做全量持久化（`crates/kvs3-kvcat/src/main.rs:449-470`）。引擎 `KvcatClient` 只有一个 `base`（`crates/kvs3-engine/src/kvcat_client.rs:75-97`），连接超时取默认 10 s（`crates/kvs3-common/src/s3/http1.rs:94-98`）；发布应答后即丢弃，kvcat 若未落盘就崩溃，这些对象只能等每小时对账收编。

**设计**

**（1）备机**。同一二进制，`features.ha=true` 时以热备方式观察租约（`ha=false` 的第二实例只观察，不预载，接管时才加载）。

```text
启动：以 delimiter=/ LIST kvcat-meta/{bucket}/ 得到各 ns 前缀 → 逐 ns GET v2/MANIFEST → 并行 load_ns
每 ns 一个跟读任务：
  GET wal/{next}  200 → 校验段头 wal_id、prev_crc → apply_segment → next+1，立即取下一段
                  404 → 睡 500 ms ±20%；60 s 无变化的 ns 放慢到 2 s
                  其他 → 退避重试，计入 tail_lag
  每 10 s GET MANIFEST：wal_floor > next（落后过多，旧段已删），或追到末尾后它的 history
                  中有本地没有的项（该 ns 被恢复或重建过，AV-12）→ 整体重载该 ns
每 60 s 重做一次同样的 LIST，发现新建的 ns
```

LIST 必须带 `delimiter`（CP-13 的 `ListOpts`）：每个 ns 留存约 1.8 万个 WAL 段，64 个 ns 不带 `delimiter` 就要翻 1,150 页（推导），带上则一页即得全部前缀。

`404 即末尾`只在 `next ≥ wal_floor` 时成立，所以必须定期核对 `wal_floor`。64 个 ns 时约 128 次 GET/s，全部走本机回环。备机不写任何对象，不应答数据接口（421，附 `LEASE.addr`）。

**（2）接管顺序**

```text
T1 CAS LEASE（AV-03）                      T4 角色置 Active，已围栏的 ns 立即可用，其余答 503
T2 各 ns 并行（并发 16）：停掉它的跟读任务   T5 后台补一次 LIST，加载 60 s 内新建、尚未跟踪的 ns
   并等其退出，再 fence_ns（AV-04）；跟读
   位置或 history 不符的，在其中整体重载
T3 装入 RULES、_epoch；开始 20 s 隔离       T6 启动写循环、GC、对账
```

跟读任务必须先停：它与 `fence_ns` 内的追尾都会推进同一个 ns 的 `next` 与 `prev_crc`，并发执行会把同一段算两次，FENCE 就落不到真正的末尾。

T5 完成前若有引擎注册一个“不认识”的 ns，创建走 `put_if_absent(MANIFEST)`；得到 `Conflict` 说明它已存在，转为加载，不会覆盖。

| 场景 | 发现 | CAS＋围栏＋追尾 | 引擎改道 | 合计（推导） |
|---|---|---|---|---|
| SIGTERM | 主先冲刷 WAL ≤1 s、写 `released`、退出；`flock` 探测 ≤0.2 s | ≤0.3 s | ≤0.3 s | ≤1.8 s |
| `kill -9` | `flock` ≤0.2 s | ≤0.3 s | ≤0.3 s | ≤0.8 s |
| 挂死、SIGSTOP | 首次看到 ETag ≤1 s＋6 s＋观察粒度 ≤1 s | ≤0.3 s | ≤0.3 s | ≤8.6 s |

**（3）主的关停**。收到 SIGTERM：角色置 Draining → 以 `flush_now` 并行冲刷各 ns 未落盘记录（总预算 1 s）→ `LEASE.state="released"` → `process::exit(0)`。不等长连接、不做 checkpoint。冲刷失败也照常退出，剩余记录靠引擎重放。以上针对 `state_format=v2`；v1、shadow 没有重放可依靠，按 AV-03（5）先做全量持久化。

**（4）引擎多端点**

```rust
// crates/kvs3-engine/src/kvcat_client.rs；错误类型沿用 DP-14 的 KvcatError，加 NotLeader{leader}、Unavailable(原因)、Stale
pub struct CatalogRing { eps: Vec<KvcatClient>, cur: AtomicUsize, max_tl: AtomicU64 }
const REASK_MS: u64 = 200;                                        // 同一端点两次询问的间隔，±20% 抖动
impl CatalogRing {
    /// 所有 RPC 的唯一出口。claim、publish、release、report、register 都是幂等的，向多个端点重复发送安全。
    /// hedge：最近一次发出后多久没有应答就再问下一个端点；先发的不取消，谁先给出有效应答用谁。
    pub async fn call<T: HasTimeline>(&self, budget: Duration, hedge: Duration,
                                      f: impl Fn(&KvcatClient) -> Rpc<'_, T>) -> Result<T, KvcatError> {
        let (end, n) = (Instant::now() + budget, self.eps.len());
        let (mut next, mut due) = (self.cur.load(Acquire), Instant::now());
        let mut ask_at = vec![Some(due); n];                      // None：在途；Some(t)：t 起可以再问
        let (mut fly, mut heard, mut last) = (FuturesUnordered::new(), None, KvcatError::Timeout);
        loop {
            let now = Instant::now();
            if now >= due {
                if let Some(i) = (0..n).map(|k| (next + k) % n).find(|&i| ask_at[i].is_some_and(|t| t <= now)) {
                    (ask_at[i], next, due) = (None, (i + 1) % n, now + hedge);
                    let rpc = f(&self.eps[i]);
                    fly.push(async move { (i, rpc.await) });
                }
            }
            let wake = ask_at.iter().flatten().min().map_or(end, |t| (*t).max(due).min(end));
            tokio::select! {
                Some((i, r)) = fly.next() => match r {
                    Ok(v) if v.timeline() == 0 || v.timeline() >= self.max_tl.load(Acquire) => {
                        self.max_tl.fetch_max(v.timeline(), AcqRel); self.cur.store(i, Release);
                        return Ok(v);
                    }
                    Err(e) if !e.should_rotate() => return Err(e),    // 400、403、409、410、过载 503：业务结果，不换端点
                    r => {                                            // 不是主、暂不可用、连不上，或时间线倒退的旧主
                        (heard, due) = (Some(i), Instant::now());
                        ask_at[i] = Some(due + jitter(REASK_MS));
                        last = r.err().unwrap_or(KvcatError::Stale);
                        if let Some(l) = last.leader().and_then(|a| self.index_of(a)) { next = l; }
                    }
                },
                _ = sleep_until(wake) => if wake >= end {
                    if let Some(i) = heard { self.cur.store(i, Release); }   // 下次先问有应答的，不再先等挂死的那个
                    return Err(last);
                },
            }
        }
    }
}
```

不能写成“逐个端点等到预算用完”：主被 SIGSTOP 时内核照样接受连接而没有应答，首选端点会吃掉整个预算，备机永远轮不到。模型中那种写法在主挂死后 400/400 轮从未改道；上面的写法在备机可用后 ≤0.30 s 改道（主崩溃、挂死、关停各 400 轮）。
`hedge` 取 300 ms；长轮询为 `wait_ms`＋300 ms，快照 3 s。`should_rotate`：连接失败、421、应答体 `error` 为 `loading`、`standby`、`draining`、`lease_expired` 的 503；CP-07 的过载 503 不在其内，否则会在过载时反复追问。连接超时 300 ms。
421 带 `leader` 且在列表内时下一个就问它；不接受列表之外的地址，防止被引导到陌生主机。拒绝时间线倒退的应答，使恢复后的旧主不会把引擎带回旧视图。
`call` 在预算内自行反复询问，所以心跳失败后立即重发，不另设探测周期；此时每个引擎每类调用对每个端点 ≤5 次/s。连续 15 s 没有任何有效应答（已超过最坏切换时间）后，再问间隔改为 1 s、心跳回到 1 Hz，免得长时间停机恢复的一刻被全舰队的追问淹没（AV11-X1）。

**（5）发布重放**

```rust
struct Acked { ns: Arc<str>, tl: u64, seq: u64, meta: ObjMeta }  // tl：应答它的时间线
pub struct ReplayRing { q: VecDeque<Acked>, dropped: u64 }       // 上限 4,096 条，约 1.3 MB
impl ReplayRing {
    fn on_ack(&mut self, ns: &str, tl: u64, seq: u64, objs: &[ObjMeta]);       // 整批记同一个 seq（批末值，偏保守）
    fn on_durable(&mut self, ns: &str, tl: u64, durable_seq: u64);             // 只弹出同一 tl 且 seq ≤ durable_seq 的条目
    fn on_timeline(&mut self, ns: &str, new_tl: u64, fork_seq: u64) -> Vec<ObjMeta>;   // 取走全部 tl < new_tl 的条目，返回其中 seq > fork_seq 的
}
```

条目必须带时间线：换主后 seq 从 `fork_seq` 继续，新主的 `durable_seq` 很快就会越过旧时间线上尚未落盘的 seq；若只比较 seq，先到的一次心跳就会把应当重放的条目弹掉。

任一响应的 `timeline` 大于本地值时，由单个重同步任务（CP-06）依次：取出并重新入队需要重放的条目，不等快照与抖动；本地 seq > `fork_seq` 则加 0–2 s 抖动重载快照，重载期间沿用旧视图；重新注册一次（补齐能力与版本信息）；最后更新本地时间线。由 410 触发而不知道 `fork_seq` 时按 0 处理，即环内条目全部重放。
重放是幂等的：已存在则计为 skipped；目录里没有的键照收，并由新主做一次 HEAD 复核（CP-12 第 4 条），所以它不需要重新 claim。引擎与 kvcat 同时崩溃时，≤1 s 的发布变成孤儿，由对账收编。claim 不复制：接管后旧 claim 消失，写入方照常完成并发布，最坏是另一实例重复写一次相同内容。

**（6）部署**。新增 `deploy/kvcat/kvcat@.service`，实例 `a`、`b` 各读 `/etc/kvs3/kvcat-%i.toml`，两份配置只有 `listen`、`admin_listen`、`advertise_addr` 不同；`RuntimeDirectory=kvcat` 须配 `RuntimeDirectoryPreserve=yes`，否则停一个实例会删掉两者共用的锁文件目录；`RestartSec=1`、`TimeoutStopSec=10`，沙箱指令照抄 SE-04 的 `kvcat.service`。容器部署须让两个容器共享挂载 `/run/kvcat`，否则没有 `flock` 快速路径，`kill -9` 也要等 6 s。
升级步骤：重启备机 → 等其 `readyz` 报 `standby` 且 `tail_lag_s<2` → 重启主机 → 核对 `writer_epoch` 加一。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/standby.rs` | `Standby`、`tail_ns`、`take_over` | 新增 |
| `crates/kvs3-kvcat/src/main.rs` | 主流程、信号处理 | 角色循环；关停改为冲刷加释放 |
| `crates/kvs3-engine/src/kvcat_client.rs` | `CatalogRing`、`ReplayRing`、`KvcatError` 的三个新变体 | 新增；各方法返回 `timeline` |
| `crates/kvs3-engine/src/lib.rs` | 各循环、`flush_pending_publishes`、`initial_init` | 经 `CatalogRing`；登记与重放 |
| `python/kvs3/config.py` | `features.catalog_urls` | 解析校验 |
| `deploy/kvcat/kvcat@.service`、`docs/ops-runbook.md` | — | 新增；升级步骤 |

**配置、指标、日志**
- kvcat `features.ha`：bool，默认 false；为 true 时要求 `lease=enforce`、`state_format=v2`、`delete_mode=on`，否则拒绝启动（接管隔离的论证依赖 CP-12 的意图与 `busy` 规则）；运行时 `fencing_mode` 不为 `ok` 则退为冷备并告警。
- kvcat `features.advertise_addr`：string，默认空＝`listen` 为具体地址时取它，否则 `LEASE.addr` 留空（契约变更 6）。
- tier `features.catalog_urls`：[string]，≤8 个、互不相同；非空时取代 `catalog_url`，后者保留供回滚。
- 指标：tier `catalog_timeline`；kvcat `lease_state`、`writer_epoch`；另加 `standby_tail_lag_seconds`、tier `publish_replayed_total`。
- 日志：`takeover`（各步耗时）、`catalog_switch`（旧端点、新端点、原因）、`publish_replay`（条数、`fork_seq`）。

**兼容、开关与回滚**：HEAD 至 R5.2 的引擎只有一个 `catalog_url`，指向 `a`；`a` 不是主时它们得到 421：沿用本地视图继续读，看不到新对象，也不写，请求不会失败。所以先把全部引擎升到 R5.3 再开 `ha`。回滚：停掉 `b`，`ha=false`。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| AV07-U1 | unit（虚拟时钟） | `CatalogRing`：连接拒绝、421 带或不带 leader、时间线倒退、过载 503；首选端点能建连但永不应答，另一端点 5 s 后成为主 | 选择次序与错误类型符合设计；陌生 leader 被忽略；过载 503 立即返回；挂死情形在对端可用后 ≤0.3 s 成功，且下一次调用先问对端 |
| AV07-U2 | unit | `ReplayRing` 随机应答、落盘、换时间线，含“新主的 `durable_seq` 先于重放到达” | 返回集合恰为“旧时间线上未落盘且 seq > fork_seq”；不带时间线的变体必须漏掉条目 |
| AV07-C1 | contract | 备机跟读期间主写 10,000 条并多次 checkpoint；元数据桶内另有 64 个 ns、各 1.8 万个 WAL 段 | 两侧 256 分片 XOR 摘要一致；延迟 ≤1.5 s；每轮发现 ns 的 LIST ≤2 页 |
| AV07-C2 | contract | 跟读任务取到第 n 段、尚未应用时触发接管 | 第 n 段恰好应用一次，`next` 连续，FENCE 落在日志真正的末尾 |
| AV07-X1 | chaos | 有读写流量时 `kill -9` 主，50 次 | RTO 最大值 ≤10 s、p50 ≤1.5 s；请求失败 0；已知对象读成功率 ≥99%；已应答发布全部可查；**HEAD 无备机，变红** |
| AV07-X2 | chaos | SIGSTOP 主 30 s 后恢复，50 次 | RTO ≤10 s；旧主退出；覆盖 0 |
| AV07-X3 | chaos | `systemctl restart` 主，50 次 | 写中断 ≤2 s；claim、publish 无失败，仅重试 |
| AV07-X4 | chaos | 备机落后超过留存期（断开元数据桶后恢复） | 整体重载后摘要一致，不出现空洞 |
| AV07-P1 | perf | 10M 目录热备接管 | T1 至 T4 ≤1 s；备机 RSS ≤2.5 GB |

**验收标准**：KPI-40、KPI-41、KPI-49。

**任务拆分**：① 跟读与 ns 发现 1 天；② `wal_floor` 核对与整体重载 0.5 天；③ 接管编排与关停 1 天；④ `CatalogRing` 1 天；⑤ `ReplayRing` 与重同步衔接 1 天；⑥ 单元文件、运维手册 0.5 天；⑦ 混沌与 10M 接管测试 1 天。合计 6 天。

**风险**：主备同机，整机故障时两者同时失效。这与存储服务器单点同命运，冷层整体退化为 MISS，不额外承诺。

### AV-08 单 kvcat 多桶与整机资源仲裁

**目标与关联问题**：RC-84、RC-66。一个 kvcat 管理本机全部模型桶；链路、许可、写预算、容量按整机只算一份，再按桶分配；小模型桶有保底，一个桶故障不影响其他桶。

**现状**：`Config.s3_bucket` 是单值，生产代码 24 处直接使用（`gc.rs` 3、`reconcile.rs` 4、`snapshot.rs` 8、`state.rs` 7、`main.rs` 2）。淘汰在全部 ns 中取全局最冷的叶子（`crates/kvs3-kvcat/src/gc.rs:498-518`），目标由整机用量推出；多个 kvcat 并存时各自按整机超额淘汰，小桶会被清空（推导，RC-84）。

**设计**

**（1）桶成为一等属性**

```rust
pub struct BucketCfg { name: String, temp_bucket: Option<String>, row_bytes: u64, weight: f64 /*1.0*/, min_share: f64 /*0.05*/ }
pub struct BucketRt { cfg: BucketCfg, id: u16, lease: Arc<LeaseState>, store: Arc<LeasedStore>,
                      epoch: AtomicU64, gate: AtomicU32 /* 桶级写门，叠加整机 WriteGate */ }
```

- `features.buckets` 为空时由 `s3_bucket`、`temp_bucket` 生成单元素列表，单桶部署无需改配置。
- `NsCell` 与 `NsMeta` 增加 `bucket: u16`，首次注册时按描述符的 `bucket` 绑定并写入 MANIFEST。ns 与桶一一对应：同一 ns 以另一个桶注册得到 409 `bucket`。同一模型要同时放两个桶时用 `tenant_partition` 区分。
- 上述 24 处改为 `ns.bucket().cfg`；对账、清扫、复核、持久化按桶路由。
- 注册时桶不在列表内 → 409；`row_bytes` 已配置且与引擎声明不符 → 409 `row_bytes`。
- 权重 epoch 按桶维护：`GET /v1/epoch` 与 `POST /v1/admin/epoch/bump` 增加 `bucket` 参数，多桶时必填，单桶可省（契约变更 7）。

**（2）租约**。每桶一个 `LEASE`。整机仲裁要求全部桶由同一进程管理，所以规定锚点：`buckets` 列表的首项，新桶只追加在末尾。进程先取得锚点租约才尝试其余；锚点丢失则释放全部并退出；非锚点桶的租约丢失或元数据不可用，只停用该桶（卸载其状态，后台重新争取），进程不退出。全部租约在同一周期内续租，因而几乎同时过期，不拉长接管。
取锚点之前先看其余各桶的 `LEASE`。nonce 每进程一个、各桶相同，所以与锚点 `LEASE` 的 nonce 一致的属于同一个持有者，随锚点一起接管；nonce 不同而 ETag 在最近 6 s 内变过的，说明另一个活着的进程用的是另一份列表，本进程保持 Standby 并告警 `anchor_mismatch`（附桶名与持有者），否则滚动修改配置时会出现两个主，各按整机额度发放许可。必须比对 nonce：主被 `kill -9` 时，其余桶都在 2 s 内刚续租过，只看“是否还在续租”会挡住 `flock` 快速接管。刚启动的进程没有 ETag 历史，遇到 nonce 不同的先观察满 6 s。

**（3）两层分配**。带宽与写预算用同一函数，先桶后实例：

```rust
/// 桶级：先保底，再按权重最大最小；work-conserving。要求 Σmin_share ≤ 1。
pub fn hier_share(d: &[f64], w: &[f64], min: &[f64], cap: f64) -> Vec<f64> {
    let floor: Vec<f64> = (0..d.len()).map(|b| d[b].min(min[b] * cap)).collect();
    let rest = cap - floor.iter().sum::<f64>();
    let extra = weighted_max_min(&sub(d, &floor), w, rest);
    add(&floor, &extra)
}
```

- 桶需求＝桶内实例需求之和；桶内再以桶份额为容量调用 `weighted_max_min`。
- offer：目标实例需求无限即其桶需求无限。桶级 offer ＝ `min·cap + read_offers(其余桶的剩余需求, w, rest)`，再以它为容量做桶内 `read_offers`。总复杂度 O(B log B + N log N)。
- GET 许可：桶级保底 `min(need_b, ⌈min_share×总额⌉)`，余量按权重；桶内沿用 DP-07 的 `alloc`。账本仍是整机一本，Σ ≤56。PUT 许可（AV-11）同样处理。

**（4）容量**。水位只看整机用量。需要释放时每次选“占用 ÷ 应得”最大的桶淘汰其最冷的一批叶子：

```text
应得(b) = 总容量 × lw × max(min_share_b, weight_b ÷ Σweight)
循环至释放量足够：b = argmax(占用(b) ÷ 应得(b))，跳过占用 ≤ 总容量×lw×min_share_b 的桶；
                  从 b 取 ≤256 个最冷叶子入墓碑；占用按逻辑字节×ec 计
全部桶都在保底线内仍不够 → 说明盘上有非 kvs3 数据，停止淘汰并告警（writes 已由水位挡住）
```

占用相近时退化为各桶轮流淘汰；大模型写满时小模型桶不低于其保底量。

**（5）故障隔离**。单桶 S3 返回 403、NoSuchBucket 或 MANIFEST `truncated`，只置该桶写门并在 `readyz` 的 `buckets[]` 里标出；每桶独立的持久化与 GC 任务，任务 panic 由监督器（AV-06）按桶重启；连续三次仍失败时，`give_up` 只停用该桶（置写门、卸载状态、60 s 后重新争取），不沿用 AV-06 给 kvcat 其余循环的 `abort`。持目录锁时的 panic 例外：锁已中毒，仍按 AV-06 中止进程。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/config.rs` | `BucketCfg`、`Config::buckets()` | 解析与校验 |
| `crates/kvs3-kvcat/src/bucket.rs` | `BucketRt`、`BucketSet` | 新增：路由、按桶启停 |
| `crates/kvs3-kvcat/src/state.rs`、`gc.rs`、`reconcile.rs`、`persist2/` | 24 处取桶 | 改为按 ns 路由 |
| `crates/kvs3-kvcat/src/shares.rs` | `hier_share`、`Arbiter::recalc` | 两层分配 |
| `crates/kvs3-kvcat/src/dwpd.rs` | 写预算 | 整机一份，按桶拆分 |
| `crates/kvs3-kvcat/src/lease.rs` | 锚点规则 | 多租约 |
| `deploy/kvcat/kvcat.toml`、`deploy/vllm/*.json`、`python/kvs3/tools/lint.py` | 模板与 `_check_shared_catalog` | 允许多模型共用一个 `catalog_url` |

**配置、指标、日志**
- `features.buckets`：表数组，字段见 §3.7；校验：名称唯一、`weight>0`、`0≤min_share≤1`、`Σmin_share≤1`、≤16 个、`s3_bucket` 若给出必须在列。
- 指标：`usage_ratio` 不变；另加 `bucket_bytes{bucket}`、`bucket_evicted_total{bucket}`、`bucket_state{bucket}`。标签基数 ≤16。
- 日志：`bucket_down`、`bucket_up`、`anchor_mismatch`、`evict_plan`（各桶占用、应得、本轮释放）。

**兼容、开关与回滚**：从“每桶一个 kvcat”合并：逐个停旧 kvcat，把桶加入列表后重启，新进程按现有元数据路径 `kvcat-meta/{bucket}/` 直接接管；漏停一个时新进程停在 Standby 并指明是哪个桶。回滚：删去 `buckets`，恢复多进程；元数据布局不变。HEAD 引擎不带 `bucket` 参数取 epoch，多桶时返回 400，故 fenced 模型须先升级引擎。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| AV08-U1 | unit | `hier_share` 随机用例 | Σ ≤cap；需求充足时每桶 ≥保底；无浪费 |
| AV08-U2 | unit | 两桶占用 10:1、权重相同，越过 `hw` | 全部从大桶淘汰，直到比值相等；小桶不低于保底 |
| AV08-C1 | contract | 3 桶各 4 实例同时满需求读写 | GET 许可和 ≤56；读授予和、写授予和 ≤整机；**HEAD 起 3 个 kvcat 时为 3 倍，变红** |
| AV08-C2 | contract | 同一 ns 注册到第二个桶；未知桶注册 | 均为 409 |
| AV08-X1 | e2e | 大模型持续写满，小模型间歇读写 | 小桶 1 h 内占用 ≥保底量，其命中率不降 |
| AV08-X3 | e2e | 主用 [A,B] 运行，备机配置在首部多加一个新桶后启动 | 备机保持 Standby 并告警；许可总和始终 ≤56 |
| AV08-X2 | chaos | 对桶 B 的全部请求注入 403，随后恢复；桶 B 的 GC 任务连续 panic | A、C 的 claim p99 与命中率不变；进程不退出；B 恢复后 ≤90 s 可写 |
| AV08-X4 | chaos | 主管理 3 桶时 `kill -9`，同机备机接管 | 三桶都经 `flock` 路径接管，≤1.5 s 可写；无 `anchor_mismatch` |

**验收标准**：GET 许可总和 ≤56，写预算总和 ≤整机预算；100 实例、3 桶时心跳 p99 ≤1 ms。

**任务拆分**：① 配置与 `BucketRt` 0.75 天；② 24 处路由 0.75 天；③ 两层份额与写预算 0.75 天；④ 两层许可账本 0.5 天；⑤ 按桶淘汰 1 天；⑥ 锚点租约与故障隔离 1 天；⑦ 模板、lint 与 e2e 0.75 天。合计 5.5 天。

**风险**：一个进程的缺陷影响所有模型。由热备（AV-07）与按桶隔离缓解；灰度时先并入小模型桶。另外，若某个桶被列表之外的进程占着，主故障后备机会停在 Standby 而不接管，须按 `anchor_mismatch` 告警先停掉该进程。

### AV-09 稳定实例身份、换代撤销与实例令牌

**目标与关联问题**：RC-95。身份跨重启不变；重启后自己的旧 claim 立即可重新取得；重名被发现并拒绝；一台主机泄露的令牌只能冒充它自己。

**现状**
- `spec_instance_id`（`python/kvs3/compat.py:193-202`）先用显式配置，再用 `engine_id`（每次启动的新 UUID），最后才是 `主机名:pid:dp`。它读取 `data_parallel_rank`，而 vLLM 0.35.0 的 `OffloadingParallelConfig` 没有这个字段，序号叫 `data_parallel_index`（`vllm-0.35.0:vllm/v1/kv_offload/config.py:104`），所以取到的 DP 序号恒为 0。仓库里的 mock 恰好带 `data_parallel_rank`，掩盖了这一点。
- 令牌只有一把共享的（`crates/kvs3-kvcat/src/api.rs:80-82`），owner 与实例 id 全部自报。

**设计**

**（1）身份**。`{prefix}-{host}-{dp}`，`dp` 取 `data_parallel_index`，缺失时回退 `data_parallel_rank`。同一主机上常有多个 vLLM 服务（例如 8 卡跑两个 TP4），它们的主机名与 dp 都相同，若前缀也相同就会互相拒绝，所以默认前缀必须能区分它们（契约变更 8）：

```python
# python/kvs3/compat.py
def _default_prefix(env, cgroup="/proc/self/cgroup") -> str:
    """systemd 单元名（去掉 .service），否则 'vllm'；限定了可见 GPU 时追加其散列。"""
    unit = _systemd_unit(cgroup) or "vllm"
    dev = env.get("CUDA_VISIBLE_DEVICES") or env.get("NVIDIA_VISIBLE_DEVICES") or ""
    if dev and dev not in ("all", "void", "none"):
        unit += "-g" + hashlib.sha256(dev.encode()).hexdigest()[:4]
    return unit

def _canon_id(raw: str) -> str:
    """[A-Za-z0-9._-]{1,64}；有改动时追加原值散列，不同的原值不会变成同一个 id。"""
    s = re.sub(r"[^A-Za-z0-9._-]", "-", raw)
    return s if s == raw and len(s) <= 64 else f"{s[:47]}-{hashlib.sha256(raw.encode()).hexdigest()[:16]}"

def spec_instance_id(spec, explicit="", env=os.environ) -> str:
    par = getattr(_spec_config(spec), "parallel", None)
    dp = getattr(par, "data_parallel_index", None)
    dp = int((getattr(par, "data_parallel_rank", 0) if dp is None else dp) or 0)
    if explicit:                                         # 各 DP rank 共用一份配置，必须再区分
        return _canon_id(f"{explicit}-{dp}" if dp else explicit)
    return _canon_id(f"{_default_prefix(env)}-{socket.gethostname()}-{dp}")
```

显式值含其他字符时也只规范化并记一条 `clamped` 告警，不报错：HEAD 从不校验它（`python/kvs3/config.py:686`），`gpu01:0` 这类写法今天能用，升级后不能因此起不来。实例令牌按规范化后的 id 签发，启动日志打印这个最终值。

DP>1 时每个 EngineCore 是独立实例而共用一份配置，所以显式 `instance_id` 在 `dp>0` 时自动追加 `-{dp}`。只能看序号，不能看 `data_parallel_size`：非 MoE 模型的每个 DP rank 会把后者重置为 1，只保留 `data_parallel_index`（`vllm-0.35.0:vllm/v1/engine/core.py:1774-1778`、`vllm-0.35.0:vllm/config/parallel.py:1420-1427`）。
容器内看不到 systemd 单元名，随附单元由 `kvs3 serve` 显式写入 `instance_id`（EN-28）。`boot_id` 已由 AV-01 引入。

**（2）换代与重名**

```rust
// crates/kvs3-kvcat/src/identity.rs（新增）
pub struct InstanceRec { boot: String, ns: Arc<str>, bucket: u16, build_id: String, caps: Vec<String>,
                         registered_ms: u64, last_hb_ms: u64, last_error: Option<(u64, String)>, peer: IpAddr }
pub enum Admit { New, Same, Replaced { old_boot: String }, Duplicate }
pub fn admit(rec: Option<&InstanceRec>, boot: &str, now: u64) -> Admit {
    match rec {
        None => Admit::New,
        Some(r) if boot.is_empty() || r.boot == boot => Admit::Same,        // 空 boot：HEAD 引擎，不做检查
        Some(r) if now.saturating_sub(r.last_hb_ms) < 5_000 => Admit::Duplicate,
        Some(r) => Admit::Replaced { old_boot: r.boot.clone() },
    }
}
```

注册与心跳走同一判断。`Replaced`：立即 `ClaimTable::revoke(owner, Some(old_boot))`，其许可账面清零。`Duplicate`：409 `duplicate_instance`，引擎置 `DUPLICATE` 位进入 miss-only。
正常重启若快于 5 s 会先得到一次 409，所以引擎对该原因按 2 s 重试 5 次，之后每 60 s 一次。旧进程若在分区后复活，它的心跳会得到 `Duplicate`，不会与新进程来回抢占。kvcat 换主后实例表为空，先到者登记。

**（3）实例令牌**

```rust
pub enum Principal { Instance(Arc<str>), Shared }            // Shared 只在 off、accept 下出现
pub fn authenticate(h: &HeaderMap, keys: &FleetKeys, shared: &[Secret], mode: TokenMode) -> Result<Principal, AuthErr> {
    let tok = bearer(h).ok_or(AuthErr::Missing)?;
    if let Some(id) = h.get("x-kvs3-instance").and_then(|v| v.to_str().ok()) {
        for k in keys.iter() {                                // 当前与前一把
            let want = b64url(&hmac_sha256(k, &[b"kvs3-inst-v1\0".as_slice(), id.as_bytes()].concat()));
            if constant_time_eq(want.as_bytes(), tok.as_bytes()) { return Ok(Principal::Instance(id.into())); }
        }
    }
    if mode != TokenMode::Require && shared.iter().any(|s| s.ct_eq(tok)) { return Ok(Principal::Shared); }
    Err(AuthErr::Invalid)                                     // 401
}
```

`Principal::Instance(id)` 时，请求里出现的实例名必须等于 `id`，否则 403 `identity_mismatch`：心跳路径、`claim.owner`、`publish.owner`、`release.owner`、`report.instance`、`register.instance`、delta 的 `instance`。每次校验 1–2 次 HMAC-SHA256，约数微秒（推导），不需要令牌表。

**（4）签发**。`kvcat issue-token --key-file F --instance A --instance B` 逐行输出 `实例名 令牌`。引擎的 `catalog_token_file` 接受两种行：只有令牌（共享令牌或单实例），或“实例名 令牌”，取与自身 id 相同的一行。DP=8 的主机放一个 8 行文件即可。`K_fleet` 只存在于 kvcat 主机，不下发。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `python/kvs3/compat.py` | `spec_instance_id` | 重写 |
| `crates/kvs3-kvcat/src/identity.rs` | `InstanceRec`、`admit`、`authenticate`、`FleetKeys` | 新增 |
| `crates/kvs3-kvcat/src/api.rs` | `check_auth`（`crates/kvs3-kvcat/src/api.rs:80-82`）及各处理函数 | 取得 `Principal` 并比对 |
| `crates/kvs3-engine/src/kvcat_client.rs`、`lib.rs` | 请求头、`load_catalog_token`、`boot_id` | 附 `X-KVS3-Instance`；按行取令牌 |
| `tests/mock_vllm/vllm/v1/kv_offload/tiering/base.py` | `data_parallel_rank` | 改为 `data_parallel_index`，与 0.35.0 一致 |

**配置、指标、日志**：kvcat `features.instance_tokens`（`off`、`accept`、`require`）、`features.fleet_key_file`（0600，至多两行：当前、前一把，每行 ≥64 位十六进制；契约变更 6）。指标沿用 `http_requests_total{route,status}` 的 401、403，tier `register_rejected_total{reason="duplicate_instance"}`。日志 `instance_replaced`、`instance_duplicate`、`identity_mismatch`；不得输出令牌。

**兼容、开关与回滚**：R5.3 先 `accept`，旧引擎凭共享令牌继续工作；`GET /v1/admin/instances` 显示每个实例用的是哪种令牌，全部切换后才设 `require`。实例名变化会使以旧 UUID 设置的开关失配（HEAD 本来就无法跨重启匹配）。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| AV09-U1 | unit | 两个服务同主机不同可见 GPU；DP 0…7；超长主机名；显式 id，含 `gpu01:0`、`gpu01-0` 与 200 字符各一 | 全部互异、稳定、符合字符集与长度，且都不抛异常；**HEAD 重启后变化，变红** |
| AV09-U2 | unit | `admit` 全部分支，含旧进程复活 | 新者持续有效，旧者持续 409 |
| AV09-C1 | contract | 真实 vLLM 0.35.0 以 DP=2 构造配置对象，MoE 与非 MoE 各一次，启动两遍 | 两个 rank 的 id 不同，显式与默认配置皆然；两遍之间不变；**HEAD 每次启动都变，变红** |
| AV09-C2 | contract | A 的令牌配 B 的 id、篡改 owner、过期的前一把密钥 | 401 或 403；当前与前一把均可用 |
| AV09-X1 | e2e | A 持有 200 个 claim 时 `kill -9` 并立即重启 | 首次成功注册后 ≤100 ms 内这些键可重新 `granted` |

**验收标准**：上表通过；100 个实例令牌校验时 kvcat 内存无令牌表。

**任务拆分**：① 身份生成与契约用例 1 天；② 换代与重名 1 天；③ 令牌、签发与比对 1 天；④ e2e 与文档 0.5 天。合计 3.5 天。

**风险**：Kubernetes 以外的容器若每次重建都换主机名，身份仍会变化。启动日志打印最终 id，部署文档要求固定 `--hostname` 或显式配置。

### AV-10 持久开关规则与实例列表

**目标与关联问题**：RC-87。隔离决定以规则保存，跨实例重启、kvcat 重启、主备切换仍然有效，可在实例出现之前预置。

**现状**：`set_flags` 改内存里的 `Instance`（`crates/kvs3-kvcat/src/state.rs:2209-2219`），未知实例返回 404（`crates/kvs3-kvcat/src/api.rs:263-279`）。

**设计**

规则是整机级的，不属于任何 ns，而 WAL 按 ns 划分；写进某个 ns 的 WAL 会随该 ns 回收而消失。因此改存独立对象 `kvcat-meta/{bucket}/RULES`，每个桶各一份相同内容，WAL type 8 保留不用（契约变更 4）。

```json
{"format":1,"rev":12,"rules":[
  {"id":"iso-gpu07","match":{"instance":"*-gpu07-*","bucket":"","ns":""},
   "read":true,"write":false,"reason":"坏内存","by":"ops","created_at_ms":1798000000000,"expires_at_ms":0}]}
```

- 匹配：非空字段须全部满足；`instance` 支持 `*` 通配。多条命中时取“与”：任一条禁止即禁止。上限 256 条、64 KiB。
- 写入：`PUT /v1/admin/rules` 带 `expect_rev` 与完整规则集。流程为校验 → `rev+1` → 对锚点桶 `put_if_match` 成功 → 换入内存并立即生效 → 其余桶尽力写入，后台补齐。`expect_rev` 不符返回 409。先落盘后生效。
- 加载：接管时读全部桶的 `RULES`，取 `rev` 最大者，并补写落后的桶。
- 求值：每实例缓存 `(rev, ns) → (read, write)`；`rev` 变化或越过规则集中最近的到期时刻才重算，256 条约 10 µs（推导）。
- 生效：心跳 1 s ±20% 带回，最坏 1.2 s；claim 在服务端即时拒绝（答 `busy`）。
- 现有 `POST /v1/admin/instances/{id}/flags` 保留，转成 id 为 `flag:{id}` 的规则，读写都放开时删除该规则；未知实例不再 404，返回 200 并注明“已预置”。

`GET /v1/admin/instances` 返回数组，每项：`instance_id`、`boot_id`、`ns`、`bucket`、`build_id`、`caps`、`token`（`shared`、`current`、`previous`）、`peer`、`last_heartbeat_ms`、`applied_seq`、`seq_lag`、`read_offer_bytes_per_s`、`get_permits`、`put_permits`、`claims`、`read_enabled`、`write_enabled`、`rules`（命中的规则 id）、`last_error`。离线实例保留 24 h。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/rules.rs` | `RuleSet`、`eval`、`load`、`store` | 新增 |
| `crates/kvs3-kvcat/src/api.rs`、`admin.rs` | 三条管理路由 | 新增；`set_flags` 转规则 |
| `crates/kvs3-kvcat/src/state.rs` | `heartbeat`、`claim` | 读规则结果 |

**配置、指标、日志**：无新配置。指标 `rules_active`、`rules_rev`。日志 `rule_changed`（操作者、前后差异）、`rule_matched`（实例首次被某规则命中时）。

**兼容、开关与回滚**：首次升级无 `RULES`，视为空集。回退到 R5.2 后规则不生效，须改用 `/run/kvs3/disable`（`crates/kvs3-engine/src/config.rs:11`）。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| AV10-U1 | unit | 通配、组合、到期、多条冲突 | 与逐条暴力求值一致 |
| AV10-C1 | contract | 两个管理端并发 PUT | 恰一个成功，另一个 409 |
| AV10-X1 | e2e | 隔离写入后依次重启实例、kvcat、切换主备、停心跳 6 分钟 | 始终 `write_enabled=false`；**HEAD 四种情形均恢复为 true，变红** |
| AV10-X2 | e2e | 对未注册实例预置规则后启动它 | 首个心跳即被隔离 |

**验收标准**：上表通过；规则 ≤2 s 生效；开关规则 RPO 0（KPI-41）。

**任务拆分**：① 规则对象、求值、加载 1 天；② 路由、实例列表与 e2e 1 天。合计 2 天。

**风险**：通配写得过宽会关掉整个舰队。`PUT` 响应返回当前命中的实例数，命中超过半数时要求带 `force=true`。

### AV-11 舰队 PUT 动态许可与控制环抖动

**目标与关联问题**：RC-80。写并发由服务端按实际写者分配，`fleet_size` 不再限制可配置性；控制环错开。

**现状**：`put_sem` 固定（`crates/kvs3-engine/src/put.rs:816`、`crates/kvs3-engine/src/put.rs:322`）；校验要求 `max_inflight_puts ≤ 28 // fleet_size`（`python/kvs3/config.py:515`，EN-04 改为夹取）。引擎无论有没有数据都上报固定写需求（`crates/kvs3-engine/src/lib.rs:2641-2644`），100 实例时每个只得约 10 MB/s，真正要写的实例拿不到余量。

**设计**

1. **账本**。复用 DP-07 的 `LedgerRow` 与先收后放规则，总额 28，`need=min(⌈put_backlog_bytes÷行大小⌉, put_permits_cap)`，`put_permits_cap` 即引擎的 `io.max_inflight_puts`；每写者至少 1 个。写者超过 28 时每 2 s 轮转一次：选 28 个各给 1，其余给 0。DP-14 已把 `put_sem` 换成 `PermitGate` 的第二个实例，本项只动态设置它的上限：`min(io.max_inflight_puts, put_permits)`；5 s 无心跳时用 `clamp(28 ÷ 最后已知活跃实例数, 1, 本地上限)`。
   轮转时延（推导）：100 个写者须 ⌈100÷28⌉＝4 轮，最长等待约 8 s，加交接 ≤2 s，远小于 60 s。单行 16–20 MiB 在 28 路并发、0.996 GB/s 写预算下约 0.5–0.6 s，一轮内必能写完至少一行。
   PUT 许可只在 `upload_one` 真正发送期间持有；RDMA 结果未决的等待期内归还（与 DP-20 一致）。
2. **写授予按积压计算**。`write_demand = put_backlog_bytes÷1 s`；无积压的实例得到 `read_offers` 同法算出的“写 offer”，作为其令牌桶的补充速率，新作业到来即可使用。各实例授予之和在有积压时不超过写预算；空闲实例累积量以桶容量（4 GiB）为限。
3. **抖动**。`delta_loop`、`report_loop`、快照重载、重注册统一改用下面的 `Jitter`；心跳的周期与抖动已由 DP-07 的 `HbPacer` 决定，本项只给它补上随机首相位：

```rust
/// 首次相位在 [0, period) 均匀分布，其后每次 period×U(0.8, 1.2)；从上次完成时刻起算，不补发积压。
pub struct Jitter { period: Duration, rng: XorShift64, first: bool }
impl Jitter { pub async fn tick(&mut self) { tokio::time::sleep(self.next()).await } }
```

   种子取 `boot_id`。首次相位随机化必不可少：只有周期抖动时，同时启动的 100 个实例首拍仍然重合，峰均比 9.9（模型）。
4. kvcat 恢复后，引擎的快照重载在 0–2 s 内均匀错开；服务端对 `/snapshot` 并发限 8，超出答 503 加 `Retry-After`（与 CP-07 的过载保护合并实现）。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/shares.rs` | `Arbiter::recalc`、`alloc` | 启用 `put` 行；写需求口径 |
| `crates/kvs3-engine/src/budget.rs` | `Jitter`、`HbPacer` | 前者新增，后者加首相位；写许可的生效值与退化口径 |
| `crates/kvs3-engine/src/lib.rs` | `heartbeat_loop`、`delta_loop`、`report_loop` | 换用 `Jitter`；上报 `put_backlog_bytes`、`put_permits_held`、`put_permits_cap`；`set_limit` |

**配置、指标、日志**：kvcat `features.put_permits_total`：0 或 1–1,024，默认 28；0＝不下发。指标 `permits{op="put",kind}`、tier `write_rows_total{result}`。

**兼容、开关与回滚**：旧引擎不受控，按静态值写。`put_permits_total=0` 恢复静态行为。`io.max_inflight_puts` 仍是单实例上限；是否放宽由 EN-13 的 PUT 标定决定。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| AV11-U1 | unit | 100 写者轮转 60 s，叠加丢包与实例死亡 | Σ`held` ≤28；存活的写者各 ≥5 次获得许可 |
| AV11-C1 | contract | 100 个模拟引擎均有积压，每 PUT 0.5 s | 60 s 内每个至少写入 1 行；在途 ≤28 |
| AV11-C2 | contract | 100 引擎同时启动，启动 10 s 后统计 60 s | 每 100 ms 请求数峰均比 ≤2；**HEAD 约为 10，变红** |
| AV11-C3 | contract | 1 个写者、99 个空闲 | 写授予 ≥0.9 倍写预算；**HEAD 约 1%，变红** |
| AV11-X1 | chaos | kvcat 黑洞 600 s 后恢复 | 恢复后首分钟请求峰值 ≤稳态 2 倍；RPC p99 <20 ms |

**验收标准**：上表通过；`fleet_size=100` 可启动；实例数 8→64 时舰队 PUT 并发 5 s 内收敛到 ≤28。

**任务拆分**：① 账本启用、写需求口径 1 天；② 引擎侧上限下发、退化口径与抖动 1 天；③ 100 实例与黑洞用例 0.5 天。合计 2.5 天。

**风险**：写者很多时单作业拉长，超过截止期只写出前缀。DP-14 按可负担量截断，未写部分记为跳过，不算失败。

### AV-12 令牌轮换、多代恢复与重建命令

**目标与关联问题**：RC-86。三类密钥可在线轮换；目录写坏时回退到最近 4 代之一；元数据桶全失时由对象元数据重建（KPI-28）。

**现状**：kvcat 启动时读一次令牌文件（`crates/kvs3-kvcat/src/config.rs:316-324`），引擎首次建客户端时读一次（`crates/kvs3-engine/src/lib.rs:2057-2067`），401 不重载；`state-latest.zst` 原地覆盖，没有历史代；`kvcat` 只有 `--config` 一个参数（`crates/kvs3-kvcat/src/main.rs:27-45`）。

**设计**

**（1）密钥文件**。`SecretFile` 统一处理 `auth_token_file`、`admin_token_file`、`fleet_key_file`：至多两行，首行为当前、次行为前一把，两把都接受。每 1 s 查 `(mtime, 长度, inode)`，变化即重读，先过 SE-04 的凭据判定再原子换入；权限或内容不合法时保留旧值并告警。引擎对 `catalog_token_file` 同样每 1 s 检查；收到 401 时立即重读并重试一次（每秒至多一次）。

```text
kvcat rotate-token begin  --file /etc/kvs3/fleet.key --config a.toml --config b.toml
                                                         # 原子改写为“新、旧”两行；主备共用此文件，等两者都读到才返回 0
kvcat issue-token --key-file /etc/kvs3/fleet.key --instance ... # 分发到各主机的 catalog_token_file，引擎 ≤2 s 生效
kvcat rotate-token finish --file /etc/kvs3/fleet.key --config a.toml --config b.toml
                                                         # 先查 /v1/admin/instances：仍有实例用旧令牌则返回 75；否则只留新的一行
```

`begin` 轮询 `--config` 所列各实例管理端口上的 `secret_generation{file}`，全部变为新值才算成功；10 s 内未变则返回 75，不得进入第二步：引擎若先拿到新令牌而 kvcat 还只认旧的，就会出现 401。重跑时文件已是两行则不再生成，只继续等待。
改写方式为同目录临时文件、`fsync`、改名，并保留原属主与模式。共享令牌的轮换步骤相同，第二步改为分发新令牌本身。先 kvcat 后引擎，窗口内新旧都有效，所以全程没有 401。
本项全部子命令不交互，退出码为：0 成功，75 暂时失败（存储不可达、租约被占），78 参数或配置错误，70 内部错误，与 `design/delivery.md` 1.3 节一致。

**（2）恢复**。

```text
kvcat restore --bucket B --ns N --list                       # 代号、写出时刻、对象数、last_seq、能否读全
kvcat restore --bucket B --ns N --generation G [--until MS]  # 有活动主时调用其 POST /v1/admin/ns/{ns}/rollback，否则自行取得租约离线执行
```

在线路由另起名为 `rollback`，请求体 `{"generation":u64,"until_ms":u64?}`（契约变更 12）：`/v1/admin/ns/{ns}/restore` 已由 CP-13 用作解除冻结，共用一条路由会把“解冻”执行成“回退”。命令行从 `--config` 所列配置文件取管理地址（可重复，主备各一份），答 421 的换下一个。

1. 该 ns 置 Restoring：只它答 503；冲刷未落盘记录（`flush_now`），再停掉它的 WAL、checkpoint 与删除任务。
2. 读 `manifest/{G:016x}.json`。带 `--until` 时要求它的 `written_at_ms ≤ until`，否则以 78 拒绝并列出可用的更早代：更晚写出的分片里已含 until 之后的变更，回退不会生效。随后取其 256 个分片，从该代 `wal_floor` 重放到末尾，或到 `at_ms ≤ until` 为止，得到恢复点 R。
3. 以更高的 `writer_epoch` 重新 CAS `LEASE`，对本桶各 ns 重新落 FENCE，其 `fork_seq` 仍是各自当前的末尾。
4. 写出全部新分片，最后以一次 CAS 换入 MANIFEST：`wal_floor` 指向 FENCE 之后，避免下次启动又重放被舍弃的记录；`history` 中本次时间线的 f 记为 R。
5. 解除 Restoring，该 ns 再隔离 20 s（AV-04），期间不删除。

第 4 步的 CAS 之前崩溃等于没有恢复过，旧 MANIFEST 与日志原样有效，重新执行即可。CAS 之后，热备发现 MANIFEST 的 `history` 与自己重放到的不同而整体重载（AV-07），不会带着恢复前的状态接管。
本地 seq 大于 R 的引擎据时间线自动重载。恢复点之后被删的对象会以 Present 出现，首次读到 404 后由 absent 上报纠正；恢复点之后新写的对象由对账收编。任一代引用的分片与 WAL 都未删除（CP-10 第 6 条），所以不带 `--until` 的恢复只修复损坏的分片，不丢变更。

**（3）重建** `kvcat rebuild --bucket B [--ns N] [--concurrency 64] [--dry-run]`。
- 数据来源：`GET /{bucket}?list-type=2&metadata=true&prefix=…`，RustFS 1.1.0 的扩展（`rustfs-1.1.0:rustfs/src/app/bucket_usecase/listing.rs:706-712`）。每个 `Contents` 带 `UserMetadata`，子元素名即去掉 `x-amz-meta-` 前缀的键（`rustfs-1.1.0:rustfs/src/app/bucket_usecase/listing.rs:269-280`、`rustfs-1.1.0:crates/utils/src/obj/metadata.rs:140`）；逐条按该对象的读权限过滤（`rustfs-1.1.0:rustfs/src/app/bucket_usecase/listing.rs:405-414`），kvcat 账号对 `kv/*` 有 Get，无需新授权。
- 并行：先以 `delimiter=/` 列出 ns，再按 `kv/{ns16}/{h0h1}/` 分 256 段，64 路并发，每页 1,000 条。首页没有 `UserMetadata` 时退回 256 路 HEAD。
- 校验沿用 `parse_adopt_meta`（`crates/kvs3-kvcat/src/reconcile.rs:34-69`），另查 `Size==kv-len`；不合格者只记录，不删除。`t_store`、`t_access` 取 `LastModified`。
- 产出：直接写 v2 分片与 MANIFEST（首建用 `put_if_absent`，已有则要求 `--force`），落 FENCE。`history` 记 `{t:本次 epoch, f:0}`，使全体引擎与仍在运行的热备整体重载。描述符留空，由首个注册的引擎补上；`_ns/{ns16}.json` 只在引擎连不上 kvcat 时才写过（`crates/kvs3-engine/src/lib.rs:1959-1979`），有则采用，不能依赖。
- 估算（推导）：10M 对象 10,000 页，每页 0.3 s 时 64 路约 47 s，每页 2 s 时约 5.2 分钟；内存 10M×128 B＝1.28 GB。每页实际耗时【待实测，EN-13】。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/secret.rs` | `SecretFile` | 新增（`Secret` 类型由 SE-03 定义，先合入者建文件） |
| `crates/kvs3-kvcat/src/main.rs`、`cli.rs` | 子命令 `serve`（默认）、`rotate-token`、`issue-token`、`restore`、`rebuild` | 新增 |
| `crates/kvs3-kvcat/src/persist2/restore.rs`、`rebuild.rs` | 恢复、重建 | 新增 |
| `crates/kvs3-common/src/s3/{mod,http1}.rs`、`crates/kvs3-mocks3/src/api.rs` | `ListOpts.metadata`、`ListEntry.user_meta` | 在 CP-13 的 LIST 接口上增加 |
| `crates/kvs3-kvcat/src/api.rs` | `POST /v1/admin/ns/{ns}/rollback` | 新路由 |
| `crates/kvs3-engine/src/lib.rs`、`kvcat_client.rs` | `timer_loop`、令牌持有方式 | 文件变化重载；401 重试一次 |
| `docs/ops-runbook.md` | 轮换、恢复、重建、失败 ns 处置 | 新增四节 |

**配置、指标、日志**：无新配置键。指标 `secret_generation{file}`（内容散列前 32 位，便于核对各处一致）、`restore_seconds`。日志 `secret_reloaded`、`restore_done`、`rebuild_progress`（每 10 s）。

**兼容、开关与回滚**：HEAD 把整个文件去首尾空白后当作一把令牌，两行文件会变成错误令牌；回退到 HEAD 前先执行 `finish`。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| AV12-U1 | unit | `SecretFile`：一行、两行、空、权限错误、改写中途读取 | 非法时保留旧值 |
| AV12-C1 | contract | 备机 SIGSTOP 时执行 `rotate-token begin`，恢复后重跑 | 首次 ≤11 s 返回 75；重跑返回 0，文件中的新密钥与首次相同 |
| AV12-X1 | e2e | 8 引擎持续流量下完整轮换三类密钥各 20 次 | 401 为 0，无重启；**HEAD 须重启，变红** |
| AV12-X2 | e2e | 破坏一个分片、破坏最新 MANIFEST | 恢复后摘要与破坏前一致 |
| AV12-X3 | e2e | 全部误墓碑后用 `--until` 回到事发前；另选一代写出时刻晚于 until 的清单 | 对象数恢复；引擎 2 s 内重载；后者被拒绝且目录不变 |
| AV12-X4 | chaos | 热备在线时执行 X3 的恢复，分别在最终 CAS 之前、之后 1 s 内 `kill -9` 主 | 备机接管后的目录摘要：前者等于恢复前，后者等于恢复后；未带 `history` 比对的变体在后者必须失败 |
| AV12-R1 | real | RustFS 1.1.0 上 1M、10M 小对象，清空元数据桶后重建 | 10M ≤10 分钟目标、30 分钟硬门限；抽样 1,000 键读回正确（GR-04） |

**验收标准**：上表通过；恢复按手册由未参与开发的人完成，≤10 分钟。

**任务拆分**：① `SecretFile`、轮换与签发命令 1 天；② 恢复 1 天；③ 重建与 LIST 扩展 1 天；④ 手册与演练 0.5 天。合计 3.5 天。

**风险**：重建期间引擎仍在写。重建进程持有租约，在役的 kvcat 都是备机，引擎的发布得到 421 并留在本地有界队列；重建完成后发出，LIST 之后写入的对象由此补齐，溢出的由对账收编。

### DP-18 舰队集中放行实验

**目标与关联问题**：RC-07（舰队级部分）。检验“把许可集中给少数实例”能否让平均 TTFT 改善 ≥10%，且最差实例劣化 ≤20%；不达标就删除代码，只留结论。

**现状**：DP-07 之后，争用时各实例平分许可，多个长加载同时推进、同时接近各自的停止线。

**设计**
- 只改 `alloc` 的次序，不改准入口径。`read_focus=on` 且读者 ≥2 时，按 `剩余积压 ÷ (1+活跃时长/5 s)` 升序排列（与引擎内 `sched::priority` 同式，`crates/kvs3-engine/src/sched.rs:4-6`），依次给足 `min(need, 32)` 直到用完；其余实例得 0，但连续为 0 超过 1 s 者先给 2。
- 先仿真后实现。流体模型（16 实例、70B 模板系数、可用 10.35 GB/s、8K–128K 混合、每组 6 个种子）的结果：

| 链路负载率 | 0.3 | 0.6 | 1.0 | 1.5 |
|---|---:|---:|---:|---:|
| 只改次序：平均 TTFT 改善 | 4.5% | 5.6% | 6.4% | 5.2% |
| 只改次序：最差实例 TTFT 变化 | −4.9% | −6.7% | −5.7% | −5.7% |
| 次序与准入都按“集中后带宽”计算：平均 TTFT 改善 | 2.3% | −9.0% | −49% | −105% |

第三行说明不能同时放宽准入：先到者乐观入场后会被后来的短作业反复插队。第一行低于 10% 门槛，因为公平份额下的准入已经把大部分争用挡在外面。**先验判断是大概率不达标**，所以把真实轨迹仿真放在写代码之前，作为止损点。

- 实施分三步：① 用 `benches/` 的真实长度分布与到达过程重放仿真，任何负载率下都 <8% 即结束并归档；② 否则实现上述分支；③ 16 个真实引擎＋零拷贝对端＋真实 kvcat，ABBA 对比。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `proof/spikes/read-focus/` | 仿真脚本、轨迹、结论 | 新增，无论结果都保留 |
| `crates/kvs3-kvcat/src/shares.rs` | `alloc` 的集中分支、`Member.active_since` | 仅第 ① 步通过后加入 |

**配置、指标、日志**：`features.read_focus`：`off`、`on`，默认 `off`。复用 `permits{op="get",kind}`。

**兼容、开关与回滚**：只影响 kvcat 分配，引擎无感；关闭即恢复 DP-07 行为。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP18-U1 | unit | 随机读者集合 | Σ ≤总额；无实例连续 >1 s 为 0 |
| DP18-U2 | unit | `read_focus=off`，随机读者集合 | 分配与 DP-07 的 `alloc` 逐项相同 |
| DP18-P1 | perf | 16 引擎，负载率 0.6、1.0、1.5 各 10 分钟，ABBA 5 对 | 平均 TTFT 改善的 95% 区间下界 ≥10%，最差实例劣化 ≤20% |

本项是收益实验，不修复现有缺陷，因此没有在 HEAD 上变红的用例。

**验收标准**：满足 DP18-P1 才默认开启；否则删除分支与开关，结论写入 `proof/spikes/read-focus/RESULT.md`。

**任务拆分**：① 轨迹仿真 0.5 天；② 实现 1 天；③ 对比与结论 1 天。合计 2.5 天；第 ① 步止损时实际 0.5 天。

**风险**：模型不含服务端磁盘争用与 GPU 排队，两者都可能放大或抵消收益，结论以 DP18-P1 为准。

### SE-03 控制面 TLS、独立监听与密钥脱敏

**目标与关联问题**：RC-97（控制面部分）、RC-101（密钥脱敏部分）。启用 TLS 后抓包看不到令牌与键；管理接口默认只在本机监听；日志、`Debug`、panic 输出中不出现密钥。数据面不加密（主文档 §7.3）。

**现状**：见 §1.1 末行。`HttpClient` 的连接池与收发函数固定使用 `TcpStream`（`crates/kvs3-common/src/s3/http1.rs:118-126`、`crates/kvs3-common/src/s3/http1.rs:1225-1230`），而数据面热路径依赖这一点。

**设计**

**（1）依赖**：`rustls` 0.23、`tokio-rustls` 0.26（关闭默认特性，启用 `ring`、`std`，只开 TLS 1.3），`arc-swap` 1.9。经 EN-15 的许可证与漏洞门禁合入。所用接口已对照这些版本的源码核对。

**（2）服务端**。`axum::serve` 接受自定义 `Listener`（锁文件为 axum 0.8.9，`Cargo.lock:35-36`）。握手不能放在 `accept` 里串行等待，否则一个不说话的客户端就能挡住所有新连接：

```rust
// crates/kvs3-kvcat/src/tls.rs（新增）
pub struct TlsListener { rx: mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>, local: SocketAddr }
impl axum::serve::Listener for TlsListener {
    type Io = tokio_rustls::server::TlsStream<TcpStream>;
    type Addr = SocketAddr;
    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.rx.recv().await { Some(x) => x, None => std::future::pending().await }
    }
    fn local_addr(&self) -> io::Result<SocketAddr> { Ok(self.local) }
}
// 接收任务：accept → try_acquire 握手许可（1,024 个），取不到就关闭该连接 → spawn { timeout(2 s, acceptor.accept(tcp)) → tx.send }；失败只计数
```

许可用尽时不能等待：接收任务一停，正常连接就全部排在沉默的客户端之后，最长等 2 s。axum 0.8.9 只为 `TcpListener` 与 `TapIo` 提供 `ConnectInfo<SocketAddr>`（已核对源码），所以 `TlsListener` 外套一层 `tap_io(|_| {})`，AV-09 取对端地址的写法在两种监听下相同。

证书经 `rustls::server::ResolvesServerCert` 返回 `ArcSwap<CertifiedKey>`；每 5 s 查文件变化，解析成功且私钥匹配才换入，已建立的连接不受影响。到期前 14 天告警。

**（3）客户端**。新增只供控制面使用的 `CtlClient`（`crates/kvs3-common/src/ctl_http.rs`）：连接类型为 `enum Conn { Plain(TcpStream), Tls(Box<client::TlsStream<TcpStream>>) }`，实现 `AsyncRead`、`AsyncWrite`；`build_head`、`read_response` 等改为对 `S: AsyncRead + AsyncWrite + Unpin` 泛型，S3 路径单态化后行为不变，由 GP-09 的指令数门禁确认。`KvcatClient` 换用它。
服务器身份用 `features.control_tls_ca`（PEM 路径，契约变更 6）校验，URL 里是 IP 时要求证书含该 IP 的 SAN。没有“跳过校验”选项。客户端身份仍由实例令牌证明，不做 mTLS。
`catalog_url`、`catalog_urls` 放开 `https://`（`python/kvs3/config.py:13`、`crates/kvs3-engine/src/config.rs:414-416`）；`endpoints` 继续只允许 `http://`。

**（4）监听拆分**

| 监听 | 默认地址 | 路由 |
|---|---|---|
| 数据 | `listen` | `/v1/ns/*`、`/v1/instances/*`、`/v1/epoch`、`/v1/healthz`、`/v1/readyz`、`/metrics` |
| 管理 | `admin_listen`＝`127.0.0.1:7071` | `/v1/admin/*`，另含 `healthz`、`readyz`、`metrics` |

数据端口上的 `/v1/admin/*` 返回 404，消息写明新地址。`admin_listen=""` 恢复合并监听。

**（5）脱敏**。`kvs3_common::secret::Secret(Box<str>)`：`Debug` 输出 `Secret(***)`，不实现 `Display`、`Serialize`，取值只能经 `expose()`，比较用常量时间 `ct_eq`。替换 `Credentials` 三个字段、kvcat `Config` 的 `auth_token`、`admin_token`、`access_key`、`secret_key`、`KvcatClient.token`、`FleetKeys`。`Config` 去掉 `Serialize`；`GET` 类诊断输出改用显式白名单结构。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/secret.rs`、`ctl_http.rs` | `Secret`、`CtlClient`、`Conn` | 新增 |
| `crates/kvs3-common/src/s3/http1.rs`、`sigv4.rs` | 收发函数泛型化、`Credentials` | 改 |
| `crates/kvs3-kvcat/src/tls.rs`、`main.rs`、`api.rs`、`config.rs` | 监听、路由拆分、密钥字段 | 新增、改 |
| `crates/kvs3-engine/src/kvcat_client.rs`、`config.rs`、`lib.rs` | 换客户端、放开 https、CA 加载 | 改 |
| `python/kvs3/config.py` | `_CATALOG_RE`、`features` 键 | 改 |

**配置、指标、日志**：两侧 `features.control_tls`：`off`、`on`，默认 `off`；kvcat `tls_cert`、`tls_key`、`admin_listen`；tier `control_tls_ca`。`on` 时：kvcat 缺证书拒绝启动；引擎遇 `http://` 的目录地址报配置错误。指标 `tls_cert_not_after_seconds`、`tls_handshake_failures_total`。

**兼容、开关与回滚**：同一端口不同时接受明文与 TLS。切换：kvcat 备机改 `on` 并换端口 → 引擎 `catalog_urls` 同时列出新旧地址 → 切主 → 旧实例改 `on` → 引擎去掉旧地址。回滚按相反次序。`admin_listen` 默认值会使远程访问 7070 管理接口的脚本得到 404，列入 R5.3 发布说明。

**测试**

| 编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| SE03-C1 | contract | 启用 TLS，抓取全部控制面流量并搜索令牌、实例名、键 | 命中 0；**HEAD 明文可见，变红** |
| SE03-C2 | contract | 错误 CA、过期证书、SAN 不符、TLS 1.2 客户端 | 全部握手失败，引擎退化而不崩溃 |
| SE03-C3 | contract | 500 个只建连不握手的客户端；再增至 2,000 个 | 前者正常客户端握手 p99 ≤50 ms；后者接收任务不停顿，多出的连接被立即关闭，进程 RSS 增量 ≤64 MB |
| SE03-X1 | e2e | 持续流量下更换证书 20 次，其中 5 次写入坏文件 | 请求失败 0；坏文件不生效并告警 |
| SE03-U1 | unit | 对全部含密钥类型格式化 `{:?}`；在持有密钥的函数内触发 panic | 输出不含密钥；CI 另扫描进程日志与 `/metrics` |
| SE03-P1 | perf | 100 实例控制面负载，TLS 开与关 | claim、delta、heartbeat p99 增量 <1 ms；kvcat CPU 增量 <0.1 核 |

**验收标准**：上表通过；默认安装下从其他主机访问 7071 被拒绝连接。

**任务拆分**：① `Secret` 与替换、扫描用例 0.75 天；② `TlsListener` 与证书热更新 0.75 天；③ 监听拆分 0.5 天；④ `CtlClient` 与引擎接入 1 天；⑤ 契约与性能用例、切换手册 0.5 天。合计 3.5 天。

**风险**：证书过期使控制面整体中断。引擎此时沿用本地视图只读、不写，不影响请求；14 天与 3 天两级告警，手册给出换证步骤。

## 3. 契约变更记录（已并入主文档）

以下各条已全部并入主文档，本表只作追溯；正文以“契约变更 *n*”引用。

| 编号 | 位置 | 变更 | 理由 |
|---:|---|---|---|
| 1 | §3.4 HeartbeatRequest | 新增 `get_permits_held:u32?`、`put_permits_held:u32?`（引擎此刻占用上界；缺省＝不受控）、`get_permits_cap:u32?`、`put_permits_cap:u32?`（引擎此刻最多用得上多少＝本地上限与拥塞窗口的较小者；缺省＝不限）、`hb_seq:u64`（0＝无；同一 `boot_id` 内逐次加一）、`timeline:u64`（0） | 没有回报值，服务端无法判断收缩是否已生效，“总和恒 ≤56”不可实现；没有上限，唯一的读者会占住全部 56 个而只用得上 32 个，新读者首个许可的 p90 由 4 ms 变为 279 ms（模型）；没有编号，迟到的旧心跳会让账面少记占用；`timeline` 用于计算逐引擎的 `fork_seq` |
| 2 | §3.4 HeartbeatResponse、Delta | 响应新增 `read_readers:u32?`（活跃读者数）；`tentative` 对带 `instance` 参数的请求按段下发，每条另带 `rows:u32`（1）、`last16:string`（""）、`last_eta_ms:u64`（0），与 `design/tier-policy.md` 的差异 D13 相同 | 退化公式要除以读者数，而 `read_active_instances` 是 ns 内活跃实例数；逐键下发在 100 实例时约 380 MB/s，只给段首又无法估算等待是否值得 |
| 3 | §3.2 MANIFEST、§3.4 `fork_seq` | 新增 `history:[{t:u64,f:u64}]`（≤16）与可选 `meter:{used,total,accounted,at_ms}`；`fork_seq` 定义为“请求方时间线之后各次切换的最小值” | 引擎错过中间一次切换时，只看最近的 `fork_seq` 会保留错误视图 |
| 4 | §3.1、§3.2 | 新增元数据键 `kvcat-meta/{bucket}/RULES`（If-Match）与 `kvcat-meta/{bucket}/_probe/{nonce16}`；WAL type 8 改为保留 | 规则是整机级的，WAL 按 ns 划分且随 ns 回收 |
| 5 | ADR-13、§3.7 | “任一读数失败即停写”改为“失败数 >⌊总数÷10⌋ 且持续 30 s 才停写，其余告警”；`smart_devices` 缺省由挂载点推导，推导不出才算失败；写量读 `/sys/dev/block/*/stat` | 单盘故障是最常见的硬件故障，RustFS 仍可写；原默认会让只换二进制的升级在 60 s 后停写 |
| 6 | §3.7 | 新增 kvcat `advertise_addr`、`fleet_key_file`，tier `control_tls_ca` | 备机地址、舰队密钥、CA 都需要配置来源 |
| 7 | §3.4 | `GET /v1/epoch`、`POST /v1/admin/epoch/bump` 增加 `bucket` 参数，多桶时必填 | epoch 按桶维护 |
| 8 | §3.5 | `prefix` 默认取 systemd 单元名（无则 `vllm`），限定可见 GPU 时追加 `-g`＋散列 4 位；`dp` 取 `data_parallel_index`；显式 `instance_id` 在 `dp>0` 时追加 `-{dp}`；含字符集以外的字符或过长时规范化并追加原值散列，不报错 | 同机多个 vLLM 服务会同名互斥；0.35.0 没有 `data_parallel_rank` 字段；各 DP rank 共用一份配置；HEAD 不校验显式值，报错会让升级后起不来。主文档原写的“现状是主机名:pid:dp”也已更正为“默认是每次启动新生成的 engine_id” |
| 9 | ADR-12 | “停写自退”明确为：到期先挂起，证实丢失（Conflict 且 nonce 不符、遇到更高 epoch）才退出；补充“200 后复查租约”；v1 期间取得租约后须重新列举 `wal/` 补放新增段，再更换 `state_id` 并全量写出，成功前该 ns 只读；`LEASE` 首建时 `writer_epoch` 取 Unix 秒 | RustFS 短暂不可写时不应重载 10M 目录；复查与 1,800 s 留存互为冗余，两者同时失效时模型出现丢失；v1 增量段不改变 `state-latest` 的 ETag，段名又含 seq 区间，单靠 ETag 与只创建都发现不了旧主最后的写入；`LEASE` 被误删后时间线倒退会使引擎拒绝新主 |
| 10 | ADR-15（CP-12 实现） | PURGE 记录落盘之前，该键对 claim 仍答 `busy`；接管隔离期内 Deleting 键收到 publish 时转回 Present，隔离期满后做一次 HEAD 复核；接管后重放的、目录里没有的发布照收并做同样的复核，不要求 claim | 否则接管后可能重删旧主期间重新写入的对象，或把已应答的发布挡在门外 |
| 11 | §3.8 | 补登 `write_gate`、`meter_sources{source,state}`、`bucket_bytes{bucket}`、`bucket_evicted_total{bucket}`、`bucket_state{bucket}`、`standby_tail_lag_seconds`、`rules_active`、`rules_rev`、`secret_generation{file}`、`restore_seconds`、`tls_cert_not_after_seconds`、`tls_handshake_failures_total`；tier `publish_replayed_total`。命名规则另记两个例外：`standby_tail_lag_seconds` 与 `tls_cert_not_after_seconds` 是 gauge | 各工作项的告警与验收需要；§3.8 规定 `_seconds` 一律为 histogram |
| 12 | §3.4 新增路由 | 增加 `POST /v1/admin/ns/{ns}/rollback`，请求体 `{"generation":u64,"until_ms":u64?}`；`…/restore` 只表示解除冻结（CP-13） | 两件事共用一条路由时，“解冻”会被执行成“回退到旧代” |
| 13 | ADR-12“接管隔离” | 补充“删除请求用 10 s 有效期的预签名查询串，签名时刻取自查租约之前”；20 s 的依据改为“覆盖服务端执行一批删除的时间”；剩余窗口改为“一批删除在服务端执行超过 13 s” | 原文的剩余窗口（停在检查与发出之间）在 CH-14 的删除钩子处必然出现，与 KPI-42 的“误删 0”矛盾；RustFS 把删除放进独立任务，断连后仍会做完（`rustfs-1.1.0:rustfs/src/app/object/delete.rs:701`），2×`s3_timeout` 本身不构成上界 |
| 14 | §3.6 `ha` | 前置条件写明：`lease=enforce`、`state_format=v2`、`delete_mode=on` | 接管后不误删的论证依赖 CP-12 的删除意图与 `busy` 规则 |

## 4. 待实测与未决

| 事项 | 影响 | 判定方法 |
|---|---|---|
| RustFS 1.0.7 的条件写语义 | 决定现网能否启用租约 `enforce`、v2、热备 | AV-02 自检；不通过则 `degraded` |
| 100 实例 4 Hz 心跳下仲裁耗时 | DP-07 的 1 ms 目标 | EN-07 负载器，DP07-P1 |
| 链路压满时控制面往返与续租 p99 | 许可起步时延、误挂起 | GN-03 饱和场景，目标 ≤500 ms |
| RustFS 对过期预签名 `POST ?delete` 的处理 | 能否关闭“停在查租约与发出之间”的误删窗口 | AV04-R1；不支持则退回请求头签名，CH-14 的删除钩子轮次按 ADR-12 单独计数 |
| RustFS 单批删除在服务端的耗时上沿 | 接管隔离 20 s 是否足够 | EN-13：4 路并发、满写背景下单批 p99.9；超过 6 s 时下调 CP-12 的批上限 |
| 带元数据 LIST 每页耗时 | 重建 10 分钟目标 | EN-13；每页 >3.8 s 时 64 路并发无法在 10 分钟内完成（推导） |
| 48 路在途是否足以压满真实 RustFS | GET 许可预留 8 个的代价 | EN-13 的并发扫描；不足时把预留降到 4 |
| 集中放行在真实轨迹上的收益 | DP-18 是否实现 | DP-18 第 ① 步 |
