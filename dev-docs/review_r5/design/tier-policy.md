# tier 层：vLLM 契约、准入策略、配置与权重身份

> 本分册细化 `R5_DEV_PLAN.md` 第 2、3 节中归属 tier 层的契约（§3.3，§3.5 的指纹与签名提示，tier 侧 `features`），覆盖 14 个工作项、37 人日。
> 代码基线为 commit `7cf9893e36`，`path:line` 均指该提交；`vllm-0.35.0:`、`vllm-main:` 指对应上游源码。标“新增”的文件与函数在基线中不存在。
> 数字标注沿用主文档：**实测**、**引用**、**推导**、**【待实测】**、**【待核实】**。70B 指 `deploy/vllm/llama31-70b.json` 的行大小（20 MiB/64 token）与系数。

## 1 范围与现状

### 1.1 范围

| 阶段 | 工作项 | 一句话结果 |
|---|---|---|
| P0（R5.0） | EN-04、DP-01、CS-01、CS-02 | 新配置键可回滚；正常跳过不再触发背压；换权重必换命名空间；冷层留存从 5 分钟变为 1 小时 |
| P1（R5.1） | DP-09、DP-10、EN-14 | 空闲链路上 ≥8K token 的冷读能被准入；等待他人写入有上界；调度线程的耗时可见 |
| P2（R5.2） | CS-04、DP-16、DP-17 | 默认 durable；每键 ≤1 µs；删掉不起作用的预取 |
| P3（R5.3） | SE-05、CS-05、EN-26、EN-27 | 可运行的网关与防重放提示；fenced 自动恢复；单一配置 schema；支持 vLLM main |

不在本分册：引擎内的带宽估计与 `admission_probe` 的实现（DP-08）、心跳字段（DP-07）、claim 的 ETA 下发与撤销（DP-11）、无锁就绪位图（DP-15）、kvcat 侧特性容器（CP-01）。本分册只规定它们对 tier 层的接口。

### 1.2 今天的路径

**读。** vLLM 逐键扫描前缀，主层没有的键才会问到本层的 `lookup`（`python/kvs3/vllm_tier.py:320`）。
1. 每个键先调 `read_ready()`（`python/kvs3/vllm_tier.py:328`），引擎为此依次取 control 锁和熔断器锁（`crates/kvs3-engine/src/lib.rs:1288-1301`）。
2. 首个键触发一次整前缀存在性查询（`python/kvs3/vllm_tier.py:350-353`），再由 `admit` 判断（`python/kvs3/policies.py:65-102`）。带宽取 `b_share`，结论在请求的整个生命周期内不变（`python/kvs3/policies.py:66-68`）。
3. 键正被他人写入（tentative）时无条件返回 RETRY，并清空整份批次（`python/kvs3/vllm_tier.py:370-373`）。
4. 步末 vLLM 对每个请求提交一个 `submit_load`；Python 逐键重建位置、父键、偏移与槽号四个列表（`python/kvs3/vllm_tier.py:436-457`）。
5. 完成项经 `poll()` 返回。`failures` 在 Python 侧是 `bytes`，而 `_completion_failures` 只认 list 与 tuple（`python/kvs3/vllm_tier.py:107-111`），所有失败码因此退化为 TRANSIENT。

**写。** `submit_store` 用 `WritePolicy.plan` 逐键过滤（`python/kvs3/policies.py:177-261`），再调 `submit_put_typed`。引擎把占用、预算不足、claim 超时都标成码 7，但第 5 点的缺陷使它们以 `success=False` 上报。

**配置。** `TierConfig.parse` 对任何未知键抛 `ConfigError`（`python/kvs3/config.py:66-72`），随后以 `to_json` 传给引擎；引擎忽略未知字段，两侧的键集合已经漂移（RC-59）。

**权重身份。** 命名空间由 `model_fp` 等字段散列得到（`python/kvs3/namespace.py:79-94`）；`model_fp` 默认不读任何权重内容（`python/kvs3/tools/fingerprint.py:31-36`）。

### 1.3 可度量的问题与去向

| 今天可测到的现象 | 依据 | 工作项 | 之后 |
|---|---|---|---|
| 配置里多一个键，旧二进制就起不来 | `python/kvs3/config.py:71` | EN-04 | 未知 `features` 键只告警 |
| `fleet_size≥29` 没有合法配置 | `python/kvs3/config.py:515` | EN-04 | 夹取到 1 并告警 |
| 连续 3 次正常跳过即触发背压，约 0.83 s 内丢弃全部写入（引用 RC-64） | `python/kvs3/vllm_tier.py:43`、`python/kvs3/vllm_tier.py:109` | DP-01 | 仅由跳过引起的背压为 0 |
| 同名原地换权重后指纹不变；占位指纹可直接上线 | `python/kvs3/tools/fingerprint.py:33`、`python/kvs3/config.py:482` | CS-01 | 指纹必变；占位值启动即报错 |
| 写入 300 s 后命中率为 0 | `crates/kvs3-kvcat/src/config.rs:24-29` | CS-02、CS-04 | 10 分钟后 ≥95%；默认 durable 后 1 h ≥95% |
| 8 实例仅 1 个有负载时，70B 最短可准入 298,048 token（推导） | `python/kvs3/policies.py:93-96` | DP-09 | 3,520 token（推导，11.5 GB/s） |
| 2,048 键前缀中有 384 个 tentative 键时，每步多占约 132 ms（推导：384 次整前缀查询 × 343 µs，单次耗时为实测；RC-03 的 22–44 ms 对应 128 个键）；写入方崩溃时最长等 60 s | `python/kvs3/vllm_tier.py:371` | DP-10 | 每步 ≤2 次 FFI；单请求累计等待 ≤300 ms |
| 21 个引擎指标在真实 vLLM 中被丢弃；`method_seconds` 从不观测 | `python/kvs3/metrics.py:194`、`python/kvs3/metrics.py:38` | EN-14 | 丢弃 0；六个方法全覆盖 |
| 2,048 键请求首轮约 2–4 ms（推导，RC-18） | `python/kvs3/metrics.py:208-211`、`python/kvs3/vllm_tier.py:580-581` | DP-16 | ≤1 µs/键 |
| 预取开启后每个命中请求多下载约 240 MiB，命中约 0（推导，RC-21） | `crates/kvs3-engine/src/get.rs:440` | DP-17 | 代码删除 |
| 签名提示可在 300 s 内用于其他请求；每请求读一次密钥文件 | `python/kvs3/hints.py:66`、`python/kvs3/request_state.py:122` | SE-05 | 绑定 `rid`，60 s，热路径零文件读取 |
| fenced 模式下一次普通 drain 就永久关闭实例；换错权重却可能放行 | `python/kvs3/vllm_tier.py:691-692`、`crates/kvs3-engine/src/lib.rs:3191-3211` | CS-05 | 权重未变时自动恢复；身份由内容决定 |

### 1.4 vLLM 0.35.0 对本层的六条硬约束

后文多次引用，编号 V1–V6。

- **V1 扫描规则**：HIT 与 HIT_PENDING 计入命中；RETRY 不计入但继续扫描；MISS 停止扫描。本步只要出现过 RETRY 或 HIT_PENDING，请求就延后到下一步重问（`vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:455-473`）。因此“一个 RETRY 后接 MISS”等于“延后且立即停止扫描”。
- **V2 提交时机**：本层返回 HIT 后，vLLM 立即占用主层槽位（`vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:850-875`），但 `submit_load` 到步末才统一提交（`vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1243`），之后才调用各 tier 的 `on_schedule_end`（`vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1250-1251`）。所以同一步内先后准入的请求，引擎还不知道彼此的字节。
- **V3 背压输入**：`success=True` 且字节为 0 的样本被忽略；时延按“现在减提交时刻”计算（`vllm-0.35.0:vllm/v1/kv_offload/tiering/backpressure.py:156-159`），JobResult 里的时间字段不参与；`success=False` 累计连续失败（`vllm-0.35.0:vllm/v1/kv_offload/tiering/backpressure.py:368-384`）。
- **V4 重置**：`reset_cache` 依次调用各 tier 的 `drain_jobs`，并断言没有未释放的延迟槽位（`vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1316-1324`）。睡眠、换权重与手动清缓存都走这条路，本层无法区分原因。
- **V5 指标**：每个调度步都会取一次 `get_stats`（`vllm-0.35.0:vllm/v1/core/sched/scheduler.py:2776`），允许返回 None；直方图以原始样本列表跨进程传输并逐个 observe（`vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/metrics.py:532-541`）。
- **V6 请求号**：外部请求号后会追加 8 位随机十六进制（`vllm-0.35.0:vllm/v1/engine/input_processor.py:392`）；`n>1` 时子请求在前面加序号且共享同一份 `kv_transfer_params`（`vllm-0.35.0:vllm/v1/engine/async_llm.py:569-576`）。

## 2 目标结构

### 2.1 组件与数据流

```
 部署期   schema/config.json ──生成──► config.py 校验表 / config_gen.rs / 文档表      (EN-26)
          kvs3-fingerprint ─► namespace.model_fp、features.fp_extras               (CS-01)

 启动期   TierConfig.parse ─► features 容器 ─► 危险特性互锁 ─► 夹取与告警记录       (EN-04)
          WeightsVerifier 线程：子进程复算指纹 ─► 引擎 block 位（未通过＝MISS-only） (CS-01、CS-05)

 每请求   on_new_request ─► ReqState（提示校验 SE-05；键链由 compat 适配器喂入 EN-27）
 每步     lookup ─► 请求级读计划 ─┬─ admission_probe（一次 FFI）─► ReadPolicy.decide  (DP-09)
                                 └─ tentative_probe（至多一次）─► 是否值得等          (DP-10)
          submit_load / submit_store ─► 定长缓冲 FFI                                 (DP-16)
          get_finished_jobs ─► outcome 与整数失败码 ─► JobResult                      (DP-01)
          get_stats ─► 每秒至多一帧 ─► vLLM /metrics                                 (EN-14)
```

### 2.2 FFI 入口（§3.3 的细化）

探测、提交、`stats_frame`、`drain_samples` 在 GIL 内执行，不得获取 control 锁；`set_block`、`fence_drain`、`fp_request`、`submit_weights_fp` 是低频调用，需要 control 锁或读文件时先释放 GIL。`offsets` 一律为 n+1 个小端 `u32`；现有 packed 入口同时接受 `list[int]`（HEAD 的传法，`python/kvs3/packed.py:7-16`）与 `bytes`。

| 入口 | 签名 | 语义要点 | 工作项 |
|---|---|---|---|
| `admission_probe` | `(blob: bytes, offsets: bytes, start: int) -> (int, int, float, int)` | 连续行数遇到冷却中的键即停；不可读或 `start ≥ n` 时返回 `(0, 0, 0.0, flags)`，此时只有标志位有意义。按 16 键一批先算过滤器下标并预取，再逐键判定 | DP-08 实现，DP-09 使用 |
| `tentative_probe` | `(blob: bytes, offsets: bytes, start: int) -> (int, int)` | 返回自 `start` 起连续为“已存在或正在写”的行数，以及其中正在写的行剩余 ETA 的最大值（ms）；任一行 ETA 未知则为 −1。在途行按“段”登记（差异 D13），逐段比对，代价与段数成正比 | DP-10；ETA 与分段由 DP-11 提供 |
| `set_block` | `(reason: str, on: bool) -> None` | 设置或清除一个 MISS-only 原因位 | CS-01 |
| `stats_frame` / `drain_samples` | `() -> bytes` / `() -> list[tuple[int, bytes]]` | 预先算好的定长指标帧；时延样本 | EN-14 |
| `fence_drain` / `fp_request` / `submit_weights_fp` | 见 CS-05 | fenced 状态机输入 | CS-05 |
| `submit_get_run` / `submit_put_run` | 见 DP-16 | 连续下标段的提交，位置与父键由起始下标推出 | DP-16 |
| `_native.engine_metric_descs()` | `() -> list[tuple[str, str, str, str]]` | 名称、类型、标签、说明；指标帧的下标顺序 | EN-14 |
| `_native.validate_config(json)` | `(str) -> str \| None` | 只解析与校验，返回错误文本 | EN-26 |

10M 键的过滤器约 24 MB，超出二级缓存，逐键三次随机访问约 0.2–0.3 µs（推导）。“≤100 µs/2,048 键”只有批量预取才可能达到，DP-08 验收时单独计时；DP-16 的预算按未达标的 0.2–0.3 µs 计。

### 2.3 tier 侧特性登记表

类型不符一律报错；取值超出本版本认识范围的处理见末列。消费方“引擎”表示随 `to_json` 传入 Rust 的 `FeaturesCfg`。

| 键 | 类型与默认值 | 消费方 | 引入 | 依赖 | 取值越界 |
|---|---|---|---|---|---|
| `segment_v1_unsafe`、`rdma_unsafe`、`prefetch_unsafe`、`fenced_unversioned_unsafe` | bool，false | tier | EN-04 | — | — |
| `weights_dir` | str，空＝自动定位 | tier | CS-01 | — | — |
| `fp_extras` | object，`{}` | tier | CS-01 | — | 未知子键报错 |
| `fp_verify` | off、on、strict；on | tier | CS-01 | — | 用默认值 |
| `read_exec` | v1、v2；v1→v2 @R5.1 | 两侧 | DP-03 | `rdma.mode=http` 且 `segment_max_chunks<2`，否则降为 v1（DP-20 起 `rdma=on` 可同用） | 用默认值 |
| `read_stop` | bool，false→true @R5.1 | 两侧 | DP-04 | `read_exec=v2`，否则降为 false | — |
| `admission_bw` | v1、v2；v1→v2 @R5.1 | 两侧 | DP-08、DP-09 | `read_exec=v2` 且 `read_stop=true`，否则降为 v1：乐观准入靠停止规则限损（ADR-03） | 用默认值 |
| `endpoint_health` | off、observe、on；observe→on @R5.1 | 引擎 | DP-06 | — | 用默认值 |
| `get_retries` | 0–3；0→2 @R5.1 | 引擎 | DP-05 | — | 夹取 |
| `tentative_wait_ms` | 0–2,000，300 | tier | DP-10 | — | 夹取 |
| `rcv_lowat`、`prefault`、`cpu_auto_numa` | bool，false→true @R5.1 | 引擎 | DP-12 | — | — |
| `write_partial_grant`、`hot_ready` | bool，false→true @R5.2 | 两侧、引擎 | DP-14、DP-15 | — | — |
| `catalog_urls` | [str]，[] | 引擎 | AV-07 | — | — |
| `control_tls`、`control_tls_ca` | off、on，off；str，空 | 引擎 | SE-03 | — | 用默认值 |
| `log_level` | debug、info、warn、error；info | 两侧 | EN-22 | — | 用默认值 |
| `seg2_read`、`seg2_write` | bool，false | 引擎 | CS-06、CS-08 | 写依赖读；读依赖 `read_exec=v2` | — |
| `rdma`、`rdma_capi_path`、`rdma_server_timeout_s` | off、on，off；str，空；1–60，10 | 引擎 | DP-19、DP-20 | `read_exec=v2` | 默认值；夹取 |
| `mac_v2`、`mac_key_prev_file` | off、write、require，off；str，空 | 引擎 | SE-06 | 需 MAC 密钥 | 用默认值 |

“依赖”一列在 `parse` 末尾统一求值，规则与引擎侧 `Feat` 的组合判定逐条相同（`design/data-plane.md` 1.4 节），降级时记一条 `clamped`。两侧都只使用求值后的结果，不会出现 Python 按 v2 准入而引擎按 v1 执行。

### 2.4 契约变更记录（已并入主文档）

以下各条已全部并入主文档，本表只作追溯：第二列是变更前的原文，第三列是现行文本。正文以“差异 D*n*”引用。

| 编号 | 变更前 | 现行 | 理由 |
|---|---|---|---|
| D1 | §3.3 `tentative_eta_ms(key)` | `tentative_probe(blob, offsets, start)` | 只知道一个键的 ETA，无法判断等到的是 1 行还是 384 行，也就无法与重算比较 |
| D2 | §3.3 “背压样本用后者” | `service_seconds` 只用于 `JobResult.transfer_time` 与指标 | V3：0.35.0 的背压不读该字段 |
| D3 | §3.3 码 7 含 exists，未说明 `ok` | `ok[i]` 表示“作业结束后该行在层内”；exists 为 `ok=true, failures=7` | KV 事件按 `ok` 发出，已存在的行也应发出 |
| D4 | §3.5 指纹只含索引、分片头、张量样本 | 另含 `config.json` 全文与运行参数 `fp_extras` | HEAD 的指纹含 rope 与量化（`python/kvs3/tools/fingerprint.py:64-75`），去掉会退化 |
| D5 | §3.7 `temp_ttl_s = min(3600, ⌊0.5×516000÷行速率⌋)` | `max(60, min(3600, ⌊0.5×516000÷行速率⌋ − temp_grace_s))` | 宽限期内的墓碑仍占状态：1.75 MiB 行按原式为 36.0 MiB，超出 CS-02 的 32 MiB（推导） |
| D6 | ADR-04 偏差修正无回归规则 | 无样本时以 20 s 半衰期回到 1.0；只乘存储部分 | 否则偏差升高后不再有样本，重建 RC-01 的自锁 |
| D7 | §3.5 “`nonce` 不在最近 65,536 条、60 s 的窗口内” | 按（nonce，去掉随机后缀的请求号）去重；记录保留 120 s | V6：`n>1` 的子请求共享 nonce，原规则会拒绝第 2 个；时间窗是 ±60 s，`ts` 超前的提示在首次使用 60 s 之后仍然有效，只记 60 s 就能重放 |
| D8 | KPI-46 “TTFT ≤重算 1.1 倍” | 改为“额外等待 ≤ min(0.5·T_rec, 300 ms) 加一个调度步；写入方正常时 p95 ≤1.1 倍”。写入方被杀（CH-15）只判额外等待 | T_rec <3 s 时 300 ms 已超过 10%；8K、16K、32K 白等一次的最坏值为 1.18、1.28、1.14 倍（推导），写入方被杀时跟随者都会遇到，p95 不可能 ≤1.1 倍 |
| D9 | §3.8 `_seconds` 统一桶从 0.5 ms 起 | `method_seconds` 用 10 µs–50 ms 的桶 | 否则无法验证 `get_stats` ≤20 µs |
| D10 | §3.8 指标清单 | 新增 `weights_state` 与 `cold_hit_requests_total{result}`；`write_rows_total` 增加标签值 `exists`、`unclaimed`；补出 HEAD 丢弃的 19 个引擎键 | 权重裁决、去重与 claim 失败目前没有任何可见信号 |
| D11 | §3.4 只列出 `none_hash/reset` 路由名；fenced 的身份规则未写 | 给出请求体与应答；fenced 命名空间以版本内容和复算指纹取代版本文件路径，epoch 只作作废计数；版本文件增加 `loading`、`ready` 两阶段 | 身份由内容决定后，bump 不必关闭未换权重的实例；fenced 部署的 `ns_id` 因此改变一次 |
| D12 | ADR-19 只规定未知键 | 已知枚举键遇到不认识的取值时用本版本默认值并计数 | 新版本给旧键加新取值后，上一版本仍须能加载该文件 |
| D13 | §3.4 `tentative[]` 只有 `owner16`、`eta_ms` | 再加 `rows:u32`（缺省 1）、`last16:string`（""）、`last_eta_ms:u64`（0），描述“自该键起同一批内连续在途的行” | DP-11 为压缩响应只下发每段的首键（`design/fleet.md`）；没有段长与段尾，读取方分不清等到的是 1 行还是 128 行，也不知道这一段是否仍在自己的前缀上，只能一律不等 |
| D14 | §3.9 与 EN-27：main 有 `locality`、位置接口、`finished_at` 三处差异 | 另有四处：发现阶段的 `lookup` 早于键上报；槽位延迟到 `materialize()` 分配；tier 的 `HIT_PENDING` 等同 MISS；事件列表归基类 | 第一处使 0.35.0 的读计划不能原样用于 main，见 EN-27 第 3 条 |
| D15 | R-09 应对“可退回 temp” | 两侧都配置了 `temp_bucket` 时才能靠配置退回；否则须还原默认值翻转的 PR | ADR-14 第 3 条规定 temp 只在分桶时生效，CS-04 之后单改映射不起作用 |

## 3 工作项

### EN-04 特性容器与危险特性互锁（tier 侧）

**目标与关联问题**

RC-59、RC-21、RC-65、RC-68、RC-80。完成后：任何 R5.0 及以后的二进制都能加载带新开关的配置；四种已知会损坏数据或拖慢读取的组合在启动前被拒绝；`fleet_size` 可以如实填写 100。

**现状**

- 顶层键集合写死（`python/kvs3/config.py:16-23`），未知键抛错（`python/kvs3/config.py:66-72`）。
- `max_inflight_puts > 28 // fleet_size` 直接报错（`python/kvs3/config.py:515-516`）：`fleet_size≥29` 时商为 0，没有合法取值；10–28 时默认值 3 也不合法。`configure` 有同样的限制（`python/kvs3/tools/configure.py:560-561`、`python/kvs3/tools/configure.py:649`）。
- fenced 只校验 `weights_version_file` 的类型，不要求存在（`python/kvs3/config.py:487-496`）；`prefetch_window` 接受任意非负数（`python/kvs3/config.py:549`）；段合并由 `segment_max_chunks>=2` 直接打开（`python/kvs3/vllm_tier.py:462-463`）。
- 文档写明可配的 `write_burst_bytes`，引擎支持（`crates/kvs3-engine/src/config.rs:128`），Python 键集合却没有（`python/kvs3/config.py:39-45`），照文档配置会启动失败。
- 范围判断对 NaN 恒为假（`python/kvs3/config.py:92`），`to_json` 会把 NaN 写进 JSON（`python/kvs3/config.py:397`），引擎侧报出难以理解的解析错误。

**设计**

1. 容器语义。`features` 是一个对象，处理规则只有四条：

| 情形 | 处理 | 计数 |
|---|---|---|
| 未知键 | 忽略；日志给出最接近的已知键名 | `config_unknown_total` |
| 已知键，类型不符 | `ConfigError` | — |
| 已知枚举键，取值不认识 | 用本版本默认值 | `config_clamped_total` |
| 已知整数键，越界 | 夹取到本版本区间 | `config_clamped_total` |

   类型在版本之间不允许改变，所以类型错误一定是写错了；取值不认识则可能来自更新的版本，必须能降级。

2. 新文件 `python/kvs3/features.py`（新增）：

```python
@dataclass(frozen=True)
class FeatureSpec:
    name: str
    kind: str                      # bool | enum | int | str | str_list | object
    default: Any
    choices: tuple[str, ...] = ()
    lo: int = 0
    hi: int = 0
    consumer: str = "tier"         # tier | engine | both

    def coerce(self, raw, notes):
        path = f"features.{self.name}"
        if self.kind == "bool":
            if not isinstance(raw, bool):
                raise ConfigError(f"{path}: expected bool (got {raw!r})")
            return raw
        if self.kind == "enum":
            if not isinstance(raw, str):
                raise ConfigError(f"{path}: expected string (got {raw!r})")
            if raw not in self.choices:
                notes.append(Note("clamped", path, f"{raw!r} not supported here, using {self.default!r}"))
                return self.default
            return raw
        if self.kind == "int":
            if isinstance(raw, bool) or not isinstance(raw, int):
                raise ConfigError(f"{path}: expected int (got {raw!r})")
            v = min(self.hi, max(self.lo, raw))
            if v != raw:
                notes.append(Note("clamped", path, f"{raw} -> {v}"))
            return v
        return _coerce_other(self, raw, path)    # str / str_list / object：只查类型

@dataclass(frozen=True)
class Note:
    kind: str                      # unknown | clamped
    path: str
    detail: str

REGISTRY: dict[str, FeatureSpec] = {s.name: s for s in (...)}   # 内容见 2.3 节

def parse_features(raw, notes) -> "Features":
    if raw is None:
        raw = {}
    if not isinstance(raw, dict):
        raise ConfigError(f"features: expected object (got {raw!r})")
    vals = {n: s.default for n, s in REGISTRY.items()}
    for k, v in raw.items():
        spec = REGISTRY.get(k)
        if spec is None:
            near = difflib.get_close_matches(str(k), REGISTRY, n=1)
            notes.append(Note("unknown", f"features.{k}", f"did you mean {near[0]}?" if near else "ignored"))
            continue
        vals[k] = spec.coerce(v, notes)
    return Features(vals)          # 只读属性访问；构造后不可变
```

   解析发生在指标对象创建之前，所以 `notes` 先挂在 `TierConfig.notes` 上，由 tier 构造函数转成计数与日志。`ConfigError` 移到 `python/kvs3/errors.py`（新增），`config.py` 重新导出，避免 `config` 与 `features` 循环导入。

3. 互锁。在全部字段解析完、环境变量覆盖生效之后执行，保证 `KVS3_TRANSPORT_MODE` 也受约束（`python/kvs3/config.py:640-646`）：

| 条件 | 放行开关 | 拒绝理由（写入报错文本） |
|---|---|---|
| `io.segment_max_chunks ≥ 2` | `segment_v1_unsafe` | 目录状态丢失或开关不一致时会删除健康段（RC-67、RC-68、RC-69） |
| 生效的 `rdma.mode ≠ http` | `rdma_unsafe`；DP-20 起 `rdma=on` 亦可 | 未在真实硬件上验证，隔离窗口不足（RC-17） |
| `read_policy.prefetch_window > 0` | `prefetch_unsafe` | 重复下载且绕过预算（RC-21） |
| `weights_epoch = fenced` 且无 `weights_version_file` | `fenced_unversioned_unsafe` | 任意一次 drain 都会放行旧权重（RC-65） |

4. 夹取。`io.max_inflight_puts = max(1, min(配置值, 28 // fleet_size))`，变化时记一条 `clamped`。100 实例时全舰队最多 100 路 PUT，超过设计上限 28；真正的约束由 AV-11 的动态许可完成，在此之前靠写预算限速。

5. 传给引擎。`to_json` 新增 `"features": {…}`，只含消费方为引擎或两侧的键，且一律给出解析后的完整值，引擎不再做默认值推断。Rust 侧由第一个需要它的工作项（DP-03）加入：

```rust
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct FeaturesCfg {
    pub read_exec: String,          // "v1" | "v2"
    pub read_stop: bool,
    pub admission_bw: String,       // "v1" | "v2"
    pub endpoint_health: String,    // "off" | "observe" | "on"
    pub get_retries: u32,
    // 其余字段随对应工作项加入，名称与 2.3 节逐字一致
}
```

6. 顺带修复两处同文件缺陷：`write_policy` 接受 `write_burst_bytes`（整数，默认 0＝自动）并转发；所有浮点字段要求 `math.isfinite`，`to_json` 使用 `allow_nan=False`。R5.0 是带 `features` 的配置的最低版本，所以这一个新键可以放在原位置，此后新增键必须进容器。

7. 登记与机检。`ci/features.toml`（新增）是开关的登记处，`ci/check_features.py`（新增）是 GP-04 的一部分：

```toml
current = "R5.0"

[[feature]]
name = "segment_v1_unsafe"
side = "tier"                 # tier | kvcat
kind = "bool"
default = false
introduced = "R5.0"
flip = ""                     # 改变默认值的发布；空＝不翻转
flip_gate = ""                # 门禁编号或 KPI
remove_in = "R5.5"            # 开关或其旧路径的删除发布；"never"＝永久参数
owner = "Python"
work_item = "EN-04"
```

   `FeaturesCfg` 的 `Default` 须手写为 2.3 节的默认值：派生出的空串不是合法取值，而绕过 Python 直接构造引擎的用例会用到它。

   脚本判红条件：登记表与 `features.REGISTRY` 的名称、类型、默认值不一致；`docs/config-reference.md` 中由标记包围的特性表与 `python -m kvs3.features --markdown` 的输出不一致；`remove_in` 不晚于 `current` 而代码仍引用该名称；`flip` 等于 `current` 而默认值未变。kvcat 侧的登记由 CP-01 提供，脚本用 `--kvcat-registry <json>` 接收，缺省时只检查 tier 侧。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `python/kvs3/features.py`、`python/kvs3/errors.py`（新增） | `FeatureSpec`、`REGISTRY`、`parse_features`、依赖求值、`--markdown` 入口；`ConfigError` | 如上 |
| `python/kvs3/config.py` | `_TOP_KEYS`、`_WRITE_KEYS`、`_get_float`、`TierConfig.parse`、`TierConfig.to_json` | 容器、互锁、夹取、`write_burst_bytes`、有限性检查 |
| `python/kvs3/vllm_tier.py` | `RustFSKVTier.__init__` | 把 `cfg.notes` 转成计数与日志 |
| `python/kvs3/metrics.py` | `_METRIC_DEFS` | 新增两个计数器 |
| `python/kvs3/tools/lint.py` | `lint_config`、`main` | 告警输出到 stderr 且退出码为 0；`--strict-features` 时未知键按错误处理 |
| `python/kvs3/tools/configure.py` | `resolve_topology`、`derive_policy` | 删除 `fleet>28` 报错；`max(1, …)` |
| `ci/features.toml`、`ci/check_features.py`（新增） | — | 登记与三方校验 |
| `docs/config-reference.md` | 新增 2.9 节“features” | 由脚本生成 |

**配置、指标、日志**

- 配置：`features`（object，默认 `{}`）；四个 `*_unsafe`（bool，默认 false）；`write_policy.write_burst_bytes`（int ≥0，默认 0）。
- 指标：`config_unknown_total`、`config_clamped_total`，无标签。
- 日志：`event=config_note`，字段 `kind`、`path`、`detail`，每条一次；启用任一 `*_unsafe` 时另记 `event=unsafe_feature_enabled`，级别 WARNING。

**兼容、开关与回滚**

不含 `features` 的旧配置行为不变，两处例外：上述四种组合会被拒绝，`max_inflight_puts` 会被夹取。含 `features` 的文件 HEAD 无法加载，回滚到 HEAD 必须换回旧文件（主文档 §3.9）。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN04-1 | unit | 解析 `{"features": {}}` | 成功（HEAD 抛 `unknown key`，红） |
| EN04-2 | unit | `features.raed_exec="v2"` | 加载成功；计数 1；日志提示 `read_exec` |
| EN04-3 | unit | 四种危险组合 ×（无开关、对应开关、其他开关） | 仅对应开关放行；`KVS3_TRANSPORT_MODE=rdma` 同样被拒 |
| EN04-4 | unit | `fleet_size=100`、`max_inflight_puts=3` | 值为 1，告警 1 条（HEAD 抛错，红） |
| EN04-5 | unit | `read_exec="v9"`；`read_exec=2`；`get_retries=9`；`admission_bw="v2"` 而 `read_stop=false` | 默认值并计数；`ConfigError`；夹取为 3；降为 v1 并计数 |
| EN04-6 | unit | `gamma=NaN`、`b_s_per_tok2=Infinity` | `ConfigError` 指明字段（HEAD 接受，红） |
| EN04-7 | engine | 用含全部引擎键的 `to_json` 构造真实 `_native.Engine` | 不报错 |
| EN04-8 | contract | 对登记表分别做改名、改默认值、改文档、过期四种篡改 | 脚本退出码均为 1 |

**验收标准**

工作项验收原文全部满足；GP-04 接入聚合检查 `gate`；五个模板与 `tests/` 中的全部配置可加载。

**任务拆分**

1. 第 1 天：`features.py`、解析、互锁、夹取、有限性检查与单测；给 `tests/conftest.py` 的配置构造函数加 `features` 参数，修复依赖段、RDMA、预取、fenced 的旧用例。
2. 第 2 天：登记表、检查脚本、文档生成、lint 与 configure 改动、引擎用例。

**风险**

拼写错误只告警，可能长期不生效而无人察觉。应对：日志给出近似键名；部署流程使用 `lint --strict-features`；`config_unknown_total>0` 列入 EN-23 的告警。

### DP-01 完成项失败码与 outcome 契约

**目标与关联问题**

RC-64。完成后 Python 能看到每行的真实失败码和作业级结局；策略性跳过与取消不再被 vLLM 当作层故障。

**现状**

- `failures: Vec<u8>` 用 `#[pyo3(get)]` 导出（`crates/kvs3-engine/src/lib.rs:3391-3392`）。pyo3 0.23.5 对 `Vec<u8>` 特化为 `bytes`。
- `_completion_failures` 对 `bytes` 走兜底分支，把所有失败行记为 TRANSIENT（`python/kvs3/vllm_tier.py:107-111`），而 TRANSIENT 属于 `_BAD_LAYER`（`python/kvs3/vllm_tier.py:43`）。
- Python 已经会读 `service_seconds`、`queue_seconds`、`outcome`（`python/kvs3/vllm_tier.py:114-128`），引擎从未提供，于是截止期判定退化为按耗时猜测（`python/kvs3/vllm_tier.py:610-614`）。
- `finished_at` 是进程内相对秒（`crates/kvs3-engine/src/lib.rs:330-332`），与 `time.monotonic()` 不同域。
- `CompletionData` 在 18 处手工构造，取值口径不一。

**设计**

1. 引擎侧类型：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Ok, Partial, Stopped, Infeasible, QueueExpired,
    NoFirstByte, TransferTimeout, Skipped, Cancelled, Error,
}
impl Outcome {
    pub const fn as_str(self) -> &'static str { /* 与 §3.3 的字符串逐字一致 */ }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JobKind { Load, Store }

pub(crate) struct CompletionData {
    pub job_id: u64,
    pub ok: Vec<bool>,            // 作业结束后该行在层内
    pub failures: Vec<u8>,        // §3.3 的码；0 表示由本作业写入或读出
    pub outcome: Outcome,
    pub bytes: u64,               // 只计实际传输
    pub seconds: f64,             // 提交到完成，口径不变
    pub queue_seconds: f64,       // 提交到开始执行；从未开始则等于 seconds
    pub service_seconds: f64,     // 开始执行到完成；从未开始则为 0
    pub retries: u32,             // DP-05 之前恒为 0
    pub finished_at: f64,
    pub release_token: u64,
}

/// 所有构造点统一走这里；hint 用于只有调用方才知道原因的情形。
pub(crate) fn complete(kind: JobKind, job_id: u64, submitted: Instant, started: Option<Instant>,
                       ok: Vec<bool>, failures: Vec<u8>, bytes: u64,
                       deadline_hit: bool, hint: Option<Outcome>, release_token: u64) -> CompletionData

pub(crate) fn classify(kind: JobKind, codes: &[u8], deadline_hit: bool, hint: Option<Outcome>) -> Outcome {
    if let Some(h) = hint { return h; }
    let n = codes.len();
    let count = |c: u8| codes.iter().filter(|&&x| x == c).count();
    let (ok, cancelled, skipped) = (count(FAIL_OK), count(FAIL_CANCELLED), count(FAIL_SKIPPED));
    let bad = n - ok - cancelled - skipped;
    if ok == n { return Outcome::Ok; }
    match kind {
        JobKind::Load if deadline_hit && cancelled > 0 => Outcome::TransferTimeout,
        JobKind::Load if ok > 0 => Outcome::Partial,
        JobKind::Load if cancelled == n => Outcome::Cancelled,
        JobKind::Load => Outcome::Error,
        JobKind::Store if ok > 0 => Outcome::Partial,
        JobKind::Store if bad > 0 => Outcome::Error,
        JobKind::Store if cancelled > 0 => Outcome::Cancelled,
        JobKind::Store => Outcome::Skipped,
    }
}
```

   结局说明“作业为什么结束”，逐行码说明“这一行怎么了”，两者独立；vLLM 的成败只由逐行码决定。

2. 构造点与 `hint`：

| 位置 | 情形 | 逐行码 | hint |
|---|---|---|---|
| `crates/kvs3-engine/src/lib.rs:2360`、`crates/kvs3-engine/src/lib.rs:2374` | 排队过期 | 4 | `QueueExpired` |
| `crates/kvs3-engine/src/lib.rs:2401`、`crates/kvs3-engine/src/lib.rs:2427` | drain、关闭、熔断清队 | 4 或 7 | 由码推出 |
| `crates/kvs3-engine/src/lib.rs:3318`、`crates/kvs3-engine/src/lib.rs:3347` | 任务 panic | 3 | `Error` |
| `crates/kvs3-engine/src/lib.rs:3471` | 读队列满 | 由 3 改为 5 | 由码推出 |
| `crates/kvs3-engine/src/lib.rs:3527` | 待写字节超限 | 7 | 由码推出 |
| `crates/kvs3-engine/src/lib.rs:3550` | 写队列满 | 由 3 改为 7 | 由码推出 |
| `crates/kvs3-engine/src/get.rs:794`、`crates/kvs3-engine/src/get.rs:1413`、`crates/kvs3-engine/src/get.rs:1521` | 读作业结束 | 逐行 | 由码与截止期推出 |
| `crates/kvs3-engine/src/put.rs:1263`、`crates/kvs3-engine/src/put.rs:1292`、`crates/kvs3-engine/src/put.rs:1533` | 未就绪、预算不足、claim 失败 | 4 或 7 | 由码推出 |
| `crates/kvs3-engine/src/put.rs:1463`、`crates/kvs3-engine/src/put.rs:1635`、`crates/kvs3-engine/src/put.rs:1679` | 写作业结束 | 逐行 | 由码推出 |

   队列满是容量问题，不是存储错误，所以不再用码 3。`exists` 与本地去重命中的四处（`crates/kvs3-engine/src/put.rs:1344`、`crates/kvs3-engine/src/put.rs:1425`、`crates/kvs3-engine/src/put.rs:1578`、`crates/kvs3-engine/src/put.rs:1605`）改为 `failures=7`，`ok` 保持 true（差异 D3）。

3. 导出。`failures` 改用显式 getter，避免 pyo3 升级再次改变映射：

```rust
#[pymethods]
impl Completion {
    #[getter]
    fn failures<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.failures.iter().map(|&c| u32::from(c)))
    }
    #[getter]
    fn outcome(&self) -> &'static str { self.outcome.as_str() }
}
```

4. 时钟。`finished_at` 改为系统单调时钟的绝对秒；Python 的 `time.monotonic()` 在 Linux 上取同一时钟【待核实：CPython 3.12 源码；DP01-6 以实测约束】：

```rust
pub(crate) fn mono_finished_at() -> f64 {
    #[cfg(target_os = "macos")]
    const CLK: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
    #[cfg(not(target_os = "macos"))]
    const CLK: libc::clockid_t = libc::CLOCK_MONOTONIC;
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: ts 是有效可写指针，CLK 在目标平台恒可用。
    unsafe { libc::clock_gettime(CLK, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9
}
```

   `compat.finished_at_to_monotonic` 按数值大小猜时钟域的逻辑（`python/kvs3/compat.py:36-48`）随之删除，直接透传。

5. Python 映射（§3.3 表的唯一实现）：

```python
_STORE_FAIL = frozenset({FAIL_NOT_FOUND, FAIL_CORRUPT, FAIL_TRANSIENT, FAIL_LOCAL, FAIL_CONFIG})
_STORE_CLEAN = frozenset({"ok", "skipped", "cancelled", "queue_expired"})

def _codes(self, c) -> tuple[int, ...]:
    raw = c.failures
    if type(raw) is not tuple:                 # 契约被破坏：降级而不崩溃，由 GN-01 判红
        self._note_contract_break(type(raw).__name__)
        raw = tuple(raw)
    return raw

def _store_success(outcome, codes) -> bool:
    return outcome in _STORE_CLEAN or not any(x in _STORE_FAIL for x in codes)

def _load_result(self, c, job) -> JobResult:
    if c.outcome == "ok":                      # 常见路径：不逐键遍历
        return job_result(job_id=c.job_id, success=True, transfer_time=c.service_seconds,
                          transfer_bytes=c.bytes, finished_at=c.finished_at)
    codes = self._codes(c)
    good = tuple(k for k, x in zip(job.keys, codes) if x == FAIL_OK)
    ...                                        # success=False，successful_keys=good 或 None
```

   `load_deadline_total` 仅在结局为 `queue_expired` 或 `transfer_timeout` 时加一；删除按耗时推断的分支。`transfer_time` 取 `service_seconds`：vLLM 把它解释为“只含实际数据移动”（`vllm-0.35.0:vllm/v1/kv_offload/tiering/metrics.py:266-267`）。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/lib.rs` | `CompletionData`、`Completion`、`mono_finished_at`、上表各构造点 | 新类型、`complete()`、getter |
| `crates/kvs3-engine/src/get.rs`、`crates/kvs3-engine/src/put.rs` | `run_get_job`、`run_get_job_segment`、`run_put_job` | 入口记录 `started`；改用 `complete()`；四处 exists |
| `python/kvs3/vllm_tier.py` | `_completion_failures`、`_latency_parts`、`_deadline_outcome`、`get_finished_jobs`、`_record_store_result` | 由上面三个函数取代 |
| `python/kvs3/compat.py` | `job_result`、`finished_at_to_monotonic` | 透传 |
| `python/kvs3/metrics.py` | `_METRIC_DEFS` | `load_outcome_total{outcome}` |
| `tests/conftest.py`、`tests/mock_vllm/` | `Completion` 假对象 | 字段与类型对齐真实 `_native` |

**配置、指标、日志**

- 配置：无。指标：`load_outcome_total{outcome}`（十个取值）。
- 日志：`event=ffi_contract_broken`，字段 `type`，每进程一次。

**兼容、开关与回滚**

wheel 内的 Python 与 `_native` 同版本发布，无跨版本组合；无开关，随发布回退。`store_jobs_total{result="failed"}` 会大幅下降，发布说明须写明这是口径修复。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP01-1 | engine | 真实 `_native`，catalog 桩返回 busy | `type(failures) is tuple`，元素为 int（HEAD 为 `bytes`，红） |
| DP01-2 | contract | 真实 `EMABackpressureDetector(failure_threshold=3)` 与真实 manager，连续 100 个作业分别因 busy、tombstoned、预算拒绝、策略跳过、取消而结束 | 每个 `success=True` 且字节 0；`is_under_pressure()` 恒为 False（HEAD 第 3 个作业后为 True，红） |
| DP01-3 | unit | `classify` 对两种作业 × 全部码组合 × 截止期 × hint | 与 §3.3 及上表一致 |
| DP01-4 | engine | 8 行读作业，第 3 行 404；`max_inflight_reads` 取 1 与 32 | 均为 `outcome=partial`。取 1 时码为 `(0,0,1,4,4,4,4,4)`，`successful_keys` 为前两行；取 32 时 8 行已全部派发，码为 `(0,0,1,0,0,0,0,0)`，`successful_keys` 为其余 7 行 |
| DP01-5 | engine | 截止期内只完成一部分 | `outcome=transfer_timeout`，`load_deadline_total` 加 1（HEAD 不加，红） |
| DP01-6 | engine | 比较 `finished_at` 与 `time.monotonic()` | 差值在提交时刻与当前时刻之间（HEAD 差出整个开机时长，红） |
| DP01-7 | engine | 对真实与假 `Completion` 逐字段比较名称与类型 | 差集为空 |

**验收标准**

KPI-61 首版的 busy、tombstoned、预算拒绝断言（主文档 §5.4 第 1 行）由红转绿；仅由跳过引起的背压次数为 0。

**任务拆分**

1. 第 1 天：Rust 类型、`complete()`、18 处构造点、getter、时钟，DP01-1、3、4、5、6。
2. 半天：Python 映射、指标、假对象对齐、DP01-2 与 DP01-7。

**风险**

真实层故障不再触发 vLLM 背压（模板同时去掉了 `failure_threshold`，见 CS-02）。由引擎写熔断停写，并以 `store_jobs_total{result="failed"}` 告警兜底。

### CS-01 权重内容指纹 v2 与占位值拒绝

**目标与关联问题**

RC-62。完成后：原地替换任一整张量，指纹与 `ns_id` 必变；模板占位值不能启动；配置与磁盘上的权重不一致的实例不读也不写冷层。它是 CS-02 延长保留期的前置：对象活得越久，错配的代价越大。

**现状**

- `compute_fingerprint` 默认只收集 revision 字符串、索引哈希、分片名与大小、量化与 rope 等（`python/kvs3/tools/fingerprint.py:19-77`）；只有 `--full-hash` 才读权重（`python/kvs3/tools/fingerprint.py:34`）。文档示例固定写 `--revision local`（`docs/install-deploy.md:118`），所以同架构的新旧权重得到同一个值。
- 分片缺失时按大小 0 计入，不报错（`python/kvs3/tools/fingerprint.py:32`）。
- 解析只检查“16 位十六进制”（`python/kvs3/config.py:481-483`），模板占位值合法；只有 `configure` 会拒绝它（`python/kvs3/tools/configure.py:962`）。
- tier 从不复算指纹。引擎的 `miss_only` 是一个布尔量，被注册成功、NONE_HASH 核对等多处互相覆盖（`crates/kvs3-engine/src/lib.rs:1941`、`crates/kvs3-engine/src/lib.rs:4168`、`crates/kvs3-engine/src/lib.rs:4182`），再加一个原因就会互相抹掉。

**设计**

1. 算法。整数一律小端；`sha(x)` 指 SHA-256 的 32 字节摘要。

```text
content = sha( "kvs3-weights-fp\0v2\0"
             ‖ sha(config.json 全文)，文件不存在则 32 个 0x00
             ‖ sha(model.safetensors.index.json 全文)，不存在则 32 个 0x00
             ‖ u32 分片数
             ‖ 每个分片，按文件名的 UTF-8 字节序：
                 u16 名长 ‖ 名 ‖ u64 文件大小 ‖ u64 头长度 ‖ sha(头 JSON 原始字节) ‖ u32 张量数
                 ‖ 每个张量，按（起始偏移，名）排序，跳过 __metadata__：
                     u16 名长 ‖ 名 ‖ u64 begin ‖ u64 end ‖ sha(样本) )
样本：长度 ≤12,288 取全部；否则取 [0,4096)、[m,m+4096)、[len-4096,len)，m = ⌊(len-4096)/2⌋
model_fp = hex( sha( "kvs3-model-fp\0v2\0" ‖ content ‖ sha(canonical_json(fp_extras)) ) )[0:16]
```

   - 分片集合为目录顶层全部 `*.safetensors`；索引列出而目录缺失的分片直接报错。
   - 没有 safetensors 时（`*.bin`、`*.pt`、`*.gguf`），每个文件的记录改为：名、大小、等距 64 个 64 KiB 窗口的 `sha`，张量数写 `0xFFFFFFFF`。
   - `fp_extras` 只允许 `quant`（str）、`hf_overrides`（object）、`attn_backend`（str）三个键，表示磁盘上看不到、但会改变 KV 数值的运行参数。`--revision` 仍接受但不参与计算，并提示已废弃。
   - `canonical_json` 与 `python/kvs3/namespace.py:14-15` 相同。

2. 黄金样本（实测：以 Node.js 按上述布局独立计算；实现必须逐字节复现）。目录含四个文件：

| 文件 | 内容 |
|---|---|
| `config.json` | `{"rope_theta": 10000.0}` |
| `model.safetensors.index.json` | `{"weight_map":{"a":"m-1.safetensors","b":"m-1.safetensors","c":"m-2.safetensors"}}` |
| `m-1.safetensors` | 头 `{"a":{"dtype":"U8","shape":[100],"data_offsets":[0,100]},"b":{"dtype":"U8","shape":[20000],"data_offsets":[100,20100]}}`；a 第 i 字节为 `i mod 251`，b 为 `7i mod 253` |
| `m-2.safetensors` | 头 `{"c":{"dtype":"U8","shape":[12288],"data_offsets":[0,12288]}}`；c 第 i 字节为 `13i mod 255` |

| 输入 | 结果 |
|---|---|
| content | `82382b1f0fdc823c040e9eb5c525d15ff852a05a1e6ca0a2ae4dc4261b1c90b6` |
| `fp_extras={}` | `229392863a32f0a5` |
| `{"attn_backend":"FLASH_ATTN","hf_overrides":{},"quant":"bf16"}` | `9d1625e9b5dca33e` |
| b 全部字节异或 1 | `b33e76a14eebe643` |
| 只改 b 的第 5,000 字节（不在样本内） | `229392863a32f0a5`，即不会被发现 |

   最后一行是抽样的已知边界：只改张量局部的编辑会漏过。整张量变化（微调、LoRA 合并、换版本）必然被发现。需要逐字节保证的发布流程使用 `--full-hash`，它另外输出每个分片的完整 SHA-256，写入发布清单，不参与 `model_fp`。

3. 读取方式。按文件偏移排序，相邻样本间隔 ≤64 KiB 时合并为一次 `os.pread`（单次 ≤1 MiB）；16 个线程按分片并行。工作量（推导）：70B 约 723 个张量，至多 2,169 次读、约 9 MB，单次 5 ms 时约 0.7 s。专家数多的 MoE 模型可达数万张量、约 1 GB，10 s 内完成要求底层随机读 ≥3 万次/s，否则会落入第 5 条的超时分支。

```python
SAMPLE, MERGE_GAP, MAX_READ = 4096, 64 << 10, 1 << 20

def _header(fd, size) -> tuple[int, bytes, list[tuple[int, int, str]]]:
    n = int.from_bytes(os.pread(fd, 8, 0), "little")
    if not 2 <= n <= min(100_000_000, size - 8):
        raise FingerprintError("invalid safetensors header length")
    raw = os.pread(fd, n, 8)
    tensors = []
    for name, t in json.loads(raw).items():
        if name == "__metadata__":
            continue
        b, e = t["data_offsets"]
        if not 0 <= b <= e <= size - 8 - n:
            raise FingerprintError(f"tensor {name!r} out of range")
        tensors.append((b, e, name))
    return n, raw, sorted(tensors, key=lambda x: (x[0], x[2]))

def content_digest(model_dir: str, workers: int = 16) -> bytes: ...
def model_fp(content: bytes, extras: dict) -> str: ...
```

4. 占位值。`PLACEHOLDER_FPS = {"0123456789abcdef"}` 移到 `config.py`，由 `parse`、lint、configure 共用，命中即报错并给出计算命令。五个模板的 `model_fp` 改为 `"REPLACE_WITH_KVS3_FINGERPRINT"`，本身就不合法。

5. 启动与 drain 后自检。新文件 `python/kvs3/weights.py`（新增）：

```python
class WeightsVerifier(threading.Thread):
    """在子进程中复算指纹，结论只经引擎的 block 位生效；调度线程只置位与唤醒。"""
    LIMIT_S = 55.0

    def on_drain(self):                              # 调度线程，drain_jobs 末尾；无 I/O
        with self._mu:
            self._token += 1
            self._drained = True
            self._engine.set_block("weights_unverified", True)
        self._evt.set()

    def run(self):
        while True:
            # 没有可用结论时每 60 s 重试；发生过 drain 之后每 5 s 看一次目录签名
            self._evt.wait(60.0 if self._verdict is None else 5.0 if self._drained else None)
            self._evt.clear()
            if self._stopped:
                return
            token, sig = self._token, self._signature()        # 定位不到目录时 sig 为 None
            if self._verdict is None or sig != self._sig:
                self._engine.set_block("weights_unverified", True)   # 内容变了：先挡住，再复算
                verdict = self._compute()                      # ok | mismatch | unverifiable，附明细
                if self._signature() != sig:                   # 文件仍在变：重来
                    self._evt.set()
                    continue
                self._sig, self._verdict = sig, verdict
            with self._mu:                                     # 与 on_drain 互斥：过期结论不会清掉新置的位
                if token == self._token:
                    self._apply()
                else:
                    self._evt.set()

    def _apply(self):
        k = self._verdict.kind
        self._ever_ok |= k == "ok"
        allow = k == "ok" or (k == "unverifiable" and self._mode == "on" and not self._ever_ok)
        self._engine.set_block("weights_mismatch", k == "mismatch")
        self._engine.set_block("weights_unverified", not allow and k != "mismatch")
        self._publish(self._verdict)
        if k == "unverifiable" and not allow:
            self._verdict = None                               # 保持挡住，等下一次重试

    def _compute(self):
        argv = [sys.executable, "-m", "kvs3.tools.fingerprint", "--json",
                "--model", self._dir_or_name, "--extras", json.dumps(self._extras)]
        ...   # subprocess.run(timeout=LIMIT_S)；超时、非零退出、目录无法定位 → unverifiable
```

   放在子进程里有两个理由：几万次小读会反复争用 GIL，拖慢调度线程；超时可以直接结束进程。构造函数在 `Engine.start` 之前就置位 `weights_unverified`，所以错误指纹的实例从未读写过冷层，也就没有已入队的写需要撤回。`drain_jobs` 同样先置位再唤醒：文件没变时只多一次目录 `stat`，毫秒级恢复；文件变了则一直挡到复算结束。否则从换权重到得出“不一致”之间的几十秒里，新权重的 KV 会写进旧命名空间并被全舰队读到。

| `fp_verify` | 一致 | 不一致 | 无法复算（目录定位不到、超时、读错误） |
|---|---|---|---|
| `off` | 不复算 | — | — |
| `on`（默认） | 放行 | MISS-only | 放行并告警 |
| `strict` | 放行 | MISS-only | MISS-only |

   曾经复算成功过的实例，此后遇到读错误或超时一律按 `strict` 处理：目录本来可读，读不出多半是文件正在被替换。`_evt` 在构造时即置位，首轮立即开始。

   目录定位次序：`features.weights_dir`；`offloading_spec.config.model.name` 本身是目录；用 `huggingface_hub.snapshot_download(name, local_files_only=True)` 找本地快照（vLLM 加载权重时用同一函数，`vllm-0.35.0:vllm/model_executor/model_loader/weight_utils.py:487`）。启动参数带 `--revision` 时本层看不到它，必须显式给 `weights_dir`。

   `drain_jobs` 结束时调用 `on_drain`：reset 可能意味着权重已重新加载。但睡眠式更新的 drain 发生在加载之前（V4），只在那一刻复算看到的还是旧文件；所以发生过 drain 之后，线程每 5 s 比较一次目录签名（各分片的 inode、大小、`mtime_ns`、`ctime_ns`），变化即先挡住再复算。从未 drain 过的实例不检查：滚动重启前先换好磁盘时，显存仍是旧权重，旧指纹才是对的。只在显存里更新权重（RL 在线更新）时磁盘不变，本机制发现不了，必须使用 fenced 模式（CS-05）。

6. 原因位。`miss_only` 由布尔量改为原因位图，任一位非零即 MISS-only。位图定义与 AV-01（`design/fleet.md`）共用一份，两项中先合入者引入；本项追加两位，CS-05 再追加一位：

```rust
// 已由 AV-01 占用：NONE_HASH=1，DESCRIPTOR=2，BUCKET=4，DUPLICATE=8
pub(crate) const BLOCK_WEIGHTS_UNVERIFIED: u32 = 16;
pub(crate) const BLOCK_WEIGHTS_MISMATCH: u32 = 32;
pub(crate) const BLOCK_FENCED: u32 = 64;               // CS-05

impl EngineInner {
    /// 只改自己的位；返回值表示是否由“可用”变为“不可用”或相反，用于打一次日志。
    pub(crate) fn set_block_bit(&self, bit: u32, on: bool) -> bool {
        let old = if on { self.block.fetch_or(bit, Ordering::AcqRel) }
                  else { self.block.fetch_and(!bit, Ordering::AcqRel) };
        let new = if on { old | bit } else { old & !bit };
        (old == 0) != (new == 0)
    }
}
```

   Python 只能经 `set_block` 设置 `weights_unverified` 与 `weights_mismatch` 两个名字，其他名字抛 `ValueError`。`write_gate_ready` 为假时，排队中的写由调度循环立即以码 7 结束（`crates/kvs3-engine/src/lib.rs:3291-3294`），不需要另做撤销。DP-15 引入 `hot` 位图后，`MISS_ONLY`、`FENCED` 两位由本函数在一把小锁内“先改 `block`、再按其值更新 `hot`”。原因位有多个写入方，若分两步无锁更新，“清掉最后一位”与“置上另一位”交错时会留下错误的可读状态。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `python/kvs3/tools/fingerprint.py` | 全部重写 | v2 算法；`--json`、`--extras`、`--full-hash`、`--workers`；旧参数 `--quant`、`--hf-overrides`、`--attn-backend` 保留，等价于写入 `extras` |
| `python/kvs3/weights.py`（新增） | `WeightsVerifier`、`resolve_weights_dir` | 自检线程 |
| `python/kvs3/config.py` | `TierConfig.parse`、`PLACEHOLDER_FPS` | 占位值拒绝 |
| `python/kvs3/vllm_tier.py` | `__init__`、`drain_jobs`、`shutdown` | 启停与触发 |
| `python/kvs3/tools/configure.py` | `build_plan_core`、`apply_plan_to_config`、`cmd_check`、`validate_config_for_tool` | 写入 `features.fp_extras`；共用占位集合；`--model-fp` 显式给值时告警 `FP_UNVERIFIED` |
| `crates/kvs3-engine/src/lib.rs` | `EngineInner.miss_only` 的读写点、`Engine::set_block` | 原因位图（与 AV-01 共用） |
| `deploy/vllm/*.json`、`docs/install-deploy.md`、`docs/config-reference.md` | 占位值、计算步骤、换权重流程 | 更正 `docs/install-deploy.md:411` |
| `tests/conftest.py`、`tests/unit/test_namespace.py`、`tests/unit/test_coverage_extras.py`、`tests/real/test_real_components.py` | 夹具中的 `model_fp` | 现值就是占位值（`tests/conftest.py:66`），换成合法值，否则全部用例在解析期失败 |

**配置、指标、日志**

- 配置：`features.weights_dir`、`features.fp_extras`、`features.fp_verify`（见 2.3 节）。
- 指标：`weights_state`（gauge：0 正常、1 复算中、2 不一致、3 无法复算但放行、4 未启用；CS-05 增加 5、6）。
- 日志：`event=weights_verdict`，字段 `verdict`、`expected`、`actual`、`content`、`dir`、`latency_ms`；不一致时为 ERROR，并写明修复命令。

**兼容、开关与回滚**

`model_fp` 随算法改变一次，现有冷缓存作废；此时对象最长只活 300 s，损失可忽略，这也是它必须先于 CS-02 的原因。带 v1 指纹的旧配置会被判为不一致而进入 MISS-only（不影响推理），重算后恢复；应急可设 `fp_verify=off`。使用占位值的旧配置启动即失败。`weights_epoch=fenced` 的部署在 CS-05 合入前只做启动时的比对，`on_drain` 不生效，换权重后的放行仍由 HEAD 的 epoch 与版本文件决定；否则合法的换权重会被配置里的旧指纹永久挡住。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CS01-1 | unit | 黄金样本目录 | 五个结果逐字相等 |
| CS01-2 | unit | 两个同架构目录，仅一个张量整体不同，文件名与大小相同 | 指纹不同（HEAD 相同，红） |
| CS01-3 | unit | 模板原样交给 `TierConfig.parse`；把值换成 `0123456789abcdef` | 均抛 `ConfigError`（HEAD 通过，红） |
| CS01-4 | unit | 头长度越界、张量越界、索引引用缺失分片 | `FingerprintError`，指明文件 |
| CS01-5 | contract | 真实 manager；复算桩依次返回一致、不一致、超时 | 复算完成前 lookup 为 MISS、store 字节为 0；三种结论分别放行、MISS-only、按 `fp_verify` 处理 |
| CS01-6 | contract | 复算期间触发 drain；文件未变时 drain 100 次；drain 复算通过后再替换磁盘，此后不再 drain；复算中途让一个分片读错误 | 旧结论被丢弃，以第二次为准；每次 ≤1 s 恢复；替换后 ≤60 s 进入 MISS-only，且从发现变化到得出结论之间读写字节为 0；读错误时保持关闭 |
| CS01-7 | engine | 同时置 `NONE_HASH` 与 `WEIGHTS_MISMATCH`，再清除其一；两个线程随机置位、清位 10⁶ 次 | 仍不可读；全部清除后可读（HEAD 注册成功会抹掉其他原因，红）；停下后 `read_ready` 与 `block == 0` 一致 |
| CS01-8 | real | 约 140 GB 的 70B 目录，清空页缓存后计时三次 | ≤10 s |

**验收标准**

工作项验收原文；不一致的实例从启动起读写字节恒为 0，且 ≤60 s 内 `weights_state=2`。

**任务拆分**

1. 第 1 天：算法、CLI、黄金样本、错误处理。
2. 第 2 天：`WeightsVerifier`、引擎原因位、目录定位、drain 触发。
3. 第 3 天：configure 与 lint 接入、模板、文档、契约用例、真机计时。

**风险**

容器禁止派生子进程时一律得到“无法复算”，默认模式下等于没有保护。应对：启动日志明确写出原因，`weights_state=3` 进入 EN-23 告警；安全要求高的部署用 `strict`。

### CS-02 过渡保留期与模板收紧

**目标与关联问题**

RC-63、RC-70、RC-08。在目录 v2 完成之前，先让冷层从 5 分钟缓存变成 1 小时缓存，同时保证写出的 v1 状态随时能被 HEAD 重新加载。

**现状**

- `temp_ttl_s` 默认 300、`temp_grace_s` 默认 5（`crates/kvs3-kvcat/src/config.rs:24-29`）；GC 按写入时间到期即墓碑化（`crates/kvs3-kvcat/src/gc.rs:464-493`），宽限过后物理删除（`crates/kvs3-kvcat/src/gc.rs:573`）。
- 默认映射把 `auto`、`session` 写成 temp（`python/kvs3/config.py:48`），没有网关时全部写入都是 temp。
- `gamma` 默认 1.2（`python/kvs3/config.py:203`、`python/kvs3/config.py:533`），截止期系数为 1.0：预测耗时落在 (1.0, 1.2]·T_rec 的加载必然被截断。
- 五个模板都带 `failure_threshold: 3`（如 `deploy/vllm/llama31-70b.json:25`）；vLLM 只给内置存储层设该默认值，外部 tier 不写就不启用（`vllm-0.35.0:vllm/v1/kv_offload/tiering/backpressure.py:271-272`）。

**设计**

1. 保留期公式（差异 D5）：

```python
N_RELOAD = 516_000                      # 64 MiB ÷ 130 B/对象
def interim_temp_ttl_s(row_bytes: int, w_avg: float, grace_s: int = 60) -> int:
    rows_per_s = w_avg / row_bytes
    return max(60, min(3600, int(0.5 * N_RELOAD / rows_per_s) - grace_s))
```

   写预算取 kvcat 默认的 0.996 GB/s（`crates/kvs3-kvcat/src/config.rs:290-295`）。结果（推导）：

| 行大小 | 行/s | 不减宽限时的 TTL / 状态 | 本式 TTL / 状态 | 稳态对象数 |
|---|---:|---|---|---:|
| 1.75 MiB | 542.5 | 475 s / 36.0 MiB | 415 s / 32.0 MiB | 257,704 |
| 16 MiB | 59.3 | 3,600 s / 26.9 MiB | 3,600 s / 26.9 MiB | 217,183 |
| 20 MiB | 47.5 | 3,600 s / 21.5 MiB | 3,600 s / 21.5 MiB | 173,747 |

   “稳态”以删除跟得上写入为前提。删除实测 119–237 对象/s（RustFS 1.0.7），1.75 MiB 行按满写预算产生 542 行/s，墓碑会持续堆积；这类小行模型须把写预算降到 `删除速率 × 行大小`，即 0.22–0.43 GB/s（推导）。`configure` 在行速率 >120/s 时告警 `TTL_DELETE_RATE` 并给出该值。五个模板的行都在 16–20 MiB，不受影响。

   `configure` 有 `--kvcat-base` 时取其中的 `w_avg_bytes_per_s`，没有才用上述默认值。kvcat 侧再兜底一次：现网的 `kvcat.toml` 没写 `temp_ttl_s`，只换二进制就会得到 3,600 s，而行小于约 13.5 MiB 时这个值超出公式；1.75 MiB 行会积累约 198 万个对象、246 MiB 状态，HEAD 无法加载（推导）。所以 v1 状态期间，GC 以 ns 内在场对象的平均长度（`present_bytes ÷ present_count`）算出公式值，取它与 `temp_ttl_s` 的较小者；生效值小于配置值时每小时告警一次。

2. 默认值与模板：

| 位置 | HEAD | 新值 |
|---|---|---|
| kvcat 代码默认与 `deploy/kvcat/kvcat.toml` | `temp_ttl_s` 300、`temp_grace_s` 5 | 3600、60，模板显式写出并注明公式 |
| `read_policy.gamma`（代码、`configure` 默认、模板） | 1.2 | 0.85 |
| `backpressure.failure_threshold`（模板） | 3 | 删除；解析仍接受该键 |

3. γ 夹取：解析完 `gamma` 与 `deadline_beta` 后，若 `gamma > 0.95·beta`，取 `0.95·beta` 并记一条 `clamped`。输入下限仍为 0.8，使同一文件可被 HEAD 加载。`maybe_adjust_gamma` 的固定下限 0.8（`python/kvs3/policies.py:124`）改为 `min(0.8, 夹取后的 γ)`，否则夹到 0.76 的值会在首次调整时被抬回 0.8。

4. `configure generate` 增加 `--kvcat-base`、`--kvcat-out`：按行替换或追加 `s3_bucket`、`temp_ttl_s`、`temp_grace_s`、`link_bytes_per_s` 四个键，其余文本与注释原样保留。追加的键须插在第一个表头之前：CP-01 起文件末尾有 `[features]` 表，加在它后面的键会被当成特性键而忽略。写完用 `tomllib` 读回，核对四个键都在顶层。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-kvcat/src/config.rs` | `d_temp_ttl_s`、`d_temp_grace_s` 及其单测 | 默认值 |
| `crates/kvs3-kvcat/src/gc.rs` | `gc_tick` 的 temp 到期处、`interim_ttl_cap`（新增） | v1 状态期间按平均行长夹取 |
| `python/kvs3/config.py`、`python/kvs3/policies.py` | `ReadPolicyConfig.gamma`、`TierConfig.parse`；`maybe_adjust_gamma` | 默认值与夹取；下限 |
| `python/kvs3/tools/configure.py` | `derive_policy`、`cmd_generate`、`interim_temp_ttl_s`（新增） | 见上 |
| `deploy/vllm/*.json`、`deploy/kvcat/kvcat.toml` | — | 见上表 |
| `tests/contract/test_deploy_contract.py` | 模板断言 | 断言新值且不含 `failure_threshold` |
| `docs/config-reference.md`、`docs/ops-runbook.md` | — | 公式、行为变化、回滚步骤 |

**配置、指标、日志**

配置见上；无新增指标，夹取计入 `config_clamped_total`。

**兼容、开关与回滚**

- 回退：把两个 TTL 键改回 300 与 5 并重启 kvcat，超期对象会在随后的 GC 轮次中分批墓碑化（每轮上限 2,000，`crates/kvs3-kvcat/src/config.rs:96-98`）。
- γ 收紧先于带宽口径修复（R5.1），小舰队在此期间会少准入一段。70B 的最小可准入长度（推导）：2 实例由 7,808 升到 42,048 token，4 实例由 97,856 升到 181,504；8 实例本来就几乎不准入，1 实例仍为 3,520。2–4 实例的部署若更看重命中率，可在 R5.0 期间保留 `gamma=0.95`（2 实例为 27,776）。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CS02-1 | unit | `interim_temp_ttl_s` 取三种行大小 | 415、3600、3600 |
| CS02-2 | contract | 解析全部模板 | `gamma=0.85`；无 `failure_threshold`；kvcat 为 3600 与 60（HEAD 不符，红） |
| CS02-3 | unit | `gamma=1.2, beta=1.0`；`gamma=0.85, beta=0.8` | 夹取为 0.95 与 0.76，各记一条 |
| CS02-4 | e2e | 真实 `_native`＋真实 kvcat＋mocks3，kvcat 时钟加速；单实例写入 1,000 行，10 分钟后由另一实例复用 | 命中率 ≥95%（HEAD 为 0，红；主文档 §5.4 的存档项） |
| CS02-5 | e2e | 在途长读开始后立即到期墓碑化，读持续 20 s | 不出现 NOT_FOUND（HEAD 宽限 5 s，红） |
| CS02-6 | perf | 负载器按三种行大小与各自 TTL 写到稳态 | `state-latest.zst` 对象（压缩后，64 MiB 读取上限所指的大小）≤32 MiB；HEAD 二进制可加载 |
| CS02-7 | unit | kvcat 不配 `temp_ttl_s`；ns 内对象平均 1.75、16 MiB | 生效 TTL 为 415、3,600 s |
| CS02-8 | unit | 对带 `[features]` 表的 `kvcat.toml` 运行 `configure generate --kvcat-base` | 四个键都在顶层，`[features]` 内容不变 |

   CS02-4 用 1 个写实例加 1 个读实例，并设 `read_policy.mode=throughput`：R5.0 尚未修复准入，8 实例默认配置下读取会被准入拒绝，测不到留存。

**验收标准**

KPI-48 的 R5.0 部分；GP-07 的“HEAD 二进制加载 R5.0 状态”通过。

**任务拆分**

1 天：上午默认值、公式、夹取、configure；下午 kvcat 兜底、模板、文档、CS02-1 至 CS02-5、CS02-7、CS02-8。CS02-6 使用 EN-07 的负载器，随其夜间任务运行。

**风险**

目录变大 12 倍后，v1 的 O(N) 停顿更明显（R-06）。监控 `lock_hold_seconds`；超过 500 ms 时先把 TTL 降到 1,800 s，再提前 CP-07。

### DP-09 读准入口径 v2（tier 侧）

**目标与关联问题**

RC-01、RC-08。完成后：只有一个实例有负载时，70B 的最短可准入前缀由 298,048 token 降到 3,520（推导，11.5 GB/s）；同一步内的多个请求互相计入排队；一次误判最多影响 250 ms，不再影响整个请求。

**现状**

- `admit` 把结论存进 `st.admitted`，请求存活期间不再重算（`python/kvs3/policies.py:66-68`）。带宽取 `b_share_bytes_per_s()`（`python/kvs3/policies.py:85`），空闲实例拿到的是“链路÷活跃数”（`crates/kvs3-engine/src/budget.rs:189`）。
- 排队量取 `inflight_read_bytes()`（`python/kvs3/policies.py:84`）。按 V2，本步先前准入的请求此时尚未提交，6 个并发的 128K 请求会全部按空闲链路估算而全部准入。
- 结论不带位置：前一段加载失败或主层放不下时，后面的键沿用同一个结论。
- γ 自动调整 300 s 才评估一次，至少 50 个样本，且 1.0–1.1 之间不动作（`python/kvs3/policies.py:113-128`）；截断样本一律记为 10 倍（`python/kvs3/policies.py:110`）。`load_pred_over_actual` 有定义而从未观测（`python/kvs3/metrics.py:37`）。
- `load_enabled` 从 `ctx.max_load_tokens` 推出（`python/kvs3/request_state.py:145-146`），但 0.35.0 的 `ReqContext` 没有这个字段（`vllm-0.35.0:vllm/v1/kv_offload/base.py:100-119`），该值只在 `kv_transfer_params` 里（`vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/state.py:300-302`）。于是只允许加载 1,024 token 的请求也按整段前缀估算收益。

**设计**

1. 以“请求级读计划”取代逐键判断。一个请求在一个调度步内至多计算一次计划，其后的 `lookup` 只做整数比较。

```python
@dataclass(slots=True)
class ReadPlan:                    # request_state.py；只在调度线程访问，区间左闭右开，单位为前缀内的行下标
    step: int = -1                 # 计划所属调度步
    lo: int = 0                    # 本步评估起点
    hi: int = 0                    # [lo, hi) 返回 HIT
    retry: int = -1                # 该下标返回 RETRY（DP-10）
    admit_lo: int = 0              # 已准入区间，跨步有效
    admit_hi: int = 0
    deny_idx: int = -1             # 经济性否决的起点与失效时刻
    deny_until: float = 0.0
    cut: int = 1 << 30             # 首个加载失败的行，其后一律 MISS
    loads: int = 0                 # 本请求在途的 submit_load 数
    q: int = 0                     # 准入时的排队字节与带宽，用于事后比较
    bw: float = 0.0

def _lookup_v2(self, key, ctx, st):
    i = st.index_of(ctx, key, self._cfg)       # 多 cache group 时返回 None，沿用旧路径
    if i is None:
        return self._lookup_v1(key, ctx, st)
    p = st.plan
    if p.step != self._step or i < p.lo:
        self._replan(ctx, st, p, i)
    if i < p.hi:
        return LookupResult.HIT
    return LookupResult.RETRY if i == p.retry else LookupResult.MISS

def _replan(self, ctx, st, p, i):
    p.step, p.lo, p.hi, p.retry = self._step, i, i, -1
    inside = p.admit_lo <= i < p.admit_hi
    if i >= p.cut or (p.loads and not inside):           # ① 已失败；或在途加载已使请求延后
        return
    now = self._clock()
    if i == p.deny_idx and now < p.deny_until:           # ② 否决缓存，不进 FFI
        return
    blob, offs = st.packed_bytes(ctx, self._cfg)
    run, q, bw, flags = self._eng.admission_probe(blob, offs, i)
    if not flags & READABLE or flags & DRAINING:         # ③ 不缓存，下一步重问
        return self._count_unready(flags)
    hi = min(i + run, p.cut, i + st.max_load_rows)
    if inside:                                           # ④ 已准入的区间不再计价
        p.hi = min(hi, p.admit_hi)
        return self._book(st, p, i, q, bw)
    v = self._read.decide(hi - i, i, q + self._unsub_total, bw, now)
    if v.ok:                                             # ⑤
        p.admit_lo, p.admit_hi, p.hi = i, hi, hi
        self._book(st, p, i, q, bw)
        return self._count_admission(st, "admit", "hit", flags, hi - i)
    miss = i + run                                       # 第一个不存在的行
    if flags & TENTATIVE and hi == miss:                 # ⑥ DP-10：-1 表示已决定等待
        miss = self._try_wait(st, p, i, hi, q, bw, blob, offs, now)
        if miss < 0:
            return
    if hi > i:                                           # ⑦ 经济性否决，250 ms 后重判
        p.deny_idx, p.deny_until = i, now + 0.25
    self._write.note_frontier_at(st, ctx, miss)
    self._count_admission(st, "deny", v.reason, flags)
```

   - 准入绑定区间而不是请求：加载完成后扫描越过 `admit_hi`，会以新的起点重新计价，所以他人新写入的后续行能接着被加载。
   - ①在有在途加载时返回 MISS 不影响结果：同一次扫描里已有 HIT_PENDING，请求必然延后（V1），MISS 只是让扫描提前结束。
   - 行数为 0 时不设置否决缓存，请求每步探测一次，代价约 1 µs。
   - ⑦登记的 frontier 是第一个真正缺失的键；下标超出前缀长度时不登记。HEAD 登记的是被否决的起点（`python/kvs3/vllm_tier.py:375-377`），那往往是计数早已 ≥2 的公共前缀，会让只出现一次的后缀也被写入。

2. 同步内互相可见。`_book` 记录本步已准入、尚未提交的字节；`on_schedule_end` 清零并推进步号，此时 vLLM 已完成提交（V2），这些字节已进入引擎的排队量：

```python
def _book(self, st, p, i, q, bw):
    s = (p.hi - i) * self._row
    old = self._unsub.get(st.req_id, 0)
    p.q, p.bw = q + self._unsub_total - old, bw
    self._unsub[st.req_id] = s
    self._unsub_total += s - old

def on_schedule_end(self, context):
    self._step += 1
    self._unsub.clear()
    self._unsub_total = 0
```

3. 判定式。偏差只乘存储部分（差异 D6），`h2d` 是本机拷贝，不受网络影响：

```python
def decide(self, rows, start, q_ahead, bw, now) -> Verdict:
    L, c = rows * self.tpc, start * self.tpc
    if L < self.min_load_tokens: return Verdict(False, "small" if rows else "absent")
    if bw <= 0.0:                return Verdict(False, "no_bandwidth")
    s = rows * self.row
    eta = self.bias.value(now) * ((q_ahead + s) / bw + self.t_fixed_s) + s / self.h2d
    limit = self.gamma * self.t_rec(L, c) if self.ttft_mode else self.ttft_budget_s
    return Verdict(eta <= limit, "eta")

class EtaBias:
    """实际/预测 的 EWMA；没有新样本时以 20 s 半衰期回到 1.0。"""
    ALPHA, LO, HI, HALF = 0.2, 0.8, 2.0, 20.0
    _v, _at = 1.0, 0.0
    def value(self, now):
        return 1.0 + (self._v - 1.0) * 0.5 ** ((now - self._at) / self.HALF)
    def observe(self, now, ratio):
        v = self.value(now)
        self._v = min(self.HI, max(self.LO, v + self.ALPHA * (min(self.HI, max(self.LO, ratio)) - v)))
        self._at = now
```

   样本由完成项得到，预测值为 `(p.q + S)/p.bw + t_fixed`，在 `submit_load` 时按实际提交的字节 S 计算并存入 `_Job.pred_s`：

| `outcome` | 实际耗时 |
|---|---|
| `ok` | `seconds` |
| `partial`、`stopped`、`transfer_timeout`，且字节 >0 | `queue_seconds + service_seconds × S ÷ bytes` |
| `infeasible`、`queue_expired`、`no_first_byte`，或上一行而字节为 0 | 记比值 2.0 |
| `cancelled`、`skipped`、`error` | 不取样 |

4. 标志位处理：

| 标志 | 动作 |
|---|---|
| bit0 为 0，或 bit4 为 1 | MISS，不缓存、不登记 frontier；计入 `lookup_decisions_total`，原因沿用 `_ready_denial_label` 的取值，另加 `draining` |
| bit1 | 交给 DP-10；`tentative_wait_ms=0` 时等同缺失 |
| bit2 | 照常判定（`b_admit` 已由引擎按退化口径给出）；否决原因记 `eta_degraded` 而不是 `eta`，便于区分“真慢”和“kvcat 失联” |
| bit3 | 照常判定；准入原因记 `explore` |

5. 截止期。`read_stop` 开启时为 `min(cap, max(floor, 2·β·T_rec))`（ADR-03 第 2 条），关闭时保持 HEAD 公式（`python/kvs3/policies.py:54-63`）。停止规则所需的系数由引擎从配置读取，FFI 不变。

6. 数值核对（推导；70B，γ=0.85）：

| 场景 | 结果 |
|---|---|
| 同一步到达 6 个 128K，11.5 GB/s | ETA 依次为 4.00、7.73、11.47、15.20 s，上限 12.53 s：准入 3 个，其余重算。HEAD 准入 6 个 |
| 同上，10.35 GB/s | 4.41、8.56、12.71 s：准入 2 个 |
| 一个 1 GB/s 的样本使 `cap_est` 为 1.15 GB/s，同时偏差为 2.0，此后无样本 | 按 DP-08 的抬升时刻（第 40 s 起每 10 s 一次），最短可准入长度在第 70、80、90 s 为 52,288、9,920、4,032；8K 请求第 90 s 恢复，恰在 KPI-07 的界内。偏差已回到 1.0 时为第 80 s |

7. 旧路径。`admission_bw=v1` 时走 `_lookup_v1`，即 HEAD 的 `lookup` 原样移出（只有 tentative 分支按 DP-10 改动），连同 γ 自动调整一起保留到 R5.3 删除；多 cache group 仍需要逐键路径，届时只保留其存在性判断，收益判定改用 `decide`。选用 v2 的依赖见 2.3 节，另须引擎具有 `admission_probe`；不满足时降为 v1 并记一条 `clamped`。

8. 并发与失效。以上状态只在持有 vLLM 管理锁时读写，不需要额外加锁：平时只有调度线程，设置 `KVS3_OFF_THREAD_POLLING` 时轮询线程也会调用 `get_finished_jobs`，同样持锁。`_on_load_failed` 把 `cut` 设为最小失败下标；结局为 `cancelled`（排空、熔断清队）时不设，否则一次清缓存就会让仍在排队的请求整段放弃冷层。`drain_jobs` 对全部请求重置计划但保留 `loads`（完成项还会到来），并清空 `_unsub`；请求结束时删除 `_unsub` 对应项。每请求新增状态约 200 B；`packed_bytes` 对 2,048 行为 73.7 KB 键加 8 KB 偏移，随请求释放。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `python/kvs3/request_state.py` | `ReadPlan`（新增）、`ReqState.index_of`、`packed_bytes`、`parse` | 计划；从 `kv_transfer_params.max_load_tokens` 得出 `max_load_rows` |
| `python/kvs3/policies.py` | `ReadPolicy.decide`、`observe`、`deadline_s`、`EtaBias`（新增） | 见上；`admit` 与 γ 自动调整只供 v1 |
| `python/kvs3/vllm_tier.py` | `lookup`、`_replan`、`_book`、`_deny`、`on_schedule_end`、`submit_load`、`get_finished_jobs`、`_on_load_failed`、`drain_jobs` | 见上 |
| `python/kvs3/config.py` | 特性依赖 | `admission_bw` 依赖 `read_exec` 与 `read_stop` |

**配置、指标、日志**

- 配置：`features.admission_bw`；其余沿用 `read_policy`。
- 指标：`read_admission_total{decision,reason}`，`decision` 为 admit、deny，`reason` 为 hit、explore、small、absent、eta、eta_degraded、no_bandwidth；同一请求只在结论变化时计数。`load_pred_over_actual` 开始观测。`lookup_decisions_total{decision="hit"}` 按准入行数累加，与 HEAD 口径一致。
- 日志：`event=admission_deny` 按 1 条/s 抑制，字段 `req16`、`rows`、`q_bytes`、`bw`、`eta_s`、`t_rec_s`、`bias`、`flags`。

**兼容、开关与回滚**

R5.1 首个候选版默认 v1；KPI-07 达标后与 `read_exec`、`read_stop` 在同一发布中翻转，各自单独成 PR（主文档 §3.6）。单独回退本项只需 `admission_bw=v1` 并重启；回退 `read_exec` 或 `read_stop` 时本项随之自动降为 v1。R5.1 的 wheel 内 Python 与 `_native` 同版本，不存在缺少 `admission_probe` 的正常组合；能力检查只为开发环境保留。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP09-1 | e2e | 真实 kvcat 加 8 个引擎；行、链路速率、h2d 同比缩小 320 倍（64 KiB 行，35.9 MB/s），系数 a、b 不变，因此 ETA 与生产相同；1 个有负载，依次发 100 个 8,192 token 冷读 | 准入率 ≥95%（HEAD 为 0，红） |
| DP09-2 | unit | 桩引擎逐一给出 5 个标志位及其两两组合 | 动作与计数符合上表 |
| DP09-3 | unit | 否决后把带宽提高；在 249 ms 与 251 ms 各查一次 | 前者 MISS 且无 FFI，后者 HIT（HEAD 永久 MISS，红） |
| DP09-4 | contract | 真实 manager 同一步放入 6 个 128K 请求（4 KiB 行，链路与 h2d 同比缩小 5,120 倍，主层 12,288 槽共 48 MiB） | 11.5 GB/s 准入 3 个，10.35 准入 2 个（HEAD 6 个，红） |
| DP09-5 | unit | 恒定比值 1.05 且假时钟不前进；完成一半即截断；字节为 0；停样 20 s | 收敛到 1.05；样本为 2 倍；样本为 2.0；偏离减半 |
| DP09-6 | unit | 模拟引擎按 DP-08 的时刻抬升 `cap_est`，初始偏差 2.0 | 8K 在第 90 s 的首次查询即准入 |
| DP09-7 | contract | 对 1,000 条随机轨迹（存在、缺失、absent、失败交错，无 tentative）比较 `admission_bw=v1` 与冻结的 HEAD 副本 | 返回序列、提交字节、计数逐项相同 |
| DP09-8 | contract | 主层只剩 100 个槽；加载中途第 37 行失败；有排队加载时 `reset_cache` | 分别不重复计价、`cut=37`、断言全过且重置解除后同一请求重新准入（HEAD 从此全部 MISS，红） |
| DP09-9 | unit | `max_load_tokens=1024`，前缀 8K | 按 16 行计价，因 `small` 否决（HEAD 按 8K 计价，红） |
| DP09-10 | contract | 统计每请求每步的 FFI 次数 | ≤1（含 tentative 时 ≤2） |

**验收标准**

工作项验收原文（其中 γ 夹取由 CS02-3 覆盖）；KPI-07、KPI-08 达标；`load_pred_over_actual` 的 p90 在 0.8–1.2；`admission_bw=v1` 的差分用例零差异。

**任务拆分**

1. 第 1 天：`ReadPlan`、`_replan`、`_book`、标志位、`max_load_rows`，DP09-2、3、9、10。
2. 第 2 天：`EtaBias`、样本口径、截止期、指标，DP09-4、5、6、8。
3. 半天：冻结 HEAD 副本做差分，DP09-1 接入 GP-05。

**风险**

- 计划的失效依赖 `on_schedule_end` 每步必到。GN-01 断言每次 `build_connector_meta` 恰好触发一次；缺失时步号不变，已准入区间会一直返回 HIT，但加载失败仍由 `cut` 截断，不会产生错误数据。
- `cap_est` 由 DP-08 给出；若它高估，本层只能靠偏差修正跟随，损失由停止规则限定。

### DP-10 tentative 有界等待（调度线程侧）

**目标与关联问题**

RC-03 的读取方半边。完成后：等待只在“等到并加载”确实快于重算时发生，单请求累计不超过 `min(0.5·T_rec, 300 ms)`；含大量 tentative 键的请求每步只产生 2 次 `lookup` 与 2 次 FFI。

**现状**

- 只要 `lookup_probe` 的 bit3 为 1 就返回 RETRY，没有次数或时间上限（`python/kvs3/vllm_tier.py:370-373`、`python/kvs3/vllm_tier.py:382-387`）。
- RETRY 不停止扫描（V1），所以一段 384 行的 tentative 前缀会触发 384 次 `lookup`；每次都把 `present_batch` 置空，下一个键再做一次整前缀查询，代价随行数平方增长。
- 引擎侧只存到期时刻（`crates/kvs3-engine/src/presence.rs:205-206`），不知道还要等多久；写入方被杀后，条目最长保留到 claim 到期（60 s，`crates/kvs3-engine/src/put.rs:1224`）。

**设计**

1. 引擎侧按段登记。DP-11 的 delta 对每段在途行只给出首键，本层需要段长与段尾才能估算收益（差异 D13）：

```rust
pub(crate) struct TentSeg {
    first_due_ms: u64,    // 首行预计发布时刻（本机单调毫秒）；0 = 未知
    last_due_ms: u64,     // 末行；0 = 未知
    exp_ms: u64,          // 到期即忽略
    rows: u32,            // 同一批内自首键起连续在途的行数；旧 kvcat 逐键下发时为 1
    last8: [u8; 8],       // 末行键的前 8 字节
}
// Presence.tentative: HashMap<PresKey, TentSeg>，容量上限沿用 TENTATIVE_CAP（按段计）

pub fn tentative_run(&self, blob: &[u8], off: &[u32], start: usize, now: u64) -> (usize, i64) {
    let n = off.len() - 1;
    let (mut i, mut eta, mut unknown) = (start, 0i64, false);
    while i < n {
        let key = &blob[off[i] as usize..off[i + 1] as usize];
        if self.maybe_present_raw(key, now) { i += 1; continue; }
        let Some(s) = self.live_seg(key, now) else { break };
        let last = i + s.rows.max(1) as usize - 1;
        // 键是链式散列：末键相同即整段相同；否则两条前缀在段内分叉，只确认首行。
        let whole = last == i || (last < n && blob[off[last] as usize..].starts_with(&s.last8));
        let (m, due) = if whole { (last - i + 1, s.last_due_ms) } else { (1, s.first_due_ms) };
        if due == 0 { unknown = true } else { eta = eta.max(remaining_ms(due, now)) }
        i += m;
        if !whole { break; }
    }
    (i - start, if unknown { -1 } else { eta })
}
/// 已超期按“还要再等同样久”估计，与 kvcat 的口径一致。
fn remaining_ms(due: u64, now: u64) -> i64 { if due > now { (due - now) as i64 } else { (now - due).max(1) as i64 } }
```

   代价与“已存在行数＋段数”成正比。一个写作业通常对应一段，段内分叉时至多少算一个作业的行数。解析时 `rows ≤1` 的条目令 `last_due_ms = first_due_ms`，不要求发送方填写 `last_eta_ms`，否则单行段会被当成“ETA 未知”。`tentative_probe` 返回行数 >0 时，引擎把“有等待兴趣”延长 500 ms，触发 delta 长轮询（DP-11）。

2. 是否等待。`ReadPlan` 增加 `wait_t0`（本次等待起点，0 表示未在等待）、`wait_used`（已结束等待的累计）、`wait_over`（不再等待）：

```python
def _try_wait(self, st, p, i, hi, q, bw, blob, offs, now) -> int:
    """返回 -1 表示等待；否则返回应登记为 frontier 的下标。"""
    if self._wait_cap == 0.0 or p.wait_over or p.loads:
        return hi
    rows, eta_ms = self._eng.tentative_probe(blob, offs, hi)
    waited = p.wait_used + (now - p.wait_t0 if p.wait_t0 else 0.0)
    total = hi - i + rows
    L, c, s = total * self._tpc, i * self._tpc, total * self._row
    trec = self._read.t_rec(L, c)
    more = max(eta_ms / 1000.0, self._step_ema)            # 等待以调度步为粒度
    ok = (eta_ms >= 0 and L >= self._read.min_load_tokens
          and waited + more <= min(0.5 * trec, self._wait_cap)
          and waited + more + self._read.eta(s, q + self._unsub_total, bw, now) <= self._read.gamma * trec)
    if not ok:
        self._end_wait(p, now, "timeout" if waited else ("unknown_eta" if eta_ms < 0 else "declined"))
        p.wait_over = waited > 0.0
        return hi if p.wait_over else hi + rows
    if not p.wait_t0:
        p.wait_t0 = now
    p.retry = hi
    if hi > i:                                             # 已有的一小段先加载
        p.admit_lo, p.admit_hi, p.hi = i, hi, hi
        self._book(st, p, i, q, bw)
    return -1
```

   规则归纳：

| 情形 | 本步返回 | 副作用 |
|---|---|---|
| 首个 tentative 键，值得等 | 之前的行 HIT，该键 RETRY，其后 MISS | 只记等待起点 |
| 已准入的前缀后面跟着 tentative 键 | 前缀 HIT，其后 MISS | 无；加载完成后再评估 |
| 不值得等、ETA 未知 | MISS | frontier 登记到在途段之后的第一个键 |
| 等待预算用尽 | MISS | `wait_over`；frontier 登记到该 tentative 键，claim 撤销后由本请求补写 |
| 等待中变为已存在 | HIT | 结束等待，记 `hit` |
| 等待中既不存在也不再 tentative（claim 被撤销） | MISS | 结束等待，记 `revoked` |

   后两行由 `_replan` 的⑤与⑦各补一次 `_end_wait` 实现。`declined`、`unknown_eta` 每个请求只计一次，避免排队中的请求逐步累加。除上表列出的以外，tentative 判定不写入 `cut`、`deny_idx`。`_step_ema` 为相邻两次 `on_schedule_end` 间隔的 EWMA（α=0.1，忽略 >1 s 的间隔），用它把“预算到期前最后一次重问”计算在内，超出预算的误差不超过一个调度步。

3. v1 路径。`_lookup_v1` 的两处 tentative 分支改为：本步已对该请求返回过 HIT 或 RETRY，则直接 MISS 且不缓存；否则以 `hi=i` 调用同一个 `_try_wait`，排队量与带宽取 HEAD 的 `inflight_read_bytes()` 与 `b_share_bytes_per_s()`。因此 `admission_bw=v1` 时等待同样有上界。

4. 上限的来历（推导；70B，11.5 GB/s，整段都在写）：

| 前缀 token | T_rec | 加载耗时 | 最长值得等待 | 白等一次的最坏 TTFT ÷ 重算 |
|---:|---:|---:|---:|---:|
| 4,096 | 0.215 s | 0.173 s | 9 ms | 1.04 |
| 8,192 | 0.445 s | 0.297 s | 82 ms | 1.18 |
| 16,384 | 0.954 s | 0.544 s | 268 ms | 1.28 |
| 32,768 | 2.163 s | 1.037 s | 300 ms | 1.14 |
| 65,536 | 5.341 s | 2.025 s | 300 ms | 1.06 |

   最坏比值只在 ETA 估错时出现，这是差异 D8 要求改 KPI-46 口径的原因。

5. 扫描模型结果（推导：离散步进模型，步长 25 ms，实际带宽 10.35 GB/s，每批 128 行；不替代契约用例）：

| 场景 | TTFT ÷ 重算 | RETRY 步数 | 每步最多非命中 lookup / FFI |
|---|---:|---:|---|
| 384 行在写，100 ms 后发布 | 0.62 | 4 | 2 / 2 |
| 384 行在写，250 ms 后发布 | 0.73 | 11 | 2 / 2 |
| 384 行在写，ETA 报 100 ms、实际 5 s | 1.16 | 10 | 2 / 2 |
| 1,000 行已在、384 行 60 ms 后发布 | 0.37 | 0 | 1 / 1 |
| 16 行已在、496 行 80 ms 后发布 | 0.55 | 3 | 2 / 2 |
| 前缀 512 行，与写入方在第 300 行分叉，100 ms 后发布 | 0.82 | 4 | 2 / 2 |
| 写入方 1 GB/s 逐批写 128K | 1.00 | 0 | 1 / 2 |

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/presence.rs` | `TentSeg`、`set_tentative_kids`、`tentative_run`（新增） | 按段登记；旧 kvcat 每键一段 |
| `crates/kvs3-engine/src/lib.rs` | `Engine::tentative_probe`（新增）、`delta_loop` | 解析 `eta_ms`、`rows`、`last16`、`last_eta_ms` |
| `python/kvs3/vllm_tier.py` | `_try_wait`、`_end_wait`（新增）、`_lookup_v1`、`on_schedule_end` | 见上 |
| `python/kvs3/request_state.py`、`python/kvs3/policies.py` | `ReadPlan`、`ReadPolicy.eta` | 新字段；把 ETA 式抽成函数 |

**配置、指标、日志**

- 配置：`features.tentative_wait_ms`，0–2,000，默认 300；0 表示从不等待。
- 指标：`tentative_wait_seconds`（每次等待结束时记一次累计值）、`tentative_total{result}`，取值 hit、timeout、declined、unknown_eta、revoked。
- 日志：`event=tentative_timeout`，字段 `req16`、`rows`、`waited_ms`、`eta_ms`。

**兼容、开关与回滚**

旧 kvcat 不下发 `eta_ms`，ETA 恒为未知，本层从不等待，等同重算。主文档 §4.2 的最小子集不含 DP-11，也处于这个状态：RC-03 的上界成立，只是没有“等得到”的收益。紧急关闭用 `tentative_wait_ms=0`。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP10-1 | contract | 真实 manager；384 行全为 tentative，ETA 100 ms | 每步 `lookup` ≤2、FFI ≤2、本层耗时 ≤2 ms（HEAD 为 384 次，红；主文档 §5.4 的存档项） |
| DP10-2 | contract | 桩引擎报 ETA 100 ms 而永不发布 | 累计等待 ≤ 预算加一步；之后 MISS 且 frontier 为首个 tentative 键（HEAD 一直等到 claim 到期，红） |
| DP10-3 | unit | ETA 未知；`tentative_wait_ms=0`；L 小于 `min_load_tokens` | 全部 MISS，不登记在途键 |
| DP10-4 | engine | 随机段（含单行段且不带 `last_eta_ms`）、随机分叉点、随机到期，对照逐行暴力实现 | 行数不超过暴力结果，且少算不超过一段；返回的 ETA 等于所确认各行 ETA 的最大值 |
| DP10-5 | contract | 16 行已在加 496 行在写，80 ms 后发布 | 首步 16 个 HIT 加 1 个 RETRY；最终 512 行全部来自冷层 |
| DP10-6 | contract | 等待中撤销 claim | 下一步 MISS，记 `revoked`，请求立即重算 |
| DP10-7 | e2e | A 写 32K 前缀，B 在 A 上传中到达，重复 100 次；再重复 100 次，每次在 B 等待时 `kill -9` A（CH-15） | 前一组 B 的 TTFT p95 ≤重算 1.1 倍；后一组每次的额外等待 ≤300 ms 加一步 |
| DP10-8 | unit | 现有 `tests/unit/test_vllm_tier.py:321` 的无条件 RETRY 断言 | 改写为上面的规则表 |

**验收标准**

工作项验收原文；KPI-09 中“含 384 个 tentative 键”的部分；KPI-46 按 D8 的口径。

**任务拆分**

1. 第 1 天：`TentSeg`、`tentative_run`、FFI、DP10-4。
2. 第 2 天：`_try_wait`、v1 接入、frontier 规则、DP10-1、2、3、5、6、8。
3. 半天：指标、e2e、文档。

**风险**

ETA 系统性偏小时会反复白等。应对：每个请求至多白等一次预算；`tentative_total{result="timeout"}` 占比 >20% 时告警，并建议调低 `tentative_wait_ms`。

### EN-14 引擎与调度线程指标

**目标与关联问题**

RC-48。完成后：引擎产生的每个数值都能在 vLLM 的 `/metrics` 看到；六个 tier 方法、每次对象读写、每次控制面调用都有时延；`get_stats` 平均每步 ≤20 µs。

**现状**

- `_fill_real_stats` 只转发登记过的名字，其余静默丢弃（`python/kvs3/metrics.py:194-195`）。引擎导出 76 个键，其中 21 个未登记，包括 `none_hash_mismatch`、`switch_pending`、`mac_enabled`（`crates/kvs3-engine/src/lib.rs:1565-1578`）。
- `get_stats` 每步调用 `stats()`（`python/kvs3/vllm_tier.py:740`）：引擎依次取 control、presence、两把熔断器锁与预算锁，建一个 `BTreeMap<String, f64>`（`crates/kvs3-engine/src/lib.rs:1341-1651`），再转成 `dict`。即使数值未变，也每步跨进程发送 50 余个仪表。
- `method_seconds` 有定义而从未观测（`python/kvs3/metrics.py:38`）。直方图未指定桶（`python/kvs3/metrics.py:141`），使用 prometheus_client 的默认桶，最小的桶为 5 ms，更短的耗时不可分辨。
- 控制面调用集中在 `raw_bytes_timeout`（`crates/kvs3-engine/src/kvcat_client.rs:99`），没有时延也没有结果计数。

**设计**

1. 描述与取值写在同一行，由宏展开成描述表和填充函数，二者不可能错位：

```rust
// crates/kvs3-engine/src/metrics.rs
pub(crate) enum Kind { Counter, Gauge }
pub(crate) struct Desc { pub name: &'static str, pub kind: Kind, pub labels: &'static str, pub help: &'static str }

macro_rules! frame {
    ($( $kind:ident $name:literal $labels:literal $help:literal => $value:expr; )*) => {
        pub(crate) static DESCS: &[Desc] = &[$( Desc { name: $name, kind: Kind::$kind, labels: $labels, help: $help } ),*];
        pub(crate) fn fill(s: &Snapshot, m: &EngineMetrics, out: &mut Vec<f64>) {
            $( { let f: fn(&Snapshot, &EngineMetrics) -> f64 = $value; out.push(f(s, m)); } )*
        }
    };
}
frame! {
    Gauge   "queued_read_bytes" ""              "Bytes queued for GET"        => |s, _| s.queued_read as f64;
    Counter "config_errors_total" ""            "Configuration errors"        => |_, m| m.config_errors.load(Relaxed) as f64;
    Counter "verify_fail_total" "reason=parent" "Read verification failures"  => |_, m| m.verify_fail[VF_PARENT].load(Relaxed) as f64;
    // …其余各行
}
```

   带标签的序列每个标签值一行，标签集合因此固定；`verify_fail` 由 `HashMap<String, u64>` 改为定长数组，未知原因计入 `reason="other"`。

2. 每秒一帧。新增独立任务 `frame_loop`，每秒读出 `Snapshot`（各锁分别持有，不嵌套），再写入独立的小锁。不挂在 `timer_loop` 上：熔断半开时它会依次等待两个 2 s 超时的 S3 探测（`crates/kvs3-engine/src/lib.rs:3150-3185`），恰在最需要指标时停更。

```text
帧 = u64 generation ‖ f64 × DESCS.len()，小端；generation 每次加一
```

   `stats_frame()` 只取这把小锁并复制约 1 KB。`stats()` 保留给测试与 `kvs3 doctor`，不再用于热路径；`_ready_denial_label` 改读最近一帧。

3. 时延样本。vLLM 以原始样本列表传输直方图（V5），逐个上报每次对象读写不可行，所以每条序列每秒最多保留 64 个均匀抽样：

```rust
pub(crate) struct Ring(Mutex<(u32, [f32; 64])>);         // 计数与样本同锁：否则 drain 可能取到尚未写入的格子
impl Ring {
    pub fn record(&self, seconds: f32) {
        let mut g = self.0.lock().unwrap();
        let n = g.0; g.0 += 1;
        let j = if n < 64 { n } else { splitmix(n) % (n + 1) };
        if j < 64 { g.1[j as usize] = seconds; }
    }
    pub fn drain(&self, out: &mut Vec<f32>);   // 取走 min(seen, 64) 个并清零
}
```

   固定序列（下标即 `sample_id`）：`object_seconds{op=get|put, phase=queue|first_byte|body}` 与 `request_seconds{op}`，后者的 `op` 新增 claim、publish、report、heartbeat、delta、snapshot、register。`_count` 因此只表示样本数，真实次数看 `requests_total{op,result}`；分位数不受抽样影响。`first_byte` 由 DP-03 的执行器填写，v1 执行器只填 `queue` 与 `body`。

4. 控制面与 S3 计数在两个收口处完成：`raw_bytes_timeout` 增加 `op: RpcOp` 参数；S3 存储封装的 GET、PUT、HEAD、LIST 各一处。结果归为 `ok`、`http_4xx`、`http_5xx`、`timeout`、`conn` 五类，计入现有的 `requests_total{op,result}`。

5. 写入逐行结果 `write_rows_total{result}` 在引擎计数，因为失败码 7 不区分原因。`written`、`cancelled`、`error` 三值已由 DP-02 建立，本项补齐其余四值；DP-14 的新写路径沿用同一个 `metrics.write_rows`：

| 取值 | 计数点 |
|---|---|
| `written` | PUT 成功且进入发布队列 |
| `exists` | 四处已存在与本地去重（见 DP-01） |
| `budget` | 预算不足（`crates/kvs3-engine/src/put.rs:1276-1304`） |
| `busy` | claim 应答 busy 或 tombstoned |
| `unclaimed` | claim 请求失败或超时（`crates/kvs3-engine/src/put.rs:1501-1550`） |
| `cancelled`、`error` | 排空取消；PUT 失败 |

6. Python 侧每秒至多发送一次：

```python
def get_stats(self):
    now = self._clock()
    if now < self._next_emit:
        return None                                   # 绝大多数步走这里
    self._next_emit = now + 1.0
    return self._emitter.collect(now)

class Emitter:
    FULL_EVERY = 30.0                                 # 全量重发，覆盖前端进程重启
    def __init__(self, engine, metrics, stats_cls):
        self._descs = [(PREFIX + n, k == "counter", _parse_labels(l))
                       for n, k, l, _help in _native.engine_metric_descs()]
        self._last = array("d", bytes(8 * len(self._descs)))
        ...
    def collect(self, now):
        out = self._stats_cls()
        vals = array("d", self._engine.stats_frame()[8:])
        full = now >= self._full_at
        for (name, is_counter, lv), new, old in zip(self._descs, vals, self._last):
            if is_counter:                            # 全量时加 0，使序列从 0 开始存在，否则 increase() 看不到第一次增量
                if full or new > old: out.increase_counter(name, max(0.0, new - old), lv)
            elif full or new != old:
                out.set_gauge(name, new, lv)
        self._last = vals
        for sid, raw in self._engine.drain_samples():
            name, lv = _SAMPLE_SERIES[sid]
            for x in array("f", raw): out.observe_histogram(name, x, lv)
        self._metrics.move_into(out)                  # Python 侧计数器与直方图
        return None if out.is_empty() else out
```

7. `method_seconds`。每 8 个调度步计时 1 步：`on_schedule_end` 设定下一步是否计时；计时步内六个方法（`lookup`、`submit_load`、`submit_store`、`get_finished_jobs`、`on_new_request`、`get_stats`）各自累加，步末每个方法记一个样本，含义为“该方法在这一步的总耗时”。非计时步只多一次布尔判断。

8. 桶。`MetricDef` 增加 `buckets`：`method_seconds` 取 10、20、50、100、200、500 µs、1、2、5、10、20、50 ms（差异 D9）；其余 `_seconds` 取主文档 §3.8 的统一桶；`load_pred_over_actual` 取 0.25、0.5、0.67、0.8、0.9、1、1.1、1.2、1.5、2、4。

9. 21 个被丢弃键的去向：

| 键 | 处理 |
|---|---|
| `read_demand_bytes_per_s`、`queued_read_bytes`、`inflight_read_bytes`、`write_tokens`、`none_hash_mismatch`、`switch_pending`、`switch_attempts`、`mac_enabled`、`frontier_counts_len`、`pending_publishes_len`、`pending_releases_len`、`report_buf_absent_len`、`report_buf_corrupt_len`、`report_buf_frontier_len`、`own_writes_keys`、`key_cooldown`、`presence_tentative_len` | 原名登记为 gauge（17 个）；`frontier_counts_len` 的取值改为 DP-02 新表的长度 |
| `config_error`、`numa_bind_failures` | 改为 counter：`config_errors_total`、`numa_bind_failures_total` |
| `adds_keys`、`removes_keys` | 删除：与 `presence_adds_len`、`presence_removes_len` 同值（`crates/kvs3-engine/src/lib.rs:1628-1631`） |

10. SLO 计数器 `cold_hit_requests_total{result}`（EN-23 提出，取值 good、bad）。`ReadPlan` 记录首次非 MISS 应答的时刻、冷命中段的起点 c 与终点 L、实际连续加载到的位置 k（token，均从提示开头计），请求结束时结算一次：令 t 为首次非 MISS 应答到最后一个加载完成的时长，T(x, y) = a·(y−x) + b·(y²−x²)，`t + T(k, L) > 1.05 × T(c, L)` 记 `bad`，否则 `good`；从未得到非 MISS 应答的请求不计。等待 tentative 的时间因此也计入。c=0 时与 EN-23 的判定式相同；c 不可省，因为 GPU 或主层已有长前缀时，从 0 起算会把界限放宽数倍：c=64K、L=72K 时应为 1.00 s，从 0 起算是 6.6 s（推导）。

11. §3.8 的 tier 指标由谁产生，用作验收清单 `tests/vllm_contract/expected_metrics.toml`（新增，字段 `name`、`labels`、`since`）：

| 发布 | 指标 |
|---|---|
| R5.0 | `config_unknown_total`、`config_clamped_total`（EN-04）；`load_outcome_total`（DP-01）；`weights_state`（CS-01）；`register_rejected_total`（AV-01）；`build_info`（EN-03） |
| R5.1 | `object_seconds`、`write_rows_total`、`method_seconds`、`cold_hit_requests_total`（EN-14）；`read_admission_total`（DP-09）；`tentative_wait_seconds`、`tentative_total`（DP-10）；`admit_bandwidth_bytes_per_s`（DP-08）；`get_retries_total`（DP-05）；`read_permits`（DP-07）；`endpoint_state`（DP-06） |
| R5.2 起 | `panics_total`（AV-06）；`catalog_timeline`（CP-06）；`quarantined_slots`（DP-20） |

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/metrics.rs` | `Desc`、`frame!`、`Snapshot`、`Ring`、`write_rows`、`rpc` 计数 | 新增；`verify_fail` 改定长 |
| `crates/kvs3-engine/src/lib.rs` | `frame_loop`（新增）、`spawn_loops`、`stats_map`、`Engine::{stats_frame, drain_samples}`、模块函数 `engine_metric_descs` | 见上；`stats_map` 改由 `DESCS` 生成 |
| `crates/kvs3-engine/src/kvcat_client.rs` | `raw_bytes_timeout` 及调用方 | `RpcOp` 参数与记录 |
| `crates/kvs3-engine/src/put.rs`、`crates/kvs3-engine/src/get.rs` | 完成路径 | 记录对象时延与逐行结果 |
| `python/kvs3/metrics.py` | `MetricDef.buckets`、`Emitter`（新增）、`vllm_metric_definitions` | 合并引擎描述表；删除 `_fill_real_stats` 的静默过滤，未登记的名字改为断言失败 |
| `python/kvs3/vllm_tier.py` | `get_stats`、`on_schedule_end`、六个方法入口、`_ready_denial_label` | 见上 |

**配置、指标、日志**

无新配置。新增指标见第 9 至 11 条；HEAD 已登记的名称、类型、标签全部不变，只有直方图的桶改变。

**兼容、开关与回滚**

无开关。桶改变后，跨版本聚合分位数会失真，发布说明须写明；看板由 EN-23 重新生成。引擎空闲时 vLLM 不产生调度步，仪表停在最后一次的值，所以“实例是否存活”只能看 kvcat 的心跳，不能看这些仪表。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN14-1 | contract | 真实 `OffloadPromMetrics` 与 prometheus registry，跑一轮读写后抓取 | 清单中本发布应有的指标全部出现；引擎描述表逐项出现，未发生过的计数器也有值为 0 的序列（HEAD 缺 21 项，红） |
| EN14-2 | engine | 比较 `engine_metric_descs()` 与帧长度；逐个计数器加一 | 长度一致；只有对应下标改变 |
| EN14-3 | unit | 同一帧连续 `collect`；计数器回退（引擎重建） | 不重复上报；不产生负增量 |
| EN14-4 | unit | `Ring` 写入 10 万个已知分布的样本；4 个线程写入时并发 `drain` 10⁵ 次 | 每次取走 ≤64 个；p50、p99 误差 <10%（1,000 次取样合并）；取出的值全部是写入过的值 |
| EN14-5 | contract | 50 步，每步各方法至少调用一次 | 六个 `method` 标签值全部有样本（HEAD 为 0，红） |
| EN14-6 | perf | 裸机，每秒 40 步，10 万步 | `get_stats` 平均 ≤20 µs/步；发送步 ≤300 µs |
| EN14-7 | unit | 假 kvcat 依次返回 200、409、503、超时、断连 | `requests_total` 五类各加一 |
| EN14-8 | unit | 假时钟：全部加载且耗时短；只加载一半；等待后放弃；从未命中；前 64K 在 GPU、其后 8K 用 2 s 加载完 | 依次为 `good`、按公式判定、`bad`、不计、`bad`；每个请求至多计一次 |

**验收标准**

工作项验收原文，其中“≤20 µs/步”按步平均；每秒一次的发送步另限 ≤300 µs。RC-48 关闭。

**任务拆分**

1. 第 1 天：`frame!`、`Snapshot`、`frame_loop`、`stats_frame`、21 个键，EN14-2。
2. 第 2 天：`Ring`、RPC 与对象时延、`write_rows_total`，EN14-4、7。
3. 第 3 天：`Emitter`、`method_seconds`、桶、验收清单，EN14-1、3、5、6。

**风险**

指标增多使 `/metrics` 变长：约 160 条计数器与仪表序列、27 条直方图序列，每实例抓取文本约 80 KB（推导）。标签取值全部固定，不会随负载增长。

### CS-04 默认 durable 切换、宽限下限与对象数水位

**目标与关联问题**

RC-63、RC-70。冷层对象的寿命由“写入后定时到期”改为“容量或对象数到水位才淘汰”；同时保证目录不会因对象数增长而超出内存。

**现状**

- 默认映射把 `auto`、`session` 写成 temp，Python 与引擎各写一份（`python/kvs3/config.py:48`、`crates/kvs3-engine/src/config.rs:106-112`）。
- `temp_bucket` 只要一侧配置就会生效；kvcat 按自己的配置拼删除路径，两侧不一致时对象永远删不掉（RC-66，AV-01 负责检出）。
- kvcat 淘汰只看用量水位：越过 `hw`（0.85）开始，降到 `lw`（0.75）停止，达到 `ew`（0.92）关闭写入（`crates/kvs3-kvcat/src/gc.rs:434-456`）；没有对象数上限，而目录每对象约 0.7–0.9 KB（推导，RC-33）。
- `temp_grace_s` 可配成任意值；`grace_violation_total` 有定义而从不增加（`crates/kvs3-kvcat/src/state.rs:1003`）。

**设计**

1. 前置条件，由发布清单机检，缺一不翻转（与 ADR-14 第 2 条相同）：CS-01、CP-04 至 CP-06、CP-09 至 CP-12 已合入且 `state_format=v2`、`delete_mode=on`；AV-04、AV-05 已合入；EN-20 的仿真连续 3 晚零违反；5M 对象的 GN-04 连续 3 晚全绿。第 2、3 两条放在同一个翻转 PR 中，回退即还原该 PR。

2. 新默认值：

```python
_DEFAULT_DURABILITY_BY_CLASS = {"auto": "durable", "session": "durable", "shared": "durable"}
```

   两种语言同时修改，五个模板显式写出，避免“默认值随二进制变化”造成混布时行为不一：混布期间模板值优先，新旧引擎写出的对象都归为 durable。已写入的 temp 对象仍按原规则到期，不迁移。

3. temp 仅在分桶时有意义。未配置 `temp_bucket` 时，两类对象写在同一个桶，差别只有 TTL 与宽限（`docs/architecture.md:104-105`），temp 只会让对象更早消失；所以仅当两侧都声明了同一个 `temp_bucket`（由注册应答的 `authority.temp_bucket` 确认）时才按 temp 写，否则按 durable 处理，并记一条 `clamped`。AV-01 在 `temp_bucket` 不一致时挡住全部写入，本项合入后改为这条规则：对象进入主桶，kvcat 能正常删除，不必停写；用例 AV01-E3 的写入断言随之改写。引擎解析 durability 的两处（`crates/kvs3-engine/src/put.rs:835-839`、`crates/kvs3-engine/src/put.rs:1122-1132`）改走同一个函数：

```rust
pub(crate) fn effective_durability(&self, class: &str) -> &'static str {
    let temp = self.cfg.write_policy.durability_for_class(class) == "temp";
    if temp && self.temp_split_ok.load(Relaxed) { "temp" } else { "durable" }
}
```

4. 宽限下限。kvcat 解析时 `temp_grace_s < 60` 即报错退出，错误信息给出原因。运行中的有效宽限为：

```text
grace_eff = max(temp_grace_s, 20 s + max(各活跃实例注册时上报的 deadline_cap_ms))
```

   20 s 覆盖一次 delta 不可达、重载快照与重试（推导）。未上报 `deadline_cap_ms` 的旧引擎按 50 s 计，与其截止期上限一致（`python/kvs3/policies.py:61`）。`grace` 对 durable 对象的墓碑同样适用。

5. 宽限违例计数。物理删除后把键写入容量 65,536 的环形表（键 16 B 加时刻 4 B，约 1.3 MB）；此后 `grace_eff` 内再收到该键的 absent 报告，`grace_violation_total` 加一。该计数大于 0 说明有读者在删除后仍持有旧视图，列入 EN-23 告警。

6. 对象数水位，与容量水位取“更紧的一个”：

```rust
/// 每个 GC 周期计算一次；返回需要淘汰的对象数。
fn count_pressure(present: u64, max: u64, evicting: &mut bool) -> u64 {
    if present > max { *evicting = true; }
    let target = max / 100 * 95;
    if *evicting && present <= target { *evicting = false; }
    if *evicting { present - target } else { 0 }          // 每轮仍受 gc_max_tombstones_per_tick 限制
}
```

   - 淘汰次序沿用容量淘汰的“叶子优先、最久未访问优先”，不另立规则；由 CP-12 的状态机执行删除。
   - 控制写入时看占用量 `occupied = Present＋Tomb＋Deleting＋Ghost`，它们都占目录槽位。删除速率有上限，若只看 `present`，淘汰会把对象变成墓碑堆在队列里，`present` 达标而内存照样越界。
   - `occupied` 在 `max_objects` 与其 1.05 倍之间时，把写授予总速率线性收紧到“近 10 分钟删除速率 × 平均行长”，即 `rate = W·(1−x) + min(W, D)·x`，`x = clamp((occupied − max) ÷ (0.05·max), 0, 1)`，`W` 为写预算，`D` 为前述乘积；结果写入仲裁器的 `write_rate`（DP-07 的 `ArbCfg`）。
   - `occupied` 达到 1.1 倍才置 AV-05 整机写闸门的 `OBJECTS` 位（`design/fleet.md`）兜底，回落到 1.05 倍以下清除。闸门任一位非零即停写：claim 立即答 `busy`，`write_enabled=false` 随心跳在 1 s 内传到各引擎。模型核对（推导：1.75 MiB 行以 542 行/s 持续写入 72 h，删除 119–237 对象/s，宽限 80 s）：有收紧时 `occupied` 峰值 1.05 倍，闸门从不触发；只有闸门（1.1 倍关、1.0 倍开）时累计停写 38–52 h。
   - 默认 10,000,000。按 KPI-26 的 ≤200 B/对象，1.1 倍处约 2.2 GB 目录内存（推导）。

7. 到达水位所需时间（推导；写预算 0.996 GB/s 持续跑满；代码默认容量 20×7.68 TB、`hw` 0.85、`ec_factor` 1.25，折合逻辑数据 104.4 TB，29.1 h 到达）：

| 行大小 | 到 10M 对象的数据量 | 用时 | 先到的水位 | 此时对象数 |
|---|---:|---:|---|---:|
| 1.75 MiB | 18.4 TB | 5.1 h | 对象数 | 10.0M |
| 16 MiB | 167.8 TB | 46.8 h | 容量 | 6.2M |
| 20 MiB | 209.7 TB | 58.5 h | 容量 | 5.0M |

   “写入 1 h 后仍在”对三种行都成立。1.75 MiB 行约 5 h 后进入对象数淘汰，此后写入被收紧到删除速率，留存约 10M ÷ (119–237 对象/s) ＝ 12–23 h（推导，删除速率为 RustFS 1.0.7 实测）；整段淘汰（CS-10）可用后才回到写预算所允许的速率。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `python/kvs3/config.py`、`crates/kvs3-engine/src/config.rs` | 默认映射 | 全部 durable |
| `crates/kvs3-engine/src/put.rs`、`crates/kvs3-engine/src/lib.rs` | `effective_durability`、`temp_split_ok` | 分桶判断 |
| `crates/kvs3-kvcat/src/config.rs` | `validate`、`features.max_objects` | 下限与新键 |
| `crates/kvs3-kvcat/src/gc.rs`、`crates/kvs3-kvcat/src/shares.rs` | `gc_tick`、`count_pressure`、`grace_eff`（后两者新增）；`Arbiter` 的写授予总速率 | 对象数水位、写授予收紧、写闸门 `OBJECTS` 位、有效宽限 |
| `crates/kvs3-kvcat/src/state.rs` | `report`、违例环（新增） | 违例计数 |
| `deploy/vllm/*.json`、`deploy/kvcat/kvcat.toml`、`docs/config-reference.md`、`docs/ops-runbook.md` | — | 显式写出；容量规划表 |

**配置、指标、日志**

- 配置：`features.max_objects`（u64，默认 10,000,000，下限 10,000）；`temp_grace_s` 下限 60。
- 指标：`grace_violation_total` 开始计数；对象数用现有 `ns_objects`；`permits` 不变。
- 日志：`event=evict_start`、`evict_stop`，字段 `reason`（`usage` 或 `count`）、`present`、`occupied`、`target`；`event=write_throttled`，字段 `occupied`、`rate`，每 60 s 至多一条。

**兼容、开关与回滚**

还原翻转 PR 会同时恢复旧映射与“主桶内按 temp 计时到期”，只影响新写入对象；已写成 durable 的对象继续按水位淘汰。不换二进制而只改 `durability_by_class` 时，须两侧都配置 `temp_bucket` 才能退回 temp（第 3 条），否则改动不起作用（差异 D15）。R5.1 的 kvcat 不认识 `max_objects`，忽略并计数。`temp_grace_s` 低于 60 的旧 kvcat 配置在升级后启动失败，`kvcat --check-config` 在升级前即可发现。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CS04-1 | e2e | 默认模板，时钟加速；写入 1,000 行，1 h 后由另一实例复用 | 命中率 ≥95%（HEAD 为 0，红） |
| CS04-2 | unit | `temp_grace_s=59`；60 | 拒绝并给出原因；接受 |
| CS04-3 | contract | 仅引擎侧配置 `temp_bucket` | 对象写入主桶且为 durable；计数 1；kvcat 能删除它 |
| CS04-4 | unit | 随机 claim、写入、访问、淘汰 100 万步，`max_objects=10,000`；再以“删除速率为写入需求的 1/4”持续运行 | `occupied` 不超过 11,000 加关写时已授予未发布的行数；从不淘汰仍有在场子行的父行；`present` 的停止点为 9,500；后一段稳定后不再触发 `OBJECTS` 位，写入速率等于删除速率 ±10% |
| CS04-5 | perf | 负载器写到 10M 并继续 1 h | RSS ≤2.5 GB；claim p99 达到 KPI-23 |
| CS04-6 | contract | 在删除后、宽限内上报 absent | 违例计数加一；超出窗口不加 |
| CS04-7 | e2e | 旧引擎（auto 为 temp）与新引擎混布 | 各自按配置写入，互相可读，删除后无 NOT_FOUND |
| CS04-8 | contract | 还原翻转 PR 的构建，无 `temp_bucket` | auto 重新按 temp 写入并按 TTL 到期；此前写成 durable 的对象不受影响 |

**验收标准**

工作项验收原文；KPI-48 的 R5.2 部分；默认值翻转 PR 附 3 晚 GN-04 证据链接。

**任务拆分**

1. 第 1 天：分桶判断、宽限下限与 `grace_eff`、违例环。
2. 第 2 天：对象数水位、写授予收紧、写闸门、随机用例。
3. 半天：默认值翻转 PR、模板与文档。

**风险**

- 默认 durable 后磁盘写入量不变，但占用从“1 小时的写入量”升到水位线，删除压力推迟到水位处集中出现。上线后第一次触及水位时须有人值守，观察 `gc_deletes_total` 与 `gc_parked_keys`。
- 工作量全部记在 Python 名下，而第 4–6 条在 Rust 侧。需要与 CP-12 的负责人约定评审，或把这三条的编码并入 CP-12。

### DP-16 调度线程 Python 热路径减法

**目标与关联问题**

RC-18。vLLM 的调度线程每让出 1 ms，全部运行中的请求就晚 1 ms 出下一个 token。完成后本层的 `lookup`、`submit`、`poll` 合计 ≤1 µs/键，每步停顿 p99 ≤2 ms，并由夜间门禁长期约束。

**现状**（以 2,048 键的请求计）

| 位置 | 今天的做法 | 代价来源 |
|---|---|---|
| `python/kvs3/request_state.py:78-90` | `_offload_key_positions` 每变长一次，就重排全部键并重建元组、三个 `dict` 与 blob | 解码中的请求每完成一个 chunk 触发一次 O(n) |
| `python/kvs3/vllm_tier.py:436-457` | 每个加载作业逐键查表，拼出位置、父键、两份 blob、两份偏移 | 6 次逐键遍历，两份 `list[int]` 再由 PyO3 逐元素转成 `Vec<u32>` |
| `python/kvs3/vllm_tier.py:573-575` | `submit_put_typed` 传键列表与父键列表 | 引擎逐个取 Python 对象（`crates/kvs3-engine/src/lib.rs:4122-4137`） |
| `python/kvs3/vllm_tier.py:604-607` | 每个完成项三次逐键遍历 | 成功时也不例外 |
| `python/kvs3/metrics.py:208-211` | 每次计数都对标签排序并建元组 | 约 1 µs/次 |
| `python/kvs3/vllm_tier.py:580-581` | 每次提交与完成都遍历在途作业 | O(在途数) |
| `python/kvs3/policies.py:202-259` | 写计划逐键建元组、集合、字典 | 约 2–3 µs/键（推导） |

DP-09 已把 `lookup` 降为整数比较，DP-01 已让全部成功的加载不再遍历。本项处理其余部分。

**设计**

1. `PrefixChain`：每请求一份、只追加的键链，取代三个 `dict` 与元组。

```python
STRIDE = 36     # 32 字节块哈希 + 4 字节大端组号；配置只允许 sha256_cbor，长度固定

class PrefixChain:
    __slots__ = ("tpc", "keys", "index", "blob", "seen", "group")
    # keys: list[bytes]；index: dict[bytes, int]；blob: bytearray；seen: 已处理的源字典长度

    def sync(self, positions: dict) -> bool:
        """把新增键追加进来；返回 False 表示不是单一连续链，调用方改走通用路径。"""
        new = len(positions) - self.seen
        if new == 0:
            return True
        if new < 0:                            # 源字典被重建
            self._clear(); new = len(positions)
        tail = list(itertools.islice(reversed(positions.items()), new)); tail.reverse()
        want = (len(self.keys) + 1) * self.tpc
        for k, pos in tail:                    # 代价只与新增键数成正比
            if pos % self.tpc:                 # 部分块的边界键，不参与前缀链
                continue
            if pos != want or len(k) != STRIDE or k[-4:] != self.group:
                return self._rebuild(positions)
            self.index[k] = len(self.keys); self.keys.append(k); self.blob += k
            want += self.tpc
        self.seen = len(positions)
        return True
```

   `_rebuild` 处理两种少见情形：抢占后块哈希重算，使同一位置出现新键（按位置排序，同位置取最后写入者）；多 cache group（返回 False，沿用 HEAD 的通用实现）。`dict` 自 3.8 起支持反向遍历，所以追加不必跳过旧条目。每行内存为 36 B blob、一个 `dict` 槽与一个列表指针，约 150 B，低于现状的三个 `dict`（推导）。

2. 连续段入口。绝大多数作业的键是链上的一段连续下标，位置与父键都可由起始下标推出，不必传递：

```rust
/// 第 i 行：键 = keys[i*stride..]，位置 = (first_idx+i+1)*tpc，父键 = 前一行；第 0 行的父键为 parent0。
fn submit_get_run(&self, job: u64, slots: &Bound<'_, PyBytes>, keys: &Bound<'_, PyBytes>, stride: usize,
                  first_idx: u32, parent0: &Bound<'_, PyBytes>, prio_bytes: u64, deadline_s: f64) -> PyResult<()>;
fn submit_put_run(&self, job: u64, slots: &Bound<'_, PyBytes>, keys: &Bound<'_, PyBytes>, stride: usize,
                  first_idx: u32, parent0: &Bound<'_, PyBytes>, class: &str) -> PyResult<()>;
```

   `slots` 为小端 `i32` 数组，由 `np.ascontiguousarray(job.chunk_ids, dtype=np.int32).tobytes()` 得到（`chunk_ids` 本来就是 `np.ndarray`，`vllm-0.35.0:vllm/v1/kv_offload/tiering/base.py:89`）。入口校验三项长度一致、`stride` 为 36、槽号非负，之后与 `submit_get_packed` 共用同一内部结构。校验失败抛 `ValueError`；Python 侧捕获后以码 5 的失败完成项上报，因为 vLLM 0.35.0 调用 `submit_load` 时没有兜底（`vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:897-898`），异常会终止 EngineCore。

```python
def submit_load(self, job):
    keys = job.keys if type(job.keys) is list else list(job.keys)
    ch, lo = st.chain, st.chain.index.get(keys[0], -1)
    if lo >= 0 and ch.keys[lo:lo + len(keys)] == keys:      # 同一对象先比指针，约 10 ns/键
        blob = bytes(memoryview(ch.blob)[lo * STRIDE:(lo + len(keys)) * STRIDE])
        self._eng.submit_get_run(job.job_id, slots, blob, STRIDE, lo, ch.keys[lo - 1] if lo else b"", prio, dl)
    else:
        self._submit_get_general(job, keys)                  # 主层已持有中间若干行时会走到这里
```

3. 写计划的连续路径。当 `job.keys` 是连续段时，L1、L2 退化为区间求交，L4 用一次 `maybe_present_for_write_packed` 的字节串完成：

```python
def plan_fast(self, st, lo, hi) -> list[tuple[int, int]]:
    """返回要写的下标区间；与通用路径逐键等价。"""
    a, b = self._class_interval(st, lo, hi)                  # L1 截断与 L2 窗口求交
    if a >= b:
        return []
    base = max(a - 1, 0)
    f = self._present_write_flags(st.chain, base, b)         # bytes，每行 0 或 1；a>0 时含父行
    if a > 0 and not f[0]:
        return []                                            # L3：首行的父行不在，整作业放弃
    runs, i = [], f.find(0, a - base)
    while i >= 0:
        j = f.find(1, i); j = len(f) if j < 0 else j
        runs.append((base + i, base + j))
        i = f.find(0, j)
    return runs
```

   `_class_interval` 的边界：起点为 `max(lo, ⌈pf/tpc⌉−1)`；终点为 `hi`、`⌊max_offload/tpc⌋`、`⌊提示长度/tpc⌋`（`session` 且允许写解码块时除外）、`⌈(pf+窗口)/tpc⌉−1` 的最小值。两项 frontier 约束只用于 `auto` 类且 `admission=second_hit`：此时尚无 frontier 键或其计数不足 2 则区间为空；`admission=always` 与其他类不受约束。`store_admission_total` 的 L1、L2、L4、L5 计数由区间长度一次累加，口径与逐键路径相同。按此写出的模型与 HEAD 规则在 30 万组随机输入上逐项一致（推导，Node.js 模型；实现仍须通过 DP16-4）。

   只有一段时直接 `submit_put_run`；多段时把各段拼成一个通用提交，仍是一个作业。连续作业里缺父键只可能发生在首行，此时已累积的前缀为空，所以 DP-14 把通用路径的“整作业放弃”改为“返回已累积的前缀”之后，两条路径仍然等价。

4. 指标句柄。标签元组在构造时算好，热路径只做一次加法；`inc()` 保留给冷路径：

```python
class CounterCell:
    __slots__ = ("key", "v")
    def add(self, n=1.0): self.v += n
self._m_hit = self._metrics.counter("lookup_decisions_total", decision="hit")
```

5. 在途计数改为两个整数，提交时加一、完成时减一；`inflight` 仪表在每秒一次的发送时读取。

6. 预算（推导；GN-05 实测后回填，【待实测】）：

| 步骤 | 每键 | 2,048 键 |
|---|---:|---:|
| `lookup` 快路径（一次 `dict` 查找、三次整数比较、方法调用） | 0.25 µs | 0.51 ms |
| `admission_probe`（每请求每步一次） | 0.20–0.30 µs | 0.41–0.61 ms |
| `submit_load`（列表比较、memcpy、槽号转换、引擎解析） | 0.08 µs | 0.16 ms |
| `get_finished_jobs`（成功路径不遍历键） | <0.01 µs | 0.01 ms |
| 合计 | 0.54–0.64 µs | 1.1–1.3 ms |

   余量约 35%。2,048 键请求的首步因此在 2 ms 预算内，但同一步只容得下一个这样的首次请求；两个同时到达时该步约 2.6 ms。这是 p99 而不是最大值的指标，不为此引入跨步拆分。

7. 基准与门禁 GN-05。`benches/sched_path_bench.py`（新增）用真实 `TieringOffloadingManager`、真实 `_native` 与本机 mocks3，在同一进程跑两遍：一遍挂本层，一遍挂返回相同结果的空 tier，两者之差即本层开销，避免把 vLLM 自身的主层查找算进来。

| 场景 | 内容 | 判定 |
|---|---|---|
| `lookup-2048` | 冷命中 2,048 键的首步、加载中各步、完成步 | 三个方法合计 ≤1 µs/键 |
| `tentative-384` | 384 键在写 | 每步 ≤2 ms |
| `mixed-256` | 256 个运行中请求每步各产生 0–1 个写作业，64 个等待请求，4 个加载作业 | 每步停顿 p99 ≤2 ms，10 万步 |
| `stats` | 上一场景的 `get_stats` | 平均 ≤20 µs/步 |

   输出为 `kvs3-result/1`（见 `design/verification.md` 2.1 节），另记 `perf stat` 的指令数，供 ABBA 比较。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `python/kvs3/request_state.py` | `PrefixChain`（新增）、`ReqState.chain` | 取代 `prefix_info` 的缓存；`kid_cache` 只在通用路径使用 |
| `python/kvs3/vllm_tier.py` | `submit_load`、`submit_store`、`get_finished_jobs`、`_count_inflight` | 连续路径、整数计数 |
| `python/kvs3/policies.py` | `WritePolicy.plan_fast`（新增） | 见上 |
| `python/kvs3/metrics.py` | `CounterCell`、`Metrics.counter` | 预绑定句柄 |
| `crates/kvs3-engine/src/lib.rs` | `Engine::{submit_get_run, submit_put_run}` | 新增入口 |
| `benches/sched_path_bench.py`、`.github/workflows/nightly-perf.yml` | GN-05 任务 | 新增 |

**配置、指标、日志**

无新配置。`method_seconds`（EN-14）提供线上对应数据；`lookup_decisions_total` 等计数口径不变。

**兼容、开关与回滚**

不设开关：两条路径由差分用例保证等价，通用路径长期保留（多 cache group、非连续作业要用），出现问题时整项回退。vLLM main 的键不再来自 `_offload_key_positions`，`PrefixChain` 只需换数据源（EN-27）。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP16-1 | perf | `lookup-2048` | ≤1 µs/键；同机的 HEAD 存档作对照（RC-18 推导为 1–2 µs/键，是否为红以存档为准） |
| DP16-2 | perf | `mixed-256`，10 万步 | p99 ≤2 ms |
| DP16-3 | unit | 随机追加、重算哈希、边界键、多组，逐步比较 `PrefixChain` 与 HEAD 的 `prefix_info` | 键序、下标、父键一致 |
| DP16-4 | unit | 10 万组随机（类别、`admission` 取值、窗口、有无 frontier、存在位、截断）比较 `plan_fast` 与 `plan` | 写入行集合与 `store_admission_total` 增量逐项相同 |
| DP16-5 | engine | 同一作业经 `submit_get_run` 与 `submit_get_packed` 提交 | 请求路径、请求头、落槽内容逐字节相同 |
| DP16-6 | engine、contract | 长度不符、负槽号、`stride≠36`；真实 manager 下令入口抛错 | `ValueError`，不入队；该作业以失败完成项返回，调度循环不受影响（HEAD 抛出，红） |
| DP16-7 | contract | 256 个请求解码 1,000 步 | `sync` 处理的键数等于新增键数，不随前缀长度增长 |

**验收标准**

工作项验收原文；KPI-09 全部达标；GN-05 连续 3 晚全绿。

**任务拆分**

1. 第 1 天：`PrefixChain`、`submit_get_run`，DP16-3、5、6。
2. 第 2 天：`plan_fast`、`submit_put_run`、计数句柄，DP16-4、7。
3. 第 3 天：基准与 GN-05，DP16-1、2，按实测回填预算表。

**风险**

Python 版本与 CPU 主频影响绝对值，1 µs/键的预算在低主频服务器上可能不够。应对：GN-05 固定机型；若实测超标，先把 `admission_probe` 的过滤器预取批次由 16 调到 32，再考虑把计划结果缓存到请求首次被实际调度为止。

### DP-17 移除 scratch 预取与排队期加载实验

**目标与关联问题**

RC-21、RC-24。删除一条默认关闭、开启后只增加流量的代码路径；用一次真机 A/B 决定“请求排队时就开始加载”是否值得支持。

**现状**

- 预取在 `lookup` 命中后把后续若干键下载到引擎内部缓冲（`python/kvs3/vllm_tier.py:392-423`、`crates/kvs3-engine/src/get.rs:143-301`），正式加载时再从缓冲拷贝。同一请求的后续键在同一步就会被提交加载，两份下载几乎同时开始，正式加载遇到“在途”的预取条目就放弃它并重新下载（`crates/kvs3-engine/src/get.rs:411-444`）。命中率约为 0，流量翻倍，且不经过带宽预算与准入（RC-21）。
- `KvS3OffloadingConnector.may_load_async`（`python/kvs3/connector.py:11-19`）没有接入任何部署模板，`configure` 还会拒绝它（`python/kvs3/tools/configure.py:944-945`）。它的探测键按“每 32 token 一个哈希”计算（`python/kvs3/vllm_tier.py:776`），与运行时的 `tokens_per_hash`（`python/kvs3/vllm_tier.py:197`）无关；而且只看第 1 个 chunk，几乎所有共享系统提示的请求都会被判为“冷命中”。
- vLLM 的规则：设置 `--max-num-inflight-kv-loads` 后，`may_load_async` 返回真的请求进入单独队列，运行批次已满时也能开始加载（`vllm-0.35.0:vllm/config/scheduler.py:78-88`、`vllm-0.35.0:vllm/v1/core/sched/scheduler.py:2922-2930`）；误报会挡住其他异步加载（`vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/base.py:692-694`）。加载期间请求占用整段前缀的 GPU 块。

**设计**

1. 删除清单：

| 层 | 删除 |
|---|---|
| 引擎 | `get.rs` 的 `prefetch_fail`、`prefetch_one` 与正式加载、段加载中的两处查询；`lib.rs` 的 `PrefetchCache` 及其方法、`submit_prefetch_batch`、`submit_prefetch`、`clear_prefetch`、四处清理调用、对应用例 |
| Python | `_maybe_prefetch`、`_prefetched`、`on_request_finished` 中的清理 |
| 指标 | `prefetch_requests`、`prefetch_hits`、`prefetch_drops` |
| 配置 | `features.prefetch_unsafe`；`read_policy.prefetch_window` 保留键名，只接受 0，非 0 报错并说明已删除 |

   请求类别 `prefetch`（只读不写的提示取值）与此无关，保留。

2. 实验用的探测。一次入队调用一次，要求便宜且误报少：

```python
def may_load_cold(self, request, cached_tokens_fn) -> bool:
    """vLLM 线程上调用；先用最便宜的条件排除。"""
    n = len(request.block_hashes) // self._hashes_per_chunk          # tokens_per_chunk // tokens_per_hash
    if n * self._tpc < self._cfg.read_policy.min_load_tokens or not self._eng.read_ready():
        return False
    first = min(cached_tokens_fn(request) // self._tpc, n - 1)        # GPU 前缀缓存之后的第一个 chunk
    keys = b"".join(bytes(request.block_hashes[(i + 1) * self._hashes_per_chunk - 1]) + self._group4
                    for i in range(first, n))
    run, q, bw, flags = self._eng.admission_probe(keys, offsets_for(n - first), 0)
    return bool(flags & READABLE) and self._read.decide(run, first, q + self._unsub_total, bw, self._clock()).ok

class KvS3OffloadingConnector(OffloadingConnector):
    def may_load_async(self, request):
        tier, kcm = registry.get_tier(), getattr(self, "_kv_cache_manager", None)
        if tier is None or kcm is None:
            return False
        return tier.may_load_cold(request, kcm.get_num_cached_tokens)
```

   `get_num_cached_tokens` 只查询、不占用引用（`vllm-0.35.0:vllm/v1/core/kv_cache_manager.py:264-284`）。判定与正式准入使用同一个 `decide`，所以“预计会加载”与“实际会加载”一致，误报只来自两次查询之间的状态变化。

3. 实验方案（`proof/spikes/may-load-async/`）：

| 项 | 取值 |
|---|---|
| 两臂 | A：标准 `OffloadingConnector`；B：`KvS3OffloadingConnector`，`--max-num-inflight-kv-loads` 取 2、4、8 三档 |
| 负载 | 70B；提示 32K，其中 90% 为冷层已有前缀；到达率取“运行批次占满、等待队列非空”的 0.9 与 1.1 倍饱和点；另加一组全部未命中的对照 |
| 次序 | ABBA，每段 ≥10 分钟，预热 2 分钟，每个组合至少 4 段 |
| 记录 | TTFT p50/p99、ITL p99、输出吞吐、抢占次数、GPU 块占用、误报率（判真而最终未加载的比例）、每步停顿 |
| 转正条件 | TTFT p50 改善 ≥15%，ITL p99 劣化 ≤5%，输出吞吐不降，未命中对照组无显著差异；全部同时满足 |

   转正：`configure` 允许该连接器，补部署文档与 GN-01 用例，列为可选项而不是默认。不转正：文件移到 `examples/may_load_async/`，README 写明结果与“不受支持”，删除 `registry` 与 `likely_cold_hit`，结论写入 `proof/spikes/may-load-async/RESULT.json`。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/get.rs`、`crates/kvs3-engine/src/lib.rs`、`crates/kvs3-engine/src/metrics.rs` | 见删除清单 | 删除 |
| `python/kvs3/vllm_tier.py` | `_maybe_prefetch`、`likely_cold_hit`、`may_load_cold`（新增） | 删除与替换 |
| `python/kvs3/connector.py` | `KvS3OffloadingConnector` | 见上 |
| `python/kvs3/config.py`、`python/kvs3/features.py` | `prefetch_window`、`prefetch_unsafe` | 见删除清单 |
| `proof/spikes/may-load-async/`（新增） | 负载脚本、结果 | — |
| `docs/architecture.md`、`docs/config-reference.md`、`docs/ops-runbook.md` | 预取章节 | 删除 |

**配置、指标、日志**

删除上述键与指标。实验臂的开关只在 vLLM 命令行，不进入 `features`。

**兼容、开关与回滚**

`prefetch_window` 为 0 的旧配置（全部模板如此）不受影响。R5.0–R5.1 中带 `prefetch_unsafe` 的配置在 R5.2 只会得到“未知特性键”告警，但同时设置的非 0 窗口会报错。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP17-1 | unit | `prefetch_window=4`；0 | 报错并提示已删除；正常 |
| DP17-2 | perf | 删除前后跑 GN-03 的 `get-512x20m` 与 KPI-07 场景 | 吞吐、准入率差异在 A/A 噪声内 |
| DP17-3 | unit | `tokens_per_hash` 取 16、32、64，chunk 为 64 token | 探测键与 vLLM `make_offload_key` 产生的键逐字节相同（HEAD 在 16 与 64 下错误，红） |
| DP17-4 | contract | 首个 chunk 在 GPU 缓存、其余不在冷层 | 返回假（HEAD 返回真，红） |
| DP17-5 | e2e | GPU 真机 A/B | 产出 `RESULT.json`，结论按条件自动判定 |

**验收标准**

工作项验收原文。实验无论结论如何，仓库中都不再有“存在但无人能用”的连接器。

**任务拆分**

1. 第 1 天：删除预取，DP17-1、2。
2. 第 2 天：探测实现、负载脚本，DP17-3、4。
3. 半天：真机运行后的判定与归档（机时由 EN-11 的环境提供）。

**风险**

排队期加载会提前占用 GPU 块，可能提高抢占率并抵消收益；这正是设置 ITL 与吞吐条件的原因。实验只跑 70B，结论不外推到 MoE 模型。

### SE-05 网关示例与绑定 rid 的签名提示

**目标与关联问题**

RC-99、RC-100。交付一个能运行、经真实 vLLM 验证的网关示例，以及绑定到单个请求的签名提示。完成后，截获的提示不能用于其他请求；两个租户的相同前缀落在不同的键上。

**现状**

- 签名有效期 300 s，`nonce` 只要求非空，不查重（`python/kvs3/hints.py:9`、`python/kvs3/hints.py:66-72`）；签名不含请求号，同一份提示 5 分钟内可附在任意请求上。
- 每个带提示的请求都打开并读取一次密钥文件，发生在调度线程上（`python/kvs3/request_state.py:32-44`、`python/kvs3/request_state.py:122`）。
- 仓库只有改写函数（`python/kvs3/gateway/plugin.py:53-95`），没有可运行的服务；实例选择用取模（`python/kvs3/gateway/plugin.py:98-103`），实例数一变几乎全部会话改道。
- 文档把签名字段写成不存在的 `gateway_sig`（`docs/config-reference.md:417`、`docs/migration-r3.md:63`），并称 `tenant` 会写入元数据（`docs/config-reference.md:408`），代码中该值解析后无人使用（`python/kvs3/request_state.py:157`）。

**设计**

1. 提示 v2。在现有字段上增加 `v`（固定为整数 2）与 `rid`（32 位小写十六进制，网关为每个请求随机生成）。规范串为 9 行，以 `\n` 连接，末尾无换行：

```text
kvs3-hint-v2
<tenant，null 为空行>
<class>
<persist：true 或 false>
<max_offload_tokens，null 为空行>
<ts：十进制 Unix 秒>
<nonce>
<digest>
<rid>
```

   `sig = hex(HMAC-SHA256(key, 规范串))`。`tenant` ≤128 字节、`nonce` 8–64 字符、`digest` ≤64 字符，任一字段含控制字符（<0x20 或 0x7F）即拒绝，防止换行造成字段错位。

   黄金样本（实测，Node.js 计算）：密钥文本 `0f1e2d3c4b5a69788796a5b4c3d2e1f0`；九行依次为 `kvs3-hint-v2`、`acme`、`shared`、`false`、`4096`、`1767000000`、`9f86d081884c7d65`、`e3b0c44298fc1c14`、`0123456789abcdeffedcba9876543210`；`sig` = `2c632681e612679e7888eccf191b4e2af336b159faca85c4861702d942b2b393`。

2. 校验次序：字段类型与长度 → `v` → 时间窗 → 签名（当前与前一把密钥，`compare_digest`）→ `rid` 绑定 → 防重放。前一步失败不进入后一步，拒绝原因分别为 `bad_fields`、`version`、`expired`、`bad_sig`、`rid_mismatch`、`replay`；拒绝后请求照常执行，只是按默认 `auto` 类处理。

3. `rid` 绑定与防重放。vLLM 采用 `X-Request-Id` 头（`vllm-0.35.0:vllm/entrypoints/serve/engine/serving.py:136-145`），引擎看到的请求号形如：

| 接口 | `ctx.req_id` |
|---|---|
| chat | `chatcmpl-<rid>-<8 位随机>`；`n>1` 时为 `0_chatcmpl-<rid>-<随机>`、`1_…` |
| completions | `cmpl-<rid>-0-<随机>`、`cmpl-<rid>-1-<随机>`（多个 prompt） |
| responses | `resp_<rid>_0-<随机>`、`…_1-<随机>`（工具调用的后续轮次） |

```python
_TAIL = re.compile(r"-[0-9a-f]{8}\Z")                  # vLLM 追加的随机后缀
_CHILD = re.compile(r"(\d+)_")                          # n>1 时的子请求序号

def bind(req_id: str, rid: str) -> tuple[str, str] | None:
    """返回 (主干, 变体)；rid 不是以 - _ 或首尾为界的完整片段时返回 None。变体不含随机后缀。"""
    at = req_id.find(rid)
    end = at + len(rid)
    if at < 0 or (at and req_id[at - 1] not in "-_") or (end < len(req_id) and req_id[end] not in "-_"):
        return None
    m = _CHILD.match(req_id, 0, at)
    return req_id[m.end() if m else 0:end], f"{m[1] if m else ''}|{_TAIL.sub('', req_id[end:])}"

class ReplayTable:
    """nonce -> (到期时刻, 主干, 已见变体)；只在调度线程访问，时刻取 time.monotonic()。"""
    CAP, HOLD_S, MAX_VARIANTS = 65_536, 120.0, 1_024      # 2 × 60 s：ts 超前 60 s 的提示到首次使用后 120 s 才失效
    def admit(self, nonce, stem, variant, now) -> bool:
        self._expire(now)                                # 按插入次序从队首弹出过期项，均摊 O(1)
        e = self._d.get(nonce)
        if e is None:
            if len(self._d) >= self.CAP: self._d.popitem(last=False)
            self._d[nonce] = (now + self.HOLD_S, stem, {variant})
            return True
        if e[1] != stem or variant in e[2] or len(e[2]) >= self.MAX_VARIANTS:
            return False
        e[2].add(variant)
        return True
```

   同一 `nonce` 只允许同一主干下的不同变体，所以 `n>1`、多 prompt、多轮工具调用都能通过，而重放同一请求（随机后缀不同、变体相同）或换一个接口重放（主干不同）都会被拒绝。随机后缀必须先去掉再取变体：若用一个带可选分组的正则一次匹配，`-<随机>` 会被并入变体，chat 接口的重放就全部放行；而且每个请求的 `rid` 不同，正则缓存必不命中，每次都要重新编译。每条约 0.4 KB，表满约 26 MB；每秒 100 个带提示的请求时稳定在 12,000 条、4.8 MB（推导）。防重放按实例进行：在有效期内把提示重放到另一个实例仍可成功一次，影响限于该请求的缓存策略，不影响租户隔离。

4. 密钥。文件最多两行：第一行为当前密钥，第二行为前一把。`HintKeys` 在后台线程每秒 `stat` 一次，修改时间或 inode 变化才重读，成功后整体替换一个不可变元组；读取失败保留旧值并计数。环境变量 `KVS3_GATEWAY_HMAC_KEY` 优先，只在启动时读一次。请求路径不再有文件操作。

5. 网关示例 `examples/gateway/`（新增），基于 aiohttp（vLLM 自带依赖，`vllm-0.35.0:requirements/common.txt:19`）：

```text
客户端 ─► 鉴权：API key 的 SHA-256 查 tenants.toml ─► 白名单路径 ─► 清洗 ─► 注入 ─► 选实例 ─► 流式转发
```

| 步骤 | 规则 |
|---|---|
| 白名单 | `POST /v1/chat/completions`、`/v1/completions`、`/v1/responses`；`GET /v1/models`、`/health`；其余 404 |
| 清洗 | 删除请求体中的 `cache_salt`、`kv_transfer_params`、`request_id`，删除请求头 `X-Request-Id`、`X-data-parallel-rank`；`Authorization` 换成网关自己的上游密钥 |
| 注入 | `cache_salt = hex(HMAC-SHA256(租户盐密钥, "kvs3/v1"))`；`kv_transfer_params.kvs3` 为签名提示；`X-Request-Id: <rid>`；responses 接口不读该头，改写请求体 `request_id = "resp_" + rid`（`vllm-0.35.0:vllm/entrypoints/openai/responses/protocol.py:609`） |
| 选实例 | 以会话号，否则以首 1,024 字符的散列为键做最高随机权重散列；目标在途数超过均值 1.25 倍时取次选 |
| 转发 | 逐块透传响应体，客户端断开即取消上游请求 |

   限流、计费、高可用、密钥管理不在示例范围内，README 首段写明“示例，不可直接用于生产”（主文档 §7 的 RC-99 条目）。

6. 隔离的边界写进文档：vLLM 把 `cache_salt` 计入首块哈希（`vllm-0.35.0:vllm/v1/core/kv_cache_utils.py:699-703`），冷层键由块哈希派生，因此不同盐的相同前缀键不同。**隔离完全依赖网关注入盐；能直接访问 vLLM 端口的客户端可以自选盐，没有网关就没有租户隔离。** 部署文档要求 vLLM 只监听网关可达的地址。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `python/kvs3/hints.py` | `_canonical`、`sign_hint`、`verify_hint`、`bind`、`ReplayTable`、`HintKeys`（后三者新增） | v2 |
| `python/kvs3/request_state.py` | `ReqState.parse`、`_load_hmac_key`、`tenant` | 改用 `HintKeys`；删除后两者 |
| `python/kvs3/vllm_tier.py` | `__init__`、`on_new_request`、`shutdown` | 持有 `HintKeys` 与 `ReplayTable` |
| `python/kvs3/gateway/plugin.py` | `rewrite`、`choose_instance` | 产出 `rid` 与 v2 提示；最高随机权重散列 |
| `examples/gateway/`（新增） | `server.py`、`tenants.example.toml`、`README.md` | 示例 |
| `docs/config-reference.md`、`docs/migration-r3.md`、`docs/install-deploy.md` | — | 更正字段名、`tenant` 说明、隔离边界、密钥轮换步骤 |

**配置、指标、日志**

- 配置：`gateway_hmac_key_file` 语义扩展为至多两行；`trust_client_hints` 不变。
- 指标：`hints_rejected_total{reason}` 增加取值 `version`、`rid_mismatch`、`replay`、`key_reload_failed`。

**兼容、开关与回滚**

R5.3 的引擎拒绝 v1 提示，计入 `version`；影响只是该请求退回 `auto` 类。升级次序：先升级全部引擎，再升级网关；网关先升级时，旧引擎因规范串不同而拒绝 v2 提示，后果相同。两行密钥文件会被旧引擎当成一把密钥，所以轮换密钥也须在全部引擎升级后进行。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| SE05-1 | unit | 黄金样本；逐字段篡改 | 签名相等；全部拒绝 |
| SE05-2 | unit | 上表 7 种请求号形式，各取两个不同的随机后缀；`rid` 前后粘连字符；没有随机后缀 | 绑定成功且两个后缀得到相同的（主干，变体）；`rid_mismatch`；绑定成功 |
| SE05-3 | unit | 三种接口各自重放同一请求（新的随机后缀）、换接口重放、61 s 前的提示、更换 `rid`；`ts` 比本机快 50 s 的提示在首次使用 70 s 后重放 | 全部拒绝（HEAD 全部接受，红） |
| SE05-4 | contract | 真实 vLLM 0.35.0 的 HTTP 服务经网关发送三种接口、`n=2`、双 prompt、流式，共 1,000 个 | 提示接受率 100% |
| SE05-5 | contract | 两个租户发送相同 4K 前缀 | 冷层键集合不相交，第二个租户命中为 0；同租户第二次命中 |
| SE05-6 | contract | 客户端自带 `cache_salt`、`kv_transfer_params`、`request_id` | 上游收到的均为网关的值 |
| SE05-7 | unit | 统计请求路径上的 `open` 与 `stat` 次数；轮换密钥 | 0 次（HEAD 每请求 1 次，红）；2 s 内新旧密钥均可用 |

**验收标准**

工作项验收原文；校验耗时 ≤20 µs/请求（调度线程）。

**任务拆分**

1. 第 1 天：`hints.py` v2、`ReplayTable`、`HintKeys`，SE05-1、2、3、7。
2. 第 2 天：网关示例。
3. 第 3 天：真实 vLLM 契约用例 SE05-4、5、6。
4. 半天：文档。

**风险**

- 网关与引擎的时钟偏差超过 60 s 会使提示全部失效。应对：`hints_rejected_total{reason="expired"}` 占比 >1% 告警；部署文档要求两侧 NTP。
- 设置了 `VLLM_DISABLE_REQUEST_ID_RANDOMIZATION` 时没有随机后缀，绑定仍成立：`_TAIL` 匹配不到时变体原样保留。

### CS-05 fenced 权重状态机与 NONE_HASH 自愈

**目标与关联问题**

RC-65、RC-76。完成后：普通 drain 后 2 s 内恢复读写；换了权重而没有确认时保持关闭；舰队失效操作（bump）即时生效；NONE_HASH 冲突可由管理员在 60 s 内全舰队修复。

**现状**

- `drain_jobs` 在 fenced 模式下总是调用 `fence()`（`python/kvs3/vllm_tier.py:691-692`），置 `fenced=true`（`crates/kvs3-engine/src/lib.rs:4266-4271`）；只有心跳看到更新的 epoch 才会解除（`crates/kvs3-engine/src/lib.rs:2716-2763`）。一次睡眠或清缓存就让该实例的冷层一直关闭；唯一的在线恢复手段是 bump，而它会作废全舰队的缓存。
- 误放行：没有版本文件时，bump 之后的任意一次 drain 都满足切换条件（`crates/kvs3-engine/src/lib.rs:3191-3211`）；启动时直接采用当前 epoch（`crates/kvs3-engine/src/lib.rs:2075-2083`），以旧权重重启的实例会写进新 epoch 的命名空间。
- 版本文件的**路径**进入 `ns_id`（`python/kvs3/namespace.py:92-93`），路径不同的两台机器互不命中；版本**内容**反而不进入。
- NONE_HASH：首个注册者的指纹被固定，其余不同者得到 409 后不再重试（`crates/kvs3-engine/src/lib.rs:1944-1951`），kvcat 没有重置入口。epoch 切换时引擎丢弃该字段（`crates/kvs3-engine/src/config.rs:516`），而 Python 只上报一次（`python/kvs3/vllm_tier.py:291-293`），此后不再核对。

**设计**

1. 身份由内容决定。`WeightsId = (epoch, generation, version, model_fp)` 全部进入命名空间字段：`weights_epoch="fenced:{epoch}"`、`kvcat_generation`、`weights_version`（版本文件内容，取代路径）、`model_fp`（复算值）。由此 epoch 只剩一个含义：作废计数。bump 之后，未换权重的实例进入“新 epoch＋旧指纹”的命名空间，与换了权重的实例天然不相交，不需要为了安全而关闭。这改变了 RC-65 修复建议中“bump 后未换权重者保持关闭”的做法，跨权重命中同样为 0，可用性更高。bump 只作废冷层；若因 KV 内容有误而 bump，还须重置各实例的前缀缓存，否则留在 vLLM 内存里的旧块会再次写进新命名空间。

2. 版本文件是“新权重已加载”的确认，由部署工具写入（写临时文件后改名）：

```json
{"state": "ready", "version": "2027-01-08-a", "model_fp": "229392863a32f0a5"}
```

   - `state` 取 `loading` 或 `ready`；`model_fp` 可省；`in_memory=true`（缺省 false）表示该版本只在显存里、磁盘上没有，RL 在线更新必须带上；`loading` 另带 `nonce`（16 位十六进制），供实例确认时引用。文件 ≤4 KB，内容不合法按缺失处理。
   - 兼容 HEAD 的纯文本形式：整个内容视为 `version`，`state=ready`。
   - 本层只能看到“发生过 drain”，看不到显存是否已换（V4）；而睡眠式更新的 drain 发生在加载**之前**。所以不能用 drain 推断权重状态，规则改为：**新版本只有写在“加载迹象”之后才算确认**。加载迹象有两种：见过 `loading`，或权重目录的 `stat` 签名与打开时不同。
   - **两阶段流程**（推荐，RL 在线更新必须使用）：① 写 `loading`；② 等全部实例确认已关闭；③ 更新权重，并重置包含连接器的前缀缓存；④ 写 `ready` 与新版本。
   - ② 靠确认文件：自检线程看到新内容且已置 `FENCED` 后，把 `{"nonce","boot","state"}` 写进 `<版本文件>.ack/<inst16>`（先写临时文件再改名），此后状态每变一次就重写。`begin --expect N [--timeout 30]` 等到 N 个实例回应同一 `nonce` 才返回，超时以非零码退出；收到的（`inst16`，`boot`）清单存为同目录的 `_begin.json`。`commit` 时有实例的 `boot` 已变，说明它中途重启、可能装回了旧权重，工具拒绝提交并列出，须从 `begin` 重做。不能看 `weights_state`：空闲实例没有调度步，`/metrics` 停在旧值（V5）。目录不可写时退回固定等待 2 s（10 个轮询周期）并告警；版本文件放在网络文件系统上时，目录缓存会让改名晚数十秒才可见，必须使用确认文件。
   - ③ 的次序：调度已暂停（睡眠、`/pause`）时先后不限；仍在服务时必须**先更新、后重置**。反过来做，重置之后、更新之前算出的旧权重 KV 会留在 vLLM 的缓存里，写 `ready` 之后再被存进新命名空间，本层无从察觉。
   - 睡眠与 `/pause` 默认一并重置（`vllm-0.35.0:vllm/v1/engine/core.py:1127-1157`、`vllm-0.35.0:vllm/entrypoints/rl/online/api_router.py:31-36`）；单独的在线更新不会（`vllm-0.35.0:vllm/v1/engine/async_llm.py:1553-1568`），须再调 `POST /reset_prefix_cache?reset_running_requests=true&reset_external=true`（`vllm-0.35.0:vllm/entrypoints/serve/dev/cache/api_router.py:20-43`），并以应答 `success=true` 为准：仍有块被占用时本地重置失败，连接器却照样被排空（`vllm-0.35.0:vllm/v1/core/sched/scheduler.py:3515-3525`），所以“发生过 drain”不能代替这个应答。失败时隔 1 s 重试。
   - 纯文本形式只支持更换磁盘上的权重，次序固定为：换磁盘 → 加载 → 重置 → 写文件。它不带指纹，启动时以配置的 `model_fp` 为准，所以换过权重后重启还须同步更新配置，否则停在 `FpMismatch`。

   新增小工具 `python -m kvs3.tools.weights_version begin|commit|show`：`commit --model DIR` 自动计算并写入指纹，`commit --in-memory` 用于在线更新，二者必选其一；带 `--reset-url URL`（可重复）时先由工具逐个调用上述重置并检查应答，再写 `ready`，次序错误因此不会发生；`show` 列出各实例最近确认的状态。重置、睡眠、`/pause` 与在线更新接口都只在 `VLLM_SERVER_DEV_MODE=1` 时注册（`vllm-0.35.0:vllm/entrypoints/launchers/api_server/routers.py:46-53`），须由网关拦截，不得对外开放。

3. 判定是一个纯函数，输入齐全、无副作用，便于穷举：

```rust
// crates/kvs3-engine/src/fence.rs（新增）
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct WeightsId { pub epoch: u64, pub gen: String, pub version: String, pub fp: String }
pub enum FileState { Missing, Loading, Ready { version: String, fp: Option<String>, in_memory: bool } }
pub struct Verified { pub drain_no: u64, pub file_no: u64, pub fp: String }
pub struct Obs<'a> {
    pub epoch: Option<(u64, &'a str)>,           // 最近一次成功心跳；drain 之后须重新取得
    pub file: &'a FileState, pub file_no: u64,   // 内容每变一次加一
    pub drain_no: u64,                           // 每次 fence_drain 加一
    pub armed: Option<u64>,                      // 自打开（未打开过则自启动）以来首次出现加载迹象时的 file_no；重新打开时清空
    pub disk_dirty: bool,                        // 目录签名与打开时不同
    pub verified: Option<&'a Verified>,
}
pub struct Open { pub id: WeightsId, pub drain_no: u64 }
pub enum Decision { Keep, Reopen, Switch(WeightsId), Block(Why) }
pub enum Why { VersionMissing, Loading, Unconfirmed, DrainMissing, NoEpoch, StaleEpoch, Verifying,
               VersionNotUpdated, FpMismatch }

pub fn decide(open: Option<&Open>, o: &Obs<'_>, cfg_fp: &str) -> Decision {
    use Decision::*;
    let (version, declared, in_memory) = match o.file {
        FileState::Missing => return Block(Why::VersionMissing),
        FileState::Loading => return Block(Why::Loading),
        FileState::Ready { version, fp, in_memory } => (version, fp.as_deref(), *in_memory),
    };
    let same = open.is_some_and(|op| op.id.version == *version);
    let confirmed = o.armed.is_some_and(|n| o.file_no > n);  // 该版本写在加载迹象之后
    if open.is_none() && in_memory && !confirmed { return Block(Why::Unconfirmed); }  // 重启装入的是磁盘权重，不是该版本
    if let Some(op) = open {
        if same && o.disk_dirty { return Block(Why::VersionNotUpdated); }
        if !same && !confirmed { return Block(Why::Unconfirmed); }
        if op.drain_no == o.drain_no {                       // 打开后没有 drain
            if !same { return Block(Why::DrainMissing); }    // vLLM 自己的前缀缓存也还是旧权重算的
            return match o.epoch {
                None => Keep,                                // kvcat 不可达不关闭已打开的实例
                Some((e, g)) if (e, g) == (op.id.epoch, op.id.gen.as_str()) => Keep,
                Some((e, g)) if g == op.id.gen && e < op.id.epoch => Block(Why::StaleEpoch),
                Some((e, g)) => Switch(WeightsId { epoch: e, gen: g.into(), ..op.id.clone() }),
            };
        }
    }
    let Some((e, g)) = o.epoch else { return Block(Why::NoEpoch) };
    let Some(v) = o.verified.filter(|v| v.drain_no == o.drain_no && v.file_no == o.file_no)
        else { return Block(Why::Verifying) };
    let expect = match (declared, open) {
        (Some(d), _) => Some(d),
        (None, Some(op)) if same => Some(op.id.fp.as_str()),
        (None, None) => Some(cfg_fp),                        // 启动：以配置的指纹为准
        (None, Some(_)) => None,                             // 新版本且未声明指纹：以复算值为准
    };
    if expect.is_some_and(|x| x != v.fp) {
        return Block(if same { Why::VersionNotUpdated } else { Why::FpMismatch });
    }
    let id = WeightsId { epoch: e, gen: g.into(), version: version.clone(), fp: v.fp.clone() };
    match open { Some(op) if op.id == id => Reopen, _ => Switch(id) }
}
```

   逐情形结果：

| 情形 | 结果 |
|---|---|
| 睡眠或清缓存，磁盘与版本文件未变 | 复算相同 → `Reopen`，命名空间不变 |
| 磁盘已换、版本文件未变，无论是否 drain | `VersionNotUpdated`，保持关闭 |
| 两阶段流程 | `Loading` → `Verifying` → `Switch` |
| 两阶段流程在更新开始前放弃，写回原版本 | `Keep` 或 `Reopen`，回到原命名空间。更新已经开始的，须先把原权重完整加载回去，或按新版本提交 |
| 写入新版本，此前没有任何加载迹象 | `Unconfirmed`，重走两阶段流程即恢复 |
| 新版本已确认，但没有重置缓存 | `DrainMissing`，重置一次即恢复 |
| 版本文件声明的指纹与磁盘不符 | `FpMismatch` |
| 版本文件没有给出指纹（纯文本，或省略 `model_fp`），换过权重后重启而配置的 `model_fp` 未更新 | `FpMismatch`；更新配置后恢复 |
| 在线更新过权重的实例重启（`in_memory`） | `Unconfirmed`，直到它亲历下一次两阶段更新 |
| bump，权重未换 | 不等 drain，直接 `Switch` 到新 epoch |
| 以旧权重重启，舰队已 bump | 进入（新 epoch，旧版本，旧指纹），不污染新权重 |
| 从旧备份恢复的 kvcat 报出更小的 epoch | `generation` 相同 → `StaleEpoch`；不同 → 视为新代，`Switch` |
| kvcat 不可达 | 已打开的继续；drain 之后保持关闭直到恢复 |

   随机模型核对（推导；每种流程 4,000 次、每次 260 步，随机插入无关的 drain、bump 与 kvcat 中断，文件与目录变化延迟若干步才可见，切换分两步提交；“违例”指开放期间，命名空间的版本与显存中的权重不同，或 vLLM 缓存里还有别的权重算出的 KV）：

| 流程 | 违例 | 结束时已恢复 |
|---|---:|---:|
| 两阶段，服务中：换磁盘 → 加载 → 重置 | 0 | 100% |
| 两阶段，先睡眠（重置）：换磁盘 → 加载 | 0 | 100% |
| 两阶段，RL 在线更新：服务中先更新后重置 | 0 | 100% |
| 两阶段，RL 在线更新：暂停后先重置后更新 | 0 | 100% |
| 两阶段，更新开始前放弃 | 0 | 100% |
| 纯文本：换磁盘 → 加载 → 重置 → 写文件 | 0 | 100% |
| 纯文本：睡眠 → 换磁盘 → 加载 → 写文件 | 0 | 约 97%，其余停在 `DrainMissing` |
| 误用：JSON 直接写新版本，隔一个以上轮询周期再换磁盘 | 0 | 0%，停在 `Unconfirmed` |
| 误用：换磁盘后、加载前就写新版本 | 有 | 100% |
| 误用：RL 在线更新而不写 `loading` | 有 | 0% |
| 误用：两阶段，服务中先重置后更新 | 有，直到下一次重置 | 100% |

   最后三行没有任何本地信号可供识别，只能靠流程约束：前两行写入部署文档的前置条件，第三行由 `commit --reset-url` 挡住。

   再加入实例随机重启（推导；每种流程 6,000 次、每次 320 步，平均每次重启两回以上）：各两阶段流程违例仍为 0。去掉 `in_memory` 判断，在线更新流程有近一半步数违例，因为重启装回磁盘上的旧权重，而版本文件仍指向新版本；只去掉 `commit` 的重启检查，也会出现违例。

4. 执行。`fence_tick` 是唯一调用 `decide` 的地方，触发点为：每次心跳应答后、`fp_request`、`submit_weights_fp`、`fence_drain`。在 control 锁内求值：`Block`、`Switch` 置 `BLOCK_FENCED` 位，`Keep`、`Reopen` 清位；切换在锁外执行。本模式下放行与否只由 `decide` 决定，CS-01 的两个原因位不再使用；“无法复算”没有结果可提交，即保持关闭，等价于 `strict`：

```text
启动：initial_init 取得 epoch 后等待首个复算结果，再由 decide 给出命名空间，之后才注册与取快照
fence_drain() -> int：调度线程在 drain 完成后调用，只改内存并唤醒心跳任务。drain_no += 1；清除 verified 与 epoch 观察值；置 FENCED
fp_request(sig: bytes | None) -> (weights_state, nonce, (drain_no, file_no) | None)：WeightsVerifier 每 200 ms 调用一次，复算期间不停；
        释放 GIL 后重读版本文件，更新 file_no、disk_dirty、armed 并执行 fence_tick，所以返回时 FENCED 已反映新内容，可据此写确认文件
        第三项为待复算的一对序号，仅当文件为 ready 且缺少匹配的结果时给出
        sig 为目录签名，每秒重算；拿到新的序号对时先重算签名，与上次一致就直接提交上次的指纹
submit_weights_fp(drain_no, file_no, fp, sig)：先重读版本文件，序号与当前值不符则丢弃；相符则保存
Switch(id)：沿用 spawn_switch_task 的单飞与退避；注册与取快照成功后重读版本文件并重新求值，目标已变则放弃本次
```

   - 版本文件只由自检线程与切换任务读取；调度线程和 control 锁内都不做文件 I/O，文件所在的网络盘卡住时不会拖住调度。
   - 复算用 `subprocess.Popen`，每 200 ms 查一次是否结束，期间 `fp_request` 照常；出现 `loading` 或新的序号对就终止子进程。若像 CS-01 那样阻塞等待至多 55 s，期间写入的 `loading` 无人看到：`begin` 等不到确认，读到一半旧文件的结果还可能以旧序号通过。
   - 提交点保持 HEAD 的次序：先置位，再替换命名空间与 presence，最后清位（`crates/kvs3-engine/src/lib.rs:2151-2190`），读者不会看到半切换的状态。清位前须在同一次持锁内再比较 `drain_no` 与 `file_no`，变了就保留该位；HEAD 前后两次取锁，之间到来的 drain 会被末尾的赋值抹掉（`crates/kvs3-engine/src/lib.rs:2181`）。
   - 不等 drain 的切换（bump）发生时可能有在途作业。它们始终使用提交时的命名空间：写作业已是如此，切换后的发布直接丢弃（`crates/kvs3-engine/src/put.rs:1477-1478`）；读作业用 DP-03 的 `ReadJob.ns`。命名空间与当前不同的作业，其 absent、corrupt 结果不写入当前的 absent 表，也不上报。HEAD 逐对象读取当前命名空间（`crates/kvs3-engine/src/get.rs:394-404`），会拿新命名空间去取按旧目录判定命中的键，得到一批假的 404。
   - `fence()` 与 `fence_for_epoch()` 删除，现有 fenced 引擎用例改写为新入口。

5. 目录签名与复算加速。签名为各分片（inode、大小、`mtime_ns`、`ctime_ns`）四元组的 SHA-256。签名未变则直接复用上次的指纹，不读内容；`ctime` 不能由普通工具回设，复制时保留时间戳也会改变它。普通 drain 的恢复耗时因此约为“一次目录 `stat` ＋ 一次心跳往返”，目标 ≤2 s；需要重新读内容时另加 CS-01 的复算时间。签名每秒检查一次，从换磁盘到加载完成少于 1 s 的情形可能漏检，几十 GB 的权重不会出现【待核实：小模型部署改用两阶段流程】。

6. NONE_HASH 自愈。
   - 引擎保存本机指纹 `local_nh`，与命名空间分开；每次注册（含 epoch 切换后）都附带。指纹不进入 `ns_id`（`crates/kvs3-common/src/ns.rs:51-67`），所以附带它不会改变命名空间。
   - `NONE_HASH` 位置位期间，每 30 s（±20%）重新注册，200 即清位。这缩短了 AV-01 的 60 s 周期，仅对该位生效。
   - 409 应答带回 kvcat 已存的 `none_hash_fp`（§3.4 已有该字段），引擎日志同时打印两个值。
   - 管理接口：

```text
POST /v1/admin/none_hash/reset        管理令牌
请求  {"ns":"<16 hex>", "none_hash_fp":"<64 hex，可省>"}
200   {"ns":"…", "old":"…", "new":"…", "agree":97, "disagree":3}
400   ns 或指纹格式错误；404 未知 ns
409   {"error":"ambiguous","candidates":[{"none_hash_fp":"…","instances":5},…]}
```

     省略指纹时取当前存活实例上报值中的多数；没有过半者返回 409 与候选列表。kvcat 为此在实例表中保存每个实例最近上报的指纹（被拒绝的注册也记录）。新值先持久化再应答：v2 状态写一条描述符记录，v1 状态触发一次整份落盘。
   - 重置之后，先前占位的错配实例仍以为自己注册成功。kvcat 逐个比较实例表中的上报值，不一致者置 `nh_mismatch`（与管理员开关分开存放，重新注册一致后清除），对其心跳答 `read_enabled=write_enabled=false`；引擎看到 `read_enabled` 由真变假时立即重新注册一次，得到 409 后置 `NONE_HASH` 位并打印两个值。
   - 旧指纹下写入的对象，其键由另一条哈希链派生，永远不会被命中，随容量淘汰，不会造成错误命中。

7. 私有字段缺失。`_offload_key_positions` 不存在时，HEAD 静默退化为空前缀（`python/kvs3/compat.py:74-75`）。改为启动时检查，缺失则置 MISS-only 并记 ERROR；可用的公开接口由 EN-27 接入。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/fence.rs`（新增） | `decide`、`WeightsId`、版本文件解析 | 见上 |
| `crates/kvs3-engine/src/lib.rs` | `heartbeat_loop`、`initial_init`、`attempt_switch`、`verify_nonehash`、`register_descriptor_for`、`fence`、`fence_for_epoch`、`can_switch_to_target`、`weights_version_confirmed` | 前五者改用 `fence_tick` 与 `local_nh`；后四者删除 |
| `crates/kvs3-engine/src/config.rs` | `recompute_for_epoch_gen` | 改为按 `WeightsId` 生成字段 |
| `python/kvs3/namespace.py` | `Namespace.build` | 去掉路径字段；fenced 初值由引擎填 |
| `crates/kvs3-engine/src/get.rs`、`crates/kvs3-engine/src/lib.rs` | `mark_absent_raw_key`、`mark_absent_key` 的调用点 | 作业命名空间与当前不同则不标记、不上报 |
| `python/kvs3/vllm_tier.py`、`python/kvs3/weights.py` | `drain_jobs`、`WeightsVerifier` | `fence_drain`；轮询 `fp_request`；目录签名；非阻塞复算；确认文件 |
| `python/kvs3/config.py` | `TierConfig.parse` | `weights_epoch=fenced` 与 `fp_verify=off` 同时出现则报错 |
| `python/kvs3/tools/weights_version.py`（新增） | `begin`、`commit`、`show` | 部署工具 |
| `crates/kvs3-kvcat/src/api.rs`、`crates/kvs3-kvcat/src/state.rs`、`crates/kvs3-kvcat/src/admin.rs` | `none_hash_reset`、实例表、`heartbeat` | 新增；`nh_mismatch` |
| `tests/engine/fake_kvcat.py`、`tests/engine/test_engine.py` | fenced 用例 | 改写 |

**配置、指标、日志**

- 配置：无新键。`fenced_unversioned_unsafe` 开启时缺失的版本文件视为 `Ready{version:""}`。`weights_epoch=fenced` 时 `fp_verify=off` 在解析期报错（没有复算结果就永远打不开），`on` 按 `strict` 处理。
- 指标：`weights_state` 增加 5（等待外部动作）与 6（切换中）。`decide` 结果的映射：`Keep`、`Reopen` 为 0，`Verifying` 为 1，`FpMismatch`、`VersionNotUpdated` 为 2，其余 `Block` 为 5，`Switch` 为 6；5 持续 10 分钟说明流程卡住，须告警（EN-23）。`fenced` 仪表保持 HEAD 的含义，即任一原因位非零（`crates/kvs3-engine/src/lib.rs:1555-1562`），现有告警不受影响。
- 日志：`event=fence_changed`，字段 `decision`、`why`、`epoch`、`version`、`fp`、`drain_no`。

**兼容、开关与回滚**

- fenced 部署的 `ns_id` 改变一次，旧缓存作废；`static` 模式（全部模板）不受影响。
- 升级期间新旧引擎的命名空间不同，互不命中，但不会互相污染。回滚同理。
- HEAD 的版本文件写法（epoch 编号、`fenced:N` 等）仍可解析，只作为普通版本文本。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CS05-1 | unit | 对 `decide` 穷举全部输入组合；另用 proptest 重放第 3 条的随机流程（含实例重启），每种 10 万次 | 与情形表一致；全部正确流程中违例为 0；把第 ③ 步的次序颠倒（服务中先重置）必须出现违例 |
| CS05-2 | contract | fenced，`reset_cache` 100 次，权重不变 | 每次 ≤2 s 恢复，`ns_id` 不变（HEAD 第 1 次后永久关闭，红） |
| CS05-3 | contract | bump 后替换磁盘权重并 drain，不改版本文件；随后按两阶段流程补写 | 保持关闭，补写后恢复（HEAD 无版本文件时放行，红） |
| CS05-4 | e2e | 两实例滚动换权重，期间随机插入清缓存、旧权重重启、kvcat 重启 | 跨指纹命中为 0 |
| CS05-5 | engine | 复算期间再次 drain；复算期间写入 `loading`；切换期间再次 bump；替换命名空间与清位之间插入 drain；有 32 行在途读时 bump | 旧结果丢弃；始终不打开；提交前放弃并改向新目标；`FENCED` 保留（HEAD 被抹掉，红）；在途读仍取旧命名空间，absent 上报为 0（HEAD 上报假的 404，红） |
| CS05-6 | contract | 1 个错配实例先注册，其余 9 个得到 409；调用重置 | 9 个实例 ≤60 s 恢复（HEAD 无法恢复，红）；错配者 ≤2 s 停止读写并置 `NONE_HASH` 位 |
| CS05-7 | engine | epoch 切换后检查注册请求 | 含 `none_hash_fp`（HEAD 不含，红） |
| CS05-8 | contract | 重置后立即 `kill -9` kvcat 并重启 | 新值仍在 |
| CS05-9 | contract | 两个空闲实例，`begin --expect 2`；再令其中一个停止轮询；`begin` 之后重启一个再 `commit`；`commit --reset-url` 指向首次应答 `success=false` 的桩 | ≤1 s 返回；超时以非零码退出且不产生 `ready`；拒绝并列出该实例；重试到 `success=true` 之后才写 `ready` |
| CS05-10 | contract | 提交 `in_memory` 版本后重启该实例；随后再做一次两阶段更新 | 重启后读写字节为 0（HEAD 直接采用当前 epoch，红）；更新后恢复 |

**验收标准**

工作项验收原文；同 epoch 的 drain 恢复 p99 ≤2 s（文件未变）；CS05-4 连续 100 轮跨权重命中为 0。

**任务拆分**

1. 第 1 天：`fence.rs` 与穷举用例。
2. 第 2 天：引擎接入、切换提交前复核、fenced 用例改写。
3. 第 3 天：`WeightsVerifier` 非阻塞复算、签名缓存与确认文件，`weights_version` 工具，CS05-2、3、5、9、10。
4. 第 4 天：NONE_HASH 三处改动与 kvcat 接口，CS05-6、7、8。
5. 半天：滚动换权重 e2e 与文档。

**风险**

- 模型表最后三种误用无法由本层识别。应对：部署文档只给出 `weights_version begin`、`commit --reset-url` 两条命令；`lint` 发现纯文本版本文件时告警。
- 大半工作量在 Rust 侧而记在 Python 名下，需要 Rust 负责人评审 `fence_tick` 的锁次序。

### EN-26 跨语言配置 schema 单一事实源

**目标与关联问题**

RC-59。键名、类型、默认值、取值范围只写一次，Python 校验、Rust 结构与文档表都由它生成；两侧对同一份配置的接受与拒绝完全一致。

**现状**

- Python 对未知键报错（`python/kvs3/config.py:66-72`），Rust 的 `EngineConfig` 忽略未知字段（`crates/kvs3-engine/src/config.rs:303-327`）。`to_json` 因此多发了 `type`、`module_path`、`locality`、`enable_kv_events`、`backpressure`、`read_policy` 六个引擎不认识的键（`python/kvs3/config.py:307-312`、`python/kvs3/config.py:347-362`），反过来写错的键也不会被发现。
- 默认值在两种语言里各写一份，且已不一致：`prefix_closed` 在 Python 为真（`python/kvs3/config.py:221`），在 Rust 为假（`crates/kvs3-engine/src/config.rs:169`）。Rust 还把若干键的 0 静默替换成默认值（`crates/kvs3-engine/src/config.rs:332-361`），Python 对其中多数键拒绝 0。
- 范围校验只在 Python 做，绕过 Python 直接构造引擎（测试、`doctor`）时没有任何检查。
- 上述 `prefix_closed` 两侧都只解析、从不使用；文档表由人工维护。

**设计**

1. 事实源 `schema/config.json`（新增）。每个键一条：

```json
{"version": 1, "keys": [
 {"path":"io.max_inflight_reads","type":"int","default":32,"min":1,"max":256,"consumer":"engine","since":"HEAD","doc":"单实例同时在途的 GET 对象数"},
 {"path":"read_policy.gamma","type":"float","default":0.85,"min":0.8,"consumer":"tier","since":"HEAD","doc":"准入系数"},
 {"path":"namespace.model_fp","type":"str","required":true,"pattern":"^[0-9a-fA-F]{16}$","deny":["0123456789abcdef"],"consumer":"both","since":"HEAD","doc":"权重指纹"},
 {"path":"write_policy.prefix_closed","type":"bool","default":true,"consumer":"none","deprecated":"R5.3","since":"HEAD","doc":"无作用，保留以兼容旧文件"},
 {"path":"io.cpu_list","type":"str","nullable":true,"default":null,"consumer":"engine","since":"HEAD","doc":"Linux CPU 列表"},
 {"path":"io.segment_max_bytes","type":"int","default":268435456,"min":0,"zero_is_default":true,"consumer":"engine","since":"HEAD","doc":"单段上限"},
 {"path":"instance_id","type":"str","default":"","consumer":"engine","since":"HEAD","doc":"实例名；空串由 tier 在启动时补上"}],
 "derived": ["tokens_per_chunk","tp_size","row_bytes","mla_single_copy"],
 "containers": ["features"]}
```

   | 字段 | 含义 |
   |---|---|
   | `type` | int、float、bool、str、enum（配 `values`）、str_list、map（配 `keys` 与 `values`） |
   | `min`、`max`、`exclusive_min` | int 省略 `max` 时取 2^63−1；float 必须有限 |
   | `consumer` | tier、engine、both、none；只有 engine 与 both 会传给 Rust |
   | `zero_is_default` | 0 表示取默认值，由 Python 归一化，引擎只会收到正数 |
   | `derived` | 不来自用户配置，由 tier 在启动时填入 |
   | `containers` | 整体转交给自己的规则（EN-04） |

   跨字段规则（`deadline_floor_ms ≤ deadline_cap_ms`、`low_water_s ≤ high_water_s`、CPU 数 ≥ 线程数、文件权限、危险特性互锁）仍手写在 Python：它是唯一的用户入口，为六条规则设计表达式语言不划算。

2. 生成器 `ci/gen_config.py`（新增，只用标准库），输出三份并提交入库：

| 产物 | 内容 |
|---|---|
| `python/kvs3/_schema_gen.py` | `KEYS` 表与 `validate(raw) -> dict`：未知键、类型、范围、枚举、有限性、默认值填充 |
| `crates/kvs3-engine/src/config_gen.rs` | 各段结构体，`#[serde(deny_unknown_fields, default)]`；`Default`；`fn check(&self) -> Result<(), String>` |
| `docs/config-reference.md` 标记段 | 键、类型、默认值、范围、消费方、引入版本 |

```rust
// config_gen.rs（生成）
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IoCfg { pub threads: u64, pub max_inflight_reads: u64, /* … */ }
impl IoCfg {
    pub fn check(&self) -> Result<(), String> {
        range("io.threads", self.threads, 1, 64)?;
        range("io.max_inflight_reads", self.max_inflight_reads, 1, 256)?;
        Ok(())
    }
}
/// !(v >= lo) 而不是 v < lo：NaN 也会被拒绝。
fn range_f(path: &str, v: f64, lo: f64, hi: f64) -> Result<(), String> {
    if !(v >= lo && v <= hi) { return Err(format!("{path}: out of range [{lo}, {hi}] (got {v})")); }
    Ok(())
}
```

   `ci/gen_config.py --check` 重新生成并比较，不同即判红，纳入聚合检查。生成的 `features` 登记与 `features.REGISTRY`、`ci/features.toml` 由 EN-04 的脚本继续核对，两套登记不合并：前者有生命周期，后者没有。

3. 接入。`TierConfig.parse` 先调 `_schema_gen.validate`，再执行跨字段规则与数据类构造；`to_json` 遍历 `KEYS` 中消费方为 engine 或 both 的项，不再手写字段清单。引擎解析改为 `config_gen` 加 `check()`，删除把 0 换成默认值的分支；这些键中 Python 只对 `io.segment_max_bytes` 接受 0（`python/kvs3/config.py:512`），以 `zero_is_default` 保留原含义。`_native.validate_config(json)` 返回错误文本或 `None`，供差分用例、`lint` 与 `doctor` 使用；它的输入与 `to_json` 同形，只含 engine、both 与 derived 三类键：引擎不认识 `locality`、`trust_client_hints` 等 tier 专用键，把用户文件原样交给它必然报未知字段。

   DP-04 起引擎也读取 `read_policy` 的六个键（`deadline_beta`、`deadline_floor_ms`、`deadline_cap_ms`、`min_load_tokens`、`h2d_bytes_per_s_per_gpu`、`prefill_cost`），它们登记为 both。漏标不会报错，只会让停止规则悄悄退回默认系数，所以 EN26-4 另以改动这六个值、核对引擎取值来检查。

4. kvcat 配置不纳入本 schema（只有一个消费方，`deny_unknown_fields` 已足够）；CP-01 提供的 `kvcat --check-config --strict` 与本项的 `lint` 由 `configure` 一并调用。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `schema/config.json`、`ci/gen_config.py`（新增） | — | 事实源与生成器 |
| `python/kvs3/_schema_gen.py`、`crates/kvs3-engine/src/config_gen.rs`（生成） | — | 见上 |
| `python/kvs3/config.py` | 键集合常量、`_get_*`、`TierConfig.parse`、`to_json` | 删除重复部分，保留数据类与跨字段规则 |
| `crates/kvs3-engine/src/config.rs` | `IoCfg`、`BreakerCfg`、`WritePolicyCfg`、`RdmaConfig`、`EngineConfig::parse` | 字段定义改为引用生成结构；保留方法与传输模式解析 |
| `crates/kvs3-engine/src/lib.rs` | 模块函数 `validate_config` | 新增 |
| `docs/config-reference.md` | 2.1–2.8 节的表 | 由生成器维护 |

**配置、指标、日志**

无新增键。`prefix_closed=false` 时记一条 `config_note`，说明该键无作用。

**兼容、开关与回滚**

- 用户文件的可接受集合只增不减：HEAD 能接受的配置必须仍能接受。例外只有先行工作项有意拒绝的几类：NaN/Infinity 与四种危险组合（EN-04）、占位指纹（CS-01）、非 0 的 `prefetch_window`（DP-17）。用例以 HEAD 的五个模板和 `tests/` 中的全部配置为样本，把占位指纹换成合法值后逐一加载；属于例外的样本断言其报错文本。
- 引擎由“忽略未知字段”变为“拒绝”，只影响绕过 Python 直接构造引擎的代码；wheel 内两侧同版本，正常部署不受影响。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN26-1 | unit | 由 schema 自动派生差分用例：engine、both 类的每键取错误类型、低于下限、高于上限、边界值、null、枚举外值；浮点另加 NaN、±Infinity；每段加一个未知键，合计 ≥200 条。derived 键填固定值；tier 专用键只测 Python 一侧 | Python 与 `validate_config` 的接受或拒绝逐条一致（HEAD 在未知键、NaN、0 上不一致，红） |
| EN26-2 | unit | 改动 schema 中一个默认值而不重新生成 | `--check` 退出码 1 |
| EN26-3 | contract | HEAD 模板与历史配置 | 除上列例外外全部可加载；解析结果与 HEAD 逐字段相同（默认值有意改变的键除外，清单写在用例中） |
| EN26-4 | engine | `to_json` 的输出；把 `read_policy` 的六个 both 键改为非默认值 | 键集合恰为 engine、both、derived 的并集加 `features`；引擎侧读到的是改后的值 |
| EN26-5 | unit | 文档标记段 | 与生成结果一致 |

**验收标准**

工作项验收原文；tier 配置不再有第二处手写的默认值：`crates/kvs3-engine/src/config.rs` 中检索 `serde(default = ` 为 0、`python/kvs3/config.py` 中检索 `_get_int(` 为 0，作为机检条件。协议与 kvcat 配置中的 `serde(default = ` 不在此列。

**任务拆分**

1. 第 1 天：schema 录入全部键、Python 生成与接入。
2. 第 2 天：Rust 生成与接入、`validate_config`。
3. 第 3 天：差分用例、文档生成、历史配置回归。

**风险**

一次替换两侧解析，漏录一个键会使合法配置被拒绝。应对：EN26-3 覆盖全部历史样本；合入前用 HEAD 的键集合常量与 schema 做一次性比对，结果附在 PR 中。

### EN-27 vLLM main 适配

**目标与关联问题**

RC-88。同一个 wheel 在 0.35.0 与固定的 main 快照上通过同一套契约用例；上游发布下一个版本时，升级是改支持矩阵，而不是改代码。

**现状**

- `compat.py` 以字段探测兼容 main（`python/kvs3/compat.py:16-18`、`python/kvs3/compat.py:27-33`、`python/kvs3/compat.py:51-66`），从未在 main 上运行过。
- `locality` 只接受字符串（`python/kvs3/config.py:413-415`）；main 的工厂传入枚举（`vllm-main:vllm/v1/kv_offload/tiering/factory.py:75-77`），构造即失败。
- 前缀与位置取自 `ReqContext._offload_key_positions`（`python/kvs3/compat.py:74`）；main 的 `ReqContext` 是每次调用新建的冻结对象，没有该字段（`vllm-main:vllm/v1/kv_offload/base.py:110-128`），于是前缀恒为空、永不命中，且没有任何提示。

**设计**

1. 差异与处理。对照源码共有七处（与主文档 §3.9 一致）：

| 编号 | main 的行为 | 处理 |
|---|---|---|
| M1 | `locality` 为 `Locality` 枚举 | 解析前取 `.value` |
| M2 | 位置由 `on_request_keys(keys, positions, ctx)` 推送（`vllm-main:vllm/v1/kv_offload/base.py:563-586`），作业自带 `positions` | 两种数据源喂同一个 `PrefixChain` |
| M3 | 背压样本为 `finished_at − submit_time`（`vllm-main:vllm/v1/kv_offload/tiering/manager.py:978-981`） | DP-01 已给出同域的绝对时刻，直接透传 |
| M4 | **发现阶段的 `lookup` 早于键上报**：扫描在前，`_report_request_keys` 在提交阶段（`vllm-main:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:1280`、`vllm-main:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:1342`）；随后 `commit_hits` 对每个键再问一次（`vllm-main:vllm/v1/kv_offload/tiering/manager.py:1152-1163`） | 见第 3 条 |
| M5 | 加载作业的主层槽位由 `materialize()` 分配，只许调用一次；失败须报告成功（`vllm-main:vllm/v1/kv_offload/tiering/base.py:446-475`） | 沿用 `compat.materialize`；失败时以 0 字节成功完成，不进入引擎 |
| M6 | tier 返回 `HIT_PENDING` 等同 `MISS`，只识别 HIT 与 RETRY（`vllm-main:vllm/v1/kv_offload/tiering/manager.py:1072-1097`） | 本层从不返回 `HIT_PENDING` |
| M7 | 事件列表与 `enable_kv_events`、`locality` 由基类持有（`vllm-main:vllm/v1/kv_offload/tiering/base.py:343-383`、`vllm-main:vllm/v1/kv_offload/tiering/base.py:506-522`） | 参数交给基类，用 `_add_stored_event` |

2. 适配器在导入时按能力选定一次，热路径不再有 `hasattr`：

```python
class V035:                                      # 0.35.0
    PUSHES_KEYS = False
    @staticmethod
    def sync_chain(st, ctx): return st.chain.sync(ctx._offload_key_positions)
    @staticmethod
    def job_position(job, ctx, key): return ctx.get_offload_key_position(key)

class VMain:
    PUSHES_KEYS = True
    @staticmethod
    def sync_chain(st, ctx): return st.chain.single_group     # 由 on_request_keys 更新
    @staticmethod
    def job_position(job, ctx, key): return job.positions.get(key)

API = VMain if hasattr(SecondaryTierManager, "on_request_keys") else V035
if API is V035 and "_offload_key_positions" not in ReqContext.__slots__:
    API = None                                   # 两种来源都没有：启动即报错并保持 MISS-only
```

   `on_request_keys` 把新键追加进 `PrefixChain`；同一位置再次出现不同的键表示请求的 token 已改变，从该位置截断后重建。序列只在调用期间有效，键是不可变 `bytes`，保存引用即可。请求状态一律以 `req_id` 索引，不使用 `id(ctx)`（`python/kvs3/request_state.py:80` 在 main 上每次都会失效）。

3. M4 的处理。发现阶段本层只知道当前这一个键，不知道下标、后续键与总行数，无法计算收益：

```python
_ONE_KEY = struct.pack("<2I", 0, 36)            # 单键的 offsets

def _discover(self, key, ctx, st):
    """键尚未上报时的 lookup：先做最好情形检查，再逐键回答是否可读。"""
    if st.disc_step != self._step:
        st.disc_step, st.disc_ok = self._step, False
        run, q, bw, _flags = self._eng.admission_probe(bytes(key), _ONE_KEY, 0)
        if run > 0 and bw > 0.0:                 # 不可读时带宽为 0，不能进入除法
            total = (ctx.num_prompt_tokens or 0) // self._tpc
            rows = self._read.best_rows(total, bw)
            st.disc_ok = self._read.decide(
                rows, total - rows, q + self._unsub_total, bw, self._clock()).ok
        return LookupResult.HIT if st.disc_ok else LookupResult.MISS
    if not st.disc_ok:
        return LookupResult.MISS                 # 即使其余提示都在冷层也不划算
    return LookupResult.HIT if (self._eng.lookup_probe(key) & 5) == 1 else LookupResult.MISS   # 存在且不在冷却中
```

   - 探测必须带当前键：`start ≥ n` 时引擎只返回标志，排队量与带宽都是 0（`design/data-plane.md` DP-08），用空列表去问会让带宽恒为 0、每个请求都被否决。
   - 最好情形不等于“整条从第 0 行读起”。GPU 可能已有前缀，而重算的单位成本随起点升高，带宽紧张时只读后半段划算、读整条反而不划算。`best_rows` 取收益最大的后缀 `L* = clamp(T − (k÷γ − a) ÷ 2b, min_load_tokens, T)`，`k` 为每 token 的传输与拷贝秒数（含偏差），`b=0` 时按 `k ≤ γa` 取 T 或下限；固定预算模式取下限。随机核对 10.5 万个可准入的后缀，按 `L*` 判定误拒 0 个；按整条判定，在 32K、128K 提示且带宽 ≤5.75 GB/s 时会误拒（推导，70B 参数）。

   随后 vLLM 在同一步内上报全部键并逐键提交，此时 `index_of` 可用，走与 0.35.0 相同的读计划：准入则全部 HIT；否决则首个冷层键返回 MISS，vLLM 自行二分出最大的可提交前缀（`vllm-main:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:1388-1461`）。二分每次都在首个冷层键处停止，2,048 行时最多多出 11 次提交尝试（推导）；否决结论缓存 250 ms，之后的步在发现阶段即返回 MISS。

   否决的另一种做法是首步全部返回 RETRY 以收集键，下一步再决定。它省掉二分，但每个冷命中多等一个调度步，8K 请求约多 5%（25 ms ÷ 0.445 s，推导），不采用。

   限制：请求首次到达且前缀全部为 tentative 时，本层还不知道键链，不等待，直接重算；同一请求加载过一段之后，等待逻辑与 0.35.0 相同。向上游提议“在发现扫描之前上报键”，若被采纳，`_discover` 不再被走到，两个限制同时消失。

4. 测试车道。`tests/vllm_contract/` 的用例以夹具 `vllm_api` 参数化；main 的提交号固定在 `tests/vllm_contract/main.lock`（提交号与 wheel 摘要），每周一次由独立 PR 前移，符号快照差异（EN-19）随 PR 展示。对外只宣称支持 0.35.0；连续 14 晚全绿后，才把该提交写入支持矩阵。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `python/kvs3/compat.py` | `V035`、`VMain`、`API`（新增）；`prefix_keys`、`stored_event`、`base_init_kwargs` | 能力选择；后三者删除或并入（`finished_at_to_monotonic` 已由 DP-01 删除） |
| `python/kvs3/vllm_tier.py` | `__init__`、`on_request_keys`（新增）、`_discover`（新增）、`submit_store`、`take_events` | 见上 |
| `python/kvs3/request_state.py` | `PrefixChain.extend`、`truncate_at` | 推送式更新 |
| `python/kvs3/policies.py` | `ReadPolicy.best_rows`（新增） | 发现阶段的最好情形 |
| `tests/vllm_contract/` | 夹具、`main.lock`、三类差异用例 | 新增 |
| `docs/vllm-adaptation.md`（新增） | — | 差异表与支持矩阵 |

**配置、指标、日志**

无新配置。启动日志 `event=vllm_api`，字段 `api`（`0.35.0` 或 `main`）、`vllm_version`。

**兼容、开关与回滚**

0.35.0 的行为不变，由同一套用例保证。出现只影响 main 的问题时，在支持矩阵中撤下即可，不需要回退代码。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN27-1 | contract | 两个版本各跑 GN-01 全集 | 全部通过（main 在 HEAD 上构造即失败，红） |
| EN27-2 | contract | 以枚举与字符串两种 `locality` 构造 | 成功且事件中的值正确 |
| EN27-3 | contract | main：512 行冷命中 | 一步内完成发现、上报、提交；加载 512 行；位置与父键与 0.35.0 产生的请求头一致 |
| EN27-4 | contract | main：发现通过而准入否决 | 返回最大可读前缀；`submit_load` 次数 0；250 ms 内不再触发二分 |
| EN27-5 | contract | main：注入 1 s 的引擎延迟后读取背压 EMA | 样本等于 `finished_at − submit_time`，误差 ≤5 ms |
| EN27-6 | contract | main：`materialize()` 返回 False | 作业成功、0 字节，引擎未收到提交 |
| EN27-7 | contract | main：同一位置上报不同的键 | 键链截断并重建，旧键返回 MISS |
| EN27-8 | unit | 两种来源都不可用的假 `ReqContext` | 启动报错并保持 MISS-only（HEAD 静默不命中，红） |
| EN27-9 | unit | main 的发现阶段：GPU 已有 16K 前缀的 32K 提示、带宽 5.75 GB/s；冷层首键处于冷却中 | 前者返回 HIT，后者返回 MISS |

**验收标准**

工作项验收原文；KPI-61 只对 0.35.0 承诺，KPI-09 在 main 上只记录不判定（发现阶段每键多一次 FFI）。

**任务拆分**

1. 第 1 天：能力适配器、构造参数、事件、`materialize`，EN27-2、5、6、8。
2. 第 2 天：`on_request_keys`、`_discover`，EN27-3、4、7。
3. 半天：车道、锁文件、文档。

**风险**

上游接口仍在变化，14 晚的窗口可能反复清零。应对：锁定提交，前移与适配分开；前移 PR 变红不影响主干与发布。

