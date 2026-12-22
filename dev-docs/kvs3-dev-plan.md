# kvs3 开发计划：基于 RustFS(S3) 的 vLLM 多实例 KV 冷层

> **依据**：《最终方案：基于 RustFS(S3) 的 vLLM 多实例 KV 冷层——转储与连续流水线加载》（`vLLM-KV-FINAL_PLAN.md`，2026-12-20，下称"方案"）及其评审记录（`vLLM-KV-REVIEW.md`）。本计划只做一件事：把方案拆成可指派、可估算、可验收的开发任务，不改变方案的任何架构决策。
>
> **基线**：vLLM v0.35.0（经 compat 层兼容 main）、RustFS 1.1.0 GA（默认构建）、NIXL 1.6.0（仅 P3 门控）。
>
> **约定**：任务 ID 形如 `T<阶段>.<序号>`；工作量单位为"人日"（pd，1 人周 = 5 人日）；周次为相对周（W1 = 立项后第一周，日历日期待立项时填入）；"〔计划定义〕"表示方案未展开、由本计划补全的细节，"〔待验证〕"沿用方案附录 E 的编号。
>
> **修订 v1.1（2026-12-20）**：验证环境分为两档——档位 1 使用 mock 存储后端，档位 2 使用真实 RustFS（§2.5、§5.8、§8.1）。新增交付物 D9，T1.14 由"假 S3"扩展为 mock 存储后端，P1 增加 3 人日（§1.5）。
>
> **修订 v1.2（2026-12-20）**：对照 vLLM 官方使用指南与官方博客补充了上游核对记录（§0.3）、P0 基线的官方配置键（§4.1）、DMA 带宽与 CPU 层容量的标定（T0.7）、主层占用指标（§11.1）和主机内存预算（§10.2）；待验证项 11 据官方指南关闭，新增待验证项 12。T0.7 增加 0.5 人日。

---

## 0. 阅读指南

### 0.1 文档结构

| 章节 | 内容 | 主要读者 |
|---|---|---|
| §1 计划总览 | 目标、范围、交付物、里程碑门、工作量 | 全员、项目管理 |
| §2 团队与排期 | 角色、周历、关键路径、两档验证环境的资源需求 | 全员、项目管理 |
| §3–§4 仓库与配置 | 代码目录结构、完整配置 schema 与校验规则 | 开发 |
| §5 组件详细设计 | 每个组件的接口、数据结构、算法、状态机；mock 存储后端的设计 | 开发 |
| §6 协议与数据格式 | 键、对象、kvcat API、过滤器编码 | 开发、测试 |
| §7 WBS | 全部任务：产出、负责人、估算、依赖、验收标准 | 全员 |
| §8 测试计划 | 两档环境、测试层级与档位的对应关系、用例清单、通过标准 | 测试、开发 |
| §9–§12 交付 | CI/CD、部署与灰度、可观测性、安全 | SRE、测试 |
| §13–§14 | 风险、待验证项、验收清单 | 全员 |

### 0.2 本计划对方案的补充（不改变架构）

方案给出了架构、契约和代码骨架，但以下内容需要在开发前定死，否则各模块无法并行开工。本计划把它们补齐，均标注〔计划定义〕：

1. **配置 schema 的完整键表**：方案 §3.4 只给了样例，缺类型、默认值、取值范围和校验规则（§4.2）。
2. **kvcat 全部路由的请求/响应字段**：方案 §3.5④ 只有路由签名（§6.4）。
3. **absent 集合的过期规则**：方案要求"absent 优先于已缓存的 HIT"，但未说明对象被重新写入后如何解除（§5.2.4）。
4. **准入公式缺少的两个输入**：`t_fixed` 与 `B_h2d` 在方案 §5.7/§9 给了数值，但未列入配置（§4.2 `read_policy`）。
5. **kvcat 不可达时 `B_share` 的回退值**需要链路容量与舰队规模两个参数（§4.2 `io.*`）。
6. **过滤器快照与 kvcat 自身状态的持久化格式**（§6.5、§6.6）。
7. **两档验证环境与 mock 存储后端**：方案 §15 的测试全部默认在有存储服务器的环境执行。本计划增加 mock 存储后端，使正确性验证不依赖存储服务器；真实 RustFS 只用于必须依赖真实存储的验证（§2.5、§5.8、§8.1）。

### 0.3 上游核对记录

编写本计划时，对方案中最承重的事实重新对照了上游源码（GitHub `vllm-project/vllm` tag `v0.35.0`、`rustfs/rustfs` tag `1.1.0`），全部成立：

| 事实 | 上游证据（v0.35.0） | 结论 |
|---|---|---|
| `SecondaryTierManager` 构造签名与抽象方法 | `vllm/v1/kv_offload/tiering/base.py:209-237,247-326,407-426` | 一致 |
| `JobResult` 字段（v0.35.0 无 `finished_at`） | 同上 `:95-114` | 一致 |
| `TransferJob` 字段，`chunk_ids` 为 int32 数组 | 同上 `:83-92`；`tiering/manager.py:890-896` | 一致 |
| 工厂把 `type`/`module_path`/`backpressure` 之外的键全部作为 kwargs 传给 tier | `tiering/factory.py:62-97` | 一致 |
| `failure_threshold` 默认值只给 `fs`/`obj` | `tiering/backpressure.py:256,271-272` | 一致，自定义 tier 必须显式配置 |
| 非晋升作业带 `deferred_release` 会触发断言；无失败键时带它也会断言 | `tiering/manager.py:647-649,591-592` | 一致 |
| `reset_cache` 先 `drain_jobs()`，随后要求全部作业结果可取、无未决 release | `tiering/manager.py:1316-1324` | 一致 |
| lookup 返回 HIT 即触发 `_initiate_promotion` | `tiering/manager.py:790-799` | 一致 |
| tier 自定义指标经 `build_metric_definitions` 声明、`get_stats()` 上报，并由 spec 合并 | `tiering/base.py:432-437,439-441`；`tiering/spec.py:304`；`tiering/manager.py:1374-1381` | 一致 |
| `kv_load_failure_policy` 默认 `fail` | `config/kv_transfer.py:117` | 一致 |
| `FileMapper.from_offloading_spec(...).get_run_config()`；键名 `//` 来源 | `vllm/v1/kv_offload/file_mapper.py:76-116,128-144` | 一致 |
| MLA 自动单副本的触发条件 | `.../offloading/config.py:181-192` | 一致 |
| `may_load_async` 钩子存在 | `.../kv_connector/v1/base.py:687` | 一致 |
| RustFS 默认构建不含 `nixl`/`cuobject`/`bucket-engines` | `rustfs/Cargo.toml` `[features]`：`default = ["ftps","webdav","gcs"]` | 一致 |
| v0.35.0 tag、RustFS 1.1.0 release、#9425/#10137/#9250 均存在 | GitHub API | 一致 |
| OffloadingConnector 的平台支持 | 官方使用指南（latest）："The OffloadingConnector currently supports CUDA, ROCm, and XPU only." | 本层进一步只支持 CUDA 与 XPU（见 §1.2） |
| 二级层的 `submit_load()` 收到未物化的作业，须先调用 `materialize()`；返回假时按不传输完成 | 官方使用指南（latest）"Out-of-Tree Secondary Tiers" | 与方案 compat 层的处理一致 |
| 官方指南（latest 与 stable）描述的两处语义已与 v0.35.0 不同：晋升是"全部提交或都不提交"；`async_init` 支持 TieringOffloadingSpec | 官方使用指南 "Secondary Tiers"、"Background initialization"；v0.35.0 `tiering/manager.py:790-799`（命中即晋升）、`tiering/spec.py:339-344`（Tiering 忽略 `async_init`） | 印证了锁定版本与双版本 CI 的必要（§13.1 R2） |
| GPU 与 CPU 之间的 DMA 吞吐 | vLLM 官方博客《KV Offloading Connector》：H100、2 MB 块，单向最高约 50 GB/s，双向合计 83.4 GB/s | 方案取 25 GB/s，偏保守；P0 实测后回填配置（T0.7） |
| 各机制的引入版本 | 同上博客及《Tiered KV Offloading》博客：OffloadingConnector 于 0.11.0 引入，0.12.0 改进 KV 布局以适配 DMA，分层框架自 v0.22 可用 | v0.35.0 均已包含 |

未能在本次核对中覆盖的 RustFS 细节（环境变量名、admin API 路径、lockless 桶语义）沿用方案附录 D 的核实结论，并在 T0.2、T0.10 中安排实测确认。

---

## 1. 计划总览

### 1.1 目标

| 编号 | 目标 | 对应方案 | 验收方式 |
|---|---|---|---|
| F1 | 跨实例复用：N 个实例共享冷层，任一实例算出的前缀 KV，其他实例和重启后的实例都能复用 | §1 | 双实例 A 写 B 读，贪心输出逐 token 一致（CT/E2E 用例） |
| F2 | 转储不阻塞推理；去重、限速、寿命受控、容量自治 | §6 | 写入量 ≤ DWPD 预算；72 h soak 容量始终在水位内 |
| F3 | 连续流水线加载：S3→DRAM→HBM 与其他请求的计算重叠 | §5 | 70B/32K 冷命中 TTFT ≤ 0.6× 重算 |
| N1 | 任何存储或目录故障只表现为 MISS 或重算；调度线程上没有网络 I/O | §10 | 故障注入下请求失败数为 0；调度步 p99 回归 <2% |
| N2 | 模型、版本、布局或权重不同的 KV 永不混用；损坏必须能检出 | §4.3、§4.4 | 跨 ns 命中数为 0；篡改 100% 检出 |
| N3 | 可观测、可灰度、可回滚 | §11 | 四级开关逐级演练通过 |

### 1.2 范围

**做**：
- Rust 数据面引擎 `kvs3-engine`（PyO3 + tokio，EngineCore 进程内）。
- Rust 目录服务 `kvcat`（单进程，旁路）。
- Python 二级层 `RustFSKVTier` 及其配套（`compat.py`、配置、命名空间、准入策略）。
- mock 存储后端 `kvs3-mocks3` 与两档验证环境的启动脚本。
- 基线修复 `NormalizedObjTier`、P0 基线。
- 网关插件、`kvs3-fingerprint`、`kvs3-lint`、warm-up 工具。
- RustFS 与网络的部署基线、P0 基准、运维手册、告警。
- 测试：单元、契约、引擎、端到端、混沌、性能、soak。

**不做**（方案 §1 非目标）：
- 不改 vLLM 核心与调度语义。
- 不做 S3→HBM 直通（二级层不得触碰 GPU 内存）。
- 不做 P/D 分离，不追求持久性。
- v1 只支持全注意力 KV 组（稠密 GQA 与 MLA）；滑窗或混合模型旁路。
- mock 存储后端不进入生产环境。
- 不适配 ROCm：v0.35.0 的主层只在 CUDA 与 XPU 上是各 rank 共享的区域（`vllm/v1/kv_offload/cpu/spec.py:249-254`），本层的"一行等于一个 chunk 在全部 TP rank 上的数据"依赖这一布局。

**门控可选**（P3，W13–W16，不达标不上线）：RDMA GET、kv-cache 桶引擎评估、排队期预取。

### 1.3 交付物清单

| 编号 | 交付物 | 形态 | 产出任务 |
|---|---|---|---|
| D1 | `kvs3` Python 包 | wheel（含 `_native` 扩展），`pip install` 后 `PYTHONPATH` 或 site-packages 可导入 | T1.1–T1.13 |
| D2 | `kvcat` | 静态链接二进制 + systemd unit + 配置样例 | T1.7、T2.1–T2.6 |
| D3 | 部署基线 | `/etc/default/rustfs`、桶初始化脚本、sysctl/limits/IRQ 脚本、IAM 策略 | T0.2、T0.3、T1.17、T4.5 |
| D4 | 网关插件与工具 | `kvs3.gateway`、`kvs3-fingerprint`、`kvs3-lint`、`kvs3-warmup` | T2.8、T2.9 |
| D5 | 测试套件 | 单元、契约、引擎、e2e、混沌、性能脚本与用例 | T1.15、T2.12、T4.1 |
| D6 | P0 基准报告 | G0-1…G0-10 原始数据与结论、a/b/S_i 标定值、RustFS 真实响应样本 | T0.4、T0.7 |
| D7 | 可观测性 | 指标定义、Grafana 看板 JSON、告警规则、运维手册 RB-1…RB-6 | T2.15、T4.3 |
| D8 | 文档 | 架构说明、配置参考、协议规范、升级与回滚手册 | T4.6 |
| D9 | mock 存储后端与两档环境脚本 | `mocks3` 二进制、`tests/env/tier1.sh`、`tests/env/tier2.sh` | T1.14、T1.17 |

### 1.4 里程碑与验收门

| 门 | 时点 | 进入条件（全部满足） | 不通过时的处置 |
|---|---|---|---|
| **G0** 基础设施 | W2 末 | §8.2 的 G0-1…G0-10 全部达标；或已形成书面决策（扩网卡 / 仅 MLA 与长上下文池启用冷层 / 加第二台存储服务器）。拿到基线 TTFT、步时和 a、b、S_i | GET 差距 >30% 时先查网络与对象大小；仍不达标则执行三选一决策，P1 仅对决策选定的范围上线 |
| **G1** MVP | W6 末 | 跨实例命中；`VLLM_BATCH_INVARIANT=1` 下贪心输出 100% 一致；故障注入下请求失败数为 0；RustFS 停机时 vLLM 能启动；调度步 p99 回归 <2%；单实例 GET ≥10 GB/s；链路空闲时 70B/32K 冷命中 TTFT ≤0.6× 重算；单轮清零缓冲区测试通过 | 不进入 P2；缺陷修复后重新验收 |
| **G2** 共享治理 | W10 末 | 72 h soak 容量始终在水位内；写入量 ≤ DWPD 预算，且比全写降低 ≥50%；8 实例争用下满足 S2；Jain ≥0.9；宽限违例为 0；杀掉 kvcat 不产生失败请求 | 不进入灰度扩量 |
| **G3** 加固 | W12 末 | §8.7 的演练在两档上全部通过；四级开关逐级演练完成并计时；告警上线 | 限制在已灰度范围，不扩大 |
| **G4** 门控 | W16 末 | RDMA：吞吐不降且客户端与 RustFS CPU 降低 ≥30%；预取：批满时 TTFT p50 改善 ≥15% | 对应可选项不上线，主线不受影响 |

G0 只能在档位 2 判定。G1–G3 的每个验收项在哪一档判定见 §8.1.4：能在档位 1 判定的先在档位 1 判定，依赖真实存储的项（吞吐、TTFT 收益、容量与寿命）只在档位 2 判定。

### 1.5 工作量汇总

| 阶段 | 周 | 人日 | 人周 | 方案 §13 对照 |
|---|---|---|---|---|
| P0 基线 | W1–W2 | 13.0 | 2.6 | 2.5 |
| P1 MVP | W3–W6 | 48.0 | 9.6 | 9 |
| P2 共享治理 | W7–W10 | 35.0 | 7.0 | 7 |
| P4 加固 | W11–W12 | 15.0 | 3.0 | 3 |
| **核心合计** | **W1–W12** | **111.0** | **22.2** | **21.5** |
| P3 门控（可选） | W13–W16 | 25.0 | 5.0 | 5 |
| kv-cache 引擎 spike（并行，不计入合计） | W1–W2 | 5.0 | 1.0 | 附录 F |

核心部分比方案多 3.5 人日，来自两处：T1.14 的 mock 存储后端取代了原计划的简单假 S3（2 人日 → 5 人日）；T0.7 的标定新增了 DMA 带宽与 CPU 层容量两项（1.5 人日 → 2 人日）。

按角色（核心部分）：

| 角色 | P0 | P1 | P2 | P4 | 合计（人日） | 12 周容量（人日） | 占用率 |
|---|---|---|---|---|---|---|---|
| ENG-R（Rust，1.0 FTE） | 1.5 | 25.5 | 16.5 | 3.5 | 47.0 | 60 | 78%（另加 spike 2 人日 → 82%） |
| ENG-P（vLLM/Python，0.5 FTE） | 1.5 | 12.5 | 7.5 | 1.5 | 23.0 | 30 | 77% |
| SRE（1.0 FTE） | 6.5 | 3.0 | 6.0 | 5.5 | 21.0 | 60 | 35%（另加 spike 3 人日 → 40%） |
| QA（0.5 FTE） | 3.5 | 7.0 | 5.0 | 4.5 | 20.0 | 30 | 67% |

SRE 的估算占用率偏低。富余容量的用途：测试与灰度环境的日常运维、扩网卡专项（R1 的缓解措施）、P0 不达标时的整改，以及吸收 P1/P2 的进度风险。

---

## 2. 团队、排期与关键路径

### 2.1 角色与职责

| 角色 | 投入 | 职责 | 代码评审职责 |
|---|---|---|---|
| **ENG-R** | 1.0 FTE | `crates/kvs3-common`、`crates/kvs3-engine`、`crates/kvs3-kvcat`、`crates/kvs3-mocks3` 的存储核心与 SigV4 校验；kv-cache spike 的批量读客户端；RDMA GET | 评审 SRE 的部署脚本；与 ENG-P 互评 FFI 边界 |
| **ENG-P** | 0.5 FTE | `python/kvs3/*`（tier、compat、配置、命名空间、策略）、网关插件、工具；上游 PR | 评审 QA 的契约测试；与 ENG-R 互评 FFI 边界 |
| **SRE** | 1.0 FTE | 存储服务器、RustFS、网络、IAM、CI 基础设施、看板与告警、运维手册；kv-cache spike 的构建、部署与基准 | 评审所有部署物；基准门禁的裁决人 |
| **QA** | 0.5 FTE | 测试计划与用例、mock 的故障规则与假 kvcat、档位 1 环境脚本、契约/e2e/混沌/性能/soak 执行、缺陷跟踪 | 评审需求的可测性；G1–G4 验收的执行人 |

### 2.2 阶段日历

| 阶段 | 周次 | 目标 | 出口 |
|---|---|---|---|
| P0 基线 | W1–W2 | 档位 2 的存储就绪、门槛达标、拿到基线与标定值；同时搭好档位 1 | G0 |
| P1 MVP | W3–W6 | 引擎、tier、kvcat-lite；正确性验证先在档位 1 完成，再到档位 2 走灰度阶梯 | G1 |
| P2 共享治理 | W7–W10 | kvcat 全量、网关、双版本 CI、soak | G2 |
| P4 加固 | W11–W12 | 两档混沌、金丝雀、告警、手册 | G3 |
| P3 门控（可选） | W13–W16 | RDMA GET、kv-cache 评估、排队期预取 | G4 |

### 2.3 周计划

记号：`●` 主要工作，`○` 参与或评审，`▓` 长时间运行（soak、基准）。

| 任务 | W1 | W2 | W3 | W4 | W5 | W6 | W7 | W8 | W9 | W10 | W11 | W12 | W13 | W14 | W15 | W16 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| T0.1 存储硬件与 OS | ● |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| T0.2 RustFS 部署与桶 | ● |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| T0.3 网络调优 | ● |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| T0.4 G0 基准 |  | ▓ |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| T0.5 Day-1 键名冒烟 | ● |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| T0.6 obj 基线 + NormalizedObjTier | ● | ● |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| T0.7 标定 a、b、S_i |  | ▓ |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| T0.8 kv-cache spike（并行，SRE + ENG-R） | ● | ● |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| T0.9 仓库与 CI | ● |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| T0.10 待验证实测 |  | ● |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| T1.1 kvs3-common |  | ● |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| T1.2 引擎 GET 路径 |  |  | ● | ● |  |  |  |  |  |  |  |  |  |  |  |  |
| T1.3 引擎 PUT 路径 |  |  |  | ● |  |  |  |  |  |  |  |  |  |  |  |  |
| T1.4 存在性过滤器 |  |  |  | ● | ● |  |  |  |  |  |  |  |  |  |  |  |
| T1.5 SRPT / 截止期 / 部分成功 |  |  |  |  | ● |  |  |  |  |  |  |  |  |  |  |  |
| T1.6 熔断 / 后台初始化 / 开关 |  |  |  |  | ● | ○ |  |  |  |  |  |  |  |  |  |  |
| T1.7 kvcat-lite |  |  |  |  | ○ | ● |  |  |  |  |  |  |  |  |  |  |
| T1.8 compat.py | ● | ● |  |  |  |  |  |  |  |  |  |  |  |  |  |  |
| T1.9 TierConfig / Namespace |  | ● | ● |  |  |  |  |  |  |  |  |  |  |  |  |  |
| T1.10 RustFSKVTier 主体 |  |  | ● | ● |  |  |  |  |  |  |  |  |  |  |  |  |
| T1.11 写准入 L0–L3、L5 |  |  |  | ● | ● |  |  |  |  |  |  |  |  |  |  |  |
| T1.12 读准入与截止期 |  |  |  |  | ● |  |  |  |  |  |  |  |  |  |  |  |
| T1.13 指标 / 事件 |  |  |  |  |  | ● |  |  |  |  |  |  |  |  |  |  |
| T1.14 mock 存储后端与假 kvcat |  | ● | ● |  |  |  |  |  |  |  |  |  |  |  |  |  |
| T1.15 单元与契约测试 |  |  |  | ● | ● |  |  |  |  |  |  |  |  |  |  |  |
| T1.16 灰度阶梯与 P1 验收 |  |  |  |  | ○ | ▓ |  |  |  |  |  |  |  |  |  |  |
| T1.17 RustFS 调优落地 / IAM |  |  | ● | ● |  |  |  |  |  |  |  |  |  |  |  |  |
| T2.1 claim / 墓碑 GC |  |  |  |  |  |  | ● | ● |  |  |  |  |  |  |  |  |
| T2.2 前沿计数 |  |  |  |  |  |  |  | ● |  |  |  |  |  |  |  |  |
| T2.3 心跳与份额 |  |  |  |  |  |  |  | ● |  |  |  |  |  |  |  |  |
| T2.4 DWPD 令牌桶 |  |  |  |  |  |  |  |  | ● |  |  |  |  |  |  |  |
| T2.5 注册 / epoch / admin |  |  |  |  |  |  |  |  | ● |  |  |  |  |  |  |  |
| T2.6 快照持久化与对账 |  |  |  |  |  |  |  |  | ● |  |  |  |  |  |  |  |
| T2.7 引擎 claim / 预算 / fence / 括号探测 |  |  |  |  |  |  |  |  | ● | ● |  |  |  |  |  |  |
| T2.8 网关与 warm-up |  |  |  |  |  |  | ● | ● |  |  |  |  |  |  |  |  |
| T2.9 fingerprint / lint |  |  |  |  |  |  |  | ● |  |  |  |  |  |  |  |  |
| T2.10 main 兼容与双版本 CI |  |  |  |  |  |  |  |  | ● |  |  |  |  |  |  |  |
| T2.11 Python 侧前沿二次命中 |  |  |  |  |  |  |  |  | ● |  |  |  |  |  |  |  |
| T2.12 8 实例争用 |  |  |  |  |  |  |  |  |  | ● |  |  |  |  |  |  |
| T2.13 72 h soak |  |  |  |  |  |  |  |  | ○ | ▓ |  |  |  |  |  |  |
| T2.14 soak 环境与注入 |  |  |  |  |  |  |  |  |  | ● |  |  |  |  |  |  |
| T2.15 tc HTB / 看板 / 手册 / IAM 分离 |  |  |  |  |  |  | ● | ● | ● | ● |  |  |  |  |  |  |
| T4.1 混沌测试套件 |  |  |  |  |  |  |  |  |  |  | ● | ○ |  |  |  |  |
| T4.2 升级金丝雀 |  |  |  |  |  |  |  |  |  |  |  | ● |  |  |  |  |
| T4.3 告警 / 看板 / 手册定稿 |  |  |  |  |  |  |  |  |  |  | ● | ● |  |  |  |  |
| T4.4 四级开关演练 |  |  |  |  |  |  |  |  |  |  |  | ● |  |  |  |  |
| T4.5 安全加固 |  |  |  |  |  |  |  |  |  |  | ● |  |  |  |  |  |
| T4.6 文档与培训 |  |  |  |  |  |  |  |  |  |  |  | ● |  |  |  |  |
| T4.7 缺陷修复缓冲 |  |  |  |  |  |  |  |  |  |  | ● | ● |  |  |  |  |
| T3.1 RDMA GET |  |  |  |  |  |  |  |  |  |  |  |  | ● | ● | ● |  |
| T3.2 kv-cache 桶引擎评估 |  |  |  |  |  |  |  |  |  |  |  |  | ● | ● |  |  |
| T3.3 排队期预取连接器 |  |  |  |  |  |  |  |  |  |  |  |  |  | ● | ● |  |
| T3.4 门控验收与决策 |  |  |  |  |  |  |  |  |  |  |  |  |  |  |  | ● |

### 2.4 关键路径与并行关系

计划分两条线，在 T1.16（档位 2 的灰度阶梯）汇合。

- **存储线（档位 2）**：T0.1 → T0.2 → T0.4 → T0.7（标定 a、b、S_i）与 G0 决策。
- **开发线（档位 1）**：T0.9 → T1.1 → T1.14（mock 存储后端）；T1.8 → T1.9 → T1.10 → T1.11 → T1.12；T1.2、T1.3（引擎）与 T1.7（kvcat-lite）；以上汇合于 T1.15（契约测试）→ T1.16 → G1。
- **后续**：G1 → T2.1 → T2.3 → T2.7 → T2.12 与 T2.13（72 h soak）→ G2 → T4.1…T4.7 → G3。T2.8、T2.9、T2.10 与 T2.1…T2.7 并行。

排期上的五个约束：

- **开发线不被存储线阻塞**：T1.x 只依赖 T0.5（键名拒绝的真实响应样本）、T0.9 与 T1.1。存储服务器晚到或 G0 未达标时，档位 1 的开发与验证照常进行；G0 的结论影响的是配置取值（a、b、S_i、背压水位）和上线范围，不影响代码。
- **mock 存储后端先行**：T1.14 的存储核心在 W2 开工、W3 完成。引擎（T1.2）与契约测试（T1.15）的故障注入都依赖它。
- **契约测试的 kvcat 来源**：kvcat-lite（T1.7）就绪之前，契约测试使用假 kvcat（T1.14）控制 410 与超时；与真实 kvcat 的联调放在 T1.15 的后半段和 T1.16 中完成。
- **soak 必须独占档位 2 环境 72 h**：T2.13 安排在 W10，期间不合并改动主干的代码；W9 完成代码冻结。
- **排期最紧的是 ENG-R**：W1–W2 为 10 人日，W3–W6 为 19 人日，都接近满载。若出现延期，按顺序削减：先削减 T0.8 spike（不在关键路径），再把 T2.7 中的括号探测降级移到 P4。优先保证 G1 关键路径上的 T1.14、T1.2、T1.10、T1.15。

### 2.5 环境与资源需求

验证环境分两档，两者的差别只在存储后端以及由它产生的硬件与网络要求。

| 项 | 档位 1：mock 存储后端 | 档位 2：真实 RustFS |
|---|---|---|
| 存储后端 | `kvs3-mocks3`，本机进程（默认 `127.0.0.1:9100`） | RustFS 1.1.0，存储服务器（`10.10.0.10:9000`） |
| kvcat | 真实 kvcat，本机进程（默认 `127.0.0.1:7070`）；用量与写入量读数取自 mock（§5.4.4、§5.4.7） | 真实 kvcat，部署在存储服务器上；读数取自 statvfs 与 `nvme smart-log` |
| 硬件 | 单元、引擎、契约测试：CPU 即可（8 核、32 GB 内存）。端到端：1 个 GPU 节点，2 个 8B（TP1）实例可通过调低 `--gpu-memory-utilization` 共用一张显卡 | 见下表 |
| 网络 | 本机回环 | 100 GbE 存储网络 |
| vLLM 与 tier 的配置 | 与档位 2 相比只有 `endpoints`、`bucket`、`catalog_url`、`credentials_file` 四个键不同 | 见 §4.1 |
| 适用范围 | 开发内循环；PR 与 nightly 的全部正确性测试；短时 soak | 性能、容量与寿命、必须依赖真实存储的混沌、72 h soak、G0 门槛 |
| 启动方式 | `tests/env/tier1.sh up`：拉起 mocks3 与 kvcat，生成凭据文件与 `kv-transfer-config` | `tests/env/tier2.sh check`：连通性、键名、20 MiB GET/PUT、lockless 配置的快速检查 |

档位 2 的资源：

| 资源 | 规格 | 用途 | 需要时点 |
|---|---|---|---|
| 存储服务器 ×1 | 20×7.68 TB Gen4 NVMe（带 PLP，1 DWPD）、1×100 GbE、≥64 核、PCIe 通道 ≥96 条 | RustFS + kvcat | W1 第 1 天 |
| GPU 节点 A | 8×H100，≥1 TB DRAM，100 GbE | 8B（TP1）多实例测试、70B（TP8） | W1（档位 1 的端到端从 W5 起） |
| GPU 节点 B | 8×H200，≥1 TB DRAM，100 GbE | DSV3（MLA）验证；跨实例 A 写 B 读 | W2 |
| GPU 节点 C–F（可复用 A/B 分时） | 同上 | N=4/8/16 争用与 soak | W10 起 |
| 基准客户端 ×4 | GPU 节点兼任 | iperf3 / warp 多客户端 | W2 |
| CI runner | CPU only，可拉取 vLLM v0.35.0 与 main nightly 的 wheel | 档位 1 的契约、引擎、单元测试 | W1 |
| GPU CI runner（ nightly ） | 1 张显卡 | 档位 1 的端到端测试 | W5 |
| 模型 | Llama-3.1-8B-Instruct、Llama-3.1-70B-Instruct（固定 revision）、Qwen3-32B、DeepSeek-V3 | 标定与验收 | W1 |

官方使用指南写明 OffloadingConnector 目前只支持 CUDA、ROCm 和 XPU，因此档位 1 的端到端测试需要这三种平台之一的 GPU 节点（〔待验证 #11〕已据此关闭）。

---

## 3. 代码仓库结构

单体仓库，目录与模块名沿用方案 §3.5 的命名。

```
kvs3/
├── Cargo.toml                        # workspace：crates/*
├── crates/
│   ├── kvs3-common/                  # engine、kvcat、mocks3 共用
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── key.rs                # 键编解码：kv/<ns>/<h0h1>/<h2h3>/<hash>-g<group>.kv
│   │       ├── ns.rs                 # ns_id、描述符字段、canonical JSON
│   │       ├── fuse16.rs             # binary fuse16 过滤器的序列化/查询
│   │       ├── proto.rs              # kvcat 协议类型（serde）
│   │       ├── s3/
│   │       │   ├── mod.rs            # trait ObjectStore（GET/PUT/HEAD/DeleteObjects）
│   │       │   ├── http1.rs          # 最小 HTTP/1.1 客户端（httparse + tokio）
│   │       │   ├── sigv4.rs          # aws-sigv4，UNSIGNED-PAYLOAD
│   │       │   ├── sigv4_verify.rs   # SigV4 校验（仅 mocks3 使用）
│   │       │   ├── memory.rs         # 进程内的内存实现（mocks3 与单元测试共用）
│   │       │   └── hyper_fallback.rs # 备选实现（T1.2 吞吐不达标时启用）
│   │       └── xxh3.rs               # xxh3-64（对象校验）
│   ├── kvs3-engine/                  # PyO3 + tokio 数据面
│   │   └── src/
│   │       ├── lib.rs                # #[pymethods] impl Engine（§5.2.2）
│   │       ├── config.rs             # TierConfig 的 Rust 镜像（由 Python 传入 JSON）
│   │       ├── slots.rs              # 主层槽位窗口：边界检查、unsafe 写入的唯一入口
│   │       ├── presence.rs           # 过滤器 + adds + 自写 − removes − absent
│   │       ├── sched.rs              # SRPT + 老化；Q_max；读优先于写
│   │       ├── get.rs                # GET：先验头、read_exact 写槽、边收边算 xxh3
│   │       ├── put.rs                # PUT：claim → PUT → publish
│   │       ├── verify.rs             # 读成功条件（§6.3）
│   │       ├── breaker.rs            # 熔断器（Closed/Open/HalfOpen）
│   │       ├── kvcat_client.rs       # 快照/增量/claim/publish/report/heartbeat
│   │       ├── budget.rs             # 令牌桶、在途字节、B_share 估计
│   │       ├── flags.rs              # 开关文件轮询、read_ready/write_ready
│   │       ├── numa.rs               # 线程绑核
│   │       ├── metrics.rs            # 原子计数器快照
│   │       └── rdma.rs               # P3：RDMA GET（feature = "rdma"）
│   ├── kvs3-kvcat/                   # axum 目录服务
│   │   └── src/
│   │       ├── main.rs
│   │       ├── state.rs              # 对象表、claim 表、前沿计数、增量日志
│   │       ├── api.rs                # /v1/* 路由（§6.4）
│   │       ├── gc.rs                 # 水位、叶优先 LRU、墓碑、宽限、DeleteObjects
│   │       ├── shares.rs             # 加权 max-min 份额
│   │       ├── dwpd.rs               # 全局写令牌桶、写入量读数校准
│   │       ├── snapshot.rs           # 过滤器快照构建、持久化
│   │       ├── reconcile.rs          # LIST 对账、孤儿清扫
│   │       └── admin.rs              # 实例开关、epoch、ns 退役
│   └── kvs3-mocks3/                  # mock 存储后端（仅档位 1，§5.8）
│       └── src/
│           ├── main.rs
│           ├── store.rs              # 基于 kvs3-common::s3::memory 的对象表
│           ├── api.rs                # S3 子集路由
│           ├── faults.rs             # 故障规则引擎
│           ├── admin.rs              # /_mock/* 管理接口
│           ├── rustfs_rules.rs       # 键名校验、错误响应、定长体等 RustFS 行为
│           └── persist.rs            # 可选的磁盘持久化与掉电模拟
├── python/kvs3/
│   ├── __init__.py
│   ├── compat.py                     # v0.35.0 / main 差异（特性探测）
│   ├── config.py                     # TierConfig.parse()
│   ├── namespace.py                  # Namespace.build()、描述符、parents()
│   ├── request_state.py              # ReqState.parse()
│   ├── policies.py                   # ReadPolicy、WritePolicy
│   ├── vllm_tier.py                  # RustFSKVTier
│   ├── baseline.py                   # NormalizedObjTier
│   ├── connector.py                  # KvS3OffloadingConnector（P3 门控）
│   ├── registry.py                   # 同进程 tier 注册表（供 connector 使用）
│   ├── metrics.py                    # 指标定义与 OffloadingConnectorStats 填充
│   ├── gateway/                      # plugin.py、classify.py
│   └── tools/                        # fingerprint.py、lint.py、warmup.py、smoke_keyname.py
├── deploy/
│   ├── rustfs/                       # rustfs.env、bucket-init.sh、sysctl.conf、limits.conf、irq.sh、systemd unit
│   ├── kvcat/                        # kvcat.toml、systemd unit
│   ├── iam/                          # instance-policy.json、kvcat-policy.json
│   └── vllm/                         # 各模型 kv-transfer-config 模板
├── tests/
│   ├── unit/                         # pytest（Python）、cargo test（Rust）
│   ├── contract/                     # 对真实 TieringOffloadingManager + CPU 主层
│   ├── engine/                       # 引擎对 mocks3 的测试；fake_kvcat
│   ├── mocks3/                       # mock 自身测试；RustFS 真实响应样本
│   ├── env/                          # tier1.sh、tier2.sh
│   ├── e2e/                          # 双实例正确性
│   ├── chaos/
│   └── perf/                         # vllm bench serve 场景
├── benches/                          # iperf3/fio/warp 脚本与门槛检查；g0_quick.sh
├── ci/                               # 流水线定义
└── docs/
```

**构建产物**
- Python wheel：`maturin build --release`，产物含 `kvs3._native`（manylinux x86_64，CPython 3.12，与 vLLM v0.35.0 镜像的 Python 版本一致；版本在 T0.9 确认）。
- `kvcat`：`cargo build --release --target x86_64-unknown-linux-musl`，附 deb 包与容器镜像。
- `mocks3`：随 CI 镜像与档位 1 环境脚本分发，不进入生产镜像。
- 锁定依赖：`Cargo.lock` 入库；`aws-sigv4`、`tokio`、`axum`、`pyo3`、`httparse`、`core_affinity` 的版本在 T0.9 选定并记录。

---

## 4. 配置规范

### 4.1 vLLM 侧启动参数

沿用方案 §3.4。启动脚本由 `kvs3-lint` 校验后才允许执行（§5.6）。各模型的差异：

| 模型 | TP | `block_size` | 对象大小 | 备注 |
|---|---|---|---|---|
| Llama-3.1-8B | 1 | 128 | 16 MiB | |
| Qwen3-32B | 按部署 | 64 | 16 MiB | |
| Llama-3.1-70B | 8 | 64（长上下文池 128） | 20 MiB（40 MiB） | |
| DeepSeek-V3 | 8 | 256（GPU 块 64） | 17.2 MB | MLA 自动单副本；若与 TP=1 的 DP-attention 引擎共享，所有实例设 `canonical_layout:true` |

两档环境使用同一份配置模板，只有下表中的键不同〔计划定义〕：

| 键 | 档位 1 | 档位 2 |
|---|---|---|
| `endpoints` | `["http://127.0.0.1:9100"]` | `["http://10.10.0.10:9000"]` |
| `bucket` | `kv-tier1` | `kv-<model>` |
| `catalog_url` | `http://127.0.0.1:7070` | `http://10.10.0.10:7070` |
| `credentials_file` | `tests/env/tier1/creds.json`（`tier1.sh up` 生成） | `/etc/kvs3/creds.json` |

`tests/env/tier1.sh up` 负责生成档位 1 的这四个键及其指向的文件。

**P0 基线使用的内置 obj 层**（T0.6）：官方使用指南给出的配置键如下。指南对应的是最新版本，v0.35.0 上的最终形态在 T0.6 中对照当版文档与源码确定。

| 键 | 取值 | 说明 |
|---|---|---|
| `type` | `"obj"` | |
| `client` | `"nixl-obj"` | S3 兼容存储的客户端，默认值 |
| `store_config.bucket` | 桶名 | |
| `store_config.endpoint_override` | `host:port` | 地址不含协议，协议由 `scheme` 指定 |
| `store_config.scheme` | `"http"` | |
| `store_config.access_key` 等凭据字段 | 留空 | 留空时使用 AWS SDK 的默认凭据链（环境变量等），凭据因此不进入配置 JSON |
| `store_config.backend_params` | `{}` | 透传给 NIXL OBJ 插件的参数 |
| `prefix` | `""` | 为空时对象键以 `/` 开头，由 Day-1 键名冒烟（G0-8）确认影响 |
| `io_threads` | 基线取 16（默认 4） | 评审记录中基线使用的取值 |
| `locality`、`access_mode`、`enable_kv_events` | `"REMOTE"`、按灰度阶梯、`false` | |

**关于 `--kv_offloading_backend native --kv_offloading_size`**：这组参数出自 vLLM 官方博客，博客注明它依赖 PR #24498、预计随 0.14.0 合入。当前的官方使用指南（latest 与 stable）没有收录它，指南记载的启用方式是 `--kv-transfer-config`；这组参数也只覆盖单层的 CPU 卸载，不能配置二级层。本计划统一使用 `--kv-transfer-config`。

**`cpu_bytes_to_use` 的两点说明**（官方使用指南）：它是全部 worker 共用的总量，不是每个 worker 各一份；v0.35.0 的 TieringOffloadingSpec 忽略 `async_init`，主层在启动时一次性预取并锁定，启动耗时随该值增长（T0.7 实测）。

### 4.2 TierConfig 完整 schema

`secondary_tiers[i]` 中除 `type`、`module_path`、`backpressure` 之外的键。`type`、`module_path`、`locality`、`access_mode`、`enable_kv_events` 是 vLLM 原生键，其余为 kvs3 自定义键。

**原生键**（由工厂透传）

| 键 | 类型 | 默认 | 说明 |
|---|---|---|---|
| `type` | str | 必填 | 固定 `"RustFSKVTier"` |
| `module_path` | str | 必填 | 固定 `"kvs3.vllm_tier"` |
| `locality` | `"LOCAL"` \| `"REMOTE"` | `"REMOTE"` | 写入 `tier.locality`；请求级 `kv_load_tiers` 按它过滤 |
| `access_mode` | `"read"` \| `"write"` \| `"readwrite"` | `"readwrite"` | 灰度阶梯用 |
| `enable_kv_events` | bool | `false` | 为真且全局开启 KV 事件时，本层产生 STORAGE/REMOTE 事件 |
| `backpressure` | object | 见下 | 背压配置 |

**背压**（方案 §3.4）

| 键 | 类型 | 默认 | 说明 |
|---|---|---|---|
| `backpressure_cls` | str | 必填 | `"EMABackpressureDetector"` |
| `policy_cls` | str | 必填 | `"ThrottledDropPolicy"` |
| `high_water_s` | float | 必填 | `4 / S_i`（S_i 为 P0 标定的单实例健康写速率，MiB/s） |
| `low_water_s` | float | 必填 | `2 / S_i` |
| `failure_threshold` | int ≥1 | 必填 | 自定义 tier 类型没有默认值，必须显式给出；样例为 3 |

**连接与凭据**

| 键 | 类型 | 默认 | 校验 |
|---|---|---|---|
| `endpoints` | list[str] | 必填 | ≥1 项；每项形如 `http(s)://host[:port]`，无路径、无结尾 `/`；全部为同一存储的逻辑端点 |
| `bucket` | str | 必填 | S3 桶名规则（3–63 位，小写字母/数字/连字符）；档位 2 下须在 RustFS 的 lockless 桶列表内 |
| `region` | str | `"us-east-1"` | SigV4 区域名 |
| `credentials_file` | str | 可选 | 见 §4.4；与凭据环境变量二选一，都缺省则构造失败 |
| `catalog_url` | str | 必填 | `http(s)://host:port`，无结尾 `/` |

**启动与命名空间**

| 键 | 类型 | 默认 | 校验 |
|---|---|---|---|
| `startup_probe` | `"warn"` \| `"fail"` | `"warn"` | `fail` 时后台初始化失败将阻止启动；仅测试环境使用 |
| `namespace.model_fp` | str | 必填 | `kvs3-fingerprint` 输出的 16 位十六进制 |
| `namespace.hash_algo` | `"sha256_cbor"` | 必填 | 其他取值一律拒绝 |
| `namespace.weights_epoch` | `"static"` \| `"fenced"` | `"static"` | `fenced` 时 epoch 数值在后台初始化时从 kvcat 取得 |
| `namespace.tenant_partition` | str \| null | `null` | 强隔离租户的分区名 |

**I/O**

| 键 | 类型 | 默认 | 取值范围 | 说明 |
|---|---|---|---|---|
| `io.threads` | int | 10 | 1–64 | tokio 工作线程数 |
| `io.cpu_list` | str \| null | null | 如 `"32-41"` | 绑核列表；须位于 NIC 所在 NUMA 节点，且避开 EngineCore 主线程与 GPU worker |
| `io.connections` | int | 48 | 1–4096 | 每 endpoint 的 keep-alive 连接上限 |
| `io.max_inflight_reads` | int | 32 | 1–256 | 全局在途 GET 对象数上限 |
| `io.max_inflight_puts` | int | 3 | 1–28 | 须 ≤ ⌊28/N⌋（N 为舰队实例数） |
| `io.get_timeout_ms` | int | 5000 | 100–60000 | 单个 GET 的超时 |
| `io.put_timeout_ms` | int | 20000 | 100–120000 | 单个 PUT 的超时 |
| `io.link_bytes_per_s` 〔计划定义〕 | int | 11500000000 | >0 | 链路有效容量 C；kvcat 不可达时 `B_share` 回退为 C/N |
| `io.fleet_size` 〔计划定义〕 | int | 1 | ≥1 | kvcat 不可达时使用的 N；kvcat 可达时以注册表为准 |

**熔断**

| 键 | 类型 | 默认 | 说明 |
|---|---|---|---|
| `breaker.error_rate` | float | 0.05 | 统计窗口 10 s、样本 ≥20 时，错误率超过即打开 |
| `breaker.p99_s` | float | 2.0 | 同窗口 p99 超过即打开 |
| `breaker.open_s` | float | 30 | 打开持续时间；之后进入半开，放行 1 个探测请求 |

**读策略**

| 键 | 类型 | 默认 | 说明 |
|---|---|---|---|
| `read_policy.mode` | `"ttft"` \| `"throughput"` | `"ttft"` | |
| `read_policy.gamma` | float | 1.2 | 下限 0.8（自动调节的最低值） |
| `read_policy.min_load_tokens` | int | 2048 | |
| `read_policy.deadline_beta` | float | 1.0 | β |
| `read_policy.deadline_floor_ms` | int | 300 | |
| `read_policy.deadline_cap_ms` | int | 20000 | 须 ≤ (G − 10 s)，G = 60 s |
| `read_policy.ttft_budget_s` 〔计划定义〕 | float | 10.0 | 仅 `throughput` 模式使用 |
| `read_policy.t_fixed_s` 〔计划定义〕 | float | 0.05 | 准入公式中的固定开销 |
| `read_policy.h2d_bytes_per_s_per_gpu` 〔计划定义〕 | int | 25000000000 | 准入公式中的 `B_h2d` |
| `read_policy.prefill_cost.a_s_per_tok` | float | 必填 | 重算模型系数 a |
| `read_policy.prefill_cost.b_s_per_tok2` | float | 必填 | 重算模型系数 b |

**写策略**

| 键 | 类型 | 默认 | 说明 |
|---|---|---|---|
| `write_policy.admission` | `"second_hit"` \| `"always"` | `"second_hit"` | `always` 仅用于压测 |
| `write_policy.min_store_prompt_tokens` | int | 2048 | |
| `write_policy.frontier_window_tokens` | int | 32768 | W |
| `write_policy.session_decode_blocks` | bool | false | 会话池设为 true，同时 `offload_prompt_only:false` |
| `write_policy.prefix_closed` | bool | true | 生产必须为 true |
| `write_policy.static_rate_bytes_s` | int | 125000000 | kvcat 不可达时的每实例写速率上限 |
| `write_policy.max_pending_bytes` | int | 8589934592 | 在途写字节超过时整个作业按成功/0 字节结束 |

**引擎内部常量**〔计划定义〕（不在配置中暴露，集中定义在 `kvs3-engine/src/config.rs`）

| 常量 | 值 | 含义 |
|---|---|---|
| `K_WAY` | 8 | 请求内并发 GET 数 |
| `AGING_TAU_S` | 5.0 | SRPT 老化时间常数 |
| `DELTA_POLL_MS` | 1000 | 增量拉取间隔 |
| `HEARTBEAT_MS` | 1000 | 心跳间隔 |
| `SWITCH_POLL_MS` | 1000 | 开关文件轮询间隔 |
| `SWITCH_FILE` | `/run/kvs3/disable` | 实例级开关文件 |
| `ABSENT_TTL_S` | 600 | absent 条目本地保留时间（§5.2.4） |
| `CLAIM_TTL_S` | 60 | claim 默认 TTL |
| `CATALOG_DOWN_STOP_WRITE_S` | 600 | kvcat 不可达超过此时长自动停写 |
| `GRACE_G_S` | 60 | 墓碑宽限期 |

**kvcat 配置**〔计划定义〕（`deploy/kvcat/kvcat.toml`）

| 键 | 类型 | 默认 | 说明 |
|---|---|---|---|
| `listen` | str | `0.0.0.0:7070` | 监听地址 |
| `s3_endpoint`、`s3_bucket`、`kvcat_meta_bucket` | str | 必填 | 桶与快照桶 |
| `usage_source` | `"statvfs"` \| `"mock"` | `"statvfs"` | 用量读数来源；档位 1 设为 `mock`，从 mocks3 的管理接口读取（§5.4.4） |
| `write_meter_source` | `"smart_log"` \| `"mock"` | `"smart_log"` | 写入量读数来源；档位 1 设为 `mock`（§5.4.7） |
| `volumes` | list[str] | 20 块盘的挂载点 | 仅 `usage_source = "statvfs"` 时使用 |
| `hw`、`lw`、`ew` | float | 0.85、0.75、0.92 | 水位 |
| `grace_s` | int | 60 | 墓碑宽限期 G |
| `link_bytes_per_s` | int | 11500000000 | 份额计算用的读方向链路容量 C |

### 4.3 校验规则（构造期，全部为纯内存检查，零 I/O）

`TierConfig.parse(cfg)` 按以下顺序校验，任一失败抛 `ValueError`，错误信息带键名与实际值：

1. 未知键：出现 §4.2 之外的键 → 失败（防止拼写错误被静默忽略）。
2. 类型与范围：按 §4.2 各列。
3. `io.max_inflight_puts ≤ ⌊28 / io.fleet_size⌋`（kvcat 可达后以注册表的 N 重新检查，超限时按 ⌊28/N⌋ 执行并在日志中告警）。
4. `read_policy.deadline_cap_ms ≤ 50000`。
5. `backpressure.low_water_s ≤ high_water_s`；`failure_threshold ≥ 1`。
6. 凭据：`credentials_file` 与环境变量至少有一项；文件权限必须为 0600，属主为运行用户。
7. `namespace.hash_algo == "sha256_cbor"`。
8. `io.cpu_list` 可解析，且核数 ≥ `io.threads`。

构造期**不做**的事：不连接存储后端、不连接 kvcat、不读对象、不解析 DNS 之外的任何网络操作。

### 4.4 凭据文件

〔计划定义〕JSON 文件，权限 0600：

```json
{
  "access_key_id": "…",
  "secret_access_key": "…",
  "session_token": null
}
```

- 优先级：`credentials_file` > 环境变量 `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` / `AWS_SESSION_TOKEN`。
- 凭据不得写进 `--kv-transfer-config`，因为它会出现在进程参数和日志中。
- 实例账号的权限见 §12；轮换时替换文件内容并重启实例，引擎不热加载凭据。
- 档位 1 的凭据由 `tier1.sh up` 生成，mocks3 只接受这一组固定的测试凭据。


---

## 5. 组件详细设计

每个组件按"职责 → 接口 → 数据结构 → 算法/状态机 → 错误处理"展开。方案 §3.5 已给出骨架的，这里只写骨架之外的补充与修正；骨架本身的代码以方案为准。

### 5.1 kvs3-common

**职责**：engine 与 kvcat 共享的纯逻辑，无 I/O 依赖，可独立单元测试。

| 模块 | 内容 | 关键规则 |
|---|---|---|
| `key.rs` | `OffloadKey`（`block_hash ‖ group_idx:u32be`）与对象键的互转 | 对象键 = `kv/<ns_id>/<hex[0..2]>/<hex[2..4]>/<hex>-g<group>.kv`，`hex` 为块哈希的十六进制；结果中不得出现 `//`，不得以 `/` 开头（单元测试断言） |
| `ns.rs` | `ns_id = sha256(canonical_json(ns_fields))[:16]`；描述符的序列化与逐字段比对 | canonical JSON：键按字典序、无空白、UTF-8；比对时按排序后的字段名逐个比较 |
| `fuse16.rs` | binary fuse 过滤器的构建、序列化、查询 | 哈希为带种子的 xxh3-64；假阳性率目标 ≤0.002%（600 万键约 13.5 MB） |
| `proto.rs` | §6.4 全部请求/响应类型 | serde 派生；未知字段忽略，缺字段报错 |
| `s3/http1.rs` | 最小 HTTP/1.1 客户端：连接池、keep-alive、流水线安全的单请求单连接 | 只接受带 `Content-Length` 的定长响应体；遇到 `Transfer-Encoding: chunked` 判失败〔待验证 #4：RustFS GetObject 是否总返回 Content-Length〕 |
| `s3/sigv4.rs` | SigV4 头部签名 | `UNSIGNED-PAYLOAD`；`x-amz-date`、`x-amz-content-sha256` 由调用方传入 |
| `s3/mod.rs` | `trait ObjectStore`：`get`、`put`、`head`、`delete_objects`、`list` | 两个实现：`http1`（访问真实 RustFS 或 mocks3）与 `memory`（进程内，供单元测试与 mocks3 使用） |
| `s3/sigv4_verify.rs` | SigV4 校验 | 只供 mocks3 使用；与 `sigv4.rs` 共用规范化请求的构造逻辑 |
| `xxh3.rs` | xxh3-64 | 对象体校验用；与 RustFS 的 ETag 算法无关，二者独立 |

**吞吐后备方案**〔计划定义〕：`ObjectStore` 是 trait。若 T1.2 的单实例 GET 达不到 10 GB/s，或 RustFS 的 GET 响应不是定长体，则启用 `hyper_fallback.rs`（基于 hyper 的实现）并在 P1 验收报告中记录差异。切换不改引擎其他模块。

### 5.2 kvs3-engine

#### 5.2.1 线程与队列模型

| 线程 | 数量 | 职责 | 约束 |
|---|---|---|---|
| 调用线程（EngineCore 调度线程） | 1 | 调用全部 pymethod | 每个 pymethod 只做入队/出队和原子读取，单次调用 ≤10 µs（不含 `drain`/`await_releases`/`close`） |
| `kvs3-io-*` | `io.threads`（默认 10） | tokio 多线程 runtime：HTTP 收发、xxh3、槽位写入 | 绑定 `io.cpu_list`；从不触碰 Python 对象；不获取 GIL |
| `kvs3-ctl` | 1 | kvcat 增量拉取、心跳、快照重拉、claim/publish/report 的批量发送 | 失败按指数退避重试 |
| `kvs3-timer` | 1 | 开关文件轮询、熔断计时、`Q_max`/`B_share` 采样 | 周期 1 s |

Python→Rust 的作业提交经有界通道（容量 1024，满则该作业立即按失败上报，不阻塞调度线程）；Rust→Python 的完成结果经无锁队列回传，`poll()` 一次取走全部。

#### 5.2.2 PyO3 接口

方案 §3.5③ 的接口基础上，补齐 L0 准入、前沿计数、指标快照所需的 5 个方法（标注〔计划定义〕）。

| 方法 | 阻塞 | 语义 |
|---|---|---|
| `new(cfg_json, ns_json, row_bytes)` | 否 | 只解析配置，零 I/O。`cfg_json` 为 `TierConfig.to_json()` 的输出，另含 `tokens_per_chunk`、`tp_size`、`instance_id`；`ns_json` 为命名空间全部字段 |
| `start(region_addr, rows)` | 否 | 启动后台初始化（§5.2.10）。`region_addr` 为主层共享区首地址，`rows` 为主层行数 |
| `read_ready()` | 否 | 已就绪 ∧ 熔断关闭 ∧ 未栅栏 ∧ 非 MISS-only ∧ 读开关开启 |
| `write_ready()` 〔计划定义〕 | 否 | 已就绪 ∧ 熔断关闭 ∧ 未栅栏 ∧ 非 MISS-only ∧ 写开关开启 ∧ kvcat 写份额允许 ∧ DWPD 余额 >0 |
| `maybe_present(key)` | 否 | `(快照 ∨ adds ∨ 自写) ∧ ¬removes ∧ ¬absent` |
| `is_absent(key)` | 否 | 键是否在本地 absent 集合中 |
| `contiguous_present(keys, start)` | 否 | 从 `start` 起连续存在的键数，一次 FFI |
| `inflight_read_bytes()` 〔计划定义〕 | 否 | 准入公式中的 Q |
| `b_share_bytes_per_s()` 〔计划定义〕 | 否 | 准入公式中的 `B_share`（§5.2.12） |
| `submit_get(job, slots, keys, pos, parents, prio_bytes, deadline_s)` | 否 | 入队 GET 作业。`slots` 为 int32 数组，与 `keys` 一一对应；`parents[i]` 为键 i 在请求顺序中的前一个键，首块为空；`deadline_s` 为相对提交时刻的秒数 |
| `submit_put(job, slots, keys, meta)` | 否 | 入队 PUT 作业。`meta` 为 JSON：每键的 `pos`、`parent`、`class` |
| `poll()` | 否 | 取走全部完成项 `Completion{job_id, ok: Vec<bool>, bytes, seconds, finished_at, release_token}`。`ok[i]` 为"已校验/已写入"位 |
| `released_tokens()` | 否 | 迟到写窗口已过的 RDMA 令牌（P3；HTTP 路径恒为空） |
| `mark_absent(keys)` | 否 | 写入 absent 集合，并异步上报 kvcat |
| `verify_nonehash(nh)` | 否 | 首个请求时调用；与描述符比对，不符则进入 MISS-only |
| `note_frontier(keys, req_tag)` 〔计划定义〕 | 否 | 异步上报前沿 MISS |
| `frontier_count(key)` 〔计划定义〕 | 否 | 该键的前沿计数；回执未到时为 0 |
| `drain(cancel_queued)` | **是**（释放 GIL） | 取消未开始的作业并按失败上报；等待在途作业结束，上限为各自的 GET/PUT 超时。完成后全部结果可由下一次 `poll()` 取到 |
| `await_releases()` | **是**（释放 GIL） | P3：等待 RDMA 迟到写窗口关闭，上限为服务端传输超时 + 余量 |
| `fence()` | 否 | 进入栅栏态（§5.4.8） |
| `stats()` 〔计划定义〕 | 否 | 返回指标快照 dict（§11.1） |
| `current_ns_id()` 〔计划定义〕 | 否 | 当前生效的 ns_id（栅栏后可能变化） |
| `close()` | **是**（释放 GIL） | 停止全部线程，幂等 |

#### 5.2.3 槽位安全（全部 unsafe 的唯一入口 `slots.rs`）

主层共享区是一个一维内存区，`rows` 行，每行 `row_bytes` 字节。引擎用裸指针写入，规则如下：

1. 启动时记录 `base`、`rows`、`row_bytes`；断言 `rows × row_bytes ≤ 区域长度`。
2. 每次 GET 写入前检查 `0 ≤ slot < rows`，越界即丢弃该对象并按失败上报，绝不写入。
3. 写入窗口固定为 `[slot × row_bytes, (slot + 1) × row_bytes)`；写入只使用 `write_exact`/`read_exact` 语义的循环，累计写入字节数不得超过 `row_bytes`。
4. **先验头、后写体**：响应头全部通过校验（§6.3 的前 3 项）后才开始写槽。
5. 取消或截止期到达时，先取消 HTTP 读，再等 I/O 任务确认"已停止写槽"，之后才上报完成。
6. 测试要求：单轮写入清零缓冲区，并检查未涉及的槽位保持不变；对 `slots.rs` 跑 fuzz 与 Miri/ASan（方案 §3.5③）。

#### 5.2.4 存在性过滤器与 absent 集合

`presence.rs` 维护四个集合，查询 `maybe_present(k)` 的定义为：

```
present(k) = (fuse16(k) ∧ k ∉ removes) ∨ (k ∈ adds) ∨ (k ∈ own_writes)
result(k)  = present(k) ∧ k ∉ absent
```

| 集合 | 来源 | 生命周期 |
|---|---|---|
| 快照过滤器 | kvcat `snapshot`，或 kvcat 不可达时的 `kvcat-meta/<ns>/snap-latest` | 被更新的快照替换 |
| `adds` | 增量中的新增项，记录其 `seq` | 收到 `seq ≥` 其 `seq` 的新快照时清除 |
| `removes` | 增量中的删除项（墓碑），记录其 `seq` | 同上 |
| `own_writes` | 本实例 PUT 成功且已校验的键 | 收到包含该键的新快照时清除；对象被墓碑删除时由 `removes` 覆盖 |
| `absent` | 本实例 GET 失败的键（404、损坏、元数据不符） | 〔计划定义〕每条记录失败时的增量 `seq` 与时间；满足任一条件即删除：(a) 收到 `seq` 大于其记录值的 `adds` 且包含该键——说明对象已被重新写入；(b) 超过 `ABSENT_TTL_S`（600 s）。过期后回到由过滤器决定 |

假阳性的处理：过滤器误判"有" → GET 404 → 进入 absent → 本请求截断、其他请求的已缓存 HIT 作废（§5.3.5）。

落后过多：kvcat 对 `delta?since=` 返回 410 时，客户端重拉快照，期间 `read_ready` 保持为真（旧快照仍可用），替换操作原子完成。

#### 5.2.5 GET 路径

```
取对象键 → 发 GET（无 Range，整对象）
  → 读响应头
      非 200            → 该键失败，reason = status（404 记 absent）
      Content-Length ≠ row_bytes 或 chunked → 失败，reason = len
      x-amz-meta-kv-ns ≠ ns_id            → 失败，reason = ns，上报 corrupt
      x-amz-meta-kv-key ≠ 本键            → 失败，reason = key，上报 corrupt
      x-amz-meta-kv-parent ≠ 期望父键     → 失败，reason = parent，上报 corrupt
  → 循环 read 到槽位窗口，边读边算 xxh3
  → 读完：xxh3 ≠ x-amz-meta-kv-xxh3       → 失败，reason = xxh3，上报 corrupt；槽位内容作废（由 manager 释放）
  → 全部通过：ok = true
```

- 失败的槽位不由引擎清零：manager 在 `complete_write(…, False)` 后释放该槽位，未校验的字节不会以可读状态留在主层。
- 传输错误（连接失败、超时、5xx）计入熔断器；404 与校验失败不计入。

#### 5.2.6 PUT 路径

```
取作业的保留键集合（已通过 L1–L5）
  → kvcat 批量 claim（owner = instance_id，TTL 60 s）
      granted      → 继续
      exists/busy/tombstoned → 跳过该键
      kvcat 不可达 → 降级为只做本地去重（L4），全部视为 granted
  → 逐键 PUT（并发 ≤ max_inflight_puts），直接从槽位读取对象体，边读边算 xxh3
      头部：x-amz-meta-kv-{fmt,ns,key,len,xxh3,pos,parent,writer,class}，可选 kv-mac
      无 Content-MD5；UNSIGNED-PAYLOAD
  → PUT 200：ok = true，own_writes 加入该键
  → 整个作业结束：上报 Completion（Python 据此上报 JobResult，manager 解 pin）
  → 异步 publish 到 kvcat（重试直到成功或作业被对账收编）
```

- PUT 失败直接按失败上报，不重试；只有 503 SlowDown 且作业未超时才重排一次（方案 §6.4）。
- PUT 永远走 HTTP，即使 P3 启用了 RDMA。

#### 5.2.7 调度

- **请求间**：SRPT + 老化。作业优先级 `prio = remaining_bytes / (1 + wait_s / AGING_TAU_S)`，值小者先出队；`remaining_bytes` 随对象完成递减。
- **请求内**：按 `kv-pos` 顺序发起，最多 `K_WAY = 8` 个对象在途。
- **读优先于写**：读队列非空时不出队写作业。
- **在途上限**：全局在途 GET 对象数 ≤ `max_inflight_reads`；每实例在途读字节 ≤ `Q_max = B_share × 1 s`；PUT 并发 ≤ `max_inflight_puts`。

#### 5.2.8 截止期、取消与部分成功

GET 作业状态机：

```
Queued ──出队──► Running（≤K_WAY 个对象在途）
Running ──全部 ok────────────────────────────► Done
Running ──截止期到 / 传输错误 / 校验失败──────► Partial 或 Failed
Queued ──drain(cancel_queued) / fence────────► Cancelled（全部键按失败上报）
```

截止期到达时的动作顺序（顺序不可颠倒）：

1. 停止发起新的 GET。
2. 取消全部在途 HTTP 读。
3. 等待每个 I/O 任务确认已停止写槽。
4. 上报 `ok` 位图；已校验的键为 true。

HTTP 路径因此不需要 `deferred_release`；它只用于 P3 的 RDMA GET 不确定态。

#### 5.2.9 熔断器

```
Closed ──窗口(10 s, 样本≥20) 内错误率 > 5% 或 p99 > 2 s──► Open
Open ──持续 30 s──► HalfOpen ──1 个探测请求成功──► Closed
                                   └──失败──► Open（重新计时 30 s）
```

- 熔断打开期间：`read_ready` 与 `write_ready` 均为假，即 lookup 返回 MISS、写入跳过。
- 探测请求为 `HEAD _ns/<ns_id>.json`，不占用数据面配额。
- 状态变化写日志并计入 `breaker_state` 指标。

#### 5.2.10 后台初始化与就绪状态

`start()` 之后在后台按序执行，每一步失败都按指数退避（1、2、4…30 s 封顶）重试：

1. 绑核，初始化连接池。
2. 读取凭据，构造 SigV4 签名器。
3. 向 kvcat 拉取快照；失败则从 S3 读取 `kvcat-meta/<ns>/snap-latest`；两者都失败则保持未就绪。
4. 向 kvcat 注册描述符；失败则读写 `_ns/<ns_id>.json`：不存在则写入，存在则逐字段比对；不一致则进入 MISS-only 并告警。
5. 置位就绪；启动增量、心跳、开关轮询。

`startup_probe` 的两种取值：

| 取值 | 第 3、4 步全部失败时 |
|---|---|
| `warn`（默认） | vLLM 照常启动，本层保持未就绪（lookup MISS、store 跳过），后台持续重试 |
| `fail` | `start()` 抛出异常，阻止启动；仅测试环境使用 |

就绪标志的组合见 §5.2.2 的 `read_ready`/`write_ready`。

#### 5.2.11 kvcat 客户端

| 循环 | 周期 | 内容 | 失败处理 |
|---|---|---|---|
| 增量 | 1 s | `GET delta?since=seq`，应用 adds/removes，推进 `seq` | 连续失败计入 `catalog_lag_seconds`；返回 410 则重拉快照 |
| 心跳 | 1 s | 上报 ns、epoch、读/写需求与权重、`applied_seq`；接收份额与开关 | 不可达时份额回退（§5.2.12），`read_enabled` 保持上一次的值；超过 600 s 自动停写 |
| 上报 | 1 s | 批量发送 `access`、`absent`、`corrupt`、`frontier` | 丢弃已过期的 absent/corrupt 上报；frontier 最多保留 10 s |
| 开关 | 1 s | 检查 `/run/kvs3/disable` | 文件存在即关闭读和写；文件内容为 `read` 或 `write` 时只关闭对应方向〔计划定义〕 |

所有 kvcat 请求的客户端超时为 200 ms〔计划定义：方案给出 50–200 ms，取上限以适应 600 万键规模下的增量响应〕。

#### 5.2.12 预算与带宽估计

| 量 | 定义 |
|---|---|
| `EMA_1s` | 最近 1 s 内完成的 GET 字节数的指数滑动平均（时间常数 1 s） |
| `grant` | kvcat 心跳下发的 `read_grant_bytes_per_s` |
| `B_share` | `EMA_1s > 0` 时取 `min(EMA_1s, grant)`；空闲时取 `grant`；kvcat 不可达时取 `link_bytes_per_s / fleet_size` |
| `Q_max` | `B_share × 1 s` |
| 写令牌桶 | 容量 = `write_grant_bytes_per_s × 1 s`，速率 = `write_grant_bytes_per_s`；kvcat 不可达时为 `static_rate_bytes_s`。`try_take` 非阻塞 |
| 在途写字节 | 全部未完成 PUT 作业的对象体之和；超过 `max_pending_bytes` 时整个新作业按成功/0 字节结束 |

### 5.3 Python 层

#### 5.3.1 compat.py

沿用方案 §3.5①，并增加一项〔计划修正〕：

```python
def primary_view(tier) -> memoryview:
    """v0.35：self._primary_kv_view；main：从 parent_ctx 取视图。"""
```

原因：方案的 `start_background_init` 直接读 `self._primary_kv_view`，该属性只在 v0.35.0 的基类里存在。main 上的取法在 T2.10 对照 main 源码确定，并由契约测试守护。

其余函数（`base_init_kwargs`、`materialize`、`job_result`、`stored_event`、`prefix_keys`、`none_hash`）不变。

官方使用指南（latest）对 `materialize()` 的描述与这里的处理一致。同一份指南把晋升描述为"全部提交或都不提交"，并称 `async_init` 支持 TieringOffloadingSpec；这两点都与 v0.35.0 的源码不同，说明指南对应的是比 v0.35.0 更新的版本。契约测试以所锁定版本的源码为准，不以指南为准。

#### 5.3.2 Namespace

```python
ns_fields = FileMapper.from_offloading_spec("", spec, blocks_per_file=spec.blocks_per_chunk,
                                           parallel_agnostic=True).get_run_config()
ns_fields |= {"model_fp", "hash_algo", "kv_cache_layout", "worker_kv_bytes_per_block",
              "vllm_minor", "tier_fmt", "weights_epoch", "tenant_partition"}
ns_id = sha256(canonical_json(ns_fields))[:16]
```

- `Namespace.build` 为纯计算，零 I/O，在构造期调用。
- `Namespace.parents(ctx, keys)`：按 `compat.prefix_keys(ctx)` 的顺序，返回每个键的前一个键（`k` 字符串），首块为空字节串。
- 描述符见 §6.2。

#### 5.3.3 ReqState

```python
@dataclass
class ReqState:
    req_id: str
    cls: str                  # auto | session | shared | never | prefetch
    tenant: str | None
    persist: bool
    load_enabled: bool        # 网关未关闭本请求的冷层加载
    store_enabled: bool       # L1 的结果
    num_prompt_tokens: int | None
    decided: dict[OffloadKey, bool]      # (请求, 键) → 是否返回 HIT
    cut_pos: int | None                  # 该位置及之后一律 MISS
    admitted: bool | None                # 读准入结论，None 表示尚未决策
    remaining_bytes: int                 # 已判 HIT 但尚未完成的字节数
    deadline_s: float                    # 最近一次 submit_load 使用的截止期
    frontier_key: OffloadKey | None      # 首个 MISS 位置的键（前沿二次命中）
    frontier_admitted: bool              # kvcat 回执计数 ≥2
    store_frontier_ok: bool              # L3：一旦某块被丢弃即置 False
```

`ReqState.parse(ctx, cfg)` 从 `kv_transfer_params["kvs3"]` 读取 `class`、`tenant`、`persist`，缺失时取 `auto`/`None`/`False`；读取失败（类型错误、未知 class）按 `class=auto` 处理并计数 `requests_total{op="parse",result="invalid"}`，不让请求失败。

#### 5.3.4 lookup 算法

与方案 §3.5② 的 `lookup` 一致，补充每一步对应的 `lookup_decisions_total` 标签值：

| 步骤 | 条件 | 返回 | 标签 |
|---|---|---|---|
| 1 | 请求状态不存在，或 `load_enabled` 为假，或 `read_ready()` 为假 | MISS | — |
| 2 | 已缓存决策为 HIT，且键在 absent 集合 | 作废缓存，继续 | `absent` |
| 3 | `cut_pos` 已设置且 `pos ≥ cut_pos` | MISS（缓存为 False） | 沿用截断原因 |
| 4 | `maybe_present` 为假 | MISS（缓存为 False，更新 `cut_pos`，上报前沿） | — |
| 5 | 读准入拒绝 | MISS（缓存为 False，更新 `cut_pos`） | `admission` 或 `small` |
| 6 | 以上都不成立 | HIT（缓存为 True） | `hit` |

步骤 1 中因未就绪、熔断、栅栏、MISS-only 而返回的 MISS 分别计入 `breaker`、`fenced` 等标签（未就绪与开关关闭合并为 `breaker` 之外的 `not_ready`〔计划定义〕）。

#### 5.3.5 失败失效（活锁修复）

`_on_load_failed(ctx, bad)` 的三条动作与方案 §5.2 一致：

1. `engine.mark_absent(bad)`。
2. `cut = min(失败键位置)`；`st.cut_pos = min(st.cut_pos, cut)`。
3. 把 `st.decided` 中位置 ≥ `st.cut_pos` 的 HIT 全部改为 False。

由此每个键在全局最多失败一次，每个请求最多多做一次晋升。单元测试 UT-03 为此行为的回归测试。

#### 5.3.6 ReadPolicy

**准入**（每个请求在首个到达本层的键上决策一次，结果缓存在 `st.admitted`）：

```
keys = compat.prefix_keys(ctx) 按位置升序
idx  = key 在 keys 中的下标（找不到则为 0）
n    = engine.contiguous_present(keys, idx)
L    = n × tokens_per_chunk
若 L < min_load_tokens：拒绝（small）
S_hit = n × row_bytes
c     = key 的位置 − tokens_per_chunk            # 已在 GPU/CPU 中的前缀长度
Q     = engine.inflight_read_bytes()
B     = engine.b_share_bytes_per_s()
ETA   = (Q + S_hit) / B + t_fixed + S_hit / (TP × B_h2d)      # MLA 单副本时 TP 取 1
T_rec = a × L + b × ((c + L)² − c²)
ttft 模式：       准入 ⇔ ETA ≤ γ × T_rec
throughput 模式： 准入 ⇔ ETA ≤ ttft_budget_s
```

**截止期**（在 `submit_load` 时计算）：

```
L = 本作业键数 × tokens_per_chunk；c = 首键位置 − tokens_per_chunk
T_rec = a × L + b × ((c + L)² − c²)
D = clamp(β × T_rec, deadline_floor_ms/1000, min(deadline_cap_ms/1000, G − 10 s))
```

**γ 自动调节**〔计划澄清〕：方案要求"冷命中 P99 TTFT 超过同长度重算 P99 的 1.1 倍时 γ ×0.9，下限 0.8"。tier 看不到请求的 TTFT（`ReqContext` 不含该信息），因此引擎内用晋升作业耗时作代理：每 5 分钟统计一次，样本 ≥50 且晋升耗时 p99 > 1.1 × 同批 `T_rec` 的 p99 时，γ 乘以 0.9。真实的 S2 由性能基准（§8.6）判定，结果回填到配置。

#### 5.3.7 WritePolicy.plan

在 `submit_store` 内执行，全部为内存操作；返回 `Plan{keys, chunk_ids, meta}`。

```
输入：job.keys、job.chunk_ids、请求状态 st
0  st 不存在，或 engine.write_ready() 为假                → 空计划（L0）
1  st.store_frontier_ok 为假                              → 空计划（L3，此前已断链）
2  在途写字节 + 本作业字节 > max_pending_bytes            → 空计划，按"预算"计数（L5）
3  逐键按类别表判定是否可写（L2，见下表）；L1 已在 on_new_request 中完成
4  for key 按位置升序：
     a. L2 类别（见下表）；不通过 → continue
     b. L3 前缀闭合：若 key 不是请求首块，且其前一个键既不存在、也未在本作业保留集合中、
        也不是本请求此前已写入的键 → st.store_frontier_ok = False；break
     c. L4 预检：engine.maybe_present(key) 为真 → continue（已存在）
     d. L5 令牌：try_take(row_bytes) 失败 → st.store_frontier_ok = False；break
     e. 保留
5  引擎在 PUT 前对保留键做 kvcat claim（L4 的第二级）
```

| 请求类别 | prompt 块 | decode 块（位置 > `num_prompt_tokens`） |
|---|---|---|
| `shared`、`session` | 首次即写 | 仅 `session` 且 `session_decode_blocks` 为真 |
| `auto` | `admission=second_hit` 时，只写前沿窗口 `[p_f, p_f + W)` 内的键，且需要 kvcat 回执计数 ≥2；回执未到即拒绝。`admission=always` 时首次即写 | 不写 |
| `never`、`prefetch` | 不写（L1 已设 `receives_stores=False`） | 不写 |

全部键被过滤时返回 `JobResult(success=True, transfer_bytes=0)`。

#### 5.3.8 作业结果映射

| 完成 | JobResult |
|---|---|
| GET，全部成功 | `success=True`，`successful_keys=None`，`deferred_release=None` |
| GET，部分成功 | `success=False`，`successful_keys=全部已校验的键`，`transfer_bytes=已校验字节`，`deferred_release=None` |
| GET，全部失败 | `success=False`，`successful_keys=None` |
| PUT，任意 | `success = 无失败键`，`transfer_bytes=已写入字节`，绝不带 `deferred_release` |
| PUT，全部被过滤 | `success=True`，`transfer_bytes=0`（0 字节不进入背压 EMA） |

`successful_keys` 必须是原键集合的子集（UT-05）。

#### 5.3.9 drain 与 shutdown

`drain_jobs()` 的顺序：`engine.drain(cancel_queued=True)` → `await_releases()`（P3）→ 置位并清空全部 release 事件 → `weights_epoch == "fenced"` 时 `engine.fence()`。返回后须满足：manager 的下一次 `get_finished_jobs()` 能取到每个在途作业的结果；没有未置位的 release 事件。

`shutdown()` 调用 `engine.close()`，重复调用无副作用。

#### 5.3.10 指标、事件与配置信息

- `build_metric_definitions` 声明 §11.1 的 `vllm:kv_offload_rustfs_*` 指标；`get_stats()` 每步把 Python 侧计数与 `engine.stats()` 的快照合并进一个 `OffloadingConnectorStats` 返回。
- `config_info_keys`/`config_info` 公布 `ns_id`、`bucket`、`endpoints` 数量、`weights_epoch`；不得声明 `tier` 标签。
- `enable_kv_events` 为真且全局开启 KV 事件时，PUT 成功的键通过 `take_events()` 产生 `OffloadingEvent(removed=False, medium=STORAGE, locality=REMOTE)`。GC 由 kvcat 中心执行，实例侧不产生 removal 事件。

### 5.4 kvcat

#### 5.4.1 数据结构

```rust
struct Obj   { len: u32, pos: u32, parent: KeyId, class: Class,
               t_store: u64, t_access: AtomicU64, hits: AtomicU32, state: State }
enum  State  { Present, Tomb { at_ms: u64 } }
enum  Class  { Auto, Session, Shared }

struct NsState {
    objs: HashMap<KeyId, Obj>,
    child_count: HashMap<KeyId, u32>,      // 叶优先 GC 用
    claims: HashMap<KeyId, Claim { owner, exp_ms }>,
    frontier: HashMap<KeyId, Frontier { count, reqs: HashSet<u64>, last_ms }>,
    log: VecDeque<Delta { seq, adds, removes }>,   // 保留 ≥600 条
    descriptor: Descriptor,
    snapshot: Arc<Snapshot>,               // 当前过滤器快照
}
struct Instance { ns, epoch, last_heartbeat_ms, read_demand, write_demand,
                  read_weight, write_weight, applied_seq,
                  read_enabled: AtomicBool, write_enabled: AtomicBool }
```

`KeyId` 为 §6.1 的 `k` 字符串。内存预算：1000 万对象约 1 GB。

#### 5.4.2 增量日志与快照

- 每个 mutate 操作（publish、tombstone、purge）追加一条 `Delta`，`seq` 单调递增。
- 快照每 5 分钟构建一次；若自上次快照以来的 `adds` 数超过对象总数的 10%，则提前构建。
- 快照包含全部 `Present` 键的 fuse16 过滤器与 `seq`；持久化到 `kvcat-meta/<ns>/snap-latest`。
- kvcat 自身的完整状态（对象表、描述符）每 5 分钟压缩后写入 `kvcat-meta/<ns>/state-latest.zst`〔计划定义〕，用于 kvcat 重启恢复。

#### 5.4.3 claim 与 publish

| 操作 | 规则 |
|---|---|
| `claim` | 键无记录且无墓碑 → `granted`（写入 claim 表）；键为 `Present` → `exists`；已有未过期且属主不同的 claim → `busy`；键为墓碑 → `tombstoned`。过期 claim 可被覆盖 |
| `publish` | 属主与 claim 一致，或该键无 claim 时生效：状态置 `Present`，写入元数据，追加 add 增量。属主不一致 → 跳过。同一键重复 publish（xxh3 相同）→ 幂等跳过 |

#### 5.4.4 GC

每 5 s 执行一轮：

```
u = usage()                                   # 档位 2：20 块盘 statvfs 的已用比例；档位 1：mocks3 的用量读数
if |u − Σlen×1.25/总量| > 5%: 记告警日志（交叉校验）
if u ≥ EW(92%): write_enabled = false
if u < HW(85%): write_enabled = true          # 滞回
if u > HW:
    target = (u − LW(75%)) × 总量
    for k in pick_leaf_lru(target, 顺序 Auto → Session → Shared):
        tombstone(k)                          # 状态置 Tomb，追加 remove 增量
for batch in due_tombstones(G = 60 s).chunks(1000):   # 宽限期内无访问上报才到期
    s3.delete_objects(batch, 带 x-amz-checksum-*)
    purge_if_still_tomb(batch)
```

**叶优先 LRU**：只淘汰 `child_count == 0` 且状态为 `Present` 的键；同一类别内按 `t_access` 从旧到新。叶子被淘汰后，其父节点成为新的叶子，因此总是先删尾部、最后删头部。

**兜底**：桶上的 ILM 规则 30 天过期、未完成的 MPU 1 天清理，仅用于防泄漏。

**不做的事**：不开硬配额（#9425）。

#### 5.4.5 前沿计数

`report.frontier[{key, req}]`：对每个 `(key, req)` 只计一次，条目 6 h 无更新即删除。响应返回所上报键的当前计数。计数 ≥2 表示此前已有其他请求在同一前沿 MISS，写准入据此放行。

#### 5.4.6 份额

每次心跳处理时，对同一 ns 下的活跃实例（心跳 5 s 内）计算读份额：

```
输入：d_i（读需求字节/秒）、w_i（权重 = 每 GB 节省的 GPU 秒 × 租户优先级）、C（读方向链路容量）
求 θ 使 Σ min(d_i, w_i × θ) = C
grant_i = min(d_i, w_i × θ)
```

写份额同理，但总预算取 DWPD 令牌桶的当前速率，且每个实例不超过其配置的 `static_rate_bytes_s`。份额有效期 5 s；过期时实例回退到 `C/N_active`。

#### 5.4.7 DWPD

- 全局令牌桶：长期速率 `W_avg`（§6.6 的公式，默认约 1.0 GB/s），突发额度 2 TB。
- 每 60 s 读取写入量并计算 24 h 滑动写入量与实际 DWPD。档位 2 读取全部 20 块盘的 `nvme smart-log` 的 `data_units_written`；档位 1 读取 mocks3 的写入量读数（§5.8）。
- 实际 DWPD 超过 1.0 时，把长期速率按比例下调到 `W_avg / 实际 DWPD`；7 日消耗超过预算的 1.2 倍时告警。

#### 5.4.8 注册、epoch 栅栏与实例开关

- **注册**：首个注册者写入描述符；后来者逐字段比对，不一致返回 `mismatch{fields}`。`none_hash_fp` 允许后续补填（首个请求时才知道），已存在且不同才算不一致〔计划定义〕。
- **epoch**：`POST /v1/admin/epoch/bump` 递增全局 epoch。处于 `fenced` 的实例在心跳中得到新 epoch 后，用新 epoch 重算 ns_id、重新注册并拉取快照，然后退出栅栏态。
- **实例开关**：`POST /v1/admin/instances/{id}/flags` 设置某实例的 `read_enabled`/`write_enabled`，经下一次心跳（≤5 s）下发。

#### 5.4.9 对账

| 时机 | 动作 |
|---|---|
| kvcat 启动 | 载入 `state-latest.zst`（不存在则从空表开始）；对 `kv/` 前缀执行 ListObjectsV2，对不在表中的对象逐个 HEAD：元数据完整且 ns 一致则收编，否则墓碑并删除 |
| 每小时 | 同上的孤儿清扫，只处理创建时间超过 10 min 且无 claim 的对象 |
| 过滤器 | 对账完成后重建快照 |

600 万对象规模下 LIST 与 HEAD 的耗时〔待验证 #9〕；超过 5 min 时在实例侧表现为较长时间的"快照滞后"，读取仍可用旧快照。

### 5.5 基线修复与可选连接器

**`NormalizedObjTier`**（`kvs3/baseline.py`）：方案 §3.5⑥ 原样实现。只在 Day-1 冒烟测试（G0-8）证实内置 obj 层的键名被 RustFS 拒绝时启用；它读取私有字段 `_file_mapper`，由契约测试守护，并同步向上游提 PR。

**`KvS3OffloadingConnector`**（`kvs3/connector.py`）：P3 门控项（T3.3），方案 §3.5⑤。启用条件：批满场景下 TTFT p50 改善 ≥15% 且无队头阻塞告警；启用时该实例池须设 `sync_load_budget_bytes:0`。

### 5.6 网关插件与工具

**网关插件**（`kvs3/gateway/plugin.py`）：方案 §3.5⑦ 的 `rewrite`。`classify(body)` 的规则〔计划定义〕：

| 判定 | 条件 | class | persist |
|---|---|---|---|
| 共享文档命中 | 请求前缀与网关登记的共享前缀库（系统提示、RAG 文档）匹配，匹配长度 ≥ `min_load_tokens` | `shared` | 该文档首次出现时为真 |
| 会话 | 请求带 `X-Session-ID`，且不属于上一行 | `session` | 假 |
| 其他 | — | `auto` | 假 |

- 共享前缀长度作为 `max_offload_tokens` 注入，仅限 `shared` 类。
- 会话亲和：按 `X-Session-ID` 一致性哈希选择实例。
- 网关自用的 `X-Session-ID` 在 DP 部署下如何映射到路由头〔待验证 #8〕。

**工具**

| 工具 | 功能 | 用途 |
|---|---|---|
| `kvs3-fingerprint --model <dir> --revision <sha> --quant <q> --hf-overrides <json> --attn-backend <b>` | 输出 16 位十六进制 `model_fp`。输入为 revision、权重清单（`model.safetensors.index.json` 的 sha256 与各分片大小）、量化方式、`hf_overrides`、rope 参数、KV scale 来源、注意力后端的 canonical JSON 的 sha256〔计划定义：权重清单取索引文件与分片大小，不做全量权重哈希；`--full-hash` 选项可对全部分片做 sha256〕 | 配置生成 |
| `kvs3-lint --config <kv-transfer-config.json>` | 校验：`kv_load_failure_policy == "recompute"`；哈希算法为 `sha256_cbor`；TierConfig 通过 §4.3；`endpoints`/`bucket`/`namespace.model_fp` 在共享同一冷层的实例间一致；凭据不在 JSON 中 | CI 与启动脚本前置检查 |
| `kvs3-warmup` | 发送 warm-up 请求：`max_tokens=1`、`max_offload_tokens=0`、`kvs3.class="prefetch"`；`priority` 的取值语义〔待验证 #8〕 | 会话迁移、扩容预热、工具调用期间、RAG 文档确定之后 |
| `kvs3-smoke-keyname` | Day-1 键名冒烟（G0-8） | P0 |

### 5.7 对方案骨架的修正

开发时按下列修正实现，其余以方案 §3.5 为准：

| # | 位置 | 方案骨架 | 问题 | 修正 |
|---|---|---|---|---|
| 1 | `start_background_init` | `self._eng.start(ctypes.addressof(...), len(v))` | 第二个参数在引擎接口中是行数 `rows`，这里传的是字节数 | 传 `len(v) // self.block_size_bytes` |
| 2 | `start_background_init` | 直接读 `self._primary_kv_view` | 该属性只在 v0.35.0 的基类中存在，main 的构造参数是 `parent_ctx` | 通过 `compat.primary_view(self)` 取视图（§5.3.1） |
| 3 | `WritePolicy.plan`（L0） | 方案 §6.2 的 L0 需要知道熔断、栅栏、开关、预算余额 | 骨架的引擎接口只有 `read_ready()` | 增加引擎方法 `write_ready()`（§5.2.2） |
| 4 | 读准入 | 需要 Q 与 `B_share` | 骨架的引擎接口未暴露 | 增加 `inflight_read_bytes()`、`b_share_bytes_per_s()` |
| 5 | 前沿二次命中（L2） | 需要"上报前沿 MISS"和"读取回执计数" | 骨架只有注释"异步上报前沿 MISS" | 增加 `note_frontier()`、`frontier_count()` |
| 6 | 指标 | §11 要求 `vllm:kv_offload_rustfs_*` 指标 | 骨架未实现 `build_metric_definitions`/`get_stats` | 按 §5.3.10 实现，增加 `stats()` |

### 5.8 mock 存储后端（`kvs3-mocks3`）

**职责**：在没有 RustFS 的环境（档位 1）中提供本系统依赖的 S3 子集，并复现与正确性有关的 RustFS 行为。只在测试与开发环境使用，不进入生产。

**形态**

- 独立进程 `mocks3`，默认监听 `127.0.0.1:9100`。引擎与 kvcat 通过真实的 HTTP 与 SigV4 路径访问它，因此档位 1 覆盖的是引擎真实的客户端代码。
- 对象存储的内存实现 `kvs3-common::s3::memory` 以库的形式提供给 Rust 单元测试，进程内调用，无网络。
- 可选的磁盘持久化（`--data-dir`）：对象写入本地目录，进程重启后保留，用于模拟"存储进程被杀后重启"。

**实现的 S3 子集**〔计划定义〕（path-style 请求，`http://host:port/{bucket}/{key}`）

| 操作 | 请求 | 行为 |
|---|---|---|
| GetObject | `GET /{bucket}/{key}` | 200，带 `Content-Length`、`ETag` 与全部 `x-amz-meta-*`；对象不存在时返回 404 `NoSuchKey` |
| PutObject | `PUT /{bucket}/{key}` | 读取定长请求体与 `x-amz-meta-*`，原子写入；返回 200 与 `ETag` |
| HeadObject | `HEAD /{bucket}/{key}` | 与 GetObject 相同的响应头，无响应体 |
| DeleteObjects | `POST /{bucket}?delete` | 逐键删除并返回 `DeleteResult`；请求未携带 `x-amz-checksum-*` 或 `Content-MD5` 时返回 400 |
| ListObjectsV2 | `GET /{bucket}?list-type=2` | 支持 `prefix`、`max-keys`、`continuation-token`，按键的字典序返回 |
| 健康检查 | `GET /_mock/healthz` | 200 |

**复现的 RustFS 行为**

| 行为 | 复现方式 |
|---|---|
| 键名校验 | 对象名含 `//` 或以 `/` 开头时返回 400；错误响应以 T0.5 从真实 RustFS 采集的样本为准 |
| 元数据回显 | PutObject 收到的 `x-amz-meta-*` 原样返回 |
| 定长响应体 | GetObject 总是带 `Content-Length`；故障规则可以切换为 chunked 编码，用于负向测试 |
| SigV4 校验 | 默认校验 `Authorization` 的签名与 `x-amz-date`（允许 15 分钟时钟偏移），不匹配返回 403；可用 `--no-sigv4` 关闭 |
| 写入可见性 | PutObject 完成后对象才可见，不存在半截对象 |
| lockless 桶的竞写 | 故障规则 `unreadable_after_put_ms`：同一键被再次 PUT 后的一段时间内，GET 返回 503 |
| 掉电后的可见性 | `POST /_mock/crash` 丢弃最近 N 次写入，模拟 file-sync 下最近写入的名字消失；其余对象在重启后保留（需启用磁盘持久化） |
| 用量与写入量读数 | `GET /_mock/usage` 与 `GET /_mock/write_bytes` 返回测试设置的数值，供 kvcat 在档位 1 读取 |

**不复现的内容**：以下各项无法由 mock 代表真实存储，相关结论只在档位 2 出具。

| 不复现 | 原因 |
|---|---|
| 纠删码、写放大、磁盘故障与 heal | mock 没有纠删码与真实磁盘 |
| 真实的锁竞争与 quorum 读 | mock 是单进程内存表 |
| LIST 与 HEAD 在百万级对象下的性能 | 与 RustFS 的元数据引擎有关 |
| 真实带宽、时延与 TCP 行为（重传、慢启动） | 回环网络不经过网卡与交换机 |
| admin API、ILM 生命周期规则、桶引擎 | 不在本系统依赖的 S3 子集内 |

**管理接口**〔计划定义〕（前缀 `/_mock/`，无鉴权，只监听本机地址）

| 路由 | 用途 |
|---|---|
| `POST /_mock/reset` | 清空对象、故障规则与统计 |
| `POST /_mock/faults` | 设置故障规则 |
| `DELETE /_mock/faults` | 清除全部故障规则 |
| `POST /_mock/crash` `{"lose_last": N}` | 丢弃最近 N 次写入 |
| `PUT /_mock/usage` `{"ratio": 0.93}` | 设置用量读数 |
| `PUT /_mock/write_bytes` `{"data_units_written": [20 个数值]}` | 设置 20 块盘的写入量读数 |
| `GET /_mock/objects?prefix=` | 列出对象及其元数据 |
| `GET /_mock/objects/{key}` | 返回对象体与元数据，供测试断言 PUT 的内容 |
| `GET /_mock/stats` | 各操作的次数、字节数、在途数与时延分位数 |
| `GET /_mock/snapshot`、`PUT /_mock/snapshot` | 导出、导入全部对象，用于构造测试夹具 |

**故障规则**（`POST /_mock/faults`）

```json
{
  "rules": [
    {"id": "d1", "op": "GET", "key_prefix": "kv/", "delay_ms": 50, "jitter_ms": 10},
    {"id": "e1", "op": "GET", "key": "<对象键>", "status": 404},
    {"id": "e2", "op": "PUT", "key": "<对象键>", "status": 503, "code": "SlowDown", "times": 1},
    {"id": "t1", "op": "GET", "key": "<对象键>", "truncate_bytes": 1024},
    {"id": "z1", "op": "PUT", "key": "<对象键>", "zero_body": true},
    {"id": "m1", "op": "GET", "key": "<对象键>", "meta_override": {"kv-xxh3": "0000000000000000"}},
    {"id": "b1", "op": "GET", "key": "<对象键>", "corrupt_at": 1048576},
    {"id": "c1", "op": "GET", "key": "<对象键>", "chunked": true},
    {"id": "h1", "op": "GET", "key": "<对象键>", "hang_ms": 30000},
    {"id": "x1", "op": "GET", "key": "<对象键>", "drop_after_bytes": 1048576},
    {"id": "r1", "op": "PUT", "key_prefix": "kv/", "unreadable_after_put_ms": 200},
    {"id": "g1", "op": "*", "status": 500, "probability": 0.1, "window_ms": 10000}
  ]
}
```

| 字段 | 含义 |
|---|---|
| `op` | `GET`、`PUT`、`HEAD`、`DELETE`、`LIST` 或 `*` |
| `key`、`key_prefix` | 匹配条件，至少给一个；都省略时匹配全部请求 |
| `probability` | 命中概率，默认 1 |
| `times` | 最多生效次数，省略表示不限 |
| `window_ms` | 规则的有效时长，省略表示直到被清除 |
| `delay_ms`、`jitter_ms` | 延迟 |
| `status`、`code` | 返回指定的状态码与 S3 错误码 |
| `truncate_bytes` | 只返回对象体的前若干字节 |
| `zero_body` | 把对象体替换为 0 字节 |
| `meta_override` | 覆盖或增加响应中的元数据 |
| `corrupt_at` | 把返回的对象体在指定偏移处的 1 个字节取反 |
| `chunked` | 以 chunked 编码返回 |
| `hang_ms` | 收到请求后挂起的时长 |
| `drop_after_bytes` | 传输若干字节后断开连接 |
| `unreadable_after_put_ms` | PUT 之后该键在给定时长内不可读 |

**保真校准**〔计划定义〕：mock 的默认响应（状态码、响应头集合、错误响应体）以真实 RustFS 1.1.0 的响应为样本。样本在 T0.4、T0.5 于档位 2 采集，存入 `tests/mocks3/fixtures/`；用例 MS-06 在 CI 中比对两者。RustFS 的行为若有变化，先更新样本，再修改 mock。

**档位 1 环境脚本** `tests/env/tier1.sh`〔计划定义〕

| 子命令 | 动作 |
|---|---|
| `up` | 启动 `mocks3`（带 `--data-dir`）与 `kvcat`（`usage_source` 与 `write_meter_source` 均为 `mock`）；生成 `creds.json`（0600）和 §4.1 中四个差异键的配置片段；可重复执行 |
| `status` | 显示两个进程的存活状态、监听地址与当前故障规则 |
| `fault <规则文件>` | 设置故障规则 |
| `reset-faults` | 清除全部故障规则 |
| `down` | 停止两个进程并清理数据目录 |

测试脚本通过环境变量 `KVS3_TIER=1` 或 `KVS3_TIER=2` 选择档位，读取对应的配置片段，其余步骤在两档上完全相同。


---

## 6. 协议与数据格式

### 6.1 键

| 名称 | 格式 | 说明 |
|---|---|---|
| `OffloadKey`（vLLM） | `block_hash ‖ group_idx: u32 大端` | vLLM 的块键，由 `make_offload_key` 生成 |
| 键 id `k` | `<block_hash 十六进制>-g<group_idx>` | kvcat 协议与对象元数据中使用，ns 内唯一 |
| 对象键 | `kv/<ns_id>/<hex[0:2]>/<hex[2:4]>/<k>.kv` | S3 对象名；`hex` 为 `block_hash` 的十六进制 |

规则：对象键不含 `//`，不以 `/` 开头；同一块哈希在不同 KV 组上得到不同的对象。

### 6.2 命名空间描述符

对象 `_ns/<ns_id>.json`，同时保存在 kvcat 内存中：

```json
{
  "ns_id": "3f9a…（16 位十六进制）",
  "fmt": 1,
  "created_by": "<instance_id>",
  "created_at": "2026-12-20T12:00:00Z",
  "fields": {
    "model_name": "…", "tokens_per_hash": 64, "blocks_per_file": 1,
    "kv_cache_groups": [], "inference_engine": "vllm",
    "model_fp": "…（16 位十六进制）",
    "hash_algo": "sha256_cbor",
    "kv_cache_layout": "…",
    "worker_kv_bytes_per_block": 327680,
    "vllm_minor": "0.35",
    "tier_fmt": 1,
    "weights_epoch": "static",
    "tenant_partition": null,
    "none_hash_fp": "…（NONE_HASH 的 sha256，64 位十六进制；可后补）"
  }
}
```

`fields` 的键集合来自 §5.3.2。比对规则：逐键比较，缺键视为不一致。

### 6.3 对象体、元数据与读成功条件

**对象体**：恰好等于主层一行（`row_bytes` 字节），不加头部。

**元数据**（`x-amz-meta-` 前缀）：

| 头 | 值 |
|---|---|
| `kv-fmt` | `1` |
| `kv-ns` | ns_id |
| `kv-key` | `k` |
| `kv-len` | `row_bytes` |
| `kv-xxh3` | 对象体 xxh3-64 的 16 位十六进制 |
| `kv-pos` | 该块的结束 token 位置 |
| `kv-parent` | 请求顺序中前一个键的 `k`；首块为 `-` |
| `kv-writer` | instance_id |
| `kv-class` | `auto` \| `session` \| `shared` |
| `kv-mac` | 可选，keyed-BLAKE3(密钥, ns_id ‖ k ‖ xxh3) |

**写**：单次 PUT，`UNSIGNED-PAYLOAD`，不带 `Content-MD5`（带了会使 ETag 退回 MD5）。

**读成功条件**（全部满足才算成功）：

1. 状态码 200，`Content-Length == row_bytes`，非 chunked 编码。
2. `kv-ns` 等于本实例的 ns_id，`kv-key` 等于请求的键。
3. `kv-parent` 等于本请求的前一个键（首块为 `-`）。
4. 对象体的 xxh3 等于 `kv-xxh3`；启用 MAC 时 MAC 也一致。

任一不符，该键失败并上报 corrupt，kvcat 隔离删除。

### 6.4 kvcat HTTP API

通用约定〔计划定义〕：HTTP/1.1 + JSON；可选 `Authorization: Bearer <token>`（kvcat 启动时配置）；实例侧超时 200 ms；全部路由幂等或天然幂等（claim 以 owner 区分）；错误响应形如 `{"error": "<code>", "message": "…"}`。

**快照**

```
GET /v1/ns/{ns}/snapshot
200 {
  "ns": "<ns_id>", "seq": 123456, "keys": 5987654,
  "filter": { "kind": "fuse16", "seed": 88172645463325252,
              "segment_length": 524288,
              "fingerprints": "<base64，u16 小端数组>" },
  "built_at_ms": 1766236800123
}
```

**增量**

```
GET /v1/ns/{ns}/delta?since=123000
200 { "seq": 123456,
      "adds":    [ { "key": "<k>", "len": 20971520, "pos": 2048, "parent": "<k|->",
                     "class": "auto", "xxh3": "<16 hex>" } ],
      "removes": [ "<k>" ] }
410 { "error": "too_far_behind", "oldest_seq": 123100 }        # 客户端重拉快照
```

**claim**

```
POST /v1/ns/{ns}/claim
     { "owner": "<instance_id>", "ttl_s": 60, "keys": ["<k>", …] }
200  { "results": ["granted" | "exists" | "busy" | "tombstoned", …] }   # 与 keys 等长、同序
```

**publish**

```
POST /v1/ns/{ns}/publish
     { "owner": "<instance_id>",
       "objs": [ { "key": "<k>", "len": 20971520, "pos": 2048, "parent": "<k|->",
                   "class": "auto", "xxh3": "<16 hex>" } ] }
200  { "published": 12, "skipped": 1 }
```

**report**

```
POST /v1/ns/{ns}/report
     { "instance": "<instance_id>", "applied_seq": 123456,
       "access":  [ "<k>", … ],
       "absent":  [ { "key": "<k>", "reason": "404" } ],
       "corrupt": [ { "key": "<k>", "reason": "xxh3|parent|ns|key|len|status" } ],
       "frontier": [ { "key": "<k>", "req": "<req_tag>" } ] }
200  { "frontier_counts": [ { "key": "<k>", "count": 2 }, … ] }
```

**register**

```
POST /v1/ns/{ns}/register
     { "instance": "<instance_id>", "descriptor": { …§6.2… } }
200  { "status": "ok" }
409  { "status": "mismatch", "fields": ["model_fp", "dtype"] }
```

**heartbeat**

```
POST /v1/instances/{id}/heartbeat
     { "ns": "<ns_id>", "epoch": null,
       "read_demand_bytes_per_s": 0, "write_demand_bytes_per_s": 0,
       "read_weight": 1.0, "write_weight": 1.0, "applied_seq": 123456 }
200  { "read_grant_bytes_per_s": 1437500000, "write_grant_bytes_per_s": 125000000,
       "read_enabled": true, "write_enabled": true,
       "epoch": 3, "epoch_ok": true, "share_ttl_s": 5 }
```

**运维**

| 路由 | 用途 |
|---|---|
| `GET /v1/healthz` | 存活探针 |
| `GET /metrics` | Prometheus 指标（§11.1 的 kvcat 部分） |
| `POST /v1/admin/instances/{id}/flags` `{"read_enabled":bool,"write_enabled":bool}` | 实例级开关 |
| `POST /v1/admin/epoch/bump` | 递增全局 epoch |
| `POST /v1/admin/ns/{ns}/retire` | 整个 ns 打墓碑并删除 |

### 6.5 过滤器快照编码

〔计划定义〕binary fuse 过滤器，16 位指纹，哈希为带种子的 xxh3-64：

| 字段 | 类型 | 说明 |
|---|---|---|
| `seed` | u64 | 哈希种子，构建时随机生成并随快照下发 |
| `segment_length` | u32 | 段长，由键数决定 |
| `fingerprints` | `Vec<u16>` | 长度为 `3 × segment_length + 8`，小端序，base64 编码传输 |

查询：键哈希折叠为 16 位后，与三个槽位指纹的异或值比较。编码格式以 `kvs3-common/src/fuse16.rs` 的测试向量为准，测试向量随代码入库。

### 6.6 kvcat-meta 对象布局与写预算

```
kvcat-meta/<ns_id>/snap-latest          # 过滤器快照（§6.4 snapshot 的内容），每 5 min 更新
kvcat-meta/<ns_id>/state-latest.zst     # kvcat 完整状态，zstd 压缩，每 5 min 更新
```

写预算（方案 §6.3）：

```
W_avg ≤ N_d × Cap × DWPD × η / (k_EC × 86400)
      = 20 × 7.68 TB × 1 × 0.7 / (1.25 × 86400) ≈ 1.0 GB/s
```

实例账号对 `kvcat-meta/*` 只有 Get 权限，写入由 kvcat 完成。

---

## 7. 工作分解结构

负责人栏中多人时按所列顺序分配人日。验收标准中引用的用例编号见 §8。

### 7.1 P0 基线（W1–W2，13 人日）

| ID | 任务 | 产出 | 负责 | 人日 | 周 | 依赖 | 验收标准 |
|---|---|---|---|---|---|---|---|
| T0.1 | 存储服务器硬件与 OS 基线 | 每盘独立 XFS（`noatime,inode64,logbsize=256k`）、I/O 调度器 `none`；PCIe/NUMA 拓扑记录；chronyd、`ulimit -n 1048576`、调频 performance | SRE | 2 | W1 | — | `lsblk`、`lspci`、`numactl -H` 输出归档；每块盘 `fio` 顺序读预检 ≥ 标称值的 90% |
| T0.2 | RustFS 1.1.0 部署与桶初始化 | `deploy/rustfs/*`；`/etc/default/rustfs`；桶 `kv-<model>`；IAM 用户与策略；cosign 验签记录 | SRE | 2 | W1 | T0.1 | admin API 的配置快照与方案 §8.2 逐项一致；20 MiB 对象 PUT/GET 成功；键名无 `//`；版本、对象锁、配额、复制均未开启 |
| T0.3 | 网络调优（两端） | `sysctl.conf`、`irq.sh`、MTU 与网卡队列设置记录 | SRE | 1 | W1 | T0.1 | MTU 9000；`ethtool -G`/`-L` 生效；IRQ 绑定到 NIC 所在 NUMA；sysctl 与方案 §8.3 一致；ECN/DCTCP 仅在交换机已配置标记时启用并记录 |
| T0.4 | G0 基准（档位 2） | `benches/` 脚本；G0-1…G0-7、G0-9、G0-10 原始数据与报告；RustFS 真实响应样本（GET、PUT、HEAD 的响应头，以及 404、503 的错误响应体） | QA 1 / SRE 1 | 2 | W2 | T0.2、T0.3 | §8.2 门槛表逐项给出通过/不通过；不通过项附排查记录；响应样本存入 `tests/mocks3/fixtures/` |
| T0.5 | Day-1 键名冒烟（G0-8） | `kvs3-smoke-keyname` 工具；结论记录；键名被拒时的错误响应样本 | QA | 0.5 | W1 | T0.2 | 经内置 obj 层写入后 `aws s3 ls --recursive` 的键中无 `//`、无前导 `/`；否则登记"启用 NormalizedObjTier"的决策 |
| T0.6 | 内置 obj 基线与 NormalizedObjTier | `python/kvs3/baseline.py`；`deploy/vllm/obj-baseline.json`（按 §4.1 的官方配置键）；基线 TTFT 与步时；启动耗时记录 | ENG-P 1 / QA 0.5 | 1.5 | W1–W2 | T0.5 | 8B（TP1）单实例以内置 obj 层跑通 store→load；基线配置的键名与 v0.35.0 的文档一致；记录有/无冷层的 TTFT 与调度步 p50/p99；`NormalizedObjTier` 的单元测试通过 |
| T0.7 | 标定 a、b、S_i、DMA 带宽与 CPU 层容量 | 8B、70B、DSV3 的 `prefill_cost` 与背压水位；各节点型号的 GPU↔CPU DMA 带宽；两档 `cpu_bytes_to_use` 下的 CPU 层命中率与冷层加载率 | QA 1.5 / ENG-P 0.5 | 2 | W2 | T0.2 | L ∈ {2K, 8K, 32K, 64K, 128K} 的纯预填充 TTFT（关闭冷层，`max_tokens=1`，每组 ≥20 次）最小二乘拟合 R² ≥0.95；S_i 由单实例只写压测得出；DMA 带宽用 vLLM 博客提到的 `gpu_cpu_benchmark` 或等价的 cudaMemcpyAsync 压测测得，并回填 `h2d_bytes_per_s_per_gpu`；CPU 层容量扫描给出 `cpu_bytes_to_use` 的取值建议 |
| T0.8 | kv-cache 引擎 spike（并行，不计入合计） | SRE：自建 RustFS（`--features bucket-engines,nixl`）及其部署与基准脚本；ENG-R：批量读客户端；评估报告 | SRE 3 / ENG-R 2 | 5 | W1–W2 | T0.2 | 给出"单客户端批量读 ≥10 GB/s、故障注入下零错误 KV、淘汰期间读不报错"三项的达标情况；达标则提交 P2 变更提案，不达标则关闭 |
| T0.9 | 仓库脚手架与 CI | Cargo workspace、Python 包、`maturin` 构建、lint、CI 骨架 | ENG-R | 1 | W1 | — | 空实现的 `cargo test`、`pytest`、`maturin build` 在 CI 上通过；依赖版本锁定 |
| T0.10 | 待验证项实测 | 〔待验证〕1–5、9 的结论表（§13.2） | SRE 0.5 / ENG-R 0.5 | 1 | W2 | T0.2 | 每项有"成立/不成立/部分成立"结论与证据；不成立项在 §13.2 登记处置；确认 v0.35.0 的抢占模式与 `--swap-space` 的实际作用（〔待验证〕12） |

### 7.2 P1 MVP（W3–W6，48 人日）

| ID | 任务 | 产出 | 负责 | 人日 | 周 | 依赖 | 验收标准 |
|---|---|---|---|---|---|---|---|
| T1.1 | kvs3-common | `crates/kvs3-common` | ENG-R | 4 | W2 | T0.9 | 键编解码、ns 哈希、fuse16 的单元测试通过；`ObjectStore` 的内存实现与最小 HTTP 客户端的往返测试通过；SigV4 签名与 `aws` CLI 对同一请求的签名一致 |
| T1.2 | 引擎 GET 路径 | `slots.rs`、`get.rs`、`verify.rs` | ENG-R | 5 | W3–W4 | T1.1、T1.14 | 对 mocks3 回放 20 MiB 对象时，引擎客户端路径的回环聚合 ≥10 GB/s（10 线程、48 连接；该数值只说明客户端路径不是瓶颈，PER-01 另在档位 2 判定）；`slots.rs` 的边界测试与 fuzz 通过；EN-01…EN-11、EN-19 通过 |
| T1.3 | 引擎 PUT 路径 | `put.rs` | ENG-R | 1.5 | W4 | T1.1 | PUT 的对象与槽位内容逐字节一致；并发受 `max_inflight_puts` 约束；503 SlowDown 的单次重排有测试；EN-12 通过 |
| T1.4 | 存在性过滤器 | `presence.rs` | ENG-R | 3 | W4–W5 | T1.1 | 快照替换、adds/removes 清理、absent 过期与重写解除、410 重拉各有测试；600 万键快照加载 ≤2 s、单键查询 ≤200 ns；假阳性率实测 ≤0.002%；EN-10、EN-11、EN-23 通过 |
| T1.5 | SRPT、截止期与部分成功 | `sched.rs` | ENG-R | 3 | W5 | T1.2 | EN-13…EN-17 通过：出队顺序符合 SRPT + 老化；`Q_max` 生效；截止期到达后的四步动作顺序正确；上报的 ok 位图只含已校验键；截止期后无槽位写入 |
| T1.6 | 熔断、后台初始化、开关、绑核 | `breaker.rs`、`flags.rs`、`numa.rs` | ENG-R | 2 | W5 | T1.2 | EN-18 通过（熔断三次状态转换）；RustFS 与 kvcat 都不可达时 `start()` 不抛异常；创建 `/run/kvs3/disable` 后 1 s 内 `read_ready`/`write_ready` 为假；线程绑定在 `cpu_list` 指定的核上 |
| T1.7 | kvcat-lite | `crates/kvs3-kvcat`：publish、delta、snapshot、register | ENG-R | 4 | W5–W6 | T1.1 | 四个路由的集成测试通过；快照持久化到 `kvcat-meta`，kvcat 停机时引擎可读取；kvcat 重启后从 `state-latest.zst` 恢复 |
| T1.8 | compat.py 与双形态契约测试 | `python/kvs3/compat.py`；替身对象测试 | ENG-P | 2 | W1–W2 | T0.9 | 7 个函数对"v0.35.0 形态"与"main 形态"的替身全部通过；对真实 v0.35.0 的契约测试通过；UT-09、UT-14、CT-11 通过 |
| T1.9 | TierConfig、Namespace、描述符 | `config.py`、`namespace.py` | ENG-P | 2 | W2–W3 | T0.9 | §4.3 的 8 条校验各有正反用例；同一组字段两次计算的 ns_id 相同，任一字段变化则不同；UT-11、UT-17 通过 |
| T1.10 | RustFSKVTier 主体 | `vllm_tier.py`、`request_state.py` | ENG-P | 3 | W3–W4 | T1.8、T1.9 | 用假引擎驱动的 UT-01…UT-10、UT-13、UT-15 通过；§3.2 契约映射表的每一行都有对应测试 |
| T1.11 | 写准入 L0–L3 与 L5 静态值 | `policies.py::WritePolicy` | ENG-P | 2 | W4–W5 | T1.10 | L0–L3、L5 各有通过的单元测试（UT-12）；全部键被过滤时返回 `success=True, transfer_bytes=0`；令牌不足时不排队 |
| T1.12 | 读准入与截止期 | `policies.py::ReadPolicy` | ENG-P | 2 | W5 | T1.10 | 准入公式与截止期公式有手工算例；`min_load_tokens`、两种模式、γ 自动调节各有用例（UT-16） |
| T1.13 | 指标、事件与配置信息 | `metrics.py` | ENG-P | 1.5 | W6 | T1.10 | §11.1 的全部指标出现在 `/metrics`；未声明 `tier` 标签（CT-12）；`enable_kv_events` 为真时产生 STORAGE/REMOTE 事件 |
| T1.14 | mock 存储后端与假 kvcat | `crates/kvs3-mocks3`；`tests/env/tier1.sh`；`tests/engine/fake_kvcat` | ENG-R 3 / QA 2 | 5 | W2–W3 | T0.5、T1.1 | MS-01…MS-06 通过（MS-06 使用的样本由 T0.4、T0.5 提供）；故障规则覆盖 §5.8 的全部字段；`tier1.sh up` 一条命令拉起 mocks3 与 kvcat 并生成配置；假 kvcat 实现 §6.4 的全部路由，可注入 410 与超时 |
| T1.15 | 单元与契约测试（真实 manager） | `tests/unit`、`tests/contract` | QA | 3 | W4–W5 | T1.10、T1.14 | UT-01…UT-12、CT-01…CT-10、CT-13 在 v0.35.0 上通过（档位 1）；活锁回归测试通过 |
| T1.16 | 灰度阶梯与 P1 验收 | 阶梯执行记录；G1 验收报告 | QA 2 / SRE 1 | 3 | W5–W6 | T1.15 | 按 §10.3 的阶梯在档位 2 执行，进入前档位 1 的 G1 用例全部通过；G1 的全部条件按 §8.1.4 的档位划分逐项给出数据 |
| T1.17 | RustFS 调优落地、IAM、部署清单 | 更新后的 `deploy/rustfs/*`、`deploy/iam/*`；`tests/env/tier2.sh`；`benches/g0_quick.sh` | SRE | 2 | W3–W4 | T0.4 | G0-9 的 A/B 结论落到 `/etc/default/rustfs`；实例账号只有 `kv/*` 的 Get/Put 与 `_ns/*`、`kvcat-meta/*` 的 Get；kvcat 账号有 List/Delete；部署清单可重复执行；`tier2.sh check` 在 5 min 内完成连通性、键名、20 MiB GET/PUT 与 lockless 配置检查 |

### 7.3 P2 共享治理（W7–W10，35 人日）

| ID | 任务 | 产出 | 负责 | 人日 | 周 | 依赖 | 验收标准 |
|---|---|---|---|---|---|---|---|
| T2.1 | claim、墓碑 GC、叶优先 LRU | `gc.rs`、claim 路由 | ENG-R | 4 | W7–W8 | T1.7 | claim 的四种返回值各有用例；GC 只淘汰叶子且类别顺序正确；宽限期内有访问上报的墓碑不被删除；`DeleteObjects` 每批 ≤1000 且带校验和；`grace_violation_total` 的计算有用例 |
| T2.2 | 前沿计数 | 前沿计数与 `report.frontier` | ENG-R | 1 | W8 | T1.7 | 同一 `(key, req)` 重复上报只计一次；6 h 过期；回执返回当前计数 |
| T2.3 | 心跳与加权 max-min 份额 | `shares.rs` | ENG-R | 3 | W8 | T1.7 | 注水结果有数值用例（需求小于份额、权重为 0、实例过期）；份额 5 s 过期后回退 C/N_active |
| T2.4 | DWPD 令牌桶与 smart-log 校准 | `dwpd.rs` | ENG-R | 1.5 | W9 | T2.3 | 长期速率、突发额度、超限下调的用例通过；`nvme smart-log` 解析有测试向量 |
| T2.5 | 注册、epoch 栅栏、admin API、实例开关 | `admin.rs` | ENG-R | 1.5 | W9 | T1.7 | 首个注册者写入、后来者比对、`none_hash_fp` 补填与不符三类用例通过；epoch 递增后栅栏实例在 2 个心跳周期内恢复；实例开关 ≤5 s 生效 |
| T2.6 | 快照持久化、重启对账、孤儿清扫 | `snapshot.rs`、`reconcile.rs` | ENG-R | 2.5 | W9 | T2.1 | kvcat 重启后收编未 publish 的对象；元数据缺失或 ns 不符的对象被隔离删除；600 万键规模的对账耗时记录在案 |
| T2.7 | 引擎侧 claim、动态预算、fence、括号探测降级 | `kvcat_client.rs`、`budget.rs` | ENG-R | 3 | W9–W10 | T2.1、T2.3、T2.5 | claim 为 exists/busy/tombstoned 时跳过 PUT；kvcat 不可达时降级为本地去重；份额变化在 2 s 内反映到令牌桶；目录与快照都不可用时括号探测可用（≤3 轮 × 16 HEAD，结果只按 key 缓存）；EN-20…EN-22 通过 |
| T2.8 | 网关插件与 warm-up 工具 | `kvs3/gateway/*`、`kvs3-warmup` | ENG-P | 3 | W7–W8 | T1.9 | 剥离客户端自带的 `cache_salt` 与 `kv_transfer_params`；注入的 salt 等于 `HMAC(tenant_key, "kvs3/v1")`；三类请求的 class 判定有用例；warm-up 请求字段正确 |
| T2.9 | kvs3-fingerprint 与 kvs3-lint | `kvs3/tools/*` | ENG-P | 1.5 | W8 | T1.9 | 同一模型目录两次指纹相同；revision、量化、overrides 任一变化则指纹不同；lint 的每条规则与舰队一致性检查各有正反用例 |
| T2.10 | main 兼容与双版本 CI | `compat.primary_view`；nightly 流水线 | ENG-P | 2 | W9 | T1.8、T1.15 | `primary_view` 对 main 的取法对照源码确定；CT 用例在 v0.35.0 与 main nightly 上都通过；main 上 `commit_hits` 复查时已命中的前缀不被判为 MISS |
| T2.11 | Python 侧前沿二次命中接线 | `WritePolicy` 的 L2 | ENG-P | 1 | W9 | T1.11、T2.2 | `auto` 类请求在回执计数 <2 时不写；≥2 时只写 `[p_f, p_f + W)`；`shared`/`session` 不受影响 |
| T2.12 | 8 实例争用测试（档位 2） | 争用测试报告 | QA | 3 | W10 | T2.7 | 8 实例同时加载时 S2 成立；Jain ≥0.9；无请求失败；数据写入 §8.6 的报告 |
| T2.13 | 72 h soak（档位 2） | soak 报告 | QA | 2 | W10 | 代码冻结 | 70% 负载、每小时一次故障注入，72 h 内容量始终在水位内；写入量 ≤ DWPD 预算且比全写降低 ≥50%；宽限违例为 0；请求失败数为 0 |
| T2.14 | soak 环境与故障注入 | 注入脚本与时间线 | SRE | 1 | W10 | T2.13 | 注入脚本按时自动执行并记录时间线 |
| T2.15 | tc HTB、看板、手册初稿、IAM 分离 | 存储端 tc 配置；Grafana 看板；手册初稿；分离后的 IAM | SRE | 5 | W7–W10 | T1.17 | tc HTB 按客户端 IP 生效并有 A/B 数据；看板覆盖 §11.1 的全部分组；运维手册 RB-1…RB-6 有初稿；kvcat 与实例的账号权限分离并验证 |

### 7.4 P4 加固（W11–W12，15 人日）

| ID | 任务 | 产出 | 负责 | 人日 | 周 | 依赖 | 验收标准 |
|---|---|---|---|---|---|---|---|
| T4.1 | 混沌测试套件 | `tests/chaos` | QA 3 / ENG-R 1 | 4 | W11 | T2.13 | §8.7 的全部场景在两档上执行通过（CH-02 只在档位 2 执行）：请求失败数为 0；TTFT ≤ (1+β)·T_rec；调度步 p99 升幅 ≤5% |
| T4.2 | 升级金丝雀 | 金丝雀流程与记录 | QA 1 / ENG-P 0.5 | 1.5 | W12 | T2.10 | 固定探针 prompt 的贪心输出在"复用旧 ns"与"重算"两种方式下逐 token 一致才判定可复用；流程写入 RB-5 |
| T4.3 | 告警、看板、手册定稿 | 告警规则；看板；运维手册 | SRE | 2.5 | W11–W12 | T2.15 | §11.3 的 P1/P2 级告警全部上线并有触发演练记录；看板与手册评审通过 |
| T4.4 | 四级开关演练与回滚计时 | 演练记录 | SRE 1 / QA 0.5 | 1.5 | W12 | T4.3 | 四级开关逐级触发并记录生效时间（请求级秒级、实例级 ≤5 s、配置级 ≤15 min）；写入 RB-6 |
| T4.5 | 安全加固 | IAM 复核记录；cosign 验签脚本；kTLS 开销测量；`kv-mac` 启用文档 | SRE | 2 | W11 | T1.17 | IAM 最小权限复核通过；cosign 验签纳入部署脚本；kTLS 的 CPU 开销有测量记录并写入预算；`kv-mac` 的启用流程有文档 |
| T4.6 | 文档与培训 | 架构、配置参考、协议规范、升级与回滚手册；培训记录 | ENG-P 1 / ENG-R 0.5 | 1.5 | W12 | 全部 | 文档齐全；运维与值班培训完成 |
| T4.7 | 缺陷修复缓冲 | 缺陷关闭记录 | ENG-R | 2 | W11–W12 | T2.13 | soak 与混沌发现的缺陷全部关闭或登记为已知限制 |

### 7.5 P3 门控（W13–W16，25 人日，可选）

| ID | 任务 | 产出 | 负责 | 人日 | 周 | 依赖 | 验收标准 |
|---|---|---|---|---|---|---|---|
| T3.1 | RDMA GET | `rdma.rs`（feature `rdma`） | ENG-R 8 / SRE 2 | 10 | W13–W15 | T4.1 | 〔待验证 #6〕先成立；吞吐不低于 HTTP；客户端与 RustFS CPU 降低 ≥30%；RDMA 被拒时回退为读 HTTP 体；不确定态使用 `deferred_release` 且 drain 有界；混沌测试通过 |
| T3.2 | kv-cache 桶引擎评估 | 决策文档 | ENG-R 3 / QA 2 | 5 | W13–W14 | T0.8 | 在真实负载画像下复核 T0.8 的三项标准；输出"替换 / 不替换"的结论 |
| T3.3 | 排队期预取连接器 | `python/kvs3/connector.py`、`registry.py` | ENG-P 4 / QA 2 | 6 | W14–W15 | T2.10 | 〔待验证 #7〕成立；批满场景 TTFT p50 改善 ≥15%；无队头阻塞告警；ITL p99 退化 ≤5% |
| T3.4 | 门控验收与决策 | G4 验收报告 | QA 2 / SRE 1 / ENG-R 1 | 4 | W16 | T3.1–T3.3 | G4 的各项给出数据与"上线 / 不上线"结论 |


---

## 8. 测试计划

### 8.1 两档验证环境

#### 8.1.1 定义

| 档位 | 存储后端 | 目的 | 运行位置 |
|---|---|---|---|
| 档位 1 | mock 存储后端（§5.8） | 不依赖存储服务器，完成全部正确性验证 | 开发机、CPU CI runner、单 GPU 节点 |
| 档位 2 | 真实 RustFS 1.1.0 | 验证必须依赖真实存储的行为：吞吐、时延、容量与寿命、锁与持久性语义、大规模元数据性能 | 存储服务器与 GPU 节点 |

档位 1 上，除存储后端之外全部是真实组件：真实的 vLLM、真实的 tier 与引擎（走真实的 HTTP 与 SigV4 路径）、真实的 kvcat。只有两处读数改为取自 mock：kvcat 的用量读数与写入量读数（§5.4.4、§5.4.7）。

#### 8.1.2 测试层级与档位

| 层级 | 被测对象 | 档位 1 | 档位 2 | 运行时机 |
|---|---|---|---|---|
| 单元（UT） | Python tier、配置、命名空间、策略，以假引擎驱动 | 全部 | 不适用 | 每次 PR |
| 引擎（EN） | Rust 引擎，对 mocks3、进程内内存实现与假 kvcat | 全部 | 抽样复核：EN-03、EN-04、EN-06、EN-07 改用真实对象的篡改与删除复现 | 每次 PR；档位 2 在里程碑前 |
| 契约（CT） | 真实 `TieringOffloadingManager` + CPU 主层 + 本 tier | 全部 | 复核 CT-01、CT-04、CT-06 | 每次 PR；档位 2 在里程碑前 |
| mock 自身（MS） | mocks3 | MS-01…MS-05、MS-07 | MS-06 使用的真实响应样本在档位 2 采集 | 每次 PR |
| 端到端（E2E） | 两个 vLLM 实例 + 存储后端 + kvcat | E2E-01…E2E-06、E2E-08、E2E-09 | 复核 E2E-01、E2E-03、E2E-06 | 每晚（档位 1）；发布前（两档） |
| 性能（PER） | 全栈 | 仅 PER-03 | PER-01…PER-05 | 里程碑前 |
| 混沌（CH） | 全栈加故障注入 | CH-01、CH-03…CH-11（机制见 §8.7） | CH-02、CH-04、CH-05、CH-07 必须在档位 2 执行；其余复核 | P4；每次发布前 |
| Soak | 全栈，长时间运行 | 短时 soak（不超过 4 h）：功能回归与内存泄漏 | 72 h soak：容量、DWPD、GC 水位 | P2 末（档位 2）；每次发布前（档位 1） |
| G0 门槛 | 基础设施 | 不适用 | G0-1…G0-10 | P0；RustFS 升级前 |

测试模型：契约与端到端用 Llama-3.1-8B-Instruct（固定 revision）；性能与标定另用 Llama-3.1-70B-Instruct（TP8）与 DeepSeek-V3（TP8）。

#### 8.1.3 两档之间的规则

1. **档位 1 通过是进入档位 2 的前置条件。** 同一套测试脚本通过 `KVS3_TIER=1` 或 `KVS3_TIER=2` 选择档位，除配置片段外没有任何差别。
2. **里程碑验收与发布前做两档重跑。** G1、G2、G3 验收和每次发布前，先把档位 1 的正确性用例在档位 2 上整组重跑，再执行只能在档位 2 判定的用例。
3. **档位 2 发现的缺陷回补档位 1。** 与存储行为相关的每个缺陷，先评估能否在 mock 上复现；能复现的，补齐对应的 mock 能力与档位 1 的回归用例。
4. **mock 不复现的内容不在档位 1 下结论。** §5.8 列出了不复现的内容；凡结论依赖这些内容的，只在档位 2 出具。

#### 8.1.4 验收项与档位

**G1**

| 验收项 | 档位 1 | 档位 2 |
|---|---|---|
| 跨实例命中 | 判定：同一 GPU 节点上的 2 个 8B 实例，共用 mocks3 与 kvcat | 复核 |
| `VLLM_BATCH_INVARIANT=1` 下贪心输出 100% 一致 | 判定 | 复核 |
| 故障注入下请求失败数为 0 | 判定：使用 mock 的故障规则 | 复核：使用 tc、kill、SIGSTOP 与真实对象的篡改 |
| RustFS 停机时 vLLM 能启动 | 判定：停止 mocks3 进程 | 复核：停止 RustFS |
| 调度步 p99 回归 <2% | 初判 | 判定 |
| 单实例 GET ≥10 GB/s | 不适用：回环吞吐不代表 RustFS | 判定 |
| 链路空闲时 70B/32K 冷命中 TTFT ≤0.6× 重算 | 不适用 | 判定 |
| 单轮清零缓冲区测试通过 | 判定 | 不适用 |

**G2**

| 验收项 | 档位 1 | 档位 2 |
|---|---|---|
| 72 h soak 容量始终在水位内 | 不适用 | 判定 |
| 写入量 ≤ DWPD 预算，且比全写降低 ≥50% | 验证准入逻辑：按 mock 统计的写入量比较开启与关闭二次命中的结果 | 判定：按 `nvme smart-log` 统计 |
| 8 实例争用下满足 S2 | 不适用：回环上没有真实的链路争用 | 判定 |
| Jain ≥0.9 | 份额算法的数值用例 | 判定 |
| 宽限违例为 0 | 判定：短时 soak | 判定：72 h soak |
| 杀掉 kvcat 不产生失败请求 | 判定 | 复核 |

### 8.2 P0 基础设施门槛（G0）

G0 全部在档位 2 执行。每次进入档位 2 环境之前，先运行快速门禁 `benches/g0_quick.sh`（连通性、键名、20 MiB 的 GET 与 PUT、lockless 配置，5 min 内完成）。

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
| G0-3 GET（16–32 MiB） | 聚合 ≥10.5 GB/s；p99 ≤3×p50；0 错误 |
| G0-4 PUT | ≥5 GB/s 时 RustFS CPU <70%；并发 24 时无 SlowDown |
| G0-5 混合 70/30 | GET ≥9 GB/s 且 PUT ≥3 GB/s |
| G0-6 单流 GET | ≥1.5 GB/s（证明 2 MiB shard 生效） |
| G0-7 DELETE | 速率 ≥ 预期 PUT 对象速率的 1.5 倍 |
| G0-8 键名 | 经内置 obj 层写入后执行 `aws s3 ls --recursive`，键中无 `//`、无前导 `/` |
| G0-9 A/B | lockless 开与关、file-sync 与 strict，比较 PUT/GET/HEAD 的 p99 |
| G0-10 挂死 | RustFS 被 SIGSTOP 时，受影响请求在 15 s 内完成重算，进程存活（基线 obj 可能做不到，需记录） |

`bench` 桶使用与生产桶相同的配置（lockless、file-sync、XXH3 ETag）。每项基准重复 3 次取中位数，原始输出归档到 `benches/results/<日期>/`。

### 8.3 单元与契约测试（档位 1）

**单元测试（假引擎）**

| 编号 | 用例 | 通过标准 |
|---|---|---|
| UT-01 | 截断单调 | `cut_pos` 设置后只减不增；位置 ≥ `cut_pos` 的键全部 MISS |
| UT-02 | 按位置截断不误伤 | `cut_pos` 之前的已缓存 HIT 不受影响（对应 main 上 `commit_hits` 复查） |
| UT-03 | 活锁回归 | GET 失败后的下一步，同一键返回 MISS，不再提交晋升；absent 集合中的键即使有缓存的 HIT 也返回 MISS |
| UT-04 | 跨请求作废 | 请求 A 发现键 K 失败后，请求 B 对 K 的已缓存 HIT 变为 MISS |
| UT-05 | 子集约束 | `successful_keys` 是原键集合的子集 |
| UT-06 | `deferred_release` 约束 | 非晋升作业从不携带；无失败键的晋升作业也不携带 |
| UT-07 | `drain_jobs` 有界 | 返回前全部 release 事件已置位；之后 `get_finished_jobs` 能取到每个在途作业的结果 |
| UT-08 | `shutdown` 幂等 | 连续调用两次无异常、无重复关闭 |
| UT-09 | compat 两种形态 | 7 个函数对两种形态的替身全部通过 |
| UT-10 | 降级态行为 | 未就绪、熔断、栅栏、开关关闭时 lookup 返回 MISS，`submit_store` 返回成功/0 字节 |
| UT-11 | 配置校验 | §4.3 的 8 条规则各有正反用例 |
| UT-12 | 写准入 | L1 的三类条件设 `receives_stores=False`；L2 的类别表逐行成立；L3 断链后同请求后续键全部丢弃；L5 令牌不足不排队 |
| UT-13 | 请求状态回收 | `on_request_finished` 后请求状态被删除 |
| UT-14 | `materialize` 返回假 | `submit_load` 报成功且不提交传输 |
| UT-15 | 参数容错 | `kv_transfer_params["kvs3"]` 类型错误时不导致请求失败 |
| UT-16 | 读准入 | 准入公式与截止期公式的手工算例；两种模式；`min_load_tokens`；γ 自动调节 |
| UT-17 | 键与命名空间 | 键名格式；ns_id 的确定性与敏感性 |

**契约测试（真实 manager + CPU 主层，v0.35.0 与 main 各跑一遍）**

| 编号 | 用例 | 通过标准 |
|---|---|---|
| CT-01 | 全流程 | store → cascade → lookup → promotion → `reset_cache` 无断言失败 |
| CT-02 | 位置完整性 | 首次调用 tier 的 lookup 时，请求的全部 chunk 位置已记录，`prefix_keys` 返回完整有序的键 |
| CT-03 | 部分失败的处理 | manager 对 `successful_keys` 执行 `complete_write(True)`，对失败键执行 `complete_write(False)` |
| CT-04 | 失败后继续 | GET 全部失败后请求被重新调度并正常完成 |
| CT-05 | 推进 | `has_pending_work` 为真期间引擎持续推进，直到作业完成 |
| CT-06 | 重置一致性 | `reset_cache` 后 manager 的作业表与延迟释放表均为空 |
| CT-07 | 背压配置 | 未配置 `failure_threshold` 时构造失败或告警；配置后连续 3 次写失败进入压力态 |
| CT-08 | 请求级开关 | `kv_load_tiers: []` 时本层不被查询 |
| CT-09 | 访问模式 | `access_mode: read` 时不级联；`write` 时不查询 |
| CT-10 | 构造期零 I/O | 以不可达的 `endpoints` 和 `catalog_url` 构造 tier，不抛异常、不产生网络调用 |
| CT-11 | 升级哨兵 | 断言 `_offload_key_positions`（v0.35.0）与 `_file_mapper`（baseline）存在；失败即提示 compat 需要更新 |
| CT-12 | 指标合并 | `/metrics` 中出现 `vllm:kv_offload_rustfs_*`，且没有由本层声明的 `tier` 标签 |
| CT-13 | 请求级的加载与卸载上限 | `max_load_tokens: 0` 时不从任何卸载层加载；`max_offload_tokens` 之后的块不卸载。二者在官方使用指南中标注为 experimental，本用例兼作升级哨兵 |

契约测试仿照 vLLM `tests/v1/kv_offload/tiering/test_obj_tier.py` 的写法。

### 8.4 引擎测试（档位 1）

被测对象是 Rust 引擎。存储后端用 mocks3（走 HTTP）或进程内的内存实现；kvcat 用假 kvcat，以便注入 410 与超时。

| 编号 | 用例 | 通过标准 |
|---|---|---|
| EN-01 | 槽位越界 | slot <0 或 ≥ rows 时不写入，按失败上报 |
| EN-02 | 单轮清零缓冲区 | 只写目标槽位，相邻槽位保持为零 |
| EN-03 | 404 | ok 为假，键进入 absent |
| EN-04 | 截断体 | 实际字节数与 `Content-Length` 不符时失败 |
| EN-05 | 0 字节对象 | 失败 |
| EN-06 | 元数据不符 | ns、key、parent 各一，失败并上报 corrupt |
| EN-07 | 校验和不符 | xxh3 不符时失败 |
| EN-08 | chunked 编码 | 失败 |
| EN-09 | 传输中断 | 头部通过后连接中断，按失败上报，槽位不留下可读数据 |
| EN-10 | 过滤器假阳性 | 误判为有 → GET 404 → absent |
| EN-11 | 增量落后 | 收到 410 后重拉快照，期间 `read_ready` 保持为真 |
| EN-12 | PUT 一致性 | PUT 的对象体与槽位内容逐字节一致，元数据齐全 |
| EN-13 | 调度顺序 | 出队顺序符合 SRPT + 老化；读优先于写 |
| EN-14 | 在途上限 | `max_inflight_reads`、`Q_max`、`max_inflight_puts` 均不被突破 |
| EN-15 | 截止期动作顺序 | 停发 → 取消 → 等确认 → 上报，四步顺序正确 |
| EN-16 | 截止期位图 | 上报的 ok 位图只含已校验的键 |
| EN-17 | 截止期后无写入 | 截止期之后的任何时刻没有槽位被写入 |
| EN-18 | 熔断 | Closed → Open → HalfOpen → Closed/Open 的转换与计时正确 |
| EN-19 | 内存安全 | `slots.rs` 的 fuzz 与 Miri/ASan 无报告 |
| EN-20 | claim 处理 | exists/busy/tombstoned 的键不发起 PUT；kvcat 不可达时降级为本地去重 |
| EN-21 | 栅栏 | `fence` 后 `read_ready`/`write_ready` 为假；新 epoch 到达后重新注册并恢复 |
| EN-22 | 带宽估计 | 空闲时 `B_share` 取 grant；kvcat 不可达时回退到 C/N |
| EN-23 | absent 解除 | 收到更新的 adds 或超过 TTL 后，键回到由过滤器决定 |

各用例使用的故障规则：EN-03 用 `status: 404`；EN-04 用 `truncate_bytes`；EN-05 用 `zero_body`；EN-06 用 `meta_override`；EN-07 用 `meta_override` 覆盖 `kv-xxh3`，或用 `corrupt_at`；EN-08 用 `chunked`；EN-09 用 `drop_after_bytes`。

### 8.5 端到端正确性

档位 1 使用同一 GPU 节点上的 2 个 8B（TP1）实例，共用一个 mocks3 与一个 kvcat。

| 编号 | 场景 | 档位 | 通过标准 |
|---|---|---|---|
| E2E-01 | 两实例，A 写 B 读 | 1；档位 2 复核 | `VLLM_BATCH_INVARIANT=1` 下贪心输出逐 token 100% 一致 |
| E2E-02 | 常规模式 | 1 | ≥99% 一致；其余样本首个分歧 token 的 logprob 差 <1e-2 |
| E2E-03 | 命名空间隔离 | 1；档位 2 复核 | 不同 revision、dtype、TP、salt 的实例之间命中数为 0 |
| E2E-04 | 损坏检出 | 1 | 篡改字节、截断、替换为他键内容，100% 检出并按 MISS 处理 |
| E2E-05 | 精度 | 1 | GSM8K、RULER-32K 的精度差异在噪声范围内 |
| E2E-06 | 重启复用 | 1；档位 2 复核 | 实例重启后命中冷层 |
| E2E-07 | 多轮对话 | 1 | 会话池配置下，上一轮的 decode 块可被下一轮复用 |
| E2E-08 | 存储停机时启动 | 1；档位 2 复核 | 存储后端与 kvcat 都停机时，vLLM 启动成功且请求正常完成（全部重算） |
| E2E-09 | 存储掉电后的可见性 | 1 | `POST /_mock/crash` 丢弃最近写入后，这些键表现为 MISS，其余键照常命中，请求失败数为 0 |

### 8.6 性能测试（档位 2）

性能结论全部在档位 2 出具。使用 `vllm bench serve`，负载四类：多轮对话、共享长系统提示的 agent、RAG、32K–128K 长上下文；N 取 1/4/8/16。

| 编号 | 项目 | 通过标准 |
|---|---|---|
| PER-01 | 单实例 GET 吞吐 | ≥10 GB/s |
| PER-02 | 冷命中收益 | 链路空闲时 70B/32K 冷命中 TTFT ≤0.6× 重算 |
| PER-03 | 调度步开销 | 调度步 p99 相对基线回归 <2%（档位 1 可初判，档位 2 判定） |
| PER-04 | 负载矩阵 | 记录 TTFT p50/p99、ITL、各层命中率、链路利用率、Jain 指数；与方案 §9 模型偏差 >25% 时查找原因 |
| PER-05 | 晋升时延 | 链路利用率 <85% 时，promotion p99 ≤ 1.3 × S/B_share + 100 ms |

方案 §9 的模型估算值（验收时的对照基准，η、a、b 以 T0.7 实测标定为准）：

| 模型 | 前缀 | 对象总量 S | 重算 T_rec | 加载 TTFT（独占链路） |
|---|---|---|---|---|
| 8B（1×H100） | 32K | 4.29 GB | 2.03 s | 0.60 s |
| 70B（TP8 H100） | 32K | 10.74 GB | 2.16 s | 1.04 s |
| 70B（TP8 H100） | 128K | 42.95 GB | 14.75 s | 4.0 s |
| DSV3 MLA（8×H200） | 32K | 2.30 GB | 2.15 s | 0.34 s |
| DSV3 MLA（8×H200） | 64K | 4.61 GB | 6.55 s | 0.63 s |

### 8.7 混沌测试

同一个故障在两档上用不同的方式注入，预期行为相同。

| 编号 | 注入 | 档位 1 的注入方式 | 档位 2 的注入方式 | 预期行为 |
|---|---|---|---|---|
| CH-01 | 延迟 5 ms / 50 ms | 故障规则 `delay_ms` | `tc netem delay` | 读准入收紧；无请求失败 |
| CH-02 | 丢包 0.1% / 1% | 不适用 | `tc netem loss` | 读准入收紧；重传率计入告警指标；无请求失败 |
| CH-03 | 断连 | 故障规则 `drop_after_bytes`；或重启 mocks3 进程 | `iptables` 断连 | 在途请求在截止期内部分成功后重算 |
| CH-04 | 存储进程被 `kill -9` | `kill -9` mocks3（已启用磁盘持久化，重启后数据保留） | `kill -9` RustFS | 熔断 30 s：MISS、跳过写；半开恢复 |
| CH-05 | 存储挂死 | 故障规则 `hang_ms`；或 `SIGSTOP` mocks3 | `SIGSTOP` RustFS | 15 s 内受影响请求完成重算，vLLM 进程存活 |
| CH-06 | kvcat 宕机 | `kill -9` 或 `SIGSTOP` kvcat | 同左 | 读照常；claim 降级；GC 暂停；超过 10 min 自动停写 |
| CH-07 | 用量到达 EW | `PUT /_mock/usage` 设置用量读数 | 真实写满盘 | `write_enabled=false`，读照常；GC 回落后恢复 |
| CH-08 | 翻转对象字节 | 故障规则 `corrupt_at`；或导入篡改后的快照 | 用管理员账号重新 PUT 篡改后的对象 | 校验失败，按 MISS 处理，`verify_fail_total` 告警 |
| CH-09 | 加载途中删除对象 | 故障规则 `status: 404`；或经管理接口删除对象 | 管理员账号执行 DeleteObject | 已校验的键成功，其余重算；不重复晋升 |
| CH-10 | 权重更新：有栅栏 / 无栅栏 | 相同方式 | 相同方式 | 有栅栏：epoch 确认前 MISS-only，之后恢复；无栅栏：配置被 `kvs3-lint` 拒绝 |
| CH-11 | kvcat 不可达超过 10 min | 停止 kvcat 进程 | 同左 | 自动停写；读不受影响 |

全部场景的通过标准：请求失败数为 0；TTFT ≤ (1+β)·T_rec；调度步 p99 升幅 ≤5%。

### 8.8 Soak 与升级演练

- **短时 soak（档位 1）**：不超过 4 h，用于功能回归与内存、线程、句柄泄漏的检查；每次发布前执行。
- **72 h soak（档位 2）**：70% 负载，每小时注入一次 §8.7 中的故障（轮换）。结束后审计 GC 删除记录与访问记录，宽限违例必须为 0。
- **升级演练**：演练 v0.35.0 → main 的升级与命名空间金丝雀：升级后的实例使用新的 ns_id；固定探针 prompt 的贪心输出与重算逐 token 一致，才允许继续复用旧 ns 的数据。

### 8.9 mock 存储后端自身测试（档位 1）

| 编号 | 用例 | 通过标准 |
|---|---|---|
| MS-01 | SigV4 校验 | 正确的签名返回 200；错误的签名或超出时钟偏移的时间返回 403 |
| MS-02 | 键名校验 | 含 `//` 或以 `/` 开头的对象名返回 400，响应与真实样本一致 |
| MS-03 | 定长体与元数据回显 | GET 返回 `Content-Length` 与完整的 `x-amz-meta-*` |
| MS-04 | 故障规则 | §5.8 的每个字段至少一条用例；规则按 `key`、`key_prefix`、`probability`、`times`、`window_ms` 生效 |
| MS-05 | 掉电与重启 | 启用磁盘持久化后，`crash` 丢弃最近 N 次写入；进程重启后其余对象保留 |
| MS-06 | 保真比对 | mock 的默认响应（状态码、响应头集合、错误响应体）与 `tests/mocks3/fixtures/` 中的真实 RustFS 样本一致 |
| MS-07 | 读数接口 | kvcat 以 `mock` 为读数来源时，读到测试设置的用量与写入量 |

---

## 9. CI/CD

### 9.1 分支与评审

- 主干开发，短生命周期分支；合并需要至少 1 名评审人批准；FFI 边界（§5.2.2）与 `slots.rs` 的改动需要 ENG-R 与 ENG-P 双方评审。
- 提交信息引用任务 ID（如 `T1.5: …`）。

### 9.2 流水线

| 阶段 | 触发 | 档位 | 内容 | 门禁 |
|---|---|---|---|---|
| PR | 每次推送 | 1 | `ruff` + `mypy`（`python/kvs3`）+ `pytest tests/unit`；`cargo fmt --check` + `cargo clippy -D warnings` + `cargo test`；`maturin build`；契约测试（v0.35.0，CPU）；引擎测试与 mock 自身测试 | 全部通过；`python/kvs3` 与 `crates/` 的行覆盖率 ≥80% |
| Nightly | 每晚 | 1 | 契约测试（main nightly）；`slots.rs` fuzz 10 min；端到端 E2E-01…E2E-04、E2E-08、E2E-09（8B，TP1）；1 h 的短时 soak | 失败即建立缺陷并通知负责人 |
| Nightly（档位 2） | 每晚，runner 可访问存储网络时 | 2 | `benches/g0_quick.sh`；契约测试 CT-01、CT-04、CT-06；端到端 E2E-01 | 失败即通知 SRE |
| 发布 | 打标签 | 1 与 2 | 构建产物；档位 1 的正确性用例整组重跑；在档位 2 上重跑正确性用例并执行性能用例；`kvs3-lint` 校验随附的配置模板 | 产物哈希入库；两档全部通过 |

### 9.3 版本锁定

| 组件 | 锁定方式 | 升级条件 |
|---|---|---|
| vLLM | 镜像 digest 固定为 v0.35.0 | 契约测试在新版本上通过；命名空间金丝雀通过（RB-5） |
| RustFS | 二进制版本固定为 1.1.0，部署前 cosign 验签 | 升级前通过 P0 基准门禁（#10137 的 GET 回归仍在 OPEN）；MS-06 的真实响应样本重新采集并通过 |
| Rust 依赖 | `Cargo.lock` 入库 | 定期更新，随 PR 回归 |

---

## 10. 部署与灰度上线

部署与灰度全部在档位 2 上进行。

### 10.1 部署顺序

1. 存储服务器：OS 基线 → RustFS → 桶初始化 → IAM（T0.1、T0.2、T1.17）。
2. kvcat：二进制与 systemd unit；健康检查通过。
3. 网关插件：先以"只观测"模式上线（只统计 class 分布，不注入字段），验证分类准确后再开启注入。
4. vLLM 实例：按 §10.3 的阶梯逐批切换。

### 10.2 实例上线前检查

`tier2.sh check` 通过；`kvs3-lint` 通过；`/dev/shm` 容量 ≥ `cpu_bytes_to_use`；`io.cpu_list` 的核未被 EngineCore 主线程与 GPU worker 占用；凭据文件权限 0600；时钟同步正常（SigV4 依赖时钟）。

主机内存预算〔计划定义〕：`cpu_bytes_to_use`（启动时预取并锁定）+ 交换式抢占的交换空间（如果启用）+ 模型加载过程的临时占用 + 引擎的其余进程。容器或 cgroup 的内存上限必须覆盖这个总和。官方使用指南提示：主层占用的是真实内存，内存上限不足时，实例在通过健康检查之后仍可能被 OOM 杀死。启动耗时随 `cpu_bytes_to_use` 增长，就绪探针的超时按 T0.7 的实测值设置。

### 10.3 灰度阶梯

进入 S0 之前，档位 1 的 G1 用例必须全部通过。

| 级 | 范围 | 配置 | 停留条件 |
|---|---|---|---|
| S0 | 1 个实例 | 内置 obj 层，只写 | P0 基线数据采集完成 |
| S1 | 1 个实例 | `RustFSKVTier`，`access_mode: write` | ≥24 h：对象与元数据抽检通过；背压未长期处于压力态；调度步 p99 回归 <2% |
| S2 | 1 写 1 读 | 写实例保持；另一实例 `access_mode: read` | ≥24 h：跨实例命中；E2E-01 通过 |
| S3 | 2 个实例 | `readwrite` | ≥24 h：G1 其余条件满足 |
| S4 | 25% 实例 | `readwrite`，网关注入开启 | ≥24 h：请求失败数为 0；S1–S3 满足 |
| S5 | 50% 实例 | 同上 | ≥24 h：同上，且 8 实例争用下 S2 满足 |
| S6 | 100% 实例 | 同上 | 持续观察 §11.3 的告警 |

每一级晋升由 SRE 执行、QA 复核，记录在发布单中。

### 10.4 自动回滚触发条件

任一条件持续 10 min 即回退到上一级（通过实例级开关）：

- 请求失败数 >0 且归因于冷层。
- `verify_fail_total` 增长。
- 调度步 p99 比基线升高 >5%。
- 熔断打开超过 1 min。

### 10.5 四级回滚开关

| 级别 | 手段 | 生效时间 |
|---|---|---|
| 请求级 | 网关注入 `kv_load_tiers: []`（只用 GPU/CPU 命中）、`max_load_tokens: 0`，或 `kvs3.class: "never"` | 秒级 |
| 实例级 | kvcat 的 `read_enabled`/`write_enabled`（经心跳下发，≤5 s）；kvcat 不可达时用本地开关文件 `/run/kvs3/disable` | ≤5 s |
| 配置级 | 移除 `secondary_tiers`，或切回内置 obj | 重启（≤15 min） |
| 数据级 | 切换命名空间（改 `tenant_partition` 或 epoch），旧 ns 退役 | 重启 |

### 10.6 升级

- **vLLM 升级**：新版本使用新的 ns_id（`vllm_minor` 是 ns 字段）；先以单实例金丝雀验证，再扩大。旧 ns 在全部实例升级完成后退役。
- **RustFS 升级**：先在基准环境通过 G0-3…G0-7；单节点停机窗口内全部实例自动重算，无需人工干预；恢复后实例经半开探测恢复。

---

## 11. 可观测性

### 11.1 指标

**vLLM 原生**（由 manager 产生，本层不重复定义）：`vllm:kv_offload_tiering_read_bytes`、`…_read_time`、`…_write_bytes`、`…_write_time`、`…_chunk_queries`、`…_chunk_hits`、`…_promotion_latency_seconds`、`…_promotion_job_failures`、`…_cascade_job_failures`、`…_promotion_allocation_failures`、`…_backpressure_*`、`…_deferred_release_*`。

**本层**（前缀 `vllm:kv_offload_rustfs_`，不声明 `tier` 标签）

| 指标 | 类型 | 标签 |
|---|---|---|
| `requests_total` | counter | `op`（parse、heartbeat、delta、snapshot、claim、publish、report）、`result`（ok、timeout、error、invalid） |
| `request_seconds` | histogram | `op` |
| `bytes_total` | counter | `op`（get、put） |
| `inflight` | gauge | `op`（get、put） |
| `lookup_decisions_total` | counter | `decision`（hit、absent、admission、small、breaker、fenced、not_ready） |
| `store_admission_total` | counter | `level`（L0…L5）、`decision`（admit、drop） |
| `load_deadline_total` | counter | — |
| `partial_keys_total` | counter | — |
| `verify_fail_total` | counter | `reason`（status、len、ns、key、parent、xxh3、mac） |
| `filter_keys` | gauge | — |
| `catalog_lag_seconds` | gauge | — |
| `breaker_state` | gauge | —（0 关闭、1 打开、2 半开） |
| `load_pred_over_actual` | histogram | — |
| `method_seconds` | histogram | `method`（tier 的各个方法） |
| `read_share_bytes_per_s` 〔计划定义〕 | gauge | — |
| `write_share_bytes_per_s` 〔计划定义〕 | gauge | — |
| `absent_keys` 〔计划定义〕 | gauge | — |
| `gamma` 〔计划定义〕 | gauge | — |

**kvcat**（前缀 `kvs3_kvcat_`）

| 指标 | 类型 | 说明 |
|---|---|---|
| `objects` | gauge | 对象数 |
| `usage_ratio` | gauge | 用量比例 |
| `tombstones` | gauge | 墓碑数 |
| `delete_objects_total` | counter | 删除的对象数 |
| `orphans` | gauge | 孤儿对象数 |
| `grace_violation_total` | counter | 宽限违例，必须为 0 |
| `write_bytes_total` | counter | 写入字节数 |
| `dwpd_24h` | gauge | 24 h 实际 DWPD |
| `jain_fairness` | gauge | 份额的 Jain 公平指数 |
| `claim_conflicts_total` | counter | claim 冲突数 |
| `instances_active` | gauge | 活跃实例数 |
| `snapshot_build_seconds` | histogram | 快照构建耗时 |
| `reconcile_seconds` | histogram | 对账耗时 |

**vLLM 原生：主层占用与提示**（官方使用指南）

| 指标 | 用途 |
|---|---|
| `vllm:kv_offload_cpu_cache_usage_perc`、`…_write_usage_perc`、`…_read_usage_perc` | 被在途传输占住的槽位比例；持续接近 1.0 说明晋升可能因主层没有空间而失败 |
| `vllm:kv_offload_cpu_cache_resident_perc` | 主层实际填充比例 |
| `vllm:kv_offload_cpu_cache_retained_perc` | 被 `cpu.retain` 租约保住、不参与淘汰的比例 |
| `vllm:kv_offload_cpu_chunk_evictions_total`、`…_chunk_lifetime_seconds`、`…_chunk_idle_before_evict_seconds`、`…_chunk_time_to_first_demand_seconds` | 主层块的淘汰与驻留时长，用于判断主层容量是否够用 |
| `vllm:kv_offload_hint_actions`、`vllm:kv_offload_hint_keys` | KV hint 动作的执行结果 |
| `vllm:kv_offload_config_info` | 配置信息：`cpu_num_chunks`、`cpu_kv_cache_size_bytes`、`cpu_kv_cache_size_tokens` 等 |

**RustFS 与主机**：RustFS 自带的 Prometheus 指标；`ethtool -S` 的 rx_discards、pause、CNP 计数；`TcpRetransSegs`；`iostat`；`nvme smart-log` 的 `data_units_written`。

### 11.2 看板

| 看板 | 面板 |
|---|---|
| 收益 | 各层命中率、冷命中 TTFT 与重算 TTFT 的比值、节省的 GPU 秒估算 |
| 链路 | 读写吞吐与份额、链路利用率、在途字节与 `Q_max`、Jain 指数 |
| 正确性 | `verify_fail_total`、`grace_violation_total`、MISS-only 实例数、描述符不符告警 |
| 健康 | 熔断状态、`catalog_lag_seconds`、kvcat 用量与墓碑、DWPD、调度步 p99 相对基线 |

### 11.3 告警

| 级别 | 条件 |
|---|---|
| P1（立即处理） | 校验失败 >0；描述符或 NONE_HASH 不符；用量 >92%；宽限违例 >0 |
| P2 | 熔断打开超过 1 min；调度步 p99 比基线升高 >5%；S3 命中率 1 h 内下降 >30%；promotion p99 >3 s；用量 >85%；kvcat 滞后 >10 s；DWPD 7 日消耗 > 预算 × 1.2；链路利用率 >85% 持续 10 min；重传率 >0.1% |

### 11.4 SLO

| 编号 | 目标 | 测量方式 |
|---|---|---|
| S1 | 被服务的未校验字节为 0 | 代码路径保证（§6.3）；CT-03 验证；`verify_fail_total` 监控 |
| S2 | 冷命中 P99 TTFT ≤ 1.1 × 同长度重算 P99 | `vllm bench serve`（PER-04，档位 2）；引擎内以晋升耗时作代理调节 γ |
| S3 | 链路利用率 <85% 时，promotion p99 ≤ 1.3 × S/B_share + 100 ms | `promotion_latency_seconds` 与链路利用率（档位 2） |
| S4 | 冷层可用性 ≥99.5%（不是服务可用的前提） | `read_ready` 为真的时间占比 |
| S5 | 用量低于 HW 的时间占比 ≥99% | `kvs3_kvcat_usage_ratio` |
| S6 | 月写入量 ≤ DWPD 预算 | `kvs3_kvcat_dwpd_24h` 的月累计 |

### 11.5 日志

结构化日志，统一字段：`ts`、`level`、`instance_id`、`ns_id`、`req_id`（哈希后）、`job_id`、`key`（`k`）、`event`。不得记录 prompt 内容、token、凭据。必记事件：熔断状态变化、MISS-only 进入与原因、栅栏进入与恢复、快照重拉（410）、claim 冲突汇总、kvcat 不可达与恢复。

---

## 12. 安全与多租户

| 项 | 要求 | 落地任务 |
|---|---|---|
| 网络隔离 | 存储网络单独划 VLAN/VRF | T0.3 |
| 最小权限 | 实例只有 `kv/*` 的 Get/Put 与 `_ns/*`、`kvcat-meta/*` 的 Get，没有 List 和 Delete；只有 kvcat 拥有 List/Delete；管理员账号单独设置 | T1.17、T2.15、T4.5 |
| 凭据 | 文件权限 0600，定期轮换，不进配置 JSON | T1.9、T4.5 |
| 完整性 | RustFS 发行包 cosign 验签 | T0.2、T4.5 |
| 租户隔离 | 网关强制注入每租户的 `cache_salt`（HMAC 派生）并剥离客户端自带的值；禁用 `xxhash*` 哈希算法；强隔离租户使用独立实例、独立桶、独立凭据 | T2.8、T2.9 |
| 防投毒 | 需要时启用 `kv-mac`，并把 kvcat 的写权限与 S3 写权限分开 | T4.5 |
| 静态与传输 | KV 按 prompt 同级别保护；静态加密优先用 SED/LUKS；可信存储网内用 HTTP + SigV4；合规要求加密传输时用 kTLS，并把 CPU 开销计入预算 | T4.5 |
| 测试组件隔离 | mocks3 的管理接口无鉴权，只监听本机地址，只随档位 1 环境分发；生产镜像不包含 mocks3 | T1.14、T4.5 |

---

## 13. 风险与待验证项

### 13.1 风险登记

| # | 风险 | 可能性/影响 | 缓解任务 | 信号 |
|---|---|---|---|---|
| R1 | 单口 100G 饱和，稠密模型的加载不如重算 | 高/中 | T1.12（读准入）、T2.3（份额）、T2.8（会话亲和）、扩网卡 | `decision=admission` 的占比 |
| R2 | tier API 继续破坏性演进 | 高/中 | T1.8、T2.10（compat、双版本 CI）；锁定版本 | main nightly 失败；官方指南与所锁定版本的语义出现差异（§0.3 已有两例） |
| R3 | NVMe 寿命或容量超支 | 中/高 | T2.1（水位 GC）、T2.4（DWPD 令牌桶）、T2.11（二次命中） | smart-log、用量 |
| R4 | 命名空间漏字段导致错误复用 | 低/极高 | T1.9（指纹 + 描述符 + NONE_HASH 核对）、T4.2（金丝雀） | 金丝雀偏差 |
| R5 | 原地更新权重后命中旧 KV | 中/极高 | T2.5（epoch 栅栏）；`kvs3-lint` 拒绝不安全配置 | — |
| R6 | 原生指针写错槽位 | 低/高 | T1.2（边界检查、清零测试、fuzz、Miri） | 校验失败 |
| R7 | RustFS 新版本回归或锁竞争 | 中/中 | 版本钉住与基准门禁（T0.4）、lockless 桶与大对象（T0.2） | p99、SlowDown |
| R8 | kvcat 单点 | 中/低 | 不在关键路径；S3 快照（T1.7）；超时停写（T2.7） | `catalog_lag` |
| R9 | 内置 obj 基线键名被拒 | 中/中（仅基线） | T0.5、T0.6（冒烟测试、NormalizedObjTier、上游 PR） | PUT 400、命中率为 0 |
| R10 | 多租户泄露 | 低/极高 | T2.8（salt 注入与剥离）、T2.9（`sha256_cbor` 校验）、IAM、MAC | 审计日志 |
| R11 | mock 与 RustFS 的行为偏离，档位 1 通过而档位 2 失败 | 中/中 | 保真比对（MS-06）；里程碑前的两档重跑（§8.1.3）；把档位 2 的缺陷回补为档位 1 的用例 | 只在档位 2 出现的失败 |

### 13.2 待验证项

编号沿用方案附录 E；第 11、12 项为本计划新增。

| # | 待验证 | 验证方法 | 档位 | 任务 | 时点 | 不成立时的处置 |
|---|---|---|---|---|---|---|
| 1 | aws-sdk-cpp / NIXL OBJ 是否折叠 `//` | G0-8 冒烟 | 2 | T0.5 | W1 | 基线启用 `NormalizedObjTier` |
| 2 | lockless 桶上条件 PUT 与条件 DeleteObjects 的语义及删除吞吐 | 基准与语义测试 | 2 | T0.4、T0.10 | W2 | 描述符写入改为无条件 PUT 加内容哈希比对；G0-7 不达标则加大对象 |
| 3 | file-sync 与 strict 在 16–20 MiB 对象上的吞吐差异；2 MiB shard 下每个在途 GET 的内存 | G0-9 A/B | 2 | T0.4 | W2 | 差异 <5% 直接用 strict |
| 4 | 自研引擎单实例能否达到 ≥10 GB/s；RustFS GET 是否总返回定长体 | 引擎基准；抓包 | 2（客户端路径可先在档位 1 测） | T0.10、T1.2 | W2、W4 | 切换到 hyper 后备实现；P1 验收条件相应调整并书面记录 |
| 5 | RustFS admin API 的 SigV4 service 名与签名方式 | 实测 | 2 | T0.10 | W2 | 改用 RustFS 管理 CLI 或 `aws s3api` 完成桶配置 |
| 6 | RDMA：响应是否携带 `x-amz-meta-*`；NIXL 客户端与服务端的 UCX 互通；大 `/dev/shm` 的注册耗时 | RDMA 环境 | 2 | T3.1 | W13 | RDMA GET 不上线 |
| 7 | 连接器子类：vLLM 中是否还有按连接器名称判断的逻辑；队头阻塞行为 | 源码检索与压测 | 1 与 2 | T3.3 | W14 | 排队期预取不上线 |
| 8 | warm-up 请求的 `priority` 语义；DP 部署下的路由头 | 实测 | 1 | T2.8 | W8 | warm-up 仅在低峰执行 |
| 9 | 600 万对象规模下 RustFS 的 LIST/HEAD 性能 | 对账计时 | 2 | T2.6 | W9 | 对账限速并在后台执行，接受更长的快照滞后 |
| 10 | `cpu.retain` 等 KV hint 的请求侧传入格式 | 官方使用指南给出了动作类型（`cpu.retain`、`cpu.release`、`cpu.invalidate`）与对应指标，但没有给出请求侧的信封格式；需要阅读 v0.35.0 的 `vllm/v1/kv_hints.py` 与请求的解析路径 | 1 | T2.8 | W8 | 不使用，会话保温改由会话亲和承担 |
| 11 | vLLM 的 CPU 后端能否运行 OffloadingConnector 与本 tier | 官方使用指南写明只支持 CUDA、ROCm、XPU | — | — | 已关闭 | 档位 1 的端到端测试使用这三种平台之一的 GPU 节点 |
| 12 | v0.35.0 的调度器是否支持交换式抢占，`--swap-space` 是否仍然生效 | 在锁定的镜像上执行 `vllm serve --help`，并查阅当版本的源码 | 1 与 2 | T0.10 | W2 | 主机内存预算不计入交换空间 |

---

## 14. 附录

### 14.1 验收检查清单

**G0（W2 末，档位 2）**

- [ ] G0-1…G0-10 逐项有数据与结论
- [ ] 不达标项已有书面决策（扩网卡 / 仅 MLA 与长上下文池 / 第二台存储服务器）
- [ ] 8B、70B、DSV3 的 `prefill_cost`（a、b）与背压水位已标定
- [ ] 基线 TTFT 与调度步时延已归档
- [ ] RustFS 真实响应样本已采集
- [ ] 〔待验证〕1–5、9 已有结论

**档位 1 就绪（W3 末）**

- [ ] `tests/env/tier1.sh up` 一条命令可用
- [ ] MS-01…MS-05、MS-07 通过
- [ ] 引擎测试与契约测试在档位 1 上通过

**G1（W6 末）**

- [ ] 跨实例命中（E2E-01）
- [ ] `VLLM_BATCH_INVARIANT=1` 下贪心输出 100% 一致
- [ ] 故障注入下请求失败数为 0（档位 1 的 EN 与 CH 用例；档位 2 复核）
- [ ] RustFS 停机时 vLLM 能启动（E2E-08）
- [ ] 调度步 p99 回归 <2%（PER-03，档位 2）
- [ ] 单实例 GET ≥10 GB/s（PER-01，档位 2）
- [ ] 链路空闲时 70B/32K 冷命中 TTFT ≤0.6× 重算（PER-02，档位 2）
- [ ] 单轮清零缓冲区测试通过（EN-02）
- [ ] 灰度阶梯 S1–S3 完成

**G2（W10 末）**

- [ ] 72 h soak 容量始终在水位内
- [ ] 写入量 ≤ DWPD 预算，且比全写降低 ≥50%
- [ ] 8 实例争用下满足 S2
- [ ] Jain ≥0.9
- [ ] 宽限违例为 0
- [ ] 杀掉 kvcat 不产生失败请求（CH-06）

**G3（W12 末）**

- [ ] §8.7 的全部演练在两档上通过
- [ ] 四级开关逐级演练并计时
- [ ] 告警与看板上线
- [ ] 运维手册 RB-1…RB-6 定稿

**G4（W16 末，可选）**

- [ ] RDMA：吞吐不降，客户端与 RustFS CPU 降低 ≥30%，混沌测试通过
- [ ] kv-cache 桶引擎：替换 / 不替换的结论
- [ ] 排队期预取：批满时 TTFT p50 改善 ≥15%，无队头阻塞告警

### 14.2 术语

| 术语 | 含义 |
|---|---|
| 主层 / CPU 层 | vLLM 原生的 CPU 卸载层，`/dev/shm` 中的共享区；一行对应一个 chunk 在全部 TP rank 上的数据 |
| 冷层 / 二级层 | 本项目的 `RustFSKVTier`，数据存放在存储后端 |
| chunk | 卸载与查找的基本单位；一个 chunk 对应一个对象，对应主层的一行 |
| 槽位 | 主层共享区中的一行，按 `chunk_id` 索引 |
| 晋升 | 从冷层把 chunk 加载到主层 |
| 级联 | 把主层的新 chunk 写入冷层 |
| 前沿 | 请求前缀中第一个在冷层不存在的位置 |
| 墓碑 | kvcat 中"已标记删除、尚在宽限期"的对象状态 |
| MISS-only | 实例对某命名空间只返回 MISS、不写入的降级态 |
| 档位 1 | 使用 mock 存储后端的验证环境 |
| 档位 2 | 使用真实 RustFS 的验证环境 |
| mocks3 | mock 存储后端 `kvs3-mocks3` 的可执行文件 |
| 假 kvcat | 只用于引擎单元测试的 kvcat 替身，可注入 410 与超时 |

### 14.3 参考

- 方案：`vLLM-KV-FINAL_PLAN.md`（§1–§15、附录 A–F）
- 评审记录：`vLLM-KV-REVIEW.md`
- vLLM v0.35.0 源码：`vllm/v1/kv_offload/tiering/{base,manager,factory,backpressure,spec}.py`、`vllm/v1/kv_offload/{base,file_mapper,async_lookup}.py`、`vllm/distributed/kv_transfer/kv_connector/v1/offloading/{config,state,metrics}.py`、`vllm/config/kv_transfer.py`、`docs/features/kv_offloading_usage.md`
- RustFS 1.1.0：`rustfs/Cargo.toml` 的 `[features]`；方案附录 D 列出的文档与 issue（#9425、#10137、#9250）
- vLLM 官方使用指南《KV Offloading Usage Guide》：https://docs.vllm.ai/en/latest/features/kv_offloading_usage/
- vLLM 官方博客《KV Offloading Connector》：https://vllm.ai/blog/2026-01-08-kv-offloading-connector
- vLLM 官方博客《Tiered KV Offloading》：https://vllm.ai/blog/2026-09-10-tiered-kv-offloading
- vLLM 自带的二级层参考实现：`vllm/v1/kv_offload/tiering/example/`（T1.10 的骨架参照）

## 2026-12-22 评审整改修订（覆盖上文冲突条款）

- 失败上报：读失败按 not_found/corrupt/transient/cancelled/config/local 分类；只有 404 NoSuchKey 与完整 200 响应上的内容校验失败才进入本地 absent 并上报 kvcat；截止期、超时、5xx、传输截断、4xx、cancel 一律不上报，kvcat 在墓碑前还会 HEAD/GET 复核（见 §5.3.5，取代旧的“全部失败键 mark_absent”规则）。
- 读预算：Q_max 不低于 K_WAY×row_bytes，窗口空时回到 grant；许可与字节预算顺序调整为先预算后许可（§5.2 相关描述以此为准）。
- 写策略 L5：令牌不足只截断当前作业，不再永久关闭请求写链（§5.2.12/§6.2 相关描述以此为准）。
- drain：drain 必须等到 active_jobs==0，作业内部有界（PUT 总 deadline、put_sem 超时、503 退避），不再用 21 s 截断等待（§drain 相关描述以此为准）。
- fenced epoch：kvcat 持久化 epoch（_epoch.json），bump 先落盘；实例启动先从 kvcat 取 epoch 后才 ready；仅已 drain/fence 的实例采纳新 epoch；ns_id 计算排除 none_hash_fp。
- 锁与状态：kvcat 禁止同时持有 namespaces 与 instances；report 的 absent/corrupt 先入有界队列由后台 HEAD/GET 复核；GC 使用物理字节、扣除 pending tomb 字节、单轮一次候选排序；DeleteObjects 只 purge 已确认删除或 NoSuchKey 的键。
- 鉴权：kvcat 默认监听 127.0.0.1，必须配置 data/admin token 文件（测试可用 insecure=true）；引擎用 catalog_token_file 发送 Bearer；https:// 被配置校验拒绝。
- 数据面：本轮实现 PUT 先拿许可后借用槽位切片（去整行拷贝）、GET body 预分配；完整 GET 直写槽位/流式 xxh3、二进制快照、FFI 零拷贝留待下一轮。
