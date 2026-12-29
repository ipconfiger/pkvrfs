# pkvrfs（kvs3）第二轮评审报告：整改核验与新代码评审

- 评审对象：https://github.com/ipconfiger/pkvrfs ，提交 32b6a4e7b8（"fix: remediate P0 review findings (failure classification, GC, epoch fencing, auth, lifecycle) and selected P1 items"，57 个文件，+1917/−447），对照第一轮提交 5018d01a28。
- 报告日期：2026-12-22。配套文件：`FACTS_R2.md`（事实调查更新）。第一轮报告见 `../pkvrfs-review/REVIEW_REPORT.md` 与 `../pkvrfs-review/FACTS.md`。
- 输入：第一轮 66 个问题与 25 项事实；开发者整改记录 dev-docs/REVIEW_REMEDIATION_2026-12-22.md；dev-docs/vLLM-KV-FINAL_PLAN.md:1104-1111 与 dev-docs/kvs3-dev-plan.md 末尾的覆盖条款。
- 方式与标准与第一轮相同：
  - 纯静态核查。环境中没有 cargo/rustc/python3，无法编译或运行。逐函数追踪调用路径，并与 vLLM v0.35.0 源码、vLLM main 快照（2026-12-20）、RustFS 1.1.0 源码及其网关和文档交叉核对。
  - 流程：8 个分域评审 → 每域一名独立核验者做对抗核验 → 有争议的条目进入辩护/仲裁。
  - 只记录 CONFIRMED，以及 PARTIAL（采用修正后的结论）。数值用显式算术和 node 脚本复算。流程与统计见附录 B。
- 引用格式：
  - 新快照写仓库相对路径加行号；第一轮快照的位置标「old:」。
  - `vllm-0.35.0 …`、`vllm-main …`、`rustfs-1.1.0 …`、`gateway@616a885 …` 指参考源码。
  - 耗时、核数、内存量如无特别说明，均为静态估算；需要实测的部分见第四节。
- 编号：
  - 第一轮问题沿用原编号（ZC-*、EF-*、C-*、I-*、SA-*、SE-*、ST-*、BD-*、TS-*）。
  - 本轮 67 个已确认台账条目按根因合并为 37 个新问题 R2-01～R2-37。每个问题下列出全部台账 id，对照表见附录 B.3。
  - 合并时严重度取各台账条目中已确认的最高级别，各条目原级别在问题下注明。
- 未核实的声明：开发者报告 cargo/pytest 全部通过、真机 A/B（vLLM 0.35.0 + RustFS 1.0.7）通过，这些在本环境无法复现，本报告不据此认定任何修复。另有两点需要注意：
  - 真机用的是 RustFS 1.0.7，本报告的协议核对针对 1.1.0。
  - install-deploy.md:306 显示，实测用的 kvcat-meta-bench4 不在模板 IAM 授权范围内，说明真机验证没有使用交付的最小权限 IAM。这正是 R2-10、R2-12 没有被发现的原因。

---

## 结论摘要

### (a) 整改核验结果

66 个第一轮问题的最终状态如下。全部由评审与核验一致判定，没有修复状态进入仲裁。

| 状态 | 数量 | 问题 |
|---|---|---|
| FIXED | 12 | C-1、I-7、C-5、SA-2、ZC-5、EF-1、C-12、C-15、I-9、C-7、SE-4、I-8 |
| PARTIALLY_FIXED | 26 | C-2、C-3、C-4、C-6、EF-7、SE-1、SA-1、ZC-2、EF-2、EF-4、EF-8、ST-2、EF-13、EF-14、C-8、C-9、C-10、C-13、C-14、C-16、I-10、SA-3、SE-5、ST-3、BD-1、BD-2 |
| NOT_FIXED | 26 | 开发者明确延后 16 项：ZC-1、ZC-3、ZC-4、ZC-6、ZC-7、EF-5、I-1、I-2、I-4、I-5、I-6、I-11、C-11、SE-2、SE-3、ST-4。未提及、或声称已修但核验不成立的 10 项：EF-6、EF-10、EF-11、EF-12、ST-1、I-3、C-17、TS-1、TS-2、TS-3 |
| WORSE | 2 | EF-3（新增的活跃读作业上限，把单作业锁步上限变成了实例上限）、EF-9（GC 每个 tick 都在读锁内全表扫描） |

**整改记录与代码不一致**（开发者声称已修复，核验不成立）：

- **EF-6「L5 不永久闭锁」**：只删掉了 L5 处的置位。被截断的父键会让下一作业在 L3 照样永久闭锁，每个请求仍最多写 5–7 块（R2-33）。
- **EF-10**：p99 改为至少 100 个样本、截止期不再计错误。但高速率下每次 record 仍对整个 10 s 窗口计数、分配并排序，成本没变。
- **EF-4，dev-plan:2060「先预算后许可」**：代码仍是先取 get_sem 许可、再等预算。
- **FINAL_PLAN:1110**：
  - 「allow_unclaimed_writes 为新增字段」：Python 配置拒收该键（R2-15）。
  - 「admin_token_file 必配」：缺省时静默回退为 data token（R2-24）。

**P0 集合的判定**

第一轮 P0 共 11 项：C-1、C-2（含 I-7）、C-4、EF-7、C-3、SE-1、C-5、C-6、SA-1、SA-2。本轮 4 项 FIXED（C-1、I-7、C-5、SA-2），7 项 PARTIALLY_FIXED。

- **删除有效数据**：主根因已消除。
  - C-1：读失败不再一律上报 absent，kvcat 复核后才墓碑。
  - C-2：4xx 与截断不再触发删除，后果降为「该实例冷层静默停用」。残留是凭据不刷新、启动时不探测 S3、配置类错误没有告警。
- **C-5、SA-2、SA-1**：
  - C-5 死锁已修复。
  - SA-2（关闭时访问已解除映射的内存）已修复。
  - SA-1 已满足 vLLM 的 drain 契约。残留是 drain 时长只受 put_timeout 约束，以及存储挂起时 pause/sleep 会被积压的 PUT 拖住（R2-37）。
- **C-4、EF-7**：三个根因已消除，即宽限期内每个 tick 重复淘汰、逻辑与物理字节混用、O(N·E) 扫描。但 GC 重写引入了三个 high：
  - R2-04：不再按 LRU，而是各链均摊剥层。
  - R2-20：每个 tick 在读锁内全表扫描。
  - R2-21：批量墓碑超出 8000 条日志，引发全舰队 410。
- **C-3**：在单 kvcat、IAM 正确的前提下，第一轮的三条主线已消除（未栅栏的实例直接采纳新 epoch、启动时使用无编号 ns、kvcat 重启后 epoch 归零）。但 fenced 路径仍有问题：
  - 2 个 critical：R2-01（共用 kvcat-meta 时 epoch 回退）、R2-28（drain_fenced 粘滞）。
  - 2 个 high：R2-02、R2-03。
  - 1 个 medium：R2-05。

  **仍不应启用 `weights_epoch=fenced`。**
- **SE-1**：默认监听 127.0.0.1、data token 必配已落实。但 admin token 可以缺省并回退为 data token（R2-24），token 仍走明文。
- **C-6**：探针改为 ListObjectsV2，有效，且与交付 IAM 一致。p99 在小样本时取最大值的公式未改；部署文档仍描述旧 IAM（R2-26）。

**整改引入的部署阻断**

- R2-10：随附的 kvcat IAM 不覆盖新增的 `_epoch.json`。按文档以最小权限部署时，kvcat 一启动就 exit(2)。
- R2-13：bucket-init.sh 的 admin PUT 丢了请求体，在第一个桶就失败。
- R2-12：交付 IAM 的 ListBucket 带条件，缺失对象因此返回 403，新的自愈链路走不通。

**总体判断**

本轮基本消除了第一轮最危险的几类缺陷：删除有效数据、死锁、关闭时内存越界。PUT 也实现了用户态零拷贝。但仍有以下问题，**不建议上线**：

1. 按仓库模板与文档部署无法完成上线：R2-10、R2-13，以及模板拓扑问题 R2-31、R2-29。
2. fenced 模式仍可能静默加载错误权重的 KV。
3. 新的调度上限与 claim 语义带来多项 high 级的缓存有效性损失：R2-18、R2-19、R2-11。EF-6 的写链闭锁实际没有修好（R2-33）。

static 模式完成下文 P0 第 1–6 项后可进入灰度；fenced 模式还需完成第 7 项。

### (b) 新提交的三个问题

#### 问题 1：热链路是否全程 zero copy？

**否，但 PUT 已在用户态实现零拷贝。** GET 只去掉了扩容拷贝；LOOKUP 与 CONTROL 路径上的元数据、快照拷贝都没改。开发者明确延后了 ZC-1、ZC-3、ZC-4、ZC-6、ZC-7。

| 链路 | 载荷零拷贝 | 本轮变化 | 仍有的拷贝或额外遍历（每对象，估算） | 编号 |
|---|---|---|---|---|
| GET（S3 → /dev/shm 槽位） | 否 | body 按 Content-Length 一次预分配，去掉了 9–10 次倍增 realloc（第一轮每对象 0.2–37.1 MB 拷贝） | ① 64 KiB 中转块 → body 的 memcpy，20 MiB，约 2.1 ms；② 收完后对整对象做 xxh3，从 DRAM 重读一遍，SSE2 约 1.75 ms；③ body → 槽位的 memcpy，读写各 20 MiB，约 2.1 ms。另有：每个响应分配并清零一个 64 KiB 中转块；每对象 ≥320 次 read；每对象 0–5,120 次首写缺页（取决于 glibc arena 的复用与 trim，需实测） | ZC-1、ZC-2（部分修复）、ZC-3、ZC-4 |
| PUT（槽位 → S3） | 用户态是 | 先拿许可，再借用槽位切片直接发送，去掉了整行 `to_vec`（16–20 MiB） | 只剩：内核发送拷贝（每次尝试 16–20 MiB；503 退避重试、池化连接首错重发、端点故障转移，各会再发一次）；协议必需的一遍 xxh3（SSE2 约 1–2 ms） | ZC-5（已修复） |
| LOOKUP、提交、完成（元数据） | 不涉及载荷 | absent 查询改为读锁，去掉了每次全表 prune（EF-1 已修复） | PyO3 逐字节提取 `Vec<Vec<u8>>`（2048 键的前缀约 7.4 万次 PyLong→u8，0.6–1.4 ms）；每次查询生成 hex kid（3 次分配）；写元数据走一次 JSON 往返 | ZC-7 |
| CONTROL（kvcat 快照与增量） | 否 | HTTP body 预分配，去掉了扩容拷贝；kvcat 的快照构建移出了写锁 | Fuse16 快照仍是 JSON 内嵌 base64。kvcat 在读锁内克隆并排序全部键，做 base64 编码，axum 再序列化一次；引擎侧经 String → base64 解码 → u16，多次全量拷贝（550 万键时每步 12.6–33.6 MB） | ZC-6 |
| kvcat 复核（本轮新增） | 否 | 新路径 | 每条 corrupt 上报，在 HEAD 返回 200 后对整对象 GET（内核拷贝 + memcpy + xxh3）；每轮最多 64 次，约每 5 s 1.0–1.3 GiB | R2-07 |

GET 侧可以消除的用户态成本合计约 5.95 ms/对象，另加不定量的缺页。单实例线速（约 550 对象/s）下约 3.3 核；第一轮估算是 8.7–15.0 ms、4.8–8.2 核。

- 按第一轮 1.6 节的方案（先校验响应头 → recv 直写槽位 → 流式 xxh3），可降到约 1.05 ms/对象。
- 该方案的前提是 SA-1、SA-2 的生命周期修复，本轮已满足，可以开始实施。
- 本轮的活跃读作业上限，使这部分 CPU 只能落在 ≤4 个 tokio 任务上，EF-3 因此判为 WORSE。

#### 问题 2：其他效率问题（已验证）

本轮新增或有变化的问题如下，详见第三节。

- **R2-18（high）活跃读作业上限 4，不可抢占，排队作业不按截止期过期。**
  - 4 个 128K 加载占满槽位时，新到的 32K 加载要排队约 13.7 s，随后整批取消，TTFT≈15.9 s；可抢占调度下约 0.93 s。
  - 排队作业还一直占着 vLLM 的主层块。
  - EF-3 因此变为 WORSE：4 个作业合计约 7.0–12.0 GB/s，即链路的 61–104%。
- **R2-19（high）写作业只在「无排队读且无活跃读」时启动。**
  - 读繁忙时 PUT 饿死，排队时间计入 vLLM 的背压统计。
  - 8B 模板下，一次 128K 加载之后，积压的第一个 PUT 作业单个样本就会让 vLLM 丢弃全部 store。
- **R2-33（high，残留）EF-6 整改无效。** 每个请求仍最多写入 5–7 块，128K 请求约 0.24%。
- **R2-11（high）claim 返回 busy/tombstoned 或超时，被报为 store 失败，触发 vLLM 的失败背压。** 每次跳闸约相当于 2.6 s 全部丢弃，且失败计数不清零。
- **R2-20（high）GC 每 5 s 无条件在读锁内全表扫描。** 600 万对象时每次约 0.6–1.5 s，落在这个窗口内的 kvcat 请求有 8–26% 超时。EF-9 因此变为 WORSE。
- **R2-21（high）GC 单个 tick 批量墓碑，远超 8000 条日志。** 每轮 GC 全舰队同时收到 410，并在 kvcat 上引发快照重建风暴。
- 另有 R2-34（medium，命名空间从不回收），以及 R2-22、R2-23、R2-35、R2-36（low）。

第一轮未修复的效率问题仍然成立：

- EF-5：读份额恒为 link/N_active，多实例部署下 70B 的读准入几乎全被拒绝。
- EF-10、EF-11、EF-12、ZC-6、ZC-7。
- EF-2、EF-4、EF-8、EF-14 的残留。

#### 问题 3：结构与实现问题（已验证，含整改引入的新问题）

- **critical 2 项**（都只影响 fenced 部署）：
  - R2-01：多模型共用 kvcat-meta 时，`_epoch.json` 被各 kvcat 互相覆盖；kvcat 重启后 epoch 回退，新实例复用旧权重的命名空间，推理输出被静默污染。
  - R2-28：drain_fenced 是粘滞的。与换权重无关的 sleep/reset 也会把它置位，之后任何一次 bump 都会被仍在用旧权重的实例立即采纳。
- **high（不含上一问的效率项）**：
  - R2-02：fenced 切换失败后卡在 fenced。
  - R2-03：fenced 启动只接受 kvcat 快照，有效超时只有 200 ms，规模化后无法 ready。
  - R2-04：GC 不再按 LRU 淘汰。
  - R2-10：在交付的 IAM 下 kvcat 无法启动。
  - R2-29：多模型共用 kvcat-meta 时，各 kvcat 互相覆盖持久化状态。
- **medium 11 项**：R2-05、R2-06、R2-07、R2-12、R2-13、R2-14、R2-24、R2-30、R2-31、R2-32、R2-37。
- **low 8 项**：R2-08、R2-09、R2-15、R2-16、R2-17、R2-25、R2-26、R2-27。
- **第一轮未修复的结构问题**：
  - vLLM main 兼容（I-1、I-2）。
  - 与 vLLM 的集成：OffloadingSpec 属性（I-4）、instance_id（I-5）、预取连接器（I-6）、背压水位（I-3）、warm-up（I-11）。
  - 其他：C-11、C-17、SE-2、SE-3、ST-1、ST-4。
  - 测试体系（TS-1～TS-3）：仓库测试仍只针对手写 mock，本轮新增的行为没有任何能区分新旧实现的回归测试。

### (c) 下一轮建议

**P0：上线阻断（部署无法完成、错误推理、冷层静默失效或几乎不写入）**

| 顺序 | 问题 | 台账 id | 具体动作 |
|---|---|---|---|
| 1 | R2-10、R2-13、R2-14、R2-30 | F5B-01、F6-01、F7-01；F6-M-1、F7-02；F7-04；F5B-12、F7-M-02 | 目标：交付工件可部署，且能安全重启。① epoch 文件移到已授权且按数据桶隔离的键，如 `kvcat-meta/_epoch/<s3_bucket>.json`，并同步 kvcat-policy.json（同时解决 R2-01 的键冲突）。② bucket-init 的 admin PUT 补上 JSON 请求体，用 jq 回读并断言 mode/algorithm，kvcat-meta 改为在循环之前创建（并保持 strict）。③ kvcat 启动时，epoch 与持久化状态的读取统一做有界退避重试，区分 404 与其他错误；加载失败的 ns 禁止被 persist 覆盖。④ kvcat.service 增加 `RestartSec`、`StartLimitIntervalSec=0`、`After=`/`Wants=rustfs.service` |
| 2 | R2-12 | F5A-01、F7-03 | 实例与 kvcat 账号的 ListBucket 去掉 s3:prefix 条件，或改为 `StringLikeIfExists`，使缺失对象返回 404。mocks3 加载 deploy/iam，增加最小权限账号的契约测试 |
| 3 | R2-31、R2-29 | F5B-M-2、F7-M-01；F5B-10 | 模板改为每个模型一个 kvcat（catalog_url 用每模型占位符），或者 register 时携带 bucket，由 kvcat 校验。kvcat-meta 的键按 s3_bucket 分区。启动时若发现他人的 ns，拒绝启动 |
| 4 | R2-11（及 I-3） | F2-01、F4-02、F5A-02 | busy、tombstoned、claim 不可用都不计为 store 失败：引入 FAIL_SKIPPED，success 只反映层健康；或从模板中去掉 failure_threshold。claim/publish 使用独立超时。同时按 I-3 重新标定背压水位 |
| 5 | R2-19、R2-18 | F1-02、F2-02、F3-2；F1-01、F3-1 | 写作业出队条件恢复为「只看读队列」，或保留最小写份额并加老化。排队中的读作业按截止期过期；准入时的 q 计入排队字节。之后改为对象级调度，同时解决 EF-3 |
| 6 | R2-33 | F2-M-1、F3-3、F4-01 | 写令牌按作业预留或允许透支；L3 发现缺父时只拒绝当前作业。补充跨作业单测（FakeEngine 需要支持 pending 语义），并更正整改记录 |
| 7 | fenced 组：R2-01、R2-28、R2-02、R2-03、R2-05 | F5B-02；F5B-03；F5B-04、F2-04、F4-M-3；F5B-05、F2-05、F4-M-2；F5B-M-1 | 修复完成前，用 lint 拒绝 `weights_epoch=fenced`。修复内容：① epoch 键分区，加载时做单调性校验，或在 ns 字段中改用权重版本或指纹；② fence 绑定「drain 之后观察到的 epoch」或显式权重版本；③ 切换改为两阶段提交，失败可重试；④ fenced 模式允许回退读取同一 ns 的 S3 快照，KvcatClient 按调用设置超时；⑤ initial_init 完成时保留 drain 栅栏 |

**P1：规模化、性能与契约**

- **kvcat 规模化**（对象达到百万级之前必须完成）：
  - R2-20、R2-21、R2-04：增量维护计数与叶子堆，父节点在同一 tick 内入堆；墓碑合并为单条 delta，或按时间保留日志；purge 不再追加 delta；让 delta_log_capacity 生效（R2-27）。
  - R2-32：考虑 RustFS trash 回收滞后。
  - R2-07：把复核移出 gc_tick，并优先比较响应头。
  - EF-8 残留：kvcat 在后台按 seq 维护快照。
  - C-9 残留：所有 S3 调用加超时，退出前持久化。
- **真实组件门禁**（TS-1～TS-3）：使用真实的 vLLM 0.35.0、RustFS 1.1.0 和 deploy/iam 最小权限账号。至少覆盖 drain/close、L5 截断后的下一个作业、两实例并发写同一前缀、fenced 切换失败、kvcat 重启。本轮的 R2-10、R2-11、R2-12、R2-13、R2-33 都能被这类测试发现。
- **GET 零拷贝**：ZC-1、ZC-3、ZC-4，以及 ZC-2 残留与 R2-25。做法是先用 read_head 预校验 Content-Length 等于 row_bytes，再 recv 直写槽位，同时流式计算 xxh3。前提已满足。
- **读准入与预算**：
  - EF-5：份额按实际需求分配，不再按 link/N。
  - EF-4 残留：EMA 加下限，修正 Notified 的注册时序。
  - R2-22：γ 改为观测「提交→完成」的时延，并比较逐样本比值。
  - R2-35：首个失败或熔断打开后，停止后续批次。
- **写路径**：
  - EF-12：先上报 Completion，再异步 publish。
  - R2-08：取消或超时路径释放已授予的 claim。
  - R2-37：写不就绪时，快速失败排队中的 PUT；PUT 超时计入写熔断。
  - ST-1：引擎控制状态无界增长。
- **安全与可观测**：
  - R2-24：admin token 必配，且必须与 data token 不同；kvcat 配置加 deny_unknown_fields。
  - SE-3：MAC 文档化，收紧 `_ns/*` 写权限。
  - R2-06：none_hash_fp 纳入 ns 字段，并告警。
  - R2-16：导出写熔断、fenced、miss_only 指标。
- **vLLM main 兼容**（若计划跟进 main）：I-1、I-2。

**P2：其余 medium/low**

- 第一轮遗留：ZC-6、ZC-7、EF-10、EF-11、EF-13、EF-14、C-8、C-11、C-14、C-16、C-17、I-4、I-5、I-6、I-11、SA-3、SE-2、SE-5、ST-3、ST-4、BD-1、BD-2。
- 本轮新问题：R2-09、R2-15、R2-17、R2-23、R2-25、R2-26、R2-27、R2-34、R2-36。
- 建议优先处理：
  - R2-26：按文档操作会在多处失败。
  - BD-1：接入 CI，并修复 pipeline 中在干净 runner 上必然失败的三项。
  - R2-15：文档承诺的开关打不开。

### 本轮问题编号总表

| 编号 | 严重度 | 标题 | 来源 | 台账 id |
|---|---|---|---|---|
| R2-01 | critical | 共用 kvcat-meta 时 `_epoch.json` 互相覆盖、重启回退，新实例复用旧权重命名空间 | 整改引入 | F5B-02 |
| R2-02 | high | fenced 切换先提交、后 register/快照，失败后卡在 fenced，直到下次 bump | 整改引入 | F5B-04、F2-04、F4-M-3 |
| R2-03 | high | KvcatClient 固定 200 ms 超时，fenced 模式又不回退 S3 快照：规模化后实例无法 ready | 整改引入 | F5B-05、F2-05、F4-M-2 |
| R2-04 | high | GC 每个 tick 只从开始时的叶子中挑选：不按 LRU，各链均摊剥层 | 整改引入 | F5B-09 |
| R2-05 | medium | fenced 的 initial_init 无条件清除 drain 栅栏 | 整改引入 | F5B-M-1 |
| R2-06 | medium | none_hash_fp 以首个注册者为准且被持久化：合法变更后全舰队静默 miss_only | 整改引入 | F4-03 |
| R2-07 | medium | kvcat 复核在 GC tick 内串行、只比对 body；队列可被占满；复核耗时侵蚀宽限期 | 新代码 | F5A-03、F5A-M-1 |
| R2-08 | low | 取消或超时路径不释放已授予的 claim | 整改引入 | F2-03、F4-M-1、F5A-M-2、F6-04 |
| R2-09 | low | DeleteObjects 结果按位置解析，与 RustFS 的元素顺序不符 | 新代码 | F1-04、F7-05 |
| R2-10 | high | kvcat IAM 不覆盖 `_epoch.json`，kvcat 启动即 exit(2) | 整改引入 | F5B-01、F6-01、F7-01 |
| R2-11 | high | busy/tombstoned/claim 超时被报为 store 失败，触发 vLLM 失败背压 | 整改引入 | F2-01、F4-02、F5A-02 |
| R2-12 | medium | 带条件的 ListBucket 使缺失对象返回 403，自愈链路与 S3 注册回退走不通 | 整改引入 | F5A-01、F7-03 |
| R2-13 | medium | bucket-init 的 admin PUT 丢失请求体，脚本在第一个桶即退出 | 整改引入 | F6-M-1、F7-02 |
| R2-14 | medium | kvcat 读取 epoch 失败即退出，加上 systemd 默认限速，节点重启后可能停在 failed | 整改引入 | F7-04 |
| R2-15 | low | allow_unclaimed_writes 无法配置；max_pending_bytes=0 在两层语义相反 | 新代码、整改引入 | F2-06、F4-04、F6-05 |
| R2-16 | low | breaker_write_state 等状态在真实 vLLM 路径下未导出为指标 | 新代码、整改引入 | F3-4、F4-06 |
| R2-17 | low | fenced 模式下 config_info 报告的 ns_id 不是实际使用的 ns | 整改引入 | F4-05 |
| R2-18 | high | 活跃读作业上限且排队作业不过期：队头阻塞、超期滞留、占用主层块 | 整改引入 | F1-01、F3-1 |
| R2-19 | high | 写作业只在读完全空闲时启动：写饥饿，且排队时间计入 vLLM 背压 | 整改引入 | F2-02、F1-02、F3-2 |
| R2-20 | high | GC 每个 tick 在读锁内全表扫描，阻塞 kvcat API | 整改引入 | F5B-06 |
| R2-21 | high | GC 批量墓碑超出 delta 日志容量，全舰队 410 风暴 | 整改引入 | F5B-07 |
| R2-22 | low | 读完成时延的口径失真，γ 自调节恒不触发 | 既有遗漏 + 整改引入 | F3-M-1、F1-M-1 |
| R2-23 | low | 确定性的单键失败没有本地冷却 | 新代码 | F5A-04 |
| R2-24 | medium | admin token 可选并回退为 data token；未知配置键被静默忽略 | 新代码 | F6-03 |
| R2-25 | low | GET 读 body 前不按 row_bytes 校验 Content-Length；按响应头预留最多 1 GiB | 以 ZC-2/SE-3 残留为主 | F1-03 |
| R2-26 | low | 鉴权、IAM、调度变更后，文档与整改条款漂移 | 整改引入 | F6-06、F6-M-2、F7-06、F5A-M-3、F3-5 |
| R2-27 | low | delta_log_capacity 未被使用；s3_timeout_ms 只用于复核 | 新代码 | F5B-13 |
| R2-28 | critical | drain_fenced 粘滞，仍用旧权重的实例会采纳新 epoch | 残留（C-3） | F5B-03 |
| R2-29 | high | 共用 kvcat-meta 时，各 kvcat 互相加载、GC、覆盖对方的持久化状态 | 既有遗漏 | F5B-10 |
| R2-30 | medium | 启动时持久化状态读取出错被当作「没有状态」，之后被残缺状态覆盖写回 | 既有遗漏 | F5B-12、F7-M-02 |
| R2-31 | medium | kvcat 只服务一个桶，模板却用多个桶：错桶删除不释放空间，GC 持续淘汰本桶有效对象 | 既有遗漏 | F5B-M-2、F7-M-01 |
| R2-32 | medium | purge 后 RustFS trash 回收滞后，导致多淘汰 | 残留（C-4） | F5B-08 |
| R2-33 | high | EF-6 整改无效，L3 仍会永久闭锁写链 | 残留（EF-6） | F2-M-1、F3-3、F4-01 |
| R2-34 | medium | 命名空间从不回收 | 既有遗漏 | F5B-11 |
| R2-35 | low | GET 作业在首个失败之后、熔断打开之后仍继续发请求 | 既有遗漏 | F3-M-2 |
| R2-36 | low | irq.sh 把 NUMA 节点号写进 CPU 列表 | 既有遗漏 | F7-07 |
| R2-37 | medium | 存储挂起时，pause/sleep 被积压的 PUT 拖住 | 残留（SA-1） | F6-02 |

合计 37 个：critical 2、high 11、medium 12、low 12。

---
## 一、整改核验总表

说明：

- 按第一轮修复优先级分组（P0 11 项、P1 17 项、P2 38 项）。
- 「依据」列：66 项都由分域评审与独立核验一致判定，没有修复状态进入仲裁。
- 「残留」列：只写核验确认的残留，「→ R2-xx」表示本轮整改引入或关联的新问题。
- 证据：新快照写路径加行号，第一轮快照标 old:。

### 1.1 第一轮 P0

| 编号 | R1 严重度 | 开发者声明 | 本轮状态 | 残留与引入问题 | 依据 | 关键证据 |
|---|---|---|---|---|---|---|
| C-1 | critical | 引擎逐键分类失败；Python 不再调用 mark_absent；只有 404 NoSuchKey 与「完整 200 响应的内容校验失败」才上报；kvcat 用有界队列加 HEAD/GET 复核后再墓碑 | FIXED | 误删有效对象的根因已移除。以下残留都不再导致删除有效对象：verify_enabled=false 时仍立即墓碑（kvcat state.rs:726-728）；pymethod Engine.mark_absent 仍导出（lib.rs:1476-1482）；HEAD 无法区分 NoSuchKey 与 NoSuchBucket。<br>仍可能误删的罕见路径要两个条件同时成立：目录中的 xxh3 发生漂移（claim 过期后，陈旧的 publish 覆盖了目录），且该键又收到 corrupt 上报。<br>→ R2-12（交付 IAM 下自愈链路走不通）、R2-07（复核在 GC tick 内串行） | 一致 | vllm_tier.py:324-333 不再调用 mark_absent；get.rs:140-142 只有 NoSuchKey 才 `mark_absent_key(&kid, "404", false)`，:186-189 只有内容校验失败才上报 corrupt；kvcat gc.rs:79 HEAD 404、:96-100 GET 后 len 或 xxh3 不符才墓碑 |
| C-2 | critical | 同 C-1：4xx、5xx、超时、截断只计入熔断，不上报；配置层拒绝 https | PARTIALLY_FIXED | 后果从「全舰队删除热数据」降为「该实例冷层静默停用」：<br>• 凭据只在 initial_init 时加载一次（lib.rs:521-535；S3Store.creds 不可变，http1.rs:391-397）。凭据过期后，LIST 探针同样失败，读熔断在 Open 与 HalfOpen 之间循环直到重启；写依赖读就绪（lib.rs:279-282），也随之停止。<br>• 启动时不探测 S3。<br>• FAIL_CONFIG 既不进入 miss_only，也没有告警。<br>→ R2-12：交付 IAM 下，缺失对象返回 403，同样落入 FAIL_CONFIG | 一致 | get.rs:123-130：Chunked、MissingContentLength、ShortBody → record_error + FAIL_TRANSIENT；:159-165：其余非 200 只 record_error |
| I-7 | medium | 配置层拒绝 https | FIXED | 没有功能残留；config.py:354、:366 的报错文案仍写 http(s)://（R2-26） | 一致 | config.py:12-13 的正则只接受 `^http://`；engine config.rs:138-143 再次拒绝 |
| C-4 | critical | GC 改用物理字节口径；扣除待删墓碑的字节；每轮只排序一次候选、批量墓碑；到期即删 | PARTIALLY_FIXED | 「宽限期内每个 tick 重复淘汰」和「逻辑/物理字节混用」两个根因已消除。残留：<br>• C-11 的多 kvcat 重复计量。<br>• tomb_phys 也计入已确认 404 的墓碑。<br>• gc.rs:237 只有 `usage > hw` 一道闸门，没有「一直淘汰到 lw」的锁存：单 tick 墓碑不够时，usage 一跌破 hw 就停止（刚越线触发时约 13–14 个 tick 后结束），GC 频繁成批触发。<br>→ R2-04、R2-21（GC 重写引入）、R2-32（trash 回收滞后） | 一致 | gc.rs:197-200 `tomb_phys += o.len as f64 * ec`；:238-239 `let need = target_phys - tomb_phys;`；:37-51 total 取 statvfs 实测容量 |
| EF-7 | high | 每轮只排序一次候选、批量墓碑（与 C-4 同条） | PARTIALLY_FIXED | 复杂度从 O(N·E) 降为 O(N + L log L + E)。核验更正：每个 tick 的写锁时长约为 min(L,E)×0.5–1 µs；长链负载只有毫秒级，只有在 L≳E（短链）时才达到 0.3–0.7 s。<br>→ R2-20（每个 tick 无条件做读锁全表扫描）、R2-04（一轮淘汰被拆到多个 tick，且不按 LRU） | 一致 | gc.rs:179-204 一次读锁收集候选；:241-242 在锁外排序；:244-263 在一次写锁内依次墓碑 |
| C-3 | critical | kvcat 持久化 epoch（`_epoch.json`：bump 先落盘、启动时先读、提供 GET /v1/epoch）；fenced 实例启动时先取 epoch 才置 ready；只有 drain/fence 之后才采纳新 epoch；切换时重置 Presence、frontier、report | PARTIALLY_FIXED | 第一轮的三条主线已消除：未栅栏的实例直接采纳新 epoch、启动时使用无编号的 ns、kvcat 重启后 epoch 归零。前提是只有一个 kvcat，且 IAM 正确。残留与新问题：<br>• R2-28 drain_fenced 粘滞。<br>• R2-01 共用 kvcat-meta 时 epoch 被覆盖回退。<br>• R2-02 切换失败后卡在 fenced。<br>• R2-03 fenced 模式不回退 S3，且只有 200 ms 超时。<br>• R2-05 initial_init 无条件清除 fenced。<br>• R2-10 随附 IAM 不覆盖 `_epoch.json`。<br>• 切换成功时无条件清除两个标志，会吞掉切换 await 期间发生的 drain | 一致 | kvcat state.rs:951-964 启动时读 `_epoch.json`，非 404 即返回 Err；:1002-1020 bump 先 PUT 成功才更新内存；main.rs:102-107 失败即 exit(2)；lib.rs:732-768 只有 `drain_fenced && currently_fenced` 时才切换 |
| SE-1 | critical | kvcat 默认监听 127.0.0.1；data/admin token 文件，常量时间比较；engine 通过 catalog_token_file 发送 Bearer | PARTIALLY_FIXED | 残留：<br>• admin token 可以缺省，缺省时回退为 data token；kvcat 配置没有 deny_unknown_fields（→ R2-24）。<br>• token 走明文 HTTP。<br>• 不校验实例身份与 ns 归属：heartbeat 的 id 取自路径，claim/publish 的 owner 取自请求体。<br>• 401 没有明确信号：static 模式下 register 失败会走 S3 回退，实例仍可能 ready，但 claim 全部失败，PUT 全部 FAIL_TRANSIENT。<br>• insecure=true 且没有配置任何 token 时，admin 路由同样放开 | 一致 | kvcat config.rs:3-5 默认 `127.0.0.1:7070`；:167-180 非 insecure 且没有 token 时拒绝启动；api.rs:44-54 constant_time_eq；engine kvcat_client.rs:39-41 发送 `Bearer {tok}` |
| C-5 | high | report/heartbeat 不再嵌套持有 namespaces 与 instances 两把锁 | FIXED | — | 一致 | kvcat state.rs:704-750 namespaces 写锁只在块内持有，:773 才取 instances 写锁；heartbeat 在 :848-853 读完 ns_flags 即释放，:854 才取 instances。逐个检查 state/gc/reconcile/snapshot/main 中的全部加锁点，没有同时持有两把锁的路径 |
| C-6 | high | 熔断探针改为 ListObjectsV2；截止期与取消不计错误；PUT 按单次尝试采样；p99 至少需要 100 个样本；读写熔断分离 | PARTIALLY_FIXED | 残留：<br>• breaker.rs:102 的下标公式未改，n=100 时 p99 取的就是最大值。空闲 ≥10 s 之后，每次新的突发都会经过 n==100，此时单个 >2 s 的样本就会让熔断打开 30 s。<br>• 读、写熔断共用同一次 LIST 探针的结果。<br>• PUT 侧被截止期截断的尝试仍计为错误（影响低）。<br>• 核验更正：写熔断实际是每个键记一个样本，延迟取最后一次尝试的值。<br>• docs/ops-runbook.md:7-8 仍写 HEAD 探针；部署文档仍描述没有 ListBucket 的实例策略（→ R2-26） | 一致 | lib.rs:932-942 `s3.list(&inner.cfg.bucket, Some("kv/"), Some(1), None)`；instance-policy.json:14-27 ListBucket 条件为 s3:prefix kv/*，探针满足该条件（见 FACTS_R2 事实 26）；get.rs:116-119 截止期 → FAIL_CANCELLED，不计错误；lib.rs:166-167 写熔断 |
| SA-1 | high | drain 等到 active_jobs==0；PUT 有总截止期、put_sem 带超时、503 退避重试 | PARTIALLY_FIXED | 已满足 vLLM drain 契约：drain 返回时，全部完成记录都已可 poll。残留：<br>• 多进程 pause/sleep 不调用 drain，而是等 has_work() 变假；存储挂起时，积压的 PUT 一波一波地跑满 put_timeout（→ R2-37）。<br>• drain(cancel_queued=False) 期间，dispatcher 不看 draining（Python 恒传 True，属潜在问题）。<br>• put_timeout_ms 上限为 120000，drain 最长约 120.7 s。<br>• await_releases 仍是空实现。<br>• 被取消的已授予键不释放 claim（→ R2-08） | 一致 | lib.rs:1535 置 draining；:1536-1581 取消排队作业，推送 FAIL_CANCELLED；:1586-1605 无上限地等待 active_jobs==0；:1017-1022 先 push_completion 再递减；put.rs:33 job_deadline |
| SA-2 | medium | close 等活跃作业结束后清空槽位，再 shutdown_timeout；SlotRegion 改为 Arc；start 时校验区域长度；Python 持有 memoryview 导出，shutdown 先 drain | FIXED | 只剩代码卫生问题：<br>• SlotRegion 仍可 Clone。<br>• slot_slice 是一个返回外部内存借用的安全 API。<br>• start 仍接收裸地址，region_len 可省略。<br>• close 的等待没有上限，也不打日志；一旦发生 SA-3 所说的锁毒化，关闭会永久挂起 | 一致 | lib.rs:1640-1664 依次 closed、draining、等待 active_jobs==0、`slot_region = None`、`shutdown_timeout(2 s)`；vllm_tier.py:356-369 drain → close → `v.release()`；lib.rs:1205-1212 校验区域长度 |

### 1.2 第一轮 P1

| 编号 | R1 严重度 | 开发者声明 | 本轮状态 | 残留与引入问题 | 依据 | 关键证据 |
|---|---|---|---|---|---|---|
| ZC-1 | high | 明确延后（ZC-1/3/4） | NOT_FIXED | 三次额外触碰都还在：chunk → body memcpy（约 2.1 ms/对象）、整对象 xxh3 重读、body → 槽位拷贝。<br>单次 read ≤64 KiB，每对象 ≥320 次；550–700 对象/s 时为 17.6–22.4 万次/s。<br>每个在途 GET 约占 21.05 MB（另含 future 内一个 8 KiB 的 tmp），32 个在途约 0.674 GB | 一致 | http1.rs:275 `vec![0u8; 65536]`、:288 `body.extend_from_slice(&chunk[..n])`；get.rs:169-176 先 verify_get，:195 才 write_slot |
| ZC-2 | high | GET body 预分配 | PARTIALLY_FIXED | 倍增 realloc 已消除。残留：<br>• 不按 row_bytes 设上界（→ R2-25）。<br>• 64 KiB 中转块与 extend 仍在。<br>• 每个对象都新分配、返回即释放，没有复用。glibc 动态 mmap 阈值被抬高后改从 arena 分配，arena 被 trim 之后再复用又要重新缺页，每对象 0–5,120 次缺页，需实测 | 一致 | http1.rs:269 `body = Vec::with_capacity(expected.min(1 << 30));`；get.rs:111-112 `s3.get(&inner.cfg.bucket, &obj_key)` 不传 row_bytes |
| ZC-3 | medium | 明确延后 | NOT_FIXED | 约 3.85 ms 的同步段不让出（xxh3 1.75 ms + 拷贝 2.1 ms）。在作业数上限下，这段 CPU 只落在 ≤4 个任务上 | 一致 | get.rs:169-197 从 verify 到 write_slot 之间没有 await；slots.rs:76-78 `copy_nonoverlapping`；crates/ 中只有 kvcat 的 dwpd.rs:234 用到 spawn_blocking |
| ZC-4 | medium | 明确延后；另称 release 已改为 opt-level=3 | NOT_FIXED | 收完后对整对象 xxh3 重读一遍：SSE2 约 1.75 ms/对象，线速时约 0.96 核。opt-level 与 LTO 不影响 SIMD 实现的选择（构建既没设 RUSTFLAGS，也没设 target-cpu），也没有改用流式 Xxh3 | 一致 | verify.rs:74 `xxh3_hex(&resp.body)`（文件与第一轮相同）；Cargo.toml:41-44；xxhash-rust 0.8.21 src/xxh3.rs:16-31 在编译期选择实现 |
| ZC-5 | medium | PUT 先拿许可、再借用槽位切片，去掉整行拷贝 | FIXED | 没有有意义的残留。池化连接首次出错时，会从槽位重新发送整个 body；这仍在作业生命周期内，是安全的 | 一致 | put.rs:147-148 先 `timeout_at(..., put_sem.acquire())`；:159 slot_slice；slots.rs:90-92 用 `from_raw_parts` 借用；http1.rs:140-144 `write_all(b)`；lib.rs:1033-1045 作业返回后才 push_completion |
| EF-1 | high | absent 查询改读锁，过期改为定时清理 | FIXED | timer_loop 每秒在写锁下做一次 O(absent 数) 的 prune。C-1 修复后 absent 集合很小，可以忽略 | 一致 | presence.rs:84-132 查询方法都是 `&self`；lib.rs:1267、1276、1285、1290 用 `presence.read()`；lib.rs:915 `prune_expired` |
| EF-2 | high | 新增活跃读写上限与读优先；完整的调度改造明确延后 | PARTIALLY_FIXED | 残留：remaining_bytes 从不递减；GetJob.pos 没有任何读取点；准入时的 q 不含排队作业；截止期只在派发之后检查；K_WAY 批次 join_all 仍在。GET 的 CPU 并行度被限制在 4 个任务。<br>→ R2-18（队头阻塞）、R2-19（写饥饿） | 一致 | lib.rs:965 `max_active_reads = (max_inflight_reads / K_WAY).max(1)`（模板下为 4）；:986-989 `q.active_reads == 0 && …`；policies.py:80 `q = inflight_read_bytes()` |
| EF-3 | high | 明确延后（EF-2/3/5 的完整改造），同时新增了活跃作业上限 | WORSE | 单作业锁步、CPU 串行的根因没动。第一轮作业数 >4 时能用满 10 个 worker，现在固定 ≤4 个任务。<br>要跑满 11.5 GB/s，每个作业需要 ≥2.875 GB/s，即每对象串行 CPU ≤7.29 ms。按 7–12 ms/对象估算，4 个作业合计 7.0–12.0 GB/s，为链路的 61–104%，需实测。<br>→ R2-18 | 一致 | get.rs:218-223 每批 ≤K_WAY 个 fetch_one，然后 join_all；lib.rs:965、:978 |
| EF-4 | high | Q_max 设下限并补唤醒；文档称「先预算后许可」 | PARTIALLY_FIXED | 冻结问题已解除：最坏情况下在约 1 s 的窗口内被限制为 8 行在途。残留：<br>• 准入用的 EMA 会低估。空闲后第一个窗口只完成 1 个对象时，b_share=13,256,529 B/s，128 键的 ETA≈202.5 s，必然被拒，而且这个拒绝结果会缓存到请求结束。<br>• 代码仍先拿许可、后等预算，与 dev-plan:2060 不符（→ R2-26）。<br>• Notified 在预算检查之后才创建，两者之间发生的 notify_waiters 会丢失，最多推迟到下一次 notify_one 或下一个 1 s tick | 一致 | get.rs:68-73 `.q_max().max((inner.row_bytes * K_WAY) as f64)`；lib.rs:713-719、:913-914 notify_waiters；get.rs:58 先 acquire |
| EF-5 | high | 明确延后 | NOT_FIXED | 第一轮结论全部成立：read_demand 恒为 link，带宽按实例数均分。最小可准入长度 L：N_active=1 时 2,048 token，2 时 7,808，4 时 97,856，8 时 298,048 | 一致 | budget.rs:79-81（与第一轮逐字节相同）；lib.rs:697-700、:706 `read_weight: 1.0`；kvcat state.rs:892 weighted_max_min |
| EF-6 | high | 「EF-6 L5 不永久闭锁」（整改记录 :13；dev-plan:2061；FINAL_PLAN:1107） | NOT_FIXED | 只删掉了 L5 处的 `store_frontier_ok = False`。被截断的末键不在 pending 中，vLLM 也不会重新提交，所以下一作业的首键缺父，L3 照样永久闭锁。令牌桶容量仍只有 1 s：每个请求最多写 5 块（20 MiB 行）或 7 块（16 MiB 行）。<br>→ R2-33 | 一致 | policies.py:204-207 只 break；:190-199 L3 处 `st.store_frontier_ok = False`；budget.rs:27、:126 容量 = 速率×1 s；tests/unit/test_policies.py:199-203 只测了一次截断 |
| EF-8 | high | delta 日志上限改为 8000；完整改造与二进制快照延后 | PARTIALLY_FIXED | 已改：Fuse16::build 移出锁；日志 1200 → 8000；410 之后拉取失败会设置 catalog_down_start。<br>残留：<br>• clone+sort 仍在读锁内。<br>• seq 一变就不命中缓存，构建期间 seq 变了也不回存。<br>• 所有请求都只有 200 ms 超时；处理器同步执行。<br>• snap-latest 仍每 300 s 才写一次。<br>• delta_log_capacity 没被使用（→ R2-27）。<br>• 核验更正：GC 运行时每个对象的生命周期产生 3 条 delta，稳态 150–450 条/s，8000 条只覆盖约 18–53 s，实例启动时落入 410 循环的概率约 82–94%。<br>• 410 后只要 S3 回退成功，catalog_down_start 就被置为 None，视图落后最多 300 s 时 catalog_lag_seconds 仍为 0。<br>→ R2-03、R2-21 | 一致 | kvcat state.rs:565 构建移到锁外；:193 `> 8000`；:553-563 读锁内 present_keys + sort；:547、:576；kvcat_client.rs:26 `timeout_ms: 200` |
| I-9 | medium | 新增 catalog_meta_bucket | FIXED | IAM 模板仍硬编码 kvcat-meta，换桶名要手工同步；默认部署不受影响 | 一致 | config.py:376-378；engine config.rs:78、135-136；lib.rs:401-405 `s3.get(&inner.cfg.catalog_meta_bucket, &key)` |
| ST-2 | high | claims 在 publish 时删除并定时清理过期项，新增 release API；child_count 归零即删除；清理过期 instances；frontier reqs 限为 2 个 | PARTIALLY_FIXED | 指标 Vec 仍只 push 不清理（state.rs:583-587、reconcile.rs:211-216），410 风暴下每次重建都 push；命名空间永不删除（→ R2-34） | 一致 | kvcat state.rs:689 publish 后 `claims.remove`；gc.rs:270 retain 掉过期项；state.rs:931-945 release_claims；:855 剔除 300 s 无心跳的实例；:742-744 frontier reqs ≤2 |
| ST-1 | high | 未提及 | NOT_FIXED | adds/removes 只在 apply_snapshot 时裁剪，而它只在 init、410、fenced 切换时调用；frontier_counts 只在 fenced 切换时清空，而模板全部是 static。kvcat 的 delta 日志从 1200 增到 8000 后 410 更少，裁剪反而更罕见 | 一致 | presence.rs:30-39；lib.rs:862-864 `ctrl.frontier_counts.insert(...)`；stats_map 不导出各表大小 |
| I-1 | high | 明确延后（vLLM main 兼容） | NOT_FIXED | vLLM main 默认 async_init=False 时 Engine.start 永不执行：lookup 全部 MISS，store 全部在 L0 丢弃。本轮新增的 `_bg_started` 幂等保护让第一轮的修复可以直接落地，但修复本身没做 | 一致 | compat.py:12（与第一轮相同）；vllm_tier.py:130-131；vllm-main offloading/scheduler.py:272、:2038-2042 |
| I-2 | high | 明确延后 | NOT_FIXED | 所有完成路径都写 UNIX 秒。16 MiB 作业的样本约为 1.1e8 s/MiB；预热 10 次之后，第 11 次完成就进入压力态 | 一致 | lib.rs:50-55 unix_secs_f64；vllm_tier.py:298、:316 原样透传；vllm-main tiering/manager.py:901-904 |

### 1.3 第一轮 P2

| 编号 | R1 严重度 | 开发者声明 | 本轮状态 | 残留与引入问题 | 依据 | 关键证据 |
|---|---|---|---|---|---|---|
| ZC-6 | medium | 明确延后（二进制快照） | NOT_FIXED | JSON+base64 的多次全量拷贝、kvcat 逐键克隆并排序、persist 时深拷贝、小消息双重序列化，全都没变。唯一的变化是 read_response 按 Content-Length 预分配，下载时不再倍增扩容 | 一致 | kvcat_client.rs:63-64；fuse16.rs:183-193（与第一轮相同）；kvcat state.rs:547-548 `s.clone()` |
| ZC-7 | medium | 明确延后（FFI 批量零拷贝） | NOT_FIXED | 与第一轮相同，只是失败路径不再调用 mark_absent，省下约 0.6–1.4 ms | 一致 | lib.rs:1288、1326-1335、1390-1396 参数仍是 `Vec<Vec<u8>>`（pyo3 0.23.5 逐元素提取）；key.rs:57 `format!("{}-g{}", hex::encode(...))` |
| EF-9 | medium | ensure_ns 增加读锁快路径；frontier reqs 限为 2 个；完整改造延后 | WORSE | ensure_ns 的读锁快路径是真改进。但 GC 现在每个 tick 都无条件在读锁内，对每个 Present 对象做一次 child_count 哈希查找，并克隆叶子候选：600 万对象时每次约 0.75–1.5 s（估算，需实测）。有写者排队时，这段扫描会挡住全部读者（→ R2-20）。<br>另外新增了在写锁下对 claims、child_count、frontier 的全表 retain；report() 中 frontier 的全表 retain 与 persist_state 的深拷贝仍在 | 一致 | gc.rs:179-204 位于 :237 的 usage 判断之前；old: gc.rs:49-62 同一位置只累加 len；gc.rs:267-275 |
| EF-10 | medium | 「C-6/EF-10：…p99 需 100 样本、截止期/取消不计错误、读写熔断分离」 | NOT_FIXED | 高速率下，每次 record 仍要做 O(n) 计数，并分配、排序整个 10 s 窗口，全程持锁。548–685 GET/s 时窗口 n≈5.5k–6.9k，每次 record 约 0.05–0.3 ms，占 IO 侧单核的 3–20%。调度线程每次 lookup 都要取同一把锁。<br>本轮的三处改动都不影响高速率下的成本。核验更正：404 NoSuchKey、内容校验失败、FAIL_LOCAL、截止期取消不记样本 | 一致 | breaker.rs:94-105；lib.rs:276 `self.breaker.lock().unwrap().is_closed(now_s)` |
| EF-11 | medium | 未提及 | NOT_FIXED | 与第一轮相同。metrics.py、request_state.py、namespace.py、compat.py 与第一轮逐字节相同 | 一致 | vllm_tier.py:204、:209、:216 每键 2–3 次 FFI；metrics.py:132-135 `tuple(sorted(...))`；policies.py:165-167 |
| EF-12 | medium | 未提及 | NOT_FIXED | 仍逐键串行；claim 与 publish 仍同步 await；本轮又新增一次同步 release（≤200 ms）。外层的 1000 ms 和 500 ms 超时无效，实际都是 200 ms。dev-plan:719-720 要求的「先上报 Completion、再异步 publish」仍未实现 | 一致 | put.rs:86 `for i in 0..n`；:280-298 publish 在构造 CompletionData 之前；:301-309 release；kvcat_client.rs:26 |
| EF-13 | medium | 未提及（代码已改为在线程启动回调中绑核） | PARTIALLY_FIXED | 每个 kvs3-io worker 现在自行绑核，EngineCore 主线程不再被收窄。残留：<br>• sched_setaffinity 的错误被 `let _ =` 丢弃：掩码与容器 cpuset 无交集时返回 EINVAL，部分相交时静默收窄到交集。<br>• 没有亲和性测试。<br>• 同机多个 DP 仍绑同一组 CPU | 一致 | lib.rs:1222-1228 `rt_builder.on_thread_start(...)`；tokio-1.55.0 runtime/blocking/pool.rs:790-793 |
| EF-14 | medium | 未单列；代码改为出错时只丢弃该连接 | PARTIALLY_FIXED | 出错时不再清空整个 host 的连接池。残留：<br>• 每个 host 仍只保留 8 条空闲连接，io.connections 不生效。<br>• 池化连接第一次尝试出任何错误，都会把整个请求重发一遍。<br>• 静默断开（没有 RST）的池化连接不会触发重发，而是阻塞到 fetch_deadline，再按 TRANSIENT 计入熔断。install-deploy.md:312、381 记录过中继 10 s 空闲断连的事故。<br>• 没有 keepalive | 一致 | http1.rs:171-179 `force_fresh = true; … continue;`；http1.rs:51-55 `Self::new(8)`；engine config.rs:30 connections 没有任何读取点 |
| C-7 | medium | DeleteObjects 改用 quick-xml 解析 Deleted/Error，只 purge 确认删除或 NoSuchKey 的键 | FIXED | 解析器按位置取文本，与 RustFS legacy 布局的元素顺序不符：<br>• Error 项的 key 与 code 互换。RustFS 把不存在的键报为 Deleted，所以目前没有实际影响。<br>• 桶一旦启用版本控制，DeleteMarker 排在 Key 之前，所有 purge 都会失败。<br>→ R2-09 | 一致 | http1.rs:299-354；gc.rs:317-330 `if !deleted.contains(&ok_obj) && !no_such { … continue; }`；reconcile.rs:172-193 |
| C-8 | medium | 完整改造明确延后；report 失败时回填缓冲；delta 日志改为 8000；跨 ns 的 publish 直接丢弃 | PARTIALLY_FIXED | 残留：<br>• pending_publishes 没有上限，每秒整批重发，失败则全部推回。<br>• 未设置 DefaultBodyLimit（axum 0.8.9 默认 2 MiB）；客户端先按 JSON 解析响应再看状态码，识别不了 413。<br>• 每个对象一条 delta；delta_log_capacity 未被使用。<br>• 非当前 ns 的积压被静默丢弃，没有日志也没有指标。<br>• 核验更正：回填实际每类最多约 1999 条；frontier 上报失败时直接丢弃，不回填 | 一致 | lib.rs:866-884 回填；put.rs:293-297 push 无上限；lib.rs:841-851；kvcat api.rs:174-178；kvcat_client.rs:57-66 |
| C-9 | medium | reconcile 不再收编墓碑；只有 404 才判无效；对账改到后台 | PARTIALLY_FIXED | 残留：<br>• load_all_persisted 与 load_epoch 仍在 bind 之前执行。<br>• S3Store 的所有操作都没有超时：只有 10 s 连接超时，没有读超时，也没有 keepalive。<br>• s3_timeout_ms 只用在复核上（→ R2-27）。<br>• discover 仍对 kv/ 全量 LIST，每个 ns 串行 HEAD。<br>• delta 没有代际 ID，引擎直接 `seq = d.seq`。<br>• 核验补充：没有停机前持久化（main.rs:203 未接 graceful shutdown），每次重启都丢失最近 ≤300 s 的目录变更，并使 seq 回退。<br>→ R2-30 | 一致 | main.rs:189-202 先 bind、再 spawn 对账；reconcile.rs:95 跳过 Present 与 Tomb 状态，:105-113 只有 404 才判无效；main.rs:100-108 加载仍在 bind 之前 |
| C-10 | medium | PUT 设总截止期；put_sem 带超时；503 退避重试；修正 claim 语义；增加 release | PARTIALLY_FIXED | 已落实：4xx → FAIL_CONFIG；所有失败计入写熔断；503 退避重试；已授予但未写成的键会 release。残留：<br>• 取消判断在 claim 结果匹配之前，所以被取消的已授予键、claim 超时的键都不会 release（→ R2-08）。<br>• 503 退避期间仍持有许可，可能越过 job_deadline。<br>• Python 不读 failures，也没有 PUT 错误分类指标。<br>• 写熔断的半开探针是 LIST，只有 PutObject 被拒时探针仍会成功。<br>• `__invalid_{i}` 键参与了 claim，却不会被 release。<br>• busy/tombstoned 与 claim 不可用被改报为失败，与设计不符（→ R2-11） | 一致 | put.rs:111-114；:115、:255、:301-309；:257-262 4xx → FAIL_CONFIG；:221-225 503 退避 |
| C-11 | medium | 明确延后 | NOT_FIXED | 第一轮结论全部成立；唯一的变化是 total 改用 statvfs 实测容量 | 一致 | dwpd.rs:233-234 把挂载点当成 nvme 设备；try_take 只在测试中调用（dwpd.rs:42、:314-319）；gc.rs:237-239 每个 kvcat 都按全局 usage 计算整份 target；bucket-init.sh:25 在同一个 RustFS 上建 6 个模型桶 |
| C-12 | medium | inflight_write_bytes 用 RAII 维护，并检查 max_pending；增加活跃读写上限与读优先 | FIXED | 引擎侧 lib.rs:1415 的 max_pending 拒绝实际上不可达，因为 Python 的 L5 检查更严。<br>同一项整改加入的 `active_reads == 0` 条件引入了 R2-19 | 一致 | lib.rs:1413-1428 先检查再累加，:1431-1435 失败回滚；put.rs:15-25 WriteBytesGuard；lib.rs:1543-1558 drain 时扣减 |
| C-13 | medium | ns_id 不再包含 none_hash_fp；首次拿到 none_hash 后重新注册 | PARTIALLY_FIXED | kvcat 路径上的跨实例核对已经生效。缺口：<br>• 以首个上报者为准，错配实例先上报时，正确的实例反被 miss_only（→ R2-06）。<br>• 首个请求之后到下一次成功心跳之间（约 1 s）检测不到。<br>• register 超过 200 ms 落到 S3 回退时，不比对 fp。<br>• hash_algo 只校验配置字符串 | 一致 | lib.rs:1484-1502 置 nh_dirty；:777-783 心跳后重新注册；kvcat state.rs:808-822 先 diff 再 fill；api.rs:213-214 返回 409；lib.rs:461-463 置 miss_only |
| C-14 | medium | 完整版延后；parent 不一致改为只算本地 MISS | PARTIALLY_FIXED | 「父链不一致 → 上报 corrupt → 墓碑删除」这条后果已消除。根因（私有字典里混入了边界键和过期键）没改。<br>FAIL_LOCAL 没有本地负缓存，受影响的混合/滑窗模型每次都会 HIT → GET → 同样失败（→ R2-23）。边界键作为父键时，L3 会闭锁写链。<br>模板中的稠密模型和 MLA 模型不会触发 | 一致 | get.rs:181-185 `VerifyReason::Parent => { … return FAIL_LOCAL; }`；compat.py:40-45、namespace.py:31-48 与第一轮相同 |
| C-15 | medium | 计算 ns_id 时排除 none_hash_fp | FIXED | 只在新旧版本混跑的滚动升级期间，旧版实例切换 epoch 时仍会把 fp 算进 ns_id | 一致 | ns.rs:51-67 `m.remove("none_hash_fp")`；ns.rs:280-286 有单测；ns_id_from_fields 只有一个调用点，engine config.rs:188 |
| C-16 | low | 切换时重置 Presence、frontier、report；PUT 固定使用作业开始时的 ns；跨 ns 的 publish 直接丢弃 | PARTIALLY_FIXED | delta_loop 在 await 之前读取 ns 和 seq，返回后不复核。如果旧 ns 的 delta 响应在切换之后才返回：<br>(1) control.seq 被写回旧 ns 的 seq，新 ns 在（快照 seq, 当前 seq] 区间的增量被静默跳过，直到下一次 410 或切换。<br>(2) 带旧的大 seq 的 adds 在之后的 apply_snapshot 中被保留，相关键每 600 s 误判一次 HIT 并 GET 得到 404。<br>report_loop 有同样的竞态，但无害。触发窗口要求 delta 请求恰好跨越切换中的两次 kvcat 往返，概率低。<br>→ R2-02 | 一致 | lib.rs:739、742-743；put.rs:43、:273-278；lib.rs:630-631 读取 ns/seq，:643 `control.seq = d.seq` |
| C-17 | low | 未提及 | NOT_FIXED | 第一轮结论全部成立 | 一致 | gateway/classify.py:8-10 `list(text.encode("utf-8"))`；plugin.py:26 `body.pop("kv_transfer_params", None)`（都与第一轮相同） |
| I-3 | medium | 未提及 | NOT_FIXED | 高水位仍比 vLLM NETWORK 默认值紧 12.5 倍；被丢弃的作业会经 L3 闭锁写链（→ R2-33）。本轮把 busy/tombstoned 与 claim 超时改报为失败，使模板中的 failure_threshold=3 更容易触发（→ R2-11） | 一致 | deploy/vllm/*.json:23-25 `high_water_s 0.004, low_water_s 0.002, failure_threshold 3`；vllm-0.35.0 tiering/backpressure.py:252、:255-273 |
| I-4 | medium | 明确延后 | NOT_FIXED | tp_size 恒为 1，H2D 项被高估 TP 倍；mla_single_copy 恒为 False；docs/model-adaptation.md:75 仍声称这些值由 vLLM 注入 | 一致 | vllm_tier.py:102-104 用 getattr 回退；vllm-0.35.0 kv_offload/base.py:809-840 没有这些属性 |
| I-5 | medium | 明确延后；在 ST-2 下新增过期 instances 清理 | NOT_FIXED | 根因未改。实例表 300 s 清理缓解了「永不回收」。但现在旧进程遗留的 claim 会让新进程拿到 busy，作业失败并计入 vLLM 的 failure_threshold（→ R2-11）；优雅关闭时，被 drain 取消的已授予键也不 release（→ R2-08） | 一致 | vllm_tier.py:104 `getattr(offloading_spec, "instance_id", f"inst-{id(self)}")`；kvcat state.rs:855 |
| I-6 | medium | 明确延后 | NOT_FIXED | 启用 P3 预取时因 ImportError 无法启动；即使修好导入，探测键与 OffloadKey 仍不在同一个键域 | 一致 | connector.py:6（与第一轮相同）；vllm_tier.py:404-414 |
| I-8 | medium | 默认部署改用普通桶，并移除 30 天 ILM；claim 失败时默认不写；claim 支持 release，TTL 覆盖作业时长 | FIXED（对新部署） | 迁移残留：<br>• 按旧脚本部署的桶上仍挂着 30 天 Expiration。新脚本必然在 :27 退出，执行不到 :31 去覆盖它（→ R2-13）。<br>• lockless 名单在每个进程里只读一次，修改后必须重启 RustFS，文档没写。<br>• allow_unclaimed_writes 在文档中写成可配置，实际 TierConfig 拒收（→ R2-15）。<br>• 移除 ILM 后，写到错误桶的对象没有兜底删除（→ R2-31） | 一致 | rustfs.env:14 `RUSTFS_LOCKLESS_CACHE_BUCKETS=`；bucket-init.sh:31 只剩 AbortIncompleteMultipartUpload；put.rs:44 TTL ≥ put_timeout+10 s；put.rs:66-82 claim 失败即不写 |
| I-10 | medium | 修正 bucket-init、rustfs.service、IAM；新增 catalog_meta_bucket（I-9） | PARTIALLY_FIXED | 已修：obj-baseline 去掉了 client；rustfs.service 改为 `rustfs server`；bucket-init 增加 curl ≥8 检查。<br>回归：bucket-init 的 admin PUT 丢了 JSON 请求体，RustFS 1.1.0 返回 400，脚本在第一个桶就退出。对 curl ≥8 的主机，这一子项实际是变差了（→ R2-13）。<br>未生效：S3 注册回退先 GET `_ns/<ns>.json`，在交付 IAM 下缺失对象返回 403，走不到新授权的 PUT（→ R2-12）。第一轮旧 IAM 下同样在 GET 这一步得到 403，所以这部分属于残留 | 一致 | obj-baseline.json:13-30；rustfs.service:8；bucket-init.sh:19 没有 -d；rustfs-1.1.0 admin/handlers/durability.rs:83-86；lib.rs:474-480、:512-513 |
| I-11 | low | 明确延后 | NOT_FIXED | 全部成立 | 一致 | tools/warmup.py:15-19（与第一轮相同） |
| SA-3 | low | 用 catch_unwind 兜底 completion | PARTIALLY_FIXED | 作业 panic 已转为 FAIL_TRANSIENT 完成；close 之后也不会再在已关闭的 runtime 上建定时器。残留：<br>• 完成上报和计数递减不是 RAII，内部用 `lock().unwrap()`；engine 中没有任何 PoisonError 处理，lib.rs 有 95 处 unwrap 加锁。<br>• 锁一旦毒化，pymethod 会抛 PanicException（BaseException，绕过 vLLM 的 `except Exception`）；drain（每 60 s 一条日志）和 close（不打日志）都会无限等待。<br>• dispatcher 与 5 个后台循环没有 panic 防护。<br>以上都要先发生 panic，静态检查没有找到现实的 panic 点 | 一致 | lib.rs:1003-1016、1031-1044 catch_unwind；:1017-1022 递减计数是普通代码 |
| SE-2 | medium | 明确延后 | NOT_FIXED | 全部成立 | 一致 | request_state.py:36 与 gateway/*（与第一轮逐字节相同）；vllm_tier.py:185；policies.py:232-233 |
| SE-3 | medium | 明确延后 | NOT_FIXED | 全部成立。新增的 `_ns/*` PutObject 让任何一个实例的凭据都能改写所有模型桶的命名空间描述符；S3 注册回退正是据此判定 miss_only，可以被利用来让其他 static 实例降为只 miss | 一致 | http1.rs:435-438、448 UNSIGNED-PAYLOAD；lib.rs:1144 `KVS3_MAC_KEY` 没有文档；instance-policy.json:28-37 |
| SE-4 | medium | parse_object_key 遇到短 hash 不再 panic | FIXED | — | 一致 | key.rs:112-114 在切片之前检查 `hex_hash.len() < 4`；main.rs:196-202 对账在 spawn 中执行，将来即使出现新的 panic，也不会导致进程退出 |
| SE-5 | low | 移除被跟踪的 .so；修正 bucket-init | PARTIALLY_FIXED | 默认口令已去掉，.so 已删除。残留：<br>• README.md:17 与 install-deploy.md:8 仍引用被 gitignore 的凭据文档。<br>• install-deploy.md:27-28、:301-303 有内网 IP 与主机名；:48、:61 有开发者主机路径。<br>• Credentials、CredFile 和 kvcat Config 都派生 Debug，且包含 token/secret；目前未发现 `{:?}` 输出，属潜在风险。<br>• 同一脚本本轮引入了更严重的功能回归（→ R2-13） | 一致 | bucket-init.sh:5-8 `: "${RUSTFS_ADMIN_AK:?…}"` |
| ST-3 | low | 未单列；新增 catalog_meta_bucket（I-9） | PARTIALLY_FIXED | meta 桶名已可配置，派发上限已加。仍在：<br>• 三个 crate 级 `#![allow(dead_code)]`。<br>• io.connections 只解析、不使用；prefix_closed 从未被读取。<br>• 死代码：rdma.rs、sched.rs 的 pick_next_read、released、await_releases、Engine.mark_absent。<br>• s3/mod.rs 仍导出 memory 与 sigv4_verify。<br>本轮新增的配置漂移见 R2-15 | 一致 | lib.rs:1 `#![allow(dead_code)]`；http1.rs:51-54 `Self::new(8)` |
| ST-4 | low | 明确延后（RDMA） | NOT_FIXED | 全部成立；文档中没有「未实现」的说明 | 一致 | rdma.rs 与第一轮相同；get.rs:238、put.rs:324 `release_token: 0`；lib.rs:1611-1616 await_releases 为空实现 |
| BD-1 | medium | 移除被跟踪的 .so；称本地门禁全部通过 | PARTIALLY_FIXED | 已修：.so 删除；.gitignore 与 .dockerignore 加了排除项；requires-python 与 abi3-py312 一致；CI 改为先构建再测试；去掉了 `\|\| true`。<br>残留：<br>• 仓库里既没有 .github 也没有 .gitlab-ci.yml，CI 未接入。<br>• 若按 pipeline.yml 接入，以下几项在干净 runner 上必然失败：pipeline.yml:18 的 `pytest tests/mocks3` 没有测试文件（退出码 5）；:43 的 lint 默认 stat 模板中的 /etc/kvs3/creds.json 与 kvcat.token；kvcat、mocks3 没有 tests/ 集成测试。<br>• conftest.py:9-13 仍从源码树导入，没有构建 ID 断言。<br>• build-image.sh:178 的 tar 不排除 *.so | 一致 | .gitignore:11-12；pyproject.toml:9 `>=3.12`；ci/pipeline.yml:13-14、:18、:43 |
| BD-2 | low | release 改为 opt-level=3 | PARTIALLY_FIXED | xxh3 仍走 SSE2；SigV4 每个请求重新派生签名密钥；未评估分配器；thin 与 fat LTO 差异很小。整体影响低 | 一致 | Cargo.toml:41-44；Dockerfile:52 与 ci/pipeline.yml:13 都没有 RUSTFLAGS；sigv4.rs 与第一轮相同 |
| TS-1 | medium | 未提及 | NOT_FIXED | mock 与契约测试都没变。本轮新增的行为只在 mock/FakeEngine 下覆盖，包括：drain 先于 close、导出释放、none_hash 重新注册、busy 改报失败对背压的影响、L5 截断后的下一个作业。FakeEngine 没有 pending 语义，L5 → L3 这条链路在单测中测不到 | 一致 | tests/mock_vllm 与 tests/contract 新旧 `diff -rq` 无差异；mock 的 kv_cache_utils.py:1 NONE_HASH 为全零；conftest.py:186-199 FakeEngine |
| TS-2 | medium | 未单列；称 pytest 全部通过，并在真机上验证过（未核实，也未自动化） | NOT_FIXED | 本轮 drain、close、鉴权、claim 释放这几项整改，都没有能区分新旧实现的回归测试：<br>• drain 用例用 150/200 ms、断言 <1.5 s，第一轮实现的上限是 1.2 s，同样能通过。<br>• engine 没有 drain、close、run_put_job 的 Rust 单测。<br>• harness 全部以 insecure 启动。<br>• 没有 admin/data token 分离的测试 | 一致 | conftest.py:20 `ROW_BYTES = 64`；test_engine.py:339-354；harness.py:115 `insecure = true` |
| TS-3 | low | 未提及 | NOT_FIXED | 全部成立。mocks3 不加载 deploy/iam 策略，R2-10、R2-12 这类 IAM 回归无法被仓库测试发现 | 一致 | crates/kvs3-mocks3/src/api.rs、sigv4_verify.rs 与第一轮逐字节相同；deploy/README.md:42 写的真实环境是 RustFS 1.0.7 |

---
## 二、热链路 zero-copy 复核

### 2.0 说明

- 步骤表的来源：
  - GET 用 F1 的 30 步追踪；PUT、LOOKUP、CONTROL 用 F2 的追踪。
  - 并入了 F3、F5A、F5B、F6 追踪中的补充，以及各核验者的 trace 更正。凡经核验更正的地方，备注里标「核验更正」。
- 「拷贝类型」取值：无 / 内核→用户 / 用户→内核 / 用户态 memcpy / 哈希遍历（额外读一遍）/ 仅分配 / FFI·Python 转换 / 序列化。
- 「与第一轮比」：**变化** 表示本轮改动过该步骤，未变表示与第一轮相同。
- 凡对 16–20 MiB 对象体存在可消除的拷贝或额外遍历的步骤，标 **否（载荷）**；每键几十到几百字节的转换标「否（元数据）」；TCP 下必需的一次内核↔用户拷贝标「不可避免」。
- 字节量按 20 MiB（20,971,520 B）的行估算，部署模板的行大小为 16–20 MiB。

### 2.1 GET 链路（S3 → vLLM CPU 主层 /dev/shm 槽位）

| # | 位置 | 操作 | 拷贝类型 | 字节量与成本 | 与第一轮比 | 零拷贝与备注 |
|---|---|---|---|---|---|---|
| 1 | python/kvs3/vllm_tier.py:233-253 | submit_load：materialize；计算 deadline_s（policies.py:48-57）；生成 parents（namespace.py:106-110，遍历整个前缀）；调用 `_eng.submit_get` | FFI·Python 转换 | 每键约 36 B key、36 B parent、4 B slot、4 B pos；2048 键约 164 KB | 未变 | 否（元数据）。在调度线程上执行，持有 manager 锁与 GIL |
| 2 | crates/kvs3-engine/src/lib.rs:1326-1388 | submit_get：PyO3 提取四个 Vec；取 queue 锁；parents_full 再 clone 一遍（:1367-1370）；截止期从提交时起算（:1381） | FFI 转换 | 同上，parent 多拷一次 | 入队逻辑未变 | 否（元数据，ZC-7）。排队期间没人检查截止期（R2-18） |
| 3 | lib.rs:957-997、998-1025 | dispatcher：按 SRPT 加老化扫描队列；只有 active_reads<4 时才派发；派发时 spawn，并用 catch_unwind 包住 | 无 | — | **变化**：新增作业级上限与 catch_unwind。第一轮是立即 spawn | 第 5 个起的作业要排队，直到某个活跃作业整体结束（R2-18）。核验补充：排队期间，vLLM 已在 lookup 时为全部键 prepare_write 分配了主层块（tiering/manager.py:850）；这些块处于 write-pending、不可淘汰（cpu/manager.py:469、497-512），排队时间不受截止期约束 |
| 4 | get.rs:206-228 | run_get_job：每批 ≤K_WAY=8 个 fetch_one，在同一任务内 join_all，批与批之间有屏障 | 无 | — | 未变（新增 draining 检查与 outcomes 分类） | 整个作业的 CPU 工作串行在一个 worker 上（EF-3，现为 WORSE） |
| 5 | get.rs:36-62 | fetch_one 入口：检查 closed/draining；生成 key_id 的 hex String；clone slot_region 的 Arc；槽位边界检查；get_sem.acquire | 仅分配 | 约 70 B | **变化**：SlotRegion 改为 Arc；新增 draining 检查 | 核验更正：「acquire 不会等待」只在 max_inflight_reads ≥ K_WAY 时成立。配置允许 1–256（config.py:404），小于 8 时，一个作业的 8 个 fetch_one 会争用不足 8 个的许可；模板值 32 下成立 |
| 6 | get.rs:63-97 | 字节预算：qmax=max(q_max, 8×row_bytes)；不够就 `timeout_at(deadline, notified())`；通过后建 ReadGuard | 无 | — | **变化**：新增 8 行下限；心跳后与每秒 tick 后 notify_waiters（lib.rs:719、:914） | 顺序仍是先许可、后预算，与 dev-plan:2060 不符 |
| 7 | get.rs:100-112；crates/kvs3-common/src/s3/http1.rs:415-484、66-133 | 取 get_s3；clone current_ns_id；生成对象键；轮询端点；SigV4（每个请求重新派生签名密钥）；拼请求头；从连接池取连接，或新建连接（10 s 超时）并设 nodelay | 仅分配 | 若干小字符串，每对象约数 µs | 未变 | 每个 host 最多 8 个空闲连接（EF-14） |
| 8 | http1.rs:135-150 | `write_all(请求头)` + flush | 用户→内核（只有头部） | 约 1 KB | 未变 | 是 |
| 9 | http1.rs:210-233 | 读响应头：read 到 8 KiB 的 tmp（在 future 状态内），再 extend 到 buf | 内核→用户 + 用户态 memcpy | ≤8,192 B（其中最多约 7.5 KiB 是 body 前缀） | 未变 | 小量 |
| 10 | http1.rs:234-255 | httparse；每个头转成小写 String 存入 BTreeMap；解析 Content-Length | 仅分配 | 10–20 个头 | 未变 | 是 |
| 11 | http1.rs:264-269 | `Vec::with_capacity(expected.min(1 << 30))` | 仅分配 | 20,971,520 B | **变化**：第一轮是 `Vec::new()` 后倍增 9–10 次，realloc 拷贝 0.2–37.1 MB，最终容量 32–37 MiB；现在一次精确分配，没有 realloc 拷贝 | 不按 row_bytes 设上界（R2-25）。每对象首写缺页 0–5,120 次，取决于 glibc arena 是否复用、是否被 trim（需实测） |
| 12 | http1.rs:270-273 | 把 buf 里已到达的 body 前缀拷进 body | 用户态 memcpy | ≤约 7.5 KiB | 未变 | 小量 |
| 13 | http1.rs:275 | 每个响应分配并清零一个 64 KiB 中转块 `vec![0u8; 65536]` | 仅分配 | 65,536 B/响应 | 未变 | 否（可去掉） |
| 14 | http1.rs:276-287 | `stream.read(&mut chunk[..limit])`，每次 ≤64 KiB | 内核→用户 | 每对象 20,971,520 B，≥320 次 read；550–700 对象/s 时 17.6–22.4 万次 read/s | 未变 | 不可避免（TCP） |
| 15 | http1.rs:288 | `body.extend_from_slice(&chunk[..n])` | 用户态 memcpy | 每对象 20,971,520 B，约 2.1 ms | 拷贝量未变；容量已够，不再 realloc | **否（载荷）**，ZC-1 |
| 16 | http1.rs:154-169、171-179 | 成功时连接放回池（空闲 <8 才保留）；出错时只丢弃这条连接，在新连接上把整个请求重发一次 | 内核→用户（重发时） | 重发时整个对象重新下载，20 MiB | **变化**：出错时不再清空整个 host 的池 | 核验更正：只有池化连接、且是第一次尝试（:172 `if from_pool && attempt == 0`）才重发；新建连接上的错误直接返回（:180）。S3Store::call 另外按端点数循环（:469-481），单端点模板下不会多重试。静默断开（没有 RST）的池化连接不会触发重发，而是阻塞到 fetch_deadline |
| 17 | http1.rs:513-523 | RawResponse → GetObject（move） | 无 | 0 | 未变 | 是 |
| 18 | get.rs:113-166 | 结果分类：超时（截止期内为 TRANSIENT 并计入熔断，否则为 CANCELLED）、传输错误、404 时解析 `<Code>`、其他非 200 | 无 | 404 时扫描约 300 B 的错误体 | **变化**：逐键失败分类，新增 s3_error_code（C-1/C-2 的修复） | 是 |
| 19 | get.rs:167-176；crates/kvs3-engine/src/verify.rs:48-73 | 查 parent；在 control 锁下 clone mac_key；校验响应头，到这一步才检查 Content-Length==row_bytes | 无 | — | 未变 | 长度校验发生在整个 body 收完之后（R2-25、SE-3） |
| 20 | verify.rs:74 | `xxh3_hex(&resp.body)`，对整个对象求哈希 | 哈希遍历 | 20,971,520 B，从 DRAM 重读；SSE2 约 1.75 ms | 未变（opt-level=3 与 thin LTO 不改变 SIMD 实现的选择） | **否（额外读一遍）**，ZC-4 |
| 21 | verify.rs:78-88 | 可选的 MAC：用 keyed BLAKE3 覆盖 ns、key、xxh3 字符串 | 无 | 约 100 B | 未变 | 是 |
| 22 | get.rs:192-197；crates/kvs3-engine/src/slots.rs:68-80 | 检查截止期，然后 write_slot：`copy_nonoverlapping` 把 body 拷进槽位 | 用户态 memcpy | 读、写各 20,971,520 B，约 2.1 ms | 未变 | **否（载荷）**，ZC-3。与 xxh3 合计约 3.85 ms 的同步段，中间不让出 |
| 23 | get.rs:198-203；crates/kvs3-engine/src/breaker.rs:80-110 | record_success（n≥100 时收集并排序 10 s 窗口）；更新 metrics、budget；queue_access | 仅分配 | 每次 record 分配约 44–55 KB 的 Vec | 未变（排序阈值从 20 改为 100） | EF-10。核验更正：并非每个 GET 都会 record；404 NoSuchKey、内容校验失败、FAIL_LOCAL、截止期取消都不记样本 |
| 24 | get.rs:19-27、203-204 | fetch_one 返回：drop body，释放 20 MiB（munmap，或回到 arena，可能被 trim）；drop ReadGuard；归还许可 | 释放 | 20,971,520 B | 未变 | 若是 mmap 块，会触发 munmap 与 TLB shootdown；没有缓冲复用 |
| 25 | get.rs:229-239 | 构造 CompletionData：ok、failures、bytes、finished_at | 无 | 每键 2 B | **变化**：新增 failures | 核验更正：seconds 从派发时起算（get.rs:209、:236），不含排队时间；在队列中就已超期的作业，seconds≈0（R2-22） |
| 26 | lib.rs:1003-1025、211-214 | catch_unwind 兜底；push_completion；active_jobs、active_reads 减 1；notify | 无 | — | **变化**：新增 catch_unwind 与 active_reads 计数 | 是 |
| 27 | lib.rs:1466-1469、1081-1093 | poll：取出全部完成项，转成 Python 对象 | FFI 转换 | 每作业 n 个 bool + n 个 u8 | **变化**：新增 failures 字段，但 Python 不读 | 否（元数据） |
| 28 | vllm_tier.py:276-322 | get_finished_jobs：c.ok 被访问两次（:284、:285）；构造 JobResult（部分成功时带 successful_keys）；_on_load_failed 截断；更新指标 | Python 转换 | 2×n 个 bool | **变化**：不再调用 mark_absent | 否（元数据） |
| 29 | vllm-0.35.0 tiering/manager.py:557-590 | `_complete_promotion` → complete_write：这些键从此可被读取 | 无 | 0 | 未变 | 数据已在槽位里，本层不再拷贝 |

GET 小结：

- 对象体在用户态仍被触碰 3 次：chunk→body、xxh3、body→槽位。另外每个响应要分配一次中转块。与第一轮相比，只少了扩容拷贝。
- 可消除的成本约 5.95 ms/对象（不含内核拷贝与缺页），线速时约 3.3 核。
- 零拷贝目标（第一轮 1.6 节）约 1.05 ms/对象：先校验响应头，再 `read` 直接写进槽位，数据仍在缓存中时增量计算 xxh3。
- 该目标在 vLLM 契约下是安全的：晋升槽位在 complete_write(True) 之前对 vLLM 不可读（见 FACTS_R2 事实 19）。它依赖的 drain/close 生命周期修复（SA-1、SA-2）本轮已经完成。

### 2.2 PUT 链路（vLLM CPU 主层槽位 → S3）

| # | 位置 | 操作 | 拷贝类型 | 字节量与成本 | 与第一轮比 | 零拷贝与备注 |
|---|---|---|---|---|---|---|
| 1 | vllm-0.35.0 tiering/manager.py:1104-1113、1121-1146；cpu/manager.py:274-278 | complete_store → create_store_job：prepare_read 给槽位 ref_cnt+1（mark_non_evictable），再调 tier.submit_store | 无 | 0 | 未变 | 槽位一直被 pin 到处理该作业结果为止（manager.py:652-661），这是从槽位直接发送的安全前提 |
| 2 | vllm_tier.py:255-263 | submit_store：取 ReqState；WritePolicy.plan；登记 `_jobs`；`_count_inflight`（O(J)） | 仅分配 | 元数据 | 未变 | 是 |
| 3 | policies.py:144-162 → lib.rs:1259-1261、279-295、1309-1311 | L0 write_ready（control、读熔断、写熔断、budget 共四把锁）；L5 读 inflight_write_bytes | 无 | 0 | **变化**：新增写熔断检查；inflight_write_bytes 现在真实累加（C-12） | 是 |
| 4 | policies.py:164-174；compat.py:40-45；namespace.py:31-48 | 每个作业对整个前缀排序两次，并重建 pos_map、prev_map | Python 转换 | P=2048 时约 1.4–1.7 ms/作业 | 未变 | 否（元数据，EF-11） |
| 5 | policies.py:180-207 → lib.rs:1270-1279、1317-1323 | 每键调用 2 次 maybe_present_for_write（生成 kid 3 次分配 + presence 读锁），以及 try_take_write_bytes | 仅分配 | 约 140 B/调用 | **变化**：由「写锁 + 全表 prune」改为「读锁 + O(1)」（EF-1） | L5 截断后，下一个作业会被 L3 闭锁（R2-33） |
| 6 | policies.py:208-220 | 每键构造 meta dict（含 hex kid），整表 `json.dumps` | 序列化 | 约 190 B/键 | 未变 | 否（元数据，ZC-7） |
| 7 | vllm_tier.py:262 → lib.rs:1390-1403、1102-1134 | PyO3 提取 Vec<i32>、Vec<Vec<u8>>（逐字节）与 meta &str；parse_put_meta 经 serde_json::Value 解析 | FFI 转换 | 36 B/键 + 约 190 B/键 | 未变 | 否（元数据，ZC-7） |
| 8 | lib.rs:1404-1428 | pending_kids 第二次计算 kid；在 budget 锁内检查 max_pending，并累加 n×row_bytes | 仅分配 | 约 70 B/键 | **变化**：在途写字节记账（C-12） | 是 |
| 9 | lib.rs:1429-1463 | 把当前 ns_id 存进 PutJob；队列满时回滚；在 presence 写锁下 add_pending_write；入队 | 仅分配 | 约 80 B/键 | **变化**：新增 ns_id（C-16）与回滚 | 是 |
| 10 | lib.rs:957-997 | dispatcher：只有在没有排队读、active_reads==0、active_puts<2×max_inflight_puts 时，才出队 PUT | 无 | 0 | **变化**：新增 active_reads==0 与 active_puts 上限 | 只要有在途读，写就会饥饿（R2-19） |
| 11 | lib.rs:1027-1053 | spawn，并用 catch_unwind 兜底；结束后 push_completion、计数递减、notify | 无 | 0 | **变化** | 是 |
| 12 | put.rs:27-50 | 建 WriteBytesGuard；第三次计算 kid；clone key_ids | 仅分配 | 约 70 B/键 | **变化**：RAII guard | 是 |
| 13 | put.rs:51-82 → kvcat_client.rs:92-107、31-55 | claim：`json!` 把 keys 拷进 Value，再 to_vec；HTTP 往返（实际超时 200 ms，外层的 1000 ms 无效）；失败且 allow_unclaimed_writes=false 时整个作业失败 | 序列化 | 约 80 B/键 ×2 | **变化**：TTL ≥ put_timeout+10 s；改为 fail-closed | R2-11、R2-03（200 ms）、R2-15 |
| 14 | put.rs:86-133 | 逐键处理：先判断 closed/draining/deadline 是否取消，再按 claim 结果分流：exists→ok，busy/tombstoned→FAIL_TRANSIENT，granted→加入 release_keys | 无 | 0 | **变化**：结果分类 | R2-11（失败上报）、R2-08（被取消的键不 release） |
| 15 | put.rs:134-158 | clone slot_region 的 Arc；边界检查；`timeout_at(job_deadline, put_sem.acquire())` | 无 | 0 | **变化**：许可提前到借用槽位之前，并受截止期约束。第一轮是先 read_slot，再无超时地 acquire | 是 |
| 16 | put.rs:159-165 → slots.rs:90-93 | slot_slice：用 `from_raw_parts` 借用已被 pin 的槽位 | 无 | 0 B（第一轮 to_vec 拷贝 16–20 MiB） | **变化**：去掉整行 to_vec（ZC-5 已修复） | 是。借用只存在于 run_put_job 内部；作业返回后才 push_completion；drain/close 都等作业结束 |
| 17 | put.rs:173 → crates/kvs3-common/src/xxh3.rs:7-9 | xxh3_64 直接遍历槽位切片，得到 kv-xxh3 | 哈希遍历 | 读 16–20 MiB，SSE2 约 1–2 ms | 输入由堆上副本改为槽位本身 | 必需：协议要求在发请求头之前就得到 kv-xxh3。核验更正：原注「改用 trailer 与发送重叠」不可行，因为 x-amz-meta-* 不能作为 trailer，RustFS 只接受用 x-amz-trailer 声明的校验和算法（rustfs/src/server/gateway_handlers/object_write.rs:122-135）。可选做法：把 kv-xxh3 移出对象元数据，只放在 publish 的 ObjMeta 里（GET 校验要同步改）；或改用 S3 附加校验和（CRC64NVME/CRC32C）配合 aws-chunked trailer |
| 18 | put.rs:174-197 | 构造 9–10 个元数据头 String、可选的 kv-mac（BLAKE3，输入约 100 B）、对象键 | 仅分配 | 约 1 KB | 未变 | 是 |
| 19 | http1.rs:525-542、457-484、421-455 | put() 给头加 x-amz-meta- 前缀、重建 map；call() 每次尝试都 `extra.clone()`；SigV4 用 UNSIGNED-PAYLOAD，每个请求重新派生签名密钥 | 仅分配 | 每次尝试约 1 KB，5–10 µs | 未变 | BD-2；完整性问题见 SE-3 |
| 20 | http1.rs:66-133 | 拼请求头；取池化连接或新建连接（10 s 连接超时） | 仅分配 | 约 1 KB | 未变 | 是 |
| 21 | http1.rs:135-152（正文在 :140-145 写出） | `write_all(head)` + `write_all(槽位切片)` + flush：内核直接从已 pin 的槽位拷进 socket 发送缓冲 | 用户→内核 | 每次尝试 16–20 MiB | **变化**：拷贝来源由堆上副本改为槽位；这是现在唯一的载荷拷贝 | 不可避免（普通 socket）。核验更正：每次逻辑尝试最多发送 2×N_endpoints 次正文：池化的陈旧连接会换新连接重发（:112、:172），端点轮换（:470-481）。要再去掉这次拷贝，需要 MSG_ZEROCOPY 或 io_uring send_zc，并且必须等完成通知之后才能上报作业 |
| 22 | put.rs:202-233；http1.rs:171-180、470-481 | 重传：503 最多 3 次（退避 100/300 ms，期间一直持有许可）；池化连接首次出错换新连接重发；端点故障转移时重发 | 用户→内核 | 每次重传再发 16–20 MiB | **变化**：503 从立即重试 1 次，改为退避重试 2 次 | 重试的字节不扣写令牌；越过截止期之后的那次尝试只剩零长的超时（C-10 残留） |
| 23 | http1.rs:210-297 | 读 PUT 响应（8 KiB tmp → buf；Content-Length 为 0） | 仅分配 | <1 KB | 未变 | 是 |
| 24 | put.rs:234-268 | 释放许可；add_own_write（presence 写锁）；写熔断记样本；4xx→FAIL_CONFIG；clone ObjMeta | 仅分配 | 约 200 B | **变化**：新增写熔断与失败分类 | 核验更正：每个键在重试循环结束后只记一个样本，延迟取最后一次尝试的 last_elapsed（put.rs:213、236-268），中间的 503 不计入 |
| 25 | put.rs:271-300 → kvcat_client.rs:129-138 | publish：`json!` 深拷贝 objs 再 to_vec，同步 await（实际 200 ms 超时）；ns 已变则丢弃；失败时存入 pending_publishes | 序列化 | 约 200 B/键 | **变化**：新增 ns 校验；仍是同步的（EF-12） | 否（元数据） |
| 26 | put.rs:301-309 → kvcat_client.rs:109-118 | release：对已授予但未写成的键同步 release（≤200 ms） | 序列化 | 约 80 B/键 | 新增 | 被取消的键会被漏掉（R2-08） |
| 27 | put.rs:310-325 → lib.rs:1466-1469、1081-1093 → vllm_tier.py:276-321 | remove_pending_write；生成 Completion；Python 访问 c.ok 两次，不读 failures；`success = not bad` | Python 转换 | 每键 1 B ×2 | **变化**：新增 failures（未被使用）；busy/tombstoned 计为失败 | R2-11 |
| 28 | vllm-0.35.0 tiering/manager.py:633-662、693-712；backpressure.py:148-159、368-384 | complete_read 解除 pin；成功的作业更新 EMA（仅当 transfer_bytes>0），失败的作业调用 on_store_failed（模板 failure_threshold=3） | 无 | 0 | vLLM 侧未变 | 输入语义的变化见 R2-11、R2-19 |

PUT 小结：

- 用户态零拷贝已经实现：对象体在用户态只被 xxh3 读一遍，唯一的载荷拷贝是内核发送拷贝。
- PUT 路径剩下的问题在调度与语义层面，而不是拷贝：R2-19、R2-11、R2-33、EF-12。

### 2.3 LOOKUP 链路（vLLM 调度线程，持有 GIL 与 tiering manager 锁）

| # | 位置 | 操作 | 拷贝类型 | 字节量与成本 | 与第一轮比 | 零拷贝与备注 |
|---|---|---|---|---|---|---|
| 1 | vllm-0.35.0 offloading/scheduler.py:443-473 → tiering/manager.py:758-812 | 前缀扫描：只有主层 MISS 时才调用 tier.lookup；遇到 MISS 中断，HIT_PENDING/RETRY 继续扫描 | 无 | 0 | 未变 | 是 |
| 2 | vllm_tier.py:199-206 → lib.rs:1255-1257、263-277 | `_can_read`；read_ready（原子量 + control 锁 + 读熔断锁） | 无 | 0 | 未变 | 与 IO 侧 record 时的全窗口排序争用同一把锁（EF-10） |
| 3 | vllm_tier.py:191-197、205 → lib.rs:1624-1630、297-342；presence.rs:126-132 | 未就绪、熔断或请求关闭了加载时，`_ready_denial_label` 调 stats()：control 锁、两次 presence 读锁（absent_count 要数一遍 absent 集合）、两个熔断锁、budget 锁、clone verify_fail HashMap，再构造 BTreeMap 和 PyDict | 仅分配 | 每次约 1–2 KB | **变化**：由「写锁 + retain」改为「读锁计数」；新增写熔断状态 | 核验更正：「每请求每次考察约调用 1 次」只对全注意力组成立。滑窗组走 scheduler.py:475-517，从尾部开始扫描，遇到 MISS 不中断；在 not_ready、熔断、fenced 状态下，会对每个键都调用一次 stats() |
| 4 | vllm_tier.py:207-208 | get_offload_key_position；decided.get | 无 | 0 | 未变 | 是 |
| 5 | vllm_tier.py:209 → lib.rs:1281-1286 → presence.rs:84-93 | is_absent：借用 &[u8]；生成 kid（3 次分配）；取读锁；一次 HashMap 查找加 TTL 比较 | 仅分配 | 约 140 B | **变化**：由「写锁 + 全表 prune」改为「读锁 O(1)」（EF-1 已修复） | 核验更正：只在 `st.decided[key]` 为真时才调用（:208-209），首次 lookup 不经过这一步 |
| 6 | vllm_tier.py:216 → lib.rs:1263-1268 → presence.rs:95-109；fuse16.rs:151 | maybe_present：生成 kid；取读锁；最多 4 次 SipHash（键约 67 B），外加一次 Fuse16 contains | 仅分配 | 约 140 B；约 0.4–0.6 µs | **变化**：改为读锁，不再 prune | 是 |
| 7 | policies.py:59-67；compat.py:40-45 | admit（每个请求一次）：前缀排序两次，再 `keys.index` | Python 转换 | P 个引用 | 未变 | 否（元数据，EF-11） |
| 8 | policies.py:68 → lib.rs:1288-1303 | contiguous_present：PyO3 把全部 P 个前缀键逐字节转成 `Vec<Vec<u8>>`；在一次读锁内逐键生成 kid 并调用 maybe_present | FFI 转换 | P×36 B（P=2048 时约 74 KB，约 7.4 万次 PyLong→u8，0.6–1.4 ms） | **变化**：锁与 prune 已修；逐字节提取未改 | **否（元数据）**，ZC-7 |
| 9 | policies.py:80-98 → lib.rs:1305-1315 | 读 inflight_read_bytes 与 b_share（budget 锁），计算 ETA | 无 | 0 | 未变 | q 不含排队作业（R2-18）；b_share 按实例均分（EF-5） |
| 10 | vllm_tier.py:220-226 → python/kvs3/metrics.py | metrics.inc：每次新建 labels dict 和 sorted tuple | 仅分配 | 约 100 B | 未变 | EF-11 |
| 11 | vllm_tier.py:228-230 → policies.py:134-138 → lib.rs:1504-1530 | note_frontier（每个请求一次）；frontier_count（生成 kid，取 control 锁，查无界的 frontier_counts） | 仅分配 | 约 140 B | 未变 | ST-1 |

LOOKUP 小结：

- 不搬运载荷。
- 锁与 prune 的退化已修（EF-1）。但每个键的固定成本仍是 2–3 次 FFI 加 3 次分配，准入时全部前缀键逐字节提取一遍（ZC-7 未修）。

### 2.4 CONTROL 链路（引擎控制循环与 kvcat）

| # | 位置 | 操作 | 拷贝类型 | 字节量与成本 | 与第一轮比 | 零拷贝与备注 |
|---|---|---|---|---|---|---|
| 1 | lib.rs:616-645 → kvcat_client.rs:78-90 | delta_loop 每 1 s：GET /delta（200 ms 超时）；serde 解析；在 presence 写锁下 apply_add/apply_remove（`key.to_string`）；写回 control.seq | 序列化 | 约 200 B/变更 | 未变 | 核验更正：返回后不复核 ns。切换期间的竞态可能把 control.seq 写回旧 ns 的 seq，新 ns 的增量会被静默跳过；带旧的大 seq 的 adds 会在之后的 apply_snapshot 中被保留（C-16 残留） |
| 2 | crates/kvs3-kvcat/src/state.rs:591-628 | kvcat 处理 delta：取 namespaces 读锁；日志 ≤8000 条；HashMap 合并、排序、clone | 序列化 | 约 200 B/变更 | **变化**：写锁改为读锁；日志上限由 1200 改为 8000 | 否（元数据） |
| 3 | lib.rs:646-662、389-413 → kvcat_client.rs:68-76 | 收到 410 → fetch_snapshot：请求 kvcat /snapshot（外层 5 s，实际 200 ms）；非 fenced 时回退到 S3 catalog_meta_bucket；失败时设置 catalog_down_start | 无 | 0 | **变化**：桶名可配置，失败会记日志；超时的改动实际无效 | R2-03。S3 回退成功时 catalog_down_start 被置为 None，视图落后最多 300 s 时 catalog_lag_seconds 仍为 0 |
| 4 | kvcat state.rs:541-589 | 快照：seq 未变时返回 `s.clone()`（整段 base64）；否则在读锁内 present_keys 克隆并排序，锁外 Fuse16::build，再取写锁回存（仅当 seq 仍未变） | 用户态 memcpy | base64 16.8–33.6 MB，外加 n×约 80 B 的键克隆（500 万键约 0.45–0.6 GB） | **变化**：构建移出写锁；排序仍在读锁内 | **否**，ZC-6。核验更正：GC 运行时 seq 每秒变化 150–450 次；GC 成批墓碑时，一次写锁内就会增加数千到数十万，缓存几乎不会命中 |
| 5 | kvcat api.rs:105-113 | axum 用 Json 再序列化一遍快照 | 序列化 | 16.8–33.6 MB | 未变 | **否**，ZC-6。处理器同步执行，客户端 200 ms 超时不会取消服务端的工作 |
| 6 | http1.rs:210-297 | 引擎读取快照响应：8 KiB tmp → buf；body 按 Content-Length 预分配；64 KiB chunk → body memcpy | 内核→用户 + 用户态 memcpy | 响应体 memcpy 一次 | **变化**：预分配，去掉了倍增 realloc | **否** |
| 7 | kvcat_client.rs:57-66 → fuse16.rs:173-195 | serde_json 把 base64 文本拷进 String → base64 解码成 Vec<u8> → `chunks(2)` 收集成 Vec<u16> | 序列化 + memcpy | 16.8–33.6 MB，再加 12.6–25.2 MB ×2 | 未变 | **否**，ZC-6 |
| 8 | lib.rs:199-209 → presence.rs:30-39 | apply_snapshot：move 过滤器；在写锁下 retain adds/removes，own_writes 逐个 contains | 无 | 0 | 未变 | ST-1 |
| 9 | lib.rs:677-801 → kvcat_client.rs:162-179 | heartbeat 每 1 s：to_value 再 to_vec；更新 budget 与各开关；fenced 模式的 epoch 切换：重置 presence/frontier/report_buf → register → 拉快照（不回退 S3） | 序列化 | 约 250 B | **变化**：新增切换逻辑 | 一次失败就卡在 fenced（R2-02） |
| 10 | lib.rs:803-887 → kvcat_client.rs:129-149 | report_loop 每 1 s：`mem::take` 取出缓冲；只发布当前 ns；report 双重序列化；frontier_counts.insert；失败时回填 | 序列化 | 约 70–200 B/条 | **变化**：ns 过滤与失败回填 | 核验更正：每类回填最多约 1999 条（先判断 <1000，再 extend ≤1000 条）；frontier 上报失败直接丢弃；pending_publishes 失败时整批回填，没有上限（lib.rs:847-850；put.rs:293-297） |
| 11 | lib.rs:904-955 → presence.rs:74-78 | timer_loop 每 1 s：sample_tick；在写锁下 prune_expired（O(absent 数)）；熔断半开时发 LIST max-keys=1 探针 | 无 | 每秒 O(absent 数) | **变化**：新增定时 prune；探针由 HEAD 改为 LIST | 是 |
| 12 | put.rs:51-82、271-309 → kvcat state.rs:630-697、931-945 | PUT 的控制消息：作业开头 claim、结尾同步 publish、有未写成的键时同步 release，各取一次 namespaces 写锁 | 序列化 | 约 80–200 B/键 | **变化**：新增 release；实际超时仍为 200 ms | 否（元数据） |
| 13 | kvcat gc.rs:179-204 | gc_tick（每 5 s，无论 usage 多少）：在读锁内遍历全部对象，对每个 Present 对象做 `child_count.get(k)`，为每个叶子克隆 ns 和 key | 哈希遍历 | N×67 B 的键读取，外加叶子数×2 次分配 | **变化**：新增每对象一次哈希与候选克隆（第一轮只累加 len） | R2-20：600 万对象时每 5 s 约 0.6–1.5 s（估算） |
| 14 | kvcat gc.rs:241-263 | 在锁外排序候选；在写锁内逐个 tombstone，每个追加一条 Delta | 仅分配 | 每个被淘汰对象约 100–200 B 日志 | **变化**：从 O(N·E) 改为一次批量 | 核验更正：每个 tick 墓碑 min(L, need) 个对象，写锁约 min(L,E)×0.5–1 µs，长链负载下只有毫秒级；gc.rs:237 在 usage 跌破 hw 时即停止。另见 R2-21（超过 8000 条触发 410）、R2-04（不按 LRU） |
| 15 | kvcat gc.rs:267-302、357-363 | 写锁下 retain（claims、child_count、frontier 全表）；写锁下扫描到期项；读锁下两遍计数 | 无 | 顺序扫描约 0.9 GB 的桶数组 | **变化**：新增 retain | EF-9 |
| 16 | kvcat gc.rs:73-77 → http1.rs:269-288 → gc.rs:99 | corrupt 复核（本轮新增）：先 HEAD（10 s 超时，在 gc_tick 内串行）；HEAD 返回 200 时，对整个对象 GET → 64 KiB 中转块 → 预分配的 Vec → xxh3，与目录比较 | 内核→用户 + memcpy + 哈希遍历 | 每条 16–20 MiB；每轮最多 64 次，约每 5 s 1.0–1.3 GiB | 新增 | **否**。HEAD 已返回 Content-Length 和 x-amz-meta-kv-* 头，但没被使用；头部类的损坏原因无法靠 body 比对确认（R2-07） |

CONTROL 小结：

- 小消息的双重序列化只有 KB 级，影响很小。
- 快照链路（ZC-6）没改。同时 GC 重写让 seq 变化更频繁、410 更集中（R2-21），快照重建发生得更多。
- 新增的复核路径会对每条可疑上报读取整个对象（R2-07）。

### 2.5 零拷贝问题现状

| 编号 | 状态 | 每对象剩余成本（估算） | 下一步 |
|---|---|---|---|
| ZC-1 | NOT_FIXED | chunk→body memcpy 20 MiB，约 2.1 ms | 拆分 read_head 与 body 读取，新增 get_into，直接 recv 进槽位 |
| ZC-2 | PARTIALLY_FIXED | 没有 realloc 拷贝；缺页每对象 0–5,120 次（需实测）；没有按 row_bytes 设上界 | 直写槽位后 body 不再需要分配。过渡期先校验 expected≤row_bytes |
| ZC-3 | NOT_FIXED | body→槽位 memcpy，约 2.1 ms；与 xxh3 合计 3.85 ms 不让出 | 同 ZC-1 |
| ZC-4 | NOT_FIXED | 整对象 xxh3 重读，SSE2 约 1.75 ms | 数据仍在缓存中时流式更新 Xxh3；构建设置 target-cpu，或改用运行时派发 |
| ZC-5 | FIXED | 只剩内核发送拷贝与必需的一遍 xxh3 | 可选：MSG_ZEROCOPY 或 io_uring send_zc |
| ZC-6 | NOT_FIXED | 每次加载快照，每步 12.6–33.6 MB | 二进制快照；kvcat 后台按 seq 构建 |
| ZC-7 | NOT_FIXED | 2048 键，每个列表 0.6–1.4 ms | 改用 `Vec<PyBackedBytes>` 或 numpy 视图；批量 kid |

---
## 三、整改引入的问题与新发现（已验证）

排列顺序：先列 regression_from_fix（整改引入）与 new_code（新代码）的问题，再列 preexisting_missed（第一轮遗漏）与 residual（残留）的问题。每组内先按类别分组，类别内按严重度从高到低排列。

每个问题依次给出：严重度、台账 id（括号内为各条目的状态与原定严重度）、来源与类别、位置、核实结论（PARTIAL 条目采用修正后的结论）、证据、影响、修复、核实依据。

### 3.1 整改引入与新代码的问题

#### 3.1.1 正确性

##### R2-01 多模型共用 kvcat-meta 时 `_epoch.json` 被各 kvcat 互相覆盖，kvcat 重启后 epoch 回退，新实例复用旧权重命名空间

- **严重度**：critical
- **台账**：F5B-02（CONFIRMED，critical，经辩论）
- **来源与类别**：regression_from_fix（C-3 整改）；correctness
- **位置**：
  - crates/kvs3-kvcat/src/state.rs:947-999、1001-1022
  - crates/kvs3-engine/src/lib.rs:548-557、769-775
  - deploy/rustfs/bucket-init.sh:25、33
  - docs/install-deploy.md:150-153
  - deploy/kvcat/kvcat.toml:10-11
  - deploy/vllm/*.json 的 catalog_meta_bucket
  - deploy/iam/kvcat-policy.json:38-41
- **核实结论**（仲裁）：
  - **缺陷本身**：
    - epoch 文件的键固定为 kvcat_meta_bucket 根下的 `_epoch.json`，不含 s3_bucket 或模型标识。
    - bump 时用本进程内存中的值加 1，无条件覆盖写入。
    - 加载时，文件存在（200）就直接采用文件中的值，不与已加载描述符中最大的 fenced:N 比较。同一函数在 404 路径上其实已经会计算这个最大值。
  - **为什么会被触发**：随附的部署方式就是「每个模型一个 kvcat，共用一个 kvcat-meta」：bucket-init 只建一个 kvcat-meta，模板、文档和 IAM 都按单一 kvcat-meta 配置，代码也不检测共用。只有 docs/model-adaptation.md:78 提示要「每模型（或每模型组）」独立部署。
  - **IAM 挡不住**：随附的 kvcat-policy 不覆盖 `_epoch.json`（R2-10），所以任何能运行起来的 kvcat 都已经放宽了这项权限；而所有 kvcat 共用同一份策略。
  - **失效链**：
    1. 两个以上会 bump 的 kvcat 共用 meta 桶，文件被覆盖成较小的值。
    2. 被覆盖一方的 kvcat 例行重启后，epoch 回退。
    3. 运行中的实例因为 r.epoch<local，只会进入 fenced；但新启动或重启的实例按回退后的 epoch 重算 ns，落到本模型以前用过的旧权重命名空间。
    4. 旧 ns 的描述符和对象都还在：30 天 ILM 已被移除，GC 只在 usage>hw 时按 LRU 淘汰。verify_get 又不校验权重，于是旧 KV 被静默命中，推理输出被污染。
    5. 此后每次 bump 都会依次复用一个旧 ns。
  - 这正是第一轮 C-3 第 3 点描述的失效形态；第一轮修复建议中的「启动时恢复，并保证单调不回退」没有实现。只影响 fenced 部署。
- **证据**：
  - state.rs:1003 `let new = self.epoch.load(Ordering::SeqCst) + 1;`，随后 :1007-1015 PUT `_epoch.json`。
  - state.rs:955-960 状态为 200 时直接 `self.epoch.store(e, Ordering::SeqCst)`；:965-983 只在 404 路径上从描述符取最大的 fenced:N。
  - lib.rs:550-555 新实例执行 `recompute_for_epoch(epoch)`；lib.rs:769-770 运行中的实例遇到 `r.epoch < local` 只置 fenced。
  - bucket-init.sh:33 只创建 `kvcat-meta`；dsv3.json:81、llama31-70b.json:33 等模板都是 `"catalog_meta_bucket": "kvcat-meta"`。
  - main.rs:102-107：load_epoch 失败即 exit(2)，因此能运行的 kvcat 必然已能读写该键。
- **影响**：
  - 例：模型 B 的 kvcat 在文件值为 3 时启动，内存中的 epoch 为 3。此后模型 A bump 到 7，文件值为 7。B 再 bump 一次，以内存值 3+1 覆盖写入 4。A 的 kvcat 重启后读到 4：A 正在运行的实例全部进入 fenced（只返回 MISS）；A 新启动或重启的实例使用 ns_A(fenced:4)，也就是三代之前权重的命名空间。
  - 命中后加载的是旧权重算出的 KV，不会出现任何校验失败。A 之后的每次 bump 会依次复用 5、6 等旧 ns。
- **修复**：
  - epoch 键按数据桶或模型隔离（如 `kvcat-meta/_epoch/<s3_bucket>.json`），同步修改 IAM。
  - 文件内写入 s3_bucket 与 model_fp，加载时校验归属。
  - 加载值小于已加载描述符中最大的 fenced:N 时，取最大值，或拒绝启动并告警。
  - bump 使用条件写。
  - 更稳妥的做法：在 ns 字段中加入 kvcat 生成的随机代际 ID 或权重指纹，让 epoch 数字永远不会映射回旧 ns。
  - 与 R2-29 一起做 meta 分区与共用检测。
- **核实依据**：
  - 核验者认为「共用 meta 桶是误配置，且需先放宽 IAM」，主张降级。
  - 辩护方指出 IAM 不构成独立屏障（能运行的 kvcat 必然已能读写该键），共用 meta 桶是随附的默认布局。
  - 仲裁维持 critical。

##### R2-02 fenced 模式的 epoch 切换先提交 ns 与 local_epoch，再 register 与拉快照；任一步失败后不再重试，实例卡在 fenced，直到下一次 bump 或重启

- **严重度**：high。各台账条目原级别：F5B-04 为 high；F2-04、F4-M-3 经仲裁定为 medium。差别在于 F5B-04 计入了「drain_fenced 被保留，下一次 bump 即使没换权重也会被采纳」这一后果（见 R2-28）。
- **台账**：F5B-04（CONFIRMED，high）、F2-04（PARTIAL，medium，经辩论）、F4-M-3（CONFIRMED，medium，核验者新发现，经辩论）
- **来源与类别**：regression_from_fix（C-3/C-16 整改）。F4-M-3 记为 preexisting_missed：旧代码同样先写 local_epoch，本轮整改扩大了触发面。类别为 correctness。
- **位置**：lib.rs:732-761、769-775、451-472、396-398；crates/kvs3-engine/src/kvcat_client.rs:26、50；kvcat state.rs:841-844
- **核实结论**：
  - **切换流程**：当 r.epoch>local 且 drain_fenced 与 fenced 都为真时，heartbeat_loop：
    1. 先重算 ns，写入 local_epoch，重置 presence/frontier/report_buf；
    2. 再调用 register。fenced 模式下 kvcat 一失败就直接返回 Err，不走 S3；
    3. 再调用 `fetch_snapshot(…, false)`，同样不回退 S3。
    4. 只有 register 和拉快照都成功，才清除 fenced 与 drain_fenced。失败分支为空，也不打日志。
  - **为什么不会重试**：失败之后，心跳上报的已经是新 epoch，kvcat 返回 epoch_ok=true、r.epoch==local，两个分支都进不去。实例一直保持 fenced：读全部 MISS，写在 L0 丢弃，新请求 receives_stores=false。
  - **持续多久**（仲裁更正）：不是「永久」，而是直到下一次 epoch bump 或重启。drain_fenced 仍为 true，下一次 bump 会被立即采纳；如果那时实例还没换权重，后果见 R2-28。在权重长期不变的 fenced 部署中，这相当于整个 epoch 都失效。
  - **与旧代码的比较**：旧代码（old: lib.rs:654-668）同样先写 local_epoch，但当时 register 有 S3 回退，拉快照失败会被忽略。本轮把拉快照失败也变成了卡住条件，并在 fenced 模式下禁用了 register 的 S3 回退。这两次调用的有效超时都只有 200 ms（R2-03），而 bump 之后全舰队约在 1 s 内同时切换。
  - **附带**：失败实例的心跳已经带上新 ns，kvcat 把它计为新 ns 的活跃实例，摊薄了其他实例的份额。fenced 状态也没有导出为指标（R2-16）。
- **证据**：
  - lib.rs:736-739 `ns.recompute_for_epoch(r.epoch)` → `inner.control.lock().unwrap().local_epoch = r.epoch;` → `inner.presence.write().unwrap().reset();`
  - lib.rs:745-760 只有 `reg.is_ok()` 且 fetch_snapshot 成功时，才 `c.fenced = false; c.drain_fenced = false;`
  - lib.rs:769 `} else if r.epoch < local || !r.epoch_ok {`
  - kvcat state.rs:841-844 `Some(e) => e == global_epoch`
  - lib.rs:467-470 fenced 模式下 register 不可用即返回 Err；kvcat_client.rs:26 `timeout_ms: 200`
- **影响**：
  - 每次 bump 时，全部已 drain 的实例约在 1 s 内同时 register 并拉快照。kvcat 只要出现一次超过 200 ms 的停顿，就会让实例在本 epoch 内只能 MISS 且停写，唯一可见的信号是 stats 中 fenced=1。GC 每 5 s 一次的读锁扫描，在 600 万对象时约 0.6–1.5 s，正是这样的停顿（R2-20）。
  - 按停顿占比粗估，每次 bump 约有 15–40% 的实例受影响（需实测）。
  - 恢复只有两条路：再 bump 一次（全舰队换 ns，丢掉刚建立的缓存），或重启该实例。
- **修复**：
  - 在临时变量中计算新 ns，register 与快照都成功后，再原子地提交 ns、local_epoch 与 presence。
  - 失败时回滚 local_epoch，或设置 pending_epoch；保持 fenced，并在每次心跳时带退避重试，同时计数并告警。
  - 导出 fenced 与 switch_pending 两个 gauge。
  - kvcat 调用按类型分别设置超时（R2-03）。
  - fenced 模式下，拉快照允许回退到同一 ns 的 S3 snap-latest。
- **核实依据**：
  - F5B-04：核验者确认。
  - F2-04：经辩论，仲裁判为 PARTIAL，更正了「永久」的说法。
  - F4-M-3：核验者新发现，仲裁确认，并建议并入 F2-04。

##### R2-03 KvcatClient 对所有调用固定 200 ms 超时，本轮新加的 1–5 s 外层超时全部不生效；fenced 模式又去掉了快照的 S3 回退，结果规模化后 fenced 实例在本 epoch 内一直无法 ready

- **严重度**：high。各台账条目原级别：F5B-05 为 high；F2-05、F4-M-2 为 medium。
- **台账**：F5B-05（CONFIRMED，high）、F2-05（CONFIRMED，medium）、F4-M-2（CONFIRMED，medium，核验者新发现，经辩论）
- **来源与类别**：regression_from_fix；correctness / integration
- **位置**：kvcat_client.rs:22-28、49-53；lib.rs:389-399、548-562、596-615、451-455；put.rs:53-62、282-284、303-305；kvcat state.rs:179-196、541-589
- **核实结论**：
  - **外层超时全部无效**：timeout_ms 在 new() 中固定为 200，raw() 对每个请求（包括读完响应体）都套用这个超时，全仓没有其他地方修改它。因此 fetch_snapshot 的 5000 ms、register 的 1000 ms、claim/publish 的 1000 ms、release 的 500 ms 外层超时都不起作用。第一轮 EF-8 提出的「快照请求单独使用秒级超时」也没有落地。
  - **fenced 模式不再回退 S3**：C-3 整改后，fenced 实例在 initial_init 和切换时都调用 `fetch_snapshot(…, false)`，只接受 kvcat 的快照。旧代码会无条件回退 S3。
  - **kvcat 快照几乎每次都要重建**：/snapshot 只有在缓存的 seq 等于当前 seq 时才直接返回；否则在请求内同步重建：在读锁内 present_keys、排序，再 Fuse16::build。构建期间只要 seq 变了，结果就不回存。而每次 publish、tombstone、purge 都会让 seq 加 1。
  - **后果**：只要该 ns 有持续写入，且重建加传输超过 200 ms（按第一轮 EF-8 估算，约 20–50 万键以上，需实测），fenced 实例的每次 initial_init 都会以 `kvcat snapshot unavailable` 失败。background_init 按 1→30 s 退避无限重试，每次重试又让 kvcat 全量重建一次；读锁内的排序还会挡住 claim/publish 等写者。
  - **不一致**：同一个引擎在 delta 的 410 分支却允许 S3 回退。S3 上的快照键按 ns_id 区分，而 ns_id 已包含 epoch，所以回退本身不破坏权重隔离。
- **证据**：
  - kvcat_client.rs:26 `timeout_ms: 200,`；:50 `tokio::time::timeout(Duration::from_millis(self.timeout_ms), fut)`
  - lib.rs:396-398 `Ok(Ok(s)) => return Ok(s), _ if !allow_s3_fallback => return Err("kvcat snapshot unavailable".to_string()),`
  - lib.rs:558 `fetch_snapshot(inner, &kvcat, &s3, !fenced_cfg)`；lib.rs:648 的 410 分支是 `fetch_snapshot(&inner, &kvcat, &s3, true)`
  - kvcat state.rs:546-548 `if s.seq == st.seq { return s.clone(); }`；:553-565；:576 `if st.seq == seq` 才回存
- **影响**：
  - fenced 部署中，ns 达到这个规模后，每次重启或扩容的实例在本 epoch 内都无法 ready：lookup 全部 MISS，store 全部在 L0 丢弃。同时它们还在持续给 kvcat 增加全量重建负载。权重很少变化的 fenced 部署，可能长期处于这种状态。
  - 附带：claim/publish 的实际超时是 200 ms，这是 R2-11 中 claim 超时的来源；C-13 的 register 在 200 ms 后会落到不比对 fp 的 S3 回退。
  - static 模式会退回 S3 上的 snap-latest，EF-8 的 410 循环照旧。
- **修复**：
  - 超时按调用传入：snapshot 5–10 s，register、claim、publish 0.5–1 s。删除无效的外层包装。
  - snapshot 改为流式下载。
  - fenced 模式在已从 kvcat 拿到 epoch 之后，允许读取同一 ns 的 S3 snap-latest，校验 snap.ns==ns_id，再用 delta 追平。
  - kvcat 返回最近一次构建的快照，后台按 seq 限频重建（EF-8 的修复）。
- **核实依据**：F5B-05、F2-05 由核验者确认；F4-M-2 为核验者新发现，经辩论，仲裁确认。

##### R2-04 新 GC 每个 tick 只从 tick 开始时的叶子快照中挑选：需淘汰量大于叶子数时，每个 tick 从所有链各剥一层，淘汰不再按 LRU

- **严重度**：high
- **台账**：F5B-09（PARTIAL，high，经辩论）
- **来源与类别**：regression_from_fix（EF-7、C-4 整改）；correctness
- **位置**：kvcat gc.rs:179-204、237-264；state.rs:210-233；main.rs:114；deploy/kvcat/kvcat.toml:21
- **核实结论**（仲裁修正版）：
  - **机制**：gc.rs:179-204 只在 tick 开始时收集一次叶子候选。墓碑一个对象后，它的父节点会变成叶子（state.rs:219-229），但这个父节点在本 tick 内不能再被选中。
  - **后果**：需淘汰量 E 大于当前叶子数 L 时，每个 tick 会把现有叶子全部墓碑。L 约等于链条数；长上下文负载每条链有 1024–2048 块，所以 L 远小于 E（E 约 58.6–73.2 万）。这时 (class order, t_access) 排序失去作用：热链与冷链、Shared/Session 类叶子与 Auto 类叶子被同批淘汰。
  - **与旧实现比较**：旧实现每墓碑一个对象就重新扫描一次（old: gc.rs:95-138），等价于在叶子约束下的全局 LRU。
  - **每次触发剥多少层**：约 min(E/L, 13–15) 层。原因是：
    - gc.rs:237 的 hw 闸门不锁存。
    - 首批墓碑要到第 13 个 tick（t=60 s）才被删除；回收之后 usage 跌破 hw，淘汰立即停止。
    - 因此 E/L 较大时，一次触发只剥约 13–15 层，释放量远低于 (hw−lw)=10% 的设计目标（L=1 万、对象 20 MiB 时约 2.2%），触发也随之更频繁。
    - 只有 usage 持续高于 hw 时，才会逐 tick 一直剥到 E/L 层。例如：删错了桶（R2-31）、处理的是他人的副本（R2-29）、或者一开始 usage 就远高于 hw。
  - 评审原文「持续约 E/L 个 tick、热数据被删 60%」高估了单次触发的规模。
- **证据**：
  - gc.rs:187 `if st.child_count.get(k).copied().unwrap_or(0) == 0 {` 时推入 candidates。
  - gc.rs:245-263 `for c in candidates { if freed >= need { break; } … st.tombstone(&c.key, now_ms) …}`，只遍历这份固定的列表。
  - gc.rs:237 `if usage > state.cfg.hw {` 是唯一的闸门。
  - gc.rs:152 的注释仍写着 "one-pass leaf LRU eviction"。
- **影响**：
  - 例：L=1 万，热链、冷链各 5000 条，热链每条 100 块、冷链每条 1000 块。每次触发约墓碑 13 万个对象，其中约 6.5 万是热对象，占热数据的 13%。旧实现在同样一次触发中只会剥冷链。
  - 被墓碑的热尾块在宽限期内 claim 会返回 tombstoned（state.rs:644-647，put.rs:111-114），只能重算，并经 R2-11 计为 store 失败。purge 之后再重写，又要消耗写预算。
  - 目标负载下 E>L 是常态，所以这是一种频繁发生的缓存有效性损失。
- **修复**：
  - 改用按 (class order, t_access, key) 排序的叶子堆：墓碑一个对象后，如果它的父节点变成了叶子，就按父节点自己的 t_access 立即入堆，并在同一个 tick 内继续弹出，直到满足 need。
  - 叶子堆在 publish、access、tombstone、child_count 变化时增量维护，同时也解决 R2-20 的每 tick 全表扫描。
  - 增加淘汰锁存：超过 hw 之后一直淘汰到「墓碑与已删字节」达到 lw 目标；或者在文档中明确说明只维持在 hw。
  - 补单测：构造冷热两类链，与「逐个重扫」的参考实现（即旧语义）对比被墓碑的热对象比例。
- **核实依据**：评审定为 high；核验者更正了单次触发的持续时间，辩护方接受；仲裁判为 PARTIAL，维持 high。

##### R2-05 fenced 模式 initial_init 成功后无条件 `fenced = false`，会抹掉后台初始化重试期间 drain_jobs→fence() 设置的栅栏

- **严重度**：medium
- **台账**：F5B-M-1（CONFIRMED，medium，核验者新发现，经辩论）
- **来源与类别**：regression_from_fix（C-3 整改新增了这一行；old: lib.rs:466-501 的 initial_init 不修改 fenced）；correctness
- **位置**：lib.rs:548-563、596-614、1236-1247、1618-1622、727-768、752-754；python/kvs3/vllm_tier.py:129-130、338-345；docs/ops-runbook.md:32-33
- **核实结论**：
  - **起始状态**：tier 构造时 fenced 即为 true（lib.rs:1169-1172）。startup_probe 默认为 warn，此时 initial_init 在 background_init 中按 1→30 s 退避重试。fenced 模式的 init 不允许 S3 回退，kvcat 每个请求只有 200 ms 超时（R2-03），所以重试更常见。
  - **缺陷**：initial_init 读取当时的 epoch E、重算 ns、拉快照并注册之后，在 lib.rs:561 无条件执行 `fenced = false`，不检查在重试或退避期间 drain_jobs→fence() 是否已把 drain_fenced 置位。
  - **触发场景**：init 成功的时刻恰好落在本轮最后一次 drain 之后、编排器 bump 之前。典型情形是不经 sleep 的原地权重更新，或者先唤醒再 bump。FINAL_PLAN:675 要求这段时间内本层只返回 MISS，但此时实例会用新权重在 ns(fenced:E) 中读写：
    - 读到的是旧权重算出的 KV，输出被静默污染；
    - 把新权重的 KV 写进其他实例仍在使用的 E。
  - **窗口长度**：窗口止于 bump 之后的第 1 个心跳。因为 fenced=false 时，r.epoch>local 会先走 else 分支重新置 fenced，第 2 个心跳才采纳新 epoch。如果 bump 因 kvcat 不可用而失败且没有重试，窗口会一直持续到下一次成功的 bump。
  - **附带**：
    - init 不清除 drain_fenced，所以此后任何一次 bump 都会在两个心跳内被采纳，不再要求一次新的 drain。
    - 切换成功的分支（lib.rs:752-754）同样无条件清除两个标志，切换进行期间发生的 drain 会被抹掉，不过这个窗口很短。
- **证据**：
  - lib.rs:549-555 `let epoch = kvcat.epoch()…; …recompute_for_epoch(epoch); …local_epoch = epoch;`
  - lib.rs:558-562 `fetch_snapshot(..)?; apply_snapshot; register_descriptor(..)?; inner.control.lock().unwrap().fenced = false; inner.ready.store(true, ..)`
  - lib.rs:1618-1621 fence() 中 `c.fenced = true; c.drain_fenced = true;`
  - lib.rs:1246 `handle.spawn(background_init(inner.clone()))`
  - engine config.rs:132-133 startup_probe 默认为 warn
  - vllm_tier.py:344-345 每次 drain_jobs 都会 `self._eng.fence()`
- **影响**：后果是推理输出被污染，但要同时满足以下条件：fenced 部署；启动时 kvcat 长时间不可用，导致 init 一直在重试；init 恰好在最后一次 drain 与 bump 之间成功；实例在 bump 之前已恢复服务。发生概率取决于启动时 kvcat 的可用性，需实测。
- **修复**：
  - init 完成时，若 drain_fenced 已被置位，保持 fenced=true；只有心跳看到严格大于 init 所读 epoch 的 bump 时，才切换并解除。
  - 或者让 fence() 记录 drain 的序号或时间，让 /v1/epoch 返回 bump 时间；只有所读 epoch 的 bump 晚于最近一次 drain，才允许解除。
  - 切换分支只清除切换开始之前已经存在的 drain。
  - 补单测：fake kvcat 前若干次 /v1/epoch 返回 503，期间调用 fence()；kvcat 恢复后，断言 `stats()['fenced']==1`。
- **核实依据**：核验者新发现；辩护方逐行复核后维持；仲裁确认，并修正：不安全窗口止于 bump 后的第 1 个心跳。

##### R2-06 none_hash_fp 以第一个注册者为准且随 kvcat 状态持久化：NONE_HASH 合法变更，或错配的实例先注册时，同一 ns 的其余实例在进程生命周期内 miss_only，重启 kvcat 也不恢复

- **严重度**：medium
- **台账**：F4-03（PARTIAL，medium，经辩论）
- **来源与类别**：regression_from_fix（C-13、C-15 整改）；correctness
- **位置**：lib.rs:438-466、777-783、1484-1502；kvcat state.rs:790-830、1028-1041；crates/kvs3-common/src/ns.rs:51-67、139-150；kvcat snapshot.rs:34-57
- **核实结论**（仲裁）：
  - **机制**：
    - 第一个非空的 none_hash_fp 写入 kvcat 描述符后，就不会再被覆盖。它随 NsState 每 300 s 持久化一次，kvcat 重启后重新加载，retire 也不清除它。
    - fp 不同的实例在首个请求之后重新注册时收到 409，置 miss_only，直接返回，之后不再重新注册。
    - static 模式下没有别的注册点，所以 miss_only 一直持续到进程结束。进程重启后，在首个请求约 1 s 后会再次收到 409。
  - **哪些是设计、哪些是新问题**：「首个注册者为准，不一致的实例永久只返回 MISS」本身是设计（FINAL_PLAN:34、:495-497），也是第一轮 C-13 的修复建议，本轮只是让它真正生效。本轮的新问题在于：C-15 修复把 fp 从 ns_id 中剔除之后，合法的 NONE_HASH 变更不会再得到一个新 ns，而是与持久化的旧 fp 冲突。合法变更包括：
    - 全舰队设置或修改 PYTHONHASHSEED；
    - 改变了 vLLM 实际使用的 prefix-caching 哈希算法，但没有改 kvs3 的 hash_algo 配置。
  - 发生这类变更后，整个舰队会静默进入 miss_only。
  - **恢复与告警**：恢复本身代价不高。NONE_HASH 一变，所有块哈希都会变，旧对象本来就不可能再命中：static 部署按 RB-4 改 tenant_partition 换一个 ns 即可；fenced 部署会在下一次 bump 时自动换 ns。问题在于整个过程是静默的：只有 stderr 中的一行日志和 lookup_decisions_total{decision=fenced}，没有 miss_only/fenced 指标，FINAL_PLAN:497 要求的告警也没有实现。
  - **另一种情形**：在新 ns 中，如果错配的实例先上报 fp（例如没经 kvs3-serve 启动，或各实例的 PYTHONHASHSEED 不同），其余正确的实例会全部 miss_only，错配的实例反而继续读写。
- **证据**：
  - ns.rs:143-149 `match map.get("none_hash_fp") { Some(v) if !is_empty_value(v) => false, _ => { map.insert(…); true } }`
  - kvcat state.rs:808-822 先 diff_fields，再 fill_none_hash；api.rs:213-214 不一致时返回 409
  - lib.rs:461-463 `Ok(Ok((409, resp))) => { inner.miss_only.store(true, …); …; return Ok(()); }`
  - state.rs:94 NsState 包含 descriptor；snapshot.rs:34-57 序列化整个 NsState
  - vllm-0.35.0 v1/core/kv_cache_utils.py:123-125 PYTHONHASHSEED 会覆盖种子，:156 计算 NONE_HASH
- **影响**：全舰队修改 PYTHONHASHSEED 后，冷层整体静默失效，重启 kvcat 也不能恢复；错配的实例若先注册，其余正确的实例全部失效。
- **修复**：
  - 把种子与哈希算法的标识纳入构造期即可确定的 ns 字段，例如 PYTHONHASHSEED 是否设置及其哈希、cache_config.prefix_caching_hash_algo。这样合法变更会自动得到新 ns。
  - 本地按期望值核对算法是否错配。这一步不能替代上一条，因为它检测不出各实例种子不同。
  - kvcat 提供清除或重置描述符 fp 的 admin 接口，retire 时一并清除；409 响应中带上已存的 fp。
  - miss_only 的实例周期性重新注册，描述符被纠正后可以自愈。
  - 导出 miss_only/fenced gauge 并告警。
- **核实依据**：经辩论，仲裁判为 PARTIAL。更正两点：「首个注册者为准」是设计本身；原文「放弃已有缓存」不成立。

##### R2-07 kvcat 复核在 GC tick 内串行执行且只比对 body：头部类损坏无法确认，单个误配置的读实例就能占满队列；复核耗时还会侵蚀 60 s 宽限期

- **严重度**：medium。各台账条目原级别：F5A-03 为 medium；F5A-M-1 经仲裁为 low。
- **台账**：F5A-03（CONFIRMED，medium）、F5A-M-1（PARTIAL，low，核验者新发现，经辩论）
- **来源与类别**：new_code（C-1 整改新增的复核路径）；correctness
- **位置**：kvcat gc.rs:55-150、153-154、237-264、277-298；state.rs:711-716、720-771；config.rs:39-50；api.rs:187-197；main.rs:113-118；engine verify.rs:61-88；get.rs:177-190
- **核实结论**：
  1. **只比对 body，头部类原因无法确认**：
     - 复核在 gc_tick 开头串行执行（gc.rs:153-154）。每轮用 `q.keys().take(64)` 取一批，不是 FIFO。
     - 每项先 HEAD，超时为 s3_timeout_ms，默认 10 s。只有 HEAD 返回 200 且上报原因为 corrupt 时，才对整个对象 GET，并且只比较 body 的长度和 xxh3。
     - HEAD 已经返回了 Content-Length 和 x-amz-meta-kv-* 头，但实现没有使用。因此 ns、key、mac 不符这类头部原因，永远无法被确认。
  2. **队列可以被一个实例占满**：
     - 队列达到 4,096 条后，新上报直接丢弃。队列按 (ns, key) 去重，instance 与 reason 只记录、不参与判断；report 接口只校验所有实例共享的 data token。
     - 一次加载作业的每个键都会各自上报。一个 128K 请求有 1024–2048 个键，1–2 个请求就能填满队列，而出队速度最多是每 5 s 64 条（12.8 条/s）。
     - 最坏情况下一轮复核约 64×10 s≈10.7 min：HEAD 超时时不会再发 GET，所以不是 64×20 s。
     - 默认部署不设置 KVS3_MAC_KEY，不会出现 mac 失败。因此第 1、2 点主要发生在两种场合：MAC 启用或轮换期间；或者某个缺少 MAC 密钥的实例写入了不带 kv-mac 的对象，被启用 MAC 的读者全部拒绝（verify.rs:78-82）。后一种情况下，这些对象既读不出来，也无法重写。
  3. **复核耗时侵蚀宽限期**（F5A-M-1，仲裁修正）：
     - gc_tick 的 now_ms 只在 tick 开始时取一次。复核确认的墓碑与本轮 LRU 产生的墓碑，都以这个过时的 now_ms 作为 at_ms，而 remove delta 要到 now_ms+V 才发出，V 是复核耗时。
     - 到期判定用的是下一个 tick 的起点；实际的 DeleteObjects 发生在那个 tick 自己的复核之后；tokio interval 默认是 Burst 模式。
     - 因此实际宽限约为 max(0, 60 s−V)+V_k，V_k 是执行删除那一轮的复核耗时。HEAD 持续超时时，失败项会回队，V_k 与 V 同量级，反而提供了宽限。
     - 宽限接近零，只出现在「一轮复核 ≥60 s、下一轮又很快结束」的情形，例如恰好 64 条 corrupt、HEAD 和 GET 各约 0.5 s；或者 RustFS 先变慢、随后恢复。
- **证据**：
  - gc.rs:62-66 `let keys: Vec<(String, String)> = q.keys().take(64).cloned().collect();`
  - gc.rs:70 `let timeout_ms = state.cfg.s3_timeout_ms.max(200);`
  - gc.rs:90-101 `store.get(&bucket, &obj_key)` … `let xx_bad = !xx.is_empty() && xxh3_hex(&resp.body) != xx;`
  - gc.rs:153-154 `pub async fn gc_tick(…) { let _ = verify_pending_tombstones(state, now_ms).await;`
  - kvcat state.rs:755-760：队列满时丢弃，并计入 verify_queue_dropped_total
  - engine get.rs:186-189：上报 corrupt，且不计入熔断
  - main.rs:114-117：interval 用默认的 Burst（tokio 1.55.0 src/time/interval.rs:361-367）
- **影响**：
  - 正常运行时复核流量接近 0：在交付的 IAM 下，absent 根本不会被上报（R2-12）。
  - 异常时，例如某个读实例的 KVS3_MAC_KEY 与写入方不一致：
    - 它每读一个对象就上报一次 mac corrupt；FAIL_CORRUPT 不计入熔断，所以该实例不会自行停止。
    - kvcat 随后每 5 s 对 64 个完好的对象做整对象 GET，每轮 1.0–1.3 GiB，约 215–270 MB/s，每轮多花约 1.1–1.4 s；RustFS 变慢时最坏约 10.7 min，期间 GC 的淘汰与删除停摆。
    - 其他实例对真正损坏对象的上报被丢弃，这些损坏对象会一直存活到被 LRU 淘汰。
  - MAC 首次启用或轮换时，所有旧对象对新的读者都是 mac 失败：全部不可用、也无法重写，每个读者每 600 s 再上报一次。
- **修复**：
  - 把复核移出 gc_tick：改为独立任务，并发 4–8，单次超时 1–2 s，用 VecDeque 加 HashSet 实现 FIFO 去重。
  - 先用 HEAD 返回的 Content-Length 和 x-amz-meta-kv-ns/kv-key/kv-xxh3/kv-len 对照目录，头部不符即可确认；只有原因为 xxh3、且头部一致时，才对整个对象 GET（或流式计算哈希）。
  - kvcat 配置了 MAC key 时校验 kv-mac；否则把 mac 原因记为「上报方可疑」。
  - 复核通过的键设负缓存，例如 10 min。
  - 按 instance 限速，并统计每个实例上报被确认与被驳回的比例。
  - 引擎侧在 FAIL_CORRUPT 占比异常时，自行置 miss_only 并告警。
  - 复核结束后重新取 real_now_ms()；GC 的 interval 设为 MissedTickBehavior::Delay。
- **核实依据**：F5A-03 由核验者确认，并修正了队列填满的速度与最坏耗时；F5A-M-1 是核验者的新发现，经辩论，仲裁判为 PARTIAL，精化了宽限公式。

##### R2-08 被 drain、close 或截止期取消的已授予键，以及客户端超时但服务端已授予的 claim，都不会 release：其他实例在 claim TTL（默认 60 s）内对这些键只能得到 busy

- **严重度**：low
- **台账**：F2-03（CONFIRMED，low，residual）、F4-M-1（CONFIRMED，low，核验者新发现，经辩论）、F5A-M-2（CONFIRMED，low，核验者新发现，经辩论）、F6-04（CONFIRMED，low，new_code）
- **来源与类别**：regression_from_fix（C-10 claim 释放整改的残留；新的「busy 计为失败」语义放大了后果）；correctness
- **位置**：put.rs:44、53-82、86-120、255、301-309；kvcat_client.rs:26、49-53；kvcat api.rs:138-151；kvcat state.rs:630-672、931-945；engine config.rs:11
- **核实结论**：
  - run_put_job 在作业开头为全部键申请 claim，TTL = max(60, put_timeout_ms/1000+10)，默认 60 s。有两条路径会漏掉 release：
    - **(a) 取消路径**：逐键循环中，closed/draining/job_deadline 的检查（put.rs:91-97）位于 claim 结果匹配（:104-120）之前，命中后记 FAIL_CANCELLED 并 continue；而只有 granted 分支（:115）会把键加入 release_keys。作业结尾只 release 这个列表中的键（:301-309）。
    - **(b) claim 超时路径**：claim 在客户端超时（实际 200 ms），但 kvcat 的 handler 读完请求体后会同步调用 state.claim()：先阻塞获取 namespaces 写锁，再逐键插入，中间没有 await 点，客户端断开也撤销不了。引擎把超时当作 claim 失败；allow_unclaimed_writes=false 时，整个作业以 FAIL_TRANSIENT 返回，既不写入，也不 release。
  - 这些 claim 会保留到 TTL 到期。期间其他实例对这些键拿到 busy，按本轮语义计为 store 失败（R2-11）。原来的属主实例因为 owner 相同，仍能再次拿到 granted。
  - 其余失败分支（put_sem 超时、region 为 None、get_s3 或 obj_key 出错、PUT 失败）都发生在加入 release_keys 之后，会被正常释放。
  - 第一轮在 claim 失败时照常写入，并在 publish 时清除自己的 claim，所以没有 (b) 这个问题。
- **证据**：
  - put.rs:91-97 `if inner.closed… || inner.draining… || Instant::now() >= job_deadline { outcomes[i] = FAIL_CANCELLED; continue; }`
  - put.rs:115 `"granted" => release_keys.push(key_id_final.clone()),`
  - put.rs:60-61 `Ok(Ok(res)) if res.len() == n => claimed = Some(res), _ => claim_failed = true,`；:66-81 claim 失败即整作业返回
  - kvcat state.rs:652-658 `Some(c) if c.exp_ms > now_ms && c.owner != owner => { … results.push("busy".to_string()); }`；:939-940 release 只删除 owner 匹配的条目
- **影响**：以下场合会触发：
  - 每次 drain：vLLM reset_cache，包括 sleep（reset_connector 默认为 True）、权重更新、带 connector 的 reset_prefix_cache；以及 tier shutdown。
  - 作业超过 put_timeout。
  - kvcat 持锁 ≥200 ms：GC 全表扫描（R2-20）、persist_state 深拷贝。

  每次最多涉及 6 个在途作业中尚未处理的已授予键（每个作业约 5–7 个），这些键在全舰队范围内被锁住 60 s。单独看影响有限，但会放大 R2-11。
- **修复**：
  - 在取消分支 continue 之前，如果该键的 claim 结果是 granted，就把它加入 release_keys；或者在作业结尾，统一 release 所有已授予但没写成的键。
  - claim 超时或返回长度不符时，对本作业的全部键异步发一次 best-effort release。release 只删除本属主的条目，幂等安全。
  - claim、publish、release 使用独立且更宽的超时（R2-03）。
  - 或者把 claim TTL 设为作业的预计时长，在 publish 时续约。
- **核实依据**：F2-03、F6-04 由核验者确认；F4-M-1、F5A-M-2 是核验者的新发现，经辩论，仲裁确认，并建议合并。

##### R2-09 DeleteObjects 结果按位置解析（段内第一段文本当作 Key），与 RustFS 1.1.0 的子元素顺序不符

- **严重度**：low
- **台账**：F1-04（CONFIRMED，low，new_code）、F7-05（CONFIRMED，low，new_code）
- **来源与类别**：new_code（C-7 整改引入的新解析器）；correctness / integration
- **位置**：http1.rs:299-356；kvcat gc.rs:315-353；reconcile.rs:168-205；crates/kvs3-mocks3/src/rustfs_rules.rs:94-98
- **核实结论**：
  - **RustFS 的输出顺序**：RustFS 1.1.0 的 S3 服务由 GatewayStack 组装，并启用 rustfs_profile（gateway_stack.rs:316-317）。DeleteObjects 的编码器开启 legacy_layout，并按固定名单重排子元素：
    - Error：Code、Key、Message、VersionId；
    - Deleted：DeleteMarker、DeleteMarkerVersionId、Key、VersionId。
  - **解析结果**：parse_delete_result 把段内第一段非空文本当作 Key。于是 Error 项会得到 key=Code、code=Key；带 DeleteMarker 的 Deleted 项会得到 key="true"。
  - **当前为什么没有出错**：
    - 默认的非版本桶下，Deleted 项不含 DeleteMarker（delete.rs:1149 只在 delete_marker 为真时输出），解析结果正确。
    - Error 项的字段虽然互换，但 gc.rs:322-329 与 reconcile.rs:178-183 对非 NoSuchKey/NoSuchVersion 的错误本来就不 purge。
    - RustFS 无条件删除时，会把不存在的键归入 Deleted（delete.rs:651-656），所以针对 NoSuchKey 的匹配在 RustFS 上走不到。
- **证据**：
  - http1.rs:327-331 `if key.is_empty() && !text.is_empty() { key = text; } else if section == "Error" && code.is_empty() && !text.is_empty() { code = text; }`
  - gateway@616a885 generated/codec/ops/delete_objects.rs:90 `writer.legacy_layout(request.rustfs_response_layout());`，:160 `writer.order_children(rustfs_order::ERROR);`，:232-233 两个顺序名单
  - crates/xml/src/write.rs:134-137：order_children 只在 legacy 布局下生效
  - mocks3 rustfs_rules.rs:96 只输出 `<Deleted><Key>…</Key></Deleted>`
- **影响**：
  - 默认部署下目前没有功能影响，但错误码的归属是错的，日志和诊断都不可信。
  - 如果桶开启或暂停了版本控制，每个 Deleted 项都会被解析成 "true"，gc 与 reconcile 对整批都不 purge：墓碑永远不清除，tomb_phys 不断累积，每轮 GC 都重发 DeleteObjects 并再生成删除标记。
- **修复**：
  - 按元素名解析：跟踪当前子元素名，只取 `<Key>`、`<Code>` 内的文本。
  - 补单测，覆盖 RustFS 顺序（Code 在前、DeleteMarker 在 Key 之前）和 AWS 顺序两种样本。
  - mocks3 按 RustFS 的 legacy 顺序输出 Error。
- **核实依据**：两名核验者分别确认。

#### 3.1.2 集成与部署

##### R2-10 随附 kvcat IAM 策略不覆盖 C-3 新增的 `kvcat-meta/_epoch.json`：按文档以最小权限部署时，kvcat 启动即 exit(2)，并被 systemd 反复重启，冷层整体不可用

- **严重度**：high
- **台账**：F5B-01、F6-01、F7-01（三条均为 CONFIRMED，high，regression_from_fix）
- **来源与类别**：regression_from_fix（C-3 整改）；integration
- **位置**：kvcat state.rs:947-999、1001-1022；kvcat main.rs:100-108；kvcat snapshot.rs:7-13；deploy/iam/kvcat-policy.json:31-42；deploy/kvcat/kvcat.service:9；docs/install-deploy.md:235；deploy/README.md:20
- **核实结论**：
  - **代码要求**：kvcat 启动时，load_epoch 先 GET kvcat_meta_bucket 根下的 `_epoch.json`。状态码既不是 200 也不是 404 时返回 Err，main 直接 exit(2)。404 时还要 PUT 这个文件，PUT 返回非 200 同样退出。bump 也写这同一个键。
  - **策略授权**：本轮未修改的 kvcat-policy.json 对 meta 桶只授权两项资源：`arn:aws:s3:::kvcat-meta` 和 `arn:aws:s3:::kvcat-meta/kvcat-meta/*`。后者是按 snapshot.rs:7-13 中带 `kvcat-meta/` 前缀的键设计的。
  - **RustFS 的判定**：RustFS 1.1.0 对资源 `kvcat-meta/_epoch.json` 先做精确比较，再做通配比较，两条都匹配不上：`kvcat-meta/kvcat-meta/*` 在第 12 字节处 `k`≠`_`，桶 ARN 则不匹配对象资源。授权在读取对象之前就被拒绝，返回 403。
  - **结论**：按 install-deploy.md:235 以最小权限部署 kvcat 时，无论 weights_epoch 取什么值，kvcat 都无法启动。
- **证据**：
  - state.rs:951-952 `.get(&self.cfg.kvcat_meta_bucket, "_epoch.json")`；:962-964 `if resp.status != 404 { return Err(format!("epoch load status {}", resp.status)); }`
  - main.rs:102-107 `Err(e) => { eprintln!("epoch load failed: {e}"); std::process::exit(2); }`
  - kvcat-policy.json:38-41
  - rustfs-1.1.0 crates/policy/src/policy/resource.rs:257-287、521-536；statement.rs:557-562
  - cmp 确认 kvcat-policy.json 本轮未改，而 instance-policy.json 改了
- **影响**：
  - 新部署的 kvcat 起不来；旧版本升级到本提交后，第一次重启就宕。
  - kvcat.service 设了 `Restart=always`，但没设 RestartSec，403 路径在 1 s 内退出；按 systemd 默认的 StartLimitBurst=5/10 s，很快会进入 failed 状态（需现场确认，见 R2-14）。
  - kvcat 缺席期间：
    - fenced 实例在 initial_init 中调用 kvcat.epoch() 失败，永远不 ready。
    - static 实例的 claim 全部失败，而 allow_unclaimed_writes 恒为 false，所有 PUT 都以 FAIL_TRANSIENT 结束，并经 R2-11 触发 vLLM 背压。
    - 首次部署时 S3 上还没有 snap-latest，fetch_snapshot 回退也失败，实例永远不 ready。
    - delta 持续失败 600 s 后，触发 write_auto_stopped。
    - 手动 bump 返回 503 persist_failed。
  - mocks3 不执行 IAM（TS-3），仓库测试发现不了这个问题。
- **修复**：
  - 首选把 epoch 文件移到已授权、且按数据桶隔离的前缀下，如 `kvcat-meta/_epoch/<s3_bucket>.json`，同时解决 R2-01。kvcat-meta 桶上的 ListBucket 不带条件，所以首次启动时文件不存在会得到 404。list_persisted_namespaces 需要跳过这个文件。
  - 或者在 kvcat-policy.json 中为该键增加 Get/Put 授权。
  - IAM 模板按 kvcat_meta_bucket 参数化。
  - load_epoch 遇到 403 时打印明确的 IAM 提示。
  - 只有 fenced 部署才把 epoch 读取失败视为致命错误；static 部署降级后继续服务。
  - kvcat.service 设置 RestartSec。
  - tier2 门禁增加用例：用按 deploy/iam 创建的最小权限账号，覆盖 kvcat 启动、epoch bump、GC 删除和实例回退。
  - mocks3 加载 deploy/iam 策略（与 TS-3 合并处理）。
- **核实依据**：三名核验者分别确认。

##### R2-11 claim 返回 busy/tombstoned 或 claim 不可用（含 200 ms 超时）现在被报为 store 作业失败，经模板显式配置的 failure_threshold=3 触发 vLLM 失败背压，丢弃该实例的全部级联写入

- **严重度**：high。各台账条目原级别：F2-01 经核验确认为 high；F4-02（仲裁）与 F5A-02（核验）定为 medium，并指出触发频率需实测。
- **台账**：F2-01（CONFIRMED，high）、F4-02（PARTIAL，medium，经辩论）、F5A-02（CONFIRMED，medium）
- **来源与类别**：regression_from_fix。C-10 整改按第一轮的建议「busy/tombstoned 返回失败」实现，结果与 vLLM 失败背压的语义冲突。类别为 integration。
- **位置**：put.rs:53-82、104-120、271-309；kvcat_client.rs:22-53；python/kvs3/vllm_tier.py:284-285、308-317；deploy/vllm/llama31-70b.json:20-26；kvcat state.rs:652-658；python/kvs3/policies.py:223-243
- **核实结论**：
  - **本轮的两处改动**：
    - claim 结果为 busy/tombstoned 时，由第一轮的 ok（old: put.rs:57-60）改为 FAIL_TRANSIENT。
    - claim 失败、且 allow_unclaimed_writes=false 时，整个作业 FAIL_TRANSIENT。false 是默认值，而且 Python 侧根本无法配置（R2-15）。
  - **如何变成层故障**：
    - Python 按 `success=not bad` 上报：只要有一个键 busy，已写入部分键的作业也计为失败。
    - vLLM v0.35.0 对失败的级联作业调用 detector.on_store_failed()。模板显式配置了 failure_threshold=3；vLLM 自己默认只对 fs/obj 层设置这个阈值，backpressure.py:239-242 的注释说明，像 p2p 这样按请求失败的层不应计入层健康。
    - 连续 3 个失败作业、中间没有 transfer_bytes>0 的成功作业，就会把 EMA 抬到 4×high_water=0.016，进入压力态。
    - 空计划和全部 exists 的作业 bytes=0，不会清零失败计数，所以跳闸之后任何一次失败都会立即再次跳闸。
  - **量化**（仲裁修正）：
    - 跳闸瞬间 drop_rate=1。EMA 按 2 s 半衰期衰减：ThrottledDrop 只在约 0.83 s 内全部丢弃，0.83–4 s 丢弃率线性降到 0，约 6 s 时压力解除，随后 1 s 冷却期隔一丢一。
    - 假设期间没有其他完成事件，每次跳闸约相当于全部丢弃 2.6 s。
  - **其他说明**：
    - claim 的有效超时是 200 ms（R2-03），put.rs 中 1000 ms 的外层超时不起作用。
    - busy 本来是正常的去重结果，不代表层不健康。
    - 「超过 max_pending」这个来源实际不可达，因为 Python 的 L5 检查更严；队列满只在排队作业 ≥1024 时才会出现。
- **证据**：
  - put.rs:111-114 `"busy" | "tombstoned" => { outcomes[i] = FAIL_TRANSIENT; continue; }`
  - put.rs:66-81 `if claim_failed && !inner.cfg.write_policy.allow_unclaimed_writes { … ok: vec![false; n] …}`
  - vllm_tier.py:285 `bad = [k for k, b in zip(j.keys, c.ok) if not b]`；:313 `success=not bad`
  - vllm-0.35.0 tiering/manager.py:703-712
  - backpressure.py:156 `if num_bytes <= 0: return`；:344 只有 on_store_completed 会清零计数；:376-384 `self._ema = max(self._ema, self._high * self._FAILURE_EMA_FACTOR)`；:247 系数为 4.0；:101-106 计算 drop_rate
  - 模板 llama31-70b.json:23、:25
- **影响**：
  - **触发源**：
    - (a) second_hit 准入写入的，恰好是「在舰队内被看到过两次」的前缀。两台实例同时预填同一个新前缀时，后到的一方对重叠的键拿到 busy。由于作业开头一次性 claim 全部键、结尾才 publish，这些键在整个作业期间对其他实例都是 busy。
    - (b) GC 刚墓碑的键，在宽限期（模板 60 s）加上删除完成之前被重写，得到 tombstoned。GC 一轮删除可持续数十分钟。
    - (c) kvcat 出现任何 ≥200 ms 的停顿期间，所有作业的 claim 都会超时，全舰队同时跳闸。停顿来源包括 GC 每 5 s 的全表扫描（R2-20）和 persist_state 的深拷贝。
    - (d) 异常路径遗留的 claim（R2-08），以及重启实例的旧 claim（I-5）。
  - 被丢弃的作业还会让所属请求在下一个作业被 L3 闭锁（R2-33），损失延续到丢弃窗口之后。
  - kvs3 侧没有对应指标，只体现在 vLLM 的 backpressure_stores_dropped 上。vLLM 的 CASCADE_JOB_FAILURES 会把正常的协调结果计为失败，造成误告警。
  - 触发频率需实测。
- **修复**：
  - 作业级的 success 只反映层健康：
    - 引擎为 busy/tombstoned、以及「按策略不写」的 claim 不可用，引入独立的结果码（如 FAIL_SKIPPED），这些键 ok=false，但不算失败。
    - Python 根据 Completion.failures 计算 success，只有 5xx、超时、截断、配置错误才置为 False；transfer_bytes 只计实际写入的字节。
  - 或者从模板中去掉 failure_threshold，与 vLLM 对非 fs/obj 层的默认保持一致，层健康交给引擎自己的 write_breaker 判断。
  - claim 失败按「未写入」处理（success=True、0 字节，并计入 kvs3 自己的指标）；或者只在 kvcat 连续不可达超过阈值时才报失败。
  - 把 claim 推迟到每个键实际 PUT 之前，缩短持有窗口。
  - 补充契约测试：两个实例并发写同一前缀，断言 cascade 失败计数为 0。
- **核实依据**：F2-01、F5A-02 由核验者确认；F4-02 经辩论，仲裁判为 PARTIAL，修正了量化结果。

##### R2-12 交付 IAM 的 ListBucket 带 s3:prefix 条件：RustFS 对缺失对象返回 403 而不是 404，NoSuchKey 上报、kvcat HEAD-404 复核与 S3 注册回退因此全部不可达

- **严重度**：medium
- **台账**：F5A-01（CONFIRMED，medium）、F7-03（PARTIAL，medium，经辩论）
- **来源与类别**：absent 链路失效是 regression_from_fix；S3 注册回退失败是 I-10 第 4 子项的残留。类别为 integration / correctness。
- **位置**：deploy/iam/instance-policy.json:14-27；deploy/iam/kvcat-policy.json:15-30；engine get.rs:138-166；lib.rs:473-514、558-560；kvcat gc.rs:78-109、132-146；kvcat main.rs:121-134；snapshot.rs:126-139；reconcile.rs:79-166；kvcat state.rs:644-651；crates/kvs3-mocks3/src/api.rs:238
- **核实结论**：
  - **RustFS 的行为**：RustFS 1.1.0 处理不带 versionId 的 GET/HEAD 时，如果对象不存在，会再做一次 ListBucket 授权，以决定能否透露「不存在」。这次授权会清空 list query；s3:prefix 条件没有取值时，StringLike 求值为 false。RustFS 自带的单测断言结果是 AccessDenied。
  - **交付 IAM 的后果**：实例账号的 ListBucket（本轮新增）和 kvcat 账号的 ListBucket（与第一轮相同）都带 `StringLike s3:prefix kv/*` 条件，所以两类账号读缺失对象都得到 403。
  - **(a) absent 链路失效**（本轮回归）：
    - 旧的 get.rs 对非 5xx 的非 200（包括 403）一律上报，客观上会清掉幽灵键。
    - 新的 get.rs 只把 404+NoSuchKey 记为 absent；403 只记一次熔断错误，返回 FAIL_CONFIG，不上报。
    - kvcat 复核只认 HEAD 404；遇到 403，重试 verify_max_attempts（默认 5）次后丢弃。
    - 整改说明与测试所依赖的自愈链路（NoSuchKey → absent → HEAD 404 → 墓碑），在交付配置下走不通。
  - **(b) register 的 S3 回退失败**（I-10 残留）：回退先 GET `_ns/<ns>.json`，这个对象只由该回退本身写入；得到 403 就返回 Err，新授权的 `_ns/*` PutObject 根本用不上。如果 snap-latest 也不存在，fetch_snapshot 会更早在 403 处失败。
  - **幽灵键**（目录里是 Present，对象实际已不存在）的来源：
    - kvcat 状态每 300 s 持久化一次，退出时不落盘。重启后，最后一次持久化之后被 GC 删除的对象会以 Present 复活。按约 341 obj/s 的删除速率和约 240 s 的窗口算，上限约 8 万个。
    - 运维删除或重建了桶。
    - 更常见的一种：EF-8 的 410 之后，引擎回退到最多 300 s 前的 S3 快照，对已删除的对象发 GET。
  - kvcat 对 Present 键的 claim 返回 exists，实例因此不会重写。
  - 补充：kvcat 重启后复活的幽灵键，对跨越这次重启仍在运行的引擎暂时不可见。原因是 kvcat 恢复的是旧 seq，引擎 removes 中这些键的 seq 更高，apply_snapshot 不会清掉它们。只有新启动或重启的实例会立即看到这些幽灵键。
- **证据**：
  - instance-policy.json:16-26 `"Action": ["s3:ListBucket"] … "Condition": {"StringLike": {"s3:prefix": ["kv/*"]}}`
  - rustfs-1.1.0 rustfs/src/app/object/get.rs:5301 与 head.rs:515 `envelope.check_list_bucket_on_missing_key = input.version_id.is_none();`；app/object/shared.rs:90-99；storage/authorization/decision.rs:514-516 `facts.clear_list_query();`；crates/policy/src/policy/function/string.rs:192-194；rustfs/src/storage/access_owned/tests/object_read.rs:32-80
  - pkvrfs get.rs:140-142 只认 NoSuchKey；:159-165 其他非 200 → record_error + FAIL_CONFIG
  - gc.rs:79 `Ok(Ok(h)) if h.status == 404 => Some(true)`；:108 `_ => None`
  - lib.rs:480 `if existing.status == 404 {`；:512-513 `Err(format!("s3 register get status {}", existing.status))`
  - old: get.rs:121-132
- **影响**：
  - kvcat 不可达时（包括 R2-10、R2-14 造成的停机），新实例无法经 S3 回退进入 ready，与设计 §4.3 不符。
  - 幽灵键每被访问一次，都会在该位置截断前缀，并贡献一个读熔断错误样本。如果它位于热点短前缀上，≥20 个样本中错误超过 5% 就会让读熔断打开 30 s；is_write_ready 依赖读就绪，写也随之停止。
  - 幽灵键无法重写，只能等 usage>hw 时被 LRU 淘汰；usage 在 lw 与 hw 之间时 GC 不淘汰，可能持续数小时。
  - 不会损坏数据。
- **修复**：
  - 首选：去掉两份策略中 ListBucket 的 s3:prefix 条件，或改为 RustFS 支持的 `StringLikeIfExists`（crates/policy/src/policy/function/condition.rs:56-59、131-132）。这样缺失对象返回 404，而真正的列举仍受 kv/* 约束。
  - 若必须保留条件：
    - 引擎对 kvcat 认为 Present 的键收到 GET 403 时，按「待复核」上报。
    - kvcat 用 prefix=<对象键>、max-keys=1 的 ListObjectsV2 判断是否存在，再决定是否墓碑。
    - register 回退同样改用 LIST 判断，并在条件中加入 `_ns/*`。
  - kvcat 退出前落盘，或改为增量日志；启动对账增加「目录键在 S3 中缺失」的检查。
  - mocks3 增加「没有 ListBucket 权限时，缺失对象返回 403」的规则；tier2 门禁用最小权限账号断言缺失对象的状态码。
- **核实依据**：F5A-01 由核验者确认，并修正了影响面；F7-03 经辩论，仲裁判为 PARTIAL，更正来源：register 回退属残留，absent 链路属回归。

##### R2-13 bucket-init.sh 的 admin PUT 丢了 JSON 请求体：RustFS 1.1.0 返回 400，脚本在第一个桶就退出，kvcat-meta 不会被创建，durability、ETag、生命周期都不生效

- **严重度**：medium
- **台账**：F6-M-1（CONFIRMED，medium，核验者新发现，经辩论）、F7-02（CONFIRMED，medium）
- **来源与类别**：regression_from_fix（I-10 整改）；integration
- **位置**：deploy/rustfs/bucket-init.sh:3、9、16-24、25-33；docs/install-deploy.md:223-232；deploy/README.md:16
- **核实结论**：
  - **改了什么**：本轮按第一轮 I-10 去掉了 `|| true`，并检查状态码。但 check_admin 只发 `curl … -X "$method"`，删掉了旧版 :11-12 中的 `-d '{"mode":"file-sync"}'` 与 `-d '{"algorithm":"xxh3"}'`。
  - **RustFS 的反应**：RustFS 1.1.0 的 SetBucketDurabilityHandler 和 SetBucketEtagHandler 在请求体为空时返回 InvalidRequest，即 HTTP 400；桶不存在时更早返回 500。
  - **脚本的后果**：check_admin 返回 1，`set -euo pipefail` 让脚本在第一个桶的 durability PUT 处退出。之后的 etag 设置、回读、生命周期规则、其余的桶，以及循环之后才创建的 kvcat-meta（:33），全都不会执行。
  - **核验更正**：第一轮的旧脚本带有正确的请求体，在 curl ≥8 的主机上是成功的，只有 curl <8 才会静默失败。新脚本在任何主机上都会失败，对常见环境来说是直接的回归。
  - **回读也起不到校验作用**：对没有设置的桶，GET 回读同样返回 200，只是 mode/algorithm 为 null；只看状态码无法判断设置是否生效。
- **证据**：
  - bucket-init.sh:19 `code="$(curl -sS -o /tmp/bucket-init.out -w '%{http_code}' "${ADM[@]}" -X "$method" "$ENDPOINT$path")"`；:20-22 非 200 即 `return 1`；:27-28 两次不带 body 的 PUT
  - pkvrfs-r2.diff 中被删除的旧行带有 -d
  - rustfs-1.1.0 rustfs/src/admin/handlers/durability.rs:83-86 `if body.is_empty() { return Err(s3_error!(InvalidRequest, "request body is required, e.g. {{\"mode\":\"relaxed\"}}")); }`；etag.rs:84-87 相同；durability.rs:255-262 自带单测断言空请求体会报错
  - crates/s3-types/src/error/code.rs:119、133：InvalidRequest → 400
  - ext-P5/durability-modes_1.1.0.md:190 的官方示例带 -d
- **影响**：
  - 按 install-deploy.md:230-232 初始化桶必然失败（非零退出，失败可见）。
  - kvcat-meta 没有被创建：此时即使 kvcat 用有权限的凭据启动，load_epoch 对不存在的桶 GET 会得到 404，随后 PUT 也得到 404，报 `epoch init put status 404` 后 exit(2)。
  - 如果绕过脚本手工建桶：
    - 数据桶保留进程级的 strict 持久化与默认的 MD5 ETag。按第一轮 I-10 的估算，150 PUT/s 时 RustFS 要多花约 3–4 核算 MD5，并且每次提交都 fsync。
    - 也没有 abort-multipart 规则。
  - 按旧脚本部署的桶上挂着的 30 天 Expiration，新脚本也覆盖不了（I-8 的迁移残留）。
- **修复**：
  - check_admin 增加请求体参数（`-H 'content-type: application/json' --data-binary "$body"`）：PUT durability 时发送选定的模式，PUT etag 时发送 xxh3。
  - GET 回读后用 jq 断言 `.mode` 与 `.algorithm` 的值。
  - 把 kvcat-meta 的创建移到循环之前，并让它保持 strict（见 FACTS_R2 事实 35）。
  - create-bucket 只容忍 BucketAlreadyOwnedByYou，不要用 `>/dev/null 2>&1 || true` 吞掉错误。
  - aws 命令显式注入凭据；临时文件改用 mktemp。
  - CI 中对 RustFS 1.1.0 跑一次脚本冒烟测试，并对脚本做 shellcheck。
- **核实依据**：F7-02 由核验者确认，并更正为「回归」而非「从静默失败变为显式失败」；F6-M-1 是核验者的新发现，经辩论，仲裁确认。

##### R2-14 kvcat 启动时读取 epoch 失败即 exit(2)，而 kvcat.service 沿用 systemd 默认限速：与 RustFS 同机部署时，节点重启后 kvcat 可能停在 failed

- **严重度**：medium
- **台账**：F7-04（CONFIRMED，medium）
- **来源与类别**：regression_from_fix（C-3 整改）；integration
- **位置**：kvcat main.rs:100-108；kvcat state.rs:951-964；deploy/kvcat/kvcat.service:1-13；deploy/kvcat/kvcat.toml:9、12-17；deploy/vllm/llama31-70b.json:27-34
- **核实结论**：
  - **退出条件**：load_epoch 遇到任何传输错误，或者 200/404 以外的状态，都返回 Err，main 随即 exit(2)。例如 RustFS 尚未就绪时连接被拒，http1.rs:122-128 会立即返回错误。第一轮的 main.rs:96-99 不会因为 S3 不可达而退出。
  - **systemd 配置**：kvcat.service 只有 `After=network-online.target` 和 `Restart=always`，没有设置 RestartSec、StartLimit*，也不依赖 rustfs.service。按 systemd 的默认值（RestartSec=100ms、StartLimitIntervalSec=10s、StartLimitBurst=5），连续快速失败会进入 failed 状态。这是 systemd 公认的行为，本环境无法实测。
  - **必须与 RustFS 同机**：kvcat.toml 设置了 `usage_source = "statvfs"`、`write_meter_source = "smart_log"`，volumes 为 /mnt/nvme0..19，所以 kvcat 必须与 RustFS 的数据盘在同一台机器上才能工作，节点重启时两者一起起来。
  - fail-closed（不带着错误的 epoch 对外服务）本身是对的，缺的是重试。
- **证据**：main.rs:102-107；kvcat.service:3、:9；kvcat.toml:9 `s3_endpoint = "http://10.10.0.10:9000"`；old: main.rs:96-99
- **影响**：
  - 每次存储节点重启，或在 RustFS 不可用期间重启 kvcat，kvcat 都可能停在 failed，需要人工执行 `systemctl reset-failed kvcat && systemctl start kvcat`。
  - 在此期间：claim 失败，不写入；新实例因 R2-12 无法经 S3 回退进入 ready；GC、复核、持久化全部停止。
- **修复**：
  - kvcat 内部对 load_epoch 做有界退避重试（如 1→30 s），期间不 bind，或让 healthz 返回 503；只有确定性错误（403、配置错误）才退出。
  - 必须与 R2-30 一起改。否则 LIST 会先静默失败，epoch 重试成功后，kvcat 以空状态上线。
  - kvcat.service 增加 `RestartSec=5`，在 [Unit] 中设置 `StartLimitIntervalSec=0`；同机部署时加上 `After=rustfs.service` 和 `Wants=rustfs.service`。上游单元还有 Type=notify-reload 等设置，可作参考（见 FACTS_R2 事实 24）。
- **核实依据**：核验者确认，并补充了「必须同机部署」的证据。

##### R2-15 write_policy.allow_unclaimed_writes 已写进文档和引擎，但 Python TierConfig 拒收该键，也不把它下发给引擎；max_pending_bytes=0 在 Python 与引擎中的含义相反

- **严重度**：low
- **台账**：F2-06（CONFIRMED，low，new_code）、F4-04（CONFIRMED，low，regression_from_fix）、F6-05（PARTIAL，low，new_code，经辩论）
- **来源与类别**：new_code / regression_from_fix；integration / docs
- **位置**：python/kvs3/config.py:35-39、52-58、287-295、458、469；engine config.rs:66-67、120-122；lib.rs:1412-1415；policies.py:160-162；docs/config-reference.md:147-148；dev-docs/vLLM-KV-FINAL_PLAN.md:1109-1110
- **核实结论**：
  - **allow_unclaimed_writes 打不开**：
    - 引擎的 WritePolicyCfg 新增了 `#[serde(default)] allow_unclaimed_writes`，config-reference.md:148 与 FINAL_PLAN:1110 也都把它列为新增的配置字段。
    - 但 Python 的 `_WRITE_KEYS` 不含这个键，`_check_unknown` 会抛出 `write_policy.allow_unclaimed_writes: unknown key`，vLLM 构造 tier 失败。kvs3-serve 的预检 lint 也会先拒绝它。
    - to_json 也不输出这个字段，所以引擎侧恒为 false，唯一使用它的地方是 put.rs:66。
  - **max_pending_bytes=0 两边含义相反**：
    - Python L5 的判断是 `inflight + job_bytes > wp.max_pending_bytes`，取 0 时会丢弃全部 store。
    - 引擎的 EngineConfig::parse 把 0 改写为 8 GiB（仲裁更正：引擎侧等于默认上限，不是「不设上限」）。lib.rs:1415 的 `max_pending > 0 &&` 在这次归一化之后恒为真，是死条件。
    - 文档写的是「>= 0」。
- **证据**：config.py:35-39 `_WRITE_KEYS = { "admission", …, "max_pending_bytes", }`；:458 `wp_raw = _check_unknown(cfg.get("write_policy", {}), _WRITE_KEYS, "write_policy")`；engine config.rs:120-122 `if cfg.write_policy.max_pending_bytes == 0 { cfg.write_policy.max_pending_bytes = 8_589_934_592; }`
- **影响**：按文档配置这个开关，vLLM 会启动失败；而且没有任何办法打开它，kvcat 短暂不可用时只能停写，并经 R2-11 触发 vLLM 背压。默认值本身是安全值，没有数据风险。
- **修复**：
  - 在 _WRITE_KEYS、WritePolicyConfig、parse 与 to_json 中加入 allow_unclaimed_writes（bool，默认 false），并补单测；或者从文档中删除这个字段。
  - 明确 max_pending_bytes=0 的含义：要么要求 ≥1，要么定义为禁止写入，两层保持一致；删除 lib.rs:1415 的死条件。
- **核实依据**：F2-06、F4-04 由核验者确认；F6-05 经辩论，仲裁判为 PARTIAL，更正了引擎侧的语义。

##### R2-16 新增的写熔断状态 breaker_write_state（以及既有的 fenced、ready）在真实 vLLM 的指标路径中被丢弃

- **严重度**：low
- **台账**：F3-4（CONFIRMED，low，new_code）、F4-06（CONFIRMED，low，regression_from_fix）
- **来源与类别**：new_code（C-6 新增的写熔断状态）；integration / 可观测性
- **位置**：lib.rs:309-314；python/kvs3/metrics.py:23-43、98-119；vllm_tier.py:191-197
- **核实结论**：stats_map 新增的 breaker_write_state 不在 build_metric_definitions 中。_fill_real_stats 只导出定义表中有的键（`elif k in defs`），所以在真实 vLLM 路径下（OffloadingConnectorStats 存在时）它被静默丢弃。fenced（含 miss_only）与 ready 同样没有定义，这一点在第一轮就已存在。
- **证据**：lib.rs:309 `let breaker_write_state = self.write_breaker.lock().unwrap().state_code() as f64;`，:314 `map.insert("breaker_write_state".into(), …)`；metrics.py:36 只有 `MetricDef("breaker_state", …)`；:99 `defs = {d.name: d for d in build_metric_definitions()}`；:118-119 `elif k in defs: stats.set_gauge(PREFIX + k, float(v))`
- **影响**：只影响可观测性。写熔断打开的 30 s 内写入全部停止，指标上却只表现为 store_admission_total{level="L0",decision="drop"}，与未就绪、kvcat 禁写、令牌为 0 等情况无法区分；而 ops-runbook RB-1 要求先确认熔断状态。R2-02、R2-06 中的 fenced/miss_only 状态同样看不到。
- **修复**：在 build_metric_definitions 中增加 breaker_write_state、fenced、miss_only、ready 四个 gauge，或给 L0 的 drop 加 reason 标签；在 _fill_real_stats 的单测中断言这些指标确实被导出。
- **核实依据**：两名核验者分别确认。

##### R2-17 fenced 模式下 RustFSKVTier.ns_id 与 config_info() 报告的 ns_id 永远不是实际使用的 ns

- **严重度**：low
- **台账**：F4-05（CONFIRMED，low，regression_from_fix）
- **来源与类别**：regression_from_fix（C-3 整改）；integration / 可观测性
- **位置**：vllm_tier.py:114、145-147、396-402；namespace.py:79-81；lib.rs:548-556、1632-1634
- **核实结论**：
  - fenced 模式下，引擎在 initial_init 中一律把 weights_epoch 改为 `fenced:{epoch}`，并重算 ns_id。
  - Python 侧构建 Namespace 时 epoch=None，weights_epoch 仍是 "fenced"，所以 tier.ns_id 与 config_info()["ns_id"] 永远不是实际的 ns，即使 epoch=0 也不一样。旧版只在 r.epoch != local_epoch（初始为 0）时才重算，首次 bump 之前两者是一致的。
  - 引擎提供了 current_ns_id，但 Python 没有调用。vLLM 的 info 指标只在第一次 get_stats 时发送（offloading/scheduler.py:1612-1618）。
- **证据**：namespace.py:80-81 `if weights_epoch == "fenced" and epoch is not None: weights_epoch = f"fenced:{epoch}"`；lib.rs:549-556；vllm_tier.py:398 `"ns_id": self._ns.ns_id`；old: lib.rs:654 `if fenced_cfg && r.epoch != local_epoch`
- **影响**：fenced 部署中，vLLM info 指标的 ns_id 标签与 kvcat/S3 中实际使用的 ns 对不上；按 install-deploy.md:324 用这个 ns_id 去查 kvcat 快照，会查到错误的 ns。只影响可观测性。
- **修复**：ns_id 属性与 config_info() 改用 `self._eng.current_ns_id()`；由于 info 指标只发送一次，epoch 切换时另外用日志或 gauge 暴露当前的 ns。
- **核实依据**：核验者确认。

#### 3.1.3 调度与效率

##### R2-18 活跃读作业上限（模板为 4）不可抢占，排队作业在派发前不检查截止期：读请求队头阻塞、超期滞留、持续占用主层块，EF-3 的单作业上限变成了实例上限

- **严重度**：high
- **台账**：F1-01（CONFIRMED，high，经核验修正）、F3-1（CONFIRMED，high）
- **来源与类别**：regression_from_fix（EF-2/EF-3 整改中的「活跃读写上限与读优先」）；efficiency / correctness
- **位置**：lib.rs:957-997、1017-1024、1326-1388；get.rs:206-239；sched.rs:3-6；policies.py:48-98；vllm_tier.py:233-253；deploy/vllm/llama31-70b.json:46-47
- **核实结论**：
  - **(a) 上限与派发顺序**：max_active_reads = max_inflight_reads/K_WAY = 32/8 = 4。第 5 个及以后的读作业留在 q.reads 中，要等某个活跃作业整体结束才会被派发。派发顺序只看 remaining_bytes/(1+wait/5 s)，不看截止期；remaining_bytes 也不会随对象完成而递减。
  - **(b) 排队期间不检查截止期**：唯一的例外是 drain(cancel_queued=True)。派发时已经超期的作业，首轮就 break，整批 FAIL_CANCELLED。
  - **(c) 准入看不到排队**：准入用的 q（inflight_read_bytes）只包含已通过预算的在途对象，看不到排队作业，也看不到活跃作业还剩多少字节。
  - **(d) 老化不起作用**：2048 键的作业要分别等 15 s、75 s、315 s，才能排到新到的 512、128、32 键作业前面。到那时这些作业早已超期，却不会被结束。
  - **(e) 占着主层块**：排队作业对应的键，vLLM 在 lookup 时已经用 prepare_write 分配了主层块（tiering/manager.py:850）。这些块在 complete_write 之前处于 write-pending、不可淘汰（cpu/manager.py:469、497-512），排队有多久就占多久。vLLM 的 offloading scheduler 与 tiering 层都不给晋升设超时；HIT_PENDING 会让请求在每个调度步重新查找一次。
  - **(f) CPU 并行度受限**：GET 数据面的 CPU 只在 ≤4 个任务上执行（EF-3 因此为 WORSE）。
  - **核验修正**：
    - 「等约 14.7 s」是 4 个活跃作业刚启动时的最坏值。一般情况下，等待时间是最早结束的那个活跃作业的剩余时间，不超过它的截止期（模板上限 20 s）。
    - 有多个排队作业时，更小的作业会插队，所以单个作业的等待不受某一个长作业寿命的约束。
    - 64 键的示例要求 b_share ≥10.0 GB/s（tp=8）才会被准入，不够稳健；128–512 键的例子更合适。
- **证据**：
  - lib.rs:965 `let max_active_reads = (inner.cfg.io.max_inflight_reads / K_WAY).max(1);`
  - lib.rs:977-985 `if q.active_reads < max_active_reads { … } else { None }`；:1055-1057 返回 None 时 `notified().await`；:1017-1024 作业整体结束才递减计数
  - lib.rs:1381 `deadline: now + Duration::from_secs_f64(deadline_secs)`
  - get.rs:208 `vec![FAIL_CANCELLED; n]`；:211-217 派发之后才检查截止期
  - policies.py:80 `q = float(self.engine.inflight_read_bytes())`；get.rs:78 只有通过 Q_max 之后才累加
  - 第一轮：old: lib.rs:822-825 读作业立即 spawn；old: get.rs:47 `timeout_at(job.deadline, get_sem.acquire())`
- **影响**：按 70B 模板（a=5.05e-5、b=4.73e-10、γ=1.2、20 MiB 行、TP8）用 node 复算：
  - **大请求占满槽位**：4 个 128K token 的加载各 2048 键、42.95 GB，截止期 14.745 s，占满全部活跃槽位。合计按线速需要 14.94 s，所以 4 个都跑到截止期才结束。
  - **256 键请求**（截止期 0.954 s）：排队最坏约 14.7 s，然后被取消、重算，TTFT≈15.7 s。设计上的最坏值是 1.91 s，这里约为 8 倍。第一轮在截止期前大约能完成 41%，TTFT 约 1.5 s。
  - **32K token 请求**（512 键、10.74 GB，截止期 2.163 s）：排队约 13.7 s 后整批取消，TTFT≈15.9 s；可抢占的 SRPT 下约 0.93 s 就能完成。
  - **主层占用**：每个 2048 键作业占 42.95 GB；模板的主层是 480 GiB（24,576 行），12 个这样的作业（4 个活跃加 8 个排队）就能占满。此后新的晋升返回 MISS，GPU→CPU 卸载也分配不到块。已过期的排队作业还继续占着 1024 个队列名额。
  - **吞吐**：按 EF-3 估计的每对象 7–12 ms 串行 CPU，4 个作业的上限为 7.0–12.0 GB/s，是链路的 61–104%，需实测。
  - **触发条件**：同一实例同时有 ≥5 个读作业。
- **修复**：
  1. dispatcher 用 `select!(notified, sleep_until(最早的排队截止期))` 唤醒。对 now≥deadline 的排队作业，以及按「排在前面的剩余字节 ÷ 实测吞吐」估算已不可能按时完成的排队作业，立即 push_completion(FAIL_CANCELLED)，不发起 I/O。
  2. 改为对象级的全局调度：所有活跃作业的待取对象，按 SRPT（剩余字节随对象完成递减）加截止期松弛度进入同一个就绪队列，由全局的 JoinSet/FuturesUnordered 维持 max_inflight_reads 个在途请求，以此取代作业级上限。这样也同时解决了 EF-3 的锁步问题。
  3. 准入时的 q 改为「排在该请求之前的全部未完成读字节」。
  4. 把 xxh3 与写槽移出作业任务：用 spawn_blocking，或分段 yield。
  5. Completion 与指标区分「在队列中过期」和「在传输中超时」。
  - 实测方法：单实例并发 4 个 128K 加载时，注入一个 32K 请求，记录它从 submit 到 Completion 的时间以及 TTFT。
- **核实依据**：两名核验者分别确认；F1-01 修正了示例与等待时间。

##### R2-19 写作业只在「无排队读且无活跃读」时启动，比设计更严，而且没有老化：读繁忙时 PUT 饿死，排队时间计入 vLLM 背压，并延长主层 pin

- **严重度**：high。各台账条目原级别：F2-02 经仲裁为 high；F1-02、F3-2 为 medium。
- **台账**：F2-02（PARTIAL，high，经辩论）、F1-02（CONFIRMED，medium）、F3-2（CONFIRMED，medium）
- **来源与类别**：regression_from_fix（C-12/EF-2 整改）。开发者是按第一轮 EF-2 修复建议中「读队列或活动读作业非空时不启动写作业」这句实现的，本条同时更正第一轮的这句建议。类别为 efficiency。
- **位置**：lib.rs:977-996、1411-1428；put.rs:27-37；policies.py:158-162、204-207；dev-docs/kvs3-dev-plan.md:730；deploy/vllm/llama31-8b.json；deploy/vllm/llama31-70b.json:23-24
- **核实结论**（仲裁）：
  - **改了什么**：dispatcher 中写作业的出队条件，从「没有排队读」（old: lib.rs:826）收紧为「没有排队读，且 active_reads==0」。只要有一个在途读作业，就不派发 PUT。读作业按 K_WAY 分批，一直跑到全部完成或到达截止期；active_reads 只在作业结束时才递减。
  - **与设计不符**：dev-plan:730 写的是「读队列非空时不出队写作业」；新条件比它更严，而且没有老化，也没有给写留最低份额。
  - **排队时间不受约束**：
    - 写令牌在 plan() 时就已扣除；inflight_write_bytes 在 submit_put 时就已计入，排队中的作业也算在内。
    - PUT 的 job_deadline 从派发时才开始计时，put_timeout 管不到排队阶段。
  - **vLLM 侧的后果**：
    - vLLM 从 create_store_job 的 submit_time 开始，到处理完成为止计算背压，并且在完成之前一直 pin 住整个 store 作业的键。
    - 读繁忙期间没有 PUT 完成，EMA 得不到更新，vLLM 会继续创建并 pin 新的级联作业，直到 L5 的待写上限把它们截住。
  - **定量**（随附的 llama31-8b 模板，16 MiB 行；N_active=8 时 b_share≈1.4375 GB/s）：
    - ≥64.5K token 的加载会被准入。一次 128K token 的加载为 17.18 GB，eta 12.69 s ≤ γ·t_rec 17.69 s，截止期 14.745 s，传输约 11.95 s。这段时间里本实例不派发任何 PUT。
    - 加载结束后，最早积压的 7 行（112 MiB）作业完成时，s/MiB≈12/112≈0.107。这一个样本就把 EMA 从 0.002 推到约 0.0178，超过 3×high_water（0.012），ThrottledDrop 随即全部丢弃。
    - 多个积压作业相继完成，会让全部丢弃持续数秒。
    - 被丢弃的作业又会让所属请求在下一个作业被 L3 关闭（R2-33）。
  - **仲裁更正**：
    - 70B 模板在 N_active=8 时，读根本不会被准入（EF-5），原文「70B 2048 键、20 s 截止期」的例子不成立。70B 要在 N_active=4 时 ≥97.9K token、N_active=2 时 ≥7.8K token 才会被准入。
    - 原文「W≥240 ms 即丢弃率 100%」把单个样本和 EMA（α=0.15）混为一谈：短的等待需要连续多个样本才会越线，只有秒级的等待才会单个样本就越过 3×high_water。
- **证据**：
  - lib.rs:986-989 `} else if q.active_reads == 0 && q.active_puts < max_active_puts && sched::should_start_write(0, q.puts.len())`
  - old: lib.rs:826 `} else if sched::should_start_write(0, q.puts.len()) {`
  - kvs3-dev-plan.md:730「读优先于写：读队列非空时不出队写作业」
  - put.rs:32-33 `let start = Instant::now(); let job_deadline = start + Duration::from_millis(inner.cfg.io.put_timeout_ms);`
  - vllm-0.35.0 tiering/base.py:92 `submit_time: float = field(default_factory=time.monotonic)`；backpressure.py:158 `elapsed = time.monotonic() - submit_time`，以及 :343、:352、:101-106；manager.py:1136 prepare_read、:659 complete_read
- **影响**：
  - 读占空比接近 1 时，写入几乎停摆，新的前缀沉淀不下来。
  - 积压最多占满 max_pending_bytes=8 GiB，约 409 行 20 MiB；按 125 MB/s 的写速率，要连续约 69 s 没有读空隙才会积满。F3-2 按 L5 待写检查与约 5.96 行/s 的令牌速率另算：约 281 个已准入行，需要连续约 47 s 的读活动。之后由 L5 丢弃新的 store。
  - pin 住的主层上限约 150 GB，占模板 CPU 层 515 GB 的 29%。
  - 排在一个 128K 加载之后的 PUT 作业，样本约 0.147 s/MiB；即使改用 vLLM NETWORK 的默认 high_water 0.050，也对应约 97% 的丢弃率。
  - 读占空比和实际幅度需实测。
- **修复**：
  - 写作业出队恢复为只看 `q.reads.is_empty()`，保留 max_active_puts。
  - 如果需要避让读，可以三选一：只在 active_reads≥max_active_reads 时暂停写；给写保留最小份额（写令牌充足时，始终允许 ≤max_inflight_puts 个 PUT 对象在途）；或者加写老化（最老的排队 PUT 等待超过约 0.5 s 时，强制启动 1 个）。
  - PUT 的截止期改为从提交时起算；排队超期就直接失败，并释放 pin 与 inflight_write_bytes。
  - 导出从 submit_put 到 run_put_job 的排队时长。
  - 同步更正第一轮 EF-2 的修复建议，并在 dev-plan:730 写明写饥饿的上限。
  - 实测：读繁忙时 PUT 排队时长的分布、vLLM 的 store_latency_ema、主层 non-evictable 块数。
- **核实依据**：F1-02、F3-2 由核验者确认；F2-02 经辩论，仲裁判为 PARTIAL，维持 high，修正了示例与 EMA 的表述。

##### R2-20 GC 每个 tick 都无条件在读锁内，对全部 Present 对象做 child_count 哈希查找并克隆叶子候选：600 万对象时，每 5 s 阻塞 kvcat API 约 0.6–1.5 s

- **严重度**：high
- **台账**：F5B-06（CONFIRMED，high，regression_from_fix）
- **来源与类别**：regression_from_fix（EF-7/EF-9 整改，EF-9 因此判为 WORSE）；efficiency
- **位置**：kvcat gc.rs:179-204、267-302、357-363；kvcat state.rs:533-539、639、676、705、792；engine kvcat_client.rs:26；put.rs:52-80
- **核实结论**：
  - **每个 tick 都做的全表扫描**：gc.rs:179-204 位于 :237 的 usage 判断之前，所以每个 tick（5 s）无论 usage 多少，都会在 namespaces 读锁下，对每个 Present 对象执行一次 `st.child_count.get(k)`。这一次查找包括：对 67 B 的键做 SipHash、读取键所在的堆内存、访问 child_count 的控制字节与桶，约 2–4 次随机访存。每个叶子还要克隆 ns 与 key 两个 String。第一轮同一位置（old: gc.rs:49-62）只累加 len。
  - **其他持锁操作**：
    - 新增：gc.rs:267-275 在写锁下对 claims、child_count、frontier 做全表 retain。
    - 仍在：:277-302 在写锁下扫描到期项；:357-363 在读锁下两遍计数。
  - **为什么会挡住所有请求**：Rust std 的 futex RwLock 写者优先。扫描期间只要有 claim/publish/report/register 这类写者在排队，后来的读者也会被挡住。
- **证据**：gc.rs:180 `let map = state.namespaces.read().unwrap();`；:187 `if st.child_count.get(k).copied().unwrap_or(0) == 0 {`；:188-194 `candidates.push(Cand { ns: ns.clone(), key: k.clone(), ..})`；:237 才判断 `if usage > state.cfg.hw`。持写锁的请求：state.rs:639（claim）、:676（publish）、:705（report）、:792（register）。
- **影响**（估算，需实测）：
  - N=500–620 万时，顺序扫描本身约 70–150 ms；加上每个对象 100–250 ns 的随机访存与哈希，这次扫描约 0.6–1.5 s。每个 tick 的总持锁时间约 0.85–2 s，占时间的 17–40%。
  - 最长的一次连续停顿，从第一轮的约 0.1–0.2 s 增加到 0.6–1.5 s。即使按每个对象 50 ns 的乐观值算，也有 0.3 s，已经超过引擎的 200 ms 超时。
  - 落在停顿窗口内的请求超时比例约为 (S−0.2)/5≈8–26%（S 为一次停顿的秒数），后果包括：
    - claim 超时的 PUT 作业被整批丢弃，并计为 store 失败（R2-11）；
    - 心跳失败，退回静态份额；
    - delta 失败，使 catalog_down_start 来回抖动；
    - fenced 切换失败（R2-02）。
  - 这项代价与 usage 无关，是常态。
- **修复**：
  - 增量维护 present/tomb 计数、total_len、tomb_phys 和叶子集合（在 child_count 变化时更新），让统计变成 O(1)。
  - 只在 usage>hw 时，基于叶子索引做淘汰；可与 R2-04 的叶子堆合在一起实现。
  - retain 与到期删除改用按到期时间排序的索引，或分批持锁。
  - 长时间的计算放到 spawn_blocking 中，并分批释放锁。
  - 按 ns 分锁。
  - 实测：灌入 500–600 万对象，测量 gc_tick 各段的持锁时间，以及同期 claim、delta、heartbeat 的 p99。
- **核实依据**：核验者确认，并独立估算每个对象约 150–250 ns。

##### R2-21 GC 在单个 tick 内批量墓碑，每个对象一条 delta，一次就远超 8000 条日志：每轮 GC 全舰队同时 410，回退到 S3 旧快照后继续 410，并触发 kvcat 快照重建风暴

- **严重度**：high
- **台账**：F5B-07（CONFIRMED，high，regression_from_fix）
- **来源与类别**：regression_from_fix（EF-7 与 EF-8 的整改叠加）；efficiency
- **位置**：kvcat gc.rs:237-264、309-341；kvcat state.rs:179-197、231、239、541-589、591-601；kvcat main.rs:121-135；kvcat api.rs:105-114；engine lib.rs:199-208、646-662
- **核实结论**：
  - **日志被冲掉**：单个 tick 在一次写锁内墓碑 min(L, need) 个对象，每个对象追加一条 remove delta；purge 时每个对象又各追加一条冗余的 remove（墓碑时已经下发过）。只要一次超过 8000 条，所有实例的下一次 delta 请求都会收到 410（判定条件是 since < oldest−1）。
  - **410 之后的循环**：
    - 引擎回退到最多 300 s 前的 S3 快照，apply_snapshot 把 seq 设为快照的 seq，于是下一次 delta 继续 410。
    - 每秒都会触发一次 kvcat 全量重建：在持续 publish 的情况下，/snapshot 每次都在请求内全量重建快照；处理器同步执行，客户端超时也不会取消服务端的工作。
- **证据**：
  - state.rs:193-195 `while self.log.len() > 8000 { self.log.pop_front(); }`
  - state.rs:231 tombstone 时追加 remove；:239 purge 时再追加一次
  - state.rs:596 `since < oldest.saturating_sub(1)` → 410
  - gc.rs:244-263 在单次写锁内连续 tombstone
  - lib.rs:646-648 收到 410 → `fetch_snapshot(.., true)`；lib.rs:208 `seq = snap.seq`
  - main.rs:125 每 300 s 持久化一次；state.rs:547、:576
- **影响**：
  - 每轮 GC（稳态下周期性发生）都会让全部实例同时进入最长约 300 s 的 410 循环，期间：
    - 每个实例每秒请求一次 /snapshot，每次都在 kvcat 上触发一次全量重建。450–550 万键时一次约 2–5 s CPU，其中 clone+sort 在读锁内。
    - 并发重建的数量受 tokio 工作线程数限制；工作线程被占满之后，claim、publish、heartbeat 全部超时，claim 失败的写入被丢弃。
    - 每个并发重建约占 0.6–0.8 GB 临时内存（估算），而 kvcat 与 RustFS 部署在同一台机器上。
    - 每个实例每秒还要下载一次约 20–35 MB 的 S3 快照。
  - 期间实例的视图停留在 GC 之前：已墓碑的对象仍判为 HIT（宽限期内 GET 能成功，而且访问上报会延长宽限期），新发布的对象则看不到。
  - purge 阶段如果删除速率超过约 8000 个/s，会再触发一轮。
- **修复**：
  - GC 的墓碑合并为一条 Delta；或者日志改为按时间保留，至少覆盖一个持久化周期，并分页下发。
  - purge 不再追加 delta。
  - 每轮 GC 之后立即重建并持久化一份带 seq 的 S3 快照。
  - 引擎对连续的 410 做指数退避并告警。
  - kvcat 在后台按 seq 增量维护快照，请求时直接返回最近一次的结果（EF-8）。
  - 让 delta_log_capacity 真正生效（R2-27）。
- **核实依据**：核验者确认。

##### R2-22 读完成时延的统计口径失真：排队时间不计入（本轮引入），且被截止期截断（既有）；γ 自调节恒不触发，request_seconds 看不到队头阻塞

- **严重度**：low
- **台账**：F3-M-1（CONFIRMED，low，preexisting_missed，核验者新发现，经辩论）、F1-M-1（PARTIAL，low，regression_from_fix，核验者新发现，经辩论）
- **来源与类别**：γ 环失效是第一轮遗漏的既有问题；排队时间不计入是本轮派发队列引入的。仲裁认为两者应合并。类别为 efficiency / correctness。
- **位置**：policies.py:48-57、100-116；vllm_tier.py:240-241、301-307；get.rs:206-239；put.rs:32、322；lib.rs:84、971、999-1005；metrics.py:31；deploy/vllm/llama31-70b.json:60-62
- **核实结论**：
  - **(1) γ 自调节在结构上几乎不会触发**：
    - γ 每 300 s 调整一次：比较 p99(实际秒数) 与 p99(t_rec)，前者超过后者 1.1 倍时，γ 乘以 0.9。
    - 样本与截止期用的是同一组 (L, c)，模板中 β=1、γ=1.2。run_get_job 的所有等待都受 job.deadline 约束，所以每个样本都满足 actual ≤ max(0.3 s, t_rec)+δ，其中 δ 是同一批对象的校验与拷贝时间，约 10–30 ms。
    - 由单调性可得 p99(actual) ≤ max(0.3, p99(t_rec))+δ。只要 p99(t_rec) ≥ 10δ（δ=30 ms 时约为 0.3 s，对应约 5.65K token），触发条件就不可能成立。γ 又只减不增，因此永远停在 1.2。
    - 实际上，8B 模板在 N_active=8 时被准入的加载都在 64.5K token 以上（t_rec>5 s），γ 环始终不会触发。
    - load_deadline_total 定义了，但从来没有递增过。
  - **(2) 排队时间不计入**（F1-M-1，仲裁限定了范围）：
    - 本轮的派发队列使 CompletionData.seconds 从派发时起算，不含排队时间；在队列中已过期的作业，记为约 0 s。
    - 结果是 kvs3 自己的 request_seconds{op=get,put} 低估端到端时延，看不到队头阻塞。
    - vLLM 自己的 PROMOTION_LATENCY 与背压 EMA 都从 submit_time 起算，不受影响，不构成契约问题。
    - 原文「γ 因此看不到排队，反而放大 F1-01」不能归因于这一点：即使改为从提交时起算，样本仍被截止期截断在 deadline+δ 以内。
- **证据**：
  - policies.py:56 `d = max(floor_s, min(cap_s, rp.deadline_beta * trec))`
  - policies.py:111-115 `if trec > 0 and actual > 1.1 * trec: self.gamma = max(0.8, self.gamma * 0.9)`
  - get.rs:209 `let start = Instant::now();`；:236 `seconds: start.elapsed().as_secs_f64(),`
  - old: lib.rs:835-838 提交即 spawn
  - vllm-0.35.0 tiering/metrics.py:261-277 的 PROMOTION_LATENCY 包含排队时间
- **影响**：
  - γ 是读准入唯一的闭环修正，现在实际恒为 1.2，大于 β。结果是：自估完成时间落在 1.0–1.2×t_rec 之间的加载始终会被准入，然后在截止期被截断；过载或队头阻塞（R2-18）时，准入也不会自动收紧。
  - kvs3 自身的时延指标失真，运维只能改看 vLLM 的 promotion latency。
- **修复**：
  - 观测「提交→完成」的总时延：GetJob.submitted 已经存在，PutJob 需要增加 submitted。
  - 被截止期截断的作业计为超时事件，或按已完成的比例外推实际耗时。
  - 比较逐样本比值 actual/t_rec 的 p99，或按长度分桶比较，而不是分别取两个分布的 p99 再比。
  - 允许 γ 在健康时回升。
  - 递增 load_deadline_total，并区分「在队列中过期」与「在传输中超时」。
  - request_seconds 记录排队加执行的总时长，并单独导出排队时长；JobResult.transfer_time 仍只报执行时长。
- **核实依据**：两条都是核验者的新发现。F3-M-1 经辩护方逐项复核，仲裁确认；F1-M-1 仲裁判为 PARTIAL，并建议并入 F3-M-1。

##### R2-23 确定性的单键失败既没有本地冷却，也没有升级通道：Parent 不匹配、以及永久返回 503 SlowDownRead 的对象，会被每个请求反复读取

- **严重度**：low
- **台账**：F5A-04（CONFIRMED，low，new_code）
- **来源与类别**：Parent 不匹配返回 FAIL_LOCAL 是本轮的新代码（C-14 整改）；5xx 只 record_error、不做冷却，在第一轮就是如此。类别为 efficiency。
- **位置**：get.rs:159-166、179-185；presence.rs:69-109；vllm_tier.py:282-300
- **核实结论**：
  - Parent 不匹配返回 FAIL_LOCAL，既不标 absent，也不上报；5xx 走 record_error + FAIL_TRANSIENT。唯一按键生效的负缓存只有 absent。
  - RustFS 1.1.0 对 PartMissingOrCorrupt、ErasureReadQuorum、InsufficientReadQuorum 返回 SlowDownRead（503）。
  - Python 只按 c.ok 区分成功与失败，不使用 failures。
  - 在 vLLM 0.35.0 中，读写两侧都按 `_offload_key_positions` 排序来推导 parent，因此 Parent 不匹配很少见。
- **证据**：get.rs:181-185 `VerifyReason::Parent => { … return FAIL_LOCAL; }`；get.rs:159-163 `if resp.status >= 500 || resp.status == 408 || resp.status == 429 { return FAIL_TRANSIENT; }`；rustfs-1.1.0 rustfs/src/error.rs:143、159-164；rustfs/src/storage/sse.rs:558-563；presence.rs:95-98
- **影响**：
  - Parent 不匹配（sliding_groups 或 prefix_keys 在不同版本、不同配置之间不一致时出现）：每次访问都整对象下载 16–20 MiB 后丢弃，熔断和 absent 都拦不住。
  - 永久 503：每次访问都记一次读熔断错误，并在此处截断前缀。多盘故障导致一批对象永久不可读时，涉及这些对象的前缀会全部失效，直到被 LRU 淘汰。
- **修复**：
  - 增加一个独立于 absent、也不上报的按键失败冷却：Parent 不匹配、403、SlowDownRead 记 60–600 s。
  - 同一个键在跨越 ≥N 分钟的时间内多次出现 SlowDownRead 或 403 后，以 suspect 原因上报，由 kvcat 复核。
  - Python 侧根据 Completion.failures 按类别输出指标。
- **核实依据**：核验者确认，并细分了问题的来源。

#### 3.1.4 安全

##### R2-24 admin token 可以不配置，并静默回退为 data token，与整改设计「必配」不符；kvcat 配置中的未知键被静默忽略

- **严重度**：medium
- **台账**：F6-03（CONFIRMED，medium，new_code）
- **来源与类别**：new_code（SE-1 整改）；security
- **位置**：kvcat api.rs:83-91、238、251、261；kvcat config.rs:55-57、167-180；docs/config-reference.md:258-261；dev-docs/vLLM-KV-FINAL_PLAN.md:1110；dev-docs/kvs3-dev-plan.md:2065；engine config.rs:6-7、138-143；kvcat main.rs:189-203
- **核实结论**：
  - **回退逻辑**：check_admin_auth 取 `admin_token.or(auth_token)`，validate 只要求配置 data token。
  - **拼错不报错**：Config 标了 `#[serde(default)]`，没有 deny_unknown_fields，所以拼错的 `admin_token_flie` 会被静默忽略。
  - **结果**：admin_token_file 没配或拼错时，retire、epoch bump、flags 三个接口都接受 data token。data token 分发在每台 GPU 主机上，并且每秒至少两次（delta、heartbeat）经明文 HTTP 发送。
  - **与设计不符**：两份整改设计都写明 admin token 必配，但代码与 config-reference.md:260 都把它当作可选。
  - **另外**：insecure=true 且没有配置任何 token 时，admin 路由同样完全放开（SE-1 的核验补充）。
- **证据**：
  - api.rs:84-89 `let expected = st.state.cfg.admin_token.as_deref().or(st.state.cfg.auth_token.as_deref());`
  - config.rs:167-176 只检查 auth_token 与 auth_token_file
  - config-reference.md:260「未配置时复用数据 token」
  - FINAL_PLAN:1110「kvcat auth_token_file/admin_token_file 必配（insecure 仅测试）」
  - engine config.rs:6-7 `DELTA_POLL_MS: u64 = 1000; HEARTBEAT_MS: u64 = 1000;`
- **影响**：
  - 只要省略或拼错 admin_token_file，以下两类人就能执行破坏性的 admin 操作：任意一台被攻破的 GPU 主机；能在 GPU↔kvcat 网络上被动抓包的人。可执行的操作包括：
    - POST /v1/admin/ns/<ns>/retire 墓碑整个命名空间，宽限期过后由 GC 物理删除，即第一轮 SE-1 描述的批量删除后果；
    - bump epoch，让 fenced 实例切换命名空间；
    - 关闭实例的读写。
  - 模板 kvcat.toml:6-8 已经配置了 admin_token_file，所以只有在配置出错时才会发生。
- **修复**：
  - 非 insecure 时，validate 要求 admin_token(_file) 必须存在，且与 data token 不同。
  - Config 加上 `#[serde(deny_unknown_fields)]`。
  - admin 路由改为监听在 127.0.0.1 的独立端口，或增加来源 IP 白名单。
  - 长期为 kvcat 加上 TLS/mTLS，与 I-7 一并考虑。
- **核实依据**：核验者确认。

##### R2-25 GET 在读 body 之前不按 row_bytes 校验 Content-Length；预分配完全信任响应头，最多预留 1 GiB

- **严重度**：low（评审原定 medium，核验者、辩护方、仲裁一致改为 low）
- **台账**：F1-03（PARTIAL，low，经辩论）
- **来源与类别**：台账记为 regression_from_fix。仲裁裁定主体是 ZC-2（部分修复）与 SE-3 第 4 点（已延后）的残留，只有「1 GiB 虚拟预留」是本轮新增的行为。类别为 safety。
- **位置**：http1.rs:252-291；get.rs:109-112；verify.rs:54-60
- **核实结论**（仲裁）：
  - **既有问题**：read_response 被所有 S3 与 kvcat 响应共用。它先把响应头声明的全部字节读完，verify_get 之后才判断长度是否等于 row_bytes。这不是本轮引入的：第一轮 SE-3 第 4 点和附录 F5-M-7 已经记录过；ZC-2 修复建议中「先校验 expected<=row_bytes」也没有落实；FINAL_PLAN:1111 把它列为后续项。
  - **本轮唯一新增的行为**：按响应头一次性预留 min(CL, 1 GiB)。
    - 正常对象（CL=row_bytes）只分配一次，这是改进。
    - CL 异常时，每个在途 GET 立刻占用最多 1 GiB 虚拟内存。默认 overcommit 下这不会增加 RSS；只有 vm.overcommit_memory=2 或设置了 RLIMIT_AS 时，32 个在途 GET 才可能耗尽提交额度，分配失败即 abort。
  - **常驻内存的暴露面与第一轮相同**：单实例最坏约 11.5 GB/s×5 s≈57.5 GB。
  - **触发条件**：ns 内出现了大小不对的对象。ns 字段包含 worker_kv_bytes_per_block，合法的写入者总是写 row_bytes，因此只有持有写凭证者恶意写入，或者存储端故障，才会触发。
- **证据**：http1.rs:269 `body = Vec::with_capacity(expected.min(1 << 30));`；:276-290 循环读到 remaining==0；get.rs:111-112 `s3.get(&inner.cfg.bucket, &obj_key)` 不带 row_bytes；verify.rs:58-60 `if content_length != row_bytes { return Err(VerifyReason::Len); }`；old: http1.rs:257 `let mut body = Vec::new();`
- **影响**：同上。kvcat 快照、LIST 等经过 read_response 的响应，也同样按响应头预留内存。
- **修复**：
  - 为 GET 增加带期望长度的接口，如 get_with_limit(bucket, key, row_bytes)：解析完响应头后，若 status==200 且 CL!=row_bytes，立即返回 Len 错误并丢弃这条连接。
  - GET 的预分配上限取 row_bytes。
  - kvcat 快照、LIST 等其他调用各自设上限（如 64 MiB），或改为流式解析。
  - 与 ZC-1 的 read_head + 直写槽位一起实现。
- **核实依据**：评审原定 medium；核验者与辩护方都同意改为 PARTIAL/low；仲裁确认。

#### 3.1.5 文档与配置

##### R2-26 鉴权、IAM 与调度变更之后，文档与整改条款没有同步：按文档配置的最小 kvcat 无法启动、健康检查返回 401、Docker 手册不发放 kvcat.token、实例 IAM 的描述缺少 ListBucket 导致熔断永不闭合、整改条款与代码不符

- **严重度**：low
- **台账**：F6-06（PARTIAL，low，经辩论）、F6-M-2（CONFIRMED，low，核验者新发现，经辩论）、F7-06（CONFIRMED，low）、F5A-M-3（CONFIRMED，low，核验者新发现，经辩论）、F3-5（CONFIRMED，low，new_code）
- **来源与类别**：regression_from_fix（文档没有随整改同步）/ new_code；docs
- **位置**：
  - docs/install-deploy.md:29、36、142-166、214-220、235、248-251、324、365、383
  - docs/config-reference.md:65、147-148、150-236、246、260、263、266、276-288
  - deploy/README.md:11-12、19、36；deploy/docker/README.md:46-54；deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:25-27
  - docs/protocol.md:3-12；docs/ops-runbook.md:6-8、12-13；deploy/kvcat/kvcat.toml:3-5
  - dev-docs/kvs3-dev-plan.md:2060；dev-docs/vLLM-KV-FINAL_PLAN.md:1106、1109-1110
  - crates/kvs3-engine/src/get.rs:55-93；python/kvs3/config.py:354、366
- **核实结论**（逐条核对）：
  1. install-deploy.md:147-164 给出的「最少需要」的 kvcat.toml 既没有 auth_token_file，也没有 insecure，新的 validate 会以 "auth_token or auth_token_file is required" 拒绝启动。同一文件 :142-143 的速查部分已写明 token 要求。
  2. install-deploy.md:29 与 config-reference.md:246 仍写默认监听 0.0.0.0:7070，代码的默认值已经改为 127.0.0.1:7070。
  3. install-deploy.md:324 对 snapshot 的 curl 不带 Bearer，会返回 401，`-f` 使健康检查失败。healthz 与 metrics 不需要鉴权，不受影响。
  4. config-reference.md:150-234 的完整示例里没有 catalog_token_file 与 catalog_meta_bucket；:276 的校验说明和 :279-288 的接口列表都没提鉴权，也没有 /v1/epoch、/claim/release。protocol.md:3-12 同样缺这些内容。
  5. Docker 手册只安装了 creds.json，而模板引用了 /etc/kvs3/kvcat.token。失败发生在 configure generate：
     - credentials 被判定为 full，于是 lint 对 catalog_token_file 做 stat，失败；
     - configure 以 status=invalid 返回 1，vllm-config.json 根本生成不出来；
     - configure 也没有提供覆盖 catalog_token_file 的选项；
     - 只有没安装 creds.json 时，才会走到 kvs3-serve:25-26 的 lint 失败。
  6. （F5A-M-3）deploy/README.md:19 与 install-deploy.md:235 仍写实例账号只有「kv/* GET/PUT，_ns/* 与 kvcat-meta/* GET」，而 instance-policy.json 已加入带条件的 ListBucket 和 `_ns/*` PutObject。照文字建账号的后果：
     - LIST 熔断探针恒为 403，读写熔断一旦打开就永不闭合，第一轮 C-6 的后果重现；
     - 缺少 `_ns/*` PutObject，S3 注册回退也会失败；
     - 此外，ops-runbook.md:7-8 仍写 HEAD `_ns/<ns>.json` 探针。
  7. kvcat.toml:3 的注释写了 0600，但 :4-5 的 `openssl rand -hex 32 > …` 在默认 umask 022 下生成的是 0644 文件，会被 kvcat config.rs:214-215 拒绝。
  8. （F6-M-2）
     - install-deploy.md:36 仍写 requires-python >=3.10，而 pyproject.toml:9 已改为 >=3.12。
     - :383 仍写重启对账「包括历史墓碑对象」。reconcile.rs:91-99 已经跳过 Tomb，这也与 ops-runbook.md:34-36 矛盾。
     - install-deploy.md:365 的 flags 示例和 ops-runbook.md:12-13 的 retire 示例都不带 admin Bearer，照做会返回 401。
  9. （F7-06、F3-5）
     - dev-plan:2060 称 GET「先预算后许可」，代码仍先取 get_sem、再等 Q_max（get.rs:58、64-93）。模板配置下 get_sem 不会争用，没有运行期影响，但会误导后续的调度改造。
     - FINAL_PLAN:1106 对 L5 的描述与实际行为（R2-33）不符；FINAL_PLAN:1109-1110 把 allow_unclaimed_writes 写成了可配置项（R2-15）。
     - deploy/README.md:12 仍写 `rustfs /mnt`。
     - config.py:354、366 的报错文案仍写 http(s)://，而 config-reference.md:65 已写明只支持 http://。
- **影响**：
  - 按文档操作，会在 kvcat 启动、健康检查、Docker 的 configure 与 serve 预检这几处可见地失败。
  - 照文字建 IAM，会让熔断永不恢复，冷层在整个进程生命周期内停用。
  - 整改条款与代码不符，会让后续评审误以为相关问题已经修复。
  - 以上都不会静默损坏数据。
- **修复**：
  - 最小 kvcat.toml 补上 auth_token_file 与 admin_token_file。
  - 默认端口改写为 127.0.0.1，并注明多机部署需要显式配置 0.0.0.0。
  - 健康检查与所有 admin 示例都加上 Bearer 头。
  - config-reference 与 protocol.md 补充 catalog_token_file、catalog_meta_bucket、鉴权要求、/v1/epoch、/claim/release。
  - Docker 手册增加 `install -m 0600 kvcat.token`；configure 增加 catalog_token_file 与 catalog_meta_bucket 的覆盖参数。
  - README 与 install-deploy 按 instance-policy.json 如实描述实例权限，包括 ListBucket，以及 `_ns/*` 写权限的跨桶影响；runbook 改为描述 LIST 探针。
  - 生成 token 之前先 `umask 077`。
  - 修正 dev-plan:2060、FINAL_PLAN:1106 与 1109-1110；同步 requires-python 与对账语义的描述。
  - 启动时做一次 LIST 自检，返回 403 时打印明确的告警并导出指标。
- **核实依据**：F7-06、F3-5 由核验者确认；F6-06 经辩论，仲裁判为 PARTIAL，有三处更正；F6-M-2、F5A-M-3 是核验者的新发现，经辩论，仲裁确认。

##### R2-27 新增的配置项与实现不符：delta_log_capacity 完全没有被使用（日志上限硬编码为 8000）；s3_timeout_ms 文档称用于删除与持久化，实际只用于复核

- **严重度**：low
- **台账**：F5B-13（CONFIRMED，low，new_code）
- **来源与类别**：new_code；docs / 配置
- **位置**：kvcat config.rs:39-44、86-89；kvcat state.rs:193；kvcat gc.rs:70、315；kvcat snapshot.rs:19-27；docs/config-reference.md:263、266
- **核实结论与证据**：
  - 在代码中搜索 delta_log_capacity，只命中 config.rs:42-44、88-89、128 这几处定义与默认值；state.rs:193 写死了 `while self.log.len() > 8000`。
  - s3_timeout_ms 在 kvs3-kvcat/src 中只在 config.rs 和 gc.rs:70 出现：`let timeout_ms = state.cfg.s3_timeout_ms.max(200);`。gc.rs:315 的 `store.delete_objects(&bucket, &keys).await` 和 snapshot.rs:19-27 都没有超时。
  - 文档与此不符：config-reference.md:263 写的是「kvcat S3 调用（删除/校验/持久化）超时」，:266 写的是「增量日志条数上限」。
- **影响**：
  - 调大 delta_log_capacity 来缓解 410 风暴（R2-21、EF-8）不会生效。
  - 运维以为删除与持久化有 10 s 超时，实际上 RustFS 挂起时，GC 删除和持久化会无限等待（C-9 残留）。
- **修复**：append_delta 改用 cfg.delta_log_capacity；kvcat 的所有 S3 调用统一套用 s3_timeout_ms，并带退避重试；文档与实现同步。
- **核实依据**：核验者确认。

### 3.2 第一轮遗漏与残留问题

#### 3.2.1 正确性

##### R2-28 drain_fenced 是粘滞标志：与换权重无关的 drain 也会把它置位并一直保留，之后任意一次 bump 都会被立即采纳，即使实例仍在用旧权重服务

- **严重度**：critical
- **台账**：F5B-03（CONFIRMED，critical，residual）
- **来源与类别**：residual（C-3 整改的残留）；correctness
- **位置**：
  - crates/kvs3-engine/src/lib.rs:1618-1622、727-768、753-754
  - python/kvs3/vllm_tier.py:338-345
  - vllm-0.35.0 vllm/v1/kv_offload/tiering/manager.py:1293-1317
  - vllm-0.35.0 vllm/v1/engine/core.py:1011-1027、1054-1058、1127-1131
- **核实结论**：
  - 标志的生命周期：
    - drain_fenced 只由 fence() 置位，只在切换成功时清零；lib.rs:754 是唯一的清零点。
    - 采纳新 epoch 的条件不区分 drain 发生在 bump 之前还是之后。
  - 与换权重无关的 drain 也会触发 fence：
    - 在 fenced 配置下，vllm_tier.py:344-345 每次 drain_jobs 都会调用 fence()。
    - vLLM 的 reset_cache 在 sleep、权重更新、resume 时都会调用 drain_jobs。
    - core.py 中的以下路径都会触发 reset_cache：`_reset_caches(reset_connector=True)`、`pause_scheduler(clear_cache=True, reset_connector=True)`、level≥1 的 sleep（reset_connector 默认为 True）。
  - 后果：经历过一次与换权重无关的 drain 之后（sleep level≥1、pause(clear_cache)、release_kv_cache_memory、显式 reset_connector），实例处于 fenced+drain_fenced 状态。下一次 bump 时，它会在约 1 s 内切到新 ns 并解除栅栏，即使它仍在用旧权重。
  - 修复本身是打算支持滚动顺序的：lib.rs:763-766 的日志「epoch … available but local instance not drained … staying fenced」说明，整改意在支持「先 bump、再逐台 drain 换权重」的滚动顺序。粘滞标志恰好破坏了这一顺序下的保证。
- **证据**：
  - lib.rs:1618-1621 `fn fence(&self) { let mut c = …; c.fenced = true; c.drain_fenced = true; }`
  - lib.rs:732-733 `if r.epoch > local { if drain_fenced && currently_fenced {`
  - lib.rs:753-754 是唯一的清零点
  - vLLM manager.py:1296 reset_cache 的注释「Called during sleep, weight update, or resume」，:1317 `tier.drain_jobs()`
  - api_router.py:31 默认 `reset_connector=True`
- **影响**：
  - 触发条件：一台实例在上次 epoch 切换之后，经历过一次 sleep、带 clear_cache 的 pause，或 reset_prefix_cache(reset_connector=True)，且这次操作没有换权重。运维随后按「先 bump、再逐台换权重」做滚动更新。
  - 这台实例会在 bump 后约 1 s 内切到新 ns，并且：
    - 带着旧权重读取其他实例写入的新权重 KV，推理输出被污染；
    - 把旧权重算出的 KV 写进新 ns，污染全舰队；
    - 整个过程没有任何校验信号。
  - 不受影响：colocated RL（sleep → 同步权重 → bump，期间不对外服务）。
  - 受影响：在线服务的错峰更新、金丝雀发布、部分实例更新失败。
- **修复**：
  - 最小修复：fence 时记录当时观察到的全局 epoch（或一个单调递增的 drain 序号），只有在观察到新 epoch 之后发生的 drain，才允许采纳该 epoch。
  - 更稳妥的方案：由权重加载方显式声明版本。
    - Engine 增加 set_weights_version(v)，或 fence(expected_epoch)。
    - ns 字段改用权重版本或权重指纹，而不是 kvcat 的计数器；kvcat 只负责发布与校验。
    - PUT 时写入 kv-weights-epoch 头，GET 时校验（第一轮 C-3 修复建议第 5 点）。
- **核实依据**：核验者确认。

##### R2-29 多模型共用 kvcat-meta 时，每个 kvcat 都会加载所有模型的命名空间状态、对其做 GC，并每 5 min 用陈旧或空的副本覆盖写回对方的 state/snap 文件

- **严重度**：high（评审原定 critical，仲裁定为 high）
- **台账**：F5B-10（PARTIAL，high，经辩论）
- **来源与类别**：preexisting_missed（snapshot.rs，以及 reconcile_all 并入持久化 ns 的逻辑，都与第一轮相同）；correctness
- **位置**：
  - kvcat snapshot.rs:59-71、88-123、126-139
  - kvcat reconcile.rs:73、91-99、255-262
  - kvcat gc.rs:179-264、277-341
  - kvcat main.rs:111-120、121-135、173-184、189、196-202
  - kvcat state.rs:644-667
  - engine lib.rs:396-412、643、646-650
  - deploy/rustfs/bucket-init.sh:25、33；docs/install-deploy.md:150-153
- **核实结论**（仲裁）：

  前提是多个 kvcat 共用同一个 kvcat_meta_bucket。交付物默认就是这样：bucket-init.sh:33、kvcat-policy.json:31-42、instance-policy.json:38-46、kvcat.toml:11，以及引擎默认的 catalog_meta_bucket，都只出现字面量 kvcat-meta。这与 docs/model-adaptation.md:78 的「每模型独立」相悖，而代码没有任何检测。在这一前提下，会出现以下五种后果。

  1. **装入他人状态，并产生空副本**：
     - list_persisted_namespaces 列出 `kvcat-meta/` 下的全部 ns，不区分桶或模型；load_all_persisted 把它们全部装入。
     - reconcile_all 在启动时执行一次，之后每小时一次。它对 meta 桶里列出的每个 ns 调 reconcile_ns，而 reconcile_ns 的第一行 ensure_ns 即使在本桶 LIST 为空时，也会建立一个空的 NsState。代码中没有任何删除 ns 条目的路径。
     - 因此，他人在本 kvcat 启动之后新建的 ns，最迟约 1 h 后会在本 kvcat 中变成一个空副本。
  2. **覆盖写回**：
     - persist_all 每 300 s 把内存中的全部 ns（包括陈旧副本和空副本）写到 `kvcat-meta/<ns>/state-latest.zst` 和 snap-latest，覆盖拥有方的文件。
     - 拥有方 B 重启时，加载的是最后一个写入者的版本：两个 kvcat 且 B 只是短暂重启时，约有 1/2 的概率是他人的版本；N 个 kvcat 时约为 (N−1)/N；B 停机超过 300 s 时则必然是他人的版本。
     - 结果：
       - 目录变为空或陈旧。重启后拉快照的实例几乎全部 MISS；运行中的实例靠旧过滤器仍能命中。
       - claim 对未知的键返回 granted，实例会重写已经存在的对象。
       - 逐键串行 HEAD 收编需要数小时，收编对象的 t_access 被记为当前时间。
       - 原有的 t_access、hits、墓碑和 descriptor 全部丢失。
  3. **GC 删不到实处**：
     - GC 的候选包含他人的副本（t_access 陈旧，排在最前），但 DeleteObjects 只发往本 kvcat 的 s3_bucket。
     - RustFS 把不存在的键报为 Deleted，kvcat 照常 purge，空间并没有释放，只是稀释或推迟了本 kvcat 自身的淘汰。
     - 评审所说的「一路推高到 ew、使全舰队停写」不成立。
  4. **真实删除有效对象**（依赖时序，概率较小）：
     - A 写回的 B 副本里，可能包含 A 刚墓碑、还没 purge 的条目。
     - 如果 B 恰好在这份文件最新时重启：B 的 GC 循环先于 bind 启动，第一个 tick 就会对 B 的桶删除宽限已过的墓碑（reconcile 不收编墓碑），真实删除 B 的有效对象。
     - 删除量上限约为 A 一次触发中落在 B 副本上的墓碑数；短链负载时可达一整轮，约 58.6–73.2 万个对象。
  5. **实例拿到他人写的快照**：B 的实例在 kvcat 快照 200 ms 内没有返回时，会回退读取 S3 上的 snap-latest，可能拿到他人写的快照：
     - 空快照（seq=0）会反复触发 410；
     - 非空的陈旧快照，如果 seq ≥ B 当前 delta 日志中最早的 seq−1，就不会再触发 410，错误的视图会一直保留下去。
- **证据**：
  - snapshot.rs:98 `Some("kvcat-meta/")`；:108-112 去掉后缀后剩下的部分即 ns；:133-134 `state.namespaces.write().unwrap().insert(ns, ns_state)`；:60-68 遍历全部 ns 做持久化
  - reconcile.rs:73 `state.ensure_ns(ns)`；:255-262 并入持久化的 ns
  - gc.rs:181-182 遍历所有 ns；:308-315 `let bucket = state.cfg.s3_bucket.clone(); … store.delete_objects(&bucket, &keys)`
  - rustfs-1.1.0 delete.rs:483-487、651-656
- **影响**：
  - 确定性的后果：kvcat 重启后，整个 ns 的目录被他人的副本替换，导致大面积 MISS、重复写入，以及长达数小时的对账。
  - 真实删除有效缓存、以及持久的错误视图，则依赖时序。
  - 严重度：评审主张 critical；核验者推翻了「推高到 ew」这一点；辩护方补充了空副本这条路径；仲裁最终定为 high。
- **修复**：
  - meta 键按数据桶或 kvcat 分区，例如 `kvcat-meta/<s3_bucket>/<ns>/…`；`_epoch.json` 一并分区（见 R2-01）。
  - state 文件内写入 s3_bucket 与 kvcat 标识，加载时只接受本桶的状态。
  - reconcile_all 不再为他人的 ns 调用 ensure_ns；persist_all 只写本 kvcat 注册过的 ns。
  - 写回之前用 ETag 条件 PUT，或先核对拥有者。
  - 启动时若在共享前缀下发现他人的 ns，告警并拒绝启动。
  - 同步修改 IAM、bucket-init 与模板；增加两个 kvcat 共用 meta 桶的集成测试。
- **核实依据**：经辩论，仲裁判为 PARTIAL，严重度定为 high。

##### R2-30 kvcat 启动时，持久化状态的 LIST、GET 或解码一旦出错，就被静默当作「没有状态」：相关 ns 以空目录上线，5 min 后残缺状态被覆盖写回，持久化的目录永久丢失

- **严重度**：medium
- **台账**：F5B-12（CONFIRMED，medium）、F7-M-02（CONFIRMED，medium，核验者新发现，经辩论）
- **来源与类别**：preexisting_missed（snapshot.rs 与第一轮逐字相同）；correctness
- **位置**：kvcat snapshot.rs:59-71、73-86、88-123、125-139；kvcat main.rs:100-101、121-135；kvcat state.rs:533-539、541-566、630-669；kvcat reconcile.rs:73、87-104
- **核实结论**：
  - **出错被当成「没有状态」**：
    - list_persisted_namespaces 遇到任何 LIST 传输错误或非 200 响应，就 break，只返回已经收集到的那几页。
    - load_state 遇到 GET 错误、非 200、zstd 解压失败或 JSON 解析失败，一律返回 None，对应的 ns 被静默跳过。
    - main.rs 只打印加载成功的数量。
  - **哪些情况挡得住、哪些挡不住**：load_epoch 失败会让进程退出，所以 RustFS 完全不可达的情形能被挡住。但单次 503、分页中途失败、大状态对象下载中途中断，都挡不住。http1 只有 10 s 连接超时、没有响应体上限，大对象本身不会确定性地失败，需要瞬时错误才会触发。
  - **之后会发生什么**：
    - 受影响的 ns 随后会被实例的请求（各接口都会先 ensure_ns）或启动对账建成空的 NsState。
    - 重启后拉快照的实例几乎全部 MISS。
    - claim 对未知的键返回 granted，实例会重写已经存在的对象。
    - 对账逐键串行 HEAD，600 万对象需要数小时。
    - 约 300 s 后，persist_all 把残缺状态写回 state-latest.zst 和 snap-latest，墓碑、t_access、hits 与 descriptor 永久丢失。class 会在收编时从对象头 kv-class 恢复，但收编对象的 t_access 被记为当前时间。
  - **与 R2-14 的关系**：如果按 R2-14 只给 load_epoch 加重试，那么 RustFS 尚未就绪时，main.rs:100 的 LIST 已经静默失败；epoch 重试成功之后，kvcat 必然以空状态上线。
- **证据**：
  - snapshot.rs:95-106 `Ok(r) if r.status == 200 => r, _ => break,`
  - snapshot.rs:78-85 `store.get(...).await.ok()?`、`if resp.status != 200 { return None; }`、`decode_all(...).ok()?`、`from_slice(...).ok()?`
  - snapshot.rs:132-136 返回 None 即跳过
  - main.rs:100-101 只打印数量
  - snapshot.rs:59-69 persist_all 遍历全部 ns
- **影响**：
  - 受影响的 ns 在对账完成之前接近 100% MISS。按第一轮 C-9 的估算，600 万次串行 HEAD 需要 1.7–8.3 h。
  - 同时出现一场受写预算限制的重写风暴。
  - 持久化状态一旦被覆盖，LRU 顺序与墓碑就永久丢失。
  - 不会损坏推理输出。
- **修复**：
  - load_all_persisted 改为返回 Result。以下情况都视为错误：LIST 返回非 200 或传输错误；state 对象 GET 返回 404 以外的非 200；解压或解析失败。在 bind 之前做有界退避重试，超过上限就退出。与 R2-14 的 load_epoch 重试合并实现。
  - 对加载失败的 ns 打上标记，在成功重新加载之前，禁止 persist 覆盖它。
  - state 文件写入版本号，加载时校验版本单调递增。
  - 输出 persisted_load_errors 指标，并记日志。
  - 增加 mocks3 故障注入测试：让 state 对象的 GET 返回一次 503，断言 kvcat 会重试或拒绝启动，并且 state 对象没有被覆盖。
- **核实依据**：F5B-12 由核验者确认；F7-M-02 是核验者的新发现，经辩论，仲裁确认，并更正一点：class 会在收编时恢复。

##### R2-31 kvcat 只服务一个 s3_bucket，却不校验实例用的是哪个桶，而随附模板全部指向同一个 catalog_url、桶却各不相同：错桶上的「删除」被 RustFS 报为成功，目录项被清除，对象却永久残留，空间不释放，GC 转而持续淘汰本桶的有效对象（本轮又移除了 30 天 ILM 兜底）

- **严重度**：medium
- **台账**：F5B-M-2（CONFIRMED，medium，核验者新发现，经辩论）、F7-M-01（CONFIRMED，medium，核验者新发现，经辩论）
- **来源与类别**：preexisting_missed。第一轮的模板与 kvcat.toml 就是这样；本轮移除 ILM，让后果更重。类别为 correctness / integration。
- **位置**：
  - kvcat gc.rs:69-76、179-196、226-264、304-342；dwpd.rs:242-262；reconcile.rs:74-75、222-236；state.rs:533-539、790-831
  - python/kvs3/namespace.py:81-100；python/kvs3/tools/lint.py:70-88
  - deploy/vllm/dsv3.json:30-32、llama31-8b.json:30-32、qwen3-32b.json:30-32、session-pool.json:30-32、llama31-70b.json:30-34
  - deploy/kvcat/kvcat.toml:10-17；deploy/rustfs/bucket-init.sh:31
  - rustfs-1.1.0 delete.rs:483-487、651-656
  - docs/model-adaptation.md:78、110-112
- **核实结论**：
  - kvcat 认定的桶是固定的，且没有任何校验：
    - GC 的 DeleteObjects、复核的 HEAD/GET、对账的 LIST/HEAD，都只针对 cfg.s3_bucket。
    - 描述符字段里没有 bucket，register 只比对这些字段；`lint --fleet` 也不检查 catalog_url 与桶是否一一对应。
  - GC 删不到实处，却会持续淘汰：
    - usage 取全部 20 个卷的 statvfs，包含所有桶。
    - 候选取自全部 ns 的叶子，每 5 s 按 need=(usage−lw)×total−tomb_phys 淘汰，删除请求一律发往 cfg.s3_bucket。
    - 外桶的键在 cfg.s3_bucket 中不存在，RustFS 报 Deleted，kvcat 随即 purge，并计入 delete_objects_total。实际上一个物理对象都没删掉。
    - 对账只 LIST 本桶；ILM 已被移除，外桶的对象再也没有任何删除路径。
  - 按模板原样部署即触发：五个 kvs3 模板共用 catalog_url http://10.10.0.10:7070，桶却各不相同；唯一的 kvcat.toml 只服务 kv-llama31-70b。
  - 外桶只增不减：外桶中的新键只增不减。对已被 purge 的同一个键重写是原地覆盖，所以增长来自新键。
- **证据**：
  - gc.rs:308 `let bucket = state.cfg.s3_bucket.clone();`；:315 `store.delete_objects(&bucket, &keys)`；:327-337 `deleted.contains(&ok_obj)` 后 `st.purge(k)`
  - reconcile.rs:226 `let bucket = state.cfg.s3_bucket.clone();`
  - namespace.py:82-91 的字段中没有 bucket
  - dsv3.json:30 `"bucket": "kv-dsv3"`，:32 `"catalog_url": "http://10.10.0.10:7070"`；kvcat.toml:10 `s3_bucket = "kv-llama31-70b"`
  - old: bucket-init.sh:13 曾有 Expiration Days 30；FINAL_PLAN:1109 写明是有意移除
- **影响**：
  - usage 不随删除下降，GC 就持续淘汰；真正被删掉的只有 kv-llama31-70b 中的有效对象，而且按 R2-04 的方式逐 tick 剥层，最终可能清空该桶。
  - usage≥ew 之后，gc.rs:226-235 会让该 kvcat 下的全部 ns 停写，磁盘也回收不了，只能人工清桶。
  - 唯一的信号是 gc.rs:210-216 打出的 usage/accounted 偏差日志。
- **修复**：
  - 描述符或 register 请求中加入 endpoint 与 bucket，与 s3_bucket 不一致时返回 409，实例进入只返回 MISS 的状态并告警；或者由 kvcat 维护 ns→bucket 映射，GC、复核、对账都按 ns 选桶。
  - 模板改为每个模型一个 kvcat，catalog_url 用每模型的占位符；lint 检查 catalog_url 与 bucket 一一对应。
  - GC 连续多轮发现 usage 不随删除下降时，停止淘汰并告警。
  - 恢复一条 TTL 较长的 Expiration，作为泄漏的兜底。
- **核实依据**：两条都是核验者的新发现，经辩论，仲裁确认。两者是同一缺陷，仲裁建议合并。

##### R2-32 pending-tomb 的扣除在 purge 时立即撤销，而 RustFS 删除只是把数据目录移入 .trash，由后台分批回收：purge 之后的 tick 会按 statvfs 中尚未回收的字节继续淘汰

- **严重度**：medium（评审原定 high，仲裁定为 medium）
- **台账**：F5B-08（PARTIAL，medium，经辩论）
- **来源与类别**：residual（C-4 整改的残留）；correctness
- **位置**：
  - kvcat gc.rs:155、197-200、237-239、309-341；dwpd.rs:242-262；main.rs:113-118
  - rustfs-1.1.0 crates/ecstore/src/disk/local.rs:186-191、198-208、10605-10642、12146-12198、12380-12384、13897-13899
  - rustfs-1.1.0 cleanup_runtime.rs:30、494、567-576
- **核实结论**（仲裁）：
  - **kvcat 侧**：tomb_phys 只统计仍处于 Tomb 状态的对象，purge 之后，这部分字节立即不再从 need 中扣除。
  - **RustFS 侧**：RustFS 1.1.0 删除一个版本时，只是把数据目录 rename 到同一块盘上的 `.rustfs.sys/tmp/.trash`，再由每块盘各自一个后台循环回收。回收的节奏是：
    - 收到 notify 后先 sleep 250 ms，每批最多 256 项，满一批再 notify 一次；
    - 另有一个 5 min 周期的清扫；
    - 默认没有开启清理隔离；
    - 单块盘的回收上限约 1k 项/s。

    回收完成之前，statvfs 的 usage 仍包含这些字节，need 因此被高估。
  - **实际多删多少**：受 hw 闸门限制，分三种情形：
    - 长链负载逐层淘汰时，回收滞后只会让淘汰多持续约 1–2 个 tick。一层 L=1 万个对象时，每块盘约 5,000 项，回收至少要约 5 s。
    - 短链负载一次墓碑整轮的情形：按 FACTS 记录的约 341 obj/s 删除速率，删完一整轮约需 29 min，回收完全跟得上，「再淘汰一整轮」并不现实。
    - 只有一轮开始时 usage 已经远高于 hw（例如 GC 停摆之后），并且删除明显快于回收，多删的量才可能接近一整轮。
  - 评审所说的「每个宽限+删除周期再淘汰一轮」不成立，实际量级需实测。
- **证据**：
  - gc.rs:197-200 `ObjState::Tomb { .. } => { total_tombs += 1; tomb_phys += o.len as f64 * ec; }`
  - gc.rs:337 `if still_tomb && st.purge(k)`
  - dwpd.rs:286-291 used=(f_blocks − f_bavail)×f_frsize
  - rustfs local.rs:13897-13899 `move_to_trash_with_namespace_owner(&dir_path, true, false, ..)`；:190-191 `TRASH_BATCH_DELAY = 250ms`、`TRASH_BATCH_LIMIT = 256`；:12380-12383 `self.pending_trash.notify_one()`
- **影响**：稳态下，每次触发多墓碑约 1–2 层；在上述边缘情形下，可能接近一整轮，与第一轮 C-4 是同量级的有效数据删除。
- **修复**：
  - 维护「已 purge、尚未回收」的字节数（记录 purge 时间）。在 statvfs 实测值回落、或冷却期结束之前，从 need 中扣除这部分；也可以改用 RustFS 的桶用量作为本桶的实际占用。
  - 一轮删除结束后，等 usage 回落或经过一段固定的冷却期，再开始下一轮。
  - GC 的 interval 改为 MissedTickBehavior::Skip 或 Delay。
  - 实测方法：每秒采样各块盘的 statvfs、`.rustfs.sys/tmp/.trash` 的大小与 GcReport，记录删除结束时 trash 的残留量，以及紧随其后的 tick 是否仍有 tombstoned。
- **核实依据**：经辩论，辩护方让步，仲裁判为 PARTIAL、medium。

#### 3.2.2 效率与缓存有效性

##### R2-33 EF-6 整改无效：L5 截断留下的父键空洞，让下一个作业在 L3 永久闭锁；令牌桶容量仍为 1 s，每个请求最多仍只能写入 5–7 块

- **严重度**：high
- **台账**：F2-M-1（CONFIRMED，high，核验者新发现，经辩论）、F3-3（CONFIRMED，high）、F4-01（CONFIRMED，high）
- **来源与类别**：residual（EF-6 整改无效）；efficiency
- **位置**：
  - python/kvs3/policies.py:144-221（其中 :151-153、176、190-199、204-207）；python/kvs3/namespace.py:31-48
  - crates/kvs3-engine/src/presence.rs:95-120；lib.rs:1448-1453；budget.rs:24-47、123-162
  - tests/unit/test_policies.py:198-203；kvcat state.rs:899-903
  - dev-docs/kvs3-dev-plan.md:2061；dev-docs/vLLM-KV-FINAL_PLAN.md:1107
- **核实结论**：
  - **整改改了什么**：只删除了 L5 处的 `st.store_frontier_ok = False`。
  - **为什么无效**：
    1. vLLM v0.35.0 对每个请求，每一步生成一个 store 作业，包含这一步的全部新 chunk；complete_store 时，再为每一层生成一个 cascade 作业。被截断的键不会被重新提交。
    2. L5 截断作业 k 后，作业 k+1 中第一个落在窗口内的键，其父键恰好就是被截掉的那个键。
    3. 这个父键从未经过 submit_put，所以不在 pending_writes 中（pending 只在 submit_put 时登记）；reserved 又在每次 plan 时重建。maybe_present_for_write 因此判定它缺失。
    4. 于是 L3 把 store_frontier_ok 置为 False 并 break。此后该请求的所有作业，都会在 L3 的前置检查处直接返回空计划。
  - **令牌桶容量没变**：仍是「速率×1 s」，budget.rs 与第一轮完全相同；kvcat 下发的写份额以 static_cap 为上限。按 125 MB/s 计算，20 MiB 的行一次最多放行 ⌊125e6/20,971,520⌋=5 个键，16 MiB 的行最多 7 个。
  - **其他同样会留下空洞的来源**：L0 与 L5 待写上限返回的空计划；vLLM 背压丢弃整个级联作业（I-3、R2-11、R2-19）。
  - **唯一的改善**：缺失的父块恰好被其他实例写入、并经 delta 到达本地时，写链可以继续。这只对热点共享前缀有边际帮助。
  - **测试缺口**：开发者的单测只断言一次截断后标志仍为 True，没有覆盖第二个作业。
- **证据**：
  - policies.py:204-207 `# L5: token bucket. Truncate only this job; later jobs may continue.` / `if not self.engine.try_take_write_bytes(row_bytes): _record(self.metrics, "L5", "drop"); break`
  - policies.py:190-199 `parent_key = prev_map.get(key)` … `prev_present = (self.engine.maybe_present_for_write(parent_key) or parent_key in reserved)` … `if not prev_present: st.store_frontier_ok = False … break`
  - policies.py:151-153 `if not st.store_frontier_ok: return self._empty("L3")`；:176 `reserved: set[bytes] = set()`
  - budget.rs:27 `let capacity = static_write * 1.0;`；:126 `self.write_capacity = rate * 1.0;`
  - vllm-0.35.0 offloading/store_triggers/on_compute.py:131-154；tiering/manager.py:1104-1113
- **影响**：与第一轮 EF-6 相同。
  - 例如 max_num_batched_tokens=8192、每个 chunk 64 token 时，每个 prefill 步约有 128 行；L5 放行 5 行后截断，下一步就被 L3 关闭。
  - 一个 128K token、2048 行（20 MiB 行）的请求最多写入约 5 行，即 0.24%；按 16 MiB 行、1024 个键计，最多 7 行，约 0.68%。
  - frontier_window_tokens=32768（512 行）对单个请求来说永远到不了。要把一个长前缀完整写入，需要数百个共享该前缀的请求接力完成。
  - 整改记录和两份计划的覆盖段都声称这一项已修复，掩盖了问题。
  - 附带开销：被截断之后的下一个作业，要完整跑一遍 plan（对前缀排序，O(P log P)）才会在 L3 关闭。
- **修复**：需要从预算模型上改，可选方案：
  - 令牌按作业预留，或允许短时透支，让一个典型的 cascade 作业（max_num_batched_tokens/tokens_per_chunk 行）能整体通过。
  - L5 把超额的键交给引擎，按速率排队发送（受 max_pending_bytes 约束），并登记为 pending，使下一个作业能通过 L3。
  - 在请求的第一个作业时，按 frontier_window 预留预算。

  同时还应：
  - L3 发现父键缺失时，只拒绝本作业（返回空计划），不把 store_frontier_ok 置为 False，这样其他写者补上空洞之后可以继续。
  - 对被 vLLM 背压丢弃的作业，在下一个作业中补写仍在 CPU 主层里的缺失父键。
  - 修正整改记录、dev-plan:2061 与 FINAL_PLAN:1107。
  - 补单测：作业 N 被 L5 截断后，作业 N+1 仍能写入。FakeEngine 需要支持 pending 语义。
- **核实依据**：F3-3、F4-01 由核验者确认；F2-M-1 是核验者的新发现，经辩论，仲裁确认。

##### R2-34 命名空间从不回收：fenced 模式每次 bump 都产生一个永久的 ns；不再使用的 ns 保留最多 8000 条日志和峰值容量的哈希表，并且每 5 min 被深拷贝、序列化、上传一次

- **严重度**：medium
- **台账**：F5B-11（CONFIRMED，medium，preexisting_missed）
- **来源与类别**：preexisting_missed；efficiency
- **位置**：kvcat state.rs:93、193-195、533-539、1028-1041；kvcat snapshot.rs:59-71；kvcat reconcile.rs:253-277；engine config.rs:181-191
- **核实结论**：
  - kvs3-kvcat 中，namespaces 只在 snapshot.rs:134 有 insert，没有任何 remove、retain 或 clear；retire 只做墓碑。
  - delta 日志的上限由 1200 提高到 8000。日志字段参与序列化（state.rs:93），随 NsState 一起持久化，重启后重新加载。
  - HashMap 的容量不会收缩。
  - 引擎每个 epoch 都会生成一个新的 ns_id。
  - 任意 ns 路径的请求都会 ensure_ns（`or_default`），所以请求一个不存在的 ns 也会创建它。
- **证据**：state.rs:193 `while self.log.len() > 8000`；state.rs:1028-1041 retire 只对 present_keys 调用 tombstone；snapshot.rs:60-68；engine config.rs:183-189 `"weights_epoch" = format!("fenced:{epoch}")`；state.rs:537-538 `or_default()`
- **影响**：
  - 每个不再使用的 ns，常驻约 8000×~170 B≈1.4 MB 的日志，外加按峰值对象数计算的空表容量（每个对象约 150 B）：峰值 100 万对象时约 150 MB，直到 kvcat 重启。
  - 每 300 s 对每个这样的 ns 深拷贝、序列化，并 PUT 两个对象。
  - 以 fenced RL 场景每 30 min bump 一次计算，一个月约产生 1440 个不再使用的 ns：常驻日志约 2 GB，每 5 min 约 2880 次 PUT，每小时的对账多出 1440 次 LIST。
  - 持有 data token 的客户端，还能用任意 ns 路径创建永久存在的空 ns。
  - static 部署基本不受影响。
- **修复**：
  - 记录每个 ns 最后一次活跃的时间；在 bump 或 retire 之后、对象全部 purge 且没有活跃实例时，删除该 ns 及其在 kvcat-meta 中的文件。
  - 对未知 ns 的只读请求不创建条目。
  - persist 只写自上次以来有变化的 ns。
  - 大量 purge 之后调用 shrink_to_fit。
- **核实依据**：核验者确认。

##### R2-35 GET 作业在出现第一个失败的键之后、以及读熔断打开之后，仍继续发起后续批次

- **严重度**：low
- **台账**：F3-M-2（CONFIRMED，low，preexisting_missed，核验者新发现，经辩论）
- **来源与类别**：preexisting_missed；efficiency
- **位置**：get.rs:36-204、206-228；lib.rs:957-997、263-277；vllm_tier.py:286-300、324-333
- **核实结论**：
  - **何时停止**：run_get_job 只在 closed、draining 或到达截止期时停止，不看已完成批次的结果；fetch_one 与 dispatcher 都不检查读熔断。读熔断只通过 is_read_ready 挡住新的 lookup。
  - **为什么后续批次是浪费**：
    1. 出现第一个失败的键后，Python 把它的位置记为 cut_pos。
    2. vLLM 的前缀查找遇到 MISS 就停止，并从失败处开始重算。
    3. 断点之后成功加载的键，虽然会经 successful_keys 进入主层，但对本请求的 TTFT 没有帮助；而且本请求重算之后的 GPU→CPU 存储，本来也会写入同样的块。
  - **本轮的放大效应**：第一轮的行为相同，但本轮的活跃读作业上限放大了它的代价：
    - 这类作业会一直占用一个活跃槽位（R2-18）。
    - 读熔断打开后，在途的和排队中的作业，仍会逐批向已经故障的后端发 GET，每个最长 min(截止期, 5 s)。
- **证据**：get.rs:211-217 `if inner.closed.load(..) || inner.draining.load(..) || Instant::now() >= job.deadline { break; }`；vllm_tier.py:329-333 设置 cut_pos；:295 `successful_keys=tuple(ok) if (bad and ok) else None`；vllm-0.35.0 offloading/scheduler.py:471-472 `case LookupResult.MISS: break`；tiering/manager.py:585-590
- **影响**：
  - 例：一个 2048 键的作业在第 100 个键处失败，剩下的 1,948 个键（40.85 GB）按线速需要约 3.55 s，按单作业 3 GB/s 需要约 13.6 s，通常会一直跑到截止期，并让排队中的作业多等同样长的时间。
  - 后端故障时，最多 4×8 个并发 GET 会继续压向故障的后端。
  - 健康状态下失败很少，平均影响小。
- **修复**：
  - 某一批出现第一个非 OK 的结果后，停止发起后续批次，其余的键记为 FAIL_CANCELLED。可以保留一个可配置的小容忍窗口。
  - 每批开始前检查读熔断。
  - 读熔断打开时，dispatcher 直接以 FAIL_TRANSIENT 完成排队中的读作业。
- **核实依据**：核验者的新发现；辩护方复核；仲裁确认。

##### R2-36 irq.sh 把 NUMA 节点号写进了 smp_affinity_list，而该文件是 CPU 列表：匹配到的网卡队列中断会全部绑到 CPU0 或 CPU1

- **严重度**：low
- **台账**：F7-07（CONFIRMED，low，preexisting_missed）
- **来源与类别**：preexisting_missed；efficiency / 部署
- **位置**：deploy/rustfs/irq.sh:4-13；deploy/README.md:15
- **核实结论**：
  - 脚本先设置 `NUMA="${2:-0}"`，然后对匹配到网卡名的中断执行 `echo "$NUMA" > "$irq"`。这里 $irq 是 /proc/irq/*/smp_affinity_list，节点号因此被当成了 CPU 号。
  - 脚本靠在中断目录内 grep 处理名来匹配网卡名；mlx5 的处理名不含接口名，此时循环什么也不做。
  - `|| true` 吞掉了写入失败。
  - smp_affinity_list 是 CPU 列表，这一点依据内核的 irq-affinity 文档（本环境没有内核源码可以核对）。
  - deploy/README.md:15 把这个脚本标为「参考，按实际拓扑修改后执行」。
- **证据**：irq.sh:4-5；:8 `ethtool -L "$NIC" combined 32`；:9-13
- **影响**：
  - 在处理名能匹配上的驱动、且关闭了 irqbalance 的主机上，约 11.5 GB/s 存储流量的收包软中断会集中到一个核，单核的处理能力可能成为网卡吞吐的上限（需实测）。
  - irqbalance 运行时，脚本的设置会被覆盖：既达不到绑 NUMA 的目的，也不会造成上述瓶颈。
- **修复**：
  - 改为写入 `/sys/devices/system/node/node$NUMA/cpulist`，或给每个队列分配该节点上不同的 CPU。
  - 按 `/sys/class/net/$NIC/device/msi_irqs/` 枚举中断，不再靠处理名匹配。
  - 在说明中要求停用或相应配置 irqbalance。
- **核实依据**：核验者确认。

#### 3.2.3 集成

##### R2-37 存储挂起时，多进程模式的 pause/sleep 要等所有积压的 PUT 逐个超时才能完成：排队中的 PUT 不会快速失败，PUT 超时也打不开写熔断

- **严重度**：medium
- **台账**：F6-02（CONFIRMED，medium，residual）
- **来源与类别**：residual（第一轮 SA-1 的「后果 2」）；integration
- **位置**：
  - lib.rs:957-997、966、1185、1411-1428；put.rs:86-97、147-158、256-268；breaker.rs:80-109；vllm_tier.py:335-336
  - vllm-0.35.0 core.py:1847-1853、2534-2540、2608-2613；scheduler.py:3482-3486；offloading/scheduler.py:1469-1471；manager.py:1272-1278
- **核实结论**：
  - **vLLM 侧**：vLLM 0.35.0 多进程模式下，pause/sleep 要等 has_work() 变为假之后，才会执行 _finish_pause、reset_cache 和 drain。has_work() 包含 manager 的 bool(self._jobs)，也就是说，只要还有未完成的 store 作业，pause/sleep 就一直等。
  - **kvs3 侧，排队中的 PUT 照常执行**：
    - dispatcher 只看 active_reads、active_puts 和队列长度，照常派发排队中的 PUT。
    - run_put_job 对每个键只检查 closed、draining 和 job_deadline，不看写熔断。
  - **写熔断打不开**：写熔断要求 10 s 内 ≥20 个样本。存储挂起时，每约 20.7 s 只有 ≤3 次真正发起的 PUT 尝试会产生样本；put_sem 超时和因截止期跳过的键都不计样本。所以 PUT 超时永远打不开写熔断。
  - **核验的两点精确化**：
    - (1) vLLM 的 EMABackpressureDetector（模板 failure_threshold=3）并非完全不起作用。每一波 ≥3 个失败的 store 之后它会抬高 EMA，按 2 s 半衰期：约 0.8 s 内 100% 丢弃，约 4 s 后不再丢弃，再加 1 s 的 50% 冷却。每波大约削减 10–15% 的流入，阻止不了积压。
    - (2) 读熔断只对截止期长于 get_timeout_ms 的 GET 采样；按模板的 a/b 参数，T_rec>5 s 约对应 >6.2 万 token。更短的读取会先到截止期，返回 FAIL_CANCELLED，不 record_error。所以读熔断能否打开，取决于有没有长 prompt 的读流量。
  - **积压上界**：由 max_pending_bytes（8 GiB）与 L5 令牌桶（125 MB/s）决定。
- **证据**：
  - lib.rs:986-993；:966 `max_inflight_puts.max(1) * 2`
  - put.rs:91-93；:147-158 put_sem 超时时只设置 outcome 然后 continue；:263-267 只有真正发起的尝试才 record_error
  - breaker.rs:90 `let cutoff = now - 10.0;`；:95 `if n >= 20 {`
  - vllm-0.35.0 core.py:2608-2613 `return not self.has_work()`
- **影响**：
  - 设积压了 J 个 PUT 作业，pause/sleep 要等约 ceil(J/6)×20.7 s。
  - 积压上限约 8 GiB/20 MiB≈409 行，按 125 MB/s 约 69 s 就能积满：
    - 每个作业 8 行时，J≈52，约 3 min；
    - 每个作业 1 行时，J≈409，约 24 min。
  - 这期间 RL 的权重同步和 sleep 都无法完成；存储降级时，训练也随之停顿。
  - 不会破坏数据。
- **修复**：
  - run_put_job 在处理每个键之前检查 is_write_ready() 或写熔断，不就绪就直接 FAIL_TRANSIENT。失败的 store 只是一次 cache miss，没有正确性代价。
  - 写不就绪时，dispatcher 把排队中的 PUT 批量以失败完成。
  - put_sem 超时和 PUT 超时都计入写熔断；PUT 熔断的最小样本数按并发度设置，例如连续 3 次超时即打开。
  - 出现第一个 PUT 超时之后，对已等待超过 put_timeout 的排队作业快速失败。
  - 按时间而不是字节限制积压：max_pending_bytes ≤ 预期写速率 × 可接受的 pause 等待时间。
- **核实依据**：核验者确认，并做了两点精确化。

---
## 四、需运行时测量确认

台账中没有状态为 UNVERIFIABLE 的条目。下表列出已确认问题中，机制已经静态确认、但量级或触发频率只能在运行时确认的部分。测量方法取自核验与仲裁记录。RustFS 侧的待测事实见 FACTS_R2.md（事实 2、3、4、9、17、29、31、35）。

| # | 关联问题 | 需要确认的内容 | 测量方法 | 静态估算或预期 |
|---|---|---|---|---|
| 1 | ZC-1～ZC-4、ZC-2 残留 | GET 每个对象的 CPU 开销、缺页次数与内存带宽 | 单实例线速 GET 压测。用 `perf record -g` 看 kvs3-io 线程中 memcpy、xxh3 与缺页处理的占比；用 `perf stat -e page-faults -p <pid>` 和 `strace -f -c -e trace=read` 统计，再按对象数折算 | 用户态额外开销约 5.95 ms/对象，另有 0–5,120 次缺页；改为直写槽位并流式计算 xxh3 后约 1.05 ms |
| 2 | EF-3（WORSE）、R2-18 | 4 个活跃读作业能否跑满链路 | 跑 FACTS_R2 事实 4 的微基准；另外跑 ≥5 个并发加载，用 `pidstat -t -p <pid> 1` 记录各 kvs3-io 线程的 CPU 和实例的 GET 吞吐 | 4 个作业合计 7.0–12.0 GB/s，即链路的 61–104% |
| 3 | R2-18 | 队头阻塞与排队超期 | 单实例并发 4 个 128K 前缀加载时，注入一个 32K 前缀请求，记录它从 submit 到 Completion 的时间和 TTFT；同时观察 vLLM 主层 write-pending 与 non-evictable 块数 | 32K 请求的 TTFT 约 15.9 s；FINAL_PLAN:552-556 的设计最坏值 (1+β)·T_rec 约 4.3 s |
| 4 | R2-19 | 读占空比与写饥饿程度 | 持续读负载下，采样 PUT 从 submit_put 到 run_put_job 的排队时长分布（需临时加日志），以及 vLLM 的 store_latency_ema、backpressure_stores_dropped、主层 non-evictable 块数、inflight_write_bytes | 读占空比接近 1 时 PUT 几乎停摆；积压作业完成时，单个样本即可超过 3×high_water |
| 5 | R2-11 | busy 和 claim 超时引发的失败背压有多频繁 | 两个实例同时预填同一个新前缀；给 kvcat 注入 250 ms 的停顿；统计 vLLM 的 CASCADE_JOB_FAILURES、backpressure_stores_dropped 和 kvcat 的 claim_conflicts_total | 出现成串的失败，每次跳闸约相当于 2.6 s 全部丢弃 |
| 6 | R2-20、R2-02、R2-08 | kvcat 每个 GC tick 的持锁时间与 API 停顿 | 灌入 500–600 万对象（保持 usage<hw），测量 gc_tick 各段的持锁时间，以及同期 claim、delta、heartbeat 的 p99 和超时比例；在 fenced 模式下 bump 一次，统计卡在 fenced 的实例比例 | 扫描每 5 s 约 0.6–1.5 s；请求超时 8–26%；bump 后 15–40% 的实例卡在 fenced |
| 7 | R2-21、EF-8 | GC 之后的 410 风暴与快照重建 | 用 mock_usage_override 触发一轮 GC，统计各实例收到的 410 次数、/snapshot 并发数、snapshot_build_seconds、kvcat 的 RSS 与 CPU；另外统计实例启动时落入 410 循环的比例 | 每轮 GC 全舰队都收到 410；实例启动时落入 410 循环的概率约 82–94% |
| 8 | R2-03、R2-05 | 快照重建耗时与 fenced 实例的启动 | 持续 publish 时，对 10 万、50 万、100 万、500 万键的 ns 测量 `GET /v1/ns/<ns>/snapshot` 的延迟；fenced 实例重启后记录到 ready 的时间；在 kvcat 返回 503 期间调用 fence()，观察 init 完成后 fenced 的值 | 约 20–50 万键以上时超过 200 ms，fenced 实例无法 ready |
| 9 | R2-04 | GC 偏离 LRU 的程度 | 构造两类链：热的短链和冷的长链。分别用新 GC 和逐个重扫的参考实现淘汰，比较被墓碑的热对象比例 | 例中新 GC 每次触发约墓碑 13% 的热数据，参考实现为 0 |
| 10 | R2-32 | RustFS trash 回收滞后导致的多删 | 每秒采样各块盘的 statvfs、`.rustfs.sys/tmp/.trash` 的大小和 GcReport，记录删除结束时 trash 的残留量，以及紧接着的 tick 是否仍有 tombstoned | 稳态下多删 1–2 个 tick；边缘情形下接近整轮 |
| 11 | R2-10、R2-12、R2-13、R2-14 | 交付工件在真实 RustFS 1.1.0 上能否部署 | 用 deploy/iam 创建最小权限账号，依次：启动 kvcat、bump epoch、HEAD/GET 一个不存在的对象、执行 bucket-init.sh、重启存储节点后观察 kvcat 单元的状态 | 预期依次为：exit(2)、403、脚本因 400 退出、单元进入 failed（systemd 的行为需现场确认） |
| 12 | R2-07 | 复核队列被误配置的实例占满 | 让一个实例配置错误的 KVS3_MAC_KEY，读取 1000 个对象，观察 verify_queue_dropped_total、每轮复核的耗时以及 GC 的节奏 | 队列很快填满，每轮对整个对象做 64 次 GET |
| 13 | R2-37 | 存储挂起时 pause/sleep 要等多久 | 让 mocks3 的 PUT 挂起，积压若干 PUT 作业后，调用多进程模式的 pause/sleep，记录 has_work() 变为假所需的时间 | 约 ceil(J/6)×20.7 s（J 为积压的作业数） |
| 14 | EF-14 残留 | 被静默断开的池化连接 | 在中继上设置 10 s 空闲断连（重现 install-deploy.md:312、381 记录的事故），观察 GET 是否阻塞到 fetch_deadline，以及熔断器收到的样本 | 阻塞到截止期，然后计为 TRANSIENT |
| 15 | EF-10 | 熔断器排序的 CPU 开销 | 约 600 GET/s 压测，用 perf 看 Breaker::record 的占比，用 py-spy 看主线程在 read_ready 上的阻塞时间 | 占单核的 3–20% |
| 16 | EF-4 残留 | 空闲后第一个窗口的准入 | 空闲 ≥1 s 后发起一个 128 键的加载，读取 b_share_bytes_per_s 和 lookup_decisions_total{decision=admission} | 第一个窗口只完成 1 个对象时，b_share≈13.3 MB/s，128 键的 ETA≈202.5 s，请求被拒绝 |
| 17 | C-6 残留 | 突发开始时 p99 取到的是最大值 | 空闲 ≥10 s 后发起一轮突发，并注入一个 >2 s 的慢 GET，观察 breaker_state | 单个慢样本就让熔断打开 30 s |
| 18 | R2-36 | 网卡中断的分布 | 满载时查看 `cat /proc/interrupts` 和 `mpstat -P ALL 1` | 关闭 irqbalance 且处理名能匹配上时，中断集中在一个核上 |

---

## 附录 A 已排除 / 未证实的疑点

### A.1 整体被否定或未证实的条目

台账中没有 REFUTED、UNVERIFIED 或 UNVERIFIABLE 状态的条目：67 条全部为 CONFIRMED（54）或 PARTIAL（13）。修复状态也没有进入仲裁。

### A.2 被排除或修正的子论点

以下说法在核验或辩论中被否定或修正，但所在条目整体仍成立或部分成立：

| 来源 | 被排除或修正的说法 | 理由 |
|---|---|---|
| F1-01 | 「64 键的请求会被准入，并排队 14.7 s」 | 准入需要 b_share ≥10.0 GB/s（tp=8），或 13.07 GB/s（tp=1，超过链路带宽，不可能）；用 128–512 键的例子更稳妥。「等 14.7 s」是 4 个活跃作业刚启动时的最坏值 |
| F1-03 | 「整改引入了 medium 级的常驻内存风险」 | 常驻内存的暴露在第一轮就已存在（SE-3 第 4 点）；本轮只新增了 1 GiB 的虚拟预留，在默认 overcommit 下不增加 RSS，因此改为 low |
| F1-M-1 | 「γ 看不到排队，反而放大了 F1-01」 | 即使改为从提交时起算，样本仍被截止期截断，γ 不触发的根因在 F3-M-1，已并入 R2-22 |
| F2-01 | 「超过 max_pending 也是触发源之一」 | Python 的 L5 检查更严格，引擎侧的这条拒绝路径实际走不到 |
| F2-02 | 「70B 模板、2048 键、20 s 截止期」的例子；「W≥240 ms 时丢弃率达到 100%」 | 70B 模板在 N_active=8 时读不会被准入，截止期是 14.745 s 而不是 20 s；EMA 的 α=0.15，短等待需要连续多个样本才会越线，只有秒级的等待才会单样本超过 3×high_water |
| F2-04、F4-M-3、F5B-04 | 「永久停在 fenced」 | drain_fenced 仍为真，下一次 bump 会再尝试切换；准确说法是「直到下一次 bump 或重启」 |
| F4-02 | 「至少 6 s 全部丢弃」 | drop_rate≥1 只持续约 0.83 s，按全部丢弃折算约 2.6 s/次；claim 的有效超时是 200 ms，不是 1 s |
| F4-03 | 「放弃已有缓存」；「以首个注册者为准是新问题」 | NONE_HASH 一变，旧对象本来就不可能命中；以首个注册者为准是设计本身（FINAL_PLAN:495-497） |
| F5A-01 | 「kvcat 重启复活的幽灵键，对所有引擎立即可见」 | 跨越这次重启、仍在运行的引擎暂时看不到：seq 回退了，而 removes 中 seq 更高的条目不会被清掉。只有新启动的实例会立即看到 |
| F5A-02 | 「一个 32 键作业持有 claim 约 4.3 s」 | 令牌桶容量只有 1 s，每个作业实际约 6–7 行 |
| F5A-03 | 「45–410 s 才填满队列」；「最坏 64×(10+10) s≈21 min」 | 每个键各自上报，1–2 个 128K 请求就能填满；HEAD 超时时不会再发 GET，最坏约 10.7 min |
| F5A-M-1 | 「有效宽限期只剩 max(0, 60 s−V)」 | 漏算了执行删除那一轮的复核耗时 V_k；HEAD 持续超时时失败项会回队，V_k 与 V 同量级 |
| F5B-08 | 「每个宽限+删除周期，都会再淘汰一整轮」 | 受 hw 闸门限制，稳态下只多 1–2 个 tick；只有边缘情形才会接近一整轮 |
| F5B-09 | 「持续约 E/L 个 tick，热数据被删 60%」 | usage 一跌破 hw 就停止，一次触发约剥 13–15 层；文中例子是约 13% 的热数据 |
| F5B-10 | 「会把 usage 一路推高到 ew，使全舰队停写」；critical | 他人的副本与本 kvcat 的冷对象交错排序，同一个 tick 也会墓碑本桶的叶子；受 DWPD 限制，usage 从 0.85 涨到 0.92 需要 45–140 min。确定性的后果是重启后目录被替换，真实删除依赖时序，因此改为 high |
| F6-02 | 「vLLM 的背压在这里不起作用」；「只要有读流量，读熔断就会打开」 | 每一波失败约削减 10–15% 的流入，但阻止不了积压；读熔断只对截止期长于 get_timeout_ms 的 GET 采样 |
| F6-05 | 「引擎侧 max_pending_bytes=0 表示不设上限」 | EngineConfig::parse 会把 0 改写为 8 GiB |
| F6-06 | 第 (1) 条「install-deploy 全文都没写 token」；第 (5) 条「失败发生在 kvs3-serve 预检」；第 (7) 条「注释没写 0600」 | :142-143 的速查部分写了；失败点在 configure generate；注释写了 0600，问题出在示例命令的 umask |
| F7-02、I-10 | 「从静默失败变成了必然报错」 | 旧脚本在 curl ≥8 的主机上能成功；新脚本在所有主机上都失败，对常见环境是回归 |
| F7-03、I-10 子项 4 | 「register 的 S3 回退失败是本轮的回归」 | 第一轮的旧 IAM 下，同样在 GET 这一步得到 403，属于残留；真正的回归在 absent 链路 |
| F7-06 第 (6) 条 | 「文档说 endpoints 支持 https」 | config-reference.md:65 已写明只支持 http://，误导人的是 config.py 的报错文案 |
| F3-1 | 「最长等到这个长加载的截止期，上限 20 s」；「请求在 vLLM 中一直挂起」 | 有多个排队作业时，更小的作业会插队；请求挂起只持续到被派发为止 |
| F3-2 | 「约 7.1 s 回落到 low_water」 | 只在之后没有新的完成样本时才成立 |
| 事实 20（F7 附注） | 「kvcat 不可达时，重新注册会走 S3 回退，遇到 403」 | 重新注册在心跳成功的分支里，此时 kvcat 可达；只有 register 本身超时或传输失败才会走 S3 回退，属于边缘情况 |
| GET 追踪第 5 步 | 「get_sem 的 acquire 不会等待」 | 只在 max_inflight_reads ≥ K_WAY 时成立；配置允许 1–256 |
| GET 追踪第 17 步 | 「出错时在新连接上整请求重发」 | 只有池化连接的第一次尝试才会重发；静默断开的连接不重发，会阻塞到截止期 |
| PUT 追踪第 17 步 | 「改用 trailer，让 xxh3 与发送重叠」 | x-amz-meta-* 不能作为 trailer，RustFS 只接受 x-amz-trailer 声明的校验和算法 |
| PUT 追踪第 24 步、C-6 | 「写熔断按单次尝试采样」 | 每个键在重试循环结束后只记一个样本，取最后一次尝试的延迟 |
| CONTROL 追踪第 10 步、C-8 | 「回填每类最多 1000 条」 | 实际最多约 1999 条；frontier 上报失败直接丢弃；pending_publishes 失败时整批回填，没有上限 |
| LOOKUP 追踪第 3 步 | 「每个请求每次被考察时，约调用 1 次 stats()」 | 只对全注意力组成立；滑窗组遇到 MISS 不中断，会对每个键都调用一次 |
| EF-10、F3 追踪第 7 步 | 「每个 GET 的结果都会记样本」 | 404 NoSuchKey、内容校验失败、FAIL_LOCAL 和截止期取消都不记 |
| C-6 残留 | 「按 64 个实例估算，每个实例 8.6–10.9 GET/s」 | 模板中 fleet_size=8；按 8 个实例算，稳态 10 s 窗口约 690–880 个样本 |
| C-4 残留 | 「会一直淘汰到 lw」 | 只有一道 usage>hw 的闸门，没有锁存 |
| EF-7 残留 | 「每个 tick 写锁持有 0.3–0.7 s」 | 只在 L≳E（短链负载）时成立；长链负载下只有毫秒级 |
| EF-8 残留 | 「8000 条日志能覆盖 53–160 s」 | GC 运行时每个对象的生命周期产生 3 条 delta，实际只覆盖约 18–53 s |
| SE-1 | 「insecure 只放开数据面」 | 没有配置任何 token 时，admin 路由同样放开 |
| BD-1 | 「lint.py:94」 | 默认参数在 lint.py:28-29，调用点在 :102 |

---

## 附录 B 方法与统计

### B.1 流程

1. **分域评审**：8 名评审者各自负责一部分代码，每人提交问题台账、第一轮问题的修复状态判定，以及热链路追踪。
   - F1：GET 数据面与 HTTP 客户端。
   - F2：PUT、presence 与控制循环。
   - F3：调度、预算、准入与熔断。
   - F4：vLLM 契约。
   - F5A：失败分类、复核与熔断探针。
   - F5B：kvcat 的 GC、epoch、锁与状态。
   - F6：生命周期、安全、构建与测试。
   - F7：部署工件与事实的复查。F7 的事实结果见 FACTS_R2.md。
2. **对抗核验**：每名评审者配一名独立核验者，重新打开调用链上的每个函数，复核证据，并给出追踪更正、事实核对和新发现（台账中编号带 -M- 的条目）。
3. **辩论与仲裁**：有争议的条目和核验者的新发现进入辩护/仲裁，以仲裁的裁定为准（状态、修正后的结论、严重度）。修复状态的判定全部由评审与核验一致得出，没有进入仲裁。
4. **核实方式**：纯静态核查。与 vLLM v0.35.0、vLLM main 快照、RustFS 1.1.0 源码及其网关 616a885 交叉核对；数值用显式算术和 node 脚本复算，脚本位于 scratch-r2：F1/calc.js、F1-verify/adm.js、F1-verify/nums.js、F3/ef5.js、F3/hol.js、F3/lockstep.js、F3v/check.js、arbiter/calc.js、defender-r2/calc.js。
5. **整理本报告**：只收录 CONFIRMED 和 PARTIAL 条目（PARTIAL 采用修正后的结论）；67 个台账条目按根因合并为 37 个新问题；合并后取各条目中已确认的最高严重度，各条目原来的严重度在每个问题下注明。

### B.2 统计

| 维度 | 数值 |
|---|---|
| 第一轮问题的修复状态（66 项） | FIXED 12，PARTIALLY_FIXED 26，NOT_FIXED 26，WORSE 2；全部由评审与核验一致判定，进入仲裁的为 0 |
| 第一轮 P0 集合（11 项） | FIXED 4（C-1、I-7、C-5、SA-2），PARTIALLY_FIXED 7 |
| 新发现台账条目总数 | 67 |
| 状态 | CONFIRMED 54，PARTIAL 13，REFUTED 0，UNVERIFIED 0，UNVERIFIABLE 0 |
| 按严重度（台账条目） | critical 2，high 16，medium 24，low 25 |
| 按来源 | regression_from_fix 38，new_code 12，residual 7，preexisting_missed 10 |
| 按评审域 | F1 5，F2 7，F3 7，F4 9，F5A 7，F5B 15，F6 8，F7 9 |
| 核验者新发现 | 16 条（F1-M-1、F2-M-1、F3-M-1、F3-M-2、F4-M-1、F4-M-2、F4-M-3、F5A-M-1、F5A-M-2、F5A-M-3、F5B-M-1、F5B-M-2、F6-M-1、F6-M-2、F7-M-01、F7-M-02），全部经过辩论后确认或部分确认 |
| 经辩论的条目 | 28 条（核验者新发现 16 条 + 有争议的评审条目 12 条）；结论 CONFIRMED 15、PARTIAL 13 |
| 严重度在核验或仲裁中被调整 | F1-03 medium→low；F5B-10 critical→high；F5B-08 high→medium |
| 合并后的本轮新问题编号 | 37 个（critical 2，high 11，medium 12，low 12）；其中整改引入或新代码 27 个，第一轮遗漏或残留 10 个 |
| 事实调查 | 复查第一轮事实 20 项，新增 10 项（26–35）；核验者对 30 项全部同意原判定，其中第 20 项更正了 F7 的附注，第 1、2、9、16、24、25、30 项有补充 |

经辩论的 28 个条目：

- 有争议的评审条目（12 个）：F1-03、F2-02、F2-04、F4-02、F4-03、F5B-02、F5B-08、F5B-09、F5B-10、F6-05、F6-06、F7-03。
- 核验者新发现（16 个）：F1-M-1、F2-M-1、F3-M-1、F3-M-2、F4-M-1、F4-M-2、F4-M-3、F5A-M-1、F5A-M-2、F5A-M-3、F5B-M-1、F5B-M-2、F6-M-1、F6-M-2、F7-M-01、F7-M-02。

### B.3 台账 id 与报告编号对照

| 评审域 | 对照 |
|---|---|
| F1 | F1-01→R2-18；F1-02→R2-19；F1-03→R2-25；F1-04→R2-09；F1-M-1→R2-22 |
| F2 | F2-01→R2-11；F2-02→R2-19；F2-03→R2-08；F2-04→R2-02；F2-05→R2-03；F2-06→R2-15；F2-M-1→R2-33 |
| F3 | F3-1→R2-18；F3-2→R2-19；F3-3→R2-33；F3-4→R2-16；F3-5→R2-26；F3-M-1→R2-22；F3-M-2→R2-35 |
| F4 | F4-01→R2-33；F4-02→R2-11；F4-03→R2-06；F4-04→R2-15；F4-05→R2-17；F4-06→R2-16；F4-M-1→R2-08；F4-M-2→R2-03；F4-M-3→R2-02 |
| F5A | F5A-01→R2-12；F5A-02→R2-11；F5A-03→R2-07；F5A-04→R2-23；F5A-M-1→R2-07；F5A-M-2→R2-08；F5A-M-3→R2-26 |
| F5B | F5B-01→R2-10；F5B-02→R2-01；F5B-03→R2-28；F5B-04→R2-02；F5B-05→R2-03；F5B-06→R2-20；F5B-07→R2-21；F5B-08→R2-32；F5B-09→R2-04；F5B-10→R2-29；F5B-11→R2-34；F5B-12→R2-30；F5B-13→R2-27；F5B-M-1→R2-05；F5B-M-2→R2-31 |
| F6 | F6-01→R2-10；F6-02→R2-37；F6-03→R2-24；F6-04→R2-08；F6-05→R2-15；F6-06→R2-26；F6-M-1→R2-13；F6-M-2→R2-26 |
| F7 | F7-01→R2-10；F7-02→R2-13；F7-03→R2-12；F7-04→R2-14；F7-05→R2-09；F7-06→R2-26；F7-07→R2-36；F7-M-01→R2-31；F7-M-02→R2-30 |

第一轮问题与本轮新问题的关联（修复时可一并处理）：

- C-3 → R2-01、R2-02、R2-03、R2-05、R2-10、R2-14、R2-17、R2-28
- C-4、EF-7 → R2-04、R2-20、R2-21、R2-32
- EF-2、EF-3 → R2-18、R2-19
- C-10 → R2-08、R2-11
- C-1、C-2 → R2-07、R2-12
- C-13、C-15 → R2-06
- C-6 → R2-16、R2-26
- SE-1 → R2-24、R2-26
- I-8、I-10 → R2-12、R2-13、R2-15、R2-31
- EF-6 → R2-33
- SA-1 → R2-08、R2-37
- ZC-2、SE-3 → R2-25
- C-9 → R2-27、R2-30
- C-11 → R2-29、R2-31
