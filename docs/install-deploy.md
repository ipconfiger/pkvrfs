# kvs3 安装、部署与配置指南

> 适用范围：当前仓库实现。真实 vLLM/RustFS 验收证据以 proof/claims.toml 登记为准（当前条目为 target，尚未归档测量证据）。
> 测试基线：vLLM 0.35.0 + DeepSeek-R1-Distill-Qwen-1.5B（bf16 / RTX 4090）+ RustFS 1.0.7 真实实例；
> 生产参考基线见 dev-docs/vLLM-KV-FINAL_PLAN.md（RustFS 1.1.0）。
> 相关文档：docs/config-reference.md（完整字段/校验规则）、docs/model-adaptation.md（不同模型/TP/量化的适应性配置与标定）、
> docs/architecture.md、docs/ops-runbook.md、deploy/README.md（部署文件映射）、
> docs/migration-r3.md（R3 迁移：meta 键分区、token/IAM 升级、RustFS 1.0.7 兼容）。

## 1. 组件与目录布局

| 组件 | 产物/安装路径 | 说明 |
|---|---|---|
| kvs3 Python 包 | /opt/kvs3/site 或 site-packages | RustFSKVTier、策略/指标/配置校验、工具模块 |
| kvs3 engine | wheel 内 kvs3/_native.abi3.so | PyO3 + tokio 数据面：S3 GET/PUT、校验、读准入、写准入、调度、kvcat 客户端 |
| kvcat | /usr/local/bin/kvcat（测试环境 /opt/kvs3/bin/kvcat） | 目录服务：快照/增量、claim/publish/report、份额、GC、持久化/对账 |
| mocks3 | /usr/local/bin/mocks3（测试环境 /opt/kvs3/bin/mocks3） | Tier-1 的 S3 mock + 故障注入 |
| vLLM connector 配置 | /etc/kvs3/vllm-config.json 或 /opt/kvs3/env/vllm-config.json | 通过 --kv-transfer-config 传入 |
| kvcat 配置 | /etc/kvs3/kvcat.toml | 见第 4 节与 docs/config-reference.md |
| 实例凭据 | /etc/kvs3/creds.json（或部署约定的凭据路径） | 必须 0600，属主为启动 vLLM 的用户；格式 {access_key_id, secret_access_key, session_token} |
| 运行目录（测试环境） | /opt/kvs3/{bin,site,env,logs,data} | env/ 放配置/凭据/pid；logs/ 放 vLLM/kvcat/mocks3 日志 |

端口约定：

| 端口 | 组件 | 默认/测试值 |
|---|---|---|
| 9000 | RustFS S3 | http://<rustfs-host>:9000 |
| 9001 | RustFS Console | http://<rustfs-host>:9001 |
| 7070 | kvcat | 默认 127.0.0.1:7070；多机部署显式设 0.0.0.0:7070（示例测试端口 17070） |
| 9100 | mocks3 | 默认 127.0.0.1:9100；测试主机 9100 被 node_exporter 占用，改用 19100 |
| 8001 / 8002 | vLLM 实例 A / B | 测试环境 A=127.0.0.1:8001，B=127.0.0.1:8002 |
| 19200 | SSH 中继远端监听 | 仅无存储直连路由的测试环境使用（见第 7 节） |

## 2. 前置条件

- Linux x86_64；当前 wheel 在 CPython 3.12（abi3，manylinux_2_34_x86_64）上构建/验证；仓库元数据 requires-python >=3.12。
- 构建机：Rust 工具链（cargo）、Python 3.12 + venv、maturin>=1.0、pytest/pytest-cov（测试用）。
- 运行机（GPU 节点）：vLLM 0.35.0（当前验证环境 /opt/deepseek/venv/bin/vllm，Python 3.12）、PyTorch + CUDA；同一模型/TP/量化/并行配置的实例共享同一 namespace.model_fp。
- 存储机：RustFS 服务（1.0.7 兼容路径已记录，1.1.0 为方案基线；证据登记见 proof/claims.toml）、admin/S3 账号、桶初始化命令依赖 aws CLI（或手工创建桶）。
- kvcat：Rust 编译的二进制，需能访问 S3（读写数据对象、kv/ LIST、meta 桶）；GPU 节点需能访问 kvcat HTTP 端口与 RustFS S3 端口（或通过测试用 SSH 中继）。
- 当前实现的最小 HTTP/1.1 客户端只支持 http://，不支持 HTTPS（配置校验已拒绝 https://）。生产请将 RustFS/kvcat 放在受信任的内网/VLAN，或计划替换传输层后再启用 TLS。

## 3. 构建与打包

### 3.1 Rust 测试与二进制

**本地开发禁止在宿主机直接运行 cargo/pytest/e2e**：统一用 `scripts/dev-container.sh` 在容器内执行（容器有独立 PID namespace，避免 `kvs3 hold` 的 /proc 终止传播影响桌面会话；事故记录见 `dev-docs/事故报告-2026-12-30-OpenCode自动恢复导致会话被杀.md`）。

~~~bash
cd /path/to/kvs3
# 首次/需要代理时构建开发镜像
KVS3_BUILD_PROXY=http://proxy.example:7890 scripts/dev-container.sh build

scripts/dev-container.sh test-rust        # cargo test --workspace
scripts/dev-container.sh exec cargo fmt --all -- --check
scripts/dev-container.sh exec cargo clippy --workspace --all-targets --locked -- -D warnings

# 需要部署的二进制（在容器内构建到 /cache/target/release，随后可从 volume 取出或直接使用镜像）
scripts/dev-container.sh exec cargo build --release -p kvs3-kvcat -p kvs3-mocks3
# 产物：/cache/target/release/kvcat、/cache/target/release/mocks3（容器内）
~~~

### 3.2 Python wheel（含 native engine）

~~~bash
cd /path/to/kvs3
# 在开发容器内构建（maturin 已在 /opt/venv；target/wheels 使用持久 volume）
scripts/dev-container.sh prepare
# 产物示例（容器内）：/cache/wheels/kvs3-<版本>-cp312-abi3-manylinux_2_34_x86_64.whl
# 建议：release wheel 使用 RUSTFLAGS="-C target-cpu=x86-64-v3"（构建机 Ultra5 235 与部署机 Xeon 8380
# 不同，不要用 -C target-cpu=native）；若目标机不支持 v3 则退回 x86-64-v2/不指定。
# 可选：crates/kvs3-engine 的 jemalloc feature 默认 off（--features jemalloc 编译/测试路径已记录，证据登记见 proof/claims.toml）；
# 启用后必须重建并重新部署 wheel（同样在容器内执行）：
#   scripts/dev-container.sh exec env RUSTFLAGS="-C target-cpu=x86-64-v3" maturin build --release \
#     --features jemalloc,extension-module --manifest-path crates/kvs3-engine/Cargo.toml \
#     --out /cache/wheels
#   （jemalloc feature 同时启用 disable_initial_exec_tls，避免 Python dlopen 扩展时静态 TLS 分配失败。）
# GET 热路径已包含锁合并（q_max/fit 与 ReadGuard 结算）与分配优化（栈格式化 key、PresKey 紧凑访问报告）。
~~~

测试环境中部署 wheel 的方式（不修改 vLLM venv，只解包到独立目录）：

~~~bash
mkdir -p /opt/kvs3/site
python3 -c 'import zipfile,sys; zipfile.ZipFile(sys.argv[1]).extractall("/opt/kvs3/site")' dist/kvs3-*.whl
# 启动 vLLM 前设置：export PYTHONPATH=/opt/kvs3/site
~~~

本地开发/测试统一在容器内执行（脚本会构建 wheel 并以已安装包模式运行 pytest，不再使用宿主机 .so/venv）：

~~~bash
scripts/dev-container.sh test-python        # pytest tests/unit
scripts/dev-container.sh test-integration   # pytest tests/contract tests/engine tests/mocks3
scripts/dev-container.sh test-e2e           # pytest tests/e2e
~~~

### 3.3 Docker 镜像打包（vLLM 0.35.0 + kvs3）

~~~bash
# 默认：在 digest 固定的 vllm/vllm-openai:v0.35.0 镜像内构建 kvs3 wheel/kvcat/mocks3，
# 生成 runtime 镜像并输出 dist/kvs3-<版本>-vllm0.35.0-linux-amd64.tar.gz + .sha256
deploy/docker/build-image.sh
~~~

GPU 主机只需拉取/load 镜像，随后通过 docker exec <container> kvs3 ... 完成
configure plan / configure generate / serve / configure check。
运行需 --gpus all --ipc=host（或足够 shm），模型只读挂载；凭据文件 0600 且属主与容器 euid 一致。
完整两机流程与参数见 deploy/docker/README.md。离线/无构建工具链的主机可用 --prebuilt。

### 3.4 工具模块

仓库当前没有在 pyproject.toml 声明 console_scripts；统一用 python -m 调用（prog 名仅用于 --help 展示）：

~~~bash
export PYTHONPATH=/opt/kvs3/site
PY=/opt/deepseek/venv/bin/python   # 换成目标 venv 的 python

# 计算 16-hex model_fp（用于 namespace.model_fp）
$PY -m kvs3.tools.fingerprint --model /path/to/model --revision local \
    --quant bf16 --attn-backend FLASH_ATTN

# 校验 kv-transfer-config（及多实例 fleet 一致性）
$PY -m kvs3.tools.lint --config /opt/kvs3/env/vllm-config.json \
    --fleet /opt/kvs3/env/vllm-config-b.json

# 键名 Day-1 冒烟（不应出现 // 或前导 /）
$PY -m kvs3.tools.smoke_keyname 'kv/ns/ab/cd/hash-g0.kv'

# 发送暖身请求（class=prefetch, max_offload_tokens=0；不写冷层）
$PY -m kvs3.tools.warmup --url http://127.0.0.1:8001/v1/chat/completions \
    --model qwen-kvs3 --prompt 'shared system prompt...'

# 不同模型适应性配置：计划（只读）→ 生成 → 校验（详见 docs/model-adaptation.md 第 0 节）
$PY -m kvs3.tools.configure plan --model-dir /path/to/model --revision r --quant bf16 --base site.json
$PY -m kvs3.tools.configure generate --base site.json --model-dir /path/to/model \
    --revision r --quant bf16 --calibration calibration.json --out vllm-config.json --report report.json
$PY -m kvs3.tools.configure check --config vllm-config.json --model-dir /path/to/model \
    --revision r --quant bf16 --calibration calibration.json [--runtime-log /opt/kvs3/logs/vllm.log]
~~~

## 4. 配置说明（速查）

完整字段、默认值、取值范围与反例校验见 docs/config-reference.md。关键规则：

- vLLM 配置 JSON 顶层：kv_connector=OffloadingConnector、kv_role=kv_both、kv_load_failure_policy=recompute、kv_connector_extra_config.spec_name=TieringOffloadingSpec。
- secondary_tiers[i] 为 type=RustFSKVTier，module_path=kvs3.vllm_tier；构造阶段进行零网络 I/O 的严格校验（未知键会拒绝）。
- 凭据优先级：credentials_file（必须 0600 且属主为当前进程用户）优先，否则使用 AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY/可选 AWS_SESSION_TOKEN；配置 JSON 中不得出现明文 AK/SK（kvs3-lint 会拒绝）。
- namespace.model_fp 必须与 kvs3-fingerprint 一致；同一 fleet 必须共享 endpoints、bucket、model_fp（kvs3-lint --fleet 检查）。
- 共享 kvcat 时，A/B 两份配置仅 catalog_url（各自可达地址）及必要的 endpoints 不同；两者必须写同一 bucket、namespace、kvcat_meta_bucket 对应目录。
- 当前实现只支持 HTTP S3；endpoints 不要写路径；catalog_url 必须是 http://host:port 且不带尾部斜杠。
- kvcat 鉴权：在 kvcat 主机生成 0600 文件 /etc/kvs3/kvcat.token 与 /etc/kvs3/kvcat-admin.token（属主为运行 kvcat 的 kvs3-kvcat:kvs3-kvcat，容器内为 2000:0；生成前 `umask 077` 并用 `chown kvs3-kvcat:kvs3-kvcat`，确保文件即 0600 且运行用户可读；两者应为不同的随机 token），
  kvcat.toml 配置 auth_token_file/admin_token_file（均必配，insecure 仅测试）；每个 vLLM 配置增加 catalog_token_file（同一 data token 文件，0600）与 catalog_meta_bucket（与 kvcat_meta_bucket 相同）。
- kvcat 默认监听 127.0.0.1:7070；多机部署显式设置 listen = "0.0.0.0:7070" 并限制端口访问。
- read_policy.mode=ttft 用 gamma × T_rec 准入；throughput 用 ttft_budget_s 准入（GPU 饱和时用）。deadline_floor_ms <= deadline_cap_ms <= 50000，prefill_cost 必填。
- 测试环境的 benchmark 覆盖值（deadline_floor_ms=30000、deadline_cap_ms=50000、ttft_budget_s=60、breaker.p99_s=120）是为约 5–6 MiB/s 的 SSH 中继慢链路临时放宽的，不要直接照搬到生产直连网络。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->

kvcat 配置 /etc/kvs3/kvcat.toml 最少需要：

~~~toml
# 单机默认仅本机监听；多机部署改为 "0.0.0.0:7070" 并限制访问
listen = "127.0.0.1:7070"
# 生成 token（umask 077 保证文件权限为 0600；必须 chown 给运行用户 kvs3-kvcat，
# 容器内为 2000:0；data 与 admin token 必须不同）
#   umask 077
#   openssl rand -hex 32 > /etc/kvs3/kvcat.token
#   sudo chown kvs3-kvcat:kvs3-kvcat /etc/kvs3/kvcat.token
#   openssl rand -hex 32 > /etc/kvs3/kvcat-admin.token
#   sudo chown kvs3-kvcat:kvs3-kvcat /etc/kvs3/kvcat-admin.token
auth_token_file = "/etc/kvs3/kvcat.token"
admin_token_file = "/etc/kvs3/kvcat-admin.token"
insecure = false
s3_endpoint = "http://<rustfs-host>:9000"
s3_bucket = "kv-<model>"
kvcat_meta_bucket = "kvcat-meta"
usage_source = "statvfs"          # 或 "mock"（Tier-1）
write_meter_source = "smart_log"  # 或 "mock"（Tier-1）
# S3 凭据建议从环境变量读取：AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY（可选 AWS_SESSION_TOKEN）
# access_key = "<kvcat-account-ak>"
# secret_key = "<kvcat-account-sk>"
volumes = ["/mnt/nvme0", "..."]   # usage_source=statvfs/smart_log 需要
hw = 0.85
lw = 0.75
ew = 0.92
grace_s = 60
link_bytes_per_s = 11500000000
persist_interval_s = 30        # 增量 WAL 间隔（秒）；写 kvcat-meta/<bucket>/<ns>/wal-latest.zst，RPO ~30s <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
persist_full_interval_s = 300  # 全量 state+snapshot 间隔（秒）；写 state-latest.zst 并清 WAL；0 禁用周期全量（关闭仍全量）
# 可选 temp durability 独立桶（一次性 KV；需在 RustFS 侧配置单副本/无 file-sync/短生命周期策略）
# temp_bucket = "kv-temp-<model>"
# temp_ttl_s = 300            # temp 对象 TTL（秒，0 禁用）
# temp_grace_s = 5            # temp tombstone purge grace（秒，0 立即）
~~~

kvcat 各字段、默认值及 systemd 环境文件见 docs/config-reference.md；kvcat.service 模板在 deploy/kvcat/kvcat.service。
若启用 `temp` durability（默认 `write_policy.durability_by_class` 为全 durable `{"auto":"durable","session":"durable","shared":"durable"}`，按需覆盖或用 `{}` 关闭；fallback `write_policy.durability` 默认 `durable`，可选 `write_policy.temp_bucket`）：在 RustFS 创建 temp 桶并显式配置单副本（无 EC）、关闭 file-sync/同步复制及短生命周期（bucket-init.sh / admin API 或 RustFS 配置）；IAM 账号需要该桶同样可 LIST/GET/PUT/Delete（沿用 `kv-*` 桶级策略时请把 temp 桶命名为 `kv-` 前缀）。kvcat.toml 设置相同 `temp_bucket`、`temp_ttl_s`、`temp_grace_s`。不配置 `temp_bucket` 时 temp 对象仍在主桶，仅 TTL/grace 生效；回滚为 `durability_by_class={}` + `durability="durable"` + `temp_bucket=null`。监控 `write_durability_temp`（默认映射下为 1）、`put_temp_objects`/`put_durable_objects`。

## 5. 部署拓扑 A：Tier-1 本地 mock 环境（开发/CI/功能验证）

适用于无真实 RustFS 的机器，使用 mocks3 模拟 S3 + 故障注入，kvcat 使用 usage_source=mock / write_meter_source=mock。

~~~bash
cargo build -p kvs3-mocks3 -p kvs3-kvcat
tests/env/tier1.sh up        # 默认 mocks3=127.0.0.1:9100, kvcat=127.0.0.1:7070
tests/env/tier1.sh status
# 或在已构建二进制/自定义端口下：
KVS3_MOCKS3=target/release/mocks3 KVS3_KVCAT=target/release/kvcat \
  KVS3_MOCKS3_LISTEN=127.0.0.1:9100 KVS3_KVCAT_LISTEN=127.0.0.1:7070 \
  tests/env/tier1.sh up
tests/env/tier1.sh down
~~~

tier1 脚本会生成：

- tests/env/tier1/creds.json（0600，mock 凭据 kvs3tier1/kvs3tier1secret）
- tests/env/tier1/kvcat.toml
- tests/env/tier1/tier1-keys.json（endpoints/bucket/catalog/credentials 提示）
- mocks3 数据/日志/pid 与 kvcat pid/日志

与 vLLM 联调时，将 tier1-keys.json 的值合入 vllm-config.json 的 secondary_tiers[0]，bucket 使用 kv-tier1，并设置 PYTHONPATH 指向已安装的 kvs3。mocks3 管理接口：

~~~bash
curl -fsS http://127.0.0.1:9100/_mock/healthz
curl -fsS http://127.0.0.1:9100/_mock/faults
curl -fsS -X POST -H 'Content-Type: application/json' --data-binary @rules.json \
  http://127.0.0.1:9100/_mock/faults
curl -fsS -X DELETE http://127.0.0.1:9100/_mock/faults
~~~

## 6. 部署拓扑 B：真实 RustFS（Tier-2 / 生产参考）

### 6.1 RustFS 客户端快速门禁

~~~bash
# 凭据文件格式：{"access_key_id":"...","secret_access_key":"...","session_token":null}
chmod 600 /etc/kvs3/creds.json
KVS3_TIER2_ENDPOINT=http://<rustfs-host>:9000 \
KVS3_TIER2_BUCKET=kv-<model> \
KVS3_TIER2_CREDS_FILE=/etc/kvs3/creds.json \
KVS3_TIER2_CATALOG_URL=http://<kvcat-host>:7070 \
tests/env/tier2.sh check
~~~

tier2_check.py 会检查 TCP 连通、拒绝 kv//bad 与 /kv/leading-bad、20 MiB PUT/GET、lockless 桶配置（可选 env KVS3_LOCKLESS_BUCKETS）与 kvcat healthz。也可直接用环境变量 AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY 替代凭据文件。

### 6.2 RustFS 存储机

仓库模板：deploy/rustfs/（基线 RustFS 1.1.0；RustFS 1.0.7 可用兼容模式运行同一脚本）：

- rustfs.env -> /etc/default/rustfs：卷路径、erasure、durability、线程、lockless 桶列表；凭据只经 `RUSTFS_ACCESS_KEY_FILE` / `RUSTFS_SECRET_KEY_FILE`（`/run/credentials/rustfs.service/...`）提供，`RUSTFS_ADDRESS` 只绑定存储网卡，`RUSTFS_CONSOLE_ENABLE=false`
- rustfs.service -> /etc/systemd/system/rustfs.service：`LoadCredential` 下发两个源文件，`ExecStartPre=+/usr/local/lib/kvs3/check-credentials.sh files ...` 在启动前检查源文件（只读源文件，不读 `/run/credentials/`，兼容 systemd 247–251）
- check-credentials.sh：`files` 检查缺失/默认值/占位值/长度/明文变量冲突；`probe` 用公开默认凭据请求端点并要求 403；均以 78 退出且不打印密钥
- iam-init.sh：创建/更新两个最小权限账号与策略，把 `kv-*` 替换为具体数据桶与 temp 桶，生成/复用密钥并以 0600 写入文件且不回显；支持 `--rotate`、`--migrate-epoch`、`--policy-dir`（404 时打印等价手工步骤并以 78 退出）
- sysctl.conf、limits.conf、irq.sh：网络/句柄/NUMA IRQ（irq.sh 按 /sys/class/net/<nic>/device/msi_irqs 枚举中断并分配到 NUMA 节点 cpulist 中的 CPU；注意 irqbalance 会覆盖绑定）
- bucket-init.sh：首先执行默认凭据 `probe`；创建 kvcat-meta（在循环之前、保持 strict）与数据桶，设置 bucket durability/etag（RustFS 1.1.0 admin API）与 lifecycle（仅 AbortIncompleteMultipartUpload，覆盖移除旧 30 天 Expiration）；凭据只经 curl `-K -` 标准输入与 aws 子 shell 环境变量提供；需要 aws CLI、curl>=8、python3（或 jq）与管理员账号；环境变量：
  RUSTFS_ENDPOINT、RUSTFS_ADMIN_AK、RUSTFS_ADMIN_SK、KVS3_BUCKETS、KVS3_DURABILITY_MODE（默认 file-sync）、KVS3_RUSTFS_COMPAT_1_0（1.0.7 兼容模式）

按以下五步完成初始化；`RUSTFS_ADDRESS` 只绑单一地址后，用 `127.0.0.1` 访问的旧脚本会失败，请统一使用存储网卡地址：

~~~bash
# 第 1 步：生成 root 凭据文件（root:root 0400；不要写明文环境变量）
sudo install -d -m 0700 -o root -g root /etc/rustfs/credentials
sudo sh -c 'umask 077; openssl rand -hex 16 > /etc/rustfs/credentials/access-key; \
  openssl rand -hex 32 > /etc/rustfs/credentials/secret-key; \
  chmod 0400 /etc/rustfs/credentials/access-key /etc/rustfs/credentials/secret-key'
sudo install -D -m 0755 deploy/rustfs/check-credentials.sh /usr/local/lib/kvs3/check-credentials.sh
sudo cp deploy/rustfs/rustfs.env /etc/default/rustfs
sudo cp deploy/rustfs/rustfs.service /etc/systemd/system/rustfs.service
# 按实际环境修改 /etc/default/rustfs 的 RUSTFS_VOLUMES（主机名须解析到 RUSTFS_ADDRESS）与 RUSTFS_ADDRESS（存储网卡地址）

# 第 2 步：启动 RustFS，并确认公开默认凭据已被拒绝
sudo systemctl daemon-reload && sudo systemctl enable --now rustfs
sudo systemctl status rustfs --no-pager
/usr/local/lib/kvs3/check-credentials.sh probe http://<rustfs-host>:9000   # 必须返回 403

# 第 3 步：初始化桶（管理员凭据只从 0400 文件读入，勿留在命令历史上）
export RUSTFS_ENDPOINT=http://<rustfs-host>:9000
export RUSTFS_ADMIN_AK="$(sudo cat /etc/rustfs/credentials/access-key)"
export RUSTFS_ADMIN_SK="$(sudo cat /etc/rustfs/credentials/secret-key)"
KVS3_BUCKETS="kv-llama31-70b" deploy/rustfs/bucket-init.sh
# RustFS 1.0.7 兼容模式（探测/跳过不支持的 durability/etag admin 路由，打印 WARN，仍建桶和配置生命周期）：
KVS3_RUSTFS_COMPAT_1_0=1 KVS3_BUCKETS="kv-llama31-70b" deploy/rustfs/bucket-init.sh

# 第 4 步：创建最小权限账号与策略（写入 /etc/kvs3/creds.json 与 /etc/kvs3/kvcat.env，均 0600）
KVS3_BUCKETS="kv-llama31-70b" deploy/rustfs/iam-init.sh
# 可选：KVS3_TEMP_BUCKET=kv-temp-<model> 同时纳入 kv-* 模板；重复执行只更新策略不换密钥；
# --rotate 才更换密钥；迁移期读旧 _epoch.json 用 --migrate-epoch（完成后去掉该选项重跑）；
# 收紧后出现 403 可用 --policy-dir deploy/iam/archive 恢复旧策略；管理接口 404 时脚本打印手工步骤并退出 78。

# 第 5 步：把 root 凭据备份到离线保管，此后不再用于日常操作
unset RUSTFS_ADMIN_AK RUSTFS_ADMIN_SK
# 将第 1 步的两个文件另存到离线密码库；主机上的 /etc/rustfs/credentials/ 0400 文件保留给
# systemd LoadCredential 重启使用，日常桶操作/引擎/kvcat 只用第 4 步生成的最小权限账号。
~~~

IAM：deploy/iam/instance-policy.json（实例账号：`kv/*` Get/Put/Abort、`_ns/*` Get/Put、数据桶无条件 ListBucket、元数据桶仅 `snap-latest` Get），deploy/iam/kvcat-policy.json（kvcat 账号：`kv/*` Get/Delete、`_ns/*` Get、数据桶与 meta 桶无条件 ListBucket、`_epoch/*` Get/Put、`kvcat-meta/kvcat-meta/kv-*/*` Get/Put/Delete，并用显式 Deny 禁止删除 `LEASE` 与 `RULES`；不授权 kvcat 访问 `seg/*`/`seg2/*`，instance 策略含可选 `seg/*` Put/Delete（仅 `features.segment_v1_unsafe=true` 时使用），`seg2/*` 在 R5.5 前不授权；参数化说明见 deploy/iam/README.md）。ListBucket 不加 s3:prefix 条件，使缺失对象返回 404 而不是 403。请用 `iam-init.sh` 或真实 IAM 管理工具创建对应账号，不要把密钥写入仓库；旧策略保留在 `deploy/iam/archive/`。

### 6.3 kvcat 节点

~~~bash
sudo cp target/release/kvcat /usr/local/bin/kvcat
sudo install -d -m 0750 -o root -g kvs3-kvcat /etc/kvs3
sudo cp deploy/kvcat/kvcat.toml /etc/kvs3/kvcat.toml
sudo cp deploy/kvcat/kvcat.service /etc/systemd/system/kvcat.service
# 生成 token 并交给运行用户（kvcat.service 以 User=kvs3-kvcat 运行；0600 必须属主为 kvs3-kvcat）
sudo install -m 0600 -o kvs3-kvcat -g kvs3-kvcat /dev/null /etc/kvs3/kvcat.token
sudo install -m 0600 -o kvs3-kvcat -g kvs3-kvcat /dev/null /etc/kvs3/kvcat-admin.token
sudo sh -c 'umask 077; openssl rand -hex 32 > /etc/kvs3/kvcat.token; chown kvs3-kvcat:kvs3-kvcat /etc/kvs3/kvcat.token'
sudo sh -c 'umask 077; openssl rand -hex 32 > /etc/kvs3/kvcat-admin.token; chown kvs3-kvcat:kvs3-kvcat /etc/kvs3/kvcat-admin.token'
# 必需：/etc/kvs3/kvcat.env（kvcat.service 使用 EnvironmentFile=，缺失即启动失败；0600，属主 root 或 kvs3-kvcat）
# 写入 AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY（IAM 步骤生成的最小权限 kvcat 账号）
sudo install -m 0600 -o root -g kvs3-kvcat /path/to/kvcat.env /etc/kvs3/kvcat.env
sudo systemctl daemon-reload
sudo systemctl enable --now kvcat
journalctl -u kvcat -f
# 预期启动日志：
# kvcat loaded N persisted namespace(s)
# kvcat startup reconcile: M namespace(s)
# kvcat listening on 127.0.0.1:7070（多机为配置的 listen 地址）
~~~

- kvcat 启动时加载持久化命名空间（state-latest.zst + 校验并 replay 增量 WAL wal-latest.zst；WAL 损坏/base_seq 或 base_state_id 校验失败时打印 warning 并忽略 WAL，仅用 base state），并扫描数据桶 kv/ 前缀对账，自动发现/收编已有有效对象；对账不再收编 Tomb（跳过 Present/Tomb 状态），只有 404 HEAD 结果才隔离/删除。关闭流程仍执行全量 state+snapshot 持久化。
- 若 GPU 节点与 kvcat 不在同一主机，将 listen 显式绑定到内网可达地址（如 0.0.0.0:7070），并限制安全组/防火墙只允许 GPU 节点访问；默认 127.0.0.1:7070 仅本机可达。
- 健康与指标：/v1/healthz、/metrics 无需鉴权；/v1/ns/<ns_id>/snapshot 等数据面路由需 data token Bearer；kvcat-meta 桶保存状态/快照/epoch，需持久化且不要与数据桶混淆。

### 6.4 GPU 节点（vLLM）

以当前配置的 1.5B / RTX 4090 为例（生产按模型/显存调整 --block-size、--max-model-len、--gpu-memory-utilization）：

~~~bash
# 1) 解包 wheel 到 /opt/kvs3/site（或 pip install 到 vLLM venv）
# 2) 准备凭据（0600，属主=vLLM 运行用户；容器内为 2000:0，不能用 root:root 0600）
sudo install -m 0600 -o <vllm-user> -g <vllm-group> /path/to/creds.json /opt/kvs3/env/rustfs-creds.json
# 3) 准备共享 vllm-config.json（复制 deploy/vllm/*.json 模板，替换 endpoint/bucket/model_fp/credentials_file）
# 4) 启动
export PYTHONPATH=/opt/kvs3/site
export PATH=/opt/deepseek/venv/bin:$PATH
export HF_HUB_OFFLINE=1
export VLLM_USE_MODELSCOPE=false
CFG=$(cat /opt/kvs3/env/vllm-config.json)
nohup /opt/deepseek/venv/bin/vllm serve /opt/deepseek/models/DeepSeek-R1-Distill-Qwen-1.5B \
  --served-model-name qwen-kvs3 \
  --host 127.0.0.1 --port 8001 \
  --max-model-len 4096 \
  --block-size 16 \
  --gpu-memory-utilization 0.45 \
  --enforce-eager \
  --enable-prefix-caching \
  --prefix-caching-hash-algo sha256_cbor \
  --kv-transfer-config "$CFG" \
  --trust-remote-code > /opt/kvs3/logs/vllm-a.log 2>&1 &
~~~

关键点：

- model_fp 先用 python -m kvs3.tools.fingerprint 生成；同一模型的所有实例必须一致。
- cpu_bytes_to_use 是 vLLM 主层实际占用的内存（跨 worker/进程共享），并会在 /dev/shm 创建 mmap（约等于该值 + 元数据开销）；确保容器/主机内存与 /dev/shm 足够，否则可能通过 health 后被 OOM。
- PYTHONPATH=/opt/kvs3/site 必须让 EngineCore 进程也能 import kvs3.vllm_tier（vLLM 多进程启动会继承 env）。
- 各实例 kv_connector_extra_config.secondary_tiers[0] 的 catalog_url 必须指向可达 kvcat；共享同一 bucket 与 namespace 才能跨实例复用。catalog_token_file 为 data token 文件（0600），catalog_meta_bucket 与 kvcat_meta_bucket 必须一致。
- 真实 vLLM 0.35.0 适配（已在当前代码包含）：2D primary view 行数、tokens_per_chunk = tokens_per_hash * blocks_per_chunk、OffloadingConfig 字段、OffloadingMetricMetadata/OffloadingConnectorStats、config_info_keys classmethod、job.chunk_ids numpy 转 int、backpressure detector 属性读取；kv_load_failure_policy=recompute 必须保留。
- 如果需要放行更大的 prompt/慢链路，才调大 read_policy.deadline_floor_ms/ttft_budget_s/breaker.p99_s；生产按实际 T0.7 标定值，不要沿用 benchmark 覆盖值。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
- 可选 off-thread polling 开关：vLLM 环境变量 `KVS3_OFF_THREAD_POLLING=1|true|on`（默认关闭，其它值关闭）会置位 `RustFSKVTier.tolerates_off_thread_polling`；不需要时 unset/设 0 重启即可。

若启用 segment 打包（默认关闭）：在 tier 配置 `io` 中设置 `"segment_max_chunks": 8`（>=2 才启用，且仅 `rdma.mode=http` 生效）、可选 `"segment_max_bytes": 268435456`（默认 256 MiB，0 归一为 256 MiB）与 `"segment_gap_max_rows": 4`（0 仅合并连续行）；例如 `"io": {"threads": 10, "max_inflight_reads": 32, "max_inflight_puts": 3, "segment_max_chunks": 8}` 不新增其它必填项。启用前确认 kvcat 已升级并提供 `/v1/ns/<ns>/segmap`，且所有读写引擎均已升级（旧引擎读 segment 数据会按 legacy key 404 并可能误标 absent；旧 kvcat 缺 segmap 会让新引擎 GET 整 job `FAIL_TRANSIENT`，滚动升级期间保持 `segment_max_chunks=0`）。回滚只需 `segment_max_chunks=0` 重启（已发布 segment 的 chunk 由 kvcat GC/refcount 与 1h 孤儿 reconcile 处理；读取回滚需保留能读 segmap 的引擎或等待 chunk 过期）。segment 分组在 durability 变化处断开并按组 durability 选桶/头；segment PUT 失败会 best-effort 删除唯一 segment key 后自动回退逐 key legacy PUT（废弃 segment 字节计入 `put_orphan_bytes`）；GET Range 被服务器/代理忽略返回 200 时仍可读但会放大带宽，详见 docs/architecture.md 与 docs/ops-runbook.md。

### 6.4.1 可选 RDMA（RustFS NIXL；部署切换）

- **开关**：tier 配置 `rdma.mode: "http" | "get" | "rdma"`（默认 `http`；`rdma` 支持别名 `all`）；或部署环境变量 `KVS3_TRANSPORT_MODE=http|get|rdma`（别名 `off/on/all`，覆盖配置文件，非法值启动报错）。
  - `http`：全部 GET/PUT 走 HTTP；
  - `get`：仅 GET 用 RDMA，PUT 走 HTTP；
  - `rdma`：GET + 安全 multipart RDMA PUT（自动 HTTP 回退）。
  回滚：设置 `KVS3_TRANSPORT_MODE=http` 重启即可，无需改 JSON。
- 服务端：RustFS 以 `--features nixl` 构建并设置 `RUSTFS_NIXL_ENABLE=true`（NIXL 1.5.x 服务端 + UCX 插件，需无损网络/PFC 与 `LimitMEMLOCK=infinity`；见 RustFS 官方 `nixl-s3-over-rdma` 文档）。
- 客户端：安装 NIXL 1.6 C API（`libnixl_capi.so` + `libplugin_UCX.so`）并确保位于动态链接器搜索路径（`LD_LIBRARY_PATH`）；tier 配置 `rdma: {"mode": "rdma", "agent_name": null, "transfer_timeout_ms": 60000, "release_margin_ms": 5000, "require": false, "adaptive_fallback": true, "decline_threshold": 5, "fallback_cooldown_ms": 30000}`（旧字段 `enabled`/`put_enabled` 仍兼容）。引擎启动时注册整个 slot region。
- 自适应回退：`adaptive_fallback=true` 且 `decline_threshold>0` 时，连续 decline/HTTP fallback/uncertain/本地头生成失败达到阈值后进入降级（GET/PUT 均暂时回退 HTTP，`rdma_degraded`=1）；`fallback_cooldown_ms` 后 half-open 探测，成功恢复、失败重新计时。`adaptive_fallback=false` 或 `decline_threshold=0` 关闭；降级不缩短 uncertain 的 `transfer_timeout_ms + release_margin_ms` 安全等待窗口。
- GET：发送 `x-rustfs-nixl-agent/metadata/buffer`，RustFS 直接写槽位并返回 `x-amz-rdma-reply`/`x-amz-rdma-bytes-transferred`；无 reply 走普通 HTTP body，501/decline 重试 plain HTTP；不确定失败通过 `release_token`/`deferred_release` 延迟释放槽位（`transfer_timeout_ms + release_margin_ms`）。
- PUT（mode=rdma）：**绝不直接 PutObject RDMA**（服务端拒绝时空体会覆盖为 0 字节对象）。流程：CreateMultipartUpload(HTTP) → UploadPart(RDMA 三头、空体、从槽位 NIXL READ) → 校验 `x-amz-rdma-reply:200` + `x-amz-rdma-bytes-transferred == row_bytes` + ETag → CompleteMultipartUpload(HTTP)；拒绝/忽略/字节不符/4xx 则 Abort + 普通 HTTP PutObject 回退；UploadPart 不确定超时需在任务内等待 `transfer_timeout_ms + release_margin_ms` 关闭源缓冲读取窗口后再 abort/回退，PUT 不带 release_token。Complete 5xx/超时按失败处理不重复写。
- 无库/无 UCX/拒绝时自动回退 HTTP（`require=true` 且 mode!=http 时启动失败；mode=http 不初始化 NIXL）；指标见 `vllm:kv_offload_rustfs_rdma_*`（`rdma_mode/rdma_enabled/rdma_degraded/rdma_get_objects/rdma_get_bytes/rdma_put_objects/rdma_put_bytes/rdma_put_fallbacks/rdma_put_declines/rdma_put_uncertain/rdma_fallbacks/rdma_declines/rdma_uncertain/rdma_pending_releases`）。
- 校验：RDMA GET 成功不要求 HTTP `Content-Length == row_bytes`（服务端回复 Content-Length=0），改为校验 `x-amz-rdma-bytes-transferred == row_bytes` 与响应返回的 `x-amz-meta-kv-*`，并在响应后对槽位重算 xxh3/MAC。

### 6.5 两主机 + 真实 RustFS 的映射占位示例

部署相关参数必须使用实际环境的值（以下均为占位符，公开文档不记录真实内网地址/主机名/凭据）：

| 项 | 占位示例 |
|---|---|
| 实例 A | <gpu-host-a>，内网 <gpu-a-ip>，vLLM A 127.0.0.1:8001，kvcat <kvcat-bind>:17070 |
| 实例 B | <gpu-host-b>，内网 <gpu-b-ip>，vLLM B 127.0.0.1:8002 |
| RustFS | <rustfs-host>:9000（例如测试用 1.0.7 兼容实例；基线 1.1.0） |
| SSH 中继（可选） | 无直连路由时使用 relay_client.py + relay_agent.py，远端监听 127.0.0.1:19200，转发到 <rustfs-host>:9000 |
| 配置目录 | 两主机 /etc/kvs3/；vllm-config.json、kvcat.toml、creds.json（0600，属主=vLLM 运行用户/容器 2000:0）、kvcat.token（0600，属主=kvs3-kvcat 或容器 2000:0）、kvcat.env（0600，必需）、vllm-config.mock.json（回滚用） |
| benchmark 桶 | kv-<benchmark> / kvcat-meta（测试桶名按环境设置；不以真实环境值硬编码） <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 --> |
| 运行脚本 | 按目标主机实际部署脚本管理；/opt/kvs3/ 或 /etc/kvs3/ 下只存 0600 凭据 |

中继注意事项（非常重要）：

- relay_client.py 必须使用当前修复版：socket.create_connection(..., timeout=10) 后要执行 s.settimeout(None)；否则空闲 10s 会断开转发连接，vLLM 连接池复用 stale 连接会触发 verify_fail(len) 并误墓碑化。 <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
- 中继重启顺序：先 kill 本机 relay_client 和远端占用 19200/tcp 的旧 relay_agent.py（如 fuser -k 19200/tcp），再启动新 client/agent，避免端口争抢。
- 慢速中继链路仅用于功能 e2e/受限 benchmark；评估大模型收益必须按生产直连网络（100GbE/RDMA）假设与 T0.7 标定。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->

## 7. 验证与健康检查

### 7.1 启动后检查

~~~bash
# kvcat
curl -fsS http://<kvcat-host>:7070/v1/healthz
curl -fsS http://<kvcat-host>:7070/metrics | grep -E 'kvs3_kvcat_(objects|instances_active|tombstones|claim_conflicts_total|orphans|grace_violation_total) '
curl -fsS -H "Authorization: Bearer $(cat /etc/kvs3/kvcat.token)" \
  http://<kvcat-host>:7070/v1/ns/<ns_id>/snapshot | head -c 200

# vLLM 实例
curl -fsS http://127.0.0.1:8001/health
curl -fsS http://127.0.0.1:8001/metrics | grep -E 'kv_offload_(rustfs|tiering)'
# 重点指标：kv_offload_tiering_chunk_hits_total / read_bytes_total /
# promotion_latency_seconds / rustfs_request_seconds / bytes_total /
# verify_fail_total / absent_keys / breaker_state / catalog_lag_seconds /
# rdma_degraded（scratch prefetch 已移除，无 prefetch_* 指标）
# 写放大/孤儿：put_attempts / put_attempt_bytes / put_orphan_bytes / put_physical_wa /
# put_temp_objects / put_durable_objects / write_durability_temp
# segment（启用时）：put_seg_objects / put_seg_chunks / put_seg_fallbacks /
# get_seg_requests / get_seg_chunks / get_seg_range_ignored / get_seg_map_fail
# kvcat: objects / instances_active / tombstones / claim_conflicts_total / grace_violation_total
~~~

- 配置静态校验：python -m kvs3.tools.lint --config ... [--fleet ...]
- 键名冒烟：python -m kvs3.tools.smoke_keyname ...
- 存储门禁：tests/env/tier2.sh check（或 python tests/env/tier2_check.py）
- 真实 e2e 请求样例（需 prompt 覆盖至少 1 个完整 chunk 且 >= min_store_prompt_tokens）：

~~~bash
curl -sS http://127.0.0.1:8001/v1/chat/completions -H 'Content-Type: application/json' -d '{
  "model":"qwen-kvs3",
  "messages":[{"role":"user","content":"long prompt ..."}],
  "max_tokens":16,"temperature":0.0,"seed":1,
  "kv_transfer_params":{"kvs3":{"class":"shared"}}
}'
# A store 完成后（kvcat snapshot/对象出现）等待 delta（真实 e2e 约 2s），再向 B 发同一请求； <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
# 期望：B 指标 tiering_chunk_hits_total 增加、read_bytes_total 增加、输出与 A 逐 token 一致。
~~~

- 重启 kvcat 后观察 loaded ... persisted namespace(s) 与 startup reconcile: ... namespace(s)；若只有已存在对象而 kvcat 是空白状态，引擎发布的新对象可通过 kv/ 前缀 LIST 被发现/收编（对账只收编有效孤儿对象，不重新收编 Tomb）。

## 8. 升级、回滚与故障排查

### 8.1 升级顺序

1. 构建并测试 Rust/wheel：cargo fmt --check、clippy -D warnings、cargo test --workspace、Python unit（100% 行/分支覆盖）与 contract/engine/e2e。 <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
2. 部署二进制/wheel：kvcat、mocks3、/opt/kvs3/site（或 venv）；确保 kvcat 与 engine wheel 版本匹配（本轮新增 read_demand、pending_writes 等行为修复，需同时升级）。
3. 停/启顺序建议：先停 vLLM 实例（stop_vllm.sh），必要时升级 kvcat 并重启，再启动 vLLM A/B；确认 kvcat instances_active、B filter_keys、catalog_lag_seconds。
4. RustFS 升级按 docs/ops-runbook.md 的 P0 门禁执行；升级模型权重必须更换 model_fp/namespace（weights_epoch=fenced 时走 epoch 栅栏）。

### 8.2 回滚

- 实例级：kvcat 管理接口设置 flags（需 admin token），或 vLLM 主机 /run/kvs3/disable 开关文件（引擎 1s 轮询）： <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  ```bash
  curl -fsS -X POST -H "Authorization: Bearer $(cat /etc/kvs3/kvcat-admin.token)" \
    -H 'Content-Type: application/json' -d '{"read_enabled":false,"write_enabled":false}' \
    http://<kvcat-host>:7070/v1/admin/instances/<id>/flags
  ```
- 命名空间退役：`curl -fsS -X POST -H "Authorization: Bearer $(cat /etc/kvs3/kvcat-admin.token)" http://<kvcat-host>:7070/v1/admin/ns/<ns>/retire`。
- 请求级：请求 kv_transfer_params.kvs3.class="never" 或 max_load_tokens=0。
- 配置级：测试环境备份 /opt/kvs3/env/vllm-config.mock.json + /opt/kvs3/env/kvcat.toml；停真实 RustFS 配置后覆盖 vllm-config.json，启动 mocks3 + kvcat（mock）；或移除 secondary_tiers（重启 vLLM）。
- 数据级：切换 tenant_partition 或 weights_epoch/namespace，旧数据退役；不要跨模型复用旧桶/旧 namespace。

### 8.3 常见问题

| 现象 | 原因/处理 |
|---|---|
| credentials_file: permissions must be 0600 / must be owned by the running user | chmod 600 并确认属主为启动 vLLM 的用户；不要把 AK/SK 写进 JSON（kvs3-lint 会报） |
| ConfigError: deadline_cap_ms must be <= 50000 / floor <= cap / prefill_cost is required | 按 docs/config-reference.md 修正；benchmark 覆盖值不可超校验上限 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 --> |
| HttpsUnsupported | 最小 HTTP/1.1 客户端仅支持 http://；改用内网 HTTP endpoint 或实现/代理 TLS 后再启用 |
| vLLM 启动成功但随后 OOM | cpu_bytes_to_use 占用真实内存并生成 /dev/shm/vllm_offload_*.mmap；增加主机内存与 /dev/shm 或降低该值；调大就绪探针超时 |
| 端口冲突（9100 已被 node_exporter 占用等） | mocks3 改用 19100，kvcat 改用 17070；同步修改 vLLM 配置 endpoint/catalog_url 与 kvcat.toml |
| 冷读 decision="admission" 拒绝 | 检查 read_share_bytes_per_s/b_share 与 ttft_budget_s、deadline_floor_ms；慢链路仅用于测试时放宽，生产按 T0.7 标定；本轮已修复 heartbeat read_demand 反馈坍缩 |
| 空闲 10s 后 verify_fail{reason="len"} / 误墓碑化 | 检查是否使用修复版 relay_client.py（settimeout(None)）以及 engine wheel 包含 stale-pool 重试修复；无中继直连时检查 RustFS 是否关闭 idle keep-alive <!-- no-claim: 配置默认值/机制说明，非性能结论 --> |
| 超过 32 chunk 的 prompt 尾部未落盘 | 确认 engine/Python 包含 pending_writes / maybe_present_for_write 修复（写侧 L3/L4 跨异步 PUT job 的 prefix closure） |
| kvcat 重启后对象数/墓碑变化 | kvcat 启动会 LIST kv/ 发现 namespace 并对账收编有效孤儿对象；对账跳过 Present/Tomb（不重新收编 Tomb），仅对 404 HEAD 隔离/删除；引擎读时仍会重新 xxh3 校验 |
| kvcat 不可达时 vLLM 启动成功但读/写降级 | 预期行为：日志会出现 background init failed: snapshot unavailable / lookup not_ready / L0 drop，请求重算；kvcat 恢复后自动重连，等待 delta/snapshot 同步 |
| 测试环境 start_vllm_* 脚本卡住/旧进程残留 | 脚本会匹配端口进程；先 stop_vllm.sh，必要时手动清理 VLLM::EngineCore；不要用会匹配到 SSH 命令自身的 pkill -f 写法 |

## 9. 敏感信息与运维记录

- 真实 AK/SK 与 token 只保存在权限 0600 的凭据/密钥文件中（或生产密钥管理服务），公开仓库文档不记录明文凭据或真实内网地址。
- 生产上线前请按 dev-docs/kvs3-dev-plan.md 的 G0/G1 门禁完成 T0.7 标定、kvs3-lint、tier2 门禁与真实 vLLM e2e/benchmark 回归。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->

## 只读自检（doctor）

部署后先运行只读自检：镜像内用 `docker run --rm <image> doctor`，或主机上用
`python3 scripts/kvs3_doctor.py --endpoint ... --bucket ... --creds-file ...`。
检查项与退出码见 docs/ops-runbook.md（EN-13）；不会写业务键，探针键仅可能留在
`kv/_kvs3_probe/<inst16>`。详见 docs/ops-runbook.md。
