# 最终方案：基于 RustFS(S3) 的 vLLM 多实例 KV 冷层——转储与连续流水线加载

> 基线：vLLM v0.35.0（经 compat 层兼容 main）、RustFS 1.1.0 GA、NIXL 1.6.0；日期 2026-12-20。
> 路径缩写：`v035/`=`/tmp/claude-501/refsrc/vllm-v0.35.0/`，`main/`=`/tmp/claude-501/refsrc/vllm-main/`，`ext-Pn/`=`/tmp/claude-501/refsrc/ext-Pn/`，`P2src/`=`ext-P2/v0.35.0/`（v0.35.0 核心调度器副本）。
> 标记：〔新代码〕= vLLM/RustFS 中不存在、需自研；【待验证】= 未经源码或官方文档确认，须在 P0/PoC 实测；〔吸收自 Pn〕= 从落选方案嫁接的改进。未加标记的 vLLM/RustFS 事实均已对照本地源码或上游页面核实（附录 D）。

## 评审结果

**评分标准**：正确性 25%、性能 20%、多实例 15%、可靠性 15%、复杂度 15%（分越高越省事）、可运维 10%。三位评委：J1（vLLM 集成与正确性）、J2（存储与性能）、J3（生产架构与交付）。

| 排名 | 方案 | J1 | J2 | J3 | 平均分(/100) | 正确性25% | 性能20% | 多实例15% | 可靠性15% | 复杂度15% | 可运维10% |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 | P1 原生分层卸载框架 + 自研 RustFS 二级层 | 76.5 | 76.3 | 76 | **76.3** | 7.8 | 8.3 | 8.5 | 7.3 | 5.5 | 8.2 |
| 2 | P4 多实例共享缓存系统与控制面 | 72.7 | 75.2 | 77.1 | **75** | 7.4 | 7.5 | 9.2 | 8.2 | 4.3 | 9 |
| 3 | P3 存储与网络 I/O 极致性能优先 | 71.8 | 74 | 78 | **74.6** | 7.5 | 8.2 | 6.6 | 7.6 | 6.8 | 8 |
| 4 | P5 务实落地：生态复用与风险优先 | 71.5 | 70 | 73.4 | **71.6** | 7.4 | 5.9 | 5.9 | 7.1 | 8.7 | 8.7 |
| 5 | P2 自研 KVConnector（完全掌控的分层流式加载） | 70.3 | 71.9 | 67.5 | **69.9** | 7.4 | 8.6 | 7.9 | 7.1 | 2.8 | 7.5 |

- **P1 为什么胜出**：它对 v0.35.0 与 main 的 tier 契约映射最准确（特性探测式 compat 层、按 `req_id` 自持请求状态）。它用本地存在性过滤器同步给出 HIT/MISS，比 `AsyncLookupManager` 的 RETRY 少一个调度步，也省掉 RustFS 每键一次的 EC 元数据 quorum 读。请求级 SRPT、截止期感知读准入和叶优先 GC，正适合"单条链路是瓶颈"的场景。它的 RDMA 调研证据也最扎实。J1、J2 都把它排在第一。
- **P1 的硬伤已全部修正**（附录 A）：查找决策缓存导致的重复晋升活锁；存储不可达时阻止 vLLM 启动；单节点用 none/relaxed 持久性；开硬配额；不存在的 EC 16+4；PUT 作业带 `deferred_release`；遗漏 lockless 桶；基线 `prefix//` 键名；忽略 NVMe 寿命。核实时还发现骨架在 main 上的一个截断缺陷：`commit_hits` 复查时会把已命中的前缀判为 MISS。这一处也已修正。
- **P4（75.0，只差 1.3 分）贡献多实例治理**：claim→PUT→publish、墓碑宽限删除、命名空间描述符注册与 `NONE_HASH` 指纹、权重 epoch 栅栏、后台初始化、`max_pending_bytes`、链路加权 max-min 份额、SLO、网关剥离与注入 `cache_salt`。这些协议都移植进 P1 的轻量目录服务 kvcat，不引入 Valkey/Sentinel。
- **P3（74.6，J3 排第一）贡献存储与网络工程**：2×10 盘 EC:2、2 MiB shard、桶级 file-sync、XXH3 ETag、O_DIRECT 等 RustFS 参数；带数值门槛的 P0 基准；前缀闭合写；处理器共享规划模型；RDMA 只用于 GET。
- **P5 贡献落地纪律**：Day-1 键名冒烟测试、lockless 缓存桶、`startup_probe=warn`、write→read→readwrite 灰度阶梯、四级回滚开关，以及 DELETE 速率和挂死恢复两道门槛。
- **P2 贡献**：DWPD 写预算；舰队级二次命中；对象自描述校验（parent 链、可选 keyed MAC）；指出排队期预取的缺口；并给出规则——自研连接器或逐层加载必须先通过量化门槛。

## 0. 方案摘要

1. **架构**：vLLM 不改动。GPU↔CPU 由原生 `OffloadingConnector` + `TieringOffloadingSpec` 负责。RustFS 冷层实现为 out-of-tree `SecondaryTierManager`，即 `RustFSKVTier`，经 `{"type","module_path"}` 加载。
   - Python 壳只做与键数成正比的簿记。
   - 字节由 EngineCore 进程内的 Rust/tokio 引擎在 RustFS 与 CPU 主层槽位之间直接搬运，引擎线程不持 GIL。
   - 旁路目录服务 kvcat（Rust，单进程）负责全局存在性增量、写 claim、墓碑 GC、需求计数和带宽份额，不在推理关键路径上。
2. **关键决策**：
   - **对象**：1 chunk = 1 对象 = 主层一行，大小 16–20 MiB。键由本层生成，不经 FileMapper 拼接，天然没有 `//`。
   - **命名空间**：FileMapper 运行配置 ∪ 模型指纹 ∪ 布局 ∪ 哈希算法 ∪ 权重 epoch ∪ 格式版本。首个注册者写入描述符，后来者逐字段比对；首个请求到达时再核对 `NONE_HASH` 指纹。任何不一致都让本实例对该命名空间永久 MISS-only。
   - **读**：本地过滤器同步判定 → 截止期感知准入 → 请求级 SRPT，请求内按前缀顺序并发 GET → 截止期到达时报部分成功。任何失败只截断本请求，并把失败键放进全局 absent 集合，不会活锁。
   - **写**：经过类别、二次命中、前缀闭合、去重（claim）、DWPD 令牌桶、背压六级准入。写入量由 NVMe 寿命决定，而不是网卡。
   - **RustFS**：默认构建走 HTTP/TCP；2×10 盘 EC 8+2、2 MiB shard、lockless 缓存桶、桶级 file-sync、XXH3 ETag，不开配额。RDMA 只作为 Phase 3 的门控项，仅用于 GET。
   - **启动与失败策略**：存储不可达时 vLLM 照常启动（后台初始化，熔断期间一律 MISS）；`kv_load_failure_policy=recompute`。
3. **预期收益**（独占网卡，见 §9）：70B/32K 的 TTFT 从 2.16 s 降到约 1.04 s，DeepSeek-V3/64K 从 6.55 s 降到约 0.63 s。冷层最多可替代 `B_net/b_tok` 的预填充量：70B 约 3.5 万 tok/s，DSV3 约 16.4 万 tok/s。
4. **硬约束**：
   - 单口 100GbE（约 11.5 GB/s，全舰队共享）。稠密模型多实例并发拉取时，准入会自动退化为重算；给存储服务器扩网卡是收益最大的单项投资。
   - NVMe 按 1 DWPD 算，平均可持久化写入只有约 1.0 GB/s。
   - tier API 处于 beta，main 已有破坏性变更，需要 compat 层加双版本 CI。
5. **工作量**：核心部分（P0–P2 加固化）约 21.5 人周，即 3 人约 12 周；门控可选项（RDMA、排队期预取等）另需 5 人周。

## 1. 需求、假设与非目标

**功能需求**
- **F1 跨实例复用**：N 个实例共享冷层。任一实例算出的前缀 KV，其他实例和重启后的实例都能复用。
- **F2 转储**：不阻塞推理；要求去重、限速、寿命受控，容量自治。
- **F3 连续流水线加载**：S3→DRAM→HBM→计算 与其他请求的计算重叠；请求内并发拉取，请求间按剩余字节调度。

**非功能需求**
- **N1**：任何存储或目录故障只表现为 MISS 或重算；调度线程上没有网络 I/O。
- **N2**：模型、版本、布局或权重不同的 KV 永不混用；损坏必须能检出。
- **N3**：可观测、可灰度、可回滚。

| 项 | 假设（参数化） |
|---|---|
| 实例 | N=4–16；8×H100/H200、PCIe Gen5、≥1 TB DRAM；单引擎的 worker 不跨节点（二级层的硬限制，v035 tiering/spec.py:633-658） |
| 存储服务器 | 20×7.68 TB Gen4 NVMe（每盘读约 6.5 GB/s，1 DWPD），1×100 Gb 网卡（RoCE 还是 IB 未定），≥64 核；全双工，GET、PUT 各约 11.5 GB/s |
| 每 token KV（bf16） | 8B 131,072 B；Qwen3-32B 262,144 B；70B 327,680 B；DSV3 MLA 70,272 B（61×576×2） |
| 软件 | 全舰队统一 vLLM v0.35.0 与 `--prefix-caching-hash-algo sha256_cbor`；RustFS 1.1.0 默认构建 |

**非目标**
- 不改 vLLM 核心与调度语义。
- 不做 S3→HBM 直通：二级层不得触碰 GPU 内存（v035 tiering/base.py:165-168）。
- 不做 P/D 分离，不追求持久性（冷层就是可丢的缓存）。
- v1 只支持全注意力 KV 组（稠密 GQA 与 MLA）；滑窗或混合模型旁路。

## 2. 总体架构

```text
 GPU 服务器 ×M                                                         存储服务器（20×NVMe，1×100GbE）
┌─────────────────────────────────────────────────────────────┐        ┌───────────────────────────────────┐
│ 网关插件：剥离/注入 cache_salt · 会话亲和 · kvs3 提示 · warm-up │        │ RustFS 1.1.0 默认构建（HTTP :9000）   │
│ EngineCore（调度侧，Python 忙循环）                             │ 100GbE │  2 sets×10 盘 · EC 8+2 · 2 MiB shard │
│  Scheduler → OffloadingConnector → TieringOffloadingManager    │◄══════►│  桶 kv-<model>：lockless · file-sync │
│    ├ CPU 主层（/dev/shm，行 = 1 chunk × 全部 TP rank，ARC）     │  HTTP  │  · XXH3 ETag · 不开配额/版本         │
│    └ RustFSKVTier（Python：查找/准入/簿记）〔新代码〕            │        │ kvcat（Rust，旁路）〔新代码〕：       │
│        └ kvs3 引擎（Rust/tokio，无 GIL，绑 NIC 侧核）〔新代码〕   │───────►│  增量/快照 · claim/publish · 墓碑 GC │
│ Worker×TP：CPUOffloadingWorker（GPU↔CPU DMA，独立 stream）      │ 控制面 │  · 前沿计数 · 带宽/写份额 · 注册/epoch │
└─────────────────────────────────────────────────────────────┘        └───────────────────────────────────┘
```

| 组件 | 职责 | 不应知道 |
|---|---|---|
| vLLM 原生栈 | GPU↔CPU DMA；主层 ARC；晋升与级联编排；背压；事件与指标 | S3 |
| `RustFSKVTier`（Python） | 命名空间；同步查找；读/写准入；作业簿记；映射为 `JobResult`；事件与指标 | 网络 I/O、字节拷贝 |
| kvs3 引擎（Rust/PyO3） | HTTP/SigV4；SRPT 与截止期；直写槽位；校验；过滤器；熔断；令牌桶；kvcat 客户端 | vLLM 内部状态 |
| kvcat（Rust） | 目录；增量与快照；claim/publish；墓碑 GC；前沿计数；带宽与写份额；注册与 epoch | 推理请求 |
| 网关插件 | 剥离客户端字段并注入 `cache_salt`/`kv_transfer_params`；会话亲和；warm-up | 存储 |

**转储路径**
1. 满 chunk 计算完成，worker 做 GPU→CPU DMA。
2. `complete_store` 对 `receives_stores` 为真、且没被背压丢弃的层 pin 住槽位，然后调用 `submit_store`（v035 tiering/manager.py:1069-1119）。
3. 本层做准入；引擎执行 claim→PUT（直接从槽位读）。
4. 上报结果并解 pin，再异步 publish 到 kvcat；其他实例经增量约 1 s 内可见。

**加载路径**
1. connector 按前缀顺序逐 chunk 调用 `lookup`（v035 offloading/scheduler.py:442-472）；主层 MISS 时本层同步返回 HIT。
2. v0.35 收到 HIT 后立即 `_initiate_promotion`，预占槽位并返回 HIT_PENDING（manager.py:790-799）；main 上 lookup 只做发现，`commit_hits` 全有或全无（main/tiering/manager.py:918-1092）。
3. 步尾为每个 (tier, 请求) 合成一个 `submit_load`；引擎并发 GET，直写槽位，逐对象校验。
4. `JobResult` → `complete_write`；下一步查找全部 HIT，做 H2D（在同步预算内就同步完成，否则异步），再计算剩余后缀。

## 3. vLLM 集成设计

### 3.1 扩展点

| 选项 | 结论 |
|---|---|
| A 内置 `obj` tier | 只用作 P0 基线和回退。缺口：<br>• 键名为 `{prefix}//{model}_…`，空前缀时以 `/` 开头（v035 obj/manager.py:202，file_mapper.py:144）；RustFS 1.1.0 会拒绝含 `//` 或以 `/` 开头的对象名（ext-P5/bucket_utils_1.1.0.rs:296-313,382-389）；aws-sdk-cpp 是否会在发出前折叠 `//`【待验证】，由 Day-1 冒烟测试判定<br>• 每个键做一次 HEAD 探测<br>• 失败时整批一起失败<br>• 不过滤已存在的键<br>• 没有 GC<br>• 启动探测失败直接抛错（obj/manager.py:212,237-255） |
| B 继承 obj | 依赖私有成员；main 已改了构造参数和 TransferJob，最脆弱 |
| **C 自写 `RustFSKVTier`（采用）** | 只依赖公开契约，版本差异集中放在 `compat.py` |
| D 自研 KVConnector 或逐层加载 | 不在主线。只有 P2 实测证明"冷命中 TTFT p50 改善 ≥20%，且 ITL p99 退化 ≤5%"时才另立项〔吸收自 P2 的门控规则〕 |

### 3.2 契约映射（v0.35.0；main 差异见 3.6；**加粗为本文修正**）

| 方法 | 实现 |
|---|---|
| `__init__` | 只解析和校验配置（非法配置直接 fail fast），并计算 ns。**不做网络 I/O**（CODE_PRINCIPLES.md:96-97 规定"only background initialization may degrade gracefully"）。v0.35 在构造末尾启动后台初始化；main 由框架回调 `start_background_init()` |
| `on_new_request` | 解析 `kv_transfer_params["kvs3"]`，状态按 `req_id` 存在本层（不用 `ReqContext.set_state`，main 已删除该方法）；返回 `receives_stores`，persist 请求返回 REQUEST_LEVEL |
| `lookup` | 未就绪、熔断、栅栏或开关关闭时 MISS。决策按 (req,key) 缓存；**按位置截断**；**absent 集合优先于已缓存的 HIT** |
| `submit_load` | `materialize`；交给引擎 GET（SRPT、前缀顺序、截止期） |
| `submit_store` | 准入、去重、前缀闭合、令牌桶；全部被过滤时返回 success + 0 B |
| `get_finished_jobs` | 部分成功时上报全部已校验的键；**失败键使本请求截断并进入全局 absent 集合**；**`deferred_release` 只用于 RDMA GET 的失败键** |
| `has_pending_work` | 有在途作业、待报结果或未置位的 release 事件时返回 True |
| `drain_jobs` | 取消未开始的作业并报失败；等待在途作业（受超时约束）；置位所有 release 事件；fenced 模式下进入 epoch 栅栏 |
| `on_request_finished` / `shutdown` | 删除请求状态 / 幂等关闭 |

其他设置：
- `medium=STORAGE`，命中来源因此自动为 DISK（tiering/base.py:186-192）。
- `tolerates_off_thread_polling=False`。
- 自定义 tier 类型拿不到 `failure_threshold` 的默认值，这个默认值只给 fs/obj（backpressure.py:254-268），必须显式配置。

### 3.3 线程模型

- **必须在 EngineCore 进程内**：主层共享区只在调度侧映射给 tier。一行就是一个 chunk 在全部 TP rank 上的数据（v035 cpu/spec.py:156-207），因此一个对象正好对应一行。
- **tier 方法不能阻塞**：它们在 manager 锁下由调度线程调用，任何阻塞都会拖慢 schedule()（main ARCHITECTURE.md:54-60；CODE_PRINCIPLES.md:19-20）。
- **数据面放在 Rust tokio 线程**：线程从不触碰 Python 对象，绑在 NIC 所在 NUMA 节点的独立核上。Python→Rust 每个作业只调用一次，完成结果经无锁队列回传，`drain`/`close` 释放 GIL。
- **不用的机制**：不用 tier-poll 线程；也不用 sidecar——sidecar 要映射 vLLM 内部的 `/dev/shm/vllm_offload_*.mmap`，而这个命名属于内部细节。

### 3.4 `--kv-transfer-config`（v0.35.0 可直接使用；70B TP8，N=8）

```bash
PYTHONPATH=/opt/kvs3 vllm serve meta-llama/Llama-3.1-70B-Instruct --revision <hf-commit-sha> \
  --tensor-parallel-size 8 --prefix-caching-hash-algo sha256_cbor \
  --kv-transfer-config '{
  "kv_connector": "OffloadingConnector",
  "kv_role": "kv_both",
  "kv_load_failure_policy": "recompute",
  "kv_connector_extra_config": {
    "spec_name": "TieringOffloadingSpec",
    "cpu_bytes_to_use": 515396075520,
    "block_size": 64,
    "eviction_policy": "arc",
    "offload_prompt_only": true,
    "sync_load_budget_bytes": 134217728,
    "canonical_layout": false,
    "secondary_tiers": [{
      "type": "RustFSKVTier",
      "module_path": "kvs3.vllm_tier",
      "locality": "REMOTE",
      "access_mode": "readwrite",
      "enable_kv_events": false,
      "backpressure": {"backpressure_cls": "EMABackpressureDetector",
                       "policy_cls": "ThrottledDropPolicy",
                       "high_water_s": 0.004, "low_water_s": 0.002, "failure_threshold": 3},
      "endpoints": ["http://10.10.0.10:9000"],
      "bucket": "kv-llama31-70b",
      "credentials_file": "/etc/kvs3/creds.json",
      "catalog_url": "http://10.10.0.10:7070",
      "startup_probe": "warn",
      "namespace": {"model_fp": "<kvs3-fingerprint 输出>", "hash_algo": "sha256_cbor",
                    "weights_epoch": "static", "tenant_partition": null},
      "io": {"threads": 10, "cpu_list": "32-41", "connections": 48,
             "max_inflight_reads": 32, "max_inflight_puts": 3,
             "get_timeout_ms": 5000, "put_timeout_ms": 20000},
      "breaker": {"error_rate": 0.05, "p99_s": 2.0, "open_s": 30},
      "read_policy": {"mode": "ttft", "gamma": 1.2, "min_load_tokens": 2048,
                      "deadline_beta": 1.0, "deadline_floor_ms": 300, "deadline_cap_ms": 20000,
                      "prefill_cost": {"a_s_per_tok": 5.05e-5, "b_s_per_tok2": 4.73e-10}},
      "write_policy": {"admission": "second_hit", "min_store_prompt_tokens": 2048,
                       "frontier_window_tokens": 32768, "session_decode_blocks": false,
                       "prefix_closed": true, "static_rate_bytes_s": 125000000,
                       "max_pending_bytes": 8589934592}
    }]
  }}'
```

**配置说明**
- **原生键**见 v035 docs/features/kv_offloading_usage.md:133-159（总表）、:273-288（locality/access_mode）、:505-523（out-of-tree）。`kv_load_failure_policy` 默认是 `fail`（v035 config/kv_transfer.py:117-120），必须改为 `recompute`。
- **背压类**：短类名从 `vllm.v1.kv_offload.tiering.backpressure` 解析（tiering/factory.py:20-35）。水位单位是 s/MiB。按 P0 实测的单实例健康写速率 S_i（MiB/s）取 `high=4/S_i`、`low=2/S_i`〔吸收自 P5〕。
- **凭据**只放在 0600 权限的文件或环境变量里，不写进 JSON，因为 JSON 会出现在进程参数和日志中〔吸收自 P3/P5〕。
- **从 `endpoints` 起都是本层自定义键**，构造时校验，非法即启动失败。`endpoints` 支持多 IP，为将来存储端加网卡预留〔吸收自 P2〕。
- **其他模型**：
  - 8B（TP1）：`block_size:128`，对象 16 MiB。
  - Qwen3-32B：`64`。
  - DSV3（TP8）：`256`（GPU 块 64），MLA 自动单副本。若要与 TP=1 的 DP-attention 引擎共享，所有实例都设 `canonical_layout:true`（§4.2）。
- **会话池**：`offload_prompt_only:false`，并设 `session_decode_blocks:true`（§6.1）。
- **P0 基线与回退**：改用 `"type":"obj"`；如果键名冒烟测试失败，改用 `"type":"NormalizedObjTier","module_path":"kvs3.baseline"`（§3.5⑥）。

### 3.5 代码骨架（〔新代码〕）

① `compat.py`：v0.35.0 与 main 的差异全部集中在这里，用特性探测，不比较版本号。

```python
import dataclasses
from vllm.v1.kv_offload.base import OffloadingEvent
from vllm.v1.kv_offload.tiering.base import JobResult, SecondaryTierManager
_JR = {f.name for f in dataclasses.fields(JobResult)}
_EV = {f.name for f in dataclasses.fields(OffloadingEvent)}
HAS_BG_INIT_HOOK = hasattr(SecondaryTierManager, "start_background_init")      # main

def base_init_kwargs(primary_kv_view=None, parent_ctx=None):
    return {"parent_ctx": parent_ctx} if parent_ctx is not None else {"primary_kv_view": primary_kv_view}
def materialize(job) -> bool:                   # main：晋升作业懒分配；返回 False ⇒ 报成功且不传输
    m = getattr(job, "materialize", None); return True if m is None else bool(m())
def job_result(**kw) -> JobResult:
    if "finished_at" not in _JR: kw.pop("finished_at", None)
    return JobResult(**kw)
def stored_event(keys, medium, locality, ctx) -> OffloadingEvent:
    if "req_context" in _EV:
        return OffloadingEvent(keys=keys, medium=medium, removed=False, locality=locality, req_context=ctx)
    return OffloadingEvent(keys=keys, medium=medium, removed=False, locality=locality,
                           req_id=ctx.req_id, positions=[ctx.get_offload_key_position(k) for k in keys])
def prefix_keys(ctx) -> list:                    # 本请求全部 chunk 键（有序）
    f = getattr(ctx, "get_prefix_keys", None)   # main 公开 API
    if f is not None: return list(f(None))
    pos = getattr(ctx, "_offload_key_positions", None)   # v0.35 只读回退（私有字段，由契约测试守护）
    return sorted(pos, key=pos.__getitem__) if pos else []
def none_hash() -> bytes:                        # 懒取：tier 构造早于 init_none_hash（v035 tiering/p2p/manager.py:352-360）
    from vllm.v1.core import kv_cache_utils
    return bytes(getattr(kv_cache_utils, "NONE_HASH", b""))   # 取不到 ⇒ 空值，引擎按"无法核对"处理为 MISS-only
```

② `vllm_tier.py`（节选，已包含全部修正）

```python
class RustFSKVTier(SecondaryTierManager):
    medium: ClassVar[Medium] = Medium.STORAGE
    tolerates_off_thread_polling: ClassVar[bool] = False
    allows_deferred_primary: ClassVar[bool] = True      # main：worker pin 完成后才触碰主层；v0.35 忽略

    def __init__(self, offloading_spec, tier_type, *, primary_kv_view=None, parent_ctx=None,
                 backpressure_detector=None, access_mode="readwrite", locality="REMOTE",
                 enable_kv_events=False, **cfg):
        super().__init__(offloading_spec, tier_type=tier_type, backpressure_detector=backpressure_detector,
                         access_mode=access_mode, **compat.base_init_kwargs(primary_kv_view, parent_ctx))
        self.locality = Locality(locality)
        self._cfg = TierConfig.parse(cfg)                      # 只校验配置：非法 ⇒ ValueError
        self._ns = Namespace.build(offloading_spec, self._cfg)  # 纯计算，零 I/O（§4.3）
        self._eng = _native.Engine(self._cfg.to_json(), self._ns.to_json(), self.block_size_bytes)
        self._req: dict[str, ReqState] = {}; self._jobs: dict[int, Job] = {}; self._done = []
        self._rel: dict[int, threading.Event] = {}; self._nh_checked = False
        self._read, self._write = ReadPolicy(self._cfg, self._eng), WritePolicy(self._cfg, self._eng)
        ev = enable_kv_events and offloading_spec.kv_events_config.enable_kv_cache_events
        self._events = [] if ev else None
        if not compat.HAS_BG_INIT_HOOK:
            self.start_background_init()

    def start_background_init(self):        # 后台：连 kvcat/RustFS、拉快照、注册描述符；就绪前一律 MISS
        v = self._primary_kv_view
        self._eng.start(ctypes.addressof(ctypes.c_char.from_buffer(v)), len(v))
    def is_ready(self) -> bool: return self._eng.read_ready()

    def on_new_request(self, ctx):
        if not self._nh_checked:                         # 首个请求时 NONE_HASH 已初始化
            self._nh_checked = True
            self._eng.verify_nonehash(compat.none_hash())   # 引擎内与描述符比对（无 I/O）；不符 ⇒ MISS-only
        st = self._req[ctx.req_id] = ReqState.parse(ctx, self._cfg)
        return SecondaryTierRequestContext(
            receives_stores=st.store_enabled and self.access_mode.can_write,
            policy=OffloadPolicy.REQUEST_LEVEL if st.persist else OffloadPolicy.CHUNK_LEVEL)

    def lookup(self, key, ctx):
        st = self._req.get(ctx.req_id)
        if st is None or not st.load_enabled or not self._eng.read_ready():
            return LookupResult.MISS                     # 未就绪/熔断/栅栏/MISS-only/kill switch
        pos = ctx.get_offload_key_position(key) or 0
        d = st.decided.get(key)
        if d and self._eng.is_absent(key):               # 其他请求刚发现 404/损坏 ⇒ 缓存的 HIT 作废
            d = None
        if d is None:
            if st.cut_pos is not None and pos >= st.cut_pos:
                d = False                                # 按位置截断：前面已缓存的 HIT 不受影响
            else:
                d = self._eng.maybe_present(key) and self._read.admit(st, ctx, key)
            st.decided[key] = d
            if not d:
                st.cut_pos = pos if st.cut_pos is None else min(st.cut_pos, pos)
                self._write.note_frontier(st, key, pos)  # 异步上报前沿 MISS（二次命中准入，§6.2）
        return LookupResult.HIT if d else LookupResult.MISS

    def submit_load(self, job):
        if not compat.materialize(job):
            self._done.append(compat.job_result(job_id=job.job_id, success=True)); return
        ctx = job.req_context; st = self._req.get(ctx.req_id); keys = list(job.keys)
        self._jobs[job.job_id] = Job(load=True, keys=keys, ctx=ctx)
        self._eng.submit_get(job.job_id, job.chunk_ids, keys,
                             [ctx.get_offload_key_position(k) or 0 for k in keys],
                             self._ns.parents(ctx, keys), st.remaining_bytes if st else 0,
                             st.deadline_s if st else self._cfg.deadline_cap_s)

    def submit_store(self, job):
        plan = self._write.plan(job, self._req.get(job.req_context.req_id))   # §6.2 L0–L5，纯内存
        if not plan.keys:
            self._done.append(compat.job_result(job_id=job.job_id, success=True, transfer_bytes=0)); return
        self._jobs[job.job_id] = Job(load=False, keys=plan.keys, ctx=job.req_context)
        self._eng.submit_put(job.job_id, plan.chunk_ids, plan.keys, plan.meta)  # 引擎：claim→PUT→publish

    def get_finished_jobs(self):
        for t in self._eng.released_tokens():            # RDMA 迟到写窗口已过
            ev = self._rel.pop(t, None)
            if ev is not None: ev.set()
        out, self._done = self._done, []
        for c in self._eng.poll():                       # 非阻塞；c.ok 为逐键"已校验/已写入"位图
            j = self._jobs.pop(c.job_id)
            ok = [k for k, b in zip(j.keys, c.ok) if b]; bad = [k for k, b in zip(j.keys, c.ok) if not b]
            if j.load:
                if bad: self._on_load_failed(j.ctx, bad)
                rel = self._release_event(c) if bad else None           # 仅 RDMA GET 不确定态非 None
                out.append(compat.job_result(job_id=c.job_id, success=not bad,
                    successful_keys=tuple(ok) if (bad and ok) else None, transfer_time=c.seconds,
                    transfer_bytes=c.bytes, finished_at=c.finished_at, deferred_release=rel))
            else:
                if ok and self._events is not None:
                    self._events.append(compat.stored_event(ok, self.medium, self.locality, j.ctx))
                out.append(compat.job_result(job_id=c.job_id, success=not bad, transfer_time=c.seconds,
                                             transfer_bytes=c.bytes, finished_at=c.finished_at))
        return out

    def _on_load_failed(self, ctx, bad):                 # ← 活锁修复
        self._eng.mark_absent(bad)                       # 全局 absent 集合，并异步上报 kvcat
        st = self._req.get(ctx.req_id)
        if st is None: return
        cut = min(ctx.get_offload_key_position(k) or 0 for k in bad)
        st.cut_pos = cut if st.cut_pos is None else min(st.cut_pos, cut)
        for k, v in st.decided.items():
            if v and (ctx.get_offload_key_position(k) or 0) >= st.cut_pos: st.decided[k] = False

    def has_pending_work(self): return bool(self._jobs or self._done or self._rel)
    def drain_jobs(self):                                # reset_cache 路径：阻塞但有界
        self._eng.drain(cancel_queued=True)              # 未开始的作业报失败；在途作业受 get/put 超时约束
        self._eng.await_releases()                       # RDMA：≤ 服务端传输超时 + 余量
        for ev in self._rel.values(): ev.set()
        self._rel.clear()
        if self._cfg.weights_epoch == "fenced": self._eng.fence()       # §7.4
    def on_request_finished(self, ctx): self._req.pop(ctx.req_id, None)
    def take_events(self):
        if self._events is None: return ()
        ev, self._events = self._events, []
        return ev
    def shutdown(self): self._eng.close()                # 幂等
```

③ kvs3 引擎（PyO3 + tokio）。所有 pymethod 都不阻塞，`drain`/`await_releases`/`close` 除外（这三个释放 GIL）。

```rust
#[pymethods] impl Engine {
  #[new] fn new(cfg: &str, ns: &str, row_bytes: usize) -> PyResult<Self>;   // 只解析，零 I/O
  fn start(&self, region_addr: usize, rows: usize);    // 后台：连接池、kvcat 快照/增量（失败则读 S3 快照）、描述符注册
  fn read_ready(&self) -> bool;                         // 就绪 ∧ 熔断关 ∧ 未栅栏 ∧ 非 MISS-only ∧ read_enabled
  fn maybe_present(&self, key: &[u8]) -> bool;         // (fuse16 快照 ∨ adds ∨ 自写) ∧ ¬removes ∧ ¬absent
  fn is_absent(&self, key: &[u8]) -> bool;
  fn contiguous_present(&self, keys: Vec<&[u8]>, start: usize) -> usize;    // 读准入用，一次 FFI
  fn submit_get(&self, job: u64, slots: PyReadonlyArray1<i32>, keys: Vec<Vec<u8>>, pos: Vec<u32>,
                parents: Vec<Vec<u8>>, prio_bytes: u64, deadline_s: f32);
  fn submit_put(&self, job: u64, slots: PyReadonlyArray1<i32>, keys: Vec<Vec<u8>>, meta: Vec<u8>);
  fn poll(&self) -> Vec<Completion>;   // {job_id, ok: Vec<bool>, bytes, seconds, finished_at, release_token}
  fn released_tokens(&self) -> Vec<u64>;
  fn mark_absent(&self, keys: Vec<Vec<u8>>); fn verify_nonehash(&self, nh: &[u8]);
  fn drain(&self, py: Python, cancel_queued: bool); fn await_releases(&self, py: Python);
  fn fence(&self); fn close(&self, py: Python);
}
```

引擎内部有几条硬性规则：
- **HTTP 客户端**：最小 HTTP/1.1 实现（httparse + tokio），用 `aws-sigv4` 签名，`UNSIGNED-PAYLOAD`；只接受定长响应体（遇到 chunked 编码判失败）【待验证：RustFS GetObject 是否总返回 Content-Length】。单实例 ≥10 GB/s 是 P1 验收目标【待验证】。
- **槽位安全**：要求 `0≤slot<rows`，写入窗口恒为 `[slot·row,(slot+1)·row)`；先校验响应头（200、`Content-Length==row_bytes`、ns/key/parent），通过后再 `read_exact` 写入槽位，从不越界。
- **取消语义**：截止期到达时取消 HTTP 读，等 I/O 任务确认停写后才上报结果。
- **测试要求**：单轮写入清零缓冲区，并检查未涉及的槽位保持不变（RustFS 文档提醒，多轮测试会掩盖这类问题，ext-P4/rustfs_s3-over-rdma-llm-serving.md:46）；对 unsafe 块跑 fuzz 和 Miri/ASan。

④ kvcat（Rust/axum，单进程，部署在存储服务器上）

```rust
struct Obj { len: u32, pos: u32, parent: Key, class: Class, t_access: u64, state: State /*Present | Tomb(t)*/ }
// 路由（全部批量、幂等；实例侧超时 50–200 ms，失败按"kvcat 不可用"处理）
// GET  /v1/ns/{ns}/snapshot             → {seq, fuse16}；每 5 min 另存 kvcat-meta/<ns>/snap-latest
// GET  /v1/ns/{ns}/delta?since=seq      → {seq, adds[], removes[]} | 410
// POST /v1/ns/{ns}/claim   {keys, owner, ttl_s=60} → [granted | exists | busy | tombstoned]
// POST /v1/ns/{ns}/publish {objs[{key,len,pos,parent,class,xxh3}]}   // 仅 claim 属主或无 claim 时生效
// POST /v1/ns/{ns}/report  {access[], absent[], corrupt[], frontier[{key,req}]} → {frontier_counts[]}
// POST /v1/ns/{ns}/register {descriptor} → ok | mismatch{fields}       // 先到者写入，后来者逐字段比对
// POST /v1/instances/{id}/heartbeat {ns, epoch, read_demand, write_demand}
//      → {read_grant, write_grant, read_enabled, write_enabled, epoch_ok}
async fn gc_loop(st: Arc<State>) { loop {                          // 每 5 s
    let u = st.usage();                                           // statvfs(20 盘)，与 Σlen×1.25 交叉校验
    if u > HW { for k in st.pick_leaf_lru(LW, [Auto, Session, Shared]) { st.tombstone(k) } }  // 下发 remove 增量
    st.set_write_enabled(u < EW);
    for b in st.due_tombstones(G /*60 s*/).chunks(1000) {         // 宽限期内无访问上报才到期
        st.s3.delete_objects(b /* 带 x-amz-checksum-* */).await; st.purge_if_still_tomb(b) }
    sleep(Duration::from_secs(5)).await } }
```

⑤ 可选：排队期预取（P3 门控，§5.6；【待验证：完整 vLLM 树中没有按连接器名称判断的分支】）

```python
# kvs3/connector.py — 启动参数：kv_connector="KvS3OffloadingConnector", kv_connector_module_path="kvs3.connector"
class KvS3OffloadingConnector(OffloadingConnector):
    def may_load_async(self, request) -> bool:          # 每次进入等待队列都会调用，必须廉价
        tier = registry.get()                           # RustFSKVTier 构造时登记到同进程注册表
        return tier is not None and tier.likely_cold_hit(request.block_hashes, request.num_prompt_tokens)
```

⑥ P0 基线键名修复。仅在 Day-1 冒烟测试证实 `//` 被拒时启用；它读取私有字段 `_file_mapper`，由契约测试守护，同时向上游提 PR。

```python
class NormalizedObjTier(ObjectStoreSecondaryTierManager):      # kvs3/baseline.py
    def __init__(self, *a, **kw):
        super().__init__(*a, **kw)
        fm = self._file_mapper
        fm.base_path = "/".join(p for p in fm.base_path.split("/") if p)   # 去掉 '//' 与前导 '/'
```

⑦ 网关插件与工具

```python
def rewrite(body: dict, tenant: str) -> dict:
    body.pop("cache_salt", None); body.pop("kv_transfer_params", None)    # 剥离客户端自带字段
    body["cache_salt"] = hmac.new(TENANT_KEY[tenant], b"kvs3/v1", "sha256").hexdigest()
    cls, shared_len = classify(body)                    # shared / session / auto，以及共享前缀长度
    kvp = {"kvs3": {"class": cls, "tenant": tenant, "persist": is_new_shared_doc(body)}}
    if cls == "shared" and shared_len: kvp["max_offload_tokens"] = shared_len
    body["kv_transfer_params"] = kvp
    return body
```

两个辅助工具：
- `kvs3-fingerprint --model <dir> --revision <sha> --quant <q> --hf-overrides <json> --attn-backend <b>`：输出 16 位十六进制的 `model_fp`。
- `kvs3-lint`：在 CI 和启动脚本中校验 `kv_load_failure_policy=recompute`、`sha256_cbor`，以及共享实例之间配置一致。

### 3.6 跨版本差异（main 已与 v0.35.0 不同）

| 差异 | v0.35.0 | main | 处理 |
|---|---|---|---|
| 构造参数 | `primary_kv_view` | `parent_ctx`，含锁和视图（main/tiering/base.py:330-361） | `base_init_kwargs` |
| 后台初始化 | Tiering 忽略 `async_init`（v035 tiering/spec.py:338-343） | `allows_deferred_primary` / `start_background_init` / `is_ready`（main/tiering/base.py:298-304，manager.py:533-535） | v0.35 构造末尾自启；main 由框架回调 |
| TransferJob | dataclass | ABC + `materialize()`；返回 False 时必须报成功（main/tiering/base.py:421-444） | `compat.materialize` |
| 晋升 | lookup 命中即晋升 | lookup 只发现；`commit_hits` 全有或全无，并经 `_locate` 再次调用 `tier.lookup`（main manager.py:1023-1092,1322-1368） | 按 (req,key) 缓存决策 + 按位置截断 |
| 失败请求保护 | 无 | `_promotion_failed_requests` 只覆盖分配失败和 submit 抛异常（main manager.py:749-756,1440） | 本层自行失效（§5.2） |
| ReqContext | 有 `set_state` | 冻结、调用级；去掉 `set_state`；新增 `session_id`、`get_prefix_keys`（main/base.py:106-142） | 状态按 `req_id` 由本层保存 |
| 事件 / JobResult | `req_context=`；没有 `finished_at` | `req_id`+`positions`；有 `finished_at` | `stored_event` / `job_result` |
| 指标 | — | 自动前置 `tier` 标签 | 本层从不声明 `tier` |

**策略**：生产环境锁定版本；CI 同时跑 v0.35.0 和 main nightly 的契约测试；升级时做命名空间金丝雀（§11）。

## 4. 数据格式、键命名与对象布局

### 4.1 chunk 大小

公式：`S_obj = C × b_row`，目标 16–20 MiB。理由：
- RustFS 的 KV 负载画像就是 10–60 MB 的对象（ext-P4/rustfs_s3-over-rdma-llm-serving.md:15）。
- 8+2 布局、2 MiB shard 时，一个对象只占 1–2 个条带。
- 普通 EC 桶删除实测约 341 obj/s（PR #9307 正文，ext-P5/pr_9307.json）。20 MiB 对象对应约 7 GB/s 的删除能力，远大于写预算。
- 代价：尾部平均损失 C/2 个 token。
- 每请求的 Python 查找键数为 L/C。

| 模型 | GPU 块 | block_size | 对象 | 128K 上下文的键数 |
|---|---|---|---|---|
| Llama-3.1-8B | 16 | 128 | 16 MiB | 1024 |
| Qwen3-32B | 16 | 64 | 16 MiB | 2048 |
| Llama-3.1-70B（TP8） | 16 | 64（长上下文池用 128） | 20 MiB（40 MiB） | 2048（1024） |
| DeepSeek-V3（单副本） | 64 | 256 | 17.2 MB | 512 |

### 4.2 TP、MLA 与 canonical

- **GQA**：同 TP 用 direct layout。TP 不同时，所有实例都要开 `canonical_layout`。限制：不支持 PP/PCP/DCP 和跨层布局；无法认证时启动报错（v035 docs :161-196）。
- **MLA**：在 mp、单节点、纯 TP 且 `local_world_size>1` 时，vLLM 自动启用 `replicated_layout`，只存单副本（v035 offloading/config.py:181-192）。TP=1 的 DP-attention 引擎不满足这个条件；要和它共享，所有实例都必须开 canonical。canonical 下 `world_size==1` 也能单副本（config.py:244-255）。

### 4.3 命名空间与描述符注册（跨实例正确性的第一道闸）

`ns_fields` = `FileMapper.from_offloading_spec("", spec, blocks_per_file=spec.blocks_per_chunk, parallel_agnostic=True).get_run_config()`（file_mapper.py:47-73,128-129，已覆盖 model_name、tokens_per_hash、blocks_per_file、tp/pp/pcp/dcp、KV dtype、kv_cache_groups、replicated/canonical）∪ 下表补充字段：

| 补充字段 | 原因 |
|---|---|
| `model_fp` | `model_name` 只是路径或 ID（offloading/config.py:272-277）。指纹由工具对以下内容求 sha256：revision、权重清单、量化方式、rope/hf_overrides、KV scale 来源、注意力后端〔吸收自 P4〕 |
| `hash_algo` | `sha256` 基于 pickle，跨版本不可复现；强制使用 `sha256_cbor`（prefix_caching.md:25-31） |
| `kv_cache_layout`、`worker_kv_bytes_per_block` | direct layout 的字节排布依赖它们，而 FileMapper 只在 canonical 模式下才计入 |
| `vllm_minor`、`tier_fmt`、`weights_epoch`、`tenant_partition` | 分别对应升级、对象格式、权重栅栏、租户分区 |

`ns_id = sha256(canonical_json(ns_fields))[:16]`。

**注册与核对**
- 后台初始化时向 kvcat `register` 描述符；kvcat 不可达时改为读写 `_ns/<ns_id>.json`。首个注册者写入，后来者逐字段比对。
- 首个请求到达时，计算 `sha256(NONE_HASH)` 并与描述符比对。这个值同时编码了哈希算法和种子，而 `PYTHONHASHSEED` 会覆盖默认的固定种子（ext-P4/vllm_v1_core_kv_cache_utils.py:88-157）。
- 任何不一致，本实例对该 ns 永久 MISS-only，并告警〔吸收自 P4〕。

### 4.4 键、对象体与元数据

- **键**：`kv/<ns_id>/<h0h1>/<h2h3>/<blockhash_hex>-g<group>.kv`。块哈希即 OffloadKey 去掉末 4 字节（base.py:39-51）。键里没有 `//`，也不以 `/` 开头。清单放在 `_ns/`，kvcat 快照放在独立桶 `kvcat-meta`。
- **对象体**：恰好等于主层一行（`block_size_bytes = strides[0]`，tiering/base.py:228-233），不加头部，HTTP 和 RDMA 都能直写槽位。
- **元数据**（`x-amz-meta-`）：`kv-fmt`、`kv-ns`、`kv-key`、`kv-len`、`kv-xxh3`、`kv-pos`、`kv-parent`、`kv-writer`、`kv-class`，以及可选的 `kv-mac = keyed-BLAKE3(租户或舰队密钥, ns‖key‖xxh3)`〔吸收自 P2〕。
- **读成功的条件**：以下全部满足才算成功——
  - 状态码 200，`Content-Length==row_bytes`；
  - ns 和 key 一致；
  - `kv-parent` 等于本请求的前一个键（首块为 `-`）；
  - xxh3 一致（启用 MAC 时 MAC 也一致）。

  任一不符，该键失败并上报 corrupt，kvcat 隔离删除。这样能检出截断、0 字节对象、错命名空间和键映射错位。P2 的 token 回显在 tier API 中拿不到（`ReqContext` 不含 token，v035 base.py:101-161），这里用 parent 链加命名空间金丝雀替代。
- **写**：单次 PUT，`UNSIGNED-PAYLOAD`，不带 Content-MD5——带了 ETag 会退回 MD5（llm-serving.md:42）。

## 5. 连续流水线加载

### 5.1 阶段与重叠

```text
步 t0   R 查找：主层 MISS → 本层同步 HIT → 预占槽位（HIT_PENDING）→ R 本步让出
步 t0尾 on_schedule_end：每 (tier, 请求) 一个 submit_load ─► 引擎
          ┊ SRPT 跨请求出队；请求内按前缀序 K 路并发 GET，直写槽位，边收边算 xxh3   ← 与 t1..tk 其他请求的 GPU 计算重叠
步 tk   完成 → complete_write → 查找全 HIT → H2D（同步预算内本步完成，否则异步）→ 计算后缀
稳态：S3(R3) ‖ H2D(R2) ‖ 计算(R1 + decode 批)；吞吐由 S3 带宽决定
```

**请求间重叠的条件（已核实）**
- connector 返回 None 后，核心调度器对该请求执行 `skip_request`，继续考察队列中的下一个请求（P2src/vllm/v1/core/sched/scheduler.py:1193-1205）。但这只在运行槽和 token 预算都没满时成立。
- 批满时（`loads_only`）只处理 `async_kv_waiting` 队列（:1100-1121）。请求进入该队列的前提是 `may_load_async()` 返回真（:2916-2931），而 OffloadingConnector 没有覆写这个方法，默认只看 P/D 标志（v035 kv_connector/v1/base.py:687-697）。
- 结论：批满时，排队请求的 S3 拉取不会启动。补救见 §5.6。

**请求内**：v0.35 要等整个晋升作业完成才能调度，所以 S3 与 H2D 在同一请求内是串行的。代价是 T_h2d 加一个步，约占总加载时间的 7%；逐层加载最多也只能省下这部分（§3.1-D）。

### 5.2 同步查找与失败失效（活锁修复）

- **过滤器**：kvcat 下发 binary fuse16 快照（约 18 bit/键，假阳性约 0.0015%；600 万键约 13.5 MB），之后每 1 s 下发增量；落后过多时返回 410，客户端重拉快照。在此之上叠加本实例的已写集合和 absent 集合（来自 404、损坏、墓碑）。
- **P1 原骨架的缺陷（已证实）**：
  - `decided[key]=True` 一旦缓存，失败后永不清除。
  - v0.35 在晋升失败后释放槽位（manager.py:557-607）。下一步主层 MISS，本层仍返回 HIT，于是再次 `_initiate_promotion`（:790-799），又遇到同一个 404，无限循环。
  - 内置 obj 层正是用 `mark_miss` 防这个活锁（async_lookup.py:222-232，#49176）。
  - main 的 `_promotion_failed_requests` 只处理未物化（分配失败）的作业（main manager.py:749-756），不覆盖 I/O 失败。
- **修正**：
  1. 每个失败键进入全局 absent 集合，并上报 kvcat。
  2. 本请求的截断位置设为 `cut_pos = min(失败键位置)`；该位置及之后已缓存的 HIT 全部改为 MISS。
  3. 任何已缓存的 HIT，只要命中 absent 集合就立即作废；这对共享同一前缀的其他请求同样生效。

  这样，每个键在全局最多失败一次，每个请求最多多做一次晋升。
- **另一处修正**：截断按位置判断，不用布尔量。原骨架把 `if st.cut: return MISS` 放在读取缓存决策之前；main 的 `commit_hits` 经 `_locate` 复查已命中的前缀时，会因此判为 MISS，导致整组释放（main manager.py:1023-1092,1322-1368）。

### 5.3 请求级调度与截止期部分成功

- **调度顺序**：请求之间按 SRPT（剩余字节少者优先）加老化；请求内按 `kv-pos` 前缀顺序；读严格优先于写。
- **在途上限**：全局在途 GET 有上限；每个实例的在途字节上限为 `Q_max = B_share × 1 s`〔吸收自 P3〕。
- **截止期**：`D = clamp(β·T_rec, 0.3 s, min(20 s, G−10 s))`，β 默认 1.0〔吸收自 P4〕。到期后：
  - 停止发起新的 GET，取消在途的 HTTP 读；引擎确认 I/O 任务已停止写槽后才上报，所以 HTTP 路径不需要 `deferred_release`。
  - 把**全部已校验的键**作为 `successful_keys` 上报。它们成为主层 HIT，对其他请求也有用；本请求的 lookup 会在空洞处截断，其余部分重算。
  - 最坏 TTFT ≤ (1+β)·T_rec。
- **`deferred_release` 的使用范围**：只用于 Phase 3 RDMA GET 的不确定失败键。manager 会断言非晋升作业不得携带它（v035 manager.py:646-649），没有失败键时也不得携带（:591-592）。

### 5.4 读准入（每个请求在首个到达本层的键上决策一次）

```text
ETA      = (Q + S_hit)/B_share + t_fixed + S_hit/(TP·B_h2d)       （MLA 每卡需要全量：S_hit/B_h2d）
T_rec(L|c) = a·L + b·((c+L)² − c²)                                  （c = 已在 GPU/CPU 的前缀长度）〔吸收自 P3〕
```

- **ttft 模式**：`ETA ≤ γ·T_rec` 且 `L_hit ≥ min_load_tokens` 时返回 HIT；否则整段 MISS，交给重算。
- **throughput 模式**（GPU 饱和时）：只要 ETA 不超过请求的 TTFT 预算就加载，用来省 GPU 时间。
- **输入**：
  - `S_hit`：一次 FFI 调用（`contiguous_present`）沿 `compat.prefix_keys` 数出连续存在的字节数。
  - `Q`：引擎在途的读字节数。
  - `B_share = min(最近 1 s GET 吞吐的 EMA, kvcat 下发的份额)`。
- **γ 自动调节**：冷命中 P99 TTFT 超过同长度重算 P99 的 1.1 倍时，γ 乘以 0.9，下限 0.8〔吸收自 P4 的 SLO S2〕。

### 5.5 H2D

`sync_load_budget_bytes` 是每 GPU 每步的预算（v035 offloading/state.py:236-244，scheduler.py:1004-1018）。默认取 128 MiB，按 25 GB/s 计会让该步停顿约 5 ms。超出预算的命中走异步，多等一步。

### 5.6 预取与时间前移

1. **自然重叠**：批未满时，多个请求的 S3 拉取自然并行。
2. **会话亲和**：同一会话回到同一实例，让 0.5 TB 级的 CPU 层吸收热会话。S3 只服务冷会话、跨实例访问和重启后的数据。
3. **网关 warm-up**：发送 `max_tokens=1`、`max_offload_tokens=0`、`kvs3.class="prefetch"` 的低优先级请求（`priority` 需开启 `--scheduling-policy priority`，取值语义【待验证】）。这是唯一不需要新 API 的预取方式，用于会话迁移、扩容实例预热 kvcat 给出的 Top-K 热前缀、agent 调用工具期间、RAG 文档确定之后〔吸收自 P4/P1〕。
4. **排队期预取**（P3 门控）：用 §3.5⑤ 的子类覆写 `may_load_async`，配合 `--max-num-inflight-kv-loads`（P2src/vllm/config/scheduler.py:78-102）。
   - 风险一：误判会让 async 队列的队头一直阻塞到有空槽（scheduler.py:1343-1355）。
   - 风险二：命中如果落在同步 H2D 预算内同样会阻塞，因此这类实例池要设 `sync_load_budget_bytes:0`。
   - 门槛：批满场景下 TTFT p50 改善 ≥15%，且没有 HOL 告警〔吸收自 P2 对缺口的识别〕。

### 5.7 时序估算（70B TP8，32K 前缀，独占网卡）

```text
S       = 32768 × 327,680 B    = 10.74 GB
T_s3    = 10.74 / 11.5 GB/s    = 0.934 s
t_fixed ≈ 2 步                 = 0.05 s
T_h2d   = 10.74 / 8 / 25 GB/s  = 0.054 s
TTFT ≈ 1.04 s，对比重算 2.16 s
```

## 6. 转储路径

### 6.1 触发

- **级联时机**：块计算完成即触发（on_compute），级联逻辑见 manager.py:1069-1119。Tiering 拒绝 `store_threshold≥2`（spec.py:410-413），所以"出现两次才写"只能在本层实现。
- **多轮对话的缺口**：`offload_prompt_only` 默认为 true，而 CHUNK_LEVEL 策略会跳过前缀命中的块（offloading/store_triggers/on_compute.py:52-66）。结果是：上一轮的 decode 块如果在下一轮命中 GPU 前缀缓存，就永远不会被卸载。
- **会话池**：设 `offload_prompt_only:false`；本层只为 session 类请求写 `pos > num_prompt_tokens` 的 decode 块。
- **persist 请求**：网关标注的新共享文档或系统提示带 `kvs3.persist=true`，本层返回 REQUEST_LEVEL，已在 CPU 中的前缀块也会级联进来（manager.py:1150-1185）〔吸收自 P4〕。

### 6.2 分级准入（submit_store 内全部为内存操作）

| 级 | 位置 | 规则 |
|---|---|---|
| L0 | 全局 | kvcat 的 `write_enabled`、熔断、栅栏、kill switch、DWPD 预算余额 |
| L1 | `on_new_request` | 以下情况设 `receives_stores=False`：class 为 never/prefetch；prompt 短于 `min_store_prompt_tokens`；`access_mode=read`。原生 `max_offload_tokens` 再按 token 截断 |
| L2 | 逐键看类别 | shared/session 类首次即写。auto 类走**前沿二次命中**：lookup 截断时把首个 MISS 位置 p_f 的键异步上报 kvcat 计数；回执 ≥2（此前已有其他请求在同一前沿 MISS）才准入 [p_f, p_f+W)，W 默认 32K tok；回执未到即拒绝〔吸收自 P4/P2〕。decode 块只给 session 类 |
| L3 | 前缀闭合 | 位置 p 只在 p−1 已存在、已写入或在同一作业中时才写；一旦丢弃某块，同一请求后续块全部丢弃〔吸收自 P3〕 |
| L4 | 去重 | 先用过滤器预检（present 即跳过）；引擎在 PUT 前向 kvcat 批量 claim，结果为 exists/busy/tombstoned 的跳过；kvcat 不可达时降级为只做本地去重〔吸收自 P4〕。lockless 桶上同键并发提交可能让对象暂时不可读，这也是 claim 的意义所在（lockless_cache_1.1.0.rs:24-27） |
| L5 | 预算 | 每实例令牌桶，额度来自 kvcat 写份额，静态回退值 W_fleet/N。非阻塞：额度不足就按 L3 丢弃，不排队，避免排队时间污染背压 EMA。PUT 并发 ≤⌊28/N⌋（RustFS 每台服务器大 PUT 准入上限 32，llm-serving.md:41,63）。在途写字节超过 `max_pending_bytes`（8 GiB）时，整个作业报 success/0 B，立即解 pin〔吸收自 P4〕 |
| L6 | vLLM | EMABackpressureDetector + ThrottledDropPolicy；连续 3 次失败进入压力态 |

全部键被过滤时返回 `JobResult(success=True, transfer_bytes=0)`：槽位立即解 pin，0 字节也不进 EMA（backpressure.py:148-157）。

### 6.3 写预算（NVMe 寿命）〔吸收自 P2/P4〕

```text
W_avg ≤ N_d·Cap·DWPD·η / (k_EC·86400)
      = 20 × 7.68 TB × 1 × 0.7 / (1.25 × 86400) ≈ 1.0 GB/s     （3 DWPD 的盘约 3.0 GB/s）
```

- kvcat 按长期速率 W_avg 加突发额度（如 2 TB）执行全局令牌桶，并按 `nvme smart-log` 的 `data_units_written` 折算实际 DWPD，持续校准。
- 对照：8 个 70B 实例、每实例每秒 1 万新 token，产生约 26 GB/s 的 KV，只有约 4% 能落盘。所以准入是刚需。
- P1 原算例（2.62 GB/s × 1.25）相当于约 1.8 DWPD，超出读密集盘的规格。

### 6.4 写放大与失败

- **写放大**：内容寻址加两级去重，同一个键基本只写一次。服务端 EC 8+2 的放大系数为 1.25；DWPD 吃紧时可选 RRS EC:1（1.11）；禁止 EC:0。O_DIRECT、关闭 fill-on-put、XXH3 ETag。
- **失败处理**：PUT 失败直接报失败，计入 CASCADE_JOB_FAILURES 和 EMA 的失败计数，不重试；只有 503 SlowDown 且时间允许时重排一次。

## 7. 多实例共享、元数据与容量

### 7.1 正确性不变式

- **I1 键确定**：链式块哈希包含 token、父哈希，以及 LoRA、多模态、`cache_salt` 等额外键（prefix_caching.md:19,87-96）。sha256 族的 NONE_HASH 由固定种子派生（docs :336-344），并把 `sha256(NONE_HASH)` 写入描述符。
- **I2 字节语义**：ns_id 相同且描述符逐字段一致，才允许读写。
- **I3 不可变**：对象不可变，PUT 原子可见；读侧全部校验通过才报成功。对应 SLO S1：被服务的未校验字节为 0。
- **I4 可见性**：只有 publish 之后的键才进入他人的过滤器；删除只发生在墓碑宽限期 G 之后。宽限违例计数必须为 0。
- **I5 有界等待**：所有等待都有上限（GET/PUT 超时、截止期、drain 上限）。
- **I6 疑义即 MISS**：不同实例算出的同一前缀 KV 只有批次相关的浮点低位差异，与 vLLM 跨批次复用前缀缓存同性质。

### 7.2 kvcat 协议〔P1 设计 + 吸收自 P4 的 claim/墓碑协议〕

- **数据**：每个 ns 保存 `{key → len, pos, parent, class, t_store, t_access, hits, state(P|T)}`，另有 claim 表（TTL 60 s）、前沿计数（TTL 6 h）、增量日志、实例注册表（心跳、epoch、需求）。1000 万对象约占 1 GB 内存。
- **写协议**：claim（没有记录才 granted，墓碑态拒绝）→ PUT 200 → 上报 JobResult 并解 pin → publish（只有 claim 属主或无 claim 时才生效）。
- **删协议**：
  1. 选中后打墓碑，通过增量下发 remove，各实例停止返回 HIT。
  2. 等待宽限期 G = 增量传播上界（10 s）+ 截止期上限（20 s）+ 余量（30 s）= 60 s，且期间没有访问上报。
  3. 执行 DeleteObjects，每批 ≤1000 个；SigV4 下须带 `x-amz-checksum-*` 或 Content-MD5（ext-P2/rustfs/s3-compatibility-matrix.md:133）。lockless 桶上的删除吞吐与语义【待验证】（G0-7）。
  4. 仍处于墓碑态才 purge。
- **一致性**：最终一致，两种滞后都安全。过滤器滞后误判"有"：GET 404，转为 MISS。误判"无"：被 claim 挡住，或者发生一次幂等的重复 PUT。
- **高可用**：
  - 单进程，每 5 min 把快照写入 `kvcat-meta`；kvcat 不可达时，实例直接读这个快照作为冷启动过滤器。
  - 重启时先载入快照，再用 ListObjectsV2 对账：快照之后新写的对象先 HEAD 取元数据再收编，没有元数据或命名空间不对的删除。另外每小时做一次孤儿对账。
  - kvcat 不可用期间：读照常，claim 降级，GC 暂停；超过 10 min，实例自动停写。

### 7.3 GC 与容量

- **水位**：HW 85%、LW 75%、EW 92%，以 20 块盘的 statvfs 为准，并与 Σlen×1.25 交叉校验。到 EW 时 `write_enabled=false`。
- **叶优先 LRU**：在 parent 指针构成的前缀树上只淘汰叶子，先删尾部再删头部，被大量会话共享的头部最后才删。类别顺序为 auto → session → shared〔吸收自 P4〕。
- **ILM 兜底**：30 天过期，未完成的 MPU 1 天清理，仅用于防泄漏。在 lockless 桶上，生命周期删除不与并发写串行（hourly-lifecycle.md:12）；本方案不改写已有键，因此无害。
- **不开硬配额**：#9425（截至 2026-12-20 仍为 OPEN）指出配额账本不回收已删除字节，高周转的桶会在几乎为空时被拒写，而且 v1 配额让每次写入串行。lockless 桶本身也要求不开配额（lockless_cache_1.1.0.rs:29-32）。
- **命名空间退役**：模型或版本切换后，对整个 ns 打墓碑后删除。

### 7.4 权重 epoch 栅栏〔吸收自 P4〕

- **问题**：`reset_cache`（sleep、权重更新、resume 时调用）只 drain 并重置主层，二级层被刻意保留（v035 manager.py:1302）；而键里没有权重版本。所以原地改权重后，会读到旧权重算出的 KV。
- **对策**：
  - 静态部署用默认值 `weights_epoch:"static"`。
  - RL 或在线更新的实例必须用 `"fenced"`：`drain_jobs()` 之后本层进入 MISS-only 并停写；编排器先在 kvcat 里递增 epoch，本层后台确认后用新 epoch 重算 ns，再恢复服务。
  - 两者都不满足时，禁止在接入冷层的实例上原地更新权重。

### 7.5 网关、路由与链路份额

- **网关**：剥离客户端自带的 `kv_transfer_params` 和 `cache_salt`；注入 `cache_salt = HMAC(tenant_key, "kvs3/v1")`、`kvs3:{class, persist, tenant}`，以及共享前缀的 `max_offload_tokens`；按 `X-Session-ID` 做会话亲和（网关自用的头；DP 部署下的路由头【待验证】）〔吸收自 P4〕。
- **前缀路由**（可选）：打开 `enable_kv_events`，并配置全局 `--kv-events-config`，即可得到 STORAGE/REMOTE 事件（docs :273-281）。S3 驻留情况以 kvcat 为准——GC 由中心删除，实例侧不会产生 removal 事件。
- **链路份额**：实例在每秒心跳中上报读需求，kvcat 做 work-conserving 的加权 max-min 分配。权重 = 每 GB 省下的 GPU 秒（G·T_rec/S）× 租户优先级。份额 TTL 5 s，过期回退到 C/N_active。存储侧可选再加 tc HTB 按客户端 IP 兜底〔吸收自 P4〕。

## 8. RustFS 与网络部署调优

### 8.1 RDMA 调研结论

- **代码已进 1.1.0**：#9394《S3-over-RDMA with NIXL and cuObject transports》列在 1.1.0 发行说明中（ext-P1/release_1.1.0.md:123），同时发布的还有 #9563、#9596、#9800、#9801。
- **默认构建不含**：`default = ["ftps","webdav","gcs"]`；`nixl`、`cuobject`、`bucket-engines` 都是可选 feature（ext-P1/rustfs_Cargo_1.1.0.toml:66,90-94）。运行时开关默认关闭；另有 nightly RDMA deb（#9861）。
- **成熟度**：#9250 截至 2026-12-20 仍为 OPEN。
- **收益有限**：官方 RoCE 实测，RDMA GET 2.1–2.2 GB/s，HTTP GET 1.9–2.3 GB/s（ext-P4/rustfs_cuobject-s3-over-rdma.md:122-137）。单条链路上 RDMA 省的是 CPU 和拷贝，不增加带宽。
- **坑**：服务端拒绝 RDMA 时，空体 PUT 会被写成 0 字节对象（nixl-s3-over-rdma.md:111）；NIXL OBJ 在 `accelerated=true` 时没有 HTTP 回退（nixl_obj_README.md:333）。
- **结论**：P1、P2 阶段走 HTTP/TCP。P3 门控评估"只对 GET 用 RDMA（RustFS nixl 协议直写 /dev/shm 槽位），PUT 永远走 HTTP"。不确定态用 `deferred_release`，等待 `RUSTFS_NIXL_TRANSFER_TIMEOUT_SECS`（默认 60 s，nixl 文档 :43）加余量后释放。

### 8.2 RustFS 配置

```bash
# /etc/default/rustfs（1.1.0 默认构建；数值以 P0 实测为准）
RUSTFS_VOLUMES="http://stor01:9000/mnt/nvme{0...19}/rustfs"  # 单节点 20 盘；URL 形式便于将来扩池
RUSTFS_ERASURE_SET_DRIVE_COUNT=10            # 2 sets × 10；纠删集只能 2–16 盘，16+4 不可构造
RUSTFS_STORAGE_CLASS_STANDARD="EC:2"         # 8+2，容量 80%；初始化后不可改
RUSTFS_DURABILITY_MODE=strict                # 进程级保持 strict；KV 桶单独覆盖为 file-sync
RUSTFS_ERASURE_SHARD_BYTES=2097152           # 2 MiB shard → 16 MiB 块；20 MiB 对象约 2 个条带
RUSTFS_RUNTIME_WORKER_THREADS=64             # 默认 ≤16，大 PUT 的 MD5/EC 会在 worker 上排队
RUSTFS_OBJECT_DIRECT_IO_WRITE_ENABLE=true
RUSTFS_OBJECT_DATA_CACHE_FILL_ON_PUT=false
RUSTFS_OBJECT_ETAG_MD5_OFFLOAD_MIN_BYTES=8388608
RUSTFS_OBJECT_FILE_CACHE_RECLAIM_READ_ENABLE=false   # 保留读页缓存，热头部可直接从内存提供
RUSTFS_LOCKLESS_CACHE_BUCKETS=kv-llama31-70b,kv-dsv3 # 这些桶不得开版本、对象锁、配额、复制
MIMALLOC_ALLOW_THP=0
MIMALLOC_PURGE_DELAY=-1
```

桶初始化（admin API 路径见 durability-modes_1.1.0.md:187-197、nixl-s3-over-rdma.md:83；`curl --aws-sigv4` 的 service 名【待验证】）：

```bash
S3="aws --endpoint-url http://10.10.0.10:9000 s3api"; ADM=(--aws-sigv4 "aws:amz:us-east-1:s3" --user "$ADMIN_AK:$ADMIN_SK")
$S3 create-bucket --bucket kv-llama31-70b               # 每个模型一个桶；不开 versioning / Object Lock / quota
curl "${ADM[@]}" -X PUT http://10.10.0.10:9000/rustfs/admin/v3/bucket-durability/kv-llama31-70b -d '{"mode":"file-sync"}'
curl "${ADM[@]}" -X PUT http://10.10.0.10:9000/rustfs/admin/v3/bucket-etag/kv-llama31-70b -d '{"algorithm":"xxh3"}'
$S3 put-bucket-lifecycle-configuration --bucket kv-llama31-70b --lifecycle-configuration '{"Rules":[{"ID":"leak-guard",
  "Status":"Enabled","Filter":{"Prefix":"kv/"},"Expiration":{"Days":30},"AbortIncompleteMultipartUpload":{"DaysAfterInitiation":1}}]}'
```

**持久性**：进程级 strict，KV 桶覆盖为 file-sync。
- file-sync 会同步载荷和 xl.meta 的内容；掉电时只会让最近写入的名字消失（表现为 MISS），不会留下损坏的 xl.meta。
- relaxed 只适用于各节点位于独立供电域的多节点集群，单节点必须保持 strict（durability-modes_1.1.0.md:89-93）。损坏的 xl.meta 需要运维人工恢复（:134-146）；none 只用于一次性数据（:148-151）。
- RustFS 架构文档称 KV 桶是 relaxed 的目标用户（llm-serving.md:32），与上述规则冲突；本方案采用针对单节点的更具体规则。
- P0 对比 file-sync 与 strict：差异 <5% 就直接用 strict。

**版本**：钉住 RustFS 版本，升级前必须先过 P0 基准门禁。原因是 #10137（OPEN）：自 1.0.7 以来 GET 1 MiB 吞吐下降 46%〔吸收自 P4〕。

**备选拓扑**：如果 P0 发现锁竞争或跨 NUMA 抖动，就每个 NUMA 节点跑一个 RustFS 进程（各管 10 块盘、各用一个端口），客户端按键哈希选择 endpoint〔吸收自 P3〕。

### 8.3 主机与网络

```bash
# 两端（存储服务器 + GPU 节点）
ip link set dev <nic> mtu 9000; ethtool -G <nic> rx 8192 tx 8192; ethtool -L <nic> combined 32   # IRQ 绑 NIC 所在 NUMA
sysctl -w net.core.rmem_max=268435456 net.core.wmem_max=268435456 net.core.netdev_max_backlog=250000
sysctl -w net.ipv4.tcp_rmem="4096 131072 134217728" net.ipv4.tcp_wmem="4096 65536 134217728"
sysctl -w net.ipv4.tcp_slow_start_after_idle=0 net.ipv4.tcp_mtu_probing=1      # 长连接突发 GET 依赖前者
# 仅当交换机已配置 ECN 标记：sysctl -w net.ipv4.tcp_congestion_control=dctcp net.ipv4.tcp_ecn=1
ulimit -n 1048576; cpupower frequency-set -g performance; systemctl enable --now chronyd   # SigV4/生命周期依赖时钟
```

- **存储服务器**：
  - 每块盘单独一个 XFS（`noatime,inode64,logbsize=256k`），I/O 调度器设为 `none`；必须用带 PLP 的企业盘。
  - PCIe 通道约需 96 条（20 盘 × x4 + 网卡 x16）。
  - 网卡与 RustFS 放在同一 NUMA 节点。
- **交换机**：存储端口不超订。TCP 走有损队列，交换机已配标记时开 ECN/DCTCP。RDMA（P3）单独走一个无损优先级（PFC）。监控 TcpRetransSegs 以及 pause/CNP 计数。
- **GPU 节点**：
  - 引擎 8–12 个线程，绑在 NIC 所在 NUMA 节点上，避开 EngineCore 主线程和 GPU worker 的核；维持 32–64 条 keep-alive 连接。
  - `/dev/shm` 容量 ≥ `cpu_bytes_to_use`。
  - v0.35 Tiering 会同步 pin 住主层内存，就绪探针的超时要放宽。
- **扩容优先级**：
  1. 给存储服务器加网卡（2×100G 或 400G）。盘的读带宽约 130 GB/s，有 10 倍余量。
  2. RDMA，用来降 CPU。
  3. 第二台存储服务器，按命名空间分桶。

## 9. 性能模型与容量规划

```text
T_rec(L) = a·L + b·L²         a = 2·P_active/F_eff，b = c_attn/F_eff，F_eff = GPU数 × 989 TFLOPS × η
S = L·b_tok    TTFT_load = t_fixed + (Q+S)/B_share + S_gpu/B_h2d + T_tail    B* = S/(T_rec − t_fixed − S_gpu/B_h2d)
```

参数：`B_net = 11.5 GB/s`，`B_h2d = 25 GB/s`，`t_fixed = 0.05 s`。下表全部为模型估算，η、a、b 须在 P0 实测标定【待验证】。

| 模型（部署，η） | L | S | T_rec | T_s3（独占） | TTFT_load | B* | 可同时"TTFT 更优"的加载数 B_net/B* |
|---|---|---|---|---|---|---|---|
| 8B（1×H100，0.4） | 32K | 4.29 GB | 2.03 s | 0.37 s | 0.60 s | 2.4 GB/s | 4.8 |
| 70B（TP8 H100，0.35） | 32K | 10.74 GB | 2.16 s | 0.93 s | 1.04 s | 5.2 GB/s | 2.2 |
| 70B | 128K | 42.95 GB | 14.75 s | 3.73 s | 4.0 s | 3.0 GB/s | 3.9 |
| DSV3 MLA（8×H200，0.3） | 32K | 2.30 GB | 2.15 s | 0.20 s | 0.34 s | 1.15 GB/s | 10 |
| DSV3 | 64K | 4.61 GB | 6.55 s | 0.40 s | 0.63 s | 0.73 GB/s | 15.8 |

**舰队规划**（处理器共享近似）〔吸收自 P3〕
- 公式：链路利用率 `ρ = Σλ_i·S_i / C`；平均传输时间 `(S/C)/(1−ρ)`；可承载的加载率 `λ_max = ρC/S`；节省的 GPU 数 `λ·T_rec·G`。
- 70B/32K、ρ=0.5：λ_max 约 0.54 次/s，平均加载约 2.0 s，与重算持平——只省 GPU（约 9 卡），不省 TTFT。
- DSV3/32K、ρ=0.7：λ 约 3.5 次/s，平均加载约 0.8 s，远小于 2.15 s，约省 60 卡。
- 结论：MLA 和长上下文场景最划算；稠密模型的短中上下文要靠准入、FP8 KV（字节减半），或者扩网卡。

**舰队上限**：冷层能提供的 token 速率上限为 B_net/b_tok：8B 8.8 万 tok/s，70B 3.5 万，DSV3 16.4 万。按 32K 上下文折算，分别约等于 5.4 张 H100、2.3 个 8×H100 实例、10.7 个 8×H200 实例的预填充算力（随 η 变化）。

**容量与保留**
- 可用容量 = 153.6 TB × 0.8（2×(8+2)）× 0.85（HW）≈ 104 TB；可存 token 数：70B 3.2 亿，8B 8.0 亿，DSV3 14.8 亿。
- W=1.0 GB/s（1 DWPD 预算）时保留约 29 h；3 DWPD 时约 9.7 h。
- 满链路时的对象操作率：GET 约 550/s，PUT 约 48/s，DELETE ≈ PUT，远低于实测删除能力 341 obj/s。

**调度器开销**：每请求查找 L/C 个键；128K 上下文、C=64 时为 2048 个键，本层每键约 1–2 µs。

## 10. 可靠性与故障矩阵

| 故障 | 检测 | 推理侧行为 | 恢复 |
|---|---|---|---|
| vLLM 启动时 RustFS 或 kvcat 不可达 | 后台初始化失败 | vLLM 正常启动；熔断态下 lookup 返回 MISS、store 跳过（只有 `startup_probe:"fail"` 才阻止启动） | 后台退避重连，半开探测 |
| RustFS 变慢 | GET/PUT 时延；B_share 下降 | 读准入收紧；截止期触发部分成功；写按令牌桶和 EMA 丢弃 | 自动 |
| RustFS 宕机或挂死（SIGSTOP） | 错误率 >5% 或 p99 >2 s；截止期到达 | 熔断 30 s：MISS、跳过写；在途请求在 ≤D 内部分成功后重算 | 半开探测 |
| 404（GC、ILM、假阳性、滞后） | HTTP 状态码 | 已校验的键成功，其余重算；进入 absent 集合，**绝不重复晋升** | 上报 kvcat |
| 损坏、截断、0 字节、错 ns、parent 不符 | 读侧全部校验 | 视同 404；字节不会以可读状态留在主层 | kvcat 隔离删除；计数 >0 即告警 |
| lockless 竞写导致对象暂时不可读 | 503 或 quorum 错误 | MISS | 重写或 heal |
| kvcat 宕机 | 增量拉取失败 | 读照常（过滤器 + S3 快照 + 自写）；claim 降级；GC 暂停 | 超过 10 min 自动停写；重启后用快照加 LIST 对账 |
| 容量到达 EW | kvcat | 停写，读照常 | GC 回落 |
| 存储服务器掉电 | — | file-sync 下最近的对象名可能消失，表现为 MISS；不会出现损坏的 xl.meta | scanner/heal |
| 单个纠删集坏盘 ≤2 | RustFS heal | 无影响；超过 2 块时该集合的键 MISS | 换盘 |
| 主层满，晋升分配失败 | `PROMOTION_ALLOCATION_FAILURES` | 该键 MISS（v035 manager.py:852-856） | 调大 `cpu_bytes_to_use` |
| CPU→GPU DMA 失败 | `failed_recving` | 按 `kv_load_failure_policy=recompute` 重算 | — |
| 配置、描述符或 NONE_HASH 不一致 | 注册比对 | 该 ns MISS-only | 告警，修正配置 |
| 原地更新权重 | `drain_jobs` 栅栏 | epoch 确认前 MISS-only | 自动 |
| RDMA 被拒（P3） | 响应缺少 `x-amz-rdma-reply` | GET 回退为读 HTTP 体；PUT 从不走 RDMA | — |
| RDMA 结果不确定（P3） | 无回执 | GET 失败键带 `deferred_release`，≥60 s 加余量后释放 | drain 有界 |
| `reset_cache` 时有在途作业 | — | drain 有界：GET ≤5 s，PUT ≤20 s，RDMA ≤70 s | — |
| 实例崩溃 | 心跳 | PUT 原子可见，没有半截对象；claim 按 TTL 过期；未 publish 的对象由对账收编 | 无需处理 |
| tier 拖慢调度线程 | 方法时延直方图 | — | kill switch；必要时移除 tier 或切回内置 obj |

**原则**：预期内的故障一律转为 MISS 或事件；不变量被破坏时照常 assert（CODE_PRINCIPLES.md:94-104）。

## 11. 可观测性与运维

**指标**
- **vLLM 原生**（v035 tiering/base.py:53-80）：`vllm:kv_offload_tiering_{read,write}_{bytes,time}`、`chunk_queries/hits`、`promotion_latency_seconds`、`promotion/cascade_job_failures`、`promotion_allocation_failures`、`backpressure_*`、`deferred_release_*`。
- **本层**（`vllm:kv_offload_rustfs_*`，不声明 `tier` 标签）：
  - `requests_total{op,result}`、`request_seconds{op}`、`bytes_total{op}`、`inflight{op}`
  - `lookup_decisions_total{decision=hit|absent|admission|breaker|small|fenced}`、`store_admission_total{level,decision}`
  - `load_deadline_total`、`partial_keys_total`、`verify_fail_total{reason}`
  - `filter_keys`、`catalog_lag_seconds`、`breaker_state`、`load_pred_over_actual`、`method_seconds{method}`
- **kvcat**：水位、墓碑数、删除速率、孤儿数、`grace_violation_total`（必须为 0）、DWPD 消耗、Jain 公平指数、claim 冲突数。
- **RustFS 与主机**：RustFS 自带的 Prometheus 指标、`ethtool -S`（rx_discards、pause、CNP）、TcpRetransSegs、iostat、`nvme smart-log`。

**SLO**〔吸收自 P4〕

| 编号 | 目标 |
|---|---|
| S1 | 被服务的未校验字节为 0 |
| S2 | 冷命中 P99 TTFT ≤ 1.1 × 同长度重算 P99；违反时自动下调 γ |
| S3 | 链路利用率 <85% 时，promotion p99 ≤ 1.3·S/B_share + 100 ms |
| S4 | 冷层可用性 ≥99.5%（不是服务可用的前提） |
| S5 | 用量低于 HW 的时间占比 ≥99% |
| S6 | 月写入量 ≤ DWPD 预算 |

**告警**
- **P1 级（立即处理）**：校验失败 >0；描述符或 NONE_HASH 不符；用量 >92%；宽限违例 >0。
- **P2 级**：熔断打开超过 1 min；调度步 p99 比基线升高 >5%；S3 命中率 1 h 内下降 >30%；promotion p99 >3 s；用量 >85%；kvcat 滞后 >10 s；DWPD 7 日消耗 > 预算 × 1.2；链路利用率 >85% 持续 10 min；重传率 >0.1%。

**四级开关**〔吸收自 P5〕

| 级别 | 手段 | 生效时间 |
|---|---|---|
| 请求级 | 网关注入 `kv_load_tiers: []`（只用 GPU/CPU 命中，docs :26-53）、`max_load_tokens: 0`，或 `kvs3.class: "never"` | 秒级 |
| 实例级 | kvcat 的 `read_enabled/write_enabled`（经心跳下发，≤5 s）；kvcat 不可达时用本地开关文件 `/run/kvs3/disable`（引擎后台线程 1 s 轮询，调度线程零 I/O） | ≤5 s |
| 配置级 | 移除 `secondary_tiers`，或切回内置 obj | 重启（≤15 min） |
| 数据级 | 切换命名空间（改 `tenant_partition` 或 epoch），旧 ns 退役 | 重启 |

**运维手册**
- **RB-1 RustFS 宕机或挂死**：确认熔断已打开，必要时手动触发开关 → 修复 RustFS → 观察半开恢复。
- **RB-2 链路饱和**：调低 γ 或提高 `min_load_tokens` → 检查 kvcat 份额 → 规划扩网卡。
- **RB-3 容量**：加速 GC，退役旧 ns。
- **RB-4 疑似错误 KV**：全舰队注入 `kv_load_tiers: []` → 金丝雀比对 → 切换 ns。
- **RB-5 升级**：vLLM 升级用新 ns，先做金丝雀（固定探针 prompt 的贪心输出与重算一致才复用旧 ns）；RustFS 升级先过基准门禁，单节点停机窗口内全部重算。
- **RB-6 回滚演练**：四级开关逐级演练并计时。

## 12. 安全与多租户

- **访问控制**：
  - 存储网络单独划 VLAN/VRF。
  - 推理实例只授予 `kv/*` 的 Get/Put 和 `_ns/*`、`kvcat-meta/*` 的 Get，不授予 List 和 Delete。只有 kvcat 拥有 List/Delete，管理员账号单独设置。
  - 凭据文件权限 0600，定期轮换。
  - RustFS 发行包做 cosign 验签〔吸收自 P5〕。
- **租户隔离**：
  - 网关强制注入每租户的 `cache_salt`（HMAC 派生），并剥离客户端自带的值。块哈希因此从源头按租户区分，也防住了 TTFT 侧信道（prefix_caching.md:87-96）。
  - 禁用 `xxhash*` 哈希算法。
  - 需要强隔离的租户：独立实例、独立桶、独立凭据。
- **防投毒**：xxh3 只防损坏，防不了恶意替换。需要时启用 `kv-mac`，并把 kvcat 的写权限与 S3 写权限分开。
- **静态数据与传输**：KV 可近似反推出 prompt，应按 prompt 同级别保护。静态加密优先用 SED/LUKS；SSE-KMS 会消耗 CPU，并且在 RDMA 路径上失去零拷贝。可信存储网内用 HTTP + SigV4；合规要求加密传输时用 kTLS，并把 CPU 开销计入预算。

## 13. 实施路线图（团队约 3 人：Rust/vLLM 1.5，存储/SRE 1，QA/性能 0.5）

| 阶段 | 周 | 交付物 | 人周 | 验收 |
|---|---|---|---|---|
| P0 基线 | 1–2 | 存储服务器按 §8 部署；§15 的 G0 门槛基准；Day-1 键名冒烟测试；内置 obj 基线（必要时用 NormalizedObjTier）；为 3 个模型标定 a、b 与 S_i | 2.5 | G0 全部达标，或已形成扩网卡/仅 MLA 等书面决策；拿到基线 TTFT 和步时数据 |
| P1 MVP | 3–6 | `RustFSKVTier` + 引擎（HTTP、同步过滤器、SRPT、截止期与部分成功、读侧校验、活锁与截断修正、熔断、后台初始化、开关）；命名空间与描述符；写准入 L0–L3、L5 静态值；kvcat-lite（publish、增量、快照、register）；compat(v0.35)；指标；单元与契约测试。灰度：1 个实例 write → 1 个实例 read → 全部 readwrite〔吸收自 P5〕 | 9 | 跨实例命中；`VLLM_BATCH_INVARIANT=1` 下贪心输出 100% 一致（v035 P2P e2e 测试即用此开关，tests/v1/kv_offload/tiering/test_p2p_lifecycle_e2e.py:91）；故障注入下请求失败数为 0；RustFS 停机时 vLLM 能启动；调度步 p99 回归 <2%；单实例 GET ≥10 GB/s；链路空闲时 70B/32K 冷命中 TTFT ≤0.6× 重算；单轮清零缓冲区测试通过 |
| P2 共享治理 | 7–10 | kvcat 全量（claim、墓碑叶优先 GC、前沿计数、带宽与写份额、DWPD 令牌桶、注册与 epoch 栅栏）；网关插件；warm-up 工具；main 兼容与双版本 CI；降级括号探测（≤3 轮 × 16 HEAD，结果只按 key 存）〔吸收自 P3〕 | 7 | 72 h soak 容量始终在水位内；写入量 ≤ DWPD 预算，且比全写降低 ≥50%；8 实例争用下满足 S2；Jain ≥0.9；宽限违例为 0；杀掉 kvcat 不产生失败请求 |
| P4 加固 | 11–12 | 混沌测试、升级金丝雀、告警、运维手册 | 3 | §15 的演练全部通过 |
| P3 门控（可选） | 13–16 | RDMA GET（RustFS nixl）、kv-cache 桶引擎评估、排队期预取 | 5 | RDMA：吞吐不降，且客户端与 RustFS CPU 降低 ≥30%，混沌测试通过；预取：批满时 TTFT p50 改善 ≥15%。不达标则不上线 |

核心部分合计 21.5 人周，加上 P3 为 26.5 人周。

**Go/No-Go**：G0 中 GET 吞吐差距超过 30% 时，先查网络与对象大小。若仍不达标，在三个方向中选择：扩网卡、只对 MLA 和长上下文池启用冷层、加第二台存储服务器。

## 14. 风险登记

| # | 风险 | 可能性/影响 | 缓解 | 信号 |
|---|---|---|---|---|
| R1 | 单口 100G 饱和，稠密模型的加载不如重算 | 高/中 | 读准入、份额、会话亲和、FP8 KV、扩网卡 | `decision=admission` 占比 |
| R2 | tier API 继续破坏性演进 | 高/中 | compat、双版本 CI、锁定版本 | main nightly 失败 |
| R3 | NVMe 寿命或容量超支 | 中/高 | DWPD 令牌桶、二次命中、水位 GC | smart-log、用量 |
| R4 | 命名空间漏字段导致错误复用 | 低/极高 | 指纹 + 描述符注册 + NONE_HASH 核对 + 金丝雀 | 金丝雀偏差 |
| R5 | 原地更新权重后命中旧 KV | 中/极高 | epoch 栅栏，或禁止原地更新 | — |
| R6 | 原生指针写错槽位 | 低/高 | 边界检查、单轮清零缓冲区测试、fuzz、Miri | 校验失败 |
| R7 | RustFS 新版本回归或锁竞争 | 中/中 | 钉住版本、基准门禁、lockless 桶、大对象 | p99、SlowDown |
| R8 | kvcat 单点 | 中/低 | 不在关键路径；S3 快照；超时停写 | `catalog_lag` |
| R9 | 内置 obj 基线键名被拒 | 中/中（仅基线） | Day-1 冒烟测试、NormalizedObjTier、上游 PR | PUT 400、命中率为 0 |
| R10 | 多租户泄露 | 低/极高 | salt 注入与剥离、sha256_cbor、IAM、MAC | 审计日志 |

## 15. 测试与验证计划

**P0 基础设施门槛**〔吸收自 P3/P5〕

```bash
iperf3 -c 10.10.0.10 -P 8 -t 60 -Z            # ≥4 台客户端同时跑；加 -R 测反方向，再测双向
fio --name=r --filename=/dev/nvme0n1 --rw=read --bs=1m --iodepth=32 --ioengine=io_uring --direct=1 --runtime=60 --time_based
warp get   --host 10.10.0.10:9000 --bucket bench --obj.size 20MiB --objects 4000 --concurrent 16 --duration 3m --warp-client gpu0{1...4}
warp put   --host 10.10.0.10:9000 --bucket bench --obj.size 20MiB --concurrent 8 --duration 3m --warp-client gpu0{1...4}
warp mixed --host 10.10.0.10:9000 --bucket bench --obj.size 20MiB --get-distrib 70 --put-distrib 30 --concurrent 24
```

| 门槛 | 通过标准 |
|---|---|
| G0-1 TCP | 单向 ≥94 Gb/s；双向同时各 ≥90 Gb/s；重传 <0.01% |
| G0-2 NVMe | 单盘顺序读 ≥ 标称值的 90%；20 盘并发读 ≥100 GB/s |
| G0-3 GET（16–32 MiB） | 聚合 ≥10.5 GB/s；p99 ≤ 3×p50；0 错误 |
| G0-4 PUT | ≥5 GB/s 时 RustFS CPU <70%；并发 24 时无 SlowDown |
| G0-5 混合 70/30 | GET ≥9 GB/s 且 PUT ≥3 GB/s |
| G0-6 单流 GET | ≥1.5 GB/s（证明 2 MiB shard 生效） |
| G0-7 DELETE | 速率 ≥ 预期 PUT 对象速率的 1.5 倍 |
| G0-8 键名 | 经内置 obj 写入后执行 `aws s3 ls --recursive`，键中无 `//`、无前导 `/` |
| G0-9 A/B | lockless 开与关、file-sync 与 strict，比较 PUT/GET/HEAD 的 p99 |
| G0-10 挂死 | RustFS 被 SIGSTOP 时，受影响请求在 15 s 内完成重算，进程存活（基线 obj 可能做不到，需记录） |

**分层测试**
1. **单元与契约**：仿照 v035 tests/v1/kv_offload/tiering/test_obj_tier.py 的写法，用假引擎覆盖：
   - 截断单调；失败后不重复晋升（活锁回归测试）；main 上 `commit_hits` 复查。
   - `successful_keys` 是原键集合的子集；非晋升作业从不带 `deferred_release`。
   - `drain_jobs` 有界，且返回前所有事件已置位；`shutdown` 幂等；compat 两种形态都通过。

   再与真实的 `TieringOffloadingManager` 加 CPU 主层组合，跑 store→cascade→lookup→promotion→`reset_cache`，在 v0.35.0 和 main 上各跑一遍。
2. **引擎**：用假 S3 注入延迟、404、截断、0 字节、错误元数据、chunked 编码；单轮清零缓冲区测试；fuzz。
3. **正确性**：两个实例，A 写 B 读，贪心输出逐 token 比较（`VLLM_BATCH_INVARIANT=1` 下要求 100% 一致；常规模式 ≥99%，其余样本首个分歧 token 的 logprob 差 <1e-2）；不同 revision、dtype、TP、salt 之间命中数必须为 0；篡改字节、截断、替换为他键内容必须 100% 检出；GSM8K、RULER-32K 精度差异在噪声范围内。
4. **混沌**：tc netem（5/50 ms 延迟，0.1%/1% 丢包）、iptables 断连、kill -9 或 SIGSTOP RustFS 与 kvcat、写满盘、翻转对象字节、加载途中删除对象、权重更新（有栅栏与无栅栏）。通过标准：请求失败数为 0；TTFT ≤ (1+β)·T_rec；调度步 p99 升幅 ≤5%。
5. **性能**：用 `vllm bench serve` 跑多轮对话、共享长系统提示的 agent、RAG、32K–128K 长上下文四类负载，N 取 1/4/8/16。测 TTFT p50/p99、ITL、各层命中率、链路利用率、Jain 指数，并与 §9 的模型对比，偏差 >25% 时查找原因。
6. **Soak 与升级**：72 h、70% 负载，每小时注入一次故障；审计 GC 删除记录与访问记录，宽限违例必须为 0；演练 v0.35→main 升级与命名空间金丝雀。

## 附录 A：评审缺陷与被证伪论断的修正对照

| # | 问题（提出者） | 核实证据 | 修正（章节） |
|---|---|---|---|
| 1 | 查找决策缓存导致重复晋升活锁（J1、J3） | v035 tiering/manager.py:557-607,790-799；async_lookup.py:222-232 | 全局 absent 集合 + 按位置截断 + 作废已缓存的 HIT（§5.2，§3.5②） |
| 2 | 构造期探活失败即抛异常，存储宕机时无法重启舰队（J1、J2、J3） | main CODE_PRINCIPLES.md:96-97；ARCHITECTURE.md:83-85 | 构造期零 I/O；后台初始化；`startup_probe` 默认 warn（§3.2，§10） |
| 3 | 单节点用 none/relaxed 持久性（J1、J2、J3） | ext-P5/durability-modes_1.1.0.md:89-93,134-146,148-151 | 进程 strict + KV 桶 file-sync（§8.2） |
| 4 | "EC 16+4" 单纠删集（J1、J2、J3） | ext-P3/docs_operations_cluster-lifecycle-operations.md:21,59 | 2×10、EC:2，容量系数仍为 0.8（§8.2，§9） |
| 5 | 硬配额兜底（J3） | GitHub #9425（OPEN，标题已核实）；lockless_cache_1.1.0.rs:29-32 | 删除配额；靠水位 GC 加 ILM 兜底（§7.3） |
| 6 | PUT 作业带 `deferred_release` 会触发断言（J3） | v035 manager.py:646-649,591-592 | 只用于 RDMA GET 的失败键；PUT 永远 HTTP（§5.3，§8.1） |
| 7 | 遗漏 `RUSTFS_LOCKLESS_CACHE_BUCKETS`（J2、J3） | ext-P5/lockless_cache_1.1.0.rs:15-34 | 启用，并以 claim 防竞写（§8.2，§6.2） |
| 8 | P0 基线的 `prefix//` 键名（J2、J3） | v035 obj/manager.py:202；file_mapper.py:144；bucket_utils_1.1.0.rs:296-313,382-389 | 本层自建键；Day-1 冒烟测试；NormalizedObjTier（§4.4，§3.5⑥） |
| 9 | 原生指针串位风险（J3） | llm-serving.md:46 | 边界检查、先验头后写、单轮清零测试、fuzz（§3.5③） |
| 10 | `kv_load_failure_policy` 仍为默认 fail（J1、J2） | v035 config/kv_transfer.py:117-120 | 设为 recompute（§3.4） |
| 11 | 忽略 NVMe 寿命（J2） | 计算见 §6.3 | DWPD 令牌桶与 SLO S6 |
| 12 | 批满时没有排队期预取（J2） | P2src scheduler.py:1100-1121,1193-1205,2916-2931；v035 v1/base.py:687-697 | 写明机制；可选 `may_load_async` 子类与 warm-up（§5.6） |
| 13 | 自研面过大，23.5 人周（J1、J3） | — | kvcat 移植 P4 协议但不引入 Valkey；MVP 只做 kvcat-lite；核心 21.5 人周，可选项单列（§13） |
| 14 | 新发现：骨架先判 `cut` 再读缓存，main 的 `commit_hits` 复查会失败 | main manager.py:1023-1092,1322-1368 | 按位置截断（§5.2） |

## 附录 B：吸收的改进

- **P4**：
  - claim→PUT→publish，墓碑宽限删除，"仍为墓碑才 purge"（§7.2）
  - 描述符首写比对，`NONE_HASH` 指纹（§4.3）
  - 权重 epoch 栅栏（§7.4）
  - 后台初始化（§3.2）
  - `max_pending_bytes` 超限报 success/0 B（§6.2）
  - 截止期 `D=clamp(β·T_rec, …)`，部分成功时上报全部已校验键（§5.3）
  - 前沿二次命中准入（§6.2）
  - persist → REQUEST_LEVEL（§6.1）
  - 淘汰按类别次序（§7.3）
  - 链路加权 max-min 份额（§7.5）
  - SLO S1–S6 与 γ 自动调节（§11，§5.4）
  - 网关剥离与注入 `cache_salt`、warm-up（§7.5，§5.6）
  - 不开配额，钉住 RustFS 版本（#10137）（§7.3，§8.2）
- **P3**：
  - 2×10 EC:2、2 MiB shard、file-sync、XXH3 ETag、O_DIRECT 等参数（§8.2）
  - P0 数值门槛与命令（§15）
  - 前缀闭合写（§6.2）
  - 带上下文偏移的重算模型（§5.4）
  - 处理器共享规划模型（§9）
  - `Q_max = B_share × 1 s`（§5.3）
  - RDMA 只用于 GET（§8.1）
  - 构造期零 I/O，熔断参数（§3.4）
  - 每 NUMA 一个 RustFS 进程的备选拓扑（§8.2）
  - 降级括号探测（§13 P2）
  - 网络与交换机调优、chrony（§8.3）
- **P5**：
  - Day-1 键名冒烟测试与 NormalizedObjTier（§15 G0-8，§3.5⑥）
  - lockless 缓存桶（§8.2）
  - `startup_probe=warn`（§3.4）
  - write→read→readwrite 灰度阶梯（§13）
  - 四级开关、开关文件由后台线程轮询（§11）
  - 背压水位标定公式（§3.4）
  - DELETE 速率与挂死门槛（§15）
  - 凭据不进 JSON、cosign 验签（§3.4，§12）
  - 向上游提交 obj 层修复（§3.5⑥）
- **P2**：
  - DWPD 写预算与 smart-log 校准（§6.3）
  - 舰队级二次命中计数（§6.2）
  - parent 链校验与 keyed MAC（§4.4）
  - 识别排队期预取缺口，给出 `may_load_async` 方案（§5.6）
  - 自研连接器、逐层加载的量化门槛（§3.1-D）
  - 多 endpoint 配置、`tcp_slow_start_after_idle=0`（§3.4，§8.3）
  - `kvs3-lint` 启动校验（§3.5⑦）

## 附录 C：未采纳或保留的意见

- **评委意见全部成立**：附录 A 中各项经源码与上游页面核实，均无误判。唯一的保留是持久性一项：RustFS 架构文档确实称 KV 桶是 relaxed 的目标用户（llm-serving.md:32），P1 的选择并非无据；但运维文档给出的单节点规则更具体，所以采用 file-sync。
- **不引入 Valkey、Sentinel 与 kvctl 选主**（P4）：评委认为运维面过重。同样的协议放进单进程 kvcat 实现，故障时可降级。
- **不以小时级 TTL（FIFO）作主淘汰，不做随机分片紧急清理**（P3/P5）：FIFO 会让热头部过期；随机删除会破坏前缀单调性。CopyObject 续命的效果未验证。
- **不用 HEAD 逐键探测作为主查找路径**（P5/P3）：只在目录与快照都不可用时作为降级手段。
- **不做对冲 GET**（P2）：单条链路已饱和时只会加重排队（J2）。
- **不自建 hugetlbfs 主机池或自研连接器**（P2）：它们重复了原生 CPU 层，而且会在前向计算中等待网络；只保留门控立项规则。
- **调整 P1 的两个默认值**：`head_tokens_always` 从 8192 改为 0，因为 DWPD 预算有限，共享头部改由网关标注为 shared；对象从 8 MiB 改为 16–20 MiB，以匹配 RustFS 的 KV 负载画像，并兼顾删除速率。

## 附录 D：已核实事实索引

- **vLLM v0.35.0**：
  - tiering/base.py：45-50、53-80、165-168、186-192、228-233、247-461
  - tiering/manager.py：557-607、646-649、790-799、852-856、1069-1119、1150-1185、1292-1330
  - tiering/factory.py：20-35、61-97
  - tiering/backpressure.py：148-157、189-275
  - tiering/spec.py：338-343、410-413、633-658
  - tiering/obj/manager.py：202、212、237-255、329-334、414-445
  - tiering/p2p/manager.py：352-360
  - async_lookup.py：146-232
  - file_mapper.py：47-74、118-144
  - base.py：39-51、101-161、174-188
  - offloading/scheduler.py：442-472、1004-1018
  - offloading/state.py：236-244
  - offloading/config.py：181-192、244-255、272-277
  - store_triggers/on_compute.py：52-66
  - kv_connector/v1/base.py：579-612、687-697
  - config/kv_transfer.py：117-120
  - docs/features/kv_offloading_usage.md：26-53、133-159、161-196、273-288、336-344、505-523、533-554
- **v0.35.0 核心调度器副本**（P2src）：v1/core/sched/scheduler.py：1100-1121、1193-1205、1343-1355、2916-2931；config/scheduler.py：78-102。
- **main**：
  - ARCHITECTURE.md：54-85
  - CODE_PRINCIPLES.md：19-20、68-75、79-83、94-104、121-129
  - tiering/base.py：298-304、330-361、421-444
  - tiering/manager.py：533-535、738-800、918-1092、1322-1368、1440
  - base.py：106-142、232-246
- **RustFS**：
  - ext-P5：durability-modes_1.1.0.md、lockless_cache_1.1.0.rs、bucket_utils_1.1.0.rs
  - ext-P3：cluster-lifecycle-operations.md、erasure-shard-size.md、nixl-s3-over-rdma.md、hourly-lifecycle.md、scanner-runtime-controls.md
  - ext-P4：rustfs_s3-over-rdma-llm-serving.md、rustfs_kv-cache-buckets.md、rustfs_cuobject-s3-over-rdma.md
  - ext-P1：release_1.1.0.md、rustfs_Cargo_1.1.0.toml
  - ext-P5/pr_9307.json（删除 341 obj/s）
  - ext-P2/rustfs/s3-compatibility-matrix.md
  - https://github.com/rustfs/rustfs/issues/9425、/10137、/9250：2026-12-20 已核实均为 OPEN
- **NIXL**：ext/nixl_obj_README.md：75-90、333。
- **NONE_HASH**：ext-P4/vllm_v1_core_kv_cache_utils.py：88-157。

## 附录 E：【待验证】清单

1. aws-sdk-cpp/NIXL OBJ 是否会折叠 `//`。这决定 P0 基线是否需要 NormalizedObjTier（G0-8）。
2. lockless 桶上 `If-None-Match:*` 条件 PUT 与条件 DeleteObjects 的语义，以及删除吞吐。
3. file-sync 与 strict 在 16–20 MiB 对象上的吞吐差异；2 MiB shard 下每个在途 GET 的内存占用。
4. 自研引擎在单实例 HTTP 下能否达到 ≥10 GB/s 的 GET 吞吐（8–12 线程），以及 RustFS GET 响应是否总是定长体。
5. RustFS admin API 的 SigV4 service 名与签名方式（`curl --aws-sigv4` 的写法）。
6. RDMA 阶段：RDMA 响应是否携带 `x-amz-meta-*`；客户端 NIXL 1.6 与服务端 1.5.2 C++ API 之间的 UCX 互通；超大 `/dev/shm` 的注册耗时。
7. `KvS3OffloadingConnector` 子类：完整 vLLM 树中是否还有按连接器名称判断的逻辑；HOL 行为是否符合预期。
8. 网关 warm-up 请求的 `priority` 语义（需开启 `--scheduling-policy priority`）；DP 部署下的路由头。
9. 600 万对象规模下 RustFS 的 LIST/HEAD 性能，即 kvcat 重启对账所需时间。
10. `cpu.retain` KV hint（v035 cpu/hints.py:10-16）的请求侧传入方式；可用于会话保温，减少 S3 往返。

## 附录 F：主代理复核记录（2026-12-20）

**引用路径的上游出处**：`v035/` 是 GitHub vllm-project/vllm 的 tag v0.35.0；`main/` 是 vllm main 分支（2026-12-20 快照）；`ext-Pn/` 是 rustfs/rustfs 1.1.0 的 docs、源码片段与 issue/PR，以及 ai-dynamo/nixl 的 OBJ 插件 README。本地缓存位于临时目录，以上游为准。

**主代理对关键论断的独立抽查**（均成立）：

| 论断 | 核实结果 |
|---|---|
| `kv_load_failure_policy` 默认是 `fail` | v035 config/kv_transfer.py：`Literal["recompute","fail"] = "fail"` |
| 自定义 tier 拿不到 `failure_threshold` 默认值 | v035 tiering/backpressure.py：只有 `_STORAGE_TIER_TYPES={"fs","obj"}` 才设置；配置键 `backpressure.backpressure_cls/policy_cls` 见 tiering/factory.py:73-84 |
| 内置 obj 层生成 `prefix//…` 或以 `/` 开头的键 | v035 obj/manager.py:202 为 `f"{prefix}/"`，file_mapper.py:144 为 `f"{root_dir}/{…}"`；RustFS bucket_utils 拒绝含 `//`、以 `/` 开头的对象名 |
| RustFS 1.1.0 的 RDMA 与 kv-cache 引擎都不在默认构建里 | Cargo.toml：`default=["ftps","webdav","gcs"]`；`nixl`、`cuobject`、`bucket-engines` 均为可选 feature |
| RustFS 每台服务器的大 PUT 准入上限为 32 | s3-over-rdma-llm-serving.md:41,63 |
| MLA 自动单副本的条件 | v035 offloading/config.py:181-192 |
| 单个引擎的 worker 跨节点时，二级层不可用 | v035 tiering/spec.py:633 `_reject_workers_across_nodes` |
| v0.35 中 lookup 命中会立即晋升；main 改为 `commit_hits` | v035 tiering/manager.py:790-799 |
| `may_load_async` 钩子存在 | P2 副本 scheduler.py:2928，multi_connector.py:573 |
| #9425、#10137、#9250 仍为 OPEN | 已用 GitHub API 实时核对 |

**补充建议：把 RustFS `kv-cache` 桶引擎的评估提前到 P0，作为并行 spike（约 1 人周，不进关键路径）。**
- **为什么值得早看**：RustFS 1.1.0 合入了专为 LLM KV 缓存设计的 `kv-cache` 桶引擎（PR #9307，`--features bucket-engines`）。它的设计正好覆盖本方案里 kvcat 和 RustFS 调优要自研或绕开的部分（ext-P1/docs_architecture_kv-cache-buckets.md）：
  - 条目不切片、无 EC，每条带 CRC32C 校验，不一致即视为 MISS；
  - 同键重复写入直接成功（write-if-absent），没有锁；
  - 以 segment 为单位淘汰，自带高/低/紧急水位，支持按年龄过期，热前缀读时会被提升；
  - 支持按命名空间分配容量份额；
  - 提供前缀查询，以及基于 NIXL RDMA 的批量读写。
- **为什么暂不作主线**：
  - 需要自建 RustFS 二进制（`bucket-engines` 加 `nixl`）。
  - 高性能路径是 NIXL RDMA 批量操作，客户端要实现它的自定义协议；单键 GetObject/PutObject 在文档中只定位为调试和工具用途。
  - 该功能刚随 1.1.0（2026-12-18）发布，成熟度未经检验。
- **spike 若达标**：P2 阶段可以把 kvcat 的墓碑 GC、claim 去重和容量水位换成引擎内建能力，EC 的 1.25 倍写放大也随之消失。达标标准：单客户端批量读 ≥10 GB/s，故障注入下零错误 KV，淘汰期间读不报错。kvcat 只保留存在性快照（同步查找）和带宽、写份额。
- **spike 不达标**：维持本文主线，不受影响。

## 2026-12-22 评审整改修订（覆盖上文冲突条款）

- §5.2/§5.3/§5.4 失败上报规则：只有完整 200 的内容校验失败（len/ns/key/parent 之外的 xxh3/mac/len 等，但 parent 仅本地 MISS）与 404 NoSuchKey 才墓碑；截止期/取消/超时/5xx/传输错误/4xx 为瞬时或配置错误，不上报；kvcat 复核后生效。
- §6.2 L5 规则：写令牌不足只截断当前作业，不设置永久闭源标志。
- §drain/FINAL_PLAN:128/813：drain 等待 active_jobs==0，作业 deadline 有界；不再以 21 s 截断。
- §lockless/FINAL_PLAN:666：默认部署改用普通桶并移除 30 天 ILM；claim 失败默认不写（allow_unclaimed_writes=false）；claim 支持 release 与 TTL 覆盖作业。
- §配置：catalog_token_file、catalog_meta_bucket、allow_unclaimed_writes 为新增字段；https 配置在解析期拒绝；kvcat auth_token_file/admin_token_file 必配（insecure 仅测试）。
- 零拷贝：本轮落地 PUT 槽位切片直发与 GET body 预分配；GET 响应头预校验→直写槽位→流式 xxh3、二进制快照、批量 FFI 为后续项。
