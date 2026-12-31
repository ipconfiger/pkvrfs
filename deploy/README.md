# deploy/ 部署文件映射与使用说明

> 完整安装/部署步骤见 docs/install-deploy.md；字段校验规则见 docs/config-reference.md；
> 不同模型适配优先使用 python -m kvs3.tools.configure（plan/generate/check，见 docs/model-adaptation.md 第 0 节）。
> 本目录中的模板按方案基线（RustFS 1.1.0、vLLM 0.35.0 形态）编写；实际部署前必须替换尖括号/示例值（endpoint、bucket、model_fp、凭据路径、CPU 亲和性、卷路径）。

## 文件映射

| 本目录文件 | 目标路径/用途 | 说明 |
|---|---|---|
| rustfs/rustfs.env | /etc/default/rustfs | RustFS 1.1.0 默认环境：卷、erasure、durability、线程、lockless 桶列表、mimalloc；凭据只走 RUSTFS_ACCESS_KEY_FILE/SECRET_KEY_FILE，RUSTFS_ADDRESS 绑存储网卡，控制台关闭 |
| rustfs/rustfs.service | /etc/systemd/system/rustfs.service | systemd 单元（User=rustfs、Type=notify、沙箱；LoadCredential 下发 root 凭据文件，ExecStartPre 调用 check-credentials.sh files，再启动 /usr/local/bin/rustfs server） |
| rustfs/check-credentials.sh | /usr/local/lib/kvs3/check-credentials.sh | 凭据检查：files（缺失/默认/占位/长度/明文冲突）与 probe（公开默认凭据必须 403）；失败退出 78 且不打印密钥 |
| rustfs/sysctl.conf | /etc/sysctl.d/99-rustfs.conf | 网络缓冲/拥塞控制等（按实际网卡/交换机确认后应用） |
| rustfs/limits.conf | /etc/security/limits.d/99-rustfs.conf | 文件句柄限制（配合 LimitNOFILE=1048576） |
| rustfs/irq.sh | 运维脚本 | NIC IRQ/NUMA 绑定参考；按 /sys/class/net/<nic>/device/msi_irqs 枚举中断并分配到 NUMA 节点 cpulist 中的 CPU（注意 irqbalance 会覆盖绑定）；按实际 PCIe/NUMA 拓扑修改后执行 |
| rustfs/bucket-init.sh | 桶初始化脚本 | 先 probe 公开默认凭据；需要 aws CLI、curl>=8、python3（或 jq）；删除前不把凭据放命令行（curl -K - 与 aws 子 shell 环境）；创建 kvcat-meta（保持 strict）与数据桶，配置 durability/etag/lifecycle；env：RUSTFS_ENDPOINT、RUSTFS_ADMIN_AK、RUSTFS_ADMIN_SK、KVS3_BUCKETS、KVS3_DURABILITY_MODE、KVS3_RUSTFS_COMPAT_1_0 |
| rustfs/iam-init.sh | 账号/策略初始化脚本 | 先 probe；调用 add-canned-policy/add-user/set-user-or-group-policy；把策略中的 kv-* 替换为具体数据桶与 temp 桶；0600 写入凭据文件且不回显；幂等，支持 --rotate、--migrate-epoch、--policy-dir；404 时打印手工步骤并退出 78 |
| kvcat/kvcat.service | /etc/systemd/system/kvcat.service | kvcat systemd 单元（User=kvs3-kvcat、沙箱、RestartSec=1、RestartPreventExitStatus=78、StartLimitIntervalSec=0）；EnvironmentFile=/etc/kvs3/kvcat.env（必需，缺文件启动失败） |
| kvcat/kvcat.toml | /etc/kvs3/kvcat.toml | kvcat 配置模板（默认 127.0.0.1:7070、双 token 文件、20 盘 statvfs + smart_log；单机/测试环境按第 6 节检查） |
| iam/instance-policy.json | S3/IAM 策略 | vLLM 实例账号：kv/* GET/PUT，_ns/* GET/PUT，数据桶无条件 ListBucket，meta 桶仅 snap-latest GET |
| iam/kvcat-policy.json | S3/IAM 策略 | kvcat 账号：kv/* GET/Delete，_ns/* GET，数据桶与 meta 桶无条件 ListBucket，_epoch/* GET/PUT，kvcat-meta/kvcat-meta/kv-*/* GET/PUT/Delete，显式 Deny 删除 LEASE/RULES；不授权 kvcat 访问 seg/seg2（instance 策略含可选 seg/* Put/Delete） |
| iam/archive/*-7cf9893e36.json | 旧策略归档 | 收紧后 403 回滚用：iam-init.sh --policy-dir deploy/iam/archive |
| iam/README.md | IAM 模板说明 | §3.1 矩阵、参数化、Deny 说明与迁移/回滚（无 ListBucket prefix 条件） |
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

1. 所有 vllm/*.json 中的 endpoints、bucket、catalog_url、credentials_file、catalog_token_file、catalog_meta_bucket、namespace.model_fp（必须用 python -m kvs3.tools.fingerprint 生成）；catalog_meta_bucket 必须与 kvcat 的 kvcat_meta_bucket 一致。
2. deploy/kvcat/kvcat.toml 中的 s3_endpoint、s3_bucket、kvcat_meta_bucket、volumes、auth_token_file/admin_token_file；access_key/secret_key 建议改用环境变量（AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY）。
3. deploy/rustfs/rustfs.env 中的 RUSTFS_VOLUMES、RUSTFS_ADDRESS（存储网卡）、RUSTFS_LOCKLESS_CACHE_BUCKETS 与磁盘/NIC/NUMA 参数；/etc/rustfs/credentials/{access-key,secret-key}（root:root 0400）与 check-credentials.sh；bucket-init.sh / iam-init.sh 的 KVS3_BUCKETS（及可选 KVS3_TEMP_BUCKET）。RustFS 1.0.7 兼容环境设 KVS3_RUSTFS_COMPAT_1_0=1（跳过 durability/etag admin 设置并打印 WARN）；1.1.0 需要 admin 步骤全部成功，HTTP 200 非 JSON 会失败而不是静默跳过。
4. 凭据文件权限严格 0600 且属主为运行服务用户（生成 token 前先 umask 077）；不要把 AK/SK 写入 JSON 配置或提交到仓库。
5. 生产/跨主机拓扑中 kvcat listen 显式绑定内网可达地址（如 0.0.0.0:7070），RustFS 与 kvcat 端口限制到 GPU 节点安全组；默认 127.0.0.1:7070。
6. bucket-init.sh 只保留 AbortIncompleteMultipartUpload 生命周期规则（覆盖移除旧 30 天 Expiration）；kvcat-meta 桶保持 strict，不调用 durability/etag admin。

## 测试环境与模板的差异提示

- 真实 e2e 测试可用两台 GPU 主机 + RustFS 1.0.7 兼容实例（admin 路由缺失时用 KVS3_RUSTFS_COMPAT_1_0=1）通过中继或直连验证；测试环境通常覆盖模板值：
  cpu_bytes_to_use=536870912、io.threads=4、write_policy.admission=always、min_store_prompt_tokens=16、min_load_tokens=16，
  benchmark 覆盖 deadline_floor_ms=30000/deadline_cap_ms=50000/ttft_budget_s=60/breaker.p99_s=120。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
- 这些测试覆盖值不要带回生产模板；生产使用 deploy/vllm/*.json 并按 dev-docs 的 T0.7 标定回填 a、b、S_i、deadline/背压阈值。
- 模板 backpressure 默认 high_water_s=0.05、low_water_s=0.025（不写 failure_threshold，外部 tier 由 vLLM 默认启用）；read_policy.gamma=0.85；model_fp 为占位值 REPLACE_WITH_KVS3_FINGERPRINT，部署前用 fingerprint 工具替换。kvcat 模板 temp_ttl_s=3600、temp_grace_s=60（按公式按行大小调整为上限值）。

| sysusers.d/kvs3.conf | /etc/sysusers.d/kvs3.conf | 创建 kvs3-kvcat 与 rustfs 服务用户（非 root 运行，SE-04） |
| tmpfiles.d/kvs3.conf | /etc/tmpfiles.d/kvs3.conf | /etc/kvs3、/var/log/kvs3、/var/lib/kvs3、/run/kvs3-serve 目录与属主 |
| rustfs/migrate-owner.sh | 运维脚本 | 停 rustfs、第一块盘计时并外推，超维护窗口即停；并行 chown 到 rustfs 用户；支持 --dry-run |
| vllm/kvs3-vllm@.service | /etc/systemd/system/kvs3-vllm@.service | 受监管的 vLLM 服务模板（EN-28）：Restart=always、journald 日志、三类探测、240s 停机预算 <!-- no-claim: systemd 服务配置说明 --> |
| vllm/kvs3-vllm-live@.timer | systemd timer | 每 60s 用 docker exec --user 2000:0 在容器内执行 kvs3 probe live，仅在返回 10 时重启 <!-- no-claim: systemd timer 配置说明 --> |
| vllm/k8s/ | Kubernetes 清单 | StatefulSet + 探针 + emptyDir /dev/shm + runAsUser 2000 + preStop drain |
| monitoring/ | Prometheus 规则/告警/看板 | 由 ci/gen_slo_rules.py 从 slo.toml 生成；见 deploy/monitoring/README.md |
