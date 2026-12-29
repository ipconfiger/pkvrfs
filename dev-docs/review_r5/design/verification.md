# 验证体系：CI 门禁、契约、基准、混沌、仿真与验收

> 约束以 `../R5_DEV_PLAN.md` 为准。本册落实其第 5 节，并负责 `proof/` 与 `ci/gate.py`，覆盖 18 个工作项、72.5 人日。
> `path:line` 指 commit `7cf9893e36`；`vllm-0.35.0:`、`rustfs-1.1.0:` 指对应上游源码。标“新建”的文件与接口在基线中不存在。
> 标注沿用主文档：**实测**、**引用**、**推导**、**【待实测】**、**【待核实】**。70B 指 `deploy/vllm/llama31-70b.json`（20 MiB/64 token）。

## 1. 范围与现状

### 1.1 现状与各项消除的问题

| 路径 | HEAD 的行为 | 可测量的问题 | 工作项 |
|---|---|---|---|
| 合入 | 只有一个串行任务（`.github/workflows/ci.yml:8-48`）；工具链浮动（`.github/workflows/ci.yml:13`）；测试依赖漏装 numpy（`.github/workflows/ci.yml:27`、`tests/unit/test_mock_vllm_contract.py:9`） | 14 次运行 0 次绿（实测）；`main` 可直接推送 | EN-01 |
| 夹具 | 二进制默认取 `target/debug`（`tests/support/harness.py:19-22`），而 `cargo test` 不产出 `kvcat`、`mocks3`；缺失时 `Popen` 直接抛错（`tests/support/harness.py:153`、`tests/support/harness.py:215`） | 38 条集成用例从未在 CI 上执行到（实测） | EN-01 |
| vLLM 契约 | 契约用例断言 mock 自身；真实组件用例使用 0.35.0 没有的构造参数（`tests/real/test_real_components.py:160`），且默认全部 skip | 真实契约用例 0 条 | EN-05、EN-19 |
| 引擎性能 | 基准每作业只有 1 个键（`benches/loopback_bench.py:139`），取最快一轮（`benches/loopback_bench.py:207-208`），对端每次 GET 克隆正文（`crates/kvs3-mocks3/src/api.rs:299`） | 看不到单核上限；数字不可引用 | EN-06、EN-10、EN-13 |
| 目录规模 | 4 个手工观测用例，N=100,000 且默认忽略（`crates/kvs3-kvcat/src/profile_tests.rs:20`、`crates/kvs3-kvcat/src/profile_tests.rs:68`） | RC-25、RC-26 无用例触及 | EN-07 |
| 健壮性 | 无 fuzz、loom、sanitizer；SigV4 解析按字节下标切 `&str`（`crates/kvs3-common/src/s3/sigv4.rs:54`、`crates/kvs3-common/src/s3/sigv4.rs:194`） | 非 ASCII 输入 panic | EN-08 |
| 存储语义 | mocks3 忽略条件头（`crates/kvs3-mocks3/src/api.rs:431-472`），只有一个凭据（`crates/kvs3-mocks3/src/api.rs:123-150`） | 围栏与最小权限无法在 PR 内验证 | EN-12 |
| 故障与规模 | 无混沌、soak、仿真；端到端 6 条且只用 `shared` 类（`tests/e2e/test_e2e_mock_vllm.py:58`） | KPI-40…KPI-49 无测量手段 | EN-18、EN-20、EN-21、EN-29、EN-32、EN-33 |
| 代码结构 | `crates/kvs3-engine/src/lib.rs` 共 11,710 行，第 4375 行起约 63% 是测试；4 个 crate 根有 `dead_code` 豁免 | 改动互相冲突，死代码不可见 | EN-02、EN-24 |

### 1.2 目标结构

```text
PR ─► lint ───────────────┐            自托管（只响应 schedule 与 main 上的手动触发）
      rust-test ──────────┤            GN-01 契约      vLLM 镜像 × 真实 manager × 制品 wheel
      fuzz-smoke ─────────┤            GN-02 语义      RustFS 1.1.0 容器
      artifacts ─┬ py-unit ┤            GN-03/04/05 性能 裸机，ABBA 对照基线提交
                 ├ py-integration ┤     GN-06/07 混沌、soak
                 ├ e2e-smoke ─────┤     GN-08 loom · Miri · ASan · fuzz · 目录仿真
                 └ hot-icount ────┤     GN-10/11 版本与端到端矩阵
                                  ▼     GW-01/02 GPU、RoCE
                                gate ─► 合入 main ─► 同一份制品 ─► 上述各门禁
                                                         │ 结果记录 kvs3-result/1
                                                         ▼
                              proof/claims.toml ─► GP-11 ─► GR-01…GR-04 ─► 发布

归因阶梯：L0 盘阵 → L1 本机 S3 → L2 nullrecv（裸 TCP） → L3 引擎对 benchpeer → L4 引擎对 RustFS
```

### 1.3 运行机

| 标签 | 用途 | 最低配置 |
|---|---|---|
| `ubuntu-24.04`（托管） | 全部 PR 门禁 | 默认 |
| `kvs3-cpu` | GN-01、02、06、07、08、09、10、11 | 32 核、128 GB 内存、≥500 GB 空闲 NVMe、root、内核 ≥6.1 |
| `kvs3-metal`（一对） | GN-03、04、05 | 100GbE 直连；客户端 ≥32 核、256 GB |
| `kvs3-gpu`、`kvs3-roce` | GW-01、GW-02 | 目标 GPU；RoCE 网卡 |

自托管 runner 的工作流不得监听 `pull_request`：外来 PR 可借此在内网机器上执行任意代码。需要在 PR 提交上跑裸机时，由维护者审阅后手动触发并填入提交号。

## 2. 共用格式

各工作项只引用本节，不另立格式。

### 2.1 结果记录 `kvs3-result/1`（EN-06 建立）

每个场景的一次运行输出一个 JSON 文件（≤64 KB，入 `proof/`）；原始样本只作为工作流附件保留 90 天。

```json
{"schema":"kvs3-result/1","scenario":"get-512x20m-1job-steady","gate":"GN-03","path":"100gbe",
 "build_id":"<40hex>","artifact_sha256":"<64hex>","env":"<16hex>","started_at":"2027-01-08T18:00:00Z",
 "warmup_s":10.0,"measure_s":30.0,"valid":true,"invalid":[],
 "metrics":{"throughput_bytes_per_s":{"value":3.9e9,"unit":"B/s","better":"higher","n":10,"cv":0.008}},
 "asserts":[{"id":"RC-04","op":">=","limit":1.035e10,"pass":false}]}
```

示例中的数值只说明格式。

- `path` 取 `loopback`、`100gbe`、`roce`；`loopback` 的数值不得用于对外主张，也不得与 `100gbe` 互比。
- `valid=false` 的记录不参与判定，该场景按“未运行”处理。使其无效的条件写入 `invalid`：对端 CPU >80%、对端自检低于 1.3 倍链路、制品 build id 不符、测量期间出现其他登录会话或 `load1` 超出空载基线 1.0、网卡重传率 >0.01%（混沌场景除外）。
- 通用指标名：`throughput_bytes_per_s`、`cpu_s_per_gb_host`、`cpu_s_per_gb_engine`、`minflt_per_row`、`object_ms_p50|p99`、`first_byte_ms_p99`、`job_ms_p50|p99`、`step_ms_p99`、`rss_bytes_peak`、`startup_s`。GB 一律为 10⁹ 字节。

### 2.2 环境指纹（EN-06 建立）

`proof/env/<env>.json`，`env` 为该文件规范 JSON（键排序、无空白）SHA-256 的前 16 位。字段：CPU 型号与微码、核数、NUMA 节点数、调频策略、睿频开关、内核版本与启动参数、网卡型号与固件、速率、MTU、队列数与中断绑核表的散列、`tcp_rmem`、`tcp_wmem`、拥塞算法、THP、`/dev/shm` 容量、RustFS 版本与环境文件散列、盘型号与数量。主机名、地址、序列号不入库。指纹变化即基线失效，须在新指纹下重测。

### 2.3 红色断言登记（EN-05 建立）

```toml
# proof/red/index.toml
[[red]]
rc = "RC-64"
suite = "gn01"                       # 对应 ci/test-manifest/gn01.txt；性能与混沌场景写场景名
test = "test_store_semantics::test_policy_skip_is_success[native]"   # 完整节点名，含参数后缀
gate = "GN-01"
fixed_by = "DP-01"
archive = "proof/red/RC-64.json"     # 结果记录，build_id 必为 HEAD
state = "red"                        # red | green
```

- `state="red"` 时，pytest 用例由收集钩子 `tests/support/redlist.py` 自动加上 `xfail(strict=True)`；性能与混沌场景由 `ci/red.py` 把“断言失败”解释为符合预期。两者一旦意外变绿即判红，迫使修复者把 `state` 改为 `green`。所以“修复问题”与“启用长期门禁”是同一处改动。
- 存档必须用 HEAD 制品跑出，与其他工作项的合入次序无关。HEAD 制品由 `baseline.yml`（EN-01）按指定提交构建一次，作为预发布 `baseline-<提交前 12 位>` 的附件长期保存，摘要记在 `proof/baselines/head/ARTIFACTS.toml`。不能只存为工作流附件：它 14 天后过期，而 EN-10、EN-18、EN-21、EN-29、EN-33 在数周到数月之后仍要用 HEAD 制品做对照。
- HEAD 的引擎与 kvcat 都把未知配置键当作致命错误（`python/kvs3/config.py:71`、`crates/kvs3-kvcat/src/config.rs:119`）。制品包因此附带该提交自己的配置模板，对照运行在它之上改参数，不得使用含 `features` 的新模板。
- 登记为红的 xfail 不计入“白名单外 skipped”；未登记的 xfail 一律判红。
- 夜间与 PR 使用同一个判定器：夜间任务以 `pytest --red-suite <名>` 选用登记项，再以 `python3 ci/gate.py --suite <名> --results out` 按 `ci/test-manifest/<名>.txt` 判定缺失、跳过与未登记的 xfail。

### 2.4 `proof/` 与 `ci/` 布局

```text
proof/claims.toml                    主张登记册（EN-10）
      env/  red/  results/<gate>/    指纹、红色存档、最近一次通过的结果
      baselines/head/<env>/  baselines/current.toml   HEAD 与当前对照基线
      baselines/gpu/  ceilings/<env>/  conditional/  ga/
      drills/  spikes/               演练记录（EN-23、EN-31）、对照实验（EN-16、DP-17、DP-18）
ci/gate.py  gate.toml  test-manifest/  skip-allowlist.toml   聚合检查（EN-01）
   red.py  check_docs.py  ruleset-main.json  tool-versions.toml
   abba.py  check_claims.py  perf-paths.txt  gate-health.toml（EN-10）
   vllm_symbols.py（EN-19）  coverage-baselines.toml  check_coverage.py（EN-24）
.github/workflows/ci.yml  baseline.yml（EN-01）  nightly-{contract,rustfs,perf,chaos,robust,e2e}.yml  perf-ab.yml（EN-10）  weekly-gpu.yml
```

`nightly-image.yml`、`weekly-roce.yml`、`release.yml` 由 delivery 分册的 EN-17、DP-21、EN-30 建立。

用例编号写作 `EN05-3`（工作项号＋序号）。夜间任务失败时用一个固定标题的 issue 汇报，恢复后自动关闭，不重复开单。

## 3. 工作项

### EN-01 CI 变绿并成为唯一合并入口

**目标与关联问题**：RC-40、RC-53。完成后 `main` 只接受通过 `gate` 的 PR；编译错误、失败用例、缺失二进制、用例悄悄消失、未授权跳过都会使 `gate` 变红；同一份制品供全部测试使用。

**现状**
- 步骤串行，前一步失败后续全部不执行（`.github/workflows/ci.yml:19-48`）。第 1–13 次运行停在 Python 单测收集（缺 numpy，退出码 2），第 14 次停在 clippy（退出码 101）（实测，运行记录）；该步用的是浮动 stable，最可能的原因是新版工具链带来的新告警（推导）。
- 单步耗时：clippy 18–33 s，`cargo test` 21–37 s，wheel 31–47 s，整个任务 82–129 s（实测，13 次无缓存运行）。
- ruff 与 mypy 只写在无人执行的 `ci/pipeline.yml:9-10`；`pyproject.toml` 没有二者的配置，也没有测试依赖声明。
- 镜像用 Rust 1.98.0（`deploy/docker/Dockerfile:2`），CI 用 stable，两者会漂移。Python 同样不一致：CI 只测 3.12（`.github/workflows/ci.yml:18`），而 vLLM 0.35.0 官方镜像自带 3.14（vLLM 0.35.0 `docker/Dockerfile` 第 26 行），扩展在真正部署的解释器上从未被测过。
- 夹具把 `.so` 的 mtime 与源文件比较（`tests/support/harness.py:66-78`）。制品由另一个任务构建时，检出的源文件总是更新，所以该规则在 CI 上恒判过期；目前只告警不失败（`tests/conftest.py:28-29`），过期检查形同虚设。
- `tests/conftest.py:11-14` 把源码树的 `python/` 插到 `sys.path` 前部，先于已安装的包，测到的不是 wheel。

**设计**

1. **任务图**（`ci/gate.toml` 与 `gate.needs` 必须完全一致，由 gate.py 校验）：

| 任务 | 内容 | 门禁 | 预算 p95（推导） |
|---|---|---|---:|
| `lint` | fmt、clippy、ruff、mypy、shellcheck（10 个脚本）、actionlint、`check_docs.py`、gate 自测、版本一致性 | GP-01 | 3 分 |
| `rust-test` | nextest debug 与 release 各一遍、doctest | GP-02 | 5 分 |
| `artifacts` | release 构建 wheel、kvcat、mocks3，回读标识，打成一个 tar | GP-03 | 4 分 |
| `py-unit` | 单测（装 wheel 后运行），CPython 3.12 与 3.14 各一遍、各出一份报告；覆盖率只在 3.14 上统计 | GP-04 | 3 分 |
| `py-integration` | `tests/contract`、`tests/engine`、`tests/mocks3`，CPython 3.14 | GP-05 | 3 分 |
| `e2e-smoke` | `tests/e2e` | GP-06 雏形，EN-21 扩充 | 2 分 |
| `gate` | 聚合 | — | 0.5 分 |

   关键路径为 artifacts → py-integration → gate，约 8 分钟，给排队与波动留 7 分钟。EN-17 起 `artifacts` 改为调用统一构建脚本，任务名与产物布局不变。

2. **工作流骨架**（动作一律固定到提交，权限只读）：

```yaml
name: ci
on:
  pull_request:
  merge_group:
  push: { branches: [main] }
  workflow_dispatch:
    inputs:
      no_cache: { type: boolean, default: false }
permissions: { contents: read }
concurrency:
  group: ci-${{ github.event.pull_request.number || github.run_id }}
  cancel-in-progress: ${{ github.event_name == 'pull_request' }}
jobs:
  artifacts:
    runs-on: ubuntu-24.04
    container: quay.io/pypa/manylinux_2_34_x86_64@sha256:<首日锁定的摘要>
    timeout-minutes: 15
    steps:
      - uses: actions/checkout@f548e57e544e1ff5a4c46bf1e1b8685f8e4a348a # v7
        with: { persist-credentials: false }
      - uses: ./.github/actions/setup             # 见下
        with: { no_cache: "${{ inputs.no_cache }}" }
      - run: ci/build_artifacts.sh . dist/kvs3-artifacts.tar             # <源码目录> <输出>
      - uses: actions/upload-artifact@043fb46d1a93c77aae656e7c1c64a875d1fc6a0a # v7.0.1
        with: { name: kvs3-artifacts, path: dist/kvs3-artifacts.tar, if-no-files-found: error, retention-days: 14 }

  py-integration:                                 # 其余测试任务同构：取制品 → 安装 → 运行 → 上传报告
    needs: artifacts
    runs-on: ubuntu-24.04
    timeout-minutes: 15
    env: { KVS3_BIN_DIR: "${{ github.workspace }}/dist/bin", KVS3_BUILD_ID: "${{ github.sha }}" }
    steps:
      - uses: actions/checkout@f548e57e544e1ff5a4c46bf1e1b8685f8e4a348a # v7
        with: { persist-credentials: false }
      - uses: actions/setup-python@5fda3b95a4ea91299a34e894583c3862153e4b97 # v7.0.0
        with: { python-version: "3.14" }          # 与 vLLM 0.35.0 镜像一致
      - uses: actions/download-artifact@3e5f45b2cfb9172054b4087a40e8e0b5a5461e7c # v8.0.1
        with: { name: kvs3-artifacts, path: dist }
      - run: |
          tar -xf dist/kvs3-artifacts.tar -C dist
          pip install --require-hashes -r ci/requirements-test.txt
          pip install --no-deps dist/wheel/*.whl
          pytest tests/contract tests/engine tests/mocks3 --junitxml=out/py-integration.xml
      - if: always()
        uses: actions/upload-artifact@043fb46d1a93c77aae656e7c1c64a875d1fc6a0a # v7.0.1
        with: { name: result-py-integration, path: out }

  gate:
    if: always()                                  # 上游被取消或跳过时也必须给出结论；不得再加其他条件
    needs: [lint, rust-test, artifacts, py-unit, py-integration, e2e-smoke]
    runs-on: ubuntu-24.04
    timeout-minutes: 5
    steps:
      - uses: actions/checkout@f548e57e544e1ff5a4c46bf1e1b8685f8e4a348a # v7
        with: { persist-credentials: false }
      - uses: actions/download-artifact@3e5f45b2cfb9172054b4087a40e8e0b5a5461e7c # v8.0.1
        with: { pattern: "result-*", path: out }
      - env: { NEEDS: "${{ toJSON(needs) }}" }
        run: python3 ci/gate.py --needs-env NEEDS --results out
```

```bash
#!/usr/bin/env bash
# ci/build_artifacts.sh <源码目录> <输出 tar>
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); src=$(realpath "$1"); out=$(realpath -m "$2"); mkdir -p "$(dirname "$out")"
git config --global --add safe.directory '*'
cd "$src"
cargo metadata --locked --format-version 1 > /dev/null                  # 锁文件过期在此失败
cargo build --locked --release -p kvs3-kvcat -p kvs3-mocks3
maturin build --locked --release --manifest-path crates/kvs3-engine/Cargo.toml --out dist
python3 "$here/pack_artifacts.py" --src "$src" --out "$out"
```

   历史提交（HEAD 与 ABBA 基线）的制品由单独的 `baseline.yml` 构建，不放进 `ci.yml`：被条件跳过的任务会以“成功”上报，必需检查又只看每个工作流最近一次的结果（GitHub 文档所述行为），`gate` 一旦可以被跳过，在 PR 分支上手动触发一次就能绕过它。

```yaml
name: baseline
on: { workflow_dispatch: { inputs: { ref: { type: string, required: true } } } }      # 40 位提交号
permissions: { contents: read }
jobs:
  build:
    runs-on: ubuntu-24.04
    container: quay.io/pypa/manylinux_2_34_x86_64@sha256:<同上>
    timeout-minutes: 30
    steps:
      - uses: actions/checkout@f548e57e544e1ff5a4c46bf1e1b8685f8e4a348a # v7
        with: { persist-credentials: false }
      - uses: actions/checkout@f548e57e544e1ff5a4c46bf1e1b8685f8e4a348a # v7
        with: { persist-credentials: false, ref: "${{ inputs.ref }}", path: src }      # 历史提交里没有本套脚本
      - uses: ./.github/actions/setup
        with: { no_cache: true }
      - run: ci/build_artifacts.sh src dist/kvs3-artifacts.tar
      - uses: actions/upload-artifact@043fb46d1a93c77aae656e7c1c64a875d1fc6a0a # v7.0.1
        with: { name: kvs3-baseline, path: dist/kvs3-artifacts.tar, if-no-files-found: error }
  publish:
    needs: build
    runs-on: ubuntu-24.04
    permissions: { contents: write }              # 只有本任务可写，且不执行被构建的源码
    env: { REF: "${{ inputs.ref }}", GH_TOKEN: "${{ github.token }}", GH_REPO: "${{ github.repository }}" }
    steps:
      - uses: actions/download-artifact@3e5f45b2cfb9172054b4087a40e8e0b5a5461e7c # v8.0.1
        with: { name: kvs3-baseline, path: dist }
      - run: |
          [[ "$REF" =~ ^[0-9a-f]{40}$ ]]
          gh release create "baseline-${REF:0:12}" dist/kvs3-artifacts.tar --prerelease \
            --title "baseline ${REF:0:12}" --notes "提交 $REF 的对照制品，不用于部署"
```

   - `artifacts` 从第一天起就在 glibc 2.34 的容器里构建：在 `ubuntu-24.04` 上直接构建的 wheel 依赖更新的 glibc，未必能在 vLLM 镜像内加载，GN-01 会因此无法开展。容器内须声明 `safe.directory`，否则 git 拒绝读取仓库，HEAD 的构建脚本会静默把标识写成 `unknown`（`crates/kvs3-engine/build.rs:23`）。
   - 上传附件会丢失可执行位，所以二进制装进 tar 再传。tar 内含 `bin/{kvcat,mocks3}`、`wheel/*.whl`、`MANIFEST.json`（文件名、SHA-256、build id、工具链版本），另附 `config/`：该提交自带的 `deploy/vllm/*.json` 与 `deploy/kvcat/kvcat.toml`，供对照运行使用。
   - `artifacts` 容器内用镜像自带的 CPython 3.12（`/opt/python/cp312-cp312`），maturin 按 `ci/tool-versions.toml` 固定版本安装。复合动作 `.github/actions/setup` 从 `rust-toolchain.toml` 读出版本，传给 `dtolnay/rust-toolchain@29eef336d9b2848a0b548edc03f92a220660cdb8`；缓存用 `Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6`，只在 `main` 上保存，`no_cache=true` 时既不读也不写；nextest 等工具用 `taiki-e/install-action@7623a79cdfecb99d681017af368ca353d9f49bb5` 安装，版本固定在 `ci/tool-versions.toml`。以上提交号取自 RustFS 1.1.0 自身在用的工作流（引用）。
   - PR 上检出的是合并提交，`github.sha`、`KVS3_BUILD_ID` 与制品标识都等于它，而不是分支顶端。
   - nextest 配置 `.config/nextest.toml`：`[profile.ci] retries = 0`、`fail-fast = false`，`[profile.ci.junit] path = "junit.xml"`，报告落在 `target/nextest/ci/junit.xml`。debug 与 release 两遍写的是同一路径，后一遍会覆盖前一遍，所以每遍结束立即复制为 `out/rust-debug.xml`、`out/rust-release.xml`，`gate.toml` 对两份都比对清单。报告里没有被忽略的用例，所以 `rust-test` 另上传一份 `cargo nextest list` 的 JSON 清单。

3. **gate.py**：只读两类输入（`needs` 结果、各任务上传的报告），不联网。判红规则：任一必需任务的结果不是 `success`；报告缺失或执行 0 条；**实际执行的用例集合与 `ci/test-manifest/` 不相等**；出现失败、未授权跳过、未登记的 xfail；Rust 的 `#[ignore]` 用例不在白名单。

```python
RANK = {"passed": 0, "xfailed": 1, "skipped": 2, "failed": 3}
BAD = {"failure", "error", "flakyFailure", "flakyError", "rerunFailure", "rerunError"}

def load_cases(xml: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    for tc in ET.parse(xml).getroot().iter("testcase"):
        node = f'{tc.get("classname")}::{tc.get("name")}'
        if {c.tag for c in tc} & BAD:
            res = "failed"                      # 重跑后通过也算失败，不掩盖首次竞态
        else:
            sk = tc.find("skipped")
            res = "passed" if sk is None else (
                "xfailed" if sk.get("type") == "pytest.xfail" else "skipped")
        if node not in out or RANK[res] > RANK[out[node]]:
            out[node] = res
    return out

def rust_ignored(listing: Path) -> set[str]:    # cargo nextest list --message-format json
    doc = json.loads(listing.read_text())
    return {f"{sid}::{name}" for sid, s in doc["rust-suites"].items()
            for name, t in s["testcases"].items() if t["ignored"]}

def check(cfg: dict, needs: dict, results: Path, root: Path, today: date) -> list[str]:
    errs, jobs = [], cfg["jobs"]
    if set(jobs) != set(needs):
        errs.append(f"gate.needs 与 gate.toml 不一致: {sorted(set(jobs) ^ set(needs))}")
    for j in sorted(jobs):
        r = needs.get(j, {}).get("result", "missing")
        if r != "success":                      # failure / cancelled / skipped / missing
            errs.append(f"{j}: {r}")
    allow = load_allow(root / "ci/skip-allowlist.toml", today, errs)   # 过期条目本身就是错误
    red = load_red(root / "proof/red/index.toml")
    for j, spec in jobs.items():
        for xml, manifest in spec.get("reports", []):
            p = results / f"result-{j}" / xml
            if not p.is_file():
                errs.append(f"{j}: 缺报告 {xml}"); continue
            got = load_cases(p)
            want = set(filter(None, (root / "ci/test-manifest" / manifest).read_text().splitlines()))
            if not got:
                errs.append(f"{j}/{xml}: 执行 0 条")
            errs += [f"{j}/{xml}: 未执行 {n}" for n in sorted(want - set(got))]
            errs += [f"{j}/{xml}: 未登记 {n}" for n in sorted(set(got) - want)]
            for n, res in sorted(got.items()):
                if res == "failed" or (res == "skipped" and n not in allow) \
                        or (res == "xfailed" and n not in red):
                    errs.append(f"{j}: {res} {n}")
        for lst in spec.get("rust_listings", []):
            p = results / f"result-{j}" / lst
            extra = rust_ignored(p) - set(allow) if p.is_file() else {f"缺 {lst}"}
            errs += [f"{j}: 未授权 ignore {n}" for n in sorted(extra)]
    return errs
```

   - 清单要求相等而不是包含：只要求包含时，新用例从未登记，日后消失也不会被发现。增删用例执行 `python3 ci/gate.py --update out/`，差异随 PR 评审；清单每行一条、已排序，合并冲突时重新生成即可。
   - `ci/skip-allowlist.toml` 每条含 `node`、`reason`、`owner`、`expires`。初始 7 条即现有的 `#[ignore]`：`crates/kvs3-kvcat/src/profile_tests.rs` 4 条（EN-07 完成后删除）、`crates/kvs3-engine/src/config.rs:899`、`crates/kvs3-engine/src/config.rs:921`（由父用例以子进程方式调用）、`crates/kvs3-common/src/xxh3.rs:86`（EN-10 取代）。
   - `ci/gate.py --self-test` 在 `lint` 中运行：内置 12 组输入（缺任务、取消、跳过、0 条、清单多一条或少一条、过期白名单、未登记 xfail 等），保证判定逻辑本身被测试。
   - gate.py 随 PR 检出，PR 可以改它。`CODEOWNERS` 把 `ci/`、`.github/`、`proof/red/` 指给仓库负责人，规则集要求其批准。

4. **夹具**：

```python
def require_binary(name: str) -> Path:
    p = BIN_DIR / name                          # KVS3_BIN_DIR，缺省 target/debug
    if not os.access(p, os.X_OK):
        raise RuntimeError(f"缺少 {p}；本地执行 `cargo build -p kvs3-kvcat -p kvs3-mocks3`")
    return p

def native_build_status() -> dict:
    try:
        spec = importlib.util.find_spec("kvs3._native")  # 实际会被导入的那一个
    except ModuleNotFoundError:                          # kvs3 本身未安装时是抛错，不是返回 None
        spec = None
    if spec is None:
        return {"exists": False, "stale": True, "path": "kvs3._native", "reason": "未构建或未安装"}
    bid = str(importlib.import_module("kvs3._native").__build_id__())
    want = os.environ.get("KVS3_BUILD_ID")
    if want:                                             # CI：只认标识，不看 mtime；不符时会话直接失败
        ok = bid == want or (7 <= len(bid) < 40 and want.startswith(bid))    # 短标识只见于 EN-03 之前；带 -dirty 的一律不符
        return {"exists": True, "stale": not ok, "strict": True, "path": spec.origin,
                "reason": f"标识 {bid}，期望 {want}"}
    newer = _newest_rust_source_mtime() > Path(spec.origin).stat().st_mtime
    return {"exists": True, "stale": newer, "strict": False, "path": spec.origin,
            "reason": "Rust 源码比扩展新，请重新构建"}
```

   - `tests/conftest.py`：源码树里存在 `python/kvs3/_native.abi3.so` 时维持现有路径（本地开发）；不存在而 `kvs3` 已安装时不插入 `python/`，直接测安装包。因此不需要新的环境变量。
   - 删除 `KVS3_MOCKS3`、`KVS3_KVCAT` 两个旁路（`tests/support/harness.py:20-21`、`tests/env/tier1.sh:6-7`），统一为 `KVS3_BIN_DIR`（§3.7）；`docs/config-reference.md:390`、`docs/install-deploy.md:202` 同步修改。
   - 默认目录 `/tmp/opencode`（`tests/support/harness.py:185`）改为 `tempfile.mkdtemp`，并发运行互不覆盖。
5. **依赖与静态检查**：`pyproject.toml` 增加 `[project.optional-dependencies] test = ["pytest", "pytest-cov", "numpy"]`、`lint = ["ruff", "mypy"]`；由它生成带散列的 `ci/requirements-{test,lint}.txt`，以 `pip install --require-hashes` 安装。ruff 起步规则 `E4,E7,E9,F,B`；mypy 用非严格模式，`vllm.*` 设 `ignore_missing_imports = true` 与 `follow_imports = "skip"`（CI 未安装 vLLM，后者只对找得到的模块生效），并新增 `python/kvs3/_native.pyi`。现有告警数【待实测】，首日统计；修不完的按模块列入带到期日的豁免。
6. **`ci/check_docs.py`**：检查 `README.md`、`docs/`、`deploy/**/*.md` 中的相对链接与 `path:line` 引用是否存在。
7. **保护规则** `ci/ruleset-main.json`，由管理员执行一次 `gh api -X POST repos/{owner}/{repo}/rulesets --input ci/ruleset-main.json`：

```json
{"name":"main","target":"branch","enforcement":"active","bypass_actors":[],
 "conditions":{"ref_name":{"include":["~DEFAULT_BRANCH"],"exclude":[]}},
 "rules":[{"type":"deletion"},{"type":"non_fast_forward"},
  {"type":"pull_request","parameters":{"required_approving_review_count":1,"dismiss_stale_reviews_on_push":true,
   "require_code_owner_review":true,"require_last_push_approval":false,"required_review_thread_resolution":false}},
  {"type":"required_status_checks","parameters":{"strict_required_status_checks_policy":true,
   "required_status_checks":[{"context":"gate","integration_id":15368}]}}]}
```

   - `integration_id` 限定检查必须由 GitHub Actions 给出；不写时，任何有写权限的令牌都能伪造一个名为 `gate` 的成功状态。15368 为其应用编号【待核实：首日从任一检查记录的 `app.id` 读出】。
   - 运行记录里 14 次推送都来自同一账号（实测），而作者不能批准自己的 PR：直接按上式启用，任何 PR 都合不进去，又没有绕过名单。启用批准要求的前提是**至少两个有写权限的账号，且 `CODEOWNERS` 每一行都列出两人**。在此之前把 `required_approving_review_count` 设为 0、`require_code_owner_review` 设为 false，其余规则（只经 PR、`gate` 必过、禁止强推与删除）当日生效。

8. **趋势**：每周一次的 `ci/ci_stats.py` 经工作流 API 统计 30 天绿灯率与 PR p95；另有一个不阻塞的任务用最新 stable 跑 clippy，提前暴露下次升级的告警。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `.github/workflows/ci.yml`、`.github/actions/setup/action.yml` | 全部 | 重写为 6 个任务加 `gate` |
| `.github/workflows/baseline.yml`、`ci/build_artifacts.sh` | 历史提交的制品 | 新建 |
| `ci/gate.py`、`ci/gate.toml`、`ci/test-manifest/*.txt`、`ci/skip-allowlist.toml` | — | 新建 |
| `ci/pack_artifacts.py`、`ci/check_docs.py`、`ci/ci_stats.py`、`ci/ruleset-main.json`、`ci/tool-versions.toml`、`CODEOWNERS` | — | 新建 |
| `ci/pipeline.yml` | — | 删除 |
| `rust-toolchain.toml`、`.config/nextest.toml`、`Cargo.toml` | `channel = "1.98.0"`；`rust-version` | 新建、补充；`lint` 断言与 `deploy/docker/Dockerfile:2` 相同 |
| `pyproject.toml`、`python/kvs3/_native.pyi`、`ci/requirements-*.txt` | extras、`[tool.ruff]`、`[tool.mypy]` | 新增 |
| `tests/support/harness.py` | `native_build_status`、`MockS3`、`KVCat`、`require_binary` | 见设计 4 |
| `tests/conftest.py` | 路径注入、`pytest_sessionstart` | 见设计 4 |

**配置、指标、日志**：环境变量 `KVS3_BIN_DIR`、`KVS3_BUILD_ID`（§3.7）。gate 把错误清单写入任务摘要，每行一条、附任务名。

**兼容、开关与回滚**：不影响产品行为。应急时管理员可把规则集临时置为 `disabled`，合入后立即恢复，每次使用须开 issue 记录。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN01-1 | unit | gate 自测的 12 组输入 | 逐组输出预期错误数 |
| EN01-2 | e2e | 全新容器只装 `.github/workflows/ci.yml:27` 所列依赖后运行 `pytest tests/unit`；再按新流程运行 | HEAD 流程以 2 退出（回归用例）；新流程通过 |
| EN01-3 | e2e | 演示 PR：引入编译错误 | `artifacts` 失败，下游 `skipped`，`gate` 红 |
| EN01-4 | e2e | 演示 PR：一条断言改错 | `gate` 红并列出用例名 |
| EN01-5 | e2e | 演示 PR：打包时漏掉 `mocks3` | `py-integration` ≤10 s 报“缺少 …/mocks3”，`gate` 红 |
| EN01-6 | e2e | 演示 PR：删一条用例而不改清单；加一个 `pytest.skip` | 两次都红 |
| EN01-7 | e2e | 锁文件过期 | `artifacts` 在 `cargo metadata` 处失败 |
| EN01-8 | e2e | `workflow_dispatch no_cache=true` 连续 10 次 | 全绿 |
| EN01-9 | e2e | 直接推送 `main`；`gate` 红时点合并 | 均被拒绝 |
| EN01-10 | e2e | 以 HEAD 提交触发 `baseline.yml`，再从预发布附件取回 | 附件哈希与 `ARTIFACTS.toml` 一致；wheel 的 `__build_id__()` 是该提交的前缀；`gate` 未被触发 |

EN01-3…6 的运行链接与结论存入 `proof/red/ci-gate.json`，PR 关闭不合入。

**验收标准**：EN01-1…10 全部满足；白名单外 skipped 为 0；合入后首批 20 个 PR 的 p95 ≤15 分钟（KPI-60 的 PR 部分）；30 天绿灯率由 `ci_stats.py` 持续统计。

**任务拆分**：① 工作流、复合动作、制品打包与基线发布（1 日）；② gate.py、清单、自测（1 日）；③ 夹具与 conftest、依赖锁、ruff/mypy/shellcheck 清零（1 日）；④ 规则集、演示 PR、10 次无缓存运行、文档同步（1 日）。合计 4 日。

**风险**
- 38 条集成用例从未在 CI 上跑过，首次执行可能暴露真实失败【待实测】：属于产品缺陷的登记到 `proof/red/index.toml` 并指明修复项，不得以跳过处理。
- ruff、mypy 首次运行的告警量未知：超过半日工作量时先按模块豁免，由 EN-24 清零。
- 仓库套餐可能不支持规则集【待核实】：退回经典分支保护，判定项相同。
- 托管 runner 排队使 p95 超标：先看 `ci_stats.py` 的排队与执行拆分，再决定是否启用更大的 runner。

### EN-02 内嵌测试模块外移（纯移动）

**目标与关联问题**：RC-61。把 32 个源文件中的 34 个内嵌测试模块移到各 crate 的 `src/tests/`，让后续数据面与目录改动不再与上万行测试交错；引擎 `lib.rs` 降到约 4,376 行（推导）。

**现状**：`#[cfg(test)]` 起始行与用例数如下（实测计数，合计引擎 168、kvcat 104、common 75）。mocks3 的 20 条不移动：`crates/kvs3-mocks3/src/rustfs_rules.rs:140` 与 `crates/kvs3-mocks3/src/rustfs_rules.rs:144` 用相对路径 `include_str!`，且 EN-12 会重写该 crate。

| crate | 源文件（起始行，用例数） |
|---|---|
| kvs3-engine | `lib.rs`（4375，112）、`presence.rs`（571，14）、`config.rs`（538，5）、`get.rs`（1532，5）、`kvcat_client.rs`（384，4）、`budget.rs`（261，6）、`breaker.rs`（236，6）、`metrics.rs`（259，1）、`verify.rs`（92，2）、`slots.rs`（117，2）、`numa.rs`（118，3）、`rdma.rs`（571，4）、`sched.rs`（33，2）、`flags.rs`（21，2） |
| kvs3-kvcat | `state.rs`（2478，22）、`snapshot.rs`（1179，27）、`gc.rs`（1027，26）、`reconcile.rs`（510、678、828 三个模块，共 7）、`api.rs`（301，5）、`config.rs`（428，1）、`dwpd.rs`（318，6）、`shares.rs`（172，5）、`admin.rs`（25，1）；`profile_tests.rs` 已独立 |
| kvs3-common | `s3/http1.rs`（2241，25）、`s3/sigv4.rs`（706，8）、`s3/memory.rs`（338，6）、`key.rs`（393，10）、`ns.rs`（161，8）、`fuse16.rs`（234，7）、`proto.rs`（269，5）、`snapfmt.rs`（218，1）、`xxh3.rs`（64，5） |

**设计**

```rust
// crates/kvs3-engine/src/presence.rs 末尾；模块路径仍是 presence::tests
#[cfg(test)]
#[path = "tests/presence.rs"]
mod tests;

// crates/kvs3-common/src/s3/http1.rs：#[path] 相对本文件所在目录
#[cfg(test)]
#[path = "../tests/s3_http1.rs"]
mod tests;

// crates/kvs3-engine/src/lib.rs：落在 src/tests/mod.rs
#[cfg(test)]
mod tests;
```

- `reconcile.rs` 的 `tests`、`discovery_tests`、`durability_tests` 分别对应 `tests/reconcile.rs`、`tests/reconcile_discovery.rs`、`tests/reconcile_durability.rs`，模块名不变。
- 模块路径不变，`use super::*` 与用例全名因此都不变，`gate` 的清单无须修改，这本身就是一项校验。
- **搬移方法**：把模块花括号内的原文逐字写入新文件，再由 `cargo fmt` 去缩进。不得用 `sed` 去缩进：仓库里有 125 处原始字符串，其中 12 处跨行，10 处就在待移动的模块里（实测），行首空格属于字面量内容，rustfmt 不会动它们，`sed` 会。
- **校验脚本** `ci/verify_move.sh <base>`：对每个映射，取 `base` 中的模块体，单独 rustfmt 后与新文件逐字节比较；再比较两侧 `cargo nextest list --message-format json` 的用例集合。
- 本项须最先合入：其余 Rust 工作项在其后开分支。提交合入后，把提交号写入 `.git-blame-ignore-revs`（下一个 PR）。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| 上表 32 个源文件 | 34 个测试模块 | 模块体替换为三行声明 |
| `crates/{kvs3-engine,kvs3-kvcat,kvs3-common}/src/tests/*.rs` | — | 新建，内容为原模块体 |
| `ci/verify_move.sh`、`.git-blame-ignore-revs` | — | 新建 |

**配置、指标、日志**：无。

**兼容、开关与回滚**：不改变编译产物：release 构建不含 `cfg(test)`，wheel 与两个二进制的导出符号集合不变。可整体 revert。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN02-1 | unit | `ci/verify_move.sh <base>` | 34 个模块逐字节相等；用例集合相等，367 条 |
| EN02-2 | unit | 移动前后各跑一次全量用例 | 通过 360、忽略 7，两次相同 |
| EN02-3 | unit | `git diff --stat` 排除 `src/tests/` 与被删模块后 | 只剩每处三行声明 |
| EN02-4 | unit | `wc -l crates/kvs3-engine/src/lib.rs` | HEAD 为 11,710（回归用例，不满足上限）；移动后 ≤4,400 |

**验收标准**：EN02-1…4 通过；测试代码集中在 `src/tests/`，KPI-65 的覆盖率统计可按目录排除它们。

**任务拆分**：① 编写搬移与校验脚本，完成 common 与 kvcat（0.5 日）；② 引擎、全量校验、合入（0.5 日）。合计 1 日。

**风险**：合入前已打开的 Rust 分支会大面积冲突。安排在 P0 第一天，并在团队内冻结 Rust 合入半日。

### EN-05 真实 vLLM 0.35.0 契约套件 v1

**目标与关联问题**：RC-42；同时为 RC-64、RC-03 留下红色存档。完成后，GN-01 每晚用发布镜像里的真实 `TieringOffloadingManager` 驱动真实 `_native`，六个入口各有断言，skipped 为 0。

**现状**
- `tests/conftest.py:10-14` 把 mock 目录插到 `sys.path` 前部，`tests/conftest.py:31-36` 在收集期导入 mock 的类，所以 `tests/` 下任何用例都不可能碰到真实 vLLM。
- `MockManager`（`tests/support/harness.py:295`）没有引用计数、背压和延迟释放，测不出“完成项口径不对会触发背压”。`tests/engine/test_engine.py:414` 用 `list(c.failures) == [7]` 断言，恰好掩盖 `failures` 实为 `bytes`（RC-64）。
- `tests/real/test_real_components.py:186` 用 64 B 行。真实主层把行大小向上取整到页（`vllm-0.35.0:vllm/v1/kv_offload/cpu/spec.py:176-178`），共享区域再断言它是页大小的整数倍（`vllm-0.35.0:vllm/v1/kv_offload/cpu/shared_offload_region.py:175`），因此**真实 manager 上最小的行是 4 KiB**。
- 可行性依据：`VLLM_TARGET_DEVICE=cpu` 强制选择 CPU 平台（`vllm-0.35.0:vllm/platforms/__init__.py:240-248`），缺少 CPU 算子库时只跳过（`vllm-0.35.0:vllm/platforms/cpu.py:689-725`）；`get_manager()` 只建共享内存与主层，不触碰加速器（`vllm-0.35.0:vllm/v1/kv_offload/tiering/spec.py:397-513`）。由此推断 CUDA 镜像可在无 GPU 机器上构造 manager【待实测：首日第一件事；若失败，GN-01 改挂到 `kvs3-gpu`，用例不变】。

**设计**

1. **运行环境**：`ci/images/vllm-contract/Dockerfile` 以 `deploy/docker/Dockerfile:1` 的同一摘要为基础，只补装 pytest 及其纯 Python 依赖（带散列、`--no-deps`），不改动镜像内任何现有包；`VLLM_TARGET_DEVICE=cpu`，`--shm-size=8g`。wheel 取自 `ci` 工作流在 `main` 上最近一次成功运行的附件，以 `--no-deps` 安装。全部夜间任务共用 `ci/fetch_artifacts.sh`：
   - 缺省：`gh run list --workflow ci.yml --branch main --event push --status success --limit 1 --json databaseId,headSha` 得到运行号与提交号，`gh run download` 下载并核对 `MANIFEST.json`，把提交号写入 `KVS3_BUILD_ID`，再把测试代码切换到同一提交。最后一步不可省：`main` 最新一次运行失败或未结束时，工作流检出的用例会比制品新，差异会被误判为产品缺陷。
   - `--baseline <提交>`：从预发布 `baseline-<前 12 位>` 下载，核对 `ARTIFACTS.toml` 中的哈希；测试代码仍用当前版本，配置改用包内 `config/`。
   - 调用方工作流须声明 `permissions: {contents: read, actions: read}`，缺后者时附件接口返回 403。
2. **隔离**：`tests/vllm_contract/pytest.ini` 使该目录成为 rootdir，pytest 因此不会向上加载 `tests/conftest.py`。会话级夹具再做三项自检：

```python
@pytest.fixture(scope="session", autouse=True)
def real_vllm():
    import vllm
    from vllm.v1.kv_offload.tiering.base import SecondaryTierManager
    from vllm.v1.core.kv_cache_utils import init_none_hash
    from vllm.utils.hashing import sha256_cbor
    from kvs3.vllm_tier import RustFSKVTier
    assert "mock_vllm" not in vllm.__file__
    assert vllm.__version__.split("+")[0] == "0.35.0"
    assert SecondaryTierManager in RustFSKVTier.__mro__
    init_none_hash(sha256_cbor)      # 不调用则 NONE_HASH 未定义，引擎整体退化为只答 MISS
```

   最后一行不可省：`compat.none_hash()` 在缺失时返回空串（`python/kvs3/compat.py:89-91`），引擎把空值当作不匹配（`crates/kvs3-engine/src/lib.rs:4156-4160`），全部断言会“因为什么都没发生”而通过。
3. **驱动器**：按 vLLM 调度器的调用次序操作真实对象，不启动引擎。前缀扫描直接复用真实的 `_maximal_prefix_lookup`，避免自写一份扫描规则。

```python
class ManagerDriver:                                     # tests/vllm_contract/driver.py（新建）
    def __init__(self, tier_cfg, *, row=4096, rows=64, tpc=64, engine_id):
        self.tpc = tpc
        self.spec = TieringOffloadingSpec(OffloadingConfig(
            groups=(OffloadingGroupConfig(tokens_per_block=tpc, layer_names=("l0",), group_id=0),),
            worker_kv_bytes_per_block=row, enable_kv_cache_events=True,
            extra_config={"cpu_bytes_to_use": row * rows, "secondary_tiers": [tier_cfg]},
            engine_id=engine_id, model=OffloadingModelConfig(name="contract/model", dtype="bfloat16"),
            cache=OffloadingCacheConfig(tokens_per_hash=tpc, blocks_per_chunk=1),
            parallel=OffloadingParallelConfig(rank=0, world_size=1, local_world_size=1, tp_size=1, pp_size=1,
                pcp_size=1, dcp_size=1, data_parallel_index=0, data_parallel_size=1,
                data_parallel_rank_local=None, is_parallelism_agnostic=True)))
        self.mgr = self.spec.get_manager()
        self.tier = self.mgr.secondary_tiers[0]
        self.rows = np.asarray(self.mgr.primary_tier.get_kv_memoryview())     # (rows, row)
        self.sched = object.__new__(OffloadingConnectorScheduler)             # 只借用扫描方法
        self.sched.manager, self.sched._req_status = self.mgr, {}
        self.sched._events_tracker = SimpleNamespace(record_lookup=lambda *a, **k: None)

    def new_request(self, rid, keys, prompt_tokens, params=None):
        self.sched._req_status[rid] = SimpleNamespace(req=SimpleNamespace(num_computed_tokens=0,
            num_in_flight_tokens=0, num_prompt_tokens=prompt_tokens, num_tokens=prompt_tokens))
        ctx = _VllmReqContext(req_id=rid, kv_transfer_params=params, _scheduler=self.sched)
        for i, k in enumerate(keys):
            ctx.set_offload_key_position(k, (i + 1) * self.tpc)
        with self.mgr.lock:
            self.mgr.on_new_request(ctx)
        return ctx

    def prefix(self, ctx, keys):                          # 命中行数；None 表示本步延后
        with self.mgr.lock:
            return self.sched._maximal_prefix_lookup(
                keys, ctx, self.sched._req_status[ctx.req_id].req, None, 0)

    def store(self, ctx, keys, fill):
        with self.mgr.lock:
            out = self.mgr.prepare_store(keys, ctx, trigger=StoreTrigger.ON_COMPUTE)
            assert out is not None, "主层没有可用槽位"
            for k, cid in zip(out.keys_to_store, out.store_spec.chunk_ids):
                self.rows[int(cid)] = fill(k)
            if out.keys_to_store:                         # 键已全部在主层时没有待完成的写入，再调用会触发断言
                self.mgr.complete_store(out.keys_to_store, ctx, trigger=StoreTrigger.ON_COMPUTE)

    def step(self, new=()):
        with self.mgr.lock:
            self.mgr.on_schedule_end(ScheduleEndContext(new_req_ids=new, preempted_req_ids=()))

    def reset_primary(self):                              # 只清主层，冷层内容保留
        with self.mgr.lock:
            self.mgr.reset_cache()
            self.mgr.on_reset_flushed()

    def close(self):
        self.rows = None                                  # numpy 视图还在时，主层释放 memoryview 会抛 BufferError
        self.mgr.shutdown()                               # 不得持有 mgr.lock
```

   `run_until_idle(timeout)` 反复 `step()` 直到 `has_pending_work()` 为假，超时抛错并打印 `mgr._jobs`。三处约束的依据依次为 `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1117`、`vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:243`、`vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1417-1421`。
4. **两种引擎**：`fake` 为可注入任意完成项的 `FakeEngine`，从 `tests/conftest.py:107` 起的四个类移到不依赖 vLLM 的 `tests/support/fake_engine.py`，mock 用例与契约套件共用；`native` 为真实 `_native`＋真实 kvcat＋mocks3（EN-01 制品）。凡涉及 FFI 类型的断言必须两种都跑。
5. **覆盖矩阵**（26 条；行大小 4 KiB，另有 1 MiB 与 20 MiB 各一条整链路）：

| 入口 | 用例要点 |
|---|---|
| `lookup` | 全命中；中间缺一行只计前缀；tentative 使本步延后；引擎未就绪为 MISS；同一请求重复扫描结论稳定 |
| `submit_load` | 全部成功且逐字节相等；部分成功时主层只出现成功的键；校验失败；截止期；引用计数归零 |
| `submit_store` | 成功；busy、tombstoned、预算拒绝；已存在；只读实例不收到作业；字节数口径 |
| `get_finished_jobs` | 每个作业恰好一次；一次返回多项；迟到与未知作业号不使 manager 断言失败 |
| `drain_jobs` | 有在途读、写、排队作业时调用；返回后向全部槽位写入标记，1 s 内不得改变 |
| `reset_cache` | 有在途作业时不触发断言；之后查找为 MISS，`on_reset_flushed()` 后恢复；关闭后 `/dev/shm` 无残留 |

6. **红色断言**
   - RC-64：以另一实例名经 HTTP claim 同一批键，再让本实例写 3 个作业（`trust_client_hints=all`、请求类别 `shared`，首次出现即写，不依赖 frontier 计数）。断言 `tier.bp_detector.stats["consecutive_store_failures"] == 0`、`is_under_pressure()` 为假、级联失败计数为 0。HEAD 上三次“busy”被记成三次层失败，达到阈值 3 后进入背压（`vllm-0.35.0:vllm/v1/kv_offload/tiering/backpressure.py:368-384`）。两点约束：① 用例自行配置 `failure_threshold=3`，不取自模板。CS-02 会把该键从模板删除，而它为空时 `on_store_failed` 直接返回（`vllm-0.35.0:vllm/v1/kv_offload/tiering/backpressure.py:374-375`），断言恒真、什么也测不到。② 只登记 `[native]` 变体：`FakeEngine` 的 `failures` 是列表，HEAD 上也能通过，登记为红会成为意外变绿。
   - RC-03：2,048 键，**前** 384 个为他人 claim，其余未写入。次序不能颠倒：已发布的行若排在前面，64 行的主层会先被提升占满，扫描提前结束。以转发全部属性的代理 `CountingEngine` 替换 `kvs3._native.Engine`，对 `present_flags_packed`、`contiguous_present_packed`、`maybe_present_for_write_packed`、`admission_probe`、`tentative_probe` 计数，只统计键数 ≥1,024 的调用，断言每步次数在 1–2 之间。上限 2 即 DP-09、DP-10 各一次探测；下限 1 防止接口改名后断言空转。HEAD 每遇到一个 tentative 键就清空批次（`python/kvs3/vllm_tier.py:371`），下一个键重建，故为 384 次以上；按单次 343 µs（实测，`dev-docs/R3_PROFILE_2026-12-23.md`）折合每步约 132 ms（推导）。这里判次数而不判时间，不受机器噪声影响；时间阈值 2 ms 由 GN-05 判定，墙钟值一并写入存档。
7. **存档**：两条断言对 HEAD 制品运行，`ci/red.py archive` 把用例名、实际值、阈值写成结果记录；收集钩子按 `proof/red/index.toml` 自动加严格 xfail（§2.3）。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `tests/vllm_contract/{pytest.ini,conftest.py,driver.py,test_*.py}` | — | 新建 |
| `tests/support/fake_engine.py`、`tests/conftest.py` | `FakeEngine`、`FakePackedEngine`、`FakeTypedEngine`、`FakePackedGetEngine` | 移出，conftest 改为导入 |
| `ci/images/vllm-contract/Dockerfile`、`ci/requirements-contract.txt` | — | 新建 |
| `.github/workflows/nightly-contract.yml`、`ci/fetch_artifacts.sh` | GN-01 | 新建 |
| `ci/red.py`、`tests/support/redlist.py`、`proof/red/index.toml`、`proof/red/RC-64.json`、`proof/red/RC-03.json` | — | 新建 |
| `tests/real/test_real_components.py`、`tests/env/tier3_real.sh` | — | 删除：四条用例分别由本套件、GN-11、EN-09、CS-05 接替 |

**配置、指标、日志**：无产品侧改动。套件的行大小、行数、引擎种类用 pytest 命令行选项给出，不用环境变量。

**兼容、开关与回滚**：只含测试。DP-01 可能先于本项合入，所以存档只认 HEAD 制品；此时 RC-64 直接以 `state="green"` 登记，并附 HEAD 的红色存档。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN05-1 | contract | 设计 5 的 26 条 | 全部通过，skipped 0 |
| EN05-2 | contract | HEAD 制品跑 RC-64 断言 | 失败：连续失败数为 3（回归用例） |
| EN05-3 | contract | HEAD 制品跑 RC-03 断言 | 失败：每步 ≥384 次（回归用例） |
| EN05-4 | unit | 把 mock 目录塞进 `sys.path` 首位再启动 | 会话夹具立即失败 |
| EN05-5 | unit | 把已修复的 RC-64 仍登记为 `red` | 严格 xfail 判红，提示改登记 |

**验收标准**：六个入口全部覆盖且 skipped 为 0（KPI-61 首版）；两条红色断言入档；DP-01 合入后 RC-64 转绿；GN-01 连续 3 晚全绿，单次 ≤15 分钟。

**任务拆分**：① 容器可行性、隔离与会话夹具（1 日）；② 驱动器与 fake 引擎用例（1 日）；③ native 用例、排空与重置（1 日）；④ 红色存档、夜间任务、旧用例清理（1 日）。合计 4 日。

**风险**
- 使用了 `_maximal_prefix_lookup`、`_VllmReqContext` 等私有符号：版本固定在 0.35.0，EN-19 把它们纳入符号快照。
- 镜像约十余 GB【待实测】：runner 本地预拉，按摘要校验。

### EN-06 零拷贝对端、引擎基准与 HEAD 基线

**目标与关联问题**：RC-43；为 RC-04、RC-79 留红色存档。完成后，任一提交可在 30 分钟内得到引擎读路径的吞吐、整机 CPU、缺页与尾延迟，且数值不受对端限制。

**现状**
- 唯一的基准在 Python 进程里串起 mocks3 与假目录（`benches/loopback_bench.py:38-73`）。mocks3 每次 GET 要克隆一次对象（`crates/kvs3-common/src/s3/memory.rs:96-103`）再克隆一次正文（`crates/kvs3-mocks3/src/api.rs:299`），对端本身就是瓶颈。
- 每个作业一个键（`benches/loopback_bench.py:139`），单作业内的并行度从未被测到；`run_get_job` 用 `FuturesUnordered` 在一个任务里轮询全部对象（`crates/kvs3-engine/src/get.rs:1446-1454`）。
- 槽区是 `bytearray`（`benches/loopback_bench.py:67`），已被触碰过，看不到真实部署中 `populate=False` 映射的首轮缺页。

**设计**

1. **crate `kvs3-bench`**（新建，不进发布制品），三个可执行文件与一个 Python 驱动：

| 组件 | 作用 |
|---|---|
| `benchpeer` | S3 协议对端。`kv/` 正文来自 memfd，用 `sendfile` 发送，用户态零拷贝；可按对象注入故障 |
| `nullrecv` | 只收不拷：`recv(…, MSG_TRUNC)` 在内核直接丢弃数据。用于对端自检与 L2 测量 |
| `hoststat` | 采样整机 CPU、进程 CPU、缺页、重传，生成环境指纹 |
| `py/engine_bench.py` | 加载发布 wheel 的 `_native.Engine`，按生产方式提交与轮询 |

   驱动用 Python 而不用 Rust，因为 §5.3 要求测制品，而 `_native` 的生产调用者就是 Python。它只依赖不导入 vLLM 的 `kvs3.config`；`kvs3.namespace` 会导入 vLLM（`python/kvs3/namespace.py:8`），所以驱动自行按 `python/kvs3/namespace.py:14-15`、`python/kvs3/namespace.py:57` 的规则生成 `ns_json`。`blake3`、`xxhash` 两个 Python 包放入 `bench` extra 并锁定散列。`sendfile`、`MSG_TRUNC`、`/proc` 相关代码置于 `cfg(target_os = "linux")` 之下，其他平台编译为提示后退出的空壳，开发机上的 `cargo check --workspace` 不受影响。

2. **benchpeer**
   - 每种行大小预生成 16 份正文并预算 xxh3：20 MiB 时共 320 MiB，大于末级缓存，读侧会真实访问内存。
   - 响应头由路径推出：`kv/{ns}/{h0h1}/{h2h3}/{kid}.kv` → `kv-ns={ns}`、`kv-key={kid}`、`kv-parent=-`、`kv-xxh3=<第 hash[0] mod 16 份正文的值>`，正好满足引擎的校验（`crates/kvs3-common/src/s3/http1.rs:698-745`）。需要真实父键链时，用 `PUT /_peer/parents` 上传“键→父键”表。
   - `kv/` 以外的键与 `kv/_kvs3_probe/` 前缀存小型内存表。后者是引擎的健康探针键（DP-02、DP-06），按路径合成正文会使恢复探测得不到 200，端点摘除后不再恢复；注入规则带 `every` 时不选中探针键。内存表支持 GET、HEAD、LIST、带 `If-Match` 与 `If-None-Match: *` 的 PUT、`POST ?delete`，因此真实 kvcat 可以拿它当存储启动。后两项不可省：kvcat 只用批量删除接口（`crates/kvs3-common/src/s3/http1.rs:2106-2128`）；不认条件头时 AV-02 的自检会判为 `degraded`，R5.2 起无法启用 v2 状态。`kv/` 的 LIST 恒为空；其余 `kv/` 键的 PUT 正文以 `MSG_TRUNC` 丢弃。不验签（客户端签名开销仍在）。

```rust
async fn sendfile_range(s: &TcpStream, fd: RawFd, mut off: i64, end: i64) -> io::Result<()> {
    while off < end {
        s.writable().await?;
        let r = s.try_io(Interest::WRITABLE, || {
            let want = ((end - off) as usize).min(1 << 20);
            // SAFETY: fd 为本进程持有的 memfd，off 指向栈变量；sendfile 只推进 off
            let n = unsafe { libc::sendfile(s.as_raw_fd(), fd, &mut off, want) };
            if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
        });
        match r {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
```

   - 响应头用 `send(…, MSG_MORE)` 发出，与正文首段合并成一个段。
   - **注入规则** `POST /_peer/rules`（JSON，整体替换）：

```json
{"rules":[{"id":"s1","match":{"key_prefix":"kv/","every":512,"offset":3,"method":"GET"},"times_per_key":1,
           "action":{"type":"stall","after_bytes":1048576,"ms":60000}}]}
```

   选择按对象进行：`u64(hash[0..8]) % every == offset`，与请求次序无关，重跑可重复；`times_per_key` 限制同一对象触发次数，使“重试后成功”可测。

| `type` | 行为 |
|---|---|
| `stall` | 发送 `after_bytes` 后停 `ms` 毫秒 |
| `truncate` | 发送 `after_bytes` 后正常关闭（FIN） |
| `error` | 返回 `status`、`code`，可带 `retry_after_s` |
| `reset` | 发送 `after_bytes` 后以 `SO_LINGER=0` 关闭（RST） |
| `blackhole` | 接受连接，永不应答，直到对方关闭 |
| `delay`、`rate`、`corrupt` | 首字节前延迟；限速；翻转指定偏移的字节（此时走用户态写） |

3. **自检与有效性**：每次测量前先在对端所在主机经环回用 `nullrecv` 打 5 s，得 ≥1.3 倍链路（14.95 GB/s，推导）才继续，以确认瓶颈不在对端。测量期间对端各工作线程 CPU ≤80%，否则结果 `valid=false`。同机环回时对端与引擎用不相交的 CPU 集合，并绑到槽区所在 NUMA 节点。
4. **CPU 口径**：整机取 `/proc/stat` 的非空闲增量（含 softirq），扣除测量前 10 s 的空载速率；除以交付字节得 `cpu_s_per_gb_host`。环回时对端 CPU 也在同一台机器上，`cpu_s_per_gb_host` 扣除对端进程的 utime＋stime，并在记录中标 `path="loopback"`；KPI-03 只认 `100gbe`。
5. **引擎驱动**：槽区为 `/dev/shm` 下的共享映射且不预填，与 vLLM 一致；第一轮（逐页缺页）与稳态分开记，场景名分别加后缀 `-first`、`-steady`。每个作业用不同的键（`blake3(seed ‖ i)`）。轮询间隔 200 µs。结束后抽 1% 的行复算 xxh3，与期望值不符即 `valid=false`。
6. **场景**：

| 场景 | 行 × 每作业键数 | 并发作业 × 进程 | 用途 |
|---|---|---|---|
| `get-512x20m-1job` | 20 MiB × 512（32K token，10.74 GB） | 1 × 1 | KPI-01、KPI-03、KPI-04，RC-04 |
| `get-128x20m-1job` | 20 MiB × 128（8K token） | 1 × 1 | 短请求 |
| `get-512x20m-6job` | 20 MiB × 512（槽区 64 GB） | 6 × 1 | 作业间并行 |
| `get-512x16m-1job`、`get-4096x1.75m-1job` | 16 MiB、1.75 MiB | 1 × 1 | 行大小敏感度 |
| `get-32x20m-16proc` | 20 MiB × 32 | 1 × 16 | KPI-02 的 L3 对照 |
| `get-1x20m-1job` | 20 MiB × 1 | 1 × 1 | KPI-05 空载基线 |
| `put-32x20m-1job` | 20 MiB × 32 | 1 × 1 | 写路径 |
| `blackhole-1ep` | 20 MiB × 128 | 1 × 1 | RC-79 |

   `blackhole-1ep`：稳态 10 s 后把全部 `kv/` GET 设为 `blackhole`。驱动逐个模拟冷命中：`read_ready()` 为真则提交作业、截止期取 `max(300 ms, β·T_rec)`，等待结束后加上 T_rec(8K)=0.445 s 作为 TTFT。断言为黑洞开始 1 s 后的每个请求额外等待 ≤0.1·T_rec。HEAD 把截止期超时记为 CANCELLED 而不计入熔断（`crates/kvs3-engine/src/get.rs:640-642`），每个请求都等满截止期，TTFT 约为重算的 2 倍（推导）。
7. **重复性**：同一提交、同一场景连续 10 次，稳态吞吐变异系数 <1.5%。不达标先查调频、中断绑核与 NUMA，再查是否有其他负载；不得靠取最优值解决。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-bench/`（`Cargo.toml`、`src/bin/{benchpeer,nullrecv,hoststat}.rs`、`src/{rules,bodies,hostcpu}.rs`、`py/engine_bench.py`） | — | 新建；加入 `Cargo.toml` 的 workspace 成员，不在默认构建的制品列表中 |
| `proof/env/`、`proof/baselines/head/`、`proof/red/{RC-04,RC-79}.json` | — | 新建 |
| `pyproject.toml`、`ci/requirements-bench.txt` | `bench` extra | 新增 |
| `benches/loopback_bench.py` | — | 删除，由上述驱动取代；`benches/profile_segments.py` 保留到段特性重做（CS-06），`benches/run_g0.sh` 由 EN-13 取代 |

**配置、指标、日志**：无产品侧改动。输出 `kvs3-result/1`（§2.1）。

**兼容、开关与回滚**：只含测试。`benchpeer` 默认只监听回环；绑定其他地址须显式 `--listen`，且启动时打印“无鉴权，仅限测试网”。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN06-1 | perf | `nullrecv` 64 连接对 `benchpeer`，环回 30 s | ≥14.95 GB/s；对端 CPU ≤80% |
| EN06-2 | engine | 每种注入各跑一组 32 行的作业，HEAD wheel 读取。行数不得超过在途上限：HEAD 在首个失败后停止派发（`crates/kvs3-engine/src/get.rs:1488-1490`），未派发的行也记为失败 | 引擎完成项不少不多；失败行与规则选中的对象集合一致 |
| EN06-3 | engine | 随机 10% 对象 `corrupt` | 无错误行被报为成功 |
| EN06-4 | perf | `get-512x20m-1job` 连续 10 次 | 变异系数 <1.5% |
| EN06-5 | perf | HEAD 跑 `get-512x20m-1job` | 断言 ≥10.35 GB/s 失败并入档（RC-04 回归用例） |
| EN06-6 | perf | HEAD 跑 `blackhole-1ep` | 断言失败并入档（RC-79 回归用例） |
| EN06-7 | unit | `hoststat` 对固定时长的忙循环 | CPU·s 误差 ≤2% |

**验收标准**：EN06-1…7 通过；KPI-01、KPI-03、KPI-04、KPI-05 的测量方法就绪（达标由数据面各项负责）；HEAD 的吞吐、整机 CPU·s/GB、缺页数入库；裸机未到位时以 `path="loopback"` 入库，到位后一周内补测 `100gbe`。

**任务拆分**：① `benchpeer` 发送路径与内存表（1 日）；② 注入规则与 `nullrecv`（1 日）；③ `hoststat`、指纹、结果记录（1 日）；④ `engine_bench.py` 与场景（1 日）；⑤ 重复性调优、HEAD 基线与红色存档（1 日）。合计 5 日。

**风险**
- 环回上 `sendfile` 与 `MSG_TRUNC` 的组合能否达到 14.95 GB/s 取决于核数【待实测】：不足时增加对端线程；仍不足则只在双机上测，环回结果只作相对比较。
- 环回没有网卡中断与分段卸载，CPU 数值偏乐观，因此不得用于 KPI-03。

### EN-07 kvcat 规模负载器与 HEAD 基线

**目标与关联问题**：RC-43；为 RC-25、RC-26 留红色存档。完成后可在一台机器上对 1M–10M 对象、100 个实例的目录做开环压测，并能证明目录与对象桶一致。

**现状**
- 规模观测只有 4 个默认忽略的用例，键是短顺序串（`crates/kvs3-kvcat/src/profile_tests.rs:42`），与真实的 64 位十六进制散列差别很大，内存与压缩率都不可用。
- 状态以单个对象写出（`crates/kvs3-kvcat/src/snapshot.rs:362`），写时不限大小，读回受 64 MiB 限制（`crates/kvs3-common/src/s3/http1.rs:116`）；加载失败重试 12 次、退避合计 211 s 后以 2 退出（`crates/kvs3-kvcat/src/main.rs:109-127`）。
- 快照构建期间 `seq` 变化即作废，最多 4 次（`crates/kvs3-kvcat/src/state.rs:1500-1550`），随后 `/snapshot` 返回 503（`crates/kvs3-kvcat/src/api.rs:118`、`crates/kvs3-kvcat/src/api.rs:129`）。
- mocks3 承载不了规模：单个 PUT 上限 512 MiB（`crates/kvs3-mocks3/src/api.rs:432`），开启持久化时每次 PUT 重写整份 JSON（`crates/kvs3-mocks3/src/store.rs:186-202`）。

**设计**

1. **crate `kvs3-loadgen`**（新建），一个可执行文件，六个子命令：`gen-state`、`vs3`、`drive`、`record`、`compare`、`audit`。链接 `kvs3_kvcat` 库以复用 `Obj`、`NsState`、`PersistedWal` 的真实序列化，不手写字段名；对象用不带缺省补全的结构体字面量构造，新增字段而未赋值时编译失败，EN-31 在此之上增加 `--sentinel` 与 `dump`。引擎的目录客户端在 cdylib 内且依赖 Python，无法链接，协议请求用 `kvs3_common::proto` 类型与 `kvs3_common::s3::http1` 的连接池重写。
2. **确定性键流**：`hash(i) = blake3("kvs3-load\0" ‖ seed ‖ i)`，每 400 个对象为一组：16 行共享前缀，后接 8 条各 48 行的分支，模拟“系统提示＋会话”，叶子占 2%。父子关系与子节点数都能由 `i` 直接算出，生成、列举、审计三方无须交换数据：

```rust
/// i → 父对象下标；None 为根
fn parent(i: u64) -> Option<u64> {
    let (g, j) = (i / 400 * 400, i % 400);
    match j {
        0 => None,
        1..=15 => Some(g + j - 1),
        _ if (j - 16) % 48 == 0 => Some(g + 15),      // 每条分支的首行接在共享前缀末尾
        _ => Some(g + j - 1),
    }
}
fn children(i: u64) -> u32 {
    match i % 400 { 0..=14 => 1, 15 => 8, j if (j - 16) % 48 == 47 => 0, _ => 1 }
}
```

3. **`gen-state --format v1 --objects N`**：流式写 `zstd(JSON)`，常数内存。现有 `PersistedNsState` 的两个大字段是 `HashMap`（`crates/kvs3-kvcat/src/snapshot.rs:118-132`），直接复用就得先在内存里建好全部对象，10M 时约需 7–9 GB（推导）。所以把它泛型化为 `PersistedNsState<O = HashMap<String, Obj>, C = HashMap<String, u32>>`：kvcat 用缺省参数，行为不变；生成器传入只实现 `Serialize`、逐条产出的流式表，字段名仍来自同一个派生实现。必填字段全部写出，`claims`、`frontier` 为空表。
   - 体积：HEAD 格式约 130 B/对象（实测），10M 约 1.3 GB；CP-02 把 `child_count` 写成空表后约 100 B/对象，10M 约 954 MiB（推导）。生成单线程约 1 分钟【待实测】。
   - **10M 档不用 v1 承载**：954 MiB 距 CP-02 的写出上限 960 MiB 不足 1%，再写入约 6.6 万个对象就被拒绝写出，加载后常驻 7–9 GB（推导）。GN-04 的 10M 档在 CP-11 合入、`--format v2` 可用后启用，此前只跑 1M 与 5M。
4. **`vs3` 虚拟对象存储**：为 kvcat 提供 S3 端点。元数据键真实落盘为文件，正文流式收发，无大小上限；元数据 PUT 遵守 `If-Match`、`If-None-Match: *`（语义同 EN-12），否则 R5.2 起的 kvcat 判定存储为 `degraded`，v2 状态与 10M 档都无法启用。`kv/` 是虚拟的：LIST、HEAD、DeleteObjects 由键流与一张位图回答，不存正文。
   - 启动时计算全部散列并排序 `(前 8 字节, 下标)`：10M 对象占 120 MB，约 3 s（推导）；位图 1.25 MB。翻页用二分定位。
   - 可注入每操作延迟、错误率、DeleteObjects 逐键失败；同时应答 `/_mock/usage` 与 `/_mock/write_bytes`，因为测试配置的用量来源是 `mock`（`crates/kvs3-kvcat/src/dwpd.rs:263-265`）。规模场景把 kvcat 的 `total_bytes` 设为 10¹⁵，避免水位淘汰干扰测量。
   - `drive` 的“模拟上传”向 `vs3` 发送只有元数据、没有正文的 PUT，`vs3` 据此置位；键流按 `--capacity`（起始数＋预计新增）一次算好，新增键同样能定位。`gen-state` 直接造出的对象没有经过上传，须以 `--present 0..N` 把对应位预先置 1，否则审计会把整个目录报为 `missing`。
   - 这样 10M 目录不必真的上传 10M 个对象；真实 RustFS 的列举与删除速率由 EN-13 单独测量。
5. **`drive` 开环负载**：请求按计划时刻发出，时延从**计划时刻**起算；处理不过来时积压会如实计入，不会因客户端等待而少报。每个虚拟实例的行为取自引擎源码：

| 请求 | 频率 | 依据 |
|---|---|---|
| register、snapshot | 启动时；410 后重取 snapshot | `crates/kvs3-engine/src/lib.rs:1920`、`crates/kvs3-engine/src/lib.rs:1746` |
| heartbeat | 1 Hz；DP-07 后有积压的实例为 4 Hz，用 `--heartbeat-hz` 设定 | `crates/kvs3-engine/src/lib.rs:2602` |
| delta | 1 Hz；DP-11 后长轮询 | `crates/kvs3-engine/src/lib.rs:2516` |
| report | 1 Hz，仅在非空时 | `crates/kvs3-engine/src/lib.rs:2822` |
| claim → 模拟上传 → publish | 舰队合计 59.3 行/s（16 MiB 行、写预算 0.996 GB/s，推导），每作业 8–512 行 | §1 的写预算 |

   初相随机错开。`--scale k` 把写入与上报放大 k 倍。样本以 u32 微秒存入预分配数组，结束后排序取精确分位。可见性延迟在同一进程内测：发布应答时刻到各虚拟实例从增量中看到该键的时刻。
6. **`record` 与 `compare`**：`record` 是引擎与 kvcat 之间的直通代理，记录路由、方法、请求与应答字节、时刻。用 4 个真实引擎跑 10 分钟得到基准画像，`compare` 比较每路由的请求占比、速率、正文大小中位数，三项相对差均 ≤10% 才算负载可信；结果入库，协议改动后重录。
7. **`audit` 双向审计**：

```rust
/// 只报告间隔 window 的两次审计都存在的偏差：在途的发布与删除会在两次之间收敛
async fn audit(cat: &CatalogView, s3: &dyn ObjectStore, window: Duration) -> Result<Report, AuditError> {
    let first = diff(cat.load().await?, list_sorted(s3).await?);
    if first.is_empty() { return Ok(Report::clean()); }
    tokio::time::sleep(window).await;
    Ok(diff(cat.load().await?, list_sorted(s3).await?).intersect(&first))
}
```

   `cat.load()` 从元数据桶读取持久化状态并重放 WAL（复用 `apply_wal_to_ns`，`crates/kvs3-kvcat/src/snapshot.rs:180`；v2 改用 CP-10 的读取函数），不信任进程内存。`diff` 是两个有序流的归并：v1 流式解析时只保留键、长度、xxh3 共 48 B 再排序（5M 对象约 240 MB），v2 按 256 个分片逐片归并。偏差分三类：`missing`（目录有而对象无；v2 中带“待复核”标记的条目尚未核对对象，不计入，CP-12）、`orphan`（对象有而目录无，宽限期内的墓碑除外）、`mismatch`（长度不符，另抽 1% HEAD 比对 xxh3 元数据）。`window` 默认 120 s，须大于持久化间隔与宽限期之和。退出码 0 为零偏差，1 为有偏差，2 为无法完成（`Err`，如列举中断），不得当作“无偏差”。
8. **红色存档**
   - RC-25：空目录启动 HEAD kvcat → 以每次 4,096 条发布 1M 个 durable 对象（约 0.9 MB 正文，低于 axum 默认的 2 MiB）→ SIGTERM → 重启。断言 120 s 内 `/v1/healthz` 返回 200 且快照键数为 1M。HEAD 写出约 130 MB 状态（推导），重启约 211 s 后以 2 退出。发布不要求先 claim（`crates/kvs3-kvcat/src/state.rs:1875-1902`），因此可以批量灌入。
   - RC-26：灌入 3M 对象后以 10 次/s 发布，同时每秒取一次 `/snapshot`，共 300 次。断言成功率 ≥99.9%。HEAD 在 5 次/s 时已只有 2%–39%（推导，引用 RC-26）。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-loadgen/`（`src/main.rs`、`keys.rs`、`gen_state.rs`、`vs3.rs`、`drive.rs`、`record.rs`、`audit.rs`） | — | 新建；加入 workspace |
| `crates/kvs3-kvcat/src/snapshot.rs` | `PersistedNsState`、`decode_wal_bytes` | 前者加两个带缺省的类型参数；二者改为 `pub`，供生成与审计复用 |
| `crates/kvs3-kvcat/src/profile_tests.rs` | 4 个用例 | 删除，白名单同步减 4 条 |
| `proof/baselines/head/`、`proof/red/{RC-25,RC-26}.json` | — | 新增 |

**配置、指标、日志**：无产品侧改动。`drive` 的指标名：`claim_ms_p99|p999`、`claim_timeout_ratio`（>1,000 ms）、`snapshot_success_ratio`、`snapshot_ms_p99`、`delta_visible_ms_p99`、`rss_bytes_peak`、`startup_s`。

**兼容、开关与回滚**：只含测试。`vs3` 不验签，默认只监听回环。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN07-1 | unit | 键流前 10⁶ 个：重算 `children` 与 `parent` 的互逆关系 | 一致；叶子占 2% |
| EN07-2 | unit | `gen-state` 100k → `NsState` 反序列化 → `rebuild_indexes`；同一批对象再用 kvcat 自身的写出函数编码 | 对象数、子节点数、叶子数与键流一致；两份 JSON 解析后相等 |
| EN07-3 | contract | HEAD kvcat 加载 400k 对象状态（约 52 MB） | ≤60 s 可服务，键数正确 |
| EN07-4 | perf | RC-25 流程，HEAD | 断言失败，退出码 2，入档（回归用例） |
| EN07-5 | perf | RC-26 流程，HEAD | 断言失败，成功率入档（回归用例） |
| EN07-6 | perf | `gen-state --objects 10000000` | ≤10 分钟；RSS ≤500 MB |
| EN07-7 | contract | 录制与 `drive` 画像比较 | 三项相对差 ≤10% |
| EN07-8 | unit | 在审计输入中植入 1 个 missing、1 个 orphan、1 个瞬时差异；另一组让列举中途报错 | 报出前两项，不报第三项；列举报错时退出码为 2 |

**验收标准**：EN07-1…8 通过；KPI-20…KPI-26 的测量方法就绪（达标由目录各项负责）；HEAD 的 400k（可加载上限附近）与 1M（在线灌入）档位的 claim、快照、RSS、启动时间入库；两条红色断言连续复现 3 次。

**任务拆分**：① 键流与 `gen-state`（1 日）；② `vs3`（0.75 日）；③ `drive`：调度、各类请求与连接复用（0.75 日）；④ `drive`：时延与可见性统计、结果记录（0.5 日）；⑤ `record`、`compare`（0.5 日）；⑥ `audit`（0.5 日）；⑦ HEAD 基线与红色存档（0.5 日）。合计 4.5 日。

**风险**
- 协议演进后负载器与引擎脱节：`compare` 每周随 GN-04 运行一次，偏差超限即判该周 GN-04 结果无效。
- `vs3` 与真实 RustFS 的时延分布不同：GN-04 只对 kvcat 自身的指标下结论。

### EN-08 loom、Miri、ASan、fuzz 骨架与 SigV4 按字节解析

**目标与关联问题**：RC-46、RC-102。先把四种工具接到能抓住已知缺陷的程度，再交给 DP-03、DP-15、CP-04 使用；同时修掉非 ASCII 输入引发的 panic。

**现状**
- 仓库没有任何 fuzz、loom、Miri、sanitizer 配置。
- `parse_amz_date` 只查长度就切片（`crates/kvs3-common/src/s3/sigv4.rs:52-73`），`percent_decode` 对 `%` 后两个字节切片（`crates/kvs3-common/src/s3/sigv4.rs:188-204`）。输入 `20130524é00000Z`（16 字节）与 `%aé` 会落在字符中间而 panic（推导）。另有两处静默误收：`parse::<u64>` 接受 `+202`，`from_str_radix` 接受 `+f`，于是 `%+f` 被解码成 `0x0F`。mocks3 在验签之前就解码路径（`crates/kvs3-mocks3/src/api.rs:134`）。
- HTTP 读函数签名写死 `&mut TcpStream`：`read_timeout`（`crates/kvs3-common/src/s3/http1.rs:579`）、`read_head`（`crates/kvs3-common/src/s3/http1.rs:601`）、`perform_into`（`crates/kvs3-common/src/s3/http1.rs:765`）、`RangeBody`（`crates/kvs3-common/src/s3/http1.rs:1006`）、`perform_range`（`crates/kvs3-common/src/s3/http1.rs:1078`）、`read_response`（`crates/kvs3-common/src/s3/http1.rs:1225`），不经真实套接字就无法喂入任意字节。
- 槽区用裸指针并手写 `Send`、`Sync`（`crates/kvs3-engine/src/slots.rs:28-35`），`slot_mut` 的独占性只靠注释约定（`crates/kvs3-engine/src/slots.rs:102-114`）。

**设计**

1. **SigV4 按字节解析**

```rust
pub fn parse_amz_date(s: &str) -> Result<u64, SigError> {
    let bad = || SigError::InvalidTimestamp(s.chars().take(32).collect());
    let b = s.as_bytes();
    if b.len() != 16 || b[8] != b'T' || b[15] != b'Z' { return Err(bad()); }
    let num = |r: std::ops::Range<usize>| {
        b[r].iter().try_fold(0u64, |a, c| c.is_ascii_digit().then(|| a * 10 + u64::from(c - b'0')))
    };
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(sec)) =
        (num(0..4), num(4..6), num(6..8), num(9..11), num(11..13), num(13..15)) else { return Err(bad()) };
    /* 其后的范围检查与换算不变 */
}

pub fn percent_decode_bytes(s: &[u8]) -> Vec<u8> {
    let hex = |c: u8| (c as char).to_digit(16).map(|v| v as u8);
    let (mut out, mut i) = (Vec::with_capacity(s.len()), 0);
    while i < s.len() {
        if s[i] == b'%' && i + 2 < s.len() {
            if let (Some(h), Some(l)) = (hex(s[i + 1]), hex(s[i + 2])) { out.push(h << 4 | l); i += 3; continue; }
        }
        out.push(s[i]);                       // 非法转义原样保留，与 HEAD 对合法输入的行为一致
        i += 1;
    }
    out
}
pub fn percent_decode(s: &str) -> String { String::from_utf8_lossy(&percent_decode_bytes(s.as_bytes())).into_owned() }
```

2. **读函数泛型化**：上述六处改为 `S: AsyncRead + Unpin`，写与建连仍用 `TcpStream`。单态化后机器码与现在相同，GP-09 的 `http_head` 用例确认指令数不变。DP-12 需要对套接字设置接收低水位时，再加一个 `trait SocketHint { fn rcv_lowat(&self, n: usize) {} }`，`TcpStream` 实现、测试读者用缺省空实现。
3. **fuzz**：独立 workspace `fuzz/`（自带 `[workspace]` 与锁文件，不影响主构建），依赖 `libfuzzer-sys 0.4`、`arbitrary 1`，做法同 `rustfs-1.1.0:fuzz/Cargo.toml:1-10`。`cargo-fuzz` 自带 `--cfg fuzzing`，私有函数经 `#[cfg(fuzzing)] pub mod fuzz_api` 暴露，不进入正常构建。

| 目标 | 输入解释 | 不变量（违反即崩溃） |
|---|---|---|
| `http1_response` | 首字节选函数（含 LIST、DeleteObjects 的 XML 解析），次两字节定分片长度，其余为响应流 | 不 panic；返回成功时字节数等于 Content-Length 且摘要相符；目标缓冲前后各 64 B 哨兵不变；错误正文 ≤64 KiB |
| `sigv4` | 任意字符串与请求字段 | 不 panic；`canonical_query` 幂等；签名后校验必通过；翻转任一签名字节后必失败 |
| `snapfmt` | 任意字节 | 不 panic；分配总量 ≤4×输入＋1 MiB；解码成功者重新编码后再解码相等 |
| `state_v1` | 原始 JSON（不含 zstd，避免把时间花在压缩层）与结构化增量 | 反序列化、`rebuild_indexes`、`apply_wal_to_ns` 不 panic；计数与重新扫描一致 |

   其余解析面由引入它们的工作项各加一个目标，沿用本骨架：kvcat 路由的 JSON 归 SE-02，`bf16` 过滤器归 CP-05，v2 的 WAL、checkpoint 与 MANIFEST 归 CP-10。
   每个目标提交 ≤50 个种子语料，来自现有单测样本。PR 任务 `fuzz-smoke` 以矩阵各跑 60 s（GP-10），加入 `ci/gate.toml`。夜间每目标 ≥10 CPU 分钟，语料增量存入缓存；崩溃样本自动作为附件，修复 PR 必须把它加入 `fuzz/corpus/`。
4. **loom**：新建不依赖 tokio 的 crate `crates/kvs3-sync`。原因：在 `--cfg loom` 下 tokio 自身会裁掉网络、信号等模块，引擎 crate 无法编译（核对 tokio 1.55.0 源码）。凡需模型检查的并发状态机都放在这里，引擎与 kvcat 依赖它：DP-03 的作业状态字、DP-07 的许可闸门、DP-15 的发布队列、CP-04 的快照游标。

```rust
// crates/kvs3-sync/src/shim.rs —— 生产用 std，模型用 loom，业务代码只引用本模块
#[cfg(loom)]      pub use loom::{cell::UnsafeCell, sync::{atomic, Arc, Mutex, RwLock}, thread};
#[cfg(not(loom))] pub use std::{sync::{atomic, Arc, Mutex, RwLock}, thread};   // 两种锁供 DP-03 的 Lock、RwLk 与 DP-07 的 PermitGate 使用
#[cfg(not(loom))]
pub struct UnsafeCell<T>(std::cell::UnsafeCell<T>);
#[cfg(not(loom))]
impl<T> UnsafeCell<T> {
    pub const fn new(v: T) -> Self { Self(std::cell::UnsafeCell::new(v)) }
    #[inline(always)] pub fn with_mut<R>(&self, f: impl FnOnce(*mut T) -> R) -> R { f(self.0.get()) }
}

// crates/kvs3-sync/src/slot_lease.rs —— 样例，也是 DP-03 不变量 I2 的最小形态
/// 每个写者独占 rows 中的一格；最后完成者取得全部格子的所有权
pub struct SlotLease<T> { rows: Box<[UnsafeCell<T>]>, writers: atomic::AtomicUsize }
// SAFETY: 写阶段每格只有一个写者；finish() 以 AcqRel 把全部写入交给唯一的消费者，此后不再有写者
unsafe impl<T: Send> Sync for SlotLease<T> {}
impl<T> SlotLease<T> {
    /// 写者完成；返回 true 表示自己是最后一个，此后所有权归消费者
    pub fn finish(&self) -> bool {
        #[cfg(not(planted_early_release))]
        let order = atomic::Ordering::AcqRel;
        #[cfg(planted_early_release)]
        let order = atomic::Ordering::Relaxed;      // 植入缺陷：发布不与写入同步
        self.writers.fetch_sub(1, order) == 1
    }
}
```

   模型为两个写线程各写一格后调用 `finish()`，得到 true 的一方立即读写两格。正常配置下通过；加 `--cfg planted_early_release` 后两次访问之间不再有先后关系，loom 必须报告并发访问。两种配置每晚都跑：只跑前者无法证明工具仍然有效。loom 只写在 `[target.'cfg(loom)'.dependencies]`，不进入正常构建的依赖树。命令为 `RUSTFLAGS="--cfg loom" cargo test -p kvs3-sync --release --lib`，单个模型的状态空间上限 60 s，超出则缩小线程数而不是跳过。
5. **Miri**：`kvs3-sync` 全部；`kvs3-common` 的 `key`、`ns`、`fuse16`、`snapfmt`、`proto`、`xxh3` 模块；引擎的 `slots`、`presence`。引擎 crate 依赖 pyo3，能否在 Miri 下编译【待实测】；不能时把 `SlotRegion` 移入 `kvs3-sync`，引擎重新导出。
6. **ASan、TSan**：`RUSTFLAGS="-Zsanitizer=address" cargo +nightly test --locked -Zbuild-std --target x86_64-unknown-linux-gnu --lib -p kvs3-engine -p kvs3-common -p kvs3-kvcat`，`ASAN_OPTIONS=detect_leaks=0:abort_on_error=1:halt_on_error=1`。引擎用例的槽区是堆内存，作业完成后立即释放，迟到的写会被当场抓住。TSan 先只报告两周，确认无误报后再判红。每个任务都检查“至少通过 1 条”，防止过滤条件写错后空跑（做法同 `rustfs-1.1.0:.github/workflows/nightly-sanitizers-miri.yml:98-101`）。
7. 自定义 cfg 须声明，否则 `-D warnings` 失败：根 `Cargo.toml` 加 `[workspace.lints.rust] unexpected_cfgs = { level = "warn", check-cfg = ['cfg(loom)', 'cfg(fuzzing)', 'cfg(planted_early_release)'] }`，各 crate 写 `[lints] workspace = true`。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/s3/sigv4.rs` | `parse_amz_date`、`percent_decode`、`percent_decode_bytes` | 按字节重写；新增 |
| `crates/kvs3-common/src/s3/http1.rs` | 上列六处读函数、`fuzz_api` | 泛型化；新增 |
| `crates/kvs3-kvcat/src/snapshot.rs`、`crates/kvs3-kvcat/src/state.rs` | `fuzz_api` | 仅 `cfg(fuzzing)` 下导出 |
| `crates/kvs3-sync/`、`fuzz/`、`Cargo.toml` | — | 新建；成员与 lints |
| `.github/workflows/ci.yml`、`.github/workflows/nightly-robust.yml`、`ci/gate.toml` | `fuzz-smoke`；GN-08 | 新增 |

**配置、指标、日志**：无。

**兼容、开关与回滚**：合法输入的签名与解码结果逐字节不变（用现有 8 条用例与 fuzz 差分验证：对纯 ASCII 且转义合法的输入，新旧实现输出相等）。`kvs3-sync` 是普通依赖，可单独 revert。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN08-1 | unit | `parse_amz_date("20130524é00000Z")`、`percent_decode("%aé")` | HEAD 上 panic（回归用例）；修复后前者返回错误，后者原样返回 |
| EN08-2 | unit | `"+0130524T000000Z"`、`"%+f"` | 前者报错；后者原样保留 |
| EN08-3 | contract | 向 mocks3 发送路径含 `%a\xC3\xA9` 的请求 | 返回 4xx，进程存活 |
| EN08-4 | fuzz | 四个目标各 60 s（PR）、≥10 CPU 分钟（夜间） | 无崩溃、无超时、无超量分配 |
| EN08-5 | loom | 样例的正常与植入两种配置 | 前者通过，后者失败 |
| EN08-6 | unit | Miri 模块列表 | 0 报告，通过数 ≥1 |
| EN08-7 | engine | ASan 下跑三个 crate 的单测 | 0 报告 |
| EN08-8 | unit | 在副本中把 `slot_mut` 的偏移加 1 后跑 ASan | 必须报告（验证工具有效） |

**验收标准**：EN08-1…8 通过；GP-10 进入 `gate`；GN-08 除仿真外连续 3 晚全绿（KPI-66 的 fuzz 与 sanitizer 部分）。

**任务拆分**：① SigV4 与读函数泛型化（0.75 日）；② `fuzz/` 四目标与 PR 任务（1 日）；③ `kvs3-sync` 与 loom 样例（0.5 日）；④ Miri、ASan、TSan 夜间任务与有效性验证（0.75 日）。合计 3 日。

**风险**：nightly 工具链漂移会引入与代码无关的失败。nightly 日期写入 `ci/tool-versions.toml`，每月更新一次，单独成 PR。

### EN-10 主张登记册、配对回归判定与夜间性能门禁

**目标与关联问题**：RC-43、RC-58。完成后，面向用户的每个性能数字都能追到证据；5% 的吞吐退化当晚被发现；PR 上 2% 的指令数增长当场被发现。

**现状**
- 文档中的性能数字没有出处，例如 `docs/config-reference.md:148` 的“实测大块约 15–24 GB/s”、`docs/model-adaptation.md:196-198` 的门槛带宽；`docs/install-deploy.md:3` 称已做过真实 vLLM 基准，却没有可复核的记录。没有登记，也没有到期机制。
- 没有任何回归比较。托管 runner 的墙钟噪声太大，RustFS 自己也只判指令数与分配数（`rustfs-1.1.0:hotpath/policy.toml:7-20`）。
- `crates/kvs3-common/src/xxh3.rs:86` 的吞吐观测默认忽略，只打印不断言。

**设计**

1. **登记册与检查**

```toml
# proof/claims.toml
[[claim]]
id = "get-single-job"
metric = "throughput_bytes_per_s"
op = ">="
value = 10.35
unit = "GB/s"
gate = "GN-03"
status = "target"                     # 达标并有证据后改 proven
evidence = ""                         # proof/results/GN-03/<场景>.json
build_id = ""
measured_at = ""
max_age_days = 90
```

   `ci/check_claims.py`（GP-11，跑在 `lint` 任务）：
   - 结构：`id` 唯一；`gate` 在 §5.2 的编号集合内；`unit` 在固定单位表内。
   - `proven`：证据文件存在、`valid=true`、`build_id` 相同、指标满足 `op value`、`measured_at` 未超过 `max_age_days`。到期前 14 天告警，到期判红。
   - 文档：扫描 `README.md`、`docs/`、`deploy/**/*.md` 中的两类行：① “数字＋性能单位”（GB/s、GiB/s、Gbps、µs、ms、倍、%、CPU·s/GB 等）；② 没有数字却声称做过验证的陈述（`实测`、`已验证`、`tested`、`verified`、`benchmark`），`docs/install-deploy.md:3` 即属此类，只查数字会漏掉它。命中的行必须带 `<!-- claim:<id> -->` 且数值与登记一致（先换算到同一单位，GiB 与 GB 不得混同），或带 `<!-- no-claim: 理由 -->`。配置参考表按路径豁免，路径清单写在脚本配置里并受评审。
   - `target` 状态的数字在文档中必须写成“目标”，不得写成已达到。
2. **ABBA 判定**（`ci/abba.py`）。对照方 A 为 `proof/baselines/current.toml` 指向的基线提交，B 为当日 `main`。固定基线而不是“昨晚的版本”：连续多次各 1% 的小退化只有相对固定基线才会显现。基线只能由单独的 PR 推进，附理由。

```python
def degradation(block, m, better):                 # 正值表示 B 比 A 差；取对数使比值可加
    mean = lambda side: fmean(math.log(l.metrics[m]) for l in block if l.side == side)
    d = mean("B") - mean("A")
    return -d if better == "higher" else d

def ci95(xs, rng, reps=10_000):                    # 以块为单位重抽样，保留块内相关性
    ms = sorted(fmean(rng.choices(xs, k=len(xs))) for _ in range(reps))
    return ms[int(0.025 * reps)], ms[int(0.975 * reps)]

def judge(scn, a, b, n0=6, step=2, nmax=12):
    blocks = []
    while True:
        while len(blocks) < n0:
            order = "ABBA" if len(blocks) % 2 == 0 else "BAAB"          # 抵消线性漂移
            blocks.append([run_leg(a if s == "A" else b, s, scn) for s in order])
        lo, hi = ci95([degradation(x, scn.metric, scn.better) for x in blocks], scn.rng)
        if lo > scn.limit: return "red", lo, hi
        if hi < scn.limit: return "green", lo, hi
        if n0 >= nmax:     return "inconclusive", lo, hi
        n0 += step
```

   - `run_leg`：启动全新进程，预热 10 s，测 30 s；`valid=false` 时重跑一次，再无效则整个场景记为未运行。A 取自预发布附件（`ci/fetch_artifacts.sh --baseline`），两侧各用自己制品包内 `config/` 的模板再叠加同一组场景参数，旧版本因此不会因不认识的 `features` 键而起不来。
   - **判别力**（推导：对上述规则做蒙特卡洛模拟，每组 2,000 次，每腿变异系数取验收上限 1.5%）：真实退化 5% 时判红 99.8%，其中 92% 在前 6 块就能判定；退化 4% 时 77%；A/A 判红 0 次。退化恰为 3% 时约 78% 判不定，这是预期行为。变异系数降到 1.0% 时，4% 的退化也有 95% 判红。
   - 时长：6 块共 24 腿，每腿约 45 s，约 18 分钟；最多 36 分钟。kvcat 的 ABBA 段复用同一份生成好的状态，只重启进程，不重新灌数据；且只在 1M 档做，每腿重启加载约 30–45 s（按 KPI-21 的 HEAD 速度折算），24 腿约 34 分钟（推导）。5M 档每腿要 3–4 分钟，一晚跑不完，只判绝对阈值与上次同档结果之差。
   - p99 类指标用同一方法，限值 10%，连续两晚红才判红；冷启动、RSS、过滤器字节限值 5%。`inconclusive` 不判红但开 issue；连续两晚均值超过限值按红处理。
3. **夜间性能场景**（`.github/workflows/nightly-perf.yml`，`kvs3-metal`，总时长 ≤6 小时）

| 门禁 | 场景 | 判定 | 时长 |
|---|---|---|---:|
| GN-03 | L2：`nullrecv` 跨机 | 记录上限；低于上次 5% 则当晚性能结果无效 | 2 分 |
| | L3：`get-512x20m-1job` | KPI-01、03、04；ABBA | 18–36 分 |
| | L4：同一场景对 RustFS 1.1.0 | KPI-01；L3 与 L4 之差归因服务端 | 8 分 |
| | 16 进程 × 32 行，持续 10 分钟，对 RustFS | KPI-02、KPI-05 | 12 分 |
| | 8 引擎仅 1 个有负载；慢样本后恢复 | KPI-07 | 10 分 |
| | 6 个并发 128K 加载，按系数模拟重算（见下） | KPI-08 | 10 分 |
| GN-04 | 1M、5M（CP-11 后加 10M；周日 20M）× 100 实例：加载、10 分钟负载、重启、审计 | KPI-20…KPI-27；1M 档 ABBA 比较 claim p99、CPU、RSS | 1M 档约 50 分（含 ABBA），其余每档 30–40 分 |
| GN-05 | 真实 manager 下每键、每步耗时（DP-16 建立） | KPI-09 | 10 分 |

   - **绝对阈值只约束已达标的条目**：登记册中 `status=proven` 的按绝对阈值判红；`target` 的只记录实测值与差距，不判红；相对基线的劣化判定与状态无关。否则 GN-03、GN-04 从 P1 起会因尚未做到的 KPI 一直是红的，真正的退化被淹没，“连续 3 晚全绿”也无从谈起。
   - **KPI-08 的槽区**：6×42.95 GB≈258 GB，超过客户端内存。驱动给每个作业一块独占的 5.37 GB 物理内存（256 行），在连续虚拟地址上重复映射 8 次得到 2,048 行，合计 32.2 GB，缺页与拷贝开销不变。作业之间不得共用物理内存：引擎在目标槽位上原地计算散列（`crates/kvs3-common/src/s3/http1.rs:973-982`），两个在途行落在同一物理页会互相覆盖而被判为 CORRUPT。同一作业内共用物理页的两行相距 256 行，即使全部 lane 只服务一个作业（约 494 行/s），也要落后 0.5 s 以上才会重叠（推导）；该场景出现任何 CORRUPT 即记 `valid=false` 并重跑。收完的内容会被后续行覆盖，所以只判时序，正确性由其他场景负责。
   - 达标项的结果记录由机器人 PR 每周写回 `proof/results/`，刷新 `measured_at`。机器人须用单独的 GitHub App 令牌：以 `GITHUB_TOKEN` 创建的 PR，其工作流运行停在“待批准”状态，每次都要有写权限的人点批准，`gate` 才会执行（GitHub 文档所述行为），无人值守的刷新会积压到证据过期。RustFS 的定时更新同样以专用令牌创建 PR（`rustfs-1.1.0:.github/workflows/nix-flake-update.yml:22-25`）。EN-24 的基线 PR 同理。
4. **热函数指令数与分配数（GP-09）**：`crates/kvs3-bench/src/bin/hot.rs`，用法 `hot <case> <N>`，准备阶段在循环外，全局分配器计数。同一任务内构建合并基线（检出深度取 2，即合并提交的第一个父提交）与当前提交两个二进制，在同一台 runner 上运行：
   - 每次操作指令数 `= (I(2N) − I(N)) / N`，`I` 取 `valgrind --tool=callgrind` 输出文件的 `totals:` 行，启动与准备开销被相减消去；分配次数与字节数同样取差。
   - 合并基线里还没有 `hot` 或某个 case 时，只记录、不比较。
   - 判红：指令数 ≥2% 或分配次数 ≥5% 且至少多 1 次。豁免写 `ci/icount-exempt.toml`（case、理由、到期日），随 PR 评审。
   - 12 个用例：`object_key`、`key_id`、`xxh3_256k`、`sigv4_sign`、`http_head`（解析并校验响应头）、`presence_2048`、`delta_apply_4096`、`budget_grant`、`completion_poll`、`snapshot_decode_100k`、`kvcat_claim_64`、`kvcat_delta_merge`。引擎私有函数经 `bench-api` 特性导出，GP-03 断言发布 wheel 未启用它。
   - Valgrind 版本固定为 `1:3.22.0-0ubuntu3`（RustFS 在同一 runner 镜像上使用，`rustfs-1.1.0:.github/workflows/hotpath-recurring-benchmark.yml:81-86`）。它不支持 AVX-512，运行时分派（DP-13）在其下会选 AVX2，结果仍可比。
5. **性能类 PR**：改动命中 `ci/perf-paths.txt`（`crates/kvs3-engine/src/`、`crates/kvs3-common/src/s3/`、`crates/kvs3-common/src/xxh3.rs`、`crates/kvs3-kvcat/src/{state,snapshot,api}.rs`、`python/kvs3/{vllm_tier,policies,packed}.py`，测试目录除外）时，gate 额外要求提交状态 `perf/abba` 为 success。
   - 维护者审阅后手动触发 `perf-ab.yml` 并填入 **PR 号**：B 取该 PR 最近一次 `ci` 运行的制品（即合并结果），A 取该合并提交的第一个父提交在 `main` 上的制品。PR 不与固定基线比较：此前的改进会掩盖本 PR 的退化，此前的退化又会算到它头上。完成后在 PR 顶端提交上写状态，描述中附该 PR 触及性能路径部分的 `git patch-id --stable`，再重跑 `gate`。
   - gate 查看该 PR 的全部提交，任一 success 状态的 patch-id 与当前相同即满足。规则集要求分支与 `main` 同步，每次同步都产生新的顶端提交；若只认最新提交，`main` 每合入一次就要重占裸机 18–36 分钟。`main` 侧变化带来的影响由夜间门禁发现。
   - 只认 `github-actions[bot]` 写入的状态。不影响性能的改动可加标签 `perf-exempt`，由代码所有者批准。
   - 提交状态、标签与夜间运行时间由 `gate`、`lint` 任务中单独的一步用只读令牌（`statuses`、`pull-requests`、`actions` 均为 read）取出并写成 JSON，gate.py 仍只读文件、不联网。
6. **门禁自身质量**：`ci/gate-health.toml` 登记每个门禁的负责人、最长间隔、误报率；`ci/nightly_freshness.py` 在 `lint` 中查询最近成功时间，超过 48 小时未运行即输出告警，并使命中 `perf-paths.txt` 的 PR 判红（对应 R-10）。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `proof/claims.toml`、`ci/check_claims.py` | — | 新建；首批登记主文档 §1 中需对外引用的数字 |
| `ci/abba.py`、`proof/baselines/current.toml`、`.github/workflows/{nightly-perf,perf-ab}.yml` | — | 新建 |
| `crates/kvs3-bench/src/bin/hot.rs`、`ci/hot_icount.py`、`ci/icount-exempt.toml` | — | 新建；`ci.yml` 增加 `hot-icount` 任务 |
| `crates/kvs3-engine/Cargo.toml`、`crates/kvs3-engine/src/lib.rs` | 特性 `bench-api` | 新增导出模块 |
| `ci/gate.py`、`ci/perf-paths.txt`、`ci/gate-health.toml`、`ci/nightly_freshness.py` | 性能路径规则 | 新增 |
| `README.md`、`docs/*.md` | 性能数字 | 逐条登记、改为“目标”或删除 |
| `crates/kvs3-common/src/xxh3.rs` | `profile_xxh3_and_mac_throughput` | 删除，由 `hot` 取代；白名单减 1 条 |

**配置、指标、日志**：无产品侧改动。

**兼容、开关与回滚**：GP-09、GP-11 先以只报告方式运行一周，误报率 ≤2% 后加入 `gate`。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN10-1 | unit | 登记册缺证据、过期、数值不符、文档漏标各一例 | 逐例判红；HEAD 文档直接运行即判红（回归用例） |
| EN10-2 | unit | 用合成样本（变异系数 1.5%）模拟 1,000 次：退化 0%、5% | 误报 ≤0.1%；检出 ≥99% |
| EN10-3 | perf | 在 B 的读循环中每 20 行插入忙等，使吞吐下降 5% | 当晚判红 |
| EN10-4 | perf | 同一制品作 A 与 B，连续 20 次 | 误报 ≤1 次 |
| EN10-5 | perf | 在 `key_id_into` 中多做一次 `format!` | GP-09 因分配数判红 |
| EN10-6 | unit | PR 触及读路径而无 `perf/abba` 状态 | gate 红；补状态后绿 |
| EN10-7 | unit | 已有成功状态的 PR：先只同步 `main`；再改一行读路径 | 前者状态仍有效；后者失效，gate 红 |
| EN10-8 | perf | KPI-08 槽区的映射表与连续 10 次运行 | 任意两个作业不共享物理页，同一作业内共享物理页的行相距 ≥256；CORRUPT 为 0 |
| EN10-9 | unit | 同一条不达标的结果，登记分别为 `target` 与 `proven` | 前者只记录，后者判红 |

**验收标准**：KPI-63、KPI-64 达标；GN-03、GN-04 连续 3 晚产出有效结果。

**任务拆分**：① 登记册、检查脚本、文档清理（0.75 日）；② ABBA 编排与单腿执行（0.75 日）；③ 统计判定与合成数据自测（0.5 日）；④ 夜间工作流与场景编排（1 日）；⑤ GP-09 与性能路径规则（1 日）。合计 4 日。

**风险**
- 裸机未到位：先在 `kvs3-cpu` 上用环回跑相对比较，登记册中所有绝对值保持 `target`。
- 基线提交过旧导致无法启动（配置不兼容）：每个发布后必须推进一次基线。

### EN-11 真机 TTFT 与贪心输出一致性门禁

**目标与关联问题**：RC-43、RC-58。每周给出 8K、32K、128K 三档冷命中与重算的真实 TTFT 之比，并证明从冷层恢复的 KV 不改变输出。

**现状**：没有任何真机结果。`docs/install-deploy.md:3` 的表述没有证据；模板系数 a、b、h2d 来自估算（`deploy/vllm/llama31-70b.json:60-65`），准入判断直接依赖它们。

**设计**

1. **环境**：`kvs3-gpu`，发布镜像或同摘要基础镜像加制品 wheel，RustFS 1.1.0 与 kvcat 在另一台主机。模型优先 70B TP8；硬件不足时用可用模型并记录实际行大小与系数，此时 KPI-06 保持 `target`，但比值与一致率照常产出。
2. **制造冷命中**：服务以 `VLLM_SERVER_DEV_MODE=1` 启动，`POST /reset_prefix_cache?reset_external=true`（`vllm-0.35.0:vllm/entrypoints/serve/dev/cache/api_router.py:20-43`）清空 GPU 与 CPU 主层而保留冷层。重置之后提升会被暂停到 `on_reset_flushed()`（`vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1353-1357`），所以每次重置后先发一个 1 token 的无关请求，再发被测请求，否则会把“暂停期 MISS”误记为冷层未命中。返回 `success=false` 时等待在途传输结束后重试。
3. **制造重算**：同一提示带 `kv_transfer_params: {"max_load_tokens": 0}`，该请求不做外部加载（`vllm-0.35.0:vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:547-551`）。同样先重置，避免命中 GPU 前缀缓存。
4. **TTFT 测量**：客户端流式请求，`max_tokens=1`，串行发送，取首个数据块到达时刻。每档 20 条互不相同的随机 token 提示；每条先带 `kv_transfer_params: {"kvs3": {"class": "shared"}}` 发送一次（测试实例设 `trust_client_hints=all`），首次出现即写入，轮询 kvcat 直到全部行可见，再按 ABBA 次序交替测冷命中与重算。不能靠“连发两次”满足 `second_hit`：第二次命中 CPU 主层，冷层既不会被查询（`vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:770-771`），也收不到写作业（该层缺省按块级策略登记请求，`python/kvs3/vllm_tier.py:299`），一行也不会写出。报告每档比值的中位数、p90 与“超过重算 1.05 倍”的比例，同时记录 `load_outcome_total` 的截断与停止占比。
5. **系数拟合**：在 2K、4K、8K、16K、32K、64K、128K 上测重算 TTFT，最小二乘拟合 `c + a·n + b·n²`；h2d 由“只重置 GPU 缓存、命中 CPU 主层”的 TTFT 与字节数回归得到。输出实测值、模板值、偏差；偏差 >15% 开 issue 更新模板。
6. **输出一致性**：200 条提示（8K–32K），`temperature=0`、256 token，各跑重算两次（R1、R2）与冷命中一次（C）。判据为 `一致数(C,R1) ≥ 一致数(R2,R1)`。大模型在不同批形状下可能逐位不同，所以比较对象是两次重算之间的自然差异，而不是要求 100%。若不满足，再跑 200 条并对合并样本做单侧 McNemar 检验，p<0.05 判红。另以 `VLLM_BATCH_INVARIANT=1`（`vllm-0.35.0:vllm/envs.py:95`）跑 50 条，此时三者必须逐 token 相同；该模式改变算子，只用于一致性，不用于 TTFT。
7. 任何一条 C 的首个差异 token 处，保存两侧前 20 个候选的对数概率，便于区分数值抖动与错误 KV：后者通常在首 token 就大幅偏离。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `tests/gpu/{client.py,ttft_ab.py,fit_prefill.py,greedy.py}` | — | 新建 |
| `.github/workflows/weekly-gpu.yml` | GW-01 | 新建，周日与手动触发 |
| `proof/baselines/gpu/`、`proof/claims.toml` | — | 新增结果与登记 |
| `docs/install-deploy.md`、`docs/model-adaptation.md` | 验收步骤 | 改为引用上述脚本 |

**配置、指标、日志**：脚本参数 `--base-url`、`--kvcat`、`--lengths`、`--n`；不新增产品配置。

**兼容、开关与回滚**：只读取公开接口与开发模式接口；开发模式只在测试实例开启。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN11-1 | real | 三档 TTFT，HEAD 制品 | 记录比值；70B 档预期不达 KPI-06（回归用例，同时作为基线入库） |
| EN11-2 | real | 三档 TTFT，R5.1 候选 | 0.85、0.60、0.35；超过 1.05 倍的请求 <1% |
| EN11-3 | real | 一致性 200 条 | 设计 6 的判据 |
| EN11-4 | real | 冷层改接 mocks3，20 条 8K 提示写入后，用 `corrupt_at` 加 `probability=0.01` 翻转约 1% 的 GET 正文（`crates/kvs3-mocks3/src/faults.rs:18`、`crates/kvs3-mocks3/src/faults.rs:38`）。`benchpeer` 只返回合成正文，不能用于真实模型 | 输出仍与重算一致率相当，且 `verify_fail_total` 增加，证明坏行被拦下 |
| EN11-5 | unit | 拟合脚本对合成数据 | a、b 误差 ≤1% |

**验收标准**：连续两周产出完整报告（KPI-06 有首份记录）；一致性判据满足；a、b、h2d 实测值入库。

**任务拆分**：① 客户端、重置与 TTFT 脚本（1 日）；② 拟合与一致性（1 日）；③ 工作流、首份基线与文档（0.5 日）。合计 2.5 日。

**风险**：GPU 机不可用时本项无法收尾；TTFT 部分先以小模型在单卡上跑通流程，保留 70B 为待补项。

### EN-12 mocks3 语义、IAM 执行与双后端用例

**目标与关联问题**：RC-45。让 PR 门禁里的 mocks3 在条件写、权限、区间、过载四方面与 RustFS 1.1.0 行为一致，并用同一套用例持续证明；GP-05 自此使用两个最小权限账号。

**现状**

| 语义 | mocks3 HEAD | RustFS 1.1.0 |
|---|---|---|
| 条件写 | 不读条件头，一律覆盖（`crates/kvs3-mocks3/src/api.rs:431-472`） | 不匹配 412；**对象不存在时 `If-Match`（含 `*`）返回 404 `NoSuchKey`**（`rustfs-1.1.0:crates/e2e_test/src/reliant/conditional_writes.rs:172-181`）；`If-None-Match` 只接受 `*`，给 ETag 返回 501（`rustfs-1.1.0:rustfs/src/app/object/shared.rs:1350-1368`） |
| 权限 | 单凭据，只验签（`crates/kvs3-mocks3/src/api.rs:123-150`） | 先鉴权后查对象；对象不存在而账号没有 ListBucket 时返回 403（`rustfs-1.1.0:rustfs/src/storage/authorization/decision.rs:497-517`） |
| 批量删除 | 只回显实际存在的键（`crates/kvs3-common/src/s3/memory.rs:105-118`） | 不存在的键也列入 Deleted；逐键鉴权；支持逐键 ETag 条件（`rustfs-1.1.0:crates/e2e_test/src/conditional_delete_objects_test.rs:113-160`） |
| 无法解析的 Range | 416（`crates/kvs3-mocks3/src/api.rs:308-315`） | 忽略该头，返回整个对象（`rustfs-1.1.0:rustfs/src/app/object/get_response.rs:48-51`） |
| 过载 | 只能按规则注入 | 64 个读许可占用到正文传完，等 5 s 后进入等量降级通道，再满返回 503 `SlowDown`（`rustfs-1.1.0:crates/config/src/constants/object.rs:69-105`） |
| 对象名 | 只查空、前导 `/`、`//`、NUL（`crates/kvs3-mocks3/src/rustfs_rules.rs:2-13`） | 另限总长 1,024、`.` 与 `..` 段（`rustfs-1.1.0:crates/ecstore/src/bucket/utils.rs:380-390`、`rustfs-1.1.0:crates/ecstore/src/bucket/utils.rs:283-286`） |
| 分段上传 | 无路由（`crates/kvs3-mocks3/src/api.rs:62-66`） | 完整支持，Complete 遵守同样的条件头 |
| 桶不存在 | 自动当作空桶 | 404 `NoSuchBucket` |

此外 mocks3 自称取自真实响应的样例是手写的（`crates/kvs3-mocks3/src/rustfs_rules.rs:107-109`，请求号为 `mocks3`）；MD5 在全局锁内计算（`crates/kvs3-common/src/s3/memory.rs:72-86`），写历史与时延样本无上限（`crates/kvs3-common/src/s3/memory.rs:87-91`、`crates/kvs3-mocks3/src/store.rs:64-68`）。

**设计**

1. **存储内核**：`MemoryStore` 正文改为 `Bytes`，对象用 `Arc` 共享，GET 不再复制；ETag 在锁外算好；写历史改为 1,024 条的环。新增原子的条件写，AV-02 的 `put_if_match`、`put_if_absent` 直接建立在它上面：

```rust
pub enum Cond<'a> { Any, IfMatch(&'a str), IfNoneMatchAny }
pub enum CondFail { NoSuchKey, Precondition }

pub fn put_sync_if(&self, bucket: &str, key: &str, body: Bytes,
                   meta: BTreeMap<String, String>, cond: Cond<'_>) -> Result<StoredObject, CondFail> {
    let etag = md5_hex(&body);                          // 锁外
    let mut st = self.inner.lock().unwrap();
    let k = (bucket.to_string(), key.to_string());
    match (&cond, st.objects.get(&k)) {
        (Cond::Any, _) | (Cond::IfNoneMatchAny, None) => {}
        (Cond::IfMatch(_), None) => return Err(CondFail::NoSuchKey),       // 404，不是 412
        (Cond::IfMatch(want), Some(o)) if etag_matches(want, &o.etag) => {}
        _ => return Err(CondFail::Precondition),
    }
    Ok(st.insert(k, body, meta, etag))                  // 比较与写入在同一次加锁内
}
```

2. **HTTP 层**：解析 `If-Match`、`If-None-Match`（非 `*` 返回 501）；`?uploads`、`?partNumber&uploadId`、`?uploadId` 的有状态分段上传，Complete 走同一个 `put_sync_if`；DeleteObjects 逐键鉴权、逐键 ETag、不存在也回显；Range 规则改为与 RustFS 相同；LIST 支持 `start-after`、`max-keys` 上限 1,000、不透明续传标记；错误正文按下文录制的真实样例生成。预签名查询串的验签与有效期检查由 AV-04 加入。`mocks3` 改为库加可执行文件，便于 EN-21 复用。
3. **过载模型**：`--read-permits N`（默认 0＝不限）。许可随响应正文流走，正文发完或连接断开才归还；取不到时等 5 s，再取同等大小的降级许可，仍无则 503 `SlowDown`。
4. **账号与 IAM**：`--accounts accounts.json`，每个账号给出 `access_key`、`secret_key`、`policy_file`；直接加载 `deploy/iam/instance-policy.json` 与 `deploy/iam/kvcat-policy.json`，不另写一份。

```rust
struct Stmt { allow: bool, actions: Vec<String>, resources: Vec<String> }
struct Policy(Vec<Stmt>);
impl Policy {
    /// 出现 Condition、NotAction、NotResource、Principal 即启动失败：不支持的语法不得被悄悄忽略
    fn parse(json: &str) -> Result<Self, String>;
    fn allows(&self, action: &str, arn: &str) -> bool {
        let hit = |s: &Stmt| s.actions.iter().any(|p| wild(p, action)) && s.resources.iter().any(|p| wild(p, arn));
        !self.0.iter().any(|s| !s.allow && hit(s)) && self.0.iter().any(|s| s.allow && hit(s))
    }
}
/// `*` 匹配任意长度且可跨 `/`，`?` 匹配单字节；双指针，O(n·m) 最坏，无递归
fn wild(p: &str, s: &str) -> bool;
```

   动作映射：GET、HEAD 对象→`s3:GetObject`；PUT、CreateMultipart、UploadPart、Complete→`s3:PutObject`；Abort→`s3:AbortMultipartUpload`；LIST、HEAD 桶→`s3:ListBucket`；DeleteObjects→逐键 `s3:DeleteObject`。次序为验签→鉴权→查对象，对象不存在时再按 ListBucket 决定 404 或 403。
5. **双后端用例** `tests/semantics/`：同一批用例由 `--backend mocks3|rustfs --endpoint … --accounts …` 选择后端（命令行选项，不用环境变量）。客户端用标准库 HTTP 加现有的独立签名器（`tests/mocks3/test_mocks3.py:142-188`），不经过被测的 Rust 客户端。每条用例写明期望的状态码、错误码与约定的响应头；**以真实 RustFS 为准**：两边不一致时先改期望，再改 mocks3，确实不值得模拟的写进 `waivers.toml`（含理由、负责人、到期日）。

| 组 | 条数 | 覆盖点 |
|---|---:|---|
| 基本读写 | 8 | 元数据往返、空对象、覆盖写、HEAD 与 GET 头一致、ETag 格式 |
| 条件写 | 14 | 上表各格；两个条件头同时出现；权重 epoch 式的读改写循环；Complete 带条件 |
| Range | 9 | 闭区间、开区间、后缀、后缀 0、越界、终点截断、空对象、多段、无法解析 |
| LIST | 9 | 续传、`start-after`、前缀边界、特殊字符键、空结果、`max-keys` 越界 |
| 删除 | 8 | 混合存在与不存在、Quiet、逐键 ETag、逐键无权、1,000 与 1,001 键 |
| 分段上传 | 8 | 单段、多段、乱序 Complete、缺段、Abort 后写入、过期 uploadId |
| 命名 | 7 | 上表规则的边界值 |
| 权限 | 12 | §3.1 每行的允许与拒绝；403 与 404 的区分；错误密钥；时钟偏差 |
| 过载 | 3 | 许可占满、降级通道、`SlowDown` 正文 |

   合计 78 条，超过下限 60 条。GN-02 对 RustFS 1.1.0 容器运行，PR 对 mocks3 运行。`tests/semantics/record_fixtures.py` 从真实容器录制各错误码的响应存为 `tests/mocks3/fixtures/`，替换手写样例。
6. **注入补充**：`FaultRule` 增加 `ignore_conditions`（忽略条件头，用于 AV-02 自检的反例）与 `apply_then_error`（写入生效但返回 500，用于区分“失败”与“结果未知”）。
7. **kvcat 的 412 分支**：`crates/kvs3-kvcat/src/state.rs:2382`、`crates/kvs3-kvcat/src/state.rs:2413`、`crates/kvs3-kvcat/src/state.rs:2450` 从未被执行过。以 `RaceStore` 包装内存存储，在首次条件写之前插入一次他人写入，断言重读后收敛且 epoch 不回退。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/s3/memory.rs` | `StoredObject`、`MemoryStore`、`put_sync_if` | 见设计 1；`list_sync` 不再克隆正文 |
| `crates/kvs3-mocks3/src/{lib,api,iam,multipart,admission,store,persist,rustfs_rules}.rs` | — | 拆分与新增；持久化改为每对象一个文件，写临时文件后改名 |
| `crates/kvs3-mocks3/src/faults.rs` | `FaultRule`、`FaultAction` | 两个新字段 |
| `crates/kvs3-kvcat/src/tests/state.rs` | `RaceStore` 与 3 条用例 | 新增 |
| `tests/semantics/`、`tests/support/s3_raw.py` | — | 新建；签名器由 `test_mocks3.py` 移入 |
| `tests/support/harness.py` | `MockS3`、`KVCat`、`make_real_tier` | 默认用两个最小权限账号；严格桶模式 |
| `.github/workflows/nightly-rustfs.yml` | 语义任务 | 并入 GN-02 |

**配置、指标、日志**：mocks3 新参数 `--accounts`、`--read-permits`、`--strict-buckets`（测试一律开启；缺省关闭以兼容手工使用）。

**兼容、开关与回滚**：mocks3 不进生产镜像。旧的 `--access-key`、`--secret-key` 仍表示一个全权账号。持久化格式改变，旧数据目录不迁移。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN12-1 | contract | 78 条用例跑 mocks3 与 RustFS 1.1.0 | 结果一致或已豁免；HEAD 的 mocks3 至少在条件写、权限、分段三组变红（回归用例） |
| EN12-2 | contract | 64 个并发 `If-None-Match: *` 写同一键，1,000 轮 | 每轮恰好一个 200 |
| EN12-3 | e2e | GP-05 全套用例用两个最小权限账号 | 403 为 0 |
| EN12-4 | unit | 策略含 `Condition` | 启动失败并指出语句 |
| EN12-5 | unit | `RaceStore` 三条 | 收敛且 epoch 单调 |
| EN12-6 | perf | 64 个 20 MiB 对象，512 路并发 GET | mocks3 常驻内存增量 ≤64 MiB（HEAD 每次 GET 克隆正文，增量 ≥10 GB，回归用例） |

**验收标准**：EN12-1…6 通过，豁免 ≤5 条；GP-05 在两个最小权限账号下全绿（KPI-62 的 PR 部分）。

**任务拆分**：① 存储内核与持久化（1 日）；② 条件写、分段上传（0.75 日）；③ 桶、删除、Range、LIST（0.5 日）；④ 账号、IAM、过载（1 日）；⑤ 双后端用例框架与前四组（0.75 日）；⑥ 其余用例与真实样例录制（0.5 日）；⑦ 夹具切换与 `RaceStore`（0.5 日）。合计 5 日。

**风险**：RustFS 次版本可能改变错误码。GN-02 固定镜像摘要，升级摘要单独成 PR，用例差异即升级说明。

### EN-13 存储上限标定、RustFS 配置 A/B 与 kvs3 doctor

**目标与关联问题**：RC-43。把“慢在哪一层”变成可查的数字，给出有证据的 RustFS 参数，并让运维在 60 秒内发现配置问题。

**现状**：`benches/run_g0.sh` 只是命令清单，没有归因、有效性判断与入库。`deploy/rustfs/rustfs.env:2-11` 的取值没有本项目的测量依据；其中每集合 10 盘、EC:2、分片 2 MiB，EC 块为 8×2 MiB＝16 MiB，20 MiB 的行要跨 1.25 个块（推导）。没有任何自检工具。

**设计**

1. **标定工具**：扩展 `nullrecv`，增加 `--s3 --creds`（用 `kvs3-common` 签名）与并发、对象大小、GET/PUT/LIST/DELETE 选项；负载选项设计成可扩展的（EN-16 在其上增加 `--trailer 128`）；`crates/kvs3-bench/py/ceilings.py` 依次执行并输出 `proof/ceilings/<env>/ceilings.json`。

| 层 | 测法 | 限制因素 |
|---|---|---|
| L0 | 存储机上 `fio --readonly --direct=1 --rw=read --bs=2m`，对象为已有分片文件 | 盘与 PCIe |
| L1 | 存储机本机 `nullrecv --s3` 对 RustFS 环回 | RustFS 与 EC 解码 |
| L2 | 客户端 `nullrecv` 对存储机上的 `benchpeer` | 网卡、内核、交换机 |
| L3 | 引擎对存储机上的 `benchpeer` | 引擎 |
| L4 | 引擎对 RustFS | 组合 |

   归因规则：`L2 <10.35 GB/s` 查网络；`L1 <10.35 GB/s` 而 L0 充足，查 RustFS 参数；`L3 <0.92×L2` 归引擎；`L4 <0.92×min(L1,L2)` 归两者配合（许可、并发、次序）。R-02 触发时按 `0.92×min(L1,L2)` 改判 KPI-01，依据即本文件。
2. **RustFS A/B**：以 `deploy/rustfs/rustfs.env` 为基准逐项变化，不做全组合。分片大小按对象记录（`rustfs-1.1.0:docs/operations/erasure-shard-size.md:24-27`），可在同一集群上重启后写新对象比较。

| 编号 | 因素 | 取值 | 依据 |
|---|---|---|---|
| A1 | `RUSTFS_ERASURE_SHARD_BYTES` | 512 KiB、2 MiB（现值）、2.5 MiB | 2.5 MiB 使 20 MiB 行恰为一个 EC 块；16 MiB 行用 2 MiB 即对齐 |
| A2 | `RUSTFS_BITROT_VERIFY_OFFLOAD_MIN_BYTES` | 默认 2 MiB、512 KiB | 小于阈值的帧在解码任务内逐个校验，单流受单核限制（`rustfs-1.1.0:docs/operations/erasure-shard-size.md:32-40`） |
| A3 | `RUSTFS_RUNTIME_WORKER_THREADS` | 32、64（现值）、128 | — |
| A4 | `RUSTFS_OBJECT_MAX_CONCURRENT_DISK_READS` | 64（默认）、128 | 决定 ADR-05 的许可总额能否提高 |
| A5 | 每桶 ETag 算法 | md5、xxh3 | 写路径的 MD5 单流开销（`rustfs-1.1.0:docs/operations/nixl-s3-over-rdma.md:76-100`） |
| A6 | 版本 | 1.0.7、1.1.0 | 升级决策 |

   并发扫描 16、32、48、56、64、96 路，每点 ≥30 s。采纳规则：GET 吞吐或 CPU 的 95% 区间下界改善 ≥3%，且 p99 不劣化超过 10%；否则保持现值。结论写回 `deploy/rustfs/rustfs.env` 并在注释中给出证据路径。
3. **版本互通**：在专用盘上由 1.1.0 写入 1,000 个对象（三种行大小 × 单次与分段上传 × A1 的三种分片），停机后用 1.0.7 打开同一目录全部读回，核对正文与元数据；再反向一次。不得在现网盘上进行。
4. **未决问题的测量**（主文档 §7.2）：1.0.7 的条件写四种语义；`metadata=true` 的 LIST 在 1M 对象上每页耗时与 1、16、64 路并发速率；DeleteObjects 速率（1,000 键 × 1、4、8 路）；首字节 p50、p99；PUT 并发 8、16、28 路吞吐。
5. **`kvs3 doctor`**：`pyproject.toml` 增加 `[project.scripts] kvs3 = "kvs3.tools.cli:main"`，`doctor` 为第一个子命令（`python -m kvs3.tools.doctor` 等价）。`cli.py` 只维护一张“子命令→模块入口”的登记表并延迟导入，其他工作项的子命令（日志、监管等）在此登记，互不依赖。`doctor` 默认只读，不写业务键。镜像里的 `/usr/local/bin/kvs3` 是另一个脚本，自带命令表；wheel 在镜像中是解包安装，没有 console script（`deploy/docker/Dockerfile:97`）；容器入口遇到不认识的子命令会转去执行 `serve`。所以这两个脚本都要加入 `doctor` 并转交 `python -m kvs3.tools.cli`，否则在容器里执行自检反而会启动 vLLM。

```python
@dataclass(frozen=True)
class Finding:
    id: str; level: str            # OK | WARN | FAIL | SKIP
    value: object; expect: str; hint: str

CHECKS = [cfg, build, clock_skew, iam, creds, nic, numa, sysctl, shm, kernel, cpu, permits,
          rdma_timeout, kvcat, conditional_write, read_latency, read_throughput]

def run(ctx, budget_s=60.0) -> list[Finding]:
    end, out = time.monotonic() + budget_s, []
    for chk in CHECKS:                       # 便宜的在前；每项自带上限 chk.budget_s
        left = end - time.monotonic()
        if left < chk.budget_s:
            out.append(Finding(chk.id, "SKIP", None, "", "超出总预算")); continue
        try:
            out.append(chk(ctx, timeout_s=chk.budget_s))
        except Exception as e:               # 单项失败不影响其余；异常文本先过滤凭据
            out.append(Finding(chk.id, "WARN", None, "", redact(f"检查未完成: {type(e).__name__}: {e}")))
    return out
```

| 检查 | 方法 | FAIL / WARN 条件 |
|---|---|---|
| `cfg`、`build` | 解析两侧配置；比较 `_native`、kvcat 的 build id | 解析失败 / 标识不同 |
| `clock_skew` | S3 与 kvcat 响应的 `Date` 头 | >300 s / >60 s（SigV4 容差 900 s） |
| `iam`、`creds` | 引擎账号：LIST 1 条、GET 不存在的键须 404、写 `kv/_kvs3_probe/{inst16}`、读 `kvcat-meta/{bucket}/LEASE` 须 403；公开默认凭据须 403 | 任一不符 |
| `nic`、`numa` | 到端点的出口网卡：速率、MTU、队列、所在节点；与 `cpu_list` 比较 | 速率 <`link_bytes_per_s` / MTU <9,000、跨节点 |
| `sysctl` | `tcp_rmem`、`rmem_max` 对照 `deploy/rustfs/sysctl.conf:2-7` | — / 低于模板 |
| `shm`、`kernel`、`cpu` | `/dev/shm` 容量、`MADV_POPULATE_WRITE` 可用性、AVX2 | 容量 <`cpu_bytes_to_use` / 不可用 |
| `permits` | 同一存储机上各 kvcat 的 `get_permits_total`、`put_permits_total` 之和 | >56、>28 |
| `rdma_timeout` | 两端超时参数 | 不相等（仅 `rdma=on`） |
| `kvcat`、`conditional_write` | `/v1/readyz`、claim 往返、`fencing_mode` | 未就绪 / 往返 p99 >10 ms、degraded |
| `read_latency` | 从 LIST 取 ≤64 个现有对象，串行共 GET 50 次，每次以 Range 只取前 64 KiB | — / 首字节 p99 >200 ms |
| `read_throughput` | 同一批对象，16、32、56 路各 5 s；以 `recv_into(…, MSG_TRUNC)` 在内核丢弃正文，避免解释器拷贝成为瓶颈【待实测：能否达到链路上限】 | — / 最高值 <80% 链路；桶为空则 SKIP |

   输出人读表格与 `--json`；退出码 0＝无 FAIL，1＝有 FAIL，70＝自身异常，78＝参数或配置无法解析（后两个与 delivery 分册的约定一致）。`--role storage` 在存储机上改查 L0（只读抽样 5 s）、盘健康与 RustFS 环境变量（含 `RUSTFS_LOCKLESS_CACHE_BUCKETS` 不含元数据桶）。凭据只进内存，不出现在输出与 `--json` 中。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-bench/src/bin/nullrecv.rs`、`crates/kvs3-bench/py/ceilings.py` | S3 模式；编排与归因 | 扩展；新建 |
| `python/kvs3/tools/{cli,doctor}.py`、`pyproject.toml` | `main`、各检查；`[project.scripts]` | 新建 |
| `deploy/docker/rootfs/usr/local/bin/kvs3`、`deploy/docker/rootfs/usr/local/bin/kvs3-entrypoint` | 命令表 | 增加 `doctor`，转交 `kvs3.tools.cli` |
| `proof/ceilings/<env>/`、`deploy/rustfs/rustfs.env` | — | 结果；按结论修改并注明证据 |
| `benches/run_g0.sh`、`benches/g0_quick.sh` | — | 删除 |
| `docs/ops-runbook.md` | 排障入口 | 首步改为 `kvs3 doctor` |

**配置、指标、日志**：无新增产品配置。

**兼容、开关与回滚**：doctor 只读且可在任意版本组合上运行；缺少的接口（如旧 kvcat 无 `readyz`）记 SKIP。RustFS 参数逐项修改、逐项可退；A1 只影响新写入的对象。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN13-1 | perf | L0–L4 各 3 次 | 变异系数 <3%；`L4 ≤min(L1,L2)×1.03`，否则测法有误 |
| EN13-2 | real | 1.1.0 写、1.0.7 读，及反向 | 1,000 个对象全部一致，或明确列出不兼容项 |
| EN13-3 | unit | 给 doctor 植入 8 种错误：MTU 1,500、时钟差 400 s、shm 不足、许可超额、默认凭据可用、跨 NUMA、超时不等、kvcat 不可达 | 各自报出对应 id 与级别；HEAD 上该命令不存在（回归用例） |
| EN13-4 | e2e | 正常环境运行 doctor 两次；再在镜像内执行 `docker run <镜像> doctor` | ≤60 s，退出码 0；除 `kv/_kvs3_probe/` 下固定的一个 16 字节键（引擎账号无删除权限）外，桶内对象数不变；镜像内得到同样的报告而不是启动 vLLM |
| EN13-5 | unit | 输出中搜索访问密钥、令牌 | 0 命中 |

**验收标准**：五层上限与归因入库，KPI-01、KPI-02 有 L1、L2 作参照，KPI-27 有真实删除速率；A1–A6 各有结论；互通结论明确；doctor ≤60 s；§7.2 指派给本项的问题全部有数值。

**任务拆分**：① `nullrecv` S3 模式与 L0–L4（1 日）；② A1–A4（1 日）；③ A5、A6 与版本互通（0.75 日）；④ LIST、删除、首字节、PUT 速率（0.5 日）；⑤ doctor 框架与本机检查（0.75 日）；⑥ doctor 的权限、kvcat、读速率检查（0.5 日）；⑦ 植入测试、参数落地、文档（0.5 日）。合计 5 日。

**风险**：专用存储机不可用时，A/B 只能在小盘组上比较相对差异，绝对上限标 `target`；现网 1.0.7 的条件写测试只能在独立桶上做。

### EN-18 数据面混沌套件

**目标与关联问题**：RC-46。存储变慢、断开、挂死、黑洞、损坏时，每晚证明请求不失败、等待有上界、恢复及时；EN-06 存档的黑洞断言由红转绿。

**现状**：没有任何故障用例跨越进程边界。mocks3 能注入延迟与错误（`crates/kvs3-mocks3/src/faults.rs:8-47`），但不能制造 SYN 无应答、已建连接静默、整机限速这类发生在套接字以下的故障。HEAD 的两个已知错误判断正好相反：排队使 p99 超过 2 s 会误熔断（`crates/kvs3-engine/src/breaker.rs:175`），而真黑洞被记为取消、看不见（`crates/kvs3-engine/src/get.rs:640-642`）。

**设计**

1. **拓扑**：一台 `kvs3-cpu`，用网络命名空间隔离，不依赖真实网络。

```text
ns eng0 … eng15（每个引擎进程一个）─ veth ─┐
                                      br0 ─ htb 10 Gbit/s ─ veth ─ ns stor：RustFS 1.1.0 容器 + kvcat
控制进程（root）：tc netem · nft · docker pause/kill      端点地址 10.77.0.1、10.77.0.2（同一服务）
```

   链路限到 10 Gbit/s（1.25 GB/s）：单机可以轻松压满，“链路饱和而无故障”才能复现。为使准入判断与生产一致，行取 8 MiB/64 token、重算系数 a、b 同乘 3.68，此时“加载 ÷ 重算”与 20 MiB 行、11.5 GB/s 链路相同（推导）；16×32 路在途时单对象约 3.4 s（推导），超过 HEAD 的 2 s 阈值，能复现误熔断。

   内存：每个引擎的主层取 512 行（4.3 GB），请求长度取 8K 与 32K；16 个实例共占 69 GB 共享内存，`/dev/shm` 须重设为 ≥80 GB（缺省为内存的一半，在 128 GB 机器上不够）。128K 请求单个就要 17.2 GB 主层，不在本套件内跑，由 GN-03 的 KPI-08 场景覆盖。
2. **负载模型**：复用 EN-05 的 `ManagerDriver`（真实 manager、真实 `_native`），每个引擎进程循环执行模拟请求。重算时间按模板系数计算而不真的等待，因此无需 GPU：

```python
def sim_request(d, ctx, keys, n_tok, limit_s):
    t0 = monotonic()
    while (k := d.prefix(ctx, keys)) is None:          # RETRY 或提升未完成：本步延后
        if monotonic() - t0 > limit_s:
            return Failed("前缀查询未收敛")
        d.step(); sleep(0.020)                         # 调度步长 20 ms
    bad = [i for i in range(k) if not d.row_matches(keys[i])]
    if bad:
        return Failed(f"读到错误 KV：行 {bad[:4]}")
    return Ok(ttft=monotonic() - t0 + t_rec(n_tok) - t_rec(k * d.tpc), hit=k)
```

   `row_matches` 由键推出该行应有的内容，与主层对应行逐字节比较。**请求失败**的定义：tier 或 manager 抛异常；读到错误内容；`10 s＋2·T_rec` 内没有结论；引擎进程退出。
3. **场景与执行器**

```python
@dataclass(frozen=True)
class Step: at_s: float; name: str; do: Callable; undo: Callable; for_s: float
@dataclass(frozen=True)
class Scenario: id: str; instances: int; endpoints: int; backend: str; duration_s: float; steps: tuple[Step, ...]; checks: tuple
```

   执行器先跑 30 s 无故障对照段，再执行故障段与恢复段；通用检查自动附加：请求失败 0；每个请求 TTFT ≤(1+β)·T_rec；调度步 p99 相对对照段升幅 ≤5%；结束后审计无 `missing`（EN-07）。资源名统一带 `kvs3ch-<运行号>` 前缀，启动时清理残留、退出时逆序撤销，只终止自己启动的进程。失败自动重跑两次用于分类，但任何一次失败都判红。

| 场景 | 注入（自第 30 s 起） | 专项断言 |
|---|---|---|
| CH-01 | netem 延迟 20±5 ms，60 s | 摘除 0、熔断 0；准入带宽下降 |
| CH-02 | netem 丢包 0.1%，再 1%，各 60 s | 同上；重试不放大请求量超过 1.2 倍 |
| CH-03 | nft 对已建连接回 RST，每 5 s 一次、每次 200 ms，共 60 s | 截断率 <1%，不计按规则主动结束的作业（`stopped`、`no_first_byte`、`infeasible`）；无槽位泄漏 |
| CH-04 | 容器 SIGKILL，30 s 后重启 | ≤1 s 起一律 MISS；服务就绪后 ≤5 s 可读 |
| CH-05 | `docker pause` 30 s 后恢复 | 同上；恢复瞬间到达的旧响应不写入已释放槽位（内容检查） |
| CH-08 | mocks3 对 1% 对象翻转一个字节 | 坏行全部判 CORRUPT；重写后可再次命中 |
| CH-12a | 唯一端点双向丢包 60 s | KPI-43：≤1 s 摘除；此后请求零等待；窗口内单作业额外等待 ≤500 ms |
| CH-12b | 两端点之一丢包 60 s | KPI-44：吞吐 ≥健康时 90%；恢复后 ≤5 s 重新使用 |
| CH-12c | 全局限速到 1 Gbit/s，180 s | 摘除 0；停止规则生效；每实例每 90 s 至多 1 个请求超过重算 1.05 倍（ADR-04 的探索上限） |
| CH-13 | 16 实例以 `read_policy.mode=throughput`、`ttft_budget_s=600` 持续加载 120 s，另以 `benchpeer`→`nullrecv` 背景流补足；无故障 | 有效条件：链路利用率 ≥95%，否则按未运行处理。KPI-45：误熔断 0；心跳往返 p99 ≤500 ms |
| CH-15 | 写入方上传中 `kill -9`，另一实例请求同一前缀 | KPI-46：claim ≤5 s 撤销；额外等待 ≤min(0.5·T_rec, 300 ms) 加一个调度步 |

   - CH-08 用 mocks3 是因为真实 RustFS 会用自身校验拦下盘上损坏，表现为 5xx 而不是错误正文。
   - CH-13 必须用吞吐模式：缺省的 `ttft` 模式下链路根本不会被引擎压满。16 个实例各分得约 78 MB/s，32K 请求的加载估计约 55 s，而重算只要约 8 s，会全部改为重算（推导，`python/kvs3/policies.py:95-98`）。HEAD 对照组尤其如此：RC-01 使它拒绝加载，误熔断无从发生，结果是假绿。两侧用同一组参数。
   - 前置：CH-03 的截断率判据依赖断点重试（DP-05）；CH-15 依赖 claim 撤销与等待预算（DP-10、DP-11）。三者须先合入，其余场景不受影响。
4. **编排**：`nightly-chaos.yml` 串行执行，约 35 分钟；每个场景输出一份结果记录和一条时间线（注入、摘除、恢复、首个成功读的时刻），失败时附两侧日志与 `tc`、`nft`、`ss` 快照。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `tests/chaos/{world.py,runner.py,load.py,checks.py}` | `World`、`Scenario`、`sim_request` | 新建，EN-29 复用 |
| `tests/chaos/data_plane/ch*.py` | 11 个场景 | 新建 |
| `.github/workflows/nightly-chaos.yml` | GN-06 | 新建 |
| `proof/red/index.toml` | RC-79 | 转 `green` |

**配置、指标、日志**：只读取既有指标 `endpoint_state`、`load_outcome_total`、`read_admission_total`；不新增。

**兼容、开关与回滚**：测试代码。需要 root 与 `NET_ADMIN`，只在专用 runner 上执行；本地可用 `python -m tests.chaos run CH-12a` 单独运行。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN18-1 | chaos | 上表 11 个场景，R5.1 候选 | 通用与专项断言全部满足 |
| EN18-2 | chaos | CH-12a、CH-13 对 HEAD 制品（配置取制品包内 `config/` 的模板） | 前者等待超限、后者误熔断，均变红（回归用例）；CH-13 中 HEAD 确有加载发生（读字节 >0），否则该次无效 |
| EN18-3 | unit | 执行器中途被 SIGTERM | 命名空间、规则、容器全部清除 |
| EN18-4 | unit | 故意让 `row_matches` 返回假 | 判为请求失败，证明内容检查有效 |

**验收标准**：11 个场景连续 3 晚请求失败 0；KPI-43…KPI-46 达标；GN-06 单次 ≤45 分钟。

**任务拆分**：① `World` 与执行器（1 日）；② 负载模型与检查（0.75 日）；③ CH-01…CH-05、CH-08（0.5 日）；④ CH-12、CH-13、CH-15（0.75 日）；⑤ 夜间任务、HEAD 对照、转绿（0.5 日）。合计 3.5 日。

**风险**：netem 的时延抖动使边界断言偶发失败。阈值只取 KPI 给定值，不为消除抖动而放宽；误报率由 `gate-health.toml` 跟踪，超过 2% 时先修场景。

### EN-19 契约套件 v2：符号快照、reset 与 RETRY 语义、main 预警车道

**目标与关联问题**：RC-42、RC-88。上游任何影响本项目的签名或字段变化在当晚可见；mock 不再能偏离真实接口；为 DP-09、DP-10、CS-05 所依赖的语义补齐断言。

**现状**
- 本项目用到的 vLLM 符号散落在 `python/kvs3/compat.py:11-12`、`python/kvs3/vllm_tier.py:14-24`、`python/kvs3/namespace.py:8`、`python/kvs3/baseline.py:4`、`python/kvs3/connector.py:6`，没有清单。
- `compat.py` 用字段探测兼容 main（`python/kvs3/compat.py:16-18`），但从未对 main 运行过。0.35.0 与 main 的差异包括：`TransferJob` 变为带 `positions`、`materialize` 的抽象类，`JobResult` 增加 `finished_at`，构造参数由 `primary_kv_view` 换成父上下文，`ReqContext` 冻结（对比两份源码）。
- mock 的构造签名与真实不符：`ReqContext(req_id, positions=…)` 在 0.35.0 不成立，真实位置须逐个 `set_offload_key_position`（`vllm-0.35.0:vllm/v1/kv_offload/base.py:98-149`）。`tests/unit/test_mock_vllm_contract.py:48` 还断言了一个 0.35.0 没有的参数。

**设计**

1. **符号快照** `ci/vllm_symbols.py`
   - 静态扫描 `python/kvs3` 与 `tests/vllm_contract` 的 AST，收集全部 `vllm.*` 导入，与 `tests/vllm_contract/symbols/used.toml` 比较，漏登记即判红。私有依赖（`_offload_key_positions`、`_maximal_prefix_lookup`、`_VllmReqContext`、`NONE_HASH`）在清单中单列并注明用途。
   - 在真实 vLLM 环境中导出 JSON，提交为 `symbols/vllm-0.35.0.json`：

```json
{"vllm":"0.35.0","symbols":{
 "vllm.v1.kv_offload.tiering.base.JobResult":{"kind":"dataclass","frozen":false,"slots":true,
   "fields":[["job_id","JobId",false],["success","bool",false],["successful_keys","Collection[OffloadKey] | None",true]]},
 "vllm.v1.kv_offload.tiering.base.SecondaryTierManager":{"kind":"class",
   "abstract":["drain_jobs","get_finished_jobs","lookup","submit_load","submit_store"],"methods":{"on_schedule_end":"(self, context)"}},
 "vllm.v1.kv_offload.base.LookupResult":{"kind":"enum","members":["MISS","HIT","HIT_PENDING","RETRY"]}}}
```

   - 字段第三项表示是否有默认值。签名只记参数名、种类、有无默认值，不记注解文本，避免无意义差异。
   - GN-01 每晚重新导出并与入库文件比较，差异即红（KPI-61）。
2. **mock 受快照约束**：PR 级单测 `tests/unit/test_mock_matches_snapshot.py` 对 mock 中的每个类比较字段名、次序、默认值与构造参数，多出的参数也判红。据此重写 `tests/mock_vllm/`，模块布局与真实一致（`kv_offload/config.py`、`base.py`、`tiering/base.py`）；`tests/conftest.py` 的 `make_req_ctx`、`make_spec` 改用真实构造方式。
3. **语义用例**（全部经真实 manager，fake 与 native 两种引擎）：

| 用例 | 场景 | 断言 |
|---|---|---|
| 扫描 A | HIT×k、RETRY、MISS | 返回 None（延后），且 MISS 之后的键不再被询问 |
| 扫描 B | 同上，但等待预算已耗尽 | 返回 k；其后的键返回 MISS 且不进缺失缓存，发布后可命中 |
| 扫描 C | 全部 RETRY 384 键 | 每步 FFI 调用次数有上界（DP-10 后 ≤2 次） |
| 扫描 D | 等待期间写入方发布 | 下一步命中，不受旧批次影响 |
| 重置 A | 有排队、在途读写时 `reset_cache()` | 不触发 `vllm-0.35.0:vllm/v1/kv_offload/tiering/manager.py:1321-1324` 的断言 |
| 重置 B | 重置后立即查找 | MISS；`on_reset_flushed()` 后恢复命中 |
| 重置 C | 连续 100 次“加载中重置” | 无泄漏槽位，主层可用数复原 |
| 释放 A | 失败的加载带释放令牌，令牌**先于**完成项被引擎报告释放 | 事件最终置位（RC-73）；HEAD 先取令牌后取完成项（`python/kvs3/vllm_tier.py:594-599`），该次释放丢失，变红 |
| 释放 B | 令牌未释放时 `reset_cache()` | 等到释放后才返回 |
| 部分加载 | 成功子集为非连续行 | manager 接受；后续扫描只命中前缀 |
| 请求结束次序 | 先 `on_request_finished` 再到达完成项 | 不抛错，计数归零 |
| 事件 | 写入成功、已存在、跳过三种行 | `take_events()` 只含本次之后确实在层内的行 |

4. **main 预警车道**：`nightly-contract.yml` 的第二个任务，`continue-on-error: true`，环境为 vLLM main 的每夜镜像或 wheel【待核实：发布渠道与标签】。步骤：导出符号→与 0.35.0 快照生成差异→跑整套用例。结果写进一个固定标题的 issue（`actions/github-script@3a2844b7e9c422d3c10d287c895573f7108da1b3`），正文含差异、失败用例、连续全绿晚数；同类失败只更新不重开。EN-27 合入后，用例改跑 `tests/vllm_contract/main.lock` 固定的提交，每夜版只导出符号差异；固定提交连续 14 晚全绿后，由 EN-27 把它写入支持矩阵（§3.9）。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `ci/vllm_symbols.py`、`tests/vllm_contract/symbols/{used.toml,vllm-0.35.0.json}` | — | 新建 |
| `tests/vllm_contract/test_{scan,reset,release,events}.py` | — | 新建 |
| `tests/mock_vllm/`、`tests/conftest.py`、`tests/unit/test_mock_vllm_contract.py` | — | 按快照重写；最后一个改为快照比对 |
| `python/kvs3/vllm_tier.py` | `get_finished_jobs` | 不在本项修改；释放 A 登记为 RC-73 的红色断言，由 DP-19 修复 |
| `.github/workflows/nightly-contract.yml` | main 任务 | 新增 |

**配置、指标、日志**：无。

**兼容、开关与回滚**：mock 重写会牵动 135 条单测中使用 `positions=` 的部分，先加适配函数再替换；断言内容不变，单测数不减（由 gate 清单保证）。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN19-1 | contract | 0.35.0 重新导出 | 与入库快照差异 0 |
| EN19-2 | unit | 用 HEAD 的 mock 跑快照比对 | 至少 `ReqContext`、`TransferJob`、`OffloadingConfig` 三类不符（回归用例） |
| EN19-3 | unit | 在 `python/kvs3` 新增一个未登记的 vLLM 导入 | 判红 |
| EN19-4 | contract | 设计 3 的 12 条 | 除登记为红的释放 A 外全部通过，skipped 0 |
| EN19-5 | contract | main 任务人为失败两晚 | 只有一个 issue，更新两次；`gate` 与 GN-01 不受影响 |

**验收标准**：KPI-61 达标；main 车道连续运行 7 晚并产出首份差异报告。

**任务拆分**：① 符号工具与快照（0.5 日）；② mock 按快照重写（0.75 日）；③ 12 条语义用例（1 日）；④ main 车道与 issue 自动化（0.75 日）。合计 3 日。

**风险**：main 每夜制品可能暂时不可用或无法在 CPU 上启动：任务记为“未运行”，不计入连续晚数。

### EN-20 目录确定性仿真

**目标与关联问题**：RC-46。让目录的**生产代码**在可控的时钟、存储、网络、随机源上运行，每晚用 ≥10,000 个种子覆盖崩溃、延迟生效、双主、重放；任何失败都能用一条命令原样重现。它是 CS-04（默认 durable）的前置条件。

**现状**
- 六个后台循环与一个启动对账任务直接写在 `main` 里（`crates/kvs3-kvcat/src/main.rs:185`、`crates/kvs3-kvcat/src/main.rs:229`、`crates/kvs3-kvcat/src/main.rs:251`、`crates/kvs3-kvcat/src/main.rs:306`、`crates/kvs3-kvcat/src/main.rs:346`、`crates/kvs3-kvcat/src/main.rs:393`、`crates/kvs3-kvcat/src/main.rs:424`），没有任何测试能执行到它们的组合。
- 多数函数已接收 `now_ms` 参数，超时统一用 `tokio::time`。除 `main.rs` 的循环外，仍有 14 处直接取时钟：`real_now_ms`（`crates/kvs3-kvcat/src/state.rs:1317`）在 `state.rs`、`snapshot.rs`、`api.rs` 中分别被调用 3、2、6 次，`Instant::now` 有 3 处（`crates/kvs3-kvcat/src/state.rs:1511`、`crates/kvs3-kvcat/src/gc.rs:862`、`crates/kvs3-kvcat/src/reconcile.rs:87`）。
- 另有两处熵源不经过任何参数：`generation` 由局部变量地址与进程号拼成（`crates/kvs3-kvcat/src/state.rs:1328-1332`），`fresh_state_id` 依赖进程级计数器（`crates/kvs3-kvcat/src/state.rs:189-198`）。不替换它们，同一种子跑两遍的轨迹必然不同。
- 标准库 `HashMap`、`HashSet` 的迭代次序每进程随机，按它生成的删除批次与命名空间次序不可重现。

**设计**

1. **环境注入**（由 CP-10 随新模块一起引入，本项消费并补齐旧模块）：

```rust
// crates/kvs3-kvcat/src/env.rs
pub trait EnvOps: Send + Sync + 'static {
    fn now(&self) -> u64;                          // 墙钟毫秒：TTL、at_ms
    fn boot_ms(&self) -> u64;                      // CLOCK_BOOTTIME：租约
    fn rand_u64(&self) -> u64;                     // nonce、state_id、generation、抖动
    fn spawn(&self, name: &'static str, f: BoxFuture<'static, ()>);
    /// 生产：独立 OS 线程加自带的单线程 runtime（AV-03 的续租循环）；仿真：等同 spawn
    fn spawn_isolated(&self, name: &'static str, mk: Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>);
    /// 生产：spawn_blocking；仿真：就地执行
    fn run_cpu(&self, f: Box<dyn FnOnce() + Send>) -> BoxFuture<'static, ()>;
}
#[derive(Clone)]
pub struct Env(Arc<dyn EnvOps>);                   // 另有 now()、boot_ms()、rand_u64()、spawn() 等转发方法
impl Env {
    pub async fn cpu<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> R {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.0.run_cpu(Box::new(move || { let _ = tx.send(f()); })).await;
        rx.await.expect("cpu task panicked")       // 由 AV-06 的监督器接住
    }
    pub async fn yield_now(&self) { tokio::task::yield_now().await }
}
#[cfg(not(kvs3_sim))] pub type MapHasher = std::hash::RandomState;
#[cfg(kvs3_sim)]      pub type MapHasher = std::hash::BuildHasherDefault<std::hash::DefaultHasher>;   // 固定密钥
pub type Map<K, V> = std::collections::HashMap<K, V, MapHasher>;  // 用 default() 构造：new() 只对 RandomState 存在
pub type Set<K> = std::collections::HashSet<K, MapHasher>;
```

   - `Env` 是具体类型而不是泛型参数：`KvcatState` 在 kvcat 源码中出现 158 次，`KvcatState::new` 有 116 处调用、绝大多数在单测里（实测），泛型化会把类型参数传遍全部签名；CP-10、AV-03 也按 `env: Env` 使用。代价是一次虚调用，约 2 ns（推导），只出现在取时钟与派生任务处。
   - `KvcatState::new(cfg, store)` 签名不变并使用生产环境，另加 `with_env(cfg, store, env)`，现有单测不动。`generation` 与 `fresh_state_id` 改用 `rand_u64()`。
   - 除 `env.rs` 外，kvcat 不得直接调用 `tokio::spawn`、`spawn_blocking`、`std::thread::spawn`、`SystemTime::now`、`Instant::now`，由 clippy 的 `disallowed-methods` 判红。`spawn_blocking` 尤其不能留在仿真里：它的完成次序取决于操作系统的线程调度，与种子无关。
   - `main.rs` 的循环移入 `runtime::run(state, env)`，`main` 只剩参数解析与监听。AV-06 的监督逻辑以 `async fn supervised(…)` 给出，kvcat 用 `env.spawn(name, supervised(…))` 派生：监督器若自行调用 `Handle::spawn`，任务就不归节点管，仿真无法冻结或撤销它。其计时用 `tokio::time::Instant`（随虚拟时间走），抖动种子由调用方传入。
2. **运行时**：tokio `current_thread`＋`start_paused(true)`，所有任务空闲时虚拟时间自动跳到下一个定时器；`select!` 的分支随机性由 `Builder::rng_seed` 固定，该接口需要 `--cfg tokio_unstable`（核对 tokio 1.55.0 源码）。编译命令 `RUSTFLAGS="--cfg kvs3_sim --cfg tokio_unstable" cargo run -p kvs3-sim --release`，使用单独的 `CARGO_TARGET_DIR`。`start_paused` 需要 tokio 的 `test-util` 特性，只写在 `kvs3-sim` 的依赖里；发布构建以 `-p` 逐个指定二进制，不会合并到这个特性。
3. **存储模型**：`SimStore` 实现生产的 `ObjectStore`，语义取自 EN-12 的 `MemoryStore`（含 404/412 之分）。关键在于请求的生死与发起者无关：

```rust
async fn call<R: Send + 'static>(&self, op: Op, apply: impl FnOnce(&MemoryStore) -> R + Send + 'static)
    -> Result<R, StoreError>
{
    let p = self.plan.next(op);                            // 由种子预先生成：时延与故障
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mem = self.mem.clone();
    self.world.spawn(async move {                          // 挂在“世界”上而非节点上：节点崩溃后请求照样可能生效
        sleep(p.uplink).await;
        if p.fault == Fault::Before { let _ = tx.send(Err(p.err)); return; }   // 未生效
        sleep(p.late).await;                               // Fault::Late：客户端早已超时，至多 900 s 后才生效
        let r = apply(&mem);
        sleep(p.downlink).await;
        let _ = tx.send(if p.fault == Fault::After { Err(p.err) } else { Ok(r) });   // 已生效，调用方只见错误
    });
    rx.await.unwrap_or(Err(StoreError::Timeout("sim".into())))
}
```

   调用方自己的 `tokio::time::timeout` 照常生效，因此“超时但已写入”会自然出现。900 s 取自 SigV4 的有效窗口，与 ADR-12 的留存期 1,800 s 对应。DELETE 的 `Late` 上限取接管隔离期 20 s；另设剖面 `late_delete` 放宽到 900 s，此时 ADR-12 承认的残余窗口会出现，断言相应改为：误删只使读侧得到 404，不返回错误内容，absent 上报后目录收敛。
4. **节点**：每个节点是一组任务加一份 `KvcatState`，支持三种动作：`crash`（中止全部任务、丢弃内存，在途请求继续）、`freeze(d)`（用包装 future 让任务不被轮询，解冻后一次性补上，等价于 SIGSTOP 或虚拟机暂停）、`skew`（墙钟偏移与漂移）。同机 `flock` 以共享标志模拟。客户端经生产的 axum `Router` 发请求（`tower::ServiceExt::oneshot`），网络层可延迟、丢弃、重复投递，并按 §3.4 做发布重放。
5. **参照模型与不变量**：模型按“已应答的操作”维护最小必然状态与最大可能状态。

| 编号 | 不变量 | 检查时机 |
|---|---|---|
| INV-1 | `seq ≤ durable_seq` 的发布在任何崩溃后仍在；引擎重放后全部已应答发布都在 | 每次恢复后 |
| INV-2 | 目录标为 Present 的键，对象必存在（外部删除与带“待复核”标记的条目除外） | 每 60 s 与结束时 |
| INV-3 | 对键 k 第 g 代发出的删除，必有已落盘的 `DEL_INTENT(k,g)`，且生效时对象仍是第 g 代 | 存储每次执行 DELETE |
| INV-4 | 每个 `wal_id` 至多被成功创建一次；记录序号连续；FENCE 之后没有旧 `writer_epoch` 的记录 | 每次 WAL PUT 生效 |
| INV-5 | 被任一保留 generation 引用的分片与 WAL 不被删除；`wal_floor` 单调 | 每次 DELETE 与 MANIFEST 提交 |
| INV-6 | 引擎侧视图在追平后等于目录（同一 `timeline`） | 停止注入后 |
| INV-7 | 停止注入后 ≤60 s（虚拟时间）：恰有一个写者，待删与待写清空 | 结束时 |
| INV-8 | 不发生 panic，不出现不可达的任务 | 全程 |

6. **场景剖面**：`crash`（每 1–5 分钟崩溃）、`dual_writer`（两节点争主、冻结、时钟偏移）、`slow_store`（长尾、`Late`、LIST 超时）、`late_delete`、`migrate`（v1→shadow→v2→`export-v1`）、`mixed`。每个种子模拟 0.5–3 小时虚拟时间，200–2,000 个键，约 1 万次操作。单种子预计 0.2–0.3 s CPU，10,000 个种子在 16 核上约 3–4 分钟（推导）【待实测】，夜间预算 30 分钟，可跑到更多种子为止。
7. **可重现**：1% 的种子跑两遍，比较操作轨迹的 64 位散列，不同即判红（说明有未受控的随机源）。失败时输出种子、剖面与轨迹；故障计划是“第 n 次操作→故障”的显式列表，自动逐段删减，找出仍能复现的最小计划。重放命令：`cargo run -p kvs3-sim --release -- replay --profile dual_writer --seed 0x5eed --faults min.json --trace out.jsonl`。调度次序受 tokio、其他依赖与编译器版本影响，所以失败记录同时保存提交号，重放须在同一提交（同一锁文件与工具链）上进行。
8. **植入缺陷**：`crates/kvs3-sim/mutants/*.patch`，在临时检出中逐个应用后运行，不污染生产源码；补丁打不上即判红，提醒同步更新。

| 补丁 | 缺陷 | 应触发 |
|---|---|---|
| m1 | WAL 用无条件 PUT | INV-4 |
| m2 | 先发删除、后写意图 | INV-3 |
| m3 | 把 5xx 当作“日志结束” | INV-1 |
| m4 | 删除前不复核代次 | INV-3 |
| m5 | MANIFEST 提交前删除旧 WAL | INV-1、INV-5 |

9. **依赖次序**：INV-1 要从 v2 状态恢复，需要 CP-11 的读取端；INV-3 与 m2、m4 检查删除意图，需要 CP-12；INV-4 与 `dual_writer` 需要 AV-03 的租约和 AV-04 的 FENCE。环境、存储、节点、网络四部分在 CP-10 合入后即可动工，模型与植入缺陷在上述三项合入后收尾。CP-12 的万种子用例（CP-12-T7）归本项运行与判定，不作为 CP-12 自身的合入条件，否则两项互相等待。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-sim/`（`world.rs`、`store.rs`、`node.rs`、`net.rs`、`model.rs`、`profiles.rs`、`main.rs`、`mutants/`） | — | 新建 |
| `crates/kvs3-kvcat/src/env.rs`、`crates/kvs3-kvcat/src/runtime.rs` | `EnvOps`、`Env`、`Map`、`Set`、`run` | CP-10 建立，本项补齐旧模块的调用点 |
| `crates/kvs3-kvcat/src/{main,state,gc,reconcile,snapshot,api}.rs` | 时钟、熵源、派生任务、`HashMap`、`HashSet` | 改经 `Env`、`Map`、`Set` |
| `crates/kvs3-kvcat/clippy.toml` | `disallowed-methods` | 新建 |
| `Cargo.toml` | `check-cfg` | 增加 `cfg(kvs3_sim)`、`cfg(tokio_unstable)` |
| `.github/workflows/nightly-robust.yml`、`ci/gate.toml` | GN-08 仿真；PR 子集 | 新增：PR 跑 200 个固定种子，≤60 s |

**配置、指标、日志**：无产品侧改动。

**兼容、开关与回滚**：`Map`、`Set` 在生产构建中就是标准库类型；`Env` 的每次调用多一次虚分派，GP-09 的两个 kvcat 用例确认指令数增幅 <2%。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN20-1 | unit | 同一种子跑两遍 | 轨迹散列相同 |
| EN20-2 | unit | m1–m5 各跑 2,000 个种子 | 每个都被发现，且触发预期的不变量（回归用例：m1 即 HEAD 的写法，`crates/kvs3-kvcat/src/snapshot.rs:610-618`） |
| EN20-3 | unit | 六个剖面共 10,000 个种子 | 不变量违反 0 |
| EN20-4 | unit | 取一个失败种子，重放并删减 | 结果一致；最小计划的故障数 ≤原计划 |
| EN20-5 | unit | 节点冻结 30 s 后恢复 | 旧主退位，INV-4 成立 |

**验收标准**：KPI-66 的仿真部分达标；五个植入缺陷全部发现；连续 3 晚 0 违反后，CS-04 的该项前置条件成立。

**任务拆分**：① `Env` 与 `Map` 补齐旧模块（0.5 日）；② `SimStore` 与世界任务（1 日）；③ 节点的崩溃、冻结、时钟偏移（0.5 日）；④ 网络层、客户端与发布重放（0.75 日）；⑤ 参照模型与不变量（1 日）；⑥ 植入缺陷、删减与重放命令（0.75 日）；⑦ 夜间任务与 PR 子集（0.5 日）。合计 5 日。

**风险**
- 仿真只能发现模型内的故障：真实磁盘与网络行为由 EN-29 覆盖，两者的不变量用同一份定义。
- 若 CP-10 未按 `Env` 编写，本项要多花约 1 日补改；已列为 CP-10 的交付物要求（见第 4 节）。

### EN-21 跨组件 e2e 矩阵与 NIXL 桩

**目标与关联问题**：RC-44。真实 `_native`、真实 kvcat 与两种存储后端在行大小、类别、MAC、版本等组合下全流程可用；没有 RDMA 硬件也能执行 FFI 的注册、投递、拒绝、超时四条路径。

**现状**
- 端到端用例共 6 条（`tests/e2e/test_e2e_mock_vllm.py:53` 起），行大小固定 64 B（`tests/conftest.py:39`），类别固定 `shared`，恰好绕开默认的 `auto`→temp 路径（`python/kvs3/config.py:48`）。
- RDMA 只有替身级单测；`dlopen("libnixl_capi.so")` 之后的 20 个符号（`crates/kvs3-engine/src/rdma.rs:162-181`）从未被调用过。

**设计**

1. **成对覆盖**：`tests/e2e/matrix/factors.toml` 声明因素与约束，`gen.py` 以固定种子贪心生成覆盖全部两两组合的用例表 `cases.json`（入库，便于评审与重跑）；`check_cover.py` 在 PR 中验证覆盖完整。

```toml
row_bytes  = [1835008, 16777216, 20971520]       # 1.75、16、20 MiB
class      = ["auto", "session", "shared"]
durability = ["template", "temp", "durable"]     # template＝发布模板的默认映射
mac        = ["off", "v1"]
groups     = [1, 2]
backend    = ["mocks3", "rustfs"]
transport  = ["http", "rdma-stub"]
version    = ["N/N", "N/N-1", "N-1/N"]           # kvcat / 引擎
restart    = ["term", "kill9"]                   # 步骤 ⑤ 重启 kvcat 的方式
[[forbid]]
transport = "rdma-stub"
backend = "rustfs"                               # 桩只能与 mocks3 的投递仿真配合
[[forbid]]
transport = "rdma-stub"
version = "N/N-1"
```

   四个因素取三水平，下界为 9 条，预计 12–16 条。PR 子集固定 `backend=mocks3`、`version=N/N` 单独生成，约 9 条，每条 ≤20 s，合计 ≤5 分钟（GP-06）；全矩阵归 GN-11。
2. **每条用例的剧本**（两个引擎实例 A、B，均用真实 `RustFSKVTier` 与最小权限账号；一律设 `read_policy.mode=throughput`，否则 HEAD 与其后版本会因准入拒绝加载，被误读为“未命中”，准入逻辑由 GP-05 的 8 实例用例单独覆盖）：① A 首次请求：`auto` 类不得写入，`session`、`shared` 立即写入；② 清空 A 的主层后第二次出现同一前缀，`auto` 类写入。在真实 manager 上，不清空就直接命中主层，冷层收不到查询也收不到写作业，步骤 ③ 之后全部空转；③ 等 B 可见，记录时延；④ B 查找并加载，逐字节核对；⑤ 按 `restart` 因素以 SIGTERM 或 `kill -9` 重启 kvcat，B 清空主层后再读；⑥ A、B 并发写同一前缀，恰好一份被发布；⑦ 删除一个对象后 B 读，报 absent，目录收敛；⑧ `drain_jobs` 与关闭；⑨ 审计无偏差。

   manager 按环境选用：GN-11 在契约镜像内用真实 manager（EN-05 的 `ManagerDriver`，清空即 `reset_primary()`）；PR 子集所在的托管 runner 没有 vLLM，用受快照约束的 mock（EN-19），它没有主层，清空是空操作。
3. **长跑用例（GN-11）**：10 万个前缀依次第二次出现（KPI-10），先完整走一遍再走第二遍，主层行数 ≤总行数的 1/10，保证第二次出现时旧行已被淘汰；写入 10 分钟（R5.2 起另加 1 小时）后复用（KPI-48）；限速下写入回放（KPI-11）。
4. **NIXL 桩** `crates/kvs3-nixl-stub`（cdylib，产物 `libnixl_capi.so`），导出 `crates/kvs3-engine/src/rdma.rs:162-181` 的全部 20 个符号，签名与 `crates/kvs3-engine/src/rdma.rs:66-94` 一致：

```rust
#[no_mangle]
pub unsafe extern "C" fn nixl_capi_create_configured_agent(
    name: *const c_char, cfg: *const AgentConfigC, out: *mut *mut c_void) -> c_int {
    if let Some(rc) = plan("create_agent") { return rc; }          // 按计划文件注入失败
    // 允许同机的 mocks3 用 process_vm_writev 写入本进程，模拟服务端 RDMA WRITE
    libc::prctl(libc::PR_SET_PTRACER, libc::PR_SET_PTRACER_ANY, 0, 0, 0);
    *out = Box::into_raw(Box::new(Agent::new(CStr::from_ptr(name), &*cfg))).cast();
    0
}
#[no_mangle]
pub unsafe extern "C" fn nixl_capi_get_local_md(agent: *mut c_void, data: *mut *mut c_void, len: *mut usize) -> c_int {
    let md = (*agent.cast::<Agent>()).metadata_json();              // {"stub":1,"pid":…,"regions":[[addr,len],…]}
    let p = libc::malloc(md.len());                                 // 引擎用 libc::free 释放，必须来自 malloc
    std::ptr::copy_nonoverlapping(md.as_ptr(), p.cast(), md.len());
    *data = p; *len = md.len(); 0
}
```

   引擎用 `libc::free` 释放元数据（`crates/kvs3-engine/src/rdma.rs:380`），桩因此不能用 Rust 分配器。计划文件放在动态库同目录（`dladdr` 定位），不用环境变量；桩把每次调用与参数写入调用日志，供断言“注册与注销成对”。引擎在 DP-19 之前只按库名加载（`crates/kvs3-engine/src/rdma.rs:122`），测试进程以 `LD_LIBRARY_PATH` 指向桩所在目录，之后改用 `rdma_capi_path`。桩与投递仿真只在 Linux 上编译。
5. **投递仿真**（mocks3，仅在请求带 `x-rustfs-nixl-*` 头时启用）：解出 pid 与注册区，校验 `dram:0:0x{addr}:{len}` 落在注册区内，再用 `process_vm_writev` 写入正文。应答语义取自 `rustfs-1.1.0:docs/operations/nixl-s3-over-rdma.md:96-125`。

| 规则 | 行为 | 引擎应有结果 |
|---|---|---|
| `deliver` | 写入后回 200、`x-amz-rdma-reply: 200`、`x-amz-rdma-bytes-transferred`，空正文 | 成功，零拷贝计数增加 |
| `ignore` | 不带 RDMA 应答头，走普通 HTTP 正文 | 成功，`rdma_fallback` 计数 |
| `refuse` | 403 或 404 | 已结算，槽位立即可用 |
| `late_write` | 不应答，T＋1 s 后才写入 | 该行未决并隔离；隔离期内槽位不得复用，期满后写入不影响新数据 |
| `partial_500` | 写一半后回 500 | 按 ADR-16 规则 3 隔离 |
| `short` | `bytes-transferred` 少于应有 | 校验失败，不得判成功 |

   本项合入时引擎仍是 HEAD 的隔离方式：整个作业共用一个时长 `transfer_timeout_ms＋release_margin_ms`（`crates/kvs3-engine/src/lib.rs:172-176`），`late_write` 与 `partial_500` 按此断言。按行隔离与分档时长由 DP-20 在同一个桩上断言（DP20-E1、DP20-E2）。

6. **N−1 制品**：GN-10 从发布附件取上一发布的 tar；首轮用 HEAD 制品（§2.3）。状态文件、快照、协议三类互通各由剧本步骤 ⑤ 覆盖；完整升级回滚流程属 EN-31。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `tests/e2e/matrix/{factors.toml,gen.py,check_cover.py,cases.json,test_matrix.py}` | — | 新建 |
| `tests/e2e/long/` | 三个长跑用例 | 新建 |
| `crates/kvs3-nixl-stub/` | 20 个导出符号 | 新建；GP-03 不打入发布制品 |
| `crates/kvs3-mocks3/src/rdma_sim.rs`、`crates/kvs3-mocks3/src/faults.rs` | 投递仿真；`rdma` 规则 | 新增 |
| `tests/e2e/test_e2e_mock_vllm.py` | 6 条 | 并入矩阵剧本后删除，清单同步更新 |
| `.github/workflows/{ci,nightly-e2e}.yml`、`ci/gate.toml` | GP-06、GN-10、GN-11 | 新增 |

**配置、指标、日志**：无新增产品配置；RDMA 用例开启 `rdma_unsafe`（EN-04 的测试开关），DP-19 之后改用 `rdma=on` 与 `rdma_capi_path`。

**兼容、开关与回滚**：测试代码。`process_vm_writev` 需要内核允许同用户附加，桩已声明放行；仍被拒绝时用例判红而不是跳过。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN21-1 | e2e | PR 子集 | 全部通过，≤5 分钟，skipped 0 |
| EN21-2 | e2e | 全矩阵 | 全部通过 |
| EN21-3 | e2e | HEAD 制品跑 `class=auto, durability=template`，写入 1 分钟与 10 分钟后各复用一次 | 前者命中，证明链路可用；后者未命中（RC-63，回归用例） |
| EN21-4 | engine | 桩的六种投递规则 | 上表各行；`late_write` 后槽位内容不被改写 |
| EN21-5 | engine | 20 个符号逐个返回错误 | 引擎回落 HTTP，已创建的句柄全部销毁（调用日志成对） |
| EN21-6 | unit | 从 `cases.json` 删去一条 | `check_cover.py` 判红并指出未覆盖的组合 |

**验收标准**：GP-06 进入 `gate`；GN-10、GN-11 连续 3 晚全绿，并给出 KPI-10、KPI-11、KPI-48 的夜间数值；`crates/kvs3-engine/src/rdma.rs` 的行覆盖 ≥80%，用 `cargo llvm-cov show-env` 给出的环境构建插桩 wheel 后运行 EN21-4、EN21-5 测得。

**任务拆分**：① 生成器与覆盖检查（0.5 日）；② 剧本与 PR 子集（0.75 日）；③ RustFS 后端与 N−1（0.5 日）；④ 三个长跑用例（0.75 日）；⑤ 桩的 20 个符号与失败注入（0.75 日）；⑥ 投递仿真六种规则（0.5 日）；⑦ 夜间任务与清单（0.75 日）。合计 4.5 日。

**风险**：桩只能证明 FFI 次序、隔离与回落逻辑，不能证明真实网卡行为；后者只由 GW-02 下结论。

### EN-24 覆盖率棘轮、死代码与大文件拆分

**目标与关联问题**：RC-57、RC-61。覆盖率只升不降；没有调用者的代码不再存活；单个非测试源文件 ≤2,500 行。

**现状**
- Rust 覆盖率从未测量。Python 单测要求 100% 分支覆盖（`.github/workflows/ci.yml:40`），部分用例只为凑分支而写。
- 四个 crate 根豁免死代码：`crates/kvs3-engine/src/lib.rs:1`、`crates/kvs3-kvcat/src/lib.rs:1`、`crates/kvs3-kvcat/src/main.rs:1`、`crates/kvs3-mocks3/src/main.rs:1`。没有生产调用者的函数：`verify_get`（`crates/kvs3-engine/src/verify.rs:40`）、`pick_next_read`（`crates/kvs3-engine/src/sched.rs:9`）只有单测调用，`parse_url_parts`（`crates/kvs3-common/src/s3/sigv4.rs:677`）无人调用。`constant_time_eq` 有两份（`crates/kvs3-kvcat/src/api.rs:46`、`crates/kvs3-common/src/s3/sigv4.rs:695`）。`verify_get` 的 18 处断言测的是生产不走的校验路径，给出虚假的安全感。
- EN-02 之后，非测试部分超过上限的只剩引擎 `lib.rs`（4,374 行）；kvcat `state.rs` 为 2,477 行，紧贴上限。

**设计**

1. **覆盖率**：GP-02 增加 `cargo llvm-cov nextest --workspace --no-report`，再 `cargo llvm-cov report --json --summary-only`。`ci/check_coverage.py` 从 `data[0].files[].summary.lines` 按 crate 与关键模块汇总，排除 `src/tests/`、`main.rs` 的参数解析、`kvs3-bench`、`kvs3-loadgen`、`kvs3-nixl-stub`、`kvs3-sim`。

```toml
# ci/coverage-baselines.toml
allowed_drop_pp = 0.2
[crate.kvs3-engine]
floor = 80.0
covered = 0            # 首次运行后由脚本写入
count = 0
[module.sign-and-http]                      # KPI-65 的“签名与 HTTP 解析”
floor = 90.0
paths = ["crates/kvs3-common/src/s3/sigv4.rs", "crates/kvs3-common/src/s3/http1.rs"]
```

   判红：低于 `floor`；或比基线低 0.2 个百分点以上。基线每周由机器人 PR 上调，只能人工下调。首次测量低于 80% 的 crate 先以实测值为 `floor`，并在本项内补测到达标；缺口过大时由 KPI-65 的负责人决定顺延，不得直接降低目标。
   关键模块清单共八组：读执行器、准入与预算、写路径、目录内核、持久化、围栏、删除、签名与 HTTP 解析，各自列出文件路径，随拆分更新。
2. **Python**：口径改为行与分支合计 ≥95% 且单 PR 降幅 ≤0.2 个百分点；删除没有断言的凑数用例，用真实路径补足。PR 上先以 `coverage combine` 合并 `py-unit`、`py-integration`、`e2e-smoke` 的数据再判定；只有真实 vLLM 才会执行到的行登记在 `ci/coverage-baselines.toml`，不计入 PR 的分母，由 GN-01 的覆盖数据每晚核对。
3. **死代码**：移除四处豁免，`dead_code` 由 `-D warnings` 判红；删除上述函数及只测它们的用例；`constant_time_eq` 只留 `kvs3-common` 一份。确需保留的单项写 `#[allow(dead_code, reason = "…")]`。`kvs3-common` 的公开函数不会触发该告警，改由 `ci/unused_pub.py` 在 `lint` 中检索：全仓除定义与测试外无引用即报错。
4. **拆分**：只移动、不改逻辑，校验方法同 EN-02（移动前后用例集合相等、指令数不变）。引擎 `lib.rs` 按 HEAD 的行段划分：

| 新文件 | 内容（HEAD 行段） | 约行数 |
|---|---|---:|
| `lib.rs` | 模块声明、`_native` 注册（1–49、4357–4374） | 70 |
| `ffi.rs` | `Completion`、`Engine` 与全部 `#[pymethods]`（3384–4356） | 970 |
| `inner.rs` | `ControlState`、降级状态、`EngineInner`、RDMA 隔离时长（166–176、566–648、805–1653） | 940 |
| `packed.rs` | 打包键辅助、布局校验、键转换（50–159、319–395） | 190 |
| `jobs.rs` | `GetJob`、`PutJob`、`PutMetaItem`、排队与过期（396–565、2318–2446） | 300 |
| `bootstrap.rs` | 凭据、客户端、注册、启动探测、初始化（1654–1872、1920–2114、2264–2317） | 470 |
| `epoch.rs` | 权重版本、切换（1873–1919、2115–2263、3080–3094、3191–3215） | 240 |
| `loops.rs` | delta、heartbeat、report、timer，压实阈值（178–181、188–194、2447–2906、3095–3190） | 570 |
| `publish.rs` | 发布队列与循环，批量与退避常量（182–186、196–318、2907–3079） | 300 |
| `dispatch.rs` | 选取与派发（3216–3383） | 170 |

   行段以 HEAD 为准，DP-03、DP-15 等合入后按同样的职责边界调整；预取缓存（160–165、649–804）届时已由 DP-17 删除。`state.rs` 的 `Metrics` 已由 CP-03 移到 `metrics.rs`，`NsState` 已由 CP-09 删除，余下部分拆为 `types.rs`（协议与持久化类型）与 `service.rs`（`KvcatState` 的方法）。`ci/check_file_size.py` 在 `lint` 中强制上限，豁免清单为空。
5. **`unwrap`**：对 `crates/kvs3-engine`、`crates/kvs3-kvcat` 的非测试代码启用 `clippy::unwrap_used`、`clippy::expect_used`。锁统一用 AV-06 提供的 `kvs3_sync::Lock`、`RwLk` 或 `lock_or_recover()` 取得，其余改为显式错误；确实不可能失败处写带理由的 `#[expect]`。EN-01 留下的 ruff、mypy 豁免在此清零。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `ci/check_coverage.py`、`ci/coverage-baselines.toml`、`ci/check_file_size.py`、`ci/unused_pub.py` | — | 新建 |
| `.github/workflows/ci.yml` | `rust-test` | 增加覆盖率步骤 |
| 四个 crate 根 | `#![allow(dead_code)]` | 删除 |
| `crates/kvs3-engine/src/lib.rs`、`crates/kvs3-kvcat/src/state.rs` | — | 按上表拆分 |
| `crates/kvs3-engine/src/{verify,sched}.rs`、`crates/kvs3-common/src/s3/sigv4.rs`、`crates/kvs3-kvcat/src/api.rs` | 死代码、重复函数 | 删除 |
| `tests/unit/test_coverage_extras.py` | 无断言用例 | 删除或补断言 |

**配置、指标、日志**：无。

**兼容、开关与回滚**：拆分按文件逐个 PR，每个可独立 revert；与 DP-15 等同时进行的改动错开合入。前置为 AV-06（`lock_or_recover` 与锁类型替换）、DP-17（删除预取缓存）、CP-09（替换 `NsState`）：任一未合入时，`unwrap` 的 lint 无法清零，拆分也会与它们改同一行段。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN24-1 | unit | 删去一个被覆盖函数的用例 | 棘轮判红 |
| EN24-2 | unit | 新增一个无调用者的私有函数 | 编译失败；HEAD 因豁免而通过（回归用例） |
| EN24-3 | unit | 拆分前后 | 用例集合相等；GP-09 的 12 个用例指令数变化 <0.1% |
| EN24-4 | unit | 文件大小检查 | HEAD 的 `lib.rs` 判红；拆分后通过 |

**验收标准**：KPI-65 达标；`dead_code` 豁免 0 处；非测试源文件最大行数 ≤2,500。

**任务拆分**：① 覆盖率任务、基线、棘轮（1 日）；② 死代码与 `unwrap`（0.75 日）；③ 引擎 `lib.rs` 拆分（0.75 日）；④ kvcat `state.rs` 拆分（0.5 日）；⑤ 补测与豁免清零（0.5 日）。合计 3.5 日。

**风险**：覆盖率插桩使 `rust-test` 变慢约 1 倍【待实测】；超过 5 分钟时把覆盖率拆成独立任务并行执行。

### EN-29 混沌全集、加速时钟 soak 与双向审计

**目标与关联问题**：RC-46。把控制面故障并入每晚的混沌套件，使 CH-01…CH-17 与 CH-19 全部自动运行；再用 1 小时 soak 让 TTL、水位、checkpoint、切换各发生 ≥20 次，结束后目录与对象桶双向一致。

**现状**：控制面没有任何故障用例。持锁 panic 会使组件静默失效（引用 RC-82），用量读数失败按 0 处理（`crates/kvs3-kvcat/src/gc.rs:54`），这两类问题只有在真实进程里注入才能验证。

**设计**

1. **故障钩子制品**：有些故障必须发生在代码的精确位置（检查租约之后、发出删除之前；持锁期间 panic），进程外工具做不到。把 AV-04、AV-06 各自的注入钩子统一为一个宏：

```rust
// crates/kvs3-common/src/failpoint.rs
#[macro_export]
macro_rules! fail_point { ($site:literal) => {{ #[cfg(feature = "fault-hooks")] $crate::failpoint::hit($site); }} }
// 动作：panic | stop（raise(SIGSTOP)）| sleep:<ms> | off；每 100 ms 检查 <可执行文件或 .so>.failpoints 的 mtime
// 文件格式每行一条：site=action[;times=N]；引擎另有 _native.__set_failpoint__(site, action)，仅存在于该构建
```

   GP-03 在同一提交、同一参数下多构建一份 `kvs3-artifacts-fault`，**只供 CH-14 与 CH-16 使用**，其余场景仍用发布制品。钩子模块内置一个 `#[used]` 的标记字符串 `KVS3-FAULT-HOOKS`，GP-03 断言它在故障制品中检索得到、在发布制品中检索不到。不以函数名判断：内联与剥离符号之后，函数名在两种制品里都可能不存在，断言会恒真。
2. **新增场景**（执行器、负载、通用检查沿用 EN-18）

| 场景 | 注入 | 专项断言 |
|---|---|---|
| CH-06 | 依次对主 kvcat `kill -9`、SIGTERM、切断它到 RustFS 的连接，各 5 次。主备以不同用户运行，nft 按 uid 丢包；只断引擎到主的路径不算故障，租约照常续期，备机不应接管 | KPI-40：RTO ≤10 s、计划内 ≤2 s；KPI-41：引擎重放后已应答发布丢失 0 |
| CH-07a | 填盘使占用率越过 `ew` | ≤60 s 停写并告警；读命中率不变；水位回落后自动恢复 |
| CH-07b | 卸载一个计量挂载点；写量来源报错 | 按 AV-05 的比例规则：≤10% 失败只告警，超过则停写 |
| CH-09 | 引擎读取途中经 S3 接口删除对象；同时触发 GC | 无错误 KV；absent 上报后目录收敛；重新写入可命中 |
| CH-10 | 更换权重（指纹改变）；fenced 模式推进 epoch | 新指纹下旧 KV 命中 0；切换期间无阻塞 |
| CH-11 | 主备 kvcat 同停 10 分钟 | 已知对象读成功率 ≥99%；份额过期后写入停止；恢复后首分钟请求峰值 ≤稳态 2 倍 |
| CH-14 | 误起第二个 kvcat；主在三个钩子处 SIGSTOP 30 s 后恢复 | KPI-42：目录覆盖 0、健康对象误删 0；旧主自退。RustFS 不检查预签名删除的有效期时（AV04-R1），停在删除钩子的轮次按 ADR-12 单独计数。每晚 50 轮（10 组互不相干的主备并行），发布前 1,000 轮 |
| CH-16 | control 锁、命名空间锁、GC 循环内各触发一次 panic | KPI-47：引擎转为只答 MISS；kvcat ≤10 s 恢复服务 |
| CH-17 | 重启期间 WAL GET 503、LIST 超时、段尾一个字节翻转 | 已落盘变更丢失 0；损坏段使该 ns 标为 truncated，不得清扫任何对象 |
| CH-19 | 一个实例用错 MAC 密钥、`temp_bucket`、凭据（分三次） | 健康对象被打墓碑 0；异常实例被隔离并告警；其余实例命中率不变 |

   前置：CH-07 需要 AV-05，CH-10 需要 CS-05，CH-16 需要 AV-06，CH-19 需要 CS-03；四项未合入时对应场景必红，不得以跳过处理。

3. **加速 soak**（GN-07）。“加速”指缩短可配置的周期，不改系统时钟：时钟跳变本身会引入与生产无关的行为，这部分归 EN-20。

| 机制 | 生产值 | soak 值 | 1 小时触发次数（推导） |
|---|---|---|---:|
| temp TTL 与宽限 | ≤3,600 s、60 s | 60 s、60 s | 约 30 |
| 水位淘汰 | hw 0.85、lw 0.75 | 阈值不变；RustFS 数据放在容量受限的环回设备上，使 hw 与 lw 之间的 10% 恰为 90 s 的写入量，并先预填到 lw | 约 24 |
| 分片 checkpoint 一轮 | 4,096 s | 120 s | 约 30 |
| 主备切换 | — | 每 150 s，SIGTERM、`kill -9`、SIGSTOP 轮换 | 24 |
| 快照重建 | 按变更量 | 同左，键数 100k 使其频繁发生 | ≥20 |
| WAL 留存清理 | 1,800 s | **不缩短**：它由 SigV4 有效窗口决定 | 1–2 |

   水位不能靠调小 `total_bytes` 触发：占用率取自 `statvfs`（`crates/kvs3-kvcat/src/dwpd.rs:262-284`），`total_bytes` 只用来把占比换算成要淘汰的字节。写入 0.1 GB/s、单盘无纠删时，环回设备约 90 GB（推导）。

   负载：8 个引擎进程（真实 manager）加 92 个虚拟实例（EN-07），沿用 EN-18 的限速链路，读写总量为链路的 70%。目录分两组，各有独立的桶，周期参数相同：**甲组**为主备一对，按上表节奏切换，接全部引擎进程与 46 个虚拟实例；**乙组**为单个从不重启的 kvcat，接其余 46 个虚拟实例。每次触发由指标计数确认；任一机制触发少于 20 次（留存除外）则本次 soak 无效。
4. **泄漏判定**：每 10 s 采样引擎与 kvcat 的 RSS、线程数、句柄数、`quarantined_slots`。kvcat 只取乙组：甲组的进程每 150 s 就换一次，RSS 不断归零，看不出任何泄漏。丢弃前 10 分钟，用 Theil–Sen 估计斜率（对毛刺不敏感）并取 95% 区间：下界 >1%/h 判红；点估计 >1%/h 而下界未过时自动延长 30 分钟再判。线程与句柄数首尾相差 >5 判红。
5. **双向审计**：停写后等待一个窗口，运行 EN-07 的 `audit`，三类偏差均须为 0；另抽 1,000 个 Present 键做完整 GET 与 xxh3 核对。CH-06、CH-14、CH-17 每个场景结束后也各审计一次。
6. **编排**：GN-06 全集约 90 分钟，GN-07 约 75 分钟，同机串行（推导）。任一场景红则 soak 仍继续，两者结论独立。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/failpoint.rs`、各 crate 的 `Cargo.toml` | `fail_point!`、特性 `fault-hooks` | 新建；kvcat 9 处、引擎 4 处埋点 |
| `tests/chaos/control_plane/ch*.py` | 上表场景 | 新建 |
| `tests/soak/{run.py,plan.toml,stats.py}` | 编排、触发计数、斜率 | 新建，EN-32 复用 |
| `ci/pack_artifacts.py`、`.github/workflows/{ci,nightly-chaos}.yml` | 故障制品；GN-06 全集、GN-07 | 扩展 |

**配置、指标、日志**：需要 kvcat 把 checkpoint 一轮的目标时长做成可配置项（见第 4 节 D5）；其余用既有键。

**兼容、开关与回滚**：`fault-hooks` 关闭时宏展开为空语句，GP-09 确认指令数不变。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN29-1 | chaos | CH-01…CH-17、CH-19 | 请求失败 0；专项断言全部满足（KPI-49） |
| EN29-2 | chaos | CH-06、CH-14 的“误起第二个 kvcat”变体对 HEAD 制品 | 变红：前者无备机可接管，后者两个进程互相无条件覆盖（回归用例） |
| EN29-3 | soak | 1 小时加速 soak | 触发次数、斜率、句柄数、审计全部合格 |
| EN29-4 | soak | 给乙组 kvcat 植入每小时 2% 的泄漏 | 斜率判定变红 |
| EN29-5 | unit | 审计前手工删 1 个对象、加 1 个孤儿 | 审计各报 1 条 |
| EN29-6 | contract | 分别在发布制品与故障制品中检索标记字符串 | 前者 0 命中，后者 ≥1 命中 |

**验收标准**：GN-06 全场景与 GN-07 连续 7 晚全绿；KPI-40、KPI-41、KPI-42、KPI-47、KPI-49 与 KPI-66 的 soak 部分达标。

**任务拆分**：① 钩子与故障制品（0.75 日）；② CH-06、CH-07、CH-11（0.75 日）；③ CH-09、CH-10（0.5 日）；④ CH-14、CH-16（0.75 日）；⑤ CH-17、CH-19（0.5 日）；⑥ soak 编排与统计（1 日）；⑦ 全量夜跑与误报治理（0.75 日）。合计 5 日。

**风险**：故障制品与发布制品的代码布局不同，时序可能略有差异；因此精确位置类场景之外一律用发布制品，CH-14 另有“误起第二个 kvcat”的变体直接在发布制品上跑。

### EN-32 72 h soak、真机验收与 GA 判定

**目标与关联问题**：RC-43、RC-46。用一次不间断的 72 小时运行和一份可复核的证据包，决定 R5.4 能否发布。

**现状**：没有发布判定标准，也没有任何长时间运行记录。

**设计**

1. **72 h soak（GR-01）**
   - **候选冻结**：P3 全部工作项合入后打 `-rc` 标签并切出 `release/0.5` 分支，P5 的提交只进 `main`。此后，7 晚夜间门禁、GW-01、KPI-07、72 h soak 与四项演练全部针对同一份制品（build id 与 `SHA256SUMS` 相同），夜间工作流以手动输入 `candidate` 指定该标签。EN-29 的 7 晚验收直接用候选制品跑，与 GR-02 是同一段时间，不另占日程。产品代码的任何改动都产生新候选，7 晚重新计数；GA 标签必须打在同一提交上（EN-30 会比对 GR-01 所测制品）。
   - 环境：`kvs3-metal`，RustFS 1.1.0、主备 kvcat、16 个引擎进程加 84 个虚拟实例；全部使用发布候选制品与发布模板，**周期参数取生产值**（与 GN-07 相反，这里要证明真实参数下稳定）。
   - 负载：L4 上限的 70%；写入取写预算的 70%。两个桶：小行桶预灌 5M 个 1.75 MiB 对象（9.2 TB，按 4 GB/s 约 38 分钟，推导）以提供目录规模，20 MiB 行的大行桶从空开始增长到水位。
   - 请求长度：小行桶 8K/32K/128K＝6:3:1，大行桶 8K/32K＝2:1。20 MiB 行的一个 128K 请求要占 42.95 GB 主层，16 个进程放不进 256 GB 的客户端；大行桶的 8 个引擎各取 512 行（10.7 GB），小行桶的 8 个各取 4,096 行（7.5 GB），合计 146 GB（推导）。大行的 128K 加载由 GN-03 的 KPI-08 场景与 GW-01 覆盖。
   - 故障轮换：每小时第 10 分钟注入一项、持续 5 分钟，17 个场景循环 4 轮，占 68 小时；第 1、72 小时不注入，第 24、48 小时各做一次计划内切换与引擎滚动重启。轮换不含 CH-16：它需要故障制品，而本次运行必须全程使用候选制品，其证据取自 GN-06。CH-14 用“误起第二个 kvcat”与进程外 SIGSTOP 两种变体。
   - 判定：请求失败 0；RSS 斜率 95% 区间下界 ≤1%/h 且全程增幅 ≤10%；每 12 小时一次在线审计，最终审计偏差 0。性能不得随时间衰减：每小时剔除注入起的 10 分钟后，统计对象时延 p99、claim p99、整机 CPU·s/GB、快照成功率，对 72 小时序列做 Theil–Sen 趋势估计，末小时相对第 2–6 小时的趋势劣化，p99 类 ≤10%，其余 ≤5%。不逐小时比较单点：p99 的抽样噪声与注入余波会使它必然误报。
   - 运行期间独占 `kvs3-metal`，GN-03…GN-05 无法执行，在 `ci/gate-health.toml` 中登记 `paused_until`，不计为“未运行”。
   - **中断规则**：请求失败、读错、误删、审计偏差、泄漏：修复后**从零重跑**。机房断电、网络施工等外部原因且中断 ≤2 小时：可续跑，累计有效时长须满 72 小时，并在报告中注明。
2. **真机验收**：对候选版本重跑 GW-01 全部档位与一致性（KPI-06）；用生产拓扑（8 实例、只有 1 个有负载）重跑 KPI-07。
3. **证据矩阵**：`ci/ga_report.py` 由 `proof/claims.toml` 与结果记录生成 `proof/ga/<版本>/`：

```text
proof/ga/0.5.4/
  INDEX.json      每个 KPI：目标、实测、门禁、证据路径、build id、测量日期、是否过期
  soak/           小时级指标、故障时间线、斜率统计、六次审计输出（五次在线、一次最终）
  gates.json      最近 7 晚各夜间门禁的结论与运行链接
  drills/         从 proof/drills/ 选取 build id 与候选一致的演练记录（来自 EN-31、AV-12）
  release.json    制品摘要、签名、来源证明、SBOM（来自 EN-30）
  open-issues.md  遗留问题：等级、影响、规避办法、负责人、目标版本
  DECISION.md     结论、签字人、日期
```

   脚本在以下任一情况退出非零：KPI-12 以外有 KPI 不是 `proven` 或已过期；证据的 build id 不等于候选版本；`proof/red/index.toml` 仍有 `red`（条件特性除外）；跳过白名单有过期条目。
4. **GO / NO-GO 清单**（全部为“是”才发布）：

| 项 | 依据 |
|---|---|
| GR-01：72 h soak 合格 | `soak/` |
| GR-02：72 h 运行开始之前的连续 7 晚，夜间门禁对候选制品全绿，期间无“未运行” | `gates.json` |
| GR-03：签名、来源证明可由第三方命令校验 | `release.json` |
| GR-04：三项灾备演练在目标时间内完成 | `drills/` |
| 严重与高等级未关闭问题 0；中等级均有规避办法 | `open-issues.md` |
| 回滚到 R5.3 的演练成功，耗时 ≤30 分钟 | `drills/` |
| 值守人员已按手册独立处理过 3 种告警 | 演练记录 |

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `tests/soak/plan-72h.toml` | 负载、轮换表 | 新建，复用 EN-29 的执行器 |
| `ci/ga_report.py`、`proof/ga/` | — | 新建 |
| `.github/workflows/release.yml` | 发布前检查 | 调用 `ga_report.py`（工作流归 EN-30） |

**配置、指标、日志**：无。

**兼容、开关与回滚**：NO-GO 时保持 R5.3 为推荐版本，候选版本打 `-rc` 标签，不更新部署模板。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN32-1 | unit | 用缺一项证据、过期一项、build id 不符的样例跑 `ga_report.py` | 三次都退出非零并指出条目；对 HEAD 运行时没有任何证据，直接失败（回归用例） |
| EN32-2 | soak | 4 小时预演 | 执行器、采样、审计、报告全链路可用 |
| EN32-3 | soak | 72 小时正式运行 | 设计 1 的判定 |
| EN32-4 | real | GW-01 与 KPI-07 | 达标 |

**验收标准**：设计 4 的清单全部为“是”；除 KPI-12 外全部 KPI 为 `proven` 且未过期。

**任务拆分**：① 证据脚本与清单（1 日）；② 环境、负载标定、4 小时预演（1 日）；③ 72 小时运行期间的值守与每日核对（1 日，分布在 3–4 个自然日）；④ 真机验收（1 日）；⑤ 演练证据归集、问题分级、返工复验（1 日）；⑥ 报告、评审、判定（1 日）。合计 6 日。自然时间另计：7 晚窗口与 EN-29 的验收同段，约 5 个工作日；其后 72 小时运行 3 日、判定 1 日。排程脚本只计人日，GA 下限因此按第 17 周末计（主文档 §4.3）。

**风险**
- 正式运行到后段才失败会使 GA 至少推迟 4 天；若修复改动了代码，还要重计 7 晚。所以只在 GR-02 满足之后启动，并在 R5.3 发布后先做一次非正式的 24 小时运行。
- `release.json` 与 GR-03 由 EN-30 产出；它的可复现构建改动会改变制品字节，须在候选冻结之前合入。

### EN-33 条件特性混跑、篡改与放量验收

**目标与关联问题**：RC-44、RC-46。seg2、RDMA、MAC v2 各自拿到独立证据后才允许按部署开启；证明三者与旧版本混跑时不误删、不读错，并且能在规定时间内退回。

**现状**：三项特性在 GA 时默认关闭。HEAD 的对应实现存在误删健康段（引用 RC-67、RC-69）与静默跳过 MAC（`crates/kvs3-engine/src/get.rs:1042`）的先例，因此混跑验证不可省略。

**设计**

1. **CH-18 混跑**：8 个引擎进程，配置如下，30 分钟，期间每 5 分钟重启一个引擎或切换一次 kvcat，并叠加 CH-01 与 CH-04：

| 实例 | 版本 | `seg2_read` / `seg2_write` | 传输 | `mac_v2` |
|---|---|---|---|---|
| 1–2 | R5.5 | 开 / 关 | HTTP | off |
| 3–4 | R5.5 | 开 / 开 | HTTP | write |
| 5–6 | R5.5 | 开 / 开 | RDMA（有硬件用 RoCE，否则用桩） | write |
| 7 | R5.5 | 开 / 关 | HTTP | require |
| 8 | R5.4 | 不支持 | HTTP | 不支持 |

   - 实例 8 验证能力协商，须在首个段发布**之后**启动：此时它的注册得到 409，只答 MISS，请求不失败（CS-07）。若先于首个段上线，`seg2_ok` 变为 false，全舰队停止打包，段的混跑就没有发生。有效条件：运行期间新写出的段 ≥1,000 个，否则按未运行处理。
   - 桩只能与 mocks3 的投递仿真配合（EN-21）。没有 RoCE 硬件时跑两遍：一遍以 mocks3 为存储、实例 5–6 用桩，此时 CH-04 改为杀 mocks3 进程；一遍以 RustFS 为存储、实例 5–6 改用 HTTP。
   - 断言：读错 0（每行逐字节核对）；健康行误删 0（双向审计，段内每行都算）；请求失败 0；实例 7 只接受带有效 MAC 的行；`seg2_delete=audit` 期间误判 0，切 `on` 后再跑 30 分钟仍为 0。
2. **篡改用例**：直接改写对象正文或元数据后读取，必须全部判为失败，且不得把错误内容留在已成功的行里。

| 组 | 用例 |
|---|---|
| 段索引 | crc32 错；base64 非法；`kv-rows` 与索引行数不符；magic 或版本错；n=0 与 n=17；行长与 `kv-row` 不符 |
| 段内容 | 正文翻转一位；整段截断；两行正文互换；索引中键互换；父键链断开；对象名与 `kv-ns` 不符 |
| MAC v2 | 缺失（`require` 下）；`kid` 未知；正文翻转；把同一段内另一行的 MAC 贴过来（`seg_off` 不同）；把其他命名空间的对象原样拷入；只带 v1 |
| RDMA | 应答成功但少写一块；写错槽位；应答后迟到写；`bytes-transferred` 与实际不符 |

3. **放量记录** `proof/conditional/<特性>/ROLL.json`，每个特性独立，互不等待：

| 特性 | 前置证据 | 放量次序 | 回退动作与目标时间 |
|---|---|---|---|
| seg2 | EN33-1、篡改两组、CS-10 审计连续 7 晚零误判 | 全部引擎 `seg2_read` → 一个 ns 开 `seg2_write` 24 h → 其余 ns → `seg2_delete=on` | 关 `seg2_write` 并重启 ≤10 分钟；保留 `seg2_read`；旧段自然淘汰 |
| RDMA | GW-02 达标（KPI-12，由 DP-21 给出）、EN33-1、RDMA 组 | 1 个实例 24 h → 25% → 100% | `rdma=off` 重启 ≤10 分钟；期间自动回落 HTTP |
| MAC v2 | SE-06 单核速率实测、MAC 组 | 全部引擎 `write`，直到近 24 h 命中的键抽样 1,000 个，≥95% 带 `kv-mac2` → `require`。默认 durable 之后对象没有 TTL，不能按时长判断存量是否退役 | `require`→`write`→`off`，每步 ≤10 分钟；`write` 期间旧对象仍可读 |

   每项记录包含：开始前基线、每级时长与指标、触发条件是否出现、一次**真实执行**的回退（计时、回退后命中率、审计结果）。任一项不达标：保持关闭，归档数据，写明重启评估的条件。
4. **登记**：达标特性的数字进入 `claims.toml`，标注适用配置（是否 RDMA、是否 MAC），避免与默认配置的数字混淆。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `tests/chaos/mixed/{ch18.py,fleet.toml}` | CH-18 | 新建 |
| `tests/tamper/{seg2,mac,rdma}.py` | 22 条篡改用例 | 新建；PR 跑 mocks3 版，夜间跑 RustFS 版 |
| `proof/conditional/` | 三份放量记录 | 新增 |
| `docs/ops-runbook.md` | 条件特性的开启与回退 | 新增章节，命令来自真实演练 |

**配置、指标、日志**：无新增；使用 §3.6 的 `seg2_*`、`rdma`、`mac_v2`。

**兼容、开关与回滚**：见设计 3。ns 内已有段行时不得回退到不支持 `seg2_read` 的版本（§6.1）。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN33-1 | chaos | CH-18，30 分钟 | 误删 0、读错 0、请求失败 0 |
| EN33-2 | engine | 22 条篡改用例 | 全部拒绝；同作业其余健康行成功 |
| EN33-3 | engine | HEAD 的段读取路径，段元数据返回空 MAC | HEAD 跳过校验并接受（回归用例）；新实现拒绝 |
| EN33-4 | real | 三个特性各一次完整放量与回退 | 达到表中时间；回退后审计偏差 0 |

**验收标准**：CH-18 混跑 30 分钟误删与读错均为 0（与 KPI-49 同口径）；篡改用例全部拒绝；KPI-12 有结论；三个特性各有一份完整记录，结论为“放开”或“保持关闭”。

**任务拆分**：① CH-18 编排（1 日）；② 段索引与段内容篡改（0.75 日）；③ MAC 与 RDMA 篡改（0.5 日）；④ seg2 放量与回退演练（0.5 日）；⑤ RDMA、MAC v2 放量与回退演练（0.75 日）；⑥ 记录、手册、登记（0.5 日）。合计 4 日。

**风险**：RoCE 硬件不可用时，RDMA 只能以桩完成 EN33-1、EN33-2，结论必须写“保持关闭，待 GW-02”。

## 4. 契约变更记录（已并入主文档）

以下各条已全部并入主文档，本表只作追溯：第二列是变更前的原文，第三列是现行文本。

| 编号 | 变更前 | 现行 | 理由 |
|---|---|---|---|
| D1 | ADR-02、DP-03 只要求“loom 模型” | 新增不依赖 tokio 的 crate `crates/kvs3-sync`；凡需模型检查的状态机（作业状态字、许可闸门、发布队列、快照游标）放在其中 | `--cfg loom` 下 tokio 裁掉网络等模块，引擎 crate 无法编译 |
| D2 | ADR-11 与 CP-10 未提运行环境抽象 | CP-10 新代码只经具体类型 `Env`（接口见 EN-20）取墙钟、BOOTTIME、随机数，派生任务、隔离线程与 CPU 段也由它执行；容器用 `Map`、`Set` 别名；`main.rs` 的循环移入库 | 否则 EN-20 无法确定性运行；写成泛型参数则会传遍 `KvcatState` 的全部签名 |
| D3 | GN-04 每晚 10M | v2 状态可用（CP-11）之前只跑 1M、5M；10M 与 20M 自 R5.2 起 | CP-02 之后 10M 对象的 v1 状态约 954 MiB，距 960 MiB 的写出上限不足 1%，且常驻 7–9 GB |
| D4 | §5.4 未规定红色断言的登记方式 | `proof/red/index.toml` 加严格 xfail（§2.3）；登记过的 xfail 不计入“白名单外 skipped” | 修复与启用门禁成为同一处改动，不会遗漏 |
| D5 | §3.7 无 checkpoint 周期键 | kvcat `[features] ckpt_round_s`：u64，默认 4,096，范围 60–86,400 | GN-07 要求 1 小时内触发 ≥20 次；生产上也可按盘写入量调整 |
| D6 | §5.4 中 RC-03 判“每步 ≤2 ms” | GN-01 判每步整前缀查询 1–2 次（DP-09、DP-10 各一次），GN-05 判 2 ms | 共享环境的墙钟不稳定；次数与机器无关 |
| D7 | §5.3 “ABBA 交替”未给块数 | 6 块起步，判不定加到 12 块；对照固定基线提交；kvcat 的 ABBA 只在 1M 档做 | 模拟表明 5% 退化检出 99.8%，且能发现逐次累积的小退化；5M 档每腿要 3–4 分钟，一晚跑不完 |
| D8 | GN-01 未提最小行 | 真实 manager 上最小行为 4 KiB | 主层要求按页对齐 |
| D9 | §5.5 未区分制品 | CH-14、CH-16 可用同提交的 `fault-hooks` 制品，其余一律用发布制品 | 精确位置的 panic 与暂停无法从进程外注入 |
| D10 | GP-03 “不等于 40 位 HEAD” | HEAD 指任务检出的提交；PR 上是合并提交（`github.sha`），不是分支顶端 | PR 门禁测的就是合并结果，按分支顶端比较必然不符 |
| D11 | 工作分解中的依赖（§4.3、§4.4 由其推出） | EN-18 增加 DP-05、DP-10、DP-11；EN-20 由 CP-10 改为 CP-11、CP-12、AV-04；EN-24 增加 AV-06、DP-17、CP-09；EN-29 增加 AV-05、AV-06、CS-03、CS-05；EN-32 增加 EN-30；EN-33 增加 DP-21 | 按现有依赖，这些用例动工时还没有被测对象。连同其他分册的依赖更正一起用排程脚本重算：总工期 20 周、关键链 47 人日不变（自然时间另见 D16），EN-20 在第 12 周，CS-04 在第 13 周 |
| D12 | §5.2 GN-03、GN-04 “低于登记值”判红，未区分登记状态 | 只有 `status=proven` 的条目按绝对阈值判红，`target` 只记录；相对基线的劣化判定与状态无关 | 否则 P1 到 P2 末夜间性能门禁一直是红的，“连续 3 晚全绿”无从谈起 |
| D13 | §5.5 “发布前 72 h，每小时轮换一项故障”；GR-02 “连续 7 天” | 72 h 轮换不含 CH-16；GR-02 的 7 晚窗口止于 72 h 运行开始；发布证据全部取自同一冻结候选制品 | CH-16 需要故障制品；72 h 运行独占裸机；否则证据的 build id 不一致 |
| D14 | §5.3 只要求测“同一提交产出的制品” | HEAD 与各基线提交的制品由 `baseline.yml` 构建一次，作为预发布附件长期保存 | 工作流附件 14 天过期，数周后无从对照 |
| D15 | CP-12 的验收包含 EN-20 的万种子用例 | CP-12-T7 归 EN-20 判定，CP-12 的合入条件为 T1–T6、T8、T9 | EN-20 依赖 CP-12，否则两项互相等待 |
| D16 | §4.3 “GA 第 16 周” | GA 下限按第 17 周末计；对外承诺的第 20 周不变；P5 在候选冻结并切出 `release/0.5` 后即可开工，不等 GA 发布 | 排程脚本只计人日。EN-29 在第 15 周中段完成后，还要 7 晚窗口、72 h 运行与判定，共约 9 个工作日（推导） |
| D17 | AV-06（data-plane 分册）只提供 `supervise(&Handle, …)` | 另提供 `async fn supervised(…)`，计时用 `tokio::time::Instant`，抖动种子由调用方传入；kvcat 以 `env.spawn` 派生它，引擎仍用 `supervise` | 自行派生的循环不受仿真节点管理，冻结与崩溃对它无效，EN-20 的双主与崩溃剖面会失真 |

## 5. 夜间时段与机器占用

| 机器 | 时段内次序 | 合计（推导） |
|---|---|---:|
| `kvs3-cpu` | GN-01（15 分）→ GN-02（35 分）→ GN-09（30 分）→ GN-10、GN-11（90 分）→ GN-08（90 分）→ GN-06（90 分）→ GN-07（75 分）；P5 起另加 RDMA 软件回环（60 分，DP-21） | 约 7 小时；P5 起约 8 小时 |
| `kvs3-metal` | GN-03（80 分）→ GN-05（10 分）→ GN-04（120 分；周日加 20M 档 60 分） | 约 3.5 小时 |
| `kvs3-gpu` | 周日 GW-01（约 3 小时） | — |

混沌与 soak 放在最后：前面的契约或语义已红时，它们的失败大多是同一原因，便于先看根因。各任务相互独立，前一项失败不取消后一项。
