# pkvrfs（kvs3）第三轮整改与零拷贝实施计划（方案 B）

- 基线：`32b6a4e`（`fix: remediate P0 review findings...`），对照第一轮 `5018d01a28`。  
- 输入：`dev-docs/review_r2/REVIEW_REPORT_R2.md`（37 个新问题）、`FACTS_R2.md`、第一轮 `dev-docs/review/REVIEW_REPORT.md`（66 项）、`dev-docs/REVIEW_REMEDIATION_2026-12-22.md`。  
- 本计划为只读规划产物，不修改仓库文件。  
- 总体原则：**零拷贝执行效率、全部工程债、全部缺口三项均为 P0 不可妥协项**。阶段划分只表示依赖顺序，任何阶段都不得以“延后”削减范围；前次整改记录中“明确延后”的 ZC-1/3/4/6/7、EF-2/3/5、C-11/C-14、SE-2/3、I-1/2/4/5/6/11、C-8/EF-8/EF-9 完整改造、RDMA 占位等均在本计划中转为有工作包、有测试、有验收的必做项。

---

## 1. 完整范围清单与三项不可妥协验收

### 1.1 第二轮问题 R2-01～R2-37 映射

| 编号 | 严重度 | 问题摘要 | 主工作包 | 关联旧编号 |
|---|---|---|---|---|
| R2-01 | critical | 共用 kvcat-meta 时 `_epoch.json` 互相覆盖、重启回退、复用旧权重 ns | WP-05、WP-07 | C-3 |
| R2-02 | high | fenced 切换先提交后 register/快照，失败卡 fenced | WP-05 | C-3、C-16 |
| R2-03 | high | KvcatClient 固定 200 ms 超时；fenced 不回退 S3 快照 | WP-05、WP-06 | C-3、EF-8 残留 |
| R2-04 | high | GC 每 tick 只从初始叶子选，不按 LRU，各链均摊剥层 | WP-04 | C-4、EF-7 残留 |
| R2-05 | medium | fenced `initial_init` 无条件清除 drain 栅栏 | WP-05 | C-3 |
| R2-06 | medium | none_hash_fp 首个注册者为准并持久化，合法变更全舰队静默 miss_only | WP-05 | C-13、C-15 |
| R2-07 | medium | kvcat 复核在 GC tick 内串行、只比 body、队列可占满、侵蚀宽限期 | WP-04 | C-1 残留、C-2 残留 |
| R2-08 | low | 取消/超时路径不释放已授予 claim | WP-02 | C-10 残留、SA-1 |
| R2-09 | low | DeleteObjects 按位置解析，与 RustFS Error 子元素顺序不符 | WP-06（测试 WP-00） | C-7 残留 |
| R2-10 | high | kvcat IAM 不覆盖 `_epoch.json`，最小权限下启动 exit(2) | WP-07 | C-3 |
| R2-11 | high | busy/tombstoned/claim 超时被报 store 失败，触发 vLLM 失败背压 | WP-02 | C-10 残留、I-3 |
| R2-12 | medium | 带条件 ListBucket 使缺失对象返回 403，自愈/回退链路走不通 | WP-07（契约测试 WP-00） | C-1、C-6、I-10 |
| R2-13 | medium | bucket-init 的 admin PUT 丢 JSON 体，首桶即退出 | WP-07 | I-10 |
| R2-14 | medium | kvcat epoch 读取失败即 exit(2) + systemd 默认限速停在 failed | WP-06、WP-07 | C-3、C-9 |
| R2-15 | low | `allow_unclaimed_writes` Python 拒收；`max_pending_bytes=0` 两层语义相反 | WP-07 | C-12 残留、EF-1、EF-6 |
| R2-16 | low | 写熔断/fenced/miss_only/ready 未导出指标 | WP-03（指标定义 WP-08） | C-6、SE-1 |
| R2-17 | low | fenced 下 `config_info().ns_id` 非实际 ns | WP-05 | C-3 |
| R2-18 | high | 活跃读作业上限 4 不可抢占，排队作业不过期，队头阻塞、占主层块 | WP-02 | EF-2、EF-3 |
| R2-19 | high | 写作业只在无排队读且无活跃读时启动，写饥饿，排队时间计入背压 | WP-02 | EF-2 |
| R2-20 | high | GC 每 tick 无条件读锁全表扫描，阻塞 kvcat API | WP-04 | EF-9（WORSE） |
| R2-21 | high | GC 批量墓碑超 8000 条日志，全舰队 410 风暴与快照重建风暴 | WP-04 | EF-8、C-8 |
| R2-22 | low | 读时延口径失真（不含排队/受截止期截断）；γ 恒不触发 | WP-02 | EF-4 残留、EF-6 |
| R2-23 | low | 确定性单键失败（Parent/403/SlowDownRead）无本地冷却 | WP-01、WP-02 | C-14 残留 |
| R2-24 | medium | admin token 可选并回退为 data token；未知配置键被静默忽略 | WP-07 | SE-1 残留 |
| R2-25 | low | GET 读 body 前不按 row_bytes 校验 Content-Length；可预留 1 GiB | WP-01 | ZC-2 残留、SE-3 残留 |
| R2-26 | low | 鉴权/IAM/调度变更后文档与整改条款漂移 | WP-07、WP-10 | C-6、SE-1、I-10 |
| R2-27 | low | delta_log_capacity 未使用；s3_timeout_ms 只用于复核 | WP-04、WP-06 | C-8、C-9 |
| R2-28 | critical | drain_fenced 粘滞，旧权重实例采纳新 epoch | WP-05 | C-3 残留 |
| R2-29 | high | 共用 kvcat-meta 时各 kvcat 互相加载/GC/覆盖持久化状态 | WP-07、WP-04 | C-11 |
| R2-30 | medium | 持久化状态读取出错被当成“没有状态”，5 min 后残缺覆盖 | WP-06 | C-9 残留 |
| R2-31 | medium | kvcat 只服务一个桶、模板多桶共用 catalog_url，错桶删除不释放空间 | WP-07、WP-09 | C-11、I-8 残留 |
| R2-32 | medium | purge 后 RustFS trash 回收滞后导致多淘汰 | WP-04 | C-4 残留 |
| R2-33 | high | EF-6 整改无效，L3 被截断父键永久闭锁写链；令牌桶仅 1 s 容量 | WP-02 | EF-6 |
| R2-34 | medium | 命名空间从不回收，旧 ns 常驻内存与持久化 | WP-04 | ST-2 残留 |
| R2-35 | low | GET 首个失败/熔断打开后仍继续发后续批次 | WP-01、WP-02 | EF-3、R2-18 |
| R2-36 | low | irq.sh 把 NUMA 节点号写进 CPU 列表 | WP-07 | — |
| R2-37 | medium | 存储挂起时 pause/sleep 被积压 PUT 拖住；PUT 超时不打开写熔断 | WP-02 | SA-1 残留、C-6 残留 |

### 1.2 第一轮 66 项状态与处置（全表）

| 编号 | R1 状态 | 处置工作包 | 说明 |
|---|---|---|---|
| C-1 | FIXED | WP-00/WP-07 回归保护 | 保留；补 R2-12 修复后 NoSuchKey→HEAD→墓碑全链路真实门禁 |
| C-2 | PARTIALLY_FIXED | WP-06、WP-02、WP-07 | 凭据刷新、启动探测、FAIL_CONFIG 告警/miss_only；R2-12 |
| C-3 | PARTIALLY_FIXED | WP-05 | 全部 fenced 缺陷合并修复 |
| C-4 | PARTIALLY_FIXED | WP-04 | 增量计数、LRU 叶子堆、锁存到 lw、trash 滞后扣除 |
| C-5 | FIXED | WP-00/WP-04 回归保护 | 锁顺序单测/压测保留 |
| C-6 | PARTIALLY_FIXED | WP-02、WP-07 | p99 公式、读写探针分离、PUT 超时计入、文档/告警 |
| C-7 | FIXED | WP-06 回归保护 | R2-09 解析器修复不破坏 purge 决策 |
| C-8 | PARTIALLY_FIXED | WP-02、WP-04 | pending_publishes 上限/分块/退避/回填；单 delta；DefaultBodyLimit |
| C-9 | PARTIALLY_FIXED | WP-06 | 全链路超时、优雅退出持久化、后台对账、代际 ID、reconcile 修正 |
| C-10 | PARTIALLY_FIXED | WP-02 | claim/busy 语义、release、取消路径、失败分类 |
| C-11 | NOT_FIXED | WP-09 | 设备映射、try_take、容量/份额按桶/实例隔离 |
| C-12 | FIXED | WP-02 回归保护 | inflight_write_bytes RAII、max_pending 语义统一 |
| C-13 | PARTIALLY_FIXED | WP-05 | 描述符 fp 重置、409 返回已存 fp、周期重注册、种子标识 |
| C-14 | PARTIALLY_FIXED | WP-08 | 边界/过期键过滤、parent 仅本地 MISS、滑窗/混合模型检测 |
| C-15 | FIXED | WP-05 回归保护 | recompute_for_epoch 排除 none_hash_fp |
| C-16 | PARTIALLY_FIXED | WP-05 | 切换竞态 ns/seq 复核、presence 原子替换、PUT ns 固定 |
| C-17 | NOT_FIXED | WP-08、WP-07 | 网关 tokenizer 必填、可信来源保留 class |
| I-1 | NOT_FIXED | WP-08 | main `async_init=False` 自启 |
| I-2 | NOT_FIXED | WP-08 | finished_at monotonic 时钟域 |
| I-3 | NOT_FIXED | WP-02、WP-08 | 背压模板去除 failure_threshold 或重标定水位 |
| I-4 | NOT_FIXED | WP-08 | 真实 OffloadingSpec 属性读取 |
| I-5 | NOT_FIXED | WP-08 | engine_id、可配置、打印、kvcat 实例列表与清理 |
| I-6 | NOT_FIXED | WP-08 | connector 导入路径、likely_cold_hit 键域 |
| I-7 | FIXED | WP-00 回归保护、WP-07 文案 | 配置拒绝 https；报错文案同步 |
| I-8 | FIXED | WP-07/WP-09 回归保护 | 普通桶、TTL、claim fail-closed；迁移旧桶 |
| I-9 | FIXED | WP-04 回归保护 | 二进制快照仍按 catalog_meta_bucket |
| I-10 | PARTIALLY_FIXED | WP-07 | bucket-init、S3 回退 IAM、rustfs.service、obj-baseline 已完成部分保留 |
| I-11 | NOT_FIXED | WP-08 | warmup priority 与 `kv_transfer_params` |
| SA-1 | PARTIALLY_FIXED | WP-02 | pause/sleep 快速失败、put_sem/超时计入熔断、drain 有界日志 |
| SA-2 | FIXED | WP-01 回归保护 | SlotRegion 生命周期、memoryview 导出、close 等待 |
| SA-3 | PARTIALLY_FIXED | WP-02、WP-10 | RAII 完成、PoisonError、后台循环 catch_unwind、close 幂等 |
| SE-1 | PARTIALLY_FIXED | WP-07 | admin/data token 强制、独立 admin 端口/IP、身份校验 |
| SE-2 | NOT_FIXED | WP-08、WP-07 | 客户端提示默认不信任或 HMAC 签名 |
| SE-3 | NOT_FIXED | WP-01、WP-07 | 读头预校验、MAC 文档与 v2 长度前缀/流式、IAM 收紧、https 文案 |
| SE-4 | FIXED | WP-00/WP-06 回归保护 | 解析器边界与 fuzz/单测 |
| SE-5 | PARTIALLY_FIXED | WP-06、WP-10 | 脱敏文档、Debug 隐藏 secret、umask 077 |
| ST-1 | NOT_FIXED | WP-03、WP-02 | presence 周期重建/裁剪、frontier_counts TTL/上限、导出表大小 |
| ST-2 | PARTIALLY_FIXED | WP-04 | 指标 Vec 清理、ns 回收（R2-34）、持久化精简 |
| ST-3 | PARTIALLY_FIXED | WP-10 | 去掉 crate 级 allow(dead_code)、实现 connections/prefix_closed、删死代码 |
| ST-4 | NOT_FIXED | WP-10 | 移除 RDMA 占位或 feature 明确拒绝；deferred_release/await_releases 真实语义 |
| BD-1 | PARTIALLY_FIXED | WP-00 | 接入 CI、清理 FAIL 项、构建 ID 断言、wheel 测试、.so 排除、Python 版本 |
| BD-2 | PARTIALLY_FIXED | WP-00、WP-01 | target-cpu/运行时派发、SigV4 签名缓存、分配器评估 |
| TS-1 | NOT_FIXED | WP-00 回归 | mock_vllm 对齐真实 0.35 object/memoryview/signature；真实契约测试 |
| TS-2 | NOT_FIXED | WP-00 | 真实 vLLM 管理器生命周期/行大小/reset/shutdown/墓碑副作用 |
| TS-3 | NOT_FIXED | WP-00 | mocks3 独立验签、加载 IAM、RustFS 语义/故障注入 |
| ZC-1 | NOT_FIXED | WP-01 | read_head + get_into 直写槽位 |
| ZC-2 | PARTIALLY_FIXED | WP-01 | 取消中转分配/扩容；按 row_bytes 上界 |
| ZC-3 | NOT_FIXED | WP-01 | 去掉 body→槽位 memcpy 与同步长段 |
| ZC-4 | NOT_FIXED | WP-01 | 流式 Xxh3 + AVX2/运行时派发 |
| ZC-5 | FIXED | WP-01 回归保护 | PUT 保持槽位切片直发 |
| ZC-6 | NOT_FIXED | WP-04 | 二进制快照、预序列化缓存、直接读 u16、delta 单次序列化 |
| ZC-7 | NOT_FIXED | WP-03 | FFI 零拷贝接口、堆栈 kid、批量 API、无 JSON 往返 |
| EF-1 | FIXED | WP-03 回归保护 | absent 读锁、timer 清理；保持 100% 覆盖 |
| EF-2 | PARTIALLY_FIXED | WP-02 | 对象级调度、SRPT+老化、队列过期、q 含排队 |
| EF-3 | WORSE | WP-01、WP-02 | 去掉作业级上限/锁步 join_all；对象级在途 |
| EF-4 | PARTIALLY_FIXED | WP-02 | Q_max 下限、先预算后许可、Notified 时序、唤醒 |
| EF-5 | NOT_FIXED | WP-02 | 真实读需求/工作守恒份额、admitted 有效期 |
| EF-6 | NOT_FIXED | WP-02 | 令牌容量/作业预留/透传、L3 不永久闭锁 |
| EF-7 | PARTIALLY_FIXED | WP-04 | 叶子堆 O(E log N)、分批短锁 |
| EF-8 | PARTIALLY_FIXED | WP-04、WP-06 | 后台按 seq 快照、日志容量/时间、秒级超时、S3 snap 同步 |
| EF-9 | WORSE | WP-04 | 增量索引、按 ns 分锁、retain 改增量、持久化流式 |
| EF-10 | NOT_FIXED | WP-02 | O(1) 直方图/环形计数、原子状态、无排序争锁 |
| EF-11 | NOT_FIXED | WP-03、WP-08 | Python 逐键/逐作业开销、ReqState 缓存、指标常量 |
| EF-12 | NOT_FIXED | WP-02 | 先 Completion 后异步 publish；分块退避 |
| EF-13 | PARTIALLY_FIXED | WP-00、WP-02 | 绑核错误处理/测试/DP 多实例策略 |
| EF-14 | PARTIALLY_FIXED | WP-06 | connections 生效、keepalive、读超时、静默断连、错误重试策略 |

### 1.3 工程债清单（全部转为工作包，不延后）

1. **kvcat S3 全链路超时/keepalive**：所有 S3 调用（GET/PUT/LIST/HEAD/DeleteObjects/复核/持久化/epoch/对账）加连接/读/总超时、keepalive、指数退避、可取消；优雅退出前持久化。→ WP-06
2. **真实组件门禁 TS-1/TS-2/TS-3**：mock_vllm 对齐真实 vLLM 0.35 对象语义（`memoryview` primary view、strides、slots dataclass、property、真实 `OffloadingSpec` 属性、`JobResult` 字段、`start_background_init`、真实模块路径、`EMABackpressureDetector` 公开属性、真实 NONE_HASH）；mocks3 加载 deploy/iam、独立验签、RustFS legacy 行为与故障注入；真实组件门禁脚本。→ WP-00、WP-08、WP-10
3. **IAM 最小权限与 admin/data token 强制**：策略参数化与按桶收紧；ListBucket 条件修复；admin/data token 必须分离且 0600；非 insecure 禁止回退；未知键拒绝。→ WP-07
4. **迁移/配置/CI/构建流程**：bucket-init 修复与旧桶迁移、systemd、CI 接入、100% 覆盖率、构建 ID、wheel 测试、RUSTFLAGS/target-cpu、Docker 构建、文档同步。→ WP-00、WP-07、WP-10
5. **GC 索引/规模/ST-1/ST-2/EF-8/EF-9 残留**：增量计数、叶子堆、单 delta、purge 不追加、按时间日志、后台快照、二进制快照、去全表 retain、命名空间回收、presence/frontier 有界。→ WP-04、WP-03
6. **fenced 全部缺陷**：R2-01/02/03/05/06/17/28 + C-3/C-13/C-15/C-16 残留 + epoch 分区/代际/两阶段提交/S3 回退。→ WP-05
7. **其他工程债**：DWPD/容量 C-11、SE-2/SE-3/SE-5、ST-3/ST-4、SA-3、EF-13/EF-14、C-8/C-9/C-14/C-17、I-1～I-6/I-11、文档漂移。→ 对应 WP 与 WP-10。

### 1.4 零拷贝全链路清单（三项不可妥协之一）

| 链路 | 必做项 | 工作包 | 验收 |
|---|---|---|---|
| GET | ZC-1、ZC-2 残留、ZC-3、ZC-4、R2-25、SE-3 长度预检、R2-35 失败停发 | WP-01 | 无中转 body/chunk 分配；recv 直写槽位；流式 xxh3；头预校验 CL==row_bytes；每对象用户态开销实测 ≤1.2 ms（基线 ≥5.9 ms），DRAM 约 21 MB/对象；错误不写槽位、失败键释放安全 |
| PUT | ZC-5 保持、去掉 read_slot/to_vec、直接槽位切片 xxh3+发送、错误重试受控 | WP-01/WP-02 | 载荷仅内核发送拷贝+必需一遍 xxh3；槽位 pin 与 close/drain 契约通过 |
| LOOKUP/提交/完成 | ZC-7、EF-11、ST-1 | WP-03 | 无 `Vec<Vec<u8>>` 逐字节 PyLong 提取；批量/借用接口；无每键堆 hex kid 分配；元数据单次打包；lookup p99/2048 键首轮达标；ReqState 增量缓存 |
| CONTROL | ZC-6、EF-8 残留、EF-9、R2-21 | WP-04 | 二进制快照 + 预序列化 `Bytes`；引擎直接读入 `Vec<u16>` 无 JSON/base64 链；delta 单 delta/单次序列化；后台按 seq 维护快照；GC 批量不触发 410 |
| 基准 | 本地微基准 + 真机正确性/可观测性能 | WP-00、WP-01、WP-04、WP-10 | `benches/` 可复现；CPU/对象、缺页、syscall、DRAM、吞吐、p99 数据；host245 正确性与指标报告 |

### 1.5 三项不可妥协的总验收

- **A. 零拷贝**：上表五条全部通过；GET/PUT/LOOKUP/CONTROL 均有自动化零拷贝/低分配断言与基准数据；不以“已去掉扩容拷贝”或“仅 PUT 零拷贝”替代完整目标。
- **B. 工程债**：1.3 第 1～7 项全部有代码、测试、CI/脚本、真机记录；`pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100` 通过；`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --workspace` 全绿；真实组件门禁脚本通过；admin/data token 与最小权限 IAM 有 401/403/404 实测矩阵；不存在“前次自评延后项仍未实现”。
- **C. 缺口**：R2-01～R2-37 逐项关闭并有回归测试；第一轮 1.1/1.2/1.3 表中全部 NOT_FIXED（26）、PARTIALLY_FIXED（26）、WORSE（2）关闭；FIXED 项有回归保护。验收以“问题编号→代码→测试→真机/基准证据”的追踪表为准，任一编号无证据不得发布。

---

## 2. 分阶段工作包（文件:行、设计、依赖、风险、回滚）

> 阶段说明：阶段 0 只做基线与门禁，是所有工作安全前提；阶段 1 与阶段 2 的工作包同属 P0 不可妥协集合，阶段划分表示依赖与实施顺序，不代表优先级降低；阶段 3 是收尾与全量签收。

### 阶段 0：可复现构建、真实组件测试骨架、基准骨架

#### WP-00 构建/CI/测试与基准基础设施（TS-1/TS-2/TS-3、BD-1、BD-2、EF-13 测试）

- **文件:行**
  - `ci/pipeline.yml:1-44`；新增 `.github/workflows/ci.yml`（或实际 CI 平台配置）。
  - `tests/conftest.py:1-212`、`tests/mock_vllm/vllm/**`（尤其 `kv_offload/base.py`、`tiering/base.py`、`kv_offload/tiering/obj/manager.py`、`v1/core/kv_cache_utils.py`、错误路径下 `vk_connector/v1/offloading_connector.py`）。
  - `tests/support/harness.py:1-241`、`tests/contract/test_contract_mock.py`、`tests/engine/test_engine.py`、`tests/env/tier1.sh`、`tests/env/tier2_check.py`。
  - `crates/kvs3-mocks3/src/{api.rs,rustfs_rules.rs,store.rs,faults.rs,persist.rs}`。
  - `Cargo.toml:38-44`、`pyproject.toml`、`deploy/docker/Dockerfile:52`、`deploy/docker/build-image.sh:170-185`、`deploy/docker/scripts/verify_wheel.py`。
  - `python/kvs3/_native.abi3.so`（本地未跟踪产物）与 `.gitignore/.dockerignore`。
- **设计**
  1. **测试加载真实构建产物**：`conftest.py` 不再从源码树优先加载 `.so`；测试前构建 wheel 并安装；`_native` 暴露 `build_id()`（git sha + rustc + features），conftest 会话启动断言与当前源码/环境一致。
  2. **CI 全门禁**：pr 阶段固定顺序：ruff、mypy、`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --workspace`、构建 wheel、`pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100`、contract、engine、真实 mock 契约、mocks3 集成（新增真实测试文件，不再引用不存在的 `tests/mocks3` 路径）、`pip install wheel && import` 冒烟、`python -m kvs3.connector` 导入冒烟（真实 vLLM 环境标记）。删除 `|| true`、修正 dist 路径与 Python 版本。
  3. **mock_vllm 对齐真实 vLLM 0.35 object 语义（TS-1）**：
     - `primary_kv_view` 提供真实 `memoryview`（一维 byte view 或带 `shape/strides` 的 memoryview 语义）并覆盖 `start_background_init` 真实签名；`ReqContext` 使用 `@dataclass(slots=True)`、`num_prompt_tokens` 为 property、无 `max_load_tokens` 伪造属性；`OffloadingSpec` 只提供真实存在的 `config.parallel.tp_size`、`replicated_layout`、`config.groups[*].tokens_per_block/tokens_per_hash/sliding_window_size_in_chunks/kv_cache_layout`、`blocks_per_chunk`、`block_size_bytes`、`kv_events_config`、`async_init`；`JobResult` 字段与时钟域按版本区分；`EMABackpressureDetector` 只暴露真实属性/或受控兼容探测；NONE_HASH 可注入非零。
     - mock 路径与真实模块一致（`vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector`），旧错误路径删除或仅用于负向测试。
     - `FakeEngine`/harness 增加 pending 语义、失败分类枚举、delay/fault，可用于 L5→L3 跨作业、claim、release、drain/close 测试。
  4. **mocks3 对齐 RustFS 1.1.0（TS-3）**：独立 SigV4 实现（不共用客户端 `sigv4`）；实现 IAM 策略求值（加载 `deploy/iam/*.json`，支持 `StringLike`/`StringLikeIfExists`、缺失对象 403/404 规则、桶 ARN、通配）；DeleteObjects 支持 RustFS legacy 顺序（Error: Code/Key/Message/VersionId；Deleted: DeleteMarker/Key）与逐键 Error；可注入 `SlowDownRead`、空闲断连、PUT 挂起、503、状态对象 503；桶存在性/NoSuchKey 语义与 RustFS 一致；可切换 lockless/普通桶语义（普通桶默认）。
  5. **真实 vLLM 0.35 契约作业**：pytest marker `real_vllm`，在 A/B GPU VM 上以真实 vLLM 0.35.0 构造真实 `OffloadingSpec`/`TieringOffloadingManager`，用 `memoryview` 驱动 `RustFSKVTier`，覆盖 drain/close、reset_cache、lookup/plan、JobResult 时钟域、崩溃/重启。
  6. **构建流程**：release 设置 `opt-level=3, lto="thin", codegen-units=1`；增加 `RUSTFLAGS` 构建配置（默认 `-C target-cpu=x86-64-v3` 的发布构建需检查部署 CPU，另提供 SSE2 兼容构建脚本），SigV4 signing key 按日期缓存（WP-01/00 协同）；构建产物带 build_id；Docker 构建上下文排除 `*.so`、`__pycache__`、`dist`。
  7. **基准骨架**：新增 `benches/micro_engine/`（Rust 或 Python+Engine 微基准，统计每对象 CPU、page-faults、syscall、DRAM、吞吐、p99）、`benches/loopback_bench.sh`（本机 mocks3 或本地 RustFS 1.1.0 容器，20 MiB 行，4000 对象，4×512 键并发，io.threads=10、max_inflight_reads=32）与 `benches/real_report.md` 模板；支持 SSH 中继受限场景的“正确性 + 可观测性能”放行规则。
  8. **EF-13 绑核测试**：`numa.rs`/`lib.rs:1222-1228` 记录 `sched_setaffinity` 失败并告警，测试掩码、交集、EINVAL（mock/直接调用测试），多 DP 同机不同 CPU 组策略写入配置文档。
- **依赖**：无；其他所有 WP 以本项目为测试基础。
- **风险**：mock 改造范围大、可能暴露既有测试对错误契约的依赖；先在分支运行并修复测试；真实 vLLM 测试需 GPU/驱动环境，先提供 CPU 可构造部分与 GPU 标记分层。
- **回滚**：按文件保留旧 mock 目录备份分支；CI 先“非阻塞观察”一个提交再切强制；基准脚本独立目录不影响运行代码。

### 阶段 1：P0 阻断与零拷贝主线

#### WP-01 GET 零拷贝与流式校验（ZC-1、ZC-2 残留、ZC-3、ZC-4、R2-25、R2-23、R2-35 读侧，保护 ZC-5）

- **文件:行**
  - `crates/kvs3-common/src/s3/http1.rs:66-190`（连接池/请求）、`:210-297`（`read_response`）、`:457-523`（call/get/put）、`:525-620`。
  - `crates/kvs3-engine/src/slots.rs:27-95`；`get.rs:36-265`；`verify.rs:40-95`；`crates/kvs3-common/src/xxh3.rs:1-60`；`lib.rs:1326-1388`（submit_get）、`lib.rs:957-1025`（dispatcher 协同）、`:1532-1666`（drain/close）。
  - `Cargo.toml:38-44`、CI/Docker 构建 `RUSTFLAGS`。
  - 测试：`http1.rs` 单测、`get.rs` 单测/集成、`tests/engine/test_engine.py`。
- **设计**（详见 §3 D-1）
  1. 拆分 `read_head` 与 body reader；新增 `S3Store::get_into`、`get_with_limit`（返回流/写入目标），`get()` 仅用于小对象并强制上限。
  2. GET 流程：写头→读头→**头预校验**（status、无 chunked、CL==row_bytes、ns/key/parent/xxh3 长度、可选 MAC 前置校验）→未通过绝不触碰槽位→通过后前缀拷贝+`stream.read` 直接写入 `SlotRegion::slot_mut(slot)`→每次读到数据立即 `Xxh3::update`→读满后 digest 比对→成功才归还连接，失败关闭连接。
  3. `SlotRegion` 增加受控可变借用接口（`slot_mut`/`with_slot_write`），移除 `read_slot` 拷贝用于 PUT；保留 `slot_slice` 给 PUT；`write_slot` 仅测试/兼容；确保 `SlotRegion` 非 Copy、不跨 close 持有。
  4. 截止期：整个 `fetch_one` 在 `timeout_at` 内；字节写入只在 future 内发生，future 被丢弃后无迟到写入（FACTS 19）；取消/超时不标 absent、不上报 corrupt。
  5. 读失败原因分类与本地冷却（R2-23）：Parent 不匹配、403、SlowDownRead 写本地负缓存 60–600 s（独立 absent，不上报）；同一键跨 ≥N 分钟重复 5xx/403 上报 suspect 由 WP-04 复核；保留 404 NoSuchKey 才上报 absent。
  6. R2-35：对象级调度中某作业首个非 OK 对象后停止继续发起该作业新对象，剩余记 FAIL_CANCELLED/CANCELLED；每批/每对象开始前检查读熔断。
  7. ZC-4：流式 Xxh3；发布构建启用 AVX2（`-C target-cpu=x86-64-v3` 或运行时检测后选择已编译版本），保留 SSE2 回退；实测两版本吞吐并写入报告。
  8. ZC-2/R2-25：禁用 64 KiB 中转与 `vec![0u8;65536]`；任何缓冲 GET 按 `with_capacity(min(CL, cap))` 上限预分配、直接读入 spare capacity；kvcat 快照/LIST 等调用分别设上限（见 WP-04）。
  9. 保护 ZC-5：PUT 仍取许可后 `slot_slice` 计算 xxh3 并直接 `s3.put`，禁止恢复 `to_vec`；补回归测试断言 PUT 不分配/不拷贝整行。
- **依赖**：WP-00 测试骨架；SA-1/SA-2 已修（保持）；WP-02 对象级调度可并行实施但联调需合并；WP-04 快照读/复核调用方。
- **风险**：直接写 vLLM mmap 槽位的内存安全风险最高；必须严格遵循“槽位在 complete_write 前不可读、失败后释放不再写、drain/close 等待 active_jobs==0”；用 miri/ASAN 可选、ASAN Python 注入、并发取消单测覆盖。
- **回滚**：保留 `get()` 旧路径为 feature flag/运行时开关（默认新路径），若真实机出现校验/内存异常可切回缓冲路径并记录事件；`SlotRegion` 接口变更单提交可独立回退。

#### WP-02 调度、预算、写链、熔断与 claim 语义（EF-2/3/4/5/6/10/12、R2-08/11/18/19/22/33/37、I-3、SA-1 残留、C-10 残留）

- **文件:行**
  - `crates/kvs3-engine/src/lib.rs:77-110`（job 结构）、`:957-1025`（dispatcher）、`:1326-1463`（submit）、`:1532-1610`（drain）、`:199-342`（readiness/stats）。
  - `crates/kvs3-engine/src/get.rs:36-265`；`put.rs:27-326`；`budget.rs:1-162`；`breaker.rs:1-120`；`sched.rs:1-52`；`kvcat_client.rs:22-60, 92-149`。
  - `python/kvs3/policies.py:48-244`；`request_state.py:1-86`；`vllm_tier.py:233-333`；`deploy/vllm/*.json:15-60`。
  - `crates/kvs3-kvcat/src/state.rs:630-698, 931-945`、`api.rs:138-151`。
- **设计**（详见 §3 D-8）
  1. **对象级全局调度**：移除作业级 `max_active_reads` 上限与 K_WAY join_all 锁步；改为全局 `FuturesUnordered/JoinSet` 维护最多 `max_inflight_reads` 个对象任务；每个对象独立完成、立即补位；作业内 `remaining_bytes` 随对象完成递减；SRPT 排序使用 `剩余字节/(1+wait/AGING_TAU)` + 截止期紧迫度；排队作业入队检查与定时检查 `now>=deadline` 或按吞吐预估不可按期完成→直接 `FAIL_CANCELLED` 完成，不发起 I/O；作业完成仅在全部对象结束/取消后聚合。
  2. **准入 q**：`inflight_read_bytes` 与准入 q 计入所有未完成队列/活跃作业剩余字节（含排队），按 SRPT 排在前面的字节量；`ReqState.deadline_s` 自提交起算；Completion 区分 QUEUE_EXPIRED 与 TRANSFER_TIMEOUT；`seconds`/request_seconds 记录提交→完成总时长（另导出执行时长与排队时长）。
  3. **写调度（R2-19）**：出队条件恢复为 `q.reads.is_empty()`，保留 `max_inflight_puts`；如避让读则采用“读队列空或写令牌充足时始终允许最小在途 PUT / 最老排队 PUT 超过 0.5 s 强制启动 1 个”之一（选老化+最小写份额）；PUT 截止期改为自提交起算；排队超期直接 FAIL_TRANSIENT/FAIL_CANCELLED（不写、释放 pin 与 inflight_write_bytes），导出排队时长。
  4. **预算（EF-4/5）**：`Q_max` 下限至少 `max(K_WAY, 1)*row_bytes` 或按 grant 的并发行数；先预算/预留字节再取 per-object 许可（或等待期间不占许可）；`Notified` 在检查前创建并 `enable()`；sample_tick/心跳/存款释放后 `notify_waiters`；空闲窗口 EMA 回到 grant；`read_demand` 上报近期实际需求速率（带下限），kvcat `weighted_max_min` 改为工作守恒（`grant_i = link - Σ其他近期实际用量` 与需求约束）或按需求权重分配；`st.admitted` 带有效期。
  5. **写令牌与 L3（EF-6/R2-33）**：令牌桶容量至少覆盖典型 cascade 作业或 `frontier_window` 行数（可配置 burst），按请求公平/按作业预留；超额键不丢弃而是登记 pending/排队（受 max_pending_bytes 约束）或允许短时透支；L5 截断仅关闭当前作业，**不**把 `store_frontier_ok` 永久置 False；L3 发现父键缺失只拒绝本作业并保留 pending；vLLM 背压丢弃后下个作业能补写缺失父键；FakeEngine 支持 pending；补“作业 N 截断→作业 N+1 仍可写”回归单测。
  6. **熔断（EF-10/C-6/R2-37）**：样本计数改 1 s 分桶环形计数 + 固定对数桶直方图或滚动子窗口，O(1) 更新；p99 在 timer 定期计算，修正下标公式（`ceil(p*n)-1` 有界且小样本不取最大值）；读/写熔断状态用原子状态 + open_until 供 read_ready/write_ready 无锁读取；读、写探针分别记录结果；PUT 超时、put_sem 超时、连接失败计入写熔断并按并发度设最小样本/连续失败阈值；截止期取消不记错误。
  7. **claim 语义与背压（R2-11/R2-08）**：结果码新增 `FAIL_SKIPPED`（busy/tombstoned/策略未写/claim 不可用按跳过处理）、`FAIL_TRANSIENT`（真实 5xx/超时/截断）、`FAIL_CONFIG`、`FAIL_CANCELLED`、`FAIL_NOT_FOUND`、`FAIL_CORRUPT`、`FAIL_LOCAL`；`Completion.ok` 表示该键是否由本层写入/拥有，新增逐键 failures 码；Python 的 JobResult `success` 只反映层健康（仅 transient/config/corrupt 失败置 False；skipped/exists = True、transfer_bytes 实际写入字节）；模板移除 `failure_threshold` 或按 §3 D-8 重标定 `high_water_s/low_water_s`（I-3）；claim/publish/release 使用独立超时（1 s/0.5 s）；claim 超时/长度不符/取消/关闭路径对所有已授予未写成键 best-effort release（owner 匹配幂等）；claim 结果匹配前先收集 granted 键用于 release。
  8. **EF-12 与 C-8**：PUT 作业完成每个键后先构造 Completion；publish 移到有界异步发布器（等待队列按条数/字节上限、每批 ≤500 键/≤256 KiB、失败指数退避、413 分片重试），publish 失败不影响 JobResult success；report 失败回填有界缓冲，frontier 上报失败不静默丢弃；kvcat 显式 `DefaultBodyLimit`（如 32 MiB）与可识别错误。
  9. **R2-37/SA-1 残留**：run_put_job 每键前检查 `is_write_ready()`/写熔断/队列等待超过阈值；写不就绪时 dispatcher 批量快速失败排队 PUT；`max_pending_bytes` 增加按时间上限；drain 等 active_jobs==0 的日志与上限按 put_timeout 设计，不出现无限等待。
  10. **SA-3 补充**：完成上报与计数用 RAII guard；dispatcher/后台循环 catch_unwind；锁访问改 `unwrap_or_else(PoisonError::into_inner)` 或 parking_lot；pymethod 边界返回 RuntimeError 而非 PanicException；close 后调用返回错误。
- **依赖**：WP-00 覆盖/测试；WP-03 的 Completion 新字段协议可与本 WP 同提交；WP-01 对象级调度共用；WP-07 模板/IAM。
- **风险**：调度与背压语义改动影响极大，需用真实 vLLM 管理器与 mocks3 对比旧实现；claim 语义改动需同步 Python 指标与 vLLM `successful_keys` 契约。
- **回滚**：调度器、breaker、claim 结果码分三个子提交并可单独 revert；保留旧模式开关（仅短时灰度）用于对比；真实机先静态/fenced 隔离桶。
- **验收**：R2-18 32K 请求在 4×128K 满载下不再等 13.7 s 后整批取消（可抢占/过期及时）；读写饥饿消除；两实例并发同前缀 cascade 失败计数为 0；EF-10 record CPU 占比 <1%；作业 N 截断后 N+1 可写；PUT 超时能快速打开写熔断并使 pause/sleep 有界完成。

#### WP-04 CONTROL 零拷贝快照/增量与 kvcat 规模化（ZC-6、EF-8 残留、EF-9、R2-04/07/20/21/27/32/34、ST-2 残留、C-4/EF-7 残留、C-8 部分）

- **文件:行**
  - `crates/kvs3-kvcat/src/state.rs:88-290`（NsState/计数/delta/objs）、`:533-628`（ensure_ns/snapshot/delta）、`:930-1045`（epoch/retire）；`gc.rs:55-360`；`snapshot.rs:15-139`；`reconcile.rs:63-280`；`main.rs:111-135,173-202`；`api.rs:20-110,174-220`；`config.rs:39-50,86-89`。
  - `crates/kvs3-engine/src/lib.rs:616-675`（delta_loop）、`:646-662`（410）、`kvcat_client.rs:57-90,162-179`；`crates/kvs3-common/src/fuse16.rs:15-205`。
  - `crates/kvs3-common/src/s3/http1.rs:210-297,597+`（snapshot 下载需流式）、`crates/kvs3-kvcat/src/shares.rs`。
- **设计**（详见 §3 D-3、D-4）
  1. **增量维护计数与索引**：NsState 维护 `present_count/tomb_count/total_phys_bytes/tomb_phys_bytes` 与叶子堆；`child_count`、key 共享 `Arc<str>`/紧凑键、`BTreeSet` 有序键索引；`insert_present/access/tombstone/purge` O(1) 更新计数/叶子堆；父节点 child_count 归零时按自身 `t_access/class` 立即入堆，同一 tick 内继续弹出直到满足 need；淘汰锁存：usage>hw 后以 lw（或更保守目标）为目标跨 tick 完成，直到回收/statvfs 回落；删除宽限期内不重复淘汰；R2-32 记录已 purge 尚未回收字节与 purge 时间/冷却，在 statvfs 回落前从 need 扣除；限制每 tick 批量大小（如 ≤2000 对象/≤单 delta），锁外排序/构建，短锁分批。
  2. **单 delta 与 purge 不追加**：GC 一次批量墓碑合并为一条 delta（一条日志条目，`removes: Vec<Key>`）；publish 大批量也合并为一条；purge 不再追加 delta；`append_delta` 使用 `cfg.delta_log_capacity` 且按时间/条数保留足够窗口（例如 ≥ max(10 min 写入量, 持久化周期 ×2)），超限前返回 410 仅在确实越窗时；GC 后更新快照缓存与 S3 持久化（至少下一周期/即时触发）。
  3. **二进制快照（ZC-6）**：定义 `KVS3SNAP` 二进制格式（§3 D-3）；kvcat 后台快照器在 seq 变化时节流重建（不在请求内全量构建）；维护 `Arc<Bytes>` 预序列化缓存，`/snapshot` 以 `Content-Length` + `Body::from(Bytes)` 返回零额外拷贝；构建时在短读锁取 `Vec<Arc<str>>` 有序键（不 clone String、不在锁内 sort），锁外 Fuse16::build 与二进制序列化；构建期间 seq 变化保留新结果并持续追平；初始快照在加载后构建，未就绪返回 503+Retry-After（引擎退避）。
  4. **引擎侧零拷贝解码与 S3 回退**：snapshot 请求按调用传秒级超时（5–10 s），响应按头校验 magic/version/ns/长度上限，直接分配 `Vec<u16>`/`Vec<u8>` 并 `read_exact_into`（bytemuck 视图），无 serde String/base64 中间层；S3 `snap-latest` 同步写二进制并带 seq/generation；引擎支持旧 JSON 快照一次性迁移读取并写回新格式；410 处理为指数退避+告警，`catalog_down_start` 语义修正（S3 回退成功仍按 snapshot seq 计算 lag）。
  5. **复核队列（R2-07）**：移出 `gc_tick`，独立任务并发 4–8、FIFO+HashSet 去重、单次超时 1–2 s；先 HEAD 比较 `Content-Length`/`x-amz-meta-kv-*` 头（头部原因直接确认）；仅需要 body 时流式读取并计算 xxh3 不整对象缓冲；每实例限速/负缓存 10 min/统计确认与驳回；配置 MAC 时校验 kv-mac；失败回队；GC 每次复核/删除后重新取 `real_now_ms()`，interval 改 `MissedTickBehavior::Delay`。
  6. **EF-9/ST-2 去全表操作**：`report()` frontier 过期/容量裁剪移到 GC/后台增量；claims/child_count/frontier 只清理目标项（时间索引/队列），不做每 tick 全表 retain；`persist_state` 改为读锁内短拷贝/流式或按脏 ns 增量；metrics Vec 改为有界计数器/直方图；按 ns 分锁（`DashMap`/每 ns `Arc<RwLock<NsState>>` 或全局 map 短锁+每 ns 内锁），长构建放 `spawn_blocking`。
  7. **ns 回收与清理（R2-34）**：记录 ns last_active、活跃实例引用、对象/墓碑归零与宽限期后，删除 NsState 及 kvcat-meta 中 state/snap 文件；未知 ns 的只读请求不创建条目；`persist_all` 只写脏 ns；大批 purge 后 shrink_to_fit；`retire` 清描述符 fp（与 WP-05 协同）。
  8. **R2-07/21/32/27 测试**：构造冷热链对照旧逐次重扫参考实现断言 LRU 行为；mock_usage 触发 GC 断言 delta 条数、全舰队 410 次数=0（或退避有界）、快照缓存命中；500 万对象规模下 GC tick 各段持锁 p99 目标（<50 ms，claim/API 不超时）；复核队列压力测试。
- **依赖**：WP-00 mocks3/故障注入；WP-06 S3 HTTP 超时/keepalive；WP-05 snapshot generation 字段需与 epoch 分区约定一致；WP-02 引擎 snapshot 调用与 Completion 独立。
- **风险**：GC 与快照并发/一致性最复杂；二进制格式与过期 JSON 迁移风险；内存索引额外开销。需基准与大规模灌入测试、状态机单测、格式版本校验。
- **回滚**：二进制快照版本号/内容类型协商，保留旧 JSON 解码 fallback 一个版本；GC 叶子堆可通过配置关闭切回“逐次扫描”仅用于诊断（不用于生产通过）；各子提交可拆分回退。
- **验收**：ZC-6 全链路无 JSON/base64 拷贝；GC 批量墓碑不再造成 410 风暴；600 万对象下每 tick 持锁 <50 ms 且无全表扫描；R2-04 热/冷链淘汰比例符合 LRU 参考；R2-32 多淘汰 ≤1 层；R2-34 旧 ns 回收；`delta_log_capacity`/`s3_timeout_ms` 生效。

#### WP-05 fenced 权重栅栏与 epoch/ns 隔离（R2-01/02/03/05/06/17/28、C-3/C-13/C-15/C-16 残留）

- **文件:行**
  - `crates/kvs3-engine/src/lib.rs:517-614`（initial_init/background_init）、`:677-801`（heartbeat/切换）、`:1618-1634`（fence）、`:1532-1610`（drain）；`crates/kvs3-engine/src/kvcat_client.rs:22-60, 78-90`；`crates/kvs3-engine/src/config.rs:150-200`；`crates/kvs3-common/src/ns.rs:1-200`。
  - `crates/kvs3-kvcat/src/state.rs:790-830, 947-1045`；`api.rs:166-171, 250-270`；`deploy/kvcat/kvcat.toml`、`deploy/iam/kvcat-policy.json`（与 WP-07 协同）。
  - `python/kvs3/vllm_tier.py:102-147, 338-402`；`namespace.py:54-92`；`compat.py:24-27`。
- **设计**（详见 §3 D-5）
  1. **epoch 键分区与代际**：epoch 文件键改为按数据桶/模型分区的 `_epoch/<s3_bucket>.json`（由 IAM 覆盖，同时解决 R2-01/R2-10），内容包含 `epoch, generation_id, s3_bucket, model_fp, updated_at_ms`；bump 用 ETag/条件写（`If-Match`）或单写者+写后回读校验重试，返回新 epoch+generation；加载校验归属与单调性：`epoch = max(file.epoch, 已加载描述符最大 fenced:N)`，小于描述符最大值拒绝或升级并告警；ns 字段加入 `weights_generation`（随机代际/权重指纹），旧 epoch 数字永远不会映射回旧 ns；`weights_epoch=fenced:{epoch}:{gen8}` 或 `weights_epoch` + `weights_generation` 两字段纳入 ns_id；Python `Namespace.build` 支持传入 epoch+generation，Rust `recompute_for_epoch` 只替换这两个字段且排除 `none_hash_fp`（保留 C-15 修复）。
  2. **两阶段切换（R2-02）**：heartbeat 发现 `r.epoch > local` 时不立即改 `local_epoch`/ns/清 presence；在临时变量计算候选 `new_ns/new_epoch/new_gen`，先向 kvcat register（带 descriptor）与 fetch_snapshot（新 ns，允许 S3 snap-latest 回退并校验 `snap.ns == new_ns`，再用 delta 追平），全部成功后在控制锁内原子提交 `ns_id/local_epoch/generation/presence(新实例)/frontier/report_buf/fenced=false/pending=None`；任何一步失败保留 fenced，设置 `pending_epoch` 并按指数退避（1→30 s）重试、计数与导出 gauge，心跳不把新 epoch 当已提交；register 幂等；切换成功仅清除切换开始前已存在的 drain（用 `drain_seq` 快照比较）。
  3. **drain 栅栏语义（R2-28/R2-05）**：`fence()` 记录 `drain_seq +=1`、`drain_observed_epoch = 当前已见全局 epoch`、`drain_ts`，设置 `fenced=true,drain_fenced=true`；采纳全局 epoch E 必须满足：fenced && 该 drain 观察到 E（即 drain 在 bump 之后）或存在显式权重版本声明（新增引擎方法 `notify_weights_loaded(epoch, generation)` 与受控文件/工具 `kvs3-weights-loaded`；vLLM 权重更新脚本在加载完成后写 `/run/kvs3/weights-generation` 并调用 bump；RL sleep/resume 流程用该工具；没有显式声明时保持 fenced 并告警）。init 完成时若 `drain_fenced` 或 `drain_seq` 在 init 期间变更，保持 fenced=true；只有观察到严格更大 epoch 且满足栅栏条件才解除；切换期间发生的新 drain 不被清除。
  4. **调用超时（R2-03）**：`KvcatClient` 删除固定 200 ms；按方法传超时：snapshot 5–10 s（流式下载）、register/claim/publish 1 s、delta/heartbeat 1 s、release 0.5 s、epoch 1 s；删除无效外层包装或改为统一 deadline；fenced 模式在已取得 epoch 后允许同 ns 的 S3 snap-latest 回退（不破坏权重隔离，因 ns 含 generation）。
  5. **none_hash（R2-06）**：构造期可确定的字段纳入 ns：`vllm_prefix_hash_algo`、`pythonhashseed_fingerprint`（是否设置及哈希，不含裸种子）等；本地校验期望 NONE_HASH/算法；kvcat 提供 `POST /v1/admin/ns/<ns>/reset-none-hash` 与 `retire` 清 fp；409 响应携带已存 fp；miss_only 实例周期重注册（30–60 s）并告警；导出 `miss_only` gauge。
  6. **可观测（R2-17）**：`RustFSKVTier.ns_id` 与 `config_info()` 使用引擎当前 ns；导出 `current_ns_id`/`current_epoch`/`fenced`/`switch_pending` gauge/日志。
  7. **隔离测试**：fenced 用独立测试配置/隔离桶/专用 kvcat-meta 分区，不污染生产桶；真实门禁覆盖：bump→drain→切换成功、切换中 kvcat 503 重试后成功、sleep drain 后无权重变化 bump 不应切换、init 重试期间 fence 保持、kvcat 重启 epoch 回退检测、双 kvcat 共用 meta 检测/拒绝。
- **依赖**：WP-06 超时/持久化基础；WP-07 epoch IAM/模板与 meta 分区；WP-04 snapshot S3 fallback 格式与 generation；WP-00 测试。
- **风险**：权重/epoch 语义错会静默污染输出，必须 fail-closed；保留旧 `_epoch.json` 迁移读取（按最大描述符）并告警；真实机验证须严格隔离、明确不启用 fenced 直到全部测试过。
- **回滚**：`weights_epoch=fenced` 默认 lint/启动校验在不满足新条件时拒绝；可回退到 static（不丢正确性）；epoch 文件新键布局与旧键兼容读取一次后迁移；两阶段切换失败只保持 fenced 不会损坏数据。

#### WP-06 S3/kvcat HTTP 客户端、kvcat 持久化/启动恢复（EF-14、R2-09/14/27/30、C-9 残留、C-2 部分）

- **文件:行**
  - `crates/kvs3-common/src/s3/http1.rs:30-190`（HttpClient 池/请求/重试）、`:210-297`、`:299-356`（parse_delete_result）、`:457-620`。
  - `crates/kvs3-kvcat/src/main.rs:90-204`；`snapshot.rs:59-139`；`reconcile.rs:63-280`；`gc.rs:70,315`；`crates/kvs3-engine/src/kvcat_client.rs:1-179`。
  - `crates/kvs3-engine/src/lib.rs:548-570`（凭据/启动探测）、`:1160-1190`（start）、`:596-614`。
  - `crates/kvs3-kvcat/src/config.rs`；`deploy/iam/*`（策略兼容）。
- **设计**
  1. **HttpClient 全链路**：池大小使用 `io.connections`（默认 8 兼容但生效），每 host 空闲连接上限可配；SO_KEEPALIVE=1、TCP_KEEPIDLE/INTVL/CNT、可选 TCP_USER_TIMEOUT；读/写超时、连接超时、请求总 deadline 全部可配；不再出现“仅 10 s 连接超时、读永久挂起”；区分连接错误/超时/HTTP 状态；池化 stale 连接首错仅对幂等 GET/HEAD 重发一次，静默断连通过 keepalive/读超时在可控时间内触发，不阻塞到 fetch_deadline。
  2. **重试策略**：GET/HEAD 网络错误或 503 可退避重试（次数/总时长受调用 deadline 约束，读取响应体前失败才重试）；PUT 503/429 按 Retry-After/指数退避，保持槽位 pin，越过 deadline 立即停止；4xx 不重试并正确分类；DELETE/list 等按调用策略。
  3. **Edit DeleteObjects 解析（R2-09）**：按 XML 元素名解析 `Deleted/Error` 的 `Key/Code/VersionId/DeleteMarker`，不依赖顺序；覆盖 RustFS legacy（Code 在前/DeleteMarker 在前）与 AWS 顺序测试；mocks3 对应输出。
  4. **kvcat 所有 S3 调用超时**：封装 `call_with_timeout(cfg.s3_timeout_ms)` 用于 epoch 读写、DeleteObjects、复核、持久化 PUT/GET/LIST、reconcile；超过重试上限报错并告警，不静默；HTTP 客户端读超时兜底。
  5. **启动恢复（R2-14/R2-30）**：`load_all_persisted` 返回 `Result`：LIST 非 200/传输错误、state GET 404 之外错误、解码/解析失败均为错误；在 bind 前对 transient 做有界退避重试（1→30 s，可配），超限退出；仅确定性 403/配置错误带 IAM 提示退出；加载失败的 ns 记录 `failed_load` 标记，禁写持久化直到成功重新加载；state 文件带版本号/seq/generation，拒绝降级；`list_persisted_namespaces` 跳过 `_epoch` 等保留键；`epoch load` 在 static 模式非致命（降级告警），fenced 模式致命重试。
  6. **优雅退出与对账**：接入 SIGTERM/SIGINT `with_graceful_shutdown`，退出前限时 `persist_all`（必要时写 snap-latest）并标注 generation；reconcile 后台执行（初始不阻塞 bind）、跳过 Tomb、HEAD 非 404 不判删、按 404/元数据不符才删、HEAD 并发 64、discover 用 delimiter/持久化+meta，不重复全量 LIST；失败不静默跳过；delta/snapshot 带 `kvcat_generation`，引擎发现代际变化强制重拉快照；持久化只写脏 ns、读锁短持/流式序列化，不再深拷贝大 NsState。
  7. **凭据刷新/启动探测（C-2 残留）**：S3Store 凭据可刷新（文件变更/reload 或 STS 过期前刷新），启动 `startup_probe` 真实 LIST 探测并按配置 warn/fail；FAIL_CONFIG 进入告警/miss_only（静态模式），不静默停用；日志与指标导出。
  8. **测试**：mocks3 故障注入：state GET 一次 503→kvcat 重试或拒绝启动且不覆盖；RustFS 挂起/延迟、空闲断连、503、413；DeleteObjects XML 两种顺序；优雅退出后重启状态不丢；大量对象持久化耗时与 RSS。
- **依赖**：WP-00 mocks3；WP-04 快照/索引；WP-05 epoch 键/超时接口；WP-07 配置/服务。
- **风险**：重试放大写流量/重复 PUT（普通桶幂等但需保持 claim 语义）；超时参数过紧影响慢存储；优雅退出可能阻塞。需按调用分级参数与真机故障演练。
- **回滚**：超时/keepalive/重试参数可配置回退；graceful shutdown 可开关；索引/快照格式与 WP-04 分开提交。

#### WP-07 部署、IAM、配置、迁移与安全（R2-10/12/13/14/15/24/26/29/31/36、SE-1/2/3/5、I-8/I-10 残留）

- **文件:行**
  - `deploy/rustfs/bucket-init.sh:1-33`；`deploy/rustfs/rustfs.env`、`rustfs.service`；`deploy/rustfs/irq.sh:1-15`。
  - `deploy/iam/instance-policy.json:1-46`、`kvcat-policy.json:1-42`；`deploy/kvcat/kvcat.toml:1-30`、`kvcat.service:1-13`；`deploy/vllm/*.json`；`docs/{install-deploy.md,config-reference.md,ops-runbook.md,protocol.md,model-adaptation.md}`；`deploy/README.md`、`deploy/docker/README.md`、`deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:20-35`。
  - `crates/kvs3-kvcat/src/config.rs:57-280`、`api.rs:44-103,238-262`；`python/kvs3/config.py:16-58,287-538`；`crates/kvs3-engine/src/config.rs:1-150`；`python/kvs3/tools/{configure.py,lint.py}`。
  - `crates/kvs3-kvcat/src/state.rs:947-1045`；`snapshot.rs:59-139`（kvcat-meta 分区键）；`crates/kvs3-engine/src/lib.rs:396-412,517-563`。
- **设计**（详见 §3 D-6、D-7）
  1. **bucket-init 修复（R2-13）**：`check_admin` 增加 `-H content-type: application/json --data-binary "$body"`，PUT durability/etag 传对应 JSON；GET 回读用 jq 断言 `.mode/.algorithm` 非 null 且等于目标；kvcat-meta 在循环前创建并保持 strict/继承 strict（文档示例移除 kvcat-meta 出 `KVS3_BUCKETS`）；create-bucket 只容忍 BucketAlreadyOwnedByYou；临时文件 mktemp；显式注入 admin 凭据；能力检测：RustFS 1.1.0 admin 特性缺失/400/404 时（1.0.7 兼容）按策略告警/跳过（默认严格失败，`KVS3_ALLOW_LEGACY_RUSTFS=1` 显式允许）；提供迁移模式清理旧 30 天 Expiration 并设置新规则。
  2. **IAM 最小权限（R2-12/R2-10/R2-29/SE-3）**：策略模板参数化 `bucket`/`meta_bucket`/`meta_prefix`/`epoch_key`；实例只授权本模型桶 `kv/*` Get/Put（去掉 Delete）、`_ns/*`（仅本桶、仅注册所需 Put/Get，评估是否由 kvcat 统一下发并去掉实例写权限）；ListBucket 改为 `StringLikeIfExists s3:prefix kv/*`（缺失对象披露检查返回 true→404，列举仍受限；若 RustFS 1.0.7/1.1.0 行为不符则按 FACTS 事实 28 提供备选：去掉 prefix 条件并单测列举不越权，或 kvcat 复核用 LIST prefix 判存在）；kvcat 策略覆盖 `kvcat-meta/_epoch/<bucket>.json`（与 epoch 分区一致）及 `kvcat-meta/<bucket>/*`；meta 桶/桶名不硬编码；最小权限契约测试（mocks3 + 真实 RustFS 1.1.0 创建对应账号验证 200/403/404）。
  3. **kvcat-meta 按模型/桶隔离（R2-01/R2-29/R2-31）**：键布局 `kvcat-meta/<s3_bucket>/<ns>/state-latest.zst`、`.../snap-latest`、`_epoch/<s3_bucket>.json`；状态文件内写 `s3_bucket/model_fp/kvcat_id`；加载只接受本桶分区；启动/对账发现其他桶/模型的 ns 告警并拒绝启动（可配共享拓扑模式）；模板改为每模型一个 kvcat + `catalog_url`/`kvcat_meta_bucket`/`s3_bucket` 一一对应占位符；register 描述符增加 bucket/endpoint，不匹配返回 409 且实例 miss_only；lint `--fleet` 检查 catalog_url↔bucket 1:1；同步复用 WP-09 的桶用量/容量。
  4. **配置与凭据（R2-15/R2-24）**：kvcat Config 加 `#[serde(deny_unknown_fields)]`（同时各样例配置补齐）；非 insecure 要求 `auth_token(_file)` 与 `admin_token(_file)` 均存在、非空、互不相同、文件 0600/属主检查，删除 admin→data 回退；admin 路由独立监听（如 `admin_listen=127.0.0.1:7071`）或来源 IP 白名单 + 仅 admin token；engine `catalog_token_file` 0600 校验、token 不日志；Credentials/CredFile/Config 手写 Debug 脱敏。Python `_WRITE_KEYS` 加 `allow_unclaimed_writes` 并下发；`max_pending_bytes=0` 统一定义（推荐要求 ≥1，0 表示拒绝全部写入两层一致）；删除死条件。
  5. **安全残留（SE-2/SE-3/SE-5）**：SE-2 默认 `trust_client_hints=false`：无签名时忽略客户端 `kvs3`/`max_offload_tokens` 提示（仅允许 auto 默认/内部受信），或要求网关 HMAC 签名（共享密钥 0600，字段长度前缀）后才接受 shared/session/persist；文档网关为多租户必备；SE-3：`KVS3_MAC_KEY` 读取 0600 文件（环境变量兼容）、MAC v2 长度前缀/覆盖 body（启用时流式 keyed BLAKE3）或明确仅在多租户启用、文档化轮换、`kv-mac` 缺失策略；实例 IAM 按桶收紧；https 报错文案修正为仅 http；SE-5 文档脱敏 IP/主机名/路径/凭据引用、生成 token 前 `umask 077`、README 清理。
  6. **systemd/运维（R2-14/R2-36）**：`kvcat.service` 增加 `RestartSec=5`、`[Unit] StartLimitIntervalSec=0`、同机 `After/Wants=rustfs.service`；`irq.sh` 改为按 `/sys/class/net/$NIC/device/msi_irqs/` 枚举并写节点 CPU 列表（`/sys/devices/system/node/node$NUMA/cpulist` 或每队列不同 CPU），说明 irqbalance 要求。
  7. **文档同步（R2-26/R2-15/R2-24 等）**：最小 kvcat.toml 含双 token；默认监听 127.0.0.1 与多机显式 0.0.0.0；所有 admin/snapshot curl 加 Bearer；config-reference/protocol 补 catalog_token_file/catalog_meta_bucket/鉴权/`/v1/epoch`/claim release/新字段；Docker 手册安装 kvcat.token（0600）与 configure 覆盖参数；IAM 描述与模板一致；requires-python 3.12、对账语义（跳过 Tomb）同步；修正 dev-plan:2060、FINAL_PLAN:1106/1109-1110 等整改条款。
  8. **迁移**：提供 `docs/install-deploy.md` 迁移步骤与脚本：旧桶移除 Expiration、新策略/新键布局迁移（读取旧 `kvcat-meta/<ns>` 一次性迁移或空库重建说明）、旧 `_epoch.json` 迁移、旧 token 文件生成；升级顺序 kvcat→instances；回退步骤。
- **依赖**：WP-05 epoch 键布局；WP-04 meta 分区键；WP-00 mocks3 IAM 求值；WP-06 超时/重试。
- **风险**：IAM 条件行为在 RustFS 1.0.7/1.1.0 可能不同；golden 记录两版本验证；模板改动多需 golden/文档一致性测试。
- **回滚**：保留兼容读取旧 meta 键/旧 `_epoch.json` 一版；IAM 模板分阶段发布；`insecure` 仅测试配置，生产回滚不得降级鉴权。

### 阶段 2：零拷贝深化、契约与容量

#### WP-03 FFI 元数据零拷贝与引擎控制状态（ZC-7、EF-11、ST-1、R2-16 指标定义部分）

- **文件:行**
  - `crates/kvs3-engine/src/lib.rs:1255-1335`（contiguous_present/submit_get）、`:1390-1463`（submit_put/meta）、`:1466-1529`（poll/stats）、`:67-77`（job 结构）、`:1259-1310`（maybe_present/readiness）、`:803-905`（report/frontier）、`:904-955`（timer）。
  - `python/kvs3/vllm_tier.py:186-333`；`python/kvs3/policies.py:48-138,164-244`；`namespace.py:25-110`；`compat.py:40-45`；`metrics.py:1-191`；`request_state.py:1-86`；`crates/kvs3-engine/src/presence.rs:1-135`；`crates/kvs3-common/src/key.rs:27-63`。
- **设计**（详见 §3 D-2）
  1. **批量/借用 FFI**：新增 `lookup_many`/`contiguous_present_packed`、`maybe_present_many`、`maybe_present_for_write_many`、`try_take_write_bytes_many`、`frontier_count_many`、`note_frontier_packed`，参数用单个连续 `PyBackedBytes`/`&[u8]` 打包的 36 B OffloadKey（或长度前缀），Rust 切片切分，不再 `Vec<Vec<u8>>` 逐字节 PyLong；同步 lookup 调用不释放 GIL 的短路径保持无分配；异步 submit_get/submit_put 使用一次连续缓冲拷贝（每作业一次 memcpy 约 74 KB 级，可接受）存为 `Arc<[u8]> + offsets`，不再 `Vec<Vec<u8>>` 与重复 parent clone；chunk_ids 用 `PyReadonlyArray1<i32>`；`positions` 参数删除/打包。
  2. **父链与键计算**：`submit_get` 由 Rust 按有序键与 group 后缀和 skip_groups 推导父链（与 Python 语义单测对齐），去掉 Python `parents()` 每作业全前缀排序；`kid` 生成改为栈上 `[u8;67]` 格式化函数 `kid_with_stack`，lookup/存在性查询无堆字符串分配；上报/delta/对象键需要所有权时才分配 String。
  3. **Completion/指标**：`Completion.ok` 用 `PyBackedBytes`/`bytes` 或 `u8` 数组一次访问；新增 `failures`（与 Rust failure code 枚举对应）暴露给 Python，Python 按码统计与算 `success`；Python `get_finished_jobs` 单次读取；`_count_inflight` 用计数器维护；`stats()` 返回原子/快照值，未就绪判断用原子标志而非完整 stats；`metrics.py` 预构造 metric labels/常量 `MetricDef` 缓存，不再每步 `sorted(tuple)` 和每步重建；导出 `breaker_state/breaker_write_state/fenced/miss_only/ready/current_epoch/switch_pending/queue_wait/presence 表大小`（R2-16/R2-17）。
  4. **Python 状态缓存（EF-11）**：`ReqState` 增量维护有序前缀、`pos_map`、`prev_map`、`undecided` 区间，新键只追加/插入；`adполнit`/`plan` 共享排序结果不再每次 O(P log P) 全排序；`contiguous_present` 只查 `keys[cut/decided:]`；`Json` 元数据替换为紧凑打包数组/二进制（与 Rust parse 一致），单次序列化；`max_offload_tokens`/class 只从信任源解析。
  5. **ST-1 有界状态**：Presence 定期（如 5–30 min 或 |adds|+|removes| 超阈值）重拉快照/本地重建过滤器并整体替换（锁外构建）；`apply_snapshot` 裁剪生效；`own_writes`/`pending_writes` 清理；`frontier_counts` 加 TTL（与 FRONTIER_TTL_MS 对齐）或容量上限 LRU；`stats()` 导出各表大小；键内部用紧凑表示/共享；absent 上限与过期队列；pending_publishes 有界（WP-02）。
  6. **测试/基准**：timeit/benchmark `submit_get`、`contiguous_present`、lookup 2048 键、每键分配计数；Python unit 覆盖新函数 100% 行+分支；Rust 单测 packed 切分/父链/栈上 kid；真实 vLLM `memoryview` 回归确认无 Python 对象误用。
- **依赖**：WP-00 覆盖与真实 vLLM 测试；WP-02 Completion 新字段与调度；WP-04 snapshot 键布局（若改二进制 kid/compact key 需一致，建议保持 wire kid 字符串不变，只优化内存/分配）。
- **风险**：PyO3 接口与 Python 测试双改，易出现 GIL/生命周期错误；用 `PyBackedBytes` 借用不跨 FFI 返回；所有 unsafe/切片加单测；保持 wire 协议兼容。
- **回滚**：新旧 pymethod 可并存，Python 按 feature flag/版本探测选择；FFI 接口变更单提交可回退；指标/字段向后兼容。

#### WP-08 vLLM 0.35/main 兼容、网关与安全提示（I-1/2/3/4/5/6/11、C-14/17、SE-2 部分、TS 真实契约）

- **文件:行**
  - `python/kvs3/compat.py:1-62`；`vllm_tier.py:63-147, 184-230, 338-414`；`connector.py:1-19`；`namespace.py:25-110`；`policies.py:59-98,224-244`；`request_state.py:35-86`；`gateway/{classify.py,plugin.py}`；`tools/warmup.py:1-46`；`tools/configure.py`、`lint.py`。
  - `deploy/vllm/*.json`；`docs/model-adaptation.md:75`、`docs/install-deploy.md`、`docs/protocol.md`。
- **设计**
  1. **I-1**：`RustFSKVTier.__init__` 改 `if not compat.HAS_BG_INIT_HOOK or not getattr(offloading_spec, "async_init", False): self.start_background_init()`；幂等保护保留；测试 main/0.35 两形态。
  2. **I-2**：`compat.job_result` 对 main 的 `finished_at` 填 `time.monotonic()`（或 None 若允许）而非 UNIX 秒；加 `JobResult` 时钟域断言测试；Rust 可同时提供单调时间戳供 Python 转换，避免进程间时钟不一致。
  3. **I-4**：读取真实字段：`tp_size = spec.config.parallel.tp_size`；`mla_single_copy = spec.replicated_layout`；`tokens_per_chunk` 取唯一 group `tokens_per_block * blocks_per_chunk`（不唯一拒绝/降级并告警）；backpressure 只在 detector 为 `EMABackpressureDetector` 时读取公开/版本守护属性；`instance_id` 见 I-5；删除 `getattr` 静默假默认，缺失时明确配置错误；更新文档与 mock。
  4. **I-5**：`instance_id` 默认 `spec.config.engine_id`（可拼 hostname/DP rank），允许 TierConfig 顶层/namespace 显式覆盖，启动日志打印；kvcat `GET /v1/admin/instances` 列出实例/最后心跳/所有者，清理过期；claim/publish/owner 全链路一致。
  5. **I-6**：`connector.py` 导入改真实路径；`likely_cold_hit` 按 vLLM 规则构造 `make_offload_key(block_hashes[hashes_per_chunk-1], first_attention_group)`（考虑 GPU 前缀命中后首块）；单测用真实 block hash；CI `import kvs3.connector` 冒烟。
  6. **I-11/C-17/SE-2**：warmup 请求加正值 priority 并放 `max_offload_tokens` 到 `kv_transfer_params`，文档要求 priority 调度策略；网关 tokenizer 必填（从模型目录加载）并补单测，允许受信内部调用（admin HMAC/白名单）保留 prefetch/never 与 class，不再无条件覆盖；请求提示默认不信任/签名校验（与 WP-07 协同）。
  7. **C-14**：`compat.prefix_keys` 过滤每组位置为 `tokens_per_chunk` 整数倍的键（main 用 `get_prefix_keys`）；`Namespace.parents/group_parent_map` 按组一致；父链不一致仅本地 MISS/FAIL_LOCAL（WP-01 已保证不上报）；构造时检测 `len(groups)>1` 或任何 `sliding_window_size_in_chunks` 非空→按 v1 范围进入 miss-only 或明确拒绝（可配置显式支持）；补混合/滑窗模型测试。
  8. **I-3**：模板背压参数按逐作业语义重标定（不紧于 vLLM NETWORK 默认 `high_water_s=0.05/low=0.025`，或移除 `failure_threshold` 仅保留水位），或禁用 vLLM 层背压仅用引擎预算；写文档与测试说明。
  9. **契约测试**：真实 vLLM 0.35 `OffloadingSpec`/`TieringOffloadingManager`/`memoryview`；main 形状 mock；全部新属性/签名负向测试。
- **依赖**：WP-00 mock 对齐；WP-07 配置/安全/文档；WP-02 背压语义与失败码。
- **风险**：vLLM main 快照变化、真实环境缺失；保留版本特性探测但失败要显式；模板背压改动需真机校准。
- **回滚**：兼容层按版本分支；模板参数可回退旧值（旧值不满足时 lint 警告）。

#### WP-09 DWPD、容量与共享拓扑（C-11、R2-32 度量、R2-31 协同）

- **文件:行**
  - `crates/kvs3-kvcat/src/dwpd.rs:86-101,228-262,286-319`；`state.rs:736-738,769-790`；`gc.rs:226-239`；`config.rs:99-108`；`main.rs:127-163`；`shares.rs`；`deploy/kvcat/kvcat.toml`；`docs/install-deploy.md:150-153`、`deploy/README.md`。
- **设计**
  1. **设备映射**：配置新增 `smart_devices` / `volumes` 实际块设备解析（mount→`/dev/...`、sysfs），`nvme smart-log` 失败告警/按配置拒绝启动；`write_meter_source=smart_log` 时不能静默恒 0；增加度量自检。
  2. **令牌消费/预算**：明确 `try_take` 与写令牌桶关系：在心跳/写账本真实扣减或删除未用概念；DWPD 24h/7 天告警与拒绝策略与预算一致。
  3. **多 kvcat 容量**：推荐每模型一个 kvcat + 每桶 `total_bytes`/quota 与桶级 usage（RustFS 1.1.0 bucket usage/统计 API 若可用；1.0.7 回退按配置 quota/statvfs 分摊并明确警告）；若单 kvcat 多桶维护 ns→bucket 映射（与 WP-07 二选一并文档化）；避免每个 kvcat 按全机 statvfs 重复计算 capacity/DWPD/份额；`lint --fleet` 检查重复配置。
  4. **R2-32 观测**：记录 purge 时间/字节、trash 残留采样、GcReport 指标，供 WP-04 扣除与验证。
- **依赖**：WP-07 拓扑/模板；WP-04 GC 字节口径；WP-06 对账。
- **风险**：真实 1.0.7 管理 API 缺失；采用可配置降级+告警并写入真机步骤。
- **回滚**：特征开关选择 usage 来源（statvfs/bucket/quota）；默认模板保持现有值但 lint 警告重复。

### 阶段 3：收尾、清理与全量签收

#### WP-10 清理旧债、死代码、文档与最终真实门禁（ST-3、ST-4、SA-3 剩余、SE-5 剩余、BD-2 剩余、R2-26 文档、总门禁）

- **文件:行**
  - `crates/kvs3-engine/src/lib.rs:1`、`rdma.rs:1-34`、`sched.rs`、`slots.rs`、`kvcat/src/main.rs:1`；`crates/kvs3-common/src/s3/mod.rs`、`sigv4.rs:188-257`。
  - `deploy/rustfs/irq.sh`、`deploy/README.md`、全部 `docs/*`、`README.md`、`dev-docs/kVS3-dev-plan.md`、`dev-docs/vLLM-KV-FINAL_PLAN.md` 整改条款。
  - `tests/env/` 新增真实门禁脚本、`benches/` 报告。
- **设计**
  1. **ST-3**：移除三个 crate 级 `#![allow(dead_code)]`；`io.connections` 生效（WP-06）；`prefix_closed` 作为 L3 开关真正实现或删除配置/文档；删除死代码（`pick_next_read`、`released` 若未用、`mark_absent` 导出若仅测试）；拆 `lib.rs` 为 `ffi.rs`/`loops.rs`/`init.rs`（可选）；移除 MemoryStore/sigv4_verify 生产导出（移到 test feature/support crate）。
  2. **ST-4**：项目不支持 RDMA：删除 `rdma.rs` 占位与 `release_token: 0` 假路径，或在 `rdma` feature 下启用时配置校验明确拒绝；`await_releases`/`deferred_release` 实现真实令牌注册/等待测试供未来异步 I/O（io_uring/MSG_ZEROCOPY）使用；文档明确未实现及接入时需 `x-amz-rdma-bytes-transferred`/`kv-len` 与 deferred_release 要求。
  3. **SA-3/SE-5/BD-2/R2-26 剩余**：PoisonError/catch_unwind 全覆盖；文档脱敏；SigV4 签名缓存与基准；文档/整改条款全面核对（含 dev-plan:2060、FINAL_PLAN:1106/1109-1110、config.py 文案、runbook 探针/对账/权限）。
  4. **最终真实门禁与签收**：运行 WP-00/§4 全部门禁与真实机脚本，生成证据文件（不提交凭据）与 perf 报告；逐项勾选 R2-01～37 与 R1 66 项追踪表；未通过项不得发布。

---

## 3. 关键设计决策

### D-1 GET：`read_head` → 预校验 → `get_into` 直写槽位 → 流式 xxh3（ZC-1/2/3/4、R2-25、SE-3）

1. **HTTP 客户端拆分**（`crates/kvs3-common/src/s3/http1.rs`）
   - `read_head(stream) -> Head { status, headers, prefix: SmallVec/Vec<u8> /*≤8 KiB body 前缀*/, keep_alive }`；拒绝 chunked/缺 Content-Length；头大小上限 256 KiB；错误响应只允许读取有界错误体（≤8 KiB）。
   - `GetInto` trait/API：
     ```rust
     pub struct GetExpectation<'a> {
         pub expected_len: usize,            // row_bytes
         pub ns_id: &'a str,
         pub key_id: &'a str,
         pub parent: Option<&'a str>,
         pub mac_key: Option<&'a [u8]>,      // 校验 kv-mac；可为空
     }
     impl S3Store {
       pub async fn get_into(&self, bucket:&str, key:&str,
          exp: &GetExpectation<'_>, dst: &mut [u8]) -> Result<GetIntoOutcome, StoreError>;
       pub async fn get_with_limit(&self, bucket:&str, key:&str, max_len: usize) -> Result<GetObject, StoreError>;
       pub async fn get_stream_hash(&self, ... ) // 仅校验无需保存（复核）
     }
     ```
   - `GetIntoOutcome` 包含 status/headers/xxh3 hex/bytes_read；404 NoSuchKey 解析错误体 `<Code>NoSuchKey</Code>`；其他非 200 归 `FAIL_TRANSIENT/FAIL_CONFIG` 与 WP-01 规则。
2. **流程**
   - 发送请求（SigV4 缓存签名密钥）。
   - 读头；若 status != 200：不触碰 `dst`；按状态/错误体分类并决定是否可复用连接（小错误体读净；否则关闭）。
   - 头部预校验（全部通过才写）：`transfer-encoding` 非 chunked；`content-length == expected_len`（R2-25：不等立即报 `VerifyReason::Len` 并关闭连接，不分配）; `x-amz-meta-kv-ns == ns_id`; `kv-key == key_id`; `x-amz-meta-kv-parent` 与期望一致（无父时缺失或 `-` 规则固定）; `kv-xxh3` 为 16 hex；若启用 MAC，先以头中 xxh3 字符串计算 MAC 与 `kv-mac` 比对（现在 MAC 输入为 ns/key/xxh3，前置计算等价；v2 流式 MAC 见 D-7，则在读取后校验）。
   - 通过后：`dst[..prefix.len()].copy_from_slice(prefix)`，初始化 `Xxh3::new()` 并 `update(prefix)`；循环 `stream.read(&mut dst[off..min(off+chunk, len)])`（单次读建议 1–4 MiB 上限以限制 poll 时长；异步 TCP read 由 tokio 驱动，写目标为槽位），每读到 n 字节立即 `update(&dst[off..off+n])`；超出/不足 expected 立即报错；读取循环中按需检查 deadline；future 被 `timeout_at` 丢弃后不再有写入。
   - 读满后 `xxh3_hex_digest == header kv-xxh3` 且长度正确；成功才将连接放回池；失败关闭连接。
3. **槽位访问**
   - `SlotRegion`：`pub unsafe fn slot_mut(&self, slot: i32) -> Result<&mut [u8], SlotError>` 或 `with_slot_write(slot, |s: &mut [u8]| ...)`；保持不变式“从 submit_load 到 JobResult 该槽位独占”；禁止 `SlotRegion: Copy/Clone`（Arc 共享只读元数据，写指针仅 engine 内部持有），`close()` 等待 `active_jobs==0` 后清空指针并 `shutdown_timeout`，Python 持有 memoryview 直到 close 后 release。
   - `write_slot` 仅保留 fork/tests；`read_slot` 删除；`slot_slice` 专用于 PUT（ZC-5）。
4. **流式哈希与 SIMD**
   - 使用 `xxhash_rust::xxh3::Xxh3::{new,update,digest}`；PUT 的 `xxh3_64` 同步更新为相同实现（一次性也可）。
   - 构建：默认 release `RUSTFLAGS="-C target-cpu=x86-64-v3"`（CI/Docker/文档），并在 `build-info` 记录目标特性；提供 SSE2 兼容构建参数；或者用 `is_x86_feature_detected!("avx2")` 在代码中派发两份编译单元（需 crate 支持，建议先用 target-cpu 并验证部署 CPU `lscpu`；基准列出 SSE2 vs AVX2）。
5. **不做中间缓冲**
   - 删除 `vec![0u8;65536]`；若保留缓冲 API，`Vec::with_capacity` 用 `expected.min(max_len)`，直接 `stream.read_buf(&mut buf.spare_capacity_mut()[..])` 或 `read_exact` 到预分配切片，然后 `set_len`；kvcat 快照/LIST 分别传 `max_len`（如 snapshot 根据头中 keys_count×2+header 或配置上限；LIST ≤64 MiB）。
6. **性能预期与验收**：每对象用户态从约 5.95 ms 降到约 1.05 ms（内核拷贝 inevitable ~2.1 ms 另计），DRAM 流量从 84–158 MB 降到约 21 MB；perf 基准记录 `memcpy`/缺页/syscall/xxh3 占比与吞吐（本地 loopback ≥ 链路目标，或达到本机存储/mocks3 上限的 ≥90%）。

### D-2 FFI 元数据零拷贝与批量接口（ZC-7、EF-11、ST-1）

1. **OffloadKey 打包格式**：Python 侧将一次调用所需的键拼接为 `bytes`：每个键 36 B（32 B block_hash + 4 B group u32 big-endian，与 vLLM OffloadKey 一致）；P=2048 时约 74 KB，一次 `PyBackedBytes` 零拷贝借用。Rust helper：
   ```rust
   fn keys_iter(buf: &[u8], key_len: usize) -> impl Iterator<Item=&[u8]>
   ```
   校验长度/`key_len==36`。
2. **新 pymethod 列表**（`crates/kvs3-engine/src/lib.rs`）
   - `contiguous_present_packed(keys_buf, key_len, start_idx) -> (bool /*contiguous from start*/, usize /*count*/)`：一次读锁，只用栈上 kid 查询（无堆分配）。
   - `maybe_present_many_packed(keys_buf) -> bytes/bitmap`；`maybe_present_for_write_many_packed`；`is_absent_many_packed`；`frontier_count_many_packed`；`note_frontier_packed(keys_buf, ...)`。
   - `try_take_write_bytes_many(n: usize, row_bytes) -> usize`（一次锁内批量扣减，返回实际可写数，配合 EF-6 预留/透支）。
   - `submit_get(job_id, chunk_ids: PyReadonlyArray1<i32>, keys_buf: &[u8], positions: PyReadonlyArray1<i32>, n: usize, prio, deadline_s)`：Rust 内部一次复制到 `Arc<[u8]>`（单次 memcpy）+ `keys_offsets`；按 `positions` 与 group 后缀计算父链（与 `group_parent_map` 完全一致：逐组前一个键，skip_groups 由参数传入）；每键父键用于 GET verify；不返回/不保存 `Vec<Vec<u8>>`。
   - `submit_put(job_id, chunk_ids: PyReadonlyArray1<i32>, keys_buf, meta_blob: &[u8], n)`：`meta_blob` 为紧凑二进制（每键 pos u64、parent_kid 定长、class u8、kid 定长 67；或长度前缀），Rust 直接切片解析（无 serde_json::Value DOM）；`pending_kids` 用栈上 kid 或单次分配一次性生成。
   - `mark_absent` 移除或仅测试；`verify_nonehash` 接收 bytes 借用；`poll`/`Completion`：`ok` 用 `PyBackedBytes`/`bytes` 或 `Vec<u8>` 一次导出，`failures: bytes`（每键 failure code 1 B），`submitted_at/monotonic_finished_at/queue_seconds`；`Completion` 属性访问不 clone list。
3. **kid 生成**
   - `kid_stack(key: &[u8]) -> ArrayString/[u8;67]`：`hex::encode_to_slice` 到栈上，再写 `-g{group}`；查询路径（presence/Fuse16/SipHash）传 `&str` 不分配；上报/发布/publish 时再 `String::from` 或复用一次性打包。
   - `Presence` map 继续以 kid 字符串为 key 但 lookup 用 `&str`；可后续内部改 `Box<[u8]>`/compact key，不改变 wire kid。
4. **Python 侧**
   - `policies.py`/`namespace.py`：`ReqState` 缓存 `ordered_prefix`、`pos_map`、`prev_map`；新键只增量插入并维护有序（可用 bisect）；`admit/plan` 复用；一次构造 packed keys buffer（`bytearray`/`b"".join` 或用 `array('i')` 转换），传给批量接口；`metrics.inc` 预构造常量 `Label`/tuple；`metrics.py` 缓存 metric defs，不每步重建；`_count_inflight` 计数维护；`get_stats` 不每步调重型 `stats()`（用原子/缓存）。
   - `vllm_tier.py`：`submit_load` 一次打包 keys/positions，不再 `[int(c) ...]` 列表与 Python `parents` 排序（或仅在需要时）；处理 Completion 读取一次字节数组；`_ready_denial_label` 用轻量 `readiness()`。
5. **测试**：Rust 单测 packed 切分/父链与 Python `group_parent_map` 对照；Python 单测 `contiguous_present_packed`、多键 plan、完成度为 100% 行/分支；基准 2048 键 `submit_get`、`contiguous_present`、lookup 总耗时目标：lookup 首轮 ≤4 ms、p99 ≤10 µs/块（FACTS 17），FFI 不再出现 `Vec<Vec<u8>>` 提取。

### D-3 CONTROL 二进制快照与单 delta（ZC-6、EF-8 残留、R2-21）

1. **快照格式 `KVS3SNAP`（v1）**
   ```
   magic[8] = "KVS3SNAP"
   version u16 = 1
   flags u16 (bit0 little endian u16)
   header_len u32 (following fields offset)
   ns_id_len u16, ns_id[ns_id_len]
   seq u64
   kvcat_generation u64
   keys_count u64
   n_segments u32
   segment_length u32
   fingerprints_len u64  // bytes; 必须 = (3*n_segments+8)*2? 由 Fuse16 规格确认
   header_crc32 u32
   fingerprints[bytes]   // little-endian u16 raw
   body_crc32 u32
   ```
   （以现有 `Fuse16` 布局为准定义精确字段；`Fuse16::serialize_into(&mut Vec<u8>)` / `from_le_bytes` 零拷贝视图；旧 JSON `{"seq","filter":{...base64...}}` 作为 v0 仅迁移读取。）
2. **kvcat 缓存与后台构建**
   - `SnapshotCache { seq, generation, bytes: Arc<Bytes>, built_at }` 每 ns；`GET /v1/ns/<ns>/snapshot` 直接 `Response` with `content-type: application/octet-stream`、`Content-Length`、`Body::from(bytes.clone())`（放回池无 memcpy）。
   - 后台任务/触发：publish/tombstone/purge 只更新 `snapshot_dirty_seq`；背景循环（例如 100–250 ms debounce，最小重建间隔 1 s，单 ns 同时最多 1 个构建）在短读锁下取 `Vec<Arc<str>>` 有序键与 seq/generation，锁外 Fuse16::build + 序列化，写锁内仅当 generation 未变回存；构建期间新变化最终追平；持久化 `snap-latest` 使用同一 bytes 写 S3（同步 seq/generation）。
   - 维护有序键：NsState 的 objs map 与有序 `BTreeSet<Arc<str>>`（或 `Vec<Arc<str>>` + dirty 合并）共享 key 字符串，插入/删除增量维护；不再每次 `present_keys().clone()+sort` 在锁内。
3. **引擎解码**
   - `fetch_snapshot`：调用超时 5–10 s；读取响应头校验 `content-type`/`Content-Length <= max_snapshot_bytes`；直接分配 `Vec<u16>`（或无额外拷贝的 `Bytes`→`bytemuck::cast_slice` 视图）并按 `read_exact_into` 读入；校验 magic/version/ns_id/seq/gen/CRC；构造 `Fuse16`（拥有 `Arc<[u16]>`/`Vec<u16>` 内部）并应用；无 serde/base64/u16 再收集。
   - S3 `snap-latest` 同样二进制；允许旧 JSON 读取升级（一次性），写回新格式；`catalog_down_start`/`catalog_lag_seconds` 按快照 seq 与当前时间正确计算。
4. **delta 协议**
   - `Delta { seq, generation, adds: Vec<ObjMeta>, removes: Vec<Key>, full_reset: bool }`；kvcat 每次批量操作生成一条日志条目：publish 一批一条（内部 adds 全部键）；GC 一批 tombstone 一条（removes 全部键）；purge 不追加；单条 delta 大小上限/分页策略：若一批过大（例如 >2000 键）按页发多个 delta 或 `DeltaPage`，但日志仍单条/按时间保留；`delta_log_capacity` 生效，日志至少保留 `max(capacity, 持久化周期×2, 覆盖快照滞后的时间)` 条内部量；410 仅在 `since < oldest-1`（且无 generation 变化）。
   - 引擎 `delta_loop`：响应体直接 `serde`/自定义紧凑二进制解析（或紧凑 JSON 单次），presence 写锁下批量 `apply_add/apply_remove`；ns 复核（C-16）：返回后检查 `current_ns_id`/generation 未变才提交 seq/adds；收到 410 指数退避（最大 30 s）+告警，拉取最新快照后继续；`kvcat_generation` 变化强制重载。
   - 序列化零额外拷贝：kvcat handler 直接 `Bytes::from(serde serialized into Vec once)` 或手写紧凑编码到预留 buffer；引擎从 body slice 直接反序列化结构体（无中间 `String`/`Value`）；小消息 claim/publish/heartbeat 同理单次 `serde_json::to_vec(&struct)`，删 `json!`+`to_value` 双序列化。
5. **默认体限制**：axum 显式 `DefaultBodyLimit::max(cfg.max_body_bytes)`（如 32 MiB），413 可识别；publish 客户端分块。

### D-4 GC 索引、单 delta、purge 不追加、trash 滞后与复核（R2-04/20/21/32/07、EF-7/8/9、C-4）

1. **NsState 增量数据结构**
   - `objs: HashMap<Arc<str>, ObjState>`（或 `IndexMap`），`sorted_keys: BTreeSet<Arc<str>>`。
   - 计数器：`present_count`, `tomb_count`, `total_phys_bytes`, `tomb_phys_bytes`（`len*ec` 物理字节），`pending_reclaim: VecDeque<(purged_at_ms, bytes)>` 或累计 `purged_unreclaimed_bytes`（按时间衰减/statvfs 回落确认）。
   - `child_count: HashMap<Arc<str>, u32>`（子键数）；`tomb_queue: BinaryHeap<Reverse<(due_ms, key)>>`（宽限期到期删除）或 BTreeMap 按 due_ms；`leaf_heap: BinaryHeap<Reverse<LeafKey>>`，`LeafKey=(class_order, t_access, key_arc, key_version)`；`key_version: HashMap<...>` 或 ObjState 带 version。
   - 维护规则：
     - `insert_present(key, parent, class, len, t_store, now)`：更新 objs、present_count、total_phys_bytes、tomb_phys 移除（若曾 Tomb）、child_count[parent]+=1、sorted_keys insert、若是叶子（无子）压入堆；若父从非叶子变为叶子（不会因新增子），无需。
     - `access(key, now)`：更新 t_access、version+=1、若叶子压新堆条目（旧条目惰性失效）；不改变总数。
     - `tombstone(key, now, now_ms)`：Objs Present→Tomb，present_count--, tomb_count++, total_phys→tomb_phys；due_ms=now+grace；child_count[parent]-=1（父在 heap 中的有效性通过 version/叶子状态惰性判断；如果父变叶子，可在 GC pop 中检查并 push；为同 tick 内可选中，tombstone 时立刻检查父并 push）；tomb_queue push；叶子堆条目失效（key 不再 Present）。
     - `purge(key)`：Tomb→删除，tomb_count--, tomb_phys -= len*ec；记录 pending_reclaim bytes+now；child_count 降到 0 remove；不追加 delta；sorted_keys remove；optionally shrink。
   - 叶子判定：`child_count.get(key)==0 && Present`；堆弹出时验证 objs 仍 Present 且叶子且 version 匹配。
2. **淘汰会话（锁存）**
   - `gc_tick`：
     1. 先执行到期删除（独立于 hw，tomb_queue due≤now 批量 DeleteObjects，每次 ≤1000 键，结果按 XML 名解析；确认 Deleted/NoSuchKey 才 purge；失败保留重试）。
     2. 计算 usage（statvfs/配置来源）与 `need`：若 previous session active 或 usage > hw，开始/继续会话；`target_phys = (usage_target? total - lw*total)` 物理字节；`need = target_phys - tomb_phys - adjusted_pending_reclaim - current_freed_in_session`；会话目标 lw，直到 `usage <= lw`（或无法回收/达到上限）；不在 hw 附近抖动。锁存状态保存在 state；`usage > hw` 开启，连续多 tick 到 lw 或确认无候选/回收停滞告警时结束。
     3. 选候选：在短写锁下从 leaf_heap 弹有效叶子直到达到本次批量上限（如 2000 个或字节接近目标、或 need 满足）；每弹一个墓碑后若其父变叶子把父压入堆并可在同 tick 继续选中（满足 R2-04 LRU 语义：按 class order、t_access 全局顺序，且允许父在子之后被选中，等价于叶约束下 LRU）；生成一个 `removes` 批量 delta；更新计数；锁内不做哈希全表/排序/克隆；锁外执行/排队删除。
     4. 删除在锁外（先宽限期，宽限期到期后的删除任务/下个 tick 或独立任务），burst 间隔采用 `MissedTickBehavior::Delay`；删除结果 `purge` 时为每个确认项更新计数并单个 delta 不追加；更新 snapshot dirty。
   - 复杂度：每淘汰对象 O(log N)，无每 tick 全表；每 tick 仅 O(batch log N) 持锁；`child_count` 查询只在被选中父检查/更新时。
3. **R2-32 trash 滞后**：purge 记录 `pending_reclaim`；每次 tick 用当前 statvfs used 实测与上次观测/总删除字节对比，若 used 未下降则继续扣除 pending（按 min(pending, observed_unreclaimed) 或冷却 60 s+）；提供 `gc_pending_reclaim_bytes` 指标；若连续多轮 used 不降且需要删除（R2-31 错桶）则停止淘汰并告警。
4. **复核队列（R2-07）**：
   - `verify_task` 独立 `VecDeque`+`HashSet` FIFO（容量 4096，超限按实例丢弃计数），并发 4–8，单次 HEAD 超时 1–2 s（s3_timeout_ms 上限），确认逻辑：HEAD 404→确认 absent（仅在 IAM 返回 404 时）；200 时对比 `Content-Length` 与 `x-amz-meta-kv-ns/kv-key/kv-xxh3/kv-len/kv-parent` 目录元数据；头部不符即可确认“头部类损坏”；原因含 xxh3 或头部一致时再流式 GET 计算 xxh3（使用 `get_stream_hash` 不缓冲整对象）；启用 MAC 时校验 kv-mac 否则将 mac 原因记为“上报方可疑”；转瞬时错误回队；通过/驳回负缓存 10 min；按 instance 限速与比率指标；确认后墓碑/tombstone（带真实 now_ms）；GC 的 `now_ms` 在复核后重取；队列任务不占 GC tick。

### D-5 fenced：两阶段提交、代际 ns、drain 栅栏与 epoch 分区（R2-01/02/03/05/06/17/28、C-3 残留）

1. **Epoch 文件与隔离**
   - 路径：`{kvcat_meta_bucket}/_epoch/{s3_bucket}.json`（由 IAM 显式授权；若 meta 已按模型分桶，也可 `_epoch/default.json` 但统一带 bucket 字段与键名）。
   - 内容：`{"epoch": N, "generation": "<uuid/random>", "s3_bucket": "...", "model_fp": "...", "updated_at_ms": ..., "kvcat_id": "..."}`
   - 加载：GET 200 校验 bucket/model_fp；`epoch = max(file.epoch, max_fenced_descriptor)`；若 file.epoch < descriptor max → 取 max 并告警/拒绝（不降级）；404 时按描述符最大值初始化并写入（带 generation）；写使用 `If-Match`/ETag 条件 PUT（不支持时：写前读 ETag、写后回读验证，冲突重试/单写者锁文件；1.0.7 兼容路径明确记录）；bump 每次生成新随机 generation，单调 epoch+1，条件失败重试；文件损坏/解析失败按 R2-14/R2-30 重试/退出。
   - ns 字段：静态 `weights_epoch` 不含 generation；fenced 模式设置 `weights_epoch=fenced:{epoch}` 与 `weights_generation={gen}`（纳入 canonical fields/ns_id）；Rust `recompute_for_epoch(epoch, generation)` 只改这两个字段，排除 `none_hash_fp`；Python `Namespace.build` 采用同规则；kvcat descriptor 保存。
2. **Engine 状态机**
   - 控制状态：`local_epoch, local_generation, ns_id, fenced, drain_fenced, drain_seq, last_seen_global_epoch, pending_switch: Option<(epoch,gen,ns_id)>`, `last_weights_declared: Option<(epoch,gen)>`。
   - `fence()`（drain_jobs/shutdown/reset）：`drain_seq += 1; drain_fenced=true; fenced=true; drain_observed_global_epoch=last_seen_global_epoch`。
   - 心跳响应或 `/v1/epoch` 发现 `r.epoch > local_epoch || (r.epoch==local && r.generation!=local_generation)`：
     - 仅当 `fenced && drain_fenced` 且满足栅栏绑定条件：`drain_observed_global_epoch >= r.epoch`（drain 发生在该 bump 之后被观察到）**或** `last_weights_declared == (r.epoch, r.generation)`（显式声明已加载新权重）；否则保持 fenced，记录日志/指标。
     - 条件满足进入 `pending_switch`：
       1. 计算候选 ns（新 epoch+gen），不修改当前 presence/local_epoch。
       2. 向 kvcat `register`（descriptor 含新 ns/epoch/gen）带 1 s 超时，失败→保持 pending 重试（退避 0.5→30 s），不上报新 local epoch。
       3. `fetch_snapshot(new_ns, allow_s3_fallback=true)`：kvcat 5–10 s 流式；失败回退同 ns 的 S3 `snap-latest`，校验 `snap.ns_id==new_ns`/epoch/gen；再 `delta` 追平（delta 生成 races 处理）。
       4. `apply_snapshot` 到**新建 Presence 实例**；成功后控制锁内原子替换 `presence`, `ns_id`, `local_epoch`, `local_generation`, `frontier_counts.clear`, `report_buf.clear`, `fenced=false`, `drain_fenced=false`（仅当 `drain_seq == switch_start_drain_seq`；切换期间新 drain 保留），`ready` 状态；清 pending。
       5. 任一步失败：保持旧 ns/local_epoch/fenced=true/pending 记录，原状态继续可服务 MISS（若曾 ready 保持只 MISS）并告警；下次心跳重试。
   - `initial_init`（启动）：获取 epoch（kvcat `/v1/epoch` 或 S3 epoch 文件/描述符最大）与 generation；构建 ns；fetch snapshot（允许 S3 fallback 若已有 epoch；fenced 模式策略见 R2-03：在取得 epoch 后允许同 ns S3 快照）；register；若期间 `drain_seq` 变化或设置了 fence，不将 fenced 清 false（保持 fenced 待后续 bump）；否则只在 static 模式 ready，fenced 模式初始是否 ready 按设计（启动后需 epoch 与栅栏判定；无 drain 时可按 static 语义 ready 或保持 fenced 等待 bump——需按 FINAL_PLAN 明确为“启动后 fenced 实例在取得 epoch 与快照后 ready，但仅当未收到 drain 栅栏；drain 后必须等新 epoch”并测试）。确保 R2-05 场景（init 重试期间 fence 被调用）最终 `fenced=1`。
3. **R2-06 none_hash/seed**
   - ns 字段加入构造期可确定的：`vllm_prefix_hash_algo`（由 vLLM cache config 读取）、`pythonhashseed_id`（是否设置+其哈希，避免泄密）；合法变更自动换 ns。
   - 描述符 `none_hash_fp` 仍比对；kvcat 409 返回已存 fp；admin `reset-none-hash`/`retire` 清 fp；miss_only 实例周期重注册；gauge/告警。
4. **R2-03 超时与回退**
   - `KvcatClient` 方法签名带 timeout；HTTP 请求整体含读取响应体 timeout；snapshot 流式；fenced 模式在已获得 epoch 后允许 S3 snap-latest 回退（同 ns 校验），不再只 200 ms 不可用；删除外层无效 timeout 包装。
5. **R2-17/16 可观测**：current ns/epoch/generation/fenced/pending/switch retries/miss_only 导出与配置信息实时。

### D-6 每模型 kvcat-meta 隔离、桶校验与边界（R2-01/10/12/29/31、C-11 协同）

1. **键布局与内容**
   - 每个数据桶/模型在 meta 桶内有独立前缀：`kvcat-meta/<s3_bucket>/<ns>/state-latest.zst`、`.../snap-latest`（文件名带版本/格式），epoch `.../_epoch/<s3_bucket>.json`（也可放 `kvcat-meta/_epoch/<s3_bucket>.json`，与 IAM 一致）。
   - 状态/快照内含 `s3_bucket, model_fp, kvcat_generation, seq, format_version`；加载只接受当前 `cfg.s3_bucket` 分区；`list_persisted_namespaces` 只列本前缀且跳过保留文件；启动若在共享旧布局发现其他模型 ns：告警并拒绝启动（除非显式 `allow_shared_meta=false` 默认拒绝）。
   - `persist_all` 只写本桶分区且只写脏 ns；`reconcile_all` 不再 `ensure_ns` 其他 ns。
2. **拓扑模板**：每模型一个 kvcat（每模型独立 `s3_bucket`、`kvcat_meta_bucket` 或同一 meta 桶 + 不同 `<s3_bucket>` 前缀、`catalog_url` 每模型占位符）；`deploy/vllm/*.json` 的 `catalog_url` 指向对应模型 kvcat；`lint --fleet` 校验 catalog_url↔bucket 1:1；文档提供单机多模型部署模板（一对一）。
3. **桶校验**：register 请求携带/描述符包含 `s3_bucket` 与 `endpoint`（由 config 传入）；kvcat 比对 `cfg.s3_bucket` 不一致返回 409 并告警；实例置 miss_only（读 MISS、不写）避免错桶；GC/复核/对账/删除按 ns 记录的 bucket（单 kvcat 单桶简单；若未来多桶映射支持则 ns→bucket）；GC 连续检测 usage 不降且删除量>阈值停止并告警。
4. **IAM 条件 ListBucket（R2-12）**
   - 首选 `StringLikeIfExists`（RustFS 1.1.0 支持；需在 1.0.7 验证；不支持则备选：去掉实例/kvcat 的 `s3:prefix` 条件，改用资源范围 + 最小桶策略，并保留列举约束由桶级策略；或测试证明 1.0.7 缺失对象返回 404 行为按版本分支文档）。
   - 验证矩阵：`HEAD/GET` 缺失对象返回 404；`ListObjectsV2` 带 prefix 仍仅 kv/*；kvcat 策略覆盖 `_epoch` 键；mocks3 实现相同策略语义测试；真实 RustFS 1.1.0 创建最小权限账号验证（1.0.7 用可用方式验证并记录差异）。

### D-7 IAM/鉴权/配置/完整性（R2-10/12/13/14/15/24/26/36、SE-1/2/3/5）

1. **最小权限策略**
   - instance：仅本桶 `arn:aws:s3:::<bucket>/kv/*` `GetObject,PutObject`；`_ns/*` 只本桶（若保留 S3 注册回退）；ListBucket `StringLikeIfExists s3:prefix ["kv/*"]`（或备选）；meta 桶只读 `arn:aws:s3:::<meta_bucket>/<meta_prefix>*/snap-latest`（GetObject）及必要 ListBucket（IfExists 条件）。
   - kvcat：本桶 `kv/*` GetObject/PutObject/DeleteObject + ListBucket（IfExists kv/*）；meta 本模型前缀 Get/Put/DeleteObject + ListBucket；`_epoch/<bucket>.json` Get/Put（显式语句）。
   - 模板化：`deploy/iam/*.json.tmpl` 或 configure 生成，文档说明占位符；CI 生成并 lint JSON。
2. **token 强制**
   - 非 insecure 校验双 token 存在、文件 0600/属主、非空、互异；`check_admin_auth` 只接受 admin token（不回退）；可选 admin 路由绑定独立端口/IP（`admin_listen`）或仅本机/白名单；insecure 仅测试且显式启动日志；config `deny_unknown_fields`；engine token 文件 0600、启动校验。
3. **配置一致性**
   - Python `allow_unclaimed_writes` 加入 schema/parse/to_json；`max_pending_bytes=0` 统一（建议要求 >=1），删引擎 `max_pending>0` 死条件；未知键在 Python/Rust 都拒绝；文档字段与默认值同步；`prefix_closed` 生效或删；`connections` 生效（WP-06）。
4. **MAC/完整性（SE-3）**
   - `KVS3_MAC_KEY` 读取 0600 文件（env 兼容，长度校验）；MAC v2 输入用长度前缀：`len(ns)||ns||len(key)||key||len(xxh3)||xxh3`，可选覆盖 body 流式 keyed BLAKE3（启用时 GET/PUT 读取同槽位计算一次，与 xxh3 同遍或额外一遍，指标可见）；对象头写 `kv-mac-v`；旧 v1 MAC 读取兼容 + 迁移；缺失 MAC 时按配置拒绝（默认多租户要求）；文档写入用户文档与轮换步骤；https 仍拒绝但错误文案明确。
5. **SE-2 负载提示信任**
   - `trust_client_hints` 默认 false：忽略客户端 `kv_transfer_params.kvs3`/`max_offload_tokens`（除非网关 HMAC 验证通过，HMAC key 0600 配置，覆盖 req body/prompt 身份 + 字段，长度前缀）；`class=shared/persist` 仅受信；warmup/prefetch 用内部 admin 签名；测试：未签名 shared 不生效、签名生效、篡改拒绝。
6. **bucket-init**：如 §WP-07；RustFS 1.0.7 能力检测脚本：探测 admin endpoint 支持性（PUT 返回 400/404 时按策略告警跳过 durability/etag，并用 aws cli 验证桶可创建/读写）；`KVS3_RUSTFS_VARIANT=1.1|1.0`；迁移模式删除旧 lifecycle、设置 abort-multipart、验证 strict kvcat-meta；shellcheck 与真实 RustFS 1.1.0 容器冒烟测试入 CI。

### D-8 调度/预算/熔断/写链/claim 关键算法（EF-2/3/4/5/6/10/12、R2-08/11/18/19/22/33/37）

1. **对象级调度器**
   - 数据结构：`ReadJob { id, keys: Arc<[u8]>+offsets, parents, n, remaining_bytes, next_index, deadline, submit_time, outcomes: Vec<u8>, active_objects }`；`ready_jobs` 按优先级堆（key: `(remaining_bytes/(1+wait/tau), deadline)` 最小优先）；全局 `inflight_objects` 计数；每次 dispatcher 循环从最优先作业取下一个未发起对象，在本任务或 `FuturesUnordered` 中注册 1 个对象 future（或 spawn 到 JoinSet）；对象完成立即移除、更新作业 `remaining_bytes`、检查期限/熔断/失败（首个失败后该作业停止新对象：R2-35）、补齐下一对象；对象任务不绑定作业任务，跨 worker 并行；当作业所有对象终结或超期/取消，聚合并 push Completion。
   - 作业级 `max_active_reads` 删除；队列上限 1024；入队时若 `now >= deadline` 或 `deadline - now <= 预估最小传输` 直接完成 FAIL_CANCELLED；定时器（tick 或 sleep_until 最早 deadline）清理排队过期作业。
   - `dispatcher` 用 `tokio::select!` 等待通知/到期/许可释放，不忙等。
2. **准入 q 与预算**
   - 请求准入时 `q` = 所有未完成读作业（排队+活跃）按 SRPT 排在该新请求之前的剩余字节 + 已有活跃作业剩余字节（简化工作守恒估算）；ETA 用 b_share；`ReqState.admitted` 有效期（如 1 s 或请求步）。
   - Budget：`q_max = max(grant_or_link/fleet * ??? , K_WAY*row)`；`b_share` 空闲时= grant；EMA 仅在饱和（在途接近上限/有排队）时参与 min；`sample_tick`、心跳后 `notify_waiters`；等待预算用 `Notified` pin 后检查循环；先预约字节再取对象许可（或移出许可等待）；预算等待可取消（deadline）。
3. **EF-5 份额**
   - 引擎心跳上报 `read_demand_bytes_per_s`：近 1 s 准入/排队待取字节速率，设下限 `min(link, max(row_bytes*max_inflight_reads, 近期实际完成速率))`，空闲实例需求可降低；kvcat `weighted_max_min` 改为工作守恒：先按权重/需求分配，剩余带宽按实际需求；`grant_i = max(demand_i, link - Σ实际使用/最近分配)` 随心跳周期更新；保证 N=1 时 grant≈link，N=8 时 70B 请求可准入（需求未被拒时上报排队需求而非 0）；回退 S3 不可达 link/fleet_size 不变；测试 N=1..8 准入曲线。
4. **EF-6/R2-33**
   - 令牌桶：`capacity = max(cfg.write_burst_bytes, rows_per_cascade*row_bytes, frontier_window_bytes 可配)`，速率由 grant/static_rate；允许作业预留：`try_take_write_bytes_many(n)` 一次返回可放行数（当前桶可取 + 允许债务上限）；超额的键放入“待写延迟队列”并在 presence 登记 pending，不丢弃/不闭锁；L3 父键缺失只让当前作业返回空计划，不设置永久 `store_frontier_ok=False`；移除 `store_frontier_ok` 或将其改为仅当前作业局部变量；写入计划提交后 pending 登记，publish 成功/失败清理；背压丢弃的作业由后续作业补写其仍在主层的父键（通过让 vLLM/层重试或记录 missing parents 列表，最小实现：L3 只拒绝当前作业，父键若仍 pending 由队列发送）。
5. **EF-10 Breaker**
   - 数据结构：`[u32; buckets]` 1 s 环形（例如 30 桶覆盖 10 s）计数 errors/total；延迟固定对数/线性直方图（例如 0.5–120 s 20 桶）或环形 1 s 子窗口 + `select_nth_unstable` 仅 timer 每 100 ms–1 s 计算一次；`read_ready()` 用 `AtomicU8 state + AtomicU64 open_until_ms` 无锁快速判定；`record` 短锁更新 O(1) 桶；打开/半开/探针状态机；读、写两个独立 Breaker；探针独立（LIST 桶可达性读、PUT 权限/小探针写分开），p99 公式 `idx = min(n-1, ceil(0.99*n)-1)` 且 n≥100 才启用；PUT 超时/put_sem 超时计写错误；取消/期限不计；错误分类：404 NoSuchKey/content corrupt/local 不记样本按既有规则。
6. **Claim 与完成**
   - kvcat 返回 `claim` 结果数组；引擎映射：
     - `granted` → 写入候选；若取消/失败，加入 release 列表（无条件）。
     - `exists` → 跳过（ok=false? 表示已有对象，不写；failures=EXISTS/SKIPPED；success 不因它变 False）。
     - `busy`/`tombstoned` → `FAIL_SKIPPED`（不写；非层失败）。
     - claim 请求本身超时/不可达/长度不符 → 字段 `claim_unavailable=true`；`allow_unclaimed_writes=false` 时全部 `FAIL_SKIPPED`（不写、不置层失败；记录指标），并异步 best-effort release 全部请求键；`true` 时按本地 presence 选择是否写（受唯一写者风险，仅显式配置）。
     - 真实传输/5xx/config（写熔断计数）→ `FAIL_TRANSIENT/FAIL_CONFIG`。
   - Completion 字段：`ok: bytes`（每键 1=已写/拥有）、`failures: bytes` 每键枚举（0 NONE/OK、1 SKIPPED_BUSY、2 SKIPPED_TOMBSTONED、3 EXISTS、4 CANCELLED、5 TRANSIENT、6 CONFIG、7 NOT_FOUND、8 CORRUPT、9 LOCAL），`bytes` 实际写入并可读（仅成功写入）字节，`seconds` 执行时长，`queue_seconds`，`submitted_at`；Python：`success = not any(f in LAYER_FAILURES)`，`successful_keys` 仅 load 部分成功按旧契约，store 完全跳过/未写返回 `success=True, transfer_bytes=0`（不触发 vLLM 失败背压）；模板删除 failure_threshold 或重标定（I-3）。
   - EF-12：完成推送后异步入队 publish；close/drain 时等待发布队列在有界超时内完成或保留持久 pending 并在下次启动重试；发布队列有上限，超限丢弃并指标（reconcile 收编）。
   - R2-37：写 readiness 检查与快速失败；`put_sem` 等待超时计写熔断；`max_pending_bytes` 同时受写速率×可接受 pause 时间约束；dispatcher 在写熔断打开时批量失败排队 PUT；pause/sleep 等待 has_work() 假在有界时间内完成。
7. **R2-22/γ**：Completion 提交时记录 submitted；`observe_load(total_seconds, t_rec)` 使用 submit→complete；被期限截断的样本计 timeout 事件并单独统计；γ 调整用逐样本比值 p99 或分桶，健康时允许回升；`load_deadline_total` 按队列过期/传输超时原因递增；`request_seconds{op=get|put}` 报总时长，另导出 `queue_seconds`/`exec_seconds`。

### D-9 S3/kvcat 客户端与持久化（EF-14、R2-09/14/27/30、C-9/C-2）

1. **HttpClient**
   - 连接池 key=authority；`max_connections`/`max_idle` 来自 `io.connections`（默认值提升如 48，模板生效）；idle 超时关闭；TCP_NODELAY；`SO_KEEPALIVE`、`TCP_KEEPIDLE=30s/INTVL=10s/CNT=3`、`TCP_USER_TIMEOUT`（Linux libc）；连接超时 `connect_timeout`（10 s 现有），读/写超时默认按调用 deadline 或 10 s；请求总 deadline 由调用传。
   - `request(method,url,headers,body)` 返回错误类型区分 Io/Timeout/HttpStatus；请求体写入后若对端早拒（4xx）可能 Io，可考虑小对象 `Expect: 100-continue` 或对 403/503 早拒处理；重试只在策略允许且可重放（body 为切片/可重读）时进行；stale pooled 首错换新连接重试一次（记录），仅一次且受 deadline；静默断连由读超时/keepalive 触发。
2. **kvcat S3 封装**：所有调用 `with_timeout(cfg.s3_timeout_ms)`；删除/持久化/epoch/reconcile/复核/对账均超时；传输错误按调用重试（1→10 s，最多 N 次）或记录后失败；`s3_timeout_ms` 文档含义与实现一致；`delete_objects` 批量 ≤1000，超时/部分失败回队。
3. **启动与持久化**
   - `load_all_persisted -> Result<LoadedStats, LoadError>`；错误：LIST 非200/传输/分页失败、state GET 非404、解压/解析/版本错误。启动对 transient 重试有界（1→30 s，共如 10 次），确定性 403 IAM 直接退出并提示；static 模式 load_epoch 非致命，fenced 模式致命重试。
   - `failed_load` ns 禁止 persist 覆盖；持久化写带版本/seq/generation 和条件 ETag；`persist_all` 在 graceful shutdown 中执行；周期持久化只写 dirty ns，读锁内不深拷贝（序列化流式/短拷贝）；snap-latest 与状态同步 seq/generation。
   - `reconcile_all` 后台、skip Tomb、只 404/元数据不符删除、HEAD 并发、LIST 用 delimiter/meta 发现 ns，错误不覆盖状态；`delta/snapshot` 带 generation；`delta` body 解析与单序列化。
   - 凭据刷新：S3Store 持有 `RwLock<Credentials>` + 来源（文件 mtime/STS 过期）；定时/出错 401/403 时重载证书文件并重试一次；启动探针按 startup_probe 执行 LIST 并明确状态；FAIL_CONFIG 触发告警并有指标（miss_only/告警）。
4. **测试**：mocks3 故障注入（超时、503、断连、挂起、并发读）；真实 RustFS 1.0.7/1.1.0 上验证 keepalive（空闲 10 s 后无 stale 失败）与优雅退出。

### D-10 vLLM 0.35/main 兼容、`memoryview` 与网关（I-1～I-6/I-11、C-14/C-17、SE-2）

1. 真实 vLLM 0.35 路径：`OffloadingSpec` 只使用真实属性（`config.parallel.tp_size`、`replicated_layout`、`config.groups[*]`、`cache.tokens_per_hash`、`blocks_per_chunk`、`block_size_bytes`、`kv_events_config`、`backpressure_detector` 类型守护）；主视图是 `memoryview`：`start_background_init` 用 `memoryview` 的 shape/strides/nbytes/address 计算 rows/row_bytes，不假定 list/len 语义，保留导出直到 close；`block_size_bytes` 取 primary view strides 或 spec 真实字段一致值。
2. main 支持：`start_background_init` 触发条件含 `async_init`；`finished_at` 使用 `time.monotonic()`；`JobResult` 字段探测；`get_prefix_keys` 优先，否则私有 dict 过滤；`OffloadingEvent` 字段按存在；`NONE_HASH` 真实值。
3. 生命周期与 vLLM 契约：drain 等 active_jobs==0；close 先 drain/等作业再释放槽位并 shutdown_timeout；Python `shutdown` 顺序 drain→close→memoryview.release；异常时保留导出；`JobResult` success/successful_keys/deferred_release 语义按 D-8；`memoryview` 回归必须覆盖真实 vLLM 进程（不是 mock）。
4. 网关与提示：C-17 tokenizer 必填；可信来源 HMAC/管理 token；SE-2 默认忽略客户端提示；warmup priority 与参数位置；多租户文档要求网关 + MAC。
5. 测试矩阵：mock_vllm 与实际签名/字段一致；真实 vLLM 契约在 A/B 上运行；main 形态以 mock 结构（不含错误字段）测试；连接器导入测试。

### D-11 构建/CI/覆盖率/基准（BD-1/BD-2、TS-1/2/3）

1. **提交前本地门禁（每人/每提交）**：`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --workspace`、构建 wheel 安装到干净 venv、`pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100`、contract/engine/mocks3 集成、`tests/env/real_gate.sh`（可选真实环境标记）。
2. **CI 阶段**：pr（快速单元/静态/构建）、nightly（真实 vLLM 0.35 契约、真实 RustFS 1.1.0 docker 组件、fault/soak、基准回归趋势）、release（全量+镜像+真实机手册）。
3. **构建 ID**：`_native.build_id()` 返回 `git_sha/rustc/features`；测试断言不加载旧 `.so`；wheel 安装测试；仓库不再包含 `.so`/`__pycache__`/dist。
4. **性能/覆盖率**：Python 100% 行+分支覆盖（新增代码同步补测，不通过 omit 跳过）；Rust 关键模块单测比例目标（engine get/put/slots/http1/kvcat gc/state/snapshot/fenced）；基准脚本与结果报告不自动发布凭据。
5. **Python/Rust 版本**：requires-python >=3.12（与 abi3-py312 一致）；vLLM 0.35 支持范围检查通过。

### D-12 DWPD/容量（C-11）

- `dwpd.rs` 配置 `smart_devices: Vec<String>`（可选 `/dev/nvmeXn1` 或 sysfs 解析），解析 mount→device；读取失败告警/拒绝；`try_take` 与写令牌桶统一：heartbeat 按实际写入扣减或移除未用字段；多 kvcat 每个配置本桶总容量/配额与桶使用量（RustFS bucket usage API 可用时；否则明确 quota 配置并禁止按全机 statvfs 重复淘汰）；`lint --fleet` 检查重复/不一致。
- 模板/文档：每模型独立 kvcat + 每桶 `total_bytes`/`s3_bucket`/写速率份额；给出单机多模型实际计算例子与告警。

### D-13 可观测性指标（R2-16/17/22/26 等）

新增/修复指标：`breaker_state`、`breaker_write_state`、`fenced`、`miss_only`、`ready`、`current_epoch`、`current_generation`、`switch_pending`、`switch_retries_total`、`claim_conflicts_total`、`store_admission_total{level,decision,reason}`、`failure_class_total{op,class}`、`queue_seconds`、`exec_seconds`、`request_seconds`、`load_deadline_total{reason}`、`snapshot_build_seconds`、`snapshot_cache_hits/misses`、`snapshot_builds_total`、`delta_seq_gap/410`、`gc_tick_seconds`/`gc_lock_seconds`/`gc_tombstoned_total`/`gc_pending_reclaim_bytes`、`verify_queue_*`、`presence_adds/removes/frontier_counts/absent_count`、`pending_publishes`、`catches/broken` 等；Python `metrics.py` 注册定义并在 `_fill_real_stats` 断言导出单测；runbook 更新告警阈值与排查顺序。

### D-14 ST-3/ST-4 与清理决策

- 移除 crate 级 `allow(dead_code)`；`connections`/`prefix_closed` 真正生效或删除配置与文档；删除 MemoryStore/sigv4_verify 生产导出（移至 test-support feature/crate）；`rdma.rs` 与 `release_token: 0` 占位删除；`rdma` 若作为 feature 编译则明确返回“不支持”配置错误；`await_releases`/deferred_release 实现真实令牌注册/等待（供未来 MSG_ZEROCOPY/io_uring 使用）并有单测；文档明确 RDMA 未实现及接入条件（`x-amz-rdma-bytes-transferred`/`kv-len`/deferred_release）。`close()`/drain 日志、PoisonError 全覆盖。

---

## 4. 测试矩阵与真实机步骤/通过标准

### 4.1 本地门禁（每次提交必跑）

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --workspace
maturin build --release ... && pip install --force-reinstall wheel
pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100
pytest tests/contract tests/engine tests/mocks3
python -c "import kvs3.connector"   # 在真实 vllm==0.35.0 环境
```

通过标准：全命令退出码 0；覆盖率 100% 行+分支；无旧 `.so` 加载（build_id 断言）；静态检查零警告。

### 4.2 自动化测试矩阵（关键用例）

| 范围 | 用例（必须自动化） | 对应问题/工作包 |
|---|---|---|
| GET 零拷贝 | `read_head` 预校验错误不写槽位；CL>row_bytes 拒绝且不分配；CL<row 报 Len；chunked 拒绝；直写槽位含前缀≤8 KiB/跨多次 read；流式 xxh3 与整对象一致；超时/取消 future 丢弃后无迟到写；连接失败关闭不复用；PUT 回归零 to_vec；取消/失败槽位语义 | ZC-1/2/3/4/5、R2-25/35、WP-01 |
| 槽位内存 | ASAN/miri 风格 close 后不访问、并发 drain/close 与 GET/PUT 取消、memoryview 生命周期、SlotRegion 长度校验 | SA-2、SA-1、WP-01 |
| 调度/预算 | 4×128K+32K 排队过期/可抢占；写饥饿/老化；Q_max 下限/Notified 唤醒/先预算后许可；N=1/2/4/8 份额准入；γ 逐样本与排队时长；首个失败停发；dispatcher/breaker 无锁快读 | EF-2/3/4/5/10、R2-18/19/22/35、WP-02 |
| 写链/claim | 两实例同前缀并发 claim busy→FAIL_SKIPPED、cascade failures=0；cancel/timeout 释放 granted；claim 超时 release；pre-publish Completion 不影响背压；pending 上限/413 分片；put 超时打开写熔断、pause/sleep 有界；FakeEngine L5 截断→下一作业可写；L3 缺失父不永久闭锁 | EF-6/12、R2-08/11/33/37、I-3、WP-02 |
| FFI/元数据 | packed keys 切分与父链对照 Python；栈上 kid；批量接口调用次数/无逐字节 PyLong；Completion ok/failures bytes；2048 键 lookup/submit 基准；Python 覆盖 100% | ZC-7、EF-11、ST-1、WP-03 |
| 快照/增量 | 二进制编解码往返/CRC/版本/ns 校验；旧 JSON 迁移读；预序列化缓存 seq 命中/失效；构建期间 seq 变化追平；单 delta 移除批量与 purge 不追加；500 万键 GC tick 持锁/无全表；叶子堆与逐次扫描参考淘汰对比；trash 滞后扣除；verify 队列 HEAD 头确认/GET 仅 xxh3/限速 | ZC-6、EF-8/9、R2-04/07/20/21/27/32/34、WP-04 |
| fenced | 两阶段切换失败重试不卡死；kvcat 503 切换成功；sleep drain 后无权重 bump 不切换；init 重试期间 fence 保持 fenced；epoch 文件回退/双 kvcat 覆盖检测；代际 ns；none_hash 合法变更换 ns/409 自愈；S3 快照回退校验 ns；bump 条件写/单调性；配置信息 ns 实时 | R2-01/02/03/05/06/17/28、C-3/C-13/C-15/C-16、WP-05 |
| IAM/鉴权/配置 | 最小权限账号：缺失对象 HEAD/GET=404；探测 LIST prefix=200、无 prefix 按策略；`_epoch`/meta 读写 200/403；admin token 缺省/相同/错误拒绝；未知配置键拒绝；allow_unclaimed_writes 可配置；max_pending=0 一致；bucket-init 1.1.0 成功/回读 jq 断言/1.0.7 兼容告警；systemd 重启不 failed；irq.sh 输出 CPU 列表 | R2-10/12/13/14/15/24/26/29/31/36、SE-1/2/3/5、WP-07 |
| HTTP/持久化 | keepalive/空闲 10 s 后无 stale 失败；读超时/挂起可控错误；503/429 退避；DeleteObjects 两种 XML 顺序；kvcat state 503→重试/拒绝启动且不覆盖；graceful shutdown 后状态无丢失；reconcile 跳过 Tomb/只 404 删/并发 HEAD；凭据刷新/启动探测 | EF-14、R2-09/14/27/30、C-9/C-2、WP-06 |
| vLLM 契约 | 真实 0.35 构造 spec/manager + memoryview；真实 `TieringOffloadingManager` 的 lookup/on_schedule_end/reset_cache/drain/close/shutdown；main 形态 async_init=False 与 finished_at monotonic；connector 导入；likely_cold_hit 键域；warmup priority/参数；网关 tokenizer/HMAC；C-14 过滤/滑窗检测 | I-1～I-6/I-11、C-14/17、SE-2、TS-1/2/3、WP-08 |
| DWPD/容量 | 设备解析/mock smart-log 失败告警；try_take 消费；多 kvcat quota/桶 usage 不重复淘汰；lint fleet 1:1 | C-11、R2-31/32、WP-09 |
| 清理 | 无 dead_code allow；connections/prefix_closed 生效；RDMA 特性拒绝/文档；deferred_release token 单测；文档与代码字段一致性测试 | ST-3/4、BD-2、R2-26、WP-10 |

### 4.3 真实组件门禁脚本（TS-1/2/3 验收）

新增 `tests/env/real_gate.sh`（可在本机 Docker 与远程环境运行），组成：

1. **RustFS 1.1.0（本机 Docker 或可用主机）**：
   - 启动 1.1.0，按 `deploy/iam` 模板创建最小权限账号（admin 创建 bucket/policy），用实例/kvcat 凭据验证：
     - 缺失对象 `HEAD/GET` 返回 404（或记录 1.0.7 差异并断言策略语义）；`ListObjectsV2` prefix 限制；`DeleteObjects` Error 顺序；普通桶并发 PUT 可见性；`_epoch`/meta 读写。
   - 执行 `bucket-init.sh` 冒烟（curl≥8、请求体、回读 jq 断言 durability/etag、kvcat-meta strict、迁移旧 Expiration）；shellcheck。
   - 启动 kvcat（双 token 强制、最小权限 IAM、meta 前缀按桶），验证启动/重启/epoch bump/持久化/优雅退出；配置 mock_usage 或隔离桶触发 GC，验证单 delta/无 410/叶子 LRU/trash 滞后。
   - 启动引擎（真实 vLLM 0.35 memoryview 或 engine+mocks3 真实 HTTP）验证零拷贝 path、get_into 正确性、A/B 冷读输出一致、故障不误删、fenced 独立配置/隔离桶、drain/close、claim/背压。
   - mocks3 与真实 RustFS 对照契约测试全套通过。
2. **真实 vLLM 0.35（CPU/GPU）**：`pytest -m real_vllm` 覆盖真实 `memoryview`、drain/close、reset_cache、shutdown、行大小（至少 1.8 MB 与 20 MiB 可行时）、冷读 A/B 输出逐 token 一致、zero-copy path 数据校验。
3. **通过标准**：以上全部断言通过；记录日志/指标；若 1.0.7 与 1.1.0 行为差异必须显式在计划/脚本中分支并有记录，不得静默跳过。

### 4.4 真机步骤（A/B GPU VM + host245 RustFS 1.0.7）

环境：A/B 经 SSH 本地中继访问 host245 真实 RustFS（当前 1.0.7，admin 凭据；1.0.7 不支持 1.1.0 专属 admin/lockless 特性）；部署模板按 1.1.0 适配，同时用 `KVS3_RUSTFS_VARIANT=1.0` 兼容验证。

**前置准备**
1. 备份现有配置/桶；使用隔离测试桶（如 `kv-kvs3-r3-e2e`）与隔离 meta 桶/前缀；不触碰旧 benchmark 桶数据。
2. 用新模板生成配置：kvcat（listen/`s3_bucket`/`kvcat_meta_bucket`/双 token 0600/`s3_endpoint` 指向中继或可达地址）、vLLM config（bucket/catalog_url/catalog_token_file/credentials_file；A/B 不同 instance_id/engine_id）。
3. 降级兼容：host245 1.0.7 不支持的 admin durability/etag/lockless 配置由脚本检测并记录；验证普通桶语义、删除/列表/HEAD 404 等基础行为；最小权限 IAM 在 host245 若可创建则实测，否则在本地 1.1.0 Docker 门禁实测并在 host245 记录“否验证原因 + 代码路径覆盖”。

**真机用例与通过标准**
1. **A/B 冷读输出一致**：A 写入前缀（如 Qwen3.5-35B，多长度/多 chunk），B 冷读；贪婪输出逐 token 一致；`read_bytes`/`chunk_hits`/`verify_fail=0`、`tombstones=0`、`delete_objects` 无异常。
2. **零拷贝路径/get_into 正确性**：确认运行 build 启用新路径并记录 `get_into` 指标/计数器；对含边界长度、校验错误注入（篡改 body/头/长度）、超时取消、连接断开等用例断言：成功对象字节一致、失败对象不写坏槽位/不上报 absent、无迟到写；`verify_fail` 仅真实损坏；A/B 输出一致；`perf`/指标显示无 body 中转（或经过验证的 CPU/对象下降）。
3. **故障不误删**：断开 B 侧中继/停止 kvcat/注入 503/延迟/挂起/凭据错误（只读探测）等，验证 promotion 失败但不产生 absent/corrupt 墓碑、不删除有效对象（`kvcat tombstones=0`、RustFS 对象仍在）；恢复后新前缀/冷读成功；假 absent 上报仍被 HEAD 复核拒绝。
4. **鉴权/IAM**：healthz 无鉴权 200；数据面/admin 用错/缺/跨类 token 得 401；data token 调 admin 不得成功；kvcat 配置缺 admin token 或相同 token 拒绝启动；最小权限账号验证（若 host245 不能建账号，引用本地 1.1.0 门禁结果并记录）；缺失对象状态码符合修复后语义；`KVS3_MAC_KEY` 启用/轮换/缺失处理测试（孤立桶）。
5. **fenced**：使用**独立测试配置/隔离桶 + 隔离 meta 分区**，不启用生产 fenced：静态/fenced 切换流程（先设 fenced 并 bump/drain 流程）、切换中 kvcat 503 重试成功、sleep drain 后无权重变化 bump 不切换、init 重试期间 fence 保持、kvcat 重启 epoch 不倒退、双 kvcat 共用 meta 冲突检测/拒绝（独立临时配置验证后清理）；确认新实例 ns 带 generation 差异；通过标准：无任何旧权重 ns 复用，失败保持 fenced 不影响数据，告警/指标可见。
6. **GC**：使用隔离 kvcat 或 `usage_source=mock`/mock_usage 注入触发 GC（或隔离桶低阈值），验证批量墓碑单 delta 不触发全舰队 410（或退避/告警）、快照缓存/二进制回退、叶子 LRU 行为（小规模冷热链）、trash 滞后不多淘汰、无全表扫描导致的 claim 超时；kvcat 快照/状态重启恢复；通过标准：GC 报告/对象计数/删除列表/无有效数据误删/接口 p99 达标。
7. **drain/close**：带在途 GET/PUT 调用真实 vLLM `reset_prefix_cache`/`shutdown`/进程 SIGTERM；验证 drain 返回时 completion 已可 poll、无槽位访问越界、close 不崩溃、无内存错误、重新服务正常；存储挂起时 pause/sleep 在积压 PUT 下有界失败而非拖延（按 WP-02 测试）。
8. **真实 vLLM 对象类型（memoryview）回归**：真实 vLLM 0.35 进程内确认 `primary_kv_view` 为 memoryview 且 `start_background_init` 使用 shape/strides/nbytes/address 正确；A/B 冷读/写入/重启复用/多请求生命周期通过；真实 vLLM 契约测试全部通过。
9. **可观测性能**：由于 SSH 中继 5–8 MiB/s 限制，真机不用于吞吐达标结论；改为采集可观测指标与 CPU 归一化：`get_into` 路径命中、每对象 CPU（根据 CPU time / 读对象数）、`verify_fail=0`、无额外分配/缺页指标、请求延迟分解（lookup/sync delay、promotion latency、S3 GET 时间、CPU time），与改造前记录对比；同时运行本地/loopback 基准给出吞吐/CPU/对象结论（见 4.5）。
10. **迁移/配置**：按文档生成/检查新配置（`kvs3.tools.configure plan/generate/check`、lint）通过；Docker 手册的 token/configure 流程通过；旧桶迁移脚本验证（临时桶挂 30 天 Expiration 被移除、kvcat-meta strict 回读）。

### 4.5 性能基准方法（解决 SSH 中继 5–8 MiB/s 限制）

- **受限说明**：host245 当前经本地 SSH 中继带宽仅约 4–8 MiB/s，连续大对象吞吐不可能达到 11.5 GB/s 目标；真机只验证正确性、故障行为、可观测 CPU/路径指标，不做端到端吞吐签收。
- **本地/loopback 主基准**：
  1. 引擎微基准（Rust/Python+Engine）直接对 loopback `mocks3`（内存/本地盘）或本机 Docker RustFS 1.1.0：20 MiB 行，写入 4000 对象，配置 `io.threads=10、max_inflight_reads=32`，并发 4×512 键 GET 60 s（另测 ≥5 作业验证调度）；统计：`sum(Completion.bytes)/wall`、`CPU time`（`pidstat -t`/perf）、每对象 user CPU、`perf stat page-faults`、`perf record` 中 memcpy/xxh3/缺页占比、`strace -c` read/syscall 数、RSS/DRAM（`perf stat`/memory bandwidth）、p99。
  2. 对照基线：用 `git worktree`/旧提交构建同一测试（或开关旧路径）测改造前每对象 ~5.95 ms/缺页/DRAM ~84–158 MB；验收改造后 user CPU ≤1.2 ms/对象（另计内核拷贝），DRAM ≈21 MB/对象，无 64 KiB 中转/整对象二次遍历，吞吐达到本地链路/存储上限的 ≥90%（mocks3 loopback 目标 ≥10 GB/s；若本机 RustFS/磁盘受限，记录瓶颈并提供 CPU 缩放推算 550 对象/s 时 ≤0.6 核目标）。
  3. LOOKUP/FFI 基准：Python timeit 2048 键 `lookup`/`contiguous_present`/`submit_get`/`get_finished_jobs`，目标 lookup 首轮 ≤4 ms、p99 ≤10 µs/块（真实 vLLM 指标 `lookup_sync_delay_seconds`）、每键分配/FFI 调用次数下降；对比旧版 `Vec<Vec<u8>>`。
  4. CONTROL 基准：100 万/500 万键 ns 快照 `/snapshot` 延迟/内存拷贝、二进制 vs JSON 对比、GC tick 各段持锁与 API p99、delta 条数与 410 次数。
  5. 真实 vLLM 端到端可观测：在 A/B 上记录 `read_time`、CPU/store、`verify_fail`、`promotion_latency` 分解；由于中继慢，归一化为每字节 CPU 与每对象 CPU，并引用本地 loopback 吞吐结果。
- **性能签收标准**：本地基准可复现（脚本+原始输出入 `benches/results/`，不含凭据）；GET user-space CPU/对象与 DRAM 达到上述目标；LOOKUP/FFI p99 达标；快照/GC 规模化指标达标；真机正确性用例全通过且 CPU/路径指标符合预期；若环境 CPU 限制无法达到绝对吞吐，报告必须给出瓶颈量化（perf/per-cpu）与按链路缩放的预测，不得以“中继慢”省略 CPU/拷贝证据。

### 4.6 升级/迁移验证

- 旧配置/旧桶：旧 30 天 Expiration 移除、旧 meta 布局/旧 `_epoch.json` 迁移读取、旧 JSON 快照读取升级、旧 token 配置升级（双 token）、systemd 单元更新后重启不 failed。
- 升级顺序：先 kvcat（新键布局/logo）、I AM、再引擎；回退步骤可恢复旧版本（二进制快照保留旧格式读取；meta 迁移不删除旧键一版）。

---

## 5. 提交与推送策略

1. **分支与粒度**
   - 从 `32b6a4e` 建 `r3-remediation`；按 WP 拆提交，一个逻辑子系统一个提交（必要时 WP 内子提交）：`wp00-*`、`wp07-deploy-iam-*`、`wp05-fenced-*`、`wp06-http-persist-*`、`wp04-snapshot-gc-*`、`wp01-get-zero-copy-*`、`wp02-sched-claim-*`、`wp03-ffi-*`、`wp08-vllm-compat-*`、`wp09-dwpd-*`、`wp10-cleanup-docs-*`。
   - 提交信息必须引用问题编号（`R2-xx`/第一轮编号），一行摘要 + 测试结果；不把多个不相关修复混进一个提交，便于独立回退。
   - 每个提交可编译、单测全绿；涉及协议的改动（二进制快照、claim failure 码、meta 键布局、epoch 文件）单独提交并带兼容读取/迁移开关。
2. **推送时机与门禁**
   - 先在本地完成 WP 相关全部门禁（§4.1）；推送每 WP 分支（或 PR）前必须 CI pr 阶段绿灯；不推送含真实凭据/内网地址/基准大文件的提交（基准结果只放摘要/不含凭据）。
   - 真实机验证：在本地 loopback 门禁 + 真实组件门禁（RustFS 1.1.0 Docker/真实 vLLM）通过后，再在 `r3-real-verify` 分支/标签上跑 A/B + host245；记录证据摘要（指标/命令/结果，不含密码）到 `dev-docs/`。
   - 推送顺序按依赖：WP-00 → WP-07（部署阻断，可与并行）→ WP-06/WP-05/WP-04/WP-01 → WP-02/WP-03 → WP-08/WP-09 → WP-10；允许并行开发但合并顺序按依赖；每个合并前 rebase（不改写已评审提交的公共历史）。
   - 发布前打签 `r3-rcN`，候选通过全部门禁后才合并主分支/推送远端；禁止 force push 已推送评审分支；回退使用 `git revert` 指定提交而非重写历史。
3. **禁止事项**：不提交 `*.so`、`__pycache__`、凭据、token、真实 AK/SK、host245 密码；不使用 `|| true` 掩盖门禁；不在未更新测试的情况下声称覆盖（整改记录与实际一致）。

---

## 6. 工作量与风险排序

### 6.1 工作量估算（人日，单代理实施参考）

| 工作包 | 估算人日 | 主要风险 | 优先级/依赖 |
|---|---:|---|---|
| WP-00 构建/CI/测试骨架/基准 | 6–9 | mock 改造暴露旧契约依赖；真实 vLLM 测试环境 | P0 前置；无依赖 |
| WP-07 部署/IAM/配置/迁移/安全 | 6–8 | RustFS 1.0.7/1.1.0 策略行为差异；模板多 | P0；依赖 WP-05/06 键布局 |
| WP-05 fenced/epoch | 5–7 | 权重错配静默污染；并发切换状态机 | P0 critical；依赖 WP-06/07 |
| WP-06 HTTP/持久化/启动恢复 | 5–7 | 重试/超时/优雅退出与真实存储兼容 | P0；依赖 WP-00/04 |
| WP-01 GET 零拷贝 | 6–8 | 槽位内存安全、流式哈希、keepalive 交互 | P0 第一优先级；依赖 SA 状态、WP-02 联调 |
| WP-02 调度/预算/熔断/claim/背压 | 8–11 | 调度语义/背压/并发回归范围大 | P0；依赖 WP-00/03/07 |
| WP-03 FFI/元数据/ST-1 | 5–7 | PyO3 借用/覆盖/与 Python 同步 | P0；依赖 WP-00/02 |
| WP-04 CONTROL/GC/快照二进制 | 8–12 | GC 并发/LRU/格式/规模/trash 时序 | P0；依赖 WP-00/06/05 |
| WP-08 vLLM 兼容/网关/契约 | 4–6 | main 版本漂移/真实 vLLM 环境 | P1 但不可延后；依赖 WP-00/02/07 |
| WP-09 DWPD/容量 | 3–4 | 1.0.7 管理接口缺失、多 kvcat 拓扑 | P1；依赖 WP-07/04 |
| WP-10 清理/文档/最终门禁 | 4–6 | 文档一致性/真实机长时间测试 | P2 收尾；依赖全部 |
| **合计（含联调/回归/真实机）** | **约 60–85 人日** | 关键路径 WP-01/02/04/05 | 三阶段迭代，不可削减范围 |

### 6.2 风险排序与缓解（从高到低）

1. **GET 直写槽位内存安全（WP-01）**：使用 vLLM 槽位 mmap；任何迟到写/生命周期错误会崩溃或污染推理。缓解：保持 SA-1/SA-2 不变量、future 内写、drain/close 等待、ASAN/取消并发测试、先真机隔离桶 + 校验失败注入；保留可回退缓冲路径一个短周期。
2. **fenced 错误权重（WP-05）**：静默污染最严重。缓解：fail-closed、generation 纳入 ns、两阶段提交、drain 绑定、隔离配置真机测试、未通过前 lint 禁止 fenced；修复前保持不启用。
3. **GC/快照一致性（WP-04）**：误删/410 风暴/状态覆盖。缓解：叶子堆对照参考实现、单 delta、purge 不追加、trash 扣除、大规模灌入与故障注入、格式版本兼容、灰度小桶验证。
4. **调度/背压/claim 语义改变（WP-02）**：吞吐回退或 vLLM 背压误触发。缓解：真实 vLLM 契约测试、双实例并发前缀、失效码与指标、灰度/可回退配置；先修 XP 基础再改对象级。
5. **FFI 零拷贝接口（WP-03）**：PyO3 生命周期/覆盖不足。缓解：新接口与旧接口并存一个版本、packed 单测、Python 100% 覆盖、timeit 回归、避免跨调用借用。
6. **部署/IAM 兼容（WP-07）**：1.0.7 与 1.1.0 差异、最小权限误拦。缓解：双版本验证矩阵、能力检测显式分支、mocks3 策略测试、文档一步验收脚本；保留迁移回退。
7. **HTTP/持久化（WP-06）**：超时/重试放大或持久化阻塞。缓解：调用级超时参数、退避限制、优雅退出超时边界、故障注入、真实 RustFS 挂起演练。
8. **vLLM main 兼容（WP-08）**：上游 drift。缓解：特性探测 + 显式错误、真实 wheel 契约、main 快照 mock；不影响 0.35 主路径。
9. **DWPD/容量（WP-09）**：真实接口缺失。缓解：显式 quota 配置与告警、文档配置约束、lint 防重复。
10. **清理/文档（WP-10）**：低；通过一致性测试与清单签收。

### 6.3 建议执行顺序（关键路径）

1. 立即启动 WP-00（测试/CI/真实组件门禁/mocks3/mock_vllm 对齐）与 WP-07 的部署阻断修复（R2-10/12/13/14/24/30/31 等），并行 WP-06 超时/持久化骨架。
2. WP-05 fenced 全量修复与 WP-04 的 GC 索引/单 delta/二进制快照核心，WP-01 GET `get_into`/流式哈希实现（与 WP-02 对象级调度联调）。
3. WP-02 调度/预算/breaker/claim/背压 与 WP-03 FFI/元数据零拷贝，跑本地 loopback 基准与真实 vLLM 契约。
4. WP-08 main/网关/契约，WP-09 DWPD/容量，WP-10 清理和文档。
5. 完整跑 §4 门禁、A/B+host245 真机用例与基准报告，逐项签收 R2-01～37、R1 66 项（NOT_FIXED/PARTIAL/WORSE 全部关闭，FIXED 回归保护）以及三项不可妥协验收；未全绿不发布。