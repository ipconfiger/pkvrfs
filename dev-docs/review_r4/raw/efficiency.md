# 执行效率（Execution Efficiency）独立评审报告
- Repo / HEAD / 日期：/home/alex/Projects/KVS3 / 7def267（main，feat(r3): close write-amplification gaps...）/ 2026-12-25
- 方法与局限：只读静态评审。用 `git log -1 --oneline`（输出 `7def267 feat(r3): close write-amplification gaps (class durability, WA metrics, WAL segments)`）、`rg`、`nl -ba`、`sed -n` 逐段核对当前 HEAD 源码；用 `python3` 仅做算术与读取 `benches/results/*.json` 的 build_id/数值。未运行 cargo build/test、pytest、benchmark；未读取 dev-docs/review* 作为依据；docs/ 仅用于了解设计意图，所有结论以当前源码为准。

## 0. 成熟度评分
**3 / 5**——数据面已有真正的零拷贝 GET、流式 xxh3 校验、栈上 key 格式化与 packed FFI 批处理，但 kvcat 控制面在 1M 对象规模下存在默认 500ms 快照重建风暴、持读锁整表深拷贝、reconcile O(N·pages) 扫描等结构性问题，且现有基准结果与 HEAD 不一致。

| 子领域 | 分数 | 依据 |
|---|---|---|
| 数据面 GET/PUT 热路径 | 3 | 零拷贝直写 slot + 流式校验强，但单对象约 10 次锁获取/多份 String 分配；segment 路径每 GET job 额外 RTT 与整段拷贝 |
| 调度/预算/背压/Prefetch/RDMA | 3 | SRPT+aging、byte budget、semaphore 完整；prefetch 绕过预算与信号量，RDMA 每请求克隆 metadata（量级未验证） |
| kvcat 控制面可扩展性 | 2 | snapshot 500ms 重建、persist 读锁下 1M Obj clone、reconcile 每页全表扫描、report 写锁下 leaf 重写、delta 读锁下合并 |
| Python 调度/FFI 集成 | 3 | packed 批量 presence/typed submit 有效；每键 label 排序/ tuple 构造、`_count_inflight` O(J) 扫描、prefix_info 增长时 O(P) 重算 |
| 基准与证据可复现性 | 2 | 结果 build_id 非 HEAD；mocks3 GET 双重拷贝；loopback 走 legacy JSON PUT；tier_lookup 用 FakeEngine 且 miss 场景更慢 |

## 1. Claims index（供事实核查）

| ID | Severity | Title | Primary evidence (file:line) | Confidence |
|---|---|---|---|---|
| EE-01 | high | kvcat 持续写入下按 500ms 重建全量快照 | config.rs:93-95; main.rs:250-294; state.rs:1425-1551,1899 | high |
| EE-02 | high | 全量持久化在读锁内整表深拷贝 NsState；WAL 超限回退放大 | snapshot.rs:228-246,362-399,561-590,14-15 | high |
| EE-03 | high | reconcile `sweep_segments` 每个 LIST 页/每批孤儿重扫全部 objs | reconcile.rs:280-341,342-358 | high |
| EE-04 | high | publish 队列线性 merge + O(Q²) dedupe，且持有全局 control 锁 | lib.rs:222-244,257-270,2912-2916,1201-1219 | high |
| EE-05 | high | GET 单对象热路径锁 fan-out 与每对象堆分配 | get.rs:327-382,396-447,730-747; lib.rs:880,1123 | high |
| EE-06 | medium | kvcat report 在 namespace 写锁下对每个 access key 重写 leaf_index + String clone | state.rs:1910-1955; lib.rs:157,2807-2865 | high |
| EE-07 | medium | segment GET 在 prefetch/cooldown 前同步调用 kvcat segmap，每 job 一次 RTT 与重复克隆 | get.rs:1151-1177,1199,1219-1224; kvcat_client.rs:296-313 | high |
| EE-08 | medium | prefetch 绕过 read budget/get_sem，scratch 拷贝且上限 64×row/256MiB | get.rs:143-301,242,351-382; lib.rs:163-165,3586-3629 | high |
| EE-09 | medium | kvcat delta 在读锁内合并/克隆/排序；retire 在写锁内 O(N) 双份克隆 | state.rs:1723-1802,2463-2476,320-322,699-707 | high |
| EE-10 | medium | Python lookup 每键开销：metrics 标签 tuple 构造、lookup_probe 重复探测、prefix_info O(P) 重算 | vllm_tier.py:320-390; metrics.py:208-235; lib.rs:3818-3835; request_state.py:78-90 | high |
| EE-11 | medium | `_count_inflight` 每次 submit/每条 completion 全量扫描 `_jobs` | vllm_tier.py:460,531,578,580-581,599-665 | high |
| EE-12 | medium | GC 每 500ms tick 遍历全部 due backlog；逐 tombstone 扫全部 namespace | gc.rs:570-616,495-537; main.rs:186-219 | high |
| EE-13 | medium | Range 被忽略（200）时从 0 流式丢弃到首个目标偏移，整段放大 | http1.rs:1138-1154,1170-1189; get.rs:1011-1012 | high |
| EE-14 | medium | segment PUT 额外整组 memcpy；失败回退串行逐 key 且先等 1s delete | put.rs:350-385,492-517,197-222,228-237 | high |
| EE-15 | medium | 基准结果非 HEAD；mocks3 双重拷贝、legacy JSON 路径、0.2ms 轮询、FakeEngine | benches/results/*.json; loopback_bench.py:100,116-117; mocks3/api.rs:299,306 | high |
| EE-16 | low | HTTP/PUT 每对象多层 BTreeMap/路径/签名分配；segment 行级 MAC/xxh3 String | http1.rs:467-520,602-613,988,1553-1578,1708-1720,2045-2053,1183; put.rs:841-857; get.rs:1043 | high |
| EE-17 | low | dispatcher 每轮 O(n) 过期重建/扫描；kvcat heartbeat O(N²) 重算 shares | lib.rs:2331-2355,3224-3266,2615-2626; state.rs:2148-2193 | high |

## 2. 主要成熟度优势（带证据）
1. **真零拷贝 GET + 流式校验**：body 直接读入 slot（含 header prefix 一次性拷贝），xxh3 边读边算，200 成功路径不构造 header BTreeMap（`http1.rs:765-1003`，`get.rs:520-535`）；错误路径才建 map（`http1.rs:814-825`）。
2. **零分配 key/MAC 热路径**：`object_key_from_offload_into` / `key_id_from_offload_into` 栈缓冲（`key.rs:158-238`；`get.rs:317-324,456-471`），MAC 用 `kv_mac_hex_with_key_into` 写栈缓冲（`xxh3.rs:39-56`，`http1.rs:719-727`）；access report 存 36B inline `PresKey::Raw`（`presence.rs:36-46`，`lib.rs:1156-1134`）。
3. **batch FFI**：`present_flags_packed`/`maybe_present_for_write_packed` 一次 FFI 处理打包 keys（`lib.rs:3839-3870`，`packed.py:23-31`，`policies.py:224-225`，`vllm_tier.py:350-354`）；repo 内记录的 2048-key 微基准该路径 325.8µs vs 逐键 wrapper 1285.8µs（`profile-1797989856.json`，但 build_id 非 HEAD）。
4. **预算/并发/调度受控**：byte budget + 单次锁内 qmax/fit 判定、`get_sem`/`put_sem`、ReadGuard Drop 归还、SRPT 带 aging（`get.rs:351-386`，`budget.rs:111-135`，`lib.rs:3216-3266`，`sched.rs:3-31`）。
5. **快照构建在锁外分页 gather 并单飞合并**：4096 batch yield、seq 变化重试、缓存命中只 clone `Bytes`（`state.rs:1425-1551`，`api.rs:120-129`）；`Buffer::binary` 零拷贝返回。
6. **WAL 分段 + 410 保护**：只写增量 segment、ops/bytes 阈值回退全量、`delta_resync_max_keys` 在序列化/合并前返回 410（`snapshot.rs:441-630,14-15`，`state.rs:1723-1767`），避免 70MB 级 delta。
7. **GC 索引化**：`leaf_index/due_index/temp_index/seg_refs` 增量维护；删除 batch 在 namespaces 锁外并发执行（`state.rs:222-262`，`gc.rs:842-871`）。

## 3. 发现清单（按严重度排序）

### EE-01 [high] kvcat 持续写入下按 500ms 重建全量快照
- Evidence: `config.rs:93-95` 默认 `snapshot_build_interval_ms=500`；`main.rs:250-294` 每 tick 或 `snapshot_notify`（publish `state.rs:1899`、report `1995`、gc `552`、retire `2472`）唤醒，`snapshot_cache_hit` 不命中即 `refresh_snapshot_cache`→`build_snapshot_cached`（`state.rs:1483-1551`）。`gather_present_keys` 每 4096 条分配一个 `Vec<Vec<u8>>` 再 `extend`（`state.rs:1425-1476`），随后 `Fuse16::build`（`fuse16.rs:57-102`，`items: Vec<([usize;3],u16)>` 每键 32B + 3 个数组）。
- Impact: 写入持续时 seq 持续变化，快照几乎每 0.5–1s 全量重建。按 N=1M keys 估算（假设 key 约 73B）：L=524288，fingerprints=3L+8 u16≈3.15MB；单次构建产生约 1M+ 次 key Vec 分配（~100MB+）、`items`≈32MB、peeling/queue 数组≈30MB 临时内存，耗时百 ms 级/次，长期占满一个 CPU 并造成分配抖动；每次 seq 变化还会使 `present_keys` 快照缓存失效。
- Recommendation: 快照重建与写速率解耦：仅在 delta log 接近容量/持久化周期/显式请求时重建，或对 `snapshot_build_interval_ms` 按“最小收益”（例如 delta 覆盖足够/新 seq 增量 > 阈值才重建）门控；gather 时预分配 `Vec::with_capacity` 并直接复用 `read` 快照。
- Confidence: high

### EE-02 [high] 全量持久化在读锁内整表深拷贝；WAL 超限回退放大
- Evidence: `snapshot.rs:369-376` 在 `namespaces.read()` 内执行 `PersistedNsState::from_ns(st)`；`from_ns`（`228-246`）clone `objs`、`child_count`、`claims`、`frontier`、`log`、`snapshot`。`WAL_MAX_BYTES=32MiB`、`WAL_MAX_OPS=200_000`（`14-15`），增量计划超限走 `IncrementalPlan::Full`（`561-590`）→ 全量 `persist_state_inner`。
- Impact: 1M 对象时一次 clone 约 4M 个短 String（parent/xxh3/seg/mac），内存瞬时翻倍（估 200–400MB，假设）并在整个 clone 期间阻塞该 namespace 所有写锁（publish/claim/report/delta 写路径）。高写速率下 30s 周期 WAL 达 200k ops/32MiB 即触发全量，可能每 30s 一次锁停顿。
- Recommendation: 持久化前将 `NsState` 改为按 shard 短暂加读锁分批序列化（或对单线程 std RwLock 采用 `Arc` 快照 + 增量复制），至少把 `from_ns` 的 clone 移出读锁（例如持锁只取 `Arc<...>`/epoch 后逐块拷贝），并提高/自适应 WAL 阈值。
- Confidence: high

### EE-03 [high] reconcile `sweep_segments` 每个 LIST 页/每批孤儿重扫全部 objs
- Evidence: `reconcile.rs:313-324` 每收到一页 seg LIST（1000 keys）就重新遍历 `st.objs.values()` 构造 `referenced` HashSet；`342-358` 每 1000 个 orphan 删除 chunk 又重建一次整个 HashSet。`reconcile_ns` 末尾调用（`262`），启动 reconcile 在后台并发执行（`main.rs:208-211`），小时级循环亦复用（`main.rs:394-410`）。
- Impact: 设 N=1M 对象、每 segment 8 行（S=125k seg 对象）：125 页 × 1M = 1.25 亿次 `objs.values()` 迭代 + 125 次集合分配；即使该 ns 完全没有 segment 对象，也会做 1 次 O(N) 扫描。均为读锁下遍历，会显著拉长启动并阻塞写锁获取。
- Recommendation: 在 `sweep_segments` 开头一次性构造 referenced 集合（或直接使用 `st.seg_refs` 的 Present 引用计数），页循环仅做 O(page) 判断；无候选时跳过。
- Confidence: high

### EE-04 [high] publish 队列线性 merge + O(Q²) dedupe，且持有全局 control 锁
- Evidence: `lib.rs:222-244` `merge_publish_into_with_drops` 对每个 incoming 做全队列 `position`；`257-270` `dedupe_publish_queue` 对每个元素在 `out` 上线性查找；`flush_pending_publishes` 在持有 `inner.control.lock()` 时先 `dedupe_publish_queue(std::mem::take(...))`（`2912-2916`）；入队路径 `enqueue_publishes` 同样持 control 锁（`1201-1219`）；上限 4096（`148`）。
- Impact: 队列满 Q=4096 时一次 flush 的 dedupe 最坏约 Q²/2≈8.4M 次 `(ns,key)` String 比较；每新增 k=100 objs 的 PUT 批做 k·Q≈41 万次比较。kvcat 慢/重启导致队列积压时，这些 O(Q²) 工作都在全局 control 锁内执行，同时阻塞每个 GET 的 `get_s3_and_mac_key`（`880-886`）与 `queue_access_raw`（`1123`）。
- Recommendation: 用 `HashMap<(String,String), usize>` 维护键到队列下标（或按 ns 分片），使 merge/dedupe 为 O(n)；至少把 dedupe/选择移出 control 锁（先 swap 出队列再处理）。
- Confidence: high

### EE-05 [high] GET 单对象热路径锁 fan-out 与每对象堆分配
- Evidence: 单次成功 HTTP GET 依次获取：presence 读锁 cooldown（`get.rs:327`）、`slot_region` 读锁（`333`）、`budget` Mutex（`355`，释放后再 `get_sem` `382`）、`ns` 读锁（`396`）、`prefetch` Mutex（`413`）、`breaker` Mutex（`730`）、presence 读锁（`733`，命中 cooldown 再写锁 `734`）、`control` Mutex（`447`→`lib.rs:842`）、`control` Mutex 再入队 access（`436`→`lib.rs:1123`）、`budget` Mutex 再结算（`744`→`get.rs:37`）；RDMA 模式另有 `rdma_degrade`+`rdma` 锁（`lib.rs:906-911,968-973`）。每请求还有 `raw_path`/`encoded`/`amz_date`/`Host`/`x-amz-date`/`x-amz-content-sha256`/`Authorization`/canonical/string_to_sign/signature/`build_head`/`read_head Vec`/`xxh3 String` 等约 14 次小堆分配（`http1.rs:1708-1720,1553-1578,467-520,602-613,988`；`sigv4.rs:31-38,354-384,495-551`）。
- Impact: 每对象约 9–12 次锁/信号量操作，其中 `budget`×2、`control`×2、`breaker`、`prefetch` 为全局 Mutex；多 tokio worker 高 QPS 时竞争集中在这些点（`max_inflight_reads` 默认 32）。`queue_access_raw` 在 control 锁内做容量判断+push（`lib.rs:1123-1133`）。
- Recommendation: 把 s3/store、mac key、breaker 计数改为 ArcSwap/原子/无锁快照；access 上报改为每 worker sharded ring 或 `crossbeam::ArrayQueue`；同一对象完成时合并 budget 结算并避免二次拿锁；对成功路径预分配 header/路径缓冲（可复用 per-task 缓冲）。
- Confidence: high

### EE-06 [medium] kvcat report 在 namespace 写锁下对每个 access key 重写 leaf_index + String clone
- Evidence: `state.rs:1910-1955`：每个 `req.access` 在 `namespaces.write()` 内 `objs.get_mut`，构造 `old_leaf = Some((order,t_access,key.clone()))`（`1925`），随后 `leaf_index.remove(&old)` 并 `insert((...,now,key.clone()))`（`1945-1947`）——每 key 2 次 String 分配 + BTreeSet remove/insert（O(log N)）。引擎 1Hz 最多上报 `REPORT_ACCESS_CAP=16_384` keys（`lib.rs:157`，`report_loop`/`access_report_kids` `lib.rs:2807-2865`），JSON 数组经 axum `Json<ReportRequest>` 在 async worker 线程解析后同步调用 `state.report`（`api.rs:218-228`）。
- Impact: 单引擎每 report 最多约 3.2 万次 String 分配、3.2 万次 BTreeSet 操作（每 key 约 2×log2N≈40 次 72B 字符串比较，16k keys 即 ~64 万次比较）并全程持有该 ns 写锁，阻塞 publish/claim/delta 等；10 实例即 ~320k alloc/s、~6.4M 比较/s 集中在单个 kvcat 进程。上报 JSON 约 1.3MB/引擎/s。
- Recommendation: 若 `old.t_access == now_ms` 或该 key 已在 leaf_index 首部可跳过 remove/insert；`t_access` 更新改为“仅当超过冷却/最小刷新间隔才重排”，或 leaf_index 改为惰性更新；把 report 解析/处理移到 `spawn_blocking` 或分片锁，access 批量合并去重。
- Confidence: high

### EE-07 [medium] segment GET 在 prefetch/cooldown 前同步调用 kvcat segmap，每 job 一次 RTT 与重复克隆
- Evidence: `run_get_job_segment` 先为所有 key 格式化 `kid` 并 clone 成 `kids_req`（`get.rs:1136-1155`），在任何本地检查前调用 `kvcat.segmap`（`1153-1166`）；prefetch 查找在 `1219-1224`，cooldown 检查在 `1199`。`KvcatClient::segmap` 又 `keys.to_vec()`（`kvcat_client.rs:296-299`）并 JSON 序列化/解析；kvcat `segmap` 逐 key clone 所有字段（`state.rs:1807-1828`）。失败/超时整 job `FAIL_TRANSIENT`（`get.rs:1168-1178`）。
- Impact: 开启 segment 时每个 GET job 增加 1 次 kvcat HTTP RTT（与 S3 GET 同关键路径），高 GET job 速率下把 kvcat 变成同步依赖并线性放大其 QPS；即使 key 已被 prefetch 命中或处于本地 cooldown，也仍先付该 RTT；每 job 额外 2 份 kid String 克隆。
- Recommendation: 先做 cooldown/prefetch（命中直接返回），只对剩余 key 调 segmap；去掉 `keys.to_vec()`（直接借用）；中期把 seg/seg_off/xxh3/mac 随 delta add 缓存在引擎本地 map，GET 时本地查询，segmap 仅作兜底。
- Confidence: high

### EE-08 [medium] prefetch 绕过 read budget/get_sem，scratch 拷贝且上限 64×row/256MiB
- Evidence: `prefetch_one` 直接 `s3.get_into_rdma(..., None)` 到 `vec![0u8; row_bytes]`（`get.rs:242-247`），不增加 `inflight_read_bytes`、不获取 `get_sem`、不检查 budget（对比正常 GET `get.rs:351-386`）；仅由 `PrefetchCache` 限制 64 项/256MiB（`lib.rs:163-165,719-744`），每项 clone key/ns/req 并 `spawn` 独立任务（`lib.rs:3586-3629,4050-4080`）。命中时再把 `Arc<Vec<u8>>` memcpy 进 slot（`get.rs:425,1234`）。
- Impact: 每引擎最多额外 64 个并发 S3 GET 与 256MiB scratch 内存（含 in-flight 预留），叠加在 `max_inflight_reads=32` 之上；预取流量不进入 `inflight_read_bytes`/预算/心跳需求，使 read admission ETA 低估真实队列；命中路径仍是 2 次数据拷贝且不记 `zero_copy_*`。
- Recommendation: prefetch 纳入同一 budget/semaphore 或设置独立限额并计入 `inflight_read_bytes`（或明确折扣）；命中后可将数据“移交”而非再次 memcpy（如缓存已绑定目标 slot 不可行时至少避免重复校验）。
- Confidence: high

### EE-09 [medium] kvcat delta 在读锁内合并/克隆/排序；retire 在写锁内 O(N) 双份克隆
- Evidence: `state.rs:1723-1802` `delta()` 持有 `namespaces.read()`：从 `since` 起遍历 log、`final_state.insert(a.key.clone(), Some(a.clone()))`（`1761`）、对所有 keys `sort()`（`1767`）、再逐 key clone 输出（`1770-1772`）、重排/截断至多 `TENTATIVE_MAX_KEYS=100_000` 的 claims 并 clone（`1783-1795`）。该函数由每个引擎 `DELTA_POLL_MS=1000` 轮询（`config.rs:8`，`lib.rs:2516-2599`）。`retire()`（`2463-2476`）持写锁：`present_keys()` clone 1M String（`320-322`），`tombstone_batch` 再 clone 到 `removed`（`699-707`）且 `append_delta(vec![], removed.clone())`（`707`）再整份 clone。
- Impact: 引擎落后较多（接近 8000 log）时每次轮询在 read 锁下做 O(delta entries + K log K) 克隆/排序，阻塞写锁（publish/claim/report）；N 实例重复相同计算。1M 对象 retire 在写锁内做 ~1M 次 tombstone（HashMap/BTreeSet 更新）+ ~3 份 key 列表克隆，且 API handler 在 tokio worker 线程同步执行（`api.rs:294-310`），期间该 ns 全部写请求停滞、多 worker 可能被 std 锁阻塞。
- Recommendation: delta 结果按 `(ns,since)` 缓存或在生成最终 adds/removes 前释放锁（先 `take` 所需 Delta 的轻量切片/Arc，锁外合并排序）；tombstone_batch 构造一份 Vec 后借用/Arc 而不是 `removed.clone()`；retire 改为后台分批任务并 `spawn_blocking`，API 尽快返回。
- Confidence: high

### EE-10 [medium] Python lookup 每键开销：metrics 标签构造、lookup_probe 重复探测、prefix_info O(P) 重算
- Evidence: `lookup()` 每 key 执行（`vllm_tier.py:320-390`）；命中时 `_metrics.inc("lookup_decisions_total", {"decision":"hit"})`（`367`）→ `Metrics.inc`（`metrics.py:226-228`）→ `_labels_key` 每次构造 dict→`sorted` generator→tuple（`metrics.py:208-211`）。`lookup_probe`（`lib.rs:3818-3835`）持 1 次 presence 读锁但顺序做 `maybe_present`/`is_absent`/`in_cooldown`/`is_tentative`；`is_tentative_key` 又调用 `maybe_present_key`（`presence.rs:520-526`）重复 hash + filter 探测。`prefix_info` 缓存键为 `(id(positions), len(positions))`（`request_state.py:78-90`），prefix 增长时重算 `compat.prefix_keys`（逐 key 调 `ctx.get_offload_key_position`，`compat.py:69-86`）、4 个 dict 与 packed arena。
- Impact: bench `tier_lookup`（FakeEngine）显示 present 2.05→1.92µs/key（新旧几乎持平），absent 0.33→1.24µs/key（新路径反而更慢），说明每键 Python 开销（含 metrics 与 prefix 构建）已盖过 FFI 收益；lookup 在 vLLM 调度线程持 GIL 逐 block 调用。长 prompt 增长时 prefix_info 每次新增 chunk 做 O(P) 工作 → 整请求 O(P²)。
- Recommendation: 预计算 label key 常量（如 `_HIT_KEY`）并让热指标直接用 `dict[key] += 1`；`lookup_probe` 合并为单次哈希/单次 filter 查询并避免 `is_tentative` 内重复 `maybe_present`；`prefix_info` 增量缓存（仅追加新 keys/新 pos，保持 prev_map 尾部更新）而非整体重建。
- Confidence: high

### EE-11 [medium] `_count_inflight` 每次 submit/每条 completion 全量扫描 `_jobs`
- Evidence: `vllm_tier.py:580-581` 每次 `sum(1 for j in self._jobs.values() if j.load == load)`；调用点：每次 `submit_load`（`460`）、`_flush_bucket` 后（`531`）、`submit_store`（`578`）、以及 `get_finished_jobs` 中对 `self._eng.poll()` 返回的**每条** completion 循环内（`599-665`，`665`）。
- Impact: 活跃 job 数 J、一次 poll 返回 M 条 completion 时，该轮做 M·J 次 Python 遍历；J=64、M=64 即 4096 次迭代/轮；J=512 时每轮数万次，且每 submit 也 O(J)，在 vLLM 调度热路径持 GIL 增加调度延迟。
- Recommendation: 维护 `self._inflight_loads/_puts` 整数计数（submit +1，completion -1，异常回滚），O(1) set_gauge。
- Confidence: high

### EE-12 [medium] GC 每 500ms tick 遍历全部 due backlog；逐 tombstone 扫全部 namespace
- Evidence: `gc.rs:574-616` 每 tick 用 `for (at_ms,_) in durable_due_index.iter()`、`temp_due_index.iter()`、`gc_retry_due.iter()` 累加 backlog 直到阈值；有 backlog 时主循环把间隔降到 500ms（`main.rs:186-219`，`gc.rs:570` 后 `report.due_backlog`）。淘汰选择 `gc.rs:498-514` 每 tombstone 都 `for (ns,st) in map.iter()` 并 clone 最优 leaf 的完整 key 元组。
- Impact: 1M due tombstones 时，每 500ms tick 遍历 1M BTreeSet 节点（2M 步/s，读锁下），而 `gc_max_purges_per_tick=2000` 使排空需要 ~250s，形成持续扫描开销；多 namespace（M 个）时每条淘汰额外 M 次 `leaf_index.first()` + M 次 String clone。GC 与 publish/report 写锁竞争。
- Recommendation: backlog gauge 改为维护计数或在 purge 时扣减，避免全量 iter；淘汰候选用全局（或每 ns 缓存 top）最小堆/BTreeSet 直接取全局最小，不要每 key 扫 ns。
- Confidence: high

### EE-13 [medium] Range 被忽略（200）时从 0 流式丢弃到首个目标偏移
- Evidence: `http1.rs:1138-1154` 收到 200 时校验 `row_end<=cl` 后设置 `stream_origin=0`、`range_ignored=true`；`1170-1189` 对每行先 `discard(gap)`（固定 8KB 栈缓冲循环读）再从流中写入；`get.rs:1011-1012` 仅递增 `get_seg_range_ignored` 后照常完成。
- Impact: 对偏移靠后、span 较小的请求，若代理/服务端不支持 Range，客户端会读取并丢弃从对象 0 到 `row.off` 的全部字节（segment 上限 `segment_max_bytes` 默认 256MiB，例如 8×20MiB 组中最后一行需多读 ~140–160MiB），带宽/CPU 放大可达数十倍，且占用 get timeout。
- Recommendation: 200 且 `req_start` 超过阈值（如 >2×span 或 >4×row_bytes）时直接失败并标记 `range_ignored` 让上层回退/禁用 segment；不要无界 discard。
- Confidence: high

### EE-14 [medium] segment PUT 额外整组 memcpy；失败回退串行逐 key 且先等 1s delete
- Evidence: `upload_segment_group` 分配 `Vec::with_capacity(row*key_count)` 并逐行 `body.extend_from_slice(slice)`（`put.rs:350-385`），而 legacy `upload_one` 直接借用 slot slice 传给 HTTP（`805,962`，无拷贝）。失败路径先 `delete_object_best_effort`（1s timeout，`228-237,516`），再 `fallback_upload_members` 内 `for m in members { upload_one(...).await }` 串行（`197-222`）。
- Impact: key_count=8、row=20MiB 时多 1 次 160MiB memcpy（按 ~10–20GB/s 估算 8–16ms）+ 160MiB 堆缓冲；失败回退时延迟叠加 k 个串行 PUT RTT（正常上限 `max_inflight_puts` 默认 3 并发）再加最多 1s 删除等待，放大尾延迟与重复写入流量。
- Recommendation: 回退路径改用与正常路径相同的 `perform_uploads` 窗口并发；`delete_object_best_effort` 放到后台/与回退并行（1s 超时不必阻塞）；segment 组在 `segment_max_bytes` 较大时考虑用 vectored I/O/分块发送减少一次全量拼装，或缩小默认组大小。
- Confidence: high

### EE-15 [medium] 基准结果非 HEAD；mocks3 双重拷贝、legacy JSON 路径、0.2ms 轮询、FakeEngine
- Evidence: `benches/results/loopback-1797937931.json` build_id `32b6a4e`，`profile-1797988695.json`/`profile-after.json` `91ca0ab`，`profile-1797989856.json` `adf7b34`，均非 HEAD `7def267`。loopback bench 用 `submit_put(..., json.dumps(meta))`（`loopback_bench.py:116-117`）而非 `submit_put_typed`，配置 `segment_max_chunks=0`（`43-56`），未测 segment/RDMA；`wait()` 轮询间隔 `time.sleep(0.0002)`（`100`），对 0.28–1ms/对象的 GET 延迟有可观的量化污染。mocks3 GET 先把整个 `obj.body.clone()`（`mocks3/api.rs:299`），Range 时再 `obj.body[rs..=re].to_vec()`（`306`），单次 GET 在服务端额外 2×row_bytes 拷贝；`profile_segments.py` 的 tier_lookup 使用 `CountingEngine(FakeEngine)`（`126-186,241-297`），非真实 `_native`。
- Impact: “GET 3.5–4.15 GiB/s / 0.28ms per 1MiB”等数字主要反映 Python+tokio+mocks3 拷贝+loopback 栈，不能归因于引擎零拷贝路径；当前 HEAD 的真实性能无基线；absent lookup 退化的实测结果未被 bench 结论强调。
- Recommendation: 以 HEAD 重建 `_native` 与 mocks3 后重跑，并把 `--mocks3-bin`、config hash、build_id 作断言；提供 engine-only/raw-socket 服务端（或零拷贝 mocks3 响应）与 segment/RDMA/多 key job 场景；计时用完成回调/事件而非 0.2ms 轮询。
- Confidence: high

### EE-16 [low] HTTP/PUT 每对象多层 BTreeMap/路径/签名分配；segment 行级 MAC/xxh3 String
- Evidence: PUT 每 key 在 `put.rs:841-857` 构造 10 项 BTreeMap（key/value 均 String），`http1.rs:2038-2057` 又新建 BTreeMap 对每项 `format!("x-amz-meta-{k}")` + `v.clone()`，`signed_headers`（`1553-1578`）再 clone host、加 date/sha256/Authorization；`sigv4.rs:354-384,495-551` 每次构造 canonical/string_to_sign/signature/auth String；`get_into_rdma` 先 `format!` raw_path 再 `canonical_uri` 得 encoded，签名内部又对 raw_path 再 `push_canonical_uri`（`http1.rs:1708-1720`，`sigv4.rs:357`），同路径编码两次。GET 成功路径还构造未使用的 `IntoResponse.xxh3` String（`http1.rs:988`，仅测试读取）。segment GET 每行 MAC 用 `kv_mac_hex_with_key` 分配 64B String（`get.rs:1043`，已有 `_into` 版本 `xxh3.rs:39`），range 响应每行 `format!("{:016x}")`（`http1.rs:1183`）。
- Impact: 估算 legacy PUT 每对象 60+ 次小堆分配（10 headers×2 层 + 4 签名头 + 路径/签名/head/xxh3/mac）与 2 次 header map 节点分配；GET 约 14 次/对象。对 1–20MiB row 网络时间占主导时为次要开销，但在小 row/loopback/高 QPS 下放大 CPU。segment 每 span 每行再 1–2 次小分配。
- Recommendation: 引擎直接构造 lowercase `x-amz-meta-*` header（`Cow<'static,str>`/Vec），`S3Store::put` 增加“已 prefixed”快速路径避免重建 map；签名复用同一 encoded path 字符串/栈缓冲；删除无用的 `IntoResponse.xxh3` 分配；segment MAC 用 `kv_mac_hex_with_key_into` 栈缓冲比较。
- Confidence: high

### EE-17 [low] dispatcher 每轮 O(n) 过期/调度扫描；kvcat heartbeat O(N²) 重算 shares
- Evidence: `expire_queued`（`lib.rs:2331-2355`）每次循环都 `drain` 整个 `q.reads` 到新 Vec 并重建，调用点 dispatcher 每轮（`3273`）与 timer（`3106`）；`select_next_job` 线性扫描全部 queued reads 求最小优先级、`q.reads.remove(i)` 平移 O(n)（`3224-3254`，容量 1024 `enqueue_get:3470`）；heartbeat 每秒 O(n) 扫描 queued reads（`2615-2626`）。kvcat `heartbeat`（`state.rs:2148-2193`）持 `instances.write()` 对每个心跳 clone/重建 active_ids 与 5 个 Vec、对全部实例重算 shares：N 实例即 N×O(N)/s。
- Impact: 队列压满（1024）且高 job 完成速率时，每 job 产生一次 ~1024 元素 Vec 重建 + 线性扫描 + 指针搬移（数十–百 KB memcpy/轮）；kvcat 在 N=500–1000 实例时每秒数十万–百万级元素运算与分配且全局写锁串行，限制多实例扩展。
- Recommendation: `expire_queued` 改为仅检查有 deadline 的堆/按需触发，或保留 Vec 原地 `retain`（避免分配）；读队列用 BTreeSet/小根堆按 priority（aging 可用定期重加权）；heartbeat shares 只在 demand/实例集变化或每秒固定节拍统一计算一次，而非每次心跳 O(N)。
- Confidence: high

## 4. 需运行/外部环境验证的声明
- 1M 对象规模下快照重建、`persist_state_inner` 克隆、reconcile、GC 扫描的真实耗时/内存：需在目标机器以 `KVS3_PROFILE_N=1000000 cargo test -p kvs3-kvcat profile_ -- --ignored --nocapture`（未执行）及真实 S3/文件持久化测；当前量化均为源码复杂度与常量估算。
- RustFS 真实 RDMA：NIXL `get_local_md` 返回的 metadata_b64 实际大小（决定每请求复制与 SigV4 哈希成本）、RDMA 直写延迟、decline/uncertain 回退路径开销；需真机 RustFS+NIXL。
- RustFS/代理对 HTTP Range 的支持（是否返回 206）与 200-ignored 放大实际影响（EE-13）。
- 真实 vLLM v0.35/main 下 lookup 每 block 调用频率、Python GIL 对 EngineCore 调度延时的实际影响（EE-10/11）。
- 当前 HEAD 的端到端吞吐/尾延迟及 segment/RDMA/prefetch 收益：需用与 HEAD 一致的 build 重建 `_native` 与 mocks3，并在真机直连 100GbE 下跑 engine-focused harness；现有 `benches/results`（build `32b6a4e`/`91ca0ab`/`adf7b34`）不能作为 HEAD 证据。
- 多实例（N≥100）heartbeat/delta/report 的 kvcat CPU 与锁等待需压测验证。

## 5. 总体结论 + Top 5 优先项
数据面 GET/PUT 的零拷贝、流式校验、栈上 key 与 packed FFI 是实打实的优化，调度/预算/背压框架完整；主要风险集中在 **kvcat 控制面默认配置与规模化路径**（快照重建风暴、持久化读锁整表 clone、reconcile 重复全表扫描、report/delta 持锁重活），以及引擎侧 publish 队列 O(Q²) 和 prefetch/segment 的旁路成本。基准结果不能直接支撑当前 HEAD 的性能结论。

Top 5 优先项：
1. **修复 kvcat 快照/持久化放大（EE-01/EE-02）**：快照重建按 delta/持久化节拍门控与增量构建；`persist_state_inner` 的 `from_ns` 深拷贝移出读锁并分片序列化。
2. **reconcile `sweep_segments` 单次 referenced 构造（EE-03）**：页循环内只做 O(page) 判断，直接复用/维护 `seg_refs`，避免启动期 O(N·pages)。
3. **引擎 publish 队列去 O(Q²)（EE-04）**：HashMap 索引 + 锁外 dedupe/选择，消除 backlog 时对全局 control 锁的长时间占用。
4. **segment GET 与 prefetch 热路径治理（EE-07/EE-08）**：segmap 后置/本地缓存、去掉重复克隆；prefetch 纳入 budget/sem 或独立限额并计入需求。
5. **Python 热路径与基准重建（EE-10/EE-11/EE-15）**：O(1) inflight 计数、预计算 metrics label key、增量 prefix_info；以 HEAD 重建并补充 engine-only / segment / RDMA 基准，替换 mocks3 双重拷贝与 0.2ms 轮询。