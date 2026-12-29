# pkvrfs（kvs3）第三轮整改实施计划（R3 / 方案 D）

- 基线：`/home/alex/Projects/KVS3`，提交 `32b6a4e`（工作树仅有 `dev-docs/review*` 未跟踪文档）。
- 依据：`dev-docs/review_r2/REVIEW_REPORT_R2.md`、`dev-docs/review_r2/FACTS_R2.md`、`dev-docs/REVIEW_REMEDIATION_2026-12-22.md`、`dev-docs/review/REVIEW_REPORT.md` 与 `dev-docs/review/FACTS.md`，并已抽查当前源码（行号均以本基线为准）。
- 原则：三项硬性要求（zero-copy 执行效率、全部工程债、全部缺口）都是 P0；不设“延后”出口。若发现范围外新缺陷，进入同一缺陷池，不推迟本轮。

---

## 0. 源码抽查确认的现状（计划的事实基线）

1. **GET 载荷仍多次触碰**：`crates/kvs3-common/src/s3/http1.rs:264-291` 分配 body Vec + 64 KiB `chunk`，逐块 `extend_from_slice`；`crates/kvs3-engine/src/get.rs:169-195` 先整对象 `verify_get`（`verify.rs:74` 全量 `xxh3_hex(&resp.body)`），再 `slots.rs:76-78` `copy_nonoverlapping` 到槽位。`get.rs:36-204` 逐键执行；`get.rs:206-228` 以 `K_WAY=8` 锁步 `join_all`。
2. **调度/预算现状**：`lib.rs:957-997` 活跃读作业上限 `max_inflight_reads / K_WAY = 4`，写作业要求 `active_reads == 0`；`get.rs:58-83` 先取 `get_sem` 后等 Q_max；`budget.rs:19-101` `b_max`/EMA、`read_demand_bytes_per_s()` 恒为 link；`budget.rs:38,120-162` 写令牌桶容量仅为 `rate×1s`；`policies.py:190-207` L5 截断后置 `store_frontier_ok=False`（`policies.py:151-153` 后续作业 L3 直接空计划）。
3. **写路径现状**：`put.rs:51-82` claim 200 ms 有效超时、失败整作业失败；`put.rs:111-114` `busy/tombstoned` 报 `FAIL_TRANSIENT`；`put.rs:271-309` publish/release 在完成前同步 await；`put.rs:159-165` 已借用槽位切片（ZC-5 正确，须保持）；`put.rs:86-135` 每键检查取消早于 claim 结果匹配（R2-08）。
4. **CONTROL 现状**：`kvcat_client.rs:26` 所有调用固定 `timeout_ms=200`；`lib.rs:389-413` fenced 快照不允许 S3 回退；`kvcat state.rs:541-589` 快照在读锁内 `present_keys+sort`，JSON+base64；`lib.rs:766-777` 切换先改 ns/local_epoch 再 register/snapshot，失败无重试；`lib.rs:1618-1622` `drain_fenced` 粘滞；`lib.rs:561` `initial_init` 无条件 `fenced=false`；`state.rs:947-1022` `_epoch.json` 固定根键、bump 非条件写；`snapshot.rs:7-13,59-139` meta 键未按桶分区、读取错误静默视为无状态。
5. **GC 现状**：`gc.rs:179-204` 每个 tick 无条件读锁全表扫描并克隆叶子；`gc.rs:237-264` 只从 tick 初始叶子挑选，无锁存，单 tick 可批量墓碑；`state.rs:193-195` 写死 8000 条日志，`append_delta` 每对象一条；`state.rs:239` purge 再追加一条；`gc.rs:309-341` 按 `cfg.s3_bucket` 删除；`gc.rs:73-150` 复核在 `gc_tick` 内串行；`gc.rs:267-275` 写锁全表 retain。
6. **部署/鉴权现状**：`deploy/iam/kvcat-policy.json:31-42` 未授权 `kvcat-meta/_epoch.json`；`deploy/iam/instance-policy.json:14-27`、`kvcat-policy.json:15-30` `ListBucket` 带 `StringLike s3:prefix`；`deploy/rustfs/bucket-init.sh:19,27-28` admin PUT 无请求体、错误用 `|| true` 吞；`kvcat.service` 无 `RestartSec`/`StartLimitIntervalSec`；`kvcat api.rs:83-91` `check_admin_auth` 回退 data token；`kvcat config.rs:55-57` 无 `deny_unknown_fields`。
7. **测试/构建现状**：`tests/mock_vllm/vllm/v1/kv_offload/tiering/base.py:110-159` 的 `TieringOffloadingSpec`/`ReqContext`/`SecondaryTierManager` 注入真实 vLLM 0.35.0 不存在的属性、错误模块路径 `vllm/v1/kv_connector/v1/offloading_connector.py`；`tests/conftest.py:20` `ROW_BYTES=64`；`tests/support/harness.py` 用 `bytearray` 作为 primary view 且以 `insecure=true` 启动 kvcat；`ci/pipeline.yml:18` 的 `pytest tests/mocks3` 无测试文件，仓库无真正 CI 工作流；`Cargo.toml:41-44` 无 `target-cpu`。

---

## 1. 完整范围清单

### 1.1 三项不可妥协的验收定义（总门禁）

| 硬性要求 | 必须达成的验收（缺一不算完成） |
|---|---|
| **1. 执行效率 / zero-copy 第一优先级** | ① GET：生产路径 100% 走 `get_into`，直接 recv 进槽位，无 body `Vec`、无 64 KiB 中转块、无 `body→slot` memcpy，流式 xxh3 边收边算；`get_into_total{mode="slot"}` 计数 = GET 成功+校验失败总次数，`get_into_fallback=0`；72 MiB/20 MiB 对象路径上用户态只触碰 1 次（接收进槽位，哈希在同一遍完成）。② LOOKUP/提交/完成：无 `Vec<Vec<u8>>` 逐字节 PyO3 提取、无每查询 hex kid 分配、无 `json.dumps`/`serde_json` 元数据往返；`contiguous_present`/`lookup_probe`/`submit_put` 使用借用 bytes/缓冲区或 numpy 视图 + 单次扁平存储。③ CONTROL：快照二进制 v2（无 JSON/base64/多次全量克隆），kvcat 后台按 seq 限量重建、`/snapshot` 返回预构建 `Bytes`，引擎只做一次指纹解码；`snapshot_build` 不持 namespaces 锁执行；`delta_log_capacity` 生效。④ PUT 保持 ZC-5：用户态零拷贝发送不回退（无 `to_vec`）；xxh3 只对槽位切片流式/分块计算。⑤ 基准：本地 loopback 微基准 + 真实机可观测指标（SSH 中继受限时用本地/loopback 基准替代吞吐结论），给出改造前后每对象 CPU、RSS、缺页、吞吐报告并达门槛（见 §4.3）。 |
| **2. 全部工程债第一优先级** | ① kvcat 全链路 S3 调用都有 connect/read-idle/total 超时、keepalive、可控连接池与重试，优雅退出前持久化；② 真实组件门禁：真实 vLLM 0.35.0（含 CPU-only 容器/venv）+ 真实 RustFS 1.1.0（本地/远程）+ `deploy/iam` 最小权限账号 + mocks3 对齐；`tests/mock_vllm` 对齐真实 0.35 的对象语义（memoryview、OffloadingSpec 属性、签名、JobResult/ReqContext/Connector 路径、metrics）；③ IAM 最小权限分模型桶、`ListBucket` 修复、admin/data token 强制且数值/权限分离、未知配置键拒绝；④ 迁移/配置/CI/构建：meta 分区迁移、状态/快照版本迁移、真实 CI 工作流、构建 ID、无跟踪 `.so`、`requires-python` 与 `x86-64-v3` 产物策略；⑤ GC 索引化/规模化、单条批量 delta、purge 不追加、ST-1/2 残留、EF-8/9 残留、DWPD/容量计量；⑥ fenced 全部缺陷（两阶段提交、epoch 分区与代际、drain 顺序、启动栅栏、S3 回退、超时、pn_id 报告）。 |
| **3. 补齐全部缺口第一优先级** | 第二轮报告 `R2-01`～`R2-37` 全部有工作包、测试、验收（见 1.2）；第一轮 26 项 NOT_FIXED、26 项 PARTIALLY_FIXED 残留、2 项 WORSE、全部 FIXED 回归保护（见 1.3）逐项闭环；不新增“延后”条款，整改记录不得再出现“已修但未验证”的表述。 |

### 1.2 第二轮问题 R2-01～R2-37 全量映射

> WP 编号对应 §2 工作包。每项验收都包含“新增回归测试”+“真实机/门禁验证”两列要求。

| 编号 | 级别 | 核心修复要点 | WP | 验收 |
|---|---|---|---|---|
| R2-01 | critical | epoch 文件按数据桶分区 `kvcat-meta/_epoch/<bucket>.json`，内容含 `bucket/model_fp/generation/epoch`；加载校验归属、单调不小于描述符最大 `fenced:N`；条件写（1.1.0 If-Match，1.0.7 单写者 owner 校验）；ns 字段加入 kvcat 代际 ID；禁止共用 meta 且启动时检测他人 owner/ns | WP4 | 两 kvcat 共用 meta 时第二者拒绝启动或 epoch 互不覆盖；重启 kvcat 后 epoch 不回退；旧 ns 不被复用；单测 + 真实 fenced 重启测试 |
| R2-02 | high | fenced 切换改两阶段：临时 ns→register→快照（含 S3 同 ns 回退）全部成功后一次性提交 ns/local_epoch/presence；失败保持 fenced 并退避重试；导出 `switch_pending`/`switch_last_error`；重试期间不写回 local_epoch | WP4 | 注入 register/snapshot 500/超时后自动恢复；切前不改变 ns；无永久卡死 |
| R2-03 | high | 删除固定 200 ms：所有 kvcat 调用按类型传超时（snapshot 30 s 流式、register/claim/publish 1–2 s、delta/heartbeat/epoch 0.5–1 s）；fenced 取得 epoch 后允许同一 ns 的 S3 快照回退并校验 `snap.ns`/代际；kvcat 后台快照 + 最近结果返回 | WP4/WP3 | 慢快照/大快照不超时；fenced 在 kvcat 不回退时仍能 ready/切换；超时可配置并被单测断言 |
| R2-04 | high | 叶子堆 `BTreeSet<(class_order, t_access, key)>` 增量维护；墓碑父节点变叶子后同 tick 立即入堆；hw→lw 锁存直到达到 lw 或候选耗尽；补冷热链与参考实现对比单测 | WP3 | 热/冷两类链被墓碑热对象比例与逐个重扫参考一致；一次触发达到 lw 目标且不超选 |
| R2-05 | medium | `initial_init` 不无条件清栅栏；`fence()` 记录观察到的全局 epoch/序号；仅当 drain 发生在观察到新 epoch 之后才允许采纳；切换期间 drain 序号变化则保持 fenced；提供显式 `notify_weights_loaded/ fence_for_epoch` | WP4 | fake kvcat 前几次 503 + 期间 fence()，恢复后 `fenced==1`；切换中 fence 不丢栅栏 |
| R2-06 | medium | ns 构造期字段加入 `none_hash_algo`、`python_hash_seed_fp`、`vllm_minor` 等可确定标识；`none_hash_fp` 不进 ns_id；kvcat 提供重置 fp admin 接口、409 返回已存 fp；miss_only 实例周期重注册自愈；导出 miss_only/fenced gauge 与告警；不同种子实例并发检测 | WP4/WP11 | 修改 PYTHONHASHSEED 得到新 ns（不静默 miss_only）；错配实例先注册时可重置恢复；gauge 导出 |
| R2-07 | medium | 复核移出 `gc_tick`：独立任务、并发 4–8、FIFO+HashSet 去重、单次 1–2 s；先比对 HEAD 的长度/`kv-*` 头，仅 xxh3 原因且头一致才流式 GET 复核；负缓存 10 min；按 instance 限速；用实时时钟；interval `MissedTickBehavior::Delay`；上报比例指标 | WP3 | 单实例误 MAC 不填满队列/不饿死 GC；头部损坏可确认；宽限期不被侵蚀 |
| R2-08 | low | 取消/超时分支在 continue 前若已 granted 则加入 release；claim 超时/长度不符 best-effort release 全部键；release 独立更宽超时；claim TTL 与续约策略；`__invalid_i` 不参与 claim | WP7 | drain/取消/claim 超时后其他实例可立即 claim；单测覆盖四条漏 release 路径 |
| R2-09 | low | `parse_delete_result` 按元素名跟踪 `<Key>/<Code>`；单测覆盖 RustFS legacy（Error: Code,Key；Deleted: DeleteMarker,Key）与 AWS 顺序；mocks3 输出/注入 Error | WP5 | 两种 XML 顺序解析正确；版本桶 DeleteMarker 不误判 |
| R2-10 | high | epoch 移入已授权 `kvcat-meta/_epoch/<bucket>.json` 并同步 kvcat-policy（资源 `kvcat-meta/*`）；403 明确 IAM 提示；仅 fenced 致命、static 有界重试后降级；service 加 `RestartSec=5`/`StartLimitIntervalSec=0`/`After=Wants=rustfs.service`；最小权限账号门禁用例 | WP1/WP2 | 最小权限账号 kvcat 能启动+bump+GC 删除；重启节点单元不进入 failed |
| R2-11 | high | 引入 `FAIL_SKIPPED`（busy/tombstoned/按策略不写/claim 不可用）：`ok=false` 但 Python `success` 只看层健康（transient/config/corrupt），`bytes=0`；模板去掉 `failure_threshold` 或改为不触发层失败；claim 失败永不触发 vLLM 失败背压；补并发同前缀契约测试 | WP7/WP9 | 两实例并发写同一前缀 `success=True`、0 拆除；kvcat 250 ms 停顿不触发 vLLM 失败丢弃 |
| R2-12 | medium | 两份 IAM 去掉 `s3:prefix` 条件（或改 `StringLikeIfExists`）；missing object 返回 404；register S3 回退/快照回退在最小权限下可走通；kvcat 复核 403 归类降级；mocks3 加载 `deploy/iam` 并覆盖 missing-key 403/404 语义 | WP1/WP10 | 最小权限账号缺失对象 GET/HEAD=404；NoSuchKey→HEAD-404→墓碑链路端到端；register 回退成功 |
| R2-13 | medium | bucket-init `check_admin` 传 JSON body（durability/etag），GET 回读断言 `.mode/.algorithm`；kvcat-meta 在循环前创建且保持 strict；create-bucket 只容忍 `BucketAlreadyOwnedByYou`，不用 `|| true`；临时文件 mktemp、显式凭据；检测 RustFS 1.0.7 兼容分支（见 §4.4）；shellcheck+CI 冒烟 | WP1 | 1.1.0 上脚本成功并回读断言；1.0.7 兼容模式显式跳过并告警；归还旧 30 天 Lifecycle 被覆盖 |
| R2-14 | medium | kvcat 启动对 epoch/持久化状态做有界退避重试（1→30 s），期间不 bind 或 healthz 503；仅确定性配置/403 退出；service 重试配置；与 R2-30 合并实现 | WP2 | 模拟 RustFS 启动延迟，kvcat 自动恢复；systemd 单元配置检查 |
| R2-15 | low | Python `_WRITE_KEYS`/`WritePolicyConfig`/`to_json`/engine 补 `allow_unclaimed_writes`；`max_pending_bytes=0` 统一语义（要求 ≥1 或明确禁写，两层一致）；删死条件 `max_pending>0` | WP7 | 配置文件可开启该键并到达引擎；0 值两层一致拒绝/行为一致；单测 |
| R2-16 | low | metrics 定义增加 `breaker_write_state/fenced/miss_only/ready`，真实 vLLM stats 路径导出；单测断言真实 `OffloadingConnectorStats` 中存在 | WP8 | 真实 vLLM 启动后四个 gauge 可见；`_fill_real_stats` 单测 |
| R2-17 | low | `ns_id`/`config_info()` 使用 `engine.current_ns_id()`；fenced 切换后日志+gauge 暴露当前 ns | WP4 | 切换后 config_info 与实际对象路径一致 |
| R2-18 | high | 去掉作业级活跃上限与 K_WAY 锁步：全局对象级调度（最多 `max_inflight_reads` 个在途对象），SRPT+老化+截止期；排队作业按截止期过期；准入 q 含排队字节；Completion/指标区分队列过期与传输超时；补 4×128K 注入 32K 压测 | WP6 | 32K 请求不再等 13.7 s；4 作业可跑满链路（loopback 基准）；队列过期即时完成 |
| R2-19 | high | 写出队恢复只看读队列是否为空（或最大读时暂停+最小写份额+老化）；PUT 截止期从提交起算；排队超时快速失败释放 pin/写字节；导出 PUT 排队时长 | WP6/WP7 | 持续读下 PUT 不致饿死；排在其后的 PUT 延迟与背压指标可观测并达标 |
| R2-20 | high | 增量维护 present/tomb/total_len/tomb_phys/叶子索引；GC 统计 O(1)、只有 usage>hw 才触碰叶子索引；retain/到期删除改索引/分批；长操作 spawn_blocking；按 ns 分锁（至少满足指标） | WP3 | 100 万/500 万对象模拟下 GC tick 持锁 p99 <10 ms；国家接口 p99 达标 |
| R2-21 | high | GC 单 tick 墓碑合并为一条 Delta；purge 不再 append delta；日志按条数+时间保留、`delta_log_capacity` 生效；每轮 GC 后触发后台快照；引擎连续 410 指数退避并告警 | WP3 | 一次 GC 只产生 1 条 delta；不触发全舰队 410；日志容量配置生效 |
| R2-22 | low | `submitted` 起算总时延、另记 service/queue 时间；γ 用逐样本 `actual/t_rec` 与超时事件，健康时允许回升；递增 `load_deadline_total`；`request_seconds` 含排队 | WP6/WP8 | 人为队头阻塞时 γ 触发调节；指标含排队/服务两段 |
| R2-23 | low | 独立于 absent 的按键本地冷却（Parent 不匹配、403、SlowDownRead 记 60–600 s）；跨时间多次 SlowDownRead/403 报 suspect 给 kvcat 复核；Python 按 `failures` 分类出指标 | WP5/WP8 | 同一确定性坏键不反复下载；冷却到期复查；不误墓碑 |
| R2-24 | medium | 非 insecure 强制 `admin_token(_file)` 存在且与 data token 不同；`deny_unknown_fields`；admin 路由独立监听或 IP 白名单；insecure 仅测试且限制 loopback | WP1 | 缺/拼错 admin token 启动失败；data token 调 admin 返回 401/403；未知键启动失败 |
| R2-25 | low | `get_into` 解析响应头后先校验 200/CL==row_bytes，不符不读 body 并关连接；所有非槽位读取按调用上限（64 MiB/8 MiB/64 KiB）；严禁 1 GiB 预留 | WP5 | 超大 CL 响应不增加 RSS、不读 body；`StoreError::LengthMismatch` 分类正确 |
| R2-26 | low | 按文档逐项同步：最小 kvcat.toml 含 token、默认 127.0.0.1、health/admin 示例带 Bearer、protocol/config-reference 补 `/v1/epoch`、claim/release、鉴权、meta 桶；Docker 发放 token 与 configure 覆盖参数；README/IAM/runbook 按实际权限重写；`umask 077`；dev-plan/FINAL_PLAN 整改条款修正；`requires-python`、`http://` 文案统一 | WP1/WP12 | `docs/check`：按文档命令从干净环境可完成启动、健康检查、最小权限部署；条款与代码一致 |
| R2-27 | low | `append_delta` 使用 `cfg.delta_log_capacity`；kvcat 所有 S3 调用统一套 `s3_timeout_ms`+退避；文档同步 | WP2/WP3 | 修改配置生效；挂起 RustFS 时 GC/持久化在超时后返回而非无限挂 |
| R2-28 | critical | `drain_fenced` 改为带观察序号的栅栏：仅采纳“观察到新 epoch 之后发生 drain”的 epoch，或显式权重版本；不再永久粘滞 | WP4 | 无关 sleep/reset 后 bump 不会让旧权重实例切换；滚动发布顺序安全 |
| R2-29 | high | meta 键按数据桶分区 `kvcat-meta/<bucket>/...`；state 文件内写 bucket/owner/generation 并校验；reconcile/persist 只处理本 bucket 注册的 ns；共享前缀检测他人 owner/ns 时拒绝启动并告警；ETag/条件写；补双 kvcat 共用 meta 集成测试 | WP4 | 两个 kvcat 共用 meta 桶互不加载/覆盖/GC；第三方状态无污染 |
| R2-30 | medium | `load_all_persisted` 返回 Result（LIST/GET/解压/解析失败均错误）；bind 前有界重试，失败不启动；加载失败的 ns 禁止 persist 覆盖；state 带版本号+代际；`persisted_load_errors` 指标；mocks3 注入 503 单测 | WP2 | 注入一次 state GET 503 后重试成功或拒绝启动，state 不被覆盖；指标/日志可见 |
| R2-31 | medium | 描述符/register 加 `bucket`/`endpoint_id`，kvcat 校验不一致 409 并令实例 miss_only+告警；模板一模型一 kvcat，catalog_url 按模型占位符参数化；lint 检查 catalog/bucket 一一对应；GC 发现 usage 不降时降级告警；恢复长 TTL 防泄漏兜底规则（或明确由 reconcile 兜底） | WP1/WP4 | 错桶实例注册失败；模板按模型独立部署；GC 不持续淘汰本桶有效对象 |
| R2-32 | medium | 记录已 purge 未回收字节及时间；`need` 扣除 `trash_pending_phys`，待 usage 回落或冷却期后清除；删除轮后冷却再启动下一轮；interval Delay/Skip；补时钟/多 tick 单测 | WP3 | 模拟 trash 滞后不再连续多轮淘汰；稳态多删 ≤1 tick |
| R2-33 | high | 移除 `store_frontier_ok` 永久闭锁：L3 缺父只拒绝当前作业；写令牌改为作业级容量/透支，引擎按速率 pacing，L5 不按令牌截断；所有作业键立即登记 `pending_writes`；背压丢弃后的父键补写策略（同请求 pending 账本+允许下一作业重试，见 §3）；修正整改记录与文档；FakeEngine 支持 pending 语义 | WP7 | 作业 N 被 L5 限制后 N+1 仍能写/或按新模型无截断；128K 请求写入比例显著提升；跨作业单测 |
| R2-34 | medium | ns 最后活跃时间；bump/retire 且对象清空、无活跃实例时回收 ns 和 kvcat-meta 文件；未知只读 ns 不建条目；persist 只写有变化 ns；大 purge 后 shrink；补清理单测 | WP3/WP4 | 反复 bump statement 数不增长；meta 对象随回收删除；内存回落 |
| R2-35 | low | 作业出现首个非 OK 批次结果后停止为其余键发起新请求并标 `FAIL_CANCELLED`（可配容忍窗口）；每批前检查读熔断；熔断打开时 dispatcher 直接完成排队读作业 | WP6 | 失败注入后后续未发请求数=0；熔断打开时排队作业立即完成 |
| R2-36 | low | `irq.sh` 按 `/sys/class/net/$NIC/device/msi_irqs/` 枚举中断，写入该 NUMA 节点 CPU 列表（`/sys/devices/system/node/node$NUMA/cpulist`）并分配不同 CPU；失败不吞；文档要求处理 irqbalance | WP1 | 脚本 dry-run/测试检查生成 CPU 列表合法；文档更新 |
| R2-37 | medium | 写不就绪/挂起时 `run_put_job` 每键前检查 `is_write_ready()` 与写熔断，不就绪快速失败；dispatcher 对排队 PUT 在写不就绪/超时后批量失败；put_sem/PUT 超时计入写熔断并按并发度设最小样本；按时间限制积压；验证 pause/sleep 快速结束 | WP7 | 存储挂起时 pause/sleep 等待时间 ≤put_timeout+秒级；快速释放积压 |

### 1.3 第一轮旧编号全量闭环（NOT_FIXED / PARTIAL / WORSE / FIXED 回归）

> 表内所有“旧残留”项都必须在本轮有代码、单测、门禁三层闭环；FIXED 项只做回归保护，不允许因重构回退。

| 旧编号 | 上一轮状态 | 本轮必须处理的内容 | WP |
|---|---|---|---|
| ZC-1、ZC-3、ZC-4 | NOT_FIXED | GET 直写槽位 + 流式 xxh3 + 去中转块/body/写槽拷贝；AVX2 构建策略 | WP5 |
| ZC-2 残留 | PARTIALLY_FIXED | 去掉 body 分配；非槽位读取按调用上限；`store`/`List` 超限保护 | WP5 |
| ZC-6 | NOT_FIXED | 二进制快照 v2、后台预构建、`Bytes` 响应、单次解码、增量追平 | WP3 |
| ZC-7 | NOT_FIXED | PyO3 借用 bytes/缓冲区、numpy 零拷贝视图、批量 present、去 hex kid 分配、去元数据 JSON | WP8 |
| EF-2 残留 | PARTIALLY_FIXED | `remaining_bytes` 真实递减、`GetJob.pos` 使用、队列字节计入准入、去 K_WAY 锁步、对象级调度 | WP6 |
| EF-3 | WORSE | 解决单作业锁步/任务 CPU 串行；对象级并发与分块哈希 | WP6/WP5 |
| EF-4 残留 | PARTIALLY_FIXED | Q_max 下限、EMA 仅饱和时收紧、Notified 先注册、预算先于许可、心跳/采样唤醒 | WP6 |
| EF-5 | NOT_FIXED | 真实读需求上报 + kvcat 仅在有需求实例间 max-min/工作守恒 + 可用带宽估计 + 准入缓存 TTL | WP6 |
| EF-6 | NOT_FIXED (实际无效) | R2-33 完整修复：J5 令牌不永久截断、L3 不闭锁、作业级预算/pacing、缺父补写 | WP7 |
| EF-7 残留 | PARTIALLY_FIXED | 叶子索引、批量弹出、增量计数、GC 不再 O(N·E) | WP3 |
| EF-8 残留 | PARTIALLY_FIXED | 二进制快照、后台重建、最近快照+delta 追平、410 指数退避、delta 日志容量、快照请求独立超时 | WP3 |
| EF-9 / R2-20 | WORSE | 增量索引、按到期时间索引、shrink/分批、spawn_blocking、按 ns 分锁或等价低停顿方案 | WP3 |
| EF-10 | NOT_FIXED | O(1) 分桶计数/直方图、无锁读 `read_ready`、每 100 ms 评估 p99、最小样本阈值 | WP8 |
| EF-11 | NOT_FIXED | 指标常量标签、MetricDef 缓存、inflight 计数 O(1)、ReqState 前缀缓存、批量存在性探测、引擎 `stats()` 轻量快照 | WP8 |
| EF-12 | NOT_FIXED | 先上报 Completion 再异步 publish/release；分块退避发送；claim 时间独立 | WP7 |
| EF-13 残留 | PARTIALLY_FIXED | `on_thread_start` 绑核、错误不 `let _` 吞、不绑调用线程、多 DP 不重叠、亲和性测试 | WP9 |
| EF-14 残留 | PARTIALLY_FIXED | `io.connections` 生效、SO_KEEPALIVE/空闲淘汰、仅陈旧池连接首错重试、池化连接过期 | WP5 |
| C-2 残留 | PARTIALLY_FIXED | 凭据热刷新（文件变化/403 重载）、启动 S3 探测、FAIL_CONFIG 指标/告警、认证错误不误删 | WP1/WP5 |
| C-3 残留 | PARTIALLY_FIXED | 全部并入 WP4（R2-01/02/03/05/10/14/17/28 + epoch 分区/代际/两阶段/启动栅栏） | WP4 |
| C-4 残留 | PARTIALLY_FIXED | 锁存到 lw、物理字节口径、trash 扣减、c11 多 kvcat 配额、单 delta/不追加 | WP3 |
| C-6 残留 | PARTIALLY_FIXED | p99 直方图、样本≥100、读/写独立探针与样本、探针 LIST、截止期不计错、PUT 成功采样 | WP8 |
| C-8 残留 | PARTIALLY_FIXED | pending_publishes 上限/分块/退避/413 分片；report 失败回填且有界；DefaultBodyLimit/可识别 413；丢弃指标 | WP7 |
| C-9 残留 | PARTIALLY_FIXED | 全 S3 调用超时+重试、优雅停机持久化、元数据代际 ID、启动加载先于 bind/重试、reconcile 后台并发、只 404 删除 | WP2/WP3 |
| C-10 残留 | PARTIALLY_FIXED | 4xx 告警/配置熔断、503 退避受 deadline、claim 释放全部路径、busy/tombstoned→FAIL_SKIPPED、无效键不 claim | WP7 |
| C-11 | NOT_FIXED | NVMe 设备解析/失败告警、按桶 quota/accounted 计量、写令牌真实计量或删除、每模型配额/共享份额、模板按模型独立 | WP1/WP3 |
| C-13 残留 | PARTIALLY_FIXED | none_hash fp 重注册/时效/不一致告警（并入 R2-06） | WP4 |
| C-14 | NOT_FIXED | 前缀键取合法 chunk 对齐键/优先 `get_prefix_keys`；父链不一致仅本地 MISS 不上报；多组/滑窗显式 miss-only/拒绝 | WP9 |
| C-15（已修） | FIXED | 回归保护：recompute_for_epoch 排除 none_hash_fp 单测保留 | WP4 |
| C-16 残留 | PARTIALLY_FIXED | 切换原子提交；delta/report await 后校验 ns+代际；旧 ns 响应丢弃 | WP4 |
| C-17 | NOT_FIXED | 网关 tokenizer 必填、保留可信 prefetch/never、文档化、HMAC 签名与 SE-2 共用 | WP9 |
| I-1、I-2 | NOT_FIXED | main 兼容：非 async_init 自启；finished_at 改单调时钟；main 形态契约测试 | WP9/WP10 |
| I-3 | NOT_FIXED | 背压水位按逐作业标定（默认≥0.05 s/MiB 或实测），failure_threshold 可选/移除；文档 | WP7/WP9 |
| I-4、I-5、I-6、I-11 | NOT_FIXED | 真实 OffloadingSpec 属性来源（config.parallel/engine_id/replicated_layout/groups）；稳定 instance_id+admin 列表；修正导入路径与 OffloadKey 探测键；warmup priority/max_offload_tokens 位置 | WP9 |
| I-7（已修） | FIXED | 回归保护：拒绝 https、配置/文档统一 `http://` | WP1 |
| I-8（已修） | FIXED | 回归保护：普通桶、无 lockless、claim fail-closed、TTL 覆盖 | WP1/WP7 |
| I-9（已修） | FIXED | 回归保护：meta 桶参数化+IAM 同步 | WP1 |
| I-10 残留 | PARTIALLY_FIXED | bucket-init 修好、IAM 授权、meta 创建顺序、兼容 1.0.7、文档同步 | WP1 |
| SA-1 残留 | PARTIALLY_FIXED | 写不就绪快速失败、drain 有界日志、await_releases 语义明确、drain 不丢 completion | WP7 |
| SA-3 | PARTIALLY_FIXED | 锁毒化统一 helper（不再 unwrap）、RAII CompletionGuard、循环/任务 panic 防护、drain/close 日志与超时 | WP9 |
| SE-1 残留 | PARTIALLY_FIXED | admin/data token 强制、独立 admin 监听/来源限制、未知键拒绝、明文传输告警、测试 | WP1 |
| SE-2 | NOT_FIXED | 默认不信任客户端 hints；HMAC 签名网关字段；多租户必须网关；单租户显式 `trust_client_hints=all`；配额/文档 | WP9 |
| SE-3 | NOT_FIXED | 流式 BLAKE3 MAC 覆盖 body（启用时与 xxh3 同遍）、长度前缀、配置/文档、PUT 可选签名 payload hash、分桶 IAM、读头先校验 CL；HTTP 明文限制文档化 | WP5/WP9 |
| SE-5 | PARTIALLY_FIXED | 文档改占位符、README 清理、Credentials 手写 Debug 隐去 secret、脚本无默认口令、构建产物不含路径/二进制 | WP1 |
| ST-1 | NOT_FIXED | Presence 用 `Kid` 压缩、周期性快照刷新/阈值截断、frontier TTL/LRU、stats 导出表大小 | WP6/WP8 |
| ST-2 残留 | PARTIALLY_FIXED | claims 过期索引清扫且不持久化；child_count 归零删除；instances TTL 清理+列表 API；指标改直方图/计数器 | WP3/WP9 |
| ST-3 | PARTIALLY_FIXED | io.connections/prefix_closed 真正生效或删除；去 crate 级 `allow(dead_code)`；MemoryStore/sigv4_verify 移出生产；配置文档同步 | WP9 |
| ST-4 | NOT_FIXED | RDMA 未实现显式化：删除死占位/feature gate，文档标未实现，release_token/await_releases 清理；不再被 dead_code 掩盖 | WP9 |
| BD-1 | PARTIALLY_FIXED | 真实 CI 接入、修干净 runner 失败项、构建 ID、测试加载当前 wheel、无跟踪 .so、Docker tar 排除、pytest tests/mocks3 实体 | WP0 |
| BD-2 | PARTIALLY_FIXED | `x86-64-v3`/AVX2 产物策略、opt-level=3+LTO、SigV4 signing key 缓存、分配器评估记录 | WP0/WP5 |
| TS-1、TS-2、TS-3 | NOT_FIXED | 见 WP10：mock_vllm 对齐真实 0.35 对象语义、真实 vLLM 契约作业、mocks3 加载 IAM/故障/签名独立验证 | WP10 |
| FIXED 12 项 | C-1,I-7,C-5,SA-2,ZC-5,EF-1,C-12,C-15,I-9,C-7,SE-4,I-8 | 全部加入回归套件：错误分类不误删、锁序、drain/close、PUT 槽位内联、absent 读锁、inflight 写字节、ns 排除 fp、meta 桶参数、DeleteObjects 语义、短 hash 不 panic、普通桶前提 | 全 WP 回归 |

### 1.4 工程债专项映射

| 工程债 | 现状证据 | 工作包/验收 |
|---|---|---|
| kvcat S3 全链路超时/keepalive | `http1.rs:110-133` 仅 connect 10 s 无 read timeout/keepalive；`kvcat gc.rs:315`、`snapshot.rs:19-27` 无 timeout；`s3_timeout_ms` 只在复核用 | WP2/WP5：统一 `S3Config{connect_ms, read_idle_ms, total_ms, max_idle, keepalive}`；所有 S3Store 方法内部 timeout；SO_KEEPALIVE；kvcat 的 GC/持久化/对账/复核全部通过带超时封装；故障注入测试 |
| 真实组件门禁 | `tests/mock_vllm` 非真实；`tests/support/harness.py:115` insecure；无 CI 工作流；mocks3 不加载 IAM | WP10：`tests/env/real_component.sh` + `tests/contract_real_vllm.py` + mocks3 IAM；CI 容器化 CPU-only 真实 vllm 0.35 |
| mock_vllm 对齐真实 vLLM 0.35 | `tests/mock_vllm/.../base.py:110-159` 注入不存在属性、`ReqContext` 非 slots、无 `get_prefix_keys`；`.../v1/kv_connector/...` 错误路径；`TieringOffloadingSpec` 伪造 `tp_size/instance_id/backpressure` | WP10：按真实 `OffloadingSpec/config`、`memoryview` primary view（`shape/strides/nbytes/release`）、`SecondaryTierManager` 签名与基类、`JobResult` 字段、`OffloadingConnectorStats` 元数据、`NONE_HASH` 真实公式重写 mock；删错误路径 mock；真实 wheel 契约测试 |
| IAM 最小权限与 admin/data token 强制 | `deploy/iam/*` 条件 ListBucket、通配 kv-*、无 epoch 键；`kvcat api.rs:84-89` 回退 data token；无 deny_unknown_fields；文档仍按旧权限 | WP1：分模型桶 IAM 模板/渲染脚本、ListBucket 无 prefix 条件、meta 资源 `kvcat-meta/*`、admin/data 强制分离、未知键拒绝、最小权限契约测试 |
| 迁移/配置/CI/构建 | 无 `.github`、`pipeline.yml:18` 失败项；meta 老键 `_epoch.json`/`kvcat-meta/<ns>`；tracked/生成 .so 风险；`requires-python>=3.12` 但 CI 不跑；无构建 ID | WP0/WP1/WP12：迁移工具/兼容读取（旧 epoch→按桶分区、v1 状态/快照→v2）、CI workflow、构建 ID 断言、wheel/镜像校验、发布文档 |
| GC 索引/规模/ST-1/2/EF-8/9 残留 | `gc.rs:179-204,237-264`；`state.rs:193`；`snapshot.rs:59-139`；`presence.rs:30-60`；`state.rs:555-597` | WP3/WP6：索引化 GC、单 delta、后台二进制快照、claims/frontier 清扫、ns 回收、状态加载失败保护、配额/DWPD；100 万级模拟基准 |
| fenced 全部缺陷 | R2-01/02/03/05/28 + C-3 残留；`lib.rs:548-563,732-777,1618-1622`；`state.rs:947-1022` | WP4：epoch 分区+代际+两阶段+观察顺序栅栏+启动保持+按类型超时+S3 回退+旧 ns 不复活 |

---

## 2. 分阶段工作包（含文件:行、设计、依赖、风险、回滚）

> 约定：每个 WP 完成即“可合并、可测试、可回滚”；所有提交不得破坏 main 门禁。WP0 先于一切，WP1–WP4 为部署阻断先修，WP5–WP9 为性能/语义主体，WP10–WP12 与实现并行推进（测试先写）。

### WP0 基线门禁、构建/CI、测试基础设施（工程债 + BD-1/2 + 前置）

- **覆盖**：BD-1、BD-2 的构建部分、真实 CI；为后续所有 WP 提供构建 ID、benchmark 骨架、单测可运行性。
- **文件:行**：
  - `Cargo.toml:1-44`（profile、`[workspace]`、新增 bench/feature）；
  - `pyproject.toml:1-14`；`ci/pipeline.yml:1-43`；新增 `.github/workflows/ci.yml`（或项目实际托管 CI 对应文件）；
  - `tests/conftest.py:9-20`；`deploy/docker/build-image.sh:176-178`；`deploy/docker/Dockerfile:1-70`；`tests/mocks3/`（新增 `test_mocks3.py`）；`tests/mock_vllm/` 先建契约标记目录；
  - `crates/kvs3-engine/src/lib.rs:1668-1674`（导出模块）或新增 `build_id` 常量。
- **设计**：
  1. 在 `kvs3-common` 生成 `build.rs`/常数写入 git commit hash + dirty 标记 + feature；Python `_native.__build_id__()` 暴露；`conftest.py` 启动断言 `_native.__file__` 位于构建产物且 `__build_id__` 等于当前 `git rev-parse --short HEAD`（CI 用 `KVS3_BUILD_ID`），禁止从源码树静默加载旧 `.so`。
  2. 统一构建：`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --workspace`；`maturin build --release`，wheel 内含 `kvs3/_native.abi3.so` 与 build_id；`python -m pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100`；contract/engine/e2e/mocks3 全部真实测试文件。
  3. 修复 `ci/pipeline.yml`：`pytest tests/mocks3` 改为存在的 `tests/mocks3/test_mocks3.py`；去掉对 `/etc/kvs3/*` 的默认 lint，改用 `tests/fixtures` 临时 0600 文件或 `conftest` fixture；release 构建注入 `RUSTFLAGS="-C target-cpu=x86-64-v3"`（生产主机 x86-64-v3 需在文档与启动自检中校验：CPU 不支持则明确报错；同时保留 x86-64 基线构建用于开发机）；release profile 设 `opt-level=3, lto="fat", codegen-units=1, panic="abort"`（FFI 边界仍 catch_unwind，需确认 panic=abort 会影响 pyo3 捕获：**保留 unwind**，仅改前两项）。
  4. Docker build 的 tar 排除 `*.so`/`__pycache__`/`dist`；镜像内 `KVS3_BUILD_ID` 标签与 `verify_wheel.py` 校验。
  5. 基准骨架：新增 `benches/paired_get.rs`（或 `tests/bench` 可被 `cargo run --release --bin kvs3-bench` 调用）和 `benches/local_loop_server`；`benches/run_r3.sh` 统一产出 JSON 报告。
- **依赖**：无（所有 WP 依赖 WP0 的构建/测试基础设施）。
- **风险**：CI 环境无 GPU 时真实 vllm wheel 体积/依赖大——以 CPU-only `vllm==0.35.0` wheel 或预构建镜像运行 contract；`target-cpu=x86-64-v3` 老 CPU 兼容——构建分两种并做启动检测。
- **回滚**：CI 与构建脚本独立提交，可 revert；不改运行时代码。
- **验收**：干净 runner 一条命令全绿；`_native` build_id 与源码一致；`pytest tests/unit` 100% 行+分支；无跟踪 `.so`；bench 骨架可跑。

### WP1 部署工件、IAM、鉴权、配置与迁移（P0 阻断 + 安全工程债）

- **覆盖**：R2-10、R2-12、R2-13、R2-14（service 部分）、R2-15、R2-24、R2-26、R2-31（模板/lint 部分）、R2-36、C-2 启动探针/凭据刷新接口、C-11 配置部分、I-7/I-8/I-9/I-10 回归、SE-1/SE-5 残留、工程债“迁移/配置/构建流程”。
- **文件:行**：
  - `deploy/rustfs/bucket-init.sh:1-34`；`deploy/iam/instance-policy.json:1-48`、`deploy/iam/kvcat-policy.json:1-54`；新增 `deploy/iam/render_policies.py` 或模板参数说明；
  - `deploy/kvcat/kvcat.service:1-13`、`kvcat.toml:1-25`；`deploy/vllm/*.json:1-120`；`deploy/rustfs/irq.sh:1-15`；
  - `crates/kvs3-kvcat/src/config.rs:55-180`、`kvcat/src/api.rs:83-91,238-265`；`crates/kvs3-engine/src/config.rs:1-150`；`python/kvs3/config.py:16-39,320-470`；
  - `docs/install-deploy.md:1-400` 对应行、`docs/config-reference.md`、`docs/protocol.md`、`docs/ops-runbook.md`、`deploy/README.md`、`deploy/docker/README.md`、`deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve`；
  - `crates/kvs3-common/src/s3/http1.rs:389-560`（凭据刷新/START 探针接口）；`crates/kvs3-engine/src/lib.rs:360-388,517-566`。
- **设计**：
  1. **IAM**：
     - `instance-policy.json` 模板化：资源改为 `arn:aws:s3:::${bucket}/kv/*`（每模型独立账号/策略）、`arn:aws:s3:::${bucket}/_ns/*`（仅 Get/Put 本模型桶，文档明确跨实例写风险）；`kvcat-meta/*` 仅 Get；删除 `ListBucket` 的 `s3:prefix` 条件（或改用 `StringLikeIfExists`，在 RustFS 1.1.0 上验证；优先直接无条件授予 `ListBucket` on `arn:aws:s3:::${bucket}`，因为探针与缺失对象暴露都需要）。
     - `kvcat-policy.json`：数据桶 `kv/*` Get/Put/Delete + 无条件 ListBucket；meta 桶 `arn:aws:s3:::${meta_bucket}/*` Get/Put/Delete + ListBucket；不再硬编码 `kvcat-meta`，提供 `render_policies.py --bucket kv-xxx --meta-bucket kvcat-meta --out ...`，文档用生成命令。
     - `mocks3` 加载策略（WP10 实现）提供最小权限契约。
  2. **bucket-init.sh 重写**：
     - `check_admin(path, method, body)` 使用 `-H 'content-type: application/json' --data-binary "$body"`，HTTP 非 200 失败；`curl>=8` 检查保留；临时文件 `mktemp`、`trap` 清理。
     - 先 `create-bucket kvcat-meta`（只把 `BucketAlreadyOwnedByYou` 视作成功；其他错误打印响应并 `exit 1`，去掉 `|| true`）；kvcat-meta 保持进程级 strict（不执行 durability 设置或显式 `mode:"strict"`）。
     - 探测 RustFS 版本/能力：对已建桶 `GET .../bucket-durability/<b>` 若 404/405/501/非 JSON 则判定为 1.0.7 兼容模式（设置 `KVS3_RUSTFS_COMPAT_1_0=1` 时只告警并跳过 durability/etag，仍执行 create-bucket/lifecycle 校验）；1.1.0 路径：PUT durability（`KVS3_BUCKET_DURABILITY_MODE` 默认 `file-sync`，允许 `strict`）、PUT etag `{"algorithm":"xxh3"}`，GET 回读用 python/jq 断言值非 null 且等于目标；data 桶 lifecycle 只留 `AbortIncompleteMultipartUpload`，移除旧 30 天 Expiration（并覆盖旧规则）。
     - 明确输出每桶最终 durability/etag/lifecycle 摘要；CI shellcheck + 真实 RustFS 1.1.0 冒烟。
  3. **token 强制**：`kvcat config.rs` 加 `#[serde(deny_unknown_fields)]`；`validate()` 非 insecure 要求 `auth_token(_file)` 与 `admin_token(_file)` 均存在、非空、`admin != data`；`load_token_files` 校验 0600 与属主；`check_admin_auth` 去掉 `.or(auth_token)`；`insecure=true` 仅允许 `listen` 回环并在日志强烈告警；新增可配置 `listen_admin`（默认 127.0.0.1:7071）承载 `/v1/admin/*` 或与来源 IP 白名单并存；engine 配置非 insecure 必须有 `catalog_token_file`（0600），缺失拒绝启动；`kvcat.service` 增加 `RestartSec=5`、`StartLimitIntervalSec=0`、`After=rustfs.service`、`Wants=rustfs.service`（同机部署时）。
  4. **R2-15/R2-26 配置与文档**：Python `_WRITE_KEYS`、`WritePolicyConfig`、`to_json` 加 `allow_unclaimed_writes: bool=False`；`max_pending_bytes=0` 统一为无效配置（要求 ≥1）或两层定义统一并测试；移除引擎把 0 改 8 GiB 的分支与死条件；`config.py`/`config-reference` 同步 `http://` 错误文案、catalog token/meta bucket/鉴权、`/v1/epoch`、`/claim/release`、`/v1/admin/instances`（WP9 提供）；文档全部按新 IAM/启动命令重写；Docker 手册发放 `kvcat.token`、configure 增加 `catalog_token_file`/`catalog_meta_bucket` 覆盖；`umask 077` 生成 token；README 删除凭据文档引用，`docs/` 改占位符与私有文档指引；`Credentials`/`CredFile` 手写 Debug 隐去 secret（`sigv4.rs:8`、`lib.rs:360`）；`irq.sh` 按 msi_irqs+node cpulist 重写。
  5. **迁移**：新增 `kvs3-kvcat --migrate-meta <old_root> --meta-bucket <bucket> --s3-bucket <data_bucket>` 或 `docs/migration-r3.md` + 脚本：把旧 `_epoch.json` 读取后写入 `kvcat-meta/_epoch/<bucket>.json`（epoch 取旧值与描述符最大 fenced 的 max）；旧 `kvcat-meta/<ns>/state-latest.zst` 仅在 descriptor.bucket 匹配或人工指定时迁入 `kvcat-meta/<bucket>/<ns>/...`，否则隔离不加载；快照 v1 保留可读，升级后由后台重建 v2。文档给出升级顺序与回滚到旧二进制注意（meta 双写期）。
- **依赖**：WP0；WP2（服务/启动重试接口）、WP4（meta 分区接口）需接口对齐。
- **风险**：RustFS 1.0.7 无 admin durability API 导致脚本行为；IAM 策略语法在 1.0.7 与 1.1.0 差异（条件 `StringLikeIfExists` 支持）；文档改动大易漏——用 `docs` 校验脚本/清单逐项核对 R2-26 九类。
- **回滚**：脚本/配置/文档可按文件 revert；IAM 保留旧策略备份并通过账号切换回旧 key；token 强制升级前先部署 token 文件与 config 再切二进制；迁移工具只写新键、不删除旧键（保留双读窗口）。
- **验收**：R2-10/12/13/14/24/26/36 单测+脚本门禁；最小权限账号能启动 kvcat、bump、GC 删除、实例注册回退、缺失对象 404；旧 30 天生命期可由脚本清除；配置未知键/缺 admin token 启动失败；文档命令从干净环境可复制执行。

### WP2 kvcat S3 传输、启动加载/重试、优雅停机与对账基础（工程债 + C-9/R2-14/R2-27/R2-30）

- **覆盖**：C-9 残留、R2-14、R2-30、R2-27、工程债“kvcat S3 全链路超时/keepalive”、R2-09 的 S3 客户端侧（与 WP5 共用）。
- **文件:行**：
  - `crates/kvs3-common/src/s3/http1.rs:46-180,200-297,389-640`（HttpClient 配置、超时、keepalive、连接年龄、错误重试）；
  - `crates/kvs3-kvcat/src/main.rs:74-204`；`kvcat/src/snapshot.rs:59-139`；`kvcat/src/config.rs:39-44,86-89,120-135`；`kvcat/src/reconcile.rs:63-260`；`kvcat/src/gc.rs:46-150,304-341`；`kvcat/src/state.rs:947-1022`（与 WP4 合并）。
- **设计**：
  1. **HttpClient/S3Store 配置化**：
     - `HttpConfig { connect_timeout: 10s, read_idle_timeout: 可配（引擎 get_timeout/put_timeout，kvcat 用 s3_timeout_ms）, total_timeout, max_idle_per_host: io.connections, max_conn_age: 55s, keepalive: {idle:30s, interval:10s, count:3} }`。
     - `TcpStream` 建立后用 `socket2`/libc 设置 `SO_KEEPALIVE` 与 `TCP_KEEPIDLE/INTVL/CNT`（非 Linux 回退为 `TcpStream::set_keepalive` 等价）；请求前检查池中连接年龄>max_conn_age 则丢弃。
     - 每个 S3 操作在 `S3Store` 内部套 `tokio::time::timeout(total_timeout, ...)`，body 读取每块用 `read_idle_timeout` 包裹；连接错误/读超时关闭该连接并丢出 `StoreError::Timeout`；仅“池化连接首次错误且未收到任何响应字节”允许换新连接重试一次（R2-25 不重试已读 body 的不一致）；5xx/503 由调用方决定退避，不在底层隐式重试；GET 响应 body 设上限参数（默认 64 MiB，错误响应 64 KiB；kvcat snapshot 用新流式/大上限接口）。
     - 连接池：`io.connections` 真正设为 `max_idle_per_host`（引擎 S3/KvcatClient/ kvcat S3 都用），池按 authority 管理，支持 endpoint 故障转移时仅切换 endpoint。
  2. **kvcat 启动/加载**：
     - 新 `load_all_persisted_checked(...) -> Result<LoadedState, LoadError>`：LIST 错误/非 200、state 对象 GET 非 404 非 200、zstd 解压或 JSON 解析失败均返回 Err；404 视为“尚未持久化”；空 LIST 正常。
     - `load_epoch_checked`（WP4）与状态加载统一由 `main` 在有界退避重试（1→30 s）中执行，期间不 bind 或 `/v1/healthz` 返回 503；达到最大次数（可配，默认 10 min 后仍重试但保持不 bind，避免 systemd 限速退出）；仅配置语法/权限/明确 403 的确定性错误 `exit(2)` 并打印修复提示。
     - 加载失败的 ns 集合 `failed_ns: HashMap<ns, reason>`：在成功重新加载（下次周期重试/人工）前禁止 `persist_all` 写回其 state/snap；指标 `persisted_load_errors_total`、`persisted_load_retry_total` 与日志。
     - `state-latest.zst` 加格式版本与 `bucket/owner_generation` 字段（与 WP3/4 共用），加载时校验；未知版本拒绝启动（不静默当空）。
     - 所有 S3 调用统一走带 `s3_timeout_ms` 的包装（GC delete、persist snapshot/state、reconcile LIST/HEAD/delete、verify HEAD/GET、epoch load/bump）；移除放任的裸调用。
  3. **优雅停机与持久化**：`axum::serve(...).with_graceful_shutdown(shutdown_signal)`（SIGTERM/SIGINT），停止 GC/persist/verify/reconcile 循环，等待当前 tick 完成后 `persist_all`（总超时 `s3_timeout_ms*2` 或 30 s），再退出；记录未持久化错误；`kvcat.service` `KillSignal=SIGTERM` 默认。
  4. **对账**：启动后后台执行（保持），`discover_namespaces` 用 `delimiter=/` 或单次 LIST 只提取 ns 前缀；`reconcile_ns` HEAD 并发 8（不阻塞 tokio worker）；HEAD 非 200 且非 404 只 isolated 不删除；不把 Tomb 收编为 Present（已在 `reconcile.rs:91-99` 修，补回归单测）；对单键解析错误记录并跳过（`parse_object_key` 短 hash 回归）。
  5. **启动/凭据**：`S3Store` 支持 `CredentialsProvider` 回调（文件 mtime 变化或 403 触发重载）；kvcat/engine 都使用；启动探测（engine `startup_probe` 真正执行 LIST kv/ max1；warn 打日志+指标，fail 拒绝 ready；403 时打印 IAM 提示并进入 `config_error` gauge）。
- **依赖**：WP0；WP4 的 epoch/状态格式接口；WP5 的 HttpClient 新接口（同文件先做底层配置）。
- **风险**：`socket2` 新依赖/平台差异；全局超时过严可能把正常慢对象误判——按调用类型配置；优雅停机若 persist 卡住使用总超时。
- **回滚**：HTTP 配置默认值可回退到旧固定行为（环境开关 `KVS3_HTTP_LEGACY=1` 仅用于排障）；状态格式读旧版兼容；不停旧键。
- **验收**：故障注入（RustFS 连接拒绝/中途挂起/间歇 503）下 kvcat 启动在重试后成功或明确退出；GC/persist 不会无限挂；state GET 一次 503 不覆盖旧 state；优雅停机 SIGTERM 后 S3 上 state/snap 为最新 seq；reconcile 规模化并发测试。

### WP3 kvcat 状态/GC 索引、单条 delta、后台二进制快照与规模（工程债 + EF-7/8/9 + R2-04/20/21/27/32/34/07 + C-11 + ST-2）

- **覆盖**：R2-04、R2-07、R2-20、R2-21、R2-27、R2-32、R2-34、C-4 残留、EF-7 残留、EF-8 残留、EF-9、ST-2 残留、C-11 计量/GC 部分、ZC-6 的 kvcat 侧。
- **文件:行**：
  - `crates/kvs3-kvcat/src/state.rs:78-300,520-945`（存量结构需大改）；
  - `kvcat/src/gc.rs:1-370`；`kvcat/src/snapshot.rs:1-160`；`kvcat/src/main.rs:111-202`；
  - `kvcat/src/dwpd.rs:220-300`；`kvcat/src/api.rs:105-113,187-197`；`kvcat/src/config.rs:1-135`；
  - `crates/kvs3-common/src/proto.rs:16-40`、`fuse16.rs:1-130`。
- **设计（关键细节见 §3.C）**：
  1. **NsState 数据结构**：
     - 对象键统一为内部 `Kid`（32 字节 block hash + u32 group；或用现有 block hash 可变长度+u32 的紧凑封装，哈希/相等不分配）；协议层 `ObjMeta.key`/`Delta.removes` 仍用 hex kid 字符串兼容旧引擎，在边界转换（只发生实际变更，不在 lookup 热路径）。
     - 持久化数据用 `im::HashMap`/`im::OrdMap`（或等价 O(1) clone 的持久化结构），保证快照/持久化序列化在锁外基于不可变副本进行；`objs`、`child_count`、`claims`、`frontier` 分开。
     - 增量统计：`present_count: u64`、`tomb_count: u64`、`present_phys_bytes: f64`(len×ec)、`tomb_phys_bytes: f64`、`total_present_len`。所有插入/墓碑/purge/收编/maintenance 唯一入口更新，禁止遍历计数。
     - 索引：
       - `leaf_index: BTreeSet<(class_order, t_access, Kid)>`：在 insert_present（若 child_count==0）、tombstone、purge、access 变更（`report` 只有 t_access 变化且叶时重排）、child_count 从 0→1/1→0（父变非叶/叶时增删）时增量维护。
       - `due_index: BTreeSet<(at_ms, Kid)>`：tombstone 时插入，宽限期/访问推迟时更新，purge 移除；tick 只弹出 `at_ms + grace <= now`。
       - `claim_exp_index: BTreeMap<(exp_ms, Kid), owner>` 或 BinaryHeap + 惰性删除；过期清扫 O(过期数)。
       - `frontier_exp_index: BTreeMap<last_ms, Kid>`，frontier reqs 上限 2，不持久化（或只持久化计数）；report 的 frontier retain 删除。
       - `purged_pending_trash: VecDeque<(purge_at_ms, phys_bytes)>` 与 `trash_pending_phys`，按 usage 回落/冷却清除。
  2. **GC tick 算法**：
     - `now_ms = real_now_ms()` 在每步之后重取；`tokio::time::interval` 设 `MissedTickBehavior::Delay`。
     - 到期删除（只遍历 `due_index` 弹出到期项；遵守 `t_access > at_ms` 的访问延期逻辑）：构建 batch（≤1000 键/批），调用 `delete_objects`；只对 `deleted ∪ NoSuchKey/NoSuchVersion` 做 `purge`；`purge` 不追加 delta（`state.rs:239` 删除行）；`purge` 更新 `purged_pending_trash` 和计数；删除失败保留 tomb。
     - 淘汰：仅当 `usage > hw` 或 `evicting` 锁存开启时；计算 `target_phys = (usage - lw) * total_quota`；`need = target_phys - tomb_phys_bytes - trash_pending_phys`；从 `leaf_index` 按排序弹出，墓碑后立即检查其父节点 child_count 变 0 则按父自己的 `(class_order, t_access, Kid)` 插入 `leaf_index`，**同一 tick 继续弹出直到 need 满足或时间预算/元素预算（如 ≤2000 键或 ≤10 ms 持锁 + yield/spawn_blocking 分批）**，同 tick 所有墓碑合并到**一条 Delta**（`removes` 批量）后一次写回；`evicting=true` 直到 usage ≤ lw 或无可淘汰叶子；禁止 `usage` 刚跌破 hw 立刻停止造成的层剥不达标（R2-04）。
     - `append_delta_batch(adds, removes) -> seq`：一个逻辑变更一条 `Delta`，`seq += 1`；`delta_log_capacity` 条数生效；加时间保留配置 `delta_log_min_age_s`（默认 600 s，同时满足条数/时间：至少保留覆盖快照滞后的窗口，超出条数且超过最小保留时间才弹出；或按最近 N 条+时间 max 取并集）。`too_far_behind` 判定遵守新窗口。响应大小限制与超限分页（或大于阈值时返回 410 让客户端等后台快照）。
     - Trash 处理：`trash_pending_phys` 在 `need` 中扣除；当 statvfs usage 实际下降（相对上一 tick）或 `purge_at_ms` 超过 `trash_grace_s`（默认 300 s）后逐项清除；删除轮后至少冷却 `gc_cooldown_s`（默认 2 tick）再开启下一轮淘汰；RustFS 1.0.7/1.1.0 均适用。
     - 容量/DWPD（C-11）：
       - 配置新增 `bucket_quota_bytes: Option<u64>`（多 kvcat 共盘必填）、`usage_source = "statvfs" | "accounted" | "mock"`；单 kvcat 仍可用 statvfs；多模型共盘时每 kvcat 用 `accounted`（`present_phys+tomb_phys+trash_pending`）/`bucket_quota_bytes` 触发 GC，同时保留 statvfs 全局水位交叉校验告警；`effective_total` 不再取默认 20×7.68TB 静默（未配置且 statvfs 不可用则启动拒绝）。模板每模型 kvcat 配置各自 quota 与 write/read 份额。
       - DWPD：`volumes` 挂载点通过 `/proc/mounts`/`/sys/class/block` 解析为 NVMe 设备，解析/读取失败启动告警或失败（配置 `require_smart_log=true`）；`TokenBucket` 真正计量：heartbeat 携带写字节用量/令牌扣减，或明确移除 kvcat 侧未使用桶并保留 per-instance 速率上限证明，二选一并测试；`write_burst_bytes` 配置生效。
  3. **后台二进制快照（ZC-6 + EF-8）**：
     - 新 `SnapshotV2` 二进制格式（§3.D 明确字段），只包含 `seed/segment_length/fingerprints` 与 ns/seq/gen；不传 key 列表；`Fuse16` 支持非 2 的幂 `segment_length`（长度按 `ceil(1.23*n/3)` 构造，算法改模/除法，测试与旧格式兼容）。
     - 每 ns 维护 `SnapshotCache{latest: Option<Arc<SnapshotV2>>, latest_seq, building, last_build_ms, gen}`；后台任务在 `seq` 变化时按 `min_interval`（默认 1 s，可配 `snapshot_min_interval_ms`）触发构建；构建从持久化 `im` 快照的 `objs` 读取 present keys（锁外），不排序（Fuse16 不要求排序），构建完 `Arc` 原子替换；`/snapshot` 返回最近 `latest`（允许 `latest.seq < st.seq`，附带 `delta_since` 可追平）；若从未构建则同步触发首次构建并等待（启动时预热）。
     - 每次构建完成/或每 `snapshot_persist_interval_s`（默认 30 s）写 S3 `kvcat-meta/<bucket>/<ns>/snap-latest.bin`（带 seq/gen）；旧 `snap-latest` JSON 只读兼容。
     - HTTP：`/v1/ns/{ns}/snapshot` 支持 `Accept: application/octet-stream` 返回 `Bytes` 直接 body（axum `Response::builder().body(Body::from(bytes))`），`?format=json` 保留兼容；移除 `Json(snapshot)` 二次序列化；`DefaultBodyLimit` 显式配置 `publish` 输入上限 4 MiB + 分块（配合 WP7）。
     - 引擎 `fetch_snapshot`：按类型超时流式读二进制并直接解码 `Vec<u16>` 一次；`snap.seq` 应用后 delta 从该 seq 追平；`snap.gen` 与当前 kvcat gen 不符拒用；S3 回退使用同一格式并校验 `ns/bucket/gen`；v1 JSON 兼容解析仅过渡。
  4. **复核与状态维护**：
     - `verify_pending_tombstones` 改为独立任务：`VecDeque<(ns,key)> + HashSet` FIFO 去重、并发 4–8（`Semaphore`）、每项 HEAD/GET 独立 `1-2 s`（`s3_timeout_ms` 上限）超时；HEAD 先检查 404→确认 absent；200 时先校验 `content-length/kv-len/kv-ns/kv-key/kv-parent/kv-xxh3/kv-mac` 与目录；仅当原因 `xxh3` 且头部一致才做流式 GET 计算 xxh3（调用 WP5 的 `get_xxh3`）；确认后墓碑用 `real_now_ms()`；驳回/错误设负缓存 10 min；按 instance 限速（如 100/s）并统计 confirmed/rejected/ratio；队列满 drop 计数；GC 不再等待 verify。
     - 命名空间回收（R2-34）：`NsState.last_active_ms`、`retired_at_ms`；只读未知 ns 不创建（`ensure_ns_read` vs `ensure_ns_write`）；后台/GC tick 回收：无对象、无活跃实例、retired 或最后活跃超过 `ns_idle_ttl_s`（默认 7 天，可配），删除状态及其 `kvcat-meta/<bucket>/<ns>/{state,snap}*` 对象；persist 仅写 dirty ns；大 purge 后 `shrink_to_fit`；fenced bump 后旧 ns 加入待 retire 队列（保留冷却期，允许回滚读取→文档说明）。
     - 状态持久化：从 `im` 快照在锁外序列化+zstd，按 ns 有界超时 PUT；每 `persist_interval`（300 s）只写 dirty 或删除的 ns；state 内含 schema version/bucket/owner_gen；启动加载过滤 bucket 分区、校验 owner；`claims`、`frontier` 不持久化（或 frontier 只存 count）。
  5. **指标**：`gc_tick_seconds`、`gc_lock_hold_seconds`、`snapshot_build_seconds`（直方图/计数而非无界 Vec）、`snapshot_lag_seconds`、`trash_pending_bytes`、`claims_cleaned_total`、`ns_reclaimed_total`、`verify_*`、`budget/usage`；所有指标改原子/直方图桶。
- **依赖**：WP2（S3 超时/加载）；WP4 的 bucket/owner/gen 分区；WP5 的 `get_xxh3` 辅助（可先做通用流式哈希）；WP7 的 delta 协议扩展（gen 字段）。
- **风险**：`im` 依赖/性能需基准；大 delta 单条 remove 列表体积增大（可设置阈值/引擎分页/快照优先）；快照允许滞后产生的 410 策略需覆盖（delta 保留时间）；GC 锁存若 quota 错误可能过度淘汰——测试覆盖 quota 误配/usage 不降停止淘汰并告警。
- **回滚**：保留 v1 JSON 快照/状态读取；索引结构通过单 commit 改造可回退；配置 `snapshot_binary=false`/`gc_use_index=false` 仅排障开关（默认必须新路径）；旧 meta 键不删除。
- **验收**：单测对比参考实现（LRU、锁存、父入堆、单 delta、purge 不追加、trash 延迟、claims/frontier 过期、ns 回收、状态加载失败）；5M 对象模拟/1M 实测 GC tick 锁持有 p99<10 ms、`/snapshot` 无同步重建；真实/mocks3 注入 GC 不触发全舰队 410；快照解码内存/耗时基准达标（§4.3）。

### WP4 fenced / epoch / meta 隔离 / 权重安全（P0 最关键正确性）

- **覆盖**：R2-01、R2-02、R2-03、R2-05、R2-06、R2-17、R2-28、R2-29、R2-31 校验、R2-34 的 ns 回收联动、C-3 残留、C-13 残留、C-15/C-16 回归、I-4 的 ns 字段部分、工程债“fenced 全部缺陷”。
- **文件:行**：
  - `crates/kvs3-kvcat/src/state.rs:790-1041`（epoch/register/retire/owner）；`kvcat/src/snapshot.rs:1-139`（meta 键/分区）；`kvcat/src/main.rs:94-135`；`kvcat/src/admin.rs:1-66`；`kvcat/src/api.rs:160-170,238-265`；`kvcat/src/config.rs:1-180`；
  - `crates/kvs3-engine/src/lib.rs:199-209,389-413,438-566,616-801,1618-1632`；`crates/kvs3-engine/src/kvcat_client.rs:1-189`；`crates/kvs3-engine/src/config.rs:150-200`；
  - `crates/kvs3-common/src/ns.rs:1-160,260-300`；`crates/kvs3-common/src/proto.rs:100-170`；
  - `python/kvs3/namespace.py:54-110`；`python/kvs3/vllm_tier.py:114,332-345,394-402`。
- **设计（详见 §3.E）**：
  1. **meta 分区键**：统一函数（Rust/Python/文档）：
     - `meta_epoch_key(bucket) = kvcat-meta/_epoch/<bucket>.json`
     - `meta_owner_key(bucket) = kvcat-meta/_owner/<bucket>.json`
     - `meta_ns_prefix(bucket) = kvcat-meta/<bucket>/<ns>/`
     - `state_key = .../state-latest.zst`，`snap_key = .../snap-latest.bin`，`snap_legacy_key=.../snap-latest`
     - 读取旧根 `_epoch.json`/`kvcat-meta/<ns>/...` 仅迁移兼容（WP1 工具），不得写入旧键。
  2. **桶/owner 校验**：
     - kvcat 启动读取 `_owner/<bucket>.json`（不存在则用条件/幂等创建，保存 `kvcat_instance_id` + `generation` UUID + `model_fp?`）；若已存在不同 owner：默认拒绝启动（`exit(2)` + 明确提示 `--takeover` 需人工确认并生成新 generation）；记录 owner/generation 于内存与 state/snapshot。
     - 引擎 register 描述符增加 `"bucket"`, `"endpoint_id"`（可选 endpoint 列表排序哈希），kvcat `register` 校验与 `cfg.s3_bucket` 一致且 descriptor.bucket 一致，不一致返回 409 `fields:["bucket"]`；engine 收到 409 置 `miss_only`/告警并拒绝读（不是仅日志），导出 gauge。模板按每模型独立 `catalog_url`（不同端口/主机），`lint --fleet` 检查同 catalog_url 不能对应多 bucket、同 bucket 配置一致。
  3. **epoch 持久化与单调**：
     - epoch 文档 JSON `{version:1, bucket, model_fp?, generation, epoch, updated_at}`；`load_epoch` 读取分区键，404 时从所有已加载描述符的 `weights_epoch = "fenced:N"` 取最大 N 作为初始 epoch 并写入（同时创建 generation）；200 时校验 bucket/generation；若文件 epoch < 已加载描述符最大 fenced N，取最大值或拒绝启动（记日志/指标）；文件损坏/非 JSON 拒绝启动（不静默 0）。
     - `bump_epoch_persisted`：持 `epoch_bump_lock`；读取当前文件（GET 拿 ETag），新 epoch = max(内存, 文件)+1；向 S3 条件 PUT（1.1.0 `If-Match: <etag>`，1.0.7 若无条件则依赖单 owner/S3 写串行并记录），412 时重试读取；PUT 成功后才更新内存并返回；生成/保持不变 generation；`/v1/admin/epoch/bump` 返回 `{epoch,generation}`；`GET /v1/epoch` 同；admin 需 admin token；只有 bucket 所属 kvcat 可 bump。
     - 引擎心跳/epoch 读取校验 `generation`（Lazy: first fetch）；若 kvcat generation 变化（重建/接管）视同新代：fenced 下保持 fenced 并重算 ns（新 gen 在字段），static 下按新 ns 重注册。
  4. **ns 构造与代际**：
     - `Namespace.build`：字段加入 `none_hash_set: bool/fp?` 不参与 ns_id（按 C-15 排除 `none_hash_fp`），新增 `kvcat_gen`（fenced 时来自 kvcat generation；static 可为空或固定）、`none_hash_algo`、`python_hash_seed_fp`、`prefix_caching_hash_algo`、`vllm_minor`。ns_id 由 canonical JSON 去掉 `none_hash_fp` 计算；Python `Namespace.build` 初始 fenced 的 `weights_epoch` 为 `fenced:<epoch>:<gen>`（必须等 engine 提供 epoch/gen 后才是实际 ns；Python `ns_id` property/`config_info` 调 `engine.current_ns_id()`）。
     - fenced 初始 ns 不再使用无编号 `"fenced"`：engine initial_init 先取 epoch/gen 才计算并注册 ns；kvcat 不可达时不 ready，不退回 S3；成功后 `ready=true`；`fenced` 状态按 R2-05：若 init 期间 `fence()`/drain 发生，保持 `fenced=true`（但 `ready` 可 true，lookup MISS/写丢）；提供 `notify_weights_loaded(current_epoch)` 或 admin/脚本在确认新权重加载后解除同 epoch 栅栏（有明确语义与测试）。
  5. **两阶段切换/栅栏观察顺序（R2-02/05/28）**：
     - 控制状态字段：`observed_global_epoch`, `observed_gen`, `drain_epoch_baseline: Option<(u64,String)>`, `drained_for_epoch: Option<(u64,String)>`, `switching: Option<SwitchTarget>`, `switch_retry_at`, `switch_last_error`。
     - 心跳收到 `(global_epoch, gen)`：更新 observed；若 fenced 配置且 `(epoch,gen)` 相对 local 更新：仅当 `drained_for_epoch == Some(target)` 且 `drained_for_epoch` 是“观察新 epoch 之后发生 drain”（见下）时启动切换；否则设 `fenced=true` 并记录 waiting（不切）。
     - `fence()`（drain_jobs 后调用）记录 `drained_for_epoch = Some((observed_global_epoch, observed_gen))` 与 `drain_counter++`，`fenced=true`；`drain_fenced` 不再作为粘滞许可，只作为“最近一次 drain 记录的 epoch”使用。这样：先 drain 后 bump → drained_for 是旧 epoch，不满足 target，不切（R2-28）；bump 后心跳观察到新 epoch，再由 drain 触发 `fence()` → drained_for == 新 epoch，满足条件切换（或调用显式 `fence_for_epoch(epoch,gen)`/`notify_weights_loaded` 在权重加载完成后设置 drained_for）。提供 `Engine.fence_for_epoch(epoch, gen)` + Python `notify_weights_loaded()` 工具/运维文档。
     - 切换执行（单任务不阻塞心跳）：在 `switching` 下用临时 `NsInfo` 计算新 ns（不改 live ns/local_epoch/presence）；`register_descriptor` 对新 ns（fenced 模式失败不 S3 回退，但按 R2-03 取得 epoch 后允许 S3 快照回退）重试退避；`fetch_snapshot(new_ns, allow_s3_fallback=true)` 校验 `ns/gen/bucket`；全部成功后再次检查 `drain_counter` 是否在切换期间变化：无变化则原子提交 `ns/local_epoch/presence=新的 Presence(snapshot)`、清 frontier/report_buf、`fenced=false`、`drained_for=None`；若期间有新 drain，保持 fenced 并记录新 baseline；失败保留 `switching`，按 200ms→5s 退避重试（不再等到下一次 bump），导出 `switch_pending`、`switch_last_error`、`fenced{gauge}`。
     - `initial_init`：使用与切换相同的临时计算；成功后不无条件清 fenced；若 init 期间 `drain_counter > start_counter` 则保持 fenced=true 并等待显式权重确认/新 epoch。`stats`/`config_info` 暴露当前 actual ns、fenced、switch_pending。
  6. **kvcat 侧 API/超时**：`KvcatClient` 每个方法接受 `timeout_ms`（默认ts按类型，EngineConfig 可配）；删除固定 `timeout_ms:200` 字段或保留兼容构造；`fetch_snapshot`、`register`、`claim/publish/release` 的外层超时删除，内部调用按参；`/v1/epoch` 返回 `{epoch, generation}`；`HeartbeatRequest` 加 `generation`，响应回显；`register` 返回 `generation/bucket`（可选）用于校验；`retire` 后写 `retired_at` 标记用于 R2-34；kvcat 提供 `GET /v1/admin/instances`（token admin）列出 id/ns/epoch/last_heartbeat/grants。
- **依赖**：WP1（IAM meta 资源、config/token）、WP2（S3 超时/state 加载）、WP3（state/snapshot 分区格式）、WP7（写路径 ns 固定/切换竞态）。
- **风险**：fenced 状态机复杂度高——用穷举状态单测 + fake kvcat/真实隔离桶验证；epoch 条件写 1.0.7 不支持时依赖单 owner，必须文档限制“fenced 生产需 1.1.0 或单 kvcat”；generation 变化导致旧缓存不可用（预期安全）；旧部署迁移需文档。
- **回滚**：保留“仅 static”降级运行：配置 lint 在 fenced 缺陷回归测试通过前拒绝启动 fenced（先合入 WP4 后解除）；回滚旧二进制需按文档停止 fenced 并清/隔离新 meta 分区；单 commit 可 revert，不删除旧对象。
- **验收**：R2-01/02/03/05/06/17/28/29/31 单测 + fake kvcat 故障注入 + 真实隔离桶；`epoch` 文件不能回退；两 kvcat 共用 meta 互相拒绝；切换失败自动重试且不卡；无关 drain 后 bump 旧权重实例不切；fenced 在 kvcat 重启/慢快照/不可达场景正确 ready/MISS；`config_info` 与实际 ns 一致。

### WP5 HTTP/S3 传输与 GET 零拷贝（第一优先级核心）

- **覆盖**：ZC-1、ZC-2 残留、ZC-3、ZC-4、ZC-5 保持、R2-25、R2-09、EF-14 残留、C-6 传输分类、C-2 响应分类、SE-3 的 Content-Length/MAC 流式、R2-23 的传输错误、BD-2 xxh3/AVX2。
- **文件:行**：
  - `crates/kvs3-common/src/s3/http1.rs:1-640`（新增 `get_into`/`head` 解析器、`get_xxh3`、错误分类、连接池配置/保留）；
  - `crates/kvs3-common/src/s3/mod.rs:1-120`（`ObjectStore`/`S3Store` 新方法、错误码）；
  - `crates/kvs3-common/src/xxh3.rs:1-40`（流式 `Xxh3` 包装、可选 BLAKE3 流式）；
  - `crates/kvs3-engine/src/get.rs:36-204`（改用 get_into）、`slots.rs:29-99`（slot 借用/可变闭包/去 Clone）；`verify.rs:35-95`（头/哈希校验拆分，不再要求 body Vec）；
  - `crates/kvs3-engine/src/lib.rs:161-190,263-295`（传输 guard/读就绪）；
  - `Cargo.toml:41-44`（xxhash/BLAKE3 特性、RUSTFLAGS 文档）。
- **设计（详见 §3.A/B）**：
  1. **`get_into` 接口**（`S3Store`，common 不依赖 engine）：
     ```rust
     pub struct SlotGetHead { status: u16, headers: BTreeMap<String,String>, error_body: Vec<u8> }
     pub struct SlotGetOk { headers: BTreeMap<String,String>, bytes: usize, xxh3: u64, blake3_keyed: Option<[u8;32]> }
     pub enum SlotGetResult { Ok(SlotGetOk), Status(SlotGetHead) }
     impl S3Store { pub async fn get_into(&self, bucket:&str, key:&str, dst:&mut [u8], mac_key: Option<&[u8]>) -> Result<SlotGetResult, StoreError>; }
     ```
     - 读响应头：使用小缓冲（8 KiB 复用状态，不每次清零分配；保留已读前缀）；解析状态、拒绝 chunked/缺 CL；非 200 读最多 64 KiB 错误体（用于 NoSuchKey 解析）；200 时若 `content-length != dst.len()` 立即返回 `StoreError::LengthMismatch{expected,got}` 并关闭连接（R2-25）；否则把已读前缀拷入 `dst[..prefix.len()]` 并初始化 `Xxh3`（以及启用 MAC 时 keyed BLAKE3）`update(prefix)`；循环 `stream.read(&mut dst[filled..])` 直到填满（单次 read 尽量大，不再固定 64 KiB `vec![0;65536]`；`tokio::io::AsyncReadExt` 支持 `&mut [u8]`），每次读取后 `hasher.update(&dst[prev..filled])`（数据在缓存内）；EOF 提前返回 `ShortBody`；成功返回 xxh3/可选 blake3；不分配 body Vec；成功才把 stream 放回池，任何错误/长度不符/超时 drop（不放入池）。
     - 可选 MAC/SE-3：对启用 `KVS3_MAC_KEY`（或 `mac_key_file`）的部署，`get_into` 在同一接收循环中对 body 计算 keyed BLAKE3（与 xxh3 并行，一遍数据）；`Put` 在启用 MAC 时对槽位切片计算一次 keyed BLAKE3 + 可选 SHA-256 作为 `x-amz-content-sha256`（用一次顺序遍历或分块一次算两个哈希；可配 `payload_hash_mode=unsigned|sha256`）；默认关闭以保 zero-copy 性能，多租户强制开启并在 lint/文档中要求；`kv-mac` 字段改为长度前缀 `u32 len` 拼接并覆盖 body blake3 + ns/key/xxh3。
  2. **SlotRegion API**：去掉 `Clone`；新增 `unsafe fn slot_mut(&self, slot) -> Result<&mut [u8], SlotError>` 或 `SlotLease`（持有 `Arc<SlotRegion>` 防止区域释放，drop 时释放；生命周期限定在 fetch future）；`write_slot` 保留给测试/兼容但生产 GET 不再调用；`slot_slice` 明确安全性注释（PUT 在 Completion 前使用，drain/close 等待 active jobs）；`slot_slice` 的 `&[u8]` 借用只在 PUT 作业内部。
  3. **engine GET 流程重写**：
     - 校验 `slot` 范围后取得槽位可变借用；调用 `get_into`（受 `min(job.deadline, get_timeout)`）；头部验证（状态/CL/ns/key/parent）在 `get_into` 返回前已完成 CL，返回后只验证 ns/key/parent/xxh3/MAC（不持有 body 拷贝，校验函数拆成 `verify_slot_get(headers, ns, kid, parent, xxh3, mac, ...)`）；`verify.rs` 保留 `verify_get(GetObject)` 给非槽位旧路径/测试并保持分类正确。
     - 失败分类：404+NoSuchKey → absent；404 NoSuchBucket/AccessDenied/非 200 4xx → 配置/瞬时，不上报 corrupt（保持 C-1 修复）；长度/xh3/MAC 不符且完整 200 → corrupt；ShortBody/Chunked/超时/传输 IO → transient/cancelled；`Parent` → FAIL_LOCAL + 本地冷却（R2-23）。
     - 槽位部分写入后失败：不写 Completion 成功，vLLM 失败晋升会 `complete_write(False)` 释放槽位（FACTS 19）；`close/drain` 等待 active jobs 不释放区域（SA-2 回归）。
  4. **流式 xxh3/构建**：`xxh3.rs` 提供 `Xxh3` 包装，`get_into` 用 `Xxh3::new/update/digest`（xxhash-rust 0.8 的 `Xxh3`）；PUT 的 `xxh3_hex` 改为对槽位分块更新（块间 `yield_now` 或 `spawn_blocking`，可配置；避免 20 MiB 同步段）；release 构建 `target-cpu=x86-64-v3` 使 `xxh3` 选 AVX2（WP0），CI/启动检测 CPU 支持并记录。`Cargo.toml` profile 与 release 产物一致。
  5. **其他响应上限/keepalive**：`HttpClient::request` 增加 `max_body` 参数与 `read_response_bounded`，`S3Store::get` 默认 64 MiB（kvcat 快照改用二进制流式接口，`max_body` 可配 64 MiB），错误体 64 KiB；kvcat LIST body 8 MiB；禁止按 Content-Length 任意预分配 1 GiB；池 `max_idle_per_host = io.connections`（默认 48，不小于 max_inflight_reads+max_inflight_puts），空闲连接 age>55 s 丢弃；`SO_KEEPALIVE` 设置（与 WP2 共用）；修复 `parse_delete_result` 元素名解析（R2-09）。
  6. **凭据/错误**：`get_into` 401/403/签名类错误不返回 corrupt；S3Store 收到 `SignatureDoesNotMatch/InvalidAccessKeyId/ExpiredToken/RequestTimeTooSkewed` 触发 `credentials_provider.reload()` 并重试一次（不重发已读/已部分写入的 body；若是写入前错误可重试一次，否则返回 FAIL_CONFIG）；`FAIL_CONFIG` 计数/告警/连续则进入 miss_only。
- **依赖**：WP0（构建/CI）、WP2（HttpClient 基础超时/keepalive）、WP6（调度调用 get_into 的 per-object future）；可与 WP6 并行先完成 common 接口与单测。
- **风险**：直写槽位期间超时/取消导致部分槽位数据，依赖 vLLM 失败晋升不读取（已由 FACTS 19/SA-2 确认）；`unsafe` 借用生命周期的 soundness——用 `SlotLease` + 单测 Miri/并发；`tokio::net::TcpStream::read` 与 xxh3 回调性能——loopback 基准；MAC 开启增加 CPU——可配并基准记录。
- **回滚**：保留 `S3Store::get` 旧路径和 engine 开关 `io.get_zero_copy=true`（默认 true；排障可设 false 走旧路径，但门禁要求默认 true 全绿；最终发布后删除旧路径或仅测试保留）；HttpClient 新错误分类可回退阈值。
- **验收**：单测 `get_into` 头部校验先于 body、短包/截断/连接关闭/校验失败/正确 xxh3/流式哈希等于整段哈希/MAC 流式/大 CL 不分配/池连接年龄/陈旧重试；engine 集成测试槽位内容与旧路径逐字节一致，失败时槽位不被读取；loopback 基准达标（§4.3）；真实 A/B 冷读 verify_fail=0、get_into 计数 100%。

### WP6 对象级调度、读准入/预算、Presence 规模（EF-2/3/4/5 + R2-18/19/22/35/ST-1）

- **覆盖**：EF-2 残留、EF-3、EF-4 残留、EF-5、EF-10 的锁争用部分（与 WP8 协同）、R2-18、R2-19（读侧条件）、R2-22、R2-35、ST-1、C-14 的调度部分、C-16 的切换竞态防护（与 WP4）。
- **文件:行**：
  - `crates/kvs3-engine/src/lib.rs:95-160,199-209,616-675,732-801,957-1063,1326-1388`；
  - `crates/kvs3-engine/src/sched.rs:1-52`；`get.rs:206-239`；`budget.rs:1-180`；`presence.rs:1-140`；
  - `python/kvs3/policies.py:40-125`；`python/kvs3/vllm_tier.py:188-253,276-333`；`python/kvs3/namespace.py:60-110`；`python/kvs3/request_state.py:14-86`；
  - `crates/kvs3-common/src/key.rs:27-80`（`Kid` 零分配）。
- **设计（详见 §3.B/F）**：
  1. **Kid 内部化**：`kvs3-common::key` 新增 `Kid { hash: [u8;32]? or SmallVec, group:u32 }`（按实际 OffloadKey 长度支持 32B hash；`key_id_from_offload` 返回 `Kid`；`kid_to_hex_string` 仅边界）；`Presence` 的 `snapshot Fuse16` 域改为 `Kid` 的原始字节（与 WP3 快照 v2 一致；v1 快照兼容转换在加载时做一次）；`adds/removes/own_writes/pending_writes/absent` 用 `HashMap<Kid,_>`/`HashSet<Kid>`，键不再 67B hex String；`key_id_from_offload` 不再分配 String。
  2. **对象级全局调度**：
     - `QueueState` 改：`reads: HashMap<u64, ActiveReadJob>` + `ready_items: BinaryHeap<(priority, deadline, job_id, item_idx)>` / `VecDeque` 每 job；`in_flight_reads: usize` 按 `max_inflight_reads` 限制；`GetJob` 含 `submitted`, `deadline`, `remaining_bytes`（每 item 完成减 `row_bytes`）；去掉 `active_reads` 作业级上限与 `K_WAY` 锁步；dispatcher loop 用 `tokio::select!` 监听 `notify_dispatcher`、最近排队/活跃 deadline timer、作业完成事件。
     - 每次有空闲 in-flight 槽位（global semaphore/计数）时选择下一个 item：按 `remaining_bytes / (1 + wait/AGING_TAU)` 的 SRPT+老化（或 `remaining_bytes` 真实递减），最小 score 且未过期；同 job 可连续占多个槽位，但新短 job 到达会插入 ready 堆，下一空闲槽位优先它（对象级抢占）；每个 item 一个 tokio task（或 FuturesUnordered）执行 `fetch_one`，完成回调更新 job outcomes/remaining/active_jobs；作业所有 item 完成/取消后构造 Completion（`seconds` 含排队总时长，另记录 `service_seconds`、`queue_seconds`）；drain 取消未派发 item/作业，等待已派发 item 结束；`active_jobs` 以“尚未全部 item 结束的作业”计。
     - 过期：定时器对所有 `deadline <= now` 的排队 job 标记队列过期，未派发 item → `FAIL_CANCELLED`；已派发 item 由 `get_into` 超时处理；Completion 增加失败原因区分 `QUEUE_EXPIRED/TRANSFER_TIMEOUT`；排队作业过期不占主层块（vLLM 会收到失败释放）。
     - R2-35：每 job 维护 `failed: bool`；任一 item 返回非 OK 后设置 failed，停止派发该 job 新 item，未派发项标 `FAIL_CANCELLED`；已派发项等待其完成（或按 per-object 超时）；读熔断打开时 dispatcher 对排队作业直接以 `FAIL_TRANSIENT`/`FAIL_CANCELLED` 完成并记录。
  3. **预算与读准入（EF-4/5）**：
     - `Budget`：`b_share()` = `max(grant,?)` 逻辑改为：`available_bps = if saturated { max(ema, grant*0.25) } else { grant }`；`q_max = max(available_bps * 1s, max(K_WAY, 1) * row_bytes)`（保证一行/一批下限）；`sample_tick` 清除/更新 `saturated` 标志（上一周期存在等待者或在途达到上限）；空窗口回到 grant；`notify_budget`：所有等待者在检查前先创建 `Notified`（pin）再 await；`sample_tick` 与 `on_heartbeat_ok` 调 `notify_waiters()`；预算先检查/预占 `inflight_read_bytes`（RAII `ReadGuard` 释放时 notify），I/O 并发由全局 in-flight item 限制，`get_sem` 移除或仅作为兜底。
     - 心跳上报：`read_demand_bytes_per_s` 改为真实待处理工作量速率：`(queued_unissued_bytes + inflight_uncompleted_bytes) / clamp(min_remaining_deadline, 0.2s, 1s)`，空闲为 0；`submit_get` 触发 `notify_heartbeat` 让下一次心跳尽快（最小间隔 100 ms）；Protocol `HeartbeatResponse` 增加 `read_pool_bytes_per_s`/`active_readers`（或 `read_link_bytes_per_s`）供准入 fallback；kvcat `heartbeat` 只对 demand>0 的实例做 weighted max-min（若全 0，grant=0 但响应给出 pool/active）；引擎准入估计用 `b_share`（若 grant==0 且无其他活跃观测，用 `link / max(1, active_readers)`）并在收到响应后刷新。
     - `ReadPolicy.admit`：使用可用带宽估计，不把受需求限制的 EMA 作为上限；`st.admitted` 只缓存成功（true）直到失败，拒绝每次重新评估（或短 TTL 1 s 并随预算/心跳变化失效）；`eta` 公式保留但 `q` 改用“排在该请求之前的全部未完成读字节”（engine 提供 `inflight_read_bytes + queued_read_bytes`）。
  4. **R2-22 指标/γ**：
     - `GetJob.submitted/PutJob.submitted` 必填；`CompletionData` 加 `queue_seconds`、`service_seconds`、`outcome`（成功/超时/取消/队列过期）；Python `request_seconds` 记总时长，新增 `queue_seconds{op}`、`service_seconds{op}`；`load_deadline_total` 在超时/队列过期时递增；`ReadPolicy.observe_load(total_seconds, t_rec, truncated)`；`maybe_adjust_gamma` 比较逐样本 `actual/t_rec` 的 p99（保留截断样本作为超时事件/下限 censored）并在健康时允许 `gamma = min(configured_gamma, gamma*1.05)`，调参指标导出。
  5. **Presence 内存（ST-1）**：
     - `adds/removes/own_writes` 用 Kid、设上限（如 200k 条或每 10 min 触发后台重拉快照/本地重建 Fuse16）；提供 `Presence::maybe_compact` 在定时器/阈值时触发拉取快照替换（不阻塞 lookup，锁外构建新 Fuse16）；`frontier_counts` 用 `HashMap<Kid,(count,last_ms)>` + TTL/容量上限，prune 由 timer 或按时间队列；`stats_map`/metrics 导出 adds/removes/own_writes/pending/absent/frontier 大小。
     - Presence 键/对象改为 `Kid` 后，kvcat delta add/remove 字符串在 apply 时解析为 Kid（解析失败日志跳过，不 panic）；snapshot v1 兼容转换。
- **依赖**：WP3（快照 v2/Kid 域对齐）、WP5（get_into per-item 接口）、WP8（budget/breaker 原子状态接口）。
- **风险**：调度器重写并发/取消正确性（活跃计数、drain、Completion 唯一性）；需要大量确定性单测（fake S3 延迟）和 stress test；budget 变更可能引起吞吐波动——loopback 回归对照旧基线。
- **回滚**：调度器保留旧 `K_WAY` 实现的编译 feature/测试对照（最终删除）；若出问题可回退到 WP6 前的 dispatcher 提交；配置 `scheduler_mode=legacy` 仅排障。
- **验收**：单测：4×128K+32K 请求在注入延迟下 32K 在可抢占 SRPT 下完成（不排 13.7 s）、排队过期即时完成、首个失败停止后续 item、预算 Q_max≥row/唤醒不死锁、真实读需求使 8 实例下 70B 准入恢复、γ 样块比例触发、Presence 上限触发重拉后内存下降；真实 A/B 读请求不再因作业被长期阻塞。

### WP7 写路径/claim/令牌/背压/发布语义（EF-6/12 + R2-08/11/15/33/37 + C-8/C-10/C-12/I-3）

- **覆盖**：EF-6、EF-12、R2-08、R2-11、R2-15、R2-33、R2-37、C-8 残留、C-10 残留、C-12 回归、I-3、R2-19 的写侧、SA-1 残留、I-8 回归、R2-31 的写错桶保护。
- **文件:行**：
  - `crates/kvs3-engine/src/put.rs:1-326`；`lib.rs:279-295,803-887,1390-1463,1532-1610`；`kvcat_client.rs:87-150`；
  - `crates/kvs3-engine/src/budget.rs:20-47,110-170`；`kvcat/src/state.rs:630-697,931-945`；`kvcat/src/api.rs:131-151,166-178`；
  - `python/kvs3/policies.py:144-244`；`python/kvs3/vllm_tier.py:255-321,332-345`；`python/kvs3/config.py:35-39,458-480`；`deploy/vllm/*.json:20-28`。
- **设计（详见 §3.F/G）**：
  1. **结果码与 vLLM 语义（R2-11）**：
     - Rust `FAIL_*` 新增 `FAIL_SKIPPED=7`；`put.rs` 中 `busy/tombstoned`、claim 不可用且策略不写、按 `max_pending` 跳过、无效槽位/已存在的 `exists`（已存在 ok 不计失败）等映射为 `FAIL_SKIPPED`（`ok=false, failures=FAIL_SKIPPED, bytes=0`）；真实层错误（5xx/超时/配置错误）为 `FAIL_TRANSIENT/FAIL_CONFIG`。
     - `CompletionData` 增加 `skipped` 统计/`failures` 已逐键；`vllm_tier.py` 计算 `success` 时：`bad_layer = [i for failure in (TRANSIENT, CONFIG, CORRUPT)]`；`skipped` 不影响 `success`、`transfer_bytes` 只算实际写入；`JobResult.success = not bad_layer`；`successful_keys`/`deferred_release` 语义保持；`transfer_time` 仍服务端；指标 `store_jobs_total{result=ok|skipped|failed}`。
     - 模板 `backpressure.failure_threshold` 移除/不传给 vLLM（Python `BackpressureConfig.failure_threshold: Optional[int]`，缺省 None 时不写入 dict；兼容真实 vLLM 的 `EMABackpressureDetector` 默认不设层失败阈值）；`high_water_s` 改为不低于实测逐作业 p50 s/MiB 的 4 倍且不低于 vLLM NETWORK 默认 0.05（模板改成 0.05/0.025 并文档说明通过基准标定覆盖）；`low_water_s` 对应比例。
     - kvcat claim 失败（不可用/超时）：不再整作业 `FAIL_TRANSIENT` 导致 vLLM 失败背压，整作业 `FAIL_SKIPPED`（`allow_unclaimed_writes=false` 时不写，success=True, bytes=0），并计入 kvs3 指标/告警；`allow_unclaimed_writes=true` 时按本地判重后写入（测试）。
  2. **令牌/队列/防闭锁（EF-6/R2-33）**：
     - 删除 `st.store_frontier_ok` 永久闭锁：`policies.py:176,190-199` L3 缺父时 `return self._empty("L3")`（仅当前作业），不修改 `st.store_frontier_ok`；保留字段仅诊断；L5 不再用 `try_take_write_bytes` 逐键截断/`break`：`plan()` 只受 `max_pending_bytes` 与 L2 限制（完整作业可提交）；所有入选键在 `submit_put` 时立即 `add_pending_write`；引擎按令牌桶 pacing（见下）。
     - 令牌桶：`Budget.write_capacity = max(cfg.write_policy.write_burst_bytes, static_rate * burst_s)`，新增配置 `write_burst_bytes`（默认 4 GiB 或 `max(static_rate*4, 4GiB)`），允许作业级透支（debt ≤ capacity），`write_ready` 在 debt 允许时仍可派发；引擎 dispatcher 在派发每个 PUT 对象前从桶取令牌，令牌不足时将 PUT 作业留在队列（不截断/不失败），等待 `Notify` 直到令牌可用、job deadline 或写不就绪；`put_sem` 与每对象 PUT 受 job deadline 约束；作业 Completion 只在写入/跳过决定后返回，`FAIL_SKIPPED` 不触发 vLLM 背压。
     - 补写/缺父策略：当作业被 `max_pending` 跳过（L5 drop）或 vLLM 背压/失败导致某作业未写，Python 的 `ReqState` 记录待补写 keys/positions（仅限于仍在引擎 slot 可访问的？——明确：vLLM 丢弃的 store 作业不归层，层无法取得旧槽位；因此通过 (a) 去掉 failure_threshold/FAIL_SKIPPED 确保不再因层失败丢作业；(b) L5 用 pending 限流不做令牌截断，pending 满时整个作业 `FAIL_SKIPPED` 并记录 `ReqState.l5_backlog`；后续同请求作业只有在父键已 present/pending 时继续，L3 仅拒绝当前不闭锁；同一前缀的新请求会重新从起点写入)；工具/测试验证典型 cascade 作业（如 128 行）可通过桶容量/透支完整写入，作业 N+1 在 N 成功/skip 后可写。
     - `prefix_closed` 配置：实现为 L3 是否开启（false 时关闭前缀闭锁校验）或从 schema 删除；不要保留无效字段（ST-3）。
  3. **claim/执行流（R2-08/EF-12/R2-37）**：
     - `run_put_job` 开头：若写不就绪（`is_write_ready()`/写熔断/closed/draining）直接整作业 `FAIL_SKIPPED/FAIL_CANCELLED`（不拿 claim/不写槽位）；每键前再查写就绪；`claim` 独立超时（1–2 s，可配），失败按上面 `FAIL_SKIPPED` 处理；claim 结果循环中取消检查移到结果匹配之后并保留 `release_keys`（已 granted 未写全部加入）；claim 超时/长度不符对全部 keys 发 best-effort 异步 release（不阻塞 completion）；claim TTL 覆盖作业与排队，必要时 re-claim/续约；`__invalid_i` 只用于占位但登记到 `release` 或排除 claim。
     - 写并发：作业内按有界并发（`JoinSet`/FuturesUnordered + `put_sem`，默认并发 `min(n, 2)` 或配置），保留零拷贝槽位借用生命周期（每个子任务持有 Arc region，作业结束前 slot 保持 pin；使用 per-slot 借用不可同时可变/共享——仅读共享安全）；203 退避重试保留并受 job deadline；503/4xx 分类：4xx 非 408/429 → `FAIL_CONFIG`（计写熔断/告警）；超时/IO → `FAIL_TRANSIENT`；PUT 成功/失败按每次尝试结束后采样写熔断（成功记录延迟）；PUT 超时/put_sem 超时计入写熔断；存储挂起时排队 PUT：dispatcher 或 put worker 每 100ms/完成时检查 `is_write_ready()`，不就绪把排队作业批量 `FAIL_CANCELLED`（`success=True` 即 skipped 语义）并释放 pending/inflight bytes，使 `has_work()`/pause/sleep 快速结束；`put_timeout_ms` 从 submit 起算（PutJob.submitted 预算），排队超时也快速失败。
     - EF-12 完成时序：`run_put_job` 只做 claim+PUT+本地状态更新，然后构造 `CompletionData` 立即 `push_completion`；把 `publish_objs` 与待 release 键放入 `ControlState.pending_publishes`/`pending_releases`；新增 `publish_loop` 后台按 ≤500 条或 ≤256KiB 分块、指数退避、最多一个 in-flight batch 发送；成功更新本地 presence/frontier（或等待 delta）；失败保留有界队列（按条数/字节上限丢弃并计数，reconcile 兜底）；ns 在入队时固定，发送前校验 `current_ns_id/ generation` 不符丢弃并计数；release 同样异步批量、TTL 过期自然清理；report/心跳失败回填缓冲带上限与退避；kvcat 侧 `DefaultBodyLimit` 提高（如 8 MiB）并对超大 publish 分片；引擎侧 `pending_publishes` 不再无界。
  4. **R2-37/SA-1**：drain 等待 active jobs 总有界：在途 PUT 因写不就绪快速失败；drain 日志每 1 s（不仅 60 s）；`drain(cancel_queued=False)` 时 dispatcher 仍尊重 `draining`（潜在问题修复）；`await_releases` 语义明确（若不用 deferred release 则返回；若实现则等待）；close 等待有上限日志+超时强制关闭（避免锁毒化挂死，WP9 SA-3）。
  5. **R2-15/C-8**：Python config 增 `allow_unclaimed_writes`、`write_burst_bytes`（若采用）；JSON `to_json` 同步；engine config `WritePolicyCfg` 解析；`max_pending_bytes=0` 拒绝或统一；kvcat/catalog 结果/指标导出 skipped/队列深度。
- **依赖**：WP5（PUT 槽位/流式 xxh3/hash）、WP6（写调度条件、令牌 pacing）、WP8（写熔断/指标）、WP4（ns 固定/切换）、WP1（模板/配置/文档）。
- **风险**：FAIL_SKIPPED 被 vLLM 视为成功但 `bytes=0` 是否影响其指标/背压——按 vLLM `manager.py` 对 `num_bytes<=0` 忽略 EMA 更新（事实）与 contract 测试；作业延迟因令牌 pacing 变长导致 drain/pause——用 burst 桶与写不就绪快速失败测试；publish 异步后 kvcat 目录延迟→delta 最终一致（测试等待/重试）；claim 异步 release 失败靠 TTL/GC。
- **回滚**：保留 `write_burst_bytes` 默认旧行为开关；FAIL_SKIPPED 码在旧 Python 会被当失败（需引擎/Python 同版本部署，文档强调滚动升级顺序先引擎/Python 再模板）；publish 后台失败保留同步兜底开关排障。
- **验收**：单测/契约：两实例并发同前缀 success 且 claim 失败不计层失败；L5/L3 跨作业可继续；128K 写入比例/令牌桶容量测试；慢读下 PUT 不饿死；存储挂起 pause/sleep 时间上界；drain 不丢 completion/不挂；publish 完成不被 kvcat 慢 RTT 阻塞；`pending_publishes` 驱动/回填有界；真实 A/B 冷读与排空测试。

### WP8 熔断器、指标与 Python/FFI 元数据零拷贝（EF-10/11 + ZC-7 + R2-16/17/22 指标 + R2-23 + SE-2 接口）

- **覆盖**：EF-10、EF-11、ZC-7、R2-16、R2-17（指标侧）、R2-22（指标侧）、R2-23 本地冷却、C-6 残留（直方图/探针）、ST-1 指标、Python 热路径。
- **文件:行**：
  - `crates/kvs3-engine/src/breaker.rs:1-130`；`lib.rs:263-343,957-1063,1255-1335,1390-1465`；`budget.rs:57-104`；
  - `python/kvs3/metrics.py:1-191`；`vllm_tier.py:188-231,276-333,355-414`；`policies.py:40-125,144-221`；`namespace.py:20-110`；`compat.py:1-62`；`request_state.py:1-86`；
  - `crates/kvs3-engine/src/verify.rs:35-95`（MAC/头校验）；
  - `crates/kvs3-common/src/key.rs:27-80`。
- **设计（详见 §3.B/G）**：
  1. **Breaker 重写（EF-10/C-6 残留）**：
     - 状态存原子：`AtomicU8 state`（Closed/Open/HalfOpen）+ `AtomicU64 open_until_ms`；`is_closed(now)` 无锁读（Open 且 now>=open_until 可 CAS 转 HalfOpen 或由 timer 驱动；至少读路径不取 Mutex）；`read_ready`/`write_ready` 不再经过 breaker Mutex；`stats` 返回 atomic state。
     - 样本：10 s 窗口按 1 s（或 0.5 s）分桶环形数组；每桶 `count/errors` + 固定 log2 延迟直方图（如 16 个边界到 20 s，含溢出）用短临界区或原子计数更新，O(1)；每 100 ms（timer）或桶切换后评估：样本总数 ≥100 才做 p99/错误率判定；`p99` 由直方图上限桶计算（不再每次排序）；错误率 = 窗口错误/窗口总数；`p99_s` 和 `error_rate` 达标即 `open()`；`open()` 清空/重置桶并设置 `open_until=now+open_s`；`HalfOpen` 允许探针/有限数据样本并成功关闭/失败重开（记录 `probe_success/failure`）；读/写 breaker 各自独立采样；截止期取消/FAIL_CANCELLED/404 NoSuchKey/校验失败/FAIL_LOCAL/FAIL_SKIPPED 不记错误；成功 PUT 记成功样本；PUT 采样按键完成后的单次总时长（不重复每次尝试）。
     - 探针：`timer_loop` 对 Open 到期/每 10 s 检查读/写 breaker：读探针 LIST `prefix=kv/, max-keys=1`（200→成功，403→配置告警/失败），写探针同样 LIST 可达性+近期写样本；探针结果只关闭对应 breaker（或写探针成功关闭写）；不得共享同一探针导致读写耦合；探针超时用 2 s；`_ready_denial_label` 用 `engine.state_flags()` 原子位（ready/fenced/miss_only/breaker_read/breaker_write），不调用全量 `stats()`。
  2. **FFI 零拷贝（ZC-7）**：
     - PyO3 自定义参数类型 `KeyBuf`/`KeySeq`：接受 Python `bytes/bytearray/memoryview` 或 bytes 序列；通过 `PyBuffer<u8>`/`PyBytes::as_bytes` 借用切片，绝不逐字节 `extract::<u8>()`。单键 API `maybe_present(key: &[u8])`、`is_absent`、`maybe_present_for_write`、`lookup_probe`、`frontier_count`、`note_frontier`、`verify_nonehash` 改为借用；批量 API：
       - `contiguous_present(keys: KeySeq, start: usize) -> usize`：一次 FFI，单次 presence 读锁，栈上计算 Kid（无分配）。
       - `lookup_probe(key: &[u8]) -> u32`：一次返回 flags（ready/fenced/breaker/absent/present），Python `tier.lookup` 每 key 只需一次 FFI + 本地判断，去掉 `read_ready`/`is_absent` 多次调用；`maybe_present` 保留给 likely_cold_hit。
       - `submit_get(job_id, slots: PyReadonlyArray1<i32>/buffer, keys: KeySeq, pos: PyReadonlyArray1<u32>/buffer, parents: KeySeq, prio_bytes, deadline_s)`：slots/pos 零拷贝读取后一次性拷入 job 内部数组（小量）；keys/parents 每个借用 bytes 切片，因跨 await 需拥有，统一一次拷贝进扁平 `KeyArena(Vec<u8> + Vec<u32> offsets)`（每键 36B 一次 memcpy，非逐字节 Python 转换）；允许 Python 传 `KeyArena` 风格 `(bytes blob, numpy offsets)` 避免多个 PyObject 迭代可选。
       - `submit_put(job_id, slots, keys, pos, parents, classes)`：去掉 `meta:&str` JSON；Python 传 `classes` bytes（1B/key）和 `pos`/`parents`，Rust 直接构造 `PutMetaItem { key: Kid, parent:Kid/empty, pos, class }`；删除 `parse_put_meta` 与 Python `json.dumps`；`Plan` 返回结构化列表/数组而非 JSON 字符串。
       - `batch_present_for_write(keys: KeySeq) -> PyBytes` 返回位图（可选），供 `policies.plan` L3/L4 批量判断，减少每键 FFI；`frontier_count` / `note_frontier` 用 Kid 无分配。
       - `mark_absent` Python 导出删除（C-1 残留）；`stats()` 保持兼容但改为缓存/轻量结构；`state_flags()` 新增。
     - Python 侧：
       - `ReqState` 缓存 `ordered_prefix: list[bytes]`、`pos_map`、`prev_map`（按 ctx 首次需要构建/增量追加；ctx 位置变化或长度变化时重建并校验），避免每个 store 作业二次排序和每次 admit 排序；`namespace.parents` 使用缓存 prev_map；`policies.admit` 不再 `keys.index` O(P)，用 pos 索引缓存；`policies.plan` 去掉重复 prefix 排序与逐键 FFI，使用 engine 批量 API；`key_to_kid` 不再热路径（仅在调试/格式化需要）。
       - `metrics.py`：预构造 `MetricDef` 表缓存；`Metrics.inc` 的 labels 使用预计算 tuple 常量（模块级缓存）避免 sorted/dict；`get_stats` 不每步重建全部定义，`_count_inflight` 改计数器维护；`_ready_denial_label` 用 `state_flags`；新增 gauges `breaker_write_state/fenced/miss_only/ready` 并确保 `_fill_real_stats` 导出（R2-16）。
       - `compat.py`：`primary_view` 返回真实 `memoryview` 并校验；`job_result` 时钟域（WP9）；`none_hash` 真实。
  3. **R2-23 冷却**：engine `Presence` 增 `cooldown: HashMap<Kid,(until_ms, reason)>`；Parent 不匹配、403、SlowDownRead 记 60–600 s；lookup `maybe_present` 不看 cooldown？GET fetch 前查 cooldown 返回 `FAIL_LOCAL`/`FAIL_TRANSIENT` 不发请求；冷却条目在 timer prune；跨 N 次 SlowDownRead/403 报 `suspect` 到 report_buf（与 absent/corrupt 分开字段，kvcat 走 verify 队列/低优先级复核）；指标 `key_cooldown_total{reason}`、Python 按 `failures` 输出 `load_failure_total{reason}`。
- **依赖**：WP5（get 接口/key 类型）、WP6（调度/预算原子状态）、WP7（FAIL 码）、WP10（mock/真实 vLLM 指标/参数契约）。
- **风险**：PyO3 0.23 buffer API/`numpy` crate 版本兼容；去掉 JSON 后协议变更需要 engine/Python 同版本（文档滚动升级）；benchmark 证明热路径每键 µs 下降且 2048 键 lookup 开销达标。
- **回滚**：保留旧 JSON 解析 branch 由 feature/版本开关暂时兼容旧 Python（测试后删除）；metrics 定义新旧都导出；FFI 方法保留兼容包装（接受 Vec 的旧签名内部转发）直到升级完成。
- **验收**：Rust 单测零 `Vec<Vec<u8>>` 提取（grep/代码审查）；benchmark 2048 键 `admit`/`plan` 时间较基线下降 ≥50%（目标：lookup 每键 ≤1 FFI；admit 一次批处理）；Python unit 100% 覆盖新分支；breaker 高 GET/s 下 record 占比 <1% CPU，`is_closed` 无锁；真实 vLLM 四个 gauge 可见；R2-23 冷却单测。

### WP9 vLLM 集成、安全/网关、生命周期/健壮性与配置清理（I-1/2/4/5/6/11、C-14/17、SE-2/3/5、SA-3、EF-13、ST-3/4、SE-3 服务端）

- **覆盖**：I-1、I-2、I-4、I-5、I-6、I-11、C-14、C-17、SE-2、SE-5、SA-3、EF-13、ST-3、ST-4、C-2 的凭据/告警逻辑、R2-06 的 Python 字段、WP8 的配置兼容、C-6 `_ready_denial_label`、I-3 文档、R2-26 代码文案。
- **文件:行**：
  - `python/kvs3/vllm_tier.py:1-414`；`compat.py:1-62`；`connector.py:1-19`；`request_state.py:1-86`；`tools/warmup.py:1-46`；`tools/lint.py:1-118`；`tools/configure.py`（相关校验行）；
  - `python/kvs3/gateway/classify.py:1-80`、`plugin.py:1-40`；
  - `crates/kvs3-engine/src/lib.rs:1214-1253,1532-1670`（线程绑核、drain/close/锁毒化/py methods）；`numa.rs:1-94`；`rdma.rs:1-34`；`sched.rs`；`config.rs`；
  - `crates/kvs3-common/src/s3/mod.rs`、`sigv4.rs`（payload/MAC/credentials Debug）；`tests/mock_vllm` 同步在 WP10。
- **设计**：
  1. **vLLM main 兼容（I-1/I-2）**：
     - `vllm_tier.py` 启动条件：`if not compat.HAS_BG_INIT_HOOK or not getattr(offloading_spec, "async_init", False): self.start_background_init()`；`_bg_started` 幂等保留。
     - `finished_at`：engine `CompletionData.finished_at` 改 `mono_now_ms() as f64 / 1000.0`（进程内单调起点，与 Python `time.monotonic()` 同源/可换算）；v0.35 不需要该字段由 compat 去掉；main 收到 monotonic 秒用于 EMA；`request_seconds` 用时长差；单测断言 `finished_at` 与 Python `time.monotonic()` 差值在合理范围（同机同进程调用 Python 换算 `time.monotonic() - (time.time() - c.finished_at)` 等；若跨 Rust/Python 进程时钟同一 monotonic 基准需确认——Rust `CLOCK_MONOTONIC` 与 Python `time.monotonic()` 都基于系统 monotonic，Linux 一致；提供 `compat.finished_at_to_monotonic` 或 Rust 返回相对 time 的单调时间；测试覆盖）。
  2. **真实 OffloadingSpec 属性（I-4/I-5）**：
     - helper `compat.spec_tp_size(spec)`：`getattr(spec.config.parallel,"tp_size",...)` 优先，其次 `spec.tp_size`，最终拒绝/记录；`mla_single_copy` 来自 `spec.replicated_layout`/config；`tokens_per_chunk` 从唯一 `group.tokens_per_block × spec.blocks_per_chunk`，若多组不同则显式报错（C-14 多组模型 miss-only/拒绝）；`backpressure` 只读取真实 detector 公共属性/明确类型判断；`instance_id`：config 显式 > `spec.config.engine_id` > `f"{hostname}:{pid}:{dp_rank}"`，永不 `id(self)`；启动日志与 `config_info` 暴露；`TierConfig` 允许顶层 `instance_id` 可选并校验。
     - `kvcat GET /v1/admin/instances` 与运维文档；实例过期清理已在 WP3。
  3. **连接器/预取（I-6）**：`connector.py` 改从 `vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector` 导入；`likely_cold_hit(block_hashes, num_prompt_tokens)` 按 vLLM 规则构造首个全注意力组 `make_offload_key(block_hashes[hashes_per_chunk-1], group_idx)`（根据 tokens_per_chunk/32 计算 hashes_per_chunk，支持从 GPU 前缀命中之后探测）；单测用真实 block hash 序列；CI `python -c "import kvs3.connector"`（真实 wheel）。
  4. **warmup（I-11）**：`max_offload_tokens` 放进 `kv_transfer_params.kvs3` 或按 vLLM 读取位置；增加 `priority` 参数（默认低优先级，vLLM priority 越小越先，取正大值如 `100`，配置）；网关对可信来源保留 `prefetch`/`never`；测试。
  5. **C-14**：`compat.prefix_keys` 优先 `get_prefix_keys(None)`；过滤键仅取位置为 `tokens_per_chunk` 整数倍的合法 chunk 键（v0.35 `_offload_key_positions` 的边界键排除）；父链不匹配 → `FAIL_LOCAL` 不 corrupt（已有，保留）；构造期若检测到多 group 含滑动窗口/混合模型 → 默认 `miss_only`（可配置 `allow_hybrid=false`）并日志/指标；测试覆盖边界键/过期键/滑窗。
  6. **网关 C-17 + SE-2**：
     - `classify.py`：移除 `tokenize_text` 默认字节分词；`tokenizer` 为必填（无默认抛 ValueError），工具/文档提供从 tokenizer 加载示例；`plugin.py`：保留受信任来源的 `kvs3` 字段（校验 gateway 签名/管理 token），支持 prefetch/never；对普通客户端生成 HMAC-SHA256 签名字段 `gateway_sig`（覆盖 tenant、class、persist、max_offload_tokens、timestamp/nonce、请求摘要），共享 key 由配置文件加载；`request_state.py` 默认 `trust_client_hints="signed"`（可选 `trust_client_hints="all"` 单租户、`"none"`），验签失败/缺失忽略客户端 hints 并计 `hints_rejected_total`；多租户文档要求部署网关；测试伪造 class=shared 被拒/签名有效被接受。
     - `SE-3` 服务端：MAC 配置从环境扩展到 `mac_key_file`（0600）并校验；`kv-mac` 改为 keyed-BLAKE3 覆盖 body（WP5 流式）与长度前缀；文档/多租户默认开启；`verify.rs` 无 key 时拒绝 `kv-mac` 规则保持；`PayloadHash` 可选；`docs/protocol.md` 更新。
     - `SE-5`：README/install-deploy 内网 IP 改占位符；移除被 gitignore 凭据文档引用；`sigv4.rs` Credentials Debug 手写隐藏 secret，`CredFile` 同理；脚本无默认密码（WP1）。
  7. **SA-3/健壮性**：engine 中所有 `lock().unwrap()`（`lib.rs` 95 处、kvcat 同名文件）改为 `lock_or_recover()` helper（`PoisonError::into_inner`）并确保数据仍可用；Completion 计数用 RAII `JobGuard`（drop 时 push completion、递减 active_jobs）；dispatcher/5 个后台 loop 加 `catch_unwind` + 日志/指标（不 panic 死掉）；`drain`/`close` 等待循环加最大日志间隔 1 s 与关闭超时（如 30 s 强制 shutdown）且不静默挂；`pymethods` 返回 `PyResult` 不抛 `PanicException`（所有 FFI 入口 `catch_unwind` 转 `PyRuntimeError`）；`test_engine` 覆盖 poison/panic 注入。
     - `close`：等待 active jobs 完成（有上限与日志）→ `slot_region=None` → runtime shutdown_timeout；`drain` 返回时所有完成记录可 poll（SA-1 回归）。
  8. **EF-13 绑核**：`lib.rs:1194-1253` 使用 `Builder::on_thread_start(move || numa::bind_current_thread(&cpus))` 并返回错误日志/计数；去掉调用线程 `bind_current_thread`；`numa.rs` CPU 校验与 cpuset 交集（`sched_setaffinity` 失败记录指标+日志，边缘情况不静默）；测试读 `/proc/self/task/*/status Cpus_allowed_list` 断言 kvs3-io 线程在配置核上；文档多 DP 不重叠。
  9. **ST-3/ST-4**：
     - 删除 crate 级 `#![allow(dead_code)]`（`lib.rs:1`、`kvcat main.rs:1`）并清理死代码（`rdma.rs`、`sched::pick_next_read`、`released`、`await_releases` 若不用则删除或实现；`memory.rs`/`sigv4_verify.rs` 移到 `#[cfg(test)]`/test-support feature）；`io.connections` 传入 HttpClient（WP2/5）；`prefix_closed` 真用或删除（WP7）；`catalog_meta_bucket` 文档；拆分 lib.rs 可按需但非必须。ST-4：`rdma.rs` 删除占位或改为 `#[cfg(feature="rdma")]` 编译且文档明确未实现、`release_token`/`await_releases` 移除或明确语义；不再被 dead_code 掩盖。
  10. **凭据刷新/告警（C-2）**：engine `S3Store` 用 `CredentialsProvider`（文件监视/错误重载）；启动 S3 LIST 探测按 `startup_probe` warn/fail；`FAIL_CONFIG` 计数器与 gauge `config_error`，连续/持续时置 `miss_only` 并日志；运维 runbook 更新。
- **依赖**：WP0/WP1（配置/模板/文档/构建）、WP5（MAC/流式签名）、WP7（FAIL_SKIPPED/模板）、WP10（mock/真实 vLLM 契约）。
- **风险**：真实 vLLM 属性来源可能随版本变化——compat 集中并有真实 0.35 契约测试；main 兼容字段/时钟需 mock main + 如有 main wheel 验证；MAC 全量 BLAKE3 性能开销——默认关闭、多租户开启并有基准；网关签名改变客户端兼容——默认多租户模式，单租户文档迁移。
- **回滚**：vLLM 兼容 helper 保留旧 getattr fallback 并告警；连接器路径可 feature/版本分支；`trust_client_hints` 配置可回退到旧行为（不推荐，文档注明风险）；绑核可配置 `cpu_list=null`。
- **验收**：单测/真实契约：main 形态启动/`finished_at` 单调域；真实 0.35 `SecondaryTierFactory` 构造、`config_info_keys`、指标、reset_cache、shutdown；connector import 与 likely_cold_hit 测试；warmup body 断言；网关未签名 shared 被拒/签名通过；MAC/CL 测试；poison/panic 注入不挂死；绑核断言；dead_code 清理 clippy 无 warning。

### WP10 测试体系、mock_vllm/mocks3 对齐与真实组件门禁（TS-1/2/3 + TS 工程债）

- **覆盖**：TS-1、TS-2、TS-3、工程债“真实组件门禁/ mock_vllm 对齐真实 vLLM 0.35 对象语义（memoryview/属性/签名）”、所有 WP 的测试落地与真实脚本。
- **文件:行**：
  - `tests/mock_vllm/vllm/v1/kv_offload/base.py:1-150`、`tiering/base.py:1-200`、`file_mapper.py:1-80`、`vllm/v1/core/kv_cache_utils.py`、删除/重写 `vllm/v1/kv_connector/` 错误路径、新增 `vllm/v1/kv_offload/tiering/manager.py`/backpressure/metrics 真实形状；
  - `tests/conftest.py:1-320`（ROW_BYTES 测试可保留，但真实行大小契约用 16–20 MiB 单独测试、`build_tier` view 改 memoryview、spec 真实形状）；
  - `tests/support/harness.py:1-280`（KVCat 不能默认 insecure 除显式测试；`make_real_tier` 用 memoryview）；
  - `tests/contract/test_contract_mock.py`、新增 `tests/contract/test_contract_real_vllm.py`（标记 `real_vllm`，真实 vllm==0.35.0 CPU-only 或 GPU 主机运行）、`tests/e2e/test_e2e_mock_vllm.py`、`tests/engine/*`、`tests/mocks3/test_mocks3.py`；
  - `crates/kvs3-mocks3/src/api.rs`、`rustfs_rules.rs`、`faults.rs`、`sigv4_verify.rs`（独立验签实现或测试对照）、`crates/kvs3-mocks3/src/main.rs`；
  - 新增 `tests/env/tier3_real.sh`、`tests/env/tier2.sh`、`benches/*`。
- **设计**：
  1. **mock_vllm 对齐真实 vLLM 0.35（TS-1）**：
     - 重写 mock 类为真实形状：
       - `TieringOffloadingSpec`（真实 `OffloadingSpec` 字段形状）：不直接注入 `tp_size/mla_single_copy/instance_id/tokens_per_chunk/backpressure`；提供 `config`（`parallel.tp_size`, `engine_id`, `worker_kv_bytes_per_block`, `kv_cache_layout`, `cache.tokens_per_hash`, `cache.prefix_caching_hash_algo`, `cache.groups` 每个含 `group_id`, `tokens_per_block`, `sliding_window_size_in_chunks`）、`blocks_per_chunk`, `block_size`/`block_size_bytes` 语义按真实来源（`primary_kv_view.strides[0]` 等），`replicated_layout`, `async_init`, `kv_events_config`, `kv_cache_groups`；不带真实 vLLM 不存在的属性。保留测试辅助参数通过 `config` 注入。
       - `SecondaryTierManager` 基类签名与真实 `v0.35.0` 一致：构造函数 `(offloading_spec, tier_type=None, *, primary_kv_view=None, parent_ctx=None, backpressure_detector=None, access_mode=..., **kwargs?)` 去掉不真实 kwarg；`block_size_bytes` property 来自 primary view stride（mock 提供真实 memoryview 形状）；`start_background_init` 存在（main 形状需要）且 `async_init` 控制；提供 `build_metric_definitions`/`get_stats`/`config_info_keys` 真实调用方式。
       - primary view：测试 fixture 使用真实 `memoryview`（包装 `bytearray`/`mmap`，附带 `shape=(rows,row_bytes)`, `strides`, `nbytes`, `release()`）；`ctypes.c_char.from_buffer(view)` 能工作，`view.release()` 后 buffer 释放可测；删除 bytearray 直接传递。
       - `ReqContext`：`@dataclass(slots=True)`；`num_prompt_tokens` 为只读 property，无 `max_load_tokens`；`get_offload_key_position`；`kv_transfer_params`；main 形状提供 `get_prefix_keys`；`TransferJob` 字段 keys/chunk_ids(np.ndarray int32)/req_context/materialize()（真实返回 bool 语义）；`JobResult` v0.35 无 `finished_at`，main mock 有 `finished_at`；`OffloadingConnector` mock 放在真实路径 `vllm/distributed/kv_transfer/kv_connector/v1/offloading_connector.py`（而不是错误 `vllm/v1/...`），签名符合真实。
       - `kv_cache_utils.NONE_HASH` 用真实 vLLM 计算规则得到的非零 32 字节 mock（不能全零），并使 `none_hash()` 测试覆盖真实变化。
       - metrics：`OffloadingCounterMetadata`/Gauge/Histogram 类与真实字段/方法（`increase_counter/set_gauge/observe_histogram`）匹配，`OffloadingConnectorStats` 能被 Python `_fill_real_stats` 填充并导出新增 gauge；backpressure detector 使用真实公共属性 `high_water_s/low_water_s/failure_threshold` 与 `EMABackpressureDetector` 形状。
     - 单测断言 mock 与真实 0.35 的字段/签名/路径清单一致（若真实 vllm 可用，`tests/contract/test_contract_real_vllm.py` 比较 `inspect.signature`/属性）；
  2. **mocks3 对齐 RustFS 1.1.0（TS-3）**：
     - 用独立验签实现（不是复用客户端 `sigv4`；至少测试专门的签名/畸形请求矩阵），拒绝错误签名/过期/时钟偏差；按 `deploy/iam`（通过环境/规则加载策略文件）做鉴权：未授权 ListBucket 时缺失对象返回 403，授权后 404；`DeleteObjects` 按版本/顺序可配置输出 `Deleted/Error`（含 Error Code/Key 顺序、AccessDenied），支持版本桶 DeleteMarker；对象不可读返回 503 SlowDownRead；缺失桶返回 NoSuchBucket；空闲关闭连接/故障注入（delay/abort/body truncate/大 Content-Length/挂起/503/403/413）与并发写行为；usage mock 可按 bucket 配置（R2-31/C-11 测试）；`/_mock/usage`、write meter 接口保留；mocks3 自身集成测试存在使 `pytest tests/mocks3` 有效。
  3. **真实 vLLM 契约作业（TS-2）**：
     - 新增 `tests/contract/test_contract_real_vllm.py`：导入真实 `vllm==0.35.0`（CI CPU-only image 或 GPU 主机），用 `TieringOffloadingSpec`/`SecondaryTierFactory` 构造 `RustFSKVTier`（真实 primary view memoryview/mmap），驱动真实 `TieringOffloadingManager`：request/on_schedule_end lookup/load/store/finish/`reset_cache`/`shutdown`；覆盖：drain 有在途作业、L5 截断后下一作业、两实例并发同前缀、fenced 切换失败重试、kvcat 重启、熔断跳闸/恢复、kill relay/存储故障不误删、16–20 MiB 行（或可接受 1.8MiB 功能 + 20MiB 单测/基准）soak 与 RSS；在真实 vLLM main 快照形态 mock 上覆盖 async_init=False、finished_at monotonic 测试（如 main wheel 可用直接跑）。
     - 修正现有 `tests/engine/test_engine.py:339-354` 的 drain 断言（不能只 <1.5 s 容忍旧实现）；`tests/support/harness.py:115` 不再默认 insecure，token 由 harness 生成 0600 文件并传 Bearer；真实行大小/配置默认值的契约测试。
  4. **真实组件门禁脚本**：`tests/env/tier3_real.sh` / `tests/env/tier2.sh`：
     - tier1: unit/contract/engine/e2e/mocks3，mocks3+本地 kvcat（token 强制）。
     - tier2: 真实 RustFS（本地 1.1.0 容器或 host245 1.0.7 兼容）+ 真实 kvcat + `deploy/iam` 最小权限账号 + IAM 断言（缺失对象 404、禁止越权、LDAP? auth token）+ bucket-init 回读；`mock_usage` GC 溢出测试。
     - tier3: 真实 vLLM 0.35（A/B GPU VM 或本地 CPU/GPU）+ host245 通过 SSH 中继的完整 E2E/故障/fenced/GC/drain/close/memoryview 回归；输出 JSON 结果与通过标准。
- **依赖**：WP1（IAM/token/config）、WP3/4/5/6/7/8/9 的接口；可先写真实契约测试以便 TDD。
- **风险**：真实 vllm 版本/依赖安装与测试时间；mock 重写可能大量改现有测试（预计 30+ 测试需要适配）——分批迁移并保持 100% 覆盖；mocks3 解析/策略复杂；真实 GPU 主机资源与现有服务冲突（见 §4.4）。
- **回滚**：测试/脚本独立，可逐步合入；mock 重写保留旧 mock 分支仅过渡一天，不得在最终提交保留错误路径 mock。
- **验收**：TS-1/2/3 全部有失败测试能在旧 commit 复现（至少 R2-10/11/12/13/33 被门禁发现）；`pytest tests/mocks3` 有实体并通过；真实 vLLM 契约作业在 CI/真实机全绿；mocks3 独立验签/策略/故障矩阵通过。

### WP11 本地/loopback 基准与真实机性能可观测（第一优先级验收工具）

- **覆盖**：基准验证（本地微基准 + 真机正确性/可观测性能；SSH 中继 5–8 MiB/s 限制替代方案）；ZC-1..4/7、EF-3、EF-10、GC/快照规模、PUT zero-copy 回归。
- **文件:行**：新增 `benches/`（Rust `kvs3-bench` binary + 本地 loopback S3 server、`benches/run_r3.sh`、可选 Python orchestration）；现有 `benches/run_g0.sh`/`g0_quick.sh` 保留但更新引用；`tests/env/tier2_check.py` 增加 IAM/版本检查（可选）。
- **设计**：
  1. **本地 loopback S3 测试服务器**：Rust/单独 binary 在 127.0.0.1 端口提供最小 S3 GET/PUT/HEAD/LIST/DeleteObjects（固定 16/20 MiB 预分配 body，支持按并发/延迟/限速故障注入、keepalive、Content-Length 错误、截断），不依赖真实 RustFS；bench 直连本机 loopback 或/且真实 RustFS host245（记录链路上限）。
  2. **微基准指标**：
     - GET：4000 个 20 MiB 对象，分别在 4、8、32 个在途对象（对象级）与 1/4/8 作业下测 GB/s、每对象 wall/CPU、`perf stat` page-faults、memcpy/xxh3 占比、RSS 峰值；改造前（旧 `get` buffered 路径，保留 `get_legacy` 仅 bench）vs 改造后 `get_into`；通过：loopback 单实例吞吐接近链路/内存带宽上限且 CPU/对象较旧路径下降 ≥5×（目标 ~1 ms 用户态 CPU，无 20 MiB memcpy）；RSS 不随对象数增长（无 body Vec）；缺页按 slot 首次写记录并显著低于旧路径。
     - PUT：槽位→loopback PUT 20 MiB，检测用户态拷贝（`perf`/代码路径计数；无 `to_vec`）、吞吐/CPU；确认 ZC-5 未回退。
     - LOOKUP/FFI：Python microbench 2048 键 `admit`/`plan`/lookup 调用的 CPU 时间；通过：lookup 每键 FFI ≤1、admit/plan 比基线下降 ≥50%，目标单键 ≤2 µs（旧 3.5–5+ µs）。
     - CONTROL/快照：kvcat mocks3/memory 1M/5M 键后台二进制快照构建时间、/snapshot 返回延迟（无锁阻塞）、引擎加载解码时间/内存拷贝量（对比旧 JSON/base64 每次 12.6–33.6 MB×多次）；通过：/snapshot p99 不随 seq 变化触发同步重建、引擎加载拷贝次数 1（内存峰值/CPU 明显下降）。
     - GC：模拟 100 万/500 万对象（可用紧凑 mock store，不必真 S3）测每 tick 持锁 p99、淘汰与参考 LRU、单 delta 大小/410；通过。
  3. **真实机性能可观测**：
     - SSH 中继限制（A/B 到 host245 约 5–8 MiB/s，测得的瓶颈是链路非服务端）：在真实机只做功能正确性 + 指标观察（每对象服务端 CPU、GET path、get_into 命中率、verify_fail=0、RSS、缺页/CPU 采样）。说明不能用 5–8 MiB/s 链路评判吞吐，改用本地 loopback 基准作为吞吐/零拷贝通过依据，真实机记录瓶颈原因与链路吞吐；若在 GPU 主机上可直连 measure？无路由不可。
     - 提供 `benches/real_probe.sh` 采集 A/B vLLM `/metrics`（`promotion_latency`、`promotion_queue`、`request_seconds`、`get_bytes`、`store_admitted`）、kvcat `/metrics`、`perf`/`pidstat` 摘要与 JSON 保存；记录基线/目标。
  4. **通过标准（量化）**：
     - GET 20 MiB 对象：loopback ≥10 GB/s（达到环境上限；若 loopback 受单核回环限制则报告上限并满足 CPU/对象 ≤1.5 ms、无20MiB body memcpy、`get_into` 100%、每对象用户态内存写次数 1）；`get_into` GET 作业 4 并发 512 键基准≥基线 2×且与 grant 匹配。
     - 4 活跃读作业场景达到链路 ≥90%（loopback 参照）；EF-3 不再被 4 作业锁步限制。
     - breaker `record` 高吞吐 CPU <1%；GC tick 在 1M 对象锁持有 p99<10 ms；快照加载拷贝 ≤1 次。
- **依赖**：WP5–WP8 实现；WP0 bench 骨架；真实机 §4.4。
- **风险**：loopback 本机内存带宽/单核限制导致绝对 GB/s 不达 11.5；需记录上限并用内存带宽/CPU/缺页指标判定零拷贝收益；基准环境波动——固定 CPU、多轮中位数、报告 JSON。
- **回滚**：bench 独立无运行时风险。
- **验收**：报告保存 `benches/results/r3-*.json`，包含改造前后对比/命令/环境；计划/README 引用；真实机可观测指标达标或明确链路限制说明。

### WP12 文档、整改记录、迁移手册与最终全量核验

- **覆盖**：R2-26 文档、dev-docs 整改条款、README、部署/迁移/运维文档、最终映射核对。
- **文件:行**：`docs/*`、`deploy/README.md`、`deploy/docker/README.md`、`dev-docs/REVIEW_REMEDIATION_2026-12-22.md`（新增 R3 整改记录而非修改历史）、`docs/migration-r3.md`；新增 `docs/r3-acceptance-matrix.md`。
- **设计**：
  1. 整改记录逐项写“变更文件/测试名/真实机结果”，不得把未跑完的写为已修；明确旧条目状态（旧 26 PARTIAL 残留、26 NOT_FIXED、2 WORSE、FIXED 回归）。
  2. `docs/migration-r3.md`：meta 键分区与 `_epoch.json` 迁移、v1 state/snapshot 兼容、ns 字段变更导致 static ns 变化与旧缓存退役、1.0.7 兼容模式限制、IAM 策略重生成、滚动升级顺序（先 kvcat/engine/Python 同版本，再模板）、回滚步骤。
  3. 最终核验脚本：`tests/env/acceptance_r3.sh` 逐项运行 R2-01..37/旧编号测试映射（`cargo test` filter + `pytest -k` + 真实门禁）并输出表格；对照本计划 1.2/1.3 确认无空项。
- **依赖**：所有 WP。
- **风险**：文档漂移——由 `docs` 检查脚本核查命令中的端口/默认值/路径/权限与代码默认值一致（至少检查关键项）。
- **回滚**：文档独立。
- **验收**：`acceptance_r3.sh` 全绿；`docs/install-deploy.md` 命令由另一人从干净机器照做成功；差异表无“延后”。

---

## 3. 关键设计决策（不可偏离，供直接实现）

### 3.A GET 零拷贝与 `get_into`

1. **接口归属**：`get_into` 放在 `kvs3-common::s3::S3Store`，接收 `&mut [u8]` 与可选 MAC key；不把 engine 的 SlotRegion 暴露给 common。`ObjectStore` trait 增加默认实现的 `get_into` 或新增 `SlotStore` trait；mocks3/MemoryStore 测试实现同语义（流式写 dst + 返回 xxh3 + 校验 CL 先于写入），保证 engine 测试覆盖新路径。
2. **读头阶段**：复用小块缓冲解析 `\r\n\r\n`；不把 body 读进 Vec；保留已读 body 前缀（≤8 KiB）直接拷入 `dst` 并纳入哈希；响应头校验顺序：`status==200`、非 chunked、Content-Length 存在且等于 `dst.len()`、ns/key/parent 头在头解析后即可校验（把 `verify_get` 拆成 `verify_head` + `verify_hash/mac`；头不符立即关闭连接返回对应 `VerifyReason`，不读 body）；错误响应读取上限 64 KiB 并解析 XML `<Code>`。
3. **接收循环**：`while filled < dst.len()`：`n = stream.read(&mut dst[filled..]).await?`（每次可读满剩余，tokio 内部有缓冲；不分配 64 KiB chunk）；`hasher.update(&dst[filled..filled+n])`（此时数据在 L1/L2/L3 缓存）；`filled += n`；`n==0` → `ShortBody::got(filled)`；超时由外层 `timeout_at` 放弃 future（drop stream，不入池）；成功把 stream 入池。若 MAC 启用，同一循环 `blake3::Hasher::new_keyed(key).update(chunk)`；不额外读一遍。
4. **槽位借用**：`SlotRegion` 不再 `Clone`；`SlotLease<'a>`/`slot_mut` 保证一个槽位同一时刻仅一个 GET 写入者（调度器保证 item 唯一）；`SlotRegion::with_slot_mut(slot, |dst| ...)` 或返回带生命周期的 `SlotMut`；`slot_slice` 仅 PUT 读借用并在作业结束前不释放（vLLM pin 槽位，drain/close 等待 active jobs）。`unsafe` 代码集中 slots.rs 并增加 Miri/并发测试与安全注释。
5. **流式哈希与构建**：`get_into` 使用 `xxhash_rust::xxh3::Xxh3` 流式 update/digest，输出与 `xxh3_hex(dst)` 一致的 u64/hex；release 用 `RUSTFLAGS=-C target-cpu=x86-64-v3`（CI 交付默认；构建脚本检查 host CPU 支持 `avx2`，不支持时明确回退 x86-64 构建并在启动日志/指标标记 `xxh3_simd=false`）；不再依赖运行时是否能改 xxhash internals。PUT `xxh3` 对槽位切片分块 update，每 1–2 MiB `tokio::task::yield_now()`（或 spawn_blocking 一次性）避免长同步段。
6. **PUT ZC-5 保持**：`put.rs:159-165` 继续使用 `slot_slice` 借用直接 `s3.put`；禁止新增 `to_vec`/整行拷贝；若 MAC/签名需要 body hash，对同一槽位切片顺序流式计算（一次或与发送前一次，不影响发送零拷贝）；重试发送仍从槽位重发，不复制。

### 3.B 调度/预算/熔断/FFI 接口要点

1. **对象级调度**：全局 `in_flight_reads <= max_inflight_reads` 的对象 future；ready 堆按 `(remaining_bytes / (1 + wait/tau), deadline)` 选 job 的下一 item；每个 job 的 `remaining_bytes` 每完成一个对象减 `row_bytes`；不设作业级活跃上限。Completion `active_jobs` 在派发首个 item 时增、所有 item 结束后减；drain 取消所有未派发 item 并等待在途 item。请求 ETA/准入 `q = inflight_read_bytes + sum(queued/unissued bytes)`；`max_inflight_reads` 配置直接作用（不再除 K_WAY）。`K_WAY` 仅保留为预算下限常量/旧测试兼容，不参与锁步。
2. **预算**：`q_max = max(b_share*1.0s, max_inflight_wave*row_bytes)`（默认 `K_WAY` 行）；`b_share` 空闲时直接 grant，不在空窗口把 EMA 置 0；仅上一窗口出现等待者/在途满时用 `max(ema, grant*0.25)` 收紧；等待者先注册 `Notified` 再检查并用 `timeout_at(deadline)`；`sample_tick`/`on_heartbeat_ok`/`ReadGuard::drop` 调 `notify_waiters()`；预算预占先于 I/O 发起；`ReadGuard` RAII 维护 `inflight_read_bytes`。
3. **读份额 EF-5**：`HeartbeatRequest.read_demand_bytes_per_s` = 待处理读量与最小截止期的比值（空闲 0，最小 floor 防止反馈归零在代码中明确），submit_get 触发立即心跳（≥100ms 限频）；kvcat `heartbeat` 只在 `demand>0` 实例间按权重 max-min（或工作守恒 `grant = link - 其他实际使用`），响应带 `read_link_bytes_per_s`/`active_readers`；引擎准入在未拿到新 grant 时用 `link/max(1,active_readers)` 作为临时估计；grant 更新后唤醒等待者；`st.admitted` 只缓存成功决定，拒绝可按短 TTL/状态变化重算。
4. **共享规则 EF-10**：breaker 读状态 `AtomicU8/AtomicU64`；样本用 10×1s 环形桶 + 固定对数桶延迟直方图（边界 ms：1,2,5,10,20,50,100,200,500,1000,2000,5000,10000,20000,∞）；O(1) 记录，短 `Mutex` 只保护桶更新；每 100 ms 或桶推进时评估：`n>=100` 才计算 error_rate/p99（p99 取包含阈值的桶上界，`p99 > cfg.p99_s` 触发）；成功/失败样本的写入点：GET 成功（非截止期取消）+ 层错误；PUT 每键一次（成功/失败/超时）；`FAIL_SKIPPED/FAIL_CANCELLED/FAIL_NOT_FOUND/FAIL_LOCAL` 不计；`is_closed` 检查 `now >= open_until` 可转为 HalfOpen（CAS）；timer 半开探针 LIST 成功→close；读/写各自 breaker 与探针。
5. **FFI 零拷贝**：
   - 所有热 FFI 参数使用 `&[u8]`（PyO3 `PyBuffer<u8>`/`PyBytes` 借用）或 numpy `PyReadonlyArray`（`numpy` crate 版本与 pyo3 0.23 匹配；若不可用，使用 `PyBuffer` 校验 dtype/stride 后读取）；禁止 `Vec<Vec<u8>>` 参数。
   - `submit_get/submit_put` 仅一次把借用键拷入内部扁平 `KeyArena`（因跨 await 生命期需要拥有；这是唯一必要拷贝，按键 36B 连续 memcpy，非逐字节 Python 转换；实现 `KeyArena::from_pyseq` 校验长度/group 附加）。
   - 内部 `Kid` 无堆分配；`Presence` 用 `Kid` 作 HashMap 键；hex kid 只在 `object_key`/`kvcat_object_key` 与调试/协议边界生成（每实际对象一次）。
   - `lookup_probe` 返回 bit flags：bit0 `ready`、bit1 `fenced_or_miss_only`、bit2 `read_breaker_open`、bit3 `present`、bit4 `absent`、bit5 `write_ready`（可选），在单次 `RwLock` 读锁内算 presence + 原子开关；Python `lookup` 不调用 `stats()`（R2-16/C-6 的 `_ready_denial_label` 改读 flags 的原子状态；若需要 reason 仅未就绪时调用轻量 `state_flags`）。
   - `batch_present_for_write` 接受 KeySeq 返回 `bytes` 位图；`policies.plan` 用批量结果替代每键 2 次 FFI；`try_take_write_bytes` 保留每键/批量接口（按新令牌模型由引擎 pacing 消费，Python 仅做预算上限检查）。
   - `submit_put` 元数据：`slots: ReadonlyArray<i32>`, `keys: KeySeq`, `pos: ReadonlyArray<u32>`, `parents: KeySeq`, `classes: bytes`；Rust 构造 `PutMetaItem`；删除 `parse_put_meta` JSON 与 Python `json.dumps`/`compat.prefix_keys` 每作业排序（ReqState 缓存）。
   - 指标：`MetricDef` 常量表缓存；labels 常量字典；`Metrics.inc` 不再 `sorted()`；`_count_inflight` 计数器；`get_stats` 缓存/增量；`stats_map` 轻量返回必要 gauge；新增 `breaker_write_state/fenced/miss_only/ready`。

### 3.C kvcat 数据结构与 GC（实现规格）

1. **NsState 增量字段**（序列化保留向后兼容）：
   ```text
   present_count: u64
   tomb_count: u64
   present_phys_bytes: f64      // Σ len*ec over Present
   tomb_phys_bytes: f64         // Σ len*ec over Tomb
   leaf_index: BTreeSet<LeafKey>      // 不持久化，启动由 objs+child_count 重建 O(N)（启动允许后台）
   due_index: BTreeSet<(u64,Kid)>     // 不持久化，启动由 Tomb.at_ms 重建
   claim_exp_index / frontier_exp_index // 同
   purged_pending_trash: VecDeque<(u64,f64)>
   last_active_ms, retired_at_ms
   ```
   启动时索引重建在后台/持锁外分批；持久化只写 objs/child_count/descriptor/seq/timestamps，不写索引、claims、frontier（frontier 若需跨重启仅保留 count/last_ms 或重建）。
2. **叶子定义**：`child_count[parent]` = 当前 Present 且 parent 指向该键的子对象数（保留现有语义；父键可能不存在但计数=0 则父本身不参与；`child_count` 只记录 >0）。`is_leaf(k) = Present && child_count.get(k)==0`。每当插入/墓碑/改父/purge/收编更新 count，若父从 0→1 从 leaf_index 删除父，1→0 插入父（父为 Present 时）。`report` 的 `access` 更新 `t_access`：若该对象在 leaf_index，先删旧元组再插新元组（BTreeSet 重排）；`hits` 阈值/访问频率可保持；若性能考虑可夜间重建但必须正确。
3. **GC 状态机**：字段 `evicting: bool`，`last_usage`；每 tick：
   - 先 `real_now = real_now_ms()`；处理 `due_index`：弹出 `at_ms + grace_ms <= now`；`t_access > at_ms` 且 `now - t_access < grace` → 更新 `at_ms = t_access` 并重插 `due_index`；否则入 `due_batch`；只对 `due_batch` 做 DeleteObjects，确认后 `purge`（不 append delta），`purged_pending_trash.push((now, phys))`；`grace_violations` 计数。
   - 计算 usage（按配置）；若 `evicting && usage <= lw` → `evicting=false`；若 `!evicting && usage > hw` → `evicting=true`；若 evicting：`need = (usage - lw)*total_quota - tomb_phys_bytes - trash_pending_phys`；若 `need>0` 且 `leaf_index` 非空：在短写锁内按序 pop 叶子并 tombstone，父入堆，累计 `batch_removes`、`freed`，达到 `need` 或单 tick budget（默认 2000 keys/10ms，可配）后释放，`append_delta_batch(vec![], batch_removes)` 只调用一次；所有墓碑在下一 tick 才进入 due（正常宽限）；若 usage 不随多轮删除下降（记录 `usage_drop_stall` 计数）→ 停止淘汰、告警（防 R2-31 错桶/异常）。
   - `tombstone` 本身只更新状态/索引并收集 remove，不单独 append_delta；其他路径（publish insert、claim、report 不走 delta）使用 `append_delta_batch`。
   - `purge` 不追加 delta：已由 tombstone 的 remove 下发；若对象在 Tomb 但引擎因重启/快照没有 remove，快照 v2 不含它，安全。
   - `delta()`：只遍历 log 中 `seq > since` 合并为 adds/removes（容量按条数/时间受限）；大量 remove 可合并成单条 Delta；返回 `{seq, gen, adds, removes}`；若 `since < oldest-1` 或 `since > st.seq`/gen 不符→410 `{oldest_seq, gen}`（引擎重拉快照）。每次 `append_delta_batch` 一条；GC 一轮一条（批量）。
   - claims/frontier/instances 清扫：`claim_exp_index` 弹出到期 claim；`report` 不 retain 全表；frontier 按 `frontier_exp_index` 清理；instances 保留 300s TTL 清扫（已有，移出写锁长操作）；`expire` 操作在 GC tick/定时任务 O(过期数)。
4. **快照 v2 二进制格式（建议固定）**：
   ```text
   magic: [u8;8] = "KVS3SN02"
   version: u16 = 2 (LE)
   header_len: u32 (from offset after header_len to payload end)
   seq: u64
   keys: u64                  // key count for metrics
   seed: u64
   segment_length: u32
   fp_count: u32              // 3*segment_length+8
   built_at_ms: u64
   ns_len: u16, ns bytes
   gen_len: u16, gen bytes
   bucket_len: u16, bucket bytes
   payload: fp_count * u16 LE fingerprints;
   footer: crc32c of header+payload (u32) optional/mandatory
   ```
   - `SnapshotV2` wire body is raw binary; `Content-Length` exact; engine `HttpClient::read_binary(max=64MiB)` reads a Vec once then decodes `fingerprints` directly into `Vec<u16>`（`u16::from_le_bytes` loop，一次性分配）；不经过 `String`/base64/JSON。kvcat 响应 `Bytes` 直接发送。旧 `Snapshot` JSON 仅 `?format=json`/过渡解析。
   - 快照构建：从 immutably cloned `objs` 收集 Present keys 原始字节（`Kid` 的 36B 表示），不需要排序；Fuse16 非 2 幂段长；构建期间可被新请求返回旧 `latest`（seq 较旧）但 delta 可追平；若 delta log 已无法覆盖 `latest.seq`，`/snapshot` 等待/触发后台构建新快照（不持锁）；S3 snap-latest.bin 与 cache 同步写入。
5. **GC/持久化锁策略**：`namespaces` 用 `RwLock<HashMap<ns, Arc<RwLock<NsState>>>>`（按 ns 分锁；全局操作按 ns 逐个短暂锁，避免跨 ns 全局锁）；`ensure_ns` 读锁快路径，写操作才创建；快照/持久化用 `NsState` 的 `im` 快照 clone O(1) 在锁外序列化；长任务（构建 Fuse16、序列化、zstd、复核）在 `spawn_blocking` 或独立任务；`report`/`claim` 按 ns 锁，避免覆盖其他模型。

### 3.D（编号说明：快照与 CONTROL 归入上节 3.C；本节为 fenced 与 epoch 的完整状态机）

### 3.E fenced 两阶段提交、epoch 分区与权重代际

1. **元数据键**：见 WP4/3.C；所有 kvcat/engine/文档/脚本共用 `meta_prefix(bucket)`；IAM 资源 `kvcat-meta/*` 覆盖。
2. **epoch 文档**：`{"version":1,"bucket":"kv-x","model_fp":null,"generation":"<uuid>","epoch":N,"updated_at":<unix_ms>,"descriptor_max":N}`；`generation` 在首次初始化/接管时生成，之后保持；epoch 文件 200 必须包含 `bucket/gen`，不匹配拒绝启动；404 初始化时 `epoch=max(descriptor.weights_epoch fenced:N)` 写文档（若并发两个 kvcat 共用 bucket，owner 锁/条件写保证唯一）。
3. **两阶段切换状态**：
   ```
   enum FenceState {
     Idle,                  // static/fenced 已完成当前 epoch
     WaitingForDrain { target: Version },
     Switching { target: Version, new_ns: NsInfo, started: Instant, attempt: u32 },
   }
   ```
   - `Version = (epoch:u64, generation:String)`；
   - 心跳观察 `observed_version`；if `target > local_version` → 若 `drained_for == Some(target)`（drain 发生在观察到 target 之后，或显式 confirm）进入 `Switching`，否则 `WaitingForDrain` 且 `fenced=true`；
   - `fence()` 设置 `drained_for=Some(observed_version)`、`fenced=true`、`drain_counter+=1`；注意若 `observed_version == local_version`（无关 drain）不满足未来更高 target，必须等观察到 target 后再次 drain（或显式 `fence_for_epoch(target)` 由权重加载器调用）；
   - `Switching` 内：计算新 ns（临时 `NsInfo`，不覆盖 live）、`register_descriptor`（新 ns；fenced 模式 register 不可用不走 S3；但快照允许 S3 同 ns 回退；两者都用按类型超时，失败保留 Switching 并退避 200ms→5s，导出 `switch_pending=1`/`switch_last_error`/`switch_attempts`，不修改 local_epoch/ns/presence）；全部成功后检查 `drain_counter`/`draining` 是否变化：若切换期间有新的 drain，保持 fenced 并进入 WaitingForDrain(target? 已应用则应用但保持 fenced 等待显式 confirm？简化：应用新 ns 但保持 fenced，重置 drained_for 为当前 observed 供下次确认)；否则原子提交：`ns = new_ns`、`local_version=target`、`presence = Presence::from_snapshot(new_snap)`、清 frontier/report/absent/pending，`fenced=false`、`drained_for=None`、state=Idle；记录日志/指标 `epoch_switches_total`。
   - 失败/回滚：Switching 只保留临时结果；错误不影响旧 ns（但此期间 fenced=true 使读全 MISS、写停），恢复后继续；不把 local_version 提前写入；下一次心跳若 epoch 变小/相等且 Switching 中继续重试或等待。
   - `initial_init`：fenced 配置从 `fenced=true` 开始，取 `kvcat.epoch()`（需 generation；失败重试，不 ready 不 S3 回退）；计算 `new_ns=fenced:<epoch>:<gen>`；`fetch_snapshot(new_ns, allow_s3_fallback=true)`（此时已取得 epoch）校验 ns/gen/bucket；`register_descriptor`；成功设置 `ns/local_version/ready=true`，但仅在 init 期间没有 drain（`drain_counter == start_counter` 且 `!drained_for.is_some()?`）时 `fenced=false`；若期间有 drain，保持 `fenced=true` 并记录 `drained_for=observed_version` 等待显式确认/新 epoch；`background_init` 退避重试，close 中止。
   - 显式接口：`Engine.fence_for_epoch(epoch, generation)` 或 Python `RustFSKVTier.notify_weights_loaded()`（读取当前 observed version 设置 `drained_for=observed_version`，需在权重加载完成且实例已 drain 后调用）；运维脚本/文档给出滚动顺序：`bump → 实例完成底层权重更新并 drain → notify_weights_loaded（或再次 drain）→ 切换`；RL 原地更新可配置编排器步骤。
   - 读/写防护：`is_read_ready`/`is_write_ready` 检查 `fenced`（fenced=true 时全 MISS/丢写）；`current_ns_id` 原子更新（RwLock 与 presence 同提交临界区）；`stats_map` 的 `fenced` 包含 miss_only；`config_info` 调 `current_ns_id`。
4. **kvcat 侧**：`epoch` 读取/写入都走 `s3_timeout_ms` 与重试；`/v1/epoch` 响应 `{epoch, generation}`；`heartbeat` 带 `generation`：不匹配返回 `epoch_ok=false` 并返回当前 generation；`register` 校验 bucket/descriptor；`retire` 标 `retired_at_ms` 供 ns 回收；`admin/instances` 返回 id/ns/epoch/generation/last_heartbeat/grants。

### 3.F 写令牌、L3/L5、FAIL_SKIPPED 与背压

1. **结果码**：`FAIL_OK=0, FAIL_NOT_FOUND=1, FAIL_CORRUPT=2, FAIL_TRANSIENT=3, FAIL_CANCELLED=4, FAIL_LOCAL=5, FAIL_CONFIG=6, FAIL_SKIPPED=7`。Python `success = not any(f in (TRANSIENT, CONFIG, CORRUPT) for f in failures)`；`FAIL_SKIPPED` 不计层失败、不计 transfer bytes、不影响 `backpressure.on_store_failed`；`FAIL_CANCELLED` 在 drain/shutdown 路径也不计层失败（vLLM 关闭/重置时不应触发背压告警；需在 Python 区分 `draining` 标志）；`FAIL_LOCAL/NOT_FOUND` 属于 cache miss 非层失败。
2. **模板背压**：`backpressure` 配置对象保留 `high_water_s`/`low_water_s`，`failure_threshold` 改为可选/省略；默认 `high_water_s=0.05`、`low_water_s=0.025`（约 vLLM NETWORK 默认）；文档说明以本地/真实基准的逐作业 p50 s/MiB 的 4 倍标定覆盖；若运维显式设置 `failure_threshold` 允许保留（用于显式 opt-in），但层失败只来自真正层错误。
3. **令牌/作业语义**：
   - `write_policy.max_pending_bytes` 仍限制全局 inflight 写字节（`submit_put` 预留 `n*row_bytes`，`Completion`/RAII 扣减）；`write_burst_bytes` 是新容量（默认 4 GiB 或 `max(static_rate*4, 4GiB)`），令牌桶可透支至 `-write_burst_bytes`？实现：容量 `C = max(write_burst_bytes, row_bytes*max_job_keys?)`；初始 tokens=C；`try_take(bytes)` 若 `tokens >= -overdraft`（默认 `overdraft=0`? 需允许作业级：作业开始时若整作业字节 >tokens 但 `tokens + overdraft >= bytes` 则一次扣减；建议 `C` 本身就是作业突发（4GiB 足够 128×20MiB=2.7GiB），无需负值；`C` 可由配置调大）；refill 持久化速率；低于剩余计时 `put_timeout` 仍可持续。
   - `policies.plan`：删除逐键 `try_take_write_bytes`；L5 检查 `inflight_write_bytes + job_bytes <= max_pending_bytes`（engine 再检查并发安全；Python 预检查避免提交后丢弃）；L3 缺父 → `return Plan()`（仅当前作业，记录指标）；不修改 `store_frontier_ok`；`reserved` 仅本次 plan 内（`maybe_present_for_write` + pending_writes 覆盖跨作业）；`prefix_closed=false` 时允许无父写入（配置真生效）。
   - engine `submit_put`：立即 `add_pending_write`；`run_put_job` 在每键 PUT 前从预算令牌桶按 `row_bytes` 取令牌；若不足，等待 `Notify` 直到 `refill` 后重试（受 job deadline 与 `is_write_ready`）；令牌不足时不判失败直到 deadline；到期未发键 `FAIL_CANCELLED`；`pending_writes` 在完成/取消时移除；`put_timeout` 从 submit 时间起算，排队过久快速 `FAIL_CANCELLED`/`FAIL_SKIPPED`（成功语义按是否层失败）。
   - 若 `max_pending_bytes` 拒绝作业：整作业 `FAIL_SKIPPED`（无层失败、无字节），日志/指标；下一作业因缺父只被 L3 拒绝当前，不闭锁；同一前缀新请求重试可继续；文档明确 L5 目标“作业完整通过”，不再有逐键截断。
4. **发布/释放**：Completion 在写入结果确定后立即 push；publish/release 后台队列有界、分块、退避；kvcat 不阻塞 PUT 完成；drain 等待 active jobs 完成但不等 publish（gauge/日志）；close 前尝试 flush 短超时后退出；`pending_publishes` 丢弃时计数器+reconcile 保底；engine 本地 `own_writes` 已有，publish 后 delta 最终到达会同步其他实例。

### 3.G 测试与基准命令（具体可执行项）

- Python 门禁：`python -m pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100`；`pytest tests/contract tests/engine tests/e2e tests/mocks3`；新增 `pytest -m real_vllm tests/contract/test_contract_real_vllm.py`（真实 0.35 环境）。
- Rust：`cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test --workspace`；新增 bench `cargo run --release --bin kvs3-bench -- ...`。
- 真实组件：`tests/env/tier3_real.sh --endpoint ... --bucket ... --meta-bucket ...`（环境变量/凭据文件，不写死内网信息到公开仓库）。
- 通过标准见 §4。

---

## 4. 测试矩阵与真实机步骤/通过标准

### 4.1 测试矩阵（本地可执行）

| 类别 | 必须覆盖场景（对应项） | 测试位置/命令 | 通过标准 |
|---|---|---|---|
| Rust 单元 | `get_into` 头先校验/流式 xxh3/短包/截断/大 CL/关闭连接/池；Delete XML 两种顺序；slot lease；错误分类 C-1/C-2/R2-25；keepalive/年龄/池上限（ZC-1..5、R2-09/25、C-6、C-2、EF-14） | `cargo test -p kvs3-common` / `-p kvs3-engine` | 全绿；关键错误分支有独立 case；无 `Vec::with_capacity(expected.min(1<<30))` 新路径 |
| Rust 调度/预算 | 4×128K+32K 调度、对象级并发、队列过期、首个失败停止、Q_max 下限/唤醒、读需求分配、γ 比例、Presence TTL/上限、Completion 唯一/RAII（EF-2/3/4/5、R2-18/19/22/35、ST-1） | `cargo test -p kvs3-engine` + mocks3 延迟故障 | 断言 32K 完成时间/队列过期计数；budget 不死锁；无重复/丢失 completion |
| Rust 写/熔断 | FAIL_SKIPPED 映射、claim 释放全路径、令牌容量/透支/不截断、L3 不闭锁、写不就绪快失败、publish 异步分块、breaker 直方图/p99/最小样本/探针（EF-6/10/12、R2-08/11/33/37、C-8） | `cargo test -p kvs3-engine`；契约 Python | 全部单测；高吞吐 breaker CPU/锁用例 |
| Rust kvcat | GC 索引 vs 参考实现、锁存 lw、父入堆、单 delta、purge 无 delta、trash 延迟、delta 容量/时间、状态加载错误拒绝启动/不覆盖、meta 分区/owner/gen、epoch 条件/单调、快照 v2 roundtrip/后台构建、claims/frontier 过期、ns 回收、配额/DWPD（R2-04/07/20/21/27/29/30/32/34、EF-8/9、ST-2、C-11） | `cargo test -p kvs3-kvcat` + mocks3 | 全绿；模拟 5M 对象脚本输出锁 p99<10ms |
| Python unit 100% | 配置新键/拒绝、policies L3/L5 新语义、namespace 字段/ns_id、request_state signed hints、gateway tokenizer/sign、metrics 新 gauge、compat main/finished_at、connector 导入/探测键、warmup、vllm_tier memoryview（R2-15/16/22、I-1/2/4/5/6/11、C-14/17、SE-2） | `pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100` | 100% 行+分支；无 pragma 滥用；mock 对齐检查通过 |
| Contract/engine/e2e | mocks3 IAM（缺失 403/404、策略授权、独立验签、Delete Error、SlowDownRead、大 CL/截断/挂起）、kvcat token 强制/admin 分离、真实 memoryview primary view、A/B 双实例、drain/close、fenced 切换失败、GC mock_usage、mkvcat 重启加载（TS-1/2/3、R2-10/11/12/13/33） | `pytest tests/contract tests/engine tests/e2e tests/mocks3` | 全绿；旧版本可复现新测试失败 |
| 真实 vLLM 契约（CPU-only/GPU） | 真实 vllm==0.35.0 `TieringOffloadingSpec/SecondaryTierFactory/manager.reset_cache`、memoryview、`config_info_keys`、stats 导出、L5/L3 跨作业、并发前缀、熔断恢复、kvcat 重启（TS-1/2） | `pytest -m real_vllm tests/contract/test_contract_real_vllm.py` | 全绿；真实对象类型断言（`isinstance(view, memoryview)`/shape/release） |
| 本地基准 | GET 旧新对比、4/8/32 并发、PUT 零拷贝、FFI/LOOKUP、二进制快照、GC 索引（ZC-1..7、EF-3/10/11、EF-8/9） | `benches/run_r3.sh` / `cargo run --release --bin kvs3-bench` | 达 §4.3 数值门槛；输出 JSON |

### 4.2 真实组件门禁（本地 RustFS 1.1.0 + mocks3 IAM + 真实 vLLM）

```bash
# 在具备 Docker 的开发机/CI runner（Docker 已安装）：
tests/env/tier3_real.sh local \
  --rustfs-image <rustfs-1.1.0-image@sha256> \
  --vllm-wheel /path/vllm-0.35.0-cp312-*.whl \
  --bucket-prefix kv-r3-ci --meta-prefix kvcat-meta-r3-ci
```
必须执行：
1. 用 `deploy/iam/render_policies.py` 生成实例/kvcat 策略，创建最小权限账号；`bucket-init.sh` 在 1.1.0 上成功并回读 durability/etag；创建 `kvcat` 用 kvcat 账号启动（无 admin 权限但具备 `kvcat-meta/*` 所需权限）。
2. 缺失对象 `head/get` 返回 404（非 403）；无权限操作返回 403 且引擎不墓碑；admin token/data token 矩阵（data 调 admin 401，缺 admin token config 启动失败，未知配置键失败）。
3. 用真实 vLLM 0.35.0 CPU/GPU 通过 `TieringOffloadingManager` 驱动双实例；验证 memoryview primary view、`config_info`、四个指标、drain/close、L5→L3 跨作业、并发前缀 `success=True`、故障注入不误删。
4. mocks3 单独矩阵：加载策略文件、独立验签拒绝错误 SigV4/时钟偏差、DeleteObjects Error 顺序、SlowDownRead、挂起/截断/超大 CL、usage mock。
5. 通过标准：脚本退出 0，输出每项 R3 问题编号结果；任一失败停止。

### 4.3 本地/loopback 基准与通过标准（替代 SSH 中继限速）

> 真实 A/B 到 host245 经 SSH 用户态中继实测约 5–8 MiB/s（`dev-docs/rustfs-host245.md`），不能用于吞吐验收，只用于功能/正确性/可观测指标；性能结论用本地 loopback S3 测试服务器 + 真实 RustFS 直连（本机 alex 到 172.16.29.245 约 7 ms 但 VPN 路径带宽约 6 MiB/s；如可达直连则记录）与本地容器 RustFS 1.1.0。

**基准 1：GET zero-copy（`benches/r3_get`）**
- 环境：16 vCPU 以上，20 MiB 对象 4000 个，loopback HTTP server（固定预分配 body，支持多连接），engine `io.threads=10, max_inflight_reads=32`，分别跑 4/8/32 在途对象与 4 作业。
- 采集：吞吐 GB/s、对象/s、kvs3-io 线程 CPU（`pidstat -t`）、`perf stat -e page-faults`、`perf record` 中 memcpy/xxh3 占比、RSS 峰值；旧 `get_legacy` 仅 bench 对照。
- 通过：
  - 生产路径 `get_into_total{mode="slot"} > 0` 且 `get_into_fallback==0`；
  - 每 20 MiB 对象用户态 CPU（不含内核 recv 拷贝）≤1.5 ms（目标 ~1.05 ms）；相对旧路径（buffer+verify+copy）下降 ≥4×；
  - 无 20 MiB 用户态 memcpy（perf/代码计数），RSS 不随请求数线性增长（旧路径每对象 20 MiB 缓冲消失）；
  - 32 在途无 4 作业上限：4 作业并发吞吐不再被 `K_WAY` 锁步限制（loopback 吞吐/CPU 达本机上限；记录本机 loopback 上限值）；
  - `verify_fail=0`，所有对象 xxh3 正确（对随机子集独立校验）。

**基准 2：PUT ZC-5**
- 槽位→loopback PUT 20 MiB，确认无 `to_vec`/整行拷贝（perf/代码路径）；吞吐/CPU 与改造前持平或更好；`put_sent_bytes_total` 与槽位发送次数一致；重试不复制。

**基准 3：LOOKUP/提交（Python + engine）**
- 2048 键：`lookup` 单请求首轮、`admit`、`plan`、`submit_get/submit_put`；对比基线每键 FFI 次数/分配/JSON 时间。
- 通过：lookup 每键 ≤1 次 FFI（`lookup_probe`），admit/plan 单次批处理；2048 键 admit+plan 总耗时 ≤基线 50%（目标 ≤2 ms）；无 `Vec<Vec<u8>>`/每键 hex 分配（perf/代码检查）。

**基准 4：CONTROL 快照/GC**
- 1M/5M 键 mocks3/memory-store：后台构建快照时间、`/snapshot` 返回 p99（不随 seq 变化触发同步重建）、引擎二进制解码时间和内存分配次数；对比旧 JSON/base64。
- 通过：`/snapshot` 响应不等待构建（latest 可用时 p99 为传输时间）；引擎加载拷贝次数 1（`Vec<u16>` 一次），内存读写量下降 ≥4×；GC 模拟 1M 对象单 tick 持锁 p99<10 ms、LRU 参考一致、单 tick 单 delta、无 410。

**基准 5：breaker/指标**
- 600 GET/s 模拟记录：perf CPU 占比 <1%，read_ready 无锁等待；新增 gauge 导出。

### 4.4 真实机 A/B（vm-000000000006m/q，192.168.189.21/105）验证步骤

> 约束：仔细使用 host245 1.0.7 真实 RustFS（172.16.29.245:9000；凭据见 `dev-docs/rustfs-host245.md`，不要写入公开配置/日志）；A/B 无直连路由，经本机 `/tmp/opencode/relay*.pid` + 远端 `relay_agent.py` 127.0.0.1:19200 中继（约 5–8 MiB/s，已修复 `settimeout(None)`）。现有 A/B vLLM、A kvcat、两条 relay 在跑（kv-kvs3-bench4）；**不得修改该桶/配置**，全部新测试使用新桶/新 meta prefix/新端口/独立进程。

**步骤 0：准备与兼容适配（host245 1.0.7）**
1. 记录当前运行状态与备份：A/B `/opt/kvs3/env/*`、`/opt/kvs3/start_*`、relay pid；保存 `docs` 当前配置；确认 A/B 可用磁盘/内存、`/dev/shm` 足够；记录 git 版本/构建 ID。
2. 构建并验证产物：`cargo fmt/clippy/test`、maturin wheel、kvcat/mocks3 release（`x86-64-v3` 检查 A/B CPU 支持：`lscpu | grep -o avx2`），上传到 A/B `/opt/kvs3/r3/`；先不替换现有运行文件。
3. 准备新桶（host245 admin 凭据）：
   - 新建独立桶：`kv-r3-e2e-a`（或 `kv-r3-fenced`、`kv-r3-gc`）、`kvcat-meta-r3`；用修改后的 `bucket-init.sh` 适配 1.0.7：先 `create-bucket`；探测 admin durability/etag 接口不可用→兼容模式显式跳过并记录（1.0.7 无 lockless，确保 `RUSTFS_LOCKLESS_CACHE_BUCKETS` 未开启；不依赖 1.1.0 专属特性），仍校验桶/lifecycle 创建；不创建 30 天过期规则；
   - 若 host245 1.0.7 无 IAM policy admin API：用本地 RustFS 1.1.0 容器完成最小权限 IAM 门禁（§4.2），在 host245 侧用 admin 凭据+独立桶做功能验证并记录“1.0.7 不支持最小权限账号管理，生产需 1.1.0”的限制；若支持则创建实例/kvcat 最小权限账号并按 §4.2 断言。
4. 配置新 kvcat 进程（A 或 B 上的隔离端口，例如 A 上 `0.0.0.0:17071`，单独 config `/opt/kvs3/r3/kvcat.toml`）：`s3_bucket=kv-r3-*`、`kvcat_meta_bucket=kvcat-meta-r3`、`usage_source=accounted`（或按新 quota 配置）、`write_meter_source=mock/smart_log` 按环境、`listen=0.0.0.0:17071`、`auth_token_file`/`admin_token_file` 0600、admin/data 不同；s3_endpoint 指向 relay 127.0.0.1:19200；先停止/不影响现有 kvcat 17070；启动并验证 `/v1/healthz`、启动日志加载状态、meta epoch 键 `kvcat-meta-r3/_epoch/kv-r3-*.json`。

**步骤 1：A/B 真实 vLLM 冷读与零拷贝路径正确性**
1. 配置 A/B 新隔离 vLLM 实例（或临时停旧实例后切换配置并保留备份；启动脚本指向新桶/新 kvcat 17071/新 vLLM 端口如 8101/8102），模型 Qwen3.5-35B（或现有模型），模板按旧配置复制仅改 endpoint/bucket/catalog_url/token/meta bucket/`weights_epoch=static`；`read_policy` 用适合中继的临时覆盖（floor/cap/ttft budget 放宽，记录不是生产值）；`min_store_prompt_tokens` 等按测试请求。
2. 固定 prompt P1/P2（覆盖多个 chunk，贪心 seed/temperature 0）：A 请求记录 baseline，A 完成 store 后等待 delta/对象出现（kvcat 对象数/RustFS LIST），B 冷读（B 重启后再冷读）；检查 A/B 输出逐 token 一致；`verify_fail=0`、`tombstones=0`、`get_into_total` 槽位计数>0、`get_into_fallback=0`、`promotion success=1`、`read_bytes` 正确。
3. 真实 vLLM 对象类型回归：启动日志确认 `memoryview` primary view、shape 行数正确、`start_background_init` 执行、`config_info`/`ns_id` 与 `engine.current_ns_id()` 一致、真实 stats 四个 gauge（`breaker_write_state/fenced/miss_only/ready`）出现在 `/metrics`；`shutdown` 后无 `BufferError`/release 错误。
4. 每次检查后清理隔离桶测试对象（或记录保留供复测）。

**步骤 2：GET 零拷贝/故障不误删/损坏复核**
1. 正常路径指标确认后，注入故障（通过 relay 停止/重启、mocks3 不可用不适用真实；在 host245 侧用测试小工具控制对象/桶或使用 kvcat 隔离桶）：
   - 断 B 侧中继/挂起：GET 超时/截断 → B 输出仍正确（重算）、`verify_fail` 不增加墓碑、kvcat `tombstones`/`delete_objects_total` 不增；恢复后新前缀冷读成功；
   - 篡改一个对象 body 保留 `x-amz-meta-*` 头（用 admin 凭据覆盖）：B 读到后 `verify_fail=xxh3=1`、partial_keys、promotion failure、kvcat `verify_confirmed_total` 增、tombstones=1（旧对象被确认后墓碑），输出仍与 A 一致；篡改头部/长度/删除对象制造 404/403：确认不误删有效键（对不存在对象 GET 404 NoSuchKey 路径由隔离权限测试覆盖）；
   - 放置异常 Content-Length 大对象（小工具写对象带伪造头或仅有 CL 的响应需 mocks3 本地测试覆盖；真实 host245 可用超大实际对象测试 RSS 上限）→ 验证 `get_into` 头校验不读 body、RSS 不暴涨；
   - kvcat 停机/重启（隔离 kvcat）：B/A 读降级、重启 kvcat 后按 meta 恢复/对账；验证不触发 410 风暴（后台快照/单 delta）；期间写入不产生误删。
2. 通过标准：所有故障场景 `tombstones` 只对真实 content-verified corrupt 增加；有效键不删除；恢复后冷读与 baseline 一致；RSS/CPU 可观测记录。

**步骤 3：鉴权/IAM/配置**
1. 隔离 kvcat 上跑 §4.2 鉴权矩阵：无/错 token 401；data token 调 `/v1/admin/epoch/bump`、`retire`、`flags` 拒绝；缺/错 `admin_token_file`、未知配置键启动失败；token 文件权限 0644 被拒绝；insecure 只在 loopback 测试。
2. 最小权限 IAM：本地 RustFS 1.1.0 容器按 §4.2 完整通过；host245 若可创建 IAM 账号则同样验证（缺失对象 404、无权限 403、不误删）；否则明确记录 host245 1.0.7 功能验证使用 admin 凭据、最小权限结论来自 1.1.0 门禁，绝不把 admin 凭据验证写成最小权限通过。
3. 通过标准：所有矩阵结果写入验收表；生产模板 IAM 不再出现 `kv-*` 通配/条件 ListBucket/缺 epoch 键。

**步骤 4：fenced 验证（隔离配置/隔离桶）**
1. 新建独立桶 `kv-r3-fenced` + meta prefix（或独立 meta 桶），kvcat 隔离端口/config `weights_epoch=fenced`（引擎/Python 新代码）；启动实例 A（单实例，隔离端口/vLLM 配置，避免影响现有服务）。
2. 流程：A 冷读前缀 P1，确认写入 `fenced:0:<gen>` ns；bump（admin token）→ 等心跳，A 未 drain 时保持 fenced/MISS；A 执行 drain（reset_cache/sleep 或测试脚本调用 `reset_cache`）后确认切换成功新 ns；验证 `config_info`/对象路径/epoch 文件 `kvcat-meta-r3/_epoch/kv-r3-fenced.json` 单调、`generation` 固定；重启 kvcat → epoch/generation 不归零、旧 ns 不复用；kill kvcat 期间 bump/重启 → 实例不 ready/不错误加载，恢复后重试成功；在切换中注入 kvcat 503/慢快照（可重启 relay/kvcat）→ 实例保持 fenced 重试并最终成功（记录 `switch_pending`；不发新 ns 的读）；无关 sleep/reset 后 bump（不换权重）→ 未在 bump 后 drain 的实例**不**切换（R2-28），显式 `notify_weights_loaded`/再 drain 后才切换；重启实例启动在 fenced 模式直接从 kvcat 取 epoch/gen，不先读无编号 ns；`stats`/`config_info` ns 一致。
3. 通过标准：无一次旧权重实例加载新 ns 或新权重实例读旧 ns；所有失败可重试不卡死；epoch 文件唯一分区且单调；单测/真实日志均可证。

**步骤 5：GC 验证（mock_usage 或隔离 kvcat）**
1. 本地 mocks3/tier1：`usage_source=mock`，灌入链式对象并多次 `mock_usage` 触发，验证：命中 LRU 参考、锁存到 lw、单 tick 单 delta、父入堆、purge 不追加、trash 延迟、只删本桶、100 万模拟；`/snapshot` 不阻塞。
2. 真实隔离 kvcat（host245 `kv-r3-gc`）：配置小 `bucket_quota_bytes`（或 `usage_source=accounted`/管理测试覆盖）灌入小对象（通过引擎 PUT/测试脚本），触发 GC 删除；验证 `delete_objects_total` 与桶实际对象减少、不删除其他桶/模型对象、RustFS 1.0.7 删除行为（trash/延迟）下多轮不误删；错桶实例注册被拒（R2-31）；`kvcat-meta` 目录被正确回收（R2-34）。
3. 通过标准：对象计数/物理字节匹配；无墓碑有效对象误删；无 410 风暴；kvcat 在 GC 时 claim/delta/heartbeat p99 达标（中继受限下仍不超时）；日志/指标记录。

**步骤 6：drain/close/真实组件回归**
1. A/B 上在途读/写作业时调用 vLLM `reset_cache`/sleep/reset_connector 与进程 shutdown：`drain` 返回时全部 completion 可 poll；在途槽位不被释放/复用时使用；`close` 等待后在途完成无访存错误；重复 close 幂等；有积压 PUT + 存储挂起时 pause/sleep 等待不超过 `put_timeout`+秒级（R2-37）；**真实 vLLM 对象类型**：启动、运行、shutdown 全程使用真实 memoryview primary view，无 AttributeError/BufferError，`v.release()` 正确；真实 vLLM 0.35 契约测试（WP10）在 A/B 上跑一遍。
2. 把本步骤所有指标/输出保存 `benches/results/real-*.json` 与日志摘要。

**真实机通过标准汇总**
- A/B 冷读输出逐 token 一致，`verify_fail=0`，有效对象 tombstone=0；故障注入仅真实 corrupt 被确认墓碑；
- `get_into` 已启用（fallback=0）、memoryview 回归通过、drain/close 无挂死/越界；
- 鉴权矩阵全通过；最小权限 IAM 通过（host245 不支持时以本地 1.1.0 真实组件门禁为准并记录 1.0.7 限制，不得降格）；
- fenced 隔离测试所有断言通过（不得用生产桶/375 运行配置）；
- GC 隔离/mock 测试无过度淘汰/无 410；性能吞吐以 §4.3 loopback 基准确认，真实机记录 5–8 MiB/s 链路限制与可观测指标。

---

## 5. 提交与推送策略

1. **分支与基线**：从 `32b6a4e` 创建分支 `r3/zero-copy-remediation`（若远端有保护分支，用 fork 或 PR 分支）；不直接在 `main` 上提交，不重写已有历史。先 `git status` 确认未跟踪的 `dev-docs/review*` 不进代码提交或按团队策略提交文档。
2. **提交原子化**：按 WP 拆分可构建提交，每个提交必须通过其相关门禁；建议序列：
   1. `chore(ci): add real CI gate, build id, remove stale .so handling`（WP0）
   2. `fix(deploy): IAM least privilege, token enforcement, bucket-init and config/migration`（WP1）
   3. `fix(kvcat): bounded S3 transport, state load retry, graceful shutdown`（WP2）
   4. `refactor(kvcat): incremental GC indexes, indexed state and quota/DWPD`（WP3 前半）
   5. `feat(kvcat): binary snapshot v2 with background build and single-delta GC`（WP3 后半）
   6. `fix(fenced): partitioned epoch, generation, two-phase switch and drain ordering`（WP4）
   7. `perf(common/engine): get_into zero-copy streaming GET and bounded HTTP`（WP5）
   8. `perf(engine): object-level scheduler, budget/read share and bounded presence`（WP6）
   9. `fix(write): FAIL_SKIPPED, job write budget, claim/publish semantics and backpressure`（WP7）
   10. `perf(ffi/python): borrowed-key FFI, batch probes, metrics and O(1) breaker`（WP8）
   11. `fix(integration): vLLM main/0.35 attributes, connector, warmup, gateway/security hardening`（WP9）
   12. `test: real vLLM/RustFS contract gates, aligned mock_vllm/mocks3`（WP10）
   13. `bench: loopback/real observability and R3 acceptance matrix`（WP11/12）
   14. `docs: R3 remediation record, migration and operator docs`（WP12）
   - 每个提交仅包含对应改动与测试；若某 WP 过大，按“接口/实现/测试”拆为 2–3 个仍各自通过的提交。
3. **门禁前置**：提交前本地执行 `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test --workspace && python -m pytest tests/unit --cov=kvs3 --cov-branch --cov-fail-under=100 && pytest tests/contract tests/engine tests/e2e tests/mocks3`；真实组件门禁结果作为 PR 必填检查记录（CI/机器人）。
4. **推送**：先 `git remote -v` 确认远端；推送 feature 分支（`git push -u origin r3/zero-copy-remediation`），创建 PR 摘要附 §1.2/1.3 映射表、测试/真实机结果、迁移与回滚；不强制推送、不覆盖他人分支。若当前仓库是本地无远端，保留提交历史并输出 `git bundle`/patch 与推送命令，等待凭据/远端配置，不伪造推送成功。
5. **发布产物**：合并后打标签前重新构建 wheel/镜像，校验 build ID/哈希/无 `.so` 跟踪；发布说明列出不兼容变更（meta 分区、ns 字段、FAIL_SKIPPED 需引擎/Python/模板同版本、fenced 生产需 1.1.0 或单写者、HTTP 仅明文）。不把凭据/内网地址写入提交。

---

## 6. 工作量、风险与执行排序

> 工作量为估算人日（1 人熟悉代码后）；并行时关键路径为 WP0→WP4/WP5→WP6/WP7→WP10/真实机。

| WP | 内容 | 估算 | 风险 | 依赖 | 排序 |
|---|---|---:|---|---|---|
| WP0 | CI/构建/构建ID/基准骨架 | 1.5 | 中：CI 环境/真实 vllm 依赖 | 无 | 1 |
| WP1 | IAM/token/bucket-init/配置/迁移/文档 | 4 | 中高：IAM 1.0.7 差异、文档面大 | WP0 | 2 |
| WP2 | kvcat S3 超时/keepalive/加载/停机/对账 | 3 | 中：超时参数与 1.0.7 行为 | WP0 | 3 |
| WP3 | GC 索引/单 delta/二进制快照/状态规模/DWPD | 7 | 高：数据结构与并发、快照一致性、规模基准 | WP2、WP4 接口 | 4（可与 WP4 并行） |
| WP4 | fenced/epoch/meta 隔离/代际两阶段/启动 | 5.5 | 高：状态机正确性、1.0.7 条件写限制 | WP1、WP2、WP3 格式 | 5（最高正确性风险） |
| WP5 | get_into 零拷贝/流式 xxh3/HTTP 上限/keepalive/MAC | 4 | 中高：unsafe 槽位生命周期、性能达标 | WP2、WP0 | 6（可与 WP4 并行，先做 common 单测） |
| WP6 | 对象级调度/预算/EF-5/γ/Presence | 5.5 | 高：并发取消/完成唯一性、调度回归 | WP5、WP3 Kid 域 | 7 |
| WP7 | FAIL_SKIPPED/写令牌/claim/publish/背压/pause | 4.5 | 高：与 vLLM 背压契约、异步 publish 一致性 | WP6、WP5、WP1 | 8 |
| WP8 | breaker O(1)/FFI 零拷贝/Python 热路径/指标 | 4.5 | 中高：PyO3 buffer/numpy 兼容、测试改造 | WP5、WP6、WP7 接口 | 9 |
| WP9 | vLLM main/属性/connector/warmup/安全/健壮性/清理 | 5 | 中高：真实 vLLM 属性/时钟、MAC 性能、网关兼容 | WP0、WP1、WP5、WP7 | 10 |
| WP10 | mock_vllm/mocks3 对齐、真实组件门禁、测试矩阵 | 6 | 高：真实组件环境、测试迁移工作量 | 各 WP、WP1 | 与 WP5–9 并行，最后收口 |
| WP11 | loopback 基准、真实可观测、验收数据 | 2.5 | 中：本机 loopback 上限/环境波动 | WP5–8 | 11 |
| WP12 | 文档/迁移/验收脚本/最终核验 | 2 | 低中：文档漂移 | 全部 | 12 |
| 合计 | | **约 53 人日**（可并行压缩关键路径约 30–35 天） | | | |

**风险最高/优先落地顺序**：
1. **WP4 fenced**（critical，错误推理无信号）与 **WP1 部署阻断**（R2-10/12/13/14）先合入，先解除“无法上线/错权重”风险。
2. **WP5 GET zero-copy + WP6 调度**（硬性要求 1），并用 WP11 基准尽早锁定收益；WP5 的 common 接口先做使 WP6/WP7 不被阻塞。
3. **WP3 GC/快照**（规模化与删除有效性核心），因数据结构重构大需尽早启动并配参考实现单测。
4. **WP10 真实组件门禁**与实现并行（先写能复现 R2-10/11/12/13/33 的失败测试），避免最后才发现契约差异；WP9 的 vLLM 兼容/安全紧随。
5. WP7/WP8 语义重构依赖 WP5/6 的 fail 码、Kid、预算/breaker 原子状态，接口先在 WP5/6 定义后并行测试。
6. 真实机验证在本地全绿并完成 WP10 后执行，严格使用隔离桶/端口/meta 分区，先在 host245 1.0.7 做兼容冒烟，再用本地 1.1.0 真实门禁完成最小权限与全部能力验收；任何真实机失败回滚到备份配置，不覆盖现有 `kv-kvs3-bench4` 与旧 e2e 桶。

**最终交付清单（Definition of Done）**：
- §1.2 的 37 项与 §1.3 的旧编号全部有代码/测试/验收行；
- §4.1 本地门禁全绿（含 100% 行+分支）；
- §4.2 真实组件门禁全绿；§4.4 真实机隔离验证报告全通过（含 1.0.7 兼容与限制记录）；
- §4.3 基准报告达门槛并留存原始数据；
- §5 提交历史可审计、无凭据/内网信息/二进制；§6 风险项全部有回归测试；
- `dev-docs/` 新增 R3 整改记录与验收矩阵，不再存在未覆盖的前次延后项。