# 工程成熟度（Engineering Maturity）独立评审报告

- Repo：`/home/alex/Projects/KVS3`
- HEAD：`7def267`（main，2026-12-23 16:54:22 +0800）
- 日期：2026-12-25
- 方法与局限：只读静态审查源码、CI、部署模板、脚本、文档与配置；未运行 `cargo build/test` 或完整 pytest。仅执行轻量命令：`bash -n` 检查全部 `.sh`、Python AST/JSON/YAML 解析、读取本地 `.coverage` 的 sqlite 文件索引，以及 `/tmp/opencode` 下一个零依赖最小 crate 的 `cargo test -q --offline` 以确认 Cargo 产物行为。未读取 `dev-docs/review/`、`dev-docs/review_r2/`、`dev-docs/R3_*` 作为依据。本地 `target/`、`dist/` 等被忽略产物仅作为旁证，不当作已提交内容。

## 0. 成熟度评分

**3 / 5** — 代码、部署模板和文档的工程化程度较高，Rust/Python 测试数量与针对性也不错；但实际 GitHub CI 在干净 checkout 上不能稳定跑通（缺少测试二进制和未声明的 numpy 依赖），存在两套相互不一致的 CI 定义，工具链/构建工具未固定版本，发布与供应链治理（LICENSE、扫描、可追溯 provenance、真实环境验证）缺失，尚不具备可审计的发布成熟度。

| 子领域 | 分数 | 依据 |
|---|---:|---|
| 构建与可复现性 | 3/5 | `Cargo.lock` 已提交、基础镜像使用 digest、`--locked` 用于 kvcat/mocks3；但无 `rust-toolchain.toml`/MSRV，CI 使用 floating `stable`，maturin/rustup 未固定版本，Docker 构建丢失 git commit（EM-05/06） |
| CI 门禁 | 2/5 | `.github/workflows/ci.yml` 实际未运行 ruff/mypy，缺少 mocks3/kvcat 二进制与 numpy（EM-01/02/03）；`ci/pipeline.yml` 与 GitHub 定义漂移且无 runner 触发 |
| 测试体系 | 3/5 | 367 个 Rust 测试（含 segment/WAL/GC/epoch 专项）及 135 unit/18 contract/12 engine/6 e2e；但 mock_vllm 契约自证、real 测试默认 skip 且不进 CI、100% 覆盖率仅统计 Python 单测 |
| 发布/变更/运维 | 2/5 | `ops-runbook`、`migration-r3`、`install-deploy` 内容详实；但无 LICENSE/CHANGELOG/SECURITY、版本多处硬编码、真实环境与 benchmark 结论不可追溯、文档引用未随仓库交付的脚本 |
| 安全与供应链 | 2/5 | 凭据 0600/属主校验、IAM 无 `s3:prefix`、基础镜像 digest 固定；但数据/控制面仅明文 HTTP、systemd/容器以 root 运行且无加固、无漏洞扫描/SBOM |
| 仓库卫生与可维护流程 | 3/5 | `.gitignore` 覆盖产物、脚本通过 `bash -n`、部署契约测试校验模板；但 `.dockerignore` 实际不参与构建、存在过期 `dist` wheel、固定 `/tmp/opencode` 测试路径 |

## 1. Claims index（供事实核查）

| ID | Severity | Title | Primary evidence (file:line) | Confidence |
|---|---|---|---|---|
| EM-01 | high | 干净 checkout 上 CI 缺少 mocks3/kvcat 测试二进制 | `.github/workflows/ci.yml:24,44`; `tests/support/harness.py:19-21,147,215`; `ci/pipeline.yml:13,18-19` | high |
| EM-02 | high | Python 测试依赖 numpy 未声明，CI 安装命令遗漏 | `.github/workflows/ci.yml:27,40`; `tests/unit/test_mock_vllm_contract.py:9`; `pyproject.toml:1-13` | high |
| EM-03 | high | 两套 CI 定义漂移；ruff/mypy 实际不在 GitHub 门禁 | `.github/workflows/ci.yml:19-47`; `ci/pipeline.yml:1-40`; `pyproject.toml:1-13` | high |
| EM-04 | high | mock_vllm 契约测试是自证；真实 vLLM 契约无 CI 门禁且 skip 即退出成功 | `tests/unit/test_mock_vllm_contract.py:1,14-18`; `tests/conftest.py:11,31-35`; `tests/real/test_real_components.py:36-50,180-311`; `tests/env/tier3_real.sh:45-47` | high |
| EM-05 | medium | 镜像构建丢失源代码 commit，`__build_id__` 退化为 `unknown`，provenance 无 commit | `crates/kvs3-engine/build.rs:4-24`; `deploy/docker/build-image.sh:167-180,225-240`; `deploy/docker/Dockerfile:45-52,82-89` | high |
| EM-06 | medium | Rust/构建工具链未固定，CI 与镜像编译器不同，maturin 构建未 `--locked` | `Cargo.toml:10-13`; `.github/workflows/ci.yml:12-13,27-28`; `deploy/docker/Dockerfile:1-6,32-44,50-52`; `pyproject.toml:2` | high |
| EM-07 | medium | 发布合规与版本治理缺失；过期预构建 wheel 可绕过校验 | `Cargo.toml:13`; `pyproject.toml:5-9`; `deploy/docker/scripts/verify_wheel.py:18-46`; `deploy/docker/build-image.sh:129-139,210`（本地 `dist` wheel METADATA 为 `Requires-Python: >=3.10`） | high |
| EM-08 | medium | 100% 覆盖率仅限 Python unit + FakeEngine，Rust 覆盖率无门禁 | `.github/workflows/ci.yml:40`; `tests/conftest.py:328-342`; `dev-docs/kvs3-dev-plan.md:1755` | high |
| EM-09 | medium | 文档声称的真实 vLLM/RustFS/benchmark 验证在仓库内不可追溯 | `README.md:44-46`; `docs/install-deploy.md:4,39,288`; `.gitignore:9`; `tests/real/test_real_components.py:36-50` | high |
| EM-10 | medium | 数据/控制面仅明文 HTTP，Bearer/SigV4 明文传输，healthz/metrics 无鉴权 | `README.md:48-61,114`; `deploy/kvcat/kvcat.toml:2-5`; `docs/install-deploy.md:41,284`; `crates/kvs3-kvcat/src/api.rs:23-24` | high |
| EM-11 | medium | systemd 服务与容器均以 root 运行，缺少最小权限与沙箱加固 | `deploy/kvcat/kvcat.service:7-12`; `deploy/rustfs/rustfs.service:6-11`; `deploy/docker/Dockerfile:73,122`; `deploy/docker/README.md:58` | high |
| EM-12 | medium | 文档引用的中继/启停脚本与 `KVS3_RELAY_*` 不在仓库中，无法按文档复现 | `docs/install-deploy.md:350,357-358,410,423,436,440`; `docs/config-reference.md:392` | high |
| EM-13 | medium | Docker 构建无 CI；`.dockerignore` 不参与实际构建；运行阶段不校验 `SHA256SUMS`；Dockerfile 不能直接构建 | `.github/workflows/ci.yml:8-47`; `deploy/docker/build-image.sh:164-180,241`; `deploy/docker/Dockerfile:46-47,75-105` | high |
| EM-14 | low | 缺少依赖漏洞/许可证扫描、SBOM 与更新策略 | 仓库无 `dependabot.yml`/`deny.toml`/审计脚本；`.github/` 仅 `workflows/ci.yml` | high |

## 2. 主要成熟度优势（带证据）

1. **镜像构建主路径的安全基线较扎实**：基础镜像默认使用 digest 固定（`deploy/docker/Dockerfile:1`，`build-image.sh:9,120-124`），仅在固定 base 内编译，runtime 只复制产物；`build-image.sh:189-205` 校验导出 wheel，`verify_wheel.py:23-46` 对缺文件、`__pycache__`、版本目录 fail-closed；默认保存 tar、sha256 与 manifest（`build-image.sh:278-314`）。
2. **Cargo 依赖锁定与工作区治理基础好**：`Cargo.lock` 已跟踪（lock version 4），依赖集中声明（`Cargo.toml:15-39`），`Cargo.toml` 使用 workspace version/edition/license；`pyo3` 采用 abi3-py312（`Cargo.toml:38`），kvcat/mocks3 镜像构建使用 `--locked`（`Dockerfile:50`）。
3. **Rust/集成测试有针对性**：共检出 367 个 `#[test]`/`#[tokio::test]`；segment packing 有边界/合并/回退/校验失败测试（`crates/kvs3-engine/src/lib.rs:9986-10833`），kvcat WAL 分段/损坏/压缩/重放测试（`crates/kvs3-kvcat/src/snapshot.rs:1884-2963`），GC segment 引用计数与重试（`gc.rs:2858-2989`），epoch 持久化与单调性（`state.rs:3226-3244`）。
4. **部署模板有回归契约与独立 IAM 验证**：`tests/contract/test_deploy_contract.py` 6 项测试直接解析实际 `kvcat.toml`、`bucket-init.sh`、vLLM 模板与 IAM JSON；`tests/mocks3/test_mocks3.py:93,209` 基于真实模板做 IAM 权限矩阵与独立 SigV4 验证。
5. **文档与配置校验体系较完整**：`docs/config-reference.md` 给出字段默认值与约束（如 `write_policy` 154-175、`rdma` 177-203）、迁移顺序（`docs/migration-r3.md:20-59`）与运维 runbook（`docs/ops-runbook.md:1-140`）；`docs/install-deploy.md:404-440` 含升级/回滚/故障表；配置工具覆盖 22 个测试（`tests/unit/test_configure.py`）。
6. **凭据文件权限有代码级强制校验**：Python 端校验 0600 与属主/euid（`python/kvs3/config.py:730-746`），Rust 端校验 `catalog_token_file` 与 `mac_key_file` 0600（`crates/kvs3-engine/src/lib.rs:1835-1857`），kvcat token 校验（`crates/kvs3-kvcat/src/config.rs:416-417`）。
7. **脚本基础健壮性合格**：所有跟踪的 `.sh` 均通过 `bash -n`；`build-image.sh`/`bucket-init.sh`/`tier1.sh`/`tier3_real.sh` 使用 `set -euo pipefail`，`bucket-init.sh:47-48` 有 tmp trap，`tier1.sh:15` 有 pid 存活检查；`.gitignore` 覆盖 `target/`、`dist/`、`*.so`、`*.whl`、`.coverage`、`benches/results/`。

## 3. 发现清单（按严重度排序）

### EM-01 [high] 干净 checkout 上 CI 缺少 mocks3/kvcat 测试二进制，集成测试步骤不可运行
- Evidence: `.github/workflows/ci.yml:24` 只运行 `cargo test --workspace`，`:28` 只构建 engine wheel，`:44` 直接运行 `pytest tests/contract tests/engine tests/e2e tests/mocks3`；但 `tests/support/harness.py:19-21` 默认从 `target/debug/mocks3`、`target/debug/kvcat` 启动进程（`:147`、`:215`），`tests/engine/test_engine.py:29` 与 `tests/e2e/test_e2e_mock_vllm.py:16-17` 均依赖这两个二进制。`ci/pipeline.yml:13,18-19` 同样未构建它们。
- 验证：在 `/tmp/opencode` 新建仅含 `src/main.rs` 的零依赖 crate，执行 `cargo test -q --offline` 后只产生 `target/debug/deps/ct-<hash>`，没有 `target/debug/ct`。本仓库本地存在 `target/debug/kvcat`/`mocks3` 是历史构建产物，会掩盖该问题。
- Impact: 新 runner/新开发者按 CI 执行，`tests/engine`、`tests/e2e`、`tests/mocks3` 会因 `FileNotFoundError`/等待服务超时而失败；若 runner 恰好残留旧二进制，则测试的是不可复现的旧产物。
- Recommendation: 在 CI 的 pytest 步骤前显式执行 `cargo build -p kvs3-mocks3 -p kvs3-kvcat`（或统一使用 release 路径并设置 `KVS3_BIN_DIR`）；让 harness 在二进制缺失时立即给出可操作错误，避免，并在 CI 中将其作为前置条件。
- Confidence: high

### EM-02 [high] Python 测试依赖 numpy 未声明，CI 安装命令遗漏
- Evidence: `.github/workflows/ci.yml:27` 只安装 `maturin pytest pytest-cov`；但 `tests/unit/test_mock_vllm_contract.py:9` 直接 `import numpy as np`，`tests/mock_vllm/vllm/v1/kv_offload/tiering/base.py:8-11` 也把 numpy 作为可选硬依赖分支；`pyproject.toml:5-13` 没有任何 `[project.optional-dependencies]`/测试依赖声明，README 的构建步骤（`README.md:38-40`）同样未装 numpy。CI 在 `:40` 先执行 `pytest tests/unit`。
- Impact: 若 GitHub `setup-python` 3.12 runner 未预装 numpy（默认不保证），unit 收集阶段即 `ModuleNotFoundError`，100% 覆盖率门禁失败；即使某 runner 碰巧预装，构建结果依赖 runner 镜像历史状态，违反可复现性。
- Recommendation: 在 `pyproject.toml` 增加 `[project.optional-dependencies].test`（固定 pytest/pytest-cov/numpy 版本或约束文件），CI 使用 `pip install -e '.[test]'`；对 numpy 在 mock 与测试中使用同一约束。
- Confidence: high

### EM-03 [high] 两套 CI 定义漂移，ruff/mypy 质量门禁实际缺失
- Evidence: `ci/pipeline.yml:1-3` 声称镜像 GitHub Actions，但 `:9-10` 的 `ruff check python/kvs3`、`mypy python/kvs3` 在 `.github/workflows/ci.yml:19-47` 中完全没有；`pyproject.toml` 也没有 ruff/mypy 配置或依赖安装步骤；`ci/pipeline.yml` 仅定义 `stages`（`:4-8`）与脚本，没有触发条件、runner 标签或工具安装，PR 阶段还不跑 `tests/e2e`（`:16-19`），实际 GitHub workflow 在每次 push/PR 都跑 e2e（`:41-44`）。发布阶段 `ci/pipeline.yml:35-40` 也未执行 wheel 构建/容器产物。
- Impact: 静态检查和类型检查只存在于未执行的 YAML 文本中，实际合并门禁没有 ruff/mypy；两套定义测试分层不一致，后续维护者无法判断哪套是权威，CI 行为随文件漂移。
- Recommendation: 以 `.github/workflows/ci.yml` 为单一来源；若保留 `ci/pipeline.yml`，补齐 runner/安装/触发并生成一致性检查，否则删除或明确标注归档；在 GitHub 中安装 ruff/mypy 并配置最少规则集。
- Confidence: high

### EM-04 [high] mock_vllm 契约测试自证，真实 vLLM 兼容性不在 CI 门禁
- Evidence: `tests/unit/test_mock_vllm_contract.py:1` 声称 “TS-1: mock_vllm must match real vLLM 0.35 object/signature contracts”，但 `tests/conftest.py:11` 始终把 `tests/mock_vllm` 放到 `sys.path` 最前，`:31-35` 导入的 `vllm` 即 mock 自身；`:14-18` 导入的 `TieringOffloadingSpec` 等也是同一 mock。真实测试只有 `tests/real/test_real_components.py` 的 4 个用例（`:180-311`），未设置 `KVS3_REAL_VLLM` 时 `pytest.skip`（`:36-39`），且 `tests/env/tier3_real.sh:45-47` 默认运行后返回 0；`.github/workflows/ci.yml` 没有 `tests/real` 任务。
- Impact: mock 与真实 vLLM 0.35 的签名/字段一旦漂移，自证测试仍然通过；真实兼容性只能依赖人工带回的现场结果，回归风险集中在 connector 入口、`ReqContext`/`TransferJob`/`OffloadingConnectorStats` 等关键 ABI/API 面。
- Recommendation: 增加 CPU-only、固定 `vllm==0.35.0` wheel 的签名/属性契约测试（不需要 GPU），或自动从固定版本导出接口快照并与之比对；`tier3_real.sh` 在 skip 时输出 `SKIPPED` 数量并让发布流程显式要求非零真实用例通过。
- Confidence: high

### EM-05 [medium] 镜像构建丢失 commit，`__build_id__` 为 `unknown`，产物 provenance 不可追溯
- Evidence: `crates/kvs3-engine/build.rs:4-24` 通过 `git rev-parse --short HEAD` 生成 `KVS3_BUILD_ID`，失败回退 `"unknown"`；`deploy/docker/build-image.sh:177-178` 只把 `Cargo.toml`、`Cargo.lock`、`pyproject.toml` 与 `crates/`、`python/` 复制进构建上下文，不包含 `.git`，`Dockerfile:45-52` 在 `/src` 内构建；builder 的 apt 安装列表（`Dockerfile:30`）也未安装 `git`。`build-image.sh:225-240` 生成的 `manifest.json` 和 `Dockerfile:82-89` 的镜像 labels 都没有 git commit。
- Impact: 镜像内 wheel 的 `__build_id__` 必然为 `unknown`，生产镜像无法映射到具体源码 commit；`tests/support/harness.py:68-72` 对 `__build_id__` 与期望 HEAD 的比较会报 stale；回滚、审计与故障定位只能依赖 `built_at` 时间戳。
- Recommendation: 由 `build-image.sh` 通过 `--build-arg KVS3_BUILD_ID=$(git rev-parse HEAD)`（含脏工作区标记）传入，`build.rs` 优先读取该 env；将 commit 写入 wheel 元数据、`SHA256SUMS`、`manifest.json` 与镜像 label，并校验落盘。
- Confidence: high

### EM-06 [medium] 工具链与构建工具未固定，CI 与镜像编译器不同，wheel 构建未 `--locked`
- Evidence: 无 `rust-toolchain.toml`，`Cargo.toml:10-13` 未声明 `rust-version`；`.github/workflows/ci.yml:13` 使用 `dtolnay/rust-toolchain@stable` 浮动，`Dockerfile:2` 与 `build-image.sh:11` 固定 `1.98.0`。`Dockerfile:32-34` 通过 `curl https://sh.rustup.rs | sh` 安装 rustup 后指定 toolchain，无校验和；`Dockerfile:43` 与 `ci.yml:27` 安装 `maturin>=1,<2` 未精确固定；`Dockerfile:52` 的 `maturin build` 未带 `--locked`（`:50` 的 `cargo build` 才带）；actions 使用 `@v4`/`@v5` 标签（`:12,16`）。
- Impact: 上游 stable 更新后 clippy/fmt 可能在无源码变更时失败；镜像与 CI 编译结果来自不同 Rust/maturin 版本；`Cargo.lock` 在 maturin 构建阶段仍有被解析更新的空间；供应链可被可变下载脚本/标签替换。
- Recommendation: 提交 `rust-toolchain.toml` 固定与镜像一致的 toolchain 和 components，并在 `workspace.package` 增加 `rust-version`；固定 maturin 精确版本（并校验哈希）、actions 使用 SHA；maturin 构建显式加 `--locked`；rustup 安装脚本校验 checksum 或改用 digest 固定的 builder 镜像。
- Confidence: high

### EM-07 [medium] 发布合规与版本治理不足；过期预构建 wheel 可绕过校验
- Evidence: 仓库无 `LICENSE`、`CHANGELOG`、`SECURITY` 文件，但 `Cargo.toml:13` 声明 `license = "Apache-2.0"`，`pyproject.toml:5-9` 未声明 license/classifiers；版本字符串分散在 `Cargo.toml:11`、`pyproject.toml:7`、`python/kvs3/__init__.py:11`、`Dockerfile:3`、`build-image.sh:8,12`，未见一致性测试。本地被忽略的 `dist/kvs3-0.1.0-cp312-abi3-manylinux_2_34_x86_64.whl` METADATA 为 `Requires-Python: >=3.10`，与 `pyproject.toml:9` 的 `>=3.12` 及 `docs/install-deploy.md:36` 不符；`verify_wheel.py:42-46` 只检查 dist-info 版本目录，不检查 `Requires-Python` 或源码 commit；`build-image.sh:129-139,210` 接受任意 `dist/kvs3-*.whl`。
- Impact: 再分发缺少许可证文本与合规元数据；`--prebuilt` 路径可能把过期/来源不明的 wheel 装入镜像（当前本地 wheel 已显示来源漂移）；版本升级容易漏改某一处。
- Recommendation: 增加 LICENSE 与 `pyproject` license 字段、CHANGELOG/SECURITY；增加单点版本生成或测试校验五处版本一致；`verify_wheel.py` 校验 `Requires-Python`、`__build_id__`/commit 及构建时间/来源，`build-image.sh` 对过期 wheel 默认拒绝。
- Confidence: high

### EM-08 [medium] 100% 覆盖率只覆盖 Python unit 与 FakeEngine，Rust/集成路径无覆盖率门禁
- Evidence: `.github/workflows/ci.yml:40` 固定为 `pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100`；`tests/conftest.py:328-342` 的 EngineFactory 用 FakeEngine 替换 `_native.Engine`；`tests/engine`、`tests/e2e` 不纳入覆盖率统计。`dev-docs/kvs3-dev-plan.md:1755` 要求 Python 与 `crates/` 行覆盖率 ≥80%，但 CI 没有 `cargo llvm-cov` 或等价步骤，也没有计划中的 fuzz/soak（`:1756-1757`）。
- Impact: “100% 覆盖率”容易被误读为整体质量芯证；segment packing、durability、write budget、RDMA、WAL、fenced epoch 等 Rust 路径只有用例数量，没有覆盖率回退保护；Python 集成层（contract/engine/e2e）未纳入统计，掩盖 mock 接口变化带来的覆盖空洞。
- Recommendation: 在 CI 增加 `cargo llvm-cov --workspace`（或 `cargo tarpaulin`）阈值，合并 Python unit/contract/engine/e2e 的覆盖率报告（如 `coverage combine`），并在 README/CI 名称中明确“Python unit-only 100%”与 Rust 覆盖率分别统计。
- Confidence: high

### EM-09 [medium] 文档声称的真机/benchmark 验证缺少仓库内可追溯证据
- Evidence: `README.md:44-46` 声称真实 vLLM 0.35.0 e2e（Qwen1.5B/RTX 4090）与 RustFS 1.0.7 已测试；`docs/install-deploy.md:4,39,288` 写明“测试基线”“实测通过”“当前实测的 1.5B/RTX 4090”；但 `tests/real` 默认 skip（`tests/real/test_real_components.py:36-50`），`.gitignore:9` 忽略 `benches/results/`，仓库没有随 commit 保存测试报告/benchmark 原始结果，`benches/run_g0.sh:5-12` 直接把结果写入被忽略目录。
- Impact: 发布评审者无法在仓库内复现或核验性能/兼容性声明；出现回归时无法定位对比基线；文档中的“已测试版本”可能逐渐与当前 HEAD 脱节。
- Recommendation: 将脱敏后的真机结果/benchmark 摘要与原始证据（commit SHA、镜像 digest、模型/GPU、RustFS/vLLM 版本、命令、关键指标）提交到 `docs/reports/` 或在 CI artifact 中归档；在文档中引用具体报告文件；把 nightly 真机任务结果作为发布门禁记录。
- Confidence: high

### EM-10 [medium] 数据面/控制面仅 HTTP，Bearer 与 SigV4 明文传输，健康/指标无鉴权
- Evidence: `docs/install-deploy.md:41` 明确“最小 HTTP/1.1 客户端只支持 http://，不支持 HTTPS（配置校验已拒绝 https://）”；`README.md:48-61,114` 同样说明全链路 HTTP；`deploy/kvcat/kvcat.toml:2-5` 注释说明流量为 HTTP；`crates/kvs3-kvcat/src/api.rs:21-38` 中 `/v1/healthz`、`/metrics` 与数据/管理路由同 router，`docs/install-deploy.md:284` 与 `docs/ops-runbook.md:74` 明确 healthz/metrics 无需鉴权。
- Impact: 在跨主机/多租户网络中，`catalog_token_file` Bearer、S3 SigV4 头与对象元数据可被窃听/篡改；伪造成本集中在隔离网络假设上，而模板本身对多机监听 `0.0.0.0`（`deploy/kvcat/kvcat.toml:2-4`、`docs/migration-r3.md:36`）没有强制防火墙/TLS 代理。
- Recommendation: 在部署模板/runbook 增加硬性网络隔离要求（绑定内网地址、systemd `IPAddressAllow`/防火墙规则）与 TLS 终止/mTLS 代理示例；为多机部署提供 `kvcat` TLS 或本地 sidecar 方案；metrics/healthz 至少限制监听地址或增加可选 token。
- Confidence: high

### EM-11 [medium] systemd 服务与容器均以 root 运行，缺少最小权限与沙箱加固
- Evidence: `deploy/kvcat/kvcat.service:7-12` 与 `deploy/rustfs/rustfs.service:6-11` 均无 `User=`/`Group=`、`NoNewPrivileges=`、`ProtectSystem=`、`PrivateTmp=`、`ReadWritePaths=` 等指令，默认以 root 运行；`deploy/docker/Dockerfile:73` 设 `USER root` 后直到 `:122` 未切回非 root，`deploy/docker/README.md:58` 也确认镜像以 root 运行；凭据文档要求 root:root 0600（`deploy/docker/README.md:51-58`）。
- Impact: kvcat/RustFS 进程或 vLLM 容器一旦被利用，攻击者直接获得宿主/容器 root 权限并可读取全部挂载凭据；运维长期以 root 运行也增加误操作与权限蔓延风险。
- Recommendation: 为 kvcat/rustfs 创建专用系统用户并设置 `User=/Group=`、`ProtectHome=true`、`ProtectSystem=strict`、`PrivateTmp=true`、`NoNewPrivileges=true`、必要的 `AmbientCapabilities`（仅 RustFS 端口/大页等）；容器优先切换非 root（或至少提供非 root 部署选项与只读挂载/降权入口）。
- Confidence: high

### EM-12 [medium] 文档引用未随仓库交付的中继/启停脚本与 env，操作步骤不可复现
- Evidence: `docs/install-deploy.md:350` 指示使用 `relay_client.py` + `relay_agent.py`，`:357-358` 要求使用“当前修复版”并给出 `settimeout(None)` 修复要求；`:410` 提到 `stop_vllm.sh`，`:423` 提到 `/opt/kvs3/env/vllm-config.mock.json`，`:436`、`:440` 再次引用 `relay_client.py` 与 `start_vllm_*` 脚本；`docs/config-reference.md:392` 列出 `KVS3_RELAY_SSH`/`KVS3_RELAY_*` 环境变量。执行 `git grep` 确认这些脚本与 `KVS3_RELAY_*` 在仓库源码/部署/测试中均无实现或文件。
- Impact: 按文档部署或处理 “空闲 10s verify_fail/tombstone” 故障时，运维拿不到对应修复版脚本，也无法核对中继行为；这会让文档中的关键事故结论不可验证，增加现场误操作与 “看起来已修复但实际未部署” 的风险。
- Recommendation: 将 `relay_client.py`/`relay_agent.py`（及必要的 `stop_vllm.sh` 模板）纳入仓库或明确标注为环境自备并提供精确获取路径/版本哈希；移除无实现的 `KVS3_RELAY_*` 文档表项或迁移到环境专用文档；在 CI 中增加文档引用路径/符号的存在性检查。
- Confidence: high

### EM-13 [medium] Docker 构建路径不在 CI，`.dockerignore` 对实际构建无效，runtime 不校验产物哈希
- Evidence: `.github/workflows/ci.yml:8-47` 没有 docker build/smoke 任务；`deploy/docker/build-image.sh:167-180` 在 `.build/docker/context` 手工组装上下文，但未复制根 `.dockerignore`，因此 Docker 不会应用该文件（仓库中无其他引用）；`Dockerfile:46-47,52-53` 需要上下文提供由脚本生成的 `src/`、`scripts/`，`:75-81` 需要脚本生成的 `artifacts/`，`:95-105` 直接把 wheel 解压到 `/opt/kvs3/site`；`:96` 仅复制 provenance，没有执行 `sha256sum -c SHA256SUMS` 校验，`:82-89` 的 SHA 仅作为 label 写入。
- Impact: 镜像相关脚本/模板改动只能到人工真机构建时暴露；直接按 Dockerfile 构建会因缺少 `src/`/`artifacts/`/templates 失败；镜像内产物完整性依赖外部构建脚本而不是镜像构建自证，供应链审计链不闭合。
- Recommendation: 将 `build-image.sh --dry-run` 与至少一次 runtime 镜像构建/smoke 纳入 CI 或 nightly（可先用 `--prebuilt` 加速）；在 `build-image.sh` 中把 `.dockerignore` 复制到 `$CTX/.dockerignore` 或删除该失效文件；在 `Dockerfile` 安装前执行 `sha256sum -c /tmp/kvs3-artifacts/SHA256SUMS`（并校验期望 label/arg 与文件一致）。
- Confidence: high

### EM-14 [low] 缺少依赖漏洞/许可证扫描、SBOM 与更新策略
- Evidence: `.github/` 只有 `workflows/ci.yml`，无 `dependabot.yml`/renovate 配置；仓库无 `deny.toml`、`cargo audit`、`pip-audit`、SBOM 生成步骤或 SECURITY 文件（`ls` 检查无 `LICENSE*`/`CHANGELOG*`/`SECURITY*`）；`Cargo.lock:1-4` 为 v4 锁文件但无审计校验，Python 侧也无锁定依赖清单。
- Impact: 第三方 crate/PyPI/基础镜像漏洞或许可证变化不会触发门禁；发布产物没有 SBOM，无法快速响应 CVE；新增依赖只能靠人工审查。
- Recommendation: 增加 `cargo deny check advisories licenses bans`（或 `cargo audit`）与 `pip-audit` 的定时/PR 任务，启用 Dependabot/Renovate；镜像构建产出 SPDX/CycloneDX SBOM；在 SECURITY 文件说明漏洞报告与支持策略。
- Confidence: high

## 4. 需运行/外部环境验证的声明

- `.github/workflows/ci.yml` 在全新 runner 上的实际失败点：确认 `cargo test --workspace` 后是否确实没有 `target/debug/{mocks3,kvcat}`（本报告用最小 crate 验证 Cargo 行为，但未在仓库跑完整 CI）；确认 `setup-python` 3.12 runner 是否预装 numpy。
- `RUST_VERSION=1.98.0` 与当前依赖（`Cargo.lock` v4、`pyo3 0.23`、`clippy -D warnings`）的兼容性；CI 浮动 `stable` 与镜像固定 1.98.0 的实际编译差异。
- `vllm/vllm-openai:v0.35.0@sha256:626d4b...` 的 tag/digest 是否匹配、builder 阶段 apt/rustup/pip 网络可达性、`build-image.sh` 在当前 Docker/buildx 环境的完整构建与 smoke 结果（尤其是 configure plan 对 smoke-model fixture 的输出）。
- Docker 构建后 wheel 的 `__build_id__` 实际值（静态推导为 `unknown`，因上下文无 `.git` 且 builder 未安装 git）；`harness.native_build_status` 对镜像内扩展的 stale 判断。
- `tests/real` 在真实 vLLM 0.35.0 + GPU + RustFS 1.0.7/1.1.0 + kvcat 环境中的 4 个测试、fenced/epoch 故障注入及 `tests/env/tier3_real.sh` 的非 skip 通过情况；RDMA/NIXL 需要真实 NIC/UCX/RustFS `--features nixl`，无法静态验证。
- mock_vllm 与真实 vLLM 0.35.0 的完整 API/ABI 差异（当前仓库内自证测试不能替代真实环境枚举）。
- 100% Python 分支覆盖率在干净环境是否可复现，以及 `tests/unit` 中 FakeEngine 路径是否覆盖真实 `_native.Engine` 的注册/错误路径（需要实际运行 pytest + coverage 合并）。
- 文档声称的 RTX 4090/1.5B、RustFS 1.0.7 实测与 T0.7 标定数值（仓库未保存原始日志/benchmark，需现场复跑或补充归档）。

## 5. 总体结论 + Top 5 优先项

当前 HEAD 展现出较完整的工程化投入：依赖锁定、部署模板契约测试、针对新特性的 Rust 回归测试、详细的配置/迁移/运维文档以及凭据权限校验，说明项目已具备可维护的基础。但成熟度的短板集中在“交付链路”而非单点功能：**标准 CI 在干净环境上疑似无法跑通（测试二进制与 numpy 未准备）、真实 GitHub 门禁没有 lint/type/real-vLLM 检查、镜像与预构建 wheel 的来源不可完全追溯、发布合规与供应链扫描缺失**。因此目前评分为 **3/5**，不建议在修复以下优先项前宣称“可审计的正式发布”。

Top 5 优先项：

1. **修复 CI 干净复现**（EM-01/EM-02）：在测试前构建 `kvs3-mocks3`/`kvs3-kvcat` 并对缺失产物 fail-fast；声明并安装 Python 测试依赖（含 numpy），使用可锁定/可复现的安装方式。
2. **统一并执行质量门禁**（EM-03/EM-04）：只保留一套权威 CI，补上 ruff/mypy；增加固定 vLLM 0.35.0 的 CPU-only 接口契约检查，并让 real 测试的 SKIP 与通过可区分。
3. **补齐镜像 provenance**（EM-05）：把 git commit/build id 从宿主传入 builder，写入 wheel/metadata、manifest、labels 和 `SHA256SUMS`，并校验。
4. **固定工具链与供应链基线**（EM-06/EM-14）：提交 `rust-toolchain.toml` 和 MSRV，固定 maturin/actions，maturin 使用 `--locked`；加入 cargo/pip 漏洞与许可证扫描、SBOM。
5. **发布与运维安全收敛**（EM-07/EM-10/EM-11/EM-12）：补 LICENSE/CHANGELOG/SECURITY 与版本一致性测试、让 `verify_wheel.py` 校验 `Requires-Python` 与来源；为多机 HTTP 部署提供 TLS/隔离基线，降低 service/container root 权限，并把文档引用的中继/启停脚本纳入仓库或明确版本化来源。