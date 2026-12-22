# kvs3 + vLLM 0.35 Docker 打包方案评审记录（2026-12-21）

## 背景

目标：将 vLLM 0.35.0 与 kvs3 封装进单个可拉取镜像；将 `configure plan`、
`configure generate -> vllm-config.json`、vLLM 启动、启动后 `configure check`
封装为可直接 `docker exec` 执行的指令，并交付可直接执行的镜像构建/打包脚本。

## 独立方案与评分

四个子代理独立提出方案后，由 @oracle 审核验证并独立评分（满分 100）：

| ID | 方案 | 得分 | 结论 |
|---|---|---|---|
| 1 | Monolith build-in-base（基础镜像内编译，单 wrapper） | 68 | 构建简单但版本事实有误、构建重、镜像带工具链、无 provenance |
| 2 | **Pinned digest + reproducible artifact layer** | **80** | **胜出** |
| 3 | Host-built artifacts + hold harness | 70 | UX 好但依赖宿主机 Python3.12/toolchain、无 digest pin |
| 4 | Non-root supervisor overlay | 68 | 隔离好但固定 UID+supervisor 复杂，无 mocks3 |

## 胜出方案（提案 2）及审核落地修正

- 使用官方 `vllm/vllm-openai:v0.35.0`，按完整 digest 锁定：
  `sha256:626d4b152473e627bf5e90e91e4e37a654e9e3701c27926e89acec55a6cc3c56`。
- 默认构建只依赖 Docker/buildx + 网络：Dockerfile builder stage 直接基于同一 pinned
  base 安装 Rust/maturin，在 base 内构建 kvs3 wheel、kvcat、mocks3，保证 Python ABI
  与 glibc 与运行镜像完全一致；runtime stage 只复制产物和轻量 wrapper。
- 轮子校验强制检查 `kvs3/tools/configure.py`、`_native.abi3.so`、无 `__pycache__`
  （旧 `/tmp/opencode/kvs3dist` wheel 缺少 configure.py，禁止静默复用）。
- 镜像默认以 `kvs3 hold` 常驻，所有操作通过 `docker exec`：
  - `kvs3 configure plan ...`
  - `kvs3 configure generate ... --out /etc/kvs3/vllm-config.json`
  - `kvs3 serve <vllm serve args...>`（自动注入 `--kv-transfer-config` 与 prefix cache 参数）
  - `kvs3 configure check ... --runtime-log /var/log/kvs3/vllm.log` 或便捷 `kvs3 check`
- 默认保存 `docker save | gzip` tar 包及 sha256，便于两台 GPU 主机离线 `docker load`；
  可选 `--push`。
- `--ipc=host`（或足够 shm）运行，模型只读挂载；凭据文件 0600 且属主与容器 euid 一致
  （默认 root），serve 前执行 lint 预检。
- 保留 `mocks3` 便于离线测试。

## 落地文件

- `deploy/docker/Dockerfile`
- `deploy/docker/build-image.sh`
- `deploy/docker/rootfs/...`（kvs3 CLI、entrypoint、kvs3-serve）
- `deploy/docker/scripts/verify_wheel.py`
- `deploy/docker/README.md`
