# 不同模型的适应性配置指南（Model Adaptation）

> 目标：同一套 kvs3 代码同时服务不同参数量/架构/并行配置的模型时，给出可复现的配置派生、标定和验收流程。
> 配套文档：docs/install-deploy.md（安装部署）、docs/config-reference.md（字段完整表与标定 schema）、deploy/README.md（模板映射）。
> 核心原则：模型身份（fingerprint/namespace/bucket）、对象布局（row_bytes/tokens_per_chunk）和成本模型（prefill_cost/带宽/截止期）必须按模型与硬件实测派生，不要复制其他模型的数值。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->

## 0. 快速路径：使用 python -m kvs3.tools.configure（推荐）

配套工具：python/kvs3/tools/configure.py（子命令 plan / generate / check；仅用标准库，离线、无网络 I/O，复用 TierConfig / lint_config / check_fleet / compute_fingerprint）。

准备材料：
1. 模型目录（含 config.json 与 safetensors/index 权重证据；或显式 --model-fp）。
2. 站点模板：cp deploy/vllm/<closest>.json site.json 并先改成你的 bucket/endpoints/catalog_url/credentials_file（或直接拿现有生产/测试配置作 base）。
3. 可选但强烈建议：T0.7 标定 JSON（见 docs/config-reference.md 第 8 节，schema_version=1，包含 t0_7.samples、h2d_bytes_per_s、write_rate_bytes_s、t_fixed_s）。
4. 部署机凭据文件（0600，属主=vLLM 运行用户）；如果生成机没有该文件，工具会做结构校验并给出 CREDENTIALS_UNVERIFIED 警告，最终仍须在目标机运行 python -m kvs3.tools.lint。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->

### 0.1 先看计划（只读，不写文件）：
~~~bash
export PYTHONPATH=/opt/kvs3/site
PY=/opt/deepseek/venv/bin/python
$PY -m kvs3.tools.configure plan \
  --model-dir /path/to/model --revision local --quant bf16 --attn-backend FLASH_ATTN \
  --base site.json --calibration calibration.json --json > plan-report.json
~~~
plan 会输出：模型架构、b_tok（GQA/MLA 公式推导）、建议 block_size/row_bytes、T0.7 拟合 (a,b,R2,样本数)、各上下文 L 的 chunks/bytes/T_rec/ETA/B*_faster/B*_admit/ttft_viable/budget_viable、推荐 read_policy.mode、min_load/min_store 取整、deadline floor/cap、h2d/static_write/max_inflight_puts 推导以及 warnings/blockers。

没有标定数据时 plan 也可以运行（fit=missing，blockers 含 PREFILL_COST_MISSING），用于先确认模型几何和准备标定；generate 默认拒绝无标定生产配置。

### 0.2 生成并校验配置：
~~~bash
$PY -m kvs3.tools.configure generate \
  --base site.json --model-dir /path/to/model --revision local --quant bf16 \
  --calibration calibration.json --out vllm-config.json --report generate-report.json
# 如需覆盖模板拓扑：
#   --bucket kv-model --endpoint http://<rustfs>:9000 --catalog-url http://<kvcat>:7070 \
#   --credentials-file /etc/kvs3/creds.json --fleet-size N --link-bytes-per-s C --cpu-list 32-41
# 如需强制 draft（缺标定/无 GPU 时安全失败，exit code 3）：
#   --allow-draft  => prefill_cost=0,0 + mode=ttft（冷读准入失败关闭），报告 status=draft
~~~
生成行为：
- 以 --base 为深拷贝基础，应用 CLI 拓扑覆盖，再覆盖模型派生字段（extra_config.block_size、namespace.model_fp、read_policy.prefill_cost/h2d/deadlines/mode/min_load、write_policy.min_store/static_rate/max_pending、io.max_inflight_puts 等）；不写入运行期注入键（row_bytes/tokens_per_chunk/tp_size/instance_id/mla_single_copy）。
- 绝不继承模板的 prefill_cost；无 calibration 且无 --prefill-cost 时默认 exit 1 不写配置（报告含 PREFILL_COST_MISSING 与标定指引）；--allow-draft 才写 draft 且 exit 3。
- 检测到模板/配置里 benchmark 覆盖值（floor>=30000 且 budget>=60，或 breaker.p99_s>=120）会告警 BENCHMARK_VALUES_RESET 并重置为派生/生产值。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
- 生成前做完整校验（TierConfig/lint_config/额外 https、占位 model_fp、runtime 键检查）；有错误不写文件；凭据文件不在本机时结构校验 + CREDENTIALS_UNVERIFIED 警告（目标机仍须 lint）。输出确定性 JSON（2 空格缩进、无时间戳/元数据）；--out 已存在需 --force；--out - 输出配置到 stdout、报告到 stderr；--report FILE 写入 JSON 风险报告；--report - 与 --out - 不能同时使用。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
- 退出码：0 成功；1 生成/校验错误或未满足生产就绪（含 blockers）；2 输入/IO/用法错误；3 draft 已写但未就绪。

### 0.3 校验已有配置：
~~~bash
$PY -m kvs3.tools.configure check --config vllm-config.json \
  --model-dir /path/to/model --revision local --quant bf16 \
  --calibration calibration.json --runtime-log /opt/kvs3/logs/vllm.log \
  --fleet vllm-config-b.json --json > check-report.json
~~~
check 会：重算 fingerprint 与 config 比对；校验 block_size/row_bytes（含 runtime log 的 row=... 交叉核对）；运行 lint/结构校验（凭据缺失给警告；https/占位 fp/runtime 键报错）；用 calibration 检查 prefill_cost 是否匹配；按现有配置算 B* 并提示 B_STAR_INFEASIBLE；检测 benchmark 值；可选 --fleet 调 check_fleet。退出码：0 通过（可有 warning）、1 校验错误、2 输入/IO/用法错误。最终上线前仍应在目标部署机运行 python -m kvs3.tools.lint --config ... --fleet ...（完整凭据 0600/属主检查）。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->

### 0.4 运行时核对与常见参数
- --runtime-log 可解析 vLLM / KVS 日志：Registering full CPU offload region rank=0 (row=..., slot=... bytes)、RustFSKVTier layout tokens_per_chunk=N tokens_per_hash=N blocks_per_chunk=M ...、tokens_per_chunk=N 或 tokens_per_hash=N + blocks_per_chunk=M、tp_size=N、mla_single_copy=true|false，以及混合/SSM 模型的 kv lcm block sizes=N（写入 gpu_block_size）。runtime row 在 tokens_per_chunk 已知时作为权威值（与公式不符时告警并采用 runtime）；若已知 row 但没有 tokens_per_chunk，可用 --tokens-per-chunk 显式指定。
- --kv-cache-dtype auto|fp8|int8 影响 b_tok（fp8/int8=1 字节）；量化权重不自动改变 KV 字节。
- 架构支持：普通 GQA/MLA、嵌套 text_config（如 Qwen3.5），以及 layer_types 含 linear_attention + full_attention 的 hybrid 模型（Qwen3.5 MoE 等）。hybrid 模型的 b_tok 只统计 full_attention 层的 KV（linear/recurrent 层状态不是 per-token KV），会告警 HYBRID_LINEAR_ATTENTION_STATE；vLLM 的 GPU block size 由 mamba page 大小运行时决定，因此必须用 --runtime-log（kv lcm block sizes=N）或 --tokens-per-chunk 保证 chunk 是 GPU block size 的整数倍，最好再用 runtime row 交叉核对（RustFSKVTier layout 行 + Registering row 行）。
- block_size 选择：非 hybrid 模型在 <=1024 的 2 的幂中、hybrid 模型在 <=4096 的 GPU block size 整数倍中优先使 row_bytes 落在 16–20MiB；找不到（例如 Qwen1.5B 28,672B/token 或 Qwen3.5-35B-A3B 1088*20480=21.25MiB）会告警 ROW_TARGET_UNREACHABLE 并选最接近值。 <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
- 混合模型的多 KV group：vLLM 为每个 KV group（full attention 与各 linear/mamba group）分别生成 OffloadKey；KVS tier 按同 group 独立维护父链，sliding-window/recurrent group 不要求前一块存在（自包含状态）。混合模型 e2e 的 prompt 长度应略大于 1 个 chunk（例如 tpc+少量 token），使 chunk0 同时覆盖 full-attention KV 与最后一个 recurrent state checkpoint。
- read_policy.mode 推荐：目标上下文 ETA<=gamma*T_rec → ttft；否则 ETA<=ttft_budget_s → throughput（会告警 THROUGHPUT_MAY_INCREASE_TTFT，收益在 GPU-s）；都不满足 → 告警 NO_VIABLE_READ_AT_TARGET 并给出安全模式。
- deadline_floor_ms = ceil(1000*1.2*(t_fixed + S(min_load)/B_share + S(min_load)/(tp_eff*h2d)))（clamp<=50000）；deadline_cap_ms = max(floor, ceil(1000*beta*T_rec(max_context)))（clamp<=50000）；B* / token 上限与 plan 表用于决定 B_share 是否足够。
- 状态语义：ok（calibration fit + 标定 h2d/write/t_fixed + 模板拓扑完整，无 assumed 警告）；assumed（使用 CLI 提供的 prefill-cost/H2D/写速率、低样本、缺标定控件、默认拓扑、runtime 未核对等）；draft（--allow-draft 且缺标定，fail-closed）；invalid（校验错误）。assumed 不等于不可用，但上线前必须完成 T0.7/目标机 lint/e2e 验证。

> 下面第 1–5 节保留手工兜底流程与原理说明；正常情况下用 configure 工具完成第 2–5 步的推导和校验，人工只需准备模板/标定数据并做目标机 lint/e2e。


## 1. 先明确：哪些是自动注入，哪些必须人工配置

| 项 | 来源 | 是否手写进 vllm-config.json |
|---|---|---|
| row_bytes（每个 KV chunk 的字节数，即 S3 对象大小） | vLLM 运行时注入：RustFSKVTier.__init__ 取 offloading_spec.block_size_bytes | 否（TierConfig JSON 不接受该键；运行时由 vLLM 提供） |
| tokens_per_chunk | 运行时解析：offloading_spec.tokens_per_chunk，或 cache.tokens_per_hash * blocks_per_chunk | 否（运行时注入；用于日志/对象布局核对） |
| tp_size、mla_single_copy、instance_id | vLLM offloading_spec 运行时注入 | 否 |
| namespace.model_fp | python -m kvs3.tools.fingerprint | 是，必须为 16-hex 且同模型所有实例一致 |
| namespace.hash_algo | 固定 sha256_cbor，必须与 vLLM prefix caching hash 一致 | 是 |
| bucket / kvcat 配置 / kvcat_meta_bucket | 每模型（或每模型组）独立部署/初始化 | 是，需与 kvcat 的 s3_bucket 对齐 |
| cpu_bytes_to_use、block_size、offload_prompt_only、canonical_layout、sync_load_budget_bytes | vLLM 主层/模型策略 | 是（在 kv_connector_extra_config） |
| prefill_cost.a_s_per_tok / b_s_per_tok2 | 按目标模型 + GPU/TP/量化的 T0.7 纯 prefill 实测拟合 | 是，必须实测或使用已标定值 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 --> |
| h2d_bytes_per_s_per_gpu | 按目标 GPU 实测 DMA 带宽（保守取值） | 是 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 --> |
| link_bytes_per_s / fleet_size | 生产网络容量 + 预期活跃实例数 | 是 |
| read_policy.mode/gamma/min_load_tokens/deadline_*/ttft_budget_s | 目标 SLO 与模型成本模型 | 是，按模型/负载设定 |
| write_policy.admission/min_store_prompt_tokens/static_rate_bytes_s/max_pending_bytes | 工作负载复用特征 + 单实例写吞吐 S_i + 存储预算 | 是 |
| breaker / backpressure / io.threads/cpu_list/connections/max_inflight_* | 主机/网络/并发标定 | 是（按机型模板并压测复核） |

运行时核对（启动日志或 vLLM metrics）：
- vLLM 日志中会打印：Registering full CPU offload region rank=0 (row=..., slot=... bytes)；
- 以及 Created TieringOffloadingManager with primary tier (... chunks) and 1 secondary tier(s)。
- 用 row_bytes / tokens_per_chunk 可反推 b_tok；例如 1.5B 实测 row=1,835,008，tokens_per_chunk=64 => b_tok=28,672 B/token。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
- 也可以从模型 config.json 估算稠密 GQA bf16 的 b_tok = 2(K/V) * layers * kv_heads * head_dim * dtype_bytes；MLA/混合架构以 vLLM 实测 row_bytes 为准。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->

## 2. 模型派生配置表（当前模板/实测对照） <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->

| 模型 | KV bytes/token (bf16) | 模板/配置 block_size | 预期 row_bytes | 模板文件 | bucket 示例 |
|---|---:|---:|---:|---|---|
| DeepSeek-R1-Distill-Qwen-1.5B（实测） | 28,672 B | 64 | 1,835,008 B (1.75 MiB) | 无专用模板（实测配置见 docs/install-deploy.md） | kv-kvs3-bench4 / kv-kvs3-2host-final <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 --> |
| Llama-3.1-8B | 131,072 B | 128 | 16,777,216 B (16 MiB) | deploy/vllm/llama31-8b.json | kv-llama31-8b |
| Qwen3-32B | 262,144 B | 64 | 16,777,216 B (16 MiB) | deploy/vllm/qwen3-32b.json | kv-qwen3-32b |
| Llama-3.1-70B | 327,680 B | 64 | 20,971,520 B (20 MiB) | deploy/vllm/llama31-70b.json | kv-llama31-70b |
| DeepSeek-V3 MLA | 70,272 B（61×576×2，或 vLLM 实测） | 256 | 17,989,632 B (~17.2 MiB) | deploy/vllm/dsv3.json | kv-dsv3 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 --> |

> 注意：block_size 与实际 chunk 行大小最终以 vLLM 运行时 row_bytes/tokens_per_chunk 为准；更换 vLLM 版本、量化（bf16/fp8/int8）、KV cache dtype、
> TP/PP/MLA 布局都可能改变 b_tok 和对象大小。模型权重/量化/rope/attention backend 变化必须重新计算 model_fp 与 namespace，不能复用旧 namespace。

## 3. 新模型接入的推荐流程（7 步）

### 步骤 1：确定部署规格与隔离边界
- 记录：模型目录与 revision、量化方式、dtype（如 bf16/fp8 KV）、TP/PP/DP、attention backend、GPU 型号/数量、是否为 MLA/sliding-window/混合架构。
- 每个模型（或每个不兼容的 TP/量化布局）使用独立的 bucket/namespace；当前 kvcat 配置只有一个 s3_bucket，因此：
  - 推荐：每模型独立 bucket + 独立 kvcat 部署（可同机不同端口/服务，或按容量单独节点）；
  - 若多个模型共享同一个 kvcat 与 bucket，必须确保所有实例使用相同 bucket，并依赖 namespace.model_fp/tenant_partition 隔离；生命周期/容量/GC 会共享，需谨慎。
- 不要在未启用 canonical_layout 的情况下让不同 TP 大小的实例共享同一 namespace（vLLM 也会告警）。跨 TP 共享需 canonical_layout=true，并验证 KV cache layer 布局一致且无 PP/DCP/PCP。

### 步骤 2：生成指纹并建立配置骨架
~~~bash
export PYTHONPATH=/opt/kvs3/site
PY=/opt/deepseek/venv/bin/python
$PY -m kvs3.tools.fingerprint --model /path/to/model --revision local \
   --quant bf16 --attn-backend FLASH_ATTN
# 输出 16-hex 填入 namespace.model_fp
cp deploy/vllm/<closest-template>.json /etc/kvs3/vllm-<model>.json
# 替换 endpoints / bucket / catalog_url / credentials_file / model_fp / cpu_list / fleet_size / io 参数
$PY -m kvs3.tools.lint --config /etc/kvs3/vllm-<model>.json
~~~
- 同时创建 bucket（deploy/rustfs/bucket-init.sh）与 kvcat 配置（s3_bucket、kvcat_meta_bucket、volumes、access_key/secret_key 或 env）。
- 生成请求相关设置：vLLM 启动增加 --enable-prefix-caching --prefix-caching-hash-algo sha256_cbor --kv-transfer-config "$CFG"；实际 --block-size/--max-model-len/--gpu-memory-utilization 按模型与卡型设定。

### 步骤 3：核对实际 row_bytes / tokens_per_chunk / MLA / TP
- 启动一次 vLLM（可先 access_mode=readwrite 或只跑单测），检查日志：
  - Registering full CPU offload region rank=0 (row=..., slot=... bytes)
  - tokens_per_chunk（来自 vLLM 版本/配置；当前代码从 cache.tokens_per_hash*blocks_per_chunk 解析）
- 计算 b_tok = row_bytes / tokens_per_chunk，与模型公式交叉验证；记录对象大小、每 32K/128K 上下文的 chunk 数：
  chunks(L) ≈ floor(L / tokens_per_chunk)；S(L) = chunks * row_bytes ≈ L * b_tok。
  例如 70B/32K：32K/64=512 chunks × 20 MiB ≈ 10.74 GB。

### 步骤 4：T0.7 标定 prefill_cost（按模型+硬件）
在关闭冷层（或用请求 class=never / read-only 对照）情况下测纯 prefill TTFT：
- L ∈ {2K, 8K, 32K, 64K, 128K}（按模型 max-model-len 裁剪），max_tokens=1，每组 >=20 次，记录中位数/p95；
- 最小二乘拟合 T_rec(L) = a_s_per_tok * L + b_s_per_tok2 * L^2，要求 R² >=0.95（不达标先排查批处理/prefix caching/抖动）；
- 将 a_s_per_tok、b_s_per_tok2 写入 read_policy.prefill_cost；
- 同一模型在不同 GPU/TP/量化下必须重新拟合（a、b 不可跨硬件照搬）。
- 参考：T0.6/T0.7 还要求记录无冷层基线 TTFT、调度步 p50/p99；先做空闲链路基线，再做并发。

### 步骤 5：标定 DMA、写速率与网络容量
- CPU↔GPU DMA：用 vLLM gpu_cpu_benchmark 或 cudaMemcpyAsync 测目标 GPU 的 H2D/D2H 带宽；read_policy.h2d_bytes_per_s_per_gpu 取保守值（如目标 80% 分位下界；目标大块 ≥15 GB/s（范围 15–24 GB/s，模板 25 GB/s，见 proof/claims.toml））<!-- claim: h2d-large-block -->
- 单实例写速率 S_i：只写压测（无读流量），得到稳定 PUT 吞吐；write_policy.static_rate_bytes_s 不超过实测量级，且满足盘 DWPD/容量预算；max_pending_bytes 依据在途对象数与内存预算（如 8 GiB）。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
- 网络容量：io.link_bytes_per_s = 生产链路有效容量 C（注意 100GbE 理论 12.5 GB/s，实际可用约 11.5 GB/s；不要沿用 benchmark SSH 链路的 ~5 MiB/s）；fleet_size = 预期活跃实例数；max_inflight_puts <= floor(28/fleet_size)。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
- 对目标模型/上下文计算 B*（TTFT 优于重算所需有效带宽）：
  T_rec(L) = aL + bL²；S = L * b_tok；
  T_load ≈ t_fixed + S/B_share + S/(G * h2d_per_gpu)（MLA/单卡复制按实际布局）；
  B* = S / (T_rec - t_fixed - S/(G*h2d_per_gpu))。
  若目标生产 B_share < B*，不要期望 TTFT 改善，改用 throughput 模式并计算 GPU·s 节省；或缩短 min_load/扩大网络/FP8 KV。

### 步骤 6：按模型选择读写策略
read_policy:
- mode：
  - ttft（默认）：交互式低延迟；要求 ETA <= gamma * T_rec；适合 B_share 充足（>B*）且链路空闲/中载。
  - throughput：GPU 饱和、批处理、以省 GPU 时间为目标；只要 ETA <= ttft_budget_s 就加载（即使 TTFT 比重算稍慢）。
- min_load_tokens：冷层加载有固定开销与对象数成本；模板默认 2048。短上下文/小模型若 B*/recompute 不占优可提高；只为 e2e 冒烟时才用 16。
- gamma：初始 1.2；若真实观测冷命中 p99 TTFT > 1.1*同长度重算 p99，按运行时自动调节（>=50 样本/5min）降至 0.8 下限；也可人工下调。
- deadline_beta / deadline_floor_ms / deadline_cap_ms：
  deadline = max(floor, min(cap, beta * T_rec))，cap 校验上限 50000ms； <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  floor 至少覆盖最小允许加载量 S(min_load) 在预期最差 B_share 下的传输时间并留余量；
  注意 get_timeout_ms 是单对象超时（100–60000ms），put_timeout_ms 同理；大对象/慢盘需评估是否上调。 <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
- ttft_budget_s：throughput 模式的 ETA 上限；应等于业务可接受 TTFT 预算（测试慢链路曾用 60s，仅用于测试）。 <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
- t_fixed_s：0.05s 为起点，按目标硬件/模型实测校正。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
write_policy:
- admission：second_hit（默认，auto 类请求需二次 frontier 命中才写，防一次性流量污染）；always 适合所有请求都值得缓存或 benchmark/e2e。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
- min_store_prompt_tokens：默认 2048；按复用概率与对象大小调整（大模型 70B 单 chunk 20MiB，过短 prompt 存储浪费）。
- frontier_window_tokens：默认 32768；按共享前缀/多轮会话窗口设置。
- session_decode_blocks：仅会话池（offload_prompt_only=false + 请求 class=session）启用 true。
- prefix_closed：默认 true（父块缺失停止后续写入，防止断链）。
- static_rate_bytes_s：125 MB/s 默认，按单实例写实测/盘预算调整；max_pending_bytes 默认 8 GiB。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
- class：共享系统提示/重复前缀用 shared；会话续写用 session；一次性/敏感不用缓存用 never；预取 warmup 用 prefetch（不写冷层）。

### 步骤 7：静态校验 + 真实 e2e + benchmark 回归 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
~~~bash
$PY -m kvs3.tools.lint --config /etc/kvs3/vllm-<model>.json \
    --fleet /etc/kvs3/vllm-<model>-b.json
tests/env/tier2.sh check
# 验证：A 写 P1 -> 真实 RustFS 对象/字节数 -> B（重启清主层）冷读；
# 校验：输出逐 token 一致，verify_fail=0，promotion success，hits/read_bytes 与对象数一致
# benchmark：至少覆盖 {小,中,长} prompt 长度，记录 TTFT/total/ITL、S3 GET、promotion、DMA load_time、 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
# 写 PUT/store 时间与可见时延、warm 主层命中；观测是否达到目标 B* 与 TTFT 比例。
~~~

验收门槛建议：
- 正常冷读 verify_fail=0/partial=0/输出一致；
- 目标上下文下 TTFT_load <= 0.6 * T_rec（方案 PER-02 类目标，按 SLO/模型可达范围设定）；
- 若 B_share < B*，则不要强求 TTFT 收益：切换到 throughput 模式并记录省 GPU·s；或明确只在长上下文/MLA/FP8 KV 上启用该模型；
- 模型/权重/量化/TP/attention backend 任一变化：重新计算 model_fp，重新标定 a/b/h2d，必要时新 bucket/namespace，禁止复用旧 namespace。

## 4. 按模型类型的配置重点

- **MLA 模型（如 DeepSeek-V3）**：b_tok 小（约 70,272 B/token）且对象大（模板 block_size 256 ≈17.2MiB/chunk）；TTFT 收益门槛 B* 低（32K/64K 约 1.1/0.71 GB/s），是冷层性价比最高区间；确认运行时 mla_single_copy 被 vLLM 正确识别（由 offloading_spec 注入，不要手写进配置 JSON），H2D 项按单卡/全量 KV 复制语义计算。 <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
- **稠密大模型（70B）**：b_tok 327,680；32K 对象总量 10.74GB，B*≈5.2GB/s；短中上下文需高有效带宽和严格准入，128K 长上下文收益显著（B*≈3.0GB/s）；模板 row=20MiB，注意 max_inflight_reads/连接数/内存与 min_store；优先长上下文/共享前缀池。 <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
- **8B/Qwen3-32B 等中小稠密模型**：prefill 快（T_rec 小），B* 约 2–2.4GB/s（32K）；在慢链路下冷读反而更慢，适合高并发 GPU 饱和时 throughput 模式省算力，或长上下文/多轮共享前缀复用；模板 row 16MiB。 <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
- **多 TP 部署**：同一模型 TP8 与 TP4 是不同并行布局，除非 canonical_layout=true 且验证通过，否则使用不同 bucket/namespace；tp_size 由 vLLM 注入，fleet_size 只统计活跃实例（不是 GPU 卡数）；max_inflight_puts <= floor(28/fleet_size)。
- **会话池（多轮）**：使用 deploy/vllm/session-pool.json 思路（offload_prompt_only=false，session_decode_blocks=true），请求使用 kvs3.class=session，按会话复用；普通 prompt-only 场景保持默认。
- **FP8/其他 KV dtype**：b_tok 可能减半，row_bytes 变化；必须重新生成/核对 model_fp、标定 a/b/h2d、调整桶容量与 B*（FP8 会让同样字节承载更多 token，对 TTFT 更有利）。

## 5. 常见误配与检查清单

- [ ] model_fp 是否由当前 model 目录/量化/attn backend 重新生成，且 A/B/fleet 全部一致？（kvs3-lint --fleet）
- [ ] namespace.hash_algo=sha256_cbor 与 vLLM --prefix-caching-hash-algo 一致？
- [ ] bucket 与 kvcat s3_bucket/kvcat_meta_bucket 一致，且 kvcat 是每模型/每桶独立部署？
- [ ] 实际 row_bytes/tokens_per_chunk 是否从 vLLM 日志核对？b_tok 与对象大小是否用于算过 B*/容量？
- [ ] prefill_cost 是否用目标模型+GPU+TP+量化实测拟合（R²>=0.95），而不是复制其他模型？ <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
- [ ] h2d_bytes_per_s_per_gpu、link_bytes_per_s、fleet_size、max_inflight_puts 是否按目标机型和约束设置？
- [ ] 只把 benchmark 测试覆盖值（deadline_floor_ms=30000/ttft_budget_s=60/breaker.p99_s=120）留在测试环境，未带入生产？ <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
- [ ] write_policy.admission/min_store/static_rate/max_pending 是否符合复用特征与盘预算？
- [ ] 不同 TP/量化/权重版本是否使用新 namespace（或 canonical_layout=true 且验证）？
- [ ] 上线前是否跑过 lint + tier2 check + 真实 A→B e2e + 多长度 benchmark，verify_fail=0 且输出一致？ <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
