# pkvrfs（KVS3）第二轮评审整改实施计划（方案 C）

- 规划对象：`/home/alex/Projects/KVS3`，基线提交 `32b6a4e`，仓库 `https://github.com/ipconfiger/pkvrfs`
- 输入基线：`dev-docs/review_r2/REVIEW_REPORT_R2.md`、`dev-docs/review_r2/FACTS_R2.md`、`dev-docs/review/REVIEW_REPORT.md`、`dev-docs/review/FACTS.md`、`dev-docs/REVIEW_REMEDIATION_2026-12-22.md`
- 性质：独立规划正文；只读检查源码确认现状，未修改任何文件。
- 核心约束：三项硬性要求均为最高优先级，没有“延后到下一轮”的项：
  1. 执行效率（zero copy）完整闭环；
  2. 历史与新增工程债全部清偿；
  3. 第二轮 P0/P1/P2（R2-01～R2-37）及第一轮全部 NOT_FIXED / PARTIALLY_FIXED / WORSE 残留补齐。

---

## 0. 总体策略、不可妥协验收与全局门禁

### 0.1 实施原则

1. **先建立真实组件门禁，再改热链路**：没有真实 vLLM 0.35.0、真实 RustFS、最小权限 IAM 的自动化门禁之前，不合并任何 P0 修复。原因是本轮 R2-10、R2-11、R2-12、R2-13、R2-33 均被手写 mock 掩盖。
2. **所有修复必须可验证、可回滚、可观测**：每个工作包包含单元测试、集成测试、真实组件测试、指标/日志和回滚开关；不再以“整改记录写明已修”作为完成依据。
3. **状态格式和协议变更有迁移与双读期**：`kvcat-meta` 分区、二进制快照、FFI 接口、IAM 模板均采用版本化与兼容读取，不能导致旧数据/旧实例在滚动升级中不可用。
4. **默认 fail-closed，降级显式可见**：鉴权、admin token、fenced、IAM、GC、claim 失败等异常不再伪装为成功或静默降级；需要降级时必须显式配置、计数并告警。
5. **每一项都有唯一工作包、验收用例和真实机验证点**；验收矩阵见第 1、4 节。

### 0.2 三项不可妥协的验收定义

#### A. 执行效率（zero copy）验收

| 链路 | 必须达成的最终形态 | 量化/可观测验收 |
|---|---|---|
| GET | 响应头预校验通过后，socket 直接 `read` 到 `/dev/shm` 槽位，边收边流式更新 Xxh3；不构造完整对象 `Vec`，不二次整对象拷贝、不二次整对象哈希；无每响应 64 KiB 临时块；Content-Length 在读取 body 前按 `row_bytes` 校验 | 稳态每 20 MiB 对象用户态额外拷贝仅允许响应头缓冲区中已读到的 ≤8 KiB 前缀；`bytes_copied_userspace` 计数每对象 ≤8 KiB；单对象 CPU ≤1.5 ms（目标约 1.05 ms）；4 并发作业 loopback 吞吐 ≥10 GB/s 或 kvs3-io 总 CPU ≤10 核且无校验失败；RustFS 1.0.7 真机校验正确 |
| LOOKUP / 提交 / 完成元数据 | PyO3 热接口不再接收 `Vec<Vec<u8>>`、不再逐字节 PyLong→u8、不再每键生成 hex kid 分配；批量键用连续 packed buffer + offset 传入；presence/DHash 查找用栈上格式化 `&str`；Python 侧缓存前缀排序/职位/父链，指标标签预计算；Completion `ok/failures` 以紧凑 bytes/memoryview 暴露 | 2048 键首轮 lookup 调度线程耗时 ≤4 ms，单块同步时延 p99 ≤10 µs（读取真实 vLLM 指标 `vllm:kv_offload_tiering_lookup_sync_delay_seconds`）；`submit_get`/`contiguous_present` 2048 键 FFI 耗时 ≤0.3 ms；热接口无 `Vec<Vec<u8>>` 提取 |
| CONTROL 快照/增量 | kvcat 后台按 seq 增量构建快照并以不可变快照对象原子替换；请求处理不克隆/排序全量键、不做 base64；快照/增量采用二进制线协议和二进制 S3 对象；引擎流式下载并直接解码到过滤器/数组，不再 JSON DOM + base64 多次全量拷贝 | 550 万键快照构建在锁外完成，请求延迟不随键数线性增长；快照下载无 base64/JSON 中间 String；单次加载临时内存峰值较现网下降 ≥50%；快照请求不阻塞 claim/publish；`snapshot_build_seconds` 可观测 |
| PUT | 保持 ZC-5：先取 `put_sem`，借用槽位切片发送；不得回退为 `to_vec`；保留必需的一遍 Xxh3；可选 `xv` 不强制 | 回归基准确认 PUT 用户态载荷拷贝为 0；现有 `zc5` 断言保留；不新增整行副本 |

**基准验证不可缺失**：本地微基准（loopback mock + Docker RustFS 1.1.0 + GC/FFI 微基准）+ 真机正确性与可观测性能（A/B GPU VM + host245 RustFS 1.0.7）。SSH 中继仅 5–8 MiB/s，不能作为吞吐基准，替代方案见 4.2。

#### B. 工程债全部清偿验收

必须全部完成，下列任何一项不得标记“延后”：

1. **kvcat S3 全链路**：所有 LIST/GET/HEAD/PUT/DeleteObjects/快照/状态调用有明确超时（连接、单请求、总预算）、重试/退避、keepalive、连接池上限来自 `io.connections`；退出前持久化；`s3_timeout_ms`、`delta_log_capacity` 真正生效（R2-27、C-9、EF-14）。
2. **真实组件门禁**：TS-1/TS-2/TS-3 全部落地并接入 CI；`tests/mock_vllm` 对齐真实 vLLM 0.35.0 对象语义（`memoryview`、`OffloadingSpec`/`ReqContext`/`SecondaryTierManager`/`TransferJob`/`JobResult` 属性与签名）；`mocks3` 独立验签、加载 `deploy/iam`、实现缺失对象披露检查、SlowDownRead、按元素名解析 DeleteObjects、逐键 Error。
3. **IAM 最小权限与鉴权**：数据 token/admin token 强制分离；admin token 必配且不等于 data token；kvcat 配置 `deny_unknown_fields`；IAM 按模型桶最小授权并覆盖 `_epoch`、meta 分区、ListBucket 修复；真实最小权限账号在 RustFS 1.1.0 上验证。
4. **迁移/配置/CI/构建**：meta 目录布局迁移、状态文件版本与双读；配置项与文档/代码一致；`.github/workflows` 或实际 CI 接线并移除 `|| true`、补齐不存在测试目标；从仓库移除预编译 `_native.abi3.so`，测试加载本次构建产物并断言构建 ID；`pyproject` 版本与 abi3 一致；release `opt-level=3`、LTO、`target-cpu=x86-64-v3`；文档去除内网信息与默认口令，`Credentials` Debug 脱敏。
5. **GC 索引/规模/ST-1/2/EF-8/9 残留**：增量计数、叶子堆 LRU、单批单 delta、purge 不追加 delta、trash 回收冷却、复核移出 GC tick、命名空间回收、delta 日志容量生效、引擎控制状态裁剪/周期重建快照、frontier TTL、状态无界增长清零、`verify_enabled=false` 残留等。
6. **fenced 全部缺陷**：R2-01、R2-02、R2-03、R2-05、R2-17、R2-28 及 C-3/C-16 残留全部修复；在完成前 lint 拒绝 `weights_epoch=fenced`，完成后由真实隔离桶门禁通过。

#### C. 缺口补齐验收

- R2-01～R2-37 每一行在第 1.1 节有工作包与验收测试，无遗漏。
- 第一轮 1.2/1.3 及摘要表中的全部 `NOT_FIXED`、`PARTIALLY_FIXED`、`WORSE` 项全部进入工作包；第一轮已 `FIXED` 的 12 项保留回归测试，不能回退。
- 第一轮 P0/P1/P2 全表项（含 C-8～C-17、I-1～I-11、EF-2～EF-14、SE-2/3/5、ST-1～ST-4、BD-1/2、TS-1～TS-3、SA-3）逐项可追踪。
- 文档/配置/运维手册与实际实现一致；整改记录中曾声称“已修”但核验不成立的 EF-6、EF-10、EF-4、I-3、C-6 残留等全部更正并回归。

### 0.3 全局门禁（每个合并请求与 release 必跑）

1. `cargo fmt --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`（移除 crate 级 `#![allow(dead_code)]`，不得新增未使用代码）
3. `cargo test --workspace`
4. `maturin build --release` 从当前源码生成 wheel/so；测试只加载该产物，断言 `_native` 文件哈希/构建 ID
5. `pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100`（新增 Python 模块 100% 行+分支；新增分支必须有单测）
6. `pytest tests/contract tests/engine tests/mocks3 tests/e2e`
7. `tests/env/real_gate.sh`（真实 vLLM 0.35.0 对象契约 + Docker RustFS 1.1.0 + 最小权限 IAM + 隔离 kvcat 的组件门禁）
8. 基准门禁：`benches/run_bench.sh --gate`（阈值失败即失败）
9. 文档一致性检查：`python -m kvs3.tools.lint`、配置样例可启动检查、文档中禁止真实 IP/凭据/旧 IAM 描述。
10. 真机验收记录：每次发布候选版必须产出第 4.4 节全部证据与通过结论。

---

## 1. 完整范围清单与逐项映射

### 1.1 第二轮问题 R2-01～R2-37 全映射

| 编号 | 严重度 | 工作包 | 核心修复 | 验收（自动化 + 真机/基准） |
|---|---|---|---|---|
| R2-01 | critical | WP-C、WP-D | `_epoch/<s3_bucket>.json` 分区、归属/模型/generation 校验、单调性校验、条件写、meta 隔离；fenced ns 加 generation/weights_version | 两 kvcat 共用 meta 桶重启/交叉 bump 不回退；Docker RustFS 1.1.0 集成测试；隔离桶真机 |
| R2-02 | high | WP-D | fenced 切换两阶段提交：先临时 ns 计算/register/快照，全部成功后原子提交；失败保持旧 ns、退避重试、指标 | 注入 register/snapshot 失败与 250 ms 停顿；切换成功前不切 ns；真实隔离桶切换测试 |
| R2-03 | high | WP-D、WP-I | `KvcatClient` 按调用超时（snapshot 10 s、register 2 s、claim/publish 1 s、release 0.5 s、delta/heartbeat 1 s）；fenced 允许同 ns S3 快照回退并校验 ns；流式/二进制快照 | 5M 键快照延迟测试；fenced 实例重启进入 ready；超时不再固定 200 ms；真实机观察 ready 时间 |
| R2-04 | high | WP-F | 叶子堆按 `(class, t_access, key)`；墓碑父子变化后父节点同 tick 入堆继续弹出；淘汰到 lw 锁存 | 冷热链参考实现对比，热对象墓碑比例 0；单测覆盖同 tick 连锁淘汰 |
| R2-05 | medium | WP-D | `initial_init` 记录/校验 fence 代际与 epoch；drain 后不无条件清 fenced | fake kvcat 503 时 `fence()` 后 init 成功仍 `fenced=1` |
| R2-06 | medium | WP-B、WP-J | `PYTHONHASHSEED`/prefix hash algo 纳入构造期 ns 字段；409 带已存 fp；admin 清 fp；miss_only 周期重注册自愈；指标告警 | 合法变更产生新 ns；错配先注册时正确实例可自愈；单测+真机 fenced/static 场景 |
| R2-07 | medium | WP-F | 复核移出 gc_tick 独立任务（并发 4–8、1–2 s 超时、FIFO+去重、按实例限速、负缓存）；先比对 HEAD 头再按需流式哈希 body；MAC 校验/上报方可疑 | 队列不被单实例占满；GC 宽限期不被复核侵蚀；单测+mocks3 注入 |
| R2-08 | low | WP-E | 取消/超时/claim 超时路径释放已授予或全部键（best-effort、幂等、独立超时） | 单测覆盖 drain/close/deadline/claim timeout；kvcat 无残留 claim |
| R2-09 | low | WP-A、WP-F | DeleteObjects 按子元素名解析 `Key`/`Code`/`DeleteMarkerVersionId`；mock 输出 RustFS legacy 顺序 | 单测覆盖 RustFS/AWS 顺序、版本桶；mocks3 Error 顺序 |
| R2-10 | high | WP-B、WP-C | epoch 键移入授权分区；kvcat-policy 覆盖 `_epoch/*`、`<bucket>/*`；参数化 meta 桶；403 明确提示；static 降级、fenced 失败退出；systemd RestartSec | 最小权限账号启动 kvcat、bump、读写 epoch；真实 IAM 门禁 |
| R2-11 | high | WP-E | 新增 `FAIL_SKIPPED`；busy/tombstoned/claim 不可用不计 store 失败；success 只反映层错误；独立 claim/publish 超时；I-3 重新标定背压 | 单测+真实 vLLM 检测 busy/超时无失败背压；`store_admission`/`put_failures` 指标与测试 |
| R2-12 | medium | WP-A、WP-B | ListBucket 条件改 `StringLikeIfExists`（或按 RustFS 1.0.7 兼容性回退无 prefix 条件的受限 ListBucket）；mocks3 加载 IAM 并实现缺失对象披露语义；引擎对 Present 键 403 仅记 suspect/告警，不误删 | 最小权限账号 HEAD/GET 缺失对象返回 404；`_ns` 回退可用；单元+mocks3+真实 RustFS |
| R2-13 | medium | WP-A、WP-B | bucket-init 恢复 JSON body（durability `{"mode":...}`、etag `{"algorithm":"xxh3"}`）、jq 回读断言、kvcat-meta 循环前创建并 strict、create-bucket 只容忍已存在、显式凭据/mktemp、shellcheck | 脚本对 RustFS 1.1.0 冒烟：回读一致、桶/生命周期/元桶全成功；1.0.7 自动探测兼容分支 |
| R2-14 | medium | WP-C | load_epoch 与 load_all_persisted 有界退避重试；区分 404/确定性错误；systemd `RestartSec`、`StartLimitIntervalSec=0`、`After/Wants=rustfs.service` | 重启节点/RustFS 未就绪不进入 failed；单测+mock 503 后成功 |
| R2-15 | low | WP-E、WP-J | `allow_unclaimed_writes` 在 Python 配置/parse/to_json 全链打通；`max_pending_bytes=0` 明确并统一（建议拒绝 0）；文档修正 | 配置开关可启动、引擎收到 true；0 配置报错一致；单测 |
| R2-16 | low | WP-J | 指标定义增加 `breaker_write_state`、`fenced`、`miss_only`、`ready` 及队列/GC/复核指标；真实 stats 路径断言导出 | 真实 `OffloadingConnectorStats` 路径单测；vLLM 指标可见 |
| R2-17 | low | WP-D、WP-J | Python `ns_id` 属性与 `config_info()` 使用 `Engine.current_ns_id()`；切换时日志/gauge 暴露实际 ns | fenced 单测 config_info 等于实际 ns；真机核对 |
| R2-18 | high | WP-E | 取消活跃作业总数上限；对象级全局调度（SRPT+截止期松弛度）；排队对象/作业按截止期唤醒取消；准入 q 计入排队字节；Completion 区分排队过期与传输超时 | 4×128K + 32K 注入测试 TTFT 与取消时间；单测+真实 vLLM/mocks3 队列基准 |
| R2-19 | high | WP-E | 恢复“只看读队列”写启动或写最小份额+老化；PUT 截止期从提交起算；排队超期失败并释放 pin/inflight；导出排队时长 | 读繁忙 PUT 排队分布与 vLLM EMA；单测+真机/模拟测试 |
| R2-20 | high | WP-F | VC 每 tick 不扫描全表：增量 present/tomb/total/tomb_phys/trash_pending 计数与叶子堆；retain 改到期索引；统计 O(1)；大计算锁外/分批 | 6M 对象 mock 下 gc_tick 持锁 <1 ms；claim/delta/heartbeat p99 不超时；单测+压测脚本 |
| R2-21 | high | WP-F | GC 批量墓碑合并为单条（或按 2000 键分条）Delta；purge 不追加 delta；日志容量用配置；后台快照重建；410 指数退避与告警 | 一次 GC 后 delta 日志条数 O(1/tick)；实例不进入 410 风暴；单测+集成 |
| R2-22 | low | WP-E、WP-J | Completion/指标从提交起算总时长并单列排队时长；`load_deadline_total` 递增；γ 按逐样本实际/预测比值分桶调整并可回升；区分排队过期/传输超时 | 单测 γ 可触发/回升；指标口径验证 |
| R2-23 | low | WP-E | Parent 不匹配/403/SlowDownRead 独立按键负冷却 60–600 s；跨时间多次出现上报 suspect 复核；Python 按 failure 分类输出指标 | 单测重复请求不再整对象 GET；指标可见 |
| R2-24 | medium | WP-B | 非 insecure 强制 admin token 且与 data token 不同；移除 `or(auth_token)`；kvcat Config `deny_unknown_fields`；可选 admin IP allowlist/独立监听；engine config 也拒绝未知键 | 配置测试矩阵；401/200 真机鉴权矩阵；拼错键启动失败 |
| R2-25 | low | WP-G | GET 新增 `get_into` 头预校验 Content-Length==row_bytes，不符立即返回不读 body 并关闭连接；所有 read_response 按调用设置上限，移除 1 GiB 预留 | 单测异常大 CL/短包/畸形头不写槽位；基准无 1 GiB 预留 |
| R2-26 | low | WP-B、WP-J | 全面同步 install-deploy/config-reference/protocol/deploy README/docker README/runbook/计划文档：最小 kvcat.toml、127.0.0.1、Bearer 示例、token 安装、configure 参数、IAM 描述、LIST 探针、umask 077、Python 版本、对账语义、报错文案 | 文档一致性单测/检查脚本；按文档从零部署走通真实门禁 |
| R2-27 | low | WP-C、WP-F | `append_delta` 使用 `cfg.delta_log_capacity`；kvcat 全部 S3 调用统一 `s3_timeout_ms`+退避；文档同步 | 配置测试改变容量生效；注入挂起 S3 调用按时超时 |
| R2-28 | critical | WP-D | `drain_fenced` 与权重版本绑定：引入 `weights_version`/本地版本文件；仅当本地确认权重版本与 kvcat epoch 版本一致且发生 drain 后采纳；无版本配置 lint 拒绝 fenced；支持显式 `fence(expected)` 语义 | 单测 sleep 后 bump 不切；bump 后 reload/写版本文件可切；两阶段失败重试；隔离桶真机 |
| R2-29 | high | WP-C | meta 路径按 `s3_bucket/kvcat_id` 分区；state 文件写入 bucket/kvcat_id/version，加载只收本桶；persist 只写本桶本地 ns；两 kvcat 共用 meta 不互写/不互 GC；启动检测他人状态告警 | 双 kvcat 共用 meta 桶集成测试；重启不替换目录；Docker RustFS 1.1.0 |
| R2-30 | medium | WP-C | `load_all_persisted` 返回 Result；LIST/GET/解码失败重试或失败退出；加载失败 ns 标记禁止 persist 覆盖；state 版本/归属校验；`persisted_load_errors` 指标 | mocks3 注入 state GET 503：重试/拒绝启动且不覆盖；重启用例 |
| R2-31 | medium | WP-B、WP-C | 每模型独立 kvcat 配置与 `catalog_url`/端口；register 带 bucket/endpoint 校验不一致 409；lint 检查一一对应；GC 用量不降检测告警/停淘汰；恢复长 TTL ILM 兜底 | 错桶实例被拒；模板双模型同时运行互不删除；真实/隔离桶测试 |
| R2-32 | medium | WP-F | 维护 purge 后未回收 trash 字节与时间队列，按 statvfs 回落/冷却期扣除；删除批次后冷却；GC interval `Delay`；观测 `.trash` 与 GcReport | 单测 trash 未回收时不重复淘汰；真机/隔离桶测删除后多删量 ≤1–2 层 |
| R2-33 | high | WP-E | 写令牌容量/透支按作业预留，不按键截断；L3 缺父只拒绝当前作业不永久置 `store_frontier_ok=False`；FakeEngine 支持 pending；修正整改记录/计划 | 作业 N 截断/丢弃后 N+1 可写（父由他方补齐）；单测+真实 vLLM 长请求写入块数显著提升 |
| R2-34 | medium | WP-F | 记录 ns 最后活跃时间；retire/bump 后无对象无实例超时删除 ns 与 meta 文件；未知 ns 只读请求不创建；persist 只写 dirty；大 purge 后 shrink | 单测 ns 回收与元文件删除；fenced 多次 bump 不常驻增长 |
| R2-35 | low | WP-E | 某作业首个非 OK 后停止该作业后续对象，其余记 FAIL_CANCELLED；每批前检查读熔断；熔断打开时排队读直接失败 | 单测后续对象不发 GET；故障注入请求数下降 |
| R2-36 | low | WP-B | irq.sh 改为写 NUMA 节点 cpulist 或每队列分配该节点 CPU；按 `/sys/class/net/$NIC/device/msi_irqs` 枚举；失败不吞；文档要求 irqbalance 配置 | shellcheck+脚本单测/主机验证；不再把节点号写入 CPU 列表 |
| R2-37 | medium | WP-E | PUT 每键前检查写就绪/写熔断；不就绪/排队批量失败；put_sem 超时与 PUT 超时计入写熔断（按并发度最小样本）；积压超时快速失败 | mocks3 PUT 挂起时多进程 pause/sleep 在 1 个 put_timeout 内完成；单测+真实测试 |

### 1.2 第一轮问题残留与回归保护全映射

| 类别 | 编号与状态 | 工作包 | 必须完成/保留的验收 |
|---|---|---|---|
| FIXED 回归保护 | C-1、I-7、C-5、SA-2、ZC-5、EF-1、C-12、C-15、I-9、C-7、SE-4、I-8 | 全 WP 保留测试 | 每项保留/扩展单测：失败分类不误删；https 拒绝；无 ABBA；close 等作业；PUT 槽位借用；absent 读锁；inflight_write_bytes RAII；ns 排除 fp；meta 桶可配置；DeleteObjects 解析；构造键不 panic；普通桶唯一写者。I-8 需随机并发/重试下唯一写者测试 |
| PARTIALLY_FIXED | C-2、C-3、C-4、C-6、EF-7、SE-1、SA-1、ZC-2、EF-2、EF-4、EF-8、ST-2、EF-13、EF-14、C-8、C-9、C-10、C-13、C-14、C-16、I-10、SA-3、SE-5、ST-3、BD-1、BD-2 | WP-A～WP-J 按表 | 每项残留对应到 R2 或专项：C-2→R2-12/07+M-12；C-3→R2-01/02/03/05/28；C-4/EF-7→R2-04/20/21/32；C-6→熔断重写（R2-16、EF-10）；SE-1→R2-24/26；SA-1→R2-37/08；ZC-2→WP-G；EF-2→WP-E；EF-4→WP-E；EF-8→WP-I；ST-2→WP-F；EF-13/14→WP-G/H；C-8/C-9→WP-F/I；C-10→R2-08/11/EF-12；C-13→R2-06；C-14→WP-J；C-16→WP-D；I-10→WP-B；SA-3→WP-J；SE-5→WP-J；ST-3→WP-J；BD-1/2→WP-A |
| NOT_FIXED | ZC-1、ZC-3、ZC-4、ZC-6、ZC-7、EF-5、I-1、I-2、I-4、I-5、I-6、I-11、C-11、SE-2、SE-3、ST-4、EF-6（整改无效）、EF-10、EF-11、EF-12、ST-1、I-3、C-17、TS-1、TS-2、TS-3 | WP-A～WP-J | 每项在 1.1/1.3 对应 WP；ZC-1/3/4→WP-G；ZC-6→WP-I；ZC-7/EF-11→WP-H；EF-5/EF-6→WP-E；EF-10→WP-E；EF-12→WP-I/GET；C-11→WP-F；SE-2/SE-3→WP-B/J；ST-4→WP-J；I-1/2/4/5/6/11→WP-J；I-3→WP-E；C-17→WP-J；ST-1→WP-F；ST-2→WP-F；TS-1/2/3→WP-A |
| WORSE | EF-3、EF-9 | WP-E、WP-F | EF-3 对象级调度+G；EF-9 索引+分锁/后台快照；基准与锁停顿测试 |

第一轮 P2 其余项（C-8、C-9、C-10、C-13、C-14、C-16、C-17、I-3、I-4、I-5、I-6、I-10、I-11、SA-3、SE-2、SE-3、SE-5、ST-3、ST-4、BD-1、BD-2、TS-1～TS-3）全部包含在上表与 WP-A～WP-J；EF-9～EF-14 全部包含（EF-9→WF，EF-10/11/12→WE/WH/WI，EF-13/14→WG/WH）。

### 1.3 工程债专项清单（不得遗漏）

| 专项 | 当前文件:行 | 工作包 |
|---|---|---|
| kvcat S3 全链路超时/重试/keepalive | `crates/kvs3-kvcat/src/main.rs:100-205`、`snapshot.rs:15-139`、`gc.rs:69-76,309-355`、`reconcile.rs`、`crates/kvs3-common/src/s3/http1.rs:51-55,66-186` | WP-C、WP-F、WP-G |
| 真实组件门禁 TS-1/2/3 + mock_vllm memoryview/属性/签名 | `tests/mock_vllm/vllm/v1/...`、`tests/support/harness.py`、`tests/contract/`、`tests/e2e/`、`crates/kvs3-mocks3/src/*` | WP-A |
| IAM 最小权限 + admin/data token 强制 | `deploy/iam/*`、`crates/kvs3-kvcat/src/config.rs:1-240`、`api.rs:44-91`、`python/kvs3/tools/configure.py`、`docs/*` | WP-A、WP-B |
| 迁移/配置/CI/构建 | `ci/pipeline.yml`（无 .github 接线）、`pyproject.toml:9`、`Cargo.toml:41-44`、`python/kvs3/_native.abi3.so`、`.gitignore`、`deploy/docker/*`、`dev-docs/*` | WP-A、WP-J |
| GC 索引/规模/ST-1/2/EF-8/9 残留 | `crates/kvs3-kvcat/src/gc.rs:152-365`、`state.rs:93-140,179-240,541-628,790-1041`、`snapshot.rs:59-139`、`crates/kvs3-engine/src/presence.rs`、`lib.rs:596-888` | WP-F、WP-I |
| fenced 全部缺陷 | `crates/kvs3-engine/src/lib.rs:517-565,677-802,1618-1622`、`kvcat_client.rs:14-60`、`kvcat state.rs:947-1022`、`deploy/kvcat/*` | WP-D（依赖 WP-C） |
| 文档与实现一致性 | `docs/install-deploy.md`、`config-reference.md`、`protocol.md`、`ops-runbook.md`、`deploy/README.md`、`deploy/docker/README.md`、`dev-docs/kvs3-dev-plan.md:2060-2065`、`dev-docs/vLLM-KV-FINAL_PLAN.md:1104-1111` | WP-B、WP-J |

### 1.4 Zero-copy 专项台账

| 编号 | 最终做法 | WP | 验收 |
|---|---|---|---|
| ZC-1 | `HttpClient::request_into` + `S3Store::get_into`，头解析后 `read` 直接写槽位 | WP-G | 用户态整对象拷贝 0；基准与真机 |
| ZC-2 | 取消 body `Vec` 及其倍增分配；头校验/长度上限；槽位直写；无每响应 64 KiB 块 | WP-G | 内存/缺页基准、RSS 稳定 |
| ZC-3 | 头校验通过后只写槽位，无 body→槽位 memcpy；读取分片 ≤1 MiB 并在 await 间更新哈希，无 4 ms 同步段 | WP-G | tokio poll 延迟与 CPU 基准；对象级调度 |
| ZC-4 | 流式 `Xxh3::update` 与 recv 重叠；release 构建 `target-cpu=x86-64-v3`；移除收完后整对象重读 | WP-G | per-object CPU、perf 采样 |
| ZC-5 | 保持先许可后槽位切片发送，不回退 | WP-G 回归 | PUT 零用户态整行拷贝回归 |
| ZC-6 | 二进制快照/增量 + kvcat 后台增量构建 + 引擎零拷贝解码（含 S3 `snap-latest`） | WP-I | 5.5M 键延迟/内存/无 base64 基准 |
| ZC-7 | packed-key FFI + 栈上 kid + 缓存前缀/指标预计算 + 紧凑 Completion | WP-H | FFI/lookup 微基准、真实 vLLM 指标 |

---

## 2. 分阶段工作包（文件:行、设计、依赖、风险、回滚）

> 阶段可并行开发，但合并顺序固定：WP-A 先合入且 CI 全绿；随后 WP-B/C；再 WP-D/E/F；最后 WP-G/H/I/J/K。每个 WP 必须携带对应测试与文档更新。

### WP-A：真实组件门禁、测试基础设施、CI/构建与清理（最高优先）

**涉及文件**
- `tests/mock_vllm/vllm/v1/kv_offload/base.py`、`tiering/base.py`、`vllm/v1/kv_connector/v1/offloading_connector.py`（路径纠正/迁移）、`tests/mock_vllm/...`
- `tests/support/harness.py`、`tests/conftest.py`、`tests/contract/test_contract_mock.py`、`tests/e2e/test_e2e_mock_vllm.py`、`tests/unit/*`
- `crates/kvs3-mocks3/src/api.rs:123-481`、`rustfs_rules.rs:93-100`、`faults.rs`、`persist.rs`
- 新增 `tests/real/test_vllm_contract.py`、`tests/real/test_real_gate.py`、`scripts/real_gate.sh`、`.github/workflows/ci.yml`（或 GitLab/实际 CI 接线）；`ci/pipeline.yml` 修正
- `Cargo.toml:41-44`、`pyproject.toml:9`、`deploy/docker/Dockerfile:52`、`deploy/docker/build-image.sh:176-178`、`python/kvs3/_native.abi3.so`（`git rm --cached`）
- `benches/run_bench.sh`、`benches/*`

**设计**
1. `mock_vllm` 对齐真实 vLLM 0.35.0：
   - 删除 mock spec 额外注入字段；`OffloadingSpec` 结构改为真实属性路径：`config.parallel.tp_size`、`replicated_layout`、`config.groups[].tokens_per_block`、`blocks_per_chunk`、`config.cache.tokens_per_hash`、`config.cache.prefix_caching_hash_algo`、`config.engine_id`、`worker_kv_bytes_per_block`、`kv_cache_layout`。
   - `primary_kv_view` 改为真实 `memoryview`/numpy 视图对象，支持 `.strides`、`.shape`、`.nbytes`、`ctypes.c_char.from_buffer`；`block_size_bytes` 从 `strides[0]` 推导；mock 必须断言 `isinstance(view, memoryview)` 或真实 numpy buffer。
   - `ReqContext` 按真实 `@dataclass(slots=True)` 语义：`_offload_key_positions`、`get_offload_key_position`、只读 property `num_prompt_tokens`、无 `max_load_tokens`；`TransferJob.materialize()`；`SecondaryTierManager` 构造签名含 `parent_ctx`、`primary_kv_view`、`backpressure_detector`、`access_mode`、`locality`、`enable_kv_events`、`start_background_init`（可配置存在/不存在模拟 v0.35 与 main）。
   - `JobResult` 字段集合区分 v0.35（无 `finished_at`）与 main（有 `finished_at`，monotonic 语义）；`NONE_HASH` 按 `sha256_cbor` 生成，不用全零；连接器模块路径与真实一致。
   - 增加 `tests/contract/test_mock_alignment.py`：若环境安装了真实 `vllm==0.35.0`，逐项 introspect mock 与真实签名/属性/字段集合一致；未安装真实 vllm 时使用反射快照断言，真实 CI 必装 CPU-only vllm 0.35.0 运行。
2. `mocks3` 对齐 RustFS 1.1.0：
   - 独立 SigV4 验证实现（不复用 `kvs3_common::s3::sigv4`，防止客户端同源错误互相掩盖）；解析 `deploy/iam/*.json` 与 `StringLike`/`StringLikeIfExists`、资源 ARN、缺失对象披露规则（无 ListBucket 权限的缺失对象 GET/HEAD 返回 403）。
   - DeleteObjects 支持逐键 Error，按 RustFS legacy 顺序 `Code,Key,Message` 输出；支持 SlowDownRead、NoSuchBucket、空闲断连、挂起/延迟、503/权限注入、条件 PUT `If-None-Match:*` 原子语义。
   - 加载 `deploy/iam` 作为测试账号策略，提供最小权限账号 fixture。
3. 真实组件门禁脚本 `scripts/real_gate.sh`：
   - 模式 `--tier ci`：Docker 启动 RustFS 1.1.0（本地 loopback，测试 1.1.0 admin/etag/durability/lockless 特性与最小权限 IAM）、构建并启动 kvcat、mocks3、CPU-only 真实 vLLM 0.35.0，运行契约/生命周期测试。
   - 模式 `--tier host`：通过 SSH 连接 GPU VM A/B + host245 RustFS 1.0.7，执行第 4.4 节。
   - 输出 JSON 结论与日志，失败非零退出，CI nightly + release 强制。
4. CI/构建：
   - 实际接线 CI（仓库当前 `ci/pipeline.yml` 未被任何平台执行）；删除不存在的 `tests/mocks3`/`tests/perf`/fuzz 目标或补齐；去掉 `|| true`。
   - 从 git 删除 `python/kvs3/_native.abi3.so`，测试从 wheel 导入并断言 `_native.__file__` 位于本次构建产物目录；构建时写入 build-id/commit 到模块可查询字符串。
   - `pyproject.toml` `requires-python=">=3.12"` 与 abi3-py312 一致（或统一降 abi3-py311，二选一并在文档同步，默认选 `>=3.12` 与当前 vLLM 0.35 环境一致）。
   - `.cargo/config.toml`（或 CI/env）设置 release `-C target-cpu=x86-64-v3`；`Cargo.toml` 保持 `opt-level=3`、`lto="thin"`/`fat`、`codegen-units=1`；Docker 构建参数一致；输出 CPU 要求文档。
5. 基准脚手架：`benches/run_bench.sh` 支持 `--gate`，调用第 4.2 节各项基准并比对阈值；结果写入 `benches/results/`（已 gitignore）。

**依赖**：无（最先执行）。
**风险**：真实 vLLM CPU 安装镜像较大、CI 时长；mock 改真实语义后现有单测大量需更新。先以“真实语义镜像 + 兼容旧测试辅助”过渡。
**回滚**：测试/脚本/构建文件独立提交；CI 门禁可按分支开关 `continue-on-error` 仅首周临时观察，但合并前必须恢复强制；删除的 `.so` 可通过 `git revert` 恢复（禁止再提交二进制）。

---

### WP-B：部署工件、IAM 最小权限、鉴权与安全

**涉及文件**
- `deploy/iam/instance-policy.json`、`deploy/iam/kvcat-policy.json`（按桶/模型参数化模板）
- `deploy/rustfs/bucket-init.sh:1-35`、`deploy/rustfs/irq.sh:1-15`、`deploy/kvcat/kvcat.service`、`deploy/kvcat/kvcat.toml`
- `crates/kvs3-kvcat/src/config.rs:55-180,214-240`、`api.rs:44-91`
- `crates/kvs3-engine/src/config.rs:1-150`、`python/kvs3/config.py:14-60,280-500`
- `python/kvs3/request_state.py`、`python/kvs3/gateway/plugin.py`、`python/kvs3/tools/configure.py`、`python/kvs3/tools/lint.py`
- `crates/kvs3-kvcat/src/reconcile.rs:220-276`、`crates/kvs3-engine/src/lib.rs:438-516`
- `docs/install-deploy.md`、`docs/config-reference.md`、`docs/protocol.md`、`docs/ops-runbook.md`、`deploy/README.md`、`deploy/docker/*`、`python/kvs3/tools/warmup.py`

**设计**
1. **IAM/ListBucket（R2-10、R2-12、R2-31）**
   - 两份策略的 `ListBucket` 条件改为 `StringLikeIfExists`：存在 prefix 条件时仍限制 `kv/*`，缺失对象披露检查清空 query 后条件求值为真，缺失对象返回 404。若 RustFS 1.0.7 实测不支持 `StringLikeIfExists`，提供兼容策略变体（去掉 prefix 条件的受限 ListBucket，仅授 `kv-*` 桶）并在 `bucket-init`/部署文档选择；1.1.0 默认用 `StringLikeIfExists`。
   - `kvcat-policy` 资源覆盖：`kvcat-meta/_epoch/*`（Get/Put）、`kvcat-meta/<s3_bucket>/*`（Get/Put/List）、以及对应数据桶 `kv-*/kv/*`、`_ns/*`。实例策略按模型桶最小授权：默认只授自身桶（参数 `${BUCKET}` 生成），并授 `kvcat-meta/*` GetObject；提供 `--fleet` 多桶展开脚本。
   - 参数化 `kvcat_meta_bucket` 与桶名：`deploy/iam/render.sh` 或 `configure iam` 生成具体策略；桶名不写死。
   - mocks3 IAM 契约测试断言上述矩阵：最小权限账号缺失对象 404、错误 prefix LIST 被拒、`_epoch` 可读写、`_ns` 回退 PUT 可用。
2. **bucket-init（R2-13、FACTS 35）**
   - `check_admin` 增加 body 参数；PUT durability 发送 `{"mode":"<mode>"}`，PUT etag 发送 `{"algorithm":"xxh3"}`；GET 回读用 `jq -e` 断言字段值。
   - `kvcat-meta` 在数据桶循环前创建并保持 strict（不调用 durability 修改）；数据桶按 `KVS3_DURABILITY` 设置 file-sync/strict、ETag xxh3；恢复长 TTL Expiration（默认 30 天，作为泄漏兜底，可配置）。
   - `create-bucket` 仅忽略 `BucketAlreadyOwnedByYou`；使用 `mktemp`；显式注入 `AWS_ACCESS_KEY_ID/SECRET`；curl ≥8 检查；shellcheck。
   - RustFS 1.0.7 兼容：先探测 admin endpoint 是否存在（GET bucket-durability 返回 404/405/501 时走兼容降级并记录 warning），不因 1.0.7 缺 admin API 阻断；1.1.0 缺任何一步即失败。
3. **鉴权与配置（R2-24、SE-1、SE-3）**
   - kvcat `Config` 加 `#[serde(default, deny_unknown_fields)]`（或等价自定义解析）；`validate()` 非 insecure 时必须配置 `auth_token(_file)` 与 `admin_token(_file)`，且两者不相等；移除 `admin_token.or(auth_token)` 回退；admin 路由只认 admin token；支持 `admin_listen` 或 `admin_cidrs` 白名单（默认 127.0.0.1 或配置网段）。
   - 生成 token 文档先 `umask 077`；`install-deploy.md` 最小 `kvcat.toml` 补 `auth_token_file`、`admin_token_file`；健康检查/snapshot/retire/flags 示例加 Bearer；默认监听 127.0.0.1；Docker 安装 0600 token 并增加 `configure` 覆盖 `catalog_token_file`/`catalog_meta_bucket`。
   - 引擎配置 `EngineConfig` 加 `deny_unknown_fields`（Python 输出字段与结构测试同步）；`TierConfig` 增加 `allow_unclaimed_writes`、`weights_version_file` 等所有新字段，未知键报错。
4. **数据面完整性（SE-3）**
   - 支持 `kv-mac-v2`：启用 MAC 文件（`KVS3_MAC_KEY_FILE` 0600 或配置）时，PUT 流式计算 keyed-BLAKE3（输入使用长度前缀 `ns|key|len|body`），GET 流式读取槽位时同步计算 BLAKE3 并校验；未启用 MAC 时保持 xxh3 校验并在多租户部署由 lint 强制要求 MAC。
   - 写入/读取 IAM 按实例桶隔离；SigV4 签名缓存 `(date, region, service)` signing key（BD-2）；文档明确不支持 HTTPS、要求受信内网/TLS 代理。
   - `Credentials`/`CredFile` 手写 `Debug` 脱敏；删除文档内网 IP/主机名/默认口令；README 清理凭据文档引用；`bucket-init.sh` 缺少 env 直接报错。
5. **客户端信任边界（SE-2、C-17、I-11）**
   - 默认 `trust_client_hints=false`：忽略客户端 `kv_transfer_params.kvs3`（class/persist/tenant/max_offload_tokens）及顶层 `max_offload_tokens`，使用服务默认 `auto`；仅当配置 `KVS3_GATEWAY_HMAC_KEY` 时验证 `kvs3` 字段 HMAC 签名（网关插件签名），验签通过才采信。单租户可显式 `trust_client_hints=true`。
   - 网关插件：tokenizer 必填（从模型目录/配置加载，禁用 UTF-8 字节默认）；仅内部受信请求（带 admin/internal secret）保留 `prefetch`/`never`；HMAC 签名注入 `kvs3`；文档说明多租户必须部署网关，`configure`/`lint` 检查多租户配置。
   - warmup.py：设置正值 `priority`（如 10），`max_offload_tokens: 0` 放入 `kv_transfer_params`，文档注明 `--scheduling-policy priority`。
6. **irq.sh（R2-36）**：改为按 `/sys/class/net/$NIC/device/msi_irqs` 枚举，写对应队列中断到该 NUMA 节点的 CPU 列表（轮转分配 `/sys/devices/system/node/nodeN/cpulist`），错误显式退出，README 说明 irqbalance 配置。

**依赖**：WP-A（mocks3 IAM/真实门禁）。
**风险**：RustFS 1.0.7 与 1.1.0 IAM 语义差异；先以 mocks3 与 Docker 1.1.0 验证 StringLikeIfExists，再在 host245 1.0.7 实测决定兼容策略。admin 独立监听变更影响部署脚本，需模板同步。
**回滚**：保留旧策略文件 `deploy/iam/compat/one-zero-seven/` 与旧 kvcat.toml 样例；bucket-init 幂等；鉴权强制若导致回滚可临时 `insecure=true`（仅测试），生产禁止。systemd 变更通过 drop-in 回退。

---

### WP-C：kvcat-meta 分区、每模型 kvcat、持久化恢复、epoch 文件

**涉及文件**
- `crates/kvs3-kvcat/src/state.rs:93-140,533-589,630-830,947-1041`
- `crates/kvs3-kvcat/src/snapshot.rs:1-139`、`reconcile.rs:59-276`、`main.rs:85-205`、`config.rs:1-240`、`admin.rs`
- `crates/kvs3-kvcat/src/gc.rs:179-204,304-342`（与 WP-F 协调）
- `deploy/kvcat/*`、`deploy/vllm/*.json`、`python/kvs3/tools/configure.py`、`python/kvs3/tools/lint.py`、`deploy/iam/*`

**设计**
1. **meta 布局版本 v2**（R2-01、R2-10、R2-29）
   - `kvcat_meta_bucket` 内：
     - `_epoch/<s3_bucket>.json`：`{epoch, s3_bucket, model_fp, kvcat_id, generation, weights_version, updated_ms}`。
     - `<s3_bucket>/<kvcat_id>/<ns>/state-latest.zst`、`snap-latest`（以及二进制快照 `snap-latest.bin`）。
     - `<s3_bucket>/<kvcat_id>/_owner.json`：`{kvcat_id, host, pid, last_heartbeat_ms}`（用于启动冲突检测/告警）。
   - 配置增加 `kvcat_id`（默认由 `s3_bucket` 派生，也可显式配置）、`meta_layout`（`v1|v2`，默认 v2，迁移期可切）、`meta_partition` 逻辑。
   - `load_all_persisted` 只列 `<s3_bucket>/<kvcat_id>/`；state 文件内加 `meta_version`, `s3_bucket`, `kvcat_id`，加载时校验不匹配拒绝并计数；`reconcile_all` 只处理本前缀加载/发现的 ns；`persist_all` 只写本 kvcat 曾注册或本桶 ns 且 dirty 的 ns。两个 kvcat 共用 meta 桶不互写、不互 GC。
   - 迁移：启动时若 v2 无状态且检测到旧 v1 键 `kvcat-meta/<ns>/state-latest.zst` 存在，执行只读迁移复制到 v2（保留 v1 不删，`meta_layout=v1` 回滚可继续用）；迁移前校验 state 无归属字段视为本桶；记录 `meta_migrated_ns_total`。写操作在 v2；迁移完成标志 `kvcat-meta/_migration/<s3_bucket>.done`。提供 `kvcat --migrate-meta` 显式命令。
2. **epoch 加载/写入**（R2-01、R2-10、R2-14）
   - `load_epoch` 使用 `_epoch/<s3_bucket>.json`；404 时从已加载 fenced 描述符取最大 epoch 并以新 `generation`（随机 16 hex）首次写入；200 时校验 `s3_bucket/model_fp` 匹配，若文件 epoch 小于已加载描述符最大 `fenced:N` 则取最大值并重写（记录 warning）或拒绝启动（配置 `strict_epoch_monotonic=true` 默认拒绝，测试可选修复）；校验 `generation` 非空。
   - `bump_epoch_persisted` 在锁内先 GET 当前文件校验 epoch 与内存一致（不一致返回 conflict 并告警，不覆盖），再 PUT 新值（含 `weights_version`，支持请求体）；返回 epoch+generation+weights_version。
   - kvcat 启动顺序改为：`load_epoch`（重试）→ `load_all_persisted`（重试）→ bind。加载失败有界退避（1,2,4,8,16,30s，可由 `startup_max_wait_s` 配置）；403/配置错误立即退出并打印 IAM 提示；static 模式 epoch 读取失败可降级（epoch=0 并告警），fenced 模式失败退出。`persisted_load_errors` 指标；加载失败 ns 标记 `blocked_persist=true` 直至成功重新加载。
   - systemd：`RestartSec=5`、`[Unit] StartLimitIntervalSec=0`、`After=rustfs.service`、`Wants=rustfs.service`；kvcat 模板为每模型实例（`kvcat@<model>.service` + `/etc/kvs3/kvcat-<model>.toml`）。
3. **每模型 kvcat 拓扑（R2-31）**
   - `deploy/kvcat/kvcat.toml` 改为模板/生成文件；`configure` 为每个模型生成独立配置：不同 `listen` 端口（7071+）、`s3_bucket=kv-<model>`、`catalog_url` 指本实例、`kvcat_id` 唯一、`bucket_capacity_bytes`/`write_rate`/`share_weight`。
   - vLLM 模板 `dsv3.json`、`llama31-8b.json`、`qwen3-32b.json`、`session-pool.json`、`llama31-70b.json` 的 `catalog_url` 改为每模型端口；`lint --fleet` 校验 `catalog_url` 与 `s3_bucket` 一对一、各 kvcat 容量/速率总和 ≤ 物理资源。
   - 引擎 register 请求新增 `bucket` 与 `endpoints` 字段（`RegisterRequest` 或 descriptor 顶层，不改变 ns_id）；kvcat 比较 `cfg.s3_bucket`，不一致返回 409 `bucket_mismatch`，引擎置配置错误/miss_only 并导出指标/日志。
   - `Namespace` 字段可不加 bucket；由 register 与每模型配置双重保证。
4. **S3 全链路超时/keep-alive（R2-27、C-9、EF-14）**
   - `ObjectStore` 接口/`HttpClient` 支持 per-call `timeout`、`connect_timeout`、`max_body`、连接池大小参数；`HttpClient::new(max_idle_per_host)` 由 `io.connections`/kvcat 配置注入。默认 S3 读/写超时 `s3_timeout_ms=10s`，kvcat 所有调用（load/persist/list/delete/verify）统一套用；重试/退避（幂等 GET/LIST/HEAD 可重试，PUT 谨慎）。
   - TCP keepalive：`socket2` 或 `libc` 设置 `SO_KEEPALIVE`、`TCP_KEEPIDLE=30s`、`TCP_KEEPINTVL=10s`、`TCP_KEEPCNT=3`；连接池按 host 容量 `max_idle_per_host`，超时关闭；静默断连检测 + 安全的一次重试仅对幂等请求，PUT 依据切片可重发（当前已实现一次重发但需完善错误分类）；`io.connections` 真正生效（EF-14）。
   - 退出优雅关闭：`tokio::signal` 捕获退出，停止接收、持久化 dirty ns（带超时），再退出（C-9）。

**依赖**：WP-B（IAM 策略需覆盖新键）。
**风险**：meta 布局切换与旧实例混跑；必须双读与迁移标志；每模型多 kvcat 端口/防火墙/部署脚本需同步；kvcat 与 RustFS 同机，多 kvcat 内存与锁分离需要容量测试。
**回滚**：`meta_layout=v1` 可回退读写旧键（保留旧文件不删）；`kvcat@` 模板可逐模型切回单 kvcat 配置（但需先停止其它桶写入，文档给出步骤）；`_epoch` 新键不影响旧 kvcat 若回滚代码需保留旧 `_epoch.json` 双写窗口（过渡版本双写旧键 1 个 release）。

---

### WP-D：fenced 正确性（两阶段切换、权重版本、栅栏语义）

**涉及文件**
- `crates/kvs3-engine/src/lib.rs:517-565,677-802,889-903,1611-1622,195-209`
- `crates/kvs3-engine/src/kvcat_client.rs:14-179`
- `crates/kvs3-engine/src/config.rs:150-195`、`crates/kvs3-common/src/ns.rs:1-160`
- `python/kvs3/namespace.py`、`python/kvs3/vllm_tier.py:330-405`、`python/kvs3/config.py`
- `crates/kvs3-kvcat/src/state.rs:830-1022`、`admin.rs`、`api.rs`（epoch/admin）
- `deploy/vllm/*.json`、`lint.py`

**设计**
1. **权重版本与 epoch 绑定（R2-28、R2-05，C-3 残留）**
   - kvcat `EpochResponse`/`HeartbeatResponse` 增加 `weights_version: Option<String>`、`generation`；`POST /v1/admin/epoch/bump` 接受 `{"weights_version":"<v>"}`（缺省沿用 epoch 数字字符串，兼容测试）。
   - 引擎配置 `namespace.weights_version_file: Option<PathBuf>`。fenced 模式 lint/engine 启动要求配置该文件路径（`weights_epoch=fenced` 且无版本文件则拒绝启动；测试可开 `allow_epoch_heuristic=true`）。文件由权重加载方/部署脚本在权重真正生效后原子写入版本字符串（写临时文件 rename）。
   - 引擎每 1 s 检查版本文件 mtime/content；内容变化时更新本地 `weights_version`，并设置 `fenced=true`（等待新 epoch 对齐）或记录新版本已就绪。`drain_jobs()` 调用 `fence()` 记录 `fence_generation++`、`fence_observed_epoch`、`fence_observed_version`。
   - 采纳新 epoch E 的条件（全部满足）：
     1. 观察到 `r.epoch > local_epoch`，且处于 fenced；
     2. 本地 `weights_version_file` 内容 == `r.weights_version`（若配置了文件；无文件仅测试模式用 `drain_observed_epoch >= E` 启发式）；
     3. 自上次观察到 E 之后发生过 drain（`fence_generation > generation_at_epoch_first_seen` 或 drain 时观察到的 epoch >= E），防止 sleep 后无关 bump 被采纳；
     4. 两阶段 register+快照成功。
   - 这样：sleep（无权重变化、无新版本文件）后 bump 到新版本 v2 → 本地版本 v1 != v2，永不切换，安全保持 fenced；bump-first 后 reload + 写版本文件 v2 + drain → 允许切换；colocated sleep→权重同步→写版本文件→bump → 切换成功。若权重更新但运维未写版本文件，实例保持 fenced 只 MISS（显式可见，指标 `fenced_bump_pending`），不会污染推理。
   - ns 字段：fenced 的 `weights_epoch = fenced:<E>` 之外加入 `weights_version`（当配置）与 `epoch_generation`（kvcat generation）；`ns_id` 计算排除 `none_hash_fp`（保持 C-15）。引擎 `NsInfo` 维护这些字段并重算 ns。
   - `initial_init`（R2-05）：捕获初始 `fence_generation` 与读到的 epoch/版本；完成 register+snapshot 后仅当期间没有新 `fence()`（generation 未变）且无 drain 栅栏变化、且版本匹配才 `fenced=false`；否则保持 fenced 并等待下一次心跳/版本文件触发。
   - `current_ns_id()`/Python `ns_id`：统一使用引擎实际 ns（R2-17）；每次切换日志打印 old/new ns、epoch、version；导出 `fenced`、`fenced_bump_pending`、`switch_failures`、`weights_version_mismatch` gauge。
2. **两阶段切换（R2-02、C-16）**
   - 状态 `SwitchState { pending: Option<Pending { target_epoch, target_ns, target_version, snapshot }>, retry_at_ms, attempts }`。
   - 心跳看到目标 epoch：若满足条件且未 pending，生成候选 `NsInfo`（临时字段修改在副本上，不写 control），调用 register（带候选 descriptor/ns）→ fetch_snapshot（kvcat 优先，允许同 ns S3 回退；校验 `snap.ns == target_ns`）→ 全部成功后在 control 写锁下原子提交：`control.local_epoch=E`、`ns=target_ns`、`presence = 新 Presence`（清空 adds/removes/own_writes/absent/frontier_counts/report_buf；C-16）、`fenced=false`（仅当 fence_generation 未变）、`drain_fenced=false`、`switch_pending=None`，应用快照与后续 delta 对齐 seq。失败：不改变当前 ns/local_epoch/presence，保持 fenced；设置 pending + 指数退避（250 ms → 5 s，上限 5 s），记录 `switch_attempts`/`switch_failures`，心跳继续正常上报当前（旧）epoch，不把失败实例计入新 ns。
   - 切换期间若有新 bump，以最新 server epoch 为 target 重启 pending。
   - kvcat `heartbeat` 的 epoch_ok 以实例上报 ns 对应的 epoch 判定；确保失败实例不计入新 ns 份额。
3. **KvcatClient 按调用超时（R2-03）**
   - `KvcatClient` 删除固定 `timeout_ms`，新增 `call(method,path,body,timeout_ms)`，各封装：
     - `epoch`: 2000 ms（可重试）
     - `heartbeat`/`delta`: 1000 ms
     - `claim`/`publish`: 1000 ms（与 kvcat 请求处理独立；不再外层无效超时）
     - `release`: 500 ms
     - `register`: 2000 ms
     - `snapshot`: 10 000 ms（流式/二进制，独立总超时）
     - `report`: 1000 ms
   - `HttpClient` 支持 request timeout + connect timeout；超时后关闭连接不复用；删除 lib.rs/put.rs 外层与内部重复且无效的 `timeout(200ms)` 包装。
4. **fenced S3 快照回退（R2-03）**
   - `fetch_snapshot(inner, kvcat, s3, allow_s3_fallback=true)`：fenced 模式下在取得 epoch/ns 后允许读取同一 ns 的 S3 快照（`kvcat-meta/<bucket>/<kvcat_id>/<ns>/snap-latest.bin` / legacy JSON 双读），校验 `snap.ns == target_ns` 与归属，再通过 delta 追至最新；kvcat 可用时优先其二进制快照。
   - 快照不存在（404）时返回空快照（seq=0，filter 空）允许注册空 ns；非 404 错误才失败。410 后回退成功时维护 `catalog_lag_seconds` 真实值（不无条件置 0）。
5. **测试**：fake kvcat / mocks3 注入 register 500、snapshot 503/超时、epoch bump、sleep/drain 序列、weights_version 文件变更、kvcat 重启 epoch 单调、generation 变化、两实例共用 meta/bucket 隔离。真实隔离桶执行“bump→reload→写版本→drain→切换”和“sleep→bump 不切换”。

**依赖**：WP-C（meta 分区与 epoch 文件）、WP-A（测试门禁）。
**风险**：权重版本文件需要部署/训练框架接入；`drain_jobs` 与版本文件时序错误会导致长期 fenced（可通过运维确认写版本文件恢复，不应静默降级）。两阶段切换需保证不阻塞心跳/report 循环。
**回滚**：修复完成后才解除 lint 对 `weights_epoch=fenced` 的拒绝；配置新增字段默认可选，回滚代码不影响 static；若需回滚 fenced 部署，先切回 static 配置重启（清理现场按 runbook），不恢复旧有缺陷代码。

---

### WP-E：调度、读写准入、预算、熔断与背压

**涉及文件**
- `crates/kvs3-engine/src/lib.rs:957-1060,1326-1465,1532-1610`（dispatcher、submit_get/put、drain）
- `crates/kvs3-engine/src/get.rs:1-239`、`put.rs:1-323`、`sched.rs`、`budget.rs`、`breaker.rs:1-180`、`presence.rs`、`config.rs`
- `python/kvs3/policies.py:1-300`、`vllm_tier.py:230-345`、`request_state.py`、`metrics.py`
- `crates/kvs3-kvcat/src/state.rs:700-900`（shares/read_demand）、`shares.rs`、`crates/kvs3-common/src/proto.rs`
- `deploy/vllm/*.json` 背压参数、`docs/config-reference.md`、`dev-docs/kvs3-dev-plan.md`

**设计**
1. **对象级读调度（EF-2、EF-3、R2-18、R2-35）**
   - 移除 `max_active_reads = max_inflight_reads/K_WAY` 作业级上限；保留作业结构用于聚合完成与截止期，但对象作为调度单位：
     - `ReadScheduler` 维护活跃作业列表（每作业下一未发对象索引）与在途对象 Futures（`FuturesUnordered` 或 JoinSet），在途对象总数上限 `io.max_inflight_reads`（默认 32）；不再 `join_all` 锁步。
     - 选择下一个对象：按对象级 SRPT+截止期松弛度（`remaining_bytes / b_share` 与 `deadline - now` 比较；每作业 `remaining_bytes` 随对象完成递减），老化因子保留；从该作业取下一个未发 key。
     - 每个对象有独立 `deadline = min(job.deadline, now+get_timeout_ms)`；截止期到达的对象以 `FAIL_CANCELLED`/`FAIL_TRANSIENT` 结束。排队中的作业/对象由 dispatcher 的 `select!(notify, sleep_until(最早deadline))` 唤醒，过期对象直接 `push_completion(FAIL_CANCELLED)` 不发起 I/O，并区分 `queue_expired_total` 与 `transfer_timeout_total`。
     - 作业失败截断（R2-35）：某对象返回非 OK 时，标记该作业 `cut_pos=min(cut_pos, pos_of_failed)`，停止发该作业所有后续对象（记为 `FAIL_CANCELLED`），已派发的在途对象允许结束；其他作业继续。每批/每对象发起前检查读熔断；熔断打开时排队对象直接 `FAIL_TRANSIENT`。
     - `drain(cancel_queued=true)`：取消所有排队对象/作业；在途对象继续至结束（受对象截止期约束）；等 `active_jobs==0` 再返回（与 SA-1 契约一致）；`close` 同。
     - job active 计数仅用于 drain/统计，不再限制作业数；暴露 `read_queue_objects`、`read_active_objects`、`read_queue_bytes`。
   - 读准入 q（R2-18）：`inflight_read_bytes()` 改为 `inflight_read_bytes + queued_read_bytes + active_remaining_bytes`（或提供 `pending_read_bytes()`），Python `admit` 使用它；读取在队列中的字节也计入预算。
2. **写调度与写饥饿（R2-19、R2-33、EF-6、R2-37、R2-11）**
   - dispatcher 写条件改为：`!q.puts.is_empty() && active_puts < max_active_puts && write_ready()`；不再要求 `q.reads.is_empty()`。当读繁忙时允许写最小份额：每 1 s 至少派发 1 个写作业（若写就绪且令牌/预算允许），或老化：最老排队 PUT 等待超过 `write_age_limit_ms`（默认 500 ms）强制启动一个；保留 `max_active_puts=2*max_inflight_puts`。
   - PUT 截止期从提交时刻计算：`PutJob { submitted, deadline = submitted + put_timeout_ms }`；排队超期直接完成 `FAIL_CANCELLED` 并清理 pending/inflight_write_bytes/presence（不写）；`put_timeout` 默认值按最坏 job 大小与写速率校准（见下）。
   - 写预算（EF-6/R2-33）：
     - `Budget` 写桶容量改为 `max(static_write_rate * write_burst_s, frontier_window_bytes)`（默认 `write_burst_s=4` 或配置）；允许透支 `write_debt_bytes`（默认 = 2 × 典型 cascade 作业字节，配置 `write_burst_bytes`/`write_debt_bytes`）。
     - Python `WritePolicy.plan` 在 L5 不再逐键 `try_take_write_bytes` 截断；在作业开始时对整个 `len(job.keys)*row_bytes` 一次原子 `try_reserve_write_job(job_bytes)`；成功则整作业送入引擎，失败则整作业空计划（原因 `L5_budget`），不产生部分写入/父键空洞。
     - L3：父键缺失时只返回当前作业空计划，不置 `st.store_frontier_ok=False`（删除该状态或仅保留配置关闭）；下一作业在其他实例补齐父键/本实例后续可继续；增加 `store_admission_total{level="L3",decision="drop_parent"}`。
     - 对超过单作业容量/透支上限的超大作业，Python 按请求 `frontier_window_tokens` 拆分为可接受批次？禁止出现空洞：拆分时必须保证前批父键入 pending；若无法，保持整作业丢弃并下个作业在父键存在时继续（L3 不永久闭锁）。补充单测：作业 N 被 L5 drop，作业 N+1 在父键由外部写入后可写；作业 N 完整写入后 N+1 正常写；128 行级 cascade 作业可整体通过。
   - `FAIL_SKIPPED` 与背压（R2-11、I-3）：
     - 定义 `FAIL_SKIPPED=7`（`proto.rs`/engine 常量/Python 映射）。busy/tombstoned/claim 不可用/claim 超时/allow_unclaimed_writes 本地已存在时返回 `FAIL_SKIPPED`（不写入，但不算层错误）；4xx 配置错误、5xx/超时/短路属于真实失败；`CompletionData.ok` 仍表示该键是否已写入；Python store 路径定义 `real_bad = [i for failure not in (FAIL_SKIPPED, FAIL_CANCELLED?)]`；`JobResult.success = not real_bad`；`transfer_bytes` 只含真正写入；`store_skipped_total{reason}`/`put_failures_total{reason}` 指标。
     - claim/publish 使用独立超时（R2-03）；claim 失败时（超时）本作业所有键 best-effort release（R2-08），返回 SKIPPED；`allow_unclaimed_writes=true` 时改用普通桶条件 PUT `If-None-Match:*`，412 视为已存在 SKIPPED，200 写入成功，确保并发安全并仍发布。
     - 写熔断：`run_put_job` 每键前检查 `is_write_ready()` 与写熔断，不满足立即 `FAIL_TRANSIENT`；dispatcher 在写不就绪或熔断打开时批量完成排队 PUT；`put_sem` 超时与 PUT 超时都计入写熔断样本，最小样本按并发度（例如 3 个连续超时或 10 s 内 ≥20 按配置）；PUT 失败指标分类。`pause/sleep` 在存储挂起时最多等待一个 `put_timeout`。
     - 背压水位 I-3：模板 `high_water_s/low_water_s/failure_threshold` 按实测逐作业 p50（含轮询延迟）4 倍标定，或移除自定义背压使用 vLLM 默认；`failure_threshold` 不再因 SKIPPED 触发；文档写明计算依据与实测值。优先不依赖 vLLM 背压丢弃来保护缓存（有 L5/写预算和 SKIPPED 后丢弃率应接近 0）。
   - EF-12：PUT 内对象级并发（受 `put_sem`/`max_inflight_puts` 限制）；每个对象 S3 PUT 成功后立刻记录，整作业完成后先 `push_completion`，再异步 spawn publish（有界队列 + 指数退避 + 分片 ≤500 条/256 KiB，修复 C-8）与 release；publish/release 不再同步阻塞 Completion；若 ns 切换，丢弃旧 ns publish（记录日志/指标）；`pending_publishes` 有上限（条数/字节）超限丢弃并计数（由对账收编，C-8）。
3. **读预算、准入与熔断（EF-4、EF-5、EF-10、R2-22、R2-23）**
   - EF-4：
     - 预算法获取顺序改为先等预算后拿 `get_sem`（或若无许可不占预算）；`Notified` 在检查前注册并 `enable()`，避免丢失通知。
     - EMA 降级修复：空闲窗口不将 EMA 归零为生效值；`ema_initialized` 在窗口字节达到阈值（如 `K_WAY*row_bytes`）后才参与 `min`，否则 `b_share = grant`；EMA 加下限 `max(ema, grant*0.5)` 或按本次对象数完成后再更新；补充空闲后 128 键准入测试。
   - EF-5：
     - `Budget::read_demand_bytes_per_s()` 改为实际需求：`max(queued+inflight+active_remaining bytes / 1s, recent_completed_rate)`，空闲为 0（或极小），并上报 `HeartbeatRequest`。
     - kvcat 共享份额 `weighted_max_min` 改为按 demand 的加权水位分配：每个实例 grant = min(demand_i, max-min share)，总和不超 link；heartbeat 响应增加 `probe_grant_bytes_per_s` = 把本实例 demand 视为 link 时重新水填充得到的最大可获份额；`Budget::b_share()` 取 `max(grant, probe_grant)` 供准入使用（其他实例空闲时可立即拿全链路）；保留 `reachable=false` 回退策略并文档说明。
     - 测试：8 实例仅 1 个有负载时 `read_share_bytes_per_s ≈ link`，70B 模板 2048 token 可准入；全 8 负载均分；权重/demand 变化不超配。
   - EF-10 熔断器重写：
     - 10 s 窗口用固定时间桶（如 100 个 100 ms 桶）与计数器维护样本数/错误数；p99 阈值判定用延迟直方图桶计数（例如 32 个对数桶或围绕 `p99_s` 的计数），不分配、不排序；`n` 样本要求与 p99 下标公式修复（`n>=100` 时要求超过阈值的样本比例 >1%，`n=100` 时 1 个样本不越线；最小样本 20 仅错误率）。
     - `Breaker` 状态原子量镜像供 `read_ready` 无锁读取；`record` 短锁 O(1)；读写熔断分离保留；半开探针结果分开；探针用 ListObjectsV2 保留，`record_probe` 不污染数据窗口。
   - R2-22：`CompletionData` 增加 `submitted_at`/`queue_seconds`；`seconds` = 完成时刻-提交时刻（总时延），新增 `transfer_seconds`；Python `request_seconds` 用总时长并单列 `queue_seconds`；`JobResult.transfer_time` 保持执行时长（vLLM 背压语义）；`load_deadline_total` 递增区分 `queue_expired`/`transfer_timeout`；γ 按逐样本 `actual/t_rec` 的 p99（或按长度分桶比较）调整，健康时允许回升（上限配置默认 1.2 或原 gamma）。
   - R2-23：本地按键负冷却表（独立 absent）：`LocalFailureCache` TTL/config 60–600 s，记录 `Parent`/403/SlowDownRead；命中直接 `FAIL_LOCAL`/`FAIL_TRANSIENT` 不发 GET、不记熔断/不上报；跨 ≥N 分钟多次 SlowDownRead/403 时上报 `suspect` 给 kvcat 复核队列（reason 非直接墓碑）；Python 按 `failures` 分类计数 `load_failures_total{reason}`。`FAIL_LOCAL` 不影响熔断。
   - R2-08：所有退出路径统一在作业结尾释放“已授予但未写成”的键；claim 超时/长度不符 best-effort release 全部键；取消路径在 `continue` 前将 granted 键加入 release；`__invalid_i` 不参与 claim；释放异步不阻塞 Completion。

**依赖**：WP-A（真实 vLLM 背压/调度测试）、WP-C（kvcat 超时）、WP-I 可选（publish 队列改造与 EF-12 协调）。
**风险**：调度重写触及热路径与生命周期；必须保留 drain/close 契约测试；预算/份额改动需与 kvcat 同步发布，避免滚混版本 grant 语义不一致（心跳响应加 `share_version` 协商或双字段过渡）。
**回滚**：调度算法由 `io.scheduler="object"|"legacy"`（默认新）配置切换，模板逐步开启；预算/份额协议 heartbeat 响应保持旧字段兼容旧实例；熔断器/负缓存无持久化，可直接回滚版本；写策略配置字段向后兼容，Python 端回滚为旧配置时引擎默认行为需保持可用（过渡期引擎识别旧字段）。

---

### WP-F：kvcat GC 索引、规模化、状态边界、复核与删除

**涉及文件**
- `crates/kvs3-kvcat/src/state.rs:93-140,179-240,283-330,541-628,630-830`
- `crates/kvs3-kvcat/src/gc.rs:1-365`、`snapshot.rs:1-139`、`reconcile.rs:59-276`、`main.rs:110-205`、`metrics`/`api.rs`
- `crates/kvs3-engine/src/presence.rs:1-140`、`lib.rs:199-209,616-676,803-888,1263-1328`
- `crates/kvs3-kvcat/src/dwpd.rs`、`shares.rs`

**设计**
1. **NsState 索引化（R2-04、R2-20、R2-32、EF-9）**
   - 增加每 ns 增量字段：
     - `present_count`, `tomb_count`, `present_bytes`, `tomb_phys_bytes`, `trash_pending_bytes`（含到期时间队列）、`leaf_heap: BinaryHeap<LeafEntry>`、`tomb_due_heap: BinaryHeap<(due_ms, key)>`、`claims_due_heap`、`frontier_due_heap`。
     - `LeafEntry` 紧凑存储 `(class_order u8, t_access u64, key_id u32, generation u32)`（`key_id` 索引到 `keys_by_id: Vec<Arc<str>>`，`objs` 使用 `Arc<str>` 键或保持 map 提供 `ObjId` 映射；控制内存：6M 叶子约 24–32 B/条，需基准验证；若内存超预算，改按 ns 分区堆并仅活跃 usage>hw 时构建/维护）。
     - 更新点：`insert_present` 增加计数/字节，父节点从叶子变非叶子（惰性跳过）；`tombstone` 减少 present/增加 tomb 字节，父 child_count 减到 0 时立即 push 父到叶子堆（同 tick 可弹出）；`touch/t_access` 更新时 push 新 generation；`purge` 删除对象、计数、释放 key_id、若 `child_count` 归零移除此父索引（无子对象的父计数清理）；`ensure_filter` 不受影响。
     - `gc_tick` 每次只做 O(1) 统计读取与到期索引弹出；不再遍历全部 objs。
   - 淘汰算法（R2-04、R2-32）：
     - `usage > hw` 时启动淘汰锁存 `evicting_to_lw=true`，计算 `target_phys=(usage-lw)*total*ec`（单位统一为物理字节；沿用 `ec` 乘）；`need = target_phys - tomb_phys - trash_pending_bytes`；
     - 从叶子堆弹出一个合法叶子（校验 generation、Present、child_count==0）墓碑；父变叶子立即入堆继续，直到 `need≤0` 或 `usage≤lw`（刷新 usage 每批/每 tick）或本 tick 批次上限（如每批 1000 对象，锁外循环）；**不**因为 usage 跌破 hw 就停，按 lw 目标锁存；
     - 每批 delta：把所有墓碑 key 合并为一个 `Delta`（或按 2000 keys 分条；`append_delta_batch(removes)` 只增一条 Delta，`seq` 加 1）；`purge` 不追加 delta（`purge_no_delta`）；`delta_log_capacity` 用配置，条目数而非 key 数；`delta()` 返回合并后的 remove 列表仍受 `log` 条目上限约束，客户端 410 时由后台快照兜底；
     - 墓碑记录 `tomb_due_heap` 到期（`at_ms+grace_ms`，access 延长期更新时 push 新 due）；到期批按 FIFO/到期弹出，DeleteObjects 每批 ≤1000（保留 Content-MD5、按元素名解析 R2-09）；确认删除后 `purge` 并将 `len*ec` 放入 `trash_pending`（记录当前 usage 基线）；每 tick 用 `statvfs` 回落量冲抵 pending，超过 `trash_max_wait_s`（默认 300 s）强制释放；删除批次后冷却 `delete_cooldown_ms`（默认 5 s）；GC interval 用 `MissedTickBehavior::Delay`；
     - 多 kvcat/容量（C-11）：kvcat 配置增加 `bucket_capacity_bytes`（或 `quota_ratio`），默认按 `total_bytes / 部署桶数` 或显式配置；`usage` 优先用本桶 accounted physical bytes / bucket capacity；statvfs 仅作全局保护（全局 use 接近 ew 时告警/降低写份额，不按全局 usage 替其他桶淘汰）。若 `usage_source=statvfs` 且无法区分多桶，禁止多 kvcat 共用同一卷时使用全局 usage（lint 校验每模型 kvcat 配置与容量之和 ≤ 磁盘），提供 `usage_source=bucket_accounted` 默认。
     - DWPD（C-11）：`write_meter_source=smart_log` 从 `volumes` 解析挂载点→`stat` major:minor→`/sys/dev/block/.../device` 得到真实 nvme 设备；读取失败告警/拒绝启动；每次按实际写字节校准 token bucket；`try_take` 在生产写入路径真实消费（当前 heartbeat 下发 grant 后引擎写速率受限，kvcat 内部按请求大小扣减写桶，超额拒绝/延迟）；多 kvcat 的 `write_static_rate_bytes_s` 总和由 lint 检查 ≤ 预算。
2. **复核队列独立化（R2-07、C-1 残留）**
   - `verify_pending_tombstones` 移出 `gc_tick`，独立 async task：`VecDeque<PendingVerify>` + `HashSet<(ns,key)>` FIFO 去重，容量 `verify_max_queue`；并发 4–8（config `verify_concurrency`），单条 HEAD/GET 超时 1–2 s（config `verify_timeout_ms`），指数退避重试（最多 `verify_max_attempts`），每实例限速（`verify_per_instance_bps`），成功复核键负缓存（`verify_negative_ttl_s=600`），失败入队尾；指标 `verify_confirmed_total`, `verify_rejected_total`, `verify_errors_total`, `verify_queue_dropped_total`。
   - 复核流程：HEAD → 若 404 确认 absent（注意桶不存在/NoSuchBucket 不能确认，需区分 404/403）；若 200 且 reason 是头部类（ns/key/mac 等）：比较 HEAD 的 `x-amz-meta-kv-ns/key/len/xxh3/mac` 与目录/配置，头部不符即确认；只有 reason=xxh3 且头部一致时 GET（或流式 `get_into` discard sink 计算 xxh3，不分配整对象）比对 body；配置 MAC 时校验 `kv-mac`，无 MAC key 时将 mac 原因视为上报方可疑（仅记录，不墓碑）；复核通过的键负缓存并记录；确认墓碑使用 `real_now_ms()` 当前时间，不侵蚀宽限期。
   - 引擎侧：`FAIL_CORRUPT` 比例异常（滑动窗口）置本地 `miss_only`/告警，避免误配置持续轰炸；`verify_enabled=false` 时不再直接墓碑（改为记录日志/指标或拒绝启动），消除 C-1 残留。
3. **前台/后台锁与快照（EF-9、EF-8 依赖 WP-I）**
   - `report()`/`heartbeat()`/`snapshot()` 的全表操作移除：claims/child_count/frontier 通过到期索引/惰性清理；`report` 对 frontier 更新 O(1)；`persist_all` 只序列化 dirty ns；`snapshot` 构建移至 WP-I 后台任务；`metrics.snapshot_build_seconds` 改为直方图/有界环；
   - `api.rs` 的 `/report`/`/publish` 设置 `DefaultBodyLimit`（如 4 MiB）并返回可识别 413；客户端按状态码处理 413 并分片。
4. **命名空间回收（R2-34）**
   - `NsState.last_active_ms` 更新于 register/heartbeat/claim/publish/report/access；`retire` 后或 bump 产生新 ns 时旧 ns 在 `present_count+tomb_count==0` 且无 instance 且超过 `ns_retain_s`（默认 3600 s）后从 namespaces 移除，并删除本桶 meta 前缀下该 ns 的 `state-latest.zst`/`snap-latest*`（带超时/重试）；未知 ns 的 GET snapshot/delta 返回空快照但不 `ensure_ns` 创建条目（写/注册才创建）；调用 `shrink_to_fit` 在大量 purge 后。
5. **DeleteObjects 解析（R2-09）**在 `kvs3-common/src/s3/http1.rs:299-356` 改为元素名状态机，支持 `<Deleted><DeleteMarker>true</DeleteMarker><Key>..</Key>`、`<Error><Code>..</Code><Key>..</Key>`、`NoSuchKey/NoSuchVersion`；单测 fixture 来自 RustFS legacy 顺序与 AWS 顺序；`gc.rs`/`reconcile.rs` 使用 key/code 字段不再位置依赖。
6. **测试/基准**：`crates/kvs3-kvcat` 测试用 MemoryStore 构造 10 万/100 万对象模拟（可配置 `mock_usage_override`），断言：GC tick 不扫全表、单 tick 单 delta、purge 无 delta、热冷链 LRU 正确（参考实现比较）、trash pending 不重复淘汰、ns 回收、state restore 失败不覆盖、多 kvcat 隔离、队列不增长/不泄漏；Docker RustFS 1.1.0 集成测试 DeleteObjects/trash/GC。

**依赖**：WP-A、WP-C（meta 分区/owner）；WP-I（后台快照可并行，但 GC 单 delta 需先定义 delta 格式）。
**风险**：索引内存占用和一致性（所有增删改必须维护索引，单测/属性测试覆盖）；旧 state 载入后需重建索引（从 objs 重建一次，耗时需基准）；GC 行为改变可能影响真实缓存命中，需灰度与可回滚开关 `gc_algorithm=v2|legacy`（默认 v2，灰度先单模型）。
**回滚**：`gc_algorithm=legacy` 切回旧算法（保留旧实现一个 release）；索引可由 objs 重建，不改变持久化字段（或持久化新增字段可忽略）；delta 合并格式兼容旧引擎（仍是 JSON Delta 结构，字段不变，只是 removes 数量增加）；快照双写过渡保证回滚旧引擎可读旧 JSON 快照。

---

### WP-G：GET 零拷贝、流式 Xxh3、HTTP 客户端通用化

**涉及文件**
- `crates/kvs3-common/src/s3/mod.rs:17-110`（`GetObject`/`ObjectStore` 新 API）
- `crates/kvs3-common/src/s3/http1.rs:66-297,362-660`
- `crates/kvs3-common/src/xxh3.rs:1-40`（新增流式 hasher）
- `crates/kvs3-engine/src/get.rs:37-239`、`verify.rs:40-90`、`slots.rs:60-95`、`lib.rs:1532-1610`（drain/close/slot 生命周期）
- `crates/kvs3-mocks3/src/*`（支持 get_into/流式/分片/错误响应）
- `benches/get_path_bench*`、`tests/unit`（Rust）

**设计**
1. **ObjectStore 新接口**
   ```rust
   pub struct FetchInto {
       pub status: u16,
       pub headers: BTreeMap<String, String>,
       pub written: usize,          // status 200 且完整读完时 == expected_len
       pub xxh3: Option<String>,    // 流式 digest（完整读完时）
       pub body: Vec<u8>,           // 仅错误状态的有界错误体（≤64 KiB）
   }
   async fn get_into(&self, bucket: &str, key: &str, dst: &mut [u8], expected_len: usize) -> Result<FetchInto, StoreError>;
   ```
   保留 `get()` 用于小对象/错误/KV cat 非热调用，但内部改用有界 `read_response(max_body)`；`get_into` 不走 `Vec`。
2. **HttpClient 实现（`http1.rs`）**
   - 抽出 `read_head(stream, is_head, max_header=256KiB) -> (status, headers, leftover_buf)`：使用小栈缓冲（如 8 KiB）读头，解析 httparse，拒绝 `transfer-encoding: chunked`、无 Content-Length；对 GET 200：
     - 回调/`request_into` 先检查 `content-length == expected_len` 且 `expected_len == dst.len()`，不等则读取不超过 64 KiB 的错误体（或直接丢弃/关闭连接），返回 `StoreError::LengthMismatch`/`Status`，**不写 dst**；
     - 头校验（由引擎回调/前置 `verify_head`）通过后才开始把 leftover 与后续读取直接写入 `dst[filled..]`；读取时每次 `read` 上限 `min(remaining, 1MiB)`，在同一循环中 `Xxh3::update(&dst[filled-1MiB..filled])`（流式），避免长 poll；如果 leftover > dst 或长度不符错误关闭连接不放回池；
     - 读到 CL 完整且 `filled==expected_len` 返回 `written` + `xxh3`；中途 EOF → `ShortBody` 关闭连接；IO 超时/取消关闭连接并返回错误；
     - 不向连接池放回连接的条件：body 未读完、错误状态未读尽、校验失败、超时/取消、`Connection: close`、chunked。
   - `HttpClient::request` 增加参数 `RequestOptions { connect_timeout, request_timeout, max_body, max_idle_per_host }`；`S3Store::new` 接收配置（连接池上限、默认超时）；连接池按 `max_idle_per_host`（默认来自 `io.connections`，不再硬编码 8）；TCP keepalive（WP-C/EF-14）；写 body 路径保持借用 `&[u8]`（PUT ZC-5）。
   - `read_response` 用于 kvcat/小响应：明确 `max_body` 参数（LIST 8 MiB、snapshot 4 GiB 由流式处理、错误 64 KiB、一般 64 MiB）；`Vec::with_capacity(expected.min(max_body))`，超限直接 `StoreError::TooLarge`；移除 `1<<30` 预留。
3. **引擎 GET 路径**
   - `fetch_one` 改为：
     1. 槽位移交（`region.slot_slice` 或新 `slot_writer(slot)` 返回 `&mut [u8]`，长度 `row_bytes`；确保不 `to_vec`、`write_slot` 不再整段 copy）——新增 `SlotWriter`/`SlotRegion::slot_mut`（unsafe 设计需文档与 `debug_assert`，生命周期绑定 `&self`；drain/close 仍等在途作业后清空 region）。
     2. 调用 `s3.get_into(bucket, obj_key, dst, row_bytes)`；在读取前用响应头做 `verify_head`：status 200、chunked 否、CL==row_bytes、`kv-ns`、`kv-key`、`kv-parent` 与预期；MAC 在头部用 `kv-xxh3` 可先算？流式 MAC 需 body 计算（keyed-BLAKE3）在流中更新；xxh3 使用返回的流式值。
     3. `get_into` 完成后：`verify_tail(headers, xxh3, len, mac)`；失败按原因分类：Len/ShortBody/Chunked/MissingContentLength/IO/timeout → `FAIL_TRANSIENT`，不写槽位发布；Xxh3/Mac/Ns/Key（完整 200 响应内容）→ `FAIL_CORRUPT`/上报（头部类若不完整/长度错不报）；Parent → `FAIL_LOCAL` 不上报；Slot/Local → `FAIL_LOCAL`。
     4. 槽位直写部分写失败/校验失败：该槽位仍需不可见，vLLM 收到 `ok=false` 后 `complete_write(False)` 释放；不再需要写前完整校验保护，但头部失败必须在任何写 dst 前返回（满足“头不符不碰槽位”）。drain/close 不返回直到对象结束；取消发生在读中：future 被 drop 停止读写，读取中连接的取消处理关闭连接；槽位不会再被复用直到 job 完成。
   - `run_get_job` 配合 WP-E 对象级调度改为逐对象提交；无 `join_all`/K_WAY 依赖；`K_WAY` 可保留仅阈值/分段预算（qmax floor）常量不再作为并发单位。
   - `verify.rs` 拆分 `verify_head`（不含 body hash）与 `verify_tail`（xxh3/MAC/len）；保留 `verify_get` 包装函数供旧测试/小对象路径。
4. **Xxh3 流式**
   - `kvs3_common::xxh3::Xxh3Stream` 封装 `xxhash_rust::xxh3::Xxh3`（feature `xxh3` 已启用）；`new/update/digest_hex`；`xxh3_hex` 保留。
   - `target-cpu=x86-64-v3` 在构建环境启用；提供运行期 CPU 检查/文档（不支持 AVX2 的机器使用通用构建并记录降级）。
5. **测试与基准**
   - Rust 单测：分片 TCP 响应（每读 1 字节/64KiB/大块）、Content-Length 不符、短包、chunked、缺 CL、超时取消、错误状态体（404 XML）、连接池不复用错误连接、流式 xxh3 与整段 `xxh3_hex` 一致、`get_into` 不越界、slot 边界/负索引、重复对象并发。
   - mocks3 支持分片/延迟/错误注入；e2e mocks3 测试 `get_into`。
   - 基准：见 4.2；对比“旧 get”与“新 get_into”每对象 CPU、拷贝字节、缺页、GB/s。

**依赖**：WP-A（测试基础设施）、WP-E（对象级调度接口可先并行设计，get_into 独立）；WP-C/EF-14（客户端超时/keepalive 配置）。
**风险**：unsafe 槽位可变借用生命周期；直写失败时槽位部分污染（依赖 vLLM 对失败槽位释放的契约，已有 FACTS 19/事实 22 验证）；取消/背压下的连接泄漏；流式哈希与头校验顺序影响 C-1/C-2 安全语义；需确保头部失败绝不写槽位。
**回滚**：配置/特性开关 `io.get_path="get_into"|"legacy"`（默认先测试后切换）；旧 `S3Store::get` 保留；槽位 `slot_mut` 新增不改旧 API；如出现正确性问题可切回旧路径（但旧路径在本轮仍可工作，性能不达标但安全）。

---

### WP-H：FFI 零拷贝接口与 Python 调度线程开销（ZC-7、EF-11）

**涉及文件**
- `crates/kvs3-engine/src/lib.rs:1102-1324,1326-1519,1466-1482`（PyO3 Engine 方法）
- `crates/kvs3-engine/src/presence.rs:1-140`、`key.rs:27-63`
- `python/kvs3/policies.py`、`request_state.py`、`vllm_tier.py`、`request_state.py`、`metrics.py`、`namespace.py`、`compat.py`
- `tests/unit/test_vllm_tier.py`、`tests/unit/test_policies.py`、`tests/engine/*`

**设计**
1. **统一 packed key 协议**
   - 定义 Rust helper：
     ```rust
     fn parse_packed<'a>(bytes: &'a [u8], offsets: &[u32]) -> Result<Vec<&'a [u8]>, ...>
     ```
     `offsets` 长度 `N+1`（首 0，末 bytes.len()），校验单调、越界、每段长度 ≥5。Python 侧 `KeyPacker.pack(keys)` 返回 `(buf: bytes, offsets: bytes|numpy u32 array)`（一次 `b"".join(keys)` + `array('I')`；对 2048×36 B 约 74 KiB 一次拷贝）。
   - PyO3 新方法（旧方法保留 deprecated 直至 Python 全迁）：
     - `contiguous_present_packed(&self, buf: &[u8], offsets: &[u32], start: usize) -> usize`（使用 `PyBackedBytes`/`PyReadonlyArray1<u32>` 零额外复制；`offsets` 用 `PyReadonlyArray1<u32>` 或 `&[u8]` 小端读取，优先 numpy `uint32` 只读视图）。
     - `submit_get_packed(job, slots: &[i32]/PyReadonlyArray1<i32>, keys_buf, offsets, pos: PyReadonlyArray1<u32>, parents_buf, parent_offsets, prio_bytes, deadline_s, submitted_at)`：Rust 侧一次性把 packed 数据复制为 `Arc<[u8]>` + `Vec<u32>` offsets（每作业 2 次大分配，不再 N 个小 `Vec<u8>`）；Job 结构改为 flat 存储；slot/pos 用紧凑 `Vec`。
     - `submit_put_packed(job, slots, keys_buf, offsets, parents_buf, parent_offsets, pos, class_codes: &[u8], submitted_at)`：`class_codes` 0/1/2，父键以 packed key 传入（空段表示 `-`）；Rust 计算 kid/parent kid/obj key；彻底移除 `meta: &str` JSON 序列化/解析（旧 `parse_put_meta` 删除或仅供兼容测试）。PUT meta 结构 `PutMetaItem { pos, parent_kid, class }` 保持内部。
     - `note_frontier_packed(buf, offsets, req_tag)` 可在需要时；`maybe_present`/`maybe_present_for_write`/`is_absent` 接收单键 `&[u8]` 已借用，内部改为栈格式化 kid。
     - `frontier_count(key: &[u8])` 栈格式化；`mark_absent` 也改 packed/批量。
2. **消除 hex kid 分配**
   - `key.rs` 增加 `kid_hex_into(key: &[u8], out: &mut [u8; 80]) -> Result<&str, KeyError>`（32B hash hex + `-g` + u32，最大约 75 字节；支持任意 block hash 长度按 buffer 容量检查）；presence `HashSet<String>`/HashMap 查找用 `get(&str)`（`Borrow<str>`）不分配；`queue_access`/`queue_absent`/`frontier` 内部仅在写入时分配/复用 String；`key_id_from_offload` 保留用于落盘/日志/协议。
   - 对象键构造 `object_key_from_offload` 每对象一次（非元数据热路径）可保留，但可优化为栈 hex 格式到 String。
3. **Python 侧（EF-11）**
   - `ReqState` 增加 `prefix_cache`：`ordered_keys`、`pos_map`、`prev_map`、`index_map`、`version_key`（比较 `_offload_key_positions` 的 len/最新位置）；`admit` 和 `WritePolicy.plan` 复用，避免每请求/每作业重复排序与 `keys.index` O(P)。
   - `compat.prefix_keys` 修正（与 WP-J C-14 协同：使用 `get_prefix_keys(None)` 若可用，否则按组/位置过滤 `_offload_key_positions`，不包含边界/过期键）；`namespace.parents` 使用缓存 prev_map（按当前 keys 切片）。
   - `metrics.inc`：预计算标签注册表 `LabelKey`（整数或预构建 `(name, tuple)` 常量），提供 `Metrics.inc_pre(key, value)`；删除每调用 dict 构造 + `sorted`；`lookup` 各 decision 使用常量；批量若可行按作业汇总（单块仍常量 O(1)）。
   - `get_finished_jobs`：Completion `ok`/`failures` 在 Rust 侧用 `PyBytes` 1 字节/键或 `memoryview` 暴露（`ok_bytes()`、`failures_bytes()`），Python 一次读取 `ok = c.ok_bytes`，用 `ok[i] == 1` 而不是两次访问 getter 克隆 `Vec<bool>`；`poll` 保持。
   - `vllm_tier` `_count_inflight` O(J) 每次改为维护计数（submit 增/完成减）。
   - `WritePolicy.plan` 直接构造 packed meta 传给 `submit_put_packed`，移除 `json.dumps`/`key_to_kid` 热调用。
   - 所有新接口在 `_native` 旧版本回落（feature detect）或一次性升级 wheel（本轮 release 同步 Python/Rust，测试断言版本）。
4. **测试**
   - Rust 单测：packed 解析边界/空/错误 offsets/超长/非法、slot/pos 长度不等、父键空段；presence 栈 kid 与 String 结果一致。
   - Python：FakeEngine 实现新接口；单测断言 `contiguous_present_packed` 参数类型、prefix cache 命中/失效、metrics 标签一致、Completion 兼容；CI 100% 覆盖。
   - 微基准：2048 键 `contiguous_present` 前后对比、`submit_get`/`submit_put` 前后对比；真实 vLLM 调度线程 py-spy/lookup_sync_delay 指标。

**依赖**：WP-E（调度/Job 结构定义需协调 submit/get 对象化）、WP-A（真实 vLLM 指标与测试）。
**风险**：PyO3 buffer 提取语义在不同版本（0.23）需确认 `PyReadonlyArray` 依赖 numpy feature 不存在，需增加 pyo3 `numpy` feature 或使用 `PyBytes`+`bytes` offsets（可靠、简单）；优先方案：Python 把 offsets 编码为 `bytes`/`array('I').tobytes()`，Rust 借用 `&[u8]` 逐 4 字节解析（零拷贝、无 numpy 依赖）；避免新增 numpy PyO3 依赖。`Completion` 返回类型变更需同步 mock 与所有单测。
**回滚**：新旧 FFI 方法并存一个 release，Python 用配置/探测切换；回滚 wheel 即回退；无持久化格式变化。

---

### WP-I：二进制快照、delta 零拷贝、后台快照与异步 publish（ZC-6、EF-8 残留、EF-12 发布侧、C-8）

**涉及文件**
- `crates/kvs3-common/src/proto.rs:1-220`（Snapshot/Delta/FilterSnapshot 二进制编解码）
- `crates/kvs3-common/src/fuse16.rs:1-220`（raw fingerprint 读写，不经 base64）
- `crates/kvs3-kvcat/src/state.rs:541-628`、`snapshot.rs:1-139`、`main.rs:121-135`、`api.rs:1-280`
- `crates/kvs3-engine/src/kvcat_client.rs:14-179`、`lib.rs:389-413,616-676,803-888`
- `crates/kvs3-kvcat/src/state.rs` delta 日志/快照管理
- `crates/kvs3-common/src/s3/http1.rs`（流式响应/二进制 body 上限）

**设计**
1. **二进制格式（版本化）**
   - `SnapshotBin` 小端格式：
     - magic `b"KVS3SNP1"`（8B）、version u16=1、flags u16、seq u64、built_at_ms u64、keys_count u64、ns_len u16 + ns bytes、filter: kind u8=1、seed u64、segment_length u32、fp_count u32、fingerprint raw little-endian u16 数组（或 zero-copy 可 reinterpret 时对齐处理）、crc32/blake3 checksum 尾部。
     - 编解码提供 `encode_snapshot_bin(&Snapshot, &mut Vec<u8>)`、`decode_snapshot_bin(&[u8]) -> Result<Snapshot, ...>`；引擎解码从 HTTP body 直接解析（避免 serde_json/base64）；filter 的 `fingerprints` 从 `Vec<u16>` 直接构造（仅一次 memcpy 从响应到引擎内存；若 body 借用可进一步 zero-copy `&[u16]`，但生命周期复杂，先保证无 base64/JSON/多次全量拷贝，且临时内存 ≤1×fingerprint）。
     - 旧 JSON `Snapshot` 保留兼容（`snap-latest` 旧键和 `/v1/ns/{ns}/snapshot?format=json`），S3 写 `snap-latest.bin` 同时过渡期写 JSON（可配置 `snapshot_legacy_json=true` 一个 release，之后关闭）。
   - `DeltaBin`：magic `KVS3DLT1` + seq + adds/removes 长度前缀数组（key/xxh3/class/parent 紧凑 bytes），JSON 兼容 `?format=json`；引擎 `delta_loop` 读 `Content-Type` 自动切换；GC 单 delta 可携带大量 removes，压缩/分片（如 >4 MiB 分段响应或 `Content-Encoding: zstd`；客户端支持 zstd 解压流式）。
   - `api.rs`: `/v1/ns/{ns}/snapshot` 默认返回 `application/x-kvs3-snapshot` 二进制；`delta` 默认二进制；保留 JSON query 供调试/兼容旧实例（滚动升级）；响应生成不 `Json` 双重序列化。
2. **kvcat 后台快照（EF-8 残留、R2-21）**
   - 每个 ns 维护 `snapshot_state`: `snapshot_seq`, `snapshot_arc: Option<Arc<SnapshotBin or Snapshot>>`, `building: bool`, `dirty_since_ms`。
   - 独立 `snapshot_builder` task（每 ns 或全局队列）：当 `seq != snapshot_seq` 时构建；构建流程：在读锁下只取必要键引用/复制为 `Arc<str>` 列表或迭代快照（避免长时间锁：先取 `Vec<Arc<str>>` 键列表，锁外排序/Fuse16::build；完成后在写锁下如果 `seq` 未变则放回，否则 compare seq 并允许返回较旧快照 seq 让客户端追 delta；提供条件：`/snapshot` 请求若缓存快照存在，直接返回 `Arc` 序列化（无克隆/排序/base64）；若不存在返回 202/最新已构建快照 + `seq`（引擎从该 seq 追 delta，410 时等待/退避）。客户端超时不再在服务端触发同步重建。构建限频（如每秒最多 N 次/按 seq 合并），构建进度指标 `snapshot_build_seconds`、`snapshot_seq_lag`。
   - 持久化 `persist_all` 复用后台快照 `Arc`，只序列化 dirty ns；`snap-latest.bin` 与 state 写入带 `s3_timeout`、重试；只持久化本桶/本 kvcat ns。
   - `/snapshot` API 处理不再同步调用 `Fuse16::build`；若没有可用快照且 ns 很新，可以返回空/缓存；引擎处理空快照+delta 追平。
3. **引擎快照/增量零拷贝**
   - `KvcatClient::snapshot_bin` 使用流式下载（`HttpClient` 带 max_body 与按调用超时），直接解码到 `Snapshot`；S3 `snap-latest.bin` 同样流式；校验 ns/seq/checksum；失败回退旧 JSON。
   - `delta_loop` 从二进制解析后直接 apply；`apply_add`/`apply_remove` 避免 `key.to_string` 多次：解码器生成 `String` 一次；presence 内部存紧凑 key（参见 ST-1 修复：`Arc<str>` 或 canonical kid bytes），apply 使用 move 而非 clone。
   - `apply_snapshot` 写锁内仅 `retain`/替换 `Presence`：构建新 `Presence` 在锁外（`Presence::from_snapshot` 应用 snapshot 过滤与 removals），然后交换；避免锁内释放百万 String（ST-1）。周期（如 5–30 min 或 |adds|+|removes| 超阈值）重拉快照折叠，或服务端 delta 带基线 seq 让客户端裁剪。
4. **异步 publish/report 与积压（EF-12、C-8）**
   - `put.rs` 完成后先 `push_completion`，把 `PublishBatch { ns, owner, objs }` 送入有界 `publish_queue`（Mutex<VecDeque> + 条件/定时任务）；后台按 ≤500 条或 ≤256 KiB 分片发送，超时/失败指数退避，413 自动分片重试；队列上限（条数/字节，默认按 config）；超限丢弃并计数（由 reconcile 收编）。切换到新 ns 时旧 batch 丢弃并计数。
   - `report_loop`：失败保留缓冲但有上限（每类 ≤1999/可配置）；frontier 失败保留重试或丢弃计数；`pending_publishes` 与 report buffer 长度导出指标；`stats_map`/Python 不导出未定义键（R2-16 同步）。
5. **测试/基准**
   - 二进制编解码 roundtrip/损坏校验/版本未知拒绝/大快照解析峰值内存；与 JSON 结果等价；空快照/过滤一致性；snapshot 构建期间 seq 变化返回旧快照+delta 追平；S3 回退 `.bin`/legacy JSON；慢 kvcat 注入下 `/snapshot` 不阻塞 claim/publish；GC 后快照重建；publish 异步后 Completion 提前（mocks3 延迟 200 ms 测量 vLLM 背压不受影响）。
   - 基准：5.5M 键构建/传输/解码时间与 RSS；`/snapshot` 在持续 publish 下 p99；与旧 JSON 对比。

**依赖**：WP-A、WP-F（GC 单 delta、后台持久化/锁）、WP-D（fenced 快照回退）、WP-G（HttpClient 流式/上限）。
**风险**：二进制格式跨版本兼容；旧实例读取 JSON 回退需保留；快照构建与持久化并发一致（seq 条件）；流式下载中断/大对象内存。
**回滚**：双格式写入（bin + JSON）与 API 内容协商；引擎启动支持新旧；配置 `snapshot_format=json|bin`；回滚旧代码能读 JSON 快照/旧 delta JSON；过渡后一个 release 可关闭 JSON 写（确认全部实例升级）。

---

### WP-J：vLLM 兼容、控制状态、可观测、文档与清理

**涉及文件**
- `python/kvs3/compat.py`、`vllm_tier.py:60-150,330-405`、`namespace.py`、`connector.py`、`policies.py`、`request_state.py`、`tests/mock_vllm/*`
- `crates/kvs3-engine/src/presence.rs`、`lib.rs:1,50-55,297-344,566-888,1466-1519`、`crates/kvs3-engine/src/rdma.rs`、`sched.rs`、`slots.rs`、`crates/kvs3-engine/src/numa.rs`
- `crates/kvs3-kvcat/src/config.rs`、`admin.rs`、`api.rs`、`main.rs`
- `deploy/vllm/*.json`、`docs/*`、`README.md`、`dev-docs/kvs3-dev-plan.md`、`dev-docs/vLLM-KV-FINAL_PLAN.md`、`python/kvs3/tools/*`、`crates/kvs3-common/src/s3/sigv4.rs`
- `tests/unit/*`（新增覆盖）

**设计**
1. **vLLM main 兼容（I-1、I-2）**
   - `I-1`：`if not compat.HAS_BG_INIT_HOOK or not getattr(offloading_spec, "async_init", False): self.start_background_init()`；保留 `_bg_started` 幂等；增加模拟 main + async_init=False/True 单测和真实 main 快照契约测试。
   - `I-2`：`vllm_tier.get_finished_jobs` 中若 `JobResult` 有 `finished_at` 字段，将其传为 `time.monotonic() - (time.time() - c.finished_at)`（或 `None` 若字段允许）；增加时钟域微秒测试（断言数值在 monotonic 秒附近，不是 Unix 秒）；真实 main 管理器驱动背压测试。
2. **vLLM 0.35 属性/实例/连接器（I-4、I-5、I-6、I-11）**
   - `I-4`：读取 `spec.config.parallel.tp_size`、`spec.replicated_layout`；`tokens_per_chunk` 从 `config.groups` 的 `tokens_per_block × blocks_per_chunk` 唯一推导（多值则配置拒绝并日志）；backpressure 只从 `EMABackpressureDetector` 公有属性/配置读取，不猜私有 `_high/_low`；TierConfig 增加显式覆盖字段 `tp_size`、`instance_id` 等并同步 mock/docs。
   - `I-5`：`instance_id` 取 `spec.config.engine_id`（若无则主机名+pid+uuid 配置 override），启动日志打印；kvcat 新增 `GET /v1/admin/instances` 列表（admin 鉴权），实例 TTL 清理；文档/runbook 使用实例 ID 开关。
   - `I-6`：`connector.py` 导入改为 `vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector`；`likely_cold_hit` 按 `hashes_per_chunk`/group 构造真实 `OffloadKey`；单元测试用真实 block hash 序列；CI 真实 vllm 0.35 导入 smoke。
   - `I-11`：warmup.py（WP-B 同步）priority/max_offload_tokens 修正；集成测试验证 `priority` 与 `kv_transfer_params` 位置。
3. **控制状态与内存（ST-1、ST-2、SA-3）**
   - ST-1：`Presence` 的 `adds/removes/own_writes` 增加容量/定期压缩（每 5–30 min 或条数阈值触发重拉快照/本地重建 filter 锁外替换）；key 用紧凑 `Arc<str>`/kid bytes 降内存、哈希用 ahash/FxHash（注意攻击面，内部键可接受；若保留 SipHash 需控制大小）；`frontier_counts` 加 TTL（与 kvcat 6 h 对齐）与容量上限 LRU；导出各表长度到 `stats_map`/指标；`apply_snapshot` 锁外构造新结构后交换。
   - ST-2：kvcat claims TTL 索引清理、不持久化 claims（`#[serde(skip)]` 或加载时丢弃过期）；child_count 归零删除；instances 过期清理（已有 300 s 需测试并保持）；`snapshot_build_seconds` 改直方图；`ensure_ns` 只读不创建未知 ns（与 R2-34 协调）；`__invalid_i` 不 claim。
   - SA-3：移除 PyO3/任务中直接 `unwrap()` 锁毒化路径（`catch_unwind` 或在锁毒化时恢复/返回错误）；FFI 方法捕获 panic 转为 Python 异常；任务 detached 统一 JoinSet/退出等待；`await_releases` 真实等待 release token（若保留 token 机制）；`SlotRegion` 不 Clone（私有/受控），`slot_slice` 改为明确 unsafe 内部 API；`start` 校验 region 长度与 rows 溢出；close 加日志/超时告警。
   - ST-4：删除未引用 RDMA 占位或将 `rdma.rs` 标注 `#[cfg(feature="rdma")]` 并文档明确未实现；移除 crate 级 `#![allow(dead_code)]`；`release_token` 若未使用移除或实现 deferred_release 契约文档；确保 clippy 暴露无死代码。
   - C-14：检测多组/滑窗模型：`len(config.groups)>1` 或任一 `sliding_window_size_in_chunks` 非空时按配置进入 `unsupported_layout` → `miss_only`/拒绝启动并告警（v1 范围）；`prefix_keys` 过滤边界/过期键（仅 group 关键、位置为 chunk 对齐倍数，参考 vLLM 规则）；verify Parent 不匹配只 `FAIL_LOCAL`（已有），并确保不触发 L3 永久闭锁；补充多组滑窗测试。
   - C-13/C-15 回归：none_hash 校验与 ns_id 排除测试保留，R2-06 修复后增加合法变更测试。
4. **可观测性（R2-16、R2-22、R2-26）**
   - `metrics.py` 定义与真实 stats 导出：`breaker_write_state`、`fenced`、`miss_only`、`ready`、`switch_pending`、`get_bytes_userspace_copied`、`read_queue_objects`、`put_queue_seconds`、`verify_*`、`gc_tombstoned/purged`、`snapshot_seq_lag`、`persisted_load_errors`、`store_skipped_total`、`put_failures_total`、`lookup_sync_delay`（若 vLLM 提供则接）。
   - `stats_map` 所有键都在定义表中，单测断言真实 `OffloadingConnectorStats` 路径不丢键。
   - `FAIL_SKIPPED` 等失败码文档化；Completion 失败分类指标。
5. **文档与配置彻底同步（R2-26、ST-3、SE-5）**
   - 逐条修复报告列出的文档漂移：最小 kvcat.toml、默认监听、Bearer 示例、config-reference 完整项（catalog_token_file、catalog_meta_bucket、allow_unclaimed_writes、weights_version_file、新 IAM、GC 新配置）、protocol.md（/v1/epoch、claim/release、admin instances、二进制快照/格式）、ops-runbook（LIST 探针、实例 ID、403 诊断、GC/trash）、Docker 手册 token 安装与 configure 选项、README 权限真实描述、requires-python、对账语义、报错文案 `http://`。
   - 更新 `dev-docs/kvs3-dev-plan.md:2060-2065` 与 `dev-docs/vLLM-KV-FINAL_PLAN.md:1104-1111` 以及整改记录：更正 EF-6/EF-10/EF-4/allow_unclaimed_writes/admin token 等错误陈述，并标注本轮计划覆盖；文档中内网 IP/主机名/默认口令全部占位符化（SE-5）。
   - `lint`/configure 新增校验：多租户是否启用网关/HMAC、MAC 是否开启、每模型 kvcat 对应关系、fenced 是否配置 weights_version_file、`max_pending_bytes>0`、未知配置键、IAM 模板与桶匹配。
6. **配置/死代码清理（ST-3、EF-13）**
   - `io.connections` 传入 HTTP 客户端连接池（WP-C/G）；
   - `prefix_closed` 真正作为 L3 开关（默认 true；false 时允许无父写入? 需定义：false 允许 L3 缺父跳过不完整前缀但绝不破坏安全；文档明确）；
   - `io.cpu_list` 绑核：仅 kvs3-io worker，解析允许 cpuset 交集，`sched_setaffinity` 失败返回错误/告警并导出指标，不静默；补充 taskset 测试；
   - `EngineConfig` 与 `kvcat Config` 未知键拒绝；
   - 移除/实现无用字段与 `MemoryStore`/test-support feature 分离（避免生产 cdylib 混入）；
   - `python/kvs3/_native.abi3.so` 不跟踪、测试加载当前构建（WP-A 同步）。

**依赖**：WP-A 的 mock/真实 vLLM 契约、WP-B 配置/安全、WP-E 接口、WP-H Completion 类型。
**风险**：真实 vLLM main 与 0.35 双版本兼容分支；属性/时钟/连接器需真实 CI 双版本矩阵；文档量大且需要代码同步校验。
**回滚**：兼容分支按 `HAS_*` 特性探测，回滚 wheel 即可；配置未知键加严可能拒绝旧配置，文档/模板同步后不保留未知键；RDMA 删除若影响外部引用可恢复特性分支。

---

### WP-K：基准体系、真机验收与发布收口

**涉及文件**：新增 `crates/kvs3-bench` 或 `benches/` 二进制/脚本、`benches/run_bench.sh`、`scripts/real_gate.sh`、`tests/real/*`、`docs/ops-runbook.md` 验收记录、`dev-docs/` 整改记录/报告响应。

**设计**：
- 统一基准输出 JSON 与阈值检查；统一真实机步骤脚本（可断点/幂等/隔离桶）；产出最终验收报告（逐项 R2/旧编号/工程债/zero-copy 证据）。含性能基线、正确性、故障注入、IAM、fenced、GC、drain/close、memoryview、A/B 冷读一致性。
- 见第 4 节详细内容。

**依赖**：全部 WP。
**回滚**：只读/隔离桶测试不改生产数据；脚本本身可回滚；隔离桶/测试 kvcat 清理。

---

## 3. 关键设计决策（详细）

### 3.1 GET `get_into` / 流式 Xxh3（ZC-1/2/3/4、R2-25、ZC-3/SE-3）

1. **头与 body 分离**：`HttpClient::read_head` 仅解析响应头，保留最多 8 KiB 已读字节（若一次 `read` 超出头尾，多余部分为 body 前缀）。对 `get_into`，先由引擎 `verify_head` 检查：
   - `status == 200`；无 `transfer-encoding: chunked`；`content-length` 可解析且 `== row_bytes`、`row_bytes <= dst.len()`；
   - `x-amz-meta-kv-ns == 当前 ns`、`x-amz-meta-kv-key == 期望 kid`、`x-amz-meta-kv-parent == 期望 parent(- 或 kid)`；
   - 若启用 MAC v2，先在头里取 `kv-mac-v2`/`kv-mac`，头部不做 body 计算；头部不符（ns/key/parent）按现有原因分类。
   任何头校验失败：不写 dst，关闭连接（错误响应/不完整不池化）；返回对应错误。长度/编码/短包分类为 `FAIL_TRANSIENT` 且不报 absent/corrupt（C-1/C-2 安全语义保持）；完整 200 body 读取后 Xxh3/MAC 不符才报 corrupt（完整响应内容校验失败）。
2. **流式读取**：
   - 把 leftover（若存在）在头校验通过后复制进 `dst[..leftover]`（≤8 KiB）并更新 hasher；之后循环 `let n = stream.read(&mut dst[filled..filled + min(remaining, 1 MiB)]).await?`；每读一块 `hasher.update(&dst[filled..filled+n])`；`filled += n`。
   - 读完 `remaining==0`：返回 `written=row_bytes` + `hasher.digest_hex()`。若 `read` 返回 0 提前：`ShortBody`，返回 `FAIL_TRANSIENT`；future 取消由调用方 `select!`/对象调度处理，连接丢弃。
   - 不分配 64 KiB chunk、不分配 body Vec；初始 `Vec` 只用于错误小响应（上限 64 KiB）。
3. **槽位写入与失败语义**：
   - `SlotRegion::slot_mut(slot) -> Result<&mut [u8], SlotError>` 返回整行可变切片；`fetch_one` 在头校验前只检查 slot 范围，不取可变引用；头校验通过后取 `dst`，调用 `get_into`。
   - 失败路径：若头校验失败，槽位未被触碰；若读取/校验失败，槽位可能部分被写，但作业结果 `ok=false`，vLLM `complete_write(False)` 释放该槽位，且该 job 在完成前不会被 drain/close 返回/复用（SA-1/SA-2 已保证）；这与“失败槽位不可见”契约一致（FACTS 19/22）。
   - 成功路径：`verify_tail` 全部通过后才返回 `FAIL_OK`；槽位数据完整且 xxh3/MAC 已校验。
4. **构建 SIMD**：`.cargo/config.toml`:
   ```toml
   [build]
   rustflags = ["-C", "target-cpu=x86-64-v3"]
   ```
   仅 x86_64 Linux；CI/发布镜像固定；README 说明 AVX2 要求，非 AVX2 机器构建覆盖 `RUSTFLAGS="-C target-cpu=x86-64"` 并基准降级记录。`xxhash-rust` 的 Xxh3 流式 API 在 `xxh3` feature 下可用；如版本不支持，锁定/升级至支持流式的版本或封装 `Xxh3` 增量状态。
5. **R2-25 通用上限**：
   - `read_response(stream, is_head, max_body: usize)`：`expected` 若 >max_body 立即返回 `StoreError::TooLarge`，不分配不读；`get`/`head` 小响应 `max_body=64 KiB`；LIST `8 MiB`；snapshot 走 WP-I 流式分段/专用上限（如 `256 MiB` 或按对象长度校验）；kvcat 响应按调用设限。删除 `min(1<<30)`。
6. **连接复用**：只有正确读完响应且未要求关闭的连接才进池；池大小可配置；错误/取消/超时连接丢弃；HTTP/1.1 keep-alive 保持。
7. **测试**：见 WP-G。

### 3.2 FFI 零拷贝接口（ZC-7、EF-11）

- **键表示**：保持 Python `bytes` OffloadKey（32B hash + 4B group = 36B 通常）。Python 端 `key_pack(keys) -> KeyPack(buf: bytes, offsets: bytes)`：`buf = b"".join(keys)`，`offsets = array.array("I", cumulative).tobytes()`（4 字节小端；N+1 个）。Rust `PyReadonly` 提取 `buf: &[u8]`、`offsets: &[u8]`（PyO3 对 `PyBytes`/`memoryview` 可零拷贝借用）；解析 offsets 时用栈/迭代不分配 `Vec<&[u8]>`（需要迭代器对象 `PackedKeys<'a>`）。
- **Job 存储**：`GetJob` 存 `keys_flat: Arc<[u8]>` + `offsets: Box<[u32]>` + `parents_flat` + `parent_offsets`；`PutJob` 存 `keys_flat/offsets`、`parents_flat/offsets`、`pos: Box<[u32]>`、`classes: Box<[u8]>`；`Slots: Box<[i32]>`。一次大块复制 + 少量分配；不再 `Vec<Vec<u8>>`。`GetJob` 的 keys 迭代通过 `PackedKeys::get(i)` 返回 `&[u8]`（用于 `key_id`/object key，可栈格式化）。
- **缺点与约束**：必须在 Python 构造 job 时生成 packed（一次 O(N) join）；2048×36=74KB 拷贝约 5 µs，可接受，相比原 0.6–1.4 ms 和 74k PyLong 转换。`contiguous_present_packed` 不复制 Rust Job，只在锁内迭代 borrow；返回 count。
- **presence/kid**：`kid_hex_into(&[u8], &mut [u8; 80]) -> Result<&str>` 将 block hash hex 用 `hex::encode_to_slice`（或自定义查表）写入栈；format `-g{}` 用 itoa/`write!` 到栈；HashSet/HashMap `get(kid_str)` 不分配。写入新键/报告时仍构造 String（对象完成一次），但查找/判断零分配。
- **Python**：
  - `ReqState` 加 `prefix_view` 缓存（ordered keys bytes list、index map、prev_map、version）。`compat.prefix_keys` 依据 `ctx.get_prefix_keys(None)`（真实 main）或 `_offload_key_positions` 过滤并按位置排序；缓存失效条件：位置字典长度/最大位置变化或显式 `invalidate`。
  - `policies.ReadPolicy.admit` 使用缓存 `index_map` 直接取 idx，不 `keys.index`；`WritePolicy.plan` 使用缓存 `prev_map/pos_map`，不再每作业排序两次；生成 `KeyPack` 与 `class_codes`、pos 数组直接传新接口。
  - 指标：`Metrics` 增加预定义 `LabelKey` 常量（`LABEL_LOOKUP_HIT` 等），`inc_pre` 仅一次 dict 查；`vllm_tier.lookup` 路径用整数 decision id 映射常量。
  - `Completion`：Rust PyO3 返回 `ok_bytes: Py<PyBytes>`、`failures: Py<PyBytes>`（各 1 字节/键），`job_id/bytes/seconds/queue_seconds/finished_at/release_token`；Python `get_finished_jobs` 读取一次字节并 `for i, b in enumerate(ok_bytes)`，用索引避免复制。`poll()` 每次构造 Completion 的 `PyBytes` 一次。
  - 兼容：旧测试 FakeEngine 适配新方法；保留 `submit_get`/`submit_put` Python 封装内部调用新 FFI 新协议；旧 FFI 方法在 Rust 保留一个 release 并标记测试用，不再由热路径调用。

### 3.3 二进制快照与增量（ZC-6、EF-8 残留）

- 规范：见 WP-I 的 `KVS3SNP1`/`KVS3DLT1`；固定小端，长度前缀，尾部 BLAKE3/crc32 校验；未知版本拒绝（不静默）。
- 提供 `proto_snap.rs` / `proto_delta.rs`？ 新建 `crates/kvs3-common/src/binproto.rs` 统一 encode/decode，Rust/Python 不解析二进制（Python 不涉及）。
- **kvcat 快照服务**：
  - `StateSnapshotCache` 每 ns `{seq, bytes: Arc<[u8]>, built_at, dirty}`；后台任务每 200–500 ms 扫描 dirty ns（有界队列）构建；构建分两阶段：锁下拷贝 `Vec<Arc<str>>` 键（如 5.5M × 16B ≈ 88MB，比旧 String 拷贝 0.45–0.6 GB 少一个量级；进一步可用增量 filter 但首版可接受），锁外排序/build Fuse16/encode bin；写锁下仅当 `seq` 未变替换缓存；若变了，仍可将旧 seq 的结果保留并让请求从该 seq deltas 追平（或丢弃重试，但**绝不**在读锁下同步构建）；构建失败计数告警。
  - `/v1/ns/{ns}/snapshot`：读锁取 `Arc<[u8]>` 直接响应 `application/octet-stream`（axum `Body::from_bytes` 不复制/只一次响应缓冲），带 `x-kvs3-seq`。若缓存不存在（刚启动/空 ns）返回空快照 seq=0 或等待后台 ≤配置时间；客户端用 delta 追。
  - 持久化 `snap-latest.bin` 用 `Arc` 直接 PUT；过渡期同时写/读 legacy JSON（`snapshot_legacy_compat=true`）。
- **增量**：`state.delta` 返回二进制编码；构建时只编码 `final_state` 合并后的结果，不克隆 ObjMeta 多次（读取引用→编码一次）；大 remove 列表按页（如每 4 MiB 或 5000 keys）返回 `truncated`/`next_seq` 让客户端继续请求？更简单写 `Delta` 单一数组，HTTP body 上限 64 MiB；GC 每 tick 单 delta 2000 keys ≈ 134 KiB 安全。若单批超大分多个 delta 条目，仍远小于 8000；`delta_log_capacity` 条目配置。
- **引擎解码**：`decode_snapshot_bin(&[u8])` 返回 `Snapshot`，filter 从原始 bytes 直接转 `Vec<u16>`（一次拷贝）；`Presence::from_snapshot` 直接构建（锁外）；`delta` 解码成 owned `Delta`（key String 一次分配），应用时 move。
- **验收基准**：5.5M 键快照构建：读锁持有 <1 ms（仅键引用拷贝/Arc 交换），构建期间 claim/publish p99 < 50 ms；`/snapshot` 响应内存峰值 ≤1×二进制快照（不再 base64/JSON 多份）；引擎加载 RSS 增量下降 ≥50%；snapshot 下载/解码 CPU ≤旧 JSON 的 1/3。

### 3.4 GC 索引、单 delta、purge 不追加、trash 回收（R2-04/20/21/32/27）

- **状态结构**（建议）：
  ```rust
  struct NsState {
      objs: HashMap<Arc<str>, Obj>,
      key_ids: Vec<Arc<str>>, // Obj.key_id 索引或 key 存 String 并另建堆 Arc<str>
      present_count: u64, tomb_count: u64,
      present_bytes: u64, tomb_phys_bytes: f64,
      leaf_heap: BinaryHeap<Reverse<Leaf>>, // (class_order, t_access, key_id, gen)
      tomb_due: BinaryHeap<Reverse<(u64, u32)>>,
      trash_pending: VecDeque<TrashEntry>,
      seq: u64, log: VecDeque<Delta>,
      ...
  }
  ```
  每次变更通过 `NsState` 方法集中维护（`insert_present`, `touch`, `tombstone`, `purge`, `child_count` 修改），单测用属性测试/随机操作对比简单参考计数。
- **LRU 语义恢复**：叶子堆按 `(class.order, t_access, key)`（与旧 `sort_by` 相同 key 顺序）；墓碑后父节点若 `child_count==0` 立即入堆，且 `t_access` 用父自身最后访问时间（不是子时间）；同 tick 可继续弹出直到满足 `need`。对齐参考实现测试：构造冷热链，断言热数据被墓碑数为 0（与旧重扫参考相同）。
- **锁策略**：GC 用独立 task 与 `Mutex<GcState>` 串行；每批最多 `gc_batch_max`（1000 对象）在写锁内墓碑并更新计数/索引/append_delta_batch；锁外 sleep/等待/读取 usage；不读锁全表扫描；stats 读 O(1) 原子/锁内字段；`retain` 改到期堆弹出，不每 tick 遍历。
- **Delta 行为**：`tombstone_batch(keys)` 只调用一次 `append_delta(adds=[], removes=keys)`，`seq+=1`，`log` 上限 `cfg.delta_log_capacity`；`purge` 不调用 `append_delta`（参数/方法拆分 `purge_silent`）；GC 删除确认后 `purge_silent`。`delta()` 对 since 合并仍有效；`oldest`/410 逻辑用条目 seq；客户端 410 后由二进制快照+后续 delta 追平，不再 410 风暴。
- **Trash 回收（R2-32）**：`trash_pending` 每项 `{bytes_phys, added_at_ms, baseline_usage}`；每 tick 计算 `drop = prev_usage.saturating_sub(usage)` 与 `expected = pending bytes/total` 比例；从队首消耗 `drop*total` 字节或超时 `trash_max_wait_s` 释放；只要 pending 未消费，`need = target - tomb_phys - pending_remaining`；删除批后冷却 `delete_cooldown_ms`；GC interval `Delay`；指标 `trash_pending_bytes`/`trash_wait_seconds`。
- **GC 退出/故障**：DeleteObjects 错误重试/保留墓碑下一 tick；`usage` 连续 N 轮墓碑大而 statvfs 不降（桶错/外部问题）时停止淘汰并告警（R2-31 保护）。

### 3.5 fenced 两阶段与 epoch/权重版本（R2-01/02/03/05/17/28）

见 WP-D 设计；补充状态机：
```
FencedState {
  local_epoch: u64,
  current_ns: String,
  observed_server_epoch: u64,
  observed_server_version: Option<String>,
  fence_generation: u64,
  drain_generation_at_epoch: u64,
  weights_version_local: Option<String>,
  pending: Option<SwitchAttempt { target_epoch, target_version, target_ns, snapshot_seq }>,
  retry_at: Instant,
}
```
- `fence()`（由 `drain_jobs()` 调用）：`fence_generation+=1`; `drain_epoch_at_fence = observed_server_epoch`; `fenced=true`; `drain_fenced=true`；记录 `drain_generation_at_epoch[epoch] = fence_generation`（或简单存 `last_drain_generation` 与 `epoch_seen_generation` 映射）。
- 心跳每 1 s：
  - 收到 `r.epoch, r.weights_version, r.generation`。
  - 如果 `r.epoch > local_epoch && !pending && can_switch(r)` → 创建 pending 并立即尝试（不先改 control）。
  - `can_switch(r)`：若配置 `weights_version_file`：`local_weights_version == Some(r.weights_version)` 且 `fence_generation > epoch_seen_at_drain_or ...` 的语义实现为 `last_drain_generation > epoch_observed_generation_before_bump`? 更简单可执行规则：记录 `drained_since_epoch_seen: bool`：每当 `observed_server_epoch` 改变（从旧值到新值）重置 `drained_after_new_epoch = false`；`fence()` 设置 `drained_after_new_epoch = true`（或累加计数）；`can_switch` 要求 `drained_after_new_epoch && local_weights_version == r.weights_version`。若文件未配置（测试模式）：要求 `fence()` 发生在观察到 `r.epoch` 之后（即 `epoch_seen_before_drain == r.epoch`）。
  - 注意对于“drain 在 bump 后、轮询前观察到”的时序：心跳在 bump 后先看到 `r.epoch>local_epoch` 但未 drain → 置 fenced 并更新 `observed_server_epoch=r.epoch`、`drained_after_new_epoch=false`；随后 reload 调 drain → `fence()` 置 `drained_after_new_epoch=true`；下个心跳切换成功。sleep 无 bump：观察到 epoch 未变，drain 置 true；之后 bump：观察到新 epoch 重置 `drained_after_new_epoch=false`，不切换 → 安全。
  - colocated sleep→sync weights→写版本文件→bump：观察到新 epoch 重置 drain=false，但版本文件更新发生在 bump 前；此时无 drain after new epoch → 不会切。需定义：`fence()` 在 sleep 时发生于旧 epoch，若随后写版本文件再 bump，如何切换？可允许 `weights_version_file` 变更被视为 confirm：当本地版本文件变化为 v 后，记录 `version_confirmed_at_ms`；若 `r.weights_version==v` 且 `r.epoch > local_epoch` 且（`drained_after_new_epoch` 或 `version_confirmed_after_epoch_seen`）→ 切换？但 sleep 后写版本文件只在权重加载时发生，因此“写版本文件”本身就是权重已加载的确认，无需额外 drain 条件：只要本地版本==r.weights_version 且该版本文件已在本地确认，且该 epoch 对应版本未被本地拒绝过，即可允许在 fenced 状态下切换（drain 已由 sleep/reset 发生；版本文件变更是权重生效证明）。关键安全：sleep 无新版本 → 本地版本不变，bump 若只改 epoch 但 weights_version 相同？kvcat bump 缺省 weights_version = epoch 字符串，会不同，不切换；运维必须写版本文件才切换。若运维 bump 后忘记写版本文件，保持 fenced（安全），写文件后自动切换（可能权重尚未真正加载？运维约定写文件即确认）。因此规则简化为：**fenced 配置要求 weights_version_file；只有 `local_weights_version == r.weights_version` 且（`drain` 已发生/处于 fenced）才切换**；`drain_fenced` 不再单独允许，版本文件是权威确认。无文件测试模式保留 epoch+drain 启发式。
  - 两阶段成功后：更新 `local_epoch/target_ns/local_weights_version`，清 `pending`、`drained_after_new_epoch=false`？保留版本/epoch；`fenced=false`。
  - `initial_init`：读取 epoch+version+generation，计算 ns；若版本文件不匹配则保持 fenced 等文件；register+snapshot 成功后同样检查期间没有 `fence()`/版本变化，否则保持 fenced。
- **kvcat epoch 记录**：见 WP-C；`generation` 随机且随记录持久化；若 epoch 文件丢失/重建，新 generation 改变 ns 字段，杜绝旧 ns 复用；加载 epoch 小于已有描述符最大 fenced epoch 时拒绝/修复。
- **ns 字段**：`weights_epoch=fenced:E`、`epoch_generation=<gen>`（仅 fenced 配置时加）、`weights_version=<v>`（仅配置版本文件时加）；`ns_id` 排除 `none_hash_fp`（C-15 回归）。变更 ns 字段会使旧缓存 namespaces 失效，作为版本升级预期（文档/迁移说明）。

### 3.6 kvcat-meta 隔离、每模型 kvcat、持久化恢复（R2-29/30/31/34、R2-10/12/14）

- 键前缀：`kvcat-meta/_epoch/<bucket>.json`、`kvcat-meta/<bucket>/<kvcat_id>/<ns>/state-latest.zst|snap-latest[.bin]`、`kvcat-meta/<bucket>/<kvcat_id>/_owner.json`；`list_persisted_namespaces` 严格本前缀；`state` 内嵌 `bucket/kvcat_id/meta_version`；跨桶/错配拒绝加载。
- `kvcat_id` 配置唯一（默认 bucket），同 bucket 两 kvcat 启动时 `_owner.json` 检测（最近心跳）冲突拒绝启动/或只读告警+拒绝；host/pid 仅诊断。
- 启动顺序：读 epoch 重试 → 加载本前缀 state 重试（`persisted_load_errors`/blocked ns）→ 绑定监听 → 启动后台任务（reconcile 后台、GC、persist、snapshot builder、verify queue）。
- 迁移 v1→v2：见 WP-C；双读+不删旧；`--migrate-meta` 可选。旧 v1 文件不会被新 kvcat 加载，避免误读其他模型旧状态；文档给迁移步骤（停 kvcat→迁移→升级→保留旧键备份）。
- 每模型 kvcat 配置由 `configure` 生成，端口/桶/容量/速率/权重/`kvcat_id` 唯一；template `catalog_url` 指向对应实例；`register` 校验 bucket；`lint --fleet` 校验。

### 3.7 IAM/条件 ListBucket/鉴权最小权限

- ListBucket 条件使用 `StringLikeIfExists`；若 RustFS 1.0.7 无该条件，兼容策略用无 prefix 条件的受限 `ListBucket`（资源仅特定 `kv-*` 桶，禁止其他桶）；mocks3 实现两种 policy 语义并测试；部署文档按版本说明。`_ns/*` 回退对象写入与读取授权；`kvcat-meta/_epoch/*`、`kvcat-meta/<bucket>/*` 授权；实例只授权自身模型桶（`configure iam --model` 生成），跨模型污染风险由 IAM 强制。
- 缺失对象返回 404 验证：真实 RustFS 1.1.0 最小权限账号：`HEAD/GET kv/no-such`、`_ns/no-such.json`、`kvcat-meta/...` 预期 404；无 prefix 的 LIST 403；`kv/` 前缀 LIST 200。
- admin/data token：非 insecure 必配且不等；常量时间比较；admin 路由独立校验/可选独立监听；engine 仅发送 data token（catalog token）；kvcat 访问日志/指标不打印 token；文档/运行手册使用 token 文件 0600。
- 引擎身份：当前 heartbeat/claim/publish owner 由请求体/路径决定；增加可选实例身份 token/namespace 归属校验（至少校验 register bucket，claim/publish owner 与 heartbeat 实例对应；R2-24/SE-1 补充）。可用 data token 分实例也不现实；实现 kvcat 记录 instance 的 ns 归属（register 时），claim/publish/report 校验实例已注册且 ns 属于其 bucket/ns（同 ns 权限），未注册拒绝；report absent/corrupt 按实例限速（WP-F）并复核。

### 3.8 调度/预算/熔断/claim 关键决策摘要

- **读**：对象级全局队列；`max_inflight_reads` 为在途对象数上限；每作业不再占一个 slot；排队对象过期取消；失败截断本作业后续对象；熔断打开停止发新请求；q 计入排队字节；`get_sem` 可作为全局限流并与对象队列一致（或删除，用对象上限）。
- **写**：作业级准入+令牌桶按作业预留/透支；不按 key 截断；L3 缺父不永久闭锁；写队列按时间/字节预约，读繁忙最小写份额+老化；PUT 截止期从提交起算；写不就绪快速失败；`put_sem` 只保护并发上传对象数，不持有跨等待；publish 异步。
- **读份额**：`read_demand` 实际需求；heartbeat 返回当前 grant + `probe_grant`；`b_share=max(grant,probe)`；权重/demand 水位分配；空闲实例不占链路。
- **预算**：Q_max floor ≥ K 行；EMA 初始化/下限；`Notified` 先注册；先预算后许可。
- **熔断**：O(1) 固定窗口+直方图；p99 样本/边界；读写分离；半开探针 LIST；探针/取消/检查失败分类；`read_ready` 原子状态无锁；冷却（R2-23）。
- **claim/FAIL_SKIPPED/背压**：见 WP-E；`FAIL_SKIPPED` 语义和 Python 映射；claim/release 独立超时；`allow_unclaimed_writes` + 条件 PUT；模板背压参数测量标定/移除；`max_pending_bytes` 语义统一（>0）。
- **γ/时延**：总时长从提交；排队与传输分离；逐样本比值；健康回升；`load_deadline_total` 计数。
- **指标**：新增 gauge/counter 全部注册并真实路径测试。

### 3.9 vLLM 兼容与契约（I-1/2/4/5/6/11、C-13/14/16/17）

见 WP-J；补充：
- `I-2` 转换公式必须对 main 的 `time.monotonic()` 与 `submit_time` 同域；单元测试用 fake time。
- `I-4` 属性读取失败时不要静默回退：缺关键属性抛明确错误（除非 `compat` 明确兼容旧版本），并日志打印实际来源；配置显式覆盖优先。
- `C-14` 多组/滑窗模型 `miss_only` 默认行为与告警；若以后支持需专门版本；网关/文档说明。
- `C-16` presence/frontier/report/absent/own_writes 全部随 ns 切换替换；PUT 使用作业开始 ns 且切换时丢弃 publish（已做，补 presence/inflight 清理）。
- `SE-2/C-17` 网关签名；内部 trusted token 决定 prefetch/never；真实 tokenizer。

### 3.10 构建/CI/迁移/兼容性

- CI 实际接线（GitHub Actions 或多平台 CI 配置）；作业：fmt/clippy/test、wheel build+test、unit coverage 100%、contract/engine/mocks3/e2e、real_gate（nightly Docker/Docker RustFS 1.1.0 + CPU-only vLLM 0.35.0）、release gate（真实 GPU VM/host245 手工审批 + 记录）、bench gate。
- Rust 版本/工具链固定（`rust-toolchain.toml`），Python 3.12（或与 vLLM 主机环境一致的已测版本；文档列出）；wheel 构建脚本从源码，不跟踪 `.so`；构建可重复，记录 commit/build id；Docker 构建上下文不把旧 `.so` 打进去（`.dockerignore` + 构建前删除本地旧产物/从 wheel 安装）。
- 测试 `tests/conftest.py` 导入 wheel/native 的校验：若 `_native.__file__` 不在构建输出/安装路径或 build-id 不匹配当前源码 commit，pytest 失败。
- 迁移：
  - meta v1→v2 自动/手工；bucket-init 修复后对旧桶应用 durability/etag（回读验证）；旧 IAM 兼容策略；
  - 快照 JSON→bin 双写双读一个 release；
  - 配置新增字段有默认/校验，未知键拒绝并提供错误提示；
  - RustFS 1.0.7：bucket-init 探测兼容降级、1.0.7 无 lockless 新特性（不依赖）；1.1.0 部署模板完整验证。
- 文档更新清单见 WP-J。

---

## 4. 测试矩阵、基准与真实机步骤

### 4.1 自动化测试矩阵

| 测试层 | 覆盖对象 | 关键用例（必须包含） | 门禁 |
|---|---|---|---|
| Rust unit（common/engine/kvcat/mocks3） | 所有 Rust 改动 | get_into 分片/长度/错误/取消、流式 xxh3、slot 边界、packed FFI、调度对象级/过期/截断、budget/份额/EMA、熔断 O(1)/边界、FAIL_SKIPPED/claim/release、put 异步 publish、fenced 状态机/两阶段/版本、GC 索引/LRU/单 delta/purge/trash/复核、meta 迁移/加载失败/归属、snapshot bin/delta bin、DeleteObjects 解析、IAM 解析、S3 超时/keepalive/连接池、config deny_unknown | `cargo test --workspace` 全绿 |
| Python unit | `python/kvs3` 全部模块 | config 新字段/未知键/allow_unclaimed/max_pending 0、policies L3/L5/缓存/容量/γ/负缓存、FFI packed 参数、metrics 预计算/真实 stats 导出、compat main/0.35 差异、instance_id、connector 路径、warmup、网关 HMAC/tokenizer、request_state 信任边界、completion bytes、tier config_info ns | `pytest tests/unit --cov-branch --cov-fail-under=100` |
| Contract（mock + 真实 vLLM 0.35） | vLLM 契约、tier 构造/管理 | 真实 `TieringOffloadingManager`/`TieringOffloadingSpec`/`ReqContext`/`SecondaryTierManager`：lookup/submit_load/store、reset_cache 有在途作业、drain/close、shutdown 负载下、breaker 跳闸恢复、deadline 部分成功无墓碑、16–20MiB 行 soak RSS、memoryview 视图、JobResult 字段/时钟域、main async_init=False/True 与 finished_at 转换 | mock contract + `tests/real` CPU-only vLLM 0.35 + main 快照 |
| engine/mocks3 集成 | kvcat + engine + mocks3 | 两实例并发同前缀、claim busy/tombstoned/timeout SKIPPED、kvcat 250ms 停顿、drain/close 中槽位、GET 失败不删除、403/缺失对象 IAM、条件 PUT、GC 后 delta/410/快照、fenced bump/失败/重启、bucket 错配 409、state 恢复 503、verify queue 泛滥、trash 回收 | `pytest tests/engine tests/mocks3` |
| e2e | mock_vllm 真实语义/容器 | A/B 冷读一致（mock）、GET/PUT 全链路、重启恢复、auth 矩阵、metrics、publish 异步 | `pytest tests/e2e` |
| 真实组件门禁 | 真实 vLLM 0.35.0 + Docker RustFS 1.1.0 + 最小权限 IAM + 隔离 kvcat | 覆盖 TS-1/2/3；R2-10/11/12/13/14/33/37 回归；drain/close；两 kvcat meta 共用；fenced 隔离；GC 隔离；内存 RSS；i18n 无 | `scripts/real_gate.sh --tier ci` 必过 |
| 真机门禁 | GPU VM A/B + host245 1.0.7 | 见 4.4 | release 前必过并归档记录 |

### 4.2 基准矩阵与通过标准

**受限说明**：GPU VM 经本地 SSH 中继访问 host245 约 5–8 MiB/s，不能用于吞吐/延迟基准。采用四层替代：
1. **本地 loopback 微基准**（开发机/CI，Linux loopback 无中继）：
   - `get_path`：内存/TCP mock 服务器以 20 MiB 预置对象跑 `S3Store::get_into` 与旧 `get`；测单对象 CPU（getrusage）、吞吐、缺页、`perf stat` memcpy/xxh3、用户态拷贝计数、延迟分布；4 个并发 512 键作业（`K_WAY` 旧 vs 对象级新）。通过：新路径用户态整对象拷贝 0、单对象 CPU ≤1.5 ms（较基线降 ≥3×）、4 并发 ≥10 GB/s（或 CPU ≤10 核）、无校验失败、无每响应 64 KiB 分配（allocator 计数）。
   - `http_keepalive`：连接池配置 `io.connections` 生效、静默断连/超时行为、重试次数；通过：池上限符合配置、无连接泄漏、错误连接不入池。
   - `ffi`：Python `timeit` 2048 键 `contiguous_present_packed`/`submit_get_packed`/`submit_put_packed`/lookup 缓存前后；通过：2048 键首轮 lookup ≤4 ms（真实调度指标）/FFI ≤0.3 ms，单块 p99 ≤10 µs（若可测）。
   - `snapshot`：5.5M 键合成快照构建/编码/解码/JSON 对比；通过：构建时请求持锁 <1 ms、解码 CPU/内存显著下降、无 base64/JSON DOM、`/snapshot` 延迟 ≤配置阈值且不阻塞 API。
   - `gc`：1M/6M 对象合成状态（无真实 S3 或 MemoryStore）测 `gc_tick`：单 tick 持锁、LRU 正确性、delta 条目、trash 模拟、单次淘汰对象数；通过：tick 锁持 <1 ms（6M 统计 O(1)），淘汰参考实现一致，单 delta/批，purge 无 delta，无 410 风暴。
   - `breaker/budget`：600 GET/s 合成样本 `record` CPU/O(1)；份额/demand 多实例水填充；通过：record 无排序分配，p99 边界正确。
2. **Docker RustFS 1.1.0 loopback**（本地 Docker 已装，直接在 `127.0.0.1:9000` 绑端口）：跑真实 RustFS 1.1.0 的 20 MiB GET/PUT、admin/etag/durability、IAM 最小权限、bucket-init、DeleteObjects/trash、密钥/错误语义；通过：与 mocks3 规则一致、脚本/策略门禁全绿。
3. **host245 本机 loopback**：在 host245 上（经 SSH 执行）运行编译好的只读基准客户端（`kvs3-bench get-loop --endpoint http://127.0.0.1:9000 --bucket <隔离基准桶>`，bucket 用 admin 临时创建并在结束删除），不计中继；测真实 RustFS 1.0.7 的 GET 吞吐/CPU、校验正确性、1.0.7 兼容；通过：GET 吞吐达到网络/CPU 预期、校验 0 失败、无对象误删。
4. **GPU VM 本机 loopback**：在 VM 内用 mocks3/本地 TCP mock 服务器 + 新 wheel 跑 vLLM 0.35 对象契约与零拷贝路径正确性（不经中继）；获取 `pidstat -t`、`perf stat page-faults`、`lookup_sync_delay`、CPU per object；通过：内存拷贝/CPU 指标达标、无延迟回退。经中继只跑功能/A-B 正确性/小对象与可观测（read_bytes、verify_fail、tombstones、请求日志），不把 MB/s 作为性能验收。

**基准记录**：JSON 记录 commit、构建参数、CPU/内核、基线/结果、命令；`benches/run_bench.sh --gate` 比较阈值（相对基线与绝对阈值）；真机结果人工归档到 `dev-docs/` 验收记录。

### 4.3 真实组件门禁脚本（TS-1/2/3）

`scripts/real_gate.sh` 必须无人工步骤（CI 可运行部分），覆盖：

1. 构建本次 wheel；启动 Docker RustFS 1.1.0（本地卷）与最小权限 IAM 账号（用 admin 创建 policy/user 或 mocks3 加载 `deploy/iam` 的等价校验；若 RustFS IAM 管理 API 不可用则用 mocks3 IAM 门禁 + 记录真实 RustFS 角色验证缺口，不能伪造）。
2. 执行 `bucket-init.sh`（KVS3_BUCKETS=测试桶）断言 admin PUT body/回读、kvcat-meta strict、生命周期；用最小权限账号执行 HEAD/GET 缺失对象=404、`_epoch` 访问、跨桶拒绝。
3. 启动每模型独立 kvcat（临时配置/隔离 meta 桶或分区），验证启动、bump、重启、加载恢复、GC mock_usage、DeleteObjects、trash。
4. CPU-only 真实 vLLM 0.35.0：构造真实 `TieringOffloadingSpec`/`TieringOffloadingManager`，驱动 `RustFSKVTier`：真实 memoryview primary view（断言类型/形状/strides/nbytes）、`on_new_request`/lookup/submit_load/submit_store/reset_cache（有在途作业）/shutdown（负载）/breaker 跳闸恢复/deadline 无墓碑/多实例并发同前缀/claim busy SKIPPED 无背压/L5 截断后下一作业可写/真实 vLLM stats 导出/RSS。
5. mocks3 故障注入：kvcat 250 ms 停顿、503、PUT 挂起（pause/sleep 有界）、GET 中途断连（不删除）、auth 401、桶错配 409、state 加载失败 503、verify 队列泛滥。
6. 同一脚本 `--tier host` 执行第 4.4 节真机步骤（需环境变量提供 SSH 目标、凭据文件路径，不写入仓库）。

### 4.4 真实机验证步骤与通过标准

环境：A/B GPU VM（`vm-000000000006m`/`vm-000000000006q`，192.168.189.21/105，vLLM 0.35.0，Qwen3.5-35B，当前部署新 4 代代码），经本地 SSH 中继访问 host245 真实 RustFS 1.0.7（admin 凭据，最小权限 IAM 另行验证）；host245 不支持 1.1.0 专属 admin/lockless，模板需按 1.1.0 部署并验证 1.0.7 兼容。所有真机测试使用隔离桶/隔离 kvcat/测试前缀，不污染生产缓存；生产 A/B 只在最终冷读一致性阶段使用只读负载。

**步骤**

1. **准备与隔离**
   - 备份 A/B 当前配置、wheel、kvcat 配置/状态；记录当前提交/二进制 build-id。
   - 在 host245 用 admin 创建隔离测试桶（如 `kv-kvs3-gate-<date>`）与独立 kvcat 测试配置（独立端口、独立 `kvcat_meta_bucket` 或 `kvcat-meta/_gate/...` 分区、独立 `kvcat_id`），运行隔离 kvcat；生产 kvcat 不动。若 host245 1.0.7 可用 IAM：创建最小权限测试账号（权限按新模板）；不可用则在本地 Docker RustFS 1.1.0 验证最小权限并记录。
   - 构建候选 wheel（release，带 `target-cpu=x86-64-v3` 或按 VM CPU）、同步到 A/B；安装后断言 `kvs3._native` 路径、build-id、`vllm.__version__ == 0.35.0`，`import kvs3.connector` 冒烟。
2. **真实 vLLM memoryview/对象语义回归**
   - 在 A/B 用真实 vLLM 0.35.0 启动 Qwen3.5-35B（测试配置），验证 `primary_kv_view` 为真实 memoryview/buffer；启动日志打印 row_bytes/layout/instance_id/ns_id/weights_version；`kvs3-serve` 预检、metrics 可用；`config_info()` ns_id（static）与 `current_ns_id()` 一致；真实 stats 中新增 gauge（fenced/miss_only/breaker_write_state/ready）可见。
3. **A/B 冷读输出一致（生产路径只读/冷读）**
   - 清空隔离桶与测试 ns（或使用独立测试桶），配置 A/B 指向隔离桶/测试 kvcat，避免影响生产数据。
   - 预填基础前缀（通过 A 实例写入），B 冷读同一前缀，再分别完全冷读另一前缀新建对象；记录输入/输出 token ids、logprobs（若可用）逐 token 比对；断言 A/B 输出一致、`read_bytes>0`、`verify_fail=0`、`tombstones=0`、`delete_objects_total=0`、零拷贝路径计数增长（`get_into_objects`）、用户态拷贝计数 ≤8 KiB/对象。
   - 通过标准：输出逐 token 全等；零校验失败/墓碑/删除；GET 走 get_into 路径。
4. **零拷贝路径/get_into 正确性**
   - 在测试桶写入不同大小（row_bytes、偏短、偏长、正常）对象；用测试实例触发加载：正常对象成功且槽位内容/校验一致；异常 Content-Length/短包/错误状态不写槽位、不删除、按 transient/local 分类；注入分片响应/延迟/断连；比较 `get_into` 与旧路径结果/xxh3/MAC（如启用）；检查真实 RustFS 1.0.7 返回定长 200。
   - 通过标准：正常 100% 成功；异常全部正确分类且 `tombstones`/删除为 0；日志/指标显示零拷贝路径；槽位内容抽检与源对象字节一致（通过测试模式转储/回调校验）。
5. **故障不误删**
   - 断开 B 侧 SSH 中继/kvc at 中继中断，发起加载：应返回 transient/局部失败，不报 absent/corrupt 删除；观察隔离 kvcat `tombstones`、`delete_objects_total` 不变，桶内对象仍在；恢复中继后重新加载成功，输出一致。
   - 注入 kvcat 503/超时、RustFS 503/403（错 token）、GET 中途截断、读取超时：均不得墓碑/删除；`verify_rejected` 正常，错误分类指标正确；恢复后自愈。
   - 通过标准：所有故障场景 tombstones 与 delete_objects 增量为 0；仅真实 200 内容校验失败/复核确认才允许墓碑；恢复后命中/输出正确。
6. **鉴权/IAM**
   - 数据面：无 token/错 token 401，正确 data token 200（snapshot/delta/heartbeat/claim/publish/release/epoch）；admin：data token 调 retire/bump/flags/instances 必须 401，仅 admin token 200；healthz/metrics 行为符合文档。
   - 最小权限 IAM（Docker RustFS 1.1.0 完整 + host245 若支持）：用新模板账号执行 bucket-init 验证、HEAD/GET 缺失对象=404、LIST `kv/` 200、无 prefix LIST 403、`_ns/*` Put/Get、`_epoch` Get/Put、`kvcat-meta/<bucket>/*`、跨桶操作被拒；kvcat 启动、bump、重启、GC DeleteObjects、实例 register/S3 回退、快照回退全部通过。
   - 通过标准：矩阵全部符合；无任何接口因 IAM 403 阻断启动/自愈；不存在 admin 回退 data token。
7. **fenced（独立测试配置或隔离桶）**
   - 在隔离桶/独立 kvcat/独立测试实例（可用测试模型或 Qwen 测试实例）启用 `weights_epoch=fenced` + `weights_version_file`：
     - bump 到新版本 + 写版本文件 + drain（bump-first 和 drain→sync→版本文件→bump 两种顺序）→ 实例切换到新 ns、TLS/fenced 清除、输出正确；
     - sleep/pause 仅 drain 无版本变化 + bump → 实例保持 fenced（只 MISS），不读旧权重新 ns；
     - 注入 register/snapshot 503、kvcat 重启、超时 → 切换两阶段失败保持旧 ns/fenced 并退避重试，恢复后成功；不卡死在错误 ns；
     - 两个 kvcat 共用 `kvcat-meta` 桶各自 bump/重启 → epoch 不回退、meta 状态不互相覆盖、旧 ns 不复用；
     - `initial_init` 期间 `fence()` 后仍 fenced；
     - `config_info()['ns_id']` 与实际 ns 一致；旧 ns 对象不被新版本命中（验证输出/命中日志）。
   - 通过标准：全部通过；`weights_version` 不匹配时绝不切换（fail-closed）；切换成功可观测；kvcat 重启后新实例 ns 正确。
8. **GC（mock_usage 或隔离 kvcat）**
   - 在隔离 kvcat/桶注入合成小对象或正常测试对象；设置 `mock_usage_override`（若提供测试 admin）或控制桶容量使 usage 超 hw；构造冷/热链与长短链：
     - 验证淘汰按 LRU/类顺序，不再各链均摊剥层；同 tick 父节点成为叶子可继续淘汰；
     - 验证单批单 delta、purge 无 delta、客户端无 410 风暴（delta 200/快照追平）、`delta_log_capacity` 生效；
     - 验证 trash 回收滞后不重复淘汰（监控 statvfs/`.trash` 或日志）；删除后多删 ≤1–2 tick；
     - 验证复核队列独立、HEAD/GET 复核不阻塞 GC/API、错误上报不误墓碑；`verify_enabled=false` 不直接墓碑；
     - 验证命名空间回收、未知 ns 不创建、meta 文件删除；
     - 验证最小权限 kvcat 账号能 DeleteObjects/持久化/加载（重启用例）。
   - 通过标准：对象计数/空间符合目标；无热对象误淘汰；无 410；无重复淘汰；持久化恢复正确；删除后重启不丢目录。
9. **drain/close 与生命周期**
   - 真实 vLLM 0.35.0（A 或 B 测试实例）在持续加载/存储负载下调用 `reset_prefix_cache(reset_connector=True)`、sleep/pause/resume、shutdown/SIGTERM：断言无 `AssertionError`、无 panic/段错误、drain 返回时无在途槽位 I/O、close 后进程正常退出、后续重启可用。
   - 存储挂起（隔离 kvcat 或 mocks3 PUT 延迟/挂起）下多进程 pause/sleep 有界（≤ 约一个 `put_timeout`，不随积压线性增长），排队 PUT 快速失败、写熔断在阈值内打开；drain 不提前返回（active_jobs 监控）。
   - 通过标准：生命周期事件全部成功；无槽位越界/段错误；pause 时长符合上界；日志无泄漏/卡死。
10. **真实 vLLM 对象类型（memoryview）回归**
    - 明确断言 tier 启动时 `primary_kv_view` 为 memoryview/buffer（真实 vLLM 0.35.0，非 mock 列表）；`ctypes.addressof(ctypes.c_char.from_buffer(v))`、`v.shape[0]`/`strides[0]`/`nbytes` 计算 rows/row_bytes 正确；row_bytes 与对象头 `kv-len`/对象大小一致；真实 16–20 MiB 行加载/存储成功；测试进程无 “BufferError: Existing exports of data: object cannot be re-sized” 等释放错误。
    - 通过标准：断言通过、真实行大小往返一致、无内存泄漏/崩溃。
11. **可观测与日志**
    - 收集并核对指标：`verify_fail_total` 各原因、`tombstones`、`delete_objects_total`、`store_skipped_total`、`put_failures_total`、`fenced`/`switch_pending`、`breaker_write_state`、`lookup_sync_delay`、队列/GC/快照、`bytes_total`、`read_bytes`、`cached` 命中；日志无凭据泄露、无内网信息新增。
12. **host245 RustFS 1.0.7 兼容与 1.1.0 模板验证**
    - host245：按兼容策略跑 bucket-init（不因 admin 不支持失败）、kvcat/engine 正常读写、对象校验、A/B 冷读一致、失败不删除、鉴权、隔离 GC/复核、drain/close；记录 1.0.7 缺失特性（admin durability/etag/lockless）与兼容降级结果。
    - 本地 Docker RustFS 1.1.0：完整按交付模板部署（bucket-init、IAM、文件/严格持久化、etag/durability、lockless 仅作兼容测试不用于生产、GC、fenced、真实 vLLM 契约）全通过。
    - 通过标准：1.0.7 功能验收全过且降级显式；1.1.0 模板全量验收通过。

**真机通过标准总表**：第 3–10 项全部；无 `tombstones`/`delete_objects` 因读/故障/鉴权误增；A/B 输出逐 token 一致；零拷贝路径/内存拷贝计数达标；drain/close 无异常；最小权限 IAM 矩阵通过；fenced 隔离测试通过；GC 隔离测试通过；构建/版本/指标/日志符合；记录归档。

### 4.5 SSH 中继性能限制的替代方案说明

- 中继 5–8 MiB/s 只用于**功能正确性、故障注入、鉴权、A/B 输出一致、小负载指标**，禁止把中继吞吐作为性能验收。
- 数据面性能验收在本地 loopback（开发机+mock/Docker RustFS 1.1.0、GPU VM 本机 mock、host245 本机 `127.0.0.1:9000` 真实 RustFS 1.0.7）完成，并用同一套 `kvs3-bench` 源码/构建参数保证可比性；真机只额外核对真实 vLLM/引擎的 CPU、缺页、校验 fail、零拷贝路径计数与稳定性。
- 如 host245 不允许运行临时 bench 客户端或创建桶，则退化为：GPU VM 内用真实 RustFS 1.1.0 Docker 或本地 TCP mock 做完整性能基准 + host245 仅跑功能/可观测；在验收记录中明确说明限制与已覆盖项。

---

## 5. 提交、推送与发布策略

1. **工作目录与分支**
   - 从 `main`（`32b6a4e`）切出 `remediation/r2-plan-c` 总分支；每个 WP 单独短分支 `wp-a-real-gate`、`wp-b-iam-auth`、`wp-c-meta-topology`、`wp-d-fenced`、`wp-e-scheduler`、`wp-f-gc`、`wp-g-zero-copy-get`、`wp-h-ffi`、`wp-i-binary-snapshot`、`wp-j-compat-docs`、`wp-k-bench-real`。
   - 不提交 `dev-docs/review/`、`dev-docs/review_r2/` 未跟踪文件、`benches/results/`、凭据/真实 IP；新增验收记录只放脱敏摘要（必要证据存私有文档/CI artifact）。
2. **提交粒度与顺序**
   - 每个 WP 至少 3 类提交（可合并为 1–3 个 commit）：
     - `test(gate): ...` 先落测试/门禁用例（预期先失败/标注潜在问题）；
     - `fix(...): ...` 实现修复与迁移/兼容；
     - `docs(...): ...` 文档/配置/整改记录同步。
   - 提交信息遵循 Conventional Commits，注明问题编号（如 `fix(gc): index-based LRU, single delta, no purge delta (R2-04,R2-20,R2-21,R2-32)`），在 PR 描述中列全 WP 对应编号与验收证据。
   - 合并顺序：A → B/C（B、C 可并行但 B 先合）→ D → E/F（E、F 按依赖协调）→ G/H/I（G 先合，H/I 依赖其接口/客户端）→ J → K。每合并一个 WP 必须：本地全门禁绿、CI 绿、相关单测/真实门禁证据、无回滚开关缺失。
3. **推送策略**
   - 只推送到 `origin` 的 `remediation/r2-plan-c` 分支；每 WP 分支推送并开 draft PR 到总分支，禁止直接 push `main`；总分支通过全部 WP 门禁后开最终 PR 合并 `main`。
   - 推送前检查 `git diff --stat` 不包含二进制/凭据/`.so`/review 草稿；`git ls-files` 无 `python/kvs3/_native.abi3.so`；大文件/基准结果不入库。
   - CI 运行条件：每 PR 触发 fmt/clippy/test/unit 100%/contract/engine/mocks3/e2e/bench gate；Docker real gate 在 PR 及 nightly；GPU/host245 真机为 release gate 手工触发（记录在 PR/发布单），合并 `main` 前必须完成真机通过。
4. **回滚与发布**
   - 每个 WP 有显式回滚开关/双读（第 2 节）；滚动升级顺序：先升级 kvcat（兼容读写旧/新）→ 再升级引擎/vLLM（支持旧/新快照/delta/心跳）→ 迁移 meta/切换 `meta_layout=v2` → 最后关闭旧兼容写。任一步失败按对应配置回退（不删旧 v1 文件至少 30 天）。
   - 修复完成前保持 lint 拒绝 `weights_epoch=fenced`；完成后发布说明列出新配置（`weights_version_file`、每模型 kvcat 配置、`kvcat_id`、`meta_layout`、新 IAM 模板、新 bucket-init 参数），并在升级指南给出逐步命令与验收步骤。
   - 生成 release artifact（wheel、wheel 内 so、Docker 镜像、校验和、build-id）；发布记录关联对应 R2/旧编号/测试与真机证据；保存回滚包（上一版本 wheel/镜像/配置）。

---

## 6. 工作量估算、依赖与风险排序

### 6.1 工作量估算（人日，参考）

| WP | 内容 | 估算工作量 | 主要依赖 | 风险等级 |
|---|---|---:|---|---|
| WP-A | 真实门禁、mock/mocks3 对齐、CI/构建、基准脚手架 | 7–9 | 无 | 高（测试基础，必须最先） |
| WP-B | 部署/IAM/鉴权/安全/文档初版 | 6–8 | A | 高（部署阻断与安全） |
| WP-C | meta 分区、每模型 kvcat、迁移/恢复、S3 超时/keepalive | 7–9 | B | 高（状态迁移/兼容） |
| WP-D | fenced 两阶段/版本/epoch/gauntlet | 5–7 | C | 极高（错误推理） |
| WP-E | 对象调度/写预算/份额/熔断/claim/背压/γ | 8–10 | A、C | 高（热路径+真 vLLM 契约） |
| WP-F | GC 索引/LRU/单 delta/trash/复核/ns/持久化 | 8–10 | A、C | 高（缓存有效性/规模） |
| WP-G | GET get_into/流式哈希/HTTP 客户端 | 7–9 | A、C（客户端）/E（接口） | 高（锁+内存安全） |
| WP-H | FFI packed/零分配/Python 热路径 | 5–7 | A、E | 中高（接口兼容） |
| WP-I | 二进制快照/delta/后台快照/异步 publish | 6–8 | A、F、G、D | 中高（兼容/内存） |
| WP-J | vLLM 兼容/状态/可观测/文档清理 | 6–8 | A、B、E、H | 中（兼容分支多） |
| WP-K | 基准/真机/发布收口 | 5–7 | 全部 | 中高（环境/中继限制） |
| **合计** | | **约 68–92 人日** | | |

可并行分工：A 完成后，B/C/D 与 E/F 两条线并行；G/H/I 依赖接口可先设计后实现；J/K 收口。关键路径：A → B → C → D（fenced）；A → E/F → G/H/I → K；真机资源需提前预留窗口。

### 6.2 风险排序（从高到低）

1. **fenced 权重误读/切换竞争（R2-01/02/28）**：错误推理不可检测。缓解：WP-D 版本文件显式确认、两阶段不提前改 ns、lint 禁用 fenced 直到门禁通过、隔离桶真机；必须先于任何 fenced 启用。
2. **GET 直写槽位的内存/生命周期与错误分类（WP-G/SA-1/2/C-1/C-2）**：部分写槽位依赖 vLLM 失败释放契约；错误分类错误会误删。缓解：头部失败不写、完整 200 内容校验失败才报 corrupt、槽位生命周期与对象调度/ drain/close 测试、真实故障注入、回滚开关 legacy GET。
3. **部署与 IAM 阻断（R2-10/12/13/14/31）**：最小权限不可启动/脚本失败会阻塞上线。缓解：WP-A 真实最小权限账号门禁先建，1.0.7 兼容分支，bucket-init 幂等回读，文档按实际。
4. **GC 重写导致过度淘汰/数据误删（R2-04/20/21/32）**：索引一致性/trash 延迟/多 kvcat 容量。缓解：参考实现对比测试、隔离桶 GC 门禁、`gc_algorithm=legacy` 开关、逐模型容量配置、监控告警。
5. **调度/预算重写导致 vLLM 契约/背压回归（R2-11/18/19/33/37、EF-3/5/6）**：背压与主层 pin。缓解：真实 vLLM 0.35 CPU-only 契约作业、FakeEngine pending 语义、失败分类 FAIL_SKIPPED、灰度单实例、回滚 legacy 调度。
6. **meta 布局与快照格式迁移（R2-29/30/ZC-6）**：旧数据/旧实例混跑丢目录。缓解：双读双写、迁移标志/保留旧键、state 归属校验、失败禁止 persist、回滚验证。
7. **FFI 接口与真实 vLLM 对象（ZC-7/TS-1/2）**：memoryview、属性、签名变化导致启动/运行失败。缓解：真实 vLLM 0.35/main 双版本 CI，新旧 FFI 并存，mock 反射对齐测试。
8. **SSH 中继限制导致性能未验证（ZC-1～4/6/7）**：真机吞吐不可测。缓解：loopback/本地 Docker/host245 本机基准多证据，真机仅功能/CPU/计数，验收记录说明。
9. **时间/范围爆炸**：工作包多、依赖多。缓解：WP-A 门禁先行，按关键路径排期；每 WP 独立可合并/回滚；每日门禁与基准回归，禁止“部分通过即宣告完成”。

### 6.3 完成定义（DoD）

- 第 1 节所有编号 100% 映射并标记工作包；每个 WP 合并时其编号测试已存在且通过（包括负面/故障测试）。
- 全局门禁全绿（Python unit 100% 行+分支、cargo fmt/clippy/test、wheel 构建测试、contract/engine/mocks3/e2e、real_gate Docker、bench gate）。
- 真机验收第 4.4 节 12 步全部通过并归档；A/B 冷读输出逐 token 一致；故障不误删、鉴权/IAM、fenced 隔离、GC 隔离、drain/close、memoryview 回归均有证据。
- 性能证据：GET 零拷贝/流式哈希、FFI、二进制快照、GC 持锁、熔断 O(1) 的基准对比达标；中继限制与替代方案记录完整。
- 文档/配置/运维手册/整改记录与代码一致，无延后项、无未验证的“已修复”声明；回滚与迁移步骤可执行。
- 提交全部推送到 `remediation/r2-plan-c` 并通过最终 PR 审核后合并 `main`；发布包含构建产物校验和、升级/回滚指引和验收记录索引。

