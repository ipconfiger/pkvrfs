# 评审记录（多代理评审原始结论）

> 生成方式：5 个方案代理从不同角度并行调研并撰写方案 → 3 位独立评委各自通读全部方案、按统一加权标准打分（每份方案至少核验 3 条关键技术论断）→ 以最高分方案为骨架综合出最终方案 `FINAL_PLAN.md`。

> 权重：正确性 25% · 性能 20% · 多实例 15% · 可靠性 15% · 复杂度（越高越省事）15% · 可运维 10%。单项 0–10 分，加权总分 0–100。

## 总分榜

| 排名 | 方案 | J1 | J2 | J3 | 平均分(/100) | 正确性25% | 性能20% | 多实例15% | 可靠性15% | 复杂度15% | 可运维10% |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 | P1 原生分层卸载框架 + 自研 RustFS 二级层 | 76.5 | 76.3 | 76 | **76.3** | 7.8 | 8.3 | 8.5 | 7.3 | 5.5 | 8.2 |
| 2 | P4 多实例共享缓存系统与控制面 | 72.7 | 75.2 | 77.1 | **75** | 7.4 | 7.5 | 9.2 | 8.2 | 4.3 | 9 |
| 3 | P3 存储与网络 I/O 极致性能优先 | 71.8 | 74 | 78 | **74.6** | 7.5 | 8.2 | 6.6 | 7.6 | 6.8 | 8 |
| 4 | P5 务实落地：生态复用与风险优先 | 71.5 | 70 | 73.4 | **71.6** | 7.4 | 5.9 | 5.9 | 7.1 | 8.7 | 8.7 |
| 5 | P2 自研 KVConnector（完全掌控的分层流式加载） | 70.3 | 71.9 | 67.5 | **69.9** | 7.4 | 8.6 | 7.9 | 7.1 | 2.8 | 7.5 |


## 各方案原文

- **P1 原生分层卸载框架 + 自研 RustFS 二级层**：`proposals/P1-native-tiering.md` — vLLM itself is not modified. The plan uses vLLM's own OffloadingConnector with TieringOffloadingSpec (GPU↔CPU primary tier) and adds the RustFS cold tier as an out-of-tree SecondaryTierManager (RustFSKVTier), loaded through {"type","module_path"}. The Python s…
- **P2 自研 KVConnector（完全掌控的分层流式加载）**：`proposals/P2-custom-connector.md` — 自研 KVStreamConnector（KVConnectorBase_V1 + SupportsHMA，经 kv_connector_module_path 加载），由三部分组成。
1. 调度器进程内嵌 Rust 存储引擎（pyo3）：极简 HTTP/1.1 的 S3 客户端（Range GET 直接读进目标槽位）、由 Valkey Stream 同步的全局索引本地精确副本（µs 级同步查找）、作为 L2 的共享 pinned 主机池（hugetlbfs）、EDF I/O 调度、带宽看板、熔断。
2. work…
- **P3 存储与网络 I/O 极致性能优先**：`proposals/P3-storage-io-first.md` — 从物理瓶颈倒推设计。存储侧 20 块 NVMe 的读带宽约 130 GB/s，是单口 100GbE 有效带宽 C≈11.5 GB/s 的 11 倍，所以存储网卡的出口字节是全系统唯一的稀缺资源；其余设计都围绕“每字节换取最多 GPU 秒”展开。

集成上使用 vLLM v0.35.0 原生的 OffloadingConnector + TieringOffloadingSpec，CPU primary tier 作为所有 S3 读写的落地/源缓冲。Phase 1 直接用内置 obj 层（NIXL OBJ）上线；Ph…
- **P4 多实例共享缓存系统与控制面**：`proposals/P4-shared-cache-control-plane.md` — Keep vLLM v0.35.0's native OffloadingConnector + TieringOffloadingSpec for the GPU⇄CPU path. Plug RustFS in as an out-of-tree SecondaryTierManager (`kvs3.vllm_tier.SharedS3TierManager`, loaded via type + module_path; tiering/factory.py:62-145).

That tier wrap…
- **P5 务实落地：生态复用与风险优先**：`proposals/P5-pragmatic-reuse.md` — 主路径不自研传输栈，直接使用 vLLM v0.35.0 内置的 OffloadingConnector + TieringOffloadingSpec，层级为 GPU→CPU 主层（/dev/shm）→obj 二级层，经 NIXL OBJ 以标准 S3（HTTP/TCP、path-style）连接 RustFS 1.1.0。这样复用了以下现成能力：异步批量 HEAD 探测、按请求批量并发 GET 直写 pinned 主层、异步 DMA 进 HBM、EMA 背压、access_mode，以及请求级的 max_load…

## 评委总评

### J1 · vLLM 集成与正确性评审
- 排名：P1 > P4 > P3 > P5 > P2

Path prefixes: v035 = /tmp/claude-501/refsrc/vllm-v0.35.0 and main = /tmp/claude-501/refsrc/vllm-main; ext-P* are the downloaded RustFS and NIXL sources. All five proposals are unusually API-literate. Every config key used exists in v0.35.0, and none invents a vLLM API. The scores therefore turn on skeleton-level failure semantics, RustFS facts and cost.

Weighted totals: P1 ≈7.65, P4 ≈7.27, P3 ≈7.18, P5 ≈7.15, P2 ≈7.03.

P1 ranks first. It has the most precise v0.35/main contract mapping, a sound feature-detecting compat layer, per-request state keyed by req_id, and a synchronous filter lookup that saves a step and avoids HEAD storms. It also has the best admission and scheduling reasoning. It is held back by a real livelock (per-request HIT decisions never cleared after a failed load), fail-fast startup when storage is down, and none/relaxed durability advice.

P4 has the best multi-instance correctness design: leases, claim/publish, tombstone grace, a NONE_HASH fingerprint, and a weights-epoch fence for the documented fact that reset_cache keeps secondary tiers. But its data plane inherits the built-in obj tier's '//' keys, which RustFS 1.1.0 rejects, and it carries a very large operational surface.

P3 has the most accurate RustFS tuning, including file-sync durability and the 2 MiB shard size, plus benchmark gates. Its lookup skeleton crashes the scheduler with a KeyError when concurrent requests share a prefix, and its bracket probing contradicts its own TTL/random-shard eviction.

P5 is the safest to ship. It found the verified Day-1 '//' blocker and the lockless bucket setting, and its guard subclass is carefully correct. But it barely delivers pipelined loading or sharing intelligence, it depends on private members, and its MLA 8-copy claim is wrong.

P2 is technically accurate and the only design with true intra-request overlap. It costs the most and carries the largest upgrade risk: PIECEWISE CUDA graphs, network waits inside the forward pass, and single-KV-group failure handling.

Recommended synthesis for the final plan:
(1) Use P1's architecture: an out-of-tree SecondaryTierManager on TieringOffloadingSpec with P1's compat layer and req_id-keyed state. Invalidate per-request decisions and mark absent on any failed or partial promotion.
(2) Use P4's lease/claim/publish/tombstone protocol, either in Valkey or in P1's kvcat. Add P4's NONE_HASH-fingerprinted namespace, epoch fence, background init (never block startup on storage) and max_pending_bytes guard.
(3) Use P3's RustFS profile: file-sync, never relaxed/none on a single node; 2 MiB shard bytes; XXH3 ETag; O_DIRECT; the benchmark gates; RDMA for GET only, with deferred_release.
(4) Use P5's Day-1 key-name smoke test, built-in obj tier as baseline and fallback, the access_mode rollout ladder and four-level kill switches. Choose the lockless bucket or quotas, not both.
(5) Use P2's per-object integrity header with token echo and xxh3, the DWPD-derived write budget, second-hit admission, and its go/no-go gate before any custom connector.

Must-fix items common to several proposals:
- Tolerate AsyncLookupManager's shared per-key state: never index request-scoped probe metadata unguarded.
- Set failure_threshold explicitly for custom tier types.
- Set kv_load_failure_policy=recompute.
- Rely on automatic MLA replicated_layout; use canonical_layout only for mixed-TP GQA or TP=1 DP-attention engines.
- Keep RustFS erasure sets at 16 drives or fewer.

### J2 · 存储与性能评审
- 排名：P1 > P4 > P3 > P2 > P5

J2（存储与性能）结论：五份方案都正确认定硬瓶颈是存储端单口 100GbE。它实测可用约 11–11.5 GB/s，由全舰队共享，读写走全双工互不抢线。各方案都确认 RustFS 1.1.0 源码已含 S3-over-RDMA（#9394），但它不在默认构建和 GA 二进制里，成熟度也不足（#9250 仍 open，11-29 仍有失败记录）。官方数据显示，单链路上 RDMA 只省 CPU、不加带宽（GET 2.1–2.2 vs HTTP 1.9–2.3 GB/s）。各方案的盈亏模型可以复算：70B/32K 重算约 1.9–2.2 s，独占链路加载约 1.0–1.2 s，约 2 个实例同时加载即与重算持平；MLA 收益最大。没有发现物理上不可能的数字。

各方案的分差来自以下几点：
- (1) 查找时延与 RustFS 元数据压力：P1 的同步过滤器最好，其次是 P2 的本地精确副本、P4 的 Bloom 加 Valkey、P3 的括号探测；P5 每块一个 HEAD，最差。
- (2) 加载调度与准入：P1/P3/P4 有请求级 SRPT 和读准入。P2 有规划器、逐层切分和排队期预取，流水线最强但复杂度最高。P5 只有路由器闸门。
- (3) 容量与 GC：P1 叶优先、P4 租约加墓碑、P2 两阶段 LRU，都优于 P3/P5 按 mtime 的 FIFO TTL。
- (4) 写路径成本：P1/P3/P5 完全没算 NVMe DWPD。按各自的默认写速率，写入量为 1.8–2.5 DWPD，会超出读密集盘的规格。
- (5) 只有 P5 发现内置 obj 层生成的 `prefix//` 键名会被 RustFS 1.1.0 拒绝（vLLM 与 RustFS 两端都已核实，SDK 是否会折叠 `//` 尚待冒烟测试）。P1/P2/P3 的基线、以及 P4 的核心数据面都走这条路径。

推荐以 P1 为骨架：原生 Tiering、自研 RustFS 二级层、Rust 直写数据面、kvcat 目录、同步查找、SRPT、截止期准入、叶优先 GC。在此基础上嫁接：
- P4：租约、墓碑与 claim 协议，权重 epoch 栅栏，NONE_HASH 指纹，链路 max-min QoS，子任务截止期部分成功。
- P3：RustFS/内核调优、量化基准门槛、前缀闭合写、处理器共享规划模型、RDMA 仅用于 GET。
- P2：DWPD 写预算、舰队二次命中加 wip 去重、对象头完整性；逐层切分放到门控后的 Phase 4。
- P5：Day-1 键名冒烟测试、lockless 桶、startup_probe=warn、四级回滚。
同时必须把 P1 的启动 fail-fast 改为后台初始化、以熔断态启动。

### J3 · 生产架构与交付评审
- 排名：P3 > P4 > P1 > P5 > P2

Judged as an SRE / production architect. Weighted scores: P3 7.80, P4 7.71, P1 7.60, P5 7.34, P2 6.75. The top three are close.

P3 ranks first because it is the most operable "boring" design. It builds on the native TieringOffloadingSpec with an out-of-tree tier, uses S3 itself as the index, and tunes RustFS correctly and with evidence: 2×10 sets at EC:2, 2 MiB shards, XXH3 ETag, and file-sync durability, which is the only correct choice for a single node. Its P0 benchmark gates are concrete, and it restricts RDMA to GET. Its weaknesses are FIFO TTL eviction, thin governance, and the quota backstop.

P4 has the best multi-instance governance and found the most important production traps: secondary tiers survive weight updates, the RustFS quota-ledger bug (#9425), PYTHONHASHSEED overriding the NONE_HASH seed, and the #10137 regression. Its Valkey + kvctl + gateway footprint is heavy, and it unknowingly reproduces the 'prefix//' key names.

P1 is the best vLLM integration: synchronous filter lookup, a thorough compat layer, deadline admission, and leaf-first GC. It loses points for a re-promotion livelock in its sketch and for unsafe RustFS settings (hard quota; none/relaxed durability on a single node).

P5 is the safest and cheapest to ship. It uniquely caught the '//' key-name blocker and the lockless bucket, and has the best rollback and gates, but it under-delivers on pipelined loading and sharing. P2 has the best pipeline and integrity design, but bespoke CUDA and connector code with forward-pass stalls on network I/O carries the largest risk of blocking or corrupting inference for gains that its own model shows are mostly NIC-bound.

Cross-cutting facts verified against source or upstream:
- Do NOT enable a RustFS hard bucket quota on a churning KV bucket (#9425, open). P1, P2 and P3 recommend it.
- A single-node RustFS should use file-sync, not relaxed or none (durability-modes doc). P1, P4 and P5 recommend relaxed (P1 also none).
- The v0.35.0 obj tier emits 'prefix//…' keys, which RustFS rejects. Only P5 tested for this; it affects every built-in-obj baseline.
- RUSTFS_LOCKLESS_CACHE_BUCKETS exists in 1.1.0 and should be used.
- RustFS erasure sets are capped at 16 drives.
- RustFS S3-over-RDMA is in 1.1.0 source but only behind non-default features (nixl/cuobject). The tracking issue #9250 is still open, and cuObject code is compiled by no CI job. HTTP/TCP is the right default.

Recommended final plan:
- Base: P3's phased tier plan and RustFS/network tuning, using P5's lockless bucket and its day-1 smoke-test and rollback discipline.
- From P1: synchronous filter lookup, compat.py, deadline admission, write-admission tiers and leaf-first GC, all through a light, off-critical-path catalog.
- From P4: weight-epoch fence, namespace descriptor registration including NONE_HASH, gateway salt injection and stripping, background init, sub-job deadlines with partial success, and no quota.
- From P2: DWPD write budget and self-describing integrity metadata.
- A custom connector or layerwise loading only behind P2's measured gate.

## 逐方案评语

### P1 原生分层卸载框架 + 自研 RustFS 二级层

#### J1（vLLM 集成与正确性评审）— 加权 76.5

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 7.8 | 8.5 | 8.5 | 7 | 5.5 | 8.5 |

**优点**

- Most accurate v0.35.0 and main contract mapping of all five. compat.py uses feature detection rather than version checks. It covers: primary_kv_view vs parent_ctx; materialize() inside submit_load under the lock, reporting success=True when it returns False; JobResult.finished_at; OffloadingEvent req_context vs req_id+positions; get_prefix_keys. Every delta was checked against main.
- Keeps per-request tier state in its own dict keyed by req_id instead of ReqContext.set_state. This follows ARCHITECTURE 'Ownership' and survives main's frozen, call-scoped ReqContext.
- Lookup answers synchronously from a local existence filter (own writes plus catalog deltas). This saves at least one engine step compared with AsyncLookupManager's RETRY-then-flush, and avoids one HEAD per key (each HEAD is an EC quorum metadata read on RustFS).
- Gets several subtle points right: a custom tier type needs failure_threshold set explicitly; transfer_bytes=0 is ignored by the EMA; with offload_prompt_only=true the CHUNK_LEVEL policy skips prefix-hit chunks, so a previous turn's decode KV is never offloaded in multi-turn chat; MLA replicated_layout is enabled automatically, but TP=1 DP-attention engines need canonical_layout to share; sync_load_budget_bytes is per GPU.
- Schedules loads shortest-remaining-first per request, which suits all-or-nothing request promotion; reads are strictly ahead of writes; a deadline-aware load-vs-recompute check (ETA ≤ γ·T_prefill) decides each load; write admission has layers L0–L4, including a fleet token bucket and keeping per-instance PUT concurrency under RustFS's 32 large-PUT limit.
- Richest namespace: FileMapper run-config plus model_revision, hash algo, kv_cache_layout, worker_kv_bytes_per_block and format version, with an _ns manifest. Adds kvcat leaf-first GC with tombstone grace, plus IAM prefix scoping, HMAC and cache_salt.
- RDMA findings are accurate and gated to Phase 3. deferred_release is tied to RUSTFS_NIXL_TRANSFER_TIMEOUT_SECS, and the 0-byte PUT-on-decline hazard is handled.

**关键缺陷**

- Livelock in the skeleton. RustFSKVTier.lookup caches st.decided[key]=True per request, and get_finished_jobs never clears it (it only calls _eng.mark_absent). After a failed load (404 from GC, corruption, or a filter false positive at ~0.4% for a 9-bit fuse filter), the next step finds a primary MISS, the cached HIT, calls _initiate_promotion (v035 tiering/manager.py:798-799), gets the same 404, and repeats forever. Upstream fixed exactly this with AsyncLookupManager.mark_miss (v035 async_lookup.py:222-232, #49176). The design claim 'FP → 404 → MISS is safe' is therefore false as written.
- The constructor probes RustFS and raises on failure, so vLLM cannot start while storage is down. There is no degraded or background init (CODE_PRINCIPLES allows graceful degradation only through background init), and the failure matrix has no 'unreachable at startup' row. A shared cache tier should not gate fleet restarts.
- Recommends per-bucket durability none/relaxed on a single node, reasoning that checksums catch losses. The RustFS durability doc says single-node deployments must stay strict for relaxed, and that relaxed/none can leave zero-length or unreadable xl.meta requiring operator-led repair. That is an ops incident, not a MISS.
- Large custom surface: a Rust data-plane engine plus a bespoke kvcat catalog service (fuse-filter snapshots and deltas, demand sketch, GC), about 23.5 person-weeks. The capacity math assumes an EC 16+4 set of 20 drives, but RustFS allows at most 16 drives per set.
- kv_load_failure_policy stays at its default 'fail'. This only matters for CPU→GPU DMA load failures, but it should be 'recompute'.

**被证伪的论断**

- 'Caching one decision per (req,key) keeps lookup idempotent and safe; a false positive just turns into a MISS': refuted. The cached decision survives a failed promotion and the manager re-promotes it (v035 tiering/manager.py:557-607,798-799), whereas the built-in tier calls mark_miss to avoid exactly this livelock (v035 async_lookup.py:222-232).
- 'Bucket durability none/relaxed is fine for a single-node cache; checksums catch the loss': refuted by ext-P5/durability-modes_1.1.0.md:89-93 (single node must stay strict), :134-146 (corrupt xl.meta needs manual recovery) and :148-151 (none is for throwaway data).
- 'EC 16+4' as one 20-drive set: RustFS sets hold 2–16 drives (ext-P3/docs_operations_cluster-lifecycle-operations.md:21,59). The 1.25 overhead still holds with 2×(8+2).

**建议吸收**

- Copy compat.py as is: base_init_kwargs(primary_kv_view|parent_ctx), materialize() in submit_load (report success=True on False), job_result() that drops finished_at on v0.35, stored_event() (req_context vs req_id+positions), prefix_keys() using get_prefix_keys with a guarded fallback. Run CI on both v0.35.0 and main nightly, with contract tests modelled on tests/v1/kv_offload/tiering/test_obj_tier.py.
- Keep all per-request tier state in dict[req_id] and drop it in on_request_finished. Never use ReqContext.set_state.
- Synchronous filter-based lookup (HIT/MISS in the same step). On any failed or partial load, set decided[k]=False for the failed keys and cut=True for that request, and mark them absent in the filter.
- Namespace id = sha256(json(FileMapper.get_run_config() ∪ {model_revision, prefix_caching_hash_algo, kv_cache_layout, worker_kv_bytes_per_block, tier_format_version, tenant_partition}))[:16], plus a write-once _ns/<id>.json manifest checked at startup.
- Shortest-remaining-first scheduling of promotion jobs per request, with aging, reads strictly prioritised over writes, and a global cap on in-flight GETs; within a request fetch in prefix order and report successful_keys = longest loaded prefix.
- Read admission: ETA = (Q+S_hit)/B_share + t_fixed + S_hit/(TP·B_h2d) ≤ γ·T_prefill(L_hit), with min_load_tokens, and a throughput mode when GPUs are saturated.
- For multi-turn: offload_prompt_only=false, plus tier-side admission of decode-position chunks (get_offload_key_position(k) > num_prompt_tokens) only for session-class requests.
- Explicit tier backpressure: {backpressure_cls: EMABackpressureDetector, policy_cls: ThrottledDropPolicy, high_water_s, low_water_s, failure_threshold: 3}.
- Leaf-first GC over parent pointers, with tombstone grace longer than delta propagation plus get_timeout; ILM only as a long-TTL leak guard.

#### J2（存储与性能评审）— 加权 76.3

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 8 | 8 | 8.5 | 7.5 | 5.5 | 8 |

**优点**

- 原生 TieringOffloadingSpec + out-of-tree SecondaryTierManager + Rust/tokio 数据面（GET body 直写主层行、线程不碰 Python 对象、绑 NIC 所在 NUMA 核），vLLM 零改动；v0.35.0 与 main 的契约差异（parent_ctx、materialize、commit_hits、ReqContext、JobResult.finished_at、事件字段）逐项映射并用 compat.py 特性探测隔离。
- 同步查找：kvcat 下发 binary-fuse 过滤器（≈9 bit/键，1400 万键≈16 MB）+ 每 1 s 增量，lookup 当步给 HIT/MISS、不发 HEAD、不 RETRY，每个冷命中至少省 1 个调度步，同时免去 RustFS 每键 EC 元数据 quorum 读；假阳性只会 404→successful_keys→MISS。
- 正确识别 v0.35 中请求只有整个晋升作业完成才可调度，因此采用请求级 SRPT/EDF + 请求内前缀序 GET + 读严格优先于写 + 全局在途上限——这是单链路瓶颈下最小化平均 TTFT 的正确调度，而非按 chunk 公平交织。
- 截止期感知读准入 ETA=(Q+S_hit)/B_share+t_fixed+S_hit/(TP·B_h2d) ≤ γ·T_prefill，B* 与 B_net/B* 自洽；复算 70B/32K 2.16 s→1.04 s、DSV3/64K 6.55 s→0.63 s、舰队上限 B_net/b_tok 均无误。
- kvcat 叶优先 LRU（kv-parent 指针前缀树）+ 墓碑宽限 60 s + 水位 75/85/92 + 分级写准入 L0–L4；对象=主层一行，元数据 x-amz-meta(ns,key,len,xxh3,pos,parent)，读侧四重校验。
- RustFS RDMA 现状调研最扎实且有一手证据（Cargo features、#9394/#9563/#9307、#9250 评论原文、拒绝的 RDMA 空体 PUT 写成 0 字节对象、RDMA 不确定态用 deferred_release 并在 drain 内有界）。

**关键缺陷**

- 完全忽略 NVMe 寿命：自身算例 W=2.62 GB/s×1.25(EC)≈283 TB/天，在 20×7.68 TB 上≈1.8 DWPD，超过常见读密集盘 1 DWPD 规格；容量规划只算了保留时长 10.4 h。
- 构造期 probe 失败即抛异常（fail fast）：单台存储服务器宕机时整个舰队无法重启 vLLM，与自身 N1『任何存储故障只表现为 MISS』矛盾（P3/P4/P5 均改为后台初始化/熔断态启动）。
- 「EC 16+4（20 盘单纠删集）」在 RustFS 不可构造（纠删集 2–16 盘），20 盘只能 2×10；容量 0.8 系数因 8+2 相同碰巧不变。
- 连续流水线依赖『推迟请求被跳过、调度器继续看队列后面的请求』——已核实成立，但仅在 token 预算/运行槽未满时；批满时 OffloadingConnector 不覆写 may_load_async，等待队列请求的 S3 拉取不会启动，方案未讨论排队期预取。
- 未利用 RustFS 1.1.0 专为 KV 设计的 lockless cache bucket（#9250 明确 KV 负载受锁时间限制）；P0 基线用内置 obj（带 prefix）存在 `prefix//` 键名被 RustFS 拒绝的风险未识别；未设 kv_load_failure_policy=recompute（仅影响 CPU→GPU 失败路径，轻微）。

**被证伪的论断**

- 「EC 16+4」作为 20 盘单纠删集：RustFS 多盘纠删集为 2–16 盘、MAX_ERASURE_SET_DRIVE_COUNT=16（ext-P3/docs_operations_cluster-lifecycle-operations.md:21,59）；非承重，容量结论不变。

**建议吸收**

- 同步查找：kvcat 下发 binary-fuse 过滤器快照（~9 bit/键）+ 每 1 s 增量（adds/removes/admit_adds），落后过多返回 410 重拉快照；lookup 当步 HIT/MISS、永不 RETRY；GET 404 → successful_keys 截断已加载前缀 + 本地 mark_absent 并上报。
- 请求级 SRPT（剩余字节少者优先 + 老化防饿死）+ 请求内前缀序并发 GET + 读队列严格优先于写 + 全局 max_inflight_reads 上限；写并发 ≤⌊28/N⌋ 以守住 RustFS 每服务器 32 个大 PUT 准入。
- 读准入：首键决策 ETA=(Q+S_hit)/B_share+t_fixed+S_hit/(TP·B_h2d) ≤ γ·T_prefill(L_hit)，B_share=最近 1 s GET 吞吐 EMA（空闲时 B_net/活跃读者数，来自目录服务）；按 (req,key) 缓存决策、一旦截断后续键单调 MISS；prompt < min_load_tokens 直接 MISS。
- 叶优先 LRU GC：对象元数据带 kv-parent，目录服务只淘汰前缀树叶子；先下发 remove 增量，宽限 ≥ 增量传播 + get_timeout（60 s）后 DeleteObjects 每批 1000；水位 75/85/92，紧急水位关写只读。
- 对象体=主层一行、不加头（HTTP/RDMA 都能直写槽位），元数据 x-amz-meta-kv-fmt/ns/key/len/xxh3/pos/parent/writer；读侧 HTTP 200 + 长度 + ns/key 一致 + xxh3 四项全过才报成功，否则 MISS 并上报隔离。
- compat.py 以特性探测（dataclasses.fields、getattr）隔离 v0.35.0 与 main 差异，双版本 CI 跑契约测试；升级时用固定探针 prompt 做命名空间金丝雀。
- 长上下文选 chunk ≥64 token：每请求 lookup 键数 L/C 在 Python 中每键 2–5 µs，128K/C=32 首步 8–20 ms。

#### J3（生产架构与交付评审）— 加权 76

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 7.5 | 8.5 | 8.5 | 7.5 | 5.5 | 8 |

**优点**

- Best fit to the vLLM tier contract. It is a pure out-of-tree SecondaryTierManager (no subclassing of the obj tier). A feature-probing compat.py covers every v0.35.0→main drift: parent_ctx, materialize() inside submit_load, commit_hits, removal of ReqContext.set_state, event fields, JobResult.finished_at and the auto tier label. Dual-version CI is planned.
- Synchronous lookup from a local presence filter fed by catalog snapshot+deltas and own writes. It returns HIT in the same step with no RETRY and no per-key HEAD. A false positive only costs a 404, which becomes a MISS.
- Load-vs-recompute policy: deadline-aware read admission ETA=(Q+S)/B_share+t_fixed+S/(TP·B_h2d) ≤ γ·T_prefill. Per-request SRPT with prefix-ordered GETs, and successful_keys keeps the longest prefix on partial failure.
- Write admission L0–L4: global switch, per-request receives_stores, per-key dedup plus head_tokens_always plus second-hit from a demand sketch, token bucket, and PUT concurrency ≤⌊28/N⌋ (RustFS limit is 32 large PUTs per server). It correctly notes failure_threshold must be set explicitly for custom tier types.
- Catches that CHUNK_LEVEL skips prefix-hit chunks, so multi-turn decode KV is never offloaded under offload_prompt_only=true. Proposes a session-class fix.
- Light catalog (kvcat) kept off the critical path: snapshot to bucket, rebuild by LIST, auto write-disable if dead >10 min. Leaf-first LRU GC with tombstone grace. read/write kill switches without restart. The RDMA research is accurate and correctly gated.

**关键缺陷**

- Skeleton livelock: lookup() caches st.decided[key]=True per request. On a failed load, get_finished_jobs only calls _eng.mark_absent, so the same request HITs again, re-promotes and re-fails. This is the #49176 livelock that the built-in tier avoids with AsyncLookupManager.mark_miss.
- Two RustFS settings are wrong for this single-node server. It recommends a hard bucket quota as backstop; RustFS #9425 (open) shows a churning bucket gets refused as full and writes are serialized 17–21×. It also recommends durability 'none' or 'relaxed'; RustFS ops doc says single-node must stay strict, and a zero-length xl.meta needs operator-led cleanup.
- Phase 3 RDMA attaches deferred_release to any indeterminate job, including PUT (store) jobs. That trips the manager assert 'transfer_job.is_promotion or completed_job.deferred_release is None' (tiering/manager.py:647-649).
- Misses RUSTFS_LOCKLESS_CACHE_BUCKETS, although RustFS documents bucket-wide lock contention under KV load. The P0 baseline on the built-in obj tier also ignores the 'prefix//' key-name issue.
- A native Rust engine writes raw pointers into the shared primary mmap. A slot-offset bug would corrupt neighbouring chunks, and the per-object xxh3 check would not see it. The zeroed-buffer test they list is mandatory. Total cost is 23.5 person-weeks plus a new kvcat service.

**被证伪的论断**

- Claim: a hard bucket quota is a safe backstop ('超额时 PUT 失败，背压会处理'). Refuted by RustFS issue #9425 (OPEN): the quota ledger never credits deleted bytes, so a churning bucket is refused as full while nearly empty. A v1 quota also takes one ledger lock per write: 17–21× fewer PUT/s and 1.5–3% 503s (https://github.com/rustfs/rustfs/issues/9425).
- Claim: bucket durability 'none or relaxed' is fine because lost objects become MISS. Refuted by ext-P5/durability-modes_1.1.0.md:89-93: relaxed is only for multi-node clusters in independent power domains, and 'Single-node deployments must stay on strict'. Lines 134-146: a zero-length xl.meta is corruption needing operator-led recovery. Line 148: 'none' is for throwaway/benchmark data.
- Claim: an 'EC 16+4' 20-drive set. Refuted by https://docs.rustfs.com/installation/requirement/ec-configuration: erasure sets contain 2–16 drives. The capacity math still holds at about 0.8 with 2×(8+2).

**建议吸收**

- Write an own SecondaryTierManager (not an obj subclass) plus compat.py. Use base_init_kwargs(primary_kv_view|parent_ctx). Call job.materialize() at the top of submit_load; if it returns False, report success with no transfer. Drop finished_at on v0.35, branch stored_event on req_context vs req_id+positions, and never declare the 'tier' label. Run dual-version CI (v0.35.0 + main nightly).
- Synchronous lookup via a local filter (binary fuse/Bloom, catalog snapshot plus 1 s deltas plus own writes) returning HIT without RETRY. On load failure, also invalidate the per-request decision and call mark_miss for the failed keys.
- Read admission per request: ETA=(Q+S_hit)/B_share+t_fixed+S_hit/(TP·B_h2d) ≤ γ·T_prefill(L_hit), with γ≈1.2 and min_load_tokens=2048. Add a throughput mode for GPU saturation.
- Object = exactly one primary row with no header. Metadata x-amz-meta-{kv-fmt,kv-ns,kv-key,kv-len,kv-xxh3,kv-pos,kv-parent,kv-writer}. Verify 200, length, ns, key and xxh3 before reporting success.
- Namespace id = sha256(FileMapper.get_run_config() ∪ {model_revision, hash_algo, kv_cache_layout, worker_kv_bytes_per_block, tier_format_version, tenant_partition})[:16], plus a _ns/<id>.json manifest.
- Write admission L0–L4, with a per-instance token bucket W_fleet/N and PUT concurrency ≤⌊28/N⌋.
- Leaf-first LRU GC over parent pointers: 60 s tombstone grace, DeleteObjects in batches of 1000, watermarks 85/75/92. Keep the catalog off the critical path: S3 snapshot every 5 min, rebuild by LIST, auto write-off if it is dead >10 min.
- For session pools: offload_prompt_only=false, and admit decode blocks only for the session class (position > num_prompt_tokens).
- Add a tier-method latency histogram and alert when scheduler step p99 rises >5%. Test direct-to-slot writes in a single round into zeroed buffers.

### P2 自研 KVConnector（完全掌控的分层流式加载）

#### J1（vLLM 集成与正确性评审）— 加权 70.3

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 7.5 | 8.5 | 7.5 | 7.5 | 3 | 7.5 |

**优点**

- Every connector hook it relies on exists with the stated semantics: may_load_async with --max-num-inflight-kv-loads; requires_piecewise_for_cudagraph forcing PIECEWISE; get_block_ids_with_load_errors truncating to the first bad block and limited to one KV group; failed_recving; requires_kv_delivery=False; supports_transfer_polling. The main-branch deltas (KVLoadRange, failed_sync_recving, register_kv_caches(KVCacheViews)) are also identified correctly.
- The only proposal that overlaps loading with the same request's prefill. It fetches per-layer-group Range GETs and picks a split point x, and it starts loads for queued requests through may_load_async.
- Honest numbers: async streaming alone is only 1–24% faster than the native tier. It sets an explicit go/no-go gate (TTFT p50 ≥20% better, ITL p99 ≤5% worse), keeps a Plan B that ports the engine to a SecondaryTierManager, and ships the native Track A first as baseline and fallback.
- Best end-to-end integrity design: a header carrying ns digest, chunk and parent key, an echo of the token ids, per-cell xxh3 and an optional keyed BLAKE3 MAC. Only verified cells are copied to the GPU, and no DMA writes a block after it has been reported.
- Write governance: a global write budget derived from NVMe DWPD, fleet-level second-hit admission via Valkey INCR, a SET NX write-in-progress claim, If-None-Match:* (flagged as unverified), and ETag-conditional DeleteObjects GC with the required Content-MD5 or checksum.
- Enforces kv_load_failure_policy=recompute and sha256_cbor at startup.

**关键缺陷**

- Highest cost and upgrade risk. It needs a new experimental connector, a Rust S3 and host-pool engine, a C++/CUDA mover (scatter/gather kernels, staging ring, a cross-process cell-state protocol) and Valkey. It rebuilds the CPU tier, leases, backpressure, metrics and events that TieringOffloadingSpec already provides. About 24 person-weeks, plus 0.5–1 per vLLM minor upgrade, and main has already changed register_kv_caches and added the load-range APIs.
- Layerwise mode D makes the model-runner thread wait (with a deadline) inside the forward pass for layer-group events fed by S3, and forces PIECEWISE CUDA graphs for the whole instance. If the bandwidth estimate is wrong, every co-batched decode stalls up to the slack. Synchronous load failures can only be reported for single-KV-group models (ext-P2/v0.35.0/vllm/v1/core/sched/scheduler.py:4056-4065).
- The v1 scope drops cross-TP GQA sharing, LoRA, EAGLE/MTP lookahead and hybrid or multi-group models, all of which the native tier with canonical_layout already handles.
- The 1 GiB hugetlbfs host pool needs boot-time reservation and its own L2 eviction and lease logic, adding operational burden and duplicating the mature CPU-tier code.

**被证伪的论断**

- （无）

**建议吸收**

- Per-object header: magic, version, ns_digest[32], chunk_key, parent_key, n_tokens, per-cell xxh3, token_ids echo, optional keyed-BLAKE3 MAC. Reject on any mismatch, quarantine the key, and never let unverified bytes become readable in the primary tier.
- Fleet second-hit admission: INCR kvs:seen:{ns}:{key} with a 24h TTL; the writer that sees a count ≥2 persists. Use SET NX kvs:wip:{key} EX 30 before PUT. Admit client hints (store=always) for system prompts and RAG docs.
- Global write budget W_avg ≤ N_drv·Cap·DWPD/k_EC/86400·η, enforced by a Lua token bucket with a burst allowance.
- Ship the native Track A first and keep it as the instant rollback. Only build a custom connector if measured cold-hit TTFT p50 improves ≥20% with ITL p99 regression ≤5%.
- Refuse to start unless kv_load_failure_policy=recompute and the hash algo is sha256_cbor.
- Hedged GET when time-to-first-byte exceeds 2×p95, capped at 5% extra load; size objects at 16–64 MiB.
- Two-phase GC: a 'doom' event to all replicas, a 10-minute grace, then ETag-conditional DeleteObjects with Content-MD5.

#### J2（存储与性能评审）— 加权 71.9

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 7.6 | 8.8 | 8.2 | 7.4 | 3 | 7.4 |

**优点**

- 唯一真正实现请求内连续流水：cell 粒度 RustFS→pinned 主机池→GPU staging→分页 KV 五级流水，按 Little 定律维持在途（11 GB/s×30 ms≈80 个 4 MiB Range），②–④ 级被 S3 级完全掩盖。
- 规划器在 全量加载/切分/重算 间选优，『加载 [0,x) ∥ 计算 [x,n)』逐层重叠（Cake 思路）；按 §9.1 公式复算 70B·S1 k=1：N=1.17 s、KA=1.08 s、K*=0.79 s（x=23.6K）全部自洽。
- 坦诚说明纯异步流式只比原生快 1–24%（S3 是瓶颈），真正收益来自切分/规划/排队期预取；设 Phase 2 量化门槛（冷命中 TTFT p50 ≥20%、ITL p99 ≤5%），不达标移植为 SecondaryTierManager（Plan B），前期投入可复用。
- 排队期预取：may_load_async + --max-num-inflight-kv-loads 让批满时也能开始加载——已核实原生 OffloadingConnector 不覆写 may_load_async，这是原生方案流水线的真实缺口。
- 写路径由 NVMe DWPD 推出寿命预算（20×7.68 TB、1 DWPD、RRS ≈1.12 GB/s），舰队级二次命中（INCR seen）+ SET NX wip 去重 + If-None-Match。
- 完整性设计最强之一：对象头含 ns_digest/chunk_key/parent_key/token_ids 回显 + 每 cell xxh3 + 可选 keyed BLAKE3，能抓住键派生 bug 而不仅是位翻转；强制 kv_load_failure_policy=recompute。

**关键缺陷**

- 复杂度与风险最高：自研 KVConnector + Rust 引擎 + C++/CUDA 搬运器（scatter/gather 核）+ hugetlbfs 共享 pinned 池 + Valkey；P0–P3 约 24 人周、需 Rust/CUDA/vLLM 内核三类人才，每个 vLLM 小版本 0.5–1 人周适配，连接器 API 为实验性。
- 『比原生低 19–59%』对比的是无读准入的内置 obj 层；与带准入的原生自研层（P1/P3/P4）相比收益约 13–35%（如 70B·S1 k=4：1.69 s vs min(重算 1.94 s, N)=1.94 s），代价是 layerwise 强制 PIECEWISE CUDA Graph，decode ITL 影响未量化。
- 同步/逐层加载失败只能走 invalid_block_ids，v0.35.0 多 KV 组直接 RuntimeError（已核实），v1 只能支持单组模型；GQA v1 仅同 TP 共享。
- 在单条已饱和的 100G 链路上做对冲请求（首字节 >p95×2 重发）只会加重排队，尾延迟主要来自链路共享而非个别慢请求，价值有限。
- 未利用 RustFS lockless 桶 / kv-cache 桶引擎；Track A 基线（内置 obj + prefix）的 `prefix//` 键名被 RustFS 1.1.0 拒绝的风险未识别。

**被证伪的论断**

- （无）

**建议吸收**

- NVMe 寿命预算：W_avg ≤ N_drv·Cap·DWPD/(k_EC·86400)·η（20×7.68 TB、1 DWPD、η=0.7 ≈1.1 GB/s），全局令牌桶执行（长期速率 + ~2 TB 突发），用 nvme smart-log data_units_written 实时折算 DWPD 并告警。
- 舰队级二次命中：每算出一个 chunk 对目录做 INCR seen:{ns}:{key}（TTL 24h），≥2 才持久化，客户端提示（系统提示/RAG 文档）直接写；写前 SET NX wip:{key} EX 30 宣告写意图，避免多实例并发上传同一前缀。
- 保留代价模型 J_rc / J_async（λ 由 GPU 排队长度换算、t_tok 每步在线标定、B_eff 来自带宽看板），先在原生二级层里做『全量加载 vs 重算』；『加载 [0,x) ∥ 计算 [x,n)』逐层切分作为 Phase 4 门控实验（需自研连接器 + PIECEWISE）。
- 对象头完整性：ns_digest、chunk_key、parent_key（须等于上一 chunk 键）、token_ids 回显 + 每 cell xxh3，可选按租户密钥的 keyed BLAKE3 防投毒；任何不符按 MISS 并隔离键。
- 带宽看板：各实例每 100 ms 上报带截止期的在途需求（TTL 2 s），本地做 max-min 公平得到 B_eff 作为准入输入与在途上限，看板不可用退化为 B_nic/N_active。
- 先上 Track A（原生 Tiering+obj）作为基线与回退，自研路径以量化门槛决定是否切换。
- 客户端：tcp_slow_start_after_idle=0（长连接突发 GET 关键）、SigV4 UNSIGNED-PAYLOAD、支持多 endpoint IP 以便将来存储端加网卡。

#### J3（生产架构与交付评审）— 加权 67.5

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 7 | 8.5 | 8 | 6.5 | 2.5 | 7.5 |

**优点**

- The most advanced continuous pipeline: cell-granular S3→host→GPU staging→paged KV with no whole-request barrier. Layerwise overlap with the request's own prefill, and a planner choosing full async load, L2 sync, layerwise split or recompute from NIC share and GPU cost.
- Correct connector-level facts: may_load_async plus --max-num-inflight-kv-loads (queue-time loading), block-level failure limited to a single KV group, PIECEWISE forcing, MultiConnector first-hit behaviour, sync loads blocking the CPU in OffloadingConnector.
- Strongest integrity: object header with ns_digest, chunk_key, parent_key, token_ids echo (catches key-derivation bugs), per-cell xxh3 and an optional keyed BLAKE3 MAC. Only verified cells reach the GPU.
- Honest self-assessment: async streaming alone is only 1–24% better than native under the NIC bottleneck. Ships the native tier first (Track A) and sets an explicit Phase-2 gate (TTFT p50 ≥20% better, ITL p99 ≤5% worse) with Plan B (port engine, format and index into a SecondaryTierManager).
- Write budget derived from NVMe DWPD. Fleet second-hit admission via INCR, SET NX wip for in-flight dedup, If-None-Match with 412 treated as success (flagged unverified). Hedged GETs, bandwidth board with max-min share.

**关键缺陷**

- Replaces the native OffloadingConnector entirely: own L2 pool, D2H/H2D movers and custom CUDA scatter/gather writing into paged KV. A bug can corrupt other requests' GPU KV, the largest blast radius of all five. About 24 person-weeks needing Rust+CUDA+vLLM-internals skills, plus 0.5–1 person-week per minor vLLM version on an experimental API.
- Mode D makes the forward pass wait on S3 Range GETs under per-layer deadlines. That stalls the whole batch (ITL of co-batched decodes) and forces PIECEWISE CUDA graphs. The degraded path relies on invalid_block_ids truncation, which is single-KV-group only (RuntimeError otherwise) and has async-scheduling races they themselves rate medium/high.
- The payoff hinges on the riskiest mode. v1 excludes hybrid/multi-group models, LoRA, EAGLE/MTP lookahead and cross-TP GQA.
- Recommends a RustFS hard bucket quota as backstop, which the open #9425 refutes. Adds a Valkey dependency for the index, second-hit counters and token buckets.

**被证伪的论断**

- Claim: Bucket Quota as a hard cap backstop. RustFS #9425 (OPEN) shows the quota ledger never credits deletes, so a churning bucket is refused as full, and quota writes are serialized 17–21× (https://github.com/rustfs/rustfs/issues/9425).

**建议吸收**

- Load-vs-recompute planner concept for a tier implementation: choose recompute, full load, or partial load with deadline truncation from measured bandwidth share. Expressed as successful_keys of the loaded prefix at the deadline (progressive prefix load).
- Self-describing objects: ns_digest, chunk_key, parent_key, optional token_ids echo, per-cell xxh3 and an optional per-tenant keyed BLAKE3 MAC (as user metadata or a 4 KiB header).
- Global write budget W_avg ≤ N_drv·Cap·DWPD/k_EC/86400·η, enforced by a fleet token bucket. Also track the DWPD burn rate from nvme smart-log data_units_written.
- Fleet dedup and admission: INCR seen:{ns}:{key} with 24 h TTL (admit on second sighting); SET NX wip:{key} EX 30 to avoid concurrent duplicate uploads; If-None-Match:* with 412 treated as success, after a P0 check that RustFS supports it.
- Hedged GETs when first byte exceeds 2×p95, capped at 5% extra load. Set tcp_slow_start_after_idle=0 on both ends.
- Startup validation: refuse kv_load_failure_policy≠recompute, a hash algo other than sha256_cbor, and unsupported multi-group models.
- Keep the custom connector strictly behind a measured gate (TTFT p50 ≥20%, ITL p99 ≤5%). Export kvs_layer_wait_seconds and a planner predicted/actual ratio.

### P3 存储与网络 I/O 极致性能优先

#### J1（vLLM 集成与正确性评审）— 加权 71.8

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 6.8 | 8 | 6.5 | 7 | 7 | 8 |

**优点**

- Best storage and network engineering, consistent with the RustFS docs. RUSTFS_ERASURE_SHARD_BYTES=2 MiB (16 MiB stripe on 8+2) to fix per-stripe-latency-bound single-stream GETs. Per-bucket file-sync durability, correctly rejecting relaxed/none on a single node. XXH3 ETag, O_DIRECT writes, fill-on-put off, 64 runtime workers, lifecycle lag from the scanner, the 32 large-PUT admission limit, NUMA and PCIe lane budgeting, DCTCP/ECN.
- Benchmark gates with numeric pass/fail thresholds (iperf3, fio, warp get/put/stat/mixed, elbencho, single-stream GET ≥1.5 GB/s) before any code is written.
- Correct v0.35 constraints: async_init is ignored by Tiering, store_threshold≥2 is rejected, the obj startup probe blocks vLLM start, and RETRY does not stop the prefix scan. Sets kv_load_failure_policy=recompute and keeps credentials out of the JSON.
- No network I/O in the constructor, MISS while not ready, and a circuit breaker. RDMA is used only for GET, avoiding the 0-byte poisoned object a declined empty-body RDMA PUT creates, with deferred_release for indeterminate GETs.
- Prefix-closed writes with a per-request write frontier. Skips the PUT for keys already seen present during lookup, including loads rejected by admission, so it never re-uploads a rejected-and-recomputed prefix. Shortest-remaining-first GET queue and cluster utilisation/λ_max modelling.

**关键缺陷**

- Skeleton crash. lookup() does self._lookup.probe[ctx.req_id], but AsyncLookupManager shares lookup state per key across requests: an existing state only gains the req_id and gets no batch entry (v035 async_lookup.py:146-167). A request whose prefix keys were probed by another request has no probe entry, so it raises KeyError on the scheduler thread and EngineCore dies. This is the common case of concurrent requests sharing a system prompt. Admission inputs are also computed from partial batches.
- Bracket probing assumes the stored prefix is monotone, but P3's own eviction breaks that: hourly lifecycle expires by LastModified, so heads written first expire first, and emergency cleanup deletes random hash shards. Loads stay safe through 404 → partial success, but the HEAD savings and hit rate degrade, and without an index the eviction is FIFO-like and drops hot shared heads.
- Phase 1 runs the built-in obj tier with a prefix, which produces 'prefix//model_digest' keys (v035 obj/manager.py:202 + file_mapper.py:144). RustFS 1.1.0 rejects any object name containing '//' (ext-P5/bucket_utils_1.1.0.rs:296-313) unless the aws-sdk-cpp client collapses the slashes. Not flagged.
- The Phase 2 backpressure config omits failure_threshold, which is not auto-filled for a custom type, so store failures never raise pressure. It relies on ReqContext.set_state/get_state, which main removed.

**被证伪的论断**

- 'The stored prefix is monotone, guaranteed by prefix-closed writes and suffix-first eviction': P3's eviction is a LastModified TTL plus random shard deletion, not suffix-first (ext-P3/docs_operations_hourly-lifecycle.md:3; proposal §7.3), so holes and expired heads occur.
- The implicit premise that each request's keys reach batch_lookup under its own req_id (needed for probe[req_id]) is false: lookup state is per key, not per request (v035 async_lookup.py:97-99,146-167).

**建议吸收**

- RustFS profile: 2 sets × 10 drives, STANDARD EC:2 (8+2), RUSTFS_ERASURE_SHARD_BYTES=2097152, per-bucket durability file-sync (never relaxed/none on a single node), bucket XXH3 ETag, RUSTFS_RUNTIME_WORKER_THREADS=64, OBJECT_DIRECT_IO_WRITE_ENABLE=true, OBJECT_DATA_CACHE_FILL_ON_PUT=false, ETAG_MD5_OFFLOAD_MIN_BYTES=8388608, MIMALLOC_ALLOW_THP=0, MIMALLOC_PURGE_DELAY=-1, scanner speed fast. Never use EC:0.
- Phase 0 gate table: iperf3 ≥94 Gb/s each way; warp GET 32 MiB ≥10.5 GB/s with p99 ≤3×p50; PUT ≥5 GB/s at <70% RustFS CPU; HEAD ≥20k/s; single-stream GET ≥1.5 GB/s.
- Prefix-closed writes: write chunk p only if p-1 is stored or known present; once one chunk is dropped, drop all later chunks of that request; under throttling keep the lowest positions.
- Dedup: skip the PUT for any key found present during lookup, including loads rejected by admission.
- Galloping (bracket) existence probe, at most 3 rounds × 16 parallel HEADs, as a fallback when no index exists. Store probe results per key, not per req_id.
- Do no network I/O in tier __init__; connect and register in a native background thread and return MISS until ready.
- RDMA phase: GET only over RustFS nixl, PUT stays HTTP; for an indeterminate GET return deferred_release and set it after the server transfer timeout.

#### J2（存储与性能评审）— 加权 74

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 7.6 | 8.2 | 6.3 | 7.8 | 6.3 | 8 |

**优点**

- 存储/网络工程最扎实：2×10 盘 EC 8+2（或 RRS EC:1，禁用 EC:0）、RUSTFS_ERASURE_SHARD_BYTES=2 MiB（16 MiB 条带，避开默认 1 MiB 块的逐条带时延瓶颈——已核实）、worker 64、O_DIRECT 写、关 fill-on-put、XXH3 ETag、单节点用 file-sync 而非 relaxed、PCIe lane/NUMA 预算、DCTCP/ECN、写方向 incast 控制。
- P0 量化门槛最完整且附命令：iperf3 ≥94 Gb/s、warp GET 32 MiB ≥10.5 GB/s 且 p99 ≤3×p50、PUT ≥5 GB/s 且 RustFS CPU<70%、mixed 70/30、HEAD ≥2 万/s、单流 GET ≥1.5 GB/s（验证 shard 设置生效）。
- 处理器共享链路模型：平均传输 (S/C)/(1−ρ)、λ_max=ρC/S、节省 GPU=λ·T_rec·G、价值密度 V；正确揭示 70B/32K 在 ρ=0.5 时加载≈重算，只省 GPU 不省 TTFT，可直接用于网卡扩容论证。
- 写路径：前缀闭合写（前驱存在才写、丢一个即丢同请求后续）、HEAD-before-PUT、lookup 已知存在（含被准入拒绝转重算的）不再上传，避免『拒绝加载→重算→再上传』浪费写带宽。
- RDMA 只用于 GET（拒绝的 RDMA 空体 PUT 会写 0 字节毒对象），超时用 deferred_release；构造期不做网络 I/O，存储不可达不阻止 vLLM 启动。
- 括号探测：≤3 轮×16 并发 HEAD，70B/32K 每请求 HEAD 从 256 降到 ≤48，与前缀长度无关。

**关键缺陷**

- 无 NVMe 寿命预算：默认 W_total=3 GB/s×1.25(EC)≈324 TB/天≈2.1 DWPD（20×7.68 TB），只算了周转时间。
- 无全局索引，容量管理靠按 mtime 的小时级 TTL（FIFO：最热的共享头部最先过期）+ 紧急时按哈希分片随机整片删除（在几乎所有链上制造空洞），与括号探测依赖的『S3 中前缀单调』前提冲突——结果安全（404→部分成功），但准入会基于高估的 n 批准加载。
- 异步括号探测使每个冷命中至少多 1 个调度步（RETRY→下一步 HIT），相对同步过滤器方案更慢。
- 事实错误：『1.1.0 GA 的发布说明没有提到 RDMA』——1.1.0 release body 列有 #9394（非承重）。
- 代码骨架缺陷：若一个请求的键已全部被其他请求的探测解析（本请求无 batch），lookup 中 `self._lookup.probe[ctx.req_id]` 会在调度线程 KeyError；Phase 1 内置 obj（带 prefix）的 `prefix//` 键名风险未识别。

**被证伪的论断**

- 『1.1.0 GA 的发布说明没有提到 RDMA』：ext-P1/release_1.1.0.md:123 『feat: S3-over-RDMA with NIXL and cuObject transports … #9394』（GitHub 1.1.0 release body 同样包含）；非承重——GA 资产确实只有默认构建。

**建议吸收**

- RustFS 部署基线：每盘独立 XFS（noatime, 4Kn, 调度器 none）、2×10 盘、EC 8+2（缓存可用 RRS EC:1，禁 EC:0）、RUSTFS_ERASURE_SHARD_BYTES=2097152、RUSTFS_RUNTIME_WORKER_THREADS=64、RUSTFS_OBJECT_DIRECT_IO_WRITE_ENABLE=true、RUSTFS_OBJECT_DATA_CACHE_FILL_ON_PUT=false、RUSTFS_OBJECT_ETAG_MD5_OFFLOAD_MIN_BYTES=8388608、MIMALLOC_ALLOW_THP=0、MIMALLOC_PURGE_DELAY=-1、桶级 XXH3 ETag、单节点 file-sync。
- 照搬 §15.1 的基准命令与通过门槛（iperf3 双向、ib_write_bw、fio、warp get/put/stat/mixed、elbencho、单流 GET）作为 Phase 0 准入，不达标不进 Phase 1。
- 用处理器共享模型做舰队规划与准入 α 调参：平均加载 (S/C)/(1−ρ)+开销，λ_max=ρC/S，节省 GPU=λ·T_rec·G；目标链路利用率 ρ≤0.5–0.7。
- 前缀闭合写：只在前驱已写/已知存在时写位置 p，限流丢弃某 chunk 后同请求后续全丢，按位置从小到大保留；lookup 已知存在（含准入拒绝）的键不再 PUT。
- 每实例在途字节上限 Q_max=B̂×1 s；单请求在途对象 <4 个时把 ≥32 MiB 对象按条带边界拆成 Range GET；GET 时边收边算 xxh3、直接 recv 到槽位。
- RDMA 只用于 GET、PUT 保持 HTTP；RDMA 超时/失败用 JobResult.deferred_release 推迟槽位回收，直到超过服务端传输超时。
- 网络：MTU 9000、tcp_slow_start_after_idle=0、交换机支持时 ECN+DCTCP、TCP 走有损队列 RDMA 走无损优先级、监控 TcpRetransSegs；目录服务不可用时以括号探测（≤3 轮×16 HEAD）作为降级查找。

#### J3（生产架构与交付评审）— 加权 78

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 8 | 8.5 | 7 | 8 | 7 | 8 |

**优点**

- Treats the storage NIC's egress bytes as the only scarce resource and backs the RustFS tuning with RustFS docs. 20 drives as 2×10 sets with STANDARD EC:2 (the default would be EC:4). RUSTFS_ERASURE_SHARD_BYTES=2 MiB, because single-stream GET is stripe-latency bound. XXH3 ETag, O_DIRECT writes, more worker threads, MIMALLOC settings, scanner tuning, PLP NVMe, PCIe-lane and NUMA budget, DCTCP/ECN only with switch support.
- The only proposal that gets durability right for a single node: process strict, KV bucket overridden to file-sync. It explicitly rejects relaxed/none because of corrupt-xl.meta manual cleanup.
- Concrete P0 benchmark gates with commands and pass/fail thresholds: iperf3, ib_write_bw, fio, warp get/put/stat/mixed, elbencho, single-stream GET ≥1.5 GB/s.
- Low-ops architecture: S3 is the index, no central service. Bracket probing (≤3 rounds × 16 HEAD) needs only ~48 HEAD per 70B/32K request versus 256. Bandwidth-aware admission, SRPT, prefix-closed writes, HEAD-before-PUT dedup, token bucket.
- Constructor does no network I/O (not ready ⇒ MISS). Circuit breaker. RDMA restricted to GET with deferred_release, because a declined empty-body RDMA PUT writes a 0-byte poison object.
- Phased: built-in obj first, then the out-of-tree tier with a Rust mover. About 15 person-weeks core is plausible. Cluster-level queueing model (ρ, λ_max, GPUs saved).

**关键缺陷**

- Recommends a RustFS hard bucket quota as a GC backstop. #9425 (open) means a churning KV bucket is eventually refused as full and PUT throughput collapses 17–21×, which silently stops the dump path.
- Eviction is FIFO TTL on LastModified, so hot shared heads expire and are re-prefilled every TTL; the CopyObject refresh is unverified. Emergency purge deletes random hash shards. There is no global LRU or index, and per-tenant capacity governance is thin.
- Phase-1 built-in obj with a prefix produces 'prefix//model_digest/…' keys (obj/manager.py:202 + file_mapper.py:144), which RustFS 1.1.0 rejects unless the SDK collapses '//'. Not flagged.
- The store JobResult is always success=True, so vLLM backpressure failure_threshold never fires and protection relies solely on the mover breaker. The tier uses ctx.set_state, which is removed on main (only a compat file is promised).

**被证伪的论断**

- Claim: '兜底：硬配额（Bucket Quota）… 超额只会导致写失败…不影响推理' (a hard quota as a harmless backstop). RustFS #9425 (OPEN): the ledger never credits deleted bytes, so a churning bucket is refused as full while nearly empty, and v1 quota serializes every write (17–21× fewer PUT/s, 503s) (https://github.com/rustfs/rustfs/issues/9425).

**建议吸收**

- RustFS config for 20 NVMe: RUSTFS_ERASURE_SET_DRIVE_COUNT=10, STANDARD EC:2, RUSTFS_ERASURE_SHARD_BYTES=2097152, RUSTFS_RUNTIME_WORKER_THREADS=64, RUSTFS_OBJECT_DIRECT_IO_WRITE_ENABLE=true, RUSTFS_OBJECT_DATA_CACHE_FILL_ON_PUT=false, MIMALLOC_PURGE_DELAY=-1, MIMALLOC_ALLOW_THP=0. Per bucket: XXH3 ETag and durability file-sync, with the process staying strict. XFS per drive with noatime and scheduler none.
- Object sizing 16–64 MiB (≈32 MiB target): 8B 256 tok, 70B 128 tok, MLA 512 tok, single PUT with no multipart. Keep CRT off unless an A/B test wins.
- Copy the P0 gate table verbatim: iperf3 ≥94 Gb/s each way, warp GET 32 MiB ≥10.5 GB/s with p99≤3×p50, PUT ≥5 GB/s at <70% CPU, mixed 70/30 ≥9+3 GB/s, HEAD ≥20k/s with p99≤2 ms, single-stream GET ≥1.5 GB/s.
- Prefix-closed writes with a per-request write_frontier: once a chunk is dropped, drop all later chunks. Skip keys already known present, including ones that read admission rejected for loading. HEAD-before-PUT.
- Bracket probing (≤3 rounds × 16 HEAD) as a fallback whenever the catalog/filter is unavailable.
- No network I/O in the constructor; background connect; MISS until ready. Breaker settings: error_rate 5%, p99 2 s, open 30 s.
- RDMA later as GET-only via the RustFS nixl transport with deferred_release; never RDMA PUT.
- Cap per-instance in-flight bytes at Q_max=B̂×1 s and prioritize loads by value density V=G·T_rec/S. Run chrony, since SigV4 and lifecycle depend on the clock. Keep the storage switch port non-oversubscribed and monitor TcpRetransSegs.
- TTL watchdog: TTL×0.7 above 80% usage; ×1.2 when below 65% for 6 h; bounds 6–168 h.

### P4 多实例共享缓存系统与控制面

#### J1（vLLM 集成与正确性评审）— 加权 72.7

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 7 | 7.5 | 8.8 | 7.5 | 4.5 | 9 |

**优点**

- Strongest multi-instance protocol. A Valkey Lua prefix query atomically returns presence, size and xxh3 and renews leases only on the prefix about to be loaded. Writes go claim → PUT → publish (CAS); deletes go tombstone → grace (≥ lease_ttl + deadline cap + clock margin) → DeleteObjects → purge. It states invariants I1–I5 and adds an orphan sweep, per-tenant byte counters and quotas, and work-conserving weighted max-min QoS on the single 100G link.
- Catches two real vLLM hazards that most proposals miss. reset_cache intentionally does not reset secondary tiers, so in-place weight updates (RL) would serve stale KV; P4 fences on the weights epoch. NONE_HASH depends on PYTHONHASHSEED; P4 fingerprints sha256(NONE_HASH) in the namespace descriptor.
- Composes the built-in obj tier only through its public methods instead of subclassing private members. Background init means storage outages never block startup. Load deadlines report partial success via successful_keys, with deferred_release for sub-jobs still in flight. max_pending_bytes completes stores as success with 0 bytes to unpin primary slots.
- Valid config and request controls: per-tier REQUEST_LEVEL for persist=true (checked: the manager honours it), failure_threshold set explicitly, self_describing_kv_events, kv_load_tiers, and a gateway that strips client kv_transfer_params and cache_salt.
- Best operability: SLOs (zero unverified bytes served; cold-hit P99 within 1.1× recompute P99, lowering α automatically on breach), detailed metrics, Valkey ACL separation from S3 write rights, runbooks.

**关键缺陷**

- The data plane is the inner built-in obj tier, whose keys are '<root>//<model>_<digest>…'; P4 even documents the '//'. RustFS 1.1.0 rejects object names containing '//', and names with a leading '/' when the prefix is empty (ext-P5/bucket_utils_1.1.0.rs:296-313,382-389). Unless aws-sdk-cpp collapses the slashes, every PUT and GET of the tier fails silently. Neither flagged nor tested.
- Very large operational surface on the critical path: Valkey with one primary, two replicas and Sentinel; Lua functions; kvctl leader election; Bloom snapshot streams; a gateway plugin; a QoS controller; an epoch fence. An index RPC with a 30 ms timeout gates every cold lookup. 21 person-weeks core, 31–33 in total.
- Recommends per-bucket 'relaxed' durability on a single node, citing the LLM-serving doc, but the durability doc requires strict on single-node deployments and warns of corrupt xl.meta. 'EC 18+2' needs a 20-drive set, above RustFS's 16-drive maximum.
- Inherits the inner obj tier's unbounded drain_jobs, which P4 itself criticises. The background-init retry loop rebuilds ObjAgent and backends after each failed probe, leaking them. The per-request meta box is filled only by that request's own lookup batch, the same cross-request sharing hazard as P3. ReqContext.set_state usage breaks on main.
- 'MLA instances with different TP share automatically' holds only for TP≥2 single-node mp engines. TP=1 DP-attention engines do not get replicated_layout and need canonical_layout to share.

**被证伪的论断**

- 'Per-bucket relaxed durability' as the single-node recommendation: ext-P5/durability-modes_1.1.0.md:89-93 says single-node deployments must stay strict, and :134-146 covers corrupt xl.meta.
- 'EC 18+2' set geometry: RustFS sets hold 2–16 drives (ext-P3/docs_operations_cluster-lifecycle-operations.md:21,59).
- 'Different-TP MLA instances share automatically': replicated_layout requires mp and local_world_size>1 (v035/.../offloading/config.py:181-192), so TP=1 engines keep a TP-specific namespace.

**建议吸收**

- Index protocol: a kv_prefix_query Lua function (one call per request) returning {present, size, xxh3}, renewing leases only on the prefix to be loaded, and INCRementing a miss counter at the first missing key for frontier second-hit admission. Pad results to the full key-list length.
- Write via claim → PUT → publish(CAS), report the job result and unpin before publishing; delete via tombstone → grace G = lease_ttl + deadline_cap + clock margin → DeleteObjects → purge only if still tombstoned; hourly orphan sweep (List minus index, age > 10 min, no claim).
- Namespace descriptor including sha256(NONE_HASH), weight revision and digest, quantisation, rope/hf_overrides, KV-scale mode, attention backend, kv_cache_layout and the vLLM major.minor. The first writer registers it, later instances compare field by field, and any mismatch switches the tier to MISS-only permanently.
- Weights-epoch fence: treat drain_jobs (the reset_cache path) as a fence, go MISS-only until the orchestrator bumps the epoch, then switch the namespace root. Skip this for static deployments.
- persist=true → SecondaryTierRequestContext(policy=OffloadPolicy.REQUEST_LEVEL), so prefixes already resident in CPU are also cascaded.
- max_pending_bytes guard: complete over-budget store jobs as success=True, transfer_bytes=0 to unpin primary slots immediately.
- Background tier init with MISS until ready; never fail engine startup on storage reachability.
- Gateway: strip client-supplied kv_transfer_params and cache_salt, inject cache_salt = HMAC(tenant_key, 'kvs3/v1'), and add session affinity plus max_tokens=1 warm-up prefetch.
- Link QoS: per-instance demand reports, work-conserving weighted max-min fair shares with weight = GPU-seconds saved per GB, a 5 s grant TTL, and a static C/N fallback.

#### J2（存储与性能评审）— 加权 75.2

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 7.4 | 7.5 | 9.2 | 8.6 | 4 | 9 |

**优点**

- 多实例一致性协议最严谨：Valkey Function 原子『查询+选择性续租』、claim→PUT→publish(CAS)、墓碑+宽限 G=lease_ttl+D_cap+时钟余量且 lease 过期才删、xxh3 记在索引、不变式 I1–I5 + Lua 性质测试；时钟只用 Valkey TIME。
- 识别 reset_cache 不重置二级层（已核实）→ RL/在线原地更新权重后会读到旧 KV，用 drain_jobs 栅栏 + weights_epoch 命名空间根解决。
- 命名空间描述符最全：FileMapper 字段 + 权重 revision/digest、量化、rope/hf_overrides、KV scale 来源、attn backend/kv_cache_layout、sha256(NONE_HASH)（同时编码哈希算法与 PYTHONHASHSEED）；首注册写入、后来者逐字段比对、不一致永久 MISS-only。
- 单链路 work-conserving 加权 max-min QoS（权重=每 GB 省下的 GPU 秒），DWPD 写预算（1 DWPD≈1.52 GB/s），Bloom 负向快路径让冷请求不多等一步且明确『绝不用 Bloom 跳过写入』。
- 子任务（8 对象）+ 截止期 D=clamp(βT_pf,0.3 s,lease−5 s) → successful_keys 部分成功 + deferred_release，最坏 TTFT ≤(1+β)·T_pf；max_pending_bytes 超限以『成功/0 字节』释放主层 pin。
- 故障矩阵与 SLO 最完整（零未校验字节、冷命中 P99 ≤1.1×重算并自动调 α、Jain 公平、租约违例=0），后台初始化不依赖存储可达，使用 lockless 桶且与『不开配额』保持一致。

**关键缺陷**

- 核心数据面组合内置 obj 层，并明确保留其 `{prefix}//{model}_…` 键名（键模板里直接写出 `//`）；RustFS 1.1.0 的 is_valid_object_prefix 拒绝含 `//` 的名字，若 aws-sdk-cpp/CRT 不折叠 `//`，PUT 全部失败→永不 publish→冷层静默零收益，方案未识别。
- 运维面最重：Valkey 1 主 2 从 + Sentinel、kvctl 选主、网关插件、Lua Functions、Bloom 快照/增量流；核心 21 人周、含 P3 达 31–33 人周，对『可丢失缓存』偏重。
- P1–P2 数据面依赖 NIXL OBJ 标准 aws-sdk-cpp 客户端（io_threads=16），单实例能否到 ~10 GB/s 未验证（P1 验收要求 70B/32K 命中 TTFT ≤0.6×重算，需 ≥~9 GB/s），自研 Rust 数据面推迟到可选 P3。
- 正向命中仍需一次 Valkey RPC（AsyncLookupManager → RETRY 一步）；排队深时除网关 warm-up 外无预取。
- DWPD 算例用『EC 18+2』（20 盘单纠删集）在 RustFS 不可构造；使用 ReqContext.set_state（main 已删除），compat 只覆盖构造参数。

**被证伪的论断**

- 『EC 18+2』（20 盘单纠删集）用于 DWPD 写放大算例：RustFS 纠删集 2–16 盘（ext-P3/docs_operations_cluster-lifecycle-operations.md:21,59）；非承重，0.9 效率可由 2×(9+1) 达成。

**建议吸收**

- 一致性协议照搬：kv_prefix_query（原子 查询+只给将加载前缀续租+命中计数+前沿 miss INCR）、kv_claim（无记录才成功、墓碑态拒绝）、kv_publish（CAS：claim 属主一致且无记录）、kv_tombstone→宽限 G=lease_ttl+D_cap+10 s 且 lease_until<now 才 DeleteObjects→kv_purge；加载截止 < lease_ttl−5 s。
- 权重 epoch 栅栏：把 drain_jobs() 当栅栏→tier 进入 MISS-only→读取编排器先递增的 weights_epoch→用新命名空间根恢复；静态部署配 weights_epoch=static。
- 命名空间描述符加入 sha256(NONE_HASH)、rope_scaling/hf_overrides、量化方式、FP8 KV scale 来源、attn backend、kv_cache_layout；首注册者写入、后来者逐字段比对，不一致永久 MISS-only + 告警。
- 链路 QoS：读、写分别做加权 max-min 注水 Σmin(d_i, w_iθ)=C，w=每 GB 省下 GPU 秒×租户优先级，配额 TTL 5 s，控制器失联回退 C/N_reg；存储端 tc HTB 按客户端 IP 兜底。
- 子任务截止期：D=clamp(β·T_pf, 0.3 s, min(20 s, lease_ttl−5 s))，到期把已校验键报 successful_keys，在途子任务的槽位用 deferred_release 推迟回收。
- Bloom（1% FPR，650 万键≈7.8 MB）只做负向快路径、绝不用于跳过写；max_pending_bytes（如 8 GiB）超限时 store 以『成功/0 字节』结束释放主层 pin。
- SLO：S1 被服务的未校验字节=0；S2 冷命中 P99 TTFT ≤1.1×同长度重算 P99，违反自动下调 α；网关必须剥离客户端自带 kv_transfer_params 与 cache_salt，租户 salt=HMAC(tenant_key)。

#### J3（生产架构与交付评审）— 加权 77.1

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 7.75 | 7.5 | 9.5 | 8.5 | 4.5 | 9 |

**优点**

- Most complete multi-instance governance. A Valkey Lua prefix query atomically checks presence and renews a lease. claim→PUT→publish(CAS), then tombstone→grace≥lease+deadline+clock→delete, with explicit invariants I1–I5. Hourly orphan sweep, eviction by class order, per-tenant byte counters, frontier second-hit admission.
- Unique, source-verified production insights. reset_cache (sleep, weight update, resume) does not reset secondary tiers, so they add a weight-epoch fence. Never enable a RustFS hard quota (#9425). Pin RustFS and benchmark-gate upgrades (#10137, 46% GET regression). PYTHONHASHSEED overrides the sha256 NONE_HASH seed, so sha256(NONE_HASH) goes into the namespace descriptor.
- Namespace descriptor registration: the first registrant writes; later instances compare field by field; any mismatch means permanent MISS-only plus an alert. The fingerprint covers revision, weight digest, quant, rope/hf_overrides, kv-scale mode, attention backend and layout.
- Degrades without blocking inference. Background tier init, so vLLM starts even if storage is down. Bloom fast-MISS. Sub-jobs with deadlines report verified keys as successful_keys and use deferred_release for in-flight data. max_pending_bytes releases primary pins under slow storage.
- QoS: weighted max-min share of the single NIC (weights = GPU-seconds saved per GB), 5 s grant TTL with static fallback, plus a server-side tc HTB per client.
- Strong SRE artefacts: SLOs S1–S6 (0 unverified bytes served; cold-hit TTFT P99 ≤1.1× recompute with α auto-adjust), lease-violation counter = 0, runbooks. Gateway injects HMAC tenant salt and strips client kv_transfer_params/cache_salt. ACLs separate S3 and index writes.

**关键缺陷**

- Heaviest operational footprint: Valkey 1+2 with Sentinel, Lua functions, leader-elected kvctl, gateway plugin, Bloom pipeline, fingerprint tool, and the tier with native helpers. The index is the source of visibility, so a Valkey outage turns the cold tier off. 21 person-weeks core is optimistic; 31–33 with Phase 3.
- Composes the built-in obj tier and deliberately reproduces its 'prefix//…' key layout 'byte-for-byte' without noting that RustFS 1.1.0 rejects '//'. The whole P1–P2 data path is at day-1 risk if the AWS SDK does not collapse the double slash.
- Recommends per-bucket 'relaxed' durability on a single node, which RustFS ops docs forbid. Uses the invalid 'EC 18+2' set in the DWPD example.
- Performance is middling: lookups still cost a RETRY step (Bloom only speeds up negatives), the P1–P2 data plane stays stock NIXL OBJ, and ctx.set_state is removed on main. After a failed load the local AsyncLookupManager verdict must also be marked as a miss; the skeleton only shows kv_mark_bad.

**被证伪的论断**

- Claim: set the KV bucket to 'relaxed' durability on this single-node server. Contradicted by the RustFS operations rule in ext-P5/durability-modes_1.1.0.md:89-93: relaxed only for multi-node independent power domains, 'Single-node deployments must stay on strict'. The architecture doc endorses relaxed, so the docs conflict, but the single-node rule is the more specific one.
- Claim: an 'EC 18+2' set in the DWPD write-amplification example. RustFS erasure sets contain 2–16 drives (https://docs.rustfs.com/installation/requirement/ec-configuration).

**建议吸收**

- Never enable a RustFS hard bucket quota on the KV bucket; rely on watermark GC instead (#9425).
- Weight-epoch fence: treat drain_jobs() as a fence and go MISS-only until weights_epoch is confirmed, with the epoch in the namespace. Static deployments set weights_epoch='static'. Otherwise forbid in-place weight updates.
- Namespace descriptor registration: FileMapper fields plus model_fp {revision, weight_digest, quant, rope/hf_overrides, kv_scale_mode, attn_backend, kv_cache_layout, vllm major.minor, fmt} plus sha256(NONE_HASH). First writer wins, later instances compare field by field, a mismatch means permanent MISS-only plus an alert.
- Gateway: cache_salt=HMAC(tenant_key,'kvs3/v1'); strip client-supplied kv_transfer_params and cache_salt; session affinity on X-Session-ID. The warm-up request {prompt prefix, max_tokens:1, max_offload_tokens:0} is the only legal prefetch.
- Background tier init: vLLM must start when RustFS is down, and the tier stays MISS-only until ready.
- Split each promotion into 8-object sub-jobs with deadline D=clamp(β·T_pf, 0.3 s, min(20 s, lease−5 s)). On expiry, report verified keys as successful_keys, use deferred_release for in-flight ones, drop late results, and call mark_miss locally.
- Bound the store queue with max_pending_bytes (8 GiB); finish excess jobs as success with 0 bytes so primary pins are released.
- If a catalog or index exists, use lease-safe two-phase delete (grace ≥ lease_ttl + deadline_cap + clock margin), an hourly orphan sweep, and an eviction order of ephemeral/auto → session → shared.
- QoS grants with weights = G/B* (GPU-seconds saved per GB), a 5 s TTL and a static C/N fallback.
- SLOs S1–S6 with auto-tuning of α, and a lease-violation counter alerting at >0.

### P5 务实落地：生态复用与风险优先

#### J1（vLLM 集成与正确性评审）— 加权 71.5

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 7.5 | 6 | 6 | 7 | 8.5 | 8.5 |

**优点**

- Unique Day-1 blocker, confirmed on both sides. The v0.35 obj tier builds keys as '{prefix}//{model}_{digest}…', or with a leading '/' when the prefix is empty, and RustFS 1.1.0 rejects both. P5 adds a first-day smoke test and a 10-line base_path normalisation.
- GuardedObjTier is the skeleton most carefully written against the real internals. It sets its own state before the parent's probe and lookup thread start. On a missed deadline it reports an early failure with deferred_release and drops the late result, avoiding the manager assert at tiering/manager.py:637-641. It calls mark_present only for keys actually written, fixes transfer_bytes accounting, and sets failure_threshold explicitly.
- Confirmed RustFS findings: RUSTFS_LOCKLESS_CACHE_BUCKETS semantics and its preconditions (no versioning, Object Lock, quota or replication); NIXL OBJ exposes no timeout knobs; 'supported' checksum maps to WHEN_SUPPORTED.
- Lowest cost (about 450 LOC, ~17 person-weeks including hardening). Staged rollout via access_mode (write-only → read-only → readwrite), four-level kill switches (request, instance file, config, data prefix), startup_probe=warn, and a router-level load/recompute gate using kv_load_tiers:[] (semantics checked). It is candid about its limits.
- Warns that reset_cache keeps the secondary tier, so in-place weight updates are forbidden; compares LMCache, Mooncake and Dynamo with explicit switch triggers.

**关键缺陷**

- Weak 'continuous pipelined loading'. It probes with one HEAD per chunk (~5k HEAD/s), and a load job fails as a whole, so one 404 throws away the whole prefix (no successful_keys). There is no in-vLLM load-vs-recompute admission, only a coarse router gate; eviction is FIFO by TTL; and there is no end-to-end content checksum beyond S3 flexible checksums and bitrot.
- Depends on six private members of ObjectStoreSecondaryTierManager and AsyncLookupManager. main has already changed the constructor, TransferJob and create_store_job/claim_hits, so it must be ported every release; contract tests only detect breakage.
- Refuted MLA claim: DeepSeek-V3 TP8 without canonical_layout is not stored as 8 copies or 137 MiB objects, because replicated_layout turns on automatically. The 'always enable canonical for MLA' advice only adds scatter/gather overhead.
- Recommends 'relaxed' durability on single-node RustFS against the durability doc. kv_load_failure_policy is not set to recompute. drain_jobs is still unbounded. The probe-timeout thread pool can leave hung query_memory calls running concurrently on the shared NIXL agent.

**被证伪的论断**

- 'DeepSeek-V3 (no canonical, TP8): 8×70,272 B, 137 MiB objects with 8 duplicate copies': replicated_layout is enabled automatically for MLA under TP-only, mp, local_world_size>1 (v035/.../offloading/config.py:181-192), and the CPU row then holds one copy (v035/vllm/v1/kv_offload/cpu/spec.py:160-170).
- 'relaxed on a single node only loses recent writes, which a cache sees as a miss': ext-P5/durability-modes_1.1.0.md:89-93 (single node must stay strict) and :134-146 (corrupt xl.meta requires operator recovery).

**建议吸收**

- Day-1 test: write and read through the real tier, then 'aws s3 ls --recursive' to confirm the server-side key names. Normalise any key builder so there is no '//' and no leading '/' (fm.base_path = '/'.join(p for p in base_path.split('/') if p)), or build keys yourself.
- RUSTFS_LOCKLESS_CACHE_BUCKETS=<kv bucket> with versioning, Object Lock, quota and replication left off; use hourly lifecycle or a sweeper instead of quotas.
- Rollout ladder: Phase 0/1 on the built-in obj tier as baseline and instant fallback; one instance with access_mode=write, then read, then readwrite for all; percentage rollout through router switches.
- Load deadline = base + bytes/load_min_gbps: report success=False with deferred_release early, set the event when the real transfer ends, and drop the late JobResult.
- startup_probe=warn: start with the breaker open and let real traffic do half-open probing; a kill-switch file polled by a background thread, never by the scheduler thread.
- Router gate: estimate t_load = t_ovh + T_hit·b_tok/(B_srv·(1−U)) from fleet link utilisation; if t_load exceeds t_recompute, inject kv_load_tiers: [] (CPU and GPU hits stay).
- Contract tests that assert every relied-on private attribute or API still exists, as an upgrade tripwire.
- Supply credentials through the AWS SDK default chain (env or secret), never inside --kv-transfer-config.

#### J2（存储与性能评审）— 加权 70

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 7 | 5.8 | 5.8 | 7.2 | 8.6 | 8.5 |

**优点**

- 识别出真实的 Day-1 风险：v0.35.0 obj 层 root_dir=f'{prefix}/' 与 FileMapper f'{root_dir}/{model}_{digest}' 拼出 `prefix//model…`（空前缀以 `/` 开头），RustFS 1.1.0 拒绝含 `//` 或以 `/` 开头的对象名——两端均已核实，并给出 Day-1 冒烟测试和约 10 行修复。
- 发现并采用 RustFS 1.1.0 lockless cache bucket（专为内容寻址 KV 缓存去掉 PUT/GET/HEAD 的分布式锁，正对 #9250 的锁瓶颈），并写明代价（竞写可能暂不可读、不得开 versioning/lock/quota/replication）。
- 自研最少（护栏子类 300–400 行 + sweeper 150 行）；deadline 早报失败 + deferred_release + 丢弃迟到结果以避免 manager 重复 job_id 断言，推理细致且与契约一致。
- startup_probe=warn 以熔断态启动、kill-switch 文件由后台线程轮询（调度线程零 I/O）、四级回滚（请求/实例/配置/数据）与 write-only→read-only→readwrite 灰度。
- 对原生局限如实说明（无逐层、请求级整批屏障、等待队列深时不预取），Phase 0 门槛量化（含 RustFS SIGSTOP 时 15 s 内完成重算、进程存活）。

**关键缺陷**

- 流水线与延迟隐藏最弱：逐 chunk HEAD 探测、整批晋升失败（无 successful_keys 部分成功）、无 SRPT、vLLM 内无读准入（只在路由器按全局利用率粗粒度闸门）、sync_load_budget=0（多一步）、排队深时不预取。
- 无端到端内容校验：依赖 S3 flexible checksum，但 NIXL OBJ 的 GET 恒带 Range（ext-P5/src_plugins_obj_s3_client.cpp:129），整对象校验和在 Range GET 上通常不被验证，读侧实质只有 TCP + 服务端 bitrot。
- 事实错误：称 DeepSeek-V3 不开 canonical 会存 8 份（137 MiB 对象）——v0.35.0 在 MLA、mp、单机纯 TP 下自动 replicated_layout 只存 1 份。
- 无 NVMe 寿命预算：写预算 0.4·B_srv≈4.4 GB/s×1.2(EC)≈456 TB/天，在 24×7.68 TB 上≈2.5 DWPD。
- GuardedObjTier 依赖 6 个私有属性（违反 CODE_PRINCIPLES『never read another component's private fields』），升级易碎；容量仅靠 ILM 1 天按 LastModified 过期（FIFO，热前缀每天过期）+ sweeper；跨实例去重仅 known_present，叠加 lockless 竞写风险。

**被证伪的论断**

- 『DeepSeek-V3（不开 canonical，TP8）对象 137 MiB（8 份重复），MLA 须开 canonical_layout 才单副本』：vllm/distributed/kv_transfer/kv_connector/v1/offloading/config.py:181-192 在 MLA、kv_tp_replicas==TP、mp、单机时自动 replicated_layout；vllm/v1/kv_offload/cpu/spec.py:168 此时 num_copies=1。

**建议吸收**

- Phase 0 第一天：用内置 obj 写入一个块后 `aws s3 ls --recursive` 核对服务端实际键名；所有自研层（含组合 obj 的方案）键名禁止 `//` 与前导 `/`（规范化 base_path），并加单测。
- RustFS KV 桶加入 RUSTFS_LOCKLESS_CACHE_BUCKETS（不开 versioning/Object Lock/quota/replication），配合跨实例 claim/wip 去重规避竞写致暂不可读；P0 对比 lockless 开/关的 HEAD/PUT p99。
- 四级开关：请求级 kv_load_tiers: [] / max_load_tokens: 0（路由器注入）、实例级 kill-switch 文件（后台线程 1 s 轮询）、配置级移除 secondary_tiers、数据级切换 prefix；access_mode 按 write-only→read-only→readwrite 灰度。
- startup_probe: warn：存储不可达时以熔断态启动，冷却后由真实流量半开探测，避免单存储点阻塞舰队重启。
- 任何沿用 NIXL obj 数据面的阶段都加加载截止期：deadline=base+bytes/load_min_gbps（load_min_gbps≈B*/2），超时先报失败并附 deferred_release，NIXL 完成后置位并丢弃迟到结果。
- 对象 ≥16–32 MiB 的容量论据：EC 桶删除约 341 obj/s，2 MiB 对象只能删 0.7 GB/s（慢于写入），32 MiB 约 10.9 GB/s；监控 DELETE 速率 ≥1.5×PUT 速率。
- Phase 0 门槛 G0-1..G0-7（iperf ≥11 GB/s、32 MiB GET ≥9.5 GB/s、PUT ≥4.4 GB/s 无 SlowDown、百万对象 HEAD ≥1 万/s、单实例晋升 ≥6 GB/s、RustFS 卡死 15 s 内重算）；向上游提交 obj 层超时/startup_probe/键名修复/跳过已存在键。

#### J3（生产架构与交付评审）— 加权 73.4

| 正确性 | 性能 | 多实例 | 可靠性 | 复杂度 | 可运维 |
|---|---|---|---|---|---|
| 7.75 | 6 | 6 | 7 | 9 | 9 |

**优点**

- Lowest delivery risk and maintenance cost. Phase 1 is the built-in obj tier with zero code; Phase 2 adds a ~300–400-line GuardedObjTier and a ~150-line sweeper. 17 person-weeks through Phase 2, staging MVP in week 5. Explicit plan to upstream the fixes and delete the guard.
- Found a real day-1 blocker candidate that nobody else flagged: the v0.35.0 obj tier builds 'prefix//model_digest' keys (leading '/' with an empty prefix), and RustFS 1.1.0 rejects '//' and a leading '/'. Proposes a smoke test on day 1 and a ~10-line base_path normalization.
- Uses RUSTFS_LOCKLESS_CACHE_BUCKETS (verified in the 1.1.0 source) against RustFS's documented KV lock contention, and states its constraints (no quota, versioning, Object Lock or replication).
- Correct guard mechanics: lookup timeout → MISS. Load deadline → failure with deferred_release, with late NIXL results dropped to avoid the manager's unknown-job assert. startup_probe 'warn' starts with the breaker open. Kill-switch file polled off the scheduler thread. Explicit failure_threshold for custom tier types. Backpressure calibrated as 4/S_i and 2/S_i.
- Best rollout and rollback discipline: write-only → read-only → readwrite via access_mode; four rollback levels (request, instance file, config, prefix); numeric gates G0-1…G0-7 (including DELETE rate ≥1.5× PUT and a hang-recovery bound), G1, G2; failure-injection matrix; runbooks RB-1…RB-6.
- Evaluates alternatives (LMCache, Dynamo KVBM, Mooncake) with explicit switch triggers.

**关键缺陷**

- Limited performance and sharing: one HEAD per chunk plus a RETRY step, whole-job promotion failure with no partial prefix, no SRPT or in-engine bandwidth admission (only a coarse router gate on fleet NIC utilization), no global dedup so concurrent instances repeat PUTs, and FIFO 1-day TTL that re-prefills hot heads each TTL.
- No end-to-end content checksum; it relies on S3 flexible checksums and RustFS bitrot. Misplaced or wrong-object bugs and lockless overwrite races are caught only by canary equivalence tests.
- Recommends per-bucket 'relaxed' durability while citing the very lines that say single-node must stay strict. Claims MLA without canonical stores 8 copies, which is wrong for the default mp single-node TP8 deployment.
- Depends on six private attributes of the obj tier, so it breaks on upgrades; contract tests are mitigation only. drain_jobs stays unbounded on a NIXL hang.

**被证伪的论断**

- Claim: DeepSeek-V3 without canonical at TP8 stores 8 copies (137 MiB per object), so MLA needs canonical_layout for a single copy. Refuted by vllm-v0.35.0/.../offloading/config.py:181-192: replicated_layout (single copy) is enabled automatically for MLA when TP-only, single node and mp backend.
- Claim: 'relaxed' on a single node 'only means miss'. Refuted by ext-P5/durability-modes_1.1.0.md:89-93 (single-node must stay strict) and :134-146 (zero-length xl.meta is corruption needing operator-led recovery).

**建议吸收**

- Day-1 key smoke test: list the bucket recursively and check that no key contains '//' or starts with '/'. In our own tier, build keys without FileMapper's root concatenation, or normalize base_path.
- Set RUSTFS_LOCKLESS_CACHE_BUCKETS=<kv bucket> and keep versioning, Object Lock, quota and replication off on that bucket.
- Phase 1 zero-code baseline (built-in obj, io_threads 16, path-style, credentials via env or secret rather than the JSON, 32–40 MiB objects) as a measured fallback. Roll out write-only → read-only → readwrite via access_mode.
- Four-level rollback: per request (kv_load_tiers:[] / max_load_tokens:0), per instance (kill-switch file polled by a background thread), per config (remove secondary_tiers), per data (switch prefix). Drill each level with timing.
- Guard patterns: lookup timeout 0.5 s → MISS. Load deadline = base + bytes/load_min_gbps with load_min_gbps ≈ B*/2, then fail with deferred_release and drop late results. startup_probe=warn with the breaker tripped. Explicit failure_threshold. Backpressure high_water=4/S_i, low_water=2/S_i.
- P0 gates G0-4 (HEAD ≥10k/s at 1M objects, p99 ≤5 ms), G0-5 (DELETE rate ≥1.5× PUT; RustFS EC deletes run at about 341 obj/s, so use large objects) and G0-7 (RustFS hang → affected requests recompute within 15 s, process survives).
- Least-privilege IAM: instances get Get/Put on kv/* and __nixl_probe__/*; the sweeper uses a separate List/Delete user. Cosign-verify RustFS releases.
- Upstream the obj-tier fixes (timeouts and startup_probe, key concatenation, skip-existing on store) so the guard layer can be deleted later.

