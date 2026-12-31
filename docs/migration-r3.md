# R3 迁移说明（meta 键分区、token/IAM、RustFS 1.0.7 兼容）

本文记录 R3 部署工件的升级顺序与兼容模式。涉及文件：`deploy/rustfs/bucket-init.sh`、
`deploy/iam/*.json`、`deploy/kvcat/kvcat.{service,toml}`、`deploy/vllm/*.json`。

## 1. kvcat-meta 键按数据桶分区

新部署的 kvcat 元数据按数据桶隔离：

- epoch：`<meta-bucket>/_epoch/<s3_bucket>.json`（每个数据桶一个文件，避免多模型共用一个
  meta 桶时互相覆盖/回退）。
- 持久化快照/状态：`<meta-bucket>/<s3_bucket>/<ns>/snap-latest` 与
  `<meta-bucket>/<s3_bucket>/<ns>/state-latest.zst`；旧布局为
  `<meta-bucket>/kvcat-meta/<ns>/...`，兼容读取期两者都保留在 IAM 授权内。

IAM 模板已覆盖 `arn:aws:s3:::kvcat-meta/_epoch/*`、`kvcat-meta/kvcat-meta/*` 与
`kvcat-meta/kv-*/*`，并在 meta 桶及 `kv-*` 数据桶上使用无条件的 `s3:ListBucket`
（不要带 `s3:prefix` 条件；否则缺失对象返回 403，破坏 404 自愈链路）。

## 2. 旧 `_epoch.json` 迁移

1. 升级前确认旧 meta 桶中的 `_epoch.json`（旧版全局单文件）内容，例如 `{"epoch": N}`。
2. 先升级 IAM（见第 3 节），再升级 kvcat。kvcat 启动时应先读分区的
   `_epoch/<s3_bucket>.json`；若不存在则回退读取旧 `_epoch.json`，将 epoch 值与已加载
   namespace 描述符中的最大 `fenced:N` 做单调性校验后，写入新的分区文件，且不得低于旧值。
3. 迁移期间只允许一个 kvcat 写该数据桶对应的 meta 前缀（避免并发 bump 覆盖）；确认新文件
   内容与旧 epoch 一致且重启后不回退，再删除旧 `_epoch.json`（或多模型共用 meta 桶时按桶
   逐一迁移）。
4. 回滚时保留旧 `_epoch.json` 的备份；不要在新旧布局之间来回写入不同 epoch。

## 3. token 与 IAM 升级顺序

1. **生成 token**：在 kvcat 主机用 `umask 077` 生成两个不同的随机 token 文件：
   `/etc/kvs3/kvcat.token`（data）与 `/etc/kvs3/kvcat-admin.token`（admin），权限均 0600；
   在 kvcat.toml 配置 `auth_token_file`/`admin_token_file` 与 `insecure = false`。
   默认 `listen = "127.0.0.1:7070"`；多机部署显式设 `listen = "0.0.0.0:7070"` 并限制端口。
2. **先升级 kvcat 账号 IAM**：使用 `deploy/iam/kvcat-policy.json`（按实际 bucket/meta bucket
   参数化，见 `deploy/iam/README.md`），确保 meta 桶 `ListBucket` 与 `_epoch/*`、`kvcat-meta/*`、
   `kv-*/*` 读写权限就绪，然后升级 kvcat 并在最小权限账号下验证启动、bump、缺失对象返回 404。
3. **再升级 vLLM/引擎**：更新实例账号 IAM 为 `deploy/iam/instance-policy.json`
   （`kv-*/kv/*` Get/Put/Abort、`kv-*/_ns/*` Get/Put，`kv-*` 无条件 ListBucket，meta 下 epoch/snap-latest
   只读），每个 vLLM 配置配置 `catalog_token_file = "/etc/kvs3/kvcat.token"`（0600）与
   `catalog_meta_bucket`（与 kvcat 的 `kvcat_meta_bucket` 相同），并确保 token 文件已
   安装到 GPU 主机（0600）。
4. **最后执行 bucket-init**：先建 `kvcat-meta`（保持 strict，不调用 durability/etag admin），
   再建数据桶；数据桶只保留 `AbortIncompleteMultipartUpload` 生命周期（覆盖移除旧 30 天
   Expiration）。若需要回退 IAM 权限，保持只读兼容，不开放宽权限。

## 4. RustFS 1.0.7 兼容模式

- `deploy/rustfs/bucket-init.sh` 在 admin durability/etag 调用前探测能力：
  - RustFS 1.1.0：PUT/GET durability（默认 `{"mode":"file-sync"}`，可用
    `KVS3_DURABILITY_MODE` 覆盖）与 etag（`{"algorithm":"xxh3"}`）必须成功并通过 JSON 回读
    断言（mode/algorithm 非空且等于目标）；缺少任一步骤即失败。
  - RustFS 1.0.7：探测到 admin 路由返回 404/405/501，或显式设置
    `KVS3_RUSTFS_COMPAT_1_0=1` 时，打印明确 WARN 并跳过 durability/etag 设置，但仍完成
    建桶与生命周期配置，脚本正常退出（0）。HTTP 200 但响应非 JSON 一律视为错误并失败退出
    （防止 1.1.0 上代理/HTML 误路由伪装成旧版本）；1.0.7 如确需兼容请显式设置兼容变量。
- lockless 名单等 RustFS 1.1.0 专属配置在 1.0.7 上不启用；升级到 1.1.0 后再按 vLLM-KV
  P0 基准门禁逐项启用并验证。

## 5. 单租户直连与 hybrid 模型配置

- `trust_client_hints` 默认 `signed`：`kv_transfer_params.kvs3` 必须是签名 v2 提示
  （字段 `v/class/tenant/persist/max_offload_tokens/ts/nonce/digest/rid/sig`；签名键名称是 `sig`，
  不存在 `gateway_sig`），缺失或验签/时效/重放/rid 绑定失败的提示会被忽略并计入
  `hints_rejected_total`，请求按 auto 类策略处理；`gateway_hmac_key_file` 可配两行密钥用于轮换。
  单租户/可信网络直连部署如依赖请求级 class（如 `"class": "shared"`），需在 tier 配置中显式
  设置 `"trust_client_hints": "all"`；多租户部署保持 `signed` 并配置
  `gateway_hmac_key_file`（0600）。
- 混合注意力 / 多 KV group 模型（如 Qwen3.5 系列）默认 `allow_hybrid=false` 进入 miss-only，
  防止未知父链被误写；已验证可用的混合模型部署需显式配置 `"allow_hybrid": true`。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
- 存活/可观测性按 bucket 隔离验证后，可检查：
  - kvcat `/metrics`：`kvs3_kvcat_objects/tombstones/delete_objects_total/instances_active`；
  - vLLM `/metrics`：`kv_offload_rustfs_zero_copy_objects/zero_copy_bytes` 应等于
    `kv_offload_tiering_chunk_hits_total` 与 `read_bytes_total`（GET 全程直接写槽位），
    `verify_fail_total`/`absent_keys` 应保持 0。
