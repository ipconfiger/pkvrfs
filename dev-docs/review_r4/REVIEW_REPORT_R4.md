# kvs3 多维度成熟度评审报告（R4）

- 评审对象：/home/alex/Projects/KVS3，HEAD `7def267`（main，2026-12-23，提交 `feat(r3): close write-amplification gaps (class durability, WA metrics, WAL segments)`）
- 报告日期：2026-12-25
- 评审流程：4 个独立子代理并行、只读静态评审四个维度（工程成熟度 EM-01..EM-14、执行效率 EE-01..EE-17、代码成熟度 CM-01..CM-19、架构成熟度 ARC-01..ARC-14，共 64 条 claims）→ 独立 @oracle 逐条事实核查（64/64 覆盖：63 CONFIRMED、1 PARTIAL、0 REJECTED）→ 跨报告按根因合并去重为 50 条 **OR** 条目。本报告只收录经核查确认或部分确认的条目；逐条判定、去重组、行号更正与报告表述更正见 [FACTS_R4.md](FACTS_R4.md)，四份原始评审报告见 [raw/](raw/)。
- 方法局限：只读静态审查，未编译，未运行完整测试、压测或真机；性能数字除特别说明外均为静态估算，或来自 `benches/results/` 下 build_id 非 HEAD 的旧结果，需按第 3 节实测确认。所有行号基于 HEAD `7def267`，工作区仅多出未跟踪的评审目录。
- 前序材料：`dev-docs/review/`（第一轮）、`dev-docs/review_r2/`（第二轮）、`dev-docs/R3_REMEDIATION_2026-12-22.md`、`dev-docs/R3_PROFILE_2026-12-23.md`、`dev-docs/R3_RESIDUAL_EVALUATION_2026-12-23.md`。

## 0. 结论摘要与成熟度评分

| 维度 | 评分 | 一句话结论 |
|---|---:|---|
| 工程成熟度（Engineering） | 3/5 | 代码、部署模板与文档基础较好，测试有针对性；但干净 checkout 上 CI 实际跑不通（缺测试二进制与 numpy）、两套 CI 漂移、真实环境与 benchmark 证据不可追溯、发布合规与供应链治理缺失。 |
| 执行效率（Execution） | 3/5 | GET 已实现真零拷贝与流式校验、packed FFI 有效；但 kvcat 控制面在百万对象规模仍有 500ms 快照重建、读锁内整表深拷贝、reconcile 重扫等结构性问题，现有基准全部非当前 HEAD。 |
| 代码成熟度（Code） | 3/5 | 状态机、边界约束与测试覆盖优于原型，但 kvcat 数据面 API 信任边界、segment/WAL/GC 生命周期与竞态、FFI panic、全局 `lock().unwrap()` 中毒等确定缺陷存在；超大单体文件与文档漂移影响维护。 |
| 架构成熟度（Architecture） | 3/5 | crate 边界与协议层清晰、槽位与 epoch 设计有基础；但单 kvcat 无 HA/写 fencing、bucket 绑定校验是死代码、segment 元数据不自描述、状态/协议无版本化，多模型共享 kvcat 的模板拓扑存在系统性风险。 |

**事实核查结果**：64 条 claims 中 63 条 CONFIRMED、1 条 PARTIAL（CM-19，仅“3 个而非 4 个 crate 根有 dead_code 豁免”及行号偏移）、0 条 REJECTED；跨报告合并为 12 组，最终 50 条（high 12 / medium 30 / low 8，无 critical 级）；严重度调整 2 条（EE-05 high→medium、CM-16 low/medium→low）。未发现把预期设计或已缓解项误判为缺陷的情况。

### 0.1 主要成熟度优势（经报告与核查交叉确认）

1. **数据面真零拷贝 + 流式校验**：GET 200 成功路径直接写槽位并在接收过程中计算 xxh3，不构造头 BTreeMap；key 格式化与 MAC 计算使用栈缓冲；packed FFI 将大量每键调用合并为批量调用（`crates/kvs3-common/src/s3/http1.rs:765-1003`、`crates/kvs3-engine/src/get.rs:520-535`、`crates/kvs3-common/src/key.rs:158-238`、`crates/kvs3-common/src/xxh3.rs:39-56`、`crates/kvs3-engine/src/lib.rs:3839-3870`）。
2. **WAL / epoch / 槽位安全有工程化设计**：WAL 分段与序列校验、epoch 的 If-Match 条件写、RDMA 不确定结果的 deferred release、槽位边界封装与单测（`crates/kvs3-kvcat/src/snapshot.rs:37-74,170-225`、`crates/kvs3-kvcat/src/state.rs:2336-2457`、`crates/kvs3-engine/src/slots.rs:36-160`、`crates/kvs3-engine/src/lib.rs:1094-1144`）。
3. **配置与凭据 fail-closed 基础较好**：kvcat 拒绝未知字段、token 文件强制 0600 且 data/admin 分离、常量时间比较；Python 配置严格拒绝未知字段；engine 拒绝 https/非法 transport mode（`crates/kvs3-kvcat/src/config.rs:118-120,326-355,408-425`、`python/kvs3/config.py:66-72,445-457,573-600`、`crates/kvs3-engine/src/config.rs:414-419`）。
4. **组件边界与协议集中**：`kvs3-common` 为叶子依赖，engine/kvcat/mocks3 仅依赖 common；控制面/数据面职责分离，协议类型集中在 `proto.rs`（workspace `Cargo.toml`、`crates/kvs3-common/src/proto.rs:32-160`、`crates/kvs3-kvcat/src/api.rs:21-39`）。
5. **测试与部署契约有专门覆盖**：静态计数 Rust 367 个测试、Python 177 个测试（unit 135 / contract 18 / engine 12 / e2e 6 / mocks3 2 / real 4），Python unit 100% 行/分支覆盖率；部署契约测试直接解析真实模板，mocks3 含 IAM 权限矩阵（`tests/contract/test_deploy_contract.py`、`tests/mocks3/test_mocks3.py:93,209`、`.github/workflows/ci.yml:19-44`）。
6. **镜像交付基础**：基础镜像 digest 固定、固定 builder 内编译 wheel/kvcat/mocks3、校验导出 wheel、输出 tar/sha256/manifest（`deploy/docker/Dockerfile:1,48-56`、`deploy/docker/build-image.sh:189-205,278-314`）。

### 0.2 三条系统性缺口（核查结论）

1. **kvcat 数据面信任边界缺失**（OR-02 等）：`/publish`、`/report`、`/segmap` 不校验 key/seg 格式；任意 ns 触发 `ensure_ns` 与持久化；`durability/class` 未知值静默回退；持有 data token 即可引导 GC 删除 key 字符串（最小权限 IAM 下受限，但跨 namespace 删除成立）。
2. **部署级一致性**（OR-03、OR-12、OR-38）：IAM 模板缺 `seg/*`、kvcat-meta DeleteObject、legacy `_epoch.json` 与新 snap 路径；bucket 绑定校验因字段放错层成为死代码；多模型模板把不同桶指向同一 kvcat 且无 temp_bucket/meta bucket 握手——会让 R3 新特性在真实部署中“默认即坏”。
3. **CI 干净复现与真实环境门禁缺失**（OR-01、OR-04、OR-26、OR-32）：CI 不构建测试二进制、未声明 numpy、两套 CI 漂移；mock_vllm 契约测试自证、真实组件测试默认 skip 且退出 0；仓库内 benchmark 结果 build_id 均非 HEAD。

### 0.3 总体判断与建议修复顺序（Oracle 核查结论）

**总体判断**：四份报告事实质量极高（63/64 CONFIRMED、1 PARTIAL、0 REJECTED），彼此交叉印证且无互相矛盾；评分 3/5 及其依据与仓库现状相符。最危险的不是单点 bug，而是三条系统性缺口：① kvcat 数据面信任边界（数据 token 即可引导删除/无界 ns/静默 durability 回退）；② 部署级一致性（IAM 布局漂移 + bucket 校验死代码 + 多桶共享单 kvcat），会让 segment/durability 等 R3 新特性在真实部署中"默认即坏"；③ CI 干净复现与真实环境门禁缺失，使上述问题不会被 PR 拦截。

**P0（在默认启用 R3 特性 / 多租户 / 正式发布之前）**
1. OR-02：kvcat publish/report/seg 输入白名单 + durability/class 严格解析 + ns 上限（CM-02/07/10）。
2. OR-03：IAM 补 `seg/*`、meta DeleteObject、`_epoch.json`、新 snap 路径，并加契约断言（CM-01/ARC-01）。
3. OR-01：修复 CI 干净复现（构建 kvcat/mocks3、声明 numpy、单一 CI 来源 + ruff/mypy）（EM-01/02/03）。
4. OR-05：修复 `drain_jobs` 取消合并写并补真实 Engine 测试（CM-03）。

**P1（生产化前必须）**
5. OR-12 + OR-38：bucket/temp_bucket/meta 握手校验与每桶独立 kvcat 拓扑（ARC-02/ARC-10）。
6. OR-11 + OR-39：segment 元数据可恢复（孤儿清扫保护/自描述）+ state/WAL 版本化 fail-closed（ARC-03/ARC-08）。
7. OR-20 + OR-21：verify 按对象（含 seg）校验并复核版本，消除 GC/re-publish 竞态（CM-04/ARC-06/CM-05/CM-13）。
8. OR-07/OR-08/OR-09：kvcat 规模化三项（快照重建门控、锁外序列化/分片、sweep 单次构造）（EE-01/EE-02/ARC-04/EE-03）。
9. OR-23：FFI 边界 clamp + 锁中毒恢复策略（CM-08/CM-09）。
10. OR-04：契约测试去自证、真实组件进 nightly 门禁（EM-04/CM-18）。

**P2（质量与运维收敛）**
11. 性能类：OR-06/13/14/15/16/17/19/26/27/47/48（publish 队列、kvcat 持锁开销、segmap/prefetch、GC 扫描、GET 锁 fan-out、segment PUT、基准重建、Python 热路径、分配、dispatcher/heartbeat）。
12. 安全基线：OR-33/34/37/44/45（TLS/明文、root 运行、MAC fail-open、hint 重放、SigV4 panic）。
13. 文档与治理：OR-28/29/30/31/32/35/36/40/41/42/43/46/49/50（provenance、工具链、发布合规、覆盖率口径、证据归档、脚本、Docker CI、flags 持久化、mocks3 语义、gateway、WAL 残留、文档漂移、扫描、单体文件）。

**总评**：仓库工程纪律（有界队列、fail-closed 配置/凭据、WAL/epoch 校验、针对性回归测试）明显高于同规模原型水平，但"可审计发布"与"多租户默认安全"两个宣称在当前 HEAD 均不成立；按 P0→P1 修复后，现有报告所述的其余问题大多为可控的渐进改进。

## 1. 已落实条目（合并去重后 50 条）

> 以下为四份独立报告经 @oracle 逐条核查确认/部分确认后，按根因去重合并的条目。每条均给出原始来源 ID、维度标签、核查过的 file:line 证据、核实后的行为与影响、最小修复建议与置信度。逐条原始判定见 [FACTS_R4.md](FACTS_R4.md) §2，去重组见 §3。

### 1.1 高严重度（12 条）

#### OR-01 [high] CI 在干净 checkout 不可复现：缺测试二进制与 numpy、ruff/mypy 门禁缺失、双 CI 定义漂移
- Sources: EM-01, EM-02, EM-03（MG-1）
- Dimensions: 工程
- Verified evidence: `.github/workflows/ci.yml:24,27,28,40,44`；`tests/support/harness.py:19-21,147,215`；`tests/engine/test_engine.py:29`；`tests/e2e/test_e2e_mock_vllm.py:16-17`；`tests/unit/test_mock_vllm_contract.py:9`；`pyproject.toml`（无 test 依赖）；`ci/pipeline.yml:9-10,13,18-19,37-40`
- Verified behavior & impact: `cargo test --workspace` 不产出 `target/debug/{mocks3,kvcat}`（本核查以最小 crate 复现）；CI 的 pytest 步骤在干净 runner 上 FileNotFoundError/等待超时；numpy 未声明未安装；ruff/mypy 只存在于不被任何 runner 执行的 `ci/pipeline.yml`；pipeline PR 阶段不含 e2e 而 GitHub 每次 push/PR 跑 e2e。触发前提：干净 runner/新开发者。
- Recommendation: pytest 前显式 `cargo build -p kvs3-mocks3 -p kvs3-kvcat`；`pyproject.toml` 增加 `[project.optional-dependencies].test` 并以 `pip install -e '.[test]'` 安装；以 `ci.yml` 为单一权威，ruff/mypy 入 GitHub 门禁；harness 对缺失二进制 fail-fast。
- Confidence: high
- Status: CONFIRMED

#### OR-02 [high] kvcat 数据面 API 输入信任边界缺失：可引导 GC 删除对象、ns 无界创建、durability 静默回退
- Sources: CM-02, CM-07, CM-10（MG-4）
- Dimensions: 代码 / 架构
- Verified evidence: `crates/kvs3-kvcat/src/api.rs:192-203,218-228,25-37`；`state.rs:1875-1902,1363-1377,1841,1865,98-106,57-64`；`gc.rs:17-22,753-766`；`dwpd.rs:248-258`
- Verified behavior & impact: `/publish`、`/report`、`/segmap` 不校验 key 格式/`seg` 前缀/len；GC 以 `o.seg` 原串作删除对象、legacy 解析失败回退原 kid；先 publish 任意 key 再 report absent 即可 tombstone→物理删除该 key 字符串（最小权限 IAM 下物理删除限于 `kv-*/kv/*`，但 `kv/{其它ns}/...` 可跨 namespace 删除；IAM 更宽/共享桶部署为任意 key）。任意 ns 触发 `ensure_ns` → 内存 map、快照构建循环（main.rs:281-294）与持久化循环（snapshot.rs:410-431）对该 ns 全面写放大。`durability/class` 未知值静默回退 Durable/Auto。claim TTL `ttl_s.max(1)*1000`、`now_ms+ttl_ms` 无溢出保护。触发前提：持有 data token（实例本就持有；共享 kvcat 的多租户下即跨租户）。
- Recommendation: API 层白名单校验 ns（数量/长度/格式）、key 必须 `key_id` 格式、`seg` 必须形如 `seg/{ns}/...seg` 且 `seg_off/len` 合理；`Durability::parse`/`Class::parse` 返回 Result 并在 publish 入口 400；claim TTL 用 checked_mul/上限。
- Confidence: high
- Status: CONFIRMED

#### OR-03 [high] IAM 模板与存储布局漂移：缺 `seg/*`、meta DeleteObject、legacy `_epoch.json`、新 snap 回退路径
- Sources: CM-01, ARC-01（MG-3）
- Dimensions: 工程 / 架构
- Verified evidence: `deploy/iam/instance-policy.json:10-12,29-31,38-42`；`deploy/iam/kvcat-policy.json:11-13,44-53`；`crates/kvs3-common/src/key.rs:311-320`；`put.rs:342-343`；`get.rs:996`；`gc.rs:753-766`；`snapshot.rs:17-23,336-341`；`state.rs:2307-2318`；`lib.rs:1774-1777`
- Verified behavior & impact: 启用 segment 后 PUT 403→回退 legacy（写放大），GET 持续 FAIL_TRANSIENT，GC 删段失败退避；全量持久化后 WAL 清理（DeleteObjects on kvcat-meta）与 ns 回收持续失败；legacy 升级场景读根级 `_epoch.json` 403；kvcat 故障时引擎 S3 快照回退键 `kvcat-meta/<bucket>/<ns>/snap-latest` 不被实例策略覆盖（403）。
- Recommendation: 两份策略资源加 `kv-*/seg/*`（instance Get/Put；kvcat Get/Put/Delete）；kvcat meta 加 `s3:DeleteObject` 与 `kvcat-meta/_epoch.json`；实例加 `kvcat-meta/kv-*/.../snap-latest`；`test_deploy_contract.py` 增加逐路径断言。
- Confidence: high
- Status: CONFIRMED

#### OR-04 [high] mock_vllm 契约测试自证 + capability-skip + 真实组件无门禁
- Sources: EM-04, CM-18（MG-2）
- Dimensions: 工程 / 代码
- Verified evidence: `tests/conftest.py:11-14,31-34,328-342`；`tests/unit/test_mock_vllm_contract.py:1,9,14-18`；`tests/real/test_real_components.py:36-50,181-311`；`tests/env/tier3_real.sh:45-48`；`tests/unit/test_coverage_extras.py:100-116`；`tests/engine/test_engine.py:405-408,433-436,528-529`；`tests/contract/test_deploy_contract.py:62-72`
- Verified behavior & impact: conftest 把 `tests/mock_vllm` 置于 site-packages 之前，`import vllm` 即 mock 自身，TS-1 契约测试自证；real 4 用例默认 skip 且 `tier3_real.sh` skip 时退出 0；engine FFI/RDMA 关键测试按 hasattr/库存在性 skip；CI 无 tests/real。签名/字段漂移不会被门禁拦截。
- Recommendation: 增加 CPU-only 固定 `vllm==0.35.0` 接口快照比对；构建后强制断言 FFI API 存在去掉 capability-skip；real gate 进 nightly 并要求非零真实用例通过，SKIP 与 PASS 可区分。
- Confidence: high
- Status: CONFIRMED

#### OR-05 [high] `drain_jobs` 先 flush 合并写再被 `cancel_queued=True` 取消
- Sources: CM-03
- Dimensions: 代码
- Verified evidence: `python/kvs3/vllm_tier.py:683-692,505-531`；`crates/kvs3-engine/src/lib.rs:4217-4225,2390-2416`；`tests/unit/test_segment_coalesce.py:263-291`
- Verified behavior & impact: drain 对每个 `_pending_stores` 调 `_flush_bucket`（提交 synthetic PUT，50ms 合并窗口），随后 engine drain 立即对**所有 queued puts** `fail_queued_puts(FAIL_CANCELLED)`——刚提交的 store 大概率仍在队列中被取消且不落 kvcat，chunk 丢失；FakeEngine 测试只验证调用顺序，未模拟取消。触发前提：真实 Engine + 权重切换/fenced drain/关闭时有 pending stores。
- Recommendation: drain 前先提交并等待新作业完成，或对 synthetic store 走不取消路径；补真实 Engine 集成测试断言 flush 作业成功完成。
- Confidence: high
- Status: CONFIRMED

#### OR-06 [high] publish 队列线性 merge + O(Q²) dedupe，且在全局 control 锁内执行
- Sources: EE-04
- Dimensions: 效率
- Verified evidence: `crates/kvs3-engine/src/lib.rs:222-244,257-270,2907-2917,1240-1258,148,880-886,1156-1173`
- Verified behavior & impact: `merge_publish_into_with_drops` 每 incoming O(Q)；`dedupe_publish_queue` 最坏 O(Q²/2)≈8.4M 次比较（Q=4096）；两者均在 `inner.control.lock()` 内（flush :2912、入队 :1244），同时阻塞 GET 的 `get_s3_and_mac_key`（:880）与 access 上报（:1156-1173）。触发前提：kvcat 慢/重启导致积压。
- Recommendation: 用 `HashMap<(String,String), usize>` 维护键→下标实现 O(n) merge/dedupe；或先把队列 swap 出锁外处理。
- Confidence: high
- Status: CONFIRMED

#### OR-07 [high] kvcat 持续写入下按 500ms 重建全量快照
- Sources: EE-01
- Dimensions: 效率 / 架构
- Verified evidence: `crates/kvs3-kvcat/src/config.rs:93-95`；`main.rs:246-297`；`state.rs:1425-1476,1483-1551,1899,1995`；`gc.rs:552`；`state.rs:2472`；`fuse16.rs:57-75`
- Verified behavior & impact: publish/report/GC/retire 均唤醒快照循环；seq 变化使缓存失效后每 ~0.5-1s 全量 `gather_present_keys`（4096 批、每 key `to_vec()`）+ `Fuse16::build`。N=1M（key≈73B 假设）时单次构建约 1M 次 key Vec 分配 + ~32MB items + 临时数组，耗时百 ms 级、长期占用单核并造成分配抖动。量化为静态估算。
- Recommendation: 按"新 delta 增量 > 阈值/接近持久化周期"门控重建；gather 预分配并复用；或基于 WAL 增量构建。
- Confidence: high
- Status: CONFIRMED

#### OR-08 [high] kvcat 单片 state：读锁内整表深拷贝 + 64MiB 响应上限处的启动硬悬崖
- Sources: EE-02, ARC-04（MG-7）
- Dimensions: 效率 / 架构
- Verified evidence: `snapshot.rs:228-246,369-376,14-15,554-596`；`http1.rs:116`；`main.rs:109-127`；`docs/ops-runbook.md:25-26`
- Verified behavior & impact: 全量持久化在 `namespaces.read()` 内 `from_ns` 克隆全部 objs/child_count/claims/frontier/log（阻塞该 ns 全部写锁；1M 对象估 4M 短 String、瞬时内存约 200-400MB，假设）；WAL 累计超 200k ops/32MiB 回退全量；state 读取经同一 64MiB buffered 客户端，超限 → load 失败 → 12 次重试后 `exit(2)`（整目录拒绝启动而非降级）；runbook 仅提示 snapshot ~22M keys 触顶、未覆盖 state-latest。**64MiB 具体阈值（估 75万–110万对象）UNVERIFIED，需实测。**
- Recommendation: state 读写改流式/分片（按对象分片或分块），`from_ns` 深拷贝移出读锁（Arc 快照/短锁分批序列化）；持久化前对压缩大小预检并告警。
- Confidence: high（结构性）/ medium（阈值）
- Status: CONFIRMED

#### OR-09 [high] reconcile `sweep_segments` 每个 LIST 页/每批孤儿 O(N) 重扫全部 objs
- Sources: EE-03
- Dimensions: 效率
- Verified evidence: `crates/kvs3-kvcat/src/reconcile.rs:313-324,342-358,262`；`main.rs:422-428,394-410`
- Verified behavior & impact: 每收一页 seg LIST（1000 keys）与每 1000 孤儿 chunk 都重建 `referenced` HashSet（遍历全部 objs，读锁下）；N=1M、125k seg 对象 → 125 页 ×1M 迭代；启动 reconcile（main.rs:422-428）与小时循环（:394-410）都触发；即使无 segment 对象也至少 1 次 O(N) 扫描。量化为估算。
- Recommendation: sweep 开头一次性构造 referenced（或复用 `seg_refs`），页循环只做 O(page) 判断；无候选跳过。
- Confidence: high
- Status: CONFIRMED

#### OR-10 [high] 单 kvcat 控制面 SPOF：无 HA/写 fencing，segmap 故障放大
- Sources: ARC-05（EE-07 部分重叠）
- Dimensions: 架构
- Verified evidence: `main.rs:412-452`；`state.rs:1279-1315`；`snapshot.rs:380-386,611-619`；`state.rs:2336-2359`（仅 epoch 条件写）；`get.rs:1153-1177`；`docs/migration-r3.md:26`
- Verified behavior & impact: 单进程单 `RwLock<HashMap>`；state/WAL 无条件覆盖写（双 kvcat 双活会静默回退 seq）；kvcat 宕机期间 claim/publish/report 全停，segment GET 整 job 失败（数据明明在 S3）。
- Recommendation: 文档化"单写者+快速重启"SLO；为 state/WAL 引入条件写/租约对象（对齐 epoch）；segmap 多副本只读缓存；segmap 失败降级 legacy 作为可选开关。
- Confidence: high
- Status: CONFIRMED

#### OR-11 [high] segment 元数据不自描述：WAL 回滚/丢失后无法对账，1h 后被孤儿清扫
- Sources: ARC-03
- Dimensions: 架构
- Verified evidence: `put.rs:392-398`；`state.rs:148-159`；`reconcile.rs:93,34-68,290,313-360`；`main.rs:298-341`；`get.rs:1193-1196`
- Verified behavior & impact: segment 对象头无每 chunk 元数据；kvcat 非正常退出/WAL 被忽略（RPO≈30s）丢 chunk 索引 → segmap 空 → legacy 404 → 误报 absent；reconcile 只采纳 `kv/` 对象，未引用 segment 1h 后物理删除。静默冷缓存丢失，随写入速率放大。
- Recommendation: 最小修复：WAL 失效/未对齐时阻止 segment 孤儿清扫（只隔离不删）并在启动告警 RPO；长期：每 chunk 元数据内嵌/索引对象并支持 reconcile 采纳。
- Confidence: high
- Status: CONFIRMED

#### OR-12 [high] bucket 绑定校验为死代码；部署模板把多模型桶指向同一 kvcat
- Sources: ARC-02
- Dimensions: 架构 / 工程
- Verified evidence: `lib.rs:1928-1935`；`api.rs:239-243`；`ns.rs:74-82`；`state.rs:2046-2057`；`python/kvs3/namespace.py:66-94`；`deploy/kvcat/kvcat.toml:18`；`deploy/vllm/qwen3-32b.json:30-32`；`deploy/vllm/dsv3.json:30-32`
- Verified behavior & impact: engine 把 `bucket` 写在 descriptor 顶层，serde 反序列化到无该字段的 `Descriptor` 时丢弃；`register` 检查 `fields.get("bucket")` 而真实路径 fields 永不含 bucket → 409 mismatch 永不触发（单测用人工 fields 覆盖了假路径）。多模型模板共享 :7070 + kvcat 单 `s3_bucket`：GC/持久化/reconcile 作用于错误桶（他桶孤儿累积、本桶僵尸删除流量、meta 分区错位、S3 快照回退失效）。
- Recommendation: 把 bucket 放入 `fields`（或 `Descriptor` 显式承载并校验）；增加真实 engine→kvcat 注册单测；模板提供每模型独立 kvcat。
- Confidence: high
- Status: CONFIRMED

### 1.2 中严重度（30 条）

#### OR-13 [medium] kvcat report/delta/retire 在 namespace 锁内的克隆/排序/重排开销
- Sources: EE-06, EE-09（MG-8）
- Dimensions: 效率
- Verified evidence: `state.rs:1910-1955,1723-1802,2463-2475,320-322,699-710`；`lib.rs:157,2822+`；`api.rs:218-228,294-299`；engine `config.rs:8`（DELTA_POLL_MS=1000）
- Verified behavior & impact: report 每 key 写锁内 2 次 String 分配 + leaf_index remove/insert（1Hz×16384 keys/引擎上限）；delta 每次轮询读锁内合并/clone/sort（引擎落后时 O(entries+K logK)）；retire 写锁内 ~1M clone + 3 份 key 列表，tokio worker 上同步执行。多实例下重复计算并阻塞写锁。量化为估算。
- Recommendation: leaf_index 惰性/冷却更新；delta 按 (ns,since) 缓存或锁外合并排序；retire 分批后台化 + spawn_blocking。
- Confidence: high
- Status: CONFIRMED

#### OR-14 [medium] segment GET 在 prefetch/cooldown 检查前同步调用 segmap，每 job 一次 RTT 与重复克隆
- Sources: EE-07
- Dimensions: 效率
- Verified evidence: `get.rs:1136-1177,1199,1219-1224`；`kvcat_client.rs:296-299`；`state.rs:1807-1828`
- Verified behavior & impact: segmap 在任何本地检查之前调用（与 S3 GET 同关键路径），即使 prefetch 命中/cooldown 快失败也先付 RTT；失败整 job FAIL_TRANSIENT；`keys.to_vec()` + kvcat 侧逐 key 5 字段 clone。开启 segment 时 kvcat QPS 线性放大。
- Recommendation: 先 cooldown/prefetch，剩余 key 才调 segmap；去掉 `to_vec()`；中期本地缓存 seg 元数据，segmap 兜底。
- Confidence: high
- Status: CONFIRMED

#### OR-15 [medium] prefetch 绕过 read budget/get_sem，scratch 拷贝且上限 64×row/256MiB
- Sources: EE-08
- Dimensions: 效率
- Verified evidence: `get.rs:143-301`（:242,:246）；`lib.rs:163-165,3586-3616`；`get.rs:417-438,1233-1234`
- Verified behavior & impact: prefetch 直接 S3 GET 到 `vec![0u8; row_bytes]`，不计 `inflight_read_bytes`、不取 get_sem、不检查 budget；上限仅 PrefetchCache 64 项/256MiB；叠加在 `max_inflight_reads=32` 之上；命中路径再 memcpy 且不计 zero_copy。读准入 ETA 低估。
- Recommendation: prefetch 纳入同一 budget/semaphore 或设独立限额并计入 inflight；命中移交数据避免二次拷贝。
- Confidence: high
- Status: CONFIRMED

#### OR-16 [medium] GC 每 tick 全量 backlog 遍历；逐 tombstone 扫描全部 namespace
- Sources: EE-12
- Dimensions: 效率
- Verified evidence: `gc.rs:574-615,495-541`；`main.rs:186-221`；`config.rs:99-101`
- Verified behavior & impact: 有 backlog 时每 500ms 遍历全部 due/retry 索引计数（读锁下）；淘汰每条 tombstone 对 M 个 ns 各做 `leaf_index.first()` + key 元组 clone；1M due 墓碑 × `gc_max_purges_per_tick=2000` 排空 ~250s 的持续扫描。量化为估算。
- Recommendation: backlog 改维护计数/淘汰时扣减；候选改全局最小堆/每 ns 缓存 top。
- Confidence: high
- Status: CONFIRMED

#### OR-17 [medium] GET 单对象热路径锁 fan-out 与每对象堆分配
- Sources: EE-05（严重度 high→medium）
- Dimensions: 效率
- Verified evidence: `get.rs:327,333,355,382,396,411-415,428-430,447,730-747`；`lib.rs:880-886,1156-1173`；`get.rs:32-58`
- Verified behavior & impact: 单次成功 GET 约 9-12 次锁/信号量操作（budget×2、control×2、breaker、prefetch、presence×2、slot_region、ns、get_sem），其中 budget/control/prefetch/breaker 为全局 Mutex；另有约 14 次小堆分配（路径/签名/头构造）。多 tokio worker 高 QPS 下竞争集中。**修正**：常数因子、无正确性影响、量级未实测 → medium。
- Recommendation: s3/mac key/breaker 计数改 ArcSwap/原子；access 上报改 sharded ring；合并 budget 结算；成功路径预分配。
- Confidence: high
- Status: CONFIRMED

#### OR-18 [medium] Range 被忽略（200）时从 0 无界 discard 到首个目标偏移
- Sources: EE-13
- Dimensions: 效率
- Verified evidence: `http1.rs:1138-1154,1170-1189`；`get.rs:1011-1012`；engine `config.rs:553-557`（segment_max_bytes 默认 256MiB）
- Verified behavior & impact: 200 响应（服务端/代理忽略 Range）时逐行先 `discard(gap)` 再读入；偏移靠后的小 span 请求要读取并丢弃 0..row.off 全部字节（数十倍带宽/CPU 放大并占满 get timeout）。触发前提：真实 RustFS/代理返回 200（UNVERIFIED，mocks3 支持 206）。
- Recommendation: 200 且 `req_start` 超阈值（如 >2×span）时直接失败并标记 `range_ignored` 触发上层回退/禁用 segment。
- Confidence: high（行为）/ low（实际触发面）
- Status: CONFIRMED

#### OR-19 [medium] segment PUT 额外整组 memcpy；失败回退串行逐 key 且先等 1s delete
- Sources: EE-14
- Dimensions: 效率
- Verified evidence: `put.rs:350-385,392-398,492-517,197-222,228-237`
- Verified behavior & impact: segment 组先拼装 `row*key_count` 堆缓冲（8×20MiB=160MiB 多一次 memcpy，估 8-16ms）；失败路径先 1s 超时的 best-effort delete 再串行 `upload_one`（无并发窗口），放大尾延迟与重复写流量。
- Recommendation: 回退改用 `perform_uploads` 并发窗口；delete 移后台/并行；大组考虑 vectored I/O 或缩小默认组。
- Confidence: high
- Status: CONFIRMED

#### OR-20 [medium] segment chunk 的 verify/墓碑核实查 legacy `kv/` key，404 即"确认缺失"
- Sources: CM-04, ARC-06（MG-5）
- Dimensions: 代码
- Verified evidence: `gc.rs:202,203-213,129-131,233-238`；测试固化 `gc.rs:2966-2978`
- Verified behavior & impact: `verify_pending_tombstones` 对任意 key 都构造 `object_key_for_kid`（不用 `o.seg`）；segment chunk 的 legacy key 不存在 → HEAD 404 → `Some(true)` → 直接 tombstone，verify 保护对 segment 失效；一次误报即可删除健康 chunk 元数据（末引用时进而删整个 segment 对象）。
- Recommendation: `PendingVerify` 携带 `seg/seg_off`，segment 用 HEAD/Range GET 校验对应行；补"segment 存在时应 rejected"的单测（当前测试固化了错误语义）。
- Confidence: high
- Status: CONFIRMED

#### OR-21 [medium] GC 异步删除/verify 墓碑缺少对象版本复核，与 re-publish 存在窄窗口竞态
- Sources: CM-05, CM-13（MG-6）
- Dimensions: 代码
- Verified evidence: `gc.rs:858-871,898-935`（:924 仅检查 meta 状态）；`state.rs:893-915`（Tomb→Present）；`gc.rs:203-213,233-238`（verify 用派发时的 expected）
- Verified behavior & impact: 物理删除在锁外进行，结果应用时仅检查 meta 是否仍为 Tomb；若删除执行期间同 key re-publish（Tomb→Present），DELETE 落在新 PUT 之后 → 新对象被物理删除而状态 Present（"Present 但对象不存在"）。verify 异步完成后也不比较当前 xxh3/len 是否已变更。窄窗口、需真实并发注入验证。
- Recommendation: 删除携带版本/xxh3 并在应用前复核；verify 命中后在写锁内比较当前对象与验证目标一致才 tombstone。
- Confidence: medium（竞态需运行复现）
- Status: CONFIRMED

#### OR-22 [medium] WAL replay 重置 Temp t_store、tombstone at_ms 与 LRU t_access
- Sources: CM-06
- Dimensions: 代码
- Verified evidence: `snapshot.rs:180-224`（:212,:215）；`state.rs:786-793,830-831`；`docs/ops-runbook.md:120-122`；`snapshot.rs:2274+`（测试不断言时间戳）
- Verified behavior & impact: 重启回放把回放时间当作 t_store/t_access/at_ms → Temp TTL 重新起算、tombstone 宽限延长、LRU 顺序污染；文档已承认未修复。触发前提：每次 kvcat 重启且存在 WAL 增量。
- Recommendation: Delta/ObjMeta 携带原始时间戳，replay 恢复原值；至少补时间戳断言测试并文档化多次重启的语义。
- Confidence: high
- Status: CONFIRMED

#### OR-23 [medium] FFI `deadline_s` 可在 queue 锁内 panic + 全仓 `.lock().unwrap()` 中毒不可恢复
- Sources: CM-08, CM-09（MG-9）
- Dimensions: 代码
- Verified evidence: `lib.rs:3469,3484-3507`；`config.rs:399-401`；`lib.rs:3313-3355`（catch_unwind 仅包 job）；kvcat `state.rs:1392-1408` 等
- Verified behavior & impact: `Duration::from_secs_f64(1e300)`/`Instant` 加法溢出 panic 时持有 queue Mutex → 中毒，后续所有 `.unwrap()` 持续 panic（engine 与 kvcat 全部锁路径同模式）；dispatcher 的 catch_unwind 不重建锁。异常/恶意 Python 调用即可使引擎永久失效。`row_bytes=0` 仅在两侧配置均 0 的退化输入下成立（次要）。
- Recommendation: 入口 clamp `deadline_s`（复用 deadline_cap），`Duration::try_from_secs_f64`+`Instant::checked_add`；引入 parking_lot 或 `unwrap_or_else(|e| e.into_inner())` 恢复策略。
- Confidence: high
- Status: CONFIRMED

#### OR-24 [medium] 配置校验缺口：未知字段吸收、空 endpoints、NaN 浮点、kvcat 枚举未校验
- Sources: CM-11
- Dimensions: 代码
- Verified evidence: `engine/config.rs:303-305,414-419`；`http1.rs` `endpoint()`（`% endpoints.len()`，空 Vec 运行时 panic）；kvcat `config.rs:326-405`；`dwpd.rs:248-258`；`python/kvs3/config.py:86-95`
- Verified behavior & impact: engine config 无 `deny_unknown_fields`、endpoints/bucket 可空（Python 侧才拦截）；kvcat validate 不校验 write_meter_source/verify_max_queue/temp_bucket；Python `_get_float` 对 NaN 比较恒 false 可通过（NaN to_json 后 Rust serde 拒绝，表现为启动失败）。
- Recommendation: Rust 配置加 `deny_unknown_fields` + endpoint/bucket 非空；kvcat 校验所有枚举/上界；Python `_get_float` 加 `math.isfinite`。
- Confidence: high
- Status: CONFIRMED

#### OR-25 [medium] `Engine::start`/`close` 生命周期竞态与遗留状态
- Sources: CM-12
- Dimensions: 代码
- Verified evidence: `lib.rs:3723-3779`（:3724 load、:3762-3763 先设 slot_region/dispatcher、:3776 store）；`lib.rs:4309-4358`（close）；无 `impl Drop for Engine`；`lib.rs:1128`（await_rdma_releases 未被 close 调用）
- Verified behavior & impact: GIL 已释放（allow_threads）下 check-then-act 非原子 → 并发 start 可双 runtime/双 dispatcher；二次 start 静默忽略新 region；startup_probe=fail 失败时 slot_region/dispatcher 已残留；无 Drop 兜底，close 不等待 RDMA release 窗口。
- Recommendation: CAS 状态机（Starting/Started/Closed）保护；失败路径完整回滚；实现幂等 Drop；close 内先 `await_rdma_releases`。
- Confidence: high
- Status: CONFIRMED

#### OR-26 [medium] 基准结果与 HEAD 不一致，且存在测量污染
- Sources: EE-15
- Dimensions: 效率 / 工程
- Verified evidence: `benches/results/loopback-1797937931.json`（build 32b6a4e）、`profile-1797988695.json`/`profile-after.json`（91ca0ab）、`profile-1797989856.json`（adf7b34），HEAD=7def267；`benches/loopback_bench.py:100,116-117`；`mocks3/api.rs:299,306`；`benches/profile_segments.py:126,297`
- Verified behavior & impact: 全部结果非当前 HEAD；GET 数字（3.51/4.15 GiB/s、0.278ms）反映 mocks3 双重拷贝 + 0.2ms 轮询 + legacy JSON PUT（bench 未启用 segment/RDMA）；tier_lookup 用 FakeEngine（文件内 note 自认）。
- Recommendation: 以 HEAD 重建后重跑并把 build_id/config hash 作断言；提供 engine-only/segment/RDMA 场景；计时用完成回调而非 0.2ms 轮询。
- Confidence: high
- Status: CONFIRMED

#### OR-27 [medium] Python 调度热路径每键/每轮开销
- Sources: EE-10, EE-11（MG-11）
- Dimensions: 效率
- Verified evidence: `vllm_tier.py:320-390,460,531,578,580-581,665`；`metrics.py:208-211,226-228`；`lib.rs:3818-3835`；`presence.rs:520-526`；`request_state.py:78-90`
- Verified behavior & impact: 每键 metrics 标签 tuple 构造；`lookup_probe` 内 `is_tentative` 重复 presence 探测；prefix_info 缓存键 `(id,len)` 使 prefix 增长时 O(P) 全量重算（整请求 O(P²)）；`_count_inflight` 每次 submit/每条 completion O(J) 扫描。bench 数据显示 absent lookup 反而更慢（0.33→1.24µs/key）。量化基于仓库内（非 HEAD）bench。
- Recommendation: 预计算 label key 常量；`lookup_probe` 单次哈希合并；维护整型 inflight 计数；prefix_info 增量缓存。
- Confidence: high
- Status: CONFIRMED

#### OR-28 [medium] 镜像构建丢失源码 commit，`__build_id__` 必为 `unknown`
- Sources: EM-05
- Dimensions: 工程
- Verified evidence: `crates/kvs3-engine/build.rs:4-24`；`build-image.sh:167-180,189-194,225-240`；`Dockerfile:30,45-52,82-89`
- Verified behavior & impact: 构建上下文无 `.git`、builder 未装 git、无 KVS3_BUILD_ID build-arg；manifest/labels 均无 commit。镜像 wheel `__build_id__` 静态推导为 unknown，provenance 只能靠 built_at，`harness.native_build_status` 的 stale 判断失效。
- Recommendation: `build-image.sh` 传 `KVS3_BUILD_ID=$(git rev-parse HEAD)`（含脏标记），build.rs 优先读 env；commit 写入 wheel 元数据/manifest/labels/SHA256SUMS 并校验。
- Confidence: high（静态推导）/ 中（实际镜像值未构建验证）
- Status: CONFIRMED

#### OR-29 [medium] 工具链与构建工具未固定；maturin 构建未 `--locked`
- Sources: EM-06
- Dimensions: 工程
- Verified evidence: `Cargo.toml:10-13`（无 rust-version）；`ci.yml:12-13,16,27-28`；`Dockerfile:2,32-34,43,52`；`build-image.sh:11`
- Verified behavior & impact: CI 浮动 stable vs 镜像 1.98.0；rustup 安装脚本无校验和；maturin 浮动 `>=1,<2`；maturin build（Dockerfile:52）无 `--locked`（Cargo.lock 在 wheel 构建阶段仍可被解析更新）；actions 用 tag 引用。
- Recommendation: 提交 `rust-toolchain.toml`+MSRV；固定 maturin 精确版本与 actions SHA；maturin 加 `--locked`；rustup 校验和或 digest 固定 builder。
- Confidence: high
- Status: CONFIRMED

#### OR-30 [medium] 发布合规与版本治理不足；过期预构建 wheel 可绕过校验
- Sources: EM-07
- Dimensions: 工程
- Verified evidence: 无 LICENSE/CHANGELOG/SECURITY（ls 确认）；`Cargo.toml:13` 声明 Apache-2.0；版本 5 处分散；本地 `dist/kvs3-0.1.0-...whl` METADATA 实测 `Requires-Python: >=3.10` vs pyproject `>=3.12`；`verify_wheel.py:18-46` 不查 Requires-Python/build_id；`build-image.sh:129-139` `--prebuilt` 接受任意 `dist/kvs3-*.whl`
- Verified behavior & impact: `--prebuilt` 路径可装入来源/约束漂移的 wheel；版本升级易漏改。
- Recommendation: 补 LICENSE/CHANGELOG/SECURITY 与 pyproject license 字段；单点版本生成或一致性测试；verify_wheel 校验 Requires-Python 与 build_id；过期 wheel 默认拒绝。
- Confidence: high
- Status: CONFIRMED

#### OR-31 [medium] "100% 覆盖率"仅统计 Python unit + FakeEngine
- Sources: EM-08
- Dimensions: 工程
- Verified evidence: `ci.yml:40`；`tests/conftest.py:328-342`；`dev-docs/kvs3-dev-plan.md:1755-1757`
- Verified behavior & impact: contract/engine/e2e 不进覆盖率；Rust 无覆盖率门禁（计划要求 Python 与 crates/ ≥80% 行覆盖），segment/durability/WAL/RDMA 等 Rust 路径无覆盖率回退保护。
- Recommendation: CI 增加 `cargo llvm-cov` 阈值；合并 Python 各层覆盖率报告；命名上明确"Python unit-only 100%"。
- Confidence: high
- Status: CONFIRMED

#### OR-32 [medium] 文档声称的真机/benchmark 验证在仓库内不可追溯
- Sources: EM-09
- Dimensions: 工程
- Verified evidence: `README.md:44-46`；`docs/install-deploy.md:3-5,39,288`；`.gitignore:9`；`benches/run_g0.sh:5-12`；`tests/real/test_real_components.py:36-50`
- Verified behavior & impact: 仓库无原始测试报告/benchmark 证据（现有 4 个结果文件 build_id 均非 HEAD）；发布评审者无法复现或核验"已测试"声明。
- Recommendation: 提交脱敏结果摘要与原始证据（commit/镜像 digest/版本/命令/指标）到 `docs/reports/`，文档引用具体文件；nightly 真机结果作为发布记录。
- Confidence: high
- Status: CONFIRMED

#### OR-33 [medium] 数据/控制面仅明文 HTTP，`ObjectStore` 不可替换、`put_conditional` 默认无条件写
- Sources: EM-10, ARC-11（MG-12；ARC-11 的条件写/抽象点独立在此强调）
- Dimensions: 架构 / 工程
- Verified evidence: `docs/install-deploy.md:41,284`；`README.md:48-61,114`；`deploy/kvcat/kvcat.toml:2-5`（模板注释仅"建议防火墙"，非强制）；`api.rs:23-24,88-93`（healthz/metrics 无鉴权）；`engine/config.rs:414-419`；`http1.rs:27,1207`；`s3/mod.rs:190-227`（:210-213 默认忽略 if_match）；`lib.rs:1721-1730`
- Verified behavior & impact: Bearer/SigV4/对象元数据明文传输，跨主机/多租户网络可被窃听篡改；模板对多机监听 0.0.0.0 只给注释建议；`put_conditional` trait 默认实现无条件 PUT——未来新增未覆写该方法的 store 会让 epoch CAS 静默退化为覆盖写（fencing 失效）。
- Recommendation: runbook 硬性网络隔离 + TLS 终止/mTLS 示例；metrics/healthz 限监听或可选 token；`put_conditional` 默认返回 StoreError 而非无条件写；数据面能力收进 trait/独立 DataPlaneStore。
- Confidence: high
- Status: CONFIRMED

#### OR-34 [medium] systemd 服务与容器均以 root 运行，无沙箱加固
- Sources: EM-11
- Dimensions: 工程
- Verified evidence: `deploy/kvcat/kvcat.service:7-12`；`deploy/rustfs/rustfs.service:6-11`；`Dockerfile:73,122`；`deploy/docker/README.md:58`
- Verified behavior & impact: 无 `User=/NoNewPrivileges/ProtectSystem/PrivateTmp` 等；vLLM 容器 root 运行（自认"matches upstream"）；进程被利用即宿主/容器 root + 全部挂载凭据。
- Recommendation: 专用系统用户 + systemd 沙箱指令；容器提供非 root 选项与只读挂载。
- Confidence: high
- Status: CONFIRMED

#### OR-35 [medium] 文档引用的中继/启停脚本与 `KVS3_RELAY_*` 不在仓库
- Sources: EM-12
- Dimensions: 工程
- Verified evidence: `docs/install-deploy.md:350,357-358,410,423,436,440`；`docs/config-reference.md:392`；grep/find 确认零实现
- Verified behavior & impact: 按文档排障（"空闲 10s verify_fail/tombstone"）拿不到修复版脚本，事故结论不可验证，存在"看似已修复实际未部署"风险。
- Recommendation: 脚本纳入仓库或标注环境自备 + 版本哈希；移除无实现的 env 表项；CI 加文档引用存在性检查。
- Confidence: high
- Status: CONFIRMED

#### OR-36 [medium] Docker 构建无 CI；`.dockerignore` 对实际构建无效；runtime 不校验产物哈希
- Sources: EM-13
- Dimensions: 工程
- Verified evidence: `ci.yml:8-48`（无 docker 任务）；`build-image.sh:167-180`（未复制 .dockerignore）；`Dockerfile:46-47,62-63,75,96`
- Verified behavior & impact: 镜像脚本/模板改动只能人工构建时暴露；直接按 Dockerfile 构建因缺 `src/`/`artifacts/` 失败；镜像内产物完整性依赖外部脚本，安装前无 `sha256sum -c`。
- Recommendation: nightly 至少跑一次 `build-image.sh --dry-run` + `--prebuilt` runtime 构建/smoke；上下文复制 `.dockerignore`；Dockerfile 安装前校验 SHA256SUMS。
- Confidence: high
- Status: CONFIRMED

#### OR-37 [medium] segment GET 的 MAC 校验在空 `mac` 时 fail-open，与 legacy fail-closed 不一致
- Sources: ARC-09
- Dimensions: 代码 / 架构
- Verified evidence: `get.rs:1040-1048`；`http1.rs:718-733`；`verify.rs:78-88`
- Verified behavior & impact: 配置 `mac_key` 时 segment 行仅 `!row.mac.is_empty()` 才校验——先写 segment 后开 MAC、或迁移丢字段时，legacy 拒读而 segment 静默接受，破坏统一完整性边界。
- Recommendation: `mac_key` 存在时 segment 空 mac 按 FAIL_CORRUPT 处理（与 legacy 对齐）；迁移期显式兼容开关 + 补测试。
- Confidence: high
- Status: CONFIRMED

#### OR-38 [medium] temp_bucket / meta bucket / bucket 跨进程配置无握手校验
- Sources: ARC-10
- Dimensions: 架构
- Verified evidence: `engine/config.rs:143-155,390-396`；`lib.rs:852-859`；`python/kvs3/config.py:601-623`；kvcat `config.rs:126-133`；`state.rs:2103-2206`；`api.rs:230-249`
- Verified behavior & impact: 两侧 temp_bucket 各自路由（PUT 写 A 桶、TTL/GC/verify 在 B 桶 → 孤儿泄漏或 404 误 tombstone）；register/heartbeat 不携带 bucket/temp_bucket/catalog_meta_bucket，错配零提示（叠加 OR-12 后 bucket 校验也是死代码）。
- Recommendation: register/heartbeat 上报三桶配置并 409 mismatch；`kvs3.tools.lint` 增加跨文件 preflight。
- Confidence: high
- Status: CONFIRMED

#### OR-39 [medium] state/WAL/协议无 schema 版本与降级护栏
- Sources: ARC-08
- Dimensions: 架构
- Verified evidence: `snapshot.rs:117-132,138-145`；`state.rs:148-159`；`snapfmt.rs:14`；`api.rs:21-39`
- Verified behavior & impact: 旧版本 serde 忽略新字段并可在下次 persist 以无 `seg/durability` 的 state 覆盖（叠加 OR-11 的 1h 清扫 → segment 索引永久丢失）；HTTP 协议无版本/能力协商。
- Recommendation: state/WAL/snapshot 加 `format_version`，读到更高版本 fail-closed 不写回；register/heartbeat 响应带能力字段并记录兼容矩阵。
- Confidence: high
- Status: CONFIRMED

#### OR-40 [medium] instance 级读写开关仅内存，kvcat 重启/实例重启后默认重新开放
- Sources: ARC-07
- Dimensions: 架构
- Verified evidence: `state.rs:2209-2219,1282,1336,2127-2135`；`snapshot.rs:117-132`（ns 级 read/write_enabled 有持久化 :129-130，instance 级无）；`compat.py:193-202`
- Verified behavior & impact: admin flags 关闭某实例后 kvcat 重启即丢失；实例 ID 缺省 `hostname:pid:dp_rank`，vLLM 重启换 pid 后旧标记自然失效。
- Recommendation: 按稳定 `engine_id` 持久化 instance flags；新实例默认策略可配置（fail-closed 或保留期）。
- Confidence: high
- Status: CONFIRMED

#### OR-41 [medium] mocks3 未实现 multipart/If-Match，键名校验过宽
- Sources: ARC-12
- Dimensions: 工程 / 代码
- Verified evidence: `crates/kvs3-mocks3/src/api.rs:44-68`；`rustfs_rules.rs:2-13`；`http1.rs:1845+`（客户端侧 multipart 存在）
- Verified behavior & impact: RDMA PUT 的 multipart 三阶段/Abort、epoch 条件写 412 路径无法在 tier-1 回归；键名边界 bug 可能只在真实 RustFS 暴露。
- Recommendation: mocks3 实现最小 multipart/If-Match/更严键名规则；RDMA PUT 控制流测试放 mocks3 集成层。
- Confidence: high
- Status: CONFIRMED

#### OR-42 [medium] 多租户 gateway 仅库函数；`tenant` 未被消费；文档字段名漂移
- Sources: ARC-13
- Dimensions: 架构
- Verified evidence: `gateway/plugin.py:53-95`；`request_state.py:157`（tenant 解析，policies/metrics 零消费）；`docs/config-reference.md:417`、`docs/migration-r3.md:63`（写 `gateway_sig`）vs `hints.py:10`（字段为 `sig`）；deploy/ 无 gateway 文件
- Verified behavior & impact: 直连部署下 tenant 隔离无代码保证；文档字段漂移误导网关实现。
- Recommendation: 提供可运行 gateway 集成示例或把租户下沉到 namespace 生成；tenant 进指标/审计或删除；统一字段名。
- Confidence: high
- Status: CONFIRMED

### 1.3 低严重度（8 条）

#### OR-43 [low] 命名空间回收遗留 WAL；legacy 发现条件偏窄
- Sources: CM-14
- Dimensions: 代码
- Verified evidence: `gc.rs:284-326`（:320-323 仅删 snap/state）；`state.rs:1713-1721`；`snapshot.rs:960-989`
- Verified behavior & impact: 回收后 meta 桶残留孤儿 WAL 对象；新旧布局并存时 legacy ns 不会被加载（互斥回退而非合并）。
- Recommendation: 回收复用 `cleanup_wal_objects`；legacy 列表与分区列表合并去重。
- Confidence: high
- Status: CONFIRMED

#### OR-44 [low] 签名 hint 无 nonce 重放保护、digest 未绑定请求；`all` 模式无效 hint 仍取客户端 max_off
- Sources: CM-15
- Dimensions: 代码
- Verified evidence: `hints.py:46-78`；`request_state.py:119-120,148-153`
- Verified behavior & impact: 300s 窗口内截获的 hint 可重放影响 class/durability/persist/max_offload；`all` 模式 invalid 不置 rejected，客户端 max_offload_tokens 仍生效。
- Recommendation: 引擎侧校验请求摘要 + nonce 去重；invalid 时置 rejected 并忽略客户端 max_off。
- Confidence: medium
- Status: CONFIRMED

#### OR-45 [low] SigV4 解析器按字节下标切 `&str`，非 ASCII 输入可 panic
- Sources: CM-16（严重度 low/medium→low）
- Dimensions: 代码
- Verified evidence: `sigv4.rs:52-70`（`&s[8..9]`、`s[a..b]`）；`:188-204`（`&s[i+1..i+3]`）
- Verified behavior & impact: 库内确定 panic；远程可达性受 `HeaderValue::to_str`/URI 解析 ASCII 约束（UNVERIFIED），主要风险在测试与未来调用方。
- Recommendation: 先 `is_ascii()` 校验或全程按字节解析；补恶意 UTF-8 单测。
- Confidence: high（库内）/ low（远程）
- Status: CONFIRMED

#### OR-46 [low] 文档/注释与实现漂移：WAL 命名与槽位"校验后才写"断言
- Sources: CM-17, ARC-14（MG-10）
- Dimensions: 工程 / 代码
- Verified evidence: `docs/architecture.md:19-26,192`；`docs/config-reference.md:343,365`；`docs/ops-runbook.md:76-85`；`get.rs:518-519`；`http1.rs:960-986`（:969 先写 dst、:985 才校验）；`snapshot.rs:45-56,397`
- Verified behavior & impact: 运维按文档找 `wal-latest.zst` 会找错对象、误判 RPO；"槽位在失败时保持原值"的错误认知影响异常恢复设计。
- Recommendation: 同步四份文档为 `wal/{state_id}-{first}-{last}.zst` 与"头部校验后流式写入、xxh3/MAC 失败则 job 失败（槽位可能已被覆盖）"；文档路径纳入契约测试。
- Confidence: high
- Status: CONFIRMED

#### OR-47 [low] HTTP/PUT 每对象多层 BTreeMap/路径/签名分配；segment 行级 MAC 用分配版
- Sources: EE-16
- Dimensions: 效率
- Verified evidence: `put.rs:841-857`；`http1.rs:2045-2053,1553-1578,467-478,602-613,1708-1720,988,1183`；`sigv4.rs:354-360,495-505`；`get.rs:1043`；`xxh3.rs:39-56`
- Verified behavior & impact: legacy PUT 每对象估 60+ 次小分配 + 2 次 header map；GET 约 14 次；同路径编码两次；小 row/高 QPS 下放大 CPU。
- Recommendation: 引擎直构 lowercase `x-amz-meta-*`；签名复用 encoded path；删无用 `IntoResponse.xxh3`；segment MAC 改 `*_into` 栈缓冲。
- Confidence: high
- Status: CONFIRMED

#### OR-48 [low] dispatcher 每轮 O(n) 过期重建；kvcat heartbeat O(N²) shares
- Sources: EE-17
- Dimensions: 效率
- Verified evidence: `lib.rs:2331-2355,3224-3266,3470,2615-2626,3106,3273`；`state.rs:2127-2193`
- Verified behavior & impact: 队列满 1024 时每轮全量重建 Vec + 线性扫描 + `remove(i)` 平移；N 实例每秒 N×O(N) shares 重算且全局写锁串行。
- Recommendation: `retain` 原地过期；读队列按 priority 堆；shares 只在需求/实例集变化或固定节拍重算。
- Confidence: high
- Status: CONFIRMED

#### OR-49 [low] 缺依赖漏洞/许可证扫描、SBOM 与更新策略
- Sources: EM-14
- Dimensions: 工程
- Verified evidence: `.github/` 仅 `workflows/ci.yml`；无 dependabot/renovate/deny.toml/cargo-audit/pip-audit/SBOM/SECURITY；`Cargo.lock` 为 v4 但无审计
- Verified behavior & impact: CVE/许可证变化无门禁；发布无 SBOM。
- Recommendation: cargo-deny/pip-audit 定时任务；Dependabot；镜像构建产出 SBOM；SECURITY 文件。
- Confidence: high
- Status: CONFIRMED

#### OR-50 [low] 超大单体文件与 crate 级 dead_code 豁免、重复 helper
- Sources: CM-19（PARTIAL：allow(dead_code) 为 3 个 crate 根而非 4 个；snapshot.rs 1179、state.rs 2478）
- Dimensions: 代码
- Verified evidence: `lib.rs:1,4375,11710`（测试 63%）；`gc.rs:1027/2998`；`snapshot.rs:1179/3074`；`state.rs:2478/3687`；`http1.rs:2241/4002`；`constant_time_eq` sigv4.rs:695 与 kvcat api.rs:46；URL 解析 sigv4.rs:677 与 http1.rs:1203
- Verified behavior & impact: 编译/审阅成本高；`allow(dead_code)` 掩盖废弃分支；重复 helper 行为漂移风险。
- Recommendation: 拆分 engine lib.rs、测试外移；局部化 dead_code 豁免；合并公共 helper。
- Confidence: high
- Status: PARTIAL（见 §2 CM-19 修正点）

## 2. 事实核查统计、更正与驳回

- **逐条覆盖**：EM 14 + EE 17 + CM 19 + ARC 14 = 64 条；63 CONFIRMED、1 PARTIAL（CM-19）、0 REJECTED、0 整条 UNVERIFIED。
- **跨报告合并**：12 组（MG-1..MG-12），涉及 IAM/架构布局、CI、契约测试、kvcat API 信任边界、segment verify、GC 竞态、kvcat 单片 state、锁内开销、FFI/Mutex 中毒、文档漂移、Python 热路径、明文 HTTP。
- **严重度调整**：EE-05 high→medium（OR-17，常数因子/未实测竞争）；CM-16 low/medium→low（OR-45，远程可达性受 ASCII 约束）。
- **影响/表述收窄**：CM-02（OR-02）在最小权限 IAM 下物理删除受资源约束，但跨 namespace 及更宽 IAM 下成立；EE-13（OR-18）的放大取决于真实 RustFS/代理忽略 Range（UNVERIFIED）；CM-08 的 `row_bytes=0` 为退化输入（deadline panic 主向量不受影响）。
- **行号与数字更正**：EE-04 入队/access 行号、EE-03 启动 reconcile 行号、CM-19 文件行号与 dead_code 豁免数量（3 个 crate 根）、EM-04/EM-03 行号偏差、EE 报告优势 3 的微基准数字（应以 profile JSON 的 `ffi_packed_batch_us=50.4` / `legacy_single_key_2048_us=392.6` 为准）——全部已体现在 OR 条目与 FACTS_R4 §5，结论方向不变。
- **驳回/待验证**：无整条 REJECTED。仅需运行/外部环境验证的事项见第 3 节；这些不改变已确认的静态事实。

## 3. 仅能运行 / 外部验证的事项

- 完整 GitHub CI 在真实干净 runner 上的逐步结果（numpy 是否预装、失败点顺序）——`cargo test` 不产出 bin 已被最小实验证实，但整条 CI 未跑。
- 1M/75万/22M 规模下快照重建、`from_ns` 克隆、state-latest 64MiB 阈值、reconcile/GC 的实测耗时与内存（`KVS3_PROFILE_N ... profile_` 未执行）。
- 真实 vLLM 0.35.0 兼容性（`compat.py` 属性探测、`drain_jobs` 调用时机、50ms 合并 liveness）与 mock↔real 完整 API/ABI 差异。
- 真实 RustFS 1.0.7/1.1.0：IAM 对 `seg/*`/meta Delete/`_epoch.json` 的实际拒绝行为、Range 206/200 行为（OR-18 触发面）、If-Match ETag 语义、multipart 与连接复用。
- NIXL/UCX RDMA：metadata 大小、decline/uncertain/deferred release 实际开销。
- CM-16 panic 的远程可达性（http::Uri/HeaderValue 对非 ASCII 的拒绝行为；建议 fuzz）。
- CM-03/CM-05/CM-13 竞态与 OR-22 重启漂移的并发/故障注入复现频率。
- 以 HEAD 重建 `_native`/mocks3 后重跑 benchmark（现有结果全部不可用）。
- 多实例（N≥100）下 heartbeat/delta/report 的 kvcat CPU 与锁等待压测。

## 4. 归档与关联

本目录 `dev-docs/review_r4/`：

- `REVIEW_REPORT_R4.md` — 本报告：成熟度评分、已落实的 50 条合并条目、优先级与验证边界。
- `FACTS_R4.md` — @oracle 完整事实核查报告：64 条逐条判定、12 个去重组、更正与外部验证清单。
- `raw/engineering.md` — 工程成熟度独立评审原始报告（14 条）。
- `raw/efficiency.md` — 执行效率独立评审原始报告（17 条）。
- `raw/code.md` — 代码成熟度独立评审原始报告（19 条）。
- `raw/architecture.md` — 架构成熟度独立评审原始报告（14 条）。

关联前序材料：`dev-docs/review/`、`dev-docs/review_r2/`、`dev-docs/R3_REMEDIATION_2026-12-22.md`、`dev-docs/R3_PROFILE_2026-12-23.md`、`dev-docs/R3_RESIDUAL_EVALUATION_2026-12-23.md`。本次评审不修改代码、部署模板或既有文档。
