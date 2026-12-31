# kvs3 配置参考（Configuration Reference）

> 本文档对应当前代码的严格校验实现：python/kvs3/config.py（TierConfig）、crates/kvs3-kvcat/src/config.rs（kvcat）、
> python/kvs3/request_state.py（请求级参数）与 python/kvs3/tools/*。
> 安装/部署步骤见 docs/install-deploy.md；部署模板见 deploy/。
> 所有校验在构造阶段完成，不进行网络 I/O；未知键会被拒绝（fail closed）。

## 1. vLLM kv-transfer-config 外层结构

~~~json
{
  "kv_connector": "OffloadingConnector",
  "kv_role": "kv_both",
  "kv_load_failure_policy": "recompute",
  "kv_connector_extra_config": {
    "spec_name": "TieringOffloadingSpec",
    "cpu_bytes_to_use": 536870912,
    "block_size": 64,
    "eviction_policy": "arc",
    "offload_prompt_only": true,
    "sync_load_budget_bytes": 134217728,
    "canonical_layout": false,
    "secondary_tiers": [
      {
        "type": "RustFSKVTier",
        "module_path": "kvs3.vllm_tier"
      }
    ]
  }
}
~~~

| 字段 | 说明 |
|---|---|
| kv_connector | 必须为 OffloadingConnector（vLLM 原生 offloading connector） |
| kv_role | 通常为 kv_both |
| kv_load_failure_policy | 必须为 recompute；加载失败回退重算 |
| kv_connector_extra_config.spec_name | 固定为 TieringOffloadingSpec |
| cpu_bytes_to_use | vLLM CPU 主层容量（字节，全部 worker 共享；会 pin 住真实内存并在 /dev/shm 建 mmap） |
| block_size | vLLM 卸载块大小（与 vLLM 启动参数/模型相关；实际 chunk 粒度由运行时 tokens_per_chunk 决定） |
| eviction_policy | 通常为 arc |
| offload_prompt_only | 是否仅卸载 prompt；session-pool 模板可设 false |
| sync_load_budget_bytes | 同步加载预算（vLLM 原生字段） |
| canonical_layout | 跨 TP 共享 KV 时应为 true；否则保持 false；见 vLLM 警告 |
| secondary_tiers | kvs3 tier 列表；本层为 type=RustFSKVTier 的项（模板中位于 [0]） |

> deploy/vllm/ 模板中上述值按目标模型（8B/32B/70B/DSV3/session-pool）给出；真实 1.5B 测试环境使用
> cpu_bytes_to_use=536870912、block_size=64、offload_prompt_only=true、sync_load_budget_bytes=134217728、
> canonical_layout=false，并在模板基础上替换 endpoints/bucket/model_fp/credentials_file/catalog_url。

## 2. RustFSKVTier（secondary_tiers[]）字段完整表

字段路径均相对单个 RustFSKVTier 对象。标“必填”的字段缺失会报错；其余有默认值，但部分对象/字段组合必须提供完整子键。

### 2.1 顶层

| 字段 | 类型 / 默认 | 校验与说明 |
|---|---|---|
| type | string / 默认 RustFSKVTier | 必须为 RustFSKVTier |
| module_path | string / 默认 kvs3.vllm_tier | 必须为 kvs3.vllm_tier |
| locality | string / REMOTE | LOCAL 或 REMOTE |
| access_mode | string / readwrite | read / write / readwrite；read 关闭 store，write 关闭 load |
| enable_kv_events | bool / false | 是否向 vLLM 发出 OffloadingEvent（需全局 KV events 开启） |
| backpressure | object / 必填 | 5 个子键全部必填，见 2.2 |
| endpoints | list[string] / 必填 | 非空；元素必须形如 http://host[:port]，不能带路径；不支持 https（配置校验会拒绝，报错文案提示 http://） |
| bucket | string / 必填 | S3 桶名，正则 ^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$ |
| region | string / us-east-1 | 非空字符串 |
| credentials_file | string 或 null / 无默认（模板必填） | 指向 JSON 凭据文件；可配置为 null 并改用 AWS 环境变量；见第 5 节 |
| catalog_url | string / 必填 | kvcat 地址，仅支持 http://host:port，不能带尾部斜杠（https 在配置校验期拒绝） |
| catalog_token_file | string 或 null / null | kvcat data token 文件；普通文件、权限 0600、属主为运行用户 |
| catalog_meta_bucket | string / kvcat-meta | kvcat 元数据桶（快照/epoch 文件/state 持久化），须与 kvcat 的 kvcat_meta_bucket 一致 |
| startup_probe | string / warn | warn：启动探测失败仅告警并重试后台初始化；fail：启动探测失败使构造失败 |
| instance_id | string / 自动 | 实例唯一 id；缺省取显式 vLLM config.engine_id，再退回 host:pid:dp_rank（不再用对象地址） |
| trust_client_hints | string / signed | 客户端 kv_transfer_params 提示信任模式：signed（默认，须 HMAC 签名或受信网关）、all（单租户直连，信任全部提示）、none（忽略客户端提示） |
| gateway_hmac_key_file | string 或 null / null | signed 模式共享 HMAC 密钥文件（0600）；也可用 KVS3_GATEWAY_HMAC_KEY 环境变量 |
| allow_hybrid | bool / false | 混合/滑窗/多 KV group 模型默认 miss-only；显式 true 才尝试（不保证父链一致） |
| mac_key_file | string 或 null / null | 写/读对象 MAC 校验密钥文件（0600，内容 trim 后非空；优先于 KVS3_MAC_KEY，多租户建议开启） |
| namespace | object / 必填 | 见 2.3 |
| io | object / {} | 缺省字段用默认值，未知键拒绝；见 2.4 |
| breaker | object / {} | 见 2.5 |
| read_policy | object / {} | 见 2.6 |
| write_policy | object / {} | 见 2.7 |
| rdma | object / {} | 可选 RDMA GET（RustFS NIXL），默认关闭；见 2.8 |

### 2.2 backpressure（5 个子键全部必填）

| 字段 | 类型 / 约束 |
|---|---|
| backpressure_cls | string，必须为 EMABackpressureDetector |
| policy_cls | string，必须为 ThrottledDropPolicy |
| high_water_s | float > 0 |
| low_water_s | float >= 0 且 <= high_water_s |
| failure_threshold | int >= 1 |

模板值：high_water_s=0.05、low_water_s=0.025、failure_threshold=3。failure_threshold 字段保留用于兼容现有配置 schema（背压/层失败分类语义见 vLLM 集成说明，不应再依赖它触发层失败背压）。

### 2.3 namespace

| 字段 | 类型 / 默认 | 约束 |
|---|---|---|
| model_fp | string / 必填 | 16 位十六进制（kvs3.tools.fingerprint 输出） |
| hash_algo | string / 必填 | 必须为 sha256_cbor（与 vLLM --prefix-caching-hash-algo sha256_cbor 一致） |
| weights_epoch | string / static | static 或 fenced |
| weights_version_file | string 或 null / null | 权重版本文件路径（仅 weights_epoch=fenced 时必填；部署/权重加载方在权重生效后原子写入版本字符串，引擎仅在本地版本与 kvcat epoch 的 weights_version 一致且已 drain 后切换；缺失时 fenced 校验/lint 拒绝，测试启发式模式除外） |
| tenant_partition | string 或 null / null | 多租户命名空间隔离使用 |

### 2.4 io

| 字段 | 默认 | 范围/约束 |
|---|---|---|
| threads | 10 | [1, 64] |
| cpu_list | null | null 或 Linux CPU 列表如 32-41 / 0-3,8；解析后核数必须 >= threads |
| connections | 48 | [1, 4096]（keep-alive 连接数配置） |
| max_inflight_reads | 32 | [1, 256] |
| max_inflight_puts | 3 | [1, 28]，且必须 <= floor(28 / fleet_size) |
| get_timeout_ms | 5000 | [100, 60000] |
| put_timeout_ms | 20000 | [100, 120000] |
| link_bytes_per_s | 11500000000 | >= 1；链路有效容量 C；kvcat 不可达时 B_share 回退为 C/fleet_size；heartbeat 将其作为 read_demand 上报参与 max-min |
| fleet_size | 1 | >= 1；单实例也可以配置为实际 fleet 规模；影响 C/N 回退与并发上限 |
| segment_max_chunks | 0 | >= 0；0/1 关闭 segment 打包（默认），>= 2 启用（仅 resolved transport mode = http 时生效；get/rdma 保持 legacy 单行对象） |
| segment_max_bytes | 268435456 | >= 0；单个 segment 对象最大字节数（默认 256 MiB；0 由引擎规范化为 256 MiB） |
| segment_gap_max_rows | 4 | >= 0；ranged GET 允许跨过的空洞行数上限；0 表示仅相邻连续行合并为一个 range |

Segment 打包（默认关闭）：开启条件为 `segment_max_chunks >= 2` 且 `rdma.resolved_mode == http`。PUT 将同一 durability 类内连续（按原顺序）的最多 `segment_max_chunks` 行且总字节 <= `segment_max_bytes` 打包为一个对象，durability 变化处强制断开分组，单行组仍走 legacy 逐 key PUT；segment 对象 key 形如 `seg/{ns}/{h0h1}/{h2h3}/{ms}-{inst16}-{job_id}-{n}.seg`，bucket/请求头 `kv-seg/kv-ns/kv-writer/kv-row/kv-chunks/kv-durability` 使用组内解析后的 durability，逐行发布 `ObjMeta{seg, seg_off, mac, xxh3, durability}`；导致回退的 segment PUT 非 200/超时/错误先 best-effort 删除本次 segment key，再回退逐 key legacy PUT（不重复写成功对象；删除失败、迟到写入或作业取消路径仍可能留下孤儿 seg，由 kvcat reconcile 在创建时间 >1h 后清理）；回退废弃 segment 的 total bytes 计入 `put_orphan_bytes`。GET 在调度前批量调用 kvcat `POST /v1/ns/{ns}/segmap`；命中 Present 且 `seg` 非空的 chunk 按 `seg` 分组、按 `seg_off` 升序合并为 span（空洞 <= `segment_gap_max_rows` 且整除 `row_bytes` 才合并），每个 span 发一个 HTTP `Range: bytes=start-end` 请求；仅接受 206 或 200（服务器忽略 Range 时从 0 流式跳过，计入 `get_seg_range_ignored`，会读取整段对象，带宽放大）；数据按行流式写入目标 slot，无整段用户态 buffer，逐行校验 `xxh3` 与 MAC，`zero_copy_*` 按行计数；segment 路径纯 HTTP，不使用 RDMA。kvcat segmap 不可用/超时会使整个 GET job 返回 `FAIL_TRANSIENT`（`get_seg_map_fail`），不会回退 legacy。GC 按 segment key refcount 管理对象（多个 chunk 共享同一 seg 对象），孤儿 seg 在 reconcile 中按创建时间超过 1 小时清理。混跑注意：kvcat 必须先升级提供 segmap；所有读写引擎都升级后再启用 segment，旧引擎读 segment 数据会按 legacy key 查到 404 并可能误标 absent，旧 kvcat 无 segmap 路由会让新引擎 GET 整 job FAIL_TRANSIENT；滚动升级期间保持 `segment_max_chunks=0`。

Segment 相关 `stats_map` 指标（Python metrics 均定义为 gauge）：`put_seg_objects`、`put_seg_chunks`、`put_seg_fallbacks`、`put_attempts`、`put_attempt_bytes`、`put_orphan_bytes`、`put_physical_wa`、`get_seg_requests`、`get_seg_chunks`、`get_seg_range_ignored`、`get_seg_map_fail`。

### 2.5 breaker

| 字段 | 默认 | 约束/说明 |
|---|---|---|
| error_rate | 0.05 | [0.0, 1.0] |
| p99_s | 2.0 | > 0；延迟阈值（慢测试链路会误开，测试覆盖值 120 仅用于 benchmark） <!-- no-claim: 配置默认值与测试覆盖值说明 --> |
| open_s | 30.0 | > 0；熔断打开时间 |

### 2.6 read_policy

| 字段 | 默认 | 约束/说明 |
|---|---|---|
| mode | ttft | ttft 或 throughput；ttft 用 ETA <= gamma*T_rec，throughput 用 ETA <= ttft_budget_s |
| gamma | 1.2 | >= 0.8；ttft 模式准入系数；自动衰减下限 0.8 |
| min_load_tokens | 2048 | >= 0；小于该长度不加载 |
| deadline_beta | 1.0 | > 0；晋升作业截止期 = max(floor, min(cap, beta*T_rec)) |
| deadline_floor_ms | 300 | >= 0；<= deadline_cap_ms |
| deadline_cap_ms | 20000 | [1, 50000]；floor <= cap |
| ttft_budget_s | 10.0 | > 0；throughput 模式预算 |
| t_fixed_s | 0.05 | >= 0；ETA 固定开销 |
| h2d_bytes_per_s_per_gpu | 25000000000 | >= 1；CPU→GPU 每卡带宽假设（目标下限 15 GB/s；大块测得约 24 GB/s） <!-- claim:h2d-large-block --> |
| prefill_cost | 对象 / 必填 | 必须包含 a_s_per_tok >= 0 与 b_s_per_tok2 >= 0（T_rec(L,c)=a*L+b*((c+L)^2-c^2)） |
| prefetch_window | 0 | 已移除（DP-17）；兼容字段必须为 0，非 0 校验报错；不再有 scratch prefetch 或 `prefetch_requests`/`prefetch_hits`/`prefetch_drops` 指标 |

### 2.7 write_policy

| 字段 | 默认 | 约束/说明 |
|---|---|---|
| admission | second_hit | second_hit 或 always；second_hit 需 frontier 二次命中，always 立即允许写 |
| min_store_prompt_tokens | 2048 | >= 0；小于该值的 prompt 不写冷层 |
| frontier_window_tokens | 32768 | >= 0 |
| session_decode_blocks | false | bool；仅 session 类请求允许 decode 块 |
| prefix_closed | true | 已弃用（R5.3），仅为兼容保留，无实际作用（consumer=none） |
| static_rate_bytes_s | 125000000 | >= 1；写令牌桶静态速率；默认 125000000，enforce_write_budget=true 时实际生效（此前未接入） |
| max_pending_bytes | 8589934592 | >= 0；全局在途写字节上限（约 8 GiB）；0 表示不限制（Python 与引擎语义一致） |
| write_burst_bytes | 0（自动） | >= 0；写令牌桶容量/允许透支上限，0 选择 max(static_rate*4, 4GiB) |
| allow_unclaimed_writes | false | claim 不可用/超时是否允许本地判重后写入；默认 false（避免 lockless 并发写） |
| enforce_write_budget | true | bool；true 时 PUT 准入按 static_rate_bytes_s/write_burst_bytes 写令牌桶扣减，余额不足按 R2-37 FAIL_SKIPPED；成功写入字节计入消耗，其余在作业结束/取消时退款；false 为回滚开关（仍受 write_enabled/breaker 约束） |
| claim_mode | sync | sync 或 advisory；sync 保持原行为；advisory 下 claim 与上传并行（claim 不串行阻塞上传启动），claim 失败/超时且 allow_unclaimed_writes=false 时中止作业并按 R2-08 best-effort release 已授权键；内容寻址幂等使 claim 成为协调优化而非写前闸门 |
| durability | durable | durable 或 temp；无 `durability_by_class` 命中（或 class 为空/未知）时的 fallback；PUT 请求头/对象元数据携带 `kv-durability`，temp 对象写入 temp_bucket（若配置）并走短 TTL/短 grace；显式 JSON 设置可覆盖 fallback |
| durability_by_class | `{"auto":"durable","session":"durable","shared":"durable"}` | 可选对象（缺失用默认全 durable 映射，显式 `{}` 关闭 class 路由）；key 仅允许 `auto`/`session`/`shared`，value 仅允许 `durable`/`temp`，未知 key/value 或非字符串校验失败；按 `PutJob.meta[i].class` 为每个 key 解析 durability，未命中/空 class 回退 `durability`；HTTP/RDMA PUT 的请求头、ObjMeta.durability、bucket 选择及 segment 分组（durability 变化处断开）均按解析结果 |
| temp_bucket | null | 可选独立 temp 桶（空串/空白归一为 null）；durability 解析为 temp 时用于 PUT；GET 在主桶 404 NoSuchKey 时回退该桶；未配置时 temp 对象仍写主桶（仅 TTL/grace 生效）。temp 桶的单副本/无 file-sync/短生命周期由运维在 RustFS bucket 策略配置，KVS3 只负责标记、路由、TTL/grace、GC/对账 |

写预算、Durability 与 Presence 相关 `stats_map` 指标（Python metrics 均定义为 gauge）：`write_budget_denied`、`write_budget_refunded_bytes`、`write_budget_enforced`、`write_durability_temp`（`durability=temp` 或 `durability_by_class` 存在任意 temp 映射时为 1；默认映射全 durable 故默认=0）、`put_temp_objects`（成功 PUT 且解析为 temp 的 key/对象数；segment 按成功 key 数计）、`put_durable_objects`（成功 PUT 且解析为 durable 的 key/对象数；segment 按成功 key 数计）、`put_attempts`、`put_attempt_bytes`、`put_orphan_bytes`、`put_physical_wa`、`presence_adds_len`、`presence_removes_len`、`dropped_publishes`、`dropped_publishes_stale_ns`、`dropped_publishes_queue_full`。

写放大/孤儿口径：`put_attempts`/`put_attempt_bytes` 统计实际发起的 PUT 数据尝试：HTTP PUT 每次调用（含 401/403 凭据刷新重试与 503 重试）计 1 次、`body.len()` 字节；segment PUT 每次调用（含同样重试）计 1 次、segment `total_bytes` 字节；RDMA PUT 在 CreateMultipartUpload 成功并实际尝试 UploadPart 时计 1 次、`row_bytes` 字节（Create 失败未上传不计；UploadPart decline/uncertain 后回退 HTTP 会再计 HTTP 尝试）。`bytes_put` 仍只计成功 PUT 的逻辑字节；`put_physical_wa` = `put_attempt_bytes / max(bytes_put, 1)`，`bytes_put==0` 时为 0（不含 kvcat/reconcile 写量）。`put_orphan_bytes` 统计已上传/尝试但未发布或废弃的逻辑字节：segment PUT 失败最终回退时本次 segment `total_bytes`；advisory claim 失败/超时且 `allow_unclaimed_writes=false`，或 claim 成功后因 Exists/Busy/Tombstoned/Unknown/None 被丢弃的上传成功 ObjMeta `len`；publish 因队列满或 stale ns 被丢弃的 ObjMeta `len`（包括 `enqueue_publishes`、`flush_pending_publishes`、`select_publish_batch`、put.rs stale ns 丢弃）。普通 HTTP fallback 逐 key 成功不计孤儿；单次 HTTP 失败未成功也不计孤儿。

### 2.8 rdma（可选 NIXL RDMA；部署切换）
| 字段 | 默认 | 约束/说明 |
|---|---|---|
| mode | http | 部署切换开关：`"http"` 全部 HTTP；`"get"` 仅 GET RDMA、PUT HTTP；`"rdma"`（别名 `"all"`）GET+安全 multipart RDMA PUT（均带回退）；大小写不敏感，未知值报错 |
| enabled | false | 兼容字段；未显式设置 mode 时：enabled=false→http，enabled=true→rdma（put_enabled=true）或 get（put_enabled=false） |
| put_enabled | true | 兼容字段；mode=rdma 时生效，控制是否尝试安全 RDMA PUT（仅 Multipart UploadPart 暂存，失败/拒绝回退 HTTP PutObject） |
| agent_name | null | NIXL agent 名；缺省 `kvs3-<instance_id>`；非空可打印 ASCII、≤128 字节 |
| transfer_timeout_ms | 60000 | 不确定 RDMA 的等待基准（对应 RustFS `RUSTFS_NIXL_TRANSFER_TIMEOUT_SECS`，默认 60s）；≥1；GET 用于 deferred_release，PUT uncertain 在任务内等待该窗 <!-- no-claim: RDMA 默认超时说明 -->口+余量关闭源缓冲读取后才 abort/回退 |
| release_margin_ms | 5000 | 额外安全余量；≥0 |
| require | false | false 时 NIXL 库/UCX 不可用会告警并回退 HTTP；true 时 Engine.start 返回错误（mode=http 时忽略） |
| adaptive_fallback | true | bool；自适应降级开关。连续实际 RDMA 失败（decline/HTTP fallback/uncertain/本地 RDMA 头生成失败）达到 decline_threshold 后进入降级：GET/PUT 均暂时回退 HTTP 并置 `rdma_degraded`=1；fallback_cooldown_ms 后转 half-open（首个 RDMA 请求作探测，成功恢复、失败重新计时）；false 关闭 |
| decline_threshold | 5 | >= 0；触发降级的连续 RDMA 失败次数阈值；0 关闭自适应降级 |
| fallback_cooldown_ms | 30000 | >= 0；降级冷却毫秒数；到期后 half-open 探测。降级/回退不会缩短 uncertain GET/PUT 的安全等待窗口（仍为 transfer_timeout_ms + release_margin_ms） |

环境变量覆盖：`KVS3_TRANSPORT_MODE=http|get|rdma`（或别名 `off/on/all`）优先于配置文件，便于部署时只改环境变量切换（Rust/Python 解析均支持；非法值报错）。解析优先级：环境变量 > 显式
`rdma.mode` > `enabled/put_enabled`。`stats_map` 导出 `rdma_mode`（0=http,1=get,2=rdma）、`rdma_degraded`（0/1，自适应降级状态）与 rdma_* 指标（`rdma_get_*`、`rdma_put_*`、`rdma_fallbacks`、`rdma_declines`、`rdma_uncertain`、`rdma_pending_releases`）。

服务端要求：RustFS 以 `--features nixl` 构建并设置 `RUSTFS_NIXL_ENABLE=true`（见 RustFS 官方
nixl-s3-over-rdma 文档）；客户端需有 NIXL 1.6 C API（`libnixl_capi.so` + UCX 插件，置于
`LD_LIBRARY_PATH`）、RDMA 网卡与无损网络配置，并提高 memlock 限制（`LimitMEMLOCK=infinity`）。
PUT 绝不直接 RDMA PutObject（服务端拒绝时空体会写 0 字节毒对象）；启用 RDMA PUT 时走
CreateMultipartUpload(HTTP) → UploadPart(RDMA，空体，校验 `x-amz-rdma-reply:200` 与
`x-amz-rdma-bytes-transferred == row_bytes` 及 ETag) → CompleteMultipartUpload(HTTP)；任何拒绝/
忽略/字节不符/4xx 则 Abort + 普通 HTTP PutObject 回退（对象键不会变 0 字节）；Complete 5xx/超时
不回退避免重复写，返回 FAIL_TRANSIENT。RDMA GET 被拒绝/忽略自动回退 HTTP；不确定 GET 通过
`release_token`/`deferred_release` 延迟槽位释放。

### 2.9 features

特性开关容器；未知键告警并计数，已知枚举键的未知取值回落默认值并计入 `config_clamped_total`。部署模板显式给出 §3.6 默认值（`deploy/kvcat/kvcat.toml` 的 `[features]` 与 `deploy/vllm/*.json` 的 `features`）。

<!-- BEGIN FEATURES -->
| 键 | 类型 | 默认值 | 取值 | 消费方 |
|---|---|---|---|---|
| `segment_v1_unsafe` | bool | `false` |  | tier |
| `rdma_unsafe` | bool | `false` |  | tier |
| `fenced_unversioned_unsafe` | bool | `false` |  | tier |
| `weights_dir` | str | `""` | string | tier |
| `fp_extras` | object | `{}` | object | tier |
| `fp_verify` | enum | `"on"` | `off`、`on`、`strict` | tier |
| `read_exec` | enum | `"v1"` | `v1`、`v2` | both |
| `read_stop` | bool | `false` |  | both |
| `admission_bw` | enum | `"v1"` | `v1`、`v2` | both |
| `endpoint_health` | enum | `"observe"` | `off`、`observe`、`on` | engine |
| `get_retries` | int | `0` | 0–3 | engine |
| `tentative_wait_ms` | int | `300` | 0–2000 | tier |
| `rcv_lowat` | bool | `false` |  | engine |
| `prefault` | bool | `false` |  | engine |
| `cpu_auto_numa` | bool | `false` |  | engine |
| `write_partial_grant` | bool | `false` |  | both |
| `hot_ready` | bool | `false` |  | engine |
| `catalog_urls` | str_list | `[]` | [string] | engine |
| `control_tls` | enum | `"off"` | `off`、`on` | engine |
| `control_tls_ca` | str | `""` | string | engine |
| `log_level` | enum | `"info"` | `debug`、`info`、`warn`、`error` | both |
| `seg2_read` | bool | `false` |  | engine |
| `seg2_write` | bool | `false` |  | engine |
| `rdma` | enum | `"off"` | `off`、`on` | engine |
| `rdma_capi_path` | str | `""` | string | engine |
| `rdma_server_timeout_s` | int | `10` | 1–60 | engine |
| `mac_v2` | enum | `"off"` | `off`、`write`、`require` | engine |
| `mac_key_prev_file` | str | `""` | string | engine |
<!-- END FEATURES -->

### 2.10 配置键总表（自动生成）

> 由 `python -m kvs3.tools.gen_config --write --docs-out docs/config-reference.md` 从 `schema/config.json` 生成；请勿手工修改标记块内容。

<!-- BEGIN CONFIG SCHEMA -->
| Key | Type | Default | Range/Values | Consumer | Since |
|---|---|---|---|---|---|
| `type` | enum | `"RustFSKVTier"` | `RustFSKVTier` | none | HEAD |
| `module_path` | enum | `"kvs3.vllm_tier"` | `kvs3.vllm_tier` | none | HEAD |
| `locality` | enum | `"REMOTE"` | `LOCAL`、`REMOTE` | none | HEAD |
| `access_mode` | enum | `"readwrite"` | `read`、`write`、`readwrite` | none | HEAD |
| `enable_kv_events` | bool | `false` |  | none | HEAD |
| `trust_client_hints` | enum | `"signed"` | `signed`、`all`、`none` | tier | HEAD |
| `gateway_hmac_key_file` | str | `null` |  | tier | HEAD |
| `allow_hybrid` | bool | `false` |  | tier | HEAD |
| `endpoints` | str_list | `null` |  | engine | HEAD |
| `bucket` | str | `null` |  | engine | HEAD |
| `region` | str | `"us-east-1"` |  | engine | HEAD |
| `credentials_file` | str | `null` |  | engine | HEAD |
| `catalog_url` | str | `null` |  | engine | HEAD |
| `startup_probe` | enum | `"warn"` | `warn`、`fail` | engine | HEAD |
| `catalog_token_file` | str | `null` |  | engine | HEAD |
| `catalog_meta_bucket` | str | `"kvcat-meta"` |  | engine | HEAD |
| `instance_id` | str | `""` |  | both | HEAD |
| `mac_key_file` | str | `null` |  | both | HEAD |
| `backpressure` | object | `null` |  | none | HEAD |
| `backpressure.backpressure_cls` | enum | `null` | `EMABackpressureDetector` | none | HEAD |
| `backpressure.policy_cls` | enum | `null` | `ThrottledDropPolicy` | none | HEAD |
| `backpressure.high_water_s` | float | `null` | 0.. | none | HEAD |
| `backpressure.low_water_s` | float | `null` | 0.. | none | HEAD |
| `backpressure.failure_threshold` | int | `null` | 1.. | none | HEAD |
| `namespace` | object | `null` |  | both | HEAD |
| `namespace.model_fp` | str | `null` |  | both | HEAD |
| `namespace.hash_algo` | enum | `null` | `sha256_cbor` | both | HEAD |
| `namespace.weights_epoch` | enum | `"static"` | `static`、`fenced` | both | HEAD |
| `namespace.tenant_partition` | str | `null` |  | both | HEAD |
| `namespace.weights_version_file` | str | `null` |  | both | HEAD |
| `io` | object | `{}` |  | engine | HEAD |
| `io.threads` | int | `10` | 1..64 | engine | HEAD |
| `io.cpu_list` | str | `null` |  | engine | HEAD |
| `io.connections` | int | `48` | 1..4096 | engine | HEAD |
| `io.max_inflight_reads` | int | `32` | 1..256 | engine | HEAD |
| `io.max_inflight_puts` | int | `3` | 1.. | engine | HEAD |
| `io.get_timeout_ms` | int | `5000` | 100..60000 | engine | HEAD |
| `io.put_timeout_ms` | int | `20000` | 100..120000 | engine | HEAD |
| `io.link_bytes_per_s` | int | `11500000000` | 1.. | engine | HEAD |
| `io.fleet_size` | int | `1` | 1.. | engine | HEAD |
| `io.segment_max_chunks` | int | `0` | 0.. | engine | HEAD |
| `io.segment_max_bytes` | int | `268435456` | 0.. | engine | HEAD |
| `io.segment_gap_max_rows` | int | `4` | 0.. | engine | HEAD |
| `breaker` | object | `{}` |  | engine | HEAD |
| `breaker.error_rate` | float | `0.05` | 0..1 | engine | HEAD |
| `breaker.p99_s` | float | `2` | 0.. | engine | HEAD |
| `breaker.open_s` | float | `30` | 0.. | engine | HEAD |
| `read_policy` | object | `{}` |  | both | HEAD |
| `read_policy.mode` | enum | `"ttft"` | `ttft`、`throughput` | tier | HEAD |
| `read_policy.gamma` | float | `0.85` | 0.8.. | tier | HEAD |
| `read_policy.min_load_tokens` | int | `2048` | 0.. | both | HEAD |
| `read_policy.deadline_beta` | float | `1` | 0.. | both | HEAD |
| `read_policy.deadline_floor_ms` | int | `300` | 0.. | both | HEAD |
| `read_policy.deadline_cap_ms` | int | `20000` | 1..50000 | both | HEAD |
| `read_policy.ttft_budget_s` | float | `10` | 0.. | tier | HEAD |
| `read_policy.t_fixed_s` | float | `0.05` | 0.. | tier | HEAD |
| `read_policy.h2d_bytes_per_s_per_gpu` | int | `25000000000` | 1.. | both | HEAD |
| `read_policy.prefetch_window` | int | `0` | 0.. | tier | HEAD |
| `read_policy.prefill_cost` | object | `{"a_s_per_tok": 0, "b_s_per_tok2": 0}` |  | both | HEAD |
| `read_policy.prefill_cost.a_s_per_tok` | float | `0` | 0.. | both | HEAD |
| `read_policy.prefill_cost.b_s_per_tok2` | float | `0` | 0.. | both | HEAD |
| `write_policy` | object | `{}` |  | both | HEAD |
| `write_policy.admission` | enum | `"second_hit"` | `second_hit`、`always` | both | HEAD |
| `write_policy.min_store_prompt_tokens` | int | `2048` | 0.. | both | HEAD |
| `write_policy.frontier_window_tokens` | int | `32768` | 0.. | both | HEAD |
| `write_policy.session_decode_blocks` | bool | `false` |  | both | HEAD |
| `write_policy.prefix_closed` | bool | `true` |  | none | HEAD |
| `write_policy.static_rate_bytes_s` | int | `125000000` | 1.. | both | HEAD |
| `write_policy.max_pending_bytes` | int | `8589934592` | 0.. | both | HEAD |
| `write_policy.allow_unclaimed_writes` | bool | `false` |  | both | HEAD |
| `write_policy.enforce_write_budget` | bool | `true` |  | both | HEAD |
| `write_policy.claim_mode` | enum | `"sync"` | `sync`、`advisory` | both | HEAD |
| `write_policy.durability` | enum | `"durable"` | `durable`、`temp` | both | HEAD |
| `write_policy.durability_by_class` | map | `{"auto": "durable", "session": "durable", "shared": "durable"}` | `durable`、`temp` | both | HEAD |
| `write_policy.temp_bucket` | str | `null` |  | both | HEAD |
| `write_policy.write_burst_bytes` | int | `0` | 0.. | both | HEAD |
| `rdma` | object | `{}` |  | engine | HEAD |
| `rdma.enabled` | bool | `false` |  | engine | HEAD |
| `rdma.put_enabled` | bool | `true` |  | engine | HEAD |
| `rdma.mode` | enum | `"http"` | `http`、`get`、`rdma`、`all` | engine | HEAD |
| `rdma.agent_name` | str | `null` |  | engine | HEAD |
| `rdma.transfer_timeout_ms` | int | `60000` | 1.. | engine | HEAD |
| `rdma.release_margin_ms` | int | `5000` | 0.. | engine | HEAD |
| `rdma.require` | bool | `false` |  | engine | HEAD |
| `rdma.adaptive_fallback` | bool | `true` |  | engine | HEAD |
| `rdma.decline_threshold` | int | `5` | 0.. | engine | HEAD |
| `rdma.fallback_cooldown_ms` | int | `30000` | 0.. | engine | HEAD |
<!-- END CONFIG SCHEMA -->
## 3. 完整最小配置示例（请替换尖括号占位）

~~~json
{
  "kv_connector": "OffloadingConnector",
  "kv_role": "kv_both",
  "kv_load_failure_policy": "recompute",
  "kv_connector_extra_config": {
    "spec_name": "TieringOffloadingSpec",
    "cpu_bytes_to_use": 536870912,
    "block_size": 64,
    "eviction_policy": "arc",
    "offload_prompt_only": true,
    "sync_load_budget_bytes": 134217728,
    "canonical_layout": false,
    "secondary_tiers": [
      {
        "type": "RustFSKVTier",
        "module_path": "kvs3.vllm_tier",
        "locality": "REMOTE",
        "access_mode": "readwrite",
        "enable_kv_events": false,
        "backpressure": {
          "backpressure_cls": "EMABackpressureDetector",
          "policy_cls": "ThrottledDropPolicy",
          "high_water_s": 0.05,
          "low_water_s": 0.025,
          "failure_threshold": 3
        },
        "endpoints": ["http://<rustfs-host>:9000"],
        "bucket": "kv-<model>",
        "credentials_file": "/etc/kvs3/creds.json",
        "catalog_url": "http://<kvcat-host>:7070",
        "catalog_token_file": "/etc/kvs3/kvcat.token",
        "catalog_meta_bucket": "kvcat-meta",
        "startup_probe": "warn",
        "namespace": {
          "model_fp": "<16-hex-fingerprint>",
          "hash_algo": "sha256_cbor",
          "weights_epoch": "static",
          "weights_version_file": null,
          "tenant_partition": null
        },
        "io": {
          "threads": 10,
          "cpu_list": "32-41",
          "connections": 48,
          "max_inflight_reads": 32,
          "max_inflight_puts": 3,
          "get_timeout_ms": 5000,
          "put_timeout_ms": 20000,
          "link_bytes_per_s": 11500000000,
          "fleet_size": 8
        },
        "breaker": {
          "error_rate": 0.05,
          "p99_s": 2.0,
          "open_s": 30.0
        },
        "read_policy": {
          "mode": "ttft",
          "gamma": 1.2,
          "min_load_tokens": 2048,
          "deadline_beta": 1.0,
          "deadline_floor_ms": 300,
          "deadline_cap_ms": 20000,
          "ttft_budget_s": 10.0,
          "t_fixed_s": 0.05,
          "h2d_bytes_per_s_per_gpu": 25000000000,
          "prefill_cost": {
            "a_s_per_tok": 0.0000505,
            "b_s_per_tok2": 4.73e-10
          }
        },
        "write_policy": {
          "admission": "second_hit",
          "min_store_prompt_tokens": 2048,
          "frontier_window_tokens": 32768,
          "session_decode_blocks": false,
          "static_rate_bytes_s": 125000000,
          "max_pending_bytes": 8589934592,
          "allow_unclaimed_writes": false,
          "enforce_write_budget": true,
          "claim_mode": "sync",
          "durability": "durable",
          "durability_by_class": {
            "auto": "durable",
            "session": "durable",
            "shared": "durable"
          },
          "temp_bucket": null
        }
      }
    ]
  }
}
~~~

真实 1.5B 测试环境的差异（仅测试用）：cpu_bytes_to_use=536870912、block_size=64、write_policy.admission="always"、
min_store_prompt_tokens=16、min_load_tokens=16、read_policy.mode="throughput"、fleet_size=2、
io.threads=4；benchmark 期间另有 deadline_floor_ms=30000、deadline_cap_ms=50000、ttft_budget_s=60、breaker.p99_s=120。 <!-- no-claim: 测试环境覆盖值说明 -->

## 4. kvcat 配置（/etc/kvs3/kvcat.toml）

字段定义见 crates/kvs3-kvcat/src/config.rs（全部 serde 默认）。

| 字段 | 默认 | 说明 |
|---|---|---|
| listen | 127.0.0.1:7070 | kvcat HTTP 监听；默认仅本机；跨主机需显式绑定内网可达地址（如 0.0.0.0:7070）并限制防火墙 |
| s3_endpoint | 无（必填） | 数据桶与 meta 桶共用的 RustFS endpoint |
| s3_bucket | 无（必填） | KV 数据桶（kv/ 前缀存放对象） |
| temp_bucket | null | 可选独立 temp 桶（空串/空白归一为 null）；Temp durability 对象的 GC 删除、verify HEAD/GET、启动/周期 reconcile LIST 与发现均按对象 durability 选择该桶；未配置时与 s3_bucket 相同（仅 TTL/grace 生效）。RustFS 侧单副本/无 file-sync/短生命周期需运维配置 bucket 策略 |
| temp_ttl_s | 3600 | Temp durability 对象 TTL（秒，按 t_store 过期；0 禁用 TTL 过期）；每轮 GC 从 temp_index 有界取过期对象墓碑化并合并进同轮 delta |
| temp_grace_s | 60 | Temp tombstone 的 purge grace（秒；validate 要求 >=60，CS-04 下限；durable 仍使用 grace_s） |
| kvcat_meta_bucket | 无（必填） | 持久化状态/快照桶 |
| usage_source | statvfs | 容量使用率来源；Tier-1 为 mock；Tier-2 为 statvfs（按 volumes） |
| write_meter_source | smart_log | 写量/DWPD 计量来源；Tier-1 为 mock；Tier-2 为 smart_log |
| volumes | [] | 数据盘挂载点列表（usage_source=statvfs/smart_log 时需要） |
| hw | 0.85 | 高水位（GC 启动阈值） |
| lw | 0.75 | 低水位（GC 目标） |
| ew | 0.92 | 紧急水位（停写阈值） |
| grace_s | 60 | 删除宽限（秒） |
| link_bytes_per_s | 11500000000 | 共享读链路容量（max-min 总容量） |
| auth_token | null | 数据面 Bearer token（旧字段；推荐用 auth_token_file） |
| auth_token_file | null | 数据面 token 文件（0600，属主运行用户）；非 insecure 时必配 |
| admin_token | null | 管理接口 Bearer token（旧字段；推荐用 admin_token_file） |
| admin_token_file | null | 管理接口 token 文件（0600）；非 insecure 时必配，且必须与数据 token 分离/不同（不得静默回退为 data token） |
| insecure | false | 仅测试使用；true 时才允许不配置 token 启动 kvcat（跳过 auth/admin token 校验） |
| ec_factor | 1.25 | GC 物理字节/逻辑字节换算系数 |
| s3_timeout_ms | 10000 | kvcat S3 调用（删除/校验/持久化）超时 |
| verify_enabled | true | absent/corrupt 报告先经 HEAD/GET 复核再墓碑 |
| verify_max_queue / verify_max_attempts | 4096 / 5 | 复核队列上限与重试次数 |
| verify_concurrency / verify_interval_ms / verify_timeout_ms | 4 / 1000 / 5000 | 独立复核后台的并发、轮询间隔与单次复核超时 |
| delta_log_capacity | 8000 | 增量日志条数上限 |
| delta_resync_max_keys | 100000 | delta 合并后唯一键数上限；超限直接返回 410 TooFarBehind（引擎走二进制快照重载），避免百万级 retire 单条 delta 超过引擎 64MiB 响应上限；0 关闭 |
| s3_max_idle_conns / s3_keepalive / s3_max_conn_age_s | 16 / true / 55 | kvcat S3 连接池空闲上限、TCP keepalive 与连接最大空闲年龄（秒） |
| snapshot_build_interval_ms | 500 | 后台二进制快照构建的节流/防抖间隔（毫秒）；单飞行构建，缓存命中返回共享 Bytes 零拷贝 |
| persist_interval_s | 30 | 增量 WAL 持久化间隔（秒）；0 回退默认 30；写 `kvcat-meta/{s3_bucket}/{ns}/wal-latest.zst`（base_seq 之后 deltas，zstd JSON），默认 RPO 约 30s；日志被裁剪/元数据变化/超过 200k ops 或 32MiB 时该命名空间回退全量持久化 <!-- no-claim: 持久化间隔默认值说明 --> |
| persist_full_interval_s | 300 | 全量 state+snapshot 持久化间隔（秒）；写 `state-latest.zst` 并以空 WAL 锚定新 state seq；0 禁用周期全量（仅增量 WAL，进程关闭时仍全量落盘） |
| gc_max_tombstones_per_tick | 2000 | 每轮 GC 最多新墓碑数（同轮合并为单条 delta）；validate 1..=1_000_000 |
| gc_max_purges_per_tick | 2000 | 每轮 GC 最多物理清除的到期墓碑数（S3 删除在锁外分批）；validate 1..=1_000_000；失败键指数退避（5s起至300s，10次后隔离计数） <!-- no-claim: GC 退避默认值说明 --> |
| gc_delete_concurrency | 4 | 每轮 GC 并发 DeleteObjects 批数（validate 1..=16；1=串行；S3 await 不持 namespaces 锁） |
| gc_delete_batch_keys | 500 | 每个 DeleteObjects 请求的 key 数（validate 100..=1000）；与并发默认 4 配合默认 2000/tick 为 4 路并发 |
| trash_grace_s / ns_reclaim_idle_s | 300 / 3600 | purge 后 trash 回收滞后的保守窗口（秒）与空闲命名空间回收阈值（秒） |

Temp durability 说明：engine 在 PUT 时先按 `write_policy.durability_by_class[PutJob.meta[i].class]` 解析每个 key 的 durability（未命中/空 class 回退 `write_policy.durability`；默认映射全为 `durable`（auto/session/shared→durable），模板显式给出该映射），解析为 temp 时路由到 `write_policy.temp_bucket`（若配置且不同于主桶），写 `kv-durability: temp` 头并在 publish ObjMeta 携带 `durability="temp"`；durable 仍写主桶。GET 先查主桶，仅当返回 404 `NoSuchKey` 且配置了 temp_bucket（且不同于主桶）时再用同一 GetSpec/RDMA headers 查询 temp 桶；`NoSuchBucket`/`AccessDenied`/5xx/timeout 不回退。kvcat 对 Temp 对象按 `temp_ttl_s` 墓碑化、按 `temp_grace_s` 宽限后从对象所属桶（temp→temp_bucket，否则 s3_bucket）删除；verify 与 reconcile 同样按 durability 选桶（reconcile 同时 LIST 主桶与 temp 桶，temp 桶孤儿只入账不删除）。**运维需在 RustFS 为 temp_bucket 配置单副本（EC 1/x）、关闭 file-sync/同步复制并使用短生命周期策略**；KVS3 负责标记、路由、TTL/grace、GC 与对账/verify，不负责改变服务端存储策略。不配置 `temp_bucket` 时 temp 对象仍在主桶，仅 TTL/grace 与标记生效。回滚：`durability_by_class` 置 `{}`、`durability` 改回 `durable` 并将 `temp_bucket` 置空/null。
| bucket_quota_bytes | null | 可选；用于容量/水位估算的桶配额（字节） |
| region | us-east-1 | SigV4 region |
| access_key | null | 可选；缺省读取环境变量 AWS_ACCESS_KEY_ID |
| secret_key | null | 可选；缺省读取环境变量 AWS_SECRET_ACCESS_KEY |
| w_avg_bytes_per_s | null | 可选；缺省按容量、dwpd_budget 与 86400s 估算（默认约 1.0 GB/s） <!-- no-claim: 写预算默认估算说明 --> |
| write_burst_bytes | 2000000000000 | 写突发上限（2 TB） |
| total_bytes | null | 可选；缺省 20*7.68e12 字节（用于容量/usage 估算） |
| write_static_rate_bytes_s | 125000000 | 静态写速率（字节/秒） |
| dwpd_budget | 1.0 | 每日全盘写入预算 |

校验：s3_endpoint/s3_bucket/kvcat_meta_bucket 非空；hw/lw/ew 在 [0,1] 且 lw <= hw <= ew；link_bytes_per_s > 0；temp_grace_s >= 60；features.max_objects >= 10000（默认 10,000,000）；非 insecure 时 auth_token/auth_token_file 必配，admin_token/admin_token_file 同样必配且不能回退复用数据 token（建议生成两个不同的 0600 文件，生成前 `umask 077`）。token 文件必须是普通文件、权限恰好 0600、内容非空。
session_token 通过环境变量 AWS_SESSION_TOKEN 传入（TOML 中无此字段）；access_key/secret_key 建议通过 AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY 环境变量提供。

持久化加载语义：kvcat 启动时先加载 `state-latest.zst`（兼容旧布局），再读取 `wal-latest.zst` 并校验 replay：要求 WAL `base_seq` 等于 base state seq、`base_state_id` 匹配（旧 WAL 为 0 时不校验）、delta seq 严格连续。WAL 解压/解析/GET 失败或校验不通过时只打印 warning 并忽略 WAL，仅使用 base state（随后仍通过 LIST kv/ 对账收编有效对象）；关闭流程始终执行全量持久化。

kvcat HTTP 接口（实现参考 crates/kvs3-kvcat/src/api.rs；healthz/metrics 无需鉴权，其余需 Bearer）：

- GET /v1/healthz
- GET /metrics
- GET /v1/ns/<ns_id>/snapshot（data token）
- GET /v1/ns/<ns_id>/delta（data token）
- POST /v1/ns/<ns_id>/{register,claim,claim/release,publish,segmap,report}（data token）
- POST /v1/instances/<id>/heartbeat（data token）
- GET /v1/epoch（data token）
- POST /v1/admin/instances/<id>/flags（admin token；read_enabled/write_enabled）
- POST /v1/admin/epoch/bump（admin token）
- POST /v1/admin/ns/<ns>/retire（admin token）

## 5. 凭据、环境变量与文件权限

| 名称 | 说明 |
|---|---|
| credentials_file JSON | {"access_key_id": "...", "secret_access_key": "...", "session_token": null}；普通文件、权限必须恰好 0600、属主必须为运行进程 euid；否则构造失败 |
| AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY | credentials_file=null 时使用；AWS_SESSION_TOKEN 可选 |
| kvcat access_key/secret_key | TOML 优先；否则用 AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY；AWS_SESSION_TOKEN 仅从环境读 |
| PYTHONPATH | vLLM 实例设为 /opt/kvs3/site（或已安装 kvs3 的 Python 路径）；测试 mock 可设 tests/mock_vllm |
| HF_HUB_OFFLINE=1 / VLLM_USE_MODELSCOPE=false | 离线模型测试环境常用 env |
| /run/kvs3/disable | 实例级开关文件（引擎 1s 轮询；仅本地运维开关，不替代 kvcat flags） <!-- no-claim: 本地开关轮询默认值说明 --> |
| Tier-1 测试 env（tests/env/tier1.sh） | KVS3_MOCKS3、KVS3_KVCAT、KVS3_MOCKS3_LISTEN、KVS3_KVCAT_LISTEN |
| Tier-2 测试 env（tests/env/tier2.sh） | KVS3_TIER2_ENDPOINT、KVS3_TIER2_BUCKET、KVS3_TIER2_CREDS_FILE、KVS3_TIER2_CATALOG_URL、KVS3_LOCKLESS_BUCKETS |
| SSH 中继 env（测试环境 relay_client.py） | KVS3_RELAY_SSH、KVS3_RELAY_LISTEN、KVS3_RELAY_DEST_HOST、KVS3_RELAY_DEST_PORT |
| KVS3_OFF_THREAD_POLLING | `1` / `true` / `on`（大小写不敏感）时开启 `RustFSKVTier.tolerates_off_thread_polling`（默认关闭）；用于启用 vLLM off-thread polling，其它值视为关闭 <!-- no-claim: 环境变量开关说明 --> |

凭据安全要求：

- 不得把 access_key/secret_key 写进 vllm-config.json；kvs3-lint 会扫描 access_key_id/secret_key/aws_* 等键并拒绝。
- 实例账号与 kvcat 账号分离（deploy/iam/instance-policy.json 与 kvcat-policy.json）；真实凭据只存 0600 文件或生产密钥管理环境。
- 真实存储凭据只保存在权限 0600 的凭据文件或生产密钥管理服务中，不写入公开文档或仓库。

## 6. 请求级开关（kv_transfer_params / 请求上下文）

vLLM 请求可通过 kv_transfer_params 控制单请求行为：

| 字段 | 取值 | 说明 |
|---|---|---|
| kvs3.class | auto / session / shared / never / prefetch（默认 auto） | shared/session 允许写；never/prefetch 禁止写；auto 按 frontier/second_hit 规则；无效值记 requests_total{op="parse",result="invalid"} 并回落 auto |
| kvs3.tenant | string/null | 仅解析入请求状态用于校验/选择（signed 模式下参与 HMAC 规范串）；不写入对象 metadata，也不导出 tenant 维度指标 |
| kvs3.persist | bool | true 时策略为 REQUEST_LEVEL，否则 CHUNK_LEVEL |
| max_offload_tokens | int >= 0（请求级或 vLLM 提供） | 超过该位置不卸载/不写 |
| max_load_tokens | int（0 表示禁用加载） | 0 时 load_enabled=false，cold tier 不参与该请求 |
| kv_load_tiers | []（按 vLLM/方案约定） | 空列表表示不使用外部 tier（ops-runbook 的请求级开关） |

注意：只有完整（tokens_per_chunk 对齐的）chunk 会被写入/复用；余数 tokens 需重算。
请求 prompt 低于 min_store_prompt_tokens 时不会写冷层；低于 min_load_tokens 时不会加载。

提示安全：`trust_client_hints` 默认 `signed`，客户端提示须为签名 v2 对象，必填字段为 `v`（必须为 2）、
`class`、`tenant`、`persist`、`max_offload_tokens`、`ts`（Unix 秒，允许偏差 ±60s）、`nonce`（8–64 字符，防重放）、 <!-- no-claim: 签名协议字段说明 -->
`digest`、`rid`（32 位十六进制并绑定到请求 id）以及 HMAC-SHA256 签名 `sig`（64 位十六进制，不存在 `gateway_sig` 字段）。
缺失或校验失败的提示会被忽略并计入 `vllm:kv_offload_rustfs_hints_rejected_total`（如 `missing_sig`/`bad_sig`/`expired`/`replay`），请求按默认 auto 类策略处理；
`gateway_hmac_key_file`（0600）可放两行密钥以支持无中断轮换（验签尝试全部密钥，网关用当前密钥签发），环境变量
`KVS3_GATEWAY_HMAC_KEY` 仅支持单个密钥。不带网关的单租户直连部署若需要在请求里指定 `kv_transfer_params.kvs3.class`，
必须显式配置 `"trust_client_hints": "all"`（仅限单租户/可信网络）；多租户部署应保持 `signed` 并配置 `gateway_hmac_key_file`。

## 7. 快速静态校验

~~~bash
export PYTHONPATH=/opt/kvs3/site
python -m kvs3.tools.lint --config /etc/kvs3/vllm-config.json \
  --fleet /etc/kvs3/vllm-config-b.json
python -m kvs3.tools.fingerprint --model /path/to/model --revision local \
  --quant bf16 --attn-backend FLASH_ATTN
python -m kvs3.tools.smoke_keyname 'kv/ns/ab/cd/hash-g0.kv'
~~~

验证通过后，按 docs/install-deploy.md 第 7 节执行 tier2 门禁、kvcat/vLLM 健康检查和真实 e2e 请求。


## 8. kvs3-configure 工具、标定文件与风险报告

工具：python -m kvs3.tools.configure（plan / generate / check；标准库、离线、无网络；复用 TierConfig / lint_config / check_fleet / compute_fingerprint）。
完整用法与工作流见 docs/model-adaptation.md 第 0 节。

### 8.1 标定 JSON（--calibration，schema_version=1）

~~~json
{
  "schema_version": 1,
  "t0_7": {
    "samples": [
      {"length_tokens": 2048, "ttft_s": 0.105},
      {"length_tokens": 8192, "ttft_s": 0.445}
    ]
  },
  "h2d_bytes_per_s": 25000000000,
  "write_rate_bytes_s": 125000000,
  "t_fixed_s": 0.05
}
~~~

- t0_7.samples：每个样本是纯 prefill TTFT（关闭冷层，max_tokens=1）；按 length_tokens 分组取中位数后，要求 >=3 个不同长度、每个长度 >=20 样本（--allow-low-samples 可降级为 assumed + LOW_SAMPLE_COUNT 警告），拟合 T_rec(L)=a*L+b*L^2，要求 R2>=0.95 且 a,b>=0；否则报错（generate 需 --prefill-cost A,B 或 --allow-draft）。
- 可选字段 h2d_bytes_per_s / write_rate_bytes_s / t_fixed_s：缺失时使用保守回退/模板值并标记 assumed（H2D_ASSUMED / WRITE_RATE_UNMEASURED / T_FIXED_ASSUMED）；write_rate_bytes_s 进入配置时乘 0.8 留余量（WRITE_RATE_SCALED）。
- --prefill-cost A,B 直接提供系数，无 R2 证据，状态记为 assumed（NO_R2_EVIDENCE）。

### 8.2 运行时日志（--runtime-log）

解析 vLLM 日志中的 Registering full CPU offload region rank=0 (row=..., slot=... bytes)、tokens_per_chunk=N 或 tokens_per_hash=N + blocks_per_chunk=M、tp_size=N、mla_single_copy=true|false。runtime row 在 tokens_per_chunk 已知（日志或 --tokens-per-chunk）时为权威值，与公式 b_tok 不一致会告警 RUNTIME_ROW_MISMATCH 并采用 runtime；缺少 tokens_per_chunk 时若 row 与估算不符提示 RUNTIME_ROW_MISMATCH_TCP_UNKNOWN（未完全核对）。

### 8.3 状态、退出码与报告字段

- status：ok（calibration fit + 标定 h2d/write/t_fixed + 模板拓扑完整）；assumed（使用 CLI prefill-cost/H2D/写速率、低样本、缺标定控件、默认拓扑、runtime 未核对等）；draft（generate --allow-draft 且缺标定：prefill_cost={a_s_per_tok:0,b_s_per_tok2:0} 且 mode=ttft，冷读准入失败关闭）；invalid（校验错误）。
- 退出码：plan 0 查看成功 / 2 输入错误；generate 0 成功 / 1 校验错误或 blockers（不写配置）/ 2 输入 IO 用法错误 / 3 draft 已写出但未就绪；check 0 通过（可有 warning）/ 1 校验错误 / 2 输入 IO 错误。
- 风险报告 JSON 主要字段：schema_version、status、model{arch,b_tok_bytes,source,fields_used,kv_dtype,tp_size,mla_single_copy}、fingerprint{value,source}、layout{tokens_per_chunk,block_size,row_bytes,target_range,source,runtime_checked}、fit{a,b,r2,n_samples,n_lengths,source}、cost{b_share,tp_eff,points[{L,chunks,bytes,t_rec_s,eta_s,b_star_faster,b_star_admit,ttft_viable,budget_viable}],target_context,recommendation}、policy（派生字段）、warnings[{code,field,message}]、blockers、validation{lint_errors,structural_only,errors}。
- 生成的配置不包含运行期注入键（row_bytes/tokens_per_chunk/tp_size/instance_id/mla_single_copy）、凭据、或报告元数据；检测到 benchmark 覆盖值（floor>=30000 且 budget>=60 或 breaker.p99_s>=120）时 generate 会重置并告警 BENCHMARK_VALUES_RESET。 <!-- no-claim: 配置生成器校验规则说明 -->

### 8.4 内部 API 兼容说明

TierConfig.parse 与 lint.lint_config 新增向后兼容关键字参数 require_credentials_file/check_credentials_file（默认值保持原行为）；工具在凭据文件不在本机或 credentials_file=null 且无 AWS 环境变量时使用结构校验并给出 CREDENTIALS_* 警告，部署机必须再跑原 lint（完整 0600/属主检查）。
