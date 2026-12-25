# 代码成熟度（Code Maturity）独立评审报告

- Repo: `/home/alex/Projects/KVS3` / HEAD: `7def267`（main，2026-12-23）/ 日期: 2026-12-25
- 方法：静态阅读 Rust、Python、deploy、tests 与 docs；使用 `rg`、`nl -ba`、`sed` 定位文件与行号；未修改仓库；未运行 cargo build/test 或完整 pytest；未将 `dev-docs/review/`、`dev-docs/review_r2/`、`dev-docs/R3_*` 作为依据。以下结论均回到当前源码行号。

## 0. 成熟度评分

**3 / 5** —— 边界约束、状态机与测试覆盖明显优于同类原型，但数据面信任边界、段/WAL 新特性的生命周期与并发收尾存在确定缺陷，且工程规模和文档漂移已影响可维护性。

| 子领域 | 分数 | 依据 |
|---|---|---|
| 错误处理与边界 | 2.5 | 大量 `.lock().unwrap()`；FFI/解析器存在可触发 panic 的输入；配置校验有缺口 |
| 并发与内存安全 | 2.5 | 分段/GC 删除存在锁外竞态；Engine start/close 生命周期竞态；`catch_unwind` 不清除锁中毒 |
| 测试质量 | 3 | 有状态机/RDMA/WAL/段/随机不变量测试，但 100% 覆盖率靠补分支、多个 FFI/真实组件测试会 skip |
| 可维护性 | 2 | `lib.rs` 11.7k 行且 63% 为测试；WAL 文档停留在旧格式；crate 级 `allow(dead_code)` |
| 安全相关正确性 | 2.5 | token 文件权限/常量时间比较/HMAC 做得好；但 kvcat 数据 API 信任任意 key/seg，IAM 未覆盖 `seg/` |

## 1. Claims index（供事实核查）

| ID | Severity | Title | Primary evidence (file:line) | Confidence |
|---|---|---|---|---|
| CM-01 | high | IAM 模板缺失 `seg/` 对象权限，启用 segment 后 PUT/GET/Delete 被拒 | `deploy/iam/instance-policy.json:10-12,29-31`; `deploy/iam/kvcat-policy.json:11-13`; `crates/kvs3-engine/src/put.rs:342-343` | high |
| CM-02 | high | kvcat 数据 API 未校验 key/`seg`，可用 data token 引导 GC 删除任意桶对象 | `crates/kvs3-kvcat/src/api.rs:192-203,218-228`; `crates/kvs3-kvcat/src/state.rs:1807-1828,1875-1902`; `crates/kvs3-kvcat/src/gc.rs:17-22,753-766` | high |
| CM-03 | high | `drain_jobs` 刚 flush 的合并写作业被 `drain(cancel_queued=True)` 取消 | `python/kvs3/vllm_tier.py:505-531,683-692`; `crates/kvs3-engine/src/lib.rs:4217-4233,2390-2415` | high |
| CM-04 | medium | segment chunk 的 verify 误查 legacy key，404 即“确认缺失” | `crates/kvs3-kvcat/src/gc.rs:202-213,129-131`; 测试反向固化 `gc.rs:2966-2978` | high |
| CM-05 | medium | GC 锁外删除与 re-publish 竞态，可删掉刚重新写入的对象 | `crates/kvs3-kvcat/src/gc.rs:858-935,919-934`; `crates/kvs3-kvcat/src/state.rs:894-914` | medium |
| CM-06 | medium | WAL replay 重置 Temp `t_store`、tombstone `at_ms` 与 LRU `t_access` | `crates/kvs3-kvcat/src/snapshot.rs:210-224`; `crates/kvs3-kvcat/src/state.rs:786-793,824-832`; `docs/ops-runbook.md:120-122` | high |
| CM-07 | medium | kvcat 任意 ns 触发 `ensure_ns`/持久化，无命名空间数量上限 | `crates/kvs3-kvcat/src/state.rs:1363-1377`; `crates/kvs3-kvcat/src/api.rs:25-37`; `crates/kvs3-kvcat/src/snapshot.rs:410-431` | high |
| CM-08 | medium | FFI `deadline_s`/`row_bytes` 未限界，queue 锁内 `Duration::from_secs_f64` 可 panic | `crates/kvs3-engine/src/lib.rs:3484-3507`; `crates/kvs3-engine/src/config.rs:399-401` | high |
| CM-09 | medium | 全仓 `std::sync::Mutex::lock().unwrap()`，任一持锁 panic 使引擎/kvcat 永久中毒 | `crates/kvs3-engine/src/lib.rs:3469,3315-3326`; `crates/kvs3-kvcat/src/state.rs:1393-1407` | high |
| CM-10 | medium | `Durability::parse`/`Class::parse` 对未知值静默回退，畸形 publish 改变 TTL/durability | `crates/kvs3-kvcat/src/state.rs:57-63,98-106,1823` | high |
| CM-11 | medium | 配置校验缺口：Rust 忽略未知字段/允许空 endpoints、NaN 浮点、`write_meter_source` 未校验 | `crates/kvs3-engine/src/config.rs:303-331,330-459`; `crates/kvs3-kvcat/src/config.rs:326-404`; `python/kvs3/config.py:86-95` | medium |
| CM-12 | medium | `Engine::start` 检查非原子且二次调用忽略新 region；失败路径残留 slot/dispatcher；无 `Drop` | `crates/kvs3-engine/src/lib.rs:3723-3779,4309-4358` | medium |
| CM-13 | medium/low | verify 异步完成后不复核对象版本，可能把已修复/重发布的对象 tombstone | `crates/kvs3-kvcat/src/gc.rs:203-238` | medium |
| CM-14 | low | 命名空间回收只删 state/snap，遗留 `wal/` 与 legacy `wal-latest.zst`；混合布局发现偏窄 | `crates/kvs3-kvcat/src/gc.rs:320-326`; `crates/kvs3-kvcat/src/snapshot.rs:28-35,960-989` | high |
| CM-15 | low | 签名 hint 的 `digest` 未绑定请求且无 nonce 重放保护；`all` 模式下无效 hint 仍取客户端 max_off | `python/kvs3/hints.py:62-77`; `python/kvs3/request_state.py:115-133,150-151` | medium |
| CM-16 | low/medium | `parse_amz_date`/`percent_decode` 按字节下标切 `&str`，非 ASCII 输入可 panic | `crates/kvs3-common/src/s3/sigv4.rs:52-56,188-204` | high |
| CM-17 | low | WAL 文档与实现漂移：文档写 `wal-latest.zst`/空 WAL，实际写 `wal/{state_id}-{first}-{last}.zst` 并删除 | `docs/config-reference.md:343-344`; `docs/architecture.md:19-26`; `docs/ops-runbook.md:76-85`; `crates/kvs3-kvcat/src/snapshot.rs:45-56,397-398,604-610` | high |
| CM-18 | medium | 测试质量：100% 分支覆盖靠补分支/CLI smoke；FFI/RDMA 测试可 skip；真实组件不在 GH CI | `tests/unit/test_coverage_extras.py:100-116`; `tests/engine/test_engine.py:405-408,433-436,528-529`; `tests/real/test_real_components.py:36-50`; `ci/pipeline.yml:9-10` vs `.github/workflows/ci.yml:22-49` | high |
| CM-19 | low | 超大文件与测试内嵌、重复 helper、crate 级 `allow(dead_code)` | `crates/kvs3-engine/src/lib.rs:1,4375-11710`; `crates/kvs3-kvcat/src/{gc.rs:1027,snapshot.rs:1180,state.rs:2479}`; `crates/kvs3-common/src/s3/http1.rs:2241` | high |

## 2. 主要成熟度优势（带证据）

1. **配置 schema 严格（Python/kvcat）**：`TierConfig.parse` 拒绝未知字段、非空 endpoints、桶名与 durability 枚举（`python/kvs3/config.py:66-72,445-457,573-600`）；kvcat `Config` 使用 `deny_unknown_fields` 并规范化范围（`crates/kvs3-kvcat/src/config.rs:118-120,326-404`）。
2. **鉴权基线可靠**：token 文件强制 0600、data/admin token 区分且常量时间比较（`crates/kvs3-kvcat/src/config.rs:326-355,408-425`；`api.rs:46-86`）；SigV4 签名比较也常量时间（`sigv4.rs:695-704`）。
3. **有界缓存/队列**：publish/release/prefetch/presence/report 均有上限与丢弃计数（`lib.rs:147-181`；`presence.rs:8-10,344-364`；`lib.rs:694-744`）。
4. **任务级 panic 隔离与 RAII 记账**：dispatcher 对 job 使用 `catch_unwind` 并生成完成（`lib.rs:3315-3355`）；budget/bytes guard 通过 `Drop` 回滚（`put.rs:18-66`）。
5. **unsafe 面收敛且校验充分**：slot 访问集中 `SlotRegion` 并做范围/长度校验（`slots.rs:56-114`）；RDMA 指针区检查与首尾范围检查（`rdma.rs:447-456`）。
6. **测试包含真正的语义/模型检查**：GC 随机操作与参考模型不变量（`gc.rs:1400-1535`）；SigV4 AWS 向量（`sigv4.rs:719+`）；WAL 损坏/缺口/重叠（`snapshot.rs:2557+`）；RDMA 降级状态机（`lib.rs:9253+`）。

## 3. 发现清单（按严重度排序）

### CM-01 [high] IAM 模板未覆盖 `seg/`，least-privilege 部署启用 segment 必然失败
- Evidence: `deploy/iam/instance-policy.json:10-12`、`kvcat-policy.json:11-13` 仅授权 `kv/*`、`_ns/*`；引擎写/读段对象 `seg/{ns}/...`（`put.rs:342-343`，`get.rs:996`），kvcat 删除段（`gc.rs:754-766`）。`deploy/iam/README.md` 亦未提 `seg/`。
- Impact: 使用模板 IAM 账号时 segment PUT 403 后回退 legacy（功能退化、写放大）；若桶内已有 segment，GET 持续 FAIL_TRANSIENT，GC 删除失败退避/poison。
- Recommendation: 两个 policy 增加 `kv-*/seg/*`（instance: Get/Put；kvcat: Get/Put/Delete），并在 `test_deploy_contract.py` 增加权限断言。
- Confidence: high

### CM-02 [high] kvcat 数据 API 信任任意 key/`seg`，可引导 GC 删除任意对象
- Evidence: `/publish` 直接反序列化 `ObjMeta`（`api.rs:192-203`），`state.publish` 不校验 key 格式、`seg` 前缀或 `len`（`state.rs:1875-1902`）；`/report` 接收任意 key（`api.rs:218-228`）。GC 删除时 `seg` 直接作为对象 key（`gc.rs:753-760`），legacy key 解析失败时回退为原字符串（`gc.rs:17-22`）。另 `claim` 的 `ttl_s.max(1) * 1000` 和 `now+ttl_ms` 未做溢出保护（`state.rs:1841-1866`）。
- Impact: 持有 data token 的实例（或复用同一 kvcat 的租户）可 publish 一个 `seg="_ns/xxx.json"` 或非法 key，再通过 report/GC 触发 bucket 内任意对象删除，越过实例 IAM 的 Delete 限制；或注入跨 namespace 元数据/污染用量统计。
- Recommendation: 在 kvcat API 层校验 `ns`、key 必须匹配 `key_id` 格式，`seg` 必须形如 `seg/{ns}/...seg` 且 `seg_off`/`len` 合理；claim TTL 用 `checked_mul` 并设上限；非法输入返回 400。
- Confidence: high

### CM-03 [high] `drain_jobs` 先 flush 合并写，再被 `cancel_queued=True` 取消
- Evidence: `drain_jobs` 对每个 `_pending_stores` 调用 `_flush_bucket`（`vllm_tier.py:683-686`），后者向 engine 提交 synthetic PUT（`vllm_tier.py:505-531`），紧接着 `self._eng.drain(cancel_queued=True)`（`687`）。Engine `drain` 会执行 `fail_queued_puts(FAIL_CANCELLED)`（`lib.rs:4222-4225`；`2390-2415`）。测试用 FakeEngine 只检查调用顺序 `["put","drain"]`（`test_segment_coalesce.py:263-291`），未模拟取消。
- Impact: 权重切换/fenced drain/关闭时，处于 50ms 合并窗口的 store 被取消且不会 flush 到 kvcat，导致 chunk 丢失；同时生成未被消费的 canceled completion。
- Recommendation: drain 时先提交并等待新作业完成（或对 synthetic store 使用不取消路径），再做 engine drain；增加真实 Engine 集成测试断言 flush 作业成功完成。
- Confidence: high

### CM-04 [medium] segment chunk 的 verify 查错对象，404 直接确认“缺失”
- Evidence: `verify_pending_tombstones` 对任意 key 计算 `object_key_for_kid(ns,key)`（`gc.rs:202`），未使用 `obj.seg`；HEAD 404 即返回 `Some(true)`（`gc.rs:129-131`）。segment chunk 的 legacy key 不存在，测试 `gc.rs:2966-2978` 甚至以“legacy key missing (404) -> confirmed”为预期。
- Impact: 针对 segment chunk 的 absent/corrupt report 的二次核实形同虚设；一次误报/竞态即可把仍存在于 `seg/` 的 chunk tombstone，引发重复回源与容量抖动。
- Recommendation: 对 `o.seg` 非空的对象按 `seg` 对象做 HEAD/GET（或至少校验 segment 对象存在及对应 offset/xxh3），测试改为断言真实 segment 存在时 rejected。
- Confidence: high

### CM-05 [medium] GC 锁外删除与 re-publish 竞态可删除新对象
- Evidence: 到期 tombstone 在锁外发 `DeleteObjects`（`gc.rs:858-871`），结果回来才加写锁（`gc.rs:898`）；`insert_present_impl` 允许把 Tomb 直接改为 Present（`state.rs:894-914`）。若期间新 PUT 完成并 publish，S3 删除落在 PUT 之后就会删掉新对象；随后 GC 见 Present 不 purge 元数据，留下“Present 但对象不存在”。
- Impact: 窄窗口内新写入 KV chunk 静默丢失（读取变 404/重算），GC 指标与状态不一致。
- Recommendation: 删除前记录对象版本/xxh3，并在删除成功后复核；或对 tombstone 删除使用条件删除/延迟重检，发现已重新 Present 时跳过错删并补偿。
- Confidence: medium

### CM-06 [medium] WAL replay 丢失时间戳，Temp TTL/LRU/宽限漂移
- Evidence: `apply_wal_to_ns` 以 `now_ms` 调 `replay_add_present`/`replay_remove`（`snapshot.rs:210-218`），`replay_add_present` 把 `now_ms` 当 `t_store`（`state.rs:786-787`），`insert_present_impl` 写 `t_store`/`t_access`（`:824-832`），`replay_remove` 生成新 `Tomb{at_ms: now_ms}`（`:791-793`）。`docs/ops-runbook.md:120-122` 承认 t_store 会重置；测试 `snapshot.rs:2274-2299` 只断言 key 存在，未断言时间戳。
- Impact: 重启可延长 Temp 对象 TTL 与 tombstone 宽限期，并把 WAL 回放的 key 视为刚被访问（污染 LRU 淘汰顺序）；文档已承认但未修复。
- Recommendation: 在 `Delta`/`ObjMeta` 中携带原始 `t_store`/时间戳（或 WAL 增量记录时间），replay 恢复原值；如为兼容旧 WAL，至少在测试中断言当前行为并限制重复重启场景。
- Confidence: high

### CM-07 [medium] kvcat 任意 namespace 可无界创建并持久化
- Evidence: 路由 `/v1/ns/{ns}/...` 无 ns 白名单（`api.rs:25-37`）；`snapshot/delta/claim/publish/report` 路径均调用 `ensure_ns` 插入新 `NsState`（`state.rs:1363-1377`）；持久化循环遍历 `namespaces` 全量生成 state/snap/WAL（`snapshot.rs:410-431`，`main.rs:306-340`）。
- Impact: 任一持有 data token 的客户端可不断访问随机 ns，导致内存 map、snapshot 缓存、S3 meta 对象与写流量无界增长。
- Recommendation: 限制 namespace 数量/长度、加可选 allowlist，或仅在 `/register` 后允许创建；对 `ensure_ns` 增加上限与拒绝路径。
- Confidence: high

### CM-08 [medium] FFI 超时参数可导致 queue 锁内 panic
- Evidence: `enqueue_get` 只检查 `deadline_s.is_finite() && >0`（`lib.rs:3484-3488`），随后 `Duration::from_secs_f64(deadline_secs)` 并 `now + Duration`（`lib.rs:3503`）；极大有限值或 `Instant` 溢出会 panic，且此时持有 `inner.queue` 锁（`3469-3507`）。`row_bytes=0` 也被接受（`config.rs:399-401`；`lib.rs:3636`）。
- Impact: 异常/恶意 Python 或未来调用方传 `1e300` 会使整个 Engine queue Mutex 中毒，后续所有请求 panic；`row_bytes=0` 可形成 0 长对象/无效区域语义。
- Recommendation: 在入口把 `deadline_s` clamp 到配置上限（如 `deadline_cap_ms`），用 `Duration::try_from_secs_f64` + `Instant::checked_add`；校验 `row_bytes > 0` 且 `<= u32::MAX`。
- Confidence: high

### CM-09 [medium] 全局 adopt `.lock().unwrap()`，锁中毒后服务不可恢复
- Evidence: engine `queue`/`presence`/`budget`/`control` 与 kvcat `namespaces` 等大量 `std::sync::Mutex/RwLock` 均 `.lock().unwrap()`（例：`lib.rs:3469,3820,4142`；`kvcat/state.rs:1393-1407,1431`）。dispatcher 的 `catch_unwind` 仅覆盖 job 本体（`lib.rs:3315-3355`），不重建锁。
- Impact: 任一持锁 panic（含 CM-08）后，所有后续 `.unwrap()` 持续 panic；kvcat API 线程/kvcat GC/snapshot 循环同时失效，需进程重启。
- Recommendation: 引入 `parking_lot` 或无 `unwrap` 的锁封装，明确使用 `lock().unwrap_or_else(|e| e.into_inner())` 恢复策略；引擎入口 panic 边界统一转为错误结果。
- Confidence: high

### CM-10 [medium] publish 的 durability/class 未知值静默回退
- Evidence: `Durability::parse` 仅 `"temp"` 命中，其余全部 `Durable`（`state.rs:98-106`）；`Class::parse` 其余全部 `Auto`（`:57-63`）；`/publish` 不校验 `ObjMeta.durability/class`（`api.rs:192-203`，`state.rs:1875-1890`）。
- Impact: 客户端拼写错误（`"tmp"`/`"TEMPORARY"`）或攻击者字段会被当作 durable，绕过 Temp TTL/短宽限与独立桶；统计与 bucket 路由也偏离预期。
- Recommendation: 在 publish 入口严格白名单校验并返回 400；核心解析器返回 `Result`，未知值记录指标并拒绝。
- Confidence: high

### CM-11 [medium] 配置校验缺口与 NaN 浮点
- Evidence: `EngineConfig` serde 未 `deny_unknown_fields` 且默认空 endpoints/bucket（`config.rs:303-331`）；`S3Store::endpoint()` 对空 endpoints 做 `% n`（`http1.rs:1547-1551`），仅在 Python 侧阻止。kvcat `validate` 未校验 `write_meter_source`/`verify_max_queue >0`/`temp_bucket` bucket 名（`kvcat/config.rs:326-404`，`dwpd.rs:248-258` 未知值走 SMART 分支）。Python `_get_float` 对 NaN 比较为 false，可接受 `deadline_beta=NaN`（`python/kvs3/config.py:86-95`），`to_json` 输出非标准 NaN 再由 Rust serde_json 拒绝。
- Impact: typo 被静默吸收或到运行时才失败；NaN/Inf 配置在启动/运行路径产生不可预测行为。
- Recommendation: Rust 配置加 `deny_unknown_fields` 与 endpoint/bucket 非空校验；kvcat 校验所有枚举/上界；Python `_get_float` 加 `math.isfinite`。
- Confidence: medium

### CM-12 [medium] `Engine::start`/`close` 生命周期存在竞态与遗留状态
- Evidence: `start` 用非原子 `started.load` 检查后直接构建 runtime（`lib.rs:3723-3727`），并 `allow_threads` 释放 GIL，Python 多线程可并发进入；若已 started 则新 `region_addr/rows` 被静默忽略（`:3724-3726`）。`startup_probe == "fail"` 失败时 runtime 被 shutdown，但 `slot_region` 与已 spawn 的 dispatcher 已设置（`:3762-3774`）。`Engine` 无 `Drop`，仅靠 Python 调 `close`（`:4309-4359`）；`close` 不等待 deferred RDMA release（Python `shutdown` 才 `await_releases`）。
- Impact: 并发 `start` 可创建双 runtime/双 dispatcher 或泄漏资源；GC/异常路径漏 `close` 时后台循环随对象析构的不确定时序退出；直接调用 `close` 可能在 RDMA margin 未结束时清空 slot region。
- Recommendation: 用 CAS/状态机（Starting/Started/Closed）保护 start/close；失败路径完整回滚；为 Engine 实现幂等 `Drop`，`close` 内先 `await_rdma_releases`。
- Confidence: medium

### CM-13 [medium/low] verify 结果应用时未复核对象已变更
- Evidence: 异步 HEAD/GET 使用先前读取的 `expected=(len,xxh3)`（`gc.rs:203-213`），完成后直接 `st.tombstone(&item.key, now_ms)`（`:233-238`），未检查当前对象是否仍为同一 xxh3/len 或已被重新 publish。
- Impact: 校验期间若对象被修复或重新发布，仍可能被 tombstone，造成新有效对象被删除/重复回源。
- Recommendation: 在写锁内比较当前对象 `xxh3/len`（及 state 仍为 Present）与验证目标一致才 tombstone，否则丢弃该报告。
- Confidence: medium

### CM-14 [low] 命名空间回收遗留 WAL；legacy 发现回退条件偏窄
- Evidence: `reclaim_namespaces` 只删除 `snap-latest` 与 `state-latest.zst`（`gc.rs:320-326`），不清理 `wal/` 或 legacy `wal-latest.zst`；`forget_namespace_runtime` 也只清内存（`state.rs:1713-1721`）。`list_persisted_namespaces_checked` 仅当新布局列表为空才扫描 legacy `kvcat-meta/`（`snapshot.rs:960-989`）。
- Impact: 回收/迁移后 meta 桶残留孤儿 WAL 对象占用存储；若同时存在新旧布局 namespace，legacy namespace 不会被启动加载（旧数据“消失”直到人工处理）。
- Recommendation: 回收时复用 `cleanup_wal_objects`；legacy 列表与分区列表合并（去重）而非互斥回退。
- Confidence: high

### CM-15 [low] 签名 hint 的重放与 digest 未绑定
- Evidence: `hints.verify_hint` 只校验 ts/nonce 格式与 HMAC，不校验 `nonce` 是否已用、也不把 `digest` 与实际请求绑定（`hints.py:62-77`）；`ReqState.parse` 在 `signed` 模式下直接接受其中的 class/tenant/persist/max_off（`request_state.py:122-133`）；`mode=="all"` 下 `_validate_hint_fields` 返回 invalid 但不置 `rejected`，仍取客户端 `params.max_offload_tokens`（`:119-120,150-151`）。
- Impact: 300s 内截获的签名 hint 可被重放到其他请求以影响 class/durability/persist/max_offload 策略；`all` 模式无效 hint 仍能透传字段。
- Recommendation: 引擎侧校验请求摘要（若可从 ctx 取得）并使用短期 nonce/LRU 去重；`invalid` 时置 `rejected` 并忽略客户端 max_off。
- Confidence: medium

### CM-16 [low/medium] SigV4 解析器 UTF-8 下标切片 panic
- Evidence: `parse_amz_date` 在检查 `s.len()==16` 后直接 `&s[8..9]`、`s[a..b]`（`sigv4.rs:52-67`）；`percent_decode` 在 `%` 后用 `&s[i+1..i+3]`（`:188-204`）。多字节字符跨界时 `&str` 切片 panic。
- Impact: 公共库 `verify_request`/`canonical_query` 被传入非 ASCII 的 header/query 可 panic；经 mocks3/HTTP 的外部可达性受 `http::Uri`/HeaderValue ASCII 限制，[UNVERIFIED] 远程是否可触发，但测试/未来调用方风险明确。
- Recommendation: 先校验 `s.is_ascii()`，或全程按 byte 解析后用 `from_utf8` 容错；增加恶意 UTF-8 单测。
- Confidence: high（库内行为）/ low（远程可达）

### CM-17 [low] WAL 设计文档与实现漂移
- Evidence: 文档仍描述 `wal-latest.zst`、全量持久化“以空 WAL 锚定”（`docs/config-reference.md:343-344`、`architecture.md:19-26`、`ops-runbook.md:76-85`）；实现已写 `wal/{state_id}-{first_seq}-{last_seq}.zst` 并在全量后删除所有 WAL（`snapshot.rs:45-56,397-398,604-610`）。
- Impact: 运维按文档排查/备份/清理会找错对象、误判 RPO 与恢复语义；迁移文档也未提 segment/WAL 新 key。
- Recommendation: 同步更新四份文档、故障日志关键字与 IAM 说明，并把文档路径纳入契约测试。
- Confidence: high

### CM-18 [medium] 测试质量与 CI 门禁存在盲区
- Evidence: 100% 分支覆盖门槛下存在明显补分支/弱断言测试，如 `test_coverage_extras.py:100-116` 仅跑 CLI 断言退出码；FFI/RDMA 关键测试按 `hasattr`/库存在性 `pytest.skip`（`test_engine.py:405-408,433-436,528-529`）；真实 vLLM/RustFS 测试默认全 skip（`tests/real/test_real_components.py:36-50`）；`ci/pipeline.yml:9-10` 有 ruff/mypy，而 GitHub `ci.yml:22-49` 未执行；`test_deploy_contract.py:62-72` 未覆盖 `seg/` 权限。测试 `test_coalesce`/`gc.rs:2966` 固化了 CM-03/CM-04 的错误语义。
- Impact: 覆盖率数字无法证明真实语义；轮子与测试 API 漂移时可静默跳过；部署 IAM/segment 回归不会在 PR 被拦截。
- Recommendation: 去掉 capability skip（构建后强制断言 API 存在）；把真实组件 gate 放入 nightly 并纳入结果门禁；CI 统一加入 ruff/mypy；为 segment IAM、drain 取消、verify segment 增加失败路径测试。
- Confidence: high

### CM-19 [low] 超大单体文件与 crate 级 dead_code 豁免
- Evidence: `crates/kvs3-engine/src/lib.rs` 11,710 行，其中 `#[cfg(test)]` 从 4,375 行起（约 63%）；`gc.rs` 2,998/测试 1,027，`snapshot.rs` 3,074/1,180，`state.rs` 3,687/2,479，`http1.rs` 4,000+/2,241；四个 crate 根有 `#![allow(dead_code)]`（`lib.rs:1` 等）。`constant_time_eq` 在 `sigv4.rs:695` 与 `kvcat/api.rs:46` 重复，URL 解析在 `sigv4.rs:677` 与 `http1.rs:1203` 重复。
- Impact: 编译/审阅成本与合并冲突高；`allow(dead_code)` 掩盖废弃分支；重复 helper 容易产生行为漂移。
- Recommendation: 按职责拆分 engine `lib.rs`（ffi/dispatcher/publish/control）、将测试移入独立模块/文件；仅对具体遗留项使用局部 `allow(dead_code)` 并加注释；合并公共常量时间比较与 URL 解析。
- Confidence: high

## 4. 需运行/外部环境验证的声明

- IAM 模板在真实 RustFS 上对 `seg/` 的拒绝行为（是否按对象前缀执行、ListBucket 是否可绕过）需真实账号验证；[UNVERIFIED]。
- 真实 RustFS 对 segmented Range GET 的 206/416、`x-amz-meta-*` 校验、`Transfer-Encoding: chunked` 与连接复用行为需真机/代理验证；mock 不能覆盖。
- NIXL 1.6 C API 结构体布局、`get_local_md` 返回缓冲区是否可用 `libc::free` 释放、RDMA 传输完成语义需真实 RDMA 环境验证。
- `real vLLM 0.35` 的 `SecondaryTierManager` 契约、`Completion` 字段（service_seconds/queue_seconds/deadline）与 `drain_jobs` 调用时机需开 `KVS3_REAL_VLLM=1` 验证；当前 mock 覆盖不代表真实 vLLM。
- GC 删除/re-publish 竞态、drain 与 coalescing 竞态、WAL 重启时间戳漂移、Mutex 中毒恢复均需真实并发/故障注入/反复重启测试；本次未运行 cargo/pytest。
- `parse_amz_date`/`percent_decode` panic 的远程可达性取决于 `http::Uri`/HeaderValue 对非 ASCII 的拒绝行为，需集成 fuzz/服务测试确认 [UNVERIFIED]。
- 50ms store 合并对 vLLM 请求尾延迟、权重切换完成时间与 RPO 的实际影响需压测/基准验证。

## 5. 总体结论 + Top 5 优先项

总体：架构与工程化约束（有界队列、状态机、WAL/段校验、幂等 token、丰富单测）可圈可点，但 R3 新特性（segment、WAL 分段、durability、合并写）在**部署权限、信任边界、异步收尾与测试语义**上留下了明确的集成与正确性缺口；建议在默认启用新特性前先修复下列高优先项。

Top 5：
1. **CM-02**：kvcat publish/report/seg 输入白名单与 key/segment 格式校验（堵住任意对象删除与跨 ns 注入）。
2. **CM-01**：补齐 IAM 模板 `seg/*`（instance Get/Put、kvcat Get/Put/Delete）及 deploy contract 测试。
3. **CM-03**：修复 `drain_jobs` 合并写被立即取消的问题，并用真实 Engine 集成测试覆盖。
4. **CM-04 + CM-05**：修正 segment verify 查错对象，并消除 GC 删除与 re-publish 的竞态/复核缺失。
5. **CM-06 + CM-08/CM-09**：为 WAL/Delta 保留时间戳，同时统一锁中毒与 FFI 边界校验，避免重启语义漂移与 panic 级联。