# Operations runbook (RB-1 … RB-6)

## Doctor 与存储上限标定（EN-13）

排障第一步：在引擎机/存储机运行只读自检（不写业务键，仅可能在
`kv/_kvs3_probe/<inst16>` 留一个固定的 16 字节探针键；凭据只进内存且输出脱敏）。

~~~bash
# 退出码：0 无 FAIL，1 有 FAIL，70 自身异常，78 参数/配置无法解析
python3 scripts/kvs3_doctor.py --endpoint http://<rustfs>:9000 --bucket kv-<env> \
  --meta-bucket kvcat-meta --creds-file /etc/kvs3/creds.json \
  --kvcat-url http://<kvcat>:7070 --json --budget-s 60
# 存储机角色（L0 只读抽样、盘健康、RustFS 环境变量）：
python3 scripts/kvs3_doctor.py --role storage --json
~~~

检查项：`cfg`、`build`、`clock_skew`（>60s WARN，>300s FAIL）、`iam`、`creds` <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
（默认/错误凭据须 403）、`nic`（速率/MTU）、`numa`、`sysctl`、`shm`、`kernel`
（`MADV_POPULATE_WRITE`）、`cpu`（AVX2）、`permits`（get 合计 ≤56、put 合计 ≤28）、
`rdma_timeout`、`kvcat`（readyz/claim p99）、`conditional_write`、`read_latency`、
`read_throughput`。缺接口记 SKIP；单项异常不影响其余检查。设计中的长期入口
`kvs3 doctor` 目前对应此独立脚本，待 wheel CLI 接入后迁移。

存储上限五层（L0–L4）与归因规则、RustFS 配置 A/B（A1–A6）见
`proof/ceilings/README.md` 与 `deploy/rustfs/AB.md`。本仓库当前尚未运行 L0–L4
与 A/B 实测，`proof/ceilings/<env>/ceilings.json` 与 A/B 结论均标记为未运行， <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
不得引用为已测门槛。


See docs/install-deploy.md for installation/deployment/configuration and docs/config-reference.md for field-level rules.
The items below are operational failure modes and switches.

- RB-1 RustFS down or hung: breaker probe uses ListObjectsV2 on the bucket (prefix kv/, max-keys=1, 200=reachable); 5xx/timeout re-opens, 403 means IAM is missing unconditional s3:ListBucket on the bucket. Confirm breaker opened (MISS + writes skipped); use instance
  flags or local /run/kvs3/disable if needed; repair RustFS; watch the next ListObjectsV2 half-open probe close the breaker.
- Transport switch (HTTP/RDMA): set `rdma.mode = "http" | "get" | "rdma"` in the tier config or
  override per deployment with `KVS3_TRANSPORT_MODE=http|get|rdma` (aliases off/on/all); the env
  var wins and invalid values fail startup. `http` forces all data traffic over HTTP; `get`
  uses RDMA GET only; `rdma` enables RDMA GET + safe multipart RDMA PUT (automatic HTTP fallback
  on any decline/ignore/mismatch). To roll back a suspected RDMA/UCX/NIC issue immediately, set
  `KVS3_TRANSPORT_MODE=http` and restart; inspect `vllm:kv_offload_rustfs_rdma_*` metrics
  (`rdma_mode`, `rdma_get_*`, `rdma_put_*`, fallbacks/declines/uncertain/pending_releases).
- RB-2 Link saturation: lower read_policy.gamma or raise min_load_tokens;
  inspect kvcat shares/Jain index; plan NIC expansion. Note read_demand is now reported as
  io.link_bytes_per_s (not EMA-limited b_share) to avoid grant collapse.
- RB-3 Capacity: GC runs every 5 s; at EW (92%) writes stop, reads continue; retire old <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  namespaces via `POST /v1/admin/ns/{ns}/retire` with the admin token:
  `curl -fsS -X POST -H "Authorization: Bearer $(cat /etc/kvs3/kvcat-admin.token)" http://<kvcat-host>:7070/v1/admin/ns/{ns}/retire`.
  Large-namespace retire: a ~1M-object retire merges removals into one delta (~70MB JSON)
  that exceeds the engine's 64MiB response-body limit. kvcat now caps merged delta keys
  (`delta_resync_max_keys`, default 100000, 0 disables): `GET /v1/ns/{ns}/delta` returns
  410 too_far_behind before serializing huge deltas, and engines automatically reload the
  binary snapshot (3.2MB at 1M keys). Ensure the binary snapshot itself stays under 64MiB
  (limit reached around ~22M keys/ns); prefer retiring huge namespaces in batches. Note that
  retire still holds the namespace write lock while tombstoning all present keys and the
  GC purge backlog drains at `gc_max_purges_per_tick` per tick (default 2000/5s). <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
- High-QPS access reports: the engine buffers successful-GET access reports per second
  (cap 16,384) and exposes `vllm:kv_offload_rustfs_report_access_dropped` /
  `report_buf_access_len`. A nonzero drop counter means kvcat LRU/access tracking is missing
  hot keys; reduce per-instance GET rate, or plan the ring/packed-report follow-up.
- GC backlog / delete failures: kvcat exports `kvs3_kvcat_gc_due_backlog`,
  `kvs3_kvcat_gc_delete_batches_total`, `kvs3_kvcat_gc_delete_batch_errors_total`,
  `kvs3_kvcat_gc_delete_key_errors_total`, `kvs3_kvcat_gc_delete_errors_total`,
  `kvs3_kvcat_gc_purged_total`, `kvs3_kvcat_gc_poisoned_total` and
  `kvs3_kvcat_gc_delete_seconds_{count,sum}`. Failed deletes are retried with exponential
  backoff (5s..300s) without monopolizing the per-tick head; after 10 failures a key is <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  quarantined (counted in `gc_poisoned_total`, recovered by re-publish or kvcat restart).
  GC purge batches run concurrently (`gc_delete_concurrency` default 4, `gc_delete_batch_keys`
  default 500) outside the namespace write lock, and the GC loop shortens its wait to 500ms <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  while `gc_due_backlog`/`purged`/`delete_errors` are non-zero (idle cadence remains 5s). <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  Large `gc_due_backlog` with stable `gc_purged_total` indicates S3 delete throughput is the
  bottleneck: inspect batch latency/errors and consider the independent purge-worker follow-up.
- RB-4 Suspected bad KV: request-level kv_load_tiers: [], max_load_tokens: 0 or
  kvs3.class=never; run namespace canary; bump epoch / switch tenant_partition.
  `POST /v1/admin/epoch/bump` requires the admin Bearer token (same header as above).
- RB-5 Upgrade: vLLM upgrade changes vllm_minor → new ns_id; canary with fixed probe
  prompt before reusing old data. RustFS upgrade requires P0 benchmark gates and fresh MS-06 samples. <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
  Deploy kvcat and kvs3 wheel together (read_demand/pending_writes fixes affect cross-component behavior).
- RB-6 Rollback drill: request-level (seconds), instance flags / local switch (<=5 s), config <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  removal (restart <=15 min), namespace/epoch switch (restart). Record timings.

Four-level switches: request-level, instance-level (read_enabled/write_enabled or
/run/kvs3/disable), config-level, data-level.

## Additional deployment-related incidents (tested) <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->

- Idle forwarded connection closes after ~10 s: pooled stale connection is retried on a fresh socket; ShortBody/Chunked/4xx/5xx are classified transient (not tombstoned). Historical verify_fail{reason=len}/tombstone incident: <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  ensure relay client clears socket timeout (settimeout(None)) and engine includes stale pooled
  connection retry/clear-pool fix.
- Prompt > ~32 chunks loses tail chunks on slow writes: ensure pending_writes/maybe_present_for_write
  fix is deployed (write-side L3/L4 sees in-flight PUT parent keys).
- kvcat unavailable at vLLM start: startup_probe=warn allows start; logs show background init
  failed / lookup not_ready / L0 drop; requests recompute; after kvcat recovery delta/snapshot sync resumes.
- kvcat restart loads persisted epoch/state then reconciles in the background (LIST kv/);
  reconcile does not re-adopt Tomb objects (skips Present/Tomb states), and only 404 HEAD
  results are isolated/deleted. absent/corrupt reports from instances are queued and
  verified by HEAD/GET before tombstone. <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
- Port conflicts: node_exporter may occupy 9100 (use 19100 for mocks3); choose free kvcat port
  (7070 default binds 127.0.0.1; use explicit 0.0.0.0 in multi-host setups).
  kvcat requires auth_token_file and admin_token_file (both 0600, separate tokens; generate with
  `umask 077`; insecure=true is tests only); engine sends catalog_token_file as Bearer.
  healthz/metrics are unauthenticated; all snapshot/delta/claim/publish/report/register/epoch and
  admin routes require Bearer. Current HTTP client does not support https:// endpoints.
- kvcat WAL recovery/corruption: incremental persistence writes
  `kvcat-meta/<s3_bucket>/<ns>/wal-latest.zst` every `persist_interval_s` (default 30s, RPO ~30s) <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  and full `state-latest.zst` + snapshot every `persist_full_interval_s` (default 300s; 0 disables <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  periodic full, shutdown still flushes full). Startup loads state-latest, then validates/replays
  the WAL; logs such as `WAL decode/parse for ns ... failed; ignoring WAL`,
  `WAL get for ns ... failed/status/timeout; ignoring WAL`, or
  `ignoring WAL for ns ...: wal base_seq ... != state seq ...` means the WAL was skipped and the
  base state remains authoritative (engine startup reconcile via LIST kv/ still runs). Check meta
  bucket IAM/write errors (`wal put status`, `persist error:`) and S3 timeouts; a later full
  persist rewrites state-latest and clears the WAL. Do not manually delete state-latest to "fix"
  a WAL warning.
- Prefetch metrics/tuning: `vllm:kv_offload_rustfs_prefetch_requests` (submitted items),
  `prefetch_hits` (GETs served from scratch cache), `prefetch_drops` (expired/evicted/cleared/
  failed validation, and stale-ns discards). The cache is scratch-only (not a vLLM primary slot):
  TTL 10s, max 64 entries / 256 MiB, plain-HTTP prefetch. High drops with low hits can mean the <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  cache is too small/slow for the workload or requests switch namespace/close before GET; check
  GET latency/engine logs. `prefetch_window=0` disables it; older engines without
  `submit_prefetch` safely skip hints. Prefetch hits copy once into the slot and do not increment
  `zero_copy_*`.
- RDMA degraded/adaptive fallback: when `rdma_degraded`=1 (stats/log
  `RDMA adaptive fallback degraded after N consecutive failures for Xms; using HTTP`), both RDMA
  GET and multipart RDMA PUT are temporarily routed over HTTP after repeated real declines/
  fallbacks/uncertain/header-generation failures. After `fallback_cooldown_ms` (default 30000) a
  half-open probe runs; success logs `RDMA adaptive fallback recovered; RDMA re-enabled` and
  clears `rdma_degraded`, failure re-enters cooldown. Tune `decline_threshold` (default 5) /
  `fallback_cooldown_ms`, or disable with `adaptive_fallback=false`; for immediate rollback set
  `KVS3_TRANSPORT_MODE=http` and restart. The safety wait for uncertain GET/PUT outcomes still
  uses the full `transfer_timeout_ms + release_margin_ms` and is not shortened by fallback.
- Temp durability / disposable KV: durability is resolved per key from
  `write_policy.durability_by_class` (default `auto/session→temp`, `shared→durable`; unknown or
  empty class falls back to `write_policy.durability`). Temp keys route PUTs to
  `write_policy.temp_bucket` when configured (otherwise main bucket), add `kv-durability`
  metadata and make `write_durability_temp=1` whenever `durability=temp` or any class maps to
  temp (default map => 1); watch `put_temp_objects`/`put_durable_objects` for per-class success
  counts. GET falls back to temp_bucket only on 404 `NoSuchKey` (never on
  NoSuchBucket/AccessDenied/5xx/timeout). kvcat expires Temp objects
  after `temp_ttl_s` (default 300s, 0=off), purges Temp tombstones after `temp_grace_s` <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  (default 5s) from the object's physical bucket, and verify/reconcile use both buckets <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  (`reconcile` never deletes temp-bucket orphans). **Operational prerequisite:** create the
  temp bucket in RustFS with single-replica/no-EC, no file-sync/replication and a short
  lifecycle; KVS3 does not change server-side storage policy. If temp_bucket is misconfigured
  or lacks that policy, disable immediately by setting `durability_by_class={}`,
  `durability=durable`, `temp_bucket=null` and redeploy (explicit `{}` disables class routing;
  existing Temp objects still age out via TTL/GC; reconcile/verify continue to select buckets by
  stored durability). Note: after a kvcat restart/WAL replay, an object's
  `t_store` may be reset to load time by WAL replay semantics, so temp TTL may effectively start
  at restart for WAL-replayed entries; monitor `kvs3_kvcat_gc_due_backlog`/`gc_purged_total`.
- Segment packing (W10): default off (`io.segment_max_chunks=0` or 1; enabled at >=2 and
  only when `rdma.mode=http`). When enabled, the Python tier coalesces single-chunk cascade
  store jobs per class in a ~50ms window (bounded by `segment_max_chunks`) before submitting <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  one synthetic multi-key PUT job; store completion for them can lag by up to ~50ms. With <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  segment disabled or RDMA transport modes (`rdma.mode=get|rdma`) no Python-side coalescing
  occurs. Watch `vllm:kv_offload_rustfs_put_seg_objects` /
  `put_seg_chunks` / `put_seg_fallbacks` and `get_seg_requests` / `get_seg_chunks` /
  `get_seg_range_ignored` / `get_seg_map_fail`. Increasing `put_seg_fallbacks` means segment
  PUTs are failing (status/timeout/auth) and falling back to per-key PUTs; check S3/RustFS logs
  and PUT latency. kvcat segmap outage/timeout is visible as `get_seg_map_fail` and whole GET
  jobs returning `FAIL_TRANSIENT` with no S3 request — restore kvcat (segmap route) or disable
  segment. `get_seg_range_ignored` counts 200 responses from a server/proxy ignoring Range:
  reads still succeed but each span transfers the whole segment object (bandwidth amplification),
  so fix Range support or disable segment. Segment PUT timeout/500 now records the abandoned
  segment total bytes in `put_orphan_bytes`, best-effort deletes the unique segment key before
  per-key fallback (1s timeout), and advisory-discarded segments are deleted only when no <!-- no-claim: 配置默认值/机制说明，非性能结论 -->
  retained key shares them; delete failure/late writes or publish-side drops can still leave
  orphan `seg/...` objects for kvcat reconcile (older than 1 hour). Watch `put_attempts` /
  `put_attempt_bytes` / `put_orphan_bytes` / `put_physical_wa` alongside `bytes_put`: physical WA
  = `put_attempt_bytes / max(bytes_put,1)` (0 if no successful bytes), covering HTTP retries,
  RDMA->HTTP fallback, and segment fallback duplicate writes; high WA with low `bytes_put` often
  means retries or failed uploads, while rising `put_orphan_bytes` means abandoned segments,
  advisory-discarded uploads, or publish queue-full/stale-ns drops. **Rollback:**
  set `io.segment_max_chunks=0` and restart engines (no data migration; legacy GET for
  already-segment-published keys requires `segmap`/segment reads or kvcat/GC to expire those
  chunks, so roll back reads only after planning; do not mix old engines that cannot read
  segmap entries — they would see legacy key 404/mark absent). Keep kvcat upgraded before
  enabling; old kvcat without `/segmap` makes new-engine GET jobs `FAIL_TRANSIENT`.
- `KVS3_OFF_THREAD_POLLING` rollback: `KVS3_OFF_THREAD_POLLING=1|true|on` sets
  `RustFSKVTier.tolerates_off_thread_polling` for real vLLM measurement/off-thread polling
  (default off; other values off). If enabling it causes stalls/races, unset or set `0` in the
  vLLM environment and restart vLLM; no config JSON change is needed.
- jemalloc / CPU baseline build rollback: engine wheel is built by default without the optional
  `jemalloc` feature. If a jemalloc-enabled build causes memory/allocator issues, rebuild the
  wheel without `--features jemalloc` and redeploy it. If a wheel built with
  `RUSTFLAGS="-C target-cpu=x86-64-v3"` hits `SIGILL`/illegal instruction on an older CPU,
  rebuild with `x86-64-v2` or no target-cpu override (do not use `native` when build/release
  hosts differ).

## 条件特性放量与回退（EN-33）

seg2、RDMA、MAC v2 在 GA 时默认关闭，放量/回退矩阵见
`deploy/conditional-matrix.toml`，每项独立取证，记录格式见
`proof/conditional/README.md`。当前三项均未执行放量与回退演练
（记录状态 not-run）；未达标前保持关闭。回退命令与目标时间以矩阵为准：
seg2 关 `seg2_write` 并重启，RDMA 设 `rdma=off` 重启（期间 HTTP 回退），
MAC v2 按 `require/write/off` 每步回退。详见 `docs/ops-runbook.md` 与
`proof/conditional/README.md`。

## EN-23 SLO 与告警处置（RB-SLO / RB-ALERT）

### rb-alert-kvs3breakeropen

判断：读/写熔断打开或端点被摘除。

处置：按 RB-1 检查 RustFS 可达性与 IAM，确认端点恢复与 half-open 探测。

升级：存储值班。

### rb-alert-kvs3configdrift

判断：忽略或钳制了未知配置。

处置：对比期望配置与生效配置，修正未知键或越界值。

升级：平台值班。

### rb-alert-kvs3deletemismatch

判断：删除审计出现差异：目录与对象桶不一致。

处置：立即暂停 GC 删除，保留日志与审计输出，核对 delete_audit_mismatch_total 与对象列表。

升级：存储值班 + 数据面值班。

### rb-alert-kvs3diskemergency

判断：usage_ratio 达到紧急水位 EW。

处置：停止写入并按 RB-3 退役旧命名空间或扩容，观察水位回落。

升级：存储值班。

### rb-alert-kvs3endpointejected

判断：读/写熔断打开或端点被摘除。

处置：按 RB-1 检查 RustFS 可达性与 IAM，确认端点恢复与 half-open 探测。

升级：存储值班。

### rb-alert-kvs3enginestalled

判断：有运行中请求但 token 计数长期不增。

处置：检查 EngineCore/worker 日志与 GPU 状态，按 EN-28 探测并重启。

升级：GPU 值班。

### rb-alert-kvs3fencingdegraded

判断：围栏退化或 build_info 出现多版本。

处置：检查条件写/租约与滚动发布状态，收敛到同一 build id。

升级：数据面值班。

### rb-alert-kvs3gcparked

判断：GC 停放键或快照失败比例升高。

处置：检查删除权限/存储错误；杀卡住构建并确认进度恢复。

升级：存储值班。

### rb-alert-kvs3graceviolation

判断：宽限期违规：读者在删除后仍持有旧视图。

处置：检查实例增量拉取与时钟，暂停相关删除并重新审计。

升级：数据面值班。

### rb-alert-kvs3instancemissonly

判断：某实例长期处于 miss_only。

处置：检查桶/命名空间注册与模式，确认是否错桶；按需重建实例。

升级：数据面值班。

### rb-alert-kvs3latency

判断：claim 时延超过阈值。

处置：检查 kvcat CPU、锁与 S3 延迟，必要时限制实例重试。

升级：存储值班。

### rb-alert-kvs3logdropped

判断：日志队列满或输出失败，丢弃计数增长。

处置：检查 stderr/journal 管道是否堵塞，恢复消费者；不影响数据面。

升级：平台值班。

### rb-alert-kvs3meterblind

判断：写量计量失败导致写门关闭或计量降级。

处置：检查 usage_volumes/write_volume 挂载与权限，恢复计量；按 AV-05 规则确认写门恢复。

升级：存储值班；若写门关闭影响写入，升级为 P1。

### rb-alert-kvs3meterdegraded

判断：写量计量失败导致写门关闭或计量降级。

处置：检查 usage_volumes/write_volume 挂载与权限，恢复计量；按 AV-05 规则确认写门恢复。

升级：存储值班；若写门关闭影响写入，升级为 P1。

### rb-alert-kvs3nonehashmismatch

判断：实例间 NONE_HASH 指纹不一致，互相不命中。

处置：检查各实例 vLLM 版本与哈希配置，统一后滚动重启。

升级：数据面值班。

### rb-alert-kvs3nowriter

判断：lease_state 中某桶没有 state=2 的主备持锁者，且近一天见过该桶。

处置：检查 kvcat 主备进程与 systemd 状态，启动备机并确认租约恢复；必要时按 RB-3 暂停写入。

升级：存储值班与平台值班；连续 5 分钟未恢复升级为事故。

### rb-alert-kvs3readretries

判断：GET 重试速率超过对象速率。

处置：检查 5xx/超时与连接池，定位持续故障并避免重试掩盖问题。

升级：数据面值班。

### rb-alert-kvs3rssgrowth

判断：kvcat RSS 持续增长超过回滚阈值。

处置：记录斜率与堆栈，触发灰度回滚条件并保留现场。

升级：平台值班。

### rb-alert-kvs3slo-requestfailures

判断：tier 引起请求失败（panic 或 vLLM error 增加）。

处置：收集 panic/错误日志与 build id，按 RB-4/回滚流程处理。

升级：数据面值班。

### rb-alert-kvs3snapshotfailing

判断：GC 停放键或快照失败比例升高。

处置：检查删除权限/存储错误；杀卡住构建并确认进度恢复。

升级：存储值班。

### rb-alert-kvs3unitfailed

判断：rustfs/kvcat/vllm systemd 单元处于 failed 状态。

处置：查看 journalctl 与退出码，修复配置后重启；78 退出不自动重启。

升级：平台值班。

### rb-alert-kvs3verifyfail

判断：读校验失败计数增长：坏行已被拦下但存在损坏或写入方问题。

处置：按 RB-4 关闭/隔离可疑命名空间与实例，检查最近写入与存储层错误。

升级：数据面值班。

### rb-alert-kvs3versionskew

判断：围栏退化或 build_info 出现多版本。

处置：检查条件写/租约与滚动发布状态，收敛到同一 build id。

升级：数据面值班。

### rb-alert-kvs3wallag

判断：WAL 有未刷盘记录且长时间无 flush。

处置：检查元数据桶写入与 IAM/容量，恢复后确认 persist 完成。

升级：存储值班。

### rb-alert-kvs3weightsmismatch

判断：权重校验状态异常或切换停滞。

处置：检查疑似权重目录/指纹与子进程能力，按 RB-4 切回已知权重或保持冷层关闭。

升级：数据面值班。

### rb-alert-kvs3weightsstalled

判断：权重校验状态异常或切换停滞。

处置：检查疑似权重目录/指纹与子进程能力，按 RB-4 切回已知权重或保持冷层关闭。

升级：数据面值班。

### rb-alert-kvs3weightsunverified <!-- no-claim: 告警锚点标题 -->

判断：权重校验状态异常或切换停滞。

处置：检查疑似权重目录/指纹与子进程能力，按 RB-4 切回已知权重或保持冷层关闭。

升级：数据面值班。

### rb-slo-catalog-lag

判断：增量滞后或月写入量接近/超过预算。

处置：检查心跳与增量拉取；按 DWPD 预算调整写入或扩容。

升级：存储值班。

### rb-slo-claim-latency

判断：claim 时延超过阈值。

处置：检查 kvcat CPU、锁与 S3 延迟，必要时限制实例重试。

升级：存储值班。

### rb-slo-cold-hit-ttft

判断：冷命中 TTFT 相对重算的坏请求比例超过目标。

处置：检查冷层负载、准入与写队列；按 GW-01/claims 记录核对。

升级：性能值班。

### rb-slo-engine-readable

判断：有请求的引擎实例出现不可读。

处置：检查 kvcat 状态、端点和熔断器，恢复可读性。

升级：数据面值班。

### rb-slo-request-failures

判断：触发本告警对应的 SLO/运维条件。

处置：按告警表达式与相关指标定位根因并执行回退/修复步骤。

升级：值班负责人；未在目标时间内恢复则升级。

### rb-slo-write-budget

判断：增量滞后或月写入量接近/超过预算。

处置：检查心跳与增量拉取；按 DWPD 预算调整写入或扩容。

升级：存储值班。

## RB-EN31 恢复与回退演练命令

### D-1 MANIFEST 恢复

判断：某命名空间 MANIFEST 损坏或需要回到上一代时使用；其余命名空间应保持服务。
处置：`scripts/drills/manifest_restore.sh --ns <ns> --out proof/drills/D-1-<date>.json`
（需 PREV_GENERATION；预算 120 秒；脚本记录耗时与命令）。
升级：超过预算或摘要不一致立即升级存储值班，保留原元数据桶副本。

### D-2 export-v1 往返

判断：v2 状态需要给旧版本读取时使用。
处置：`scripts/drills/export_v1.sh --ns <ns> --out proof/drills/D-2-<date>.json`，
随后用旧/新二进制加载并运行一轮，用 `scripts/compat/lost_fields.py` 检查丢字段 0。
升级：出现丢字段或往返摘要不一致升级数据面值班与发布负责人。

### D-3 元数据桶重建

判断：元数据桶清空后需要从数据桶重建目录时使用。
处置：`scripts/drills/rebuild.sh --out proof/drills/D-3-<date>.json`，完成后运行审计；
目标 10 分钟内、硬门限 30 分钟。
升级：超过硬门限或审计偏差非零升级存储值班。

### D-4 L2 回退

判断：候选版本灰度出现请求失败或审计偏差时使用。
处置：`scripts/drills/rollback_l2.sh --out proof/drills/D-4-<date>.json`（设置
CANDIDATE_TAG/PREVIOUS_TAG），候选到上一发布回退预算 30 分钟，回退后审计偏差须为 0。
升级：超过 30 分钟或请求失败非零升级发布负责人并保持上一发布为推荐版本。
