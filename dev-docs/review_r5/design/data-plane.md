# 数据面：读写执行、接收路径、端点健康、RDMA 与段格式

> 本分册细化 `R5_DEV_PLAN.md` 第 2、3 节，归属契约为 §3.2（1）–（3）、`EndpointSet` 与数据面开关，覆盖 17 个工作项、71.5 人日。
> 代码基线 commit `7cf9893e36`，所有 `path:line` 指该提交；`vllm-0.35.0:`、`rustfs-1.1.0:` 指对应上游源码。标“新增”的文件与函数在基线中不存在。
> 数字标注沿用主文档：**实测**、**引用**、**推导**、**【待实测】**、**【待核实】**。标“模型”的是仿真脚本的结果，只证明算法，不代表真机性能。70B 指 `deploy/vllm/llama31-70b.json`（20 MiB/64 token）。
> 契约变更记录见第 6 节，已全部并入主文档。

## 1. 范围与现状

### 1.1 今天的读写路径

**读。**
1. `submit_get_packed`（`crates/kvs3-engine/src/lib.rs:4012`）把作业放进 `QueueState.reads`；`dispatcher_loop`（`crates/kvs3-engine/src/lib.rs:3268`）按剩余字节加老化选一个，为它 `tokio::spawn` 一次 `run_get_job`。
2. `run_get_job` 用一个 `FuturesUnordered` 在**同一个任务里**轮询该作业的全部对象（`crates/kvs3-engine/src/get.rs:1446`、`crates/kvs3-engine/src/get.rs:1454`）：内核拷贝与 xxh3 都落在一个核上。
3. 每个对象依次经过 closed/draining 与熔断检查、冷却表、字节预算循环（`crates/kvs3-engine/src/get.rs:347-376`）、`get_sem`（`crates/kvs3-engine/src/get.rs:382`）、预取缓存锁、control 锁（`crates/kvs3-engine/src/get.rs:447`），然后发请求。
4. `perform_into`（`crates/kvs3-common/src/s3/http1.rs:765`）先读 ≤8 KiB 的头，再循环读正文；每次 read 建一个定时器（`crates/kvs3-common/src/s3/http1.rs:579-589`），单次至多 1 MiB（`crates/kvs3-common/src/s3/http1.rs:973`），边收边算 xxh3。
5. 首个失败行停止派发（`crates/kvs3-engine/src/get.rs:1488`）；截止期之后到达且已校验的行仍被丢弃（`crates/kvs3-engine/src/get.rs:727-729`）。

**写。** `run_put_job`（`crates/kvs3-engine/src/put.rs:1210`）对整作业取预算、对整作业 claim（1 s 超时，`crates/kvs3-engine/src/put.rs:1506`）、上传，全部结束后才把成功的行放进发布队列（`crates/kvs3-engine/src/put.rs:1650-1667`）。

**健康。** 端点按请求轮询（`crates/kvs3-common/src/s3/http1.rs:1547-1551`），没有健康状态；读写各一个熔断器，看错误率与 p99（`crates/kvs3-engine/src/breaker.rs:163-181`），写就绪同时要求读熔断关闭（`crates/kvs3-engine/src/lib.rs:1322`）。

**全局锁。** `control` 一把 `Mutex` 同时保护开关、换代状态、`seq`、上报缓冲、发布队列、frontier 计数和 S3 句柄（`crates/kvs3-engine/src/lib.rs:566`），lookup、每个 GET、每次上报都要取它。

### 1.2 可度量的问题与去向

| 今天可测到的现象 | 依据 | 工作项 | 之后 |
|---|---|---|---|
| 处理 4,096 个不同前缀后，第二次出现也不再写入 | `crates/kvs3-engine/src/lib.rs:1272` | DP-02 | 10 万前缀后写入率 ≥95% |
| 取消计入写熔断；写探针访问未授权键，打开后不再恢复 | `crates/kvs3-engine/src/put.rs:1253-1259`、`crates/kvs3-engine/src/lib.rs:3171-3174` | DP-02 | 1,000 次取消后仍关闭；≤2×`open_s` 恢复 |
| 单作业吞吐上限 3.2–7.5 GB/s（推导） | `crates/kvs3-engine/src/get.rs:1454` | DP-03 | ≥10.35 GB/s |
| 多个长加载同时在截止期截断，已到达的行被丢弃 | `crates/kvs3-engine/src/get.rs:727-729` | DP-04 | 截断率 <1% |
| 0.1% 的瞬时错误使 2,048 键作业有 87% 的概率被截断（推导） | `crates/kvs3-engine/src/get.rs:1488` | DP-05 | <1% |
| 端点黑洞：每个冷命中白等一个截止期，熔断器看不见 | `crates/kvs3-engine/src/get.rs:640-643` | DP-06 | ≤0.5 s 摘除，其后零等待 |
| 链路饱和即误熔断，读写同停 30 s | `crates/kvs3-engine/src/breaker.rs:175` | DP-06 | 0 次 |
| 8 实例时 70B 最短可准入 298,048 token（推导） | `crates/kvs3-engine/src/budget.rs:189` | DP-08 | 3,520 token（推导，11.5 GB/s） |
| 首轮每行 5,120 次缺页；每 GB 0.21–0.31 CPU·s（推导） | `vllm-0.35.0:vllm/v1/kv_offload/tiering/spec.py:428` | DP-12、DP-13 | 稳态缺页 ≤1 次/行；≤0.30 |
| 持锁 panic 使 EngineCore 退出，后台循环 panic 后静默消失 | `crates/kvs3-engine/src/lib.rs:2264-2296` | AV-06 | 降级为 MISS，进程存活 |
| 预算差一行也丢弃整作业；claim 超时 1 s 即放弃 | `crates/kvs3-engine/src/put.rs:1282`、`crates/kvs3-engine/src/put.rs:1506` | DP-14 | 写出可负担的最长前缀 |
| 每键 `read_ready` 取 control 锁与熔断器锁；发布去重 O(Q²) | `crates/kvs3-engine/src/lib.rs:1295`、`crates/kvs3-engine/src/lib.rs:257-270` | DP-15 | 锁 0 次；4,096 条 ≤1 ms |
| 段行的位置与校验值来自同一响应，空 MAC 跳过校验 | `crates/kvs3-engine/src/get.rs:1042` | CS-06 | 每个区间响应自校验 |
| 段映射失败使整作业失败；temp 对象先访问主桶 | `crates/kvs3-engine/src/get.rs:1172-1177`、`crates/kvs3-engine/src/get.rs:577-635` | CS-07 | 缓存命中时零往返 |
| 段写入多拷贝一份整组正文 | `crates/kvs3-engine/src/put.rs:350` | CS-08 | 0 次额外拷贝 |
| RDMA 库找不到时静默回落；整区注册阻塞启动；隔离只有 T＋5 s | `crates/kvs3-engine/src/rdma.rs:122`、`crates/kvs3-engine/src/lib.rs:3748`、`crates/kvs3-engine/src/lib.rs:172-176` | DP-19、DP-20 | 自动发现；后台注册；按应答结算 |
| MAC 只覆盖 xxh3 文本，不覆盖正文与位置 | `crates/kvs3-common/src/xxh3.rs:28` | SE-06 | 正文、键、ns、偏移任一字节被改均失败 |

### 1.3 目标结构

```text
 调度线程（GIL 内，不取 control 锁）
   admission_probe ─► hot 位图 ─► Presence ─► ReadExec.demand ─► BwEstimator            (DP-08、DP-15)
   submit_get ──────► ReadJob（ns、计划、逐行码）─► ReadExec.core{ready, live}           (DP-03、DP-04)
   poll ◄──────────── completions ◄── 使作业进入终态的那一方发布，恰好一次
 ───────────────────────────────────────────────────────────────────────────────────────
 引擎 runtime（10 个 kvs3-io 线程）
   lane × max_inflight_reads：等就绪 ─► PermitGate（DP-07）─► 选行 ─► fetch_row ─► 结算
        fetch_row：EndpointSet.pick ─► GET（Range＋If-Match 续传）─► 256 KiB 收一段、哈希一段 ─► 槽位
   节拍器 20 ms：活跃速率、停发与放弃、首字节预算、硬截止期、窗口增减                         (DP-04、DP-06)
   端点探测与恢复（引擎与 kvcat 共用 EndpointSet）                                          (DP-06)
   写作业：预算前缀 ─► claim（可重试）─► PUT kv/ 或 seg2/ ─► 逐行入 PublishQueue             (DP-14、CS-08)
   supervise()：循环 panic 后退避重启；FFI 边界 catch_unwind ─► FAILED 位 ─► 全部 MISS       (AV-06)
 ───────────────────────────────────────────────────────────────────────────────────────
 槽区（vLLM 共享内存）：预缺页线程只映射已驻留的块（DP-12）；RDMA 注册分块（DP-19）；
   SlotGuard 位图：加载中与隔离中的槽位不得再次交给读作业（DP-03、DP-20）
```

### 1.4 公共约定

**文件布局**（全部新增；工作项列为首次引入者）

| 路径 | 内容 | 工作项 |
|---|---|---|
| `crates/kvs3-engine/src/frontier.rs`、`crates/kvs3-kvcat/src/frontier.rs` | 引擎侧与 kvcat 侧的两代有界计数表 | DP-02 |
| `crates/kvs3-sync/src/{job_state,lock}.rs` | 作业状态字；忽略中毒的锁封装（crate 由 EN-08 建立，loom 可检） | DP-03 |
| `crates/kvs3-engine/src/read_exec.rs` | 执行器、lane、节拍器、停止规则 | DP-03、DP-04 |
| `crates/kvs3-common/src/s3/endpoints.rs`、`crates/kvs3-common/src/s3/row_get.rs` | 端点集合；新 GET 路径（看门狗、续传、接收循环） | DP-06、DP-05、DP-12 |
| `crates/kvs3-common/src/supervise.rs` | 循环监督，引擎与 kvcat 共用 | AV-06 |
| `crates/kvs3-sync/src/publish.rs` | 发布队列（泛型；引擎 crate 在 `--cfg loom` 下无法编译，所以放在这里） | DP-15 |
| `crates/kvs3-common/src/segidx.rs`、`crates/kvs3-common/src/mac2.rs` | 段索引编解码；MAC v2 | CS-06、SE-06 |
| `crates/kvs3-engine/src/{placement,pack}.rs` | 放置缓存；打包器 | CS-07、CS-08 |

现有 `http1.rs` 的 `get_into` 路径保持不动，只服务 `read_exec=v1`，随 R5.3 删除旧路径时一起移除；除连接池与 `EndpointSet` 外，新旧两条路径不共享可变状态，便于独立回退。

**引擎侧开关**。EN-04 的 `FeaturesCfg` 逐项加字段，`EngineConfig::parse` 末尾一次性解析成只读的 `Feat`，运行期不再解析字符串。组合规则在同一处判定，不满足时降级并记 `event=feature_downgraded`：

| 条件 | 结果 |
|---|---|
| `read_exec=v2` 且（`rdma.mode≠http` 或 `io.segment_max_chunks≥2`） | 按 v1 运行；DP-20 合入后 `rdma=on` 可与 v2 同用 |
| `read_stop`、`admission_bw=v2`、`seg2_read`、`rdma=on` 而 `read_exec=v1` | 该项按关闭处理 |
| `admission_bw=v2` 而 `read_stop=false` | `admission_bw` 按 v1：乐观准入靠停止规则限损（ADR-03） |
| `endpoint_health` 与 `read_exec=v1` | 只作用于选端点、连接超时与熔断口径；停滞判死需要新 GET 路径 |
| `seg2_write` 而 `seg2_read=false` | 写关闭 |

tier 侧按同一张表求值（`design/tier-policy.md` 2.3 节的“依赖”列）。Python 选用哪套准入式与截止期式取决于求值后的结果，而不是配置原文；两侧规则必须同一次提交修改。

**锁规则**（三条，代码评审按此检查）
1. 新代码只用 `kvs3_sync::Lock<T>`、`RwLk<T>`：中毒时取回内部值并计数，不再级联 panic。
2. 任一线程同一时刻只持有 `control`、`presence`、`exec.core`、`publish`、`reports`、`budget`、`bw`、`frontier` 中的一把；持锁期间不 await、不分配大块内存、不做 I/O。
3. lookup、准入、提交、`poll`、就绪判断不得取 `control`。调试构建里这些入口设置线程局部标志，`control.lock()` 见到标志即断言失败。

**时间与单位**：进程内一律用 `mono_now_ms()`；速率为字节/秒的 `f64`；行大小恒等于 `row_bytes`。

### 1.5 与其他分册的接口

| 接口 | 方向 | 约定 |
|---|---|---|
| `complete(kind, …, hint, …)`、`Outcome`、逐行码（DP-01） | 使用 | 读作业全部行成功时不带 `hint`，否则 `hint` 取结束原因（见 DP-04） |
| `PermitGate`、`Budget::server_share()`、`HbPacer`（DP-07） | 使用 | lane 先确认有活再取许可，空闲时不占许可；生效上限统一经 `set_read_limit()` 写入；心跳上报的 `get_permits_cap` 取 `permits_cap()`＝min(`max_inflight_reads`, ⌊拥塞窗口⌋)（DP-06）；存活作业数由 0 变 1 时触发 `HbPacer` 的“开始读”事件 |
| `demand() -> Demand{backlog_bytes, used_bps, min_deadline}` | 提供给 DP-07 | 心跳的积压（`backlog_bytes` 含在途行）、实际速率与截止期 |
| `admission_probe`（DP-08） | 提供给 DP-09 | 入参与返回值见 §3.3 |
| `enqueue_publish_row`、`est_ms`（DP-11） | 使用、提供 | 写作业逐行入队；`PutMeter` 给出 `est_ms` 所需速率 |
| 原因位 `block`、`write_block`（AV-01、CS-01） | 使用 | DP-15 之后由唯一的设置函数在一把小锁内同步到就绪位图 |
| kvcat 侧两代 frontier 表 | 提供给 CP-07 | DP-02 已移出目录锁；CP-07 只删除残余的全表 retain |
| 时延样本与计数 | 提供给 EN-14 | 本分册只定义采样点，导出格式由 EN-14 决定 |
| `EndpointSet`、`supervised` | 提供给 kvcat（CP-01、CP-10、AV-08） | 同一份代码；kvcat 用 `[features].endpoint_health` 控制，并经 `env.spawn` 派生监督循环 |
| seg2 行的放置字段 | 提供给 CP-09、CS-09 | 见 CS-06 设计 1；段表与其持久化由 CS-09 提供 |

## 2. P0 工作项

### DP-02 写路径止血：frontier 淘汰、即时上报、取消不计熔断与授权键探针

**目标与关联问题**：RC-02、RC-05、RC-10、RC-41。完成后二次命中写入不随运行时间衰减；计数回执从最长 1 s 降到 p99 ≤50 ms；只有服务端真的出错才计入写熔断；探针只碰授权键，熔断打开后 ≤2×`open_s` 恢复（KPI-10）。

**现状**
- `frontier_counts` 是 control 锁下的 `HashMap<String, u32>`，满 `FRONTIER_COUNTS_CAP=4096`（`crates/kvs3-engine/src/lib.rs:147`）后新键直接丢弃（`crates/kvs3-engine/src/lib.rs:1269-1276`），只在换命名空间时清空（`crates/kvs3-engine/src/lib.rs:2175`）。
- 上报链路：`note_frontier_packed`（`crates/kvs3-engine/src/lib.rs:3914`）→ control 锁下的缓冲（`crates/kvs3-engine/src/lib.rs:1195`）→ 1 Hz 的 `report_loop`（`crates/kvs3-engine/src/lib.rs:2823`）→ kvcat 按不同请求计数（`crates/kvs3-kvcat/src/state.rs:1977-1990`）→ 回执写回（`crates/kvs3-engine/src/lib.rs:2871-2873`）。平均 0.5 s、最长 1 s 才有结果，而 4K token 的重算只要 0.215 s（推导），首个 store 作业来临时计数仍是 0。
- kvcat 的计数表没有条数上限（6 h 过期，`crates/kvs3-kvcat/src/state.rs:21`），而 `report` 不论内容都先取目录写锁（`crates/kvs3-kvcat/src/state.rs:1904-1910`）。只把上报提速而不改这里，100 个实例每秒几千次的计数上报会与 claim、publish 争同一把锁；GC 或整表持久化持锁期间回执也回不来。
- 取消、过期、排空在七处被记为写错误：`crates/kvs3-engine/src/put.rs:301`、`crates/kvs3-engine/src/put.rs:326`、`crates/kvs3-engine/src/put.rs:508`、`crates/kvs3-engine/src/put.rs:787`、`crates/kvs3-engine/src/put.rs:820`、`crates/kvs3-engine/src/put.rs:1059`、`crates/kvs3-engine/src/put.rs:1259`；403 等配置错误也走 `crates/kvs3-engine/src/put.rs:1059`。
- 半开探针：读用 LIST `kv/`（`crates/kvs3-engine/src/lib.rs:3154`），写用 HEAD `_kvs3_probe_write`（`crates/kvs3-engine/src/lib.rs:3173`）。后者不在授权前缀内，最小权限账号得到 403，写熔断一旦打开就不再关闭。

**设计**

1. 两代有界计数表。键为 36 字节原始键，不再为每个键分配字符串：

```rust
// crates/kvs3-engine/src/frontier.rs（新增）
pub(crate) const GEN_CAP: usize = 65_536;     // 每代条数；最近 65,536 个不同键必在表内
const TTL_MIN: u32 = 360;                      // 与 kvcat 的 FRONTIER_TTL_MS 一致（6 h）

#[derive(Clone, Copy, Default)]
struct Ent { req: u32, seen_min: u32, local: u8, remote: u8 }   // 12 B
type Map = HashMap<[u8; 36], Ent, IdBuild>;    // IdBuild：取键的前 8 字节作哈希，键本身已是散列值

pub(crate) struct FrontierTable { cur: Map, prev: Map }

impl FrontierTable {
    fn touch(&mut self, k: &[u8; 36], now: u32) -> &mut Ent {
        if !self.cur.contains_key(k) {
            let old = self.prev.remove(k);
            if self.cur.len() >= GEN_CAP {
                std::mem::swap(&mut self.cur, &mut self.prev);
                self.cur.clear();               // 保留容量：不在 GIL 内归还大块内存
            }
            self.cur.insert(*k, old.unwrap_or_default());
        }
        let e = self.cur.get_mut(k).expect("inserted above");
        if now.saturating_sub(e.seen_min) > TTL_MIN { *e = Ent::default(); }
        e.seen_min = now;
        e
    }
    /// 本实例见到一次。只数不同请求（req 为请求号的 xxh3 低 32 位），饱和于 2。
    pub fn note(&mut self, k: &[u8; 36], req: u32, now: u32) -> u8 {
        let e = self.touch(k, now);
        match e.local { 0 => { e.local = 1; e.req = req } 1 if e.req != req => e.local = 2, _ => {} }
        e.local.max(e.remote)
    }
    pub fn receipt(&mut self, k: &[u8; 36], count: u32, now: u32) {
        let e = self.touch(k, now);
        e.remote = e.remote.max(count.min(2) as u8);
    }
}
```

   两张表按 `GEN_CAP` 预分配，每条约 49 B，共约 12.8 MB（推导）；`clear` 只重置控制字节（约 131 KB，十几微秒）。表有自己的 `Mutex`，`note_frontier*` 与 `frontier_count` 不再取 control。非 36 字节的键不进表，计数恒为 0。

2. 即时上报。`note` 之后把（键，请求标签，时刻）放进 `outbox`（上限 4,096 条）并 `notify_one`；新循环独占发送：

```rust
async fn frontier_loop(inner: Arc<EngineInner>) {
    loop {
        inner.frontier.wake.notified().await;
        tokio::time::sleep(Duration::from_millis(5)).await;             // 合并同一调度步的多个请求
        let batch = inner.frontier.take(512, Duration::from_secs(10));  // 超过 10 s 的条目作废，口径同 HEAD
        if batch.is_empty() { continue; }
        match timeout(Duration::from_secs(2), report_frontier(&inner, &batch)).await {
            Ok(Ok(counts)) => inner.frontier.apply(counts),
            _ => { inner.frontier.requeue(batch); tokio::time::sleep(Duration::from_millis(500)).await }
        }
        if inner.frontier.has_more() { inner.frontier.wake.notify_one(); }
    }
}
```

   同一时刻至多一批在途，批间隔 ≥5 ms，所以每实例 ≤200 次/s。`ReportRequest` 只填 `frontier`，其余为空；`report_loop` 不再携带 frontier。跨实例的第二次出现经 5 ms 合并加一次往返得到回执，约 6–8 ms（推导）。
   本实例见到的第二次由 `local` 直接得出 2，不等 RPC；kvcat 停机时单实例二次命中仍然有效。

3. kvcat 侧的有界表（ADR-08 的另一半）。计数移出 `NsState`，全进程一张、独立一把锁，换代规则与引擎侧相同：

```rust
// crates/kvs3-kvcat/src/frontier.rs（新增）
const GEN_CAP: usize = 917_504;                // 每代 2^20 个桶 × 7/8；24 B＋1 B 控制字节，两代共 52 MB
struct Ent { req: u32, seen: u32 }             // 首个请求号的散列；最近一次出现的分钟数，最高位＝已见到第二个不同请求
pub struct FrontierCounts { cur: HashMap<[u64; 2], Ent, IdBuild>, prev: HashMap<[u64; 2], Ent, IdBuild> }
impl FrontierCounts {
    /// 键为 xxh3_128(ns ‖ 0x00 ‖ kid)，全部命名空间共用；返回 1 或 2。6 h 未出现的条目视为新键
    pub fn note(&mut self, ns: &str, kid: &str, req: &str, now_min: u32) -> u32;
}
```

   `report` 先在这把锁内处理 `frontier`；`access`、`absent`、`corrupt` 全空时随即应答，不触碰目录锁。ns 的活跃时间由心跳维护，回收条件去掉“frontier 为空”（`crates/kvs3-kvcat/src/gc.rs:304`），GC 的全表扫描（`crates/kvs3-kvcat/src/gc.rs:563`）一并删除。计数不持久化（CP-02 恒写空表），kvcat 重启只会让少数前缀多等一次出现。

4. 熔断口径。删除上述七处 `record_error` 与两处 `record_success`（`crates/kvs3-engine/src/put.rs:491`、`crates/kvs3-engine/src/put.rs:1026`），统一由一个函数按最终结果记账，成功不会被记两次：

```rust
/// 只有服务端明确出错或无应答才是写熔断样本；取消、过期、跳过、配置错误都不是。
pub(crate) fn note_put(inner: &EngineInner, code: u8, rows: u64, elapsed_s: f64) {
    let (sample, result) = match code {
        FAIL_OK => (Some(true), "written"),
        FAIL_TRANSIENT => (Some(false), "error"),
        FAIL_CANCELLED => (None, "cancelled"),
        FAIL_SKIPPED => return,                    // 原因（budget、busy、exists、unclaimed）由产生处计数
        _ => (None, "error"),                      // CONFIG 已在判定处经 record_config_error 告警，不停写
    };
    if let Some(ok) = sample { inner.write_breaker.lock().unwrap().record(now_s(), ok, elapsed_s); }
    inner.metrics.write_rows(result, rows);        // write_rows(result: &'static str, rows: u64)
}
```

5. 授权键探针。`probe_key = kv/_kvs3_probe/{inst16}`，`inst16` 为 `SHA-256(instance_id)` 前 16 位十六进制（§3.5）。写探针 PUT 16 字节（内容即 `inst16`），读探针 HEAD 同一键，200 与 404 都算存活；两者超时 2 s。初始化完成后另在后台 PUT 一次，失败不影响就绪：DP-06 的 GET 恢复探测需要这个对象存在。401/403 记配置错误并保持打开，下一轮再试。该键第二段以 `_` 开头，不是命名空间；HEAD kvcat 的发现逻辑也会跳过它（`crates/kvs3-kvcat/src/reconcile.rs:424`）。每实例一个对象，反复覆盖，不会增长。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/frontier.rs`（新增） | `FrontierTable`、`outbox`、`frontier_loop` | 如上 |
| `crates/kvs3-engine/src/lib.rs` | `ControlState.frontier_counts`、`enqueue_frontier_count`、`queue_frontier`、`note_frontier*`、`frontier_count`、`report_loop`、`spawn_loops`、`attempt_switch` | 换成新表；换命名空间时清空两代与 `outbox` |
| `crates/kvs3-engine/src/lib.rs` | `timer_loop` | 两个探针换键、换方法 |
| `crates/kvs3-engine/src/put.rs` | 上列七处 `record_error`、两处 `record_success` | 改走 `note_put` |
| `crates/kvs3-kvcat/src/frontier.rs`（新增） | `FrontierCounts` | 见设计 3 |
| `crates/kvs3-kvcat/src/state.rs`、`crates/kvs3-kvcat/src/gc.rs` | `report`、`frontier_count`；`gc_tick`、`reclaim_namespaces` | 计数移出目录锁；删除全表扫描与回收条件 |
| `crates/kvs3-common/src/key.rs` | `inst16()` | 新增 |
| `crates/kvs3-engine/src/lib.rs`（测试） | `st1_bounds_keep_control_maps_bounded`、`run_put_job_write_not_ready_skips_and_cancel_counts_write_breaker` | 旧断言固化了缺陷，改为新口径 |

**配置、指标、日志**
- 配置：无。
- 指标：`write_rows_total{result}`，本项填 `written`、`cancelled`、`error`；引擎计数器 `frontier_len`、`frontier_dropped`、`frontier_rtt_ms`。
- 日志：`event=probe_failed`，字段 `op`、`status`；`event=write_breaker_open`，字段为窗口内样本数与错误数。

**兼容、开关与回滚**：协议不变，HEAD kvcat 对只含 `frontier` 的上报照常应答，但每次都取目录写锁，所以按主文档 §6.1 先升 kvcat、后升引擎。最小权限策略须允许引擎对 `kv/*` 的 Get 与 Put（§3.1 已含）。无开关：旧行为没有保留价值，回滚随发布。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP02-U1 | unit | 先记 4,096 个不同键，再用两个请求各记一次第 4,097 个键 | 计数为 2（HEAD 为 0，红；存档 `proof/red/RC-02.json`） |
| DP02-U2 | unit | 同一请求重复 100 次；65,536 个新键之后再查；TTL 到期 | 计数 1；仍可查到；归零 |
| DP02-U3 | unit | 随机操作与朴素 LRU 模型对照 10⁶ 步 | 最近 65,536 个键的计数全部一致 |
| DP02-U4 | unit | kvcat：200 万个不同键之后，对最近 90 万个键各以第二个请求再记一次；另一线程持目录写锁 200 ms 时发送只含 `frontier` 的上报 | 计数全部为 2，表内存 ≤55 MB；上报 ≤5 ms 返回（HEAD 内存随键数增长、上报被锁住，红） |
| DP02-E1 | engine | 假 kvcat，每秒 100 个新前缀，共 1,000 个 | 从 `note` 到 `frontier_count` 可见 p99 ≤50 ms（HEAD 约 1 s，红） |
| DP02-E2 | engine | kvcat 停 5 s 后恢复 | `outbox` ≤4,096；恢复后 ≤1 s 全部有回执 |
| DP02-E3 | engine | 1,000 个写作业在 `drain` 中取消 | 写熔断关闭，窗口错误数 0（HEAD 第 20 个后打开，红） |
| DP02-C1 | contract | 最小权限账号下打开写熔断（`open_s=2`） | ≤4 s 关闭；访问日志只有 `kv/_kvs3_probe/`（HEAD 恒 403，红） |
| DP02-X1 | e2e | 10 万个不同前缀各出现两次，间隔 ≤3 万个前缀 | 写入率 ≥95%，首尾各 1 万个前缀之差 ≤1 个百分点（KPI-10） |

**验收标准**：上表全绿；KPI-10 达标；`frontier_count` 与 `note_frontier*` 的代码路径不再出现 control 锁。

**任务拆分**：① 引擎侧 `FrontierTable` 与对照测试（0.5 日）；② `outbox`、`frontier_loop`、FFI 改接（0.5 日）；③ kvcat 有界表与免目录锁的上报（0.5 日）；④ 熔断口径与 `write_rows_total`（0.4 日）；⑤ 探针与最小权限用例（0.35 日）；⑥ 长跑与存档（0.25 日）。合计 2.5 日。

**风险**：写入率上升后写预算会更早用尽，`write_budget_denied` 增加属于预期；超出部分由 DP-14 按前缀截断。请求号散列碰撞（2⁻³²）最多让一次首见被当成二次命中，无害。

## 3. P1 工作项

### DP-03 对象级读执行器与完成协议

**目标与关联问题**：RC-04、RC-07、RC-39。单作业吞吐随 lane 扩展到链路上限（KPI-01）；全部作业共用一个就绪集与一套并发上限；完成恰好一次，完成之后槽位不再被写。

**现状**
- 派发与并发：`dispatcher_loop` 每作业一个任务（`crates/kvs3-engine/src/lib.rs:3268`），作业内 `FuturesUnordered` 单任务轮询（`crates/kvs3-engine/src/get.rs:1454`）。作业级排序只决定启动次序，启动后各作业在 `get_sem` 上先到先得，剩余字节优先不再起作用。
- 完成项在任务末尾构造，panic 时另行合成（`crates/kvs3-engine/src/lib.rs:3318-3326`）；`active_jobs` 归零即视为排空（`crates/kvs3-engine/src/lib.rs:4233`）。
- 每个对象开始时读取**当前**命名空间（`crates/kvs3-engine/src/get.rs:396`），而不是提交时的。
- 截止期为 `Duration::from_secs_f64`（`crates/kvs3-engine/src/lib.rs:3503`），传入 1e30 之类的值会 panic。

**设计**

1. **作业状态字**，放在可被 loom 穷举的 `kvs3-sync`。终态定义为 `inflight==0 且 next≥stop`；它是吸收态，所以恰有一次 CAS 跨入，跨入者独占发布权——不论它是 lane、节拍器还是排空线程：

```rust
// crates/kvs3-sync/src/job_state.rs（新增）。高位到低位：next | inflight | done | stop，各 16 位
pub struct JobState(AtomicU64);
#[derive(Clone, Copy)]
pub struct Word { pub next: u16, pub inflight: u16, pub done: u16, pub stop: u16 }
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edge { Open, Final }                 // Final：本次操作使作业进入终态，调用者必须发布完成项

impl Word { fn last(self) -> bool { self.inflight == 0 && self.next >= self.stop } }
impl JobState {
    fn step(&self, f: impl Fn(Word) -> Option<Word>) -> Option<(Word, Word)> {
        let mut cur = self.0.load(Acquire);
        loop {
            let (old, new) = (Word::from(cur), f(Word::from(cur))?);
            match self.0.compare_exchange_weak(cur, new.into(), AcqRel, Acquire) {
                Ok(_) => return Some((old, new)),
                Err(c) => cur = c,
            }
        }
    }
    pub fn issue(&self) -> Option<u16> {
        self.step(|w| (w.next < w.stop).then(|| Word { next: w.next + 1, inflight: w.inflight + 1, ..w }))
            .map(|(old, _)| old.next)
    }
    pub fn settle(&self) -> Edge {
        let (_, n) = self.step(|w| Some(Word { inflight: w.inflight - 1, done: w.done + 1, ..w })).unwrap();
        if n.last() { Edge::Final } else { Edge::Open }
    }
    /// 停止派发：stop 降到 next。已无可派发的行时什么也不做并返回 Open，所以不会重复发布
    pub fn halt(&self) -> Edge {
        match self.step(|w| (w.next < w.stop).then(|| Word { stop: w.next, ..w })) {
            Some((_, n)) if n.last() => Edge::Final,
            _ => Edge::Open,
        }
    }
}
```

   行按 0…n−1 次序派发，因此“停止失败行之后的派发”等价于 `halt()`。`settle` 的 AcqRel 使最终发布者看得到全部行码与槽位写入。

2. **作业与执行器**

```rust
// crates/kvs3-engine/src/read_exec.rs（新增）
pub(crate) struct ReadJob {
    pub spec: GetJob,                 // 键、父键、位置、槽号的紧凑数组，沿用现有类型
    pub ns: Arc<str>,                 // 提交时钉住；换代时在途作业按旧命名空间读完（CS-05 只在权重未变时才允许不排空就切换）
    pub plan: JobPlan,                // DP-04；本项只用其中的硬截止期
    st: JobState,
    codes: Box<[AtomicU8]>,           // 初值 FAIL_CANCELLED：从未派发的行就是“取消”
    rx: AtomicU64,                    // 已收正文字节，含未完成的行
    ok_rows: AtomicU32, retries: AtomicU32,
    bad: AtomicU32,                   // 最靠前的失败行，初值 n；其后的行不能再延长前缀
    first_get_ms: AtomicU32, first_byte_ms: AtomicU32,   // 相对提交时刻的毫秒加 1；0＝未发生
    end: AtomicU8,                    // 结束原因，首个写入者有效
    abort: AbortFlag,                 // AtomicBool＋Notify：放弃在途行
}
pub(crate) struct ReadExec {
    core: Lock<Core>,                 // 只护下面两个 Vec
    bits: AtomicU32,                  // BREAKER | EP_DOWN | DRAIN | CLOSED。任一位非 0 即不接收；除 DRAIN 外（NO_ISSUE）也不派发
    ready_len: AtomicUsize,
    active: AtomicUsize,              // 已接收而未发布完成项的作业数
    wake: Notify, idle: Notify, live: Notify,
    gate: PermitGate,                 // DP-07；其合入前为容量 max_inflight_reads 的同型实现
    slots: SlotGuard,                 // 每槽 1 位：加载中或隔离中
    rx_total: AtomicU64, lanes: usize,
}
struct Core { ready: Vec<Arc<ReadJob>>, live: Vec<Arc<ReadJob>> }     // 均 ≤1,024

impl ReadExec {
    pub fn submit(&self, inner: &EngineInner, j: Arc<ReadJob>) {
        let n = j.spec.len();
        if n > u16::MAX as usize { inner.record_config_error("load job > 65535 rows"); return self.refuse(inner, &j, FAIL_CONFIG); }
        if !self.slots.acquire_all(&j.spec.slots) { return self.refuse(inner, &j, FAIL_LOCAL); }  // 越界、重复、占用中
        {
            let mut c = self.core.lock();             // 四个位都在本锁内置位：其后取的 live 快照不会漏掉作业
            let no = if self.bits.load(Relaxed) != 0 { Some(FAIL_CANCELLED) }
                     else if c.live.len() >= 1024 { Some(FAIL_LOCAL) } else { None };
            if let Some(code) = no { drop(c); self.slots.release_all(&j.spec.slots); return self.refuse(inner, &j, code); }
            self.active.fetch_add(1, Relaxed);
            c.live.push(j.clone()); c.ready.push(j);
            self.ready_len.store(c.ready.len(), Release);
        }
        self.live.notify_one();
        for _ in 0..n.min(self.lanes) { self.wake.notify_one(); }
    }
    fn next_row(&self, now: Instant) -> Option<(Arc<ReadJob>, u16)> {
        let mut c = self.core.lock();
        while self.bits.load(Acquire) & NO_ISSUE == 0 {
            let i = (0..c.ready.len()).min_by(|&a, &b| c.ready[a].prio(now).total_cmp(&c.ready[b].prio(now)))?;
            let j = c.ready[i].clone();
            let row = j.st.issue();
            if !j.has_unissued() { c.ready.swap_remove(i); self.ready_len.store(c.ready.len(), Release); }
            if let Some(r) = row { return Some((j, r)); }
        }
        None
    }
    fn finish(&self, inner: &EngineInner, j: &Arc<ReadJob>) {          // 只由拿到 Edge::Final 的一方调用
        { let mut c = self.core.lock(); c.live.retain(|x| !Arc::ptr_eq(x, j)); c.ready.retain(|x| !Arc::ptr_eq(x, j)); self.ready_len.store(c.ready.len(), Release); }
        self.slots.release_all(&j.spec.slots);                          // 先还槽：vLLM 见到完成项后可立即复用
        inner.report_access(j.ok_keys());                               // 整作业一次加锁
        inner.push_completion(j.to_completion());                       // 先入完成队列
        if self.active.fetch_sub(1, AcqRel) == 1 { self.idle.notify_waiters(); }   // 后减：排空返回时完成项必已可见
    }
    /// 节拍器、熔断、排空共用。hard：连在途行一并放弃
    pub fn end_job(&self, inner: &EngineInner, j: &Arc<ReadJob>, why: End, hard: bool) {
        j.end.set_once(why);
        if hard { j.abort.set(); }
        if j.st.halt() == Edge::Final { self.finish(inner, j); }
    }
}
```

   `refuse` 把全部行码填为给定值并直接发布，不计入 `active`；0 行的作业同样直接发布为成功。次序沿用 `sched::priority(未完成字节, 等待秒数)`（`crates/kvs3-engine/src/sched.rs:4`），“未完成”指尚未结算的行。线性扫描 ≤1,024 项约 5 µs，满速时 494 次/s（20 MiB 行）至 5,640 次/s（1.75 MiB 行），锁占用 ≤3%（推导）。

3. **lane**。启动时建 `max_inflight_reads` 个常驻任务：

```rust
async fn lane(inner: Arc<EngineInner>) {
    let ex = &inner.exec;
    loop {
        ex.wait_ready().await;                       // 可派发且 ready_len>0；先登记 Notified 再检查，不丢唤醒
        let _permit = ex.gate.acquire().await;       // 有活才取许可：空闲实例不得占用舰队额度
        let Some((job, row)) = ex.next_row(Instant::now()) else { continue };
        let mut lease = RowLease { inner: &inner, job, row, out: None };
        let r = AssertUnwindSafe(fetch_row(&inner, &lease.job, row as usize)).catch_unwind().await;
        lease.out = r.ok();                          // panic：保持 None，由 Drop 记为 LOCAL
    }                                                // 逆序释放：先结算，后还许可
}
impl Drop for RowLease<'_> {                          // 正常返回、panic、任务被丢弃走同一条路（I5）
    fn drop(&mut self) {
        let out = self.out.take().unwrap_or_else(|| { self.inner.note_panic("read_row"); RowOut::local() });
        self.job.codes[self.row as usize].store(out.code, Relaxed);
        if out.code == FAIL_OK { self.job.ok_rows.fetch_add(1, Relaxed); }
        else { self.job.bad.fetch_min(self.row as u32, Relaxed); self.job.end.set_once(End::RowFailed); self.job.st.halt(); }   // 本行仍在途，halt 不会得到 Final
        if self.job.st.settle() == Edge::Final { self.inner.exec.finish(&self.inner, &self.job); }
    }
}
async fn fetch_row(inner: &EngineInner, j: &ReadJob, row: usize) -> RowOut {
    let p = match prepare(inner, j, row) { Ok(p) => p, Err(code) => return code.into() };  // 键格式、冷却、对象名、校验规格
    // SAFETY: SlotGuard 保证该槽只属于本作业的这一行；切片止于本函数，早于 RowLease 结算
    let Ok(dst) = (unsafe { p.region.slot_mut(j.spec.slots[row]) }) else { return RowOut::local() };
    tokio::select! {
        biased;                                       // 同时就绪时，已校验的行优先于放弃
        r = get_object(inner, j, &p, dst) => r,
        _ = j.abort.wait() => RowOut::cancelled(),    // 丢弃 get_object 即丢弃连接，此后不再有写入
    }
}
```

   HTTP 路径上，槽位只在 lane 自己 poll `get_object` 时被写。`fetch_row` 返回先于结算，结算先于发布，所以 I2 由控制流保证，不依赖计时。`get_object` 在本项内调用现有 `get_into`，含多端点转移、temp 桶回退与凭据刷新；DP-06 起换成 `row_get`。每个许可在换桶、重试期间一直持有，一行只算一路在途。
   结算时若 `j.ns` 已不是当前命名空间，只交付数据，不写 `presence`、不上报 access 与 absent：同一个键在新命名空间下是另一个对象，按旧结果记缺失会误伤它。

4. **节拍器**。每 20 ms 一次，只在有存活作业时运行（`live` 唤醒）。本项只做硬截止期：`now ≥ deadline` 即 `end_job(j, Deadline, true)`；没有行在途的作业由它直接发布，不必等 lane。DP-04、DP-06 在同一循环里追加判断。截止期换算改用 `Duration::try_from_secs_f64`，失败取上限。

5. **排空与关闭**

```rust
fn drain(&self, py: Python<'_>, cancel_queued: bool) {             // 由调度线程调用，不会重入；runtime 未启动时直接返回
    py.allow_threads(|| {
        let ex = &self.inner.exec;
        ex.set_bit_locked(DRAIN);                                   // 在 core 锁内置位：此后不接收，已接收的仍可派发
        self.inner.draining.store(true, SeqCst);                    // 写作业沿用 HEAD 的标志
        if cancel_queued {
            for j in ex.live_snapshot() { ex.end_job(&self.inner, &j, End::Drain, false); }
            fail_queued_puts(&self.inner, FAIL_CANCELLED);
        }
        self.block_on(async { ex.idle().await; puts_idle(&self.inner).await });
        self.inner.draining.store(false, SeqCst);
        ex.clear_bit(DRAIN);                                        // 清 BREAKER、EP_DOWN 时另调 wake.notify_waiters
    })
}
```

   DRAIN 只挡新作业，不挡派发：`cancel_queued=false` 时已接收的作业要继续派发到结束，否则它们会一直挂到硬截止期。
   在途对象照常收完，不强行放弃：vLLM 要求返回时不得再有 I/O 触碰主层内存。等待时间由硬截止期与停滞判死封顶。`close` 相同，但不清位（AV-06 补齐其余步骤）。

6. **与旧路径的关系**。`enqueue_get` 按 `Feat.read_v2` 分流：v2 直接 `exec.submit`，`QueueState.reads` 恒空；v1 原样。写作业仍由 `dispatcher_loop` 启动，“读优先”规则只看 `q.reads`（`crates/kvs3-engine/src/sched.rs:25`），v1 下该队列也总在入队后立即被取空，所以写的启动时机不变。v2 不查询 scratch 预取缓存。字节预算 `q_max` 换算成并发：HEAD kvcat 不下发许可时，`set_read_limit(min(max_inflight_reads, max(K_WAY, ⌊b_share ÷ row_bytes⌋)))`，每次心跳更新一次，取代逐对象的预算锁与唤醒。不写成 `clamp`：`max_inflight_reads` 可以小于 `K_WAY`（8），那时 `clamp` 会 panic。

**并发与失败分析**

| 交错或故障 | 结果 | 依据 |
|---|---|---|
| 最后一行结算与截止期同时发生 | 恰一方得到 `Final` | 终态吸收，单一 CAS |
| 提交与排空、熔断、全部端点摘除同时发生 | 要么计入 `active` 并被 `end_job` 处理，要么直接退回 CANCELLED；不会留下无人派发的作业 | 置位与提交用同一把 `core` 锁，置位之后才取 `live` 快照 |
| lane 内 panic | 该行 LOCAL，作业停发，许可与槽位归还 | `RowLease`、`GateGuard` 的 Drop |
| 作业在途时换代 | 按旧命名空间读完并交付；不写新命名空间的 `presence` | `ReadJob.ns` 钉住 |
| 作业一行都没派发就到期 | 节拍器发布，全部行为 4 | `halt` 得到 `Final` |
| runtime 关闭 | `close` 先等 `active=0` 再停 runtime | I4 |
| 同一槽被两个存活作业引用（上层缺陷） | 后一作业全部 LOCAL，`slot_conflict` 加一 | `SlotGuard` |

`SlotGuard` 为 `Box<[AtomicU64]>`：480 GiB 区域 24,576 行即 384 个字；提交 2,048 行约 10 µs（推导）。每作业内存约 81 B/行（键 36、父键 36、位置 4、槽 4、码 1），2,048 行 166 KB。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-sync/src/job_state.rs`、`crates/kvs3-sync/src/lock.rs` | `JobState`、`Lock`、`RwLk` | 新增 |
| `crates/kvs3-engine/src/read_exec.rs` | 上列类型、`lane`、`ticker` | 新增 |
| `crates/kvs3-engine/src/get.rs` | `fetch_one_inner` | 拆出 `prepare` 与 `get_object` 供两条路径共用；v1 行为不变 |
| `crates/kvs3-engine/src/lib.rs` | `enqueue_get`、`start`、`drain`、`close`、`stats_map`、`heartbeat_loop` | 分流；启动 lane 与节拍器；需求口径取自 `exec.demand()` |
| `crates/kvs3-engine/src/slots.rs` | `SlotGuard` | 新增 |
| `crates/kvs3-engine/src/config.rs` | `FeaturesCfg.read_exec`、`ReadPolicyCfg` | 新增；`read_policy` 早已随 JSON 传入（`python/kvs3/config.py:347-362`），引擎目前忽略 |

**配置、指标、日志**
- 配置：`features.read_exec`＝`v1`（R5.1 翻转为 `v2`）；未知取值按默认处理。
- 指标：`object_seconds{op="get",phase}`（queue 从提交到派发、first_byte、body）；`read_permits{kind="in_use"}`；`load_outcome_total{outcome}` 由 DP-01 汇总。引擎计数器 `slot_conflict`。
- 日志：`event=load_done`，仅对非 `ok` 结局输出，字段 `job_id`、`outcome`、`rows_ok`、`rows`、`bytes`、`queue_ms`、`service_ms`。

**兼容、开关与回滚**：`read_exec=v1` 时不创建 lane 与节拍器，执行路径与 HEAD 相同。切换需要重启引擎，运行中不切换。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP03-U1 | unit | `JobState` 对 10⁶ 步随机操作与朴素模型对照 | 状态一致；`Final` 恰一次 |
| DP03-L1 | loom | 3 行 × 2 lane × 1 个取消者（代表截止期或排空），发布者随后读全部槽 | 发布恰一次；loom 不报告槽单元的并发访问 |
| DP03-L2 | loom | 植入 `settle` 用 Relaxed 的变体 | 必须报错（证明模型有效） |
| DP03-E1 | engine | `read_stop=false`；8 行，第 3 行 404 | 码 `(0,0,1,…)`；此前已派发的行照常完成；只有一个完成项 |
| DP03-E2 | engine | 6 个作业交错提交，记录对象开始次序 | 剩余字节最少者先占满 lane；等待 5 s 的大作业优先级翻倍 |
| DP03-E3 | engine | `read_stop=false`；`benchpeer` 的 `reset`、`stall`、`error`、`truncate` × 无取消、截止期、排空、关闭，共 16 组，各 200 作业 | 每作业恰一个完成项；`active=0`、许可全部归还；失败行与注入集合一致 |
| DP03-E4 | engine | 完成项返回后立即把槽填成哨兵值，再等 2 s | 哨兵不变 |
| DP03-E5 | engine | 在 `prepare` 内注入 panic | 该行 5，其余作业不受影响 |
| DP03-E6 | engine | 8 个作业派发到一半时调用 `drain(false)` | 全部作业完整结束，耗时约等于剩余传输时间，不等到硬截止期；期间的新提交得到码 4 |
| DP03-A1 | engine | ASan 下跑 E1–E6，槽区为堆内存，完成即释放 | 0 报告 |
| DP03-R1 | engine | `read_exec=v1` 跑全部现有引擎用例 | 与 HEAD 结果逐条相同 |
| DP03-P1 | perf | `get-512x20m-1job`、`get-512x20m-6job` | ≥10.35 GB/s（HEAD 为 EN06-5 的红色存档） |

DP03-L1 的模型骨架：

```rust
loom::model(|| {
    let m = Arc::new(Model { st: JobState::new(3), slot: [UnsafeCell::new(0u8), UnsafeCell::new(0), UnsafeCell::new(0)], pubs: AtomicUsize::new(0) });
    let lane = |m: Arc<Model>| move || while let Some(r) = m.st.issue() {
        m.slot[r as usize].with_mut(|p| unsafe { *p = 1 });
        if m.st.settle() == Edge::Final { m.publish() }        // publish：pubs+1，并读全部 slot，等价于 vLLM 取走数据
    };
    let hs = [thread::spawn(lane(m.clone())), thread::spawn(lane(m.clone())),
              thread::spawn({ let m = m.clone(); move || if m.st.halt() == Edge::Final { m.publish() } })];
    for h in hs { h.join().unwrap(); }
    assert_eq!(m.pubs.load(SeqCst), 1);
});
```

**验收标准**：KPI-01（L3）达标；DP03-L1、A1、E3 在合入前全绿，不得延后；v1 行为不变。

**任务拆分**：① `JobState` 与 loom（1 日）；② 执行器：提交、选行、唤醒（1 日）；③ `RowLease`、完成发布、`SlotGuard`（0.5 日）；④ `prepare`／`get_object` 拆分与 lane（1 日）；⑤ 节拍器、硬截止期、并发上限换算（0.5 日）；⑥ 排空与关闭（0.75 日）；⑦ FFI 接入、统计、批量访问上报（0.75 日）；⑧ 注入矩阵（1 日）；⑨ ASan 与哨兵用例（0.5 日）；⑩ 性能调优与 ABBA（1 日）。合计 8 日。

**风险**
- 完成后写入会破坏别的请求的 KV，是本计划最严重的缺陷类型：靠 loom、ASan、E4 哨兵、GW-01 贪心一致性四道检查；线上以 `slot_conflict` 告警。
- 32 路 lane 共用 10 个线程，某线程被 vLLM 抢占时该线程上的 lane 一起变慢：由 DP-12 的绑核处理；若夜间证据显示 CPU 劣化 ≥10% 再按 ADR-02 考虑专用线程。

### DP-04 边际收益停止、可行性裁剪与首字节预算

**目标与关联问题**：RC-07。并发长加载不再集体撞截止期（KPI-08）；慢链路上错放的加载把损失限定在几个百分点；已到达且已校验的行一律计为成功。

**现状**
- 截止期 `max(floor, min(cap, β·T_rec))` 由 Python 给出（`python/kvs3/policies.py:54-63`），是唯一的停止条件：太慢时白等到底，稍慢时在最后一刻截断。
- 到期后到达且已校验的行返回 `FAIL_CANCELLED`（`crates/kvs3-engine/src/get.rs:727-729`）。
- 端点无应答时，每个作业都等满截止期。

**设计**

1. **计划**。提交时由 `pos` 与 `read_policy` 算出，之后只读；位置连续时每个量都是 O(1)：

```rust
pub(crate) struct JobPlan {
    a: f64, b: f64, row: f64, tpc: f64,
    h2d: f64,                        // h2d_bytes_per_s_per_gpu × tp_size；mla_single_copy 时不乘
    s0: f64, e: f64,                 // 首行起点（pos[0] − tpc）与末行终点（token）
    pub t_rec: f64,
    pub hard: Duration,              // min(cap, max(floor, 2β·T_rec))；read_stop=false 时用 Python 给的值
    pub first_byte: Duration,        // clamp(0.25·T_rec, 100 ms, 500 ms)
    pub window: Duration,            // clamp(0.05·T_rec, 200 ms, 1 s)
    pub min_rows: u32,               // min(n, ⌈min_load_tokens ÷ tpc⌉)
    pub linear: bool,                // pos 逐行递增 tpc；否则停用规则 1、2，只保留截止期与首字节预算
}
impl JobPlan {
    /// 从第 k 行起重算到作业末尾的秒数
    fn tail(&self, k: u32) -> f64 { let s = self.s0 + k as f64 * self.tpc; self.a * (self.e - s) + self.b * (self.e * self.e - s * s) }
}
```

2. **速率计**。引擎级环形数组，每 20 ms 一格，记本格收到的字节。`B` 取窗口内**有字节的格子**的平均速率；`gap` 为最近一次收到字节到现在的时长。许可为 0 或没有在途行的格子不计入两者。有效格子不足 3 个（60 ms）时用 `b_admit`（DP-08 合入前用 `link_bytes_per_s`）。把停顿从速率里分离出来，才能区分“链路慢”和“短暂停顿”。

3. **判定**。节拍器按优先级从高到低遍历存活作业，累计排在前面的未完成字节 `ahead`，对每个作业求值；同一结论连续两次才执行：

```rust
pub(crate) struct View { k: u32, next: u32, n: u32, bad: u32, halted: bool, own_left: f64, max_left: f64, ahead: f64, others_inflight: f64, streams: f64, b: f64, gap: f64 }
#[derive(PartialEq, Debug)] pub(crate) enum Act { Keep, Halt, Abort }
const SLACK_S: f64 = 0.020;                                          // 收尾阶段的估计误差，约一拍

pub(crate) fn decide(p: &JobPlan, v: &View) -> Act {
    let cost = |ahead: f64, own: f64| (ahead + own) / v.b + own / p.h2d;
    let unissued = if v.halted { 0.0 } else { (v.n - v.next) as f64 * p.row };
    // 放弃：把计划内剩余部分收完，不如从连续前缀 k 处重算
    let worth = p.tail(v.k) - if v.halted { p.tail(v.next.min(v.bad)) } else { 0.0 };     // 失败行之后的行没有价值
    let finish = if unissued > 0.0 { cost(v.ahead, v.own_left + unissued) } else {
        // 已全部派发：在途行近似均分带宽，最慢一行还需 max_left × streams ÷ B；这不会多于把全部在途字节收完的时间
        (v.max_left * v.streams).min(v.others_inflight + v.own_left) / v.b + v.own_left / p.h2d
    };
    if v.gap + finish > 1.1 * worth + SLACK_S { return Act::Abort; }
    // 停发：尚未派发的行值不回自己的传输时间；在途行照常收完
    if unissued > 0.0 && cost(v.ahead, unissued) > 1.1 * p.tail(v.next) { return Act::Halt; }
    Act::Keep
}
```

   `k` 是从 0 起连续成功的行数，由节拍器沿行码向前推进，均摊 O(1)。`bad` 是最靠前的失败行（没有则为 n）：前缀到它为止，只剩它后面的行在途时 `worth` 为 0，作业随即结束，不再为无用的行占用链路（默认 32 路时至多 0.67 GB）。`own_left` 为本作业在途行未收到的字节，`max_left` 为其中剩余最多的一行，`others_inflight` 为其他作业的在途字节，`streams` 为引擎在途行数；`ahead` 对已停发的作业只计在途部分。函数无副作用，全部规则以表驱动单测覆盖。

   ADR-03 变更前的原式用本作业自身 200 ms 速率，且只停发、不放弃（第 6 节变更 3）。用行级模型对照，平均 TTFT 与重算之比如下。模型口径：步长 5 ms，32 lane 按剩余字节优先取行并均分带宽，真实链路 10.35 GB/s（表中另注者除外）；到达时按 `(排在前面的字节＋本作业字节)÷11.5 GB/s＋50 ms＋字节÷h2d ≤ 0.85·T_rec` 准入，被拒者 TTFT 记为 T_rec；每 20 ms 判定一次；提前结束者的 TTFT ＝ 已用时间＋50 ms＋前缀字节÷h2d＋`tail(k)`；连续 0.5 s 收不到字节视为端点被摘除。

   | 场景 | 原式 | 本设计 |
   |---|---:|---:|
   | 单个 8K / 32K / 128K，无干扰 | 0.73 / 0.53 / 0.30 | 相同 |
   | 6×128K，每 0.2 s 到一个 | 0.90（6 个准入，5 个被误停） | 0.78（3 个准入，0 误停） |
   | 3×32K，每 0.3 s 到一个 | 0.92（2 个被误停） | 0.80（0 误停） |
   | 32K，0.4 s 处停顿 0.3 s | 1.00 | 0.67 |
   | 128K，1 s 处停顿 0.3 s | 0.95 | 0.32 |
   | 32K，链路实为 3 / 1 / 0.3 GB/s | 1.13 / 1.29 / 2.01 | 1.04 / 1.04 / 1.04 |
   | 8K，链路实为 4 GB/s | 1.41 | 1.18 |
   | 8K，0.1 s 处端点失去响应（0.5 s 判死） | 2.23 | 1.74 |

   原式误停的原因：剩余字节优先调度下，后到的作业会让先到的作业暂时分不到带宽，自身速率趋近 0。最后两行是乐观准入的探索代价，按 ADR-04 每实例约每 90 s 至多一次。

   收尾阶段的两处修正（`max_left × streams` 与 20 ms 余量）不可省。真实连接的速率并不相等；作业只剩最后一两行时 `tail(k)` 只有几毫秒，而按“全部在途字节”估计还要几十毫秒，健康的作业会在收尾时被放弃，记成 `stopped` 并丢弃连接。同一模型中让各连接的速率服从对数正态分布（σ＝0.3 / 0.6），每个场景 40 个种子：

   | 场景 | 平均 TTFT ÷ 重算 | 不加修正时的截断率 | 本设计的截断率 |
   |---|---:|---:|---:|
   | 6×128K，每 0.2 s 到一个 | 0.79 / 0.79 | 2.5% / 3.3% | 0 / 0 |
   | 8K、32K、128K 混合，平均每 2 s 到一个 | 0.61 / 0.62 | 8.7% / 7.2% | 0 / 0.1% |
   | 8K、32K 混合，平均每 1 s 到一个 | 0.75 / 0.78 | 6.5% / 6.4% | 0.1% / 0.2% |
   | 8K，平均每 0.5 s 到一个，首字节 20–60 ms | 0.88 / 0.87 | 3.1% / 2.8% | 0.5% / 0.3% |

   两种写法的平均 TTFT 相差不到 0.3%，区别只在于是否满足 KPI-08 的“截断率 <1%”。

4. **可行性裁剪**。作业尚未发出 GET 时，每拍检查（提交当下先查一次）：设剩余时间 `t = hard − 已等待`，`rows_fit = ⌊(t − ahead/B) ÷ (row/B + row/h2d)⌋`；`rows_fit < min_rows`，或 `decide` 得 `Abort`，即以 `infeasible` 结束，不发任何 GET。

5. **首字节预算**。首个 GET 写入套接字时记 `first_get_ms`；`rx==0` 且已过 `first_byte − 20 ms`（提前一拍，保证不超过 500 ms）时 `end_job(j, NoFirstByte, hard=true)`。作业因首字节预算、放弃或硬截止期而结束时，节拍器对它用过的每个端点调用一次 `on_no_first_byte`（DP-06）：两个端点中只有一个挂住 GET 时，`rx` 不为 0，首字节预算不会触发，只能靠后两种结局发现。等待许可的时间不计入。

6. **结束原因**到 `outcome` 的映射。全部行成功时不传 `hint`：

| 触发 | 在途行 | `End` | `outcome` |
|---|---|---|---|
| 停发 | 收完 | `Stopped` | `stopped` |
| 放弃 | 丢弃 | `Stopped` | `stopped` |
| 未发 GET 即不可行 | — | `Infeasible` | `infeasible` |
| 首字节预算 | 丢弃 | `NoFirstByte` | `no_first_byte` |
| 硬截止期，已发过 GET / 从未发出 | 丢弃 / — | `Deadline` | `transfer_timeout` / `queue_expired` |
| 某行最终失败 | 该行之前的收完；只剩其后的行时丢弃 | `RowFailed` | 由逐行码推出 |
| 排空、关闭、熔断 | 收完 | `Drain`、`Unhealthy` | `cancelled` 或 `partial` |

   含 RDMA 在途行的作业不适用“放弃”与首字节预算，见 DP-20。
   已校验的行永远不会被改成失败：`select!` 偏向已完成的一侧，结算只看校验结果，不再比较时钟。HEAD 的截止期 β·T_rec 之后、硬截止期之前到达的行因此全部有效。

7. **开销**：每拍排序 ≤1,024 个作业并各求值一次，约 50 µs（推导），占一个核的 0.25%。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/read_exec.rs` | `JobPlan`、`RateMeter`、`View`、`decide`、`ticker`、`End` | 新增 |
| `crates/kvs3-engine/src/config.rs` | `ReadPolicyCfg`（`deadline_beta`、`deadline_floor_ms`、`deadline_cap_ms`、`min_load_tokens`、`h2d_bytes_per_s_per_gpu`、`prefill_cost`）、`FeaturesCfg.read_stop` | 新增 |
| `crates/kvs3-engine/src/lib.rs` | `enqueue_get` | 构造 `JobPlan` |

**配置、指标、日志**
- 配置：`features.read_stop`＝false（R5.1 翻转为 true）；阈值为常量，不设配置键。
- 指标：`load_outcome_total{outcome}` 中 `stopped`、`infeasible`、`no_first_byte` 开始有值；`object_seconds{op="get",phase="first_byte"}`。
- 日志：`event=load_done` 增加 `k`、`next`、`b_bytes_per_s`、`gap_ms`、`finish_ms`（`decide` 算出的收尾时间），足以离线复核是哪条规则、凭什么触发。

**兼容、开关与回滚**：`read_stop=false` 时只有硬截止期，且沿用 Python 传入的值。关闭它必须同时关闭 `admission_bw=v2`：乐观准入以本项限损为前提。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP04-U1 | unit | 在测试模块内按上述口径实现行级模型，直接调用生产代码的 `decide`，跑完上面两张表的场景 | 与第一张表相差 ≤0.03；第二张表各场景截断率 ≤1% |
| DP04-U2 | unit | `tail(0)` 对照 `python/kvs3/policies.py:48-52` 的 `t_rec`，随机 10⁴ 组 | 相对误差 <1e-12 |
| DP04-U3 | unit | 速率计：满速、停顿、许可轮空、不足 3 格 | `B` 与 `gap` 符合定义 |
| DP04-E1 | engine | 单线程 runtime；正文在截止期前 10 ms 到齐，另一任务占住线程 30 ms，使该行在截止期后才被轮询到 | 该行 `ok`（HEAD 记为取消，红） |
| DP04-E2 | engine | 全部 GET `blackhole`，8K、32K、128K 各一 | 分别在 ≤111 ms、≤500 ms、≤500 ms 内以 `no_first_byte` 结束 |
| DP04-E3 | engine | 对端限速 0.3 GB/s，32K 作业 | ≤0.3 s 内结束，`outcome=stopped`（HEAD 等满 2.16 s，红） |
| DP04-E4 | engine | 位置不连续的作业 | `linear=false`，不触发规则 1、2 |
| DP04-E5 | engine | 32 行作业，第 2 行 404，其余在途行限速到还需 1 s | 第 1 行完成后 ≤60 ms 内结束，码为 `(0,1,4,…)`；`outcome` 与只有该行失败时相同（只按 `next` 计价值时要等满 1 s） |
| DP04-P1 | perf | 6 个并发 128K，按系数模拟重算 | 平均 TTFT ≤重算 1.0 倍，截断率 <1%（KPI-08） |

**验收标准**：KPI-08；DP04-E1…E3；工作项验收原文。

**任务拆分**：① `JobPlan`、`RateMeter`、`decide` 与单测（1 日）；② 节拍器接入、可行性、首字节、结束原因（1 日）；③ 引擎用例与 KPI-08 场景（1 日）。合计 3 日。

**风险**：系数 a、b 与真机不符会使停止点偏移。系数偏小时过早停止，只损失命中收益；偏大时由硬截止期封顶。EN-11 校准后更新模板，本项不含自适应。

### DP-05 对象级重试与断点续传

**目标与关联问题**：RC-11。瞬时错误不再截断作业：0.1% 的对象出错时，2,048 键作业的截断概率从 87% 降到约 2×10⁻⁶（两次重试，推导）；重试只取缺失的字节；存储过载时不放大负载；约 200 ms 的短暂断连不会因重试用尽而截断作业（CH-03）。

**现状**
- 读路径没有对象级重试。任何非 OK 行都停止派发（`crates/kvs3-engine/src/get.rs:1488`）。
- 唯一的“重试”在 HTTP 层：池化连接出现任意 `Io` 错误即换新连接**整体重发**（`crates/kvs3-common/src/s3/http1.rs:523-525`、`crates/kvs3-common/src/s3/http1.rs:373`），即使正文已收了 19 MiB；同一规则也作用于带 RDMA 头的请求，会在前一次原生写未决时再次写同一槽位。
- `get_into_rdma` 对任何错误都换端点再来一遍，包括校验失败（`crates/kvs3-common/src/s3/http1.rs:1711`）。
- 错误响应的连接一律不回池（`crates/kvs3-common/src/s3/http1.rs:934`），一批 404 会带来一批重连。

**设计**

1. **接收状态跨尝试保留**。`RowSink` 持有槽位切片、已收长度与哈希状态，一次尝试失败不丢已收字节：

```rust
// crates/kvs3-common/src/s3/row_get.rs（DP-06 建立骨架，本项加入续传）
pub struct RowSink<'a> {
    dst: &'a mut [u8],
    filled: usize,                     // 只增；[0, filled) 已入槽且已计入哈希
    hash: RowHash,                     // 增量 xxh3；mac_v2 开启时为 Mac2Stream
    ident: Option<Ident>,              // 首个成功响应头确定；之后每次响应必须逐项相同
}
#[derive(Clone, PartialEq, Eq)]
pub struct Ident { etag: Box<str>, xxh3: [u8; 16], mac2: Option<[u8; 32]> }

#[derive(Debug)]
pub enum GetFail {
    Connect, Reset { got: usize }, Stalled { got: usize }, EndpointDown, Truncated { got: usize },
    Status { code: u16, s3: Box<str> },
    Changed,                           // 412，或 ident 与首个响应不同
    Verify(&'static str),              // ns、key、parent、len、xxh3、mac
    Protocol(&'static str),
}
pub struct GetErr { pub kind: GetFail, pub meta: RespMeta }   // meta 在响应头解析完成时写入，供日志关联 S3 请求号（EN-22）
```

2. **单次尝试的协议**

| 状态 | 请求 | 期望响应 | 其他响应 |
|---|---|---|---|
| `filled==0` | 普通 GET | 200，`Content-Length==row_bytes`，元数据校验通过 | 按状态码分类 |
| `filled>0` | `Range: bytes={filled}-{len−1}`、`If-Match: {etag}` | 206，`Content-Range` 与请求逐字节一致，`Content-Length==len−filled`，`ident` 相同 | 200：放弃已收部分，`filled=0`，从头接收本响应；412 或 `ident` 不同：`Changed`，清零后不带条件重取一次 |

   RustFS 的 GET 对 `If-Match` 不符返回 412（`rustfs-1.1.0:rustfs/src/app/object/get.rs:3185`），区间响应同样带用户元数据（`rustfs-1.1.0:rustfs/src/app/object/get.rs:5092`）。整行收完后比较 `hash.finish()` 与响应头的 xxh3，覆盖范围仍是整行；拼接自两个响应的行若有一方损坏，校验必然失败。

3. **可重试集合**：`Connect`、`Reset`、`Stalled`、`EndpointDown`、`Truncated`、`Changed`（一次），以及 408、429、500、502、503、504。不重试：404、401/403（凭据刷新后重发一次，不计次数）、`Verify`、`Protocol`。

4. **引擎侧循环**，整个过程持有同一个许可：

```rust
async fn get_object(inner: &EngineInner, j: &ReadJob, p: &Prepared<'_>, dst: &mut [u8]) -> RowOut {
    let (s3, mut sink) = (inner.s3(), RowSink::new(dst));
    let (mut tries, mut hops, mut avoid) = (0u32, 1usize, None);
    loop {
        let Some(lease) = s3.endpoints().pick(avoid) else { return RowOut::transient("ep_down") };
        let e = match s3.get_row(&p.req, &mut sink, &lease).await { Ok(()) => return finish_ok(inner, j, p), Err(e) => e };
        avoid = Some(lease.index());
        drop(lease);
        if e.endpoint_fault() && hops < s3.endpoints().len() {     // Connect、EndpointDown：立即换端点，不占重试次数
            hops += 1;
        } else if e.retryable() && tries < inner.feat.get_retries && inner.exec.may_retry(j, &sink) {
            tries += 1;
            tokio::time::sleep(backoff(tries)).await;              // 30、250、500 ms，±20% 抖动
        } else {
            return classify(inner, j, p, e);
        }
        j.retries.fetch_add(1, Relaxed);
        inner.metrics.get_retry(e.reason());
    }
}
```

   `pick(avoid)` 在还有其他可用端点时避开刚失败的那个。换端点是 HEAD 已有的能力（`crates/kvs3-common/src/s3/http1.rs:1711-1712`），所以不受 `get_retries` 约束：该值为 0 时，坏掉一个端点也不得截断作业。第二次退避取 250 ms，是为了跨过一次短暂断连：断连期间新连接同样会失败，若像常见做法那样只退避几十毫秒，两次重试都会落在故障窗口内。放弃（`abort`）由外层 `select!` 统一处理。换桶（404 `NoSuchKey` 后访问另一个桶）与凭据刷新各允许重新进入循环一次，不计入重试次数；换桶时使用新的 `RowSink`。`Retry-After` 不作为等待时长：RustFS 对部分 503 固定给 1 s（`rustfs-1.1.0:rustfs/src/error.rs:715`），等一秒已不如重算；它与 503 一样只计为拥塞信号。

5. **重试预算与过载刹车**。`may_retry` 同时满足三条才放行：
   - 本作业**重复传输**的字节 ≤ `max(2 行, 2%×作业字节)`，且重试次数 ≤ `max(4×max_inflight_reads, 2%×行数)`。重复传输指同一字节取了第二遍：从头重取时等于已收字节，续传时为 0。不按重发请求的长度计：一次断连会让 32 路在途行同时失败，按长度计 128 行的作业只够重发 2–3 行，其余全部截断。次数上限随在途路数伸缩：一次断连让每路至多用掉两次，4 倍可经受两次断连；写成固定的 64，`max_inflight_reads` 大于 32（配置允许到 256）时一次断连就会用尽；
   - 过载闸门关闭：最近 1 s 内 503 不足 4 次或占比 ≤5%，且最近 1 s 没有拥塞判定（DP-06）；
   - 本行仍有价值（行号小于 `bad`，作业未被放弃或排空），且剩余时间 ≥ 待取字节 ÷ `B`。

   期望重试量（推导）：2,048 行 × 0.1% ≈ 2 行，即 0.1%。

   `read_stop=true` 时，断连若落在短作业上，或落在长作业的最后几千个 token 上，DP-04 仍会主动结束作业，因为等待已比重算更贵。用 DP-04 的模型每 5 s 断流一次、每次 0.23–0.28 s（200 ms 断连加第二次退避），这类作业占已准入作业的 1.1%–3.3%。这是正确的取舍，不是重试失效，所以 CH-03 的截断率不计 `stopped`、`no_first_byte`、`infeasible`（第 6 节变更 21）。

6. **连接回收与失效连接**。
   - 404、412、503 等小错误体（≤64 KiB）读尽后连接照常回池；读不尽才关闭。
   - 从池中取出的连接先以 `recv(MSG_PEEK | MSG_DONTWAIT)` 直接问内核：得到 EOF 或意外字节即丢弃。不用 `try_read`，它先看 tokio 缓存的就绪位，刚到的 FIN 可能还没反映进去（已核对 tokio 1.55.0 源码）。仍然在**一个响应字节都没收到**之前失败的，透明地换新连接重发一次，不计重试；RDMA 请求永不透明重发。
   - `Reset`、`Stalled`、`Truncated` 的连接一律关闭。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/s3/row_get.rs` | `RowSink`、`Ident`、`GetFail`、`S3Store::get_row` | 续传、重试分类 |
| `crates/kvs3-common/src/s3/http1.rs` | `pop_pooled`、`return_pooled` | 取出时探活；供两条路径共用 |
| `crates/kvs3-engine/src/read_exec.rs` | `get_object`、`may_retry`、`OverloadGate` | 新增 |

**配置、指标、日志**
- 配置：`features.get_retries`，整数 0–3，引入时为 0，R5.1 翻转为 2；越界夹取。
- 指标：`get_retries_total{reason}`，`reason` 取 `connect`、`reset`、`stalled`、`truncated`、`changed`、`status_5xx`、`status_429`、`status_408`、`ep_down`；`Completion.retries` 为作业合计，含换端点的次数。引擎计数器 `retry_denied{budget|overload|time}`、`resumed_bytes`。
- 日志：`event=get_failed`，仅在重试用尽时输出，字段 `key16`、`ep`、`status`、`s3_request_id`、`got`、`tries`。

**兼容、开关与回滚**：`get_retries=0` 时行为等于 DP-06 之后的单次尝试加端点转移。续传只依赖 S3 标准的 Range 与 If-Match；服务端忽略 Range 时自动退化为整取。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP05-U1 | unit | 内存流桩：在随机字节处断开 0–3 次 | 拼接结果与原文相同；请求区间首尾相接、无重叠 |
| DP05-U2 | unit | 第二个响应的 etag、xxh3、`Content-Range`、长度分别篡改 | `Changed` 或 `Protocol`；不会得到 OK |
| DP05-U3 | unit | 预算、闸门、剩余时间的边界值 | 放行条件与定义一致 |
| DP05-E1 | engine | `benchpeer` 按 1/1000 注入 503、`reset`、`truncate`（`times_per_key=1`），2,048 键 × 200 作业 | 截断率 <1%（HEAD 约 87%，红）；对端发出的字节 ≤1.02 倍作业字节 |
| DP05-E2 | engine | 在 19 MiB 处 `reset` | 续传请求只含最后 1 MiB；整行 xxh3 通过 |
| DP05-E3 | engine | 全部 GET 返回 503 | 闸门关闭前放行的重试 ≤3 次，关闭后为 0；作业以 `error` 结束 |
| DP05-E5 | engine | `read_stop=false`；32 路在途行同时收到 RST，其后 200 ms 内新建连接在握手后同样被 RST；128 行作业断一次，2,048 行作业断两次；`max_inflight_reads` 取 32、64 各一轮 | 作业完整，截断率 0；端点不摘除；重复传输 ≤2%（HEAD 截断，红） |
| DP05-E4 | contract | mocks3 与 RustFS 1.1.0 各跑一遍 Range＋If-Match | 206、412、200 三种应答的处理一致 |
| DP05-F1 | fuzz | `http1_response` 目标增加“两段响应拼接”入口 | 不 panic；返回 OK 时摘要必相符 |

**验收标准**：工作项验收原文，其中“重试字节”按设计 5 的重复传输字节计；DP05-E1…E3、E5。

**任务拆分**：① `RowSink`、续传协议与单测（1 日）；② 引擎循环、预算、闸门、连接回收（1 日）；③ 注入用例、双后端、fuzz（1 日）。合计 3 日。

**风险**：重试可能掩盖持续性故障。应对：重试次数进指标与告警（EN-23），闸门在错误占比 >5% 时自动停用重试，熔断器仍按最终结果记账。

### DP-06 端点健康、停滞判死与熔断重定义

**目标与关联问题**：RC-79、RC-09。失去响应的端点在 0.5 s 内摘除，其后请求零等待；两端点坏一时吞吐不掉；链路跑满不再被当成故障（KPI-43…KPI-45）。

**现状**
- 选端点是无条件轮询（`crates/kvs3-common/src/s3/http1.rs:1547-1551`），坏端点继续分到一半请求。连接超时 `min(get_timeout_ms, 3000)`（`crates/kvs3-engine/src/lib.rs:1710`），读超时 5 s 且每次 read 重新计时。
- 截止期取消不记样本（`crates/kvs3-engine/src/get.rs:640-643`），黑洞下熔断器没有任何错误可看，每个冷命中都等满截止期。
- 直方图 p99 超过 2 s 即打开（`crates/kvs3-engine/src/breaker.rs:168-181`）；16 实例排队时单对象耗时本来就会到秒级。写就绪要求读熔断关闭（`crates/kvs3-engine/src/lib.rs:1322`），于是读写同停 30 s。
- 凭据变化时整个 `S3Store` 重建（`crates/kvs3-engine/src/lib.rs:1736-1744`），连接池一并丢弃；并发 403 会各自重建一次。

**设计**

1. **两类故障分开处理**：没有应答归端点健康；有应答但是错误归熔断器；应答变慢只收缩并发窗口。

2. **`EndpointSet`**（引擎与 kvcat 共用）：

```rust
// crates/kvs3-common/src/s3/endpoints.rs（新增）
#[repr(u8)] pub enum EpState { Healthy = 0, Suspect = 1, Ejected = 2 }       // 数值即指标 endpoint_state
pub struct Endpoint {
    pub authority: Box<str>,
    state: AtomicU8, eject_gen: AtomicU32, inflight: AtomicU32,
    connect_fails: AtomicU32,          // 连续连接失败
    server_errs: AtomicU32,            // 连续 500、502、504
    last_rx_ms: AtomicU64,             // 本端点任一业务请求最近一次收到字节；探测应答不计
    nofb: Lock<(u32, u64)>,            // 相继等不到首字节的次数；这一串中首个 GET 发出的时刻
    probing: AtomicBool, last_probe_ms: AtomicU64,
}
pub struct EndpointSet { eps: Box<[Endpoint]>, mode: Mode, rng: AtomicU64, prober: Arc<dyn Prober>, hook: Box<dyn Fn(EpEvent) + Send + Sync> }
pub enum EpEvent { Ejected(usize), Recovered(usize), Congested(usize), AllDown, Usable }
pub enum ProbeErr { Refused, NoReply }                                       // Refused：连接被拒或网络不可达；NoReply：超时或中途断开
#[async_trait] pub trait Prober: Send + Sync { async fn probe(&self, authority: &str, get: bool) -> Result<u16, ProbeErr>; }  // 新建连接，对探针键 HEAD 或 GET

impl EndpointSet {
    pub fn pick(self: &Arc<Self>, avoid: Option<usize>) -> Option<EndpointLease> {
        if self.mode != Mode::On { return Some(self.lease(self.round_robin())); }
        let mut c: SmallVec<usize> = self.in_state(EpState::Healthy);
        if c.is_empty() { c = self.in_state(EpState::Suspect); }           // 没有更好的选择时，可疑端点继续用
        if c.len() > 1 { if let Some(a) = avoid { c.retain(|&i| i != a); } }
        let i = match c.len() { 0 => return None, 1 => c[0],
            n => { let (x, y) = self.two_distinct(n); if self.eps[c[x]].inflight() <= self.eps[c[y]].inflight() { c[x] } else { c[y] } } };
        Some(self.lease(i))
    }
    /// 一次尝试（start 为其开始时刻，含建连）静默 ≥100 ms 时由看门狗调用；收到 RST 或提前 FIN 时以 urgent 调用。单飞，两次探测至少间隔 400 ms
    pub fn on_idle(self: &Arc<Self>, i: usize, start: u64, now: u64, urgent: bool) {
        let e = &self.eps[i];
        let since = move |e: &Endpoint| e.last_rx_ms.load(Relaxed).max(start);             // 端点静默的起点
        if !urgent && now.saturating_sub(since(e)) < PROBE_AFTER_MS { return; }            // 别的连接仍在收数据：端点活着
        if e.is(Ejected) || now.saturating_sub(e.last_probe_ms.load(Relaxed)) < 400 || e.probing.swap(true, AcqRel) { return; }
        e.last_probe_ms.store(now, Relaxed); e.cas(Healthy, Suspect);
        let s = self.clone();
        tokio::spawn(async move {
            let r = timeout(PROBE_TIMEOUT, s.prober.probe(&s.eps[i].authority, false)).await.unwrap_or(Err(ProbeErr::NoReply));
            let silent = || now_ms().saturating_sub(since(&s.eps[i]));
            match r {
                Ok(code) if code < 500 || code == 503 => { s.eps[i].cas(Suspect, Healthy); if silent() >= DEAD_AFTER_MS { (s.hook)(EpEvent::Congested(i)) } }
                Err(ProbeErr::Refused) => s.eject(i),                             // 没有进程在监听，不必再等
                _ => {
                    let left = DEAD_AFTER_MS.saturating_sub(silent());            // 探测先于判死时限失败：等满 400 ms 再看一次
                    if left > 0 { sleep(ms(left)).await; }
                    if silent() >= DEAD_AFTER_MS { s.eject(i) } else { s.eps[i].cas(Suspect, Healthy) }     // 期间又有数据到达
                }
            }
            s.eps[i].probing.store(false, Release);
        });
    }
    /// 建连失败。超时只在端点同时静默 ≥400 ms 时计入：监听队列溢出时 SYN 也会丢，而别的连接仍在收数据
    pub fn on_connect_fail(self: &Arc<Self>, i: usize, now: u64, refused: bool) {
        let e = &self.eps[i];
        if !refused && now.saturating_sub(e.last_rx_ms.load(Relaxed)) < DEAD_AFTER_MS { return; }
        if e.connect_fails.fetch_add(1, AcqRel) + 1 >= 3 { self.eject(i); }
    }
    /// 等不到首字节。两处调用：作业因首字节预算、放弃或硬截止期结束时，节拍器对它用过的每个端点各一次；单次 GET 尝试等满首字节上限时，看门狗一次。
    /// first_sent 为该作业（该次尝试）在本端点发出首个 GET 的时刻
    pub fn on_no_first_byte(self: &Arc<Self>, i: usize, first_sent: u64, now: u64) {
        let e = &self.eps[i];
        let rx = e.last_rx_ms.load(Relaxed);
        let dead = {
            let mut s = e.nofb.lock();
            if rx >= first_sent { *s = (0, 0); return; }                                   // 其间有别的请求收到过字节
            if s.0 == 0 || rx >= s.1 { *s = (0, first_sent); }                             // 新的一串
            s.0 += 1;
            s.0 >= 2 && now.saturating_sub(s.1) >= DEAD_AFTER_MS
        };
        if dead { self.eject(i); }                                                         // 只有数据路径挂住时 HEAD 仍有应答，靠这一条摘除
    }
}
pub struct EndpointLease { set: Arc<EndpointSet>, idx: usize, gen: u32 }      // Drop 时 inflight−1；gone()＝eject_gen 已变
```

   代码中的 `SmallVec` 指栈上定长数组，不引入新 crate。状态只经 `cas(旧, 新)` 改变；`eject` 仅在原状态不是 Ejected 时令 `eject_gen` 加一、清空连接池并启动恢复探测；恢复到 Healthy 时清零全部连续计数，否则下一次偶发失败就会再次摘除。若探测任务无条件写回 Healthy，一个 GET 恒回 500 而 HEAD 正常的端点刚被摘除，就会被一次在途的探测放回来。

```text
   连接被拒（连续 3 次或探测时得到）；连续 3 次连接超时且端点静默；连续 10 个 500/502/504；相继 ≥2 次等不到首字节且其间 400 ms 全无数据
   ┌──────────────────────────────────────────────────────┐
   │            静默≥100 ms        探测失败且静默≥400 ms     ▼
 Healthy ───────────────► Suspect ────────────────────► Ejected（eject_gen＋1；丢弃该端点全部空闲连接）
   ▲  ▲   探测得到应答        │                              │ 每 1 s（失败后 2 s）±20% 以 GET 探测
   │  └──────────────────────┘ 静默≥400 ms 时另发 Congested  │ 成功后隔 200 ms 再探一次
   └─────────────────────────────────────────────────────────┘ 连续 2 次成功
```

   引擎的恢复探测要求 GET 得到 200 且正文为 16 B；得到 404 时先 PUT 探针对象再 GET 一次。只看 404 证明不了什么：它在读数据之前就已返回。探针对象由 DP-02 在启动时写入。kvcat 没有 `kv/*` 的 Put 授权，恢复探测只做 HEAD。

| 常量 | 值 | 说明 |
|---|---:|---|
| 连接超时 | 300 ms | 取代 `min(get_timeout_ms, 3000)` |
| 端点静默多久开始探测 | 100 ms | 判死条件不变，只把探测提前发出 |
| 判死所需静默、探测超时 | 400 ms、350 ms | 在 ADR-06 的上限之内 |
| 单连接正文停滞 | 800 ms | 端点活着、只有这条连接不动：断开并续传 |
| 单次尝试的首字节上限 | `io.get_timeout_ms` | 服务端排队时继续等，由作业级规则决定去留 |
| PUT 正文停滞 / 等应答 | 2 s / min(截止期, 10 s) | 进展＝套接字接受的字节 |

   上述规则与 ADR-06 一致，变更经过见第 6 节变更 1、18。时间线（推导）：丢包黑洞 100＋300（连接超时）＝0.40 s 判死；进程挂死 100＋350＝0.45 s；进程被杀时在途连接收到 RST，随即探测得到“连接被拒”，约几毫秒。全部端点都不可用时，事件回调立即放弃所有存活作业；仍有健康端点时，在途请求的看门狗最多再过 100 ms 发现 `gone()` 并转到别的端点续传。单作业的额外等待：开始时遇到黑洞由首字节预算封顶（8K 为 111 ms），途中遇到 ≤0.45 s（要求 ≤0.5 s），判死前若已不划算由 DP-04 提前放弃。

3. **全部摘除**：`AllDown` 事件先在 `core` 锁内置 `EP_DOWN` 位，再取 `live` 快照，逐个 `end_job(…, Unhealthy, hard=true)`；`read_ready`、`admission_probe`、`write_ready` 立即为否，vLLM 侧直接 MISS。恢复时清位。恢复探测最长间隔 2.4 s，加确认 0.2 s 与两次探测，≤3.5 s 可读（要求 ≤5 s）。

4. **看门狗与新 GET 路径**。`row_get.rs` 每次尝试只有一个 100 ms 粒度的看门狗（实现细节见 DP-12）：

```rust
fn on_tick(&mut self, now: u64) -> Option<GetFail> {
    if self.lease.gone() { return Some(GetFail::EndpointDown); }
    let idle = now - self.last_progress;                                       // 初值为 start
    if idle >= PROBE_AFTER_MS { self.lease.on_idle(self.start, now, false); }
    match self.phase {
        Phase::Connect => None,                                                // 由 300 ms 连接超时封顶，这里只负责尽早触发探测
        Phase::Header if now - self.sent >= self.first_byte_cap => {
            if self.is_get { self.lease.on_no_first_byte(self.sent, now); }    // 写与元数据请求的慢应答由写熔断和调用方处理
            Some(GetFail::Stalled { got: 0 })
        }
        Phase::Body if idle >= BODY_STALL_MS => Some(GetFail::Stalled { got: self.got }),
        _ => None,
    }
}
```

   响应头校验沿用 `validate_kv_headers`（`crates/kvs3-common/src/s3/http1.rs:698`）；连接归还沿用现有连接池，按端点分桶。
   `send_raw`（HEAD、LIST、PUT、POST，以及 kvcat 的全部请求）用同一个看门狗。否则写路径与 kvcat 只能各自等满总超时，也没有人替它们触发探测。

5. **并发窗口**。拥塞信号三种：503、429、`Congested` 事件。

```rust
pub(crate) struct ReadWindow { w: f32, max: f32, cut_ms: u64, grow_ms: u64 }
impl ReadWindow {
    pub fn congested(&mut self, now: u64) { if now - self.cut_ms >= 200 { self.w = (self.w * 0.7).max(2.0); self.cut_ms = now; } }
    pub fn tick(&mut self, now: u64, busy: bool) {                      // 节拍器调用；有积压才增长
        if busy && now - self.cut_ms.max(self.grow_ms) >= 200 { self.w = (self.w + 1.0).min(self.max); self.grow_ms = now; }
    }
}
// 唯一写入点：set_read_limit(min(max_inflight_reads, 舰队许可或字节换算, ⌊w⌋))
```

   窗口变小会让 `PermitGate.held()` 下降，许可随之归还舰队，由别的实例使用。

6. **熔断器只看应答错误**：
   - 样本是行的**最终**结果：成功；或重试用尽后的 5xx、408、429。连接失败、停滞、端点摘除、404、校验失败、取消、403 都不计（第 6 节变更 2）。
   - `breaker.p99_s` 仍解析，但不参与判定；配置里给出时告警一次。
   - 读写互不牵连：写就绪只看写熔断与 `EP_DOWN`。
   - 半开探针沿用 DP-02 的授权键。
   - 读熔断打开时置 `BREAKER` 位（同样在 `core` 锁内，释放熔断器锁之后），存活作业停发，在途收完。

7. **`S3Store` 长寿命化**。`EndpointSet` 与连接池随进程存在；凭据放进 `Arc<CredState { creds, gen, sign_key }>`，`set_credentials()` 整体替换它并令 `gen` 加一。派生的签名密钥必须随凭据一起换：HEAD 的缓存只按日期失效（`crates/kvs3-common/src/s3/http1.rs:1530-1541`），今天靠重建 `S3Store` 才得到新密钥；若把缓存单独留下，换密钥后直到当天结束所有请求都是 403。签名时从同一份快照读出凭据与代号，403 之后按代号决定是否重发（EN-22）。刷新改为单飞，且两次至少间隔 5 s：并发 403 只触发一次文件读取。
   重发规则：连接失败换端点重发；GET、HEAD、LIST 可在任何失败后换端点；PUT 与 POST 只在请求尚未写出时重发，其余交给调用方。`kv/` 行的 PUT 同键同内容，重发无害，所以 `upload_one` 在断连、停滞、端点摘除时换端点再发一次，保住 HEAD 已有的多端点容错（`crates/kvs3-common/src/s3/http1.rs:1593-1617`）。条件写（`LEASE`、`MANIFEST`、WAL）不在此列，由调用方读回判定。

8. **`observe` 模式**：照常计算状态与指标，但选端点仍轮询，不摘除、不置门位，看门狗只按 `first_byte_cap` 与 `BODY_STALL` 结束尝试；本应摘除的次数记为 `would_eject`。合入后先以此模式运行，夜间 GN-03、GN-06 确认 `would_eject` 只出现在注入场景，再在 R5.1 发布前翻转。

9. **kvcat**：`S3Store` 同一份代码。`on` 时端点被摘除后请求立即返回错误，不再逐个等 10 s 连接超时（`crates/kvs3-kvcat/src/main.rs:86-90`）；快照、WAL、GC 循环各有自己的重试。探针键取 `kv/_kvs3_probe/{inst16("kvcat-"＋主机名)}`，只做 HEAD。

**为何不会误判饱和**：判死要求同时满足三条——本端点**所有**连接 400 ms 内一个字节也没收到；新建连接上的 HEAD 在 350 ms 内没有任何应答；期间没有数据到达。首字节那一条绕过了 HEAD，因此同样要求满 400 ms 全无数据：8K 作业的首字节预算只有 111 ms，仅凭“连续两个”会把 0.2 s 的拥塞当成死亡。判活用 HEAD 而不用 GET，是因为 GET 会与业务请求一起排队，过载时会被误当成死亡；恢复则必须用 GET 探针键，证明数据路径已通。满载时舰队在途 ≤56 路、单对象约 102 ms（推导），总有连接在收数据，第一条就不成立。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/s3/endpoints.rs`、`crates/kvs3-common/src/s3/row_get.rs` | 上列类型、`S3Store::get_row` | 新增 |
| `crates/kvs3-common/src/s3/http1.rs` | `S3Store`（字段、`endpoint`、`send_raw`、`set_credentials`）、`HttpClient` 连接池、PUT 正文发送 | 改用 `EndpointSet`；按端点清池；进展式超时 |
| `crates/kvs3-engine/src/breaker.rs` | `Breaker::evaluate`、`record` | 去掉 p99 判定；直方图保留给指标 |
| `crates/kvs3-engine/src/read_exec.rs` | `ReadWindow`、`note_get`、事件处理；`ReadJob.ep_first`（本作业在各端点发出首个 GET 的时刻，长度等于端点数） | 新增 |
| `crates/kvs3-engine/src/lib.rs` | `s3_http_config`、`refresh_s3_credentials`、`write_gate_ready`、`timer_loop` | 见 6、7 |
| `crates/kvs3-engine/src/put.rs` | `upload_one` | 换端点再发一次 |
| `crates/kvs3-kvcat/src/main.rs`、`crates/kvs3-kvcat/src/config.rs` | S3 客户端构造、`features.endpoint_health` | 接入 |
| `crates/kvs3-bench/`（EN-06） | `benchpeer` | `kv/_kvs3_probe/` 前缀按内存表处理，否则 GET 恢复探测得不到 200 |

**配置、指标、日志**
- 配置：`features.endpoint_health`（tier、kvcat）＝`observe`，R5.1 翻转为 `on`；`off` 只供排障。时间常量不开放配置。
- 指标：`endpoint_state{ep}`（`ep` 为端点序号加主机，≤8 个）；`read_permits{kind="cwnd"}`（第 6 节变更 17）；引擎计数器 `would_eject`、`probe_total`、`congested_total`。
- 日志：`event=endpoint_ejected`、`endpoint_recovered`，字段 `ep`、`reason`（silent、connect、server_error）、`silent_ms`、`inflight`；`event=breaker_open` 字段 `op`、`samples`、`errors`。

**兼容、开关与回滚**：开关退回 `observe` 即恢复轮询；熔断口径随开关切换，`off` 与 `observe` 时仍含 p99 规则。单端点部署同样受益。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP06-U1 | unit | 虚拟时钟驱动状态机，枚举静默、探测结果、连接失败、5xx 的组合 | 转移与上图一致；`eject_gen` 单调 |
| DP06-U2 | unit | 2–8 个端点，在途数不等 | 选中较空闲者；`avoid` 生效；全摘除返回 `None` |
| DP06-U3 | unit | 窗口：连续拥塞、恢复、空闲 | 每 200 ms 至多一次 ×0.7；空闲不增长 |
| DP06-U4 | unit | HEAD 探测在途时，同一端点因连续 5xx 被摘除，随后探测返回 200 | 保持 Ejected，`eject_gen` 恰加一 |
| DP06-E1 | perf | `blackhole-1ep`（只有 GET 被挂住，HEAD 正常应答） | ≥2 个作业等不到首字节且满 400 ms 后摘除；黑洞开始 1 s 后每个请求额外等待 0（基线提交等满截止期，红，EN06-6） |
| DP06-E8 | engine | 同一端点上一个 128K 作业正常收数据，另有 8K 作业首字节超预算 | 不摘除 |
| DP06-E11 | engine | 两端点，其一只挂住 GET、HEAD 正常；逐个提交 128 行作业，`read_stop` 取 true、false 各一轮 | 第 3 个作业起不再访问该端点，作业零截断；放开后 ≤5 s 重新使用（只看作业级 `rx==0` 时永不摘除） |
| DP06-E2 | engine | 两端点，一个 `blackhole`，`get_retries=0` | 吞吐 ≥健康容量 90%；作业零截断（端点转移不占重试次数；DP-05 合入前从头重取，之后续传） |
| DP06-E3 | engine | 杀掉对端进程，3 s 后重启 | 摘除 ≤50 ms；重启后 ≤5 s 可读 |
| DP06-E4 | engine | `read_stop=false`，32K 作业（截止期约 2 s），所有首字节延迟 600 ms（`delay`） | 不摘除；窗口收缩；熔断关闭 |
| DP06-E9 | engine | `read_stop=true`，同样的延迟持续 60 s 后撤销（首字节预算上限 500 ms，此时冷层等于不可用） | ≤1 s 摘除，其后请求零等待；撤销后 ≤5 s 可读 |
| DP06-E5 | perf | 16 进程压满限速链路 10 分钟 | 摘除 0、熔断 0（基线提交会打开，红） |
| DP06-E6 | engine | 两端点之一恒返回 500 | 10 个错误后摘除，恢复探测不放回；DP-05 合入后 `get_retries=2` 时作业零截断 |
| DP06-E7 | engine | 1 s 内 100 次 403 | 凭据只重读 1 次；连接池保留 |
| DP06-E10 | engine | 同一天内更换密钥，旧密钥立即作废 | 换后首个请求即成功（签名缓存未随之更换时持续 403） |
| DP06-C1 | contract | kvcat 的 S3 端点黑洞 | 黑洞开始 0.5 s 后，请求 ≤1 ms 返回错误（HEAD 每个请求等满超时，红） |
| DP06-X1 | chaos | CH-04、CH-05、CH-12、CH-13 | 见主文档 §5.5 |

**验收标准**：KPI-43、KPI-44、KPI-45。

**任务拆分**：① `EndpointSet`：选择、租约、计数（0.75 日）；② 状态机与虚拟时钟单测（0.75 日）；③ `row_get.rs` 骨架：取连接、头校验（0.75 日）；④ 看门狗与停滞裁决（0.5 日）；⑤ 探测、恢复、门位（0.75 日）；⑥ 窗口与熔断口径（0.75 日）；⑦ 凭据替换、PUT 进展超时、kvcat 接入（1 日）；⑧ 注入与混沌用例（0.75 日）。合计 6 日。

**风险**：HEAD 探针在服务端走元数据路径，盘阵全部阻塞时也会超时，此时摘除是正确结果。中间设备只丢大包时探测成功而正文停滞，由 800 ms 的单连接规则断开重试，重试仍失败则作业以 `partial` 结束；熔断器不计这类失败，由 `get_retries_total{reason="stalled"}` 的告警发现。

### DP-08 引擎带宽估计器、admission_probe 与端到端准入验收

**目标与关联问题**：RC-01（引擎半边）。空闲链路上单个有负载实例按整条链路估算加载时间；一次慢样本不会造成长期拒绝；准入判断只需一次 FFI，不取全局锁（KPI-07）。

**现状**
- 准入带宽是 `b_share`（`crates/kvs3-engine/src/budget.rs:136-152`）：kvcat 未给份额时回退为 `link ÷ 活跃数`（`crates/kvs3-engine/src/budget.rs:189`）或 `link ÷ fleet_size`；上一秒若被字节预算挡过，还会收缩到实测 EMA。引擎从未估计过“自己实际能跑多快”。
- Python 为一次判断分别调用 `contiguous_present_packed`、`inflight_read_bytes`、`b_share_bytes_per_s`（`python/kvs3/policies.py:73-86`），后两者各取一次 budget 锁；`inflight_read_bytes` 只含在途对象，不含排队中的作业。
- 存在性判断对每个键最多查 5 张 `HashMap`（SipHash）再格式化 kid 查过滤器（`crates/kvs3-engine/src/presence.rs:455-469`、`crates/kvs3-common/src/fuse16.rs:34`）。

**设计**

1. **带宽估计**

```rust
// crates/kvs3-engine/src/budget.rs（新增）
pub(crate) struct Sample { rate: f64, rows: u32, secs: f64, blocked: f64, faulted: bool, offer: f64 }
pub(crate) struct BwEstimator { link: f64, cap: f64, ring: [f64; 8], len: usize, pos: usize, valid_ms: u64, raised_ms: u64 }
impl BwEstimator {
    pub fn new(link: f64) -> Self { Self { link, cap: link, ring: [0.0; 8], len: 0, pos: 0, valid_ms: 0, raised_ms: 0 } }
    pub fn observe(&mut self, s: &Sample, now: u64) {
        if s.rows < 8 || s.secs < 0.02 || s.blocked >= 0.05 || s.faulted || s.offer < 0.9 * self.link { return; }
        self.ring[self.pos] = s.rate; self.pos = (self.pos + 1) % 8; self.len = (self.len + 1).min(8);
        let best = self.ring[..self.len].iter().cloned().fold(0.0, f64::max);
        self.cap = (1.15 * best).min(self.link);
        self.valid_ms = now;
    }
    /// 30 s 没有有效样本后，每 10 s 乘 1.5 直到 link；抬升时清空旧样本
    pub fn cap(&mut self, now: u64) -> f64 {
        while self.cap < self.link {
            let next = if self.raised_ms > self.valid_ms { self.raised_ms + 10_000 } else { self.valid_ms + 40_000 };
            if now < next { break; }
            self.cap = (self.cap * 1.5).min(self.link); self.raised_ms = next; self.len = 0; self.pos = 0;
        }
        self.cap
    }
}
```

   - 样本在读作业结束时生成。`rate` 为“首个正文字节到结束”之间引擎收到的全部字节除以活跃时长（DP-04 速率计的口径），因此并行作业互不压低对方的样本。
   - `blocked` 为“有就绪行、在途已达上限、且上限低于 `max_inflight_reads`”的时间占比；`faulted` 指区间内出现过端点事件或重试。
   - 从 1.15 GB/s 起步，抬升发生在 40、50、60、70、80 s，到 80 s 为 8.73 GB/s，可准入 8,192 token（需 8.52 GB/s，推导），满足 ≤90 s。

2. **准入速率**：`b_admit = min(cap(now), max(grant, offer))`。`Budget::server_share()`（DP-07）在 kvcat 失联时返回 `link ÷ 最后已知读者数`，从未连上时返回 `link ÷ fleet_size`，并给出是否新鲜。HEAD kvcat 没有 `offer`，此时样本有效性改用 `grant ≥ 0.9×link` 判断。

3. **`admission_probe`**

```rust
fn admission_probe(&self, blob: &Bound<'_, PyBytes>, offsets: &Bound<'_, PyBytes>, start: usize) -> PyResult<(usize, u64, f64, u32)> {
    let keys = Keys36::parse(blob.as_bytes(), offsets.as_bytes())?;       // 等长 36 字节键零拷贝；混长键走逐键慢路径
    let mut fl = self.inner.ready_flags();                                 // bit0 可读、bit4 排空
    if fl & 1 == 0 || start >= keys.len() { return Ok((0, 0, 0.0, fl)); }
    let now = mono_now_ms();
    let (rows, tentative) = { self.inner.presence.read().run_from(&keys[start..], now) };        // 锁 1，用完即放
    let ahead = { self.inner.exec.bytes_ahead(rows as f64 * self.inner.row_bytes as f64) };       // 锁 2
    let (b, f) = self.inner.admit_rate(now);                                                       // 锁 3：bit2、bit3
    fl |= f | (tentative as u32) << 1;
    Ok((rows, ahead, b, fl))
}
impl Presence {
    /// 自首键起连续“存在且不在冷却中”的键数；第二项表示中断处的键是否正在写
    fn run_from(&self, ks: &[[u8; 36]], now: u64) -> (usize, bool) {
        for (b, group) in ks.chunks(16).enumerate() {
            let mut loc = [Loc::default(); 16];
            if let Some(f) = &self.snapshot { for (k, l) in group.iter().zip(&mut loc) { *l = f.locate(k); f.prefetch(l); } }
            for (i, k) in group.iter().enumerate() {
                if !self.readable(k, &loc[i], now) { return (b * 16 + i, self.is_tentative36(k, now)); }
            }
        }
        (ks.len(), false)
    }
}
```

   `bytes_ahead(x)`：存活作业中优先级不低于“剩余 x 字节、等待 0 秒”者的未完成字节之和。它不包含同一调度步内已准入但尚未提交的加载，由 DP-09 在 Python 侧累加（第 6 节变更 12）。

   达到 2,048 键 ≤100 µs（每键 49 ns）的四项措施：哈希器直接取键的前 8 字节；空表先用 `is_empty()` 短路；kid 的十六进制用 SSE2 一次转 16 字节；过滤器段长为 2 的幂时用掩码代替 `%`（`crates/kvs3-common/src/fuse16.rs:41-45`），并按 16 键一批预取。估算每键约 43 ns（kid 5、xxh3 8、过滤器 15、三次表查询 15，推导【待实测】）；CP-05 换用 `bf16` 后直接散列原始键，连 kid 一项也省去（第 6 节变更 11）。不达标时把 DP-15 的合并表提前到本项。

4. **`admission_bw=v1`**：`admission_probe` 仍可用，`b_admit` 返回 `b_share`，便于单独回退带宽口径。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/budget.rs` | `BwEstimator`、`Sample`、`admit_rate` | 新增 |
| `crates/kvs3-engine/src/read_exec.rs` | `bytes_ahead`、作业结束时产生样本 | 新增 |
| `crates/kvs3-engine/src/presence.rs` | `run_from`、`readable`、哈希器 | 新增、替换 |
| `crates/kvs3-common/src/fuse16.rs` | `locate`、`prefetch`、掩码 | 新增；`contains` 结果不变 |
| `crates/kvs3-engine/src/lib.rs` | `admission_probe` | 新增 |

**配置、指标、日志**
- 配置：`features.admission_bw`＝`v1`，R5.1 与 `read_exec` 同版本翻转为 `v2`；`read_exec=v1` 时强制按 v1。
- 指标：`admit_bandwidth_bytes_per_s{kind}`，`kind` 取 `cap`、`grant`、`offer`、`admit`。
- 日志：`event=bw_sample`，字段 `rate`、`valid`、`reject_reason`；`event=bw_raise`，字段 `cap`。

**兼容、开关与回滚**：对 HEAD kvcat 可用，只是没有 `offer`，能准入的长度退回 `grant` 口径。回滚时置 `admission_bw=v1`，不需要动 kvcat。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP08-U1 | unit | 注入一次 1 GB/s 有效样本，之后无样本 | 80 s 时 `cap` ≥8.52 GB/s；90 s 内回到可准入 8K |
| DP08-U2 | unit | 逐条破坏有效性条件 | 样本全部被拒 |
| DP08-U3 | unit | `run_from` 与逐键 `maybe_present`、`in_cooldown`、`is_tentative` 对照，随机 10⁵ 组 | 完全一致 |
| DP08-B1 | perf | `hot` 用例 `presence_2048`，过滤器 10M 键、增量 10 万条 | ≤100 µs；control 锁 0 次 |
| DP08-E1 | engine | 3 个不同大小的作业在读，探测新作业 | `ahead` 等于优先级更高者的剩余字节之和 |
| DP08-X1 | e2e | 8 引擎＋真实 kvcat＋`benchpeer`，1 个有负载，8K…128K 的 70B 加载各 200 个 | 准入率 ≥95%（HEAD 为 0，红）；ETA÷实际 p90 在 0.8–1.2 |
| DP08-X2 | e2e | 同上，2 个实例同时满载 | 各自 `b_admit` ≈ 链路一半；无集体截断 |

**验收标准**：KPI-07；DP08-U1；DP08-B1。

**任务拆分**：① 估计器、样本与准入速率（0.5 日）；② `run_from` 与快速路径（0.75 日）；③ `admission_probe`、`bytes_ahead`（0.5 日）；④ 8 实例端到端用例（0.75 日）。合计 2.5 日。

**风险**：真实带宽长期低于 `link_bytes_per_s`（例如交换机收敛比）时，每 90 s 会错放少量请求，损失由 DP-04 限定；`event=bw_sample` 的有效样本长期 <0.8×link 时应下调该配置，由 `kvs3 doctor` 提示。

### DP-12 接收循环、单看门狗、槽区预缺页与同域绑核

**目标与关联问题**：RC-04、RC-19。把每 GB CPU 压到 0.30 CPU·s 以下，消除首轮缺页，16 实例压满链路（KPI-02…KPI-05）。

**现状**
- 每次 read 至多 1 MiB 且各建一个定时器（`crates/kvs3-common/src/s3/http1.rs:973`、`crates/kvs3-common/src/s3/http1.rs:579-589`）。没有接收低水位，按每 64 KiB 唤醒一次估算，线速下约 15.8 万次/s（推导）。1 MiB 收完再哈希，数据已离开二级缓存。
- tier 进程以 `populate=False` 映射槽区（`vllm-0.35.0:vllm/v1/kv_offload/tiering/spec.py:428`），每个 20 MiB 行首次写入产生 5,120 次缺页。worker 会预填自己的部分（`vllm-0.35.0:vllm/v1/kv_offload/cpu/shared_offload_region.py:323-327`），但页表映射是逐进程的。
- `cpu_list` 只接受手填（`crates/kvs3-engine/src/numa.rs:6`），模板写死 32–41 号核。

**设计**

1. **接收循环**

```rust
const CHUNK: usize = 256 << 10;                 // 收一段、哈希一段，哈希命中二级缓存
const LOWAT: usize = 512 << 10;

async fn recv_body<S: AsyncRead + SocketHint + Unpin>(s: &mut S, sink: &mut RowSink<'_>, end: usize, w: &mut Watch<'_>, rx: &RxMeter, lowat: bool) -> Result<(), GetFail> {
    let (mut cur, mut starved) = (1usize, false);                          // cur：已设的水位，内核默认 1
    while sink.filled < end {
        let left = end - sink.filled;
        let want = if lowat && !starved { LOWAT.min(left) } else { 1 };
        if want != cur { s.rcv_lowat(want); cur = want; }
        let upto = sink.filled + CHUNK.min(left);
        let n = tokio::select! {
            biased;
            r = s.read(&mut sink.dst[sink.filled..upto]) => r.map_err(|_| GetFail::Reset { got: sink.filled })?,
            () = w.tick() => {                                               // 100 ms 没有进展
                if let Some(e) = w.on_tick(now_ms()) { return Err(e); }
                starved = true;                                              // 水位降到 1，直到读到数据为止
                continue;
            }
        };
        if n == 0 { return Err(GetFail::Truncated { got: sink.filled }); }
        sink.advance(n);                                                     // filled += n，并哈希新到的整块
        w.progress(n); rx.add(n); starved = false;
    }
    if cur != 1 { s.rcv_lowat(1); }                                          // 归还连接池前必须复位
    Ok(())
}
```

   - `starved` 必须保持到下一次读成功：若降到 1 后立即抬回 512 KiB，epoll 取事件时会按当前水位重新判断，已到的不足水位的数据仍不可见（推导自 `epoll` 的复查语义【待核实：目标内核源码】），表现为慢流被误判停滞。
   - 512 KiB 水位把唤醒降到约 2 万次/s（推导）。`SO_RCVLOWAT` 自 Linux 2.6.28 起影响 epoll 可读性（引用 socket(7)）；它对接收缓冲与窗口的影响随内核而异【待实测】，开关 `rcv_lowat` 可单独关闭。
   - 水位状态保存在 `Conn { stream, lowat }` 中。`return_pooled` 见到 `lowat != 1` 即关闭该连接并计数，不放回池中。
   - 响应头一次读 ≤8 KiB，随头到达的正文前缀拷贝入槽，这是唯一的用户态拷贝，每行 ≤8 KiB（第 6 节变更 15）。

2. **单看门狗**：每次尝试一个 `Sleep`，进展时只更新时间戳，不碰定时器：

```rust
impl Watch<'_> {
    async fn tick(&mut self) {
        loop {
            self.sleep.as_mut().await;
            let due = self.last_progress + TICK_MS;                          // TICK_MS = 100
            if now_ms() >= due { self.sleep.as_mut().reset(after_ms(TICK_MS)); return; }
            self.sleep.as_mut().reset(at_ms(due));                           // 期间有进展：顺延，不返回
        }
    }
}
```

   每连接定时器操作 ≤10 次/s，与读次数无关（HEAD 每次 read 一次）。

3. **预缺页线程**。独立 OS 线程 `kvs3-prefault`（nice 10），按 2 MiB 块工作：

```rust
fn prefault(r: Arc<SlotRegion>, stop: &AtomicBool, st: &PrefaultStats) {
    let mut todo: Vec<u32> = (0..r.blocks_2m() as u32).collect();            // 480 GiB 为 245,760 块
    let mut last_new = Instant::now();
    while !todo.is_empty() && !stop.load(Relaxed) {
        let force = last_new.elapsed() >= Duration::from_secs(60);           // 60 s 没有新块驻留：剩余块无人放置
        let before = todo.len();
        todo.retain(|&b| {
            if stop.load(Relaxed) || !(force || r.block_resident(b)) { return true; }   // mincore：512 页全部驻留
            match r.populate_write(b) {                                      // madvise(…, MADV_POPULATE_WRITE = 23)
                Ok(()) => { st.done.fetch_add(1, Relaxed); false }
                Err(libc::EINVAL) => { stop.store(true, Relaxed); true }     // 内核 <5.14：放弃，不逐页写
                Err(_) => { st.failed.fetch_add(1, Relaxed); false }
            }
        });
        if todo.len() < before { last_new = Instant::now(); } else { std::thread::sleep(Duration::from_millis(500)); }
    }
}
```

   60 s 从最近一次出现新驻留块起算，而不是从启动起算（第 6 节变更 14）。对已驻留的共享内存页，populate 只建立本进程的页表项，不分配新页，因此不改变 worker 首触确定的 NUMA 归属；vLLM 自己也用同一常量预填（`vllm-0.35.0:vllm/v1/kv_offload/cpu/shared_offload_region.py:28-36`）。代价：480 GiB 约 960 MiB 页表内存，每个引擎进程一份；单线程耗时 20–60 s【待实测】。预缺页完成前的加载照常进行，只是多几次缺页。

4. **自动绑核**（`cpu_auto_numa` 开且未给 `cpu_list`）：

```rust
pub(crate) fn auto_cpus(ep: SocketAddr, r: &SlotRegion, threads: usize) -> Option<Vec<usize>> {
    let nic = iface_of(local_addr_for(ep)?)?;               // UDP connect 只选路不发包；getifaddrs 对应到接口
    let nic_node = numa_node_of(&nic)?;                     // /sys/class/net/{if}/device/numa_node；bond 逐个看 lower_*
    let hist = r.sample_nodes(512)?;                        // move_pages(0, …, nodes=NULL) 只查询不迁移
    let node = hist.majority(0.6).unwrap_or(nic_node);      // 槽区 ≥60% 在一个节点上则用它，否则跟随网卡
    let mut cpus = cpus_of_node(node)?.intersect(&allowed_cpus().ok()?);
    cpus.subtract(&narrow_masks_of_children());             // 只避开被显式绑到少数核的 worker 进程
    (cpus.len() >= threads).then(|| cpus.into_vec())
}
```

   槽区分布要等 worker 放置页面后才知道，所以 `kvs3-io` 线程先按网卡节点绑定，预缺页首轮结束后重新判断一次，按记录的 tid 调 `sched_setaffinity`。任何一步失败都保持不绑定并记日志。vLLM 开启 `numa_bind`（`vllm-0.35.0:vllm/config/parallel.py:477`）时 worker 掩码为整个节点，不属于“少数核”，不排除。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/s3/row_get.rs` | `recv_body`、`Watch`、`Conn` | 替换 DP-06 的朴素循环 |
| `crates/kvs3-common/src/s3/http1.rs` | `return_pooled`、`SocketHint for TcpStream` | 水位检查；setsockopt |
| `crates/kvs3-engine/src/slots.rs` | `block_resident`、`populate_write`、`sample_nodes`、`prefault` | 新增 |
| `crates/kvs3-engine/src/numa.rs` | `auto_cpus` 及辅助函数、按 tid 绑定 | 新增 |
| `crates/kvs3-engine/src/lib.rs` | `start`、`close` | 启停预缺页线程；记录 io 线程 tid |

**配置、指标、日志**
- 配置：`features.rcv_lowat`、`features.prefault`、`features.cpu_auto_numa`＝false，R5.1 翻转为 true；三者相互独立。
- 指标：引擎计数器 `prefault_blocks_done`、`prefault_blocks`（总块数）、`prefault_failed`、`rx_wakeups`、`lowat_leak`（归还时水位未复位，应恒为 0）。
- 日志：`event=cpu_binding`，字段 `nic`、`nic_node`、`slot_nodes`、`cpus`；`event=prefault_done`，字段 `seconds`、`blocks`、`forced`。

**兼容、开关与回滚**：三项各自关闭即回到 DP-06 的循环、逐页缺页与手填绑核。非 Linux 平台自动关闭。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP12-U1 | unit | 内存流桩：任意切分、任意停顿 | 收到的字节与摘要正确；归还前水位为 1 |
| DP12-U2 | engine | 真实套接字，每 90 ms 到达 1 KiB 的慢流；另一组停 300 ms 后一次到达 100 KiB（不足水位） | 不判停滞；`starved` 生效；水位调低后 ≤5 ms 读到已在内核中的数据（检验 `setsockopt` 会重新触发可读事件） |
| DP12-E1 | engine | 同一连接池混跑 200 B 的 404 与 1 MiB 的 200（水位的 2 倍），共 10⁶ 次，约 0.5 TB、环回约 1 分钟（推导）；20 MiB 行另跑 10⁴ 次 | 无挂起；`lowat_leak=0` |
| DP12-E2 | engine | 子进程先触碰一半槽区并绑定节点 1，再启动预缺页 | 已触碰页仍在节点 1；60 s 后其余块被填充 |
| DP12-E3 | engine | 预缺页后读 1,000 行 | 进程次缺页 ≤1 次/行（HEAD 首轮 5,120，红） |
| DP12-U3 | unit | 伪造的 sysfs 目录树：单网卡、bond、无 numa_node、子进程掩码 | `auto_cpus` 结果符合规则或返回 `None` |
| DP12-P1 | perf | `get-512x20m-1job` 逐项开关对照 | 各开关的 CPU·s/GB 与唤醒次数入库 |
| DP12-R1 | real | 16 进程对 RustFS 1.1.0，10 分钟 | KPI-02、KPI-03、KPI-04、KPI-05 |

**验收标准**：KPI-02…KPI-05；DP12-E1、E2。

**任务拆分**：① 接收循环与低水位（0.75 日）；② 单看门狗（0.5 日）；③ 混跑、fuzz、连接池守卫（0.5 日）；④ 预缺页（0.75 日）；⑤ 自动绑核（0.75 日）；⑥ 16 进程对真实 RustFS 的首测（0.5 日）；⑦ 调优达标（0.75 日）。合计 4.5 日。

**风险**
- 内核在低水位下收紧接收窗口会降低单连接吞吐：以 DP12-P1 的开关对照决定是否翻转，水位值是常量，可改为 256 KiB。
- KPI-02 受 RustFS 而非引擎限制时按 R-02 改判，L3 与 L4 之差归因服务端。

### DP-13 运行时分派 xxh3 与分配器裁决

**目标与关联问题**：RC-19。同一个 wheel 在 AVX2 主机上按 AVX2 速度哈希，在只有 SSE2 的主机上仍能运行且结果逐位一致；是否引入 jemalloc 由数据决定。

**现状**
- `xxhash-rust` 0.8.21 只有编译期 SIMD 选择（已核对源码），发布 wheel 按 x86-64 基线编译，只用 SSE2。开发机实测 20 MiB 行 1.391 ms，即 14 GiB/s（实测）；公开数据为 SSE2 31.5 GB/s、AVX2 59.4 GB/s（引用，Intel i7-9700K）。
- jemalloc 是默认关闭的编译特性（`crates/kvs3-engine/src/lib.rs:18-20`），没有收益数据。

**设计**

1. **定长、连续缓冲的增量 XXH3-64**。行长已知且数据本就连续入槽，不需要通用流式实现的内部缓冲与拷贝，只需在每段到达后吃掉其中的整块：

```rust
// crates/kvs3-common/src/xxh3.rs（新增）
#[derive(Clone, Copy)] enum Kernel { Avx2, Portable }
pub struct RowXxh3 { acc: [u64; 8], done: usize /* 已吃掉的字节，1,024 的倍数 */, len: usize, k: Kernel, slow: Option<xxhash_rust::xxh3::Xxh3> }

impl RowXxh3 {
    pub fn new(len: usize) -> Self;                       // len ≤240 或 Portable：走 slow（xxhash-rust）
    /// buf 为行首切片，buf[..filled] 已就绪；可反复调用，filled 单调不减
    pub fn advance(&mut self, buf: &[u8], filled: usize) {
        if let Some(h) = &mut self.slow { h.update(&buf[self.done..filled]); self.done = filled; return; }
        let tail = (self.len - 1) / 1024 * 1024;          // 末块留给 finish，即使 len 恰为 1,024 的倍数
        let end = (filled / 1024 * 1024).min(tail);
        if end > self.done {
            // SAFETY: Kernel::Avx2 只在 is_x86_feature_detected!("avx2") 为真时选中
            unsafe { blocks_avx2(&mut self.acc, &buf[self.done..end]) };
            self.done = end;
        }
    }
    pub fn finish(mut self, buf: &[u8]) -> u64 {
        if let Some(mut h) = self.slow.take() { h.update(&buf[self.done..self.len]); return h.digest(); }
        self.advance(buf, self.len);
        for i in 0..(self.len - 1 - self.done) / 64 { accumulate(&mut self.acc, &buf[self.done + 64 * i..], 8 * i); }   // 末块的完整条带
        accumulate(&mut self.acc, &buf[self.len - 64..], 121);                                                          // 最后 64 字节
        merge(&self.acc, 11, (self.len as u64).wrapping_mul(PRIME64_1))                                                  // 第三参为起始值，末尾 avalanche
    }
}
#[target_feature(enable = "avx2")]
unsafe fn blocks_avx2(acc: &mut [u64; 8], data: &[u8]) {
    // 每块 1,024 字节：16 条 64 字节带，密钥每带前移 8 字节；块末以密钥偏移 128 做一次 scramble
}
```

   `accumulate` 的第三参是默认密钥内的字节偏移。上面是 XXH3 规范的长输入分支（>240 字节、seed 0、默认密钥），连同内核约 120 行。偏移与末块规则已对照 `xxhash-rust` 0.8.21 的源码；上述增量算法用独立脚本实现后，300 组随机切分与一次性结果一致，并复现 xxHash 自带的校验值：输入第 i 字节为 `g>>56`（g 初值 2654435761，每字节后乘 11400714785074694797，取低 64 位），长度 403、512、2,048、2,240、2,367 的结果依次为 `cdeb804d65c6dea4`、`617e49599013cb6b`、`dd59e2c3a5f038e0`、`6e73a90539cf2948`、`cb37aeb9e5d361ed`。这五个值作为单测的固定样本。aarch64 上 `Portable` 即 `xxhash-rust` 的 NEON 版本。写路径与 RDMA 整行校验调用同一实现的一次性入口 `xxh3_row(&[u8])`。
   备选方案：链接上游 C 库的运行时分派入口【待核实】。它多一个 C 编译依赖，只有自写内核达不到 40 GB/s 时才采用。

2. **构建参数**：wheel 维持 x86-64 基线，不加 `-C target-cpu`。在镜像构建中用 `objdump` 检查：除 `target_feature` 函数外不得出现 `ymm` 寄存器，防止误引入更高指令集。

3. **分配器裁决**：同一提交构建两个 wheel（有无 `jemalloc` 特性），在 `get-512x20m-1job` 与 `get-4096x1.75m-1job` 上做 ABBA。吞吐或 CPU 改善的 95% 区间下界 <3% 即删除该特性与依赖；≥3% 才立项引入。结论与数据写入 `proof/claims.toml`。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/xxh3.rs` | `RowXxh3`、`xxh3_row`、`blocks_avx2` | 新增；`xxh3_u64`、`xxh3_hex` 改走 `xxh3_row` |
| `crates/kvs3-common/src/s3/row_get.rs` | `RowHash` | 使用 `RowXxh3` |
| `crates/kvs3-engine/Cargo.toml`、`crates/kvs3-engine/src/lib.rs` | `jemalloc` 特性 | 按裁决删除或保留 |
| `proof/claims.toml` | `xxh3-per-core`、`allocator-ab` | 新增 |

**配置、指标、日志**：无配置。启动日志 `event=cpu_features`，字段 `xxh3_kernel`。

**兼容、开关与回滚**：摘要值不变，对象格式不受影响。无开关；`KVS3_XXH3=portable` 仅在测试构建中可强制内核。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP13-U1 | unit | 五个固定样本；长度 0–4,200 逐一、及随机至 32 MiB，任意切分到达 | 与上列数值及 `xxhash_rust::xxh3::xxh3_64` 逐位相同 |
| DP13-U2 | unit | 强制 Portable 与 AVX2 各跑 U1 | 结果相同 |
| DP13-F1 | fuzz | 任意内容、长度、切分 | 与参考实现相同 |
| DP13-E1 | engine | 在屏蔽 AVX2 的虚拟机（CPUID 掩码）中加载 wheel 并读写 | 正常运行，无非法指令 |
| DP13-P1 | perf | 单核、256 KiB 块、数据在二级缓存 | ≥40 GB/s【待实测】；HEAD wheel 入库作对照 |
| DP13-P2 | perf | 分配器 ABBA | 得出结论并登记 |

**验收标准**：DP13-U1、E1、P1；`allocator-ab` 有登记结论。

**任务拆分**：① `RowXxh3` 与对照测试（1 日）；② 接入、CPUID 掩码用例、反汇编检查（0.5 日）；③ 分配器 A/B 与登记（0.5 日）。合计 2 日。

**风险**：AVX2 在部分旧服务器 CPU 上降频。以整机 CPU·s/GB 而非单核哈希速率作最终判断；若整机不降反升，`Kernel` 默认改回 `Portable`。

## 4. P2 工作项

### AV-06 panic 边界、循环监督与引擎生命周期

**目标与关联问题**：RC-77、RC-82。引擎内部任何 panic 都不会让 vLLM 的 EngineCore 退出，只让本层降级为 MISS；后台循环不会静默消失；启动与关闭可重入、可回滚、不泄漏（KPI-47）。

**现状**
- PyO3 把 Rust panic 变成 `PanicException`，它继承 `BaseException`，vLLM 与本项目的 `except Exception` 都接不住。只有 `close` 的调用处写了 `except BaseException`（`python/kvs3/vllm_tier.py:717`）。
- 引擎源码有约 500 处 `lock().unwrap()` 一类写法（含测试）。任一线程持 control 锁时 panic，之后所有取锁者连锁 panic。
- 六个后台循环用裸 `spawn` 启动（`crates/kvs3-engine/src/lib.rs:2264-2296`），panic 后无人知晓：delta 循环停止意味着视图永久陈旧，心跳停止意味着份额失效。kvcat 同样（`crates/kvs3-kvcat/src/main.rs:185`、`crates/kvs3-kvcat/src/main.rs:424`）。
- `start` 先查 `started`（`crates/kvs3-engine/src/lib.rs:3724`）、末尾才置位（`crates/kvs3-engine/src/lib.rs:3776`），并发调用会建出两个 runtime；中途失败时部分状态不回滚。
- `close` 直接丢弃 RDMA 传输与槽区（`crates/kvs3-engine/src/lib.rs:4351-4352`），不等未决写入的隔离窗口。

**设计**

1. **FFI 边界**。每个 `#[pymethods]` 函数体包一层：

```rust
fn guard<R>(&self, what: &'static str, safe: R, f: impl FnOnce() -> R) -> R {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|p| { self.inner.fail(what, &p); safe })
}
```

| 入口 | 安全返回值 | FAILED 状态下 |
|---|---|---|
| `read_ready`、`write_ready` | false | 直接返回 |
| `lookup_probe`、`admission_probe`、`present_flags_packed` 等 | 0、`(0, 0, 0.0, 0)`、全 0 | 直接返回 |
| `submit_get*`、`submit_put*` | 正常返回，但必有一个完成项（读全 5，写全 7） | 同左，不进入执行器 |
| `poll`、`released_tokens` | 空列表；已取出的完成项由守卫放回队列 | **照常执行**：在途作业仍要交付 |
| `drain`、`close`、`await_releases` | 返回 | 照常执行 |
| `stats*` | 空 | 照常执行 |

   提交类入口用 `CompletionDebt { job, n, paid }` 保证完成项恰好一个：执行器接收作业时把 `paid` 置真，否则 Drop 时补一个全失败的完成项。任何路径都不允许 vLLM 等不到作业结果。

2. **锁中毒**。引擎内的 `std::sync::Mutex`、`RwLock` 全部换成 `kvs3_sync::Lock`、`RwLk`（机械替换，单独一次提交）。中毒时取回内部值、`poisoned_total` 加一并进入 FAILED：数据可能不一致，所以不再提供服务，但也不再级联 panic。同一模块提供自由函数 `lock_or_recover(&std::sync::Mutex<T>)`，供尚未换类型的代码使用（EN-24 的 lint 只认这两种取锁方式）。

3. **FAILED 状态**是一个只进不退的位（DP-15 位图中的一位，本项先用 `AtomicBool`）。进入条件：FFI 内 panic、锁中毒、同一循环 5 分钟内 panic ≥3 次。动作：停收新作业，存活作业停发并收尾，`ready` 指标归 0，写一条 ERROR 日志。恢复只能靠重启进程，不做自动复位。

4. **监督器**，引擎与 kvcat 共用：

```rust
// crates/kvs3-common/src/supervise.rs（新增）
thread_local! { static CONTAINED: Cell<bool> = const { Cell::new(false) }; }
pub fn contained() -> bool { CONTAINED.with(Cell::get) }
pin_project! { /// poll 期间置 CONTAINED，供 panic 钩子区分“有人接管”与“无人接管”
    pub struct Contain<F> { #[pin] f: F } }

/// 监督循环本体。Instant 取 tokio::time::Instant，随仿真的虚拟时钟走；seed 供抖动，由调用方给出，同一种子的重启时刻可重现（EN-20）
pub async fn supervised<F, Fut, G>(name: &'static str, seed: u64, stop: Arc<AtomicBool>, give_up: G, mk: F)
where F: Fn() -> Fut + Send + Sync + 'static, Fut: Future<Output = ()> + Send + 'static, G: Fn(&'static str) + Send + 'static {
    // give_up 须能捕获 EngineInner：FAILED 是每个引擎实例的状态，函数指针做不到
    let (mut back, mut hits, mut rng) = (100u64, VecDeque::<Instant>::new(), SplitMix64(seed));
    loop {
        let t0 = Instant::now();
        let r = Contain { f: AssertUnwindSafe(async { mk().await }).catch_unwind() }.await;   // mk() 自身 panic 也接得住
        if stop.load(Relaxed) { return; }
        if r.is_err() {
            note_panic(name);                                             // panics_total{component=name}
            hits.push_back(Instant::now());
            while hits.front().is_some_and(|t| t.elapsed() > Duration::from_secs(300)) { hits.pop_front(); }
            if hits.len() >= 3 { return give_up(name); }                  // 引擎：进入 FAILED；kvcat：abort
        }
        if t0.elapsed() > Duration::from_secs(60) { back = 100; }
        tokio::time::sleep(jitter(back, &mut rng)).await;
        back = (back * 2).min(5_000);
    }
}
/// 引擎用：h.spawn(supervised(…))。kvcat 改用 env.spawn(name, supervised(…))：自行派生的任务不归仿真节点管理，无法冻结或撤销
pub fn supervise<F, Fut, G>(h: &Handle, name: &'static str, stop: Arc<AtomicBool>, give_up: G, mk: F) -> JoinHandle<()>;
/// 同步闭包的同类包装：执行期间置 CONTAINED 并捕获 panic
pub fn contain<R>(f: impl FnOnce() -> R) -> std::thread::Result<R>;
```

   `pin_project!` 指手写的等价投影，不引入新 crate。`note_panic` 记入本模块的进程级计数表，引擎与 kvcat 各自导出为 `panics_total{component}`。全部边界都依赖栈展开：发布 profile 不得设置 `panic = "abort"`，由 GP-03 检查。循环函数每次重启都从共享状态重新读取进度，不依赖任务内局部变量：delta 循环从 `applied_seq` 续读，发布循环的在途批次由 Drop 放回队列。

5. **生命周期状态机**

```text
 Created ──start──► Starting ──成功──► Started ──close──► Closing ──► Closed
    ▲                  │ 失败：逆序执行 undo                              ▲
    └──────────────────┘                    Created ──close──────────────┘
```

```rust
struct Lifecycle { st: std::sync::Mutex<St>, cv: std::sync::Condvar }      // 只在 start、close 使用；中毒按 FAILED 处理
fn start(...) -> PyResult<()> {
    match self.life.enter_start(region) {                                  // Starting、Closing 期间在 cv 上等待（不持 GIL）
        Enter::Run => {}
        Enter::AlreadySame => return Ok(()),                               // 同一区域重复启动：幂等
        Enter::Conflict => return Err(value_error("engine already started with another region")),
        Enter::Closed => return Err(runtime_error("engine closed")),
    }
    let mut undo = UndoStack::new();                                       // Drop 时逆序执行；成功时 disarm
    let rt = build_runtime(&self.inner)?;           undo.push(move || rt_shutdown());
    self.inner.set_region(region);                  undo.push(|| self.inner.clear_region());
    spawn_lanes_and_loops(&self.inner);
    undo.disarm();
    self.life.finish_start(true);
    Ok(())
}
```

   `close` 的次序（每步失败都继续下一步）：
   1. 置 `CLOSED`，拒绝新作业；读写作业停止派发，**只等在途对象收完**，不等作业剩余部分；在途 RDMA 行至多再等 1 s 应答，之后放弃并登记隔离（同 DP-20 的排空规则）；
   2. 循环冲刷发布与释放队列，直到为空或满 5 s；
   3. 停后台循环；
   4. RDMA：注销注册，等待隔离到期（ADR-16，自第 1 步起至多 121 s）；
   5. 停预缺页线程并 join；
   6. 清除槽区引用，`runtime.shutdown_timeout(2 s)`。

   总时长上限约 123 s，由第 4 步决定；HTTP 模式下通常 <1 s，最长约 7 s 加在途对象。交付分册的停机预算（150 s）据此设定。
   `Drop for Engine` 可能在持有 GIL 的线程上执行，只做有界等待：置 `CLOSED`，放弃全部在途行，`shutdown_timeout(200 ms)`。不能用 `shutdown_background()`：它不等工作线程退出，某个线程可能正在 `read` 里写槽区，而 vLLM 随后就会解除映射；io 线程从不取 GIL，等待不会死锁。若有 RDMA 隔离未到期则泄漏传输对象，宁可泄漏也不释放仍可能被写的内存。

6. **kvcat：能包住的包住，包不住的立即重启**。
   - 后台循环全部以 `env.spawn(name, supervised(…))` 启动（CP-10 的 `Env` 合入前用 `supervise`），`give_up` 默认为 `abort`，AV-08 的单桶任务另给闭包。`Env::cpu` 把闭包放到 `spawn_blocking` 的线程上执行，那里不在 `Contain` 之内，其生产实现须用 `contain` 包住闭包，否则可恢复的 panic 会被下述钩子当成无人接管而中止进程。请求处理函数包在 `Contain` 与 `catch_unwind` 中，panic 返回 500 并计数，单个恶意请求不能打掉服务。
   - panic 钩子：先写结构化日志；若不在 `contained()` 之内，或消息含 `PoisonError`，立即 `process::abort()`。锁中毒意味着目录内存状态可能只改了一半，继续服务比重启更危险；状态从 WAL 与 checkpoint 重建。
   - `kvcat.service` 的 `RestartSec` 由 5 改为 1（`deploy/kvcat/kvcat.service:11`），与 AV-03 是同一处改动，先合入者连同 `tests/contract/test_deploy_contract.py:24` 的断言一起改。恢复时间＝1 s＋加载：1M 对象时远小于 10 s，10M 对象的单实例部署最坏约 11 s（1 s＋KPI-21 的 10 s），超出部分靠 AV-07 的热备。AV-08 的单桶任务可用同一 `supervise` 做到按桶重启。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/supervise.rs`、`crates/kvs3-common/Cargo.toml` | `supervised`、`supervise`、`Contain`、`contain`、`contained`、`note_panic` | 新增；依赖加 `futures`（`catch_unwind`） |
| `crates/kvs3-engine/src/lib.rs` | 全部 `#[pymethods]`、`spawn_loops`、`background_init`、`start`、`close`、`Drop` | 如上 |
| `crates/kvs3-engine/src/*.rs` | 锁类型 | 机械替换 |
| `crates/kvs3-kvcat/src/main.rs`、`crates/kvs3-kvcat/src/api.rs` | 七处 `tokio::spawn`、panic 钩子、处理函数包装层 | 如上 |
| `deploy/kvcat/kvcat.service`、`tests/contract/test_deploy_contract.py` | `RestartSec` 及其断言 | 1 |
| `python/kvs3/vllm_tier.py` | `shutdown` | 去掉对 `BaseException` 的依赖 |

**配置、指标、日志**
- 配置：无。
- 指标：`panics_total{component}`，`component` 取 `ffi`、`read_row`、`put_job`、循环名、`http`；`ready` 在 FAILED 时为 0。
- 日志：`event=panic`，字段 `component`、`location`、`message`（截断到 200 字）；`event=engine_failed`，字段 `reason`；`event=lifecycle`，字段 `from`、`to`、`ms`。

**兼容、开关与回滚**：无开关。行为差别只出现在故障时；正常路径多一次 `catch_unwind`，约数纳秒（推导）。

**测试**（注入点由编译特性 `fault-hooks` 提供，GP-03 断言发布制品未启用）

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| AV06-U1 | unit | 虚拟时钟：同一种子跑两遍 `supervised`，各注入两次 panic，随后第三次；另以 `contain` 在 `spawn_blocking` 线程上执行会 panic 的闭包 | 两遍的重启时刻逐毫秒相同；第三次调用 `give_up`；进程不中止，panic 交还调用方 |
| AV06-E1 | engine | 持 control 锁时 panic，随后调用全部 FFI 入口 | 无 Python 异常；`read_ready=false`（HEAD 抛 `PanicException`，红） |
| AV06-E2 | engine | 在提交读作业的 5 个位置逐一 panic | 每次恰有一个完成项，码全 5 |
| AV06-E3 | engine | delta 循环 panic 一次 / 连续三次 | 重启后续读，视图追平 / 进入 FAILED（HEAD 视图永久陈旧，红） |
| AV06-E4 | engine | 两线程并发 `start`、`close` 共 10⁴ 次 | runtime 只建一次；线程数、fd 数、RSS 不增长 |
| AV06-E5 | engine | 启动在第 1…4 步分别失败 | 回到 Created，可再次启动 |
| AV06-E6 | engine | 有未到期的 RDMA 隔离时 `close`、直接析构 | 前者等到期后返回；后者 ≤300 ms 返回且不解除映射 |
| AV06-E7 | engine（ASan） | 32 路在途读时直接析构引擎，随即释放槽区 | 0 报告；析构 ≤300 ms |
| AV06-C1 | contract | kvcat 处理函数内 panic（不持锁） | 该请求 500，其余请求正常 |
| AV06-C2 | contract | 1M 对象；kvcat GC 循环内 panic；持目录写锁时 panic | ≤5 s 内循环恢复；进程中止并由监督脚本拉起，≤10 s 恢复服务 |
| AV06-X1 | chaos | CH-16 | KPI-47 |

**验收标准**：KPI-47；AV06-E4；工作项验收原文。

**任务拆分**：① FFI 边界、`CompletionDebt`、FAILED（1 日）；② 锁类型替换与监督器（1 日）；③ 生命周期与 `close` 次序（1 日）；④ kvcat 接入（0.5 日）；⑤ `fault-hooks` 与用例（0.5 日）。合计 4 日。

**风险**：FAILED 之后冷层停用直到重启，若由可恢复的瞬时错误触发则过于保守。`panics_total>0` 直接告警（EN-23），由值守决定重启时机；不做自动复位是因为内存不一致的后果是读到错误的键映射。

### DP-14 写预算前缀授予、伸缩截止期与 claim 重试

**目标与关联问题**：RC-06、RC-10。预算不足时写出可负担的最长前缀；慢存储上的大作业不再因固定 20 s 截止期整体失败；claim 偶发超时不丢作业（KPI-11）。

**现状**
- `try_take_write` 对整作业一次性授予（`crates/kvs3-engine/src/budget.rs:228-240`），不够即整作业跳过（`crates/kvs3-engine/src/put.rs:1282`）。被跳过的行不会再次提交，同一请求后续的行因父键缺失全部被 L3 拒绝（`python/kvs3/policies.py:244-249`），并且该分支把前面已通过的行也一起丢掉。
- 截止期固定为提交后 `put_timeout_ms`＝20 s（`crates/kvs3-engine/src/lib.rs:3542`），含排队时间。125 MB/s 的写授予下 20 s 只够 119 行 20 MiB（推导）。
- claim 对整作业发一次，1 s 超时即放弃全部行（`crates/kvs3-engine/src/put.rs:1503-1519`、`crates/kvs3-engine/src/put.rs:1523-1550`）；错误类型是 `String`（`crates/kvs3-engine/src/kvcat_client.rs:225`），分不出连不上与超时。

**设计**

1. **按批推进的写作业**：

```rust
async fn run_put_job_v2(inner: &Arc<EngineInner>, job: &Arc<PutJob>) -> CompletionData {
    let (n, step) = (job.len(), (256 << 20) / inner.row_bytes);
    let step = step.clamp(16, 256);                                          // 20 MiB 行每批 16 行，1.75 MiB 行 146 行
    let mut codes = vec![FAIL_SKIPPED; n];
    let _acct = PendingGuard::new(inner, job);                                // 归还待写字节与 pending_writes
    let mut i = 0;
    while i < n {
        if inner.stopping() || Instant::now() >= job.deadline { codes[i..].fill(FAIL_CANCELLED); break; }
        let k = inner.budget.lock().take_rows((n - i).min(step), inner.row_bytes, mono_now_ms());
        if k == 0 { inner.metrics.write_rows("budget", (n - i) as u64); break; }
        let mut grant = RowGrant::new(inner, k);                              // 未写出的行在 Drop 时退款
        let Ok(st) = claim_retry(inner, job, i..i + k).await else { inner.metrics.write_rows("unclaimed", k as u64); break };
        let hole = upload_batch(inner, job, i..i + k, &st, &mut codes, &mut grant).await;
        if hole { break; }                                                    // 链在此处断开，其后的行暂时不可达
        i += k;
    }
    complete(JobKind::Store, …)
}
```

   - `take_rows(n, row) = min(n, ⌊(tokens＋overdraft) ÷ row⌋)`。HEAD 的条件 `tokens − b ≥ −overdraft` 与它等价，所以 HEAD 能整体授予的作业仍会整体授予。
   - `upload_batch`：`granted` 上传；`exists` 记 `ok=true`、码 7 并立即退款；`busy` 退款，码 7，不算洞（别人正在写）；`tombstoned` 与上传最终失败算洞。洞出现后，已开始上传的行仍收完并发布。
   - 每行成功即 `enqueue_publish_row`（DP-11），不等整批。
   - 批与批之间串行，一次 claim 往返约 2–10 ms，相对每批 0.25–0.35 s 的上传可以忽略。
   - `claim_mode=advisory` 在本路径下按 `sync` 执行并告警一次：分批后 claim 的等待已经很小。

2. **伸缩截止期**：`D = clamp(3 × (排在前面的待写字节 ＋ 本作业字节) ÷ r, 20 s, 120 s)`。`r` 取 `PutMeter`（最近 10 s 有上传的时间里的平均速率），没有样本时取当前写授予，下限 50 MB/s。

   | r | 32 行 | 128 行 | 409 行（20 MiB） |
   |---:|---:|---:|---:|
   | 125 MB/s | 20 s | 64 s | 120 s |
   | 430 MB/s | 20 s | 20 s | 60 s |
   | 1 GB/s | 20 s | 20 s | 26 s |

   到期时已写出的前缀有效，其余记 4。单行 PUT 不再有总时长上限，由 2 s 无进展（DP-06）与 `D` 约束。claim 的 `ttl_s = clamp(D＋10, 60, 600)`。

3. **claim 重试**：

```rust
async fn claim_retry(inner: &EngineInner, job: &PutJob, r: Range<usize>) -> Result<Vec<ClaimStatus>, ()> {
    for (limit_ms, mut pause_ms) in [(1_000u64, 200u64), (2_000, 0)] {
        match timeout(job.left().min(ms(limit_ms)), inner.kvcat_claim(job, r.clone())).await {
            Ok(Ok(st)) if st.len() == r.len() => return Ok(st),
            Ok(Err(KvcatError::Connect | KvcatError::Status(400..=499))) => break,     // 连不上或请求本身有错：重试无益
            Ok(Err(KvcatError::Overloaded { after_ms })) if pause_ms > 0 => pause_ms = after_ms.clamp(200, 2_000),   // 过载 503：按 Retry-After 等待（CP-07）
            _ => {}                                                                       // 超时、5xx、长度不符
        }
        if pause_ms > 0 { sleep(jitter(pause_ms)).await; }
    }
    inner.enqueue_releases(job, r);                                                       // 可能已授予，尽力释放
    Err(())
}
```

   重发是安全的：同一 owner 重复 claim 仍得到 `granted`（`crates/kvs3-kvcat/src/state.rs:1854`）。`allow_unclaimed_writes=true` 时，失败后改用本地存在性去重继续上传，语义同 HEAD。

4. **`KvcatError`**：`Connect`、`Timeout`、`Overloaded { after_ms }`（503 带 `Retry-After`）、`Status(u16)`、`Decode`、`Io`，取代 `String`；`run_put_job`、发布、上报、心跳据此决定是否退避。AV-07 在此枚举上再加 `NotLeader`、`Unavailable`、`Stale` 三个变体。

5. **PUT 许可**：`put_sem` 换成 `PermitGate` 的第二个实例，上限初始为 `max_inflight_puts`，由 AV-11 动态设置；许可只在实际发送期间持有。

6. **Python 侧**：L3 分支改为返回已累积的前缀，而不是空计划；DP-16 引入的段式提交路径同样处理。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/put.rs` | `run_put_job_v2`、`upload_batch`、`claim_retry`、`RowGrant`、`PendingGuard` | 新增；`upload_one` 复用 |
| `crates/kvs3-engine/src/budget.rs` | `take_rows`、`PutMeter` | 新增 |
| `crates/kvs3-engine/src/kvcat_client.rs` | `KvcatError` | 取代 `String` |
| `crates/kvs3-engine/src/lib.rs` | `submit_put_items`、`put_sem` | 截止期、换门 |
| `python/kvs3/policies.py` | `WritePolicy.plan` 的 L3 分支 | 返回前缀（第 6 节变更 13） |

**配置、指标、日志**
- 配置：`features.write_partial_grant`＝false，R5.2 翻转为 true。
- 指标：`write_rows_total{result}` 的 `budget`、`busy`、`exists`、`unclaimed` 开始有值；引擎计数器 `claim_retries`、`put_rate_bytes_per_s`。
- 日志：`event=store_truncated`，字段 `job_id`、`rows`、`written`、`cause`（budget、hole、deadline、unclaimed）。

**兼容、开关与回滚**：开关关闭即走 HEAD 的整作业路径，伸缩截止期与 claim 重试也随之关闭。对 HEAD kvcat 兼容：多次小批 claim 与一次大批等价。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP14-U1 | unit | `take_rows` 与 HEAD `try_take_write` 对照 | HEAD 放行的作业全部整体授予；其余得到最长前缀 |
| DP14-E1 | engine | 预算只够 100 行，提交 128 行 | 写出 96–100 行且为连续前缀（HEAD 为 0，红） |
| DP14-E2 | engine | 首次 claim 延迟 1.5 s；另一组首次得到 503＋`Retry-After: 1` | 重试后写出全部行；没有多余的 claim 残留；第二组两次 claim 相隔 0.8–1.2 s（HEAD 全部丢弃，红） |
| DP14-E3 | engine | 对端 PUT 限速 125 MB/s，128 行作业 | 全部写出（HEAD 20 s 截断，红） |
| DP14-E4 | engine | 第 40 行上传失败（测试调小每批字节上限，使每批恰为 16 行） | 0–39 行发布；同批已开始的行照常收完，第 48 行起不再上传；预算退款准确 |
| DP14-E5 | engine | 反复排空、关闭、kvcat 重启 | 预算、待写字节、pending_writes 最终归零 |
| DP14-U2 | unit | L3 缺父键出现在第 5 个键 | 计划含前 4 个键（HEAD 为空，红） |
| DP14-X1 | e2e | 限速回放 30 分钟 | KPI-11：落盘行数 ≥可负担行数 95%，每请求为连续前缀 |

**验收标准**：KPI-11；DP14-E2、E3。

**任务拆分**：① `take_rows`、`PutMeter`、截止期（0.5 日）；② 批次流水线与洞的处理（1 日）；③ `KvcatError` 与重试（0.5 日）；④ 统计、退款与守卫（0.75 日）；⑤ 换 `PermitGate`（0.5 日）；⑥ Python 前缀（0.25 日）；⑦ 用例与回放（1 日）。合计 4.5 日。

**风险**：截止期放长到 120 s，vLLM 的主层槽位被写作业占用更久，内存紧张时会挤压可用槽位。`max_pending_bytes` 仍是硬上限；`event=store_truncated` 与主层占用率一起看。

### DP-15 无锁就绪位图与发布队列

**目标与关联问题**：RC-12、RC-20。lookup 路径不再取全局锁；后台应用增量、发布、上报时，调度线程不被拖慢；发布队列去重从 O(Q²) 降到 O(1)（KPI-09 的引擎部分）。

**现状**
- 每键一次 `read_ready()`，内部取 control 锁与读熔断锁（`crates/kvs3-engine/src/lib.rs:1288-1301`）；`write_ready` 再加写熔断锁与 budget 锁。
- 同一把 control 锁下执行的重活：上报循环格式化最多 16,384 个 kid（`crates/kvs3-engine/src/lib.rs:2845`）；发布前对至多 4,096 条做两层线性查找（`crates/kvs3-engine/src/lib.rs:2913`、`crates/kvs3-engine/src/lib.rs:257-270`）；每次入队再线性查找一遍（`crates/kvs3-engine/src/lib.rs:231`）。
- 整个增量在一次 presence 写锁内应用（`crates/kvs3-engine/src/lib.rs:2542`），每秒还有两次全表 `retain`（`crates/kvs3-engine/src/presence.rs:320-341`）；换快照时在写锁内对全部 `own_writes` 逐个查过滤器（`crates/kvs3-engine/src/presence.rs:221-223`）。

**设计**

1. **就绪位图**。一个 `AtomicU32`，每一位只由一处代码在持有对应数据锁时更新。`block` 的原因位来自注册、权重自检、换代三方，若各自无锁地“改原因位、再改 `MISS_ONLY`”，“清掉最后一位”与“置上另一位”交错后会留下 `block≠0` 却可读的状态，指纹不符的实例将继续读写冷层：

| 位 | 含义 | 写入方 |
|---|---|---|
| `READY` | 初始化完成 | 初始化任务 |
| `MISS_ONLY`、`FENCED` | 原因位图 `block` 非 0（AV-01、CS-01）；权重换代未确认（CS-05 之前取自 `ControlState.fenced`） | `set_block_bit`：在一把小锁内先改 `block`、再按其值更新本位 |
| `WRITE_BLOCKED` | `write_block` 非 0（AV-01：`temp_bucket` 与权威配置不一致，只挡写） | 同上 |
| `READ_OFF_SRV`、`WRITE_OFF_SRV` | 服务端开关 | 心跳 |
| `READ_OFF_HOST`、`WRITE_OFF_HOST` | 本机停用文件 | `switch_loop` |
| `READ_BREAKER`、`WRITE_BREAKER` | 熔断未关闭 | 持熔断器锁者 |
| `EP_DOWN` | 端点全部摘除 | `EndpointSet` 事件 |
| `DRAINING`、`CLOSED`、`FAILED` | 生命周期 | 排空、关闭、AV-06 |

```rust
const READ_BLOCK: u32 = MISS_ONLY | FENCED | READ_OFF_SRV | READ_OFF_HOST | READ_BREAKER | EP_DOWN | CLOSED | FAILED;
const WRITE_BLOCK: u32 = READ_BLOCK & !READ_BREAKER | WRITE_BLOCKED | WRITE_OFF_SRV | WRITE_OFF_HOST | WRITE_BREAKER;
#[inline] pub fn read_ready(&self) -> bool { self.hot.load(Acquire) & (READ_BLOCK | READY) == READY }
#[inline] pub fn write_ready(&self) -> bool {
    self.hot.load(Acquire) & (WRITE_BLOCK | READY) == READY && mono_now_ms() >= self.write_ok_at_ms.load(Relaxed)
}
```

   写预算会随时间自行恢复，不适合用位表示：budget 锁的持有者在每次扣款、退款、改速率后写入 `write_ok_at_ms`（余额回到可写的时刻；写关闭时为 `u64::MAX`），读者只比较时间。
   熔断器“打开到期”也是时间驱动的，但半开状态同样不可读，只有探测成功才清位，所以仍由事件驱动。`cfg(test)` 下 `read_ready` 与原来的慢路径逐次比对。

2. **发布队列**

```rust
// crates/kvs3-sync/src/publish.rs（新增）。放在 kvs3-sync：引擎 crate 依赖 tokio 与 pyo3，在 --cfg loom 下无法编译（EN-08）
// 引擎中实例化为 PublishQueue<PresKey, ObjMeta, IdBuild>，外面包一把 Lock
pub struct PublishQueue<K, V, S> { q: VecDeque<(K, V)>, idx: HashMap<K, u64, S>, head: u64, cap: usize, ns: Arc<str> }
impl<K: Hash + Eq + Clone, V, S: BuildHasher> PublishQueue<K, V, S> {
    pub fn push(&mut self, k: K, m: V) -> bool {                              // 同键后到者覆盖
        if let Some(&a) = self.idx.get(&k) { self.q[(a - self.head) as usize].1 = m; return true; }
        if self.q.len() >= self.cap { return false; }                         // cap＝PENDING_PUBLISHES_CAP
        self.idx.insert(k.clone(), self.head + self.q.len() as u64); self.q.push_back((k, m)); true
    }
    pub fn pop_batch(&mut self, max: usize, size: impl Fn(&V) -> usize, bytes: usize) -> Vec<(K, V)>;   // 从头取；head 前移并删索引
    pub fn requeue(&mut self, batch: Vec<(K, V)>) {                           // 失败批次更旧：已有新值的键丢弃旧值，其余放回队首
        for (k, m) in batch.into_iter().rev() {
            if self.idx.contains_key(&k) { continue; }
            self.head -= 1; self.idx.insert(k.clone(), self.head); self.q.push_front((k, m));
        }
    }
}
```

   `head` 从 2⁶³ 起，避免 `requeue` 下溢。换命名空间时整队丢弃并计入 `dropped_publish_stale_ns`。全部操作 O(1)，4,096 条约 0.4 ms（推导）。

3. **control 锁瘦身**。迁出的状态各有归属：供上报与心跳读取的 `seq` 改为 `applied_seq: AtomicU64`，真值随视图保存在 `Presence` 内（CP-06 的 `applied`），在同一把写锁内更新；上报缓冲入 `reports` 锁，循环先 `mem::take` 再在锁外格式化；发布与释放队列入 `publish` 锁；frontier 已由 DP-02 迁出；S3 句柄与 MAC 密钥入 `RwLk<DataHandles>`，GET 只取读锁。control 只剩换代状态与开关，热路径不再碰它。

4. **Presence 短锁化**。
   - 增、删、自写、待写合并进一张表：`HashMap<Key36, Ent, IdBuild>`，`Ent { seq: u64, at_s: u32, flags: u8 }`，`flags` 标明 ADD、REMOVE、OWN、PENDING，以及在冷却、缺失、tentative 三张小表中是否有记录。一次查找得到全部答案，小表只在标志置位时再查。非 36 字节键留在原类型的旁表。
   - 过滤器放在 `Arc` 中，构建与析构都在锁外，写锁内只交换指针。
   - 增量与清理每持锁一次至多处理 256 条，约 25 µs（推导），两次之间放锁。每次重新取得写锁后，先核对 `applied` 仍是本增量的起点（命名空间、时间线、`since` 三者），不等即丢弃剩余条目：CP-06 起快照安装在另一个任务中，换代也会重置视图；若放锁期间视图已前进，旧增量的后半段会把已删除的键重新加回。清理不再全表扫描：按 seq 与到期时间各维护一个 `VecDeque<(u64, Key36)>`，从队首弹出，核对表内值未变才删除。
   - 单个增量的条目可以分多次可见：增删只影响“可能存在”的提示，读侧以 404 与校验兜底；`applied_seq` 在全部应用后才推进，中途失败会从旧 seq 重拉，重放幂等。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/lib.rs` | `hot` 位图与各写入点、`is_read_ready`、`write_gate_ready`、`ControlState`、`report_loop`、`delta_loop`、`timer_loop` | 如上 |
| `crates/kvs3-sync/src/publish.rs`；`crates/kvs3-engine/src/lib.rs` | `PublishQueue` | 新增，取代 `merge_publish_into*`、`dedupe_publish_queue`、`select_publish_batch*` |
| `crates/kvs3-engine/src/presence.rs` | `Ent` 合并表、分批应用、到期队列 | 重写内部结构，公开方法名不变；与 CP-06 都改本文件，后合入者只换内部表，保留 `apply_delta`、`install`、`rebase` 的语义 |
| `crates/kvs3-engine/src/budget.rs` | `write_ok_at_ms` 的更新点 | 新增 |

**配置、指标、日志**
- 配置：`features.hot_ready`＝false，R5.2 翻转为 true。关闭时 `read_ready`、`write_ready` 走原慢路径，位图照常维护。发布队列、Presence 与锁拆分不受开关控制。
- 指标：引擎计数器 `control_lock_hot`（热路径取到 control 的次数，应恒为 0）、`presence_hold_us_max`、`publish_queue_len`。
- 日志：`event=ready_mismatch`（仅测试构建）。

**兼容、开关与回滚**：无协议与格式变化。`hot_ready=false` 可单独回退判定逻辑；其余改动随发布回退。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP15-U1 | unit | 随机翻转各状态 10⁵ 次 | 位图结果与慢路径逐次相同 |
| DP15-U2 | unit | `PublishQueue` 对朴素模型：入队、取批、失败放回、换 ns | 内容与次序一致；4,096 个互不相同的键入队并取批 ≤1 ms（HEAD 去重约 8.4×10⁶ 次比较，红） |
| DP15-L1 | loom | 入队者、发布者、失败放回三方交错 | 不丢键；同键保留最新值 |
| DP15-L2 | loom | `kvs3-sync` 中的同形小模型：两个写入方并发清除、设置不同的原因位，第三方读就绪位；另植入“不加小锁”的变体 | `block≠0` 时 `read_ready` 必为假；变体必须报错 |
| DP15-U3 | unit | 合并表与 HEAD `Presence` 对照，随机 10⁶ 步 | 九个查询方法结果逐项相同 |
| DP15-U4 | unit | 4,096 条增量应用到一半时安装更新的快照、或切换命名空间 | 剩余条目被丢弃；已删除的键不会重新出现 |
| DP15-E1 | engine | 2,048 键 lookup 期间统计取锁 | control 0 次（HEAD ≥2,048，红） |
| DP15-P1 | perf | 后台持续应用 4,096 条增量、上报 16,384 键、发布满队列，前台每 5 ms 探测 2,048 键 | 每键引擎侧 p99 ≤1 µs；单次探测 p99.9 ≤1 ms |
| DP15-P2 | perf | GP-09 用例 `presence_2048`、`delta_apply_4096`、`completion_poll` | 建立新基线并入库 |

**验收标准**：DP15-E1、P1、U2；GP-09 新基线生效。

**任务拆分**：① 位图与写入点（1 日）；② `write_ok_at_ms` 与对照用例（0.5 日）；③ `PublishQueue` 与 loom（0.75 日）；④ `seq`、上报、句柄迁出（0.5 日）；⑤ Presence 合并表（0.75 日）；⑥ 分批应用与到期队列（0.5 日）；⑦ 性能用例与基线（0.5 日）。合计 4.5 日。

**风险**：位图与真实状态脱节会让引擎该停不停或该服务不服务。对策：每位单一写入方、测试构建逐次比对、`stats` 同时导出位图原值与慢路径结果供现场核对。

## 5. P5 工作项

### CS-06 seg2 自描述段格式与流式区间读

**目标与关联问题**：RC-13、RC-23、RC-94。小行（1.75 MiB）的读请求数降到 1/16；任一区间响应只凭自身的响应头即可判定“这些字节就是我要的行”，不依赖目录给出的校验值。

**现状**
- v1 段把位置、xxh3、MAC 都放在目录里，经 `segmap` 返回（`crates/kvs3-common/src/proto.rs:74`）。校验值与位置同源：目录给错位置时连校验值一起给错，MAC 为空则跳过校验（`crates/kvs3-engine/src/get.rs:1042`）。
- 区间读按“行间隙 ≤4 行”合并（`crates/kvs3-engine/src/get.rs:1282`），间隙字节照样下载，经 8 KiB 栈缓冲丢弃（`crates/kvs3-common/src/s3/http1.rs:1052-1059`）。
- 服务端忽略 Range 返回 200 时，仍把整个段读完（`crates/kvs3-common/src/s3/http1.rs:1138-1154`），256 MiB 的段只为取一行。
- 每行全部收完才哈希（`crates/kvs3-common/src/s3/http1.rs:1183`）；段内任一行失败，后续行为由整段成败决定。

**设计**

1. **格式**以 §3.2（3）为准，本项归属其编解码与黄金样本。补充三点：`key` 是 vLLM OffloadKey 的 36 个原始字节（32 字节散列＋大端组号），任何模块不得重排（第 6 节变更 8）；首行无父键时 `parent` 全 0；标志 bit0＝1 时另有用户元数据 `kv-mac2-kid`（8 位十六进制，第 6 节变更 7）。

```rust
// crates/kvs3-common/src/segidx.rs（新增）
pub const MAX_ROWS: usize = 16;
pub struct SegIndex<'a> { b: &'a [u8], n: usize, stride: usize }                  // 零拷贝视图
impl<'a> SegIndex<'a> {
    pub fn parse(b: &'a [u8]) -> Result<Self, SegIdxError> {
        if b.len() < 52 || b[0] != 0x53 || b[1] != 1 { return Err(SegIdxError::Format); }
        let (n, fl) = (b[2] as usize, b[3]);
        if n == 0 || n > MAX_ROWS || fl & !1 != 0 { return Err(SegIdxError::Format); }   // 未知标志位一律拒绝
        let stride = 44 + 32 * (fl & 1) as usize;
        if b.len() != 52 + n * stride { return Err(SegIdxError::Length); }
        let (body, crc) = b.split_at(b.len() - 4);
        if crc32fast::hash(body) != u32::from_le_bytes(crc.try_into().unwrap()) { return Err(SegIdxError::Crc); }
        Ok(Self { b, n, stride })
    }
    pub fn key(&self, i: usize) -> &'a [u8; 36];
    pub fn parent(&self, i: usize) -> &'a [u8; 36];       // i==0 取头部父键，否则为前一行的键
    pub fn pos(&self, i: usize) -> u32;                   // pos0 + i × tokens_per_row
    pub fn xxh3(&self, i: usize) -> u64;
    pub fn mac(&self, i: usize) -> Option<&'a [u8; 32]>;
}
pub fn encode(pos0: u32, tpc: u32, parent: Option<&[u8; 36]>, rows: &[SegRowMeta], out: &mut Vec<u8>) -> Result<(), SegIdxError>;
```

   **黄金样本**（已用独立实现计算，crc32 为 IEEE、小端）：n＝2，标志 0，首行 pos 64，64 token/行，父键全 0；键一为 `00 01 … 1f 00000000`、xxh3 `0x1122334455667788`；键二为 `20 21 … 3f 00000000`、xxh3 `0x99aabbccddeeff00`。编码为 140 B，末 4 字节 `2c cf f4 26`，base64 为：

```text
UwECAEAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8A
AAAAiHdmVUQzIhEgISIjJCUmJygpKissLS4vMDEyMzQ1Njc4OTo7PD0+PwAAAAAA/+7dzLuqmSzP9CY=
```

   **协议与目录中的放置字段**由本项定义（SE-02 的严格解析在此之前要求它们为空）。不增加新字段，发布、增量与 `segmap` 应答都沿用 `ObjMeta`、`SegMapEntry` 已有的三个（`crates/kvs3-common/src/proto.rs:49-56`、`crates/kvs3-common/src/proto.rs:74-81`）：`seg` 为完整的 `seg2/` 对象键；`seg_off` 为行号 × `row_bytes`；`mac` 恒为空，MAC 只在段索引里。kvcat 要求：`seg` 能解析且与重编码逐字节相等，其中的 ns 等于请求的 ns；`seg_off` 是 `row_bytes` 的整数倍，行号 <16。任一条不符，该行记 `skipped` 并计 `publish_rejected_total{reason="bad_seg"}`。段名到 `seg_ref` 的映射及其 WAL、checkpoint 编码由 CS-09 的段表提供。

2. **区间规划**。作业带有每行的位置（CS-07）：普通对象，或（段名，段内行号，是否 temp）。提交时求 `span_len[i]`：从第 i 行起，在同一段内行号逐一递增的最长长度，且总字节 ≤32 MiB。不跨间隙合并。
   派发单位从行变成区间，状态字增加 `issue_n(m)`：`next`、`inflight` 同时加 m，仅当 `next＋m ≤ stop`。`next` 只在 `core` 锁内推进，所以 `span_len[next]` 与派发一致；行仍逐行 `settle`，I1–I3 不变；`RowLease` 扩展为持有整个区间，Drop 时结算其中尚未结算的行。一个区间请求占一个舰队许可。

3. **响应校验次序**。前六步全部通过之前，不向任何槽位写入：

| 步 | 检查 | 失败 |
|---:|---|---|
| 1 | 状态 206；`Content-Range` 等于请求区间；总长 ＝ `kv-rows × kv-row` | 200 见第 5 点；其余 `Protocol` |
| 2 | `kv-seg=2`、`kv-ns`、`kv-row==row_bytes` | 该段标记不可用，行记 3 |
| 3 | `kv-idx` 解码、crc、版本、行数 | 同上 |
| 4 | 区间内每行：索引第 r＋i 行的键 ＝ 请求的键 | 放置信息过期：作废缓存，本作业允许重新解析一次，仍不符记 3 |
| 5 | 父键、位置与作业一致 | 码 5，冷却（与普通行的 parent 口径相同） |
| 6 | MAC 策略（SE-06） | 码 5，冷却 |
| 7 | 正文逐行流式哈希，收满一行立即比对索引中的 xxh3 | 该行 2，继续收下一行 |

   第 4 步是关键：目录或缓存给出的位置只是提示，是否正确由对象自己证明。

4. **流式接收**。`RowSink` 扩展为多行：

```rust
pub struct SpanSink<'a> { rows: &'a mut [RowDst<'a>], cur: usize, filled: usize }   // filled 为当前行已收字节
impl SpanSink<'_> {
    fn window(&mut self) -> &mut [u8];                     // 当前行剩余部分，至多 256 KiB
    fn advance(&mut self, n: usize) -> Option<RowDone>;    // 收满一行：比对摘要，返回该行结果，由执行器立即结算
    fn abs(&self) -> u64;                                  // 续传起点：首行偏移 ＋ cur×row ＋ filled
}
```

   断开后从 `abs()` 续传（`If-Match` 同 DP-05），已结算的行不受影响；重试用尽时，只有尚未结算的行记 3。

5. **Range 被忽略**。收到 200 时，除随响应头到达的 ≤8 KiB 外不再读取，以 `SO_LINGER=0` 关闭连接，并置进程级标志 `range_unsupported`：此后段行一律按未命中处理，不再发区间请求，`event=range_unsupported` 告警。

6. **404**：该段的缓存项全部作废，区间内的行记 1，上报原因 `seg404`，复核由 CS-09 按整段进行，不得用普通对象键复核。

7. **首日验证**：向 RustFS 1.1.0 与 1.0.7 各写一个带 16 行 MAC 索引（用户元数据约 1.9 KB）的对象，检查 PUT、HEAD、GET、Range GET 均成功且元数据逐字节返回【待实测】。不通过则带 MAC 时每段上限为 8 行，写入 `MAX_ROWS_WITH_MAC`。

   同日测量纠删码读放大：模板为 8＋2、分片 2 MiB（`deploy/rustfs/rustfs.env:3-6`），一个条带 16 MiB 数据。整段读取没有放大；若服务端按整条带读取，单独读一行 1.75 MiB 最坏放大约 9 倍（16÷1.75，推导），实际读取粒度【待实测】。若确为整条带，小行部署应把分片大小对齐到“行大小÷8”，使一行恰为一个条带（取值是否受支持【待核实】，由 EN-13 标定）。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/segidx.rs` | 编解码 | 新增 |
| `crates/kvs3-common/src/s3/row_get.rs` | `SpanSink`、`S3Store::get_span` | 新增 |
| `crates/kvs3-sync/src/job_state.rs` | `issue_n` | 新增，并入 loom 模型 |
| `crates/kvs3-engine/src/read_exec.rs` | `span_len`、区间派发与逐行结算 | 新增 |
| `crates/kvs3-common/src/key.rs` | `segment2_object_key`、`parse_segment2_object_key` | 新增 |
| `crates/kvs3-engine/src/get.rs` | v1 段读路径 | 不复用；随 `read_exec=v1` 在 R5.3 删除 |

**配置、指标、日志**
- 配置：`features.seg2_read`＝false。
- 指标：沿用 `get_seg_requests`、`get_seg_chunks`、`get_seg_range_ignored`；`verify_fail_total{reason}` 增加 `seg_idx`、`seg_key`、`seg_crc`。
- 日志：`event=seg_rejected`，字段 `seg`、`step`（上表步号）。

**兼容、开关与回滚**：读开关先于写开关一个阶段打开。关闭 `seg2_read` 的实例须先停写并等段行退役，否则注册得到 409（§3.9）。HEAD 看不到 `seg2/` 前缀。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CS06-U1 | unit | 编码黄金样本；n＝1…16、有无 MAC 往返 | 与上列 base64 相同；长度为 52＋44n 或 52＋76n |
| CS06-F1 | fuzz | 任意字节喂 `parse`；任意响应头喂校验链 | 不 panic；不越界；校验失败时槽位哨兵不变 |
| CS06-E1 | engine | 五种篡改：段名指向别的段、行号错位、索引内两键互换（重算 crc）、xxh3 改一位、MAC 位清零 | 无一行返回 OK（MAC 相关两项在 `mac_v2=require` 下） |
| CS06-E2 | engine | 16 行区间在第 9 行中途 `reset` | 前 8 行已结算；续传从第 9 行断点开始 |
| CS06-E3 | engine | 对端忽略 Range，段 28 MiB | 收到的正文 ≤1 MiB；此后不再有区间请求 |
| CS06-E4 | engine | 请求段内第 1–3、6–8 行 | 两个请求；对端发出的字节恰为 6 行 |
| CS06-L1 | loom | `issue_n(2)` × 2 lane × 停发 | 同 DP03-L1 |
| CS06-R1 | real | 第 7 点的元数据验证；双后端跑 E2、E3 | 逐字节一致 |
| CS06-P1 | perf | 4,096 行 × 1.75 MiB，段与普通对象对照 | GET 请求数 1/16；吞吐不低于普通对象 |

**验收标准**：工作项验收原文；CS06-E1…E3；元数据上限有实测结论。

**任务拆分**：① 首日元数据验证（0.5 日）；② `segidx`、黄金样本、fuzz（1 日）；③ 区间规划与 `issue_n`（1 日）；④ `get_span` 与续传（1 日）；⑤ 校验链与篡改用例（1 日）；⑥ Range 忽略、404、告警（0.5 日）；⑦ 双后端与性能（1 日）。合计 6 日。

**风险**：前缀只命中段首几行的负载，会因条带读放大使存储读盘量上升。CS06-P1 在真实 RustFS 上另记录盘侧读取字节：按生产命中分布加权的放大 >1.5 倍且无法对齐条带时，`seg2_write` 保持关闭。

### CS-07 读能力协商、放置缓存与桶直达

**目标与关联问题**：RC-14、RC-22、RC-68。放置已知时读取对 kvcat 零往返，未知时每作业至多一次；不懂段的实例不会把段行误报为缺失；temp 对象直接访问正确的桶。

**现状**
- 启用段读后，每个读作业都先调用一次 `segmap`（`crates/kvs3-engine/src/get.rs:1160`），失败则全部行记 3（`crates/kvs3-engine/src/get.rs:1172-1177`）。增量里本来带有 `seg`、`seg_off`、`durability`（`crates/kvs3-common/src/proto.rs:33`），引擎应用时只保留键（`crates/kvs3-engine/src/lib.rs:2505`）。
- 没有开启段读的实例按普通键 GET 段行，得到 404，再按“缺失”上报，健康行因此被墓碑化。
- temp 对象总是先访问主桶，404 之后才访问 temp 桶（`crates/kvs3-engine/src/get.rs:577-635`），每行多一次往返。

**设计**

1. **放置缓存**

```rust
// crates/kvs3-engine/src/placement.rs（新增）
#[derive(Clone, Copy)] struct Place { seg: u32, row: u8, flags: u8 }        // flags：TEMP、IN_SEG；seg 为段表下标
pub(crate) struct Placement {
    cur: HashMap<u64, Place, IdBuild>, prev: HashMap<u64, Place, IdBuild>,   // 键指纹 ＝ 散列前 8 字节 ^ 组号×奇常数
    segs: Slab<Arc<str>>, by_name: HashMap<Arc<str>, u32>,                   // 随代回收
}
pub(crate) enum Loc { Object { temp: bool }, Seg { name: Arc<str>, row: u8, temp: bool }, Unknown }
```

   用 8 字节指纹而不是 36 字节键：指纹碰撞只会给出错误位置，由 CS-06 第 4 步发现并重新解析，不影响正确性。每代 458,752 条，约 8.9 MB，两代 17.8 MB；段名按平均 16 行一段约 57,000 个、7 MB（推导）。换代方式同 DP-02。
   来源：增量的 `adds`（含普通 temp 行）、`segmap` 应答、本实例自己写入的段。

2. **解析步骤**，在作业进入就绪集之前执行：

| 情形 | 处理 | 对 kvcat 的往返 |
|---|---|---:|
| 该 ns 没有段行（心跳 `seg2_rows=0`） | 全部按普通对象 | 0 |
| 全部行位置已知 | 直接入队 | 0 |
| 有未知行 | 一次批量 `segmap`，≤100 ms；应答中没有的行按普通对象 | 1 |
| `segmap` 失败或超时 | 已知行照常读；未知行按普通对象试读，404 记 3 且**不上报缺失** | 1（失败） |

   解析在独立任务中进行，不占 lane 与许可；作业此时已计入 `active`，排空可直接将其取消。首字节预算从首个 GET 起算，不受影响。kvcat 停机时，已知放置的行全部可读（KPI-49）。

3. **能力协商**
   - 引擎仅在 `seg2_read` 生效时声明能力 `seg2_read`。kvcat 对“ns 内已有段行”而未声明者的注册返回 409 `fields=["seg2_read"]`；心跳响应增加 `seg2_rows:u64` 与 `seg2_ok:bool`（第 6 节变更 9）。
   - `seg2_ok` ＝ kvcat 已有段表（CS-09；此时才声明能力 `seg2_placement`），且该 ns 全部存活实例都声明了 `seg2_read`。写入方只有收到 `seg2_ok=true` 才打包（CS-08）；收到 false 立即停止打包，已写出的段不受影响。
   - 缺少能力的引擎进入 miss-only，不会产生缺失上报。旧版本引擎由同一条 409 规则挡住。
   - 只靠注册检查有一个空档：`seg2_ok` 最多滞后一次心跳，期间旧实例可能在“尚无段行”时注册成功，随后写入方仍按旧值写出第一个段。所以 kvcat 在同一把 ns 锁内再加一条对称规则：存在未声明能力的存活实例时，拒收段行的发布（409，`fields=["seg2_read"]`）。写入方收到后停止打包，把这批行改写为普通对象；已写出的段成为孤儿，由 CS-09 处理，其收编受同一条件约束。两条规则合起来，“目录里有段行”与“有实例读不懂段行”不会同时成立。

4. **桶直达**。`Loc::Object{temp}` 为真时先访问 temp 桶。只来自快照过滤器的键没有持久性信息：记录最近 256 次命中分别来自哪个桶，先访问占多数者，404 再访问另一个。两个桶都 404 才算缺失。未配置 `temp_bucket` 时本步骤不存在。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/placement.rs` | 上列类型 | 新增 |
| `crates/kvs3-engine/src/lib.rs` | `apply_delta_to_presence`、`enqueue_get`、注册能力、`heartbeat_loop` | 送入放置缓存；解析步骤 |
| `crates/kvs3-engine/src/presence.rs` | 删除键时同步作废放置 | 新增调用 |
| `crates/kvs3-kvcat/src/state.rs` | `register`、`publish`、`heartbeat`、`segmap`（`crates/kvs3-kvcat/src/state.rs:1807`）、每 ns 段行计数 | 两条 409 规则、两个字段；放置字段的校验（CS-06 设计 1）；`segmap` 只取本 ns 的锁 |
| `crates/kvs3-kvcat/src/reconcile.rs` | `reconcile_seg_shard`（CS-09 新增） | 收编前检查同一条 409 规则 |

**配置、指标、日志**：无新配置。指标：引擎计数器 `placement_hit`、`placement_miss`、`segmap_calls`、`segmap_fail`、`bucket_second_try`。日志 `event=segmap_failed`、`event=seg2_capability`（字段 `ok`、`missing` 为未声明实例数）。

**兼容、开关与回滚**：新字段均可缺省；HEAD kvcat 不下发 `seg2_ok`，视为 false，因此永不打包。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CS07-U1 | unit | 随机增删、换代、指纹碰撞 | 与精确表对照：要么正确，要么 `Unknown` 或被自校验拦下 |
| CS07-E1 | engine | 位置全部已知，2,048 行 | `segmap` 0 次；kvcat 停机时结果相同 |
| CS07-E2 | engine | 一半未知，`segmap` 超时 | 已知行 OK；未知行 3；缺失上报 0 条（HEAD 全部失败，红） |
| CS07-C1 | contract | ns 内有段行，未声明能力的引擎注册 | 409；该引擎 miss-only；目录墓碑数不变（HEAD 误墓碑，红） |
| CS07-C2 | contract | 5 个实例中 1 个不具备能力后上线、下线 | `seg2_ok` ≤2 s 内翻转；翻转后无新段 |
| CS07-C4 | contract | 发布段行：`seg` 指向别的 ns、段名序号带前导零、`seg_off` 不是整倍数、行号 16、`mac` 非空各一；另有一组合法 | 前五种逐行 `skipped`；合法者出现在增量与 `segmap`，字段原样 |
| CS07-C3 | contract | ns 内尚无段行：未声明能力的实例先注册，写入方仍持有旧的 `seg2_ok=true` 并发布段行 | 发布得到 409；这批行随后以普通对象写出；两个实例都能读到；目录墓碑数不变 |
| CS07-E3 | engine | temp 行，位置已知 / 只在过滤器中 | 主桶请求 0 / 预热后二次尝试 <5% |

**验收标准**：工作项验收原文；CS07-C1；CS07-E1 在 kvcat 停机时通过。

**任务拆分**：① `Placement`（1 日）；② 解析步骤与失败口径（0.75 日）；③ 协商与 kvcat 侧（0.75 日）；④ 桶直达（0.5 日）；⑤ 用例（0.5 日）。合计 3.5 日。

**风险**：重启后缓存为空，首批作业各多一次 `segmap`。100 ms 上限与“未知行按普通对象试读”使其不影响正确性；`placement_miss` 持续偏高时再考虑把放置并入快照（ADR-10 已否决，需要新证据）。

### CS-08 引擎内打包、多切片段写与 Flushing drain

**目标与关联问题**：RC-15、RC-16、RC-74。小行写入的 PUT 请求数降到 1/8 以下，且不多拷贝一份正文；每个 vLLM 作业独立完成；排空前缓冲的行要么落盘要么明确报告。

**现状**
- 合并在 Python 侧按类别做（`python/kvs3/vllm_tier.py:533`、`python/kvs3/vllm_tier.py:541`），用合成作业号再拆回；一个合成作业的时延被记到每个原始作业头上，抬高 vLLM 的背压样本。
- 引擎把整组行拷进一个 `Vec`（`crates/kvs3-engine/src/put.rs:350`、`crates/kvs3-engine/src/put.rs:384`），256 MiB 的段即 256 MiB 临时内存。失败后先删对象，再逐行串行重传（`crates/kvs3-engine/src/put.rs:516-517`、`crates/kvs3-engine/src/put.rs:206`）。
- `drain_jobs` 先把缓冲送进引擎，随即以 `cancel_queued=True` 排空（`python/kvs3/vllm_tier.py:683-687`），刚送入的行多半被取消。

**设计**

1. **打包器**。启用 `seg2_write` 后，处理单位由作业变为 run：

```rust
// crates/kvs3-engine/src/pack.rs（新增）
pub(crate) struct PackRow { job: Arc<StoreJob>, idx: u32, slot: i32, key: [u8; 36], parent: Option<[u8; 36]>, pos: u32 }
struct OpenRun { class: Class, temp: bool, group: u32, tail: [u8; 36], tail_pos: u32, rows: Vec<PackRow>, opened: Instant }
pub(crate) struct Packer { open: Vec<OpenRun>, sealed: VecDeque<OpenRun>, flushing: bool }
impl Packer {
    pub fn add(&mut self, r: PackRow, limit: usize) {
        // 接在链尾：父键＝run 的末键，且类别、桶、组号相同，位置恰为 tail_pos ＋ tokens_per_chunk
        if let Some(i) = self.open.iter().position(|o| o.accepts(&r)) {
            self.open[i].push(r);
            if self.open[i].rows.len() >= limit { let o = self.open.swap_remove(i); self.sealed.push_back(o); }
        } else { self.open.push(OpenRun::start(r)); }      // 打开的 run 超过 64 个时封掉最旧的
    }
    pub fn seal_due(&mut self, now: Instant);              // 打开满 10 ms，或 flushing：封口
}
```

   - `limit = min(16, ⌊32 MiB ÷ row_bytes⌋)`；行大于 8 MiB 时不打包，仍写 `kv/`：大行打包省不了多少请求，区间读却有条带放大。带 MAC 时受 CS-06 首日结论约束。
   - 封口后的 run 进入 DP-14 的流水线：预算（按行）→ 一次 claim → 只保留连续 `granted` 的子段，被 `exists`、`busy` 打断处切开 → 长度 ≥2 写段，等于 1 写普通对象。16 个单键作业因此只发 1 次 claim。
   - 只有 `seg2_ok`（CS-07）为真时才打包。

2. **多切片段写，零拷贝**。先逐行计算 xxh3（与可选 MAC）得到索引，再发请求头，正文由各行槽位切片依次写出，每次至多 1 MiB 的 `write_vectored`：

```rust
pub async fn put_segment(&self, req: &SegPut<'_>, rows: &[&[u8]], lease: &EndpointLease) -> Result<PutOk, PutFail>;
```

   16 行 1.75 MiB 的预哈希约 0.7 ms（按 40 GB/s 推导），每行之间让出一次。槽位在所属作业完成之前由 vLLM 固定，所以切片全程有效；内存占用只有索引与请求头。

3. **命名与失败**。段名按 §3.1，`n` 为本次启动内的递增计数。**同一段名绝不重发**：结果未知（超时、断连）时换新名重写一次，仍失败则拆成普通对象逐行写。旧名可能成为孤儿，由 CS-09 的清扫处理；引擎没有也不需要 `seg2/*` 的删除权限。

4. **按作业独立完成**。`StoreJob` 持有逐行码与剩余计数，某行有定论即扣减，归零时发布完成项（复用 `JobState`，以 `inflight=n`、`next=stop=n` 初始化，因此同样恰好一次）。合并后的作业在 `Completion` 中置 `merged=true`（只增字段，第 6 节变更 19）；Python 据此向 vLLM 上报 `transfer_bytes=0`：vLLM 忽略 0 字节样本（`vllm-0.35.0:vllm/v1/kv_offload/tiering/backpressure.py:156-157`），所以整段时延不会被计 16 次。真实字节仍进入本层指标。

5. **排空**：`drain(cancel_queued, flush_ms)`，新参数默认 0。

```text
 Running ──drain(true, 2000)──► Flushing ──打包器与写队列为空，或到时──► Draining ──在途归零──► 返回
                                   │ 封掉全部 run；仍接受已提交作业的行，不接受新作业
                                   └ 到时仍未写出的行：码 4，计入 cancelled
```

   `drain_jobs` 传 `flush_ms=2000`；处于 fenced 或引擎判定写不可用时传 0，此时缓冲行直接记 4。关停沿用同一路径。

6. **删除 Python 合并**：`_segment_coalesce_enabled`、`_pending_stores`、`_flush_bucket`、`_flush_due_stores`、`_StorePart` 等约 120 行全部移除，`submit_store` 只剩一条路径。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/pack.rs` | `Packer`、`StoreJob` | 新增 |
| `crates/kvs3-engine/src/put.rs` | run 流水线；v1 `upload_segment_group`、`segment_writes_enabled` | 新增；v1 写路径删除，`segment_v1_unsafe` 随之退役 |
| `crates/kvs3-common/src/s3/http1.rs` | `put_segment`、向量写 | 新增 |
| `crates/kvs3-engine/src/lib.rs` | `drain` 签名、`Completion.merged` | 增加可选参数与字段 |
| `python/kvs3/vllm_tier.py` | 上列函数、`drain_jobs`、`_record_store_result` | 删除合并；读 `merged` |

**配置、指标、日志**
- 配置：`features.seg2_write`＝false；要求 `seg2_read=true`。`io.segment_*` 三个旧键对 seg2 无效。
- 指标：沿用 `put_seg_objects`、`put_seg_chunks`、`put_seg_fallbacks`；引擎计数器 `pack_seal_{full,chain,timer,flush}`。
- 日志：`event=drain_flush`，字段 `rows_flushed`、`rows_dropped`、`ms`。

**兼容、开关与回滚**：先关 `seg2_write`，段行随保留期自然退役后才能关 `seg2_read`。格式由 CS-06 约束，读侧不依赖写入者版本。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| CS08-U1 | unit | 随机链、类别、组号交错入包 | 每个 run 都是同链同组连续行；不丢行、不重复 |
| CS08-E1 | engine | 1,024 个单键作业，1.75 MiB，同一条链 | PUT 请求 ≤1/8；峰值额外内存 ≤1 MiB（HEAD 每段多一份正文，红） |
| CS08-E2 | engine | 段 PUT 第一次超时但实际已生效 | 新名重写成功；目录只引用新段；旧段留待清扫；引擎不发删除 |
| CS08-E3 | engine | 16 个单键作业合并，claim 对第 7 行返回 `busy` | 该作业以 `skipped` 结束；其余按连续性切成两段写出，15 个作业各自成功 |
| CS08-E4 | engine | 缓冲 10 行后立即 `drain(true, 2000)` | 全部落盘（HEAD 多数被取消，红） |
| CS08-E5 | engine | 同上，存储限速使 2 s 写不完 | 未写出的行码 4；`drain` ≤2 s＋在途收尾 |
| CS08-C1 | contract | 真实 `EMABackpressureDetector`，持续合并写 | `is_under_pressure()` 恒为 False |
| CS08-X1 | e2e | CS-07、CS-09 合入后执行；写入后重启两侧，另一实例读取 | 命中且输出与重算一致 |

**验收标准**：工作项验收原文；CS08-E1、E2、E4、C1。

**任务拆分**：① `Packer` 与单测（0.75 日）；② run 流水线、按行结算（1 日）；③ `put_segment` 向量写（1 日）；④ 失败与命名（0.75 日）；⑤ 排空状态机与 Python 删减（1 日）；⑥ 用例（1 日）。合计 5.5 日。

**风险**：10 ms 的封口等待让零散小写入变慢，但写入不在请求关键路径上。段是删除的最小单位：段内一行仍热会让整段保留，容量利用率下降的幅度由 EN-33 实测。

### DP-19 RDMA 接入：库发现、分块后台注册与令牌配对

**目标与关联问题**：RC-17、RC-73。装有随 vLLM 镜像分发的 nixl wheel 时能自动找到库；几百 GiB 的槽区注册不阻塞启动；延迟释放令牌不会丢失。

**现状**
- `dlopen("libnixl_capi.so")` 只查系统路径（`crates/kvs3-engine/src/rdma.rs:122`）。vLLM 0.35.0 依赖 `nixl==1.5.2`（`vllm-0.35.0:requirements/kv_connectors.txt:5`），库在 wheel 私有目录 `.nixl_cu13.mesonpy.libs/` 中，找不到即静默回落 HTTP。
- `start` 内同步注册整个区域为一个描述符（`crates/kvs3-engine/src/lib.rs:3748`、`crates/kvs3-engine/src/rdma.rs:348-366`），480 GiB 的固定与建表耗时【待实测】，期间 EngineCore 停住。
- Python 先取 `released_tokens()` 再 `poll()`（`python/kvs3/vllm_tier.py:591-599`）。令牌若在这两步之前就已到期，会先被取走并丢弃，随后 `poll()` 才登记对应事件，该事件永远不会触发，槽位永久泄漏。

**设计**

1. **库发现**。Python 侧在解析配置时确定路径，写入 `features.rdma_capi_path` 传给引擎；次序如下，第一个存在者生效：

| 次序 | 来源 | 说明 |
|---:|---|---|
| 1 | 显式配置的 `rdma_capi_path` | 不存在即报错，不再往下找 |
| 2 | `/proc/self/maps` 中已加载的 `libnixl_capi.so` | 同进程不混用两份 NIXL |
| 3 | `importlib.metadata` 中 `nixl-cu13`、`nixl-cu12` 的文件表 | 优先与 `torch.version.cuda` 主版本相同者 |
| 4 | 系统动态库路径 | HEAD 行为 |

   UCX 插件目录取同一 wheel 的 `plugins/`；仅当 `NIXL_PLUGIN_DIR` 未设置且进程内尚未加载 NIXL 时才设置它，避免影响 vLLM 自己的连接器。以 `RTLD_NOW | RTLD_LOCAL` 打开。每种失败各有原因码，`event=rdma_unavailable` 写明走到第几步，不再静默。

2. **绑定校验**。仓库内置 `third_party/nixl/wrapper.h`，`build.rs` 计算其 SHA-256（`sha2` 加入 `[build-dependencies]`），必须等于与现有 20 个函数签名、`NixlAgentConfigC` 布局（`crates/kvs3-engine/src/rdma.rs:65-76`）一同评审过的常量 `62b4c842b12086b93b51efa59c47fed8f30509d64eeff3b6512b705b6dda16dd`（1.5.2 与 1.6.0 相同，实测）；不等则编译失败。运行时读取 wheel 的发行版本，不在 `{1.5.2, 1.6.0}` 内即拒绝启用；来自系统路径、取不到版本的库同样拒绝，除非运维显式配置了 `rdma_capi_path`（此时只告警）。编译期的哈希只保证绑定与头文件一致，保证不了运行时加载的是哪一版。升级 NIXL 因此必须先更新头文件并重新评审。

3. **后台分块注册**

```rust
// crates/kvs3-engine/src/rdma.rs
#[repr(u8)] enum RdmaPhase { Off, Registering, Ready, Failed }
struct Registrar { api: NixlApi, agent: Agent, chunks: Vec<RegChunk>, phase: AtomicU8 }
struct RegChunk { addr: usize, len: usize, dlist: *mut c_void }                 // 边界对齐到行，每行恰在一块内

fn register_all(r: &Registrar, region: &SlotRegion, stop: &AtomicBool) -> Result<String, RdmaErr> {   // 线程 kvs3-rdma-reg
    check_memlock(region.len())?;                                               // RLIMIT_MEMLOCK 不足：明确报错并保持 HTTP
    for c in region.split_rows((4usize << 30).max(region.len().div_ceil(32))) { // 480 GiB → 32 块 × 15 GiB
        wait_resident(region, &c, stop)?;                                       // 判据同 DP-12：先由 worker 首触放置
        r.add(c)?;                                                              // create_reg_dlist → add_desc → register_mem
        if stop.load(Relaxed) { return Err(RdmaErr::Stopped); }
    }
    r.export_metadata()                                                         // 全部注册完成后导出一次，此后不再变化
}
```

   - **全部块注册完才启用**（第 6 节变更 5）。RustFS 要求客户端在注册完所有缓冲之后再导出元数据，且第一次传输之前就要注册完（`rustfs-1.1.0:docs/architecture/s3-over-rdma-llm-serving.md:48`）；传输进行中更换元数据会被拒绝（`rustfs-1.1.0:crates/nixl/src/remotes.rs:126`）。因此分块只为缩短单次阻塞与便于失败定位，不做边注册边启用。
   - 块数 ≤32：元数据随每个请求头发送，RustFS 的 HTTP/1 缓冲为 64 KiB（`rustfs-1.1.0:crates/config/src/constants/tls.rs:173`）。导出后若 base64 长度 >32 KiB 则拒绝启用。
   - 注册会固定页面。先等驻留，否则未放置的页会落在注册线程所在的节点上。等待规则与 DP-12 相同：连续 60 s 没有新块驻留即不再等，避免 `prefault=false` 且有槽位从未被 worker 触碰时永远停在注册阶段。
   - 注册期间与失败后一律走 HTTP，`start` 不等待。

4. **代理名** `kvs3-{inst16}-{boot8}`。服务端按代理名缓存对端信息（`rustfs-1.1.0:crates/nixl/src/lib.rs:979`），重启后沿用旧名会命中旧注册，所以必须含 `boot8`。

5. **令牌配对**在引擎内解决，Python 的调用次序不变：

```rust
struct Release { token: u64, ready_ms: u64, polled: bool }
fn poll(&self) -> Vec<Completion> {
    let mut out = self.inner.take_completions();           // 锁 completions，用完即放
    let (now, mut rel) = (mono_now_ms(), self.inner.releases.lock());
    for c in out.iter_mut().filter(|c| c.release_token != 0) {
        match rel.get_mut(c.release_token) {
            Some(r) if r.ready_ms > now => r.polled = true,
            _ => { rel.remove(c.release_token); c.release_token = 0; }     // 已到期：先清该作业的隔离位（DP-20），槽位可立即复用
        }
    }
    out
}
fn released_tokens(&self) -> Vec<u64>;                     // 只返回 polled 且已到期者；返回之前先清对应的隔离位
```

   `await_releases` 对未 `poll` 过的令牌同样等待到期；其后的 `poll` 会得到令牌 0。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/rdma.rs` | `NixlApi::load`、`init_nixl`、`NixlRdmaTransport`、`default_agent_name` | 指定路径加载；分块注册；代理名 |
| `crates/kvs3-engine/build.rs`、`crates/kvs3-engine/Cargo.toml`、`third_party/nixl/wrapper.h` | 头文件哈希 | 新增 |
| `crates/kvs3-engine/src/lib.rs` | `start`、`poll`、`released_tokens`、`await_rdma_releases`、`register_rdma_release` | 后台注册；令牌配对 |
| `python/kvs3/rdma_locate.py`（新增） | `locate_capi()` | 上表第 1–3 步 |

**配置、指标、日志**
- 配置：`features.rdma`＝off；`features.rdma_capi_path`＝空。
- 指标：沿用 `rdma_enabled`（0 未启用、1 就绪）；引擎计数器 `rdma_reg_bytes`、`rdma_reg_ms`、`rdma_phase`。
- 日志：`event=rdma_library`（路径、版本、来源步骤）；`event=rdma_registered`（块数、秒数、元数据字节）；`event=rdma_unavailable`（`reason`）。

**兼容、开关与回滚**：`rdma=off` 时不加载任何库。旧键 `rdma.mode` 仍只控制旧路径，受 `rdma_unsafe` 互锁。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP19-U1 | unit | 伪造的 wheel 目录：cu12、cu13 并存、只有其一、都无、已加载；版本不在白名单；系统路径库无版本 | 选中正确路径；失败给出步骤与原因；后两种拒绝启用，显式配置路径时只告警 |
| DP19-U2 | unit | 改动 `wrapper.h` 一个字节 | 编译失败 |
| DP19-U3 | unit | 令牌：先到期后 `poll`；先 `poll` 后到期；`drain` 交错 | 每个登记过的事件恰触发一次（HEAD 第一种情形丢失，红） |
| DP19-E1 | engine | NIXL 桩（EN-21），注册每块耗时 2 s | `start` ≤1 s 返回；完成前全部 HTTP；完成后启用 |
| DP19-E2 | engine | 第 7 块注册失败；`RLIMIT_MEMLOCK` 过小 | 已注册块全部注销；保持 HTTP；原因明确 |
| DP19-R1 | real | vLLM 0.35.0 镜像内启动 | 找到 wheel 内的库并加载 UCX 插件（HEAD 回落 HTTP，红） |

**验收标准**：工作项验收原文；DP19-U3、E1、R1。

**任务拆分**：① 发现（0.75 日）；② 头文件校验与版本白名单（0.5 日）；③ 分块注册线程与注销（1 日）；④ 驻留判据、memlock、代理名（0.5 日）；⑤ 令牌配对（0.5 日）；⑥ 桩与真实镜像用例（0.75 日）。合计 4 日。

**风险**：固定 480 GiB 页面会失败于容器的 memlock 限制，部署清单须设 `memlock: -1`（交付分册）。注销后网卡能否立即阻断迟到写由 DP-21 实测。

### DP-20 RDMA 按应答结算、隔离与自动回落

**目标与关联问题**：RC-17、RC-73。只在确知原生写已结束时才归还槽位；不确定时只隔离相应槽位；异常增多时 1 s 内回到 HTTP（KPI-12 的软件前提）。

**现状**
- `classify_rdma_outcome` 只把 5xx 与传输错误视为未决（`crates/kvs3-common/src/s3/http1.rs:1436-1467`），416 等其他错误应答被当成已结算。
- 未决时隔离 `transfer_timeout_ms＋release_margin_ms`（`crates/kvs3-engine/src/lib.rs:172-176`），即一个 T 加 5 s。而 T 在服务端先用于等传输槽、再用于传输（`rustfs-1.1.0:docs/operations/nixl-s3-over-rdma.md:43`），超时后原生写仍在继续（`rustfs-1.1.0:crates/nixl/src/lib.rs:1017-1030`）。
- 带 RDMA 头的请求在池化连接失效时会整体重发（DP-05 现状），可能让两次原生写同时指向一个槽位。

**设计**

1. **结算规则**是一个纯函数，三条规则对应 ADR-16：

```rust
pub(crate) enum Reply { NotSent, Head { status: u16, rdma_reply: bool }, None }        // None：超时、断连、头不完整
pub(crate) enum Settle { Done, Wait { ms: u64 } }
pub(crate) fn settle(r: &Reply, len: usize, t_ms: u64) -> Settle {
    match *r {
        Reply::NotSent => Settle::Done,                                                  // 请求头未写完，服务端无从开始
        Reply::Head { status: 200 | 206, .. } => Settle::Done,                           // 带应答头：最后一个原生写已完成；不带：服务端拒绝 RDMA，正文走 HTTP
        Reply::Head { status: 403 | 404, .. } => Settle::Done,                           // 打开对象即失败，传输尚未开始
        Reply::Head { .. } => Settle::Wait { ms: 2 * t_ms + 5_000 },                     // 416、5xx：同一请求的其他在途写可能仍在进行
        Reply::None => {                                                                   // 连接以 SO_LINGER=0 关闭之后起算
            let blocks = len.div_ceil(16 << 20) as u64;
            Settle::Wait { ms: (60_000 + blocks * (2 * t_ms + 10_000)).max(120_000) }
        }
    }
}
```

   T＝`rdma_server_timeout_s`（默认 10，须与服务端一致）时，两档为 25 s 与 120 s。放弃（`abort`）、硬截止期、首字节预算触发时若请求已发出，同样按 `None` 处理：丢弃 future 不等于停止远端写。因此 RDMA 行的 `fetch_row` 不能简单丢弃，由 `RdmaTicket` 的 Drop 负责登记隔离。

2. **RDMA 行的执行**

```rust
async fn get_rdma(inner: &EngineInner, p: &Prepared<'_>, slot: SlotPtr, gate: &RdmaGate) -> Result<RowOut, GetFail> {
    let mut ticket = gate.begin(slot);                                    // Drop 时按 ticket.reply 结算：Done 即归还，Wait 即隔离
    let mut conn = inner.s3().checkout(&p.lease).await?;                   // 到此失败仍是 NotSent，可改走 HTTP
    ticket.reply = Reply::None;                                            // 从写出第一个字节起视为可能已送达；永不透明重发
    conn.send(&p.rdma_head).await?;
    let head = conn.read_head(p.wait).await?;                              // 出错或被丢弃：连接以 SO_LINGER=0 关闭，保持 None
    ticket.reply = Reply::Head { status: head.status, rdma_reply: head.rdma_reply };
    // SAFETY: 状态 200 时原生写已全部完成或从未开始（规则 1、2）；其余分支只持有裸指针，不建立切片
    let dst = || unsafe { slot.slice_after_reply() };
    match (head.status, head.rdma_reply) {
        (200, true) if head.rdma_bytes == Some(slot.len()) => { check_meta(&head, p)?; verify_row(dst(), &head)?; Ok(RowOut::ok(slot.len())) }
        (200, true) => Err(GetFail::Protocol("rdma length")),
        (200, false) => { gate.declined(); recv_http_body(&mut conn, &head, dst()).await }    // 服务端未启用 RDMA：正文走 HTTP
        _ => Err(head.into_fail()),                                        // 不触碰槽位
    }
}
```

   每次 RDMA GET 只对应一行，不做 Range，不做续传；失败后的重试一律走 HTTP，且**只在 `Settle::Done` 时才允许重试同一槽位**。应答成功而 xxh3 不符时也走 HTTP 重取一次再下结论：HTTP 同样不符才记 2 并上报；HTTP 相符说明错在 RDMA 路径，闸门立即进入 `Cooldown` 并告警，不得把健康对象报成损坏。

3. **隔离以行为单位**。`SlotGuard` 中该槽的位保持占用直到到期，任何新作业引用它都会得到 LOCAL 并计 `quarantine_violation`（应恒为 0）。作业收尾时的 `release_all`（DP-03）跳过已隔离的槽；这些位在令牌到期、`poll` 或 `released_tokens` 把结果交给 Python **之前**清除（DP-19 第 5 条）。次序反过来，vLLM 刚拿回的槽位会被引擎当成占用而整作业拒绝。作业完成项携带一个令牌，到期时刻取本作业各未决行的最大值。vLLM 会对该作业的**全部失败键**延迟释放（`vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:593-601`），这是上层的粒度，引擎无法缩小（第 6 节变更 4）；所以出现未决行后该作业立即停发，减少受牵连的键。

4. **闸门**

```text
 Off ─ rdma=on ─► Registering ─ 就绪 ─► On ──出现未决行──► Paused ──RDMA 在途归零──► On
                                        ▲                     │
                                        │ 一次探测行成功        │ 连续 3 次未决，或隔离行 >5% 槽区
                                        └──── Cooldown(30 s) ◄─┘
```

   - `Paused`、`Cooldown` 期间新行走 HTTP。状态是一个原子量，在 lane 选择传输方式时读取，切换即时生效。
   - “连续”指两次未决之间没有成功的 RDMA 行。`Cooldown` 时长沿用 `rdma.fallback_cooldown_ms`，默认 30 s，连续触发则翻倍，上限 10 分钟。
   - 首字节预算、停滞判死对 RDMA 行的含义是“等应答”：上限为 `min(作业剩余时间, 2T)`。应答在整行写完之后才到，此前引擎看不到任何进度。
   - 因此作业有 RDMA 行在途时，DP-04 的 `Abort` 一律降为 `Halt`，首字节预算不计时。放弃一条 HTTP 连接几乎没有代价，放弃一次 RDMA 写却要把槽位隔离 120 s；若照用原规则，每个作业收尾时的最后几行都可能被放弃，三次之后闸门就会回落 HTTP。

5. **排空与关闭**：排空时，在途 RDMA 行至多再等 1 s 应答（正常一行约 0.1 s），仍无应答才放弃并开始隔离；`await_releases` 随后等全部隔离到期。两段合计至多 121 s，`reset_cache` 因此可能阻塞这么久，写入部署文档。不等应答就放弃，会让每次正常排空都付出 120 s。关闭次序见 AV-06。

6. **PUT 不走 RDMA**。旧的 multipart 暂存路径（`crates/kvs3-engine/src/put.rs:571`）仍在互锁之后，不接入新闸门。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-engine/src/rdma.rs` | `settle`、`RdmaGate`、`RdmaTicket`、`Release` | 新增 |
| `crates/kvs3-engine/src/read_exec.rs` | `get_object` 的传输选择、`get_rdma` | 新增 |
| `crates/kvs3-engine/src/slots.rs` | `SlotGuard::quarantine(slot, until_ms)`、`release_all` | 新增；跳过已隔离的槽 |
| `crates/kvs3-engine/src/config.rs` | `FeaturesCfg.rdma`、`FeaturesCfg.rdma_server_timeout_s`；组合规则 | `read_exec=v2` 与 `rdma=on` 可同用 |

**配置、指标、日志**
- 配置：`features.rdma`、`features.rdma_server_timeout_s`＝10（1–60）。`kvs3 doctor` 核对服务端 `RUSTFS_NIXL_TRANSFER_TIMEOUT_SECS` 相同；服务端缺省为 60，不改则隔离严重偏短。
- 指标：`quarantined_slots`；沿用 `rdma_uncertain`、`rdma_declines`、`rdma_fallbacks`、`rdma_degraded`。引擎计数器 `quarantine_violation`、`rdma_gate_state`。
- 日志：`event=rdma_uncertain`，字段 `status`、`wait_ms`、`slot`；`event=rdma_gate`，字段 `from`、`to`、`reason`。

**兼容、开关与回滚**：`rdma=off` 即刻停止发起 RDMA GET；已有隔离照常到期。只支持 RustFS 1.1.0。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP20-U1 | unit | `settle` 全部状态码 × 是否带应答头 × 长度 | 与 ADR-16 三条规则一致；T＝10 时为 25 s、120 s（HEAD 对 416 判为已结算，红） |
| DP20-E1 | engine | 桩：应答 500 后 3 s 才写入槽位 | 写入发生在隔离期内；槽位未被复用 |
| DP20-E2 | engine | 桩：断连后 90 s 才写入 | 同上（HEAD 65 s 后即释放，红） |
| DP20-E3 | engine | 桩：硬截止期、排空、端点摘除时仍有 RDMA 行不应答 | 全部登记隔离；`drain` ≤121 s 返回 |
| DP20-E7 | engine | 桩：每行 100 ms 后应答，连续 200 个 8K 作业；其间正常排空 10 次 | 未决 0、隔离 0、闸门保持 `On`；排空 ≤1 s（照用 HTTP 的放弃规则时会出现未决） |
| DP20-E8 | engine | 桩：应答成功但少写最后 4 KiB | 经 HTTP 重取成功；损坏上报 0；闸门进入 `Cooldown` |
| DP20-E4 | engine | 连续 3 次未决；隔离行超过 5% | ≤1 s 内新行全部走 HTTP；冷却后单行探测恢复 |
| DP20-E5 | engine | 服务端不带应答头，返回普通正文 | 按 HTTP 完成；计一次 decline |
| DP20-E6 | engine | 1 小时随机注入，每次槽位复用前后写哨兵 | `quarantine_violation=0`；哨兵被改写 0 次 |
| DP20-R1 | real | GW-02 | KPI-12 |

**验收标准**：工作项验收原文；DP20-U1、E1…E4、E6…E8。真机指标由 GW-02 判定。

**任务拆分**：① `settle` 与单测（0.5 日）；② `RdmaTicket`、`get_rdma`（1 日）；③ `SlotGuard` 隔离与令牌合并（0.75 日）；④ 闸门（0.75 日）；⑤ 桩注入用例（1 日）；⑥ 1 小时随机与文档（0.5 日）。合计 4.5 日。

**风险**：隔离依赖“服务端的原生写在上述时长内必然结束”的假定，没有硬件层面的阻断。DP-21 若证实注销注册可硬性阻断迟到写，则在到期前先注销对应块，把假定换成保证。在此之前 `rdma` 默认关闭。

### SE-06 MAC v2：流式覆盖正文

**目标与关联问题**：RC-98、RC-71。能写存储桶但没有密钥的一方，无法让引擎接受被改动、调包或移位的 KV 行；密钥可以轮换；不启用时没有任何开销。

**现状**
- v1 的输入只有 ns、键、xxh3 文本（`crates/kvs3-common/src/xxh3.rs:28`）。xxh3 不是密码学散列：在同一 1,024 字节块内取同一通道的两处 8 字节，令其低 32 位与密钥对应部分相等，再把两处高 32 位一处加、一处减同一常数，摘要不变（已用脚本验证，4,096 字节正文）。段内偏移也不在覆盖范围内。
- 没有密钥编号，换密钥后旧对象全部校验失败并被当作损坏上报（`crates/kvs3-engine/src/get.rs:654-666`），由此产生墓碑。

**设计**

1. **输入布局**按 §3.2（2），整数一律小端；密钥与 kid 的确切定义见第 6 节变更 6：

| 字段 | 字节 | 说明 |
|---|---:|---|
| `"kvs3-mac-v2\0"` | 12 | 域分隔；v1 输入以十六进制 ns 开头，两者不会相同 |
| ns_len、ns | 2＋L | — |
| key_len、key | 2＋36 | 36 字节原始键 |
| seg_len、seg | 2＋S | 普通行 0 |
| seg_off | 4 | 段内字节偏移；普通行 0 |
| body_len | 8 | — |
| body | N | 行正文 |

   父键与位置不进输入：键本身是包含父键的链式散列，位置由链长决定。

```rust
// crates/kvs3-common/src/mac2.rs（新增）
pub struct Mac2Key { k: [u8; 32], pub kid: [u8; 4] }             // k＝SHA-256(密钥文件内容)，与 v1 相同；kid＝SHA-256(k) 前 4 字节；不实现 Debug，Drop 时清零
pub struct KeyRing { cur: Mac2Key, prev: Option<Mac2Key> }
pub struct Mac2Stream { h: blake3::Hasher }
impl Mac2Stream {
    pub fn new(key: &Mac2Key, ns: &str, k36: &[u8; 36], seg: &str, seg_off: u32, len: u64) -> Self {
        let mut h = blake3::Hasher::new_keyed(&key.k);
        h.update(b"kvs3-mac-v2\0");
        h.update(&(ns.len() as u16).to_le_bytes()).update(ns.as_bytes());
        h.update(&36u16.to_le_bytes()).update(k36);
        h.update(&(seg.len() as u16).to_le_bytes()).update(seg.as_bytes());
        h.update(&seg_off.to_le_bytes()).update(&len.to_le_bytes());
        Self { h }
    }
    pub fn update(&mut self, b: &[u8]) { self.h.update(b); }
    pub fn verify(self, want: [u8; 32]) -> bool { self.h.finalize() == blake3::Hash::from(want) }     // 常数时间比较
}
```

   **黄金样本**（独立实现计算）：密钥 `kvs3-golden-secret`；k＝`838fb117dc294c1e80a76555f12918fc4531130073e8471a3dd822c491c88acd`；kid＝`017b0b6b`；ns＝`0123456789abcdef`；正文 2,048 字节，第 i 字节为 `i mod 251`。

   | 行 | 键 | 段、偏移 | MAC |
   |---|---|---|---|
   | 普通 | `00 01…1f 00000000` | 无、0（正文前共 82 字节） | `a5918c35359eda55200a071e2739b9ebbbf3651e36167c3e1b4108a444d6072c` |
   | 段内 | `20 21…3f 00000000` | `seg2/0123456789abcdef/00/01/1767225600000-05e00ad8ab41d91e-0a1b2c3d-7.seg`、2048 | `f306fcaa7f5998c968a108d14d7ff559b8c1dbc594a512f5232b2c3f850ed65a` |

2. **三种模式**

| `mac_v2` | 写 | 读 |
|---|---|---|
| off | 只写 v1（若有密钥） | 忽略 `kv-mac2`；不创建 BLAKE3 状态 |
| write | 同时写 v1 与 `kv-mac2` | 有 `kv-mac2` 且 kid 已知：校验 v2；否则沿用 v1 规则 |
| require | 同 write | 必须有已知 kid 的 `kv-mac2` 且校验通过，否则拒绝该行 |

   `write` 只用于过渡：攻击者可以去掉 `kv-mac2` 触发回退，因此防篡改保证只在 `require` 下成立。`RowHash` 在建立时选定内核：`Xxh3(RowXxh3)` 或 `Mac2(Mac2Stream)`。校验 v2 时不再同时算 xxh3，正文只过一遍。

3. **失败分类**。v2 不符时，对槽位补算一次 xxh3（20 MiB 约 0.5 ms，推导）再下结论：
   - xxh3 也不符：正文损坏，记 2，照常上报；
   - xxh3 相符：正文完好而密钥或身份不对，记 5 并冷却 60 s，**不上报损坏**。单个实例错配密钥时，不得把健康对象墓碑化（CH-19，第 6 节变更 16）。
   - `require` 下缺少 `kv-mac2`、kid 未知：记 5，计 `verify_fail_total{reason="mac2_missing"|"mac2_kid"}`。

4. **密钥轮换**。`mac_key_file` 为当前密钥，`features.mac_key_prev_file` 为上一把（第 6 节变更 10），权限要求同现状（0600 普通文件）。写入只用当前密钥，读取按 kid 选择。步骤：各实例加入新密钥作为“上一把”并重启 → 交换两者并重启 → 旧对象随保留期退役后移除旧密钥。

5. **写路径**。MAC 位于请求头，须在正文之前算出：写前对整行做一遍 v2（并入现有的 xxh3 预哈希循环），每 1 MiB 让出一次。段内每行单独计算，写入索引；`kv-mac2-kid` 写段级密钥编号。

6. **开销**。BLAKE3 在 AVX2 上单核数 GB/s【待实测】。若为 4 GB/s，则 10.35 GB/s 需约 2.6 核，即 0.25 CPU·s/GB（推导），加上其余部分会超过 KPI-03。因此默认关闭；启用者在 `proof/claims.toml` 中另列一条带 MAC 的吞吐与 CPU 主张。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/mac2.rs` | 上列类型 | 新增 |
| `crates/kvs3-common/src/s3/row_get.rs` | `RowHash`、头校验 | 接入 |
| `crates/kvs3-engine/src/put.rs`、`crates/kvs3-engine/src/pack.rs` | 预哈希、元数据 | 接入 |
| `crates/kvs3-engine/src/lib.rs` | `load_mac_key` | 返回 `KeyRing` |
| `python/kvs3/config.py`、`python/kvs3/features.py` | `mac_key_prev_file` | 转发 |

**配置、指标、日志**
- 配置：`features.mac_v2`＝off；`features.mac_key_prev_file`＝空。`write`、`require` 要求已配置 `mac_key_file`，否则启动报错。
- 指标：`verify_fail_total{reason}` 增加 `mac2`、`mac2_missing`、`mac2_kid`。
- 日志：`event=mac_ring`，字段 `kid_cur`、`kid_prev`。

**兼容、开关与回滚**：先全舰队 `write`，存量对象退役后再 `require`。`kv-mac2` 是新增元数据，HEAD 忽略它。从 `require` 退回 `write` 或 `off` 无需改对象。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| SE06-U1 | unit | 两个黄金样本；任意切分喂入 | 与上表一致 |
| SE06-U2 | unit | 逐一翻转正文、键、ns、段名、偏移、长度的一个字节 | 全部验证失败 |
| SE06-E1 | engine | v1 与 v2 对象混存，三种模式各读一遍 | 与模式表一致 |
| SE06-E2 | engine | 按“现状”所述方法构造摘要相同的正文 A、B，以 A 的响应头配 B 的正文 | v2 拒绝；v1 接受（说明必要性） |
| SE06-E3 | engine | 一个实例配错密钥，读 1,000 个健康对象 | 全部记 5；缺失与损坏上报 0 条（HEAD 上报损坏，红） |
| SE06-E4 | e2e | 流量中执行一次完整轮换 | 命中率下降 ≤1%；无损坏上报 |
| SE06-P1 | perf | 三种模式的 `get-512x20m-1job` | off 与基线差异 <1%；write、require 的 CPU·s/GB 入库登记 |

**验收标准**：工作项验收原文；SE06-U2、E3、E4。

**任务拆分**：① `mac2` 与黄金样本（0.75 日）；② 读路径接入与失败分类（0.5 日）；③ 写路径与段（0.75 日）；④ 密钥环与轮换（0.5 日）；⑤ 用例（0.5 日）；⑥ 性能登记（0.5 日）。合计 3.5 日。

**风险**：`require` 过早启用会使存量对象全部不可用。启动时若最近一次快照中带 `kv-mac2` 的比例未知，日志提示先用 `write` 运行一个保留期；不自动降级，以免安全要求被静默放宽。

## 6. 契约变更记录（已并入主文档）

以下各条已全部并入主文档，本表只作追溯：第二列是变更前的原文，第三列是现行文本。编号被前文引用，不得重排。

| 编号 | 变更前 | 现行 | 理由 |
|---:|---|---|---|
| 1 | ADR-06：摘除后以 1→30 s 退避探测，连续 2 次成功恢复 | 1→2 s 退避，±20% 抖动；首次成功后隔 200 ms 再探一次 | 30 s 退避与 KPI-44、CH-04、CH-05 的“≤5 s 可读”矛盾；探测只是一次极小的请求，成本可忽略 |
| 2 | §3.3 码 3：计入熔断“是” | 仅“重试用尽后的 5xx、408、429”计入；连接失败、停滞、端点摘除归 `EndpointSet` | 否则端点故障被两套机制各计一次，摘除后熔断器还要再停 30 s |
| 3 | ADR-03 规则 1：`B` 取本作业最近 200 ms 速率；`R/B＋R/(tp·h2d) > 1.1×[T_rec(n)−T_rec(k)]` 时停止派发 | `B` 取引擎级活跃速率（窗口 `clamp(0.05·T_rec, 200 ms, 1 s)`，只计有字节的 20 ms 格），加入排在前面的字节 A；分成两个判定：停发 `(A＋R_u)/B＋R_u/(tp·h2d) > 1.1×T_tail(next)`；放弃 `g＋F > 1.1×T_tail(k)＋20 ms`。仍有未派发行时 `F＝(A＋R)/B＋R/(tp·h2d)`，全部派发后 `F＝min(最慢一行的剩余×在途行数, 在途总字节)/B＋R/(tp·h2d)`；g 为距上次收到字节的时长。每 20 ms 评估，连续两次成立；含 RDMA 在途行的作业只停发、不放弃 | 原式会误停被短作业让路的长作业，慢链路上又收不住在途行；DP-04 的模型对照：6×128K 平均 TTFT 0.90→0.78，32K 在 0.3 GB/s 下 2.01→1.04。收尾阶段若不取较小上界、不加 20 ms，各连接速率不等时 2.5%–8.7% 的健康作业被误放弃，修正后 ≤0.5% |
| 4 | ADR-16 规则 3、DP-20 验收“只隔离自身槽位” | 引擎内按行隔离；vLLM 侧的延迟释放粒度是作业的全部失败键，靠立即停发与 5% 上限约束 | `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:593-601` |
| 5 | ADR-16 接入：分块后台注册，完成前走 HTTP | 明确：全部块注册完成并一次性导出元数据后才启用；块数 ≤32；代理名含 `boot8` | `rustfs-1.1.0:docs/architecture/s3-over-rdma-llm-serving.md:48`、`rustfs-1.1.0:crates/nixl/src/remotes.rs:126`；元数据随每个请求头发送 |
| 6 | §3.2（2）：`kid` 为密钥 SHA-256 的前 4 字节 | K＝SHA-256(密钥文件去首尾空白后的内容)，kid＝SHA-256(K) 前 4 字节；输入中的 `key` 为 36 个原始字节 | 原文的“密钥”有两种读法；若 kid 直接取 K 的前 4 字节，会在对象元数据里公开派生密钥的一部分 |
| 7 | §3.2（3）元数据清单 | 增加 `kv-mac2-kid`（8 位十六进制，仅当标志 bit0＝1）；首行无父键时 `parent` 全 0 | 否则段内 MAC 无法按 kid 选密钥，也就无法轮换 |
| 8 | §3 总则：二进制整数一律小端；ObjRec 的 `key[36]`＝32 B 哈希＋u32 组号 | 36 字节键是不透明的 OffloadKey 原始字节（32 B 散列＋**大端**组号），在 ObjRec、WAL、SegIndexV1、MAC v2、`bf16` 中原样使用 | 与现有代码一致（`crates/kvs3-engine/src/presence.rs:12-14`）；按小端重编码会使目录与引擎的键不相等 |
| 9 | §3.4 HeartbeatResponse | 增加 `seg2_rows:u64`（0）、`seg2_ok:bool`（false） | 引擎需要知道是否要解析放置、是否允许打包（CS-07） |
| 10 | §3.7 `features` 参数表 | 增加 `mac_key_prev_file`（tier，string，默认空，SE-06） | 验收要求新旧密钥并存 |
| 11 | §3.2（6）、CP-05 未写明 `bf16` 的散列输入 | 输入为 36 字节原始键，不是 kid 文本 | 省去每键约 5–20 ns 的十六进制格式化，直接影响 KPI-09 |
| 12 | §3.3 `admission_probe` 第二个返回值 | 注明：不含同一调度步内已准入但未提交的加载，由调用方累加 | vLLM 在步末才统一 `submit_load`，引擎此时看不到它们 |
| 13 | RC-06 的 Python 半边（`python/kvs3/policies.py:244-249`）没有归属 | 归 DP-14，改动约 5 行 | 不改则引擎写出前缀后，同一请求的后续作业仍会被整体清空 |
| 14 | ADR-07：60 s 后仍未驻留的块直接填充 | 连续 60 s 没有**新**块驻留后，填充其余块 | 大区域的 worker 放置可能超过 60 s，按绝对时间会抢在 worker 之前触页 |
| 15 | KPI-04：用户态拷贝 0 次 | 除随响应头到达的 ≤8 KiB 正文前缀 | 头与正文同一次读入，拆开需要多一次系统调用 |
| 16 | §3.3 未规定 MAC 失败的码 | 正文完好而 MAC 不符记 5，不上报损坏；正文也不符记 2 | 防止错配密钥的实例墓碑化健康对象（CH-19） |
| 17 | §3.8 `read_permits{kind}` 取 granted、in_use | 增加 `cwnd` | 区分“舰队没给”与“自己收缩” |
| 18 | ADR-06：在途请求 400 ms 无字节后再以 HEAD 探测；恢复同样用 HEAD | 静默 100 ms 即发探测；判死仍须静默 ≥400 ms、探测失败，且该端点所有连接都没有字节到达。另加一条：相继 ≥2 次等不到首字节（作业因首字节预算、放弃或硬截止期结束，或单次 GET 尝试等满首字节上限），且其间该端点 ≥400 ms 全无数据时直接摘除。“连续 3 次连接失败”中，连接被拒立即计入，连接超时只在端点同时静默 ≥400 ms 时计入。引擎的恢复探测改用 GET 探针键且须得 200，kvcat 仍用 HEAD | 第一条把途中黑洞的单作业额外等待压到 KPI-43 的 500 ms 以内；第二条覆盖“元数据路径正常、数据路径挂住”，此时 HEAD 恒成功，仅靠原规则永远不会摘除；400 ms 与静默条件防止 8K 作业的 111 ms 预算或监听队列溢出在饱和时造成误摘除（KPI-45） |
| 19 | §3.3 `Completion` 与入口 | 增加 `merged:bool`（默认 false）；`drain` 增加可选参数 `flush_ms`（默认 0） | CS-08；均为只增 |
| 20 | ADR-03 规则 5、§3.6 `get_retries` | 连接失败、端点摘除后换端点不计入 `get_retries`，每行至多换 `端点数−1` 次 | HEAD 的 GET 本来就会换端点（`crates/kvs3-common/src/s3/http1.rs:1711-1712`）；计入则 `get_retries=0` 时坏一个端点即截断作业，KPI-44 不可达 |
| 21 | DP-05 验收：重试字节 ≤作业字节的 2%；§5.5 的 CH-03 未定义“截断”（`verification` 分册判 <1%） | “重试字节”指重复传输的字节，续传计 0；CH-03 的截断率不计 `stopped`、`no_first_byte`、`infeasible` | 按重发请求的长度计，一次断连就让 32 路在途行一起超限；断流 0.2 s 后主动结束短作业是 ADR-03 要求的结果，模型中占 1.1%–3.3%，计入则 CH-03 的“<1%”不可达 |
| 22 | ADR-08：每代 1,048,576 条、合计约 50 MB；DP-02 的产出只列引擎文件 | 每代 1,048,576 个桶、可装 917,504 条，两代共 52 MB；kvcat 侧的表归 DP-02，产出增加 `crates/kvs3-kvcat/src/{frontier,state,gc}.rs` | 哈希表装载率上限 7/8，装 1,048,576 条要翻倍到 105 MB；CP-07 已假定 kvcat 侧由 DP-02 完成，否则没有工作项消除无界表与目录锁争用 |
| 23 | ADR-16 后果：`reset_cache` 最长阻塞 120 s | 121 s：排空先等在途 RDMA 行至多 1 s 应答，再开始隔离 | 不等应答就放弃，每次正常排空都要隔离 120 s |
| 24 | §3.9：ns 内已有段行时，未声明 `seg2_read` 者注册得到 409 | 增加对称规则：存在未声明该能力的存活实例时，kvcat 以 409 拒收段行的发布与收编 | 只查注册有最长一次心跳的空档，旧实例可能在首个段写出之前注册成功（CS-07） |
| 25 | §3.6 `admission_bw` | 注明依赖 `read_stop=true`，否则按 v1 | ADR-04 的乐观起步以 ADR-03 限损为前提 |
| 26 | §3.4：没有规定 seg2 行如何发布与下发 | 注明：沿用 `seg`（完整的 `seg2/` 对象键）与 `seg_off`（行号 × `row_bytes`），`mac` 恒空；服务端能力 `seg2_placement` 表示已有段表，可接受并返回这两个字段 | CP-09 把定义留给 CS-06；不写明则 CS-07、CS-08、CS-09 各自猜测 |
| 27 | 工作分解：CS-07 依赖 CS-06、AV-09 | 增加依赖 CS-09 | kvcat 没有段表就存不下段行，CS-07 的协商与 `segmap` 用例无从执行。总工期与 GA 时间不变（排程脚本） |

## 7. 合入次序与待实测事项

**共用文件的合入次序**。`read_exec.rs` 与 `row_get.rs` 由多项依次修改，按此顺序合入可避免返工，也与主文档的周历和 §4.2 的最小子集一致：DP-03 → DP-06 → DP-04 → DP-08 → DP-05 → DP-12。DP-06 要在 DP-03 建立的 `read_exec.rs` 上接入窗口与 `ep_first`，DP-05 的 `may_retry` 要用 DP-04 的速率计，这两条已写成工作项依赖。DP-02 先行，DP-06 的恢复探测要用它写入的探针对象；DP-13 只替换 `RowHash` 的内核，可随时合入。P2 中先 AV-06（锁类型机械替换）再 DP-15、DP-14；DP-15 与 catalog 分册的 CP-06 都改 `presence.rs`，宜在 CP-06 之后合入。P5 中先 CS-06，再 CS-09（段表），然后 CS-07；CS-08 可以并行，开发期用返回 `seg2_ok=true` 的假 kvcat，端到端用例等 CS-07 合入后执行；DP-19、DP-20 与 SE-06 可并行。`read_exec`、`read_stop`、`endpoint_health`、`admission_bw` 的翻转各自成 PR，前三者连续 3 晚 GN-03、GN-06 全绿后，才与 `admission_bw` 在同一发布翻转。

| 事项 | 影响 | 判定方法 | 未决时的默认 |
|---|---|---|---|
| 目标内核上 `SO_RCVLOWAT` 对接收窗口的影响 | DP-12 | 开关 A/B：单连接与 32 连接吞吐、唤醒次数 | `rcv_lowat=false` |
| 调低 `SO_RCVLOWAT` 是否重新触发可读事件 | DP-12 | DP12-U2 | 不触发则调低后直接试读一次 |
| 真实连接速率不均时，健康作业的误放弃率 | DP-04 | GN-03 无注入场景中 `outcome=stopped` 的占比 | 超过 1% 时调大 20 ms 余量，仍不达标则 `read_stop` 不翻转 |
| 480 GiB 预缺页的耗时与页表内存 | DP-12 | `event=prefault_done` 与 `VmPTE` | 开启，nice 10 |
| 单核 xxh3 速率 | DP-13 | DP13-P1 | 达不到 40 GB/s 时改链接上游 C 实现 |
| 10M 键过滤器下 `admission_probe` 的时延 | DP-08 | DP08-B1 | 提前合入 DP-15 的合并表 |
| 约 1.9 KB 用户元数据是否被接受 | CS-06 | 首日双后端实测 | 带 MAC 时每段 8 行 |
| 区间读在纠删码上的实际读取粒度 | CS-06 | 盘侧读字节 ÷ 返回字节 | 每段 16 行；放大 >1.5 倍且无法对齐条带时不放开写 |
| 480 GiB 注册耗时、元数据长度 | DP-19 | `event=rdma_registered` | 注册期走 HTTP |
| 注销注册能否阻断迟到写 | DP-20 | DP-21 | 定时隔离 |
| 目标 CPU 上 keyed BLAKE3 的单核速率 | SE-06 | SE06-P1 | `mac_v2=off` |
| RustFS 单机与网络上限 | KPI-01、KPI-02 | EN-13 的 L1、L2 | 按 R-02 改判 |
