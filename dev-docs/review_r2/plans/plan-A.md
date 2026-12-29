# pkvrfs（kvs3）R3 整改实施计划

- 基线提交：`32b6a4e`（第二轮评审对象）。
- 依据：`dev-docs/review_r2/REVIEW_REPORT_R2.md`、`dev-docs/review_r2/FACTS_R2.md`、`dev-docs/review/REVIEW_REPORT.md`、`dev-docs/review/FACTS.md`、`dev-docs/REVIEW_REMEDIATION_2026-12-22.md`，并抽查当前源码。
- 本计划不读取也不依赖其他方案文件。
- 工作原则：三项硬性要求（零拷贝执行效率、工程债清零、全部缺口闭环）全部为发布阻断项，不允许以“延后”“可选”“P2 暂不做”处理前次自评或本轮列出的任何条目；任何一项未通过验收，不得宣称完成或上线。

---

## 0. “三项不可妥协”的总验收定义

### 0.1 验收一：执行效率（zero copy）完整闭环
1. **GET 链路**：ZC-1、ZC-2 残留、ZC-3、ZC-4、R2-25 全部消除。
   - 不再为对象体分配 row-sized 的 `Vec<u8>`，不再有 64 KiB 中转块，不再有 chunk→body memcpy、body→槽位 memcpy、收完后二次全量 xxh3。
   - 实现“响应头预校验 → `read` 直写槽位 → 同一次读取中流式 xxh3（及可选流式 BODY MAC）”。
   - 验收指标：GET 200 路径 100% 走 `get_into`；单对象用户态载荷拷贝字节数=0（仅 socket→槽位的内核拷贝）；单对象 row-sized 临时分配=0；20 MiB 对象本地 loopback 用户态 CPU 目标约 1.05 ms/对象；engine 指标/测试可证明没有 `read_response` 完整缓冲路径。
2. **LOOKUP / 提交流程元数据**：ZC-7、EF-11 全部消除。
   - 去掉 `Vec<Vec<u8>>` 逐字节 PyO3 提取、每键 hex kid 字符串格式化分配、PUT meta JSON 往返、每作业/每请求重复排序和 `keys.index`、`c.ok` 重复物化、每事件 labels dict/sorted tuple。
   - 验收指标：2048 键请求的 `contiguous_present`、`submit_get`、`submit_put` 元数据转换有微基准前后对比，目标为比基线下降一个数量级，且 `lookup` 调度线程阻塞满足 FACTS 事实 17 的 p99 ≤10 µs/块、首轮 2048 块 ≤4 ms 量级门槛。
3. **CONTROL 链路**：ZC-6、EF-8 残留全部消除。
   - 快照与增量改为版本化二进制协议，不经 JSON/base64；kvcat 维护按 seq 增量/后台构建的 `Arc<Bytes>` 快照缓存；请求线程只取引用/直接写出；引擎按 Content-Length 直接读入过滤器具目标内存；持久化不再深拷贝整个 NsState 后 JSON 化。
   - 验收指标：5M 键快照请求不出现 base64、不出现请求内全表键克隆+排序、不在全局锁内构建；二进制线格式有版本/长度/ns 校验；增量解析无按字段 String 副本。
4. **PUT 链路**：保持 ZC-5 不倒退。
   - 继续从已 pin 的槽位借用 `slot_slice`，不 `to_vec`，xxh3 只遍历槽位一次，直接 `write_all` 发送；新增守卫与测试证明发送期间槽位生命周期受 drain/close 保护、行级临时分配=0。
5. **基准验证闭环**：
   - 本地微基准（loopback/mocks3）测 GET/PUT/FFI/CONTROL/GC 的每对象 CPU、缺页、系统调用、分配、持锁时间、端到端时延；
   - 真机验证正确性与可观测性能（由于 SSH 中继 5–8 MiB/s 限制，不得用中继吞吐量评价链路性能，改用本地 loopback 与 VM 本机基准，见第 4 节）。

### 0.2 验收二：全部工程债清零
以下项目均必须有代码、测试、部署/迁移工件、文档与验收证据，不允许“明确延后”：
- kvcat 全链路 S3 超时（连接/读/写/空闲/响应上限）、keepalive、连接池 `io.connections` 生效、重试/退避、优雅停机前持久化、启动失败语义；
- 真实组件门禁 TS-1/TS-2/TS-3，且 `tests/mock_vllm` 与真实 vLLM 0.35 对象语义对齐：真实 `memoryview`/buffer 协议、`shape`/`nbytes`/`release`/BufferError、`OffloadingSpec` 真实属性与签名（`config.parallel.tp_size`、`replicated_layout`、`config.engine_id`、`groups`、`blocks_per_chunk` 等）、`JobResult`/`ReqContext`/connector 真实导入路径与构造函数；
- IAM 最小权限（按模型桶、按 meta 前缀参数化）与 admin/data token 强制（不可回退、未知键拒绝、0600 文件、默认本地监听、admin 与 data 分离）；
- 迁移/配置/CI/构建流程：`bucket-init.sh`、`rustfs.service`/`kvcat.service`、`kvcat.toml`/模板/文档同步、Docker 手册、CI 真正接入与干净 runner 可运行、`ruff`/`mypy`/coverage/tar/.so 卫生、Python 版本与凭据路径、1.1.0 模板与 1.0.7 兼容验证；
- GC 索引化、规模验证、ST-1/ST-2 有界状态、EF-8/EF-9 残留清零；
- fenced 全部缺陷（R2-01、R2-02、R2-03、R2-05、R2-10、R2-14、R2-17、R2-28 及 C-3/C-13/C-15/C-16 关联项）；
- 第一轮所有 `NOT_FIXED` / `PARTIALLY_FIXED` / `WORSE` 残留在本计划中逐项有工作包和回归测试。

### 0.3 验收三：全部缺口闭环
- 第二轮报告 (c) 的 P0、P1、P2 全部条目：R2-01～R2-37 逐一映射到工作包与验收测试；
- 第一轮仍未修复及部分修复残留：ZC-6、ZC-7、EF-5、I-1、I-2、I-4、I-5、I-6、I-11、C-11、SE-2、SE-3、ST-4、C-17、I-3、EF-1～EF-14 残留、C-1/C-2/C-3/C-4/C-6/C-7/C-8/C-9/C-10/C-12/C-13/C-14/C-15/C-16、SA-1/SA-3、SE-1/SE-5、ST-1/ST-2/ST-3、BD-1/BD-2、TS-1～TS-3；
- 维护一张“编号 → 提交 → 测试 → 真机证据”追踪表（放在 `dev-docs/review_r3/TRACEABILITY.md` 或同目录），每行必须有可执行证据；静态评审复核无遗漏。

---

## 1. 完整范围清单

### 1.1 第二轮问题 R2-01～R2-37 逐项映射

| 编号 | 严重度 | 标题摘要 | 工作包 | 核心验收 |
|---|---|---|---|---|
| R2-01 | critical | 共用 kvcat-meta 时 `_epoch.json` 互相覆盖、重启回退 | WP-03、WP-04 | epoch 键按数据桶分区 `kvcat-meta/_epoch/<bucket>.json`；加载单调校验；单写入者/条件写；跨桶集成测试 |
| R2-02 | high | fenced 切换先提交后 register/快照，失败卡 fenced | WP-04 | 两阶段提交：成功后才原子提交 ns/local_epoch；失败保持 pending 并退避重试；指标 `fenced/switch_pending`；注入失败测试 |
| R2-03 | high | KvcatClient 固定 200 ms 超时；fenced 不回退 S3 快照 | WP-04、WP-10 | 按调用传超时（snapshot 5–10 s、register/claim/publish 0.5–1 s 等）；流式下载；fenced 校验 `snap.ns==ns_id` 后允许 S3 snap-latest 回退 |
| R2-04 | high | GC 不按 LRU，只剥层 | WP-10 | 叶子堆 `(class order,t_access,key)` 增量维护；父节点变叶子当 tick 入堆；hysteresis/latch 到 lw；与参考逐次重扫实现对比测试 |
| R2-05 | medium | fenced initial_init 无条件清 drain 栅栏 | WP-04 | fence 用 generation/observed epoch；init 完成若期间发生 fence/epoch 变化则保持 fenced；单测覆盖 |
| R2-06 | medium | none_hash_fp 首注册持久化，合法变更全舰队 miss_only | WP-04、WP-12 | 种子/算法标识进入 ns 字段（不把 NONE_HASH 值本身放入旧逻辑）；409 返回已存 fp；admin 重置/retire 清理；周期重注册；指标告警 |
| R2-07 | medium | kvcat 复核在 gc tick 内串行且只比对 body | WP-10 | 独立复核任务、FIFO+去重、并发 4–8、超时 1–2 s；先比 HEAD 元数据；仅 xxh3 原因流式 GET 校验；负缓存/按实例限速/新鲜 now_ms |
| R2-08 | low | 取消/超时路径不释放已授予 claim | WP-06 | 记录所有 granted 并在 finally 释放；claim 超时整批 best-effort release；独立超时；测试 drain/超时/取消 |
| R2-09 | low | DeleteObjects 按位置解析元素顺序错 | WP-10、WP-13 | 按元素名解析 `Key`/`Code`；单测覆盖 RustFS legacy 与 AWS 顺序、版本桶 DeleteMarker；mocks3 按 RustFS 顺序输出 |
| R2-10 | high | kvcat IAM 不覆盖 `_epoch.json`，启动 exit(2) | WP-02、WP-03 | epoch 移到已授权前缀；kvcat-policy 参数化；403 明确 IAM 提示；最小权限账号门禁启动/重启通过 |
| R2-11 | high | busy/tombstoned/claim 超时被报 store 失败触发背压 | WP-06、WP-09 | 新增 `FAIL_SKIPPED`；Python success 只反映层健康；模板去掉/标定 failure_threshold；并发写同前缀测试 cascade 失败=0 |
| R2-12 | medium | 条件 ListBucket 使缺失对象 403 | WP-02、WP-13 | ListBucket 去 `s3:prefix` 条件或 `StringLikeIfExists`；最小权限账号缺失对象 404；mocks3 加载 deploy/iam 做契约测试 |
| R2-13 | medium | bucket-init admin PUT 丢请求体 | WP-02 | 补 JSON body/content-type；GET+jq 回读断言；kvcat-meta 循环前创建且 strict；只容忍 BucketAlreadyOwnedByYou；1.1.0 冒烟/1.0.7 兼容模式 |
| R2-14 | medium | kvcat epoch 读失败退出 + systemd 限速 | WP-02、WP-03 | 启动有界退避重试+healthz 503；确定性错误才退出；`RestartSec`/`StartLimitIntervalSec=0`/`After/Wants=rustfs.service` |
| R2-15 | low | allow_unclaimed_writes 拒收；max_pending_bytes=0 语义相反 | WP-06 | Python schema/引擎一致支持布尔键；max_pending_bytes 定义一致并删除死条件；单测 |
| R2-16 | low | breaker_write_state/fenced/miss_only/ready 指标丢失 | WP-09 | metrics 定义补齐并断言真实 vLLM stats 路径导出 |
| R2-17 | low | fenced config_info ns_id 非实际 ns | WP-04 | Python 用 `current_ns_id()`；切换日志/gauge 暴露当前 ns；测试 |
| R2-18 | high | 活跃读作业上限不可抢占、排队过期与主层占用 | WP-09 | 对象级全局调度、排队截止期唤醒/过期、准入计入排队字节、移除作业级≤4任务串行、Completion 区分队列过期/传输超时 |
| R2-19 | high | 写作业仅读完全空闲启动导致写饥饿 | WP-09 | 去掉 `active_reads==0`；最小写份额/老化；PUT 截止期从提交起算；排队指标；实测读繁忙 PUT 队列时长与 EMA |
| R2-20 | high | GC 每 tick 读锁内全表扫描 | WP-10 | 计数/叶子堆增量索引；统计 O(1)；只在 usage>hw 操作堆；减少/拆分写锁 retain；按 ns 锁/分片；持锁实测 |
| R2-21 | high | GC 批量墓碑超 delta 日志引发 410 风暴 | WP-10、WP-08 | 单 tick 合并为单条 delta；purge 不追加 delta；日志容量生效；后台快照缓存；410 指数退避告警 |
| R2-22 | low | 读完成时延口径失真、γ 恒不触发 | WP-09 | seconds 从提交起算、排队/执行分开、按逐样本比值与健康回升、deadline 指标；测试 |
| R2-23 | low | 确定性单键失败无冷却/升级 | WP-06、WP-12 | Parent/403/SlowDownRead 本地冷却；多次慢失败 suspect 上报复核；failure 分类指标 |
| R2-24 | medium | admin token 可选回退；未知配置键忽略 | WP-02 | 非 insecure 必须 admin token 且≠data token；`deny_unknown_fields`；admin 独立监听/授权；测试矩阵 |
| R2-25 | low | GET 不按 row_bytes 预校验 CL，最多预留 1 GiB | WP-05 | `get_into` 头预校验 CL==row_bytes；所有响应有 body 上限；错误头立即断连不写槽位 |
| R2-26 | low | 文档/IAM/调度/整改条款漂移 | WP-00、WP-02、WP-12 | 全量同步 install-deploy/config-reference/protocol/runbook/README/Docker/整改条款；文档检查用例 |
| R2-27 | low | delta_log_capacity 未使用；s3_timeout_ms 仅复核 | WP-10、WP-11 | append_delta 使用配置；所有 kvcat S3 调用套超时/退避；文档同步 |
| R2-28 | critical | drain_fenced 粘滞，旧权重采纳新 epoch | WP-04 | drain 绑定 observed epoch/generation；bump 后未再 drain 不切换；显式确认接口；sleep/reset 不授权未来 epoch；单测+集成 |
| R2-29 | high | 共用 kvcat-meta 时互加载/GC/覆盖状态 | WP-03 | meta 键按 bucket 分区、state 校验 bucket、只加载/持久化本桶 ns、不接受他人 ns、启动冲突拒绝；双 kvcat 集成测试 |
| R2-30 | medium | 启动加载错误被当空状态并覆盖 | WP-03 | load 返回 Result；LIST/GET/解码非 404 错误重试/失败；失败 ns 禁 persist；指标；故障注入 503 测试不覆盖 |
| R2-31 | medium | kvcat 单桶与模板多桶错配 | WP-02、WP-03、WP-10 | register 携带 bucket/endpoint 校验；模板每模型一个 kvcat；lint 一一对应；usage 不降停淘汰告警；错配测试 |
| R2-32 | medium | purge 后 trash 回收滞后导致多淘汰 | WP-10 | 记录已 purge 未回收字节/冷却期；从 need 扣除；间隔 Delay/Skip；实测 statvfs/trash 残留 |
| R2-33 | high | EF-6 整改无效，L3 永久闭锁，令牌桶 1 s | WP-09 | 令牌按作业预留/透支/排队登记 pending；L3 仅拒绝当前作业不永久闭锁；背压丢弃回补；FakeEngine pending 测试 N→N+1 |
| R2-34 | medium | 命名空间从不回收 | WP-10 | last_active/无实例/墓碑清零后删除 ns 及 meta 文件；未知 ns 只读不创建；persist 仅脏 ns；shrink |
| R2-35 | low | GET 失败/熔断后继续后续批次 | WP-05、WP-09 | 首失败停止后续（可配容忍窗口）；批次前查熔断；熔断打开直接失败排队作业；测试 |
| R2-36 | low | irq.sh 写 NUMA 节点号到 CPU 列表 | WP-00 | 按 msi_irqs 枚举并按节点 cpulist/队列分配 CPU；失败不吞；文档要求 irqbalance 配置 |
| R2-37 | medium | 存储挂起时 pause/sleep 被积压 PUT 拖住 | WP-06、WP-09 | 写不就绪快速失败排队 PUT/键；put_sem 超时和 PUT 超时计写熔断；最小样本按并发度；时间/字节双重积压界；测试 pause 时长 |

### 1.2 第一轮残留与未修复项映射（含 NOT_FIXED / PARTIALLY_FIXED / WORSE）

| 第一轮编号 | 本轮状态/残留 | 工作包 | 要求 |
|---|---|---|---|
| ZC-1、ZC-2、ZC-3、ZC-4 | NOT/PARTIAL | WP-05 | 完整 GET 零拷贝与流式校验，见 WP-05 |
| ZC-5 | FIXED | WP-05、WP-06 | 保持零拷贝并加不倒退测试与生命周期保护 |
| ZC-6 | NOT_FIXED | WP-08 | 二进制快照/增量、后台缓存、零拷贝下载 |
| ZC-7 | NOT_FIXED | WP-07 | FFI/Python 元数据零拷贝批量接口 |
| EF-1 残留（prune/状态界限） | FIXED 部分 | WP-07、WP-10 | 保持读快路径；absent/own_writes/frontier 有界清理 |
| EF-2、EF-3（WORSE）、EF-4、EF-5、EF-6 | NOT/PARTIAL/WORSE | WP-09 | 对象级调度、份额按需求、先预算后许可、令牌/链修复 |
| EF-7、EF-9（WORSE） | PARTIAL/WORSE | WP-10 | GC 索引化、消灭全表扫描与 O(N·E) |
| EF-8（残留） | PARTIAL | WP-08、WP-10 | 快照后台缓存、按调用超时、delta 容量/单条合并 |
| EF-10、EF-11、EF-12 | NOT_FIXED | WP-09、WP-07、WP-06 | 熔断 O(1)；Python 零分配；先 Completion 后异步 publish |
| EF-13、EF-14 | PARTIAL | WP-11、WP-12 | 亲和性错误处理/测试；连接池/keepalive/超时/配置生效 |
| C-1、C-2 残留 | FIXED/PARTIAL | WP-02、WP-10 | 凭据刷新/启动探测/告警、403/404 自愈、S3 超时、重启持久化 |
| C-3 残留 | PARTIAL | WP-03、WP-04 | fenced 全缺陷清零 |
| C-4、C-6、C-7 | PARTIAL/FIXED | WP-10、WP-09 | GC 物理口径/锁存/trash；熔断 p99/探针；DeleteObjects 元素名解析 |
| C-8 | PARTIAL | WP-06、WP-08 | pending_publishes 有界；body limit/状态优先；跨 ns 丢弃指标 |
| C-9 | PARTIAL | WP-03、WP-11 | 启动重试、全 S3 超时、代际 seq、停机持久化、后台对账优化 |
| C-10 | PARTIAL | WP-06 | 取消 release、退避截止期、failures 指标、写熔断探针、invalid 键 release |
| C-11 | NOT_FIXED | WP-10、WP-11 | DWPD/容量按实例或桶分摊、挂载点→设备解析、try_take 接入、多 kvcat 不重复计量 |
| C-12 残留 | FIXED/PARTIAL | WP-06、WP-09 | 保持 RAII；去掉不可达安全检查；排队写字节口径统一 |
| C-13、C-15 残留 | PARTIAL/FIXED | WP-04 | seed/算法标识、409 返回 fp、重注册周期、滚动升级测试 |
| C-14 | PARTIAL | WP-12 | 前缀/父链构建根因修复、边界键/过期键过滤、混合/滑窗测试 |
| C-16 | PARTIAL | WP-04 | delta/report 返回后复核 ns/seq，旧 ns 响应丢弃并计数 |
| C-17 | NOT_FIXED | WP-12 | 网关分词用真实 tokenizer/不覆盖受信 class；测试 |
| I-1、I-2 | NOT_FIXED | WP-12 | vLLM main 异步初始化条件；finished_at 时钟域 |
| I-3 | NOT_FIXED | WP-06、WP-09 | 背压水位按逐作业标定；去掉模板 failure_threshold 误伤 |
| I-4、I-5、I-6、I-11 | NOT_FIXED | WP-12 | 真实属性/engine_id/connector 导入与键域/warmup 修正 |
| I-8 迁移残留 | FIXED 新部署 | WP-02 | 旧桶 ILM 迁移清理、lockless 名单重启文档、allow_unclaimed_writes |
| I-9 | FIXED | WP-02 | meta 桶参数化进 IAM/模板 |
| I-10 残留 | PARTIAL | WP-02、WP-00 | bucket-init/rustfs.service/IAM/1.0.7 兼容 |
| SA-1 残留 | PARTIAL | WP-06、WP-09 | drain 契约保持；pause/sleep 积压 PUT 快速失败 |
| SA-2、SA-3 残留 | FIXED/PARTIAL | WP-05、WP-06 | SlotRegion 生命周期；RAII completion、锁毒化、循环 panic 防护 |
| SE-1 残留 | PARTIAL | WP-02 | token 强制与分离、明文风险/实例身份/401 信号 |
| SE-2、SE-3 | NOT_FIXED | WP-12 | 客户端提示签名/可信开关；MAC 文档化、流式 BODY MAC/TLS、IAM 收紧 |
| SE-5 | PARTIAL | WP-00 | 清理内网 IP/主机路径/被忽略引用；凭据结构去 Debug；.so 卫生 |
| ST-1、ST-2、ST-3、ST-4 | NOT/PARTIAL | WP-07、WP-10、WP-00、WP-12 | 有界控制状态；kvcat 指标/命名空间回收；死代码/配置漂移；RDMA 占位移除或真实 release 语义 |
| BD-1、BD-2 | PARTIAL | WP-00 | 接入真实 CI、修干净 runner 失败项、构建标志/SigV4 缓存 |
| TS-1、TS-2、TS-3 | NOT_FIXED | WP-13 | 真实组件门禁与 mock 对齐，见 WP-13 |
| I-7 | FIXED | WP-12 | 配置文案/拒绝 https 或按 SE-3 提供显式 TLS |

### 1.3 工程债清单（显式，不允许遗漏）
- kvcat S3 全链路超时/keepalive：`S3Store`/`HttpClient`、复核、GC DeleteObjects、snapshot/state persist、reconcile、register 回退、bump/epoch。
- 真实组件门禁：TS-1/2/3、`tests/mock_vllm` 对齐 vLLM 0.35 真实对象语义、mocks3 加载 `deploy/iam` 并模拟 RustFS 1.1.0/1.0.7 差异。
- IAM 最小权限与 admin/data token：策略按模型桶/前缀参数化、缺失对象 404、admin token 必配且独立、配置未知键拒绝、0600、默认本地监听、实例身份/归属。
- 迁移/配置/CI/构建流程：bucket-init、systemd、Docker、配置 schema/默认值、CI 真正接入、clean runner、ruff/mypy/coverage、wheel/tar/.so、文档。
- GC 索引/规模/ST-1/2/EF-8/9：见 WP-08/WP-10。
- fenced 全部缺陷：见 WP-03/WP-04。
- 基准与真机证据：见 WP-14/WP-15。

---

## 2. 关键设计决策

### D1. GET 零拷贝：`get_into` + 流式 xxh3（ZC-1～ZC-4、R2-25、ZC-3 同步段）
- 在 `crates/kvs3-common/src/s3/http1.rs:189-297` 拆分：
  - `read_head(stream) -> Head { status, headers, prefix: Vec<u8> }`（8 KiB 内头缓冲；只保留 body 前缀）；
  - `S3Store::get_into(bucket, key, expected_len, precheck_headers, dst: &mut [u8], digest_out) -> Result<...>`；
  - 保留受限的 `get_with_limit`/`read_response_limited(max_body)` 给 LIST/错误体/小控制消息，禁止无上限 `min(1,1<<30)`。
- 流程（`crates/kvs3-engine/src/get.rs:100-204` 改为调用 `get_into`）：
  1. 读响应头到 8 KiB 缓冲；解析 status/headers；
  2. 头部预校验：`status==200`、无 `Transfer-Encoding: chunked`、`Content-Length==row_bytes`、`kv-ns`/`kv-key`/`kv-parent` 与本次作业一致、`kv-xxh3` 为 16 hex；若启用 MAC，先对头部声明的 ns/key/xxh3 验证 `kv-mac`（与现有输入等价），失败立即关闭连接（或消费小错误体），**不写槽位**；
  3. 通过后 `SlotRegion::slot_mut(slot)` 取、`&mut [u8]`（见 D7 不变量）；
  4. 头缓冲中已有 body 前缀拷入 `dst[0..k]`，继续循环 `stream.read(&mut dst[off..])`，单次读上限 1–4 MiB（限制单 poll 时长，避免大块网络读取阻塞其他任务），每读到一段立即 `Xxh3::update`（可选同时 `blake3::Hasher` 流式 BODY MAC）；
  5. 恰好读满 `row_bytes` 后比对 digest 与头部 `kv-xxh3`（及可选 body MAC）；通过才把连接放回池；
  6. 任何错误、截止期取消、截断、长度不符、hash 不符均返回对应 `FAIL_*`，**不会把未校验数据交给 vLLM**（槽位在 `JobResult` 前对 vLLM 不可读，事实 19）。
- 取消/超时：读取在 future 内同步进行，`timeout_at` 丢弃 future 后不再写槽位；作业结束才 `push_completion`；不引入迟到写入。
- 删除每响应 `vec![0u8; 65536]` 与 `Vec<u8> body`（GET 路径）；`verify.rs:74` 的全量哈希不再用于 HTTP GET；保留单测证明 `read_response` 不用于行对象。
- 读失败分类保持 C-1/C-2 修复：`Chunked/MissingContentLength/ShortBody` 计熔断+`FAIL_TRANSIENT` 不上报；仅完整 200 且正文 hash 不符才 `mark_absent_key(..., corrupt)` 上报；403/404 NoSuchKey 语义遵守 R2-12 修复后的 IAM 行为。
- R2-25：所有响应设硬上限，GET 头阶段 CL 不匹配立即断开；kvcat snapshot 用二进制流式上限/Content-Length 校验；LIST 限制 64 MiB 量级。

### D2. PUT 保持 ZC-5 并加生命周期保护
- `put.rs:134-208` 保持：先 `put_sem` 许可（受 `job_deadline` 约束），再 `slot_slice`，`xxh3` 一次遍历槽位，`s3.put` 直接发送切片，不 `to_vec`。
- 禁止在 `slot_slice` 后跨 await 释放许可前做整行拷贝；HTTP 重试仍从槽位重发。
- `SlotRegion` 生命周期按 D7 改造；drain/close 等 `active_jobs==0` 且等待槽位访问计数归零；测试断言无行级分配（自定义分配计数/metrics）。
- 不把内核发送拷贝误称零拷贝；可在后续用基准评估 MSG_ZEROCOPY，但本计划验收只要求“用户态零拷贝保持”。

### D3. FFI 元数据零拷贝（ZC-7、EF-11）
- Rust 侧引入固定栈/紧凑类型 `KeyId([u8; 36])`（32B block hash + 4B group），`Presence`/`Frontier`/`ReportBuffer`/claim key 内部以 `KeyId`（Copy）存储；只有发往 kvcat/S3 协议时才 `format!("{}-g{}", hex...)` 一次，且缓存到消息构造器。
- PyO3 接口改造（`crates/kvs3-engine/src/lib.rs:1263-1530`）：
  - `maybe_present(&Bound<PyBytes>)`、`is_absent(&Bound<PyBytes>)`：直接 `PyBytes::as_bytes()` 借用解析，不 `Vec<u8>`；
  - `contiguous_present(keys: Vec<Bound<PyBytes>>, start: usize)`：逐项借用 `as_bytes()`，不 `Vec<Vec<u8>>`、不逐字节 PyLong；
  - `submit_get(job_id, slots: PyReadonlyArray1<i32>, keys: Vec<Bound<PyBytes>>, parents: Vec<Bound<PyBytes>> 或 Rust 派生, prio, deadline)`：取消 `pos`（当前无读取者）与无意义 clone；父键可用紧凑 packed bytes 或由 Rust 按 `sliding_groups` 从有序 keys 计算，并提供与 Python 参考实现的等价单测；
  - `submit_put(job_id, slots: PyReadonlyArray1<i32>, keys: Vec<Bound<PyBytes>>, meta_blob: &[u8])`：用固定布局二进制 meta（`pos:u32, class:u8, parent: KeyId/len+bytes`），消除 `json.dumps` + `serde_json::Value` DOM + parse_put_meta；Rust 提取只做一次紧凑拷贝（36B/键），不按字节 PyLong；
  - `Completion.ok`/`failures` 改为 `PyBytes`/`bytes` 位图（一次读取），Python `get_finished_jobs` 只访问一次并解包；`mark_absent` 不导出或标废弃；`released_tokens` 语义保留。
  - 长提取后如需重计算可 `allow_threads`，但借用对象须先转紧凑所有权；保持 GIL 内极短。
- Python 侧（`policies.py:48-244`、`namespace.py`、`request_state.py`、`vllm_tier.py:191-322`、`metrics.py`）：
  - `ReqState` 缓存 `prefix_order`、`pos_map`、`prev_map`、`prefix_bytes`；`admit`/`plan`/`parents` 不重复排序与 `keys.index`；`contiguous_present` 只传 `keys[idx:]`；
  - `SubmitLoad` 不构造无用 positions；`chunk_ids` 用 numpy 视图/`memoryview`，避免逐元素 `int()`；
  - `WritePolicy.plan` 直接产出 packed meta 与并行 `chunk_ids`，`key_to_kid` 缓存；`_l2_allowed` 不重复查位置；
  - `get_finished_jobs` 缓存 `_count_inflight` 计数，不每次 O(J) 遍历；`Metrics.inc` 预建标签映射/整数索引，避免每次 dict+sorted tuple；`Completion` 只物化一次；
  - 可选 `trust_client_hints` 等安全开关另见 WP-12。

### D4. CONTROL 二进制快照与增量（ZC-6、EF-8 残留、R2-21/27）
- **线格式 v2**：
  - `SnapshotV2`：固定头（magic `KVS3SNAP`、version=2、ns 长度+ns、seq、keys_count、segment_bits/seed、filter_len、flags）+ 小端 u16 过滤段 + 头部/整体校验（如 CRC/xxh3）；`Content-Type: application/octet-stream`，`Content-Length` 精确。
  - `DeltaV2`：固定头（magic/version/ns/seq/count）+ 变长记录（remove=KeyId 36B；add=KeyId+len/pos/parent/class/xxh3 定长/变长）；解析直接借用切片到 `KeyId`/`ObjMeta`，不算 JSON。
  - 引擎 `Snapshot`/`Delta` 结构共享或兼容解码：新二进制优先；滚动升级期可识别旧 JSON 并迁移，v3 设为版本门控（E 阶段移除旧路径）。
- **kvcat 侧**：
  - 将 `NsState` 的 present key 索引进 D5 的有序结构（`BTreeMap<KeyId, Obj>` 或 `HashSet`+有序索引）；快照构建从有序索引迭代器单次生成 Fuse16，不先 `present_keys()` 生成 `Vec<String>` 再排序/克隆；
  - 每 ns 后台 snapshot worker：seq 变化 debounce（如 200 ms）/最小间隔（1 s）构建 `Arc<Bytes>` 缓存，整个构建 `spawn_blocking` 且不持全局 namespaces 读锁（先获取/快照索引的不可变版本或分批短锁）；`GET /v1/ns/<ns>/snapshot` 返回缓存 `Arc<Bytes>`，不再同步全量重建；
  - 缓存带 `seq`；若 seq 变化且新快照未就绪，可返回最近版本并让引擎按 `snap.seq` 用 delta 追平，或按协议返回 503/410；禁止请求内重建。
  - 持久化 `snap-latest` 用二进制 v2；`state-latest.zst` 用版本化 Rust 二进制/紧凑 JSON 之外格式（含 `format_version`、`s3_bucket`、`kvcat_id`、`seq`、ns 索引），持久化只在脏 ns/后台序列化（不在 API 读锁深拷贝全部对象）。
  - delta：`append_delta_batch(adds, removes)` 单条记录覆盖整批 GC；`purge` 不再 `append_delta`；`log` 容量用 `cfg.delta_log_capacity`（按 delta 条数/字节双阈值），超限返回 410；单条过大时触发 410 让客户端走快照；响应流式写出/分页，避免巨型 body。
  - 引擎 `delta_loop` 使用 `DeltaV2` 零拷贝解析；校验 `delta.ns==current_ns`、`delta.gen`，返回后复核 ns/seq 防止旧响应覆盖（C-16）；410 指数退避+指标。
- **S3 快照回退**：`snap-latest` 键位于 `kvcat-meta/<s3_bucket>/<ns>/snap-latest`（按 D6 分区）；引擎按 `catalog_meta_bucket` 读二进制 v2，验证 `snap.ns==ns_id`、seq 合理后 apply，再追 delta。

### D5. GC 索引、单 delta、purge 不追加、trash 滞后（R2-04/07/20/21/27/32/34、EF-7/EF-9、ST-2）
- `NsState`（`crates/kvs3-kvcat/src/state.rs:88-297`）改为维护：
  - `objects: HashMap<KeyId, Obj>`（或保留 String 键但内部固定 KeyId，协议边界转换）；
  - O(1) 计数：`present_count`、`tomb_count`、`total_present_len`、`tomb_phys`、`purged_pending_reclaim_bytes`；
  - `child_count` 增量维护（插入/墓碑/清理时更新；删除所有全表 `retain`）；
  - 叶子堆 `BinaryHeap<LeafEntry>`，键 `(class.order(), t_access, KeyId)`（最大堆取反/最小堆），懒删除校验 `(state Present && child_count==0 && t_access==entry.t_access)`；`insert_present`、`tombstone`、`purge`、`touch/access` 时增量入堆/更新；父节点在子节点墓碑后 `child_count==0` 时**立即在同一 tick 入堆**；
  - 到期索引：claims `BTreeMap<exp_ms, KeyId>`、frontier `BTreeMap<last_ms,...>`/惰性堆、tomb 到期堆；清理按到期范围，不每 tick 全表 retain；
  - 分片/按 ns 锁或可写锁批量提交（减少全局 `namespaces` 读写锁阻塞）；统计快照 O(1) 返回。
- GC tick 流程（`gc.rs:152-355`）：
  1. 独立复核任务不阻塞 gc_tick（D5 末尾）；
  2. 取 usage（statvfs/mock）、total、accounted；更新 ew/hw 写开关；
  3. 仅在 `usage > hw` 时启动淘汰；**锁存**：置 `gc_latched`，目标 `need = (usage - lw)*total - tomb_phys - purged_pending_reclaim_bytes`，循环弹叶子堆：每弹一个检查有效，`tombstone` 累积到 batch，父节点入堆，直到 `need<=0` 或堆空或达到每 tick 时间/数量预算；`tombstone` 按 D4 仅追加一条合并 delta；**不**每对象 append；
  4. 墓碑 grace 与访问续期（保持现状语义），到期项按到期索引批量 DeleteObjects；`parse_delete_result` 按元素名解析（R2-09）；`purge` 只从内存/索引删除，不 append delta；
  5. 记录每批 purge 的字节/时间到 `purged_pending_reclaim`，直到 statvfs 实测下降或冷却期（如 2×回收周期/可配置）后再从 need 扣除，避免 R2-32 多删；GC interval 用 `MissedTickBehavior::Delay/Skip`；
  6. 写回 O(1) 计数/指标；不再每 tick 全表扫描或全表 retain。
- **复核独立任务**（R2-07）：
  - `verify_task` 独立 tokio 任务；FIFO `VecDeque` + `HashSet` 去重；并发 4–8；单次 HEAD/GET 超时 1–2 s；队列容量有界；每实例令牌桶限速；负缓存 10 min；
  - HEAD 200 时先比较 `content-length` 与 `x-amz-meta-kv-ns/kv-key/kv-xxh3/kv-len`（若配置 MAC 校验 `kv-mac`）；头部不一致即确认；仅原因 xxh3 且头部一致才对对象流式 GET（复用流式哈希读取，不整对象进内存）；失败重队；确认后墓碑，驳回记指标；使用新鲜 `real_now_ms()`；
  - 引擎侧 FAIL_CORRUPT 比例异常置 `miss_only` 并告警（配合 R2-06/16）。
- **命名空间回收**（R2-34）：记录 `last_active_ms`；retire/epoch bump 后、对象全部 purge、无活跃实例且无 claim 时删除 ns 与 meta 下 snap/state；未知 ns 的只读请求不创建条目；persist 只写 dirty ns；大量删除后 `shrink_to_fit`。
- **ST-2/EF-9**：Metrics 的 Vec 改有界环形/直方图桶；claims/instances/frontiers 增量清理；`frontier_counts` 有 TTL/上限；持久化不深拷贝全表。

### D6. fenced 两阶段提交、epoch 分区与状态机（R2-01/02/05/17/28、C-3/C-13/C-15/C-16）
- **meta 隔离**（R2-01/29）：
  - 键：epoch `kvcat-meta/_epoch/<s3_bucket>.json`；状态 `kvcat-meta/<s3_bucket>/<ns>/state-latest.zst`；快照 `kvcat-meta/<s3_bucket>/<ns>/snap-latest`。
  - `_epoch/<bucket>.json` 内容 `{version, epoch, s3_bucket, updated_at, writer}`；加载时要求 `epoch >= max(持久化 state/ns 中 fenced epoch)`，否则拒绝；写入在单写入者/条件 PUT（ETag If-Match CAS，1.1.0 支持则由门禁验证；不支持时强制单 kvcat 配置/启动校验并告警）下单调递增；kvcat-meta 桶保持 strict durability（bucket-init/文档）。
  - state 文件包含 `s3_bucket`、`kvcat_id`、`format_version`、`epoch`；加载只接受本桶 state；发现他人 ns 或 state 桶不匹配：记录并拒绝启动/忽略该 ns，persist 只写本 kvcat 注册/拥有的 ns；`reconcile_all` 不替他人 ns `ensure_ns`。
  - 迁移：启动时检测旧根 `_epoch.json`/旧 `kvcat-meta/<ns>/...`，若 descriptor/state bucket 匹配本桶，迁移复制到新键并保留旧键只读；升级顺序 kvcat 先兼容旧引擎读路径，待全部升级后再清理；写迁移测试。
- **状态机**（`lib.rs:121-140`、`517-563`、`677-801`；`vllm_tier.py:338-345`）：
  - `fenced: bool`、`drain_generation: u64`、`observed_global_epoch: u64`、`pending_epoch: Option<u64>`、`drain_epoch: u64`。
  - `fence()`（drain_jobs 调用）：`fenced=true; drain_generation+=1; drain_epoch = observed_global_epoch`（或当前已知 pending）；不清 pending。
  - `initial_init`：记录起始 `drain_generation` 与读到的 epoch；计算临时 ns 并 fetch snapshot/register；成功仅当 generation 未变且无 pending 新 epoch 才 `fenced=false`、commit ns/local_epoch/presence；否则保持 fenced（R2-05）。
  - heartbeat 看到 `r.epoch > local_epoch`：置 `fenced=true; pending_epoch=Some(r.epoch)`；仅当 `drain_generation` 对应一次“观察到该 bump 之后的 drain”（`drain_epoch >= r.epoch`）或显式 `confirm_weights_loaded(epoch/version)` 时才进入切换；否则保持 fenced 并计数/告警（**R2-28**：sleep/reset 产生的旧 drain 永不授权未来 bump）。
  - 切换**两阶段**（R2-02）：阶段 1 构造候选 `new_ns = recompute_for_epoch(r.epoch)`，保持当前 ns/local_epoch/presence 不变；用按调用超时分别 `register(new_ns)` 与 `fetch_snapshot(new_ns, allow_s3_fallback=true)`（校验 ns）；失败则记录 `switch_pending=Some(epoch)`、保留 fenced，下一次心跳带退避/抖动重试，不提交；阶段 2 两者成功后，在锁内检查 generation（切换期间新 drain 不被吞掉）并原子替换 `ns/local_epoch/presence/frontier/report_buf`，应用快照，清除该切换对应的 fenced/drain；记录 `fenced`/`switch_pending`/`epoch` 指标。
  - 显式权重确认：引擎暴露 `confirm_weights_loaded(epoch/version)`（Python 暴露方法/或测试配置），支持“先 bump 后逐台换权重”的滚动流程；同时保留“bump 后新 drain 才可切换”的安全路径。
  - `delta_loop`/`report_loop` 在 await 前记录 ns/seq，返回后若 ns 已变丢弃旧响应（C-16）；PUT 保持作业起始 ns，跨 ns publish 丢弃并计指标。
  - `KvcatClient` 按调用超时参数（snapshot 5–10 s、register 2 s、claim/publish 1 s、release 1 s、heartbeat/delta 500 ms–1 s）；删除无效外层 timeout 包装；快照流式二进制下载。
  - fenced initial/切换 S3 回退：允许读同 ns 的 S3 `snap-latest`，必须校验 `snap.ns==ns_id` 且 `catalog_meta_bucket` 配置正确，再追 delta。
  - R2-06：ns 字段增加构造期可确定的 `prefix_hash_algo` 与 `pyhashseed_fingerprint`（`PYTHONHASHSEED` 是否存在及其哈希，或 vLLM cache config 的 hash algo），不把 `NONE_HASH` 值放回旧位置；本地校验期望算法；409 响应带已存 fp；admin 提供清描述符/retire 清理 fp；miss_only 实例周期重注册；迁移滚动升级测试（旧实例新实例混跑）。
  - R2-17：Python `ns_id`/`config_info()` 调 `engine.current_ns_id()`，epoch 切换发日志/gauge。

### D7. SlotRegion 生命周期与 SA-3/SA-1 防护
- `slots.rs:24-93`：去掉 `Clone/Copy` 的裸安全借用；改为 `Arc<SlotRegion>` + 内部访问计数/`RwLock<Option<Arc<...>>>` 或 generation guard；`slot_mut/slot_slice` 标为 `unsafe` 或封装为受守卫 RAII 借用，所有 GET/PUT 访问槽位计入 `slot_access` 计数；`close()` 先置关闭/停止派发，等待 `active_jobs==0` 且 `slot_access==0`（受作业截止期约束，超时打日志/指标并拒绝释放区域），再置空 `slot_region`、`shutdown_timeout`。
- `Engine.start` 校验 region 可写、连续、长度 ≥ rows*row_bytes；仍接收 memoryview 地址/长度但保存导出保护（Python `start_background_init` 持有真实 memoryview 至 close；真实 vLLM BufferError 测试）。
- SA-3：作业完成/计数用 RAII guard（Drop 推送失败 completion/递减计数），所有锁改 `parking_lot` 或 `unwrap_or_else(PoisonError::into_inner)`；dispatcher+5 后台循环 `catch_unwind`；`close` 后调用返回安全错误；`release_token`/`await_releases` 实现真实等待或移除死接口（ST-4 决策）。

### D8. 对象级调度、预算、份额、熔断、背压（EF-2/3/4/5/6/10/12、R2-18/19/22/33/35/37、I-3）
- **对象级全局调度**（`lib.rs:957-1061`、`get.rs:206-239`、`sched.rs`）：
  - 作业入队后，其待取对象按 `(deadline slack, remaining bytes SRPT, submitted age)` 进入全局就绪队列；全局 `Semaphore(max_inflight_reads)` 控制对象级并发；每个对象独立 future/task（`FuturesUnordered`/JoinSet）而非作业内 K_WAY 锁步；对象完成递减作业 `remaining_bytes` 与全局 inflight q 字节；作业完成时汇总 outcomes，RAII 推送 Completion。
  - 排队作业按最早 deadline `select!(notify, sleep_until(earliest_deadline))` 唤醒；到 deadline 未派发/预计不可完成的作业直接 `FAIL_CANCELLED` 并区分 `queued_expired`；drain cancel_queued 同样走此路径；准入 `q` 包含“排在该请求前的全部未完成读字节”（队列+在途）。
  - 读熔断打开时 dispatcher 将排队读作业失败；某作业首个非 OK 结果后停止派发其剩余对象（可配 `get_failure_tolerance=0`），已发出对象可完成但标记取消，R2-35。
- **写调度**（`lib.rs:977-996`）：恢复仅看读队列或最小写份额/老化：
  - 去掉 `active_reads==0`；条件：`q.active_puts < max_active_puts && (q.reads.is_empty() || oldest_put_wait > write_aging_s || write_tokens 充足 EnoughForMinShare)`；
  - PutJob 增加 `submitted`，deadline 从提交起算；排队超期直接失败并释放 presence pending/inflight_write_bytes（RAII）；导出 put 排队时长分位。
  - 读占空比高时允许 min share（≤max_inflight_puts 个对象在途）。
- **EF-5 份额**：`budget.rs:79-81`、kvcat `state.rs:833-918` 按需求而非 `link/N_active`：实例上报 `read_demand = min(link, backlog/eta demand 或 EMA)`（加合理下限），kvcat `weighted_max_min(demands, weights, link)`；无心跳回退使用最近 grant/配置份额，不再固定 link/fleet；`b_share` 用 grant 与实际 EMA/min；`q_max` 保守上限；Python admission 用真实 b_share。EF-4：先预算后许可（或预算预留+许可超时）、EMA 下限（至少一行/基准窗口）、`Notified` 在检查前创建、tick/释放 `notify_waiters`。
- **EF-6/R2-33 写令牌与 L3**：
  - 令牌桶容量覆盖一个典型 cascade 作业（`max_num_batched_tokens/tokens_per_chunk` 行）或按作业预留/允许短时透支；L5 超额键排队交给引擎按速率发送并登记 pending，受 `max_pending_bytes`/新的排队字节上限约束；
  - L3 发现父缺失只返回空计划拒绝当前作业，不设 `store_frontier_ok=False`；支持背压丢弃后从 CPU 主层补写仍在的缺失父键（提供补写标记/接口）；pending 语义加入 FakeEngine，测试 “作业 N 被 L5 截断 → 作业 N+1 正常写/补齐”；
  - `max_pending_bytes` 按时间×速率上限、按 `submitted` 过期；R2-15 配置开关；删除死条件。
- **EF-12/claim/Completion**（`put.rs:27-326`、`lib.rs:803-887`）：
  - 新失败码 `FAIL_SKIPPED=7`：busy/tombstoned/claim 不可用/策略不写返回 skipped（ok=false、failures=SKIPPED）；Python `success` 仅当无 `FAIL_TRANSIENT/FAIL_CONFIG/FAIL_CORRUPT`（层不健康）时为 True，`transfer_bytes` 只计实际写入；JobResult.success 对 skip 为 True（不触发 vLLM failure detector），successful_keys 只含实际 ok；
  - claim：作业开始批 claim，但取消/超时/异常 finally 释放全部已授予；claim 超时/长度不符整批 best-effort release；TTL ≥ 作业最坏时长或 publish 续约；publish 在构造并 push Completion 后由异步 publish worker 发送（persistent bounded queue，失败回填有上限，指标/丢弃日志），drain 结束时 flush/保留安全；release 异步/独立超时；fenced 跨 ns publish 丢弃指标；
  - R2-37：每键/批前检查 write ready/写熔断；写不就绪 dispatcher 快速失败排队 PUT；put_sem 超时、PUT 超时、claim 失败按并发度计入写熔断；连续超时快速打开；按时间/字节双重积压界；模板 `failure_threshold` 去除/标定（I-3）并与 vLLM 背压水位（≥ NETWORK 默认/实测 p50×4）同步；
  - C-8：pending_publishes 有界；axum `DefaultBodyLimit`；客户端先看状态码再解析体；非当前 ns 积压丢弃有日志/指标；拒绝 413 明确处理。
- **EF-10 熔断**：`breaker.rs:80-110` 改固定时间桶/环形窗口增量统计（O(1) record，不分配/排序全窗口）；p99 用有界样本/分位结构且索引 `ceil(0.99*n)-1` 正确；读写探针分离，写探针做真实小 PUT（或独立阈值）而非 LIST；状态用原子/轻量锁减少调度线程争用；R2-16 指标补齐。
- **R2-22 统计**：Completion 增加 `submitted`、`queued`、`executed`、`failure_class` 语义；`seconds` 为 submit→completion 总时延，`transfer_time` 保持执行时延；被 deadline 截断单独计数；γ 用逐样本 `actual/t_rec` p99 或分长度桶比较，健康时可回升；`request_seconds` 总时延与排队时延 gauge；`load_deadline_total` 递增。

### D9. IAM、鉴权、安全（R2-10/12/24/26、SE-1/2/3/5、R2-31）
- **IAM 模板**：
  - 实例策略按模型参数化：`arn:aws:s3:::__BUCKET__/kv/*`（Get/Put）、`arn:aws:s3:::__BUCKET__/_ns/*` 只读（Get），如需写改为 kvcat 写描述符；ListBucket 去掉 `s3:prefix` 条件（或 `StringLikeIfExists`，以 RustFS 1.1.0 门禁验证），确保缺失对象返回 404；meta `kvcat-meta` 读 `kvcat-meta/kvcat-meta/__BUCKET__/*`（或实例所需前缀），桶名参数化。
  - kvcat 策略：数据桶 `kv-__BUCKET__/kv/*`；meta 桶 `kvcat-meta/kvcat-meta/*` 与 `kvcat-meta/_epoch/*`（或 `kvcat-meta/*` 按最小必要）；不再写死 `kvcat-meta/kvcat-meta/*` 漏 epoch；mocks3 加载这些 JSON 直接测试。
  - 模板每模型独立 kvcat（`catalog_url` 占位符），`kvcat.toml` s3_bucket/meta 桶参数化；lint `--fleet` 校验 catalog_url↔bucket 一一对应；register 请求带 `bucket`/`endpoint`，kvcat 不匹配 409，实例 miss_only/告警；GC usage 连续不降停止淘汰并告警；可选长 TTL 兜底默认关闭。
- **鉴权**：
  - 非 insecure 时 `validate()` 要求 `auth_token(_file)` 与 `admin_token(_file)` 均存在、非空、两者不相等；`Config`/`TierConfig` 加 `deny_unknown_fields`/严格键检查；token 文件权限 0600，生成示例 `umask 077`；默认监听 `127.0.0.1:7070`；admin 路由独立端口或来源白名单；healthz/metrics 不要求 token，其他数据面 Bearer，admin 独立 Bearer；常量时间比较；admin 操作审计日志；实例身份：claim/publish/register/heartbeat 校验 owner/ns 归属（从认证实例映射，不信任路径任意 id）；401 明确错误/metric/告警。
- **SE-2**：`trust_client_hints` 默认 false；网关 `plugin.py` 对注入的 kvs3 字段 HMAC 签名（tenant key），引擎/Python 配置共享密钥文件并验签；未签名/无网关时忽略客户端 `class/persist`（默认 auto/false，按配置截断 `max_offload_tokens`）；按租户配额 class/persist；文档把网关列为多租户必选；测试伪造字段被拒。
- **SE-3**：
  - MAC 文档化 + `KVS3_MAC_KEY_FILE`（0600）配置；字段长度前缀；GET 在头预校验使用头部 xxh3 验证 `kv-mac`；可选 `body_mac` 模式用流式 keyed-BLAKE3 在 `get_into` 同遍读取中计算并比对（不额外遍历）；PUT 流式/槽位 BLAKE3 生成；多租户强制开启并在 lint 校验。
  - IAM 按实例只授权自己的模型桶；`_ns/*` 写权限收紧到 kvcat（实例只读）；register S3 回退改只读/由 kvcat 写描述符。
  - TLS/mTLS：`http1` 集成 rustls（或统一可选 TLS 层），配置显式 `tls`/证书校验；kvcat 可选 TLS 监听；启用 https 时 `http://` 兼容策略显式；配置校验与文档一致；1.0.7 兼容测试按能力矩阵；多租户部署强制 TLS 或明确受信网络配置。

### D10. kvcat S3 全链路超时/keepalive/持久化（C-9、R2-14/27/30、EF-14）
- `kvs3-common/src/s3/http1.rs`：
  - `HttpClient` 按配置 `max_idle_per_host = io.connections`（不再写死 8）；TCP keepalive（socket2 setsockopt）、连接空闲/读/写超时；池化连接静默断开：设置读超时/心跳或对幂等 GET/PUT 首次失败换新连接一次（受截止期约束），避免阻塞到 fetch_deadline；连接池健康检查（可选）；
  - `S3Store` 提供带 `timeout_ms` 的 `call/get/put/delete_objects/list` API；kvcat 所有调用统一套 `cfg.s3_timeout_ms`（含 DeleteObjects、持久化、快照、复核、reconcile、epoch）加退避重试上限；响应体大小上限；错误分类保留（403/404/5xx/截断）。
  - SigV4 signing key 按日期缓存；可选 `target-cpu=x86-64-v3` + 运行时 CPU 检查/构建矩阵（BD-2）。
- `main.rs`：
  - `load_epoch` 与 `load_all_persisted` 改为 `Result`，统一有界指数退避（1→30 s），404 区分；确定性 403/配置错误打印 IAM 提示退出；非确定性暂时失败不 bind 或 healthz 503；加载失败的 ns 打标禁止 persist 覆盖；
  - 启动顺序：加载/重试 → bind/healthz → 后台 reconcile；rebind 后 reconcile 并发/可恢复；
  - 优雅停机（signal）先停止接收、落盘 snapshot/state（带 `format_version`/seq/世代 id），再退出；delta 带 `gen` 防 seq 回退/时间线复用；启动发现 seq 回退拒绝旧视图。
- `kvcat.service`：`RestartSec=5`、`[Unit] StartLimitIntervalSec=0`、同机 `After=rustfs.service`/`Wants=rustfs.service`、`Type=notify-reload` 如支持；`rustfs.service` 同上游。`kvcat.toml` 权限/示例同步，`umask 077`。

### D11. TS 测试体系对齐真实 vLLM 0.35 与 RustFS（TS-1/2/3）
- `tests/mock_vllm`：
  - 按 vLLM 0.35 真实对象重建：`OffloadingSpec`/`config.parallel.tp_size`/`replicated_layout`/`config.engine_id`/`groups/groups[].tokens_per_block`/`sliding_window_size_in_chunks`/`blocks_per_chunk`/`backpressure` 等真实属性与签名，不提供不存在的 `tp_size`/`instance_id` 假属性；
  - `primary_kv_view` 用真实 `memoryview`/可释放 buffer 对象，具备 `shape`/`nbytes`/buffer 协议/`release()`/BufferError 行为；测试 start 校验 region 长度、关闭后访问保护；
  - `OffloadingConnector` mock 放真实路径 `vllm/distributed/kv_transfer/kv_connector/v1/offloading_connector.py`，移除错误路径 `vllm/v1/kv_connector/...`（或保留期仅用于负向测试）；
  - `JobResult`/`ReqContext`/`None_hash`/`kv_cache_utils` 签名对齐 vLLM 0.35 与 main 字段集；`FakeEngine` 增加 pending-writes 语义、async publish 语义、claim skip、epoch/fence 状态机。
- TS-2 真实组件门禁：
  - `tests/contract` 在真实 `vllm==0.35.0` 环境导入 `kvs3.connector`/`RustFSKVTier`，执行真实 `memoryview` start/drain/close、Lookup/Store/Promotion 流程、L5 截断后下一作业、两实例并发写同一前缀、fenced 切换失败重试、kvcat 重启恢复；
  - Rust 侧增加 `Engine` 的 drain/close/run_put_job/get_into 单测；Python 单测确保能区分新旧实现（如 drain 时长边界、401/200 矩阵、claim 超时 skip、close 后访问）。
- TS-3 mocks3：
  - 加载 `deploy/iam/*.json` 实现 RustFS 风格 IAM 评估；模拟 1.1.0 语义：缺失对象在带 `s3:prefix` 条件 ListBucket 下 403、无条件 404；DeleteObjects legacy 顺序（Error: Code,Key,Message；Deleted: DeleteMarker,Key）与版本桶 DeleteMarker；admin durability/etag PUT 需 JSON body、空体 400、GET null 回读；普通桶 If-None-Match；bucket 不存在/键不存在/403；以及 1.0.7 不支持 admin/lockless 能力开关；
  - `tests/mocks3` 目录补真实测试文件（修复 `pytest tests/mocks3` 退出码 5）；CI 中运行 IAM 契约用例。

### D12. 构建/CI/文档/部署工件（BD-1/BD-2/SE-5/R2-26/36）
- 添加真实 CI 入口（`.github/workflows/ci.yml` 或项目选定平台，与 `ci/pipeline.yml` 对齐）：先构建 wheel，再 `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --workspace`、`pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100`、contract/engine/mocks3、mocks3 IAM、shellcheck、`ruff`/`mypy` 配置；clean runner 不依赖 `/etc/kvs3`，测试凭据用临时目录；`conftest.py` 断言构建 ID/加载 `.so` 与 wheel 一致；`build-image.sh` tar 排除 `*.so`/pycache/测试缓存；Docker 手册安装 `kvcat.token`/admin token 0600 与 `catalog_token_file`/`catalog_meta_bucket` 覆盖选项；`configure generate` 输出完整鉴权与 meta 字段。
- `bucket-init.sh`：JSON body + 回读断言；kvcat-meta 先建且 strict；`create-bucket` 仅容忍 `BucketAlreadyOwnedByYou`；显式 `AWS_ACCESS_KEY_ID/SECRET`；mktemp；1.1.0 检查 admin 能力，1.0.7 检测缺失路由/WARN 并跳过（明确记录），确保 process strict；旧 30 天 Expiration 清理迁移说明/可选脚本。
- `irq.sh`：按 `/sys/class/net/$NIC/device/msi_irqs` 枚举，写 `node$NUMA/cpulist` 或队列分配节点上不同 CPU；不吞错；文档要求停用/配置 irqbalance。
- 文档：install-deploy/config-reference/protocol/ops-runbook/README/model-adaptation/Docker README 同步鉴权、127.0.0.1、/admin Bearer、catalog_token_file/catalog_meta_bucket、/v1/epoch、/claim/release、ListBucket 权限、对账语义、requires-python、只支持 http/TLS 配置、dev-plan/FINAL_PLAN 整改条款；移除内网 IP/主机名/开发者路径/被忽略凭据引用；`Credentials`/`CredFile`/kvcat Config 不派生 Debug 或脱敏；文档测试/脚本校验关键字段。
- 配置：Python `TierConfig` 与 Rust `EngineConfig` 键集合一致（`allow_unclaimed_writes`、`max_pending_bytes` 语义、TLS 字段、trust/hints、timeout/keepalive/connections 等），单元测试双向 schema 对齐；`max_pending_bytes=0` 明确规则并一致实现。
- 真实修复 `tests/env/tier2.sh`/`tier2_check.py`：覆盖 1.1.0 admin 与 1.0.7 兼容、最小 IAM 缺失对象 404、admin 回读、真实 bucket-init 冒烟；避免把 lockless 当必需。

### D13. 其他 R1 残留处理
- **C-11**：`dwpd.rs` 卷挂载→设备映射（`/sys/class/block`/`major:minor` 或显式 `devices` 配置），`try_take` 接入 write meter/预算，按 kvcat 实例/桶分摊容量与 DWPD（配置 `capacity_share`/`usage_scope` 或使用 RustFS 桶 usage），多 kvcat 不同时按全局 usage 各算整份 target；测试两 kvcat 共享盘不重复计量。
- **C-14**：前缀/父链从公共请求上下文与当前 job keys 构建，过滤边界键/过期键；缓存于 ReqState；混合/滑窗模型测试；与 Python 参考实现一致性测试。
- **C-17**：网关默认 tokenizer 改为真实模型 tokenizer（configure 提供 tokenizer 配置/从 vLLM tokenizer 注入），不以 UTF-8 字节数作为 token；`plugin.rewrite` 仅注入受信字段并保留/校验证书策略，单测。
- **I-1/I-2**：`compat.HAS_BG_INIT_HOOK` + `async_init` 判定启动；`finished_at` 在 main 使用 `time.monotonic`（Rust 返回单调时间戳或 Python 转换，JobResult 字段兼容，测试时钟域）。
- **I-4/I-5**：读取真实 `spec.config.parallel.tp_size`、`spec.replicated_layout`、`config.engine_id`（可加 hostname/DP rank 后缀并配置覆盖），移除假 getattr 回退（旧版本缺失时 warning+默认由版本分支明确）；`tokens_per_chunk` 取 `groups[0].tokens_per_block * blocks_per_chunk`；kvcat `GET /v1/admin/instances`、清理过期实例、日志打印 id；mock 同步。
- **I-6**：connector 导入真实路径；`likely_cold_hit` 用 `block_hashes[hpc-1]` 正确构造 `make_offload_key`，按组探测；真实 block hash 单测与 CI 冒烟。
- **I-11**：warmup body 加正向 `priority`，`max_offload_tokens` 移入 `kv_transfer_params`；文档要求 priority 调度策略；测试。
- **ST-4**：删除/feature-gate 未被引用且误导的 `rdma.rs` 占位；实现真实 `released_tokens`/`await_releases` 语义（HTTP 同步路径不需要 deferred release 时返回 0 并测试；若保留异步接口，必须有 release token 完成等待）；文档明确不支持 RDMA。
- **SA-3/EF-13/EF-14/C-8/C-10 残留**：按 D5/D8/D9/D10 落项；亲和性 `sched_setaffinity` 失败记录/指标/按 cpuset 交集处理，多 DP 分配不同 CPU；连接池按配置并加 keepalive/静默断开重试。

---

## 3. 分阶段工作包（含依赖、风险、回滚）

> 阶段顺序以“先建立门禁与正确性基线，再并行零拷贝/部署/fenced/GC 主线，最终真实门禁与基准收口”组织；各 WP 的验收不随阶段降低。

### 阶段 A：基线与门禁（无行为变更，可立即开始）

#### WP-00 构建/CI/文档/配置/脚本/死代码卫生
- 文件:行：`ci/pipeline.yml:13-43`、`Cargo.toml:41-44`、`pyproject.toml:9`、`deploy/docker/build-image.sh:178`、`deploy/docker/README.md:46-54`、`deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:25-27`、`python/kvs3/tools/configure.py:935-951`、`deploy/rustfs/irq.sh:4-13`、`deploy/rustfs/rustfs.service:1-13`、`tests/conftest.py:1-13`、全部 docs 对应 R2-26。
- 设计：补 `.github/workflows/ci.yml` 或项目 CI 入口；本地 `ci/run.sh` 一键 fmt/clippy/test/pytest/coverage；`ruff`/`mypy` 配置；clean runner 测试凭据临时化；修复 `pytest tests/mocks3` 空目录（WP-13 加测试）；`build-image.sh` 排除 `.so`/缓存；`configure` 支持 `catalog_token_file`/`catalog_meta_bucket`/TLS/trust 字段；文档和脚本清理；`rt/sigv4` 性能项（BD-2）在 WP-11 落地；`irq.sh` 重写；`rustfs.service`/`kvcat.service` systemd 定稿；配置 schema 双向对齐（用 WP-06/WP-12 的键）。
- 依赖：无（可先提交 CI 骨架）；风险：CI 环境缺少 Rust/Python 工具链、1.0.7 环境差异；回滚：单独提交，失败则 revert 对应配置/CI 文件，不影响二进制协议。
- 验收：干净 runner 全套通过；shellcheck；文档关键断言脚本通过；`.gitignore`/`.dockerignore` 检查。

#### WP-13a 测试基座/真实 vLLM mock 对齐（前置部分）
- 文件:行：`tests/mock_vllm/vllm/v1/kv_offload/base.py`、`tiering/base.py`、`tests/conftest.py:186-199`、`tests/support/harness.py:115`、`tests/engine/fake_kvcat.py`、`tests/contract`、`tests/e2e`、`tests/unit`。
- 设计：按 D11 重建 mock_vllm 真实对象语义（memoryview/attributes/signatures/connector 路径），FakeEngine 增加 pending/claim skip/fence/epoch；harness 启动支持 insecure 与 token 两种模式；构建 ID 断言；补 `tests/mocks3` 目录。此 WP 在其它 WP 前先完成 mock 基础设施，后续新增测试随之落地。
- 依赖：无；风险：真实 vLLM 0.35 API 细节与测试环境版本漂移；回滚：mock 适配单独提交，保留旧测试基线快照。
- 验收：现有测试无回归；mock_vllm 与真实 vLLM 0.35 属性对照表；真实 `memoryview` 测试可运行。

### 阶段 B：部署阻断、安全、持久化、fenced

#### WP-02 kvcat 部署工件、IAM 最小权限、token 强制、meta 模板
- 文件:行：`deploy/iam/instance-policy.json`、`kvcat-policy.json`、`deploy/kvcat/kvcat.toml:1-25`、`kvcat.service`、`deploy/rustfs/bucket-init.sh:3-34`、`crates/kvs3-kvcat/src/config.rs:1-280`、`api.rs:20-103,238-261`、`main.rs:89-108`、`deploy/vllm/*.json`、`python/kvs3/tools/lint.py:70-88`、docs 对应 R2-10/12/13/14/24/26/31。
- 设计：按 D9/D10/D12 实施：epoch/meta 前缀授权；ListBucket 去条件/IfExists；bucket-init JSON 回读/strict/1.0.7 能力检测；token 必配独立、未知键拒绝、admin 独立监听、默认 127；模板每模型 kvcat/catalog 占位符/bucket 校验；kvcat service 重试；文档同步。
- 依赖：WP-03（meta 键布局）需先约定格式；可与 WP-03 同批提交；风险：RustFS 1.0.7 无 admin 接口导致脚本失败；回滚：脚本支持 `KVS3_RUSTFS_VERSION=1.0.7` 跳过 admin 并保留旧 IAM 只读兼容（不开放宽权限），可回滚单文件。
- 验收：最小权限账号在 1.1.0 上启动 kvcat、bump、缺失对象 404、bucket-init 回读 mode/algorithm；1.0.7 兼容脚本退出 0 并告警；token 矩阵测试全通过；lint 拒绝错配模板。

#### WP-03 kvcat 持久化/epoch 分区/启动重试/优雅停机
- 文件:行：`crates/kvs3-kvcat/src/state.rs:947-1022`、`snapshot.rs:7-139`、`main.rs:89-204`、`config.rs:55-180`、`reconcile.rs:73-136,253-277`。
- 设计：D6 meta 分区 + D10 加载 Result/重试/脏保护/停机持久化；state 元数据校验；reconcile 不加载他人 ns；`list_persisted_namespaces` 跳过 `_epoch` 与非本桶；迁移/版本化 state；持久化计算/序列化移出读锁（后台、分批）；`delta_log_capacity` 配置接入。
- 依赖：WP-02 的 IAM 键前缀；WP-08 二进制 state/snapshot 可随后替换（先保证 key/Result/重试，再升级格式）；风险：升级期间旧 kvcat 与新键不兼容；回滚：保留旧键只读回退，先部署兼容读取后切换写入。
- 验收：故障注入 LIST/GET 503/解压失败不覆盖 state；重启后 epoch 单调、ns 恢复；双 kvcat 共用 meta 桶互不污染/冲突拒绝；停机重启无 seq 回退；测试覆盖所有分支。

#### WP-04 fenced 状态机与 epoch/栅栏全修复
- 文件:行：`crates/kvs3-engine/src/lib.rs:121-140,389-563,616-801,1624-1634`、`crates/kvs3-engine/src/kvcat_client.rs:22-180`、`python/kvs3/vllm_tier.py:114-169,338-402`、`python/kvs3/namespace.py:79-110`、`crates/kvs3-common/src/ns.rs:51-67,139-150`。
- 设计：D6（分区键/单调 epoch/两阶段/确认 API/generation/409 fp/seed 字段/current_ns/timeout/S3 fallback）全部落地；R2-01/02/03/05/06/17/28 单测+fake kvcat 注入测试；KvcatClient 每调用超时；switch_loop 可合并进 heartbeat 或独立带回退重试。
- 依赖：WP-03 的 epoch 键；WP-02 的 kvcat 配置；WP-08 快照流式接口（可先用当前快照，随后切换二进制）；风险：fenced 语义改变影响运维流程，需把显式权重确认/滚动步骤写进文档；回滚：保留 `weights_epoch=static` 默认，fenced 功能通过配置开关，回退只需改配置/回滚二进制（但 meta 分区迁移需兼容读）。
- 验收：所有 R2-01/02/03/05/06/17/28 场景注入测试通过；bump 后旧权重实例不误切；切换失败可重试且指标可见；kvcat 200 ms 停顿不再卡死（超时/fallback）；真实 vLLM 0.35 fenced 隔离桶测试通过（见第 4 节）。

#### WP-05 GET 零拷贝核心（最高优先级主线）
- 文件:行：`crates/kvs3-common/src/s3/http1.rs:189-297,362-583`、`crates/kvs3-common/src/xxh3.rs:1-26`、`crates/kvs3-engine/src/get.rs:36-239`、`verify.rs:48-88`、`slots.rs:24-93`、`lib.rs:1326-1388,1636-1666`、`python/kvs3/vllm_tier.py:233-345`。
- 设计：D1 + D7；实现 `read_head`/`get_into`、头预校验、槽位直写、流式 xxh3（可选流式 BLAKE3）、错误/取消路径、连接放回条件；删除 GET 路径 body/q64 中转；R2-25 限制；R2-35 首失败停止与批次前熔断；指标 `get_into_calls/get_alloc_bytes/get_copy_bytes/read_syscalls`（生产轻量原子计数/可测）。
- 依赖：WP-07 的 KeyId/FFI 接口可并行（先保持旧签名可编译，再切换）；WP-04 生命周期无关但需 D7 槽位保护；风险：槽位生命周期/部分写/连接复用边界错误导致数据损坏；回滚：保留旧 `get` 路径的 `#[cfg(feature="legacy_get")]` 仅作紧急回滚（默认不启用，验收要求默认零拷贝路径），问题定位时可快速切回但会记录为未达标；建议测试先行。
- 验收：Rust 单测覆盖所有分块/短包/超时/CL 不匹配/头字段失败/哈希失败/连接复用；本地 loopback GET 微基准达到 0 body 拷贝/0 row-sized alloc、用户态 CPU 目标；真实机 `get_into` 正确性与 A/B 冷读输出一致；ZC-1/2/3/4/R2-25 测试和计数证据。

### 阶段 C：PUT/FFI/CONTROL/调度/GC 主线（零拷贝其余 + 规模）

#### WP-06 PUT 路径、claim/publish/失败语义、背压
- 文件:行：`crates/kvs3-engine/src/put.rs:27-326`、`lib.rs:57-63,803-887,1390-1463,1532-1616`、`kvcat_client.rs`、`crates/kvs3-kvcat/src/state.rs:630-697,931-945`、`python/kvs3/policies.py:144-244`、`vllm_tier.py:264-345`、`python/kvs3/config.py:35-58,287-295,458-469`、`deploy/vllm/*.json`。
- 设计：D2/D8：`FAIL_SKIPPED` completion 语义；claim 释放/TTL/release/超时；先 Completion 后异步 publish（有界队列/并发）、publish/release 独立超时；ZIP R2-15 配置；写不就绪快速失败/写熔断采样/积压时间界；R2-37；EF-12/C-8/C-10/R2-23；模板 failure_threshold/水位 I-3。
- 依赖：WP-05 槽位保护；WP-08 kvcat publish 协议/二进制可选（先后兼容）；WP-09 调度与写熔断接口；风险：vLLM JobResult.success 语义变化导致背压误判/漏判，需真实 vLLM 契约测试；回滚：failure 语义可用配置开关 `legacy_failure_mapping` 暂退（默认新语义，作为故障定位），但验收必须新语义通过。
- 验收：claim 释放/取消/超时单测；`FAIL_SKIPPED` 不触发 vLLM failure 计数测试；两实例并发写同前缀 cascade 失败=0；pause/sleep 存储挂起时长受界；PUT 零拷贝不倒退（无 to_vec/行分配）；EF-12 publish 不阻塞 Completion；R2-08/11/15/23/37/C-8/C-10/I-3 证据。

#### WP-07 FFI 零拷贝与 Python 元数据（ZC-7、EF-11）
- 文件:行：`crates/kvs3-engine/src/lib.rs:1064-1135,1255-1530`、`crates/kvs3-engine/src/presence.rs:1-132`、`crates/kvs3-common/src/key.rs:27-63`、`crates/kvs3-common/src/fuse16.rs`、`python/kvs3/policies.py:48-244`、`namespace.py`、`request_state.py`、`vllm_tier.py:191-322`、`metrics.py:23-135`、`compat.py`。
- 设计：D3；KeyId 固定类型、Presence 内部键、PyO3 借用 bytes/array/packed meta、Completion bytes/bitmap、Python 前缀缓存/计数/快速 metrics；兼容旧 FFI 的迁移顺序（先新增方法/测试，再切 Python，再删旧）；可选 `#[cfg]` 单元测试验证借用零拷贝。
- 依赖：WP-13a mock；风险：签名变更导致测试和真实 vLLM 适配问题、GIL 释放边界；回滚：保留旧 pymethod 别名一个版本，Python 配置开关切回；验收必须新路径默认。
- 验收：2048 键 FFI 微基准（contiguous/submit_get/submit_put/Completion）对比；单元测试断言无 `Vec<Vec<u8>>`/无 hex 每查询分配；真实 vLLM 0.35 lookup/store 回归；lookup 阻塞指标达标。

#### WP-08 CONTROL 二进制协议与快照缓存（ZC-6、EF-8 残留）
- 文件:行：`crates/kvs3-common/src/fuse16.rs:151-205`、`crates/kvs3-common/src/proto.rs`、`crates/kvs3-engine/src/kvcat_client.rs:22-180`、`lib.rs:199-209,616-675,803-887`、`presence.rs:30-55`、`crates/kvs3-kvcat/src/state.rs:158-197,541-628`、`api.rs:105-114`、`snapshot.rs`、`gc.rs`。
- 设计：D4：SnapshotV2/DeltaV2 编解码共享 crate、kvcat `Arc<Bytes>` 后台缓存/按 seq、binary S3 snap-latest/state、引擎直接解码零拷贝；小控制消息改结构体单次序列化；publish/report/delta 批量与有界；流式 HTTP 响应；兼容/迁移旧 JSON；`delta_log_capacity` 生效、GC 单 delta、purge 不追加（与 WP-10 协调）。
- 依赖：WP-10 索引（快照排序键来源）、WP-03 持久化格式；风险：线协议兼容/滚动升级、快照内存占用/缓存 seq 竞态；回滚：协议版本协商（引擎/kvcat 同时支持 v1/v2 解码，回退旧格式需重新部署；先在隔离环境验证）。
- 验收：1M/5M 键快照基准无 JSON/base64/请求内全量克隆排序；`/snapshot` 不再同步重建；5M 快照线包大小/内存/耗时下降；delta 单批 GC 不产生 410；引擎重启/410 恢复测试；ZC-6/EF-8 残留/R2-21/27 证据。

#### WP-09 对象级调度、份额、预算、熔断、γ（EF-2/3/4/5/6/10、R2-18/19/22/33/35/37、I-3）
- 文件:行：`crates/kvs3-engine/src/lib.rs:957-1061,1326-1463`、`get.rs:36-239`、`sched.rs:1-52`、`budget.rs:1-254`、`breaker.rs:1-221`、`presence.rs`、`crates/kvs3-kvcat/src/state.rs:833-918`、`shares.rs`、`python/kvs3/policies.py:48-136`、`vllm_tier.py:264-322`。
- 设计：D8 全部：对象级并发/超期/准入队列字节；写调度最小份额/老化/提交 deadline；EF-5 需求份额；EF-4 预算先于许可+唤醒；EF-6 令牌/透支/排队 pending；L3 局部拒绝；EF-10 O(1) breaker/正确 p99/读写探针；R2-22 统计/γ；与 WP-06 的 FAIL_SKIPPED/写熔断衔接。
- 依赖：WP-05 对象级 get 改造、WP-06 put 语义、WP-07 FFI；风险：调度公平性/截止期边界导致回归、CPU 并发过高/过低、份额协议改动；回滚：调度参数与旧路径可通过配置切换（仅应急），但旧行为不满足验收；必须保留压力/并发回归。
- 验收：R2-18 队头阻塞例（4×128K+32K）TTFT 明显下降、排队过期不占主层 pin；R2-19 读繁忙 PUT 排队/EMA 指标不触发持续背压；EF-5 N_active=4/8 可准入长度符合设计；EF-6 作业 N/N+1 写链测试；EF-10 perf/微基准无每样本排序分配；R2-22 指标；R2-33/35/37 测试。

#### WP-10 GC 索引/规模/复核/回收/DWPD
- 文件:行：`crates/kvs3-kvcat/src/gc.rs:55-355`、`state.rs:57-297,481-540,591-780,833-1050`、`main.rs:111-135`、`snapshot.rs`、`reconcile.rs`、`dwpd.rs:210-320`、`crates/kvs3-common/src/s3/http1.rs:299-356`。
- 设计：D5 全部（索引/堆/LRU+锁存/单 delta/purge 不追加/复核独立/trash 滞后/命名空间回收/有界状态/C-11/DWPD/设备映射/分片锁/ST-2/EF-9）。GC 与 WP-08 二进制 delta 协同。
- 依赖：WP-08（delta 协议/容量）、WP-11（S3 超时）；风险：索引不一致导致删多/删少（核心数据安全）；需性质测试/参考实现对比/故障注入；回滚：索引实现与旧算法可保留参考实现用于测试；生产回退需保持数据安全，先修复索引逻辑，不建议直接回旧全表扫描（性能不可接受但可紧急配置开关）。
- 验收：500–600 万对象模拟/基准 GC tick 持锁 < 定义预算（目标 <50–100 ms 且无全表扫描）；冷热链 LRU 对比测试热对象淘汰显著下降；单 tick 合并 delta 后无 410 风暴；purge 后 trash 残留不导致额外整轮淘汰；复核不阻塞 GC；ns 回收/有界状态测试；R2-04/07/09/20/21/27/32/34/20、ST-2、EF-7/9、C-11 证据。

#### WP-11 kvcat S3 全链路超时/keepalive/启动/停机/对账（C-9、EF-14 共同基础）
- 文件:行：`crates/kvs3-common/src/s3/http1.rs:1-190,362-620`、`crates/kvs3-common/src/s3/sigv4.rs`、`crates/kvs3-engine/src/kvcat_client.rs`、`crates/kvs3-kvcat/src/main.rs`、`snapshot.rs`、`reconcile.rs`、`gc.rs:304-355`、`config.rs`、`deploy/kvcat/kvcat.service`、`deploy/rustfs/*`。
- 设计：D10：连接/读/写/空闲超时、keepalive、池配置/健康、幂等重试、全调用套超时、启动加载重试、停机落盘、delta gen、后台对账并发/分页优化、SigV4 缓存、构建优化。可先完成后让 WP-03/10 使用。
- 依赖：无协议依赖，建议早于/并行 WP-03/10；风险：超时过紧误伤慢盘、keepalive 与 RustFS 1.0.7 行为；回滚：超时/池参数配置化，可回退值。
- 验收：故障注入挂起/断连/503：所有调用有界返回；静默断开不再阻塞到 deadline；池配置生效；停机重启无丢状态/seq 回退；1.0.7/1.1.0 keepalive/超时测试；C-9/EF-14/R2-14/27/30 证据。

### 阶段 D：契约、安全、测试、真机与基准

#### WP-12 vLLM 兼容/调用契约/安全残留/生命周期卫生
- 文件:行：`python/kvs3/vllm_tier.py:63-150,361-414`、`compat.py:1-62`、`connector.py:1-19`、`namespace.py:31-110`、`request_state.py`、`gateway/classify.py:1-100`、`plugin.py:1-36`、`tools/warmup.py:1-46`、`policies.py`、`crates/kvs3-engine/src/lib.rs:1636-1666`、`slots.rs`、`rdma.rs`、`python/kvs3/tools/lint.py`、`configure.py`。
- 设计：D7/D9/D13：I-1/I-2/I-4/I-5/I-6/I-11/C-14/C-17/SE-2/SE-3/SA-3/ST-4/EF-13/R2-06/R2-23；TLS/streaming body MAC；真实属性/engine_id；mock 同步（与 WP-13a 联动）；lint/configure 更新。
- 依赖：WP-02/04/06/07/09 的接口；风险：真实 vLLM 版本 API 差异、安全开关影响现有模板/性能（TLS/BODY MAC 开销需基准）；回滚：安全功能按配置显式启用但多租户必须强制（lint 阻断），vLLM 兼容按版本分支。
- 验收：I-1/I-2/I-4/I-5/I-6/I-11/C-14/C-17/SE-2/SE-3/SA-3/ST-4/EF-13 单测与真实 vLLM 测试；配置 schema 一致；安全矩阵；死代码/文档清理。

#### WP-13 测试体系与真实组件门禁收口（TS-1/2/3）
- 文件:行：`tests/mock_vllm/*`、`tests/contract/*`、`tests/engine/*`、`tests/e2e/*`、`tests/mocks3/*`、`tests/support/harness.py`、`tests/env/*`、`ci/pipeline.yml`、`crates/kvs3-mocks3/src/*`。
- 设计：D11；新增测试覆盖所有 WP 行为；mocks3 加载 deploy/iam 并模拟 1.1.0/1.0.7；真实 vLLM 0.35 contract 测试脚本 `tests/env/tier_real.sh`；真实 RustFS 1.1.0 容器门禁脚本 `tests/env/tier2_rustfs.sh`；coverage 100%。
- 依赖：各 WP 的接口/行为落地；风险：环境依赖（真实 vLLM/RustFS 镜像/凭据）、CI 时长；回滚：测试本身不改变生产，失败阻断合入；真实环境脚本支持离线/容器。
- 验收：TS-1/2/3 全绿；Python unit 100% 行+分支；cargo fmt/clippy/test 全绿；干净 runner + 真实组件门禁通过。

#### WP-14 基准体系（本地微基准 + 真机可观测性能/正确性）
- 文件:行：`benches/` 新增 `benches/micro/` Rust/Python 基准脚本（如 `benches/get_into.sh`/`micro_bench.py`/`CONTROL`/`GC`/`FFI`）、`benches/run_g0.sh`、`tests/env/tier2_check.py`、CI nightly。
- 设计：
  - 本地 loopback：启动 mocks3/本地 RustFS 1.1.0（Docker 或本机），固定 16/20 MiB 对象、4000 对象；测 GET `get_into` 每对象用户 CPU/缺页/系统调用/RSS/分配；PUT 零拷贝；FFI 2048 键微基准；CONTROL 1M/5M 快照编码/下载/解码；GC 1M/5M tick 持锁；调度队头/写饥饿；输出 JSON 基线并与 `32b6a4e` 对比表。
  - 真机（SSH 中继 5–8 MiB/s 限制）：不在中继上测吞吐；仅做正确性/行为/可观测性与孤立 VM 本机 loopback 小规模对比；采集 VM 上引擎 stats/perf（每对象 CPU、page-faults、read 次数、alloc/copy counters、RSS、p99、verify_fail/tombstone/GC 指标）。
- 依赖：WP-05/07/08/10/13；风险：中继带宽导致测试超时/失真；用正确性+归一化指标，明确报告中注明测量边界；回滚：基准脚本独立。
- 验收：第 4 节通过标准与报告模板；零拷贝改造前后对比有数据；真机全部必测项有记录。

### 阶段 E：收口与发布
#### WP-15 迁移演练、追踪表、发布候选
- 设计：按提交/发布顺序演练旧→新 kvcat/引擎滚动升级、meta/epoch 迁移、IAM 切换、fenced 流程；生成 `TRACEABILITY` 全表；回归全量门禁 + 真机 + 基准；生成 release notes 与运维迁移手册（含 1.0.7 兼容/回滚）。
- 依赖：全部 WP；验收：三项硬要求全部证据齐备；风险：迁移双写/lockless 旧桶残留；回滚：保留旧键/旧格式读兼容和二进制回滚窗口。

---

## 4. 测试矩阵与真机验证步骤/通过标准

### 4.1 自动化测试矩阵

| 层级 | 范围 | 关键用例 | 通过标准 |
|---|---|---|---|
| Rust unit | common/engine/kvcat/mocks3 | `http1` 头/分块/短包/CL 不匹配/keepalive/超时；`get_into` 写槽+流式 hash；slots 生命周期；drain/close/RAII；fenced 两阶段/epoch；调度/预算/breaker；GC 索引/堆/锁存/单 delta/purge 不追加/verify；epoch/meta 分区；DeleteObjects 元素名；IAM 规则 | `cargo test --workspace` 全绿；关键分支覆盖率纳入审查 |
| Python unit | `kvs3/*` 全部 | config/schema（含 allow_unclaimed_writes/max_pending/未知键/token/TLS）、policies（L5→L6/N→N+1、L3 局部、FAIL_SKIPPED success、背压、γ/队列过期）、namespace/compat（真实属性、main 时钟、connector 键域）、vllm_tier（memoryview/drain/close/config_info/fp 重注册）、metrics 导出、gateway 签名/分词、warmup、configure/lint | `pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100` 100% 行+分支 |
| Engine/integration (mock) | mocks3+kvcat+engine | 4000 对象 get/put、故障注入（403/404/503/截断/超时/挂起）、claim busy/tombstone/timeout、GC mock usage、fenced fake kvcat 失败重试、kvcat 重启、pending publish、断连重试 | 全部通过；新旧实现可区分断言（drain/close/auth/claim/L5） |
| Contract (real vLLM 0.35) | `tests/contract` | 真实 `RustFSKVTier` + 真实 `memoryview` start/drain/close/存取/晋升/失败释放；真实 `OffloadingConnector` 导入；真实 `JobResult`/ReqContext；`on_new_request`/lookup/store；L5 截断后下一作业；两实例并发同前缀；fenced 切换失败 + kvcat 重启；auth 401/200 | 真实 vLLM 0.35 环境全绿；记录 vLLM 版本/源码路径 |
| mocks3 IAM 契约 | mocks3 + deploy/iam | 最小权限账号：缺失对象 404、ListBucket 权限、删除、epoch/meta、DeleteObjects legacy（含版本桶）、admin JSON body 回读、1.0.7 能力模式 | 与 RustFS 1.1.0 真实行为一致；全部断言 |
| Tier-2 真实 RustFS 1.1.0 | 本地/容器运行门禁 | bucket-init、最小 IAM、kvcat 启动/bump/重启、GC 删除、快照/状态、keepalive/超时、静默断连、trash 滞后、600 万对象规模（可缩放） | 全部通过且无数据误删/无未释放资源；脚本可重复 |
| Tier-2 真实 RustFS 1.0.7 兼容 | host245/独立实例 | 现有功能回归、模板兼容（admin 不支持时显式 WARN 跳过）、缺失对象/权限语义按实际能力记录、keepalive/timeout | 功能不回归；兼容差异写入矩阵文档；不要求 1.0.7 支持 1.1.0 专属特性 |
| CI | 干净 runner | 构建 wheel → 测试 → lint/type/coverage → mock 门禁 → shellcheck | 全绿；无对 `/etc/kvs3` 或开发者路径依赖 |

### 4.2 真机验证步骤（A/B VM + host245 RustFS 1.0.7，及隔离 1.1.0 环境）

> 约束确认：经本地 SSH 中继访问 A/B GPU VM（192.168.189.21/105，vLLM 0.35.0，Qwen3.5-35B）到 host245 真实 RustFS 1.0.7（admin 凭据）；中继吞吐约 5–8 MiB/s。host245 无 1.1.0 专属 admin/lockless 特性。若最小权限 IAM 在 1.0.7 上不能完整配置，必须在本地/隔离 RustFS 1.1.0 完成 IAM 全门禁，并在 1.0.7 上验证可支持的权限子集且记录兼容矩阵；不得以“真机用了 admin 凭据”代替最小权限验证。

每项真机步骤必须在报告中记录：命令/脚本、版本、配置、原始指标、判定、截图/日志路径。

1. **部署与迁移**：在 A/B 部署新构建；按每模型独立 kvcat/参数化 IAM 与 meta 桶配置；验证旧配置升级（meta/epoch 迁移、旧 ILM/lockless 残留检查）；记录 `kvcat` 启动日志、`/v1/healthz`、`/metrics`。
2. **A/B 冷读输出一致**：清空/隔离前缀后，通过 A/B 加载同一长前缀到冷层，再以真实 vLLM 0.35 生成输出，逐 token 比较 A/B 输出；重复至少 3 个不同前缀与不同长度（含 16/20 MiB 行模型尺寸）；通过标准：输出完全一致，verify_fail=0，tombstones=0，delete=0。
3. **零拷贝路径/get_into 正确性**：
   - 断言 engine stats/日志显示 GET 走 `get_into`、`get_alloc_bytes=0`、`get_copy_bytes=0`、stream digest 校验通过；构造故障（错误 CL、截断、错 hash、错误头、403/404）注入，验证不写槽位/不误删/不误判成功，恢复后重新读取正确；
   - 在 VM 本机 loopback（不经中继）跑微基准/小型循环，记录每对象 CPU、page-faults、read 次数、RSS，作为可观测性能证据；中继场景只做正确性与低并发长时延验证。
4. **故障不误删**：断开 B 侧 SSH 中继/暂停 host245 连接/注入 503/截断/超时，验证 loading 失败为 transient/config，不上报 absent/corrupt；kvcat `verify` 复核无误墓碑，`tombstones/delete_objects=0`；恢复后冷读成功，输出正确。
5. **鉴权/IAM**：
   - 鉴权矩阵：无 token → 401（healthz/metrics 仍 200）；data token → 数据接口 200、admin 接口 403；admin token → admin 200、数据接口按设计可/不可区分并记录；缺 admin token 的配置启动失败；错误 token 401；未知配置键拒绝；token 文件权限错误拒绝；
   - 最小权限：在真实 RustFS 1.1.0 用 deploy/iam 创建实例/kvcat 账号，验证 kvcat 启动+bump、实例 S3 注册回退/快照回退、缺失对象 GET/HEAD 404、ListBucket 权限、DeleteObjects/GC 删除；在 host245 1.0.7 验证可支持权限子集并记录差异（禁止用 admin 凭据冒充最小权限结果）。
6. **fenced（独立测试配置或隔离桶）**：使用隔离 bucket/meta 前缀 + `weights_epoch=fenced`；步骤：
   - 正常 bump + 逐实例 drain/confirm 切换，验证新 ns 生效、旧缓存不误读；
   - 旧权重实例经历 sleep/reset 后 bump，验证不会因粘滞 drain 切换（保持 fenced）；
   - 注入 register/快照 200+ ms 超时/503/失败，验证两阶段不提交、卡在 fenced 可退避重试、指标 `fenced/switch_pending` 可见、恢复后成功；
   - kvcat 重启/epoch 回退注入（1.1.0 隔离环境）验证单调/分区保护；验证 `config_info`/stats ns 为实际 ns。
7. **GC（mock_usage 或隔离 kvcat）**：隔离桶 + kvcat mock usage 触发阈值，验证：单轮合并 delta 不引发 410 风暴、实例无持续 410；LRU 冷热链淘汰顺序正确、不误删热数据；purge 后 trash 滞后不额外整轮淘汰；复核队列限速/不阻塞 GC；完全删除后命名空间回收；`gc_tick` 持锁/API p99 可观测。
8. **drain/close**：存储挂起（mocks3 或隔离环境）制造积压 PUT，真实 vLLM 多进程 pause/sleep 与 `reset_prefix_cache(reset_connector=True)` 有界完成（不无限等待、不触发断言失败）；SIGTERM/关闭流程先 drain 再 close，无 SIGSEGV/SIGBUS；重复多次；`active_jobs/slot_access` 归零日志。
9. **真实 vLLM 对象类型回归**：必须运行真实 vLLM 0.35（非 mock）：断言 `primary_kv_view` 为真实 `memoryview`（支持 buffer/`shape`/`nbytes`/`release`），OffloadingSpec 属性读取正确（tp/engine_id/replicated_layout/groups），`start` 长度校验与错误导出触发 BufferError 保留映射，drain/close 后不访问已释放内存；mock_vllm 测试仅作补充。
10. **1.0.7 兼容 / 1.1.0 部署模板**：本地/容器 RustFS 1.1.0 按新模板执行 bucket-init（回读 durability/etag 成功）与完整最小 IAM 门禁；host245 1.0.7 运行兼容脚本（跳过不支持 admin/lockless 并显式告警），验证 strict 继承、数据面/GC/快照/鉴权可用；记录版本能力矩阵。
11. **可观测性能**：由于中继 5–8 MiB/s，禁止用中继吞吐作为性能通过/失败依据；采集 VM 内引擎 CPU（`pidstat -t`/`perf`）、per-object user CPU、page-faults、read 次数、copy/alloc counters、lookup sync delay、claim/publish 时延、GC 持锁、snapshot build/download 时间；本机 loopback 跑 10 GB/s 目标基准与前后对比；报告中明确中继仅用于正确性验证。
12. **通过标准总表**：A/B 输出 100% 一致；零拷贝计数器/路径断言成立且故障不写槽/不误删；auth/IAM 全矩阵符合；fenced 注入/粘滞/失败重试/迁移通过；GC 无 410 风暴/无过度误删/索引持锁达标；drain/close 有界且无崩溃；真实 vLLM 对象语义回归通过；1.1.0 模板全门禁 + 1.0.7 兼容矩阵通过；全部 R2-01～37 与 R1 残留追踪表有证据。

---

## 5. 提交与推送策略

1. **分支与基线**：从 `32b6a4e` 创建分支（如 `r3/remediation`）；先打备份 tag；不重写已有历史，no force push；工作区保持 `.so`、`__pycache__`、`.coverage` 等不入库。
2. **提交粒度**：按 WP/子 WP 原子提交，约 20–30 个 commit：
   - `ci/build/test` 基础与 mock 对齐 → `fix(deploy/iam/auth)` → `feat(kvcat meta/epoch/persist)` → `feat(fenced two-phase)` → `feat(get zero-copy)` → `feat(ffi metadata)` → `feat(control binary snapshot)` → `fix(put claim/publish/failure)` → `feat(scheduler/budget/breaker)` → `feat(gc index/scale)` → `fix(s3 timeout/keepalive)` → `fix(vllm compat/security)` → `test(real gates)` → `bench` → `docs/migration`。
   - 每个 commit 必须可编译并通过相关单测/格式/clippy；协议/迁移提交与行为修复分开，便于二分与回滚。
3. **门禁与推送**：
   - 本地每提交跑 `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --workspace`、Python unit coverage（100%）；阶段节点跑全部 contract/engine/mocks3/真实门禁/真机清单。
   - 推送到远端前先确认分支保护/PR 流程；推送顺序与发布顺序一致：兼容旧引擎的 kvcat/协议读取先合入，再引擎切换默认新路径，最后移除旧路径/迁移清理。
   - PR 描述附：范围追踪表、测试/真机证据、风险与回滚、未关闭项必须为零；CI 全绿才合并；合并后打候选 tag。
4. **回滚策略**：
   - 二进制/配置回滚窗口：meta 新旧键双读兼容；快照/增量协议同时支持 v1/v2 解析；fenced 可通过 `weights_epoch=static` 紧急切换但不得作为宣称完成；
   - 若真机发现数据安全/零拷贝槽位问题，立即回退到上一稳定 tag 并保留现场；修复后必须重跑全套门禁与真机项；任何紧急兼容开关均记录为临时故障定位，不作为最终验收。

---

## 6. 工作量与风险排序

> 估算为 1 名熟悉代码库工程师的人日，未计跨团队 GPU/RustFS 环境等待；真实机与 1.1.0 环境准备另计。

| 排名 | 工作包 | 估算（人日） | 风险 | 关键理由/缓解 |
|---|---|---:|---|---|
| 1 | WP-05 GET 零拷贝 + D7 生命周期 | 6–8 | 高：槽位生命周期/部分写/网络边界导致数据损坏；性能不达标 | 契约已满足（事实 18/19）；测试先行、隔离环境、故障注入、benchmark 门禁；保留紧急回滚但验收必须新路径 |
| 2 | WP-10 GC 索引/规模/复核 | 6–8 | 高：索引计数/叶子堆/锁存错误会多删或漏删有效缓存 | 参考实现对比+性质测试+500万模拟+故障注入；先修索引再启用 |
| 3 | WP-04 fenced 状态机/epoch 分区 | 5–7 | 高：权重隔离/两阶段/滚动升级语义错造成错误推理 | 显式状态机/generation/两阶段/注入失败测试；默认 static；隔离桶真机验证 |
| 4 | WP-08 CONTROL 二进制协议/快照缓存 | 4–6 | 高：协议兼容/滚动升级/内存与 seq 竞态 | 版本协商、双格式过渡、基准与重启测试 |
| 5 | WP-03 kvcat 持久化/meta 隔离/迁移 | 3–5 | 高：状态覆盖/丢目录/双 kvcat 冲突 | 严格 Result/重试/脏保护/版本校验/双 kvcat 集成测试 |
| 6 | WP-02 IAM/鉴权/部署工件 | 3–5 | 中高：RustFS 1.0.7 vs 1.1.0 语义/权限差异 | 能力矩阵、1.1.0 全门禁+1.0.7 兼容脚本、mocks3 IAM 契约 |
| 7 | WP-09 调度/份额/预算/熔断/EF-6 | 5–7 | 高：调度/截止期/背压语义回归 | 微基准+压力用例+真实 vLLM 0.35 契约；参数化调优 |
| 8 | WP-06 PUT/claim/publish/FAIL_SKIPPED/backpressure | 4–6 | 中高：vLLM 失败背压语义 | 真实 vLLM 契约测试、并发同前缀测试、Completion 先于 publish 测试 |
| 9 | WP-07 FFI/Python 元数据零拷贝 | 3–5 | 中：PyO3 借用/签名变更、GIL 边界 | 微基准、旧接口过渡、真实 vLLM lookup 回归 |
| 10 | WP-11 S3 超时/keepalive/停机/对账 | 3–5 | 中：超时值/1.0.7 连接行为 | 配置化、故障注入、静默断连测试 |
| 11 | WP-12 vLLM 契约/安全/其他残留 | 4–6 | 中高：真实 vLLM API、TLS/BODY MAC 开销 | 版本分支+mock 对齐、真实 vLLM 门禁、安全矩阵 |
| 12 | WP-13 测试体系/真实门禁/覆盖 | 4–6 | 中：真实环境/覆盖率门槛 | 先建 mock/门禁，测试贯穿各 WP；CI 缓存与环境脚本 |
| 13 | WP-00 构建/CI/文档/杂质 | 2–3 | 低中：干净 runner/文档漂移 | 自动化检查、独立提交 |
| 14 | WP-14/15 基准/迁移/追踪收口 | 3–5 | 中：实测时间/中继限制 | 明确测量边界、本地 loopback+真机可观测、发布前演练 |

**总估算**：约 52–82 人日（含耦合回归与门禁；若并行 2–3 人可压缩日历工期，但 WP-05/WP-10/WP-04 关键路径不可跳过）。
**风险排序（严重度×概率）**：零拷贝槽位生命周期 > GC 索引误删 > fenced 权重隔离 > meta/epoch 持久化与迁移 > IAM/RustFS 版本兼容 > 调度/背压语义 > CONTROL 协议迁移 > 测试环境/100% 覆盖率 > 基准时长/中继限制。
**发布门槛**：只有三项不可妥协全部有代码、自动化测试、真实组件门禁、真机记录、追踪表闭环后，才进入发布；任何未完成项不得以“后续迭代”或“已知限制”替代。