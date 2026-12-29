# 交付与运维：构建溯源、权限、镜像、日志告警、发布与部署

> 约束以 `../R5_DEV_PLAN.md` 为准。本册细化其中 §3.1、§3.8 的日志部分与第 6 节，并负责制品与部署。
> 行号指 commit `7cf9893e36`。标注沿用主文档：**实测**、**引用**、**推导**、**【待实测】**、**【待核实】**。

## 1. 范围与现状

### 1.1 各项消除的问题

| 工作项 | HEAD 上可核对的事实 | 完成后 |
|---|---|---|
| EN-03 | 镜像内 `__build_id__()` 恒为 `unknown`：取不到 git 就静默回落（`crates/kvs3-engine/build.rs:23`），构建脚本也不传标识（`deploy/docker/build-image.sh:189-194`） | 四处制品可回读 40 位提交；缺标识时构建失败 |
| EN-09 | 最小权限从未执行过：mocks3 只验签（`crates/kvs3-mocks3/src/api.rs:148`）；空桶首启读未授权的 `_epoch.json`（`crates/kvs3-kvcat/src/state.rs:2309`）后以码 2 退出（`crates/kvs3-kvcat/src/main.rs:139-142`） | 全流程 403 为 0，≤60 s 就绪 |
| SE-01 | `deploy/rustfs/rustfs.env:2-16` 没有凭据项，RustFS 回落公开默认值且只告警（`rustfs-1.1.0:rustfs/src/startup_server.rs:44`）；kvcat 的元数据桶语句没有 Delete（`deploy/iam/kvcat-policy.json:45-48`） | 公开默认凭据一律 403；WAL 清理不再静默失败 |
| EN-15 | 没有任何依赖扫描；锁定的 pyo3 0.23.5（`Cargo.lock:672`）命中一条公开通告（引用 RC-56） | 未豁免命中 0 |
| EN-16 | 桶引擎评估一直未勾选（`dev-docs/kvs3-dev-plan.md:2025`） | 五项阈值各有数据与结论 |
| EN-17 | 镜像构建不在任何门禁内；根 `.dockerignore` 对拼装出的上下文无效（`deploy/docker/build-image.sh:200`）；生产镜像含 mocks3（`deploy/docker/Dockerfile:94`） | 每晚干净构建；自有层高危 0 |
| EN-22 | 112 处打印（引擎 55、kvcat 57，实测计数），无级别、无限频、无 S3 请求号 | ≤1 条/s/事件；输出堵塞不影响数据面 |
| EN-23 | 没有规则、SLO、看板 | 6 项 SLO 可计算，告警有演练 |
| SE-04 | 两个服务单元与镜像都以 root 运行（`deploy/kvcat/kvcat.service:7-12`、`deploy/rustfs/rustfs.service:6-10`、`deploy/docker/Dockerfile:73`） | 非 root，暴露评分 ≤3.0 |
| EN-25 | 键模板散落在三个源文件，策略手写，文档描述的元数据布局代码没有实现（`docs/migration-r3.md:12-14`） | 策略由注册表生成，差集 0 |
| EN-28 | 容器 1 号进程是空转的 `hold`（`deploy/docker/Dockerfile:123`），vLLM 退出后无人拉起；正常停机也会泄漏整块共享内存（见 EN-28） | ≤10 s 开始重启，无泄漏 |
| EN-30 | 无签名、无来源证明；`--prebuilt` 取通配到的最后一个 wheel（`deploy/docker/build-image.sh:133`） | 两次构建哈希一致，可由第三方校验 |
| EN-31 | 无版本矩阵，旧二进制会静默丢字段（引用 RC-85） | 四种组合丢字段 0，三项演练有计时 |
| DP-21 | RDMA 从未在硬件上运行（引用 RC-17） | KPI-12 有结论，未达标则保持关闭 |

### 1.2 目标链路

```text
提交 ─► GP-03 artifacts：唯一构建配方 build-artifacts.sh，跑在固定摘要的 manylinux_2_34 镜像里
          │   wheel · kvcat · mocks3 · MANIFEST.json · SHA256SUMS
          ├─► GP-02/05/06、GN-01…GN-11、GW-01/02 只测这组字节
          ├─► GN-09：运行镜像只拷贝、不编译；内容断言、扫描、SBOM
          └─► 发布（tag）：独立复建比对 ─► 签名 ─► 来源证明 ─► 制品库
主机 ─► systemd：rustfs.service · kvcat@{a,b}.service · kvs3-vllm@{实例}.service
          身份  rustfs · kvs3-kvcat · 2000:0（镜像自带的 vllm 用户）
          输出  stderr 每行一个 JSON ─► journald；/metrics ─► Prometheus 规则 ─► 告警、看板、灰度闸门
```

### 1.3 本册确立的公共约定

**退出码**（kvcat、`kvs3 serve` 与随附运维脚本一致；测试工具不受此约束）。HEAD 把所有失败都记成 2，包括暂时性的：对象存储连续 12 次加载失败（`crates/kvs3-kvcat/src/main.rs:119-121`）、端口占用（`crates/kvs3-kvcat/src/main.rs:415-420`）。因此**不得**按 RC-41 的旧建议写 `RestartPreventExitStatus=2`：RustFS 停机超过约 4 分钟（退避之和 211 s，推导）后 kvcat 会永久停在那里。

| 码 | 含义 | 监管器动作 |
|---:|---|---|
| 0 | 正常停止 | — |
| 3 | 证实失去写者身份（AV-03、AV-04） | 重启，以备机身份加入 |
| 4 | 条件写自检退化且拿不到本机锁（AV-03） | 重启 |
| 70 | 内部错误。panic 不走此码：kvcat 的 panic 钩子直接 `abort()`，以 SIGABRT 结束（AV-06） | 重启 |
| 75 | 暂时失败（存储不可达、端口占用、上一实例未退尽） | 重启 |
| 78 | 配置错误：参数、TOML/JSON、令牌文件、缺凭据 | 不重启，告警 |

只有 78 写入 `RestartPreventExitStatus`。该设置只看主进程的退出码，对 `ExecStartPre` 无效（systemd 手册 `systemd.service`）：SE-01 的凭据检查失败时，RustFS 单元仍会按 `Restart=` 与启动频率限制重试，但每次都停在检查处，RustFS 进程不会产生。

**主机文件**（R5.3 起的状态，此前各进程以 root 运行，属主均为 root；读者即最小集合；凭据判定规则见 SE-04）：

| 路径 | 属主与模式 | 读者 |
|---|---|---|
| `/etc/rustfs/credentials/{access-key,secret-key}` | root:root 0400 | systemd，经 `LoadCredential` 交给 RustFS |
| `/etc/kvs3/kvcat.toml`（热备为 `kvcat-a.toml`、`kvcat-b.toml`） | root:kvs3-kvcat 0640 | kvcat |
| `/etc/kvs3/{kvcat.token,kvcat-admin.token,fleet.key}` | kvs3-kvcat 0600 | kvcat。须支持不停机轮换，故不走 `LoadCredential`；AV-12 的原子改写须保留属主与模式 |
| `/etc/kvs3/kvcat.env`（S3 凭据） | root:root 0400 | systemd 的 `EnvironmentFile` |
| `/srv/kvs3/<实例>/etc/{creds.json,kvcat.token}` | 2000:0 0600 | 容器内 vLLM |
| `/run/kvs3/`、`/run/kvs3/disable` | root:root 0755、0644；目录由 `tmpfiles.d` 创建 | 引擎，容器内只读挂载 |
| `/run/kvcat/`（锁文件） | kvs3-kvcat 0755，由 `RuntimeDirectory=kvcat` 创建 | 主备 kvcat |

令牌与 S3 凭据在 R5.4 之前必须恰为 0600 且属运行用户。R5.2 及更早的二进制只接受这一种模式（`crates/kvs3-kvcat/src/config.rs:416`、`python/kvs3/config.py:743-746`），提前改成 0400 或 0440 会使 L2 回退后两侧都无法启动。SE-04 放宽的是判定规则，不是部署默认值。

停用开关与锁文件必须分目录。systemd 会把 `RuntimeDirectory=` 的目录改为服务用户所有，未设 `RuntimeDirectoryPreserve=yes` 时还会在服务停止后删除它；若两者同放 `/run/kvs3`，停一次 kvcat 就可能悄悄解除 L0 停用。AV-03、AV-07 的锁文件因此放在 `/run/kvcat/kvcat-{bucket}.lock`。

**版本号**：发布名 R5.x 对应 workspace 版本 `0.5.x`，tag 为 `v0.5.x`；是否在 GA 改称 1.0.0 由负责人决定，不决定时沿用 `0.5.4`。

## 2. P0 工作项

### EN-03 构建标识贯通与版本号单一来源

**目标与关联问题**：RC-54（版本号部分属 RC-55）。任何制品都能回答“由哪个提交构建”；缺标识时失败而不是写 `unknown`；升版本只改一处。

**现状**

- `crates/kvs3-engine/build.rs:6-23` 只执行 `git rev-parse --short HEAD`，不读环境变量，失败写 `unknown`；重跑条件只有 `.git/HEAD` 与 `.git/index`（`crates/kvs3-engine/build.rs:4-5`）。
- 镜像上下文只拷 `Cargo.toml`、`Cargo.lock`、`pyproject.toml`、`crates`、`python`（`deploy/docker/build-image.sh:177-178`），没有 `.git`，所以镜像内必为 `unknown`。
- kvcat 与 mocks3 没有构建标识，也没有 `--version`（`crates/kvs3-kvcat/src/main.rs:28-42`、`crates/kvs3-mocks3/src/main.rs:40-82`）。
- **错误溯源**：vLLM 基础镜像自带标签 `org.opencontainers.image.revision`，值是 vLLM 自己的提交（vLLM 0.35.0 `docker/Dockerfile` 第 1348–1350 行）。我方标签没有覆盖它（`deploy/docker/Dockerfile:82-89`），于是标准工具会把 vLLM 的提交当成 kvs3 的提交。
- 起作用的 `0.1.0` 写在 5 个文件 8 处：`Cargo.toml:11`、`pyproject.toml:7`、`python/kvs3/__init__.py:11`、`deploy/docker/Dockerfile:3`、`deploy/docker/build-image.sh:8`、`deploy/docker/build-image.sh:12`、`deploy/docker/build-image.sh:18`、`deploy/docker/build-image.sh:117`。另有帮助文本 2 处（`deploy/docker/build-image.sh:45`、`deploy/docker/build-image.sh:63`）与 3 份文档 9 处（如 `README.md:75`、`deploy/docker/README.md:79`、`docs/install-deploy.md:66`）。

**设计**

1. 一份共享的构建脚本片段，三个 `build.rs` 以 `include!` 引入。不放进 `kvs3-common`：那样每次提交都会让全部 crate 重编译。

```rust
// crates/build-support/build_id.rs（新代码；不是 crate，只被 include!）
use std::{env, path::Path, process::Command};

/// 决定制品内容的路径；文档与测试的改动不算 dirty。
const INPUTS: [&str; 6] = ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "pyproject.toml", "crates", "python"];

fn valid(id: &str) -> bool {
    let core = id.strip_suffix("-dirty").unwrap_or(id);
    core.len() == 40 && core.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    // 不取可选锁：cargo 并行运行三个构建脚本，git status 默认会抢 index.lock 并改写 index，妨碍开发者同时提交
    let o = Command::new("git").env("GIT_OPTIONAL_LOCKS", "0").arg("-C").arg(root).args(args).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn from_git(root: &Path, krate: &Path) -> Option<String> {
    // 源码包解压在别的仓库内部时，git 会返回外层仓库的提交：顶层目录不等于本工作区就拒绝。
    let top = git(root, &["rev-parse", "--show-toplevel"])?;
    if Path::new(&top).canonicalize().ok()? != root { return None; }
    // 提交后 .git/HEAD 内容不变，变的是 logs/HEAD；用 --git-path 兼容 worktree。
    for p in ["HEAD", "logs/HEAD"] {
        if let Some(f) = git(root, &["rev-parse", "--git-path", p]) {
            println!("cargo:rerun-if-changed={}", root.join(f).display());
        }
    }
    // 只盯本 crate 会编译到的目录；盯整个 crates/ 会让改任何一处都重编三个可执行 crate。
    println!("cargo:rerun-if-changed={}", krate.display());
    for d in ["crates/kvs3-common", "crates/build-support", "Cargo.lock"] {
        println!("cargo:rerun-if-changed={}", root.join(d).display());
    }
    let head = git(root, &["rev-parse", "HEAD"])?;
    let mut st = vec!["status", "--porcelain", "--"];
    st.extend(INPUTS); // 含未跟踪文件：maturin 会把 python/ 下的新文件打进 wheel
    let dirty = git(root, &st)?;
    Some(if dirty.is_empty() { head } else { format!("{head}-dirty") })
}

pub fn emit() {
    println!("cargo:rerun-if-env-changed=KVS3_BUILD_ID");
    let dir = env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    let krate = Path::new(&dir);
    let root = krate.join("../..").canonicalize().expect("workspace root");
    let id = match env::var("KVS3_BUILD_ID").map(|v| v.trim().to_string()) {
        Ok(v) if valid(&v) => v,
        Ok(v) if !v.is_empty() => panic!("KVS3_BUILD_ID={v:?} 不是 40 位小写十六进制提交号（可带 -dirty）"),
        _ => from_git(&root, krate).unwrap_or_else(|| {
            panic!("无法确定构建标识：不是 git 工作区，且未设置 KVS3_BUILD_ID=<40 位提交号>")
        }),
    };
    println!("cargo:rustc-env=KVS3_BUILD_ID={id}");
}
```

   各 crate 只在自己的编译输入变化时重算标识，只改 `python/` 不会触发重编，所以 `.so` 里的标识不能单独证明 wheel 干净。整组输入是否干净由打包入口（GP-03、`build-image.sh`）再查一次，不干净即拒绝。

2. 回读接口：

| 制品 | 方式 | 输出 |
|---|---|---|
| wheel | `kvs3._native.__build_id__()`（现有，`crates/kvs3-engine/src/lib.rs:4362-4365`）；不能执行 `.so` 的主机上由 `verify_wheel.py --build-id` 在 `.so` 字节中查找该 40 字节串 | 40 位 |
| kvcat、mocks3 | `--version` 打印 `<名称> <版本> <build id>`；`--build-id` 只打印标识 | 40 位 |
| 镜像 | 标签 `org.opencontainers.image.{revision,source,version}` 全部覆盖为我方值，vLLM 的提交保留在其自有标签 `ai.vllm.build.commit` | 40 位 |

3. 指标：kvcat 在 `Metrics::prometheus`（`crates/kvs3-kvcat/src/state.rs:1042-1259`）输出 `kvs3_kvcat_build_info{build_id,version} 1`；tier 增加同名 gauge，构造时设置一次。
4. 版本单一来源为 `Cargo.toml:11`。`pyproject.toml` 改 `dynamic = ["version"]`，由 maturin 取 crate 版本；`_native` 增加 `__version__()`；`kvs3.__version__` 依次取 `importlib.metadata`、`_native.__version__()`、`"0+unknown"`。构建脚本从 `Cargo.toml` 解析版本与默认 tag，删除第 117 行的常量断言。
5. `build-image.sh` 的前置检查与镜像内回读：

```bash
INPUTS=(Cargo.toml Cargo.lock rust-toolchain.toml pyproject.toml crates python deploy)
HEAD_ID=""                                         # ROOT 以 pwd -P 取得；位于外层仓库内部的源码包不取外层提交
if [ "$(git -C "$ROOT" rev-parse --show-toplevel 2>/dev/null)" = "$ROOT" ]; then HEAD_ID="$(git -C "$ROOT" rev-parse HEAD)"; fi
BUILD_ID="${KVS3_BUILD_ID:-$HEAD_ID}"
[[ "$BUILD_ID" =~ ^[0-9a-f]{40}$ ]] || die "缺少构建标识：在 git 工作区运行，或设置 KVS3_BUILD_ID"
if [ -n "$HEAD_ID" ]; then                         # 在工作区里，变量不能改写事实
  [ "$BUILD_ID" = "$HEAD_ID" ] || die "KVS3_BUILD_ID 与工作区提交不一致"
  [ -z "$(git -C "$ROOT" status --porcelain -- "${INPUTS[@]}")" ] || die "构建输入有未提交或未跟踪的文件，拒绝构建"
fi
in_img() { local ep="$1"; shift; docker run --rm --network none --entrypoint "$ep" "$TAG" "$@"; }
[ "$(in_img python3 -c 'import kvs3._native as n; print(n.__build_id__())')" = "$BUILD_ID" ] || die "wheel 标识不符"
[ "$(in_img /opt/kvs3/bin/kvcat --build-id)" = "$BUILD_ID" ] || die "kvcat 标识不符"
[ "$(docker image inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$TAG")" = "$BUILD_ID" ] || die "镜像标签不符"
```

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/build-support/build_id.rs` | `emit` | 新增 |
| `crates/kvs3-engine/build.rs`、`crates/kvs3-kvcat/build.rs`、`crates/kvs3-mocks3/build.rs` | `main` | 只剩 `include!` 与 `emit()`；后两个新增 |
| `crates/kvs3-engine/src/lib.rs` | `_native` 模块（第 4367–4373 行） | 增加 `__version__`；第 4743–4746 行的单测改为校验 40 位格式 |
| `crates/kvs3-kvcat/src/main.rs`、`crates/kvs3-mocks3/src/main.rs` | 参数解析 | 增加 `--version`、`--build-id` |
| `python/kvs3/__init__.py`、`pyproject.toml` | 版本 | 见设计 4 |
| `deploy/docker/Dockerfile`、`deploy/docker/build-image.sh`、`deploy/docker/scripts/verify_wheel.py` | 参数、标签、回读 | `ARG KVS3_BUILD_ID` 传入 builder；清单增加 `build_id` |
| `tests/support/harness.py` | `native_build_status`（第 47–54 行） | 期望值改为完整 40 位 |
| `README.md`、`deploy/docker/README.md`、`docs/install-deploy.md` | 版本字面量 9 处 | 改为 `<版本>` 占位 |

**配置、指标、日志**：环境变量 `KVS3_BUILD_ID`（仅构建期）；指标 `build_info`（两侧）。

**兼容、开关与回滚**：无运行时行为变化，回滚即 revert。注意 git 的属主检查：容器内构建若工作区属主不同，git 会拒绝执行，此时走“未设标识即失败”，不会得到错误值。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN03-1 | unit | 复制工作区但去掉 `.git`，不设变量，构建 kvcat | 失败，错误信息含 `KVS3_BUILD_ID` |
| EN03-2 | unit | 变量取 `unknown`、39 位、大写十六进制 | 均失败 |
| EN03-3 | unit | 无 `.git` 的副本放进另一个 git 仓库的子目录 | 失败，不取外层提交 |
| EN03-4 | contract（GP-03） | 一次构建后回读 wheel、kvcat、mocks3、镜像 | 全部等于 `git rev-parse HEAD` |
| EN03-5 | contract | 修改 `crates/kvs3-common` 下任一 `.rs` 后本地构建；另在 `python/kvs3/` 放一个未跟踪的 `.py` 后打包 | 前者三个制品的标识都带 `-dirty`；两种情形 GP-03 与 `build-image.sh` 都拒绝 |
| EN03-6 | contract | 比较五处版本来源 | 全等；代码、脚本、镜像定义与部署文档中除 `Cargo.toml` 与锁文件外无版本字面量 |
| EN03-7 | contract（回归） | 用 HEAD 的脚本构建导出阶段并回读 | 得到 `unknown`，断言变红；存为 `proof/red/RC-54.json` |

**验收标准**：EN03-1…6 通过；KPI-67 中“四处 build id 等于 40 位 HEAD”达标；`docker inspect` 的 revision 不再是 vLLM 的提交。

**任务拆分**：① 共享片段、三个 `build.rs`、`--version`、`build_info`（0.5 日）；② 版本单一来源、脚本与镜像回读、红灯存档（0.5 日）。

**风险**：每个可执行 crate 的构建脚本执行 5 条 git 命令（毫秒级）；提交任何改动都会使三个可执行 crate 各重编一次，这是标识准确的代价；下游从源码包构建必须显式给变量，写入 `docs/install-deploy.md` 第 3 节。

### SE-01 RustFS 默认凭据止血与 IAM 修正

**目标与关联问题**：RC-92、RC-41 的策略部分。按文档部署后，公开默认凭据一律 403；两份策略与 §3.1 逐行一致。

**现状**

- 文档要求把 `rustfs.env` 原样拷到 `/etc/default/rustfs` 后启动（`docs/install-deploy.md:252-254`），该文件没有凭据项；RustFS 回落到 `rustfsadmin`/`rustfsadmin`（`rustfs-1.1.0:crates/credentials/src/constants.rs:21`、`rustfs-1.1.0:crates/credentials/src/constants.rs:28`），且只有两者**同时**为默认值才告警（`rustfs-1.1.0:rustfs/src/config/config_struct.rs:211-213`）。
- 默认监听全部网卡的 9000，控制台默认开启（`rustfs-1.1.0:crates/config/src/constants/app.rs:334`、`rustfs-1.1.0:crates/config/src/constants/app.rs:78`）。
- `deploy/rustfs/bucket-init.sh:52-53` 把管理员密钥放在命令行上（curl 的 `--user`，以及传给 aws 的 `env 变量=值`），同机任何用户都能从进程列表读到。
- 策略缺口：元数据桶无 Delete（`deploy/iam/kvcat-policy.json:45-53`），逐键拒绝以 HTTP 200 返回，ns 回收只看状态码而“假成功”（`crates/kvs3-kvcat/src/gc.rs:328`）；多余授权有 kvcat 的 `kv/*` Put、`_ns/*` Put、`kvcat-meta/kv-*/*`（代码从不使用该布局），以及实例的 `????????????????/snap-latest` 与 `_epoch/*` Get（引擎从不读取，epoch 只经 kvcat 接口获得）。
- 现有单测把错误固化为期望：`tests/mocks3/test_mocks3.py:125` 断言 kvcat 可以写 `kv/*`，`tests/mocks3/test_mocks3.py:131-132` 断言一个代码没有实现的路径。

**设计**

1. **凭据只走文件**。`rustfs.env` 增加：

```sh
# 凭据只经文件提供。明文变量与文件变量属同一互斥组，同时出现时启动报错（推导：rustfs-1.1.0:rustfs/src/config/cli.rs:1536-1550）
RUSTFS_ACCESS_KEY_FILE=/run/credentials/rustfs.service/rustfs-access-key
RUSTFS_SECRET_KEY_FILE=/run/credentials/rustfs.service/rustfs-secret-key
# 只绑存储网卡；RUSTFS_VOLUMES 里的主机名须解析到同一地址（EnvironmentFile 不支持行尾注释）
RUSTFS_ADDRESS=10.10.0.10:9000
RUSTFS_CONSOLE_ENABLE=false
```

2. **服务单元**增加三行。源文件不存在时 systemd 直接判启动失败，这就是“未设置即拒绝启动”；内容检查由 `ExecStartPre` 完成：

```ini
LoadCredential=rustfs-access-key:/etc/rustfs/credentials/access-key
LoadCredential=rustfs-secret-key:/etc/rustfs/credentials/secret-key
ExecStartPre=+/usr/local/lib/kvs3/check-credentials.sh files /etc/rustfs/credentials/access-key /etc/rustfs/credentials/secret-key
```

   检查脚本读**源文件**，不读 `/run/credentials/`：systemd 247–251 不向 `ExecStartPre` 提供凭据目录，252 起才有（已逐版核对 systemd 源码 `src/core/service.c`）。Ubuntu 22.04 是 249，若检查后者，配置完全正确时服务也永远起不来。前缀 `+` 让检查始终以 root 运行，SE-04 改用 `User=rustfs` 之后仍能读到 0400 的源文件。
   `LoadCredential` 需要 systemd ≥247；更旧的系统把两个 `_FILE` 变量改指 `/etc/rustfs/credentials/`，检查脚本不变。

3. **`check-credentials.sh`** 两个子命令（`case` 分支节选，`fail` 打印原因后以 78 退出）：

```bash
files)   # 启动前；$2、$3 是 LoadCredential 的两个源文件，RustFS 读到的就是它们的内容
  [ -s "${2:-}" ] && [ -s "${3:-}" ] || fail "凭据文件缺失或为空"
  ak="$(tr -d '\r\n' < "$2")"; sk="$(tr -d '\r\n' < "$3")"
  for v in RUSTFS_ACCESS_KEY RUSTFS_SECRET_KEY RUSTFS_ROOT_USER RUSTFS_ROOT_PASSWORD; do
    [ -z "${!v:-}" ] || fail "$v 不得以明文环境变量提供"
  done
  for x in "$ak" "$sk"; do
    case "$x" in rustfsadmin|minioadmin|*REPLACE*|*CHANGEME*|*'<'*) fail "凭据仍是公开默认值或占位值" ;; esac
  done
  [ "${#ak}" -ge 8 ] && [ "${#sk}" -ge 32 ] || fail "访问键至少 8 字符，密钥至少 32 字符" ;;
probe)   # 对端点实测：公开默认凭据必须得到 403；连不上也算失败
  need_curl8   # 判定同 deploy/rustfs/bucket-init.sh:41-45。更早的 curl 不带 s3 负载散列头，端点会因签名不完整而拒绝，把仍接受默认凭据的端点误判为安全（推导自该脚本的注释，未复现）
  code="$(printf 'user = "rustfsadmin:rustfsadmin"\n' |
          curl -sS -o /dev/null -w '%{http_code}' -K - --aws-sigv4 aws:amz:us-east-1:s3 "$2/")" || code=000
  [ "$code" = 403 ] || fail "端点 $2 对公开默认凭据返回 $code" ;;
```

   `bucket-init.sh`、`iam-init.sh`、`tests/env/tier2_check.py` 开头都先执行 `probe`；`kvs3 doctor`（EN-13）的 `creds` 检查与它等价。脚本内所有 curl 改用 `-K -` 从标准输入读凭据，aws 的凭据改在子 shell 内 `export`；请求体含新密钥时经 0600 临时文件传入，用后即删。

4. **账号初始化脚本 `iam-init.sh`**（新增）。三个管理接口已在 1.1.0 源码核对：`PUT /rustfs/admin/v3/add-canned-policy?name=`（`rustfs-1.1.0:rustfs/src/admin/handlers/policies.rs:70`）、`PUT /rustfs/admin/v3/add-user?accessKey=`（`rustfs-1.1.0:rustfs/src/admin/handlers/user_lifecycle.rs:44`）、`PUT /rustfs/admin/v3/set-user-or-group-policy?policyName=&userOrGroup=&isGroup=false`（`rustfs-1.1.0:rustfs/src/admin/handlers/policies.rs:82`）。用户请求体必须写 `"status":"enabled"`，缺省是禁用（`rustfs-1.1.0:crates/madmin/src/user.rs:25-33`）。脚本把策略中的 `kv-*` 替换为具体的数据桶与 temp 桶，生成随机密钥，以 0600 写入文件（模式理由见 1.3 节），**不回显**；重复执行时更新策略但不更换已有密钥，`--rotate` 才更换。现网的 1.0.7 已有同样的三条路由、同样的 `"enabled"` 取值，也认识两个 `_FILE` 变量（已核对 RustFS 1.0.7 标签的 `rustfs/src/admin/handlers/`、`rustfs/src/config/cli.rs`），所以本项不必等升级；仍探测到 404 时打印等价的手工步骤并以 78 退出。

5. **策略正文**（通配模板；对象通配 `*` 跨 `/`，`rustfs-1.1.0:crates/policy/src/policy/resource.rs:257-286`）：

| 账号 | Sid | 动作 | 资源 |
|---|---|---|---|
| 实例 | DataList | ListBucket | `kv-*` |
| 实例 | Rows | GetObject、PutObject | `kv-*/kv/*`（含探针键） |
| 实例 | NsDescriptor | GetObject、PutObject | `kv-*/_ns/*` |
| 实例 | MetaRead | GetObject | `kvcat-meta/kvcat-meta/*/snap-latest` |
| kvcat | DataList、MetaList | ListBucket | `kv-*`；`kvcat-meta` |
| kvcat | Rows | GetObject、DeleteObject | `kv-*/kv/*` |
| kvcat | NsDescriptor | GetObject | `kv-*/_ns/*` |
| kvcat | Epoch | GetObject、PutObject | `kvcat-meta/_epoch/*` |
| kvcat | MetaState | GetObject、PutObject、DeleteObject | `kvcat-meta/kvcat-meta/kv-*/*` |
| kvcat | **LeaseKeep（Deny）** | DeleteObject | `kvcat-meta/kvcat-meta/*/LEASE`、`kvcat-meta/kvcat-meta/*/RULES` |

   LEASE 与 RULES 落在 `kvcat-meta/{bucket}/*` 之内，若只写 Allow，kvcat 就能删掉租约与开关规则，与 §3.1 的 “Get、Put” 不符，所以用显式 Deny；RustFS 先判 Deny（`rustfs-1.1.0:crates/policy/src/policy/policy.rs:73-78`）。`seg/*`、`seg2/*` 均不授权。迁移期读旧 `_epoch.json` 由 `iam-init.sh --migrate-epoch` 临时附加，完成后撤销。

6. **旧布局提示**：收窄后 `kvcat-meta/{ns}/state-latest.zst`（R3 之前）读不到，会以 403 使加载失败。只有元数据桶里没有任何新布局状态时才会走到该分支（`crates/kvs3-kvcat/src/snapshot.rs:960-989`）；升级说明要求先用旧策略运行到完成一次全量持久化再换策略。

7. **文档**：`docs/install-deploy.md` 6.2 节改为五步：生成 root 凭据 → 启动 RustFS → `bucket-init.sh` → `iam-init.sh` → 把 root 凭据移到离线保管，此后不再用于日常操作。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `deploy/rustfs/rustfs.env`、`deploy/rustfs/rustfs.service` | — | 设计 1、2 |
| `deploy/rustfs/check-credentials.sh`、`deploy/rustfs/iam-init.sh` | — | 新增 |
| `deploy/rustfs/bucket-init.sh` | `S3_ENV`、`ADM`、`request_admin`（第 52–63 行） | 凭据不再出现在命令行；先 `probe` |
| `deploy/iam/instance-policy.json`、`deploy/iam/kvcat-policy.json`、`deploy/iam/README.md` | — | 按上表重写 |
| `tests/env/tier2_check.py` | `main`（第 84 行起） | 增加默认凭据探测；测试对象改写到 `kv/_kvs3_probe/`，不再制造名为 `tier2-check` 的假命名空间（第 102 行） |
| `tests/support/iam_eval.py`、`tests/contract/test_iam_matrix.py` | — | 求值器从 `tests/mocks3/test_mocks3.py:31-74` 移出并按矩阵驱动；删除错误断言 |
| `docs/install-deploy.md` | 6.2 节 | 五步流程 |

**配置、指标、日志**：只有 RustFS 侧变量，无新增 kvs3 配置键。

**兼容、开关与回滚**：已部署环境须先换 root 凭据再升级单元，发布说明置顶。旧策略文件保留为 `deploy/iam/archive/*-7cf9893e36.json`；收紧后若出现 403，用 `iam-init.sh --policy-dir deploy/iam/archive` 可在 1 分钟内恢复。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| SE01-1 | unit | 检查脚本依次给：文件缺失、`rustfsadmin`、占位值、31 字符密钥、同时设明文变量 | 均以 78 退出，不打印密钥 |
| SE01-2 | contract | `systemd-analyze verify` 两个单元；去掉凭据源文件后启动；在 systemd 249 与 255 上各以正确凭据启动 | 语法无误；缺文件时启动失败且 RustFS 进程未产生；两个版本上都能正常启动 |
| SE01-3 | contract | 对 §3.1 每个键模板 × {Get, Put, Delete, List, Abort} × 两账号求值 | 与矩阵逐格一致；HEAD 策略下 kvcat 有 8 格不符并存档：对数据行、探针键、`_ns/` 多出 Put，对 v1 的 state、WAL、快照与 v2 的数据、快照缺 Delete；实例另有 1 格不符，对 `_epoch/` 多出 Get |
| SE01-4 | real | RustFS 1.1.0 容器执行 `iam-init.sh` 两次 | 第二次不改密钥；两账号可用；策略回读一致 |
| SE01-5 | real | 对容器执行 `probe`；另用 curl 7.x 执行 | 403；把 root 凭据改回默认值后 `probe` 失败；旧版 curl 一律报版本不足，不给出“安全”的结论 |
| SE01-6 | unit | 运行各脚本时采集 `/proc/*/cmdline` | 不含任何密钥 |

**验收标准**：SE01-1…6 通过；未设置或仍为默认值时单元拒绝启动；默认凭据请求 403；矩阵每行的允许与拒绝各有用例。

**任务拆分**：① 凭据文件、检查脚本、单元、文档（1 日，当天可上线）；② 策略、`iam-init.sh`、矩阵用例（1 日）。

**风险**：1.0.7 只做过源码核对，现网执行前先在测试实例上跑 SE01-4、SE01-5；`RUSTFS_ADDRESS` 绑定单一地址后，用 `127.0.0.1` 访问的旧脚本会失败，须在升级说明列出。

### EN-09 最小权限全流程门禁（RustFS 1.1.0 容器）

**目标与关联问题**：RC-41、RC-45。用两个最小权限账号在真实 RustFS 上走完从空桶到自愈的全流程，任何未授权访问当晚变红；本项建立 GN-02。

**现状**

- 所谓权限矩阵是测试文件里的 Python 求值器（`tests/mocks3/test_mocks3.py:57-74`），不连接任何服务；夹具让引擎与 kvcat 共用同一凭据（`tests/support/harness.py:207-208`、`tests/support/harness.py:232-236`）。
- RustFS 的语义与直觉有三处不同，门禁必须覆盖：先鉴权后查对象；对象不存在时，没有 ListBucket 的账号得到 403 而非 404（`rustfs-1.1.0:rustfs/src/storage/authorization/decision.rs:497-517`）；`DeleteObjects` 以 HTTP 200 返回逐键 `AccessDenied`。
- 第二种 403 被服务端显式排除在拒绝日志与审计之外（`rustfs-1.1.0:rustfs/src/storage/authorization/decision.rs:512-513`），所以**只看 RustFS 审计会漏计**，必须在客户端一侧记录。

**设计**

1. **拓扑**：RustFS 1.1.0 容器（单盘，镜像按摘要固定在 `versions.env`【待核实：发布标签与摘要】）← 录制代理 `s3_tap` ← kvcat 进程与两个引擎进程。引擎用真实 `_native` 与 `RustFSKVTier`，行大小 1 MiB；vLLM 契约由 GN-01 负责，这里不重复。容器进程的 UID 是 10001（`rustfs-1.1.0:Dockerfile.glibc` 第 129–150 行），挂入的凭据文件须对其可读；就绪以 `GET /health/ready` 判断（`rustfs-1.1.0:rustfs/src/server/prefix.rs:34`）。
2. **录制代理**：HTTP/1.1 直通，不改一个字节，只记录与按规则注入。`Host` 头保持客户端看到的代理地址，服务端按收到的 `Host` 验签，签名仍成立。

```python
# tests/real/least_privilege/s3_tap.py（新代码，仅测试）
@dataclass(slots=True)
class Call:
    t: float; account: str; action: str; bucket: str; key: str
    family: str; status: int; code: str; request_id: str

DENY = {"AccessDenied", "InvalidAccessKeyId", "SignatureDoesNotMatch"}

class S3Tap:
    calls: list[Call]
    async def _serve(self, cr, cw):
        ur, uw = await asyncio.open_connection(*self.upstream)
        while head := await read_head(cr):                       # 读到空行；连接关闭返回 None
            if rule := self.match(head):                         # 注入：先丢弃请求体，再回 503
                await discard(cr, head.content_length); cw.write(rule.response); continue
            uw.write(head.raw); await pipe(cr, uw, head.content_length)
            resp = await read_head(ur)
            if resp.chunked: raise TapError("引擎客户端不接受分块响应")
            n = 0 if head.method == "HEAD" or resp.status in (204, 304) else resp.content_length
            cw.write(resp.raw)
            body = await pipe(ur, cw, n, keep=resp.status != 200 or head.is_multi_delete)
            self.calls += classify(head, resp, body)             # DeleteObjects 展开为每键一条

    def denied(self) -> list[Call]:
        return [c for c in self.calls if c.status == 403 or c.code in DENY]
```

   动作推断：对象 GET/HEAD→GetObject；对象 PUT、`?uploads`、`?partNumber`、`POST ?uploadId`→PutObject；`DELETE ?uploadId`→AbortMultipartUpload；桶 `list-type=2`→ListBucket；桶 `?delete`→逐键 DeleteObject。键族按 §3.1 的模板匹配，匹配不上记 `UNKNOWN`。

3. **唯一允许的 403**：实例账号 GET `snap-latest` 而对象尚不存在（实例没有元数据桶 ListBucket）。引擎只在从 kvcat 取快照失败时（连不上或 503，`crates/kvs3-engine/src/lib.rs:1753-1772`）才走这条回退路径，并依次尝试新旧两个键（`crates/kvs3-engine/src/lib.rs:1774-1777`）；旧键 `kvcat-meta/{ns16}/snap-latest` 不在 §3.1 内，新键不存在时必然接着得到第二个 403，所以 `classify_key` 把两者都归入快照族，否则会被记成 `UNKNOWN`。代理按（账号、动作、键族、对象不存在）四元组放行并单独计数；主流程内仍要求 0。
4. **就绪判定**：`GET /v1/epoch` 带令牌返回 200，且 `/v1/readyz` 返回 200；`/v1/readyz` 为 404 时（CP-03 未合入）只看前者。
5. **HEAD 对照**：`KVS3_BIN_DIR` 指向 HEAD 二进制、`KVS3_IAM_DIR` 指向 HEAD 策略重跑同一套用例，结果存为 `proof/red/RC-41.json` 并登记到 `proof/red/index.toml`（格式见 `design/verification.md` 第 2 节），`calls.jsonl` 作工作流附件。HEAD 会在 LP-01 就退出，因此另跑一轮预置 `_epoch/{bucket}.json` 的变体，使后续缺口也能各自变红。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `tests/real/least_privilege/{conftest.py,s3_tap.py,test_least_privilege.py,versions.env}` | — | 新增 |
| `tests/support/keyspace.py` | `classify_key` | 新增；EN-25 起改读 `ci/keyspace.toml` |
| `tests/support/harness.py` | `KVCat`（第 180–217 行） | 支持分账号凭据与真实 S3 端点 |
| `.github/workflows/nightly-rustfs.yml` | 任务 `gn02-least-privilege` | 新增；运行机 `kvs3-cpu`，超时 20 分钟；失败上传 `calls.jsonl` 与两侧日志 |

**配置、指标、日志**：无产品侧改动。报告 `least_privilege.json`：各动作 × 键族 × 账号计数、403 明细、就绪与自愈耗时。

**兼容、开关与回滚**：只含测试。策略若需临时放宽，必须改 §3.1 与矩阵，不得在代理里加白名单。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| LP-01 | real | 空数据桶、空元数据桶，用模板配置启动 kvcat | ≤60 s 就绪；写出 `_epoch/{bucket}.json` |
| LP-02 | real | 实例 A 写 64 行并发布；实例 B 查找、加载 | 首次冷命中，字节一致；全程无 403 |
| LP-03 | real | 管理令牌推进 epoch | 条件写成功 |
| LP-04 | real | 代理先后对 `kv/` 的 PUT、GET 注入 503，直至写、读熔断各打开一次，随后撤销 | 各 ≤60 s 闭合（`open_s` 30 s＋定时器 1 s＋探测 2 s，推导），下一次写入与读取成功 |
| LP-05 | real | 设 `persist_interval_s=1`、`persist_full_interval_s=5`，持续写入两个全量周期。只改后者无效：循环按前者的周期醒来（`crates/kvs3-kvcat/src/main.rs:304-326`），缺省 30 s 时每次醒来都做全量，不会产生 WAL 段 | 先观察到 ≥1 个 `wal/` 段写出，随后旧段被删除，逐键错误 0 |
| LP-06 | real | 设 `grace_s=5`、`ns_reclaim_idle_s=10`；用管理账号删掉 1 个已发布对象后由实例读它；再退役该 ns、停掉其全部实例，等 5 分钟以上（300 s 内有心跳的 ns 不回收，`crates/kvs3-kvcat/src/gc.rs:290`） | kvcat 以 HEAD 复核 absent 上报；对象与元数据均删除，逐键错误 0 |
| LP-07 | real | 另取一个未退役的 ns，完成一次全量持久化后 kill -9 kvcat；停机期间冷启动两个实例，C 用该 ns，D 用从未见过的 ns；随后重启 kvcat | kvcat ≤60 s 就绪；C 经 `snap-latest` 与 `_ns/` 回退启动且能命中；D 只产生第 3 条允许的 403，kvcat 恢复后自行就绪 |
| LP-08 | real | §3.1 每行的拒绝动作各执行一次（例如实例删 `kv/`、kvcat 写 `kv/`、kvcat 删 LEASE、任一账号写 `seg/`、`seg2/`） | 全部 403 |
| LP-09 | real | 公开默认凭据列桶 | 403 |
| LP-10 | real | 汇总 LP-01…07 | 除第 3 条外 `denied()` 为空；`UNKNOWN` 键族 0；`since` 不晚于当前发布的每个允许格都被观察到，例外只有矩阵标明“当期无调用方”的一格：kvcat 读 `_ns/`（重建用，AV-12）。引擎读写 `_ns/` 与读 `snap-latest` 只在 LP-07 出现，kvcat 读 `kv/` 只在 LP-06 出现（`crates/kvs3-engine/src/lib.rs:1953-1970`、`crates/kvs3-kvcat/src/gc.rs:124`） |

**验收标准**：LP-01…10 在 GN-02 连续 3 晚全绿（KPI-62）；HEAD 对照中 LP-01、LP-04、LP-05 变红并存档。

**任务拆分**：① 容器、账号、桶夹具与录制代理（1 日）；② LP-01…04（1 日）；③ LP-05…10 与报告（1 日）；④ HEAD 对照存档与夜间任务（0.5 日）。

**风险**：单盘容器与 20 盘纠删码的性能不同，本门禁不产生任何性能结论；容器镜像拉取失败记为红灯而非跳过。

## 3. P1 工作项

### EN-15 依赖与许可证门禁、SBOM 与 pyo3 升级

**目标与关联问题**：RC-56。已知漏洞与不合规许可证进不了主线；新披露的通告 ≤24 h 出现在 CI；每份二进制都能列出自己的依赖。

**现状**

- `.github` 下只有一个工作流；没有 deny 配置、更新机器人、SBOM 与安全策略文件（引用 RC-56）。锁文件共 130 个包，其中 4 个属本工作区（实测计数）。
- `Cargo.toml:38` 约束 pyo3 0.23，锁定 0.23.5（`Cargo.lock:672`），落在 RUSTSEC-2025-0020 范围内，修复版本 ≥0.24.1；受影响函数未被调用（引用）。
- 升级会触及的调用面（实测检索）：`allow_threads` 4 处（`crates/kvs3-engine/src/lib.rs:3723`、`crates/kvs3-engine/src/lib.rs:4219`、`crates/kvs3-engine/src/lib.rs:4257`、`crates/kvs3-engine/src/lib.rs:4312`）、`downcast` 2 处（`crates/kvs3-engine/src/lib.rs:4124`、`crates/kvs3-engine/src/lib.rs:4128`）、`PyObject`（`crates/kvs3-engine/src/lib.rs:4297`），测试中还有 `with_gil` 与 `prepare_freethreaded_python`。
- Python 构建依赖只有范围约束（`pyproject.toml:2`、`deploy/docker/Dockerfile:43`、`.github/workflows/ci.yml:27`）。

**设计**

1. **`deny.toml`**

```toml
[graph]
all-features = true
targets = ["x86_64-unknown-linux-gnu"]

[advisories]
version = 2
yanked = "deny"
ignore = []                      # 由 ci/gen_exceptions.py 从 ci/exceptions.toml 生成，禁止手写

[licenses]
version = 2
confidence-threshold = 0.93
allow = ["Apache-2.0", "Apache-2.0 WITH LLVM-exception", "MIT", "MIT-0", "BSD-2-Clause",
         "BSD-3-Clause", "BSL-1.0", "CC0-1.0", "ISC", "Unicode-3.0", "Zlib"]

[bans]
multiple-versions = "warn"
wildcards = "deny"
allow-wildcard-paths = true      # 工作区内的路径依赖；要求各 crate 标 publish = false
deny = [{ name = "openssl-sys", reason = "TLS 只用 rustls（SE-03）" }]

[sources]
unknown-registry = "deny"
unknown-git = "deny"
allow-registry = ["https://github.com/rust-lang/crates.io-index"]
```

2. **豁免只有一处**：`ci/exceptions.toml` 同时服务 cargo、pip 与镜像扫描，每条必填 `id`、`scope`（cargo、pip、image、image-base）、`package`、`reason`、`owner`、`expires`（最长 90 天）。`ci/gen_exceptions.py` 生成三种工具各自的忽略清单；条目过期、超长或已不再命中时判红，避免豁免永久化。
3. **GP-08**：PR 上当锁文件、`Cargo.toml`、约束文件或 `deny.toml` 变化时运行，其余 PR 复用同一锁文件哈希的结果；每日定时全量运行一次，失败时更新同一个 issue。内容：`cargo deny --locked check advisories licenses bans sources` 与对 `ci/requirements-*.txt`（EN-01 生成，带散列）的 pip-audit。工具版本与摘要固定在 `ci/tool-versions.toml`。
4. **pyo3 升级**：目标取“无未豁免通告的最低次版本”，不顺带跨多个次版本，因为更高版本会弃用上面列出的几个接口【待核实：以目标版本的变更日志为准】，而本仓库以 `-D warnings` 编译。次序固定为 DP-01 先合入：它把 `failures` 改为整数元组（现为 `Vec<u8>`，`crates/kvs3-engine/src/lib.rs:3391-3392`），升级后类型不再依赖 pyo3 的默认映射。保留 `abi3-py312`。
5. **SBOM（CycloneDX JSON）**：kvcat、mocks3、wheel 由锁文件按 crate 生成；镜像由扫描器生成。`ci/check_sbom.py` 断言：组件集合等于 `cargo metadata --locked` 对该 crate 与目标平台给出的集合，且元数据含 build id。二进制另以 `cargo auditable` 嵌入依赖清单，使线上文件可直接被审计；maturin 如何接入该包装【待核实】，接不进时 wheel 只提供外部 SBOM。
6. **更新机器人**：cargo、github-actions、docker、pip 四个生态，每周一批；安全更新即时。tokio、pyo3、axum 的次版本单独成 PR，走完整门禁。
7. **`SECURITY.md`**：私密报告渠道；受支持版本为当前与上一发布；修复时限严重 3 天、高危 7 天、中危 30 天。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `deny.toml`、`ci/exceptions.toml` | — | 新增 |
| `ci/gen_exceptions.py`、`ci/check_sbom.py` | — | 新增 |
| `Cargo.toml`、`Cargo.lock`、各 crate 清单 | `pyo3`、`publish = false` | 升级；禁止误发布 |
| `crates/kvs3-engine/src/lib.rs` | 上列 pyo3 调用点 | 按目标版本迁移 |
| `.github/dependabot.yml`、`SECURITY.md` | — | 新增 |

**配置、指标、日志**：无运行时变化。

**兼容、开关与回滚**：pyo3 升级单独成 PR，回滚即还原锁文件并登记带到期日的豁免。许可证清单收紧前先只报告一周。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN15-1 | contract（回归） | 对 HEAD 的锁文件运行 GP-08 | 命中 RUSTSEC-2025-0020，变红并存档 |
| EN15-2 | unit | 夹具工作区依赖一个 GPL-3.0 包 | 许可证检查变红 |
| EN15-3 | unit | 豁免过期、超过 90 天、已不命中 | 三者均变红 |
| EN15-4 | contract | 每日任务指向注入了新通告的本地通告库 | 当次运行即开 issue |
| EN15-5 | engine | 升级前后对 `_native` 全部导出类型逐字段取 `type()` | 与 §3.3 一致，差异 0 |
| EN15-6 | contract | 比对 SBOM 与 `cargo metadata` | 差集 0 |
| EN15-7 | perf | 每键 FFI 指令数 | 增幅 <2%（GP-09） |

**验收标准**：EN15-1…7 通过；未豁免命中 0；pyo3 ≥0.24.1；wheel、kvcat、镜像各有 CycloneDX SBOM（KPI-67）。

**任务拆分**：① `deny.toml`、豁免机制、GP-08（1 日）；② pyo3 升级与 FFI 回归（1 日）；③ SBOM 与可审计二进制（0.5 日）；④ 更新机器人、`SECURITY.md`、每日任务（0.5 日）。

**风险**：通告库突发命中会阻断合并，允许当日登记短期豁免但必须指定负责人；SE-03 引入 TLS 依赖时只允许一种密码学后端，其许可证例外按包登记。

### EN-16 kv-cache 桶引擎对照实验

**目标与关联问题**：RC-89。按 ADR-21 预先写定的五项阈值，在 CP-09 开工前给出采用或不采用的书面结论。

**现状**（均为 RustFS 1.1.0 源码静态事实）

- 默认构建不含，需 `bucket-engines` 特性（`rustfs-1.1.0:rustfs/Cargo.toml:90`）；建桶时以 `x-rustfs-bucket-engine` 头绑定并只能用默认配置（`rustfs-1.1.0:rustfs/src/bucket_engine/lifecycle.rs:30-34`）：段 1 GiB，水位 0.80/0.70/0.90（`rustfs-1.1.0:crates/kvcache/src/capacity.rs:62-64`）。
- 只接受 1 副本（`rustfs-1.1.0:rustfs/src/kvcache_engine/config.rs:81`）；每盘一把写锁覆盖追加全过程（`rustfs-1.1.0:crates/kvcache/src/store.rs:469`）；读路径多拷贝一次（`rustfs-1.1.0:rustfs/src/kvcache_engine/mod.rs:297`）。
- 淘汰只按段的最新**写入**时间排序（`rustfs-1.1.0:crates/kvcache/src/store.rs:405`）；设计文档写的“命中提升”（`rustfs-1.1.0:docs/architecture/kv-cache-buckets.md:90`）在两处源码目录中检索不到（实测 0 命中）。
- 写入元数据只有长度与 RDMA 参数（`rustfs-1.1.0:crates/bucket-engine/src/engine.rs:72-75`），而引擎 GET 依赖 `x-amz-meta-kv-*` 做校验（`crates/kvs3-common/src/s3/http1.rs:698-736`）。

**设计**

1. **先跑最可能不通过的两项**，以便尽早收口。次序 T5 → T4 → T3 → T1、T2。

| 阈值（ADR-21） | 测法 | 通过条件 | 源码预判 |
|---|---|---|---|
| T5 携带校验元数据 | 值尾部附 128 B 自描述尾（ns、键、父键、长度、xxh3、crc32）；客户端一次 GET 收“行＋128 B”，尾部落入栈缓冲，行直写目标 | 无额外往返、无额外用户态拷贝，五种篡改全部识别 | 原生元数据不支持；尾部方案待证 |
| T4 热前缀存活 | 每盘限 200 GB 分区，共 4 TB；先写满，再写入 2 倍容量；期间 10% 热集每 5 分钟完整重读一遍 | 结束时热集命中率 ≥95% | 预计不通过 |
| T3 回收速率 | 从高水位回收到低水位的同样字节数；EC 侧用 `DeleteObjects`，1,000 键 × 4 并发 | 字节/秒比值 ≥10 | 预计通过 |
| T1 GET 吞吐 | 同机同客户端，16、20、1.75 MiB 三种行，56 路在途，各 3 轮 × 120 s | 中位数比值 ≥0.95 | 不确定 |
| T2 GET p99 | 同 T1 | ≤EC 的 1.05 倍（5% 为测量噪声容差） | 不确定 |

2. **公平性**：同一提交、同一编译参数，只差特性开关；同一组盘与文件系统，两轮之间重建文件系统；客户端用 EN-13 的 `nullrecv --s3`，存储机本机与跨机各测一组，不经引擎，避免把引擎差异算进来；环境指纹随结果保存。
3. **工作量控制**：T4 先写满 4 TB 再写 8 TB，共 12 TB，按 4 GB/s 约 50 分钟（推导），热集重读另占约 1.3 GB/s（400 GB ÷ 300 s，推导）。总时间盒 4 人日；T5 或 T4 不通过后，其余三项各只跑一轮用于归档。
4. **输出**：`proof/spikes/kvcache-engine/`，含 `REPORT.md`、`results.json`（逐轮原始值）、`env.json`、复现命令。随后以单独 PR 更新 ADR-21 的结论段并附证据路径。五项全过时只提出新的决策草案与对 CP-09、CP-12、CP-13 的影响清单，不在本项内改动主线。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `tests/spikes/kvcache_engine/` | 装载、热集回放、回收计时脚本 | 新增 |
| `crates/kvs3-bench/src/bin/nullrecv.rs` | 负载选项 | 在 EN-13 的版本上增加 `--trailer 128` 与校验 |
| `proof/spikes/kvcache-engine/`、主文档 ADR-21 | — | 报告与结论 |

**配置、指标、日志**：无产品改动。

**兼容、开关与回滚**：只在测试集群运行，不接触现网数据；实验桶独立命名，结束即删。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN16-1 | perf | 同一后端 A/A 各 3 轮 | 变异系数 <5%，否则结论无效 |
| EN16-2 | real | 尾部校验：改 1 字节正文、换键、换父键、截断、尾部 crc 错 | 全部判失败 |
| EN16-3 | real | 写入同键第二次 | 返回成功且不覆盖；确认元数据桶不能用该引擎（条件写没有 412） |
| EN16-4 | real | 写满后 kill -9 服务端再启动 | 记录索引重建时间与丢失比例 |
| EN16-5 | contract | `REPORT.md` 五项阈值逐项有数值、轮次与命令 | 缺一即判红（GP-11） |

**验收标准**：五项阈值逐项给出数值与判定，结论在 CP-09 开工前归档，RC-89 关闭。

**任务拆分**：① 特性构建、两类桶、尾部选项（1 日）；② T5、T4（1 日）；③ T3、T1、T2（1 日）；④ 复跑异常轮、报告与 ADR 更新（1 日）。

**风险**：实验盘与生产盘型号不同，报告须写明适用范围；上游后续版本可能补齐命中提升，每个 RustFS 次版本用同一脚本复评一次。

### EN-17 镜像流水线门禁与生产镜像净化

**目标与关联问题**：RC-52、RC-101 的镜像部分。交付载体每晚从干净检出构建并验证；镜像里只有生产需要的东西。

**现状**

- CI 没有任何镜像步骤（`.github/workflows/ci.yml:8-48`）。`build-image.sh` 手工拼装 `.build/docker/context` 并以它为构建根（`deploy/docker/build-image.sh:167-180`、`deploy/docker/build-image.sh:200`），根 `.dockerignore` 因此从不生效，脱离脚本直接 `docker build` 会在 COPY 处失败（`deploy/docker/Dockerfile:46-47`）。
- 构建阶段以多 GB 的 vLLM 镜像为底（`deploy/docker/Dockerfile:9`），经网络管道安装 rustup（`deploy/docker/Dockerfile:32-34`），托管 runner 跑不动。CI 与镜像因此有两套构建环境。
- 构建阶段生成的 `SHA256SUMS`（`deploy/docker/Dockerfile:56`）从未被核对；生产镜像装入 mocks3（`deploy/docker/Dockerfile:94`），其管理接口无鉴权。
- 基础镜像**有意**自带编译器：vLLM 需要在运行时即时编译 GPU 内核（vLLM 0.35.0 `docker/Dockerfile` 第 774–791 行）。所以“不含编译工具链”只能定义为“相对基础镜像不新增”。

**设计**

1. **一份构建配方**：`deploy/docker/scripts/build-artifacts.sh <输出目录>` 是产出 wheel、kvcat、mocks3 的唯一途径。GP-03 在固定摘要的 `manylinux_2_34` 容器里运行它，镜像的 builder 阶段用同一镜像、同一脚本。该镜像不带 Rust：脚本发现 `cargo` 版本与 `rust-toolchain.toml` 不符时，下载 `ci/tool-versions.toml` 固定了版本与 SHA-256 的 `rustup-init` 并校验后安装，不再把网络脚本直接送进 shell。该镜像远小于 vLLM 镜像，托管 runner 可用；glibc 基线固定为 2.34，与现有 wheel 标签要求一致（`deploy/docker/scripts/verify_wheel.py:18`）。输出目录沿用 EN-01 制品包的布局：`bin/{kvcat,mocks3}`、`wheel/*.whl`、`MANIFEST.json`，另加供 `sha256sum -c` 使用的 `SHA256SUMS`。
2. **上下文改为仓库根**，`.dockerignore` 改写为允许清单，脚本里的手工拼装（约 40 行）删除：

```text
*
!Cargo.toml
!Cargo.lock
!rust-toolchain.toml
!pyproject.toml
!LICENSE
!NOTICE
!crates/**
!python/**
!third_party/**
!deploy/vllm/*.json
!deploy/docker/rootfs/**
!deploy/docker/scripts/**
!deploy/docker/fixtures/**
**/__pycache__
**/*.so
**/creds*.json
**/*.token
**/*.pem
**/*.key
```

   后写的规则优先，所以凭据样文件即使被误放进 `crates/`、`python/` 也不会进入上下文。`third_party/` 供 DP-19 的 NIXL 头文件使用，之前该目录不存在，规则无效果。

3. **Dockerfile**（节选）：

```dockerfile
ARG BUILDER_IMAGE=quay.io/pypa/manylinux_2_34_x86_64@sha256:<实施时取定>
ARG BASE_IMAGE=vllm/vllm-openai:v0.35.0@sha256:626d4b152473e627bf5e90e91e4e37a654e9e3701c27926e89acec55a6cc3c56
FROM ${BUILDER_IMAGE} AS builder
ARG KVS3_BUILD_ID
WORKDIR /src
COPY . .
RUN KVS3_BUILD_ID="${KVS3_BUILD_ID}" deploy/docker/scripts/build-artifacts.sh /out
# 缺省取 builder 的产物；传入 --build-context artifacts=<制品目录> 时，同名上下文整体替换本阶段，builder 不再执行
FROM scratch AS artifacts
COPY --from=builder /out/ /

FROM ${BASE_IMAGE} AS runtime
ARG KVS3_BUILD_ID
# 制品只读挂载，不留在镜像层里；先核对哈希再安装
RUN --mount=type=bind,from=artifacts,target=/a,ro set -eu; cd /a; sha256sum -c SHA256SUMS; \
    install -D -m 0755 bin/kvcat /opt/kvs3/bin/kvcat; \
    python3 -m pip install --no-deps --no-index --no-compile --target /opt/kvs3/site wheel/kvs3-*.whl; \
    test "$(/opt/kvs3/bin/kvcat --build-id)" = "${KVS3_BUILD_ID}"

FROM runtime AS runtime-test          # 只供测试：额外带 mocks3，标签后缀 -test，不推送到生产仓库
RUN --mount=type=bind,from=artifacts,target=/a,ro install -D -m 0755 /a/bin/mocks3 /opt/kvs3/bin/mocks3

FROM runtime AS release               # 必须是最后一个阶段：不带 --target 的构建得到生产镜像，而不是带 mocks3 的测试镜像
```

   用 `pip install` 代替 `zipfile` 展开（`deploy/docker/Dockerfile:97`），`Requires-Python` 才会被检查。`kvs3 mocks3` 子命令在生产镜像中返回“仅测试镜像提供”。
4. **内容断言** `assert_image.sh`，在镜像内执行：不存在 `mocks3`、`rustc`、`cargo`、`rustup`、`maturin`、`/src`、`/opt/rust`、`/opt/build-venv`；`dpkg-query` 的包集合与基础镜像完全相同；`/opt/kvs3` 之外新增文件只能来自 `rootfs`；无 setuid 新增文件；不含任何 `*.token`、`creds.json`、私钥样文件。
5. **扫描口径**：以“本镜像命中减去基础镜像命中”（按漏洞号、包名、版本相减）得到自有部分，高危与严重必须为 0。基础镜像存量按其摘要一次性登记到 `ci/exceptions.toml` 的 `image-base` 段（≤90 天）；新披露而未登记的照样判红，24 小时内分诊。这样“高危未豁免为 0”对两部分都成立，又不会因上游存量而长期红灯。
6. **GN-09 步骤**：干净检出 → 取同一提交的 GP-03 制品 → 量上下文体积（以忙箱阶段 `COPY . /ctx` 后 `du`）→ 构建 `runtime` 与 `runtime-test` → 内容断言 → 现有冒烟（`deploy/docker/build-image.sh:260-274`）→ 用测试镜像跑一次 mocks3＋kvcat＋引擎的存取 → 扫描与 SBOM → 记录镜像摘要与各层大小。运行机为 `kvs3-cpu`，磁盘需求【待实测：基础镜像体积】。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `deploy/docker/Dockerfile`、`.dockerignore` | 全部阶段 | 按设计 2、3 重写 |
| `deploy/docker/scripts/build-artifacts.sh`、`deploy/docker/scripts/assert_image.sh` | — | 新增 |
| `deploy/docker/build-image.sh` | 第 164–241 行 | 删除拼装逻辑，改用命名上下文；`--prebuilt` 即传入制品目录 |
| `deploy/docker/scripts/verify_wheel.py` | `main` | 核对 `RECORD` 哈希与 `Requires-Python` |
| `deploy/docker/rootfs/usr/local/bin/kvs3` | 第 161–162 行 | 生产镜像提示 |
| `.github/workflows/nightly-image.yml` | 任务 `gn09-image` | 新增 |

**配置、指标、日志**：无产品配置变化。

**兼容、开关与回滚**：镜像名与入口不变；依赖镜像内 mocks3 的测试改用 `-test` 标签。构建环境切换后的首个版本保留旧 Dockerfile 一个发布周期，以便比对。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN17-1 | contract | 干净检出直接 `docker buildx build --build-arg KVS3_BUILD_ID=$(git rev-parse HEAD) -f deploy/docker/Dockerfile .`，不带 `--target` 与命名上下文；再不传该参数构建一次 | 前者成功且镜像内没有 mocks3；后者在 builder 阶段因缺标识失败（EN-03）；HEAD 上在 COPY 处失败（存档） |
| EN17-2 | contract | 在工作区放入 `.git`、100 MB 垃圾文件，并在仓库根与 `python/kvs3/` 各放一个 `creds.json` 后量上下文 | ≤50 MiB 且都不在内（现有源码约 2.1 MB，实测） |
| EN17-3 | contract | 篡改制品目录中 kvcat 的 1 个字节 | `sha256sum -c` 使构建失败 |
| EN17-4 | contract | 对生产镜像与测试镜像运行内容断言 | 前者通过，后者因 mocks3 失败 |
| EN17-5 | contract | 在自有层装入一个已知高危包 | 扫描判红 |
| EN17-6 | e2e | 用测试镜像跑写入、换进程、冷命中 | 字节一致 |

**验收标准**：GN-09 连续 3 晚全绿；EN17-1…6 通过；生产镜像无 mocks3、相对基础镜像不新增编译工具；上下文 ≤50 MiB；高危未豁免 0。

**任务拆分**：① 构建配方与 Dockerfile 改写（1 日）；② 内容断言、扫描口径、豁免登记（1 日）；③ GN-09 任务与测试镜像用例（1 日）。

**风险**：`manylinux` 镜像的 GCC 与 vLLM 镜像不同，可能改变 zstd、blake3 等 C 代码的性能，切换当晚用 GN-03 做新旧制品配对比较；自托管机器故障时 GN-09 判红，但不阻塞 PR。

## 4. P2 工作项

### EN-22 结构化日志与关联 ID

**目标与关联问题**：RC-50。日志可机读、可限频、可追到存储侧请求；日志目的地堵塞时推理与数据面不受影响。

**现状**

- 引擎 55 处、kvcat 57 处直接打印（实测计数，不含测试与 mocks3）。标准错误是无缓冲的同步写，管道写满时调用线程停在 `write(2)`；引擎里这个线程是 tokio worker。
- 错误路径逐对象打印：一次 403 的 GET 先在 `crates/kvs3-engine/src/get.rs:559-562` 打一行，再经 `record_config_error`（`crates/kvs3-engine/src/lib.rs:1146-1149`）打一行；线速 548 行/s 时约 1,100 条/s（推导：11.5 GB/s ÷ 20 MiB × 2）。
- 每个 401/403 都重读凭据并重建 `S3Store`（`crates/kvs3-engine/src/lib.rs:1736-1744`），连接池随之作废；PUT 还会把整行再传一遍（`crates/kvs3-engine/src/put.rs:971-983`）。前一半由 DP-06（R5.1）解决，后一半归本项。
- 存储侧请求号从不记录：成功路径不建头表，校验失败时连同响应头一起丢弃（`crates/kvs3-common/src/s3/http1.rs:814-825`、`crates/kvs3-common/src/s3/http1.rs:985-987`）；PUT、LIST、DELETE 的结果类型没有该字段（`crates/kvs3-common/src/s3/mod.rs:131-188`）。
- report 失败分支没有日志也没有指标（`crates/kvs3-engine/src/lib.rs:2875`）；用量偏差告警每个 GC 周期重复一次（`crates/kvs3-kvcat/src/gc.rs:418-424`）。
- mocks3 的响应没有 `x-amz-request-id` 头，错误正文里的请求号固定写 `mocks3`（`crates/kvs3-mocks3/src/rustfs_rules.rs:45`），端到端用例无从核对。
- `configure check` 靠正则从运行日志取 `tokens_per_chunk=…` 等值（`python/kvs3/tools/configure.py:259-266`），格式改动不能破坏它。

**设计**

1. **自写约 300 行的 `obs` 模块，不引入 `tracing-subscriber`**。理由：被抑制事件的路径必须无锁、无分配（错误风暴时每秒数十万次）；字段集固定；推理进程内每多一个依赖都要进 RC-56 的审计面。

```rust
// crates/kvs3-common/src/obs.rs（新代码）
events! {                                   // 事件在此集中登记；宏生成 Event 枚举与 EVENT_TABLE
    LoadDone       = ("load_done", Warn, ["outcome", "rows_ok", "rows", /* … */]),   // 第三项是该事件专有的 kv 键
    S3AuthRejected = ("s3_auth_rejected", Error, []),
    LeaseLost      = ("lease_lost", Error, ["writer_epoch", "holder"]),
    /* …见第 3 条的清单 */
}
const EPS: usize = 9;                       // 端点 0–7；第 8 格表示与端点无关
struct Slot { last_ms: AtomicU64, suppressed: AtomicU64 }
enum Msg { Line(Box<[u8]>), Flush(SyncSender<()>) }

pub struct Obs {
    min_level: AtomicU8,
    slots: Box<[Slot]>,                     // 事件数 × 9 × 16 B
    tx: SyncSender<Msg>,                    // 有界 1,024 条，每条 ≤3 KiB，合计约 3 MiB
    dropped: AtomicU64,                     // 队列满或写失败
    ident: OnceLock<String>,                // 预渲染的 build_id、instance_id、boot_id 片段
}

impl Obs {
    fn slot(&self, ev: Event, ep: usize) -> &Slot { &self.slots[ev as usize * EPS + ep.min(EPS - 1)] }
    /// None 表示本次被抑制：一次读加一次自增，无分配、无锁。
    fn admit(&self, ev: Event, ep: usize, now_ms: u64) -> Option<u64> {
        let s = self.slot(ev, ep);
        let last = s.last_ms.load(Relaxed);
        if last != 0 && now_ms.saturating_sub(last) < 1_000 {
            s.suppressed.fetch_add(1, Relaxed);
            return None;
        }
        match s.last_ms.compare_exchange(last, now_ms.max(1), AcqRel, Relaxed) {
            Ok(_) => Some(s.suppressed.swap(0, AcqRel)),
            Err(_) => { s.suppressed.fetch_add(1, Relaxed); None }   // 同时有别的线程放行
        }
    }
    pub fn emit(&self, ev: Event, f: Fields<'_>) {
        let d = &EVENT_TABLE[ev as usize];
        if (d.level as u8) < self.min_level.load(Relaxed) { return; }
        let ep = f.ep.map_or(EPS - 1, usize::from);
        let Some(n) = self.admit(ev, ep, mono_ms()) else { return };
        let line = render(d, self.ident.get(), &f, n);               // 只有放行的事件付格式化成本
        if self.tx.try_send(Msg::Line(line)).is_err() {              // 队列满：计数退回，由下一行带出
            self.dropped.fetch_add(1, Relaxed);
            self.slot(ev, ep).suppressed.fetch_add(n + 1, Relaxed);
        }
    }
}

fn writer(rx: Receiver<Msg>, obs: &'static Obs) {                    // 唯一会阻塞在输出上的线程
    let mut sweep = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Msg::Line(l)) => if write_once(2, &l).is_err() { obs.dropped.fetch_add(1, Relaxed); },
            Ok(Msg::Flush(ack)) => { let _ = ack.try_send(()); }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if sweep.elapsed() >= Duration::from_secs(1) { obs.flush_suppressed(); sweep = Instant::now(); }
    }
}
```

   - **收尾**：风暴结束后不再有新事件携带剩余的抑制数，所以写线程每秒扫描一次，对 `suppressed>0` 且距 `last_ms` 已满 1 s 的格子补一行 `"summary":true`。没有这一步，最后一批计数会永远丢失。汇总行走与 `admit` 相同的 `compare_exchange`，占用该秒的配额；否则它与紧随其后的新事件会在同一秒内输出两行，突破 ≤1 条/s。
   - **原子性**：每行一次 `write(2)`，长度 ≤3 KiB（超出时截短 `msg`），小于管道的原子写上限 4 KiB，不会与 vLLM 的日志行交错。
   - **生命周期**：在 `Engine::new` 首次调用时启动线程（晚于 vLLM 的进程派生）；关闭时发 `Flush` 最多等 500 ms。
   - **进程即将结束时的事件**（随后要 `abort()` 的 `panic`、`lease_lost`、以非 0 码退出前的最后一条）经 `emit_fatal` 输出：不限频，入队后同步等 `Flush`，至多 500 ms。AV-06 的 panic 钩子写完日志随即 `abort()`，若走普通的异步路径，最需要的那一行会随队列一起丢失。
   - **限频键**是（事件，端点）。只按事件限频会让一个坏端点的错误淹没另一个端点的首次报错，而这正是 CH-12 的排障场景；端点基数上限 8。

2. **字段只能经类型化构造器写入**：`ns`、`job_id`、`req16`、`key16`、`ep`、`status`、`s3_request_id`、`timeline`、`seq`、`latency_ms`、`msg`（≤256 字节，控制字符转义）。事件专有的值放在 `kv` 对象里：键名随事件在 `events!` 登记，每事件 ≤12 个（DP-04 的 `load_done` 用 11 个，是目前最多的），值只能是数值、枚举名或 ≤64 字节的标识（实例、桶、地址、文件名）；目录路径、panic 文本等较长内容写入 `msg`。没有“任意键值”入口，凭据、令牌、提示正文无处可写；`key16` 取块散列前 16 位，`req16` 取 vLLM 请求号 SHA-256 的前 16 位。

3. **事件清单**（同时是 `docs/ops-runbook.md` 的索引，EN-25 机检两者一致）：

| 侧 | 事件 |
|---|---|
| 引擎 | `engine_start`、`engine_stop`、`engine_failed`、`lifecycle`、`cpu_features`、`cpu_binding`、`prefault_done`、`tier_layout`、`register_ok`、`register_rejected`、`miss_only_changed`、`fence_changed`、`snapshot_loaded`、`snapshot_failed`、`delta_gap`、`kvcat_unreachable`、`kvcat_recovered`、`breaker_open`、`write_breaker_open`、`probe_failed`、`endpoint_ejected`、`endpoint_recovered`、`load_done`（仅非 `ok` 结局）、`get_failed`、`bw_sample`、`bw_raise`、`store_failed`、`store_truncated`、`report_failed`、`publish_dropped`、`s3_auth_rejected`、`credentials_reloaded`、`verify_failed`、`rdma_degraded`、`numa_bind_failed`、`config_note`、`feature_downgraded`、`unsafe_feature_enabled`、`ffi_contract_broken`、`weights_verdict`、`admission_deny`、`tentative_timeout`、`permits_fallback`、`panic` |
| kvcat | `kvcat_start`、`kvcat_ready`、`ns_loaded`、`ns_load_failed`、`persist_failed`、`fencing_probe`、`lease_acquired`、`lease_suspended`、`lease_lost`、`foreign_write_detected`、`fence_placed`、`fence_superseded`、`takeover_quarantine_end`、`claims_revoked`、`permits_rebalance`、`gc_delete_failed`、`gc_parked`、`evict_start`、`evict_stop`、`reconcile_done`、`meter_failed`、`meter_degraded`、`write_gate_changed`、`usage_mismatch`、`http_request_failed`、`http_request_slow`（>250 ms）、`epoch_bumped`、`admin_action`、`panic` |

   表中只列公共事件，不求穷尽。各分册在“配置、指标、日志”一段定义的事件（如 CP-02 的 `ns_truncated`、CP-10 的 `manifest_commit`、CP-12 的 `delete_batch`），以及 R5.2 之后新增的（SE-04 的 `switch_unreadable`，AV-07、AV-10、AV-12、DP-20 等），一律以原名与原字段登记进 `events!`：它是唯一全集，未登记的名称无法编译。`engine_start` 与 `kvcat_start` 的 `kv` 含 `features_fp`（`features` 规范 JSON 的 SHA-256 前 16 位），`msg` 列出取非默认值的开关。

4. **关联链**：vLLM 请求号 → `req16`＋`job_id`（引擎）→ `s3_request_id`（存储）与 `X-KVS3-Trace`（kvcat）。
   - 传输层增加 `RespMeta { status: u16, request_id: [u8; 64], len: u8 }`，在**响应头解析完成时**写入，早于任何校验，因此“头已到、正文校验失败”也能拿到请求号。R5.1 起默认读路径是 DP-05、DP-06 的 `row_get.rs`，由 `GetFail` 携带它；旧路径 `get_into` 的 `GetIntoOutcome` 同样携带，直到 `read_exec=v1` 删除。每对象多一次头扫描，约 548 次/s，可忽略（推导）。PUT、LIST、DELETE、分片接口的结果增加 `request_id: Option<String>`，仅非 2xx 时填充。
   - 每个读作业用 `OnceLock<FailureNote>` 记下**第一个**失败对象的（键、端点、状态、请求号、耗时），作业收尾时随 `load_done` 一次输出，填入顶层字段 `key16`、`ep`、`status`、`s3_request_id`、`latency_ms`。风暴中每秒仍只有一个作业可完整追溯，其余体现在 `suppressed`；这是有意取舍。
   - `submit_get_packed` 增加可选关键字参数 `req16=""`；对 kvcat 的 claim、publish、release 请求附 `X-KVS3-Trace: {inst16}-{job_id}`，服务端只用于日志。
   - 不向 S3 请求加自定义头：RustFS 的 S3 请求号由服务端生成，不采纳客户端提供的值（`rustfs-1.1.0:rustfs/src/server/layer.rs:1738-1765`），单向记录即足够。
   - `kvs3 logs --req <vLLM 请求号>`：计算 `req16` 并过滤标准输入中的 JSON 行。

5. **凭据刷新的剩余部分**。DP-06 已让 `S3Store` 长寿命化：`set_credentials()` 只替换凭据，连接池不动，刷新单飞且间隔 ≥5 s。还缺重发条件：凭据没变时重发必然还是 403，PUT 会白传一整行；反过来，若只有执行刷新的那个请求才重发，轮换瞬间在途的几十个对象会一起失败。因此按凭据代号判断：

```rust
// 凭据单元 Arc<CredState { creds, gen }> 整体替换，gen 每次加一；签名时从同一份快照读出凭据与代号，不会错配
/// 返回 true 才值得重发一次。
pub(crate) async fn creds_changed_since(inner: &EngineInner, signed_gen: u64) -> bool {
    let s3 = inner.s3();
    let mut checked = inner.creds_check.lock().await;                   // tokio 锁，只在 401/403 路径上取；等待者共享同一次读文件
    if s3.creds_gen() != signed_gen { return true; }                    // 别的请求或定时器已经换过
    if checked.is_some_and(|t: Instant| t.elapsed() < Duration::from_secs(5)) { return false; }
    *checked = Some(Instant::now());
    if !inner.creds_file_changed() { return false; }                    // 按 mtime 与长度判断
    match load_credentials(&inner.cfg) {
        Ok(c) => { s3.set_credentials(c); true }
        Err(_) => false,                                                // 保留旧凭据，记 s3_auth_rejected
    }
}
```

   HEAD 的四个调用点（`crates/kvs3-engine/src/get.rs:563`、`crates/kvs3-engine/src/get.rs:615`、`crates/kvs3-engine/src/put.rs:441`、`crates/kvs3-engine/src/put.rs:978`）与 `read_exec.rs` 的 `get_object` 都改用它，每个对象至多因此重发一次。

6. **Python 侧**：`kvs3.*` 日志器设 `propagate=False`，挂一个调用 `_native.log_event(event, level, msg="", req16="", kv=None)` 的处理器，与 Rust 共用同一队列与限频；事件名与专有字段经 `extra={"event": …, "kv": {…}}` 传入，未登记的键被丢弃（调试构建断言失败）；处理器吞掉自身异常。7 个现有日志点各配独立事件名，避免启动期互相抑制。`tier_layout` 的 `msg` 保持 `tokens_per_chunk=… row_bytes=…` 原文，`configure check` 的正则继续可用。`_native` 不可导入时退回标准错误文本。

7. **防回退**：各 crate 根加 `#![deny(clippy::print_stdout, clippy::print_stderr)]`，仅命令行的帮助与版本输出豁免。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/obs.rs` | 上述类型 | 新增 |
| `crates/kvs3-common/src/s3/{row_get,http1,mod}.rs` | `get_row`、`perform_into`、`read_response`、结果类型、`S3Store` | `RespMeta`、`request_id`、`creds_gen` |
| `crates/kvs3-engine/src/*.rs`（含 R5.1 新增的 `read_exec.rs`、`frontier.rs`） | HEAD 的 55 处打印与其后新增的日志点、完成路径、四处凭据重试 | 改为事件；`FailureNote`；`creds_changed_since`；`log_event`、`req16` |
| `crates/kvs3-mocks3/src/api.rs` | 全部响应 | 附唯一的 `x-amz-request-id`，与错误正文一致 |
| `crates/kvs3-engine/src/kvcat_client.rs` | `raw_bytes_timeout`（第 95–118 行） | 附 `X-KVS3-Trace` |
| `crates/kvs3-kvcat/src/{main,snapshot,gc,reconcile,state,api}.rs` | 57 处打印；路由中间件 | 改为事件；失败与慢请求 |
| `python/kvs3/{vllm_tier,compat}.py`、`python/kvs3/obslog.py` | 日志器 | 处理器与事件名 |
| `python/kvs3/tools/logs.py` | `kvs3 logs` | 新增，登记到 EN-13 建立的 `python/kvs3/tools/cli.py` |

**配置、指标、日志**：`features.log_level`（tier、kvcat；`debug`、`info`、`warn`、`error`，默认 `info`；非法值按 `info` 并告警）。指标 `log_dropped_total`（两侧）。二者以及日志字段 `msg`、`kv`、`summary` 见主文档 §3.7、§3.8。`load_done`、`get_failed` 等事件由 DP-03…DP-06 定义，R5.1 期间以普通文本行输出，本项把它们接入同一通道，名称不变。

**兼容、开关与回滚**：文本日志不保留双写；下游若按旧文本匹配，在升级说明中给出事件对照表。`X-KVS3-Trace` 对旧 kvcat 是未知头，会被忽略。回滚即退二进制。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN22-1 | unit | 8 线程对同一事件共调用 100 万次 | 任意 1 s 内至多一行；非汇总行数加全部 `suppressed` 之和等于 100 万 |
| EN22-2 | unit | 突发 1,000 次后静默；汇总行出现后 100 ms 再来一次；队列被占满时重复一次 | ≤3 s 内出现汇总行；任意 1 s 内至多一行；计数守恒 |
| EN22-3 | loom | `admit` 与 `flush_suppressed` 并发 | 计数不丢不重 |
| EN22-4 | engine（回归） | 标准错误接一个**已写满**且不再读取的管道，1% 对象失败，满载 60 s | 吞吐与接 `/dev/null` 相比差 ≤1%；HEAD 上工作线程停在首次打印处，吞吐趋零（预期），存档 |
| EN22-5 | e2e | 对单个对象的**每次**请求注入 500（用尽 `get_retries`；只注入一次会被 DP-05 重试掩盖，不产生失败） | 按 `job_id` 找到唯一 `load_done`，其 `s3_request_id` 等于服务端为该对象返回过的值 |
| EN22-6 | unit | 渲染全部事件的极值字段 | 合法 JSON、≤3,072 字节；顶层键不超出 §3.8，`kv` 的键等于该事件的登记值 |
| EN22-7 | e2e | 收集全流程日志，检索访问键、密钥、令牌、提示片段 | 0 命中 |
| EN22-8 | engine | 凭据不变，403 风暴 60 s；另在 64 个对象在途时轮换凭据 | 读文件 ≤12 次，每行 PUT 只上传一次；轮换时在途对象全部成功，连接池对象不变 |
| EN22-9 | contract | 用新日志运行 `configure check --runtime-log` | 结果与旧日志一致 |
| EN22-10 | contract | 在 kvcat 内触发 panic 后 `abort()`、触发 `lease_lost` 后退出；标准错误另接一个已写满的管道重复 | 前两种情形末行都是对应事件；管道写满时进程仍在 1 s 内结束 |

**验收标准**：EN22-1…10 通过，即生产路径直接打印为 0、同类错误 ≤1 条/s 并带 `suppressed`、失败加载可由 `job_id` 追到 `s3_request_id`、输出堵塞 60 s 时吞吐不变。

**任务拆分**：① `obs` 与单测（1 日）；② 引擎日志点与 `RespMeta`（1 日）；③ kvcat 日志点与追踪头（0.5 日）；④ 凭据重载、Python 桥接、端到端用例（1 日）。

**风险**：与 DP-03、DP-06 改动同一批函数，须在其合入后进行；1 条/s 的上限会隐藏并发发生的不同根因，指标（按原因分标签）是计数的权威来源，日志只提供样本。

### EN-23 SLO、告警与看板

**目标与关联问题**：RC-49。§5.6 的 6 项 SLO 由现有指标直接算出；每条 P1、P2 告警可被触发、有处置步骤、有演练记录。

**现状**

- 仓库没有任何规则或看板文件；原计划把它们列为交付物（`dev-docs/kvs3-dev-plan.md:119`）。
- 按 HEAD 的指标写规则会得到“恒绿”：kvcat 的三个直方图只保留最近 1,024 个样本并把窗口长度当 `_count` 输出（`crates/kvs3-kvcat/src/state.rs:1034-1040`、`crates/kvs3-kvcat/src/state.rs:1228-1239`），窗口填满后 `rate()` 恒为 0；写量计量读数失败时返回空集，合计为 0（`crates/kvs3-kvcat/src/dwpd.rs:86-101`）。因此本项排在 CP-03、EN-14、AV-05 之后；告警还要用到 `lease_state`（AV-03）、`delete_audit_mismatch_total` 与 `gc_parked_keys`（CP-12）、`log_dropped_total`（EN-22），这三项也是依赖。

**设计**

1. **单一来源**：`deploy/monitoring/slo.toml` 声明目标与表达式，`ci/gen_slo_rules.py` 生成记录规则与告警规则，入库文件与生成结果不一致即判红。参数 `--time-scale N` 只用于演练：把燃烧率窗口与 `for` 缩短 N 倍，SLI 内的 1 分钟速率窗口、抓取周期（5 s）不缩放，规则求值周期设为 1 s。若连 1 分钟窗口一起缩短，60 倍时只剩 1 s，短于抓取周期与 tier 每秒一次的上报（EN-14），速率恒为空，告警永远不会触发。

2. **SLI 定义**

| SLO（§5.6） | 类型 | “坏”的定义（每分钟求值） |
|---|---|---|
| 冷命中 TTFT ≤重算 1.05 倍，≥99% | 事件比 | `cold_hit_requests_total{result="bad"}` ÷ 全部 |
| 引擎可读，≥99.9% | 时间比 | `ready` 不为 1，或全部端点 `endpoint_state` 为 2；只统计该分钟有请求的实例 |
| claim p99 <10 ms，≥99% 的分钟 | 时间比 | `http_request_seconds_bucket{route="/v1/ns/{ns}/claim",le="0.01"}` 占比 <0.99。`route` 是 CP-03 取自 `MatchedPath` 的路由模板（`crates/kvs3-kvcat/src/api.rs:27`），写成 `claim` 不会匹配任何序列，规则恒不触发 |
| 增量滞后 ≤2 s，≥99% 的分钟 | 时间比 | 1 分钟内 `catalog_lag_seconds` 最大值 >2 |
| 月写入量 ≤预算，100% | 预算 | `increase(kvs3_kvcat_write_bytes_total[30d])` 超过 `slo.toml` 的 `write_budget_bytes_30d`，缺省 3.23 PB（20 盘 × 7.68 TB × 1 DWPD × 0.7 × 30 天，推导自 `crates/kvs3-kvcat/src/config.rs:290-295`），其他盘组须改此值；主备各自上报整机写量，逐序列比较，不求和 |
| 本 tier 引起的请求失败，0 | 计数 | `panics_total` 或 `vllm:request_success_total{finished_reason="error"}` 增加 |

   - 第一项需要一个直接的计数器：`load_outcome_total` 无法区分“部分加载但仍划算”与“得不偿失”。由 tier 在请求结束时判定：设冷命中段从第 c 个 token 到第 L 个，实际加载到第 k 个，自首次非 MISS 应答起等待与加载共 t 秒，`T(x, y) = a·(y−x) + b·(y²−x²)`，则 `t + T(k, L) > 1.05 × T(c, L)` 记 `bad`，否则 `good`。起点 c 不可省：GPU 或主层已有长前缀时，从 0 起算会把界限放宽数倍。该指标 `cold_hit_requests_total{result}`（§3.8）由 EN-14 实现，判定式与其第 10 条相同。它按模型系数估算，真机口径由 GW-01 每周校准。
   - `le="0.01"` 恰是 §3.8 的桶边界，不需要插值；没有 claim 流量时比值为 NaN，比较结果为 0，按“好”计。
   - 时间比型先记录 0/1 序列 `kvs3:slo_bad:bool{slo}`，再对窗口取平均。
   - tier 的仪表只在有调度步时更新，空闲实例停在最后一次的值（EN-14），所以取自 tier 仪表的两项都以 `rate(vllm:prompt_tokens_total[1m]) > 0` 为前提；tier 直方图是抽样值，次数一律取 counter。

```yaml
# 生成结果示例：claim 时延
- record: kvs3:slo_bad:bool
  labels: {slo: claim_latency}
  expr: >
    sum by (instance) (rate(kvs3_kvcat_http_request_seconds_bucket{route="/v1/ns/{ns}/claim",le="0.01"}[1m]))
    / sum by (instance) (rate(kvs3_kvcat_http_request_seconds_count{route="/v1/ns/{ns}/claim"}[1m])) < bool 0.99
- alert: Kvs3SloBurnFast
  labels: {severity: P1, slo: claim_latency}
  expr: >
    avg_over_time(kvs3:slo_bad:bool{slo="claim_latency"}[1h]) > 14.4 * 0.01
    and avg_over_time(kvs3:slo_bad:bool{slo="claim_latency"}[5m]) > 14.4 * 0.01
  for: 2m
  annotations: {runbook_url: docs/ops-runbook.md#rb-slo-claim-latency}
```

3. **燃烧率三级**：14.4 倍（1 h 与 5 min）和 6 倍（6 h 与 30 min）为 P1；1 倍（3 d 与 6 h）为 P2。事件比型另要求窗口内 ≥100 个事件，避免低流量误报。写寿命按 6 h 外推到 30 天，超预算 1.2 倍为 P2；请求失败直接 P1。

4. **非 SLO 告警**（每条都有手册锚点与演练注入）

| 告警 | 级别 | 条件 | 演练注入 |
|---|---|---|---|
| `Kvs3NoWriter` | P1 | 某桶没有任何 kvcat 的 `lease_state` 等于 2，持续 30 s。主备全停时该指标的序列一并消失，直接比较得不到结果，须以近一天见过的桶为全集，见表后规则 | 停主、备 |
| `Kvs3MeterBlind` | P1 | 写门因计量失败关闭：`floor(kvs3_kvcat_write_gate / 2) % 4 > 0`（AV-05 的 `METER_USAGE`、`METER_WRITE` 两位） | 3 个 `usage_volumes` 改指不存在的目录 |
| `Kvs3MeterDegraded` | P2 | `meter_failures_total` 5 分钟内增加，持续 2 分钟 | 1 个 `usage_volumes` 改指不存在的目录 |
| `Kvs3DeleteMismatch` | P1 | `delete_audit_mismatch_total` 增加 | 审计模式下注入误判 |
| `Kvs3DiskEmergency` | P1 | `usage_ratio` ≥ `ew` | 模拟用量 |
| `Kvs3VerifyFail` | P1 | `verify_fail_total` 5 分钟内增加：坏行已被拦下，但说明存储或写入方有数据损坏 | CH-08 翻转正文字节 |
| `Kvs3NoneHashMismatch` | P1 | `none_hash_mismatch` 为 1（EN-14 起导出）：各实例的键不相同，互相不命中 | 单实例改 `PYTHONHASHSEED` |
| `Kvs3UnitFailed` | P1 | `node_systemd_unit_state{state="failed"} == 1`，`name` 限 rustfs、kvcat、kvs3-vllm 各单元，持续 1 分钟：以 78 退出的服务不再重启，自身的指标也随之消失，只有监管器看得见（node_exporter 须启用 systemd 收集器） | 写坏配置后重启 |
| `Kvs3InstanceMissOnly` | P1 | 实例 `miss_only` 为 1 达 5 分钟 | 错桶注册 |
| `Kvs3WeightsMismatch`、`Kvs3WeightsUnverified`、`Kvs3WeightsStalled` | P1、P2、P2 | `weights_state` 为 2；为 3 且持续 10 分钟（CS-01）；为 5 且持续 10 分钟：换权重流程停在半途，冷层一直关闭（CS-05，R5.3 起） | 填错指纹；禁止派生子进程；写 `loading` 后不提交 |
| `Kvs3EngineStalled` | P1 | 有运行中请求而 `vllm:generation_tokens_total` 与 `vllm:prompt_tokens_total` 3 分钟不变 | 挂起 EngineCore |
| `Kvs3BreakerOpen`、`Kvs3EndpointEjected` | P2 | 打开或摘除超过 2 分钟 | CH-04、CH-12 |
| `Kvs3ReadRetries` | P2 | `get_retries_total` 的速率超过 GET 对象速率的 1%，持续 10 分钟：重试会掩盖持续性故障（DP-05、DP-06 的风险项） | 按 2% 注入正文停滞 |
| `Kvs3WalLag` | P2 | `wal_unflushed_records` >0 且 60 s 无 `wal_flush_seconds` 计数 | 拒绝元数据桶写入 |
| `Kvs3GcParked`、`Kvs3SnapshotFailing` | P2 | `gc_parked_keys` >0；`snapshot_requests_total` 中 `building` 与 `stale`（均为 503，CP-04）占比 >1% 持续 10 分钟 | 拒绝删除；杀构建 |
| `Kvs3GraceViolation` | P2 | `grace_violation_total` 增加：有读者在对象删除后仍持有旧视图（CS-04） | 停住一个引擎的增量拉取 |
| `Kvs3FencingDegraded`、`Kvs3VersionSkew` | P2 | `fencing_mode` 退化；`build_info` 出现 ≥2 个标识超过 24 h | 关闭条件写；混跑 |
| `Kvs3ConfigDrift`、`Kvs3LogDropped` | P2 | `config_unknown_total`、`config_clamped_total`、`log_dropped_total` 增加 | 未知键；堵塞输出 |

```yaml
- alert: Kvs3NoWriter
  expr: >
    group by (bucket) (last_over_time(kvs3_kvcat_lease_state[1d]))
    unless on (bucket) (kvs3_kvcat_lease_state == 2)
  for: 30s
```

   `Kvs3EngineStalled` 的 3 分钟须大于合法的最长阻塞：启用 RDMA 时 `reset_cache` 最长 121 s（ADR-16）。SE-03、AV-07 合入时按同一格式追加证书到期（14 天为 P2，3 天为 P1）与备机落后（`standby_tail_lag_seconds` >5 s 持续 1 分钟，P2）。

5. **灰度闸门**：`deploy/monitoring/rollout-gates.yml` 把 §6.4 的六条触发条件写成规则，统一标签 `gate="rollback"`；灰度脚本只查询“是否存在该标签的活动告警”，不再人工读图。其中 RSS 条件用 kvcat 自报的 `process_resident_bytes`（CP-03）。

6. **看板**四块：收益（准入率、冷命中比例、`cold_hit_requests_total`、节省的重算秒数）、链路（吞吐、许可、份额、端点状态、对象三段时延）、正确性（校验失败、审计差异、围栏、`ns_load_state`）、健康（持锁、WAL、快照、GC、版本分布）。以 JSON 入库。

7. **`ci/check_monitoring.py`**：从规则与看板提取全部指标名、标签名，以及枚举型标签（`route`、`result`、`phase` 等）的取值，三者都须存在于两侧导出清单（kvcat 由单测导出 `/metrics` 文本；tier 取 `_METRIC_DEFS`（`python/kvs3/metrics.py:24-101`）与 EN-14 的引擎描述表合并后的结果）。规则也用到 vLLM 自身与 node_exporter 的指标，它们不在两侧清单里：前者由 GN-01 在真实 vLLM 0.35.0 上导出，后者手工登记，都写入 `deploy/monitoring/external-metrics.txt`。每条告警的锚点存在，且该小节含“判断、处置、升级”三段。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `deploy/monitoring/{slo.toml,rules.yml,alerts.yml,rollout-gates.yml,prometheus.yml}` | — | 新增（规则由生成器产出） |
| `deploy/monitoring/tests/*.test.yml`、`deploy/monitoring/dashboards/*.json` | — | 新增 |
| `ci/gen_slo_rules.py`、`ci/check_monitoring.py` | — | 新增，挂入 GP-01 |
| `deploy/kvcat/kvcat-admin` | 以服务自身的用户、配置与 S3 凭据执行运维子命令（第 8 节） | 新增 |
| `docs/ops-runbook.md` | 每条告警一节 | 按锚点重组 |
| `tests/drills/alerts/` | 注入与记录脚本 | 新增 |

**配置、指标、日志**：只消费指标；新增需求已在上文列出。

**兼容、开关与回滚**：上线后的前两周全部告警按 P2 处理（只开单）。规则随发布版本化，可单独回退。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN23-1 | contract | `promtool check rules` 与生成器一致性 | 无错；差异 0 |
| EN23-2 | unit | `promtool test rules`：坏比例取阈值上下各 10% | 三级燃烧率均在预期时刻触发与不触发 |
| EN23-3 | unit | 无流量、计数器重置、单个 vLLM 实例消失；主备 kvcat 的序列全部消失 | 前三者不误报；最后一种触发 `Kvs3NoWriter` |
| EN23-4 | contract（回归） | 用 HEAD 的导出清单运行 `check_monitoring.py` | 缺失名称列表非空，存档 |
| EN23-5 | contract | 删除一个手册小节 | 判红 |
| EN23-6 | real | `--time-scale 60` 下分别制造 14.4、6、1 倍燃烧 | 三级各触发一次并自动恢复，记录入 `proof/drills/alerts/` |
| EN23-7 | real | 逐条执行上表的演练注入 | 全部在 `for`＋2 个抓取周期内触发 |

**验收标准**：6 项 SLO 均有非空数值；EN23-1…7 通过；三级燃烧率告警各有一次演练记录（KPI-69）；每条 P1、P2 链接到处置步骤。

**任务拆分**：① `slo.toml`、生成器、单测（1 日）；② 告警、灰度闸门、手册（1 日）；③ 看板与名称机检（1 日）；④ 演练（1 日）。

**风险**：时间缩放演练验证的是逻辑，不验证长窗口的查询开销，30 天窗口用记录规则按日预聚合；阈值初期不准，由两周静默期与每周误报统计调整（目标 <1 次/周）。

## 5. P3 工作项

### SE-04 非 root 运行与沙箱

**目标与关联问题**：RC-96。RustFS、kvcat、vLLM 容器均不以 root 运行；进程被攻破后拿不到主机权限与无关凭据。

**现状**

- 两个服务单元没有 `User=` 与任何沙箱指令（`deploy/kvcat/kvcat.service:7-12`、`deploy/rustfs/rustfs.service:6-10`）；镜像 `USER root` 后不再切换（`deploy/docker/Dockerfile:73`），而基础镜像已自带 UID 2000、GID 0 的 `vllm` 用户（vLLM 0.35.0 `docker/Dockerfile` 第 864 行）。
- 直接降权会撞上五处，其中第 3 处会**静默破坏安全开关**：
  1. 凭据必须恰为 0600 且属主为自己（`python/kvs3/config.py:730-733`、`python/kvs3/config.py:743-746`、`crates/kvs3-engine/src/lib.rs:1835`、`crates/kvs3-engine/src/lib.rs:1856`、`crates/kvs3-kvcat/src/config.rs:416`），root 属主加组可读、K8s Secret 都会被拒。
  2. 写量计量调用 `nvme smart-log`，需要特权（`crates/kvs3-kvcat/src/dwpd.rs:89-91`）。
  3. 停用开关把**任何**读取失败都当成“未停用”（`crates/kvs3-engine/src/flags.rs:14-18`）。root 在 `umask 077` 下创建 `/run/kvs3/disable`，UID 2000 的引擎读不到，L0 停用无效且没有任何提示。
  4. 容器内 NUMA 策略调用需要 `SYS_NICE`（`vllm-0.35.0:docs/configuration/optimization.md:279`）。
  5. 现有 RustFS 数据文件属主是 root。

**设计**

1. **凭据判定**只写一份 Rust 实现，Python 用同一张用例表对照：

```rust
// crates/kvs3-common/src/secret.rs（新代码；与 SE-03 的 Secret、AV-12 的 SecretFile 同文件，先合入者建立）
pub fn check(mode: u32, uid: u32, gid: u32, me: &Ids, systemd_cred: bool) -> Result<(), &'static str> {
    if mode & 0o007 != 0 { return Err("其他用户可访问"); }
    if uid != 0 && uid != me.euid { return Err("属主须为 root 或运行用户"); }
    // systemd 可能以 ACL 授权凭据目录，此时组位显示的是掩码，不代表真实的组权限
    if systemd_cred { return Ok(()); }
    if mode & 0o030 != 0 { return Err("组可写或可执行"); }
    if mode & 0o040 != 0 && !me.in_group(gid) { return Err("组可读，但本进程不在该组"); }
    Ok(())
}
```

   原先合法的 0600 自有文件仍然合法，因此不需要开关。打开时允许符号链接（K8s Secret 就是符号链接），但目标必须是普通文件。AV-12 的 `SecretFile` 每次重读都先过这一判定。

2. **停用开关改为失败即停用**：文件不存在 → 未停用；存在但读不出（权限、IO 错误）→ 读写都停用，并发 `switch_unreadable` 事件。

3. **kvcat 单元**（主备共用本机锁文件目录，故用固定用户而非 `DynamicUser`；用户由 `sysusers.d` 创建）：

```ini
[Service]
User=kvs3-kvcat
Group=kvs3-kvcat
EnvironmentFile=/etc/kvs3/kvcat.env
ExecStart=/usr/local/bin/kvcat --config /etc/kvs3/kvcat.toml
Restart=always
RestartSec=1
RestartPreventExitStatus=78
TimeoutStopSec=90
RuntimeDirectory=kvcat
RuntimeDirectoryPreserve=yes
LimitNOFILE=65536
MemoryHigh=4G
MemoryMax=6G
UMask=0077
NoNewPrivileges=yes
CapabilityBoundingSet=
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectClock=yes
ProtectHostname=yes
ProtectKernelLogs=yes
ProtectKernelModules=yes
ProtectKernelTunables=yes
ProtectControlGroups=yes
ProtectProc=invisible
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
RestrictNamespaces=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes
SystemCallArchitectures=native
SystemCallFilter=@system-service
SystemCallErrorNumber=EPERM
IPAddressDeny=any
IPAddressAllow=localhost 10.10.0.0/16
```

   `EnvironmentFile` 去掉了 HEAD 的前缀 `-`（`deploy/kvcat/kvcat.service:9`），缺文件即启动失败；把 S3 凭据写在 `kvcat.toml` 里的部署须先移入该文件。`RestartSec=1` 取自 AV-03 的接管时延。`TimeoutStopSec=90` 覆盖 v1 关停的最坏路径：全量持久化 30 s（`crates/kvs3-kvcat/src/main.rs:454`）加 epoch 写入 20 s（`crates/kvs3-kvcat/src/main.rs:471`）。热备模板 `kvcat@.service` 由 AV-07 随后建立，沿用同一份沙箱指令，只有配置文件名（`kvcat-%i.toml`）与停机上限（10 s）不同。

   内存上限依据 KPI-26（10M 对象 RSS ≤2.5 GB，恢复峰值 1.2 倍，推导约 3 GB）；`max_objects` 调到 1,000 万以上时按比例上调，否则会被内核杀死。沙箱内 `/sys` 只读可见、挂载点可 `statvfs`，所以用量计量不受影响。

4. **写量计量不再需要特权**：AV-05（R5.2，先于本项）改读 `/sys/dev/block/{主}:{次}/stat`，世界可读，`nvme smart-log` 只留在人工诊断子命令。本项用 SE04-4 证明降权后读数仍非空。

5. **RustFS 单元**：以上游单元为基线（`rustfs-1.1.0:deploy/build/rustfs.service:10-61`），保留 SE-01 的凭据三行，另加 `ProtectSystem=strict`、空能力集、`RestrictNamespaces`、`LockPersonality`、`SystemCallArchitectures=native`、`RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX AF_NETLINK`，以及 `ProtectKernelLogs=yes`、`ProtectHostname=yes`、`ProtectProc=invisible`、`SystemCallFilter=@system-service`、`SystemCallErrorNumber=EPERM`。后五行不能省：按 systemd 255 自带的评分表逐项计算，没有它们时得分 3.3，达不到 ≤3.0；加上后为 1.5，kvcat 单元为 1.4（推导）。`@system-service` 已含 io_uring、`sched_setaffinity`、`set_mempolicy`、`mlock` 等本负载要用的调用。基线中的 `ReadWritePaths` 不沿用，它把 `/etc/default/rustfs` 也列为可写。可写路径逐盘写成 `ReadWritePaths=-/mnt/nvme0/rustfs …`，前缀 `-` 使单盘缺失时服务仍能启动。`Type=notify`（RustFS 会发就绪通知，`rustfs-1.1.0:rustfs/src/server/service_state.rs:180-190`）；上游用的 `notify-reload` 需要 systemd ≥253。RDMA 所需的设备与锁页内存放在独立的 `rdma.conf` drop-in（DP-21），不进入基线。

6. **属主迁移** `deploy/rustfs/migrate-owner.sh`：停服务后每盘一个 `chown -R` 并行执行。1M 对象、10 片纠删，每片 4 个 inode（对象目录、`xl.meta`、数据目录、`part.1`），合计约 4,000 万个、每盘约 200 万（推导），预计分钟级【待实测】；对象数按比例放大。脚本先在一块盘上计时并外推，超过维护窗口则退出。

7. **镜像**：`USER 2000:0`；`/etc/kvs3`、`/var/log/kvs3`、`/run/kvs3-serve`（EN-28）组 0 可写；运行参数 `--user 2000:0 --cap-drop ALL --cap-add SYS_NICE --security-opt no-new-privileges:true --ulimit memlock=-1:-1`。加 `SYS_NICE` 是为了让容器运行时的系统调用过滤放行 NUMA 策略调用，非 root 进程并不因此获得有效能力【待实测】。引擎自身的绑核用 `sched_setaffinity` 作用于本线程（`crates/kvs3-engine/src/numa.rs:91`），不需要特权。

8. **上线方式**：第一周用 `SystemCallLog=~@system-service` 只记录不拦截，确认无命中后再启用过滤。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `crates/kvs3-common/src/secret.rs` | `check`、`read_secret` | 新增 |
| `crates/kvs3-engine/src/lib.rs` | `load_catalog_token`、`load_mac_key`、`load_credentials`（第 1676–1871 行） | 改用 `read_secret` |
| `crates/kvs3-kvcat/src/config.rs` | `read_token_file`（第 408–426 行） | 同上 |
| `python/kvs3/config.py` | 第 723–746 行两个校验函数 | 合并为一个并改规则 |
| `crates/kvs3-engine/src/flags.rs` | `read_switch_file` | 区分 `NotFound` |
| `crates/kvs3-kvcat/src/main.rs` | 全部 `exit(2)` | 改用 1.3 节退出码 |
| `deploy/kvcat/kvcat.service`、`deploy/rustfs/rustfs.service` | `[Service]` | 重写；`kvcat@.service` 由 AV-07 建立时照抄本项的沙箱指令 |
| `deploy/sysusers.d/kvs3.conf`、`deploy/tmpfiles.d/kvs3.conf`、`deploy/rustfs/migrate-owner.sh` | — | 新增 |
| `tests/contract/test_deploy_contract.py` | 第 22–25 行 | `RestartSec` 断言随单元更新 |
| `deploy/docker/Dockerfile`、`deploy/docker/README.md` | `USER`、运行参数 | 设计 7；凭据属主改为 2000:0，模式仍为 0600 |

**配置、指标、日志**：无新配置键；凭据不合规时以 78 退出并给出具体原因。

**兼容、开关与回滚**：每条沙箱指令都可用 `systemctl edit` 的 drop-in 单独撤销；整体回滚为恢复旧单元并把数据属主改回。容器可用 `--user 0:0` 临时退回（凭据属主须同时改为 0），入口脚本打印告警。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| SE04-1 | unit | 属主 {自己、root、他人} × 模式 {0400、0440、0600、0640、0644、0660} × 是否同组 | Rust 与 Python 判定一致，且等于预置真值表 |
| SE04-2 | engine（回归） | 停用文件存在但不可读 | 读写均停用；HEAD 上仍为启用，存档 |
| SE04-3 | contract | `systemd-analyze security --offline=true --threshold=30` 检查两个单元（该参数需要 systemd ≥250，CI 机满足即可） | 通过，即评分 ≤3.0（推导值 1.4 与 1.5，以目标系统实测为准） |
| SE04-4 | real | 在单元内运行 kvcat，执行 LP-01…06 | 全过；用量与写量读数非空；日志无 EPERM |
| SE04-5 | real | 在单元内运行 RustFS，跑 L1 吞吐 10 分钟 | 与旧单元差 ≤1% |
| SE04-6 | real（GPU） | UID 2000 容器内启动、存取、退出 | `numa_bind_failures` 为 0；锁页内存注册成功；退出无残留 |
| SE04-7 | contract | 检查镜像配置 | 用户为 `2000:0`；GN-09 以该用户冒烟 |
| SE04-8 | contract | kvcat 分别遇到坏 TOML、端口占用、存储不可达 5 分钟；对运维子命令重复最后一项 | 退出码 78、75；常驻进程遇存储不可达时不退出，`readyz` 报 `loading` 并在存储恢复后就绪（CP-02 起监听先于加载）；子命令返回 75。只有 78 不被重启 |

**验收标准**：SE04-1…8 通过；三者均非 root；评分 ≤3.0；用量计量、绑核、锁页内存可用。

**任务拆分**：① 凭据判定、停用开关、退出码（1 日）；② 两个单元、评分门禁、审计期（1 日）；③ 镜像、属主迁移、真机验证（1 日）。

**风险**：io_uring 等系统调用若不在过滤集合内会在负载下才暴露，因此 SE04-5 必须在满载下运行；旧版 systemd 缺少部分指令时会忽略并告警，评分以目标系统实测为准。

### EN-25 键布局注册表、IAM 生成与文档模板机检

**目标与关联问题**：RC-41 的结构解法、RC-60。键族、策略、文档三者只有一个来源，任何一侧漂移在 PR 上变红。

**现状**

- 键模板散落：数据行 `crates/kvs3-common/src/key.rs:138-148`，段 `crates/kvs3-common/src/key.rs:281-322`，元数据 `crates/kvs3-kvcat/src/snapshot.rs:17-55`；引擎又各自拼了一遍快照键与描述符键（`crates/kvs3-engine/src/lib.rs:1774-1777`、`crates/kvs3-engine/src/lib.rs:1960`）。
- 文档漂移（实测检索）：4 份文档 6 处仍写单对象 `wal-latest.zst`（如 `docs/ops-runbook.md:77`）；`docs/migration-r3.md:12-14` 描述的元数据布局代码没有实现；`docs/config-reference.md:392` 列出 4 个无人读取的变量；`docs/install-deploy.md:350` 等引用不存在的脚本。
- 模板只被断言“键存在”（`tests/contract/test_deploy_contract.py:36-59`），从未经过真实解析器；kvcat 模板监听回环（`deploy/kvcat/kvcat.toml:5`），vLLM 模板却指向跨主机地址（`deploy/vllm/llama31-70b.json:34`）。

**设计**

1. **注册表** `ci/keyspace.toml`，内容即 §3.1 加端口表：

```toml
schema = 1
[bucket]
data = "kv-*"                 # 数据桶与 temp 桶；iam-init.sh 替换为具体桶名
meta = "kvcat-meta"

[[family]]
id = "row"
bucket = "data"
pattern = "kv/{ns16}/{h0h1}/{h2h3}/{hash64}-g{group}.kv"
grant = "kv/*"                # 授权用通配；生成器校验它覆盖 pattern
ctor = "kvs3_common::key::object_key"
engine = ["Get", "Put"]
kvcat = ["Get", "Delete"]
since = "R5.0"

[[family]]
id = "lease"
bucket = "meta"
pattern = "kvcat-meta/{bucket}/LEASE"
grant = "kvcat-meta/*/LEASE"
ctor = "kvs3_kvcat::lease::lease_key"
engine = []
kvcat = ["Get", "Put"]
since = "R5.2"

[ports]
rustfs_s3 = 9000
kvcat = 7070
kvcat_admin = 7071
```

   §3.1 的每一行登记为一族，包括 `kvcat-meta/{bucket}/` 之下的 `RULES`（`since` 为 R5.3）、`_probe/{nonce16}` 与 `v1-frozen/{ns16}/*`（均为 R5.2）；尚未合入的族先登记，由 `since` 控制何时进入策略。

2. **生成器 `ci/gen_iam.py --release R5.x`**：
   - 取 `since ≤ 目标发布` 的键族，按（账号、桶、动作集合）合并为 Allow 语句，Sid 与次序确定，输出逐字节稳定。
   - **自检并自动补 Deny**：对每个键族取 3 个样例键，用求值器计算两账号 × 5 个动作（Get、Put、Delete、List、Abort）的结果，与登记值比较。“允许而未登记”说明通配重叠（LEASE、RULES 即此情形），为该族追加 Deny 后重算；仍不一致则报错。求值器语义与 RustFS 相同：`*` 跨 `/`，先判 Deny。
   - 规模约 16 族 × 5 × 2 ＝ 160 格（推导），毫秒级。
   - 同时输出 `tests/iam/matrix.json`，供 EN-12 的 mocks3、EN-09 的 LP-08 与单测共用。
3. **代码与注册表对齐**：引擎与 kvcat 的所有键一律经构造函数产生。`kvs3-common` 与 `kvs3-kvcat` 各有一个测试以 `include_str!` 读取注册表，用真实构造函数生成样例键并与 `pattern` 匹配；登记了 `ctor` 而测试没有对应项即失败。另有字面量检查：非测试代码中出现以族前缀开头的字符串且不在构造模块内即判红。
4. **自描述输出**：`kvcat --describe` 与 `python -m kvs3.tools.describe` 打印 JSON：配置键与默认值、指标名与标签、日志事件（EN-22 合入后才有内容）、退出码。EN-23 的名称检查也用它。
5. **扩充 `ci/check_docs.py`**：EN-01 的版本只查相对链接与 `path:line`，此处增加下表各类的双向比较，范围为 `docs/`、`deploy/**/README.md`、`README.md`：

| 类别 | 识别方式 | 事实来源 | 反向要求 |
|---|---|---|---|
| 仓库路径与脚本 | 反引号或代码块内、以仓库顶层目录开头的路径 | 文件存在 | — |
| 对象键 | 以任一族前缀开头 | 注册表 `pattern` | 每族在 `docs/protocol.md` 出现一次 |
| 环境变量 | `KVS3_*`、`RUSTFS_*` | 代码读取点；RustFS 侧取自其 1.1.0 常量导出表 | `KVS3_*` 全部有说明 |
| 配置键 | `docs/config-reference.md` 表格首列 | `describe` 输出 | 全部有说明且默认值一致 |
| 端口 | 冒号后 4–5 位数字 | `[ports]` | — |
| 指标与事件 | 名称前缀 | `describe` 输出 | 事件全部在手册出现 |

   豁免写在 `ci/docs_allow.toml`，每条必须有理由与到期日。
6. **模板走真实解析器**：`deploy/vllm/*.json` 逐个经 `TierConfig.parse` 与 lint；`kvcat.toml` 经 `Config::from_toml_str` 与 `validate`（`include_str!`）。跨文件检查：vLLM 模板的 `catalog_url` 主机非回环时，配对的 kvcat 模板不得监听回环；桶名、元数据桶、端口一致。模板改为“单机”“跨主机”两套成对提供。
7. **文档修订**：删除中继与不存在脚本的内容，启停步骤留给 EN-28 随其服务单元改写；键布局表由注册表生成并以标记包裹。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `ci/keyspace.toml`、`ci/gen_iam.py`、`ci/docs_allow.toml` | — | 新增，挂入 GP-01、GP-04 |
| `ci/check_docs.py` | 六类比较 | 扩充 EN-01 的版本 |
| `tests/contract/test_deploy_contract.py` | 第 13–19 行 | 单机模板断言监听回环，跨主机模板断言监听具体地址 |
| `deploy/iam/*.json`、`tests/iam/matrix.json` | — | 改为生成物 |
| `crates/kvs3-common/src/key.rs` | 新增 `snap_key`、`descriptor_key`、`probe_key` | 引擎与 kvcat 共用，删除重复拼接 |
| `crates/kvs3-common/tests/keyspace.rs`、`crates/kvs3-kvcat/tests/keyspace.rs` | — | 新增 |
| `crates/kvs3-kvcat/src/main.rs`、`python/kvs3/tools/describe.py` | `--describe` | 新增 |
| `docs/*.md`、`deploy/README.md`、`deploy/{kvcat,vllm}/` | — | 修订；成对模板 |

**配置、指标、日志**：无运行时变化。

**兼容、开关与回滚**：生成结果首次入库时必须与 SE-01 的手写策略语义等价（同一矩阵逐格相同），因此可随时退回手写版本。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN25-1 | contract | 手工改动生成的 JSON 一个字符 | GP-04 判红 |
| EN25-2 | unit | 注册表新增一个与 `kvcat-meta/*` 重叠的只读族 | 自动生成 Deny，全部格仍正确 |
| EN25-3 | unit | `grant` 不覆盖 `pattern`；`ctor` 无对应测试项 | 均报错 |
| EN25-4 | contract | 在引擎中新增一处手拼键 | 字面量检查判红 |
| EN25-5 | contract（回归） | 对 HEAD 文档运行 `check_docs.py` | 至少报出上文 4 类漂移，存档 |
| EN25-6 | contract | 逐个加载模板并做跨文件检查 | HEAD 的回环监听冲突被报出；修订后 0 错误 |
| EN25-7 | real | GN-02 改用生成策略 | LP-01…10 全过 |

**验收标准**：EN25-1…7 通过；策略可由注册表逐字节重生成；键名、端口、脚本、配置键、指标、事件的差集为 0（KPI-62 的策略来源）。

**任务拆分**：① 注册表、生成器、自检（1 日）；② 构造函数收敛与 Rust 对齐测试（1 日）；③ 自描述与文档检查（1 日）；④ 文档与模板修订（0.5 日）。

**风险**：文档检查误报会引起抵触，首周只报告；识别规则保持保守，宁可漏报散文中的描述。

### EN-28 受监管的 vLLM 部署

**目标与关联问题**：RC-51。vLLM 退出后自动、可靠地重新拉起；停机不丢收尾工作；存活与就绪可分别探测；日志可回看。

**现状**

- 容器 1 号进程是 `hold`（`deploy/docker/Dockerfile:123`），vLLM 由 `docker exec -d` 启动（`deploy/docker/README.md:122`），退出后无人拉起；日志每次启动清空，并经 `tee` 落盘（`deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:46-47`）。
- **默认停机等于强杀**：vLLM 收到 SIGTERM 后以 `shutdown_timeout`（默认 0）关闭引擎客户端（`vllm-0.35.0:vllm/entrypoints/launchers/launcher.py:269-284`）；除非**显式**设置 `VLLM_WORKER_SHUTDOWN_TIMEOUT_SECONDS`，进程管理器拿到的宽限就是 0（`vllm-0.35.0:vllm/v1/engine/utils.py:66-73`），于是发出 SIGTERM 后立即杀掉整棵进程树（`vllm-0.35.0:vllm/v1/utils.py:747-771`）。tier 的 `shutdown` 根本没有机会运行：claim 不释放，待发布队列丢失。
- **共享内存泄漏使自动重启失效**：主层文件名含 `engine_id`，缺省为每次启动新生成的 UUID（`vllm-0.35.0:vllm/config/kv_transfer.py:132-133`、`vllm-0.35.0:vllm/v1/kv_offload/cpu/shared_offload_region.py:182-184`）；tiering 创建该区域时不带 barrier（`vllm-0.35.0:vllm/v1/kv_offload/tiering/spec.py:421-429`），文件要到正常关闭时才删除。文档要求 `--ipc=host`（`deploy/docker/README.md:73`），所以每次强杀都会在宿主机留下 480 GiB（`deploy/vllm/llama31-70b.json:7`），下一次启动在空间检查处失败（`vllm-0.35.0:vllm/distributed/device_communicators/shm_broadcast.py:263-272`）。只加 `Restart=always` 会得到无限重启循环。
- **固定引擎号会换来另一种危险**：`SharedOffloadRegion` 遇到已存在的同名文件不报错，而是当作同伴创建的文件直接加入（`vllm-0.35.0:vllm/v1/kv_offload/cpu/shared_offload_region.py:212-217`），也不再做空间检查。若旧进程尚未退尽，新旧两个实例会共用同一块主层内存并互相改写，读出错误的 KV；若旧进程已死，新实例因不是创建者而不会在退出时删除文件。所以固定引擎号必须与独占锁、占用检查、清理一起使用，缺一不可。
- `/health` 只在 EngineCore 已死时返回 503（`vllm-0.35.0:vllm/entrypoints/serve/instrumentator/health.py:24-35`），发现不了卡死。
- 容器启动参数没有挂载 `/run/kvs3`（`deploy/docker/README.md:72-79`），§6.3 的 L0 开关对容器内引擎无效。
- 引擎关闭时只冲刷一批（≤500 条释放）、最多 1 s（`crates/kvs3-engine/src/lib.rs:2988`、`crates/kvs3-engine/src/lib.rs:4336-4339`）。

**设计**

1. **`kvs3 serve` 作为前台入口**，准备完毕后 `exec vllm`：

```python
# python/kvs3/tools/serve.py（新代码，取代镜像内的 kvs3-serve 脚本）
def sweep_stale_shm(eid: str, shm: str = "/dev/shm") -> int:
    """删除本引擎号上一次运行遗留的主层文件。引擎号由本服务单元独占，匹配必须精确。"""
    pat = re.compile(rf"vllm_offload_{re.escape(eid)}(?:_dp\d+)?\.mmap(?:\.\d+)?")
    freed = 0
    for name in os.listdir(shm):
        if not pat.fullmatch(name):
            continue
        path = os.path.join(shm, name)
        if holders := pids_mapping(path):        # 扫描 /proc/*/maps；同一 PID 命名空间内有效
            raise Busy(path, holders)
        freed += os.stat(path).st_blocks * 512
        os.unlink(path)
    return freed

def main(argv: list[str]) -> int:
    eid = os.environ.get("KVS3_ENGINE_ID", "")
    if not re.fullmatch(r"[A-Za-z0-9._-]{1,64}", eid):
        return fail(78, "KVS3_ENGINE_ID 未设置或非法")
    try:                                         # 次序不能变：先独占引擎号，再查占用，最后删除
        lock = os.open(f"/dev/shm/kvs3-{eid}.lock", os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        freed = sweep_stale_shm(eid)
    except (BlockingIOError, Busy) as exc:
        return fail(75, f"上一实例尚未退尽：{exc}")
    except PermissionError as exc:               # 曾以 root 运行过：/dev/shm 带粘滞位，本用户删不掉
        return fail(78, f"残留文件属于其他用户，请以 root 执行 shm-sweep.sh {eid}：{exc}")
    os.set_inheritable(lock, True)               # exec 之后由 vLLM 主进程继续持有
    cfg = load_and_lint()                        # 失败返回 78
    cfg["engine_id"] = eid                       # vLLM 的公开字段，固定后共享内存文件名稳定
    set_default_instance_id(cfg, eid)            # 未显式配置 instance_id 时填入引擎号
    os.environ.setdefault("VLLM_WORKER_SHUTDOWN_TIMEOUT_SECONDS", "150")
    write_state(pid=os.getpid(), port=parse_port(argv), engine_id=eid, freed=freed)
    os.execvp("vllm", ["vllm", "serve", *with_defaults(argv, cfg)])
```

   清理放在进程内而不是只放在 `ExecStartPre`：K8s 同一 Pod 内容器重启时，内存型卷同样不会清空。首次切换时，旧的随机名残留文件只列出不删除，由运维确认。

2. **systemd 模板单元** `deploy/vllm/kvs3-vllm@.service`：

```ini
[Unit]
Wants=network-online.target
After=network-online.target docker.service
Requires=docker.service
StartLimitIntervalSec=0

[Service]
EnvironmentFile=/etc/kvs3/vllm/%i.env
ExecStartPre=-/usr/bin/docker rm -f kvs3-%i
ExecStart=/usr/bin/docker run --rm --init --attach stdout --name kvs3-%i \
  --user 2000:0 --cap-drop ALL --cap-add SYS_NICE --security-opt no-new-privileges:true \
  --gpus ${KVS3_GPUS} --network host --ipc host \
  --ulimit memlock=-1:-1 --ulimit nofile=1048576:1048576 \
  --tmpfs /run/kvs3-serve:uid=2000,gid=0,mode=0750 -v /run/kvs3:/run/kvs3:ro \
  -v /srv/models:/models:ro -v /srv/kvs3/%i/etc:/etc/kvs3:ro -v /srv/kvs3/%i/cache:/home/vllm/.cache \
  --log-driver journald --log-opt tag=kvs3-%i --log-opt mode=non-blocking --log-opt max-buffer-size=8m \
  -e KVS3_ENGINE_ID=%H-%i ${KVS3_IMAGE} kvs3 serve $KVS3_ARGS
ExecStop=/usr/local/lib/kvs3/vllm-stop.sh %i
StandardOutput=null
StandardError=journal
Restart=always
RestartSec=2
RestartPreventExitStatus=78
KillMode=mixed
TimeoutStartSec=infinity
TimeoutStopSec=240

[Install]
WantedBy=multi-user.target
```

   - `Restart=always` 而非 `on-failure`：EngineCore 死亡后 API 进程由看门狗置退出标志并**正常**返回（`vllm-0.35.0:vllm/entrypoints/launchers/launcher.py:323-345`），退出码可能是 0。主进程以 0 自行退出时 systemd 仍会执行 `ExecStop`（已核对 systemd 源码 `service_enter_running`），所以 `vllm-stop.sh` 发现容器已不在时须立即以 0 返回，否则重启会被排空等待推迟 60 s。
   - 容器日志由 journald 驱动直接收取，客户端不能再输出一份：除了重复，客户端输出受阻时还可能反压到容器（推导）。只附着标准输出并丢弃它，标准错误留给 docker 客户端自己的报错（镜像缺失、参数错误）；两者都丢弃时，启动失败只剩一个 125。
   - 引擎号带主机名：它同时是实例身份，只用 `%i` 会让两台主机的同名实例互相冒充。`serve` 把它写入 `instance_id`，因为 AV-09 的默认前缀取自 systemd 单元名，容器内看不到；DP>1 时的 `-{dp}` 后缀由 AV-09 追加。
   - `--init` 使 1 号进程回收孤儿，并只把 SIGTERM 转给 vLLM 主进程。裸机形态须同样使用 `KillMode=mixed`，否则 SIGTERM 会同时到达各 GPU 工作进程，它们先退出会使 EngineCore 的收尾失败。

3. **停机次序与预算**

| 步骤 | 上限 | 依据 |
|---|---:|---|
| `kvs3 drain`：就绪置否，等待运行中与排队请求归零 | 60 s | 上游摘流量 |
| SIGTERM → vLLM 中止剩余请求 → EngineCore 收尾 | 150 s | 请求中止后，EngineCore 要等全部写作业与延迟释放结束才进入收尾（`vllm-0.35.0:vllm/v1/core/sched/scheduler.py:3475-3491`、`python/kvs3/vllm_tier.py:679-681`）。写作业截止期至多 120 s（DP-14），RDMA 应答与隔离至多 121 s（ADR-16），二者并行；余下约 29 s 供工作进程退出、发布冲刷 5 s 与解除映射 |
| `docker stop` 宽限 | 170 s | 上一行加 20 s |
| `TimeoutStopSec` | 240 s | 60＋170＋10 |

   不使用 `--shutdown-timeout`：它为正数时同一截止期既管请求排空也管资源释放（`vllm-0.35.0:vllm/v1/engine/utils.py:66-73`），请求排空用尽时间后收尾仍会被强杀。引擎侧的循环冲刷（直到发布与释放队列都为空或满 5 s）与“只等在途对象、不等作业剩余对象”由 AV-06 的 `close` 实现，本项只以 EN28-4 验证。

4. **三种探测**，状态文件在 `/run/kvs3-serve/`：

| 命令 | 返回 0 的条件 | 用途 |
|---|---|---|
| `kvs3 probe live` | 进程存在，且满足其一：端口尚未监听而启动未超上限（默认 1,800 s）；`/health` 为 200 且深度探测没有持续超时 ≥180 s | 看门狗、livenessProbe、镜像 HEALTHCHECK |
| `kvs3 probe ready` | `/health` 为 200，本次启动已通过一次 `/health_generate`，且不在排空中 | 是否接流量 |
| `kvs3 probe tier` | 冷层 `ready` 为 1 且 `miss_only` 为 0 | **只供监控**；冷层失效只退化为重算，不得因此摘掉实例 |

   深度探测是 `/health_generate?timeout_s=20`：空闲时跑一次前向，忙时由 EngineCore 直接应答（`vllm-0.35.0:vllm/v1/engine/core.py:1832-1842`），卡死时得到 `probe_timeout`。`live` 有三个调用方，周期各不相同，所以**发起频率与判死都不按调用次数计**：状态文件加锁记录上次发起时刻与首次超时时刻，距上次不足 60 s 的调用直接复用结论；自首次 `probe_timeout` 起 ≥180 s 没有任何其他结果才判死，睡眠、忙碌、成功都会清零。180 s 大于合法的最长阻塞 121 s。若按“连续 3 次”计，看门狗与 HEALTHCHECK 各以 60 s 周期调用时约 100 s 就会凑满（模型核对），误杀正在等 RDMA 隔离的实例。
   返回码：0 表示条件成立；**10 表示确认不成立**；其他值一律表示无法判断，状态文件不存在（`hold` 容器、`serve` 尚未写入）也属此类。不能用 1 表示不成立：Python 未捕获异常、模块导入失败的退出码就是 1，探测脚本自身出错会杀掉健康的实例。旧镜像不认识 `probe` 而返回 2（`deploy/docker/rootfs/usr/local/bin/kvs3:167-168`），回退后同样不会被误杀。`kvs3-vllm-live@.timer` 每 60 s 执行一次 `probe live`，只在返回 10 时 `docker kill`，由主单元负责重启，其余非零值只记日志。livenessProbe 与 HEALTHCHECK 把任何非零值都当失败，须写成 `sh -c 'kvs3 probe live; [ $? -ne 10 ]'`；`ready` 直接使用，无法判断时按未就绪处理。

5. **日志**：只写标准输出与标准错误，删除 `tee`。journald 驱动负责跨重启保留与轮转（`SystemMaxUse=20G`、`Storage=persistent`）；`mode=non-blocking` 使日志管道停滞时丢日志而不是阻塞调度线程，这同时覆盖 vLLM 自身的日志。`configure check` 从标准输入读，且只能取**当前容器**的日志：`journalctl CONTAINER_ID_FULL="$(docker inspect -f '{{.Id}}' kvs3-a)" -o cat | docker exec -i kvs3-a kvs3 configure check --runtime-log /dev/stdin …`。日志改为跨重启保留后，按标签取会混入以前几次启动的记录，同一字段出现两个不同值即报错（`python/kvs3/tools/configure.py:251-256`）。

6. **Kubernetes 清单** `deploy/vllm/k8s/`：StatefulSet（引擎号取 Pod 名）、`terminationGracePeriodSeconds: 240`、preStop 执行 `kvs3 drain`、三类探针按第 4 条的写法调用、`emptyDir` 内存卷作 `/dev/shm`、`runAsUser: 2000`、`fsGroup: 0`、Secret 模式 0440。清单只支持 R5.3 及以后的镜像（更早的镜像不接受 0440），所以 K8s 部署在 R5.4 之前没有上一发布可退，只能使用 L0 与 L1。

7. **`hold` 保留**为显式调试模式，不再是默认命令；默认命令改为 `serve`。`hold` 启动时在 `/run/kvs3-serve/` 写入标记，其后经 `docker exec` 启动的 `serve` 据此进入兼容分支：没有 `KVS3_ENGINE_ID` 时只告警并沿用随机引擎号、不做清理；输出另外追加到 `KVS3_VLLM_LOG`，因为 `docker exec -d` 会丢弃标准输出，而 `kvs3 check` 仍从该文件取运行日志（`deploy/docker/rootfs/usr/local/bin/kvs3:88`）。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `python/kvs3/tools/serve.py`、`python/kvs3/tools/probe.py` | 上述函数；`drain` | 新增；子命令登记到 EN-13 建立的 `python/kvs3/tools/cli.py` |
| `deploy/docker/rootfs/usr/local/bin/kvs3`、`deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve` | 子命令；`_cmd_check` 的端口与日志来源（第 56–100 行） | 转调新模块；端口改读 `/run/kvs3-serve/`；旧脚本删除 |
| `deploy/docker/Dockerfile` | `CMD`、`HEALTHCHECK` | `CMD ["serve"]`；探测命令 |
| `deploy/vllm/kvs3-vllm@.service`、`deploy/vllm/kvs3-vllm-live@.{service,timer}`、`deploy/vllm/vllm-stop.sh`、`deploy/vllm/journald-kvs3.conf`、`deploy/vllm/k8s/` | — | 新增 |
| `deploy/vllm/pre-r5.3.conf`、`deploy/vllm/shm-sweep.sh` | 旧镜像兼容 | 新增；R5.5 删除 |
| `deploy/docker/README.md`、`docs/install-deploy.md` | 启停与升级 | 改用服务单元 |

**配置、指标、日志**：部署变量 `KVS3_ENGINE_ID`、`KVS3_IMAGE`、`KVS3_GPUS`、`KVS3_ARGS`，只由部署脚本读取。

**兼容、开关与回滚**：旧的 `docker exec` 流程以 `hold` 继续可用一个发布周期（设计 7 的兼容分支）。

退回 R5.2 及更早的镜像时不能只换摘要：旧的 `kvs3-serve` 要写 `/run/kvs3/vllm.port` 和日志文件（`deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:42-48`），在只读挂载与非 root 下必然失败，服务会无限重启。随包提供 drop-in，绕开旧脚本直接启动 vLLM：

```ini
# kvs3-vllm@<实例>.service.d/pre-r5.3.conf
[Service]
ExecStartPre=/usr/local/lib/kvs3/shm-sweep.sh %H-%i
ExecStart=
ExecStart=/usr/bin/docker run --rm --init --attach stdout --name kvs3-%i …与主单元相同… \
  -e VLLM_WORKER_SHUTDOWN_TIMEOUT_SECONDS=150 ${KVS3_IMAGE} \
  bash -c 'exec vllm serve --kv-transfer-config "$$(cat /etc/kvs3/vllm-config.json)" \
    --enable-prefix-caching --prefix-caching-hash-algo sha256_cbor "$$@"' -- $KVS3_ARGS
```

`vllm-config.json` 须预先写入 `engine_id`，取值与 `KVS3_ENGINE_ID` 相同：旧镜像据此命名共享内存文件与实例身份（`python/kvs3/compat.py:193-202`）。`shm-sweep.sh` 在宿主机上执行与 `sweep_stale_shm` 相同的清理（含占用检查）；`--ipc host` 下两者看到的是同一个 `/dev/shm`。旧镜像也没有 `kvs3 drain`，停机脚本忽略该步的失败，直接进入 `docker stop`。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN28-1 | real（GPU） | 有流量时 kill -9 EngineCore | ≤10 s 开始重启（探测 ≤1 s、看门狗 ≤5 s、容器拆除约 1 s、`RestartSec` 2 s，推导 ≤9 s）；恢复后可服务。容器拆除要等各 GPU 工作进程解除 480 GiB 锁页区域的映射，1 s 是估计【待实测】，实测 >2 s 时把 `RestartSec` 降到 1 |
| EN28-2 | e2e | 用模拟 vLLM 进程树的桩每晚重复上例 | 同上 |
| EN28-3 | real（回归） | kill -9 整个容器后自动重启；另以 HEAD 流程（随机引擎号、无清理）重复；再对同一引擎号并行启动第二个实例 | 残留文件被清理，`/dev/shm` 可用空间恢复；HEAD 流程在空间检查处失败，存档；第二个实例以 75 退出，不加入前者的共享内存 |
| EN28-4 | real | 持续写入时 `systemctl stop` | ≤240 s 完成；≤5 s 内该实例 claim 数为 0；无共享内存残留；已上传的行全部已发布 |
| EN28-5 | unit | 对假服务器构造：未监听、503、超时 121 s 后恢复、超时 ≥180 s、睡眠、排空、冷层不可用；三个调用方各以 10 s 周期并发调用；探测内部抛异常 | 三个探测的返回值等于真值表；121 s 的阻塞在任何调用频率下都不判死；异常不返回 10 |
| EN28-6 | real | 宿主机创建 `/run/kvs3/disable` | ≤10 s 内容器内引擎停读停写 |
| EN28-7 | real | 停住 journald 60 s | 调度步 p99 不变；恢复后可查到上一次启动的日志 |
| EN28-8 | contract | 坏配置启动；镜像名写错 | 前者退出 78 且不重启；后者的 docker 报错可在 `journalctl -u kvs3-vllm@<实例>` 看到；K8s 清单通过结构校验 |
| EN28-9 | real（GPU） | 装上 `pre-r5.3.conf`，换 R5.2 镜像启动，再 kill -9 一次 | 两次都能启动并存取；残留文件被清理；实例身份不变。不装 drop-in 时无限重启，存档 |

**验收标准**：EN28-1…9 通过，即 ≤10 s 开始重启、存活与就绪可分别探测、日志轮转且跨重启保留、优雅停机后无未释放 claim。

**任务拆分**：① `serve`、残留清理、探测（1 日）；② 单元、停机脚本、看门狗、日志（1 日）；③ K8s 清单、旧流程兼容分支、文档（1 日）；④ GPU 机验证（1 日）。

**风险**：`VLLM_WORKER_SHUTDOWN_TIMEOUT_SECONDS` 同时是 EngineCore 等待 GPU 工作进程退出的上限，且先于 tier 收尾执行（`vllm-0.35.0:vllm/v1/engine/core.py:917-919`、`vllm-0.35.0:vllm/v1/executor/multiproc_executor.py:619-621`）；某个工作进程挂死会占满全部 150 s，本次收尾落空，遗留的 claim 由失联撤销兜底（≤5 s，DP-11）。GPU 显存回收可能晚于重启，表现为首次启动失败后再次重试成功；数据并行时其余 rank 也要收尾，重启起点会推迟到最慢的 rank，10 s 的口径只适用于单 rank 实例。

## 6. P4 工作项

### EN-30 版本治理、可复现构建与签名发布

**目标与关联问题**：RC-54、RC-55。发布物可独立复建、可由第三方验证来源；错误来源的制品进不了镜像。

**现状**

- 声明 Apache-2.0（`Cargo.toml:13`）却没有许可证正文、第三方声明与变更日志；`pyproject.toml:5-9` 没有许可证字段。
- `--prebuilt` 取通配到的最后一个 wheel（`deploy/docker/build-image.sh:131-133`）和 `target/release` 下现成的二进制（`deploy/docker/build-image.sh:135-136`），不核对来源，清单仍写同一 `rust_version`（`deploy/docker/build-image.sh:229`）。
- 不可复现的来源：墙钟时间写入清单（`deploy/docker/build-image.sh:224`）、工具经网络取最新版、归档内时间戳与文件次序不受控。

**设计**

1. **版本流程**：改 `Cargo.toml` 的版本与 `CHANGELOG.md` 单独成 PR；合入后打带注释的 tag `v0.5.x`，由 tag 触发发布，tag 不移动。补丁版本从 `release/0.5` 分支出。变更日志每版必填六节：默认值翻转、新开关、格式与协议变化、升级次序、可回退到的最低版本、已知问题。
2. **可复现控制**

| 不确定来源 | 处理 |
|---|---|
| 时间 | `SOURCE_DATE_EPOCH` 取提交时间；清单不写墙钟 |
| 路径 | 在容器内固定 `/src` 与 `/opt/cargo`，另加 `--remap-path-prefix`；C 与汇编依赖（zstd、blake3 等）经 `CFLAGS=-ffile-prefix-map=…` 处理，前者管不到它们 |
| 工具链 | 构建镜像按摘要、Rust 按 `rust-toolchain.toml`、maturin 按带哈希约束 |
| 依赖 | `--locked`；发布任务先 `cargo fetch --locked` 再离线构建 |
| 归档 | `ci/normalize_wheel.py` 重写 wheel：条目排序、固定时间戳与权限、重算 `RECORD`；在构建镜像内执行，保证压缩库版本相同 |
| 并行 | 发布配置已是单代码生成单元（`Cargo.toml:41-44`），不改 |

```python
# ci/normalize_wheel.py（核心逻辑）
def normalize(src, dst, epoch):
    stamp = time.gmtime(max(epoch, 315532800))[:6]                 # ZIP 时间戳下限 1980-01-01
    with zipfile.ZipFile(src) as zi:
        files = {i.filename: zi.read(i) for i in zi.infolist() if not i.is_dir()}
    rec = next(n for n in files if n.endswith(".dist-info/RECORD"))
    rows = [f"{n},sha256={b64url_nopad(sha256(d))},{len(d)}" for n, d in sorted(files.items()) if n != rec]
    files[rec] = ("\n".join([*rows, f"{rec},,"]) + "\n").encode()
    names = sorted(files, key=lambda n: (".dist-info/" in n, n))   # dist-info 按规范放在末尾
    with zipfile.ZipFile(dst, "w") as zo:
        for n in names:
            info = zipfile.ZipInfo(n, stamp)
            info.external_attr = (0o100755 if n.endswith(".so") else 0o100644) << 16
            zo.writestr(info, files[n], zipfile.ZIP_DEFLATED, 6)
```

3. **发布工作流 `release.yml`**

| 任务 | 内容 | 失败即停的条件 |
|---|---|---|
| preflight | tag 等于 workspace 版本；提交在主线或发布分支；变更日志六节齐全；GP-03 制品的 build id 等于 tag 提交。GA tag 另须 `ci/ga_report.py` 核对 GR-01、GR-02、GR-04 的证据：该脚本由 EN-32 交付并接入，在此之前 GA tag 一律失败，`-rc` tag 不受影响 | 任一不符；证据缺失、过期，或 build id 与 tag 提交不同 |
| build（a、b） | 两台不同 runner，无缓存，运行 `build-artifacts.sh` | 任一失败 |
| compare | 两份 `SHA256SUMS` 逐字节比较，并与 GR-01 所测制品比较 | 任一不同，上传差异报告 |
| image | 用 a 的制品执行 GN-09 全套，记录镜像摘要 | 断言或扫描失败 |
| attest | 签名、来源证明、SBOM 证明；**只有本任务**持有身份令牌权限 | — |
| publish | 需人工批准的环境；上传全部附件并逐个回读哈希，最后才公开 | 回读不符 |

4. **签名与证明**：以 cosign 无密钥方式对 `SHA256SUMS` 与镜像摘要签名，身份是本仓库 `release.yml` 在 tag 上的运行；来源证明为 SLSA v1；SBOM 由 EN-15 产出并以证明形式附到同一摘要（做法与 RustFS 主干一致，引用 `reference/INDUSTRY_REFERENCE.md` G2）。私有仓库能否使用平台托管的证明【待核实】，不能时改用 cosign 对同一份谓词签名。签名服务不可用时推迟发布，不跳过。
5. **发布物**：wheel、kvcat、`SHA256SUMS` 及签名包、来源证明、三份 SBOM、独立调试符号、`MANIFEST.json`（EN-01 的格式，另加版本、构建镜像摘要、epoch）。镜像体积超出代码托管附件上限，只进镜像仓库并以摘要引用；离线站点从仓库导出 tar，连同签名包一起分发。
6. **`verify-release.sh <目录>`** 供第三方在无仓库权限的干净环境运行：验证签名身份 → 逐文件核对哈希 → 回读 wheel 与 kvcat 的 build id 等于 `MANIFEST.json` → 校验 SBOM 与来源证明的主体摘要。
7. **`--prebuilt <目录>`** 只接受含 `SHA256SUMS` 与 `MANIFEST.json` 的制品目录。build id 不等于当前 HEAD、哈希不符或缺文件一律拒绝；不再从 `dist` 或 `target` 猜测。
8. **支持矩阵** `docs/support-matrix.md` 由 `ci/support.toml` 生成，内容与 §3.9 一致，每格附门禁编号与最近一次绿灯日期。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `.github/workflows/release.yml` | 六个任务 | 新增 |
| `ci/normalize_wheel.py`、`ci/compare_artifacts.py`、`deploy/verify-release.sh` | — | 新增 |
| `deploy/docker/scripts/build-artifacts.sh` | 环境 | 时间、路径、离线构建 |
| `deploy/docker/build-image.sh` | `--prebuilt` 分支（第 126–142 行） | 设计 7 |
| `LICENSE`、`NOTICE`、`CHANGELOG.md`、`ci/support.toml`、`docs/support-matrix.md` | — | 新增；随 wheel 与镜像分发 |
| `pyproject.toml` | 许可证与分类字段 | 补齐 |

**配置、指标、日志**：无运行时变化。

**兼容、开关与回滚**：发布物不可变，回退即部署上一签名版本；撤回版本只追加公告，不删除文件。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN30-1 | contract | 同一提交在两台 runner、两个不同检出目录、相隔 ≥1 小时构建 | wheel、kvcat、mocks3 哈希全等 |
| EN30-2 | unit | 打乱 wheel 条目次序与时间戳后规范化 | 输出相同；安装后 `RECORD` 校验通过 |
| EN30-3 | contract（回归） | 制品目录放入旧提交的同版本 wheel，执行 `--prebuilt` | 被拒并指出两个 build id；HEAD 上被接受，存档 |
| EN30-4 | contract | 在干净容器运行 `verify-release.sh`；再改动 1 字节、换用他人身份签名 | 依次为通过、失败、失败 |
| EN30-5 | contract | tag 与版本不符、变更日志缺节、制品 build id 与 tag 提交不同；EN-32 未合入时打 GA tag | preflight 均失败（证据本身的核对由 EN32-1 覆盖） |
| EN30-6 | real | 以 `-rc` tag 完整演练一次 | 全部任务成功，附件回读一致 |

**验收标准**：EN30-1…6 通过；KPI-67 全部子项达标；GR-03 可由第三方命令复核。

**任务拆分**：① 可复现控制、规范化与比较（1 日）；② 工作流、签名、证明（1 日）；③ `--prebuilt`、验证脚本、支持矩阵、许可证与变更日志（1 日）；④ 预发布演练与修正（1 日）。

**风险**：某个 C 依赖的构建脚本写入路径或时间会破坏一致性，由 `compare` 的差异报告定位到节；若短期无法消除，按 GR-03 不满足处理并推迟发布，不降低标准。

### EN-31 升级回滚矩阵与恢复演练

**目标与关联问题**：RC-85、RC-86。任意受支持的版本组合要么正常工作，要么明确拒绝启动，不出现静默丢字段。恢复与导出命令由 CP-11、AV-12 实现，本项证明它们在跨版本、全规模下可用，并留下计时记录。

**现状**

- v1 状态与 WAL 没有版本号，未知字段静默忽略（`crates/kvs3-kvcat/src/snapshot.rs:118-132`、`crates/kvs3-kvcat/src/snapshot.rs:139-145`），旧二进制读入后会在下一次全量持久化时写回缺字段的状态（引用 RC-85）。
- 两侧把未知配置键当致命错误（`python/kvs3/config.py:71`、`crates/kvs3-kvcat/src/config.rs:119`），配置也构成回滚障碍。
- 权威元数据每次覆盖同一个键（`crates/kvs3-kvcat/src/snapshot.rs:381-386`）；手册对恢复只有一句“不要手工删除”（`docs/ops-runbook.md:85-86`）。
- GP-07 只验证“旧二进制能加载新状态”，不验证加载后再写回会丢什么，也不运行引擎。

**设计**

1. **制品来源** `tests/compat/versions.toml`：每个条目含名称、build id、wheel 与 kvcat 的哈希。最早的基线是 `7cf9893e36a8e91114b0949108fe37e312d32fae`，从该提交构建一次后按哈希缓存；R5.0 起一律取当时发布的制品并核对 GP-03 记录的哈希（EN-30 起另验签名），不重新编译。
2. **矩阵**（GN-10，≤30 分钟；骨架由 EN-21 建立；N−1 指上一发布）

| 用例 | 引擎 | kvcat | 流程 |
|---|---|---|---|
| C-01…C-04 | {N−1, N} | {N−1, N} | 注册 → 写 256 行 → 发布 → 另一实例冷命中 → GC 一轮 → kill -9 kvcat → 恢复 → 再次命中 |
| C-05 | N−1 与 N 各一 | N | 滚动升级：两个方向互相命中 |
| C-06 | N | N−1 → N → N−1 | 状态往返，按第 3 条检查丢字段；N−1 早于 R5.2 时先执行 `kvcat export-v1` |
| C-07 | N−1 | N−1 | 加载 N 的配置文件：未知 `features` 键只告警并计数；HEAD 基线只加载旧配置文件 |
| C-08 | N | N−1 | MANIFEST 含未知的必须理解特性：N−1 把该 ns 置 Failed 并写明缺少的特性，不回退读 v1（CP-11）；其他 ns 照常服务，该 ns 之下零写入 |

3. **丢字段检测**：`kvs3-loadgen gen-state`（EN-07）增加 `--sentinel`，生成每个字段都取**非缺省哨兵值**、覆盖全部枚举取值的 1,000 个对象。经被测版本“加载 → 强制持久化”后，用生产解码函数把前后状态转成 JSON 比较：

```python
def lost_fields(before, after, allowed: dict[str, str]) -> list[str]:
    """before 中取哨兵值、after 中缺失或变回缺省的 JSON 路径。按对象键对齐，不受次序影响。"""
    b, a = flatten(before), flatten(after)
    return sorted({generic(p) for p, v in b.items()
                   if a.get(p, MISSING) != v and generic(p) not in allowed})   # generic：把键与下标归一
```

   `allowed` 只列由格式定义决定的损失（例如 v1 没有 `mod_seq`），每条写明理由。哨兵值用不带 `..Default::default()` 的结构体字面量给出，新增字段而未补值时编译失败。

4. **三项恢复演练与一项回退演练**，脚本化并计时：

| 编号 | 步骤 | 判定 | 时限 | 频率 |
|---|---|---|---|---|
| D-1 | 停 kvcat → 写坏某 ns 的 MANIFEST → 启动，确认只有该 ns 被拒绝 → `kvcat restore --generation <上一代>` | 摘要与写坏前一致（留存的 WAL 会重放，见 AV-12） | ≤2 分钟 | 每周、发布前 |
| D-2 | v2 → `kvcat export-v1` → R5.1（500 万对象）与 HEAD（50 万对象）各加载并运行一轮 → 重新升级 | 往返摘要一致；丢字段 0 | 记录实测 | 每周、发布前 |
| D-3 | 清空元数据桶 → `kvcat rebuild` 重建 10M 对象 | 键、父键、位置、长度、校验值、类别的摘要与清空前一致（访问时间与代号不参与） | 目标 ≤10 分钟，硬门限 30 分钟（KPI-28） | 发布前 |
| D-4 | 候选版以 1 台引擎、1 个 kvcat 桶承接流量 → 按第 8 节 L2 退回上一发布 → 再升级 | 请求失败 0；`build_info` 只剩上一标识；`kvs3-loadgen audit` 偏差 0（流量不停，前后摘要必然不同，不能用来判定） | ≤30 分钟（§6.3） | 发布前 |

   D-2 的两个规模都在 §6.2 的可读上限之内。D-3 与 AV12-R1 共用数据集：1 KiB 正文加完整元数据，按 5,000 个/s 约 33 分钟写完（推导，速率【待实测】），保留复用。每次记录写入 `proof/drills/<编号>-<日期>.json`：两侧 build id、对象数、注入与恢复时刻、秒数、时限、是否达标、逐条命令；发布判定由 EN-32 选取 build id 与候选一致的记录。

5. **手册可执行性**：四项演练各由未参与开发的人只按 `docs/ops-runbook.md` 操作一次；脚本与手册命令的一致性由 EN-25 的检查保证。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `tests/compat/{versions.toml,conftest.py,test_matrix.py,allowed_loss.toml}` | — | 新增 |
| `tests/drills/{manifest_restore,export_v1,rebuild,rollback_l2}.sh` | — | 新增 |
| `crates/kvs3-loadgen/src/gen_state.rs` | `--sentinel`、`dump` 子命令 | 扩充 EN-07 的工具 |
| `.github/workflows/nightly-e2e.yml` | 任务 `gn10-compat` | 扩为全流程 |
| `docs/ops-runbook.md` | 回退一代、导出 v1、重建三节 | 与 AV-12 的四节合并编写 |

**配置、指标、日志**：无新增键。

**兼容、开关与回滚**：矩阵本身即 §3.9 与 §6.1 的执行器。某一格不达标时，该发布的“可直接回退到”必须相应收窄，并写入变更日志与支持矩阵。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| EN31-1 | e2e | C-01…C-05 | 全流程通过；请求失败 0；字节一致 |
| EN31-2 | contract | C-06 | `lost_fields` 为空 |
| EN31-3 | contract（回归） | 对 HEAD 与其前一版本 `32b6a4e` 做 C-06 | 报出 `durability`、`seg`、`mac`、`state_id`，存档，证明检测有效 |
| EN31-4 | contract | C-07、C-08 | 分别为正常启动并计数、`ns_load_state{ns}`＝2 且该 ns 零写入 |
| EN31-5 | real | D-1…D-4 各执行一次 | 达到上表判定与时限，记录入库 |
| EN31-6 | unit | 给状态结构体新增一个字段 | 未补哨兵值时编译失败 |

**验收标准**：四种组合全流程通过、静默丢字段 0（KPI-68）；三项恢复演练与 L2 回退均有计时记录且达标（KPI-28、GR-04）。

**任务拆分**：① 制品获取与矩阵执行器（1 日）；② 哨兵、往返与丢字段检测（1 日）；③ 四项演练脚本与手册（1 日）；④ 接入 GN-10 与首次记录（0.5 日）。

**风险**：矩阵只覆盖相邻版本，跨两个发布的升级须逐级进行并写入支持矩阵；D-3 依赖带元数据列举的速率（§7.2），未达目标但在硬门限内时按实测值登记；HEAD 与 `32b6a4e` 只能重新构建，工具链与当年不同，结论只用于兼容性，不用于性能。

## 7. P5 工作项

### DP-21 RDMA 软件回环与 RoCE 硬件门禁

**目标与关联问题**：RC-17、RC-44。用软件回环每晚验证协议与隔离逻辑，用真实 RoCE 给出 KPI-12 的结论；未达标时 `rdma` 保持关闭并登记结果。

**现状**

- 客户端绑定从未在真实传输上运行（引用 RC-17）；`deploy/` 没有任何 NIXL、UCX、锁页内存配置。EN-21 的 NIXL 桩只覆盖调用序列与投递时序，不含真实 UCX。
- 服务端默认值不适合本负载：传输超时 60 s、暂存池 1 GiB、分块 16 MiB（`rustfs-1.1.0:crates/config/src/constants/internode.rs:435-444`）。一个 20 MiB 行占 2 个分块即 32 MiB，默认池只够 32 个在途 GET（推导），低于全舰队许可 56。
- 服务端需以 `nixl` 特性自建，且必须设 `NIXL_NO_STUBS_FALLBACK=1`，否则缺库时会静默编出桩（`rustfs-1.1.0:docs/operations/nixl-s3-over-rdma.md:22-24`）。
- 官方支持的软件回环是 `UCX_TLS=tcp,self` 加关闭设备检查（`rustfs-1.1.0:docs/operations/nixl-s3-over-rdma.md:215`）；校验必须对清零缓冲区单轮逐字节比较，重复轮次会掩盖过早完成（`rustfs-1.1.0:docs/operations/nixl-s3-over-rdma.md:214`）。

**设计**

1. **服务端参数** `deploy/rustfs/rustfs-rdma.env`：

```sh
RUSTFS_NIXL_ENABLE=true
RUSTFS_NIXL_UCX_DEVICES=mlx5_0
# 与引擎 features.rdma_server_timeout_s 相同，kvs3 doctor 核对
RUSTFS_NIXL_TRANSFER_TIMEOUT_SECS=10
# 56 路 × 32 MiB ≈ 1.8 GiB 为下限；取 4 倍余量吸收突发与 PUT
RUSTFS_NIXL_POOL_BYTES=8589934592
RUSTFS_NIXL_MAX_INFLIGHT=256
NIXL_PLUGIN_DIR=/opt/nixl/lib/plugins
LD_LIBRARY_PATH=/opt/nixl/lib
```

   配套 drop-in `rustfs.service.d/rdma.conf`：`LimitMEMLOCK=infinity`、`PrivateDevices=no`、`DevicePolicy=closed`、`DeviceAllow=char-infiniband* rw`【待实测】。客户端容器加 `--device /dev/infiniband`（锁页限额已在 EN-28 放开）。

2. **回环车道**（夜间，1 h，单台 `kvs3-cpu`）：RustFS（nixl 构建）与引擎同机，双方 `UCX_TLS=tcp,self`；服务端另设 `RUSTFS_NIXL_DEVICE_CHECK=false` 并去掉 `RUSTFS_NIXL_UCX_DEVICES`，否则没有 RDMA 网卡的机器在设备检查处就启动失败。负载为 20 MiB 行、16 路在途，对象正文由（种子、偏移）生成，每次 GET 前把目标行清零，收完即逐字节比较。每 5 分钟轮换一种注入：

| 注入 | 触发的路径（ADR-16） | 期望 |
|---|---|---|
| SIGSTOP 服务端 12 s（大于 T） | 超时未决，120 s 档 | 只隔离已发出的行；同作业其余行立即结算 |
| 注入 5xx（代理改写状态） | 错误应答未决，25 s 档 | 同上 |
| kill -9 服务端后拉起 | 断连未决 | 回落 HTTP，冷却后恢复 RDMA |
| 有未决行时调用 `drain_jobs`（即 `reset_cache` 的路径） | 等待隔离到期 | ≤121 s 返回；返回后槽区零写入 |

   每次注入后 130 s 内 `quarantined_slots` 必须回到 0；1 h 结束时未决行数等于已释放令牌数，进程 RSS 斜率 <1%/h。回环车道**不产生任何性能结论**。

3. **硬件门禁 GW-02**：RoCE 100GbE，两机，运行机 `kvs3-roce`。

| 维度 | 取值 |
|---|---|
| 行大小 | 1.75、16、20 MiB |
| 在途 | 1、8、32、56 |
| 对照 | 同机同夜 HTTP，ABBA 交替 |
| 指标 | GB/s；客户端与服务端各自的 CPU·s/GB（整机口径）；未决率；逐字节校验 |
| 注入 | 链路断开 2 s；服务端被杀；暂存池缩到 1 GiB |

   未决率判据 <0.01% 需要至少 3 万个对象零未决才有 95% 置信（三倍法则，推导）；取 30 万个对象，20 MiB 行按 11 GB/s 约 9.5 分钟（推导）。

4. **迟到写实验**（关闭 ADR-16 的未决问题）：用 NIXL 官方 Python 绑定写独立脚本（接口以所装 1.5.2 版本为准【待核实】），A 注册缓冲并导出元数据，B 准备好写但先不投递，A 注销该分块，B 再投递；另一组让 B 先投递大块写，A 在途中注销。各 1,000 次，记录 B 的状态与 A 的缓冲内容。只有两组都是“B 报错且 A 的缓冲零变化”，才可提出以注销代替定时隔离；否则维持现有隔离时长。该实验只在 RoCE 上有意义，`tcp` 传输的结果不能外推。

5. **放行**：连续 3 次 GW-02 达标后，`rdma=on` 按 1 台 → 25% → 100% 放开，每级 ≥24 h，沿用 §6.4 的触发条件另加“未决率 >0.01%”。PUT 走 RDMA 须另行放行：注册表给数据行的引擎账号增加 `Abort`（分片上传失败时要清理），目前两份策略都没有该动作。

6. **没有硬件时**：回环车道照常运行，KPI-12 登记为 `target`，文档不得写“支持 RDMA”。

**改动清单**

| 文件 | 函数 / 结构 | 改动 |
|---|---|---|
| `deploy/rustfs/rustfs-rdma.env`、`deploy/rustfs/rustfs.service.d/rdma.conf`、`deploy/vllm/rdma.env.example` | — | 新增 |
| `deploy/rustfs/build-nixl.sh` | 以固定 NIXL 1.5.2 构建 RustFS，输出摘要与特性清单 | 新增 |
| `tests/rdma/{loopback.py,gw02.py,late_write.py}` | — | 新增；复用 EN-06 的引擎基准 |
| `.github/workflows/nightly-perf.yml`、`.github/workflows/weekly-roce.yml` | 任务 `gn03-rdma-loopback`、`gw02-roce` | 新增 |
| `docs/install-deploy.md` | 6.4.1 节 | 按本设计重写 |

**配置、指标、日志**：不新增 kvs3 键；消费 `quarantined_slots`、`object_seconds`、`load_outcome_total` 与 DP-20 的 `rdma_uncertain`、`rdma_gate` 事件。

**兼容、开关与回滚**：`rdma=off` 后重启实例即回到 HTTP；服务端关闭 `RUSTFS_NIXL_ENABLE` 时引擎收到普通 HTTP 正文并继续工作。

**测试**

| 用例编号 | 层级 | 步骤 | 断言 |
|---|---|---|---|
| DP21-1 | soak | 回环 1 h，四种注入轮换 | 错字节 0；未决全部释放；RSS 斜率 <1%/h |
| DP21-2 | engine（回归） | HEAD 引擎在回环上注入一次超时 | 隔离整个作业的失败行且只隔离 65 s，断言变红并存档 |
| DP21-3 | contract | 两端超时不一致、缺插件、构建为桩 | `kvs3 doctor` 报错；引擎回落 HTTP 并告警 |
| DP21-4 | real | GW-02 全矩阵 | ≥10.9 GB/s、≤0.08 CPU·s/GB、未决率 <0.01%、错字节 0 |
| DP21-5 | real | 链路断开 2 s | ≤1 s 回落 HTTP；请求失败 0；恢复后自动切回 |
| DP21-6 | real | 迟到写实验 | 给出可复现的结论与原始记录 |

**验收标准**：回环车道每晚 1 h 无未决泄漏；RoCE 达到 KPI-12，或在 `proof/results/GW-02/` 记录未达标数据并保持 `rdma=off`；ADR-16 的未决问题有结论。

**任务拆分**：① RustFS nixl 构建、参数、drop-in（1 日）；② 回环车道与注入（1 日）；③ GW-02 脚本与迟到写实验（1 日）；④ 真机运行、报告、放行结论（1 日）。

**风险**：硬件到位时间不受控，本项不在 GA 路径上；UCX 的 `tcp` 传输与 RoCE 行为不同，回环全绿不代表硬件可用。

## 8. 发布、灰度与回滚的执行细则

本节把 §6 落实为可执行步骤；阈值与次序以 §6 为准。

**主机布局**（使 L2 回退不需要下载）：`/opt/kvs3/releases/<版本>/kvcat` 保留当前与上一版本，`/usr/local/bin/kvcat` 是指向其一的符号链接；配置放 `/etc/kvs3/releases/<版本>/`，`/etc/kvs3/kvcat.toml`（热备为 `kvcat-a.toml`、`kvcat-b.toml`）是符号链接；镜像摘要写在 `/etc/kvs3/vllm/<实例>.env` 的 `KVS3_IMAGE`，上一摘要保留在 `KVS3_IMAGE_PREV`。

**发布前检查**（任一不满足即停止）

| 检查 | 命令或来源 |
|---|---|
| 制品可信 | `deploy/verify-release.sh`（EN-30 起；此前核对 GP-03 的 `SHA256SUMS`） |
| 目标机就绪 | `kvs3 doctor`（EN-13）无 FAIL；`python -m kvs3.tools.lint --strict-features` 通过（EN-04） |
| 可回退 | 上一版本二进制、配置、镜像均在本机；GN-10 对应格为绿（R5.2 前以 GP-07 的旧二进制加载检查代替） |
| 告警有效 | 规则加载成功；最近 24 h 内无 `Kvs3LogDropped`、`Kvs3NoWriter`（R5.2 起） |
| 基线 | 记录当前 24 h 的 6 项 SLO 与 `build_info` 分布 |

**每一级灰度**：替换 → 等待就绪 → 观察 ≥24 h → 查询带 `gate="rollback"` 标签的活动告警 → 无则进入下一级，有则按下表退回并冻结。kvcat 按桶推进，热备时先备后主；引擎按 1 台 → 25% → 100%。

**回滚命令**（降级次序与升级相反：先引擎，后 kvcat）。引擎部分以 R5.3 起的服务单元为准；R5.0–R5.2 仍按 `deploy/docker/README.md` 用上一镜像重建容器。

下表的 `kvcat-admin <子命令>` 是随包脚本：

```bash
exec systemd-run --pipe --wait --collect --quiet -p User="$(systemctl show -P User kvcat.service)" \
  -p EnvironmentFile=-/etc/kvs3/kvcat.env /usr/local/bin/kvcat --config "${KVCAT_CONFIG:-/etc/kvs3/kvcat.toml}" "$@"
```

S3 凭据只存在于服务的 `EnvironmentFile`。在 root shell 里直接执行 `kvcat export-v1` 会因缺少凭据以 78 退出，不应等到事故中才发现。

| 级别 | 命令 | 确认方式 |
|---|---|---|
| L0 停用 | `install -m 0644 /dev/null /run/kvs3/disable`；文件内容为 `read` 或 `write` 时只停对应方向。R5.0–R5.2 的容器没有挂载该目录，在宿主机上创建无效，须逐个容器执行 `docker exec <容器> sh -c ': > /run/kvs3/disable'`，容器重建后需重做。整个舰队用 kvcat 的实例开关接口，R5.3 起用规则接口 | ≤10 s 内 `read_enabled`、`write_enabled` 为 0 |
| L1 退开关 | 把 `features` 对应键改回旧值，重启该单元 | `engine_start` 或 `kvcat_start` 事件中的开关摘要；单实例 ≤10 分钟（含模型加载） |
| L2 退一个发布 | 引擎逐台把 `KVS3_IMAGE` 换为 `KVS3_IMAGE_PREV` 并重启，目标早于 R5.3 时先装上 `pre-r5.3.conf`（EN-28）；之后 kvcat 切换符号链接并重启，已开热备的先停 `kvcat@b`。目标早于 R5.2 时，先停 kvcat（`export-v1` 要求租约已释放），再 `kvcat-admin export-v1 --all --target r5.1`，然后切换 | `build_info` 只剩上一标识；≤30 分钟 |
| L3 退到 HEAD | 全舰队先执行 L0 → 引擎装上 `pre-r5.3.conf`，换回旧镜像与旧配置 → 停 kvcat，`kvcat-admin export-v1 --all --target head`（超出 HEAD 可读上限时命令拒绝执行，改为移走 `state-latest`）→ 以旧二进制、旧配置启动 → 解除 L0 | `/v1/healthz` 正常且对象数与导出一致，或对账收编完成；≤2 小时 |

L3 必须先停用：R5.3 的引擎与 HEAD 的 kvcat 不在 §3.9 的兼容范围内，停用期间两者的不匹配不产生读写。

**各发布的交付注意事项**

| 发布 | 必须先做 | 不可省略的核对 |
|---|---|---|
| R5.0 | 更换 RustFS root 凭据；以新策略建两个账号 | 元数据已完成一次新布局全量持久化，再收紧策略 |
| R5.1 | 同机多个 kvcat 时按实例数均分 `get_permits_total` | `read_exec` 与 `admission_bw` 同时翻转 |
| R5.2 | 元数据桶有 Delete 授权；日志下游改读 JSON（EN-22 在本发布生效，不双写文本）；告警规则已在测试环境逐条演练（EN23-7），上线后前两周按 P2 处理 | shadow 摘要差异 0；`export-v1` 在目标机试跑一次 |
| R5.3 | RustFS 数据属主迁移窗口；凭据属主改为运行用户，模式保持 0600；kvcat 的 S3 凭据移入 `/etc/kvs3/kvcat.env`；宿主机建好 `/run/kvs3` 并改为容器挂载 | 停用开关在非 root 下实测有效；全部引擎升级后才开 `ha` |
| R5.4 | GR-01…GR-04 的证据 build id 与 tag 一致 | 旧路径删除清单逐项核对，配置中不再含已删开关 |
| R5.5 | 全部引擎具备 `seg2_read` | `seg2/*` 的 Delete 授权最后一步才由注册表下发 |

## 9. 对其他分册的接口要求

以下要求在对方分册中均已写明，合入时只需核对。

| 对象 | 要求 | 用途 | 状态 |
|---|---|---|---|
| CP-01（catalog） | `kvcat --check-config --strict` 发现问题时以 78 退出，不用 2 | 与 1.3 节一致 | 已含 |
| CP-03（catalog） | gauge `process_resident_bytes` | §6.4 的 RSS 条件 | 已含 |
| CP-03（catalog） | `/v1/readyz` 列出未满足的条件；`route` 标签取路由模板 | 就绪判定；SLO 规则的匹配 | 已含 |
| CP-11（catalog） | `export-v1`、`verify-shadow` 可非交互执行，以 1.3 节退出码返回 | EN-31 演练、L2 与 L3 | 已含 |
| CS-10（catalog） | 放开 `seg2/*` 删除授权时改 `ci/keyspace.toml` 对应族的 `kvcat` 列并重新生成，不手改 `deploy/iam/kvcat-policy.json` | EN-25 起手改会被 GP-04 判红 | 已含 |
| AV-12（fleet） | `restore`、`rebuild` 等子命令同上 | EN-31 演练 | 已含 |
| AV-03、AV-07（fleet） | 锁文件放在 `/run/kvcat/`，单元用 `RuntimeDirectory=kvcat`；退出码 3、4 见 1.3 节 | 停用开关不受 kvcat 启停影响 | 已含 |
| AV-05（fleet） | 读数时核对 `usage_volumes` 的 `st_dev`：挂载点被卸载后 `statvfs` 返回父文件系统的数值，不会报错 | `Kvs3MeterBlind` 有效 | 已含 |
| AV-06（data-plane） | `close` 只等在途对象；循环冲刷发布与释放队列至多 5 s；RDMA 应答与隔离等待至多 121 s | EN-28 停机预算 | 已含 |
| DP-06（data-plane） | 凭据单元内带代号，签名时一并读出；403 后按代号决定是否重发 | EN-22 第 5 条 | 已含 |
| EN-14（tier-policy） | `cold_hit_requests_total{result}`，判定式见 EN-23 | SLO 第一项 | 已含 |
| EN-04（tier-policy） | tier 侧登记表含 `log_level` | EN-22 | 已含 |
| EN-07（verification） | `gen-state --sentinel` 与 `dump` 子命令 | EN-31 丢字段检测 | 已含 |
| EN-05、EN-06（verification） | `proof/` 布局含 `drills/` 与 `spikes/` | EN-16、EN-23、EN-31 的记录 | 已含 |
| EN-13（verification） | `nullrecv --s3` 可扩展 `--trailer 128`；`cli.py` 接受其他工作项登记子命令 | EN-16、EN-22、EN-28 | 已含 |
| EN-32（verification） | `ci/ga_report.py` 从 `proof/drills/` 选取 build id 与候选一致的记录，并接入 `release.yml` | EN-30、EN-31 | 已含 |
