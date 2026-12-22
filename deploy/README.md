# deploy/ 部署文件映射与使用说明

> 完整安装/部署步骤见 docs/install-deploy.md；字段校验规则见 docs/config-reference.md；
> 不同模型适配优先使用 python -m kvs3.tools.configure（plan/generate/check，见 docs/model-adaptation.md 第 0 节）。
> 本目录中的模板按方案基线（RustFS 1.1.0、vLLM 0.35.0 形态）编写；实际部署前必须替换尖括号/示例值（endpoint、bucket、model_fp、凭据路径、CPU 亲和性、卷路径）。

## 文件映射

| 本目录文件 | 目标路径/用途 | 说明 |
|---|---|---|
| rustfs/rustfs.env | /etc/default/rustfs | RustFS 1.1.0 默认环境：卷、erasure、durability、线程、lockless 桶列表、mimalloc 等 |
| rustfs/rustfs.service | /etc/systemd/system/rustfs.service | systemd 单元（读取 /etc/default/rustfs，启动 /usr/local/bin/rustfs /mnt） |
| rustfs/sysctl.conf | /etc/sysctl.d/99-rustfs.conf | 网络缓冲/拥塞控制等（按实际网卡/交换机确认后应用） |
| rustfs/limits.conf | /etc/security/limits.d/99-rustfs.conf | 文件句柄限制（配合 LimitNOFILE=1048576） |
| rustfs/irq.sh | 运维脚本 | NIC IRQ/NUMA 绑定参考；按实际 PCIe/NUMA 拓扑修改后执行 |
| rustfs/bucket-init.sh | 桶初始化脚本 | 需要 aws CLI；创建数据桶与 kvcat-meta，配置 durability/etag/lifecycle；env：RUSTFS_ENDPOINT、RUSTFS_ADMIN_AK、RUSTFS_ADMIN_SK、KVS3_BUCKETS |
| kvcat/kvcat.service | /etc/systemd/system/kvcat.service | kvcat systemd 单元；可选 EnvironmentFile=/etc/kvs3/kvcat.env（AWS 凭据） |
| kvcat/kvcat.toml | /etc/kvs3/kvcat.toml | kvcat 配置模板（20 盘 statvfs + smart_log；单机/测试环境按第 6 节检查） |
| iam/instance-policy.json | S3/IAM 策略 | vLLM 实例账号：kv/* GET/PUT，_ns/* 与 kvcat-meta/* GET |
| iam/kvcat-policy.json | S3/IAM 策略 | kvcat 账号：kv/* GET/PUT/Delete、kv/ LIST、meta 桶读写 LIST |
| vllm/llama31-8b.json | vLLM --kv-transfer-config | 8B 模板（bucket kv-llama31-8b，block_size 128） |
| vllm/llama31-70b.json | vLLM --kv-transfer-config | 70B 模板（bucket kv-llama31-70b，block_size 64） |
| vllm/qwen3-32b.json | vLLM --kv-transfer-config | Qwen3-32B 模板（bucket kv-qwen3-32b） |
| vllm/dsv3.json | vLLM --kv-transfer-config | DeepSeek-V3 模板（bucket kv-dsv3，block_size 256；MLA 相关配置按实际 vLLM 字段核对） |
| vllm/session-pool.json | vLLM --kv-transfer-config | 会话池示例（offload_prompt_only=false，session_decode_blocks=true，使用 kv-llama31-70b） |
| vllm/obj-baseline.json | 对照基线配置 | vLLM 内置 obj 层基线（非 kvs3；用于 T0.6 对照） |
| docker/Dockerfile | 镜像定义 | vLLM 0.35.0 + kvs3 多阶段镜像（builder 在 pinned base 内构建，runtime 只复制产物） |
| docker/build-image.sh | 镜像构建/打包脚本 | 默认构建并输出 tar.gz+sha256；支持 --prebuilt --offline、--push |
| docker/rootfs/ | 镜像内脚本 | kvs3 CLI、kvs3-entrypoint、kvs3-serve、内置模板/说明 |
| docker/README.md | 镜像部署手册 | 两机 pull/load + docker exec plan/generate/serve/check 全流程 |

## 部署前必改项

1. 所有 vllm/*.json 中的 endpoints、bucket、catalog_url、credentials_file、namespace.model_fp（必须用 python -m kvs3.tools.fingerprint 生成）。
2. deploy/kvcat/kvcat.toml 中的 s3_endpoint、s3_bucket、kvcat_meta_bucket、volumes、access_key/secret_key 或改用环境变量。
3. deploy/rustfs/rustfs.env 中的 RUSTFS_VOLUMES、RUSTFS_LOCKLESS_CACHE_BUCKETS 与磁盘/NIC/NUMA 参数；bucket-init.sh 的 KVS3_BUCKETS。
4. 凭据文件权限严格 0600 且属主为运行服务用户；不要把 AK/SK 写入 JSON 配置或提交到仓库。
5. 生产/跨主机拓扑中 kvcat listen 绑定内网可达地址，RustFS 与 kvcat 端口限制到 GPU 节点安全组。

## 测试环境与模板的差异提示

- 当前真实 e2e 测试环境（两台 RTX 4090 + RustFS 1.0.7 host245）未使用 deploy/vllm 模板原值，而是 /opt/kvs3/env/vllm-config.json 经脚本生成后调整：
  bucket=kv-kvs3-bench4（benchmark）/kv-kvs3-2host-final（旧 e2e）、endpoints=http://127.0.0.1:19200（SSH 中转）、
  cpu_bytes_to_use=536870912、io.threads=4、write_policy.admission=always、min_store_prompt_tokens=16、min_load_tokens=16，
  benchmark 覆盖 deadline_floor_ms=30000/deadline_cap_ms=50000/ttft_budget_s=60/breaker.p99_s=120。
- 这些测试覆盖值不要带回生产模板；生产使用 deploy/vllm/*.json 并按 dev-docs 的 T0.7 标定回填 a、b、S_i、deadline/背压阈值。
- 原测试主机上 deepseek-r1.service（端口 80）已停用释放 GPU；恢复方式见 docs/install-deploy.md。
