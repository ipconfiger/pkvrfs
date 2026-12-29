# pkvrfs 独立事实调查：设计附录 E【待验证】项与 vLLM / RustFS 集成事实

- 对象：https://github.com/ipconfiger/pkvrfs ，提交 5018d01a28；设计文档 dev-docs/vLLM-KV-FINAL_PLAN.md（附录 E 为待验证清单）与 dev-docs/kvs3-dev-plan.md。
- 报告日期：2026-12-22。配套文件：REVIEW_REPORT.md（深度评审报告）。
- 方法：F7 调查者逐项对照 vLLM v0.35.0 源码、vLLM main 快照（2026-12-20）、RustFS 1.1.0 源码及其网关/文档/PR、NIXL v1.6.0 与 aws-sdk-cpp 1.11.581、curl 7.88.0 / 8.0.0 源码作答；随后由独立核验者逐项复核（fact_check）。核验者对 25 项中的 24 项同意原判定，对第 16 项提出更正（已按更正后的结论记录）；若干项附有核验补充或小修正，均在条目中注明。
- 环境限制：无法运行任何程序，凡标为「需实测」的结论只能静态推断，条目末尾给出应执行的测量与通过标准。
- 结论标签：**证实**（VERIFIED_TRUE）、**否定**（VERIFIED_FALSE，即问题所问的前提不成立）、**部分证实**（PARTIAL，部分静态可证、部分需实测或有限定）、**需实测**（NEEDS_MEASUREMENT）。
- 「pkvrfs 的处理」判定：正确 / 部分正确 / 不正确 / 不适用（未实现）。判定为不正确或部分正确的，均对应 REVIEW_REPORT.md 中的问题编号。
- 引用格式：pkvrfs 文件写仓库相对路径加行号；`vllm-0.35.0 …`、`vllm-main …`、`rustfs-1.1.0 …`、`rustfs/gateway@616a885 …` 指参考源码。

## 总表

| # | 问题（简述） | 结论 | 核验 | pkvrfs 的处理 | 需实测 | 关联问题 |
|---|---|---|---|---|---|---|
| 1 | NIXL OBJ / aws-sdk-cpp 是否折叠 `//` 与前导 `/`；P0 基线是否需要 NormalizedObjTier | 证实：会折叠，默认不需要 | 同意 | 部分正确 | G0-8 键名冒烟 | I-10 |
| 2 | lockless 桶上 If-None-Match:* 与条件 DeleteObjects 的语义、删除吞吐 | 部分证实：lockless 下条件 PUT 不能当原子创建；条件删除走加锁路径 | 同意 | 部分正确 | 删除吞吐、条件 PUT 竞争 | C-7、I-8 |
| 3 | file-sync 与 strict 的吞吐差异；2 MiB shard 下每个 GET 的内存 | 需实测 | 同意 | 部分正确 | A/B 基准 | I-10 |
| 4 | 自研引擎单实例 HTTP GET 能否 ≥10 GB/s；RustFS GET 是否总是定长 | 部分证实：定长已证实，吞吐需实测 | 同意（连接池细节小修正） | 部分正确 | 引擎微基准 | ZC-1～ZC-4、EF-3、EF-14、C-2 |
| 5 | RustFS admin API 的 SigV4 service 名与 curl `--aws-sigv4` 写法 | 部分证实：service 为 s3，curl 需 ≥8.0.0 | 同意 | 部分正确 | curl 版本与 admin 回读 | I-10 |
| 6 | RDMA 响应是否带 x-amz-meta-*；NIXL 1.6/1.5.2 互通；大 /dev/shm 注册耗时 | 部分证实：元数据头会携带；其余需实测 | 同意 | 不适用（未实现） | 互通与注册耗时 | ST-4 |
| 7 | vLLM 中是否还有按连接器名判断的逻辑；may_load_async 的 HOL 行为 | 证实 | 同意 | 不正确 | — | I-6 |
| 8 | warm-up 请求的 priority 语义；DP 路由头 | 证实 | 同意 | 不正确 | — | I-11 |
| 9 | 600 万对象下 RustFS LIST/HEAD 性能（kvcat 重启对账时间） | 需实测 | 同意（补充两点） | 部分正确 | LIST/HEAD 与重启计时 | C-9 |
| 10 | cpu.retain KV hint 能否由 HTTP 请求侧传入 | 否定：只能经 Python API 传入 | 同意 | 不适用（未实现） | — | — |
| 11 | RustFS GET/HEAD 是否返回 x-amz-meta-* | 证实 | 同意 | 正确 | — | — |
| 12 | RustFS GET（含错误响应）是否总是定长、从不 chunked | 证实 | 同意（补充重试细节） | 部分正确 | — | C-1、C-2 |
| 13 | 明文 HTTP 上的 UNSIGNED-PAYLOAD；未签名的 x-amz-* 头 | 证实：接受；未签名 x-amz-* 头返回 403 | 同意 | 正确 | — | SE-3 |
| 14 | DeleteObjects 是否需要 Content-MD5；返回语义 | 证实 | 同意 | 部分正确 | — | C-7 |
| 15 | lockless 桶上同键并发 PUT 的可见性 | 证实 | 同意（补充 claim TTL） | 部分正确 | — | I-8 |
| 16 | RustFS 时钟偏差容忍窗口 | 证实：前后各 15 min | **不同意原「实现正确」判定** | **不正确**（核验更正） | — | C-2 |
| 17 | vLLM 对二级层 lookup() 的调用对象与频率 | 证实 | 同意 | 部分正确 | lookup 阻塞时间直方图 | EF-1、EF-11、ZC-7 |
| 18 | store JobResult 返回前级联源槽位是否一直被 pin | 证实 | 同意（小修正） | 部分正确 | — | ZC-5、SA-1、SA-2 |
| 19 | 失败晋升的槽位是否立即释放、此后不再以该键被读 | 证实 | 同意 | 部分正确 | — | 1.6、SA-1、SA-2 |
| 20 | NONE_HASH 在 tier 构造时与首个请求时是否可用 | 证实：构造时不可用，首请求时可用 | 同意 | 部分正确 | — | C-13 |
| 21 | kv_load_failure_policy 对 OffloadingConnector 的语义 | 证实 | 同意 | 正确 | — | — |
| 22 | 自定义 SecondaryTierManager 的构造契约与 drain_jobs 契约 | 证实 | 同意 | 部分正确 | — | SA-1 |
| 23 | OffloadingSpec / ReqContext 是否提供本层读取的属性 | 部分证实：多数属性不存在 | 同意（补充算术） | 部分正确 | — | I-4、I-5 |
| 24 | deploy/rustfs 中的 RustFS 1.1.0 环境变量是否存在、是否生效 | 部分证实：都存在，但卷配置被覆盖 | 同意 | 部分正确 | — | I-10 |
| 25 | 实例 IAM 策略能否满足 S3 回退与熔断探针 | 否定：不满足 | 同意（补充） | 不正确 | — | C-6、I-9、I-10 |

---

## 一、附录 E 待验证项（1–10）

### 事实 1：aws-sdk-cpp / NIXL OBJ 是否折叠对象键中的 `//` 与前导 `/`？P0 基线是否需要 NormalizedObjTier（G0-8）

- **结论**：证实（VERIFIED_TRUE）——会折叠，P0 基线默认不需要 NormalizedObjTier。核验者同意。
- **答案**：
  - NIXL v1.6.0 用默认的 `Aws::SDKOptions()` 调用 `Aws::InitAPI`，没有设置 `httpOptions.preservePathSeparators`（默认 false）。
  - aws-sdk-cpp 1.11.581 的 S3Client::PutObject/GetObject/HeadObject 用 `URI::AddPathSegments(request.GetKey())` 拼路径；该函数在 `s_preservePathSeparators=false` 时用 `SplitOptions::NOT_SET` 切分，空段被丢弃。
  - 结果：vLLM obj tier 生成的 `kv//model_x_r0/abc/de_g0/h.bin` 实际以 `/bucket/kv/model_x_r0/...` 发出，空前缀产生的前导 `/` 也被去掉。Aws.h 注释原文：「currently the C++ SDK sanitizes the path」。
  - RustFS 1.1.0 服务端确实拒绝含 `//` 或以 `/` 开头的对象名，但经 NIXL OBJ 标准客户端发出的请求触发不到；CRT 客户端走同一套生成代码。
  - PUT、HEAD 探测、GET 都经过同一 SDK，折叠后的键名彼此一致。只有显式开启 preservePathSeparators 时才需要 NormalizedObjTier。
- **主要证据**：NIXL v1.6.0 v160_aws_sdk_init.h:38-42（`new Aws::SDKOptions(); Aws::InitAPI`）、v160_s3_client.cpp:83,128,153（`WithKey(Aws::String(key))`）；aws-sdk-cpp 1.11.581 include/aws/core/http/URI.h:24-27、138-157（AddPathSegments 按 s_preservePathSeparators 选 NOT_SET）、include/aws/core/Aws.h:102-109（preservePathSeparators=false）、source/utils/StringUtils.cpp:90-113（NOT_SET 丢弃空段）、generated/src/aws-cpp-sdk-s3/source/S3Client.cpp:4060；vllm-0.35.0 vllm/v1/kv_offload/tiering/obj/manager.py:202（`root_dir=f'{prefix}/'`）、file_mapper.py:144（`f'{root_dir}/{safe_model_name}_{digest}'`）；rustfs-1.1.0 crates/ecstore/src/bucket/utils.rs:305（`object.contains('//')` 判非法）、ext-P5/bucket_utils_1.1.0.rs:382-389（拒绝前导 `/`）。
- **核验补充**：v0.35 obj/manager.py:202-209 中 prefix 为空时 root_dir 为空串，file_mapper.py:144 因此生成 `//` 或前导 `/`，均被 SDK 折叠；deploy/vllm/obj-baseline.json 的 prefix 为 ''，前导 `/` 同样被折叠。
- **pkvrfs 的处理**：
  - 本层自建键 `kv/<ns>/<hh>/<hh>/<hex>-g<n>.kv` 由 validate_object_key 拒绝 `//` 与前导 `/`（crates/kvs3-common/src/key.rs:85-96、118-127），正确。
  - python/kvs3/baseline.py:7-11 的 NormalizedObjTier 改写 v0.35 私有字段 `_file_mapper.base_path`，在 v0.35.0 上可用，但并非必需。
  - deploy/vllm/obj-baseline.json:17 带 `'client': 'nixl-obj'`，v0.35.0 的 obj tier 构造函数不接受这个参数，基线无法启动（REVIEW_REPORT I-10 / F7-09）。
  - tools/smoke_keyname.py 只检查命令行传入的字符串，不连接 RustFS。
  - 判定：**部分正确**。
- **需执行的测量（G0-8）**：用 obj-baseline（先删掉 client 字段）写入若干块，再执行 `aws s3api list-objects-v2 --bucket kv-baseline --query 'Contents[].Key'`。通过标准：键中没有 `//`、没有前导 `/`，且 HEAD 探测的命中数与写入数一致。

### 事实 2：lockless 桶上 If-None-Match:* 条件 PUT 与条件 DeleteObjects 的语义，以及删除吞吐

- **结论**：部分证实（PARTIAL）。核验者同意。
- **答案**：
  1. 条件 PUT：RustFS 1.1.0 只要请求同时满足「来自 S3 协议、桶无 Object Lock、无配额、未开版本、请求未带 versionId」，就对 RUSTFS_LOCKLESS_CACHE_BUCKETS 中的桶走无锁提交；判定条件里没有 If-None-Match/If-Match。无锁路径不取命名空间锁，模块注释明确写到：同键写入不串行，竞争提交可能使对象失去读 quorum。因此在 lockless 桶上，If-None-Match:* 不能当作原子创建来用（静态结论，需竞争实测确认）。
  2. 条件删除：lockless 只覆盖 Put/Get/Head，DeleteObjects 仍走加锁路径。必须带 Content-MD5 或 x-amz-checksum-*，否则直接 400；单批最多 1000 个键，结果中每个键给出 Deleted 或 Error；支持逐对象 ETag 条件（须为强 ETag，且不能与 VersionId 同用），LastModifiedTime/Size 条件不做评估。
  3. 删除吞吐：PR #9307 正文给出普通对象桶 341 obj/s（kv-cache 引擎为 1818 obj/s）。lockless 不影响删除路径，本硬件上的数值需实测。
- **主要证据**：rustfs-1.1.0 rustfs/src/app/object/put.rs:2088-2100（use_lockless_cache_write 条件）、2523-2526（需复制时回退加锁）；ext-P5/lockless_cache_1.1.0.rs:15-34；rustfs-1.1.0 rustfs/src/app/object/delete.rs:161-175、717（「The batch engine only evaluates ETag」）；rustfs/gateway@616a885 crates/core/src/ops/delete_objects.rs:26-35、crates/core/src/codec/value.rs:535-575（require_integrity）；ext-P5/pr_9307.json 正文「Deletes: 1,818 objects/s against 341 on an object bucket」。
- **核验补充**：put.rs:2091-2100 与 write_commit_context.rs:301-310 中 lockless 判定不含条件头；lockless_cache_1.1.0.rs:24-31 写明同键写入不串行；delete.rs:160-180 强 ETag 且不能与 VersionId 同用，:717-725 ≤1000 键、只评估 ETag。
- **pkvrfs 的处理**：
  - 实现不用条件 PUT，也不用条件删除。PUT 前向 kvcat 批量 claim（crates/kvs3-engine/src/put.rs:33-42）；kvcat 不可达时退化为本地 presence 判重（put.rs:63-73），此时多实例可能并发写同一个键（事实 15）。
  - DeleteObjects 带 Content-MD5（crates/kvs3-common/src/s3/http1.rs:507-525），这部分正确。
  - 但逐键 Error 被忽略：http1.rs:526-539、crates/kvs3-kvcat/src/gc.rs:179-197、reconcile.rs:163-190（REVIEW_REPORT C-7 / F7-11）。
  - 判定：**部分正确**。
- **需执行的测量**：
  - (a) 删除吞吐：`warp delete --host 10.10.0.10:9000 --bucket <lockless桶> --obj.size 20MiB --objects 20000 --batch 1000 --concurrent 4`，再对非 lockless 桶跑一遍对比。通过标准：≥1.5×预期 PUT 对象率（≥75 obj/s）。
  - (b) 条件 PUT 竞争：两台客户端各开 64 并发，对同一个新键做 1000 轮 If-None-Match:* PUT。统计每轮的 200 响应数（>1 即非原子），以及随后 GET 的 5xx / quorum 错误数。

### 事实 3：file-sync 与 strict 在 16–20 MiB 对象上的吞吐差异；2 MiB shard 下每个在途 GET 的内存占用

- **结论**：需实测（NEEDS_MEASUREMENT）。核验者同意。
- **答案**：静态能确认的部分——RUSTFS_ERASURE_SHARD_BYTES 存在；新对象的 EC 块 = 数据盘数 × shard = 8×2 MiB = 16 MiB，一个 20 MiB 对象约占 2 个条带，已有对象沿用 xl.meta 中记录的块大小；RUSTFS_DURABILITY_MODE 与 bucket-durability admin 路由都存在。吞吐差异与每个 GET 的内存占用属运行时性质。粗估：每个在途 GET 至少持有一个 EC 块的解码缓冲（16 MiB 数据 + 4 MiB 校验量级）加流缓冲；舰队 8 实例 × 32 在途 = 256 个 GET，服务器侧约 5–10 GiB。
- **主要证据**：rustfs-1.1.0 crates/config/src/constants/object.rs:381-395（RUSTFS_ERASURE_SHARD_BYTES：block = data shards × shard bytes）；rustfs/src/app/object/get.rs:1201-1204（GET 流缓冲池常量）；rustfs/src/admin/route_policy.rs:484-502（bucket-durability 路由）。
- **核验补充**：EC:2 的 10 盘集为 8×2 MiB = 16 MiB；仓库里没有 file-sync/strict 的 A/B 基准。
- **pkvrfs 的处理**：deploy/rustfs/rustfs.env:5-6 设置进程级 strict 与 2 MiB shard；bucket-init.sh:11 经 admin API 把 KV 桶设为 file-sync，但受 curl 版本影响且失败被 `|| true` 吞掉（事实 5、REVIEW_REPORT I-10）；rustfs.service 的 ExecStart 带位置参数 /mnt，会覆盖 RUSTFS_VOLUMES（事实 24、I-10）；仓库里没有 A/B 基准（benches/run_g0.sh 只有 warp get/put/mixed，不切换 durability）。判定：**部分正确**。
- **需执行的测量**：两个桶分别设为 file-sync 与 strict，先用 `GET /rustfs/admin/v3/bucket-durability/<b>` 回读确认；各跑 `warp put --obj.size 20MiB --concurrent 24 --duration 3m` 与 `warp get --obj.size 20MiB --concurrent 256`，记录吞吐、p99 与 RustFS 进程 VmRSS。通过标准：两者 PUT 吞吐差异 <5% 时统一用 strict；每个在途 GET 的内存（ΔRSS/256）≤64 MiB。

### 事实 4：自研引擎单实例 HTTP GET 能否 ≥10 GB/s；RustFS GET 响应是否总是定长体

- **结论**：部分证实（PARTIAL）——定长已证实（静态）；≥10 GB/s 需实测。核验者同意，并对连接池行为做了小修正。
- **答案**：
  - 定长：RustFS GET 200 的 `dto.content_length` 恒为 `Some(http_content_length)`，网关生成的编码器据此写出 content-length 头；错误响应的 XML 体显式写 Content-Length；压缩只在请求带 Accept-Encoding 时生效，引擎不发该头；RDMA 回复为 Content-Length: 0。
  - ≥10 GB/s：仓库内没有引擎级基准（只有测 RustFS 本身的 warp）。静态可见的风险点：HttpClient 每 host 只保留 8 条空闲连接，而在途 GET 上限是 32，`io.connections=48` 从未被读取；响应体先累积进逐步扩容的 Vec、再整体算 xxh3、再 memcpy 进槽位，每个字节至少 3 次用户态遍历；每个作业以 K_WAY=8 为一批 join_all，批间有屏障。
- **主要证据**：rustfs-1.1.0 rustfs/src/app/object/get.rs:5059（`content_length: Some(http_content_length)`）；rustfs/gateway@616a885 generated/codec/ops/get_object.rs:196-200、crates/gateway/src/render.rs:418-444；rustfs-1.1.0 rustfs/src/server/compress.rs（tower-http CompressionLayer）；pkvrfs crates/kvs3-common/src/s3/http1.rs:51-55、162-168（max_idle_per_host=8）、257-291（body Vec 累积）；crates/kvs3-engine/src/verify.rs:74；slots.rs:68-79；get.rs:165-185（K_WAY 批次）；config.rs:30（connections 字段无引用）。
- **核验更正**：连接先放回池、再释放 get_sem 许可，所以持续负载下连接大多被复用；超出 8 条的关闭主要发生在突发结束时，下一次突发再新建（重新经历慢启动），并非每个请求都关闭。另：get.rs:5059 与 RDMA 分支 get.rs:4925-4970 已核对；http1.rs:248-267 拒绝 chunked 与缺 Content-Length。
- **pkvrfs 的处理**：遇到 chunked 或缺 Content-Length 判失败（http1.rs:248-267），与服务端行为一致；但 get.rs:105-111 把 Chunked、MissingContentLength、ShortBody 一律按 corrupt 上报，RustFS 重启等传输中断导致的 ShortBody 会让有效对象被墓碑删除（REVIEW_REPORT C-1、C-2）。吞吐风险点见 ZC-1～ZC-4、EF-3、EF-14。判定：**部分正确**。
- **需执行的测量（引擎微基准）**：
  1. 先用 Engine.submit_put 写入 4000 个 20 MiB 对象。
  2. 以 io.threads=10、max_inflight_reads=32，同时提交 4 个各 512 键的 submit_get 作业，持续 60 s。
  3. 吞吐 = ΣCompletion.bytes / 墙钟时间；同时用 `pidstat -t -p <pid> 1` 记录 kvs3-io 线程 CPU，用 `ss -s` 记录新建连接速率。
  - 通过标准：≥10 GB/s，kvs3-io 总 CPU ≤10 核，0 校验失败。

### 事实 5：RustFS admin API 的 SigV4 service 名与 curl `--aws-sigv4` 写法

- **结论**：部分证实（PARTIAL）——service 名为 s3；文档中的 curl 写法只在 curl ≥8.0.0 上可用。核验者同意。
- **答案**：
  - RustFS 网关的 admin 方言对所有 admin 操作设置 `OperationFloor::custom(name, SigService::S3).require_sigv4_under_every_policy()`，只接受头签名的 SigV4，拒绝 SigV2 与预签名。路由 `/rustfs/admin/v3/bucket-durability/{bucket}` 与 `/rustfs/admin/v3/bucket-etag/{bucket}` 均存在；bucket-etag 的请求体为 JSON，字段 algorithm 取 xxh3 或 md5。
  - `--aws-sigv4 'aws:amz:us-east-1:s3'` 只在 curl ≥8.0.0 上可用：curl 8.0.0 起，provider=aws 且 service=s3 时自动计算并发送 x-amz-content-sha256（源码中的 sign_as_s3）；curl 7.88.0 及更早版本不发该头。网关对缺少该头的头签名请求按 PayloadMode::Empty（空载荷哈希）验签，而旧 curl 按真实 body 的哈希签名，带 JSON body 的 PUT 必然签名不匹配。
  - 受影响的发行版 curl：Ubuntu 22.04 的 7.81、Debian 12 的 7.88.1、RHEL 9 的 7.76.1。
- **主要证据**：rustfs/gateway@616a885 crates/dialect-rustfs-admin/src/admin.rs:221-231；crates/gateway/src/payload_header.rs:164-171（缺头 → 头签名按 Empty）；rustfs-1.1.0 rustfs/src/admin/route_policy.rs:484-514；rustfs/src/admin/handlers/etag.rs:62-99；curl lib/http_aws_sigv4.c：curl-8_0_0 :336-370（calc_s3_payload_hash）、:484-505（sign_as_s3），curl-7_88_0 中无 sign_as_s3。
- **核验补充**：mode.rs:427 Empty 的规范载荷哈希为空串 SHA-256；curl-7_88_0 :440-455 用 postfields 计算哈希写进规范请求但不发该头；etag.rs:62-99 与 durability.rs:45-46、85-99 的 JSON 体格式与 bucket-init.sh 一致。
- **pkvrfs 的处理**：deploy/rustfs/bucket-init.sh:8 正是这种写法；:11-12 的 admin 调用以 `>/dev/null || true` 吞掉失败。在旧 curl 上，桶会静默保持进程级 strict 与 MD5 ETag（REVIEW_REPORT I-10）。判定：**部分正确**。
- **需执行的测量**：
  1. `curl --version`。
  2. `curl -v --aws-sigv4 'aws:amz:us-east-1:s3' --user AK:SK -X PUT http://10.10.0.10:9000/rustfs/admin/v3/bucket-etag/<b>`，带 algorithm=xxh3 的 JSON body。
  3. 对同一路径发 GET。
  - 通过标准：PUT 返回 200，GET 回读 algorithm 为 xxh3；在 curl 7.x 上预期得到 403 SignatureDoesNotMatch。

### 事实 6：RDMA 响应是否携带 x-amz-meta-*；NIXL 1.6 客户端与 1.5.2 服务端 UCX 互通；超大 /dev/shm 的注册耗时

- **结论**：部分证实（PARTIAL）——①静态可证会携带；②③只能实测。核验者同意。
- **答案**：
  1. 元数据头：RustFS 的 RDMA GET 与 HTTP GET 共用同一个输出构造函数。数据经 serve_get_over_rdma 直接写入客户端内存；HTTP 回复体为空，Content-Length 置 0，附带 x-amz-rdma-reply: 200/206 与 x-amz-rdma-bytes-transferred；同一函数随后执行 `output.dto.metadata = collect_object_metadata_btree(user_defined)`，所以 x-amz-meta-* 会随 RDMA 回复返回（需在 nixl 特性构建上实测确认）。
  2. NIXL 1.6.0 客户端与 1.5.2 服务端的 UCX 互通：只能实测。
  3. 超大 /dev/shm 的注册耗时：只能实测。
- **主要证据**：rustfs-1.1.0 rustfs/src/app/object/get.rs:4925-4970（RDMA 分支：http_content_length=0、RDMA_REPLY_HEADER、BYTES_TRANSFERRED）、5092（metadata 赋值在其后）；rustfs/src/bucket_engine/rdma.rs:29-30（头名）。
- **pkvrfs 的处理**：crates/kvs3-engine/src/rdma.rs 只是桩：await_releases 是空操作（lib.rs:1348-1353），release_token 恒为 0，不存在 RDMA 路径（REVIEW_REPORT ST-4）。需注意：verify_get 要求 Content-Length == row_bytes（verify.rs:54-60），任何 RDMA 回复（Content-Length: 0）都会被判 Len 失败并上报 corrupt；将来接入 RDMA 时，必须改用 x-amz-rdma-bytes-transferred 与 kv-len 校验。判定：**不适用（未实现）**。
- **需执行的测量**：
  - ② 服务端 RustFS 以 `--features nixl` 构建（NIXL 1.5.2），客户端用 NIXL 1.6.0，对 20 MiB 对象做 10000 次 RDMA GET。通过标准：0 错误，且回复含全部 x-amz-meta-kv-* 头。
  - ③ 对 cpu_bytes_to_use 大小（例如 480 GiB）的 /dev/shm 区域调用 NIXL register_memory 并计时。通过标准：耗时小于 vLLM 就绪探针超时。

### 事实 7：完整 vLLM 树中是否还有按连接器名称判断的逻辑（影响 KvS3OffloadingConnector 子类）；HOL 行为

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - 按名称判断：v0.35.0 全树中字面量 OffloadingConnector 只出现在两处——工厂注册，以及 `_post_init_kv_transfer_config`：设置 `--kv-offloading-size` 时直接把 kv_connector 改写为 OffloadingConnector，会静默覆盖自定义连接器。其余检查都经 `KVConnectorFactory.get_connector_class` 解析类，并优先使用 kv_connector_module_path，所以子类能被正常识别。
  - HOL 行为：may_load_async 只在设置了 `--max-num-inflight-kv-loads` 或 `--max-async-kv-loads-per-step` 时、在请求入队时调用；误判为真时请求进入 async_kv_waiting，批满且它的 lookup 没有返回 load_kv_async 时，它停在队首，阻塞其后所有异步加载，直到有空槽。
- **主要证据**：vllm-0.35.0 vllm/distributed/kv_transfer/kv_connector/factory.py:105-142、245-249；vllm/config/vllm.py:1268-1302；vllm/v1/core/sched/scheduler.py:2915-2931（入队时调用 may_load_async 的条件）、1343-1355（队首阻塞）；kv_connector/v1/base.py:687-697（「A false positive holds back other async loads」）。
- **核验补充**：connector.py:6 的导入路径在 v0.35 与 main 中都不存在。
- **pkvrfs 的处理**：python/kvs3/connector.py:6 从不存在的 `vllm.v1.kv_connector.v1.offloading_connector` 导入（真实路径为 vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector），一旦启用即 ImportError；likely_cold_hit 用 `request.block_hashes[0]` 去探测（vllm_tier.py:391-401），键域错误，永远不会命中；单元测试只针对 tests/mock_vllm 里伪造的同名模块。判定：**不正确**（REVIEW_REPORT I-6）。

### 事实 8：网关 warm-up 请求的 priority 语义；DP 部署下的路由头

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - priority：数值越小越先调度，默认 0；未开启 `--scheduling-policy priority` 时非 0 值会报错；因此低优先级 warm-up 应发送正值（如 10）。
  - DP 路由头：X-data-parallel-rank（整数），由 OpenAI serving 读取；vLLM 还会把 X-Session-ID 写入 Request.session_id。
  - 相关：max_offload_tokens 只从 kv_transfer_params 中读取，请求顶层的同名字段会被当作额外字段忽略。
- **主要证据**：vllm-0.35.0 vllm/entrypoints/openai/chat_completion/protocol.py:428-437（「lower means earlier handling; default: 0」）；vllm/v1/request.py:414-424（`__lt__` 先比 priority）；vllm/entrypoints/generate/base/serving.py:37、205-235（X-data-parallel-rank、X-Session-ID）；chat_completion/serving.py:346；vllm/distributed/kv_transfer/kv_connector/utils.py:77-86（get_max_offload_tokens 读 kv_transfer_params）。
- **核验补充**：generate/base/serving.py:37 为 X-Session-ID，:211 为 X-data-parallel-rank。
- **pkvrfs 的处理**：python/kvs3/tools/warmup.py:11-20 不发 priority，与普通请求同优先级；同一处把 max_offload_tokens 放在请求顶层，会被忽略——warm-up 既不是低优先级，也不会禁止卸载；网关插件只按会话哈希选实例（gateway/plugin.py:39-44），没有 DP 路由头逻辑。判定：**不正确**（REVIEW_REPORT I-11）。

### 事实 9：600 万对象规模下 RustFS 的 LIST/HEAD 性能，即 kvcat 重启对账所需时间

- **结论**：需实测（NEEDS_MEASUREMENT）。核验者同意，并补充两点。
- **答案**：RustFS 侧 LIST/HEAD 延迟只能实测，但实现结构决定了耗时量级：
  - kvcat 在绑定监听端口之前，同步执行 load_all_persisted 与 reconcile_all。
  - reconcile_all 先列举整个 kv/ 前缀来发现命名空间，再逐个命名空间列举 kv/<ns>/，两遍都是每页 1000 键、串行翻页；对持久化状态中不是 Present 的键逐个串行 HEAD；每小时还重复两遍全量列举。
  - 量级估算（600 万对象）：LIST 2×6000 页，按每页 100 ms 计约 20 分钟；HEAD：5 分钟持久化周期内新写 1.5–4.5 万个对象（50–150 PUT/s）× 每次 1–5 ms = 15–225 s；若 state-latest.zst 丢失，600 万次 HEAD 需 1.7–8.3 小时。
- **主要证据**：pkvrfs crates/kvs3-kvcat/src/main.rs:96-99（启动对账）、164-175（每小时对账）、180-187（之后才 bind）；reconcile.rs:79-161（ns 内 LIST+HEAD）、101-104（串行 HEAD）、210-239（discover_namespaces 全量 LIST）。
- **核验补充**：HEAD 集合还包括持久化状态里的 Tomb 条目；启动前还要下载并用 serde_json 解析整个 state-latest.zst（snapshot.rs:76-89、134-148），600 万对象时也在秒级以上。
- **pkvrfs 的处理**：实现了设计中的 LIST+HEAD 收编，但串行执行且阻塞服务启动；期间实例在 600 s 后自动停写（crates/kvs3-engine/src/lib.rs:591-600），claim 降级，GC 暂停；另见快照重建在全局写锁内（REVIEW_REPORT C-9、EF-8）。判定：**部分正确**。
- **需执行的测量**：
  1. 灌数：用脚本或 `warp put --obj.size 1KiB --objects 6000000`，按 `kv/<ns>/<hh>/<hh>/<hex>-g0.kv` 布局写入。
  2. 计时 `aws s3api list-objects-v2 --prefix kv/<ns>/ --max-keys 1000` 的全量翻页，以及 1 万次串行 head-object。
  3. 分别在保留与删除 `kvcat-meta/<ns>/state-latest.zst` 两种情况下重启 kvcat，测到 `GET /v1/healthz` 返回 200 的时间。
  - 通过标准：有持久化状态时 ≤60 s，无持久化状态时 ≤10 min。

### 事实 10：cpu.retain KV hint（v0.35 cpu/hints.py）能否由请求侧（网关 / OpenAI 兼容 HTTP 请求）传入

- **结论**：否定（VERIFIED_FALSE）——不能经 HTTP 请求传入。核验者同意。
- **答案**：
  - 格式：cpu.retain 是 KvHintsEnvelope 中的一个动作；protocol_version 须为 0.1，action_version 主版本须为 1；payload 含 lease_id（≤256 字符）与 ttl_s（默认 300 s，上限 3600 s）；可用 cpu.release 撤销。
  - 传入途径：该信封只能经 Python API 传入，即 AsyncLLM.generate 或 LLMEngine.add_request 的 kv_hints 参数；v0.35.0 的 vllm/entrypoints 下没有任何 kv_hints 引用，OpenAI 兼容 HTTP 请求带不上它。
  - 生效位置：连接器把 req.kv_hints 放进 ReqContext。
  - 结论：网关无法靠它做会话保温，除非自建 API server 或走离线接口。
- **主要证据**：vllm-0.35.0 vllm/v1/kv_offload/cpu/hints.py:10-69；vllm/v1/kv_hints/protocol.py（KvHintsEnvelope/KvHintAction）；vllm/v1/engine/async_llm.py:442、481、522；vllm/v1/engine/input_processor.py:408、608；vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:160-174；`grep -rn kv_hints vllm/entrypoints` 无结果。
- **核验补充**：grep kv_hints 只命中 v1/request.py、kv_offload/*、v1/engine/{async_llm,llm_engine,input_processor}.py、engine/protocol.py 与 offloading/scheduler.py。
- **pkvrfs 的处理**：未实现，python/kvs3 中没有 retain 或 kv_hints 相关代码。判定：**不适用（未实现）**。

---

## 二、额外的集成事实（11–25）

### 事实 11：RustFS 1.1.0 GET/HEAD 是否返回 x-amz-meta-* 用户元数据（大小写、过滤规则、大小限制）

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：会返回。GET 与 HEAD 的输出都设置 `metadata = collect_object_metadata_btree(user_defined)`；存储键带 x-amz-meta-、x-rustfs-meta- 或 x-minio-meta- 前缀时会被剥离，x-amz-meta-internal- 开头的键、内部键与标准响应头名会被隐藏；网关按 `'x-amz-meta-' + 后缀` 逐项写响应头，非 ASCII 值做 RFC2047 编码，HTTP 头名为小写。S3 路径上没有用户元数据总量上限检查，网关只在其 fs 参考后端做 2 KB 检查。本层的 kv-* 元数据合计约 0.35 KB，远低于 AWS 的 2 KB 上限。
- **主要证据**：rustfs-1.1.0 rustfs/src/app/object/get.rs:5092、head.rs:944；rustfs/src/storage/options.rs:954-980；crates/utils/src/obj/metadata.rs:24-65；rustfs/gateway@616a885 generated/codec/ops/get_object.rs:319-322、head_object.rs:315-317；crates/core/src/codec/response.rs:150-172；crates/fs/src/records.rs:224-234。
- **pkvrfs 的处理**：PUT 时统一转小写并加 x-amz-meta- 前缀（crates/kvs3-engine/src/put.rs:93-109；crates/kvs3-common/src/s3/http1.rs:473-482）；读侧按小写名比对（verify.rs:61-88；kvcat reconcile.rs:19-23）；kv- 前缀不会与 internal- 冲突。判定：**正确**。

### 事实 12：RustFS 对本层对象的 GET（含 404/5xx 错误响应）是否总是定长、从不 chunked

- **结论**：证实（VERIFIED_TRUE）。核验者同意，并补充重试细节。
- **答案**：三种情况都定长——成功 GET 的 content_length 恒被设置，编码器据此写出 content-length 头；错误响应 render() 对 XML 错误体显式写 Content-Length，无响应体的状态用 Body::empty；压缩层只对带 Accept-Encoding 的请求生效。HTTP/1.1 下，带显式 Content-Length 的流式体按定长分帧；服务端若在传输中途出错只能断开连接，客户端看到的是 ShortBody。
- **主要证据**：rustfs-1.1.0 rustfs/src/app/object/get.rs:5059；rustfs/gateway@616a885 generated/codec/ops/get_object.rs:196-200；crates/gateway/src/render.rs:418-444；rustfs-1.1.0 rustfs/src/server/compress.rs。
- **核验补充**：http1.rs:172-181 中，池化连接首次失败会清池并换新连接重试一次，所以只有新连接上的中途断开才会以 ShortBody 上抛；get.rs:105-111 把它记为 corrupt（docs/ops-runbook.md:27-28 记录过因此产生的墓碑）。
- **pkvrfs 的处理**：http1.rs:248-267 拒绝 chunked 与缺长度的响应，与服务端行为一致；但 get.rs:105-111 把 ShortBody 等归为 corrupt 并上报，传输中断被当成数据损坏，有效对象因此被删（REVIEW_REPORT C-1、C-2）。判定：**部分正确**。

### 事实 13：RustFS 是否接受明文 HTTP 上的 UNSIGNED-PAYLOAD；如何处理未签名的 x-amz-* 头

- **结论**：证实（VERIFIED_TRUE）——接受 UNSIGNED-PAYLOAD；未签名的 x-amz-* 头会被拒绝。核验者同意。
- **答案**：RustFS 1.1.0 的签名层把 UNSIGNED-PAYLOAD 解析为 PayloadMode::Unsigned，代码中没有按是否 TLS 区分的限制；头签名请求缺少 x-amz-content-sha256 时按 PayloadMode::Empty 处理；请求中存在未列入 SignedHeaders 的 x-amz-* 头时返回 403，s3s 中也是同样的规则。
- **主要证据**：rustfs/gateway@616a885 crates/sig/src/mode.rs:36、289-290、320-325；crates/gateway/src/payload_header.rs:164-171；rustfs-1.1.0 crates/e2e_test/src/negative_sigv4_test.rs:992-1010；s3s@5761ddf crates/s3s/src/ops/signature.rs:95-111、895-903。
- **核验补充**：e2e negative_sigv4_test.rs:990-1011 中未签名的 x-amz-copy-source 返回 403 AccessDenied；sigv4.rs:208-217 签入映射中除 authorization 外的全部头。
- **pkvrfs 的处理**：引擎设置 `x-amz-content-sha256: UNSIGNED-PAYLOAD`，并把请求头映射中的全部头（host、x-amz-date、x-amz-content-sha256、x-amz-meta-*、content-type、content-md5）列入 SignedHeaders（sigv4.rs:208-217、262-309；http1.rs:362-396）；Content-Length 与 Connection 在签名之后追加，但它们不属于 x-amz-*，不受该规则约束。判定：**正确**（UNSIGNED-PAYLOAD 带来的完整性弱点见 REVIEW_REPORT SE-3，属于设计取舍而非兼容性问题）。

### 事实 14：DeleteObjects 是否需要 Content-MD5 或 x-amz-checksum-*；返回语义

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：需要，且属于 httpChecksumRequired：既没有 Content-MD5 也没有 x-amz-checksum-* 时，在读取请求体之前就返回 400；只有 x-amz-sdk-checksum-algorithm 不算满足。返回语义：单批上限 1000 个键，超出返回 MalformedXML；每个键在结果中恰好出现一次，要么在 Deleted 中，要么在 Error 中；支持逐对象的强 ETag 条件。
- **主要证据**：rustfs/gateway@616a885 crates/core/src/ops/delete_objects.rs:26-35；crates/core/src/codec/value.rs:535-575（require_integrity）；rustfs-1.1.0 rustfs/src/app/object/delete.rs:161-175。
- **pkvrfs 的处理**：crates/kvs3-common/src/s3/http1.rs:507-525 发送 base64(MD5(body)) 作为 Content-MD5，批大小 ≤1000（crates/kvs3-kvcat/src/gc.rs:173），这部分正确；但结果的解析与使用有误——把 `<Error><Key>` 也当作已删除，HTTP 200 即 purge 整批（REVIEW_REPORT C-7 / F7-11）。判定：**部分正确**。

### 事实 15：lockless 桶上同键并发 PUT 的可见性

- **结论**：证实（VERIFIED_TRUE）。核验者同意，并补充一点。
- **答案**：lockless 桶上 Put/Get/Head 不取分布式锁，也不从磁盘读桶元数据；同键写入不串行，并发提交相同字节也可能使对象失去读 quorum，直到被重写或 heal；读不与并发的覆盖或删除隔离；一旦需要复制，PUT 回退到加锁路径。
- **主要证据**：ext-P5/lockless_cache_1.1.0.rs:15-34；rustfs-1.1.0 rustfs/src/app/object/put.rs:2088-2100、2523-2526。
- **核验补充**：claim TTL 只有 60 s（crates/kvs3-engine/src/config.rs:11），而 PUT 作业在 put_sem 上无超时等待（put.rs:84）。积压超过 60 s 时，claim 会在真正 PUT 之前过期，即使 kvcat 正常，也可能重新出现同键并发写。
- **pkvrfs 的处理**：设计用 kvcat claim 防止竞写——claim 成功才 PUT，结果为 exists/busy/tombstoned 时跳过（put.rs:33-62）；但 kvcat 不可达或 200 ms 超时时 claimed=None，退化为本地 presence 判重（put.rs:63-73），此时多个实例会对同一个新共享前缀并发 PUT，可能产生不可读对象；随后的 GET 失败经 C-1 被墓碑删除，相当于以删除来自愈，期间这些键持续失败。判定：**部分正确**（REVIEW_REPORT I-8）。

### 事实 16：RustFS 的时钟偏差容忍窗口

- **结论**：证实（VERIFIED_TRUE）——过去与未来方向各 15 分钟。**核验者对原调查的「pkvrfs 实现正确」判定提出更正：窗口结论成立，但实现的处理应判为不正确。**
- **答案**：SkewWindow::DEFAULT 等于 MAX = 15×60 s；超出窗口返回 403 RequestTimeTooSkewed。
- **主要证据**：rustfs/gateway@616a885 crates/sig/src/clock.rs:126-147、280-292；rustfs-1.1.0 crates/e2e_test/src/negative_sigv4_test.rs:1407-1427。
- **核验证据**：clock.rs:138-147（DEFAULT 为前后各 15 min）；e2e negative_sigv4_test.rs:1407-1428（超出窗口返回 403 RequestTimeTooSkewed）；但实现对这个 403 的处理是 get.rs:125-131 按 corrupt 上报、且不计入熔断，kvcat 随即墓碑并删除。
- **pkvrfs 的处理**：引擎在每次 call() 尝试时用当前系统时间签名（crates/kvs3-common/src/s3/sigv4.rs:41-50；http1.rs:383-394），依赖 chrony 对时（设计 §8.3）。原调查据此判为正确；核验更正：一旦某实例时钟偏差超过 15 min，它的每个 GET 都返回 403，被当作 corrupt 上报，导致全舰队墓碑并在约 60 s 后删除有效对象——后果是批量删除，而不是 MISS。判定：**不正确**（核验更正；REVIEW_REPORT C-2 / F7-M-02）。

### 事实 17：vLLM v0.35.0 对二级层 lookup() 的调用——对哪些键、多频繁

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - 调用链：调度器每次考察一个等待中的请求，都会调用 get_num_new_matched_tokens；连接器每次都先 update_offload_keys，再重新执行 _lookup。
  - 扫描规则：全注意力组从 start_chunk_idx = GPU 已命中 token 数 // tokens_per_chunk 开始，按前缀顺序逐键调用 manager.lookup，遇 MISS 即停，HIT 与 HIT_PENDING 都继续往后扫；滑窗组从末尾倒序扫描。
  - 进入二级层的条件：manager.lookup 只在 CPU 主层 MISS 时才调用 tier.lookup；二级层 HIT 时立即 _initiate_promotion 预占槽位并返回 HIT_PENDING；主层满时返回 MISS。
  - 典型频率：一个 128K token、2048 块、全部在 S3 的请求，首次被考察的那一步就对全部 2048 个键调用 tier.lookup 并全部发起晋升；此后到晋升完成为止，主层都返回 HIT_PENDING，不再进入本层。完全未缓存的请求每次考察只调用 1 次（首键即 MISS）。
- **主要证据**：vllm-0.35.0 vllm/v1/core/sched/scheduler.py:1183-1205；vllm/distributed/kv_transfer/kv_connector/v1/offloading/scheduler.py:443-473、475-517、613-630、914-990；vllm/v1/kv_offload/tiering/manager.py:758-812、823-875。
- **核验补充**：_maybe_process_finished_jobs 每步至多执行一次（tiering/manager.py:545-555）；指标名 vllm:kv_offload_tiering_lookup_sync_delay_seconds 见 tiering/base.py:56，按块、按层记录（tiering/metrics.py:318-337）。
- **pkvrfs 的处理**：决策按 (req, key) 缓存（vllm_tier.py:203-226），截断按位置判断，符合上述调用模式；但每次调用的固定成本偏高：read_ready 要拿两把互斥锁；maybe_present 每次全表 prune absent 集合；首个键还要做一次覆盖全部键的 contiguous_present（policies.py:63-68）。判定：**部分正确**（REVIEW_REPORT EF-1、EF-11、ZC-7）。
- **需执行的测量**：读取 `vllm:kv_offload_tiering_lookup_sync_delay_seconds{tier=RustFSKVTier}` 直方图（每块 lookup 的阻塞时间）。通过标准：p99 ≤10 µs/块；单个 2048 块请求首轮合计 ≤4 ms。

### 事实 18：v0.35.0 是否在 store JobResult 返回之前一直 pin 住级联源槽位

- **结论**：证实（VERIFIED_TRUE）。核验者同意，并做小修正。
- **答案**：是。complete_store 对每个接收写入的层调用 create_store_job → `primary_tier.prepare_read(keys)`，把 ref_cnt 加一；直到该层的 get_finished_jobs 返回对应的 JobResult，_process_finished_jobs 才调用 complete_read 解 pin。非晋升作业不得携带 deferred_release。
- **主要证据**：vllm-0.35.0 vllm/v1/kv_offload/tiering/manager.py:173-181、1104-1113、1121-1147、646-662。
- **核验小修正**：put.rs:80-87 是先 read_slot 复制整行、再等待 put_sem，而不是「直到发 HTTP 前才 read_slot」。这仍在 pin 窗口内，安全性结论不变，但每个等待中的作业都持有一份行大小的拷贝（REVIEW_REPORT ZC-5、C-12）。
- **pkvrfs 的处理**：PUT 作业逐键 read_slot，依赖的正是这个 pin；作业的全部键处理完才推送 Completion（crates/kvs3-engine/src/lib.rs:848-859），所以正常路径安全；所有键被过滤时立即返回 success/0 B 解 pin（vllm_tier.py:250-255）。这一安全性会被 drain 超时（SA-1 / F7-03）与关机路径（SA-2 / F7-08）破坏。判定：**部分正确**。该契约同时保证了「PUT 直接从槽位发送」的零拷贝方案是安全的（REVIEW_REPORT 1.6）。

### 事实 19：失败晋升的槽位是否被立即释放、此后不再以该键被读取

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：是，失败晋升的槽位会立即释放。不带 deferred_release 时，_complete_promotion 对失败键调用 `complete_write(failed, success=False)`：CPU 管理器 policy.remove 并 _free_chunk，槽位立即回到空闲池，该键之后 lookup 为 MISS。部分成功时，successful_keys 必须是原键集合的子集。槽位随即可能被新的 GPU→CPU 存储或新的晋升复用，所以层在上报失败之后绝不能再写这些槽位；如果可能有迟到写入，必须返回 deferred_release。
- **主要证据**：vllm-0.35.0 vllm/v1/kv_offload/tiering/manager.py:557-607；vllm/v1/kv_offload/cpu/manager.py:495-522。
- **pkvrfs 的处理**：引擎在作业内全部 fetch 用 join_all 结束后才推送 Completion（get.rs:165-195；lib.rs:836-846）；截止期检查在写槽位之前（get.rs:151-156），HTTP 路径没有迟到写入，这部分正确；引擎从不产生 deferred_release（rdma.rs 只是桩）；例外是 drain 超时与关机路径（SA-1、SA-2）。判定：**部分正确**。该契约同时说明「GET 直写槽位」的零拷贝方案是安全的（REVIEW_REPORT 1.6）。

### 事实 20：NONE_HASH 在 tier 构造时与首个请求时是否可用

- **结论**：证实（VERIFIED_TRUE）——构造时不可用，首个请求时可用。核验者同意。
- **答案**：v0.35.0 的 EngineCore 先构造 Scheduler（连接器 → TieringOffloadingSpec.get_manager → 构造本层），之后才调用 init_none_hash(caching_hash_fn)；在此之前 kv_cache_utils.NONE_HASH 只是一个类型注解，getattr 取不到值。请求只能在 EngineCore 初始化完成后到达，因此首个 on_new_request 时已经可用。种子：设置了 PYTHONHASHSEED 时用它；否则对密码学哈希算法使用固定种子 'vllm-none-hash'。
- **主要证据**：vllm-0.35.0 vllm/v1/engine/core.py:205-213 与 254-261；vllm/v1/core/kv_cache_utils.py:102-156。
- **pkvrfs 的处理**：compat.none_hash 懒取，并在首个 on_new_request 时调用 verify_nonehash（python/kvs3/compat.py:48-50；vllm_tier.py:174-177），时序正确；但核对本身不生效——fp 只写本地、不回注 kvcat（REVIEW_REPORT C-13 / F7-12）。判定：**部分正确**。

### 事实 21：kv_load_failure_policy 对 OffloadingConnector 的语义

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：默认值为 fail。它只作用于 worker 上报的 CPU→GPU 加载失败（invalid_block_ids）：fail 直接以错误结束请求；recompute 重排并重算失败的块。另外，OffloadingConnector 收到失败的 load 作业时会置 load_failed，该请求此后（包括抢占之后）不再从卸载缓存加载。S3→CPU 晋升失败只会执行 complete_write(False)，下次 lookup 为 MISS 后正常重算，不会触及这个策略。
- **主要证据**：vllm-0.35.0 vllm/config/kv_transfer.py:117-120；vllm/v1/core/sched/scheduler.py:204-205、2444-2450、4041-4067；offloading/scheduler.py:964-972、1570-1579；tiering/manager.py:602-607。
- **pkvrfs 的处理**：部署模板设置 recompute（deploy/vllm/llama31-70b.json:4），kvs3-lint 会校验（python/kvs3/tools/lint.py:33-34）；这对处理 GPU DMA 失败是必要的，S3 失败本身并不依赖它。判定：**正确**。

### 事实 22：v0.35.0 对自定义 SecondaryTierManager 的构造契约与 drain_jobs 契约

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - 构造契约：SecondaryTierFactory.create_secondary_tier 复制层配置，弹出 type、module_path、backpressure 三个键；用 backpressure 构造 detector（短类名从 tiering.backpressure 模块解析）；其余键全部作为关键字参数传给构造函数。在此之前，TieringOffloadingSpec 已把顶层与层级的 backpressure 配置合并。
  - drain_jobs 契约：必须阻塞到每个已提交作业完成或失败；不得中止进行中的拷贝；返回前必须置位所有 deferred_release；reset_cache 在 drain_jobs 返回后随即 `assert not self._jobs`。
- **主要证据**：vllm-0.35.0 vllm/v1/kv_offload/tiering/factory.py:61-97；tiering/spec.py:358-382；tiering/base.py:408-426；tiering/manager.py:1316-1324。
- **核验补充**：pkvrfs python/kvs3/config.py:15-20 的 _TOP_KEYS 覆盖了工厂传入的剩余键。
- **pkvrfs 的处理**：构造——vllm_tier.py:57-92 从 detector 属性重建 backpressure 并做未知键校验，能正确接受真实工厂的调用形态（其中公开属性名在 v0.35.0 上不存在，实际靠私有属性 _high/_low/_failure_threshold 回退，见 REVIEW_REPORT I-4）。drain——等待上限只有 21 s，违反契约（SA-1 / F7-03）。判定：**部分正确**。

### 事实 23：v0.35.0 OffloadingSpec / ReqContext 是否提供本层读取的属性（tokens_per_chunk、tp_size、instance_id、mla_single_copy、num_prompt_tokens、max_load_tokens、max_offload_tokens）

- **结论**：部分证实（PARTIAL）——多数属性不存在。核验者同意，并补充算术。
- **答案**：
  - OffloadingSpec 只有 config、extra_config、tokens_per_block、tokens_per_hash、blocks_per_chunk、kv_events_config 等属性；没有 tokens_per_chunk、tp_size、instance_id、mla_single_copy。对应信息分别在 config.parallel.tp_size、config.engine_id、replicated_layout 中。
  - ReqContext：_VllmReqContext 在 on_new_request 时已能给出 num_prompt_tokens，因为 _req_status 先于 manager.on_new_request 写入；没有 max_load_tokens 与 max_offload_tokens 属性，二者由连接器从 kv_transfer_params 解析；max_load_tokens=0 时，连接器在调用 lookup 之前就返回 0。
- **主要证据**：vllm-0.35.0 vllm/v1/kv_offload/base.py:101-149、809-842；vllm/v1/kv_offload/config.py:86-142；offloading/scheduler.py:131-158、547-551、594-596、894-907；offloading/state.py:296-317。
- **核验补充**：kv_offload/config.py:96 tp_size 位于 config.parallel；TierConfig 的 _TOP_KEYS（python/kvs3/config.py:15-20）也不接受 tp_size/instance_id，用户无法配置。算术：32K token = 512 块 × 20 MiB = 10.7 GB，H2D 项 10.7/25 = 0.43 s，TP8 时应为 0.054 s，多估约 0.38 s。
- **pkvrfs 的处理**：vllm_tier.py:95-104 用 getattr 回退——tokens_per_chunk 由 tokens_per_hash × blocks_per_chunk 推出（单组或统一块大小时正确）；tp_size 恒为 1，使读准入 ETA 中的 H2D 项被高估 TP 倍（policies.py:88-89），例如 70B TP8、32K 前缀多估约 0.38 s；mla_single_copy 恒为 False；instance_id 为 `f'inst-{id(self)}'`，每个进程随机，kvcat 的 claim owner / 心跳 id 无法对应到主机；request_state.py:57-76 对 num_prompt_tokens 与 max_offload_tokens 的处理正确。判定：**部分正确**（REVIEW_REPORT I-4、I-5）。

### 事实 24：deploy/rustfs 中使用的 RustFS 1.1.0 环境变量是否存在、是否生效

- **结论**：部分证实（PARTIAL）——变量都存在，但卷配置不会生效。核验者同意。
- **答案**：rustfs.env 中的 11 个变量在 1.1.0 源码中都存在：ERASURE_SHARD_BYTES、LOCKLESS_CACHE_BUCKETS、OBJECT_ETAG_MD5_OFFLOAD_MIN_BYTES 在 crates/config/src/constants/object.rs；RUNTIME_WORKER_THREADS、OBJECT_DATA_CACHE_FILL_ON_PUT、OBJECT_FILE_CACHE_RECLAIM_READ_ENABLE 在 constants/runtime.rs；OBJECT_DIRECT_IO_WRITE_ENABLE 在 crates/ecstore/src/disk/local.rs。但 RUSTFS_VOLUMES 会被 ExecStart 中的位置参数 /mnt 覆盖。
- **主要证据**：rustfs-1.1.0 中 rg 命中 crates/config/src/constants/{object,runtime}.rs、crates/ecstore/src/disk/local.rs、crates/utils/src/envs.rs；rustfs/src/config/cli.rs:39-47、1505-1511；上游 deploy/build/rustfs.service:24（`rustfs server`）。
- **核验补充**：cli.rs:39-73 把 `rustfs <volume>` 改写为 `rustfs server <volume>`；cli.rs:1503-1510 中 env 只在命令行缺省时生效。
- **pkvrfs 的处理**：deploy/rustfs/rustfs.service:8 的 ExecStart 为 `rustfs /mnt`，卷配置被覆盖，RustFS 以单卷运行或因 ERASURE_SET_DRIVE_COUNT=10 与卷数不符而启动失败（REVIEW_REPORT I-10 / F7-09）。判定：**部分正确**。

### 事实 25：实例 IAM 策略是否满足引擎在 kvcat 不可达时的 S3 回退，以及熔断探针的需要

- **结论**：否定（VERIFIED_FALSE）——不满足。核验者同意，并做补充。
- **答案**：instance-policy.json 只授予三类权限：kv-*/kv/* 的 Get/Put，kv-*/_ns/* 的 Get，kvcat-meta/* 的 Get。引擎在 kvcat 注册失败时会 PUT `_ns/<ns_id>.json`，这会得到 403 → initial_init 失败并无限退避，冷层在 kvcat 恢复前一直不就绪，与设计 §4.3「kvcat 不可达时改为读写 _ns/<ns_id>.json」不符。熔断半开探针 HEAD 的正是同一个对象，而该对象在正常路径上从不存在。另外，kvcat-meta 快照回退使用硬编码桶名 kvcat-meta，必须与 kvcat 配置中可改的 kvcat_meta_bucket 保持一致。
- **主要证据**：pkvrfs deploy/iam/instance-policy.json:4-22；crates/kvs3-engine/src/lib.rs:377-381、422-442、785-794。
- **核验补充**：lib.rs:533-550 initial_init 退避重试；lib.rs:785 熔断探针 HEAD 的正是 `_ns/<ns>.json`；deploy/iam/kvcat-policy.json:43-52 授予 kvcat 写 _ns/* 的权限，但 kvcat 代码从未写过。
- **pkvrfs 的处理**：引擎侧回退写入与熔断探针都依赖这条 IAM 不允许、或正常路径下不存在的对象。判定：**不正确**（REVIEW_REPORT C-6、I-9、I-10）。

---

## 三、小结

- **与 RustFS 的协议层集成**：发送侧基本正确——元数据头大小写与前缀（事实 11）、UNSIGNED-PAYLOAD 与 SignedHeaders（事实 13）、DeleteObjects 的 Content-MD5 与批大小（事实 14）、拒绝 chunked/缺长度响应（事实 12）。问题集中在对错误的分类与处理：传输截断、4xx（包括时钟偏差导致的 403）被当作数据损坏上报并触发删除（事实 4、12、16 → C-1、C-2），DeleteObjects 的逐键错误被忽略（事实 14 → C-7），lockless 桶上的并发写前提未被满足（事实 2、15 → I-8）。
- **与 vLLM v0.35.0 的契约**：对 lookup 调用模式、store 源槽位 pin、失败晋升释放、NONE_HASH 时序的理解是正确的（事实 17–20），这也保证了零拷贝改造在契约上可行；但 drain 契约（事实 22 → SA-1）、OffloadingSpec 属性（事实 23 → I-4、I-5）、预取连接器的导入路径与探测键（事实 7 → I-6）、warm-up 的优先级与卸载限制（事实 8 → I-11）与真实 vLLM 不符，且这些问题都被 tests/mock_vllm 掩盖（REVIEW_REPORT TS-1）。
- **部署层**：实例 IAM（事实 25）、rustfs.service 的卷参数（事实 24）、bucket-init 对 curl ≥8.0.0 的依赖（事实 5）、obj-baseline 的 client 参数（事实 1）会分别让 S3 回退、RustFS 存储布局、桶级 durability/ETag 设置与 P0 基线失效（REVIEW_REPORT I-10）。
- **仍需实测**：事实 2（删除吞吐、条件 PUT 竞争）、3（file-sync/strict 吞吐与每 GET 内存）、4（引擎单实例 ≥10 GB/s）、6（RDMA 互通与注册耗时）、9（600 万对象对账耗时）；事实 17 给出的 lookup 阻塞时间直方图可直接作为验收指标。
