# pkvrfs 事实调查更新（第二轮）

- 对象：https://github.com/ipconfiger/pkvrfs ，提交 32b6a4e7b8，对照第一轮提交 5018d01a28。
- 报告日期：2026-12-22。配套文件：`REVIEW_REPORT_R2.md`（第二轮评审报告）。第一轮事实调查见 `../pkvrfs-review/FACTS.md`（共 25 项）。
- 方法：
  - F7 调查者复查了第一轮的 20 项事实，并新增 10 项（26–35）。依据是 vLLM v0.35.0 源码、vLLM main 快照（2026-12-20）、RustFS 1.1.0 源码及其网关 616a885、RustFS 文档与 PR。
  - 随后由独立核验者逐项复核。核验者对 30 项全部同意原判定；第 20 项更正了 F7 的附注；第 1、2、9、16、24、25、30 项有核验补充。这些都已写入各条目。
  - 第 6、10、11、13、21 项本轮未复查，标为「沿用第一轮」。整理时我核对了相关代码文件在新快照中是否变化，结果写在第三节。
- 环境限制：无法运行任何程序。凡标为「需实测」的结论都只能静态推断，条目末尾给出应执行的测量和通过标准。
- 结论标签：**证实**（VERIFIED_TRUE）、**否定**（VERIFIED_FALSE，即问题所问的前提不成立）、**部分证实**（PARTIAL）、**需实测**（NEEDS_MEASUREMENT）。
- 「pkvrfs 的处理」按新快照判定：正确 / 部分正确 / 不正确 / 不适用。判定为不正确或部分正确的，都对应 REVIEW_REPORT_R2.md 中的问题编号（R2-xx 或第一轮编号）。
- 引用格式：pkvrfs 文件写仓库相对路径加行号，第一轮快照标 old:；`vllm-0.35.0 …`、`vllm-main …`、`rustfs-1.1.0 …`、`gateway@616a885 …` 指参考源码。

## 总表

| # | 问题（简述） | 第一轮结论（处理） | 第二轮结论 | 核验 | pkvrfs 的处理（新快照） | 需实测 | 关联问题 |
|---|---|---|---|---|---|---|---|
| 1 | NIXL OBJ/aws-sdk-cpp 是否折叠 `//` 与前导 `/`；P0 基线是否需要 NormalizedObjTier | 证实（部分正确） | 证实，结论不变 | 同意。补充：bucket-init 在第一个桶就退出，kv-baseline 实际不会由脚本创建 | **正确**：obj-baseline 已去掉 client | G0-8 键名实测 | I-10、R2-13 |
| 2 | lockless 桶上条件 PUT 与条件删除的语义；删除吞吐 | 部分证实（部分正确） | 部分证实。新部署不再用 lockless；DeleteObjects 不带条件 | 同意。复算：一轮 GC 约 64.5 万个对象，约 31.5 min | 部分正确：Error 解析顺序错 | 普通桶删除吞吐 | C-7、I-8、R2-09 |
| 3 | file-sync 与 strict 的吞吐差异；2 MiB shard 下每个 GET 的内存 | 需实测（部分正确） | 需实测。部署侧比第一轮更差 | 同意 | **不正确**：桶级 file-sync 设不上 | A/B 基准 | R2-13 |
| 4 | 引擎单实例 GET 能否 ≥10 GB/s；RustFS GET 是否总是定长 | 部分证实（部分正确） | 部分证实。定长结论不变，吞吐需实测 | 同意 | 部分正确：错误分类已正确，但仍有多次用户态遍历 | 引擎微基准 | ZC-1～ZC-4、EF-3、R2-18 |
| 5 | admin API 的 SigV4 service 名与 curl 写法 | 部分证实（部分正确） | 部分证实。签名写法正确，但请求体被删掉了 | 同意。补充：RustFS 文档示例带 -d | **不正确** | admin PUT 回读 | I-10、R2-13 |
| 6 | RDMA 元数据头；NIXL 互通；/dev/shm 注册耗时 | 部分证实（不适用） | 沿用第一轮（本轮未复查） | — | 不适用：rdma.rs、verify.rs 与第一轮相同 | 互通与注册耗时 | ST-4 |
| 7 | vLLM 中按连接器名判断的逻辑；HOL 行为 | 证实（不正确） | 证实，复查后不变 | 同意 | 不正确：connector.py 未改 | — | I-6 |
| 8 | warm-up 请求的 priority；DP 路由头 | 证实（不正确） | 证实，复查后不变 | 同意 | 不正确：warmup.py 未改 | — | I-11 |
| 9 | 600 万对象下 LIST/HEAD 的性能（重启对账耗时） | 需实测（部分正确） | 需实测。对账已改为后台执行 | 同意。补充：持久化状态被静默跳过时，HEAD 数会退回全量 | 部分正确 | LIST/HEAD 与重启计时 | C-9、R2-30 |
| 10 | cpu.retain 能否经 HTTP 请求传入 | 否定（不适用） | 沿用第一轮（本轮未复查） | — | 不适用：仍无相关代码 | — | — |
| 11 | GET/HEAD 是否返回 x-amz-meta-* | 证实（正确） | 沿用第一轮（本轮未复查） | — | 正确：相关代码未改 | — | — |
| 12 | GET（含错误响应）是否总是定长、从不 chunked | 证实（部分正确） | 证实，结论不变 | 同意 | **正确**：截断与缺长度归为 transient，不再上报 | — | C-1、C-2 |
| 13 | 明文 HTTP 上的 UNSIGNED-PAYLOAD；未签名的 x-amz-* 头 | 证实（正确） | 沿用第一轮（本轮未复查） | — | 正确：sigv4.rs 未改 | — | SE-3 |
| 14 | DeleteObjects 是否需要 Content-MD5；返回语义 | 证实（部分正确） | 证实。补充：不存在的键归入 Deleted；Error 子元素有固定顺序 | 同意 | 部分正确：purge 决策正确，但解析依赖元素顺序 | — | C-7、R2-09 |
| 15 | lockless 桶上同键并发 PUT 的可见性 | 证实（部分正确） | 证实。前提已满足 | 同意 | **正确** | — | I-8 |
| 16 | RustFS 的时钟偏差容忍窗口 | 证实（不正确，经核验更正） | 证实，窗口不变 | 同意。补充 PUT 与探针遇到 403 时的行为 | **正确**：403 不再导致删除 | — | C-2 |
| 17 | vLLM 对二级层 lookup() 的调用对象与频率 | 证实（部分正确） | 证实 | 同意 | 部分正确：已改为读锁，但调用结构未变 | lookup 阻塞时长直方图 | EF-1、EF-11、ZC-7 |
| 18 | store 作业返回 JobResult 之前，级联源槽位是否一直被 pin | 证实（部分正确） | 证实 | 同意 | **正确**：从槽位直接发送，drain/close 都等作业结束 | — | ZC-5、SA-1、SA-2 |
| 19 | 晋升失败的槽位是否立即释放、此后不再以该键被读取 | 证实（部分正确） | 证实 | 同意 | **正确** | — | SA-1、SA-2 |
| 20 | NONE_HASH 在 tier 构造时、在首个请求时是否可用 | 证实（部分正确） | 证实 | 同意。更正 F7 附注：重新注册在心跳成功的分支里，走 S3 回退只是边缘情况 | **正确**：fp 已回注 kvcat | — | C-13、R2-06 |
| 21 | kv_load_failure_policy 的语义 | 证实（正确） | 沿用第一轮（本轮未复查） | — | 正确：模板仍为 recompute | — | — |
| 22 | 自定义 SecondaryTierManager 的构造契约与 drain_jobs 契约 | 证实（部分正确） | 证实 | 同意 | **正确**（drain 部分）；构造侧见事实 23 | — | SA-1、R2-37 |
| 23 | OffloadingSpec/ReqContext 是否提供本层读取的属性 | 部分证实（部分正确） | 部分证实，复查后不变 | 同意 | 部分正确：未改 | — | I-4、I-5 |
| 24 | RustFS 环境变量是否存在、是否生效 | 部分证实（部分正确） | **证实**：卷配置现已生效 | 同意。补充：本仓库的单元缺少上游的 notify-reload 与 RestartSec | 正确 | — | I-10、R2-14 |
| 25 | 实例 IAM 能否满足 S3 回退与熔断探针 | 否定（不正确） | **部分证实**：探针与快照回退满足，register 回退不满足 | 同意。补充：snap-latest 不存在时，快照回退同样得到 403 | 部分正确 | — | C-6、I-10、R2-12 |
| 26 | ListObjectsV2 探针需要的权限，以及 IAM 是否授予 | 新增 | 证实 | 同意 | 正确 | 账号权限核对 | C-6 |
| 27 | DeleteObjects XML 的形状与新解析器是否匹配 | 新增 | 证实 | 同意 | 部分正确 | 抓包确认 Error 子元素顺序 | R2-09 |
| 28 | 对缺失对象的 GET/HEAD 返回 403 还是 404 | 新增 | 证实 | 同意 | **不正确** | 用最小权限账号做 head/get | R2-12 |
| 29 | 普通桶上同键并发 PUT 的可见性与开销 | 新增 | 证实（开销需实测） | 同意 | 正确 | 普通桶与 lockless 桶对比基准 | I-8 |
| 30 | 移除 30 天 ILM 后是否还有泄漏路径 | 新增 | 部分证实 | 同意。补充：桶错配不只是泄漏，还会持续淘汰本桶的有效对象 | 部分正确 | 未 publish 对象的收编测试 | R2-31 |
| 31 | 普通桶上 If-None-Match:* 的处理 | 新增 | 证实 | 同意 | 不适用：未使用 | 1000 轮竞争测试 | — |
| 32 | RustFS 侧是否使用 kvcat 的 Bearer 令牌 | 新增 | 证实：不使用 | 同意 | 正确 | — | SE-1、R2-24 |
| 33 | kvcat-meta 中存放哪些对象，IAM 是否覆盖 | 新增 | 证实 | 同意 | 部分正确：`_epoch.json` 未被授权 | — | R2-10、R2-01、R2-29 |
| 34 | admin PUT 是否要求 JSON 请求体；GET 回读能否用于校验 | 新增 | 证实 | 同意 | **不正确** | — | R2-13 |
| 35 | file-sync 模式的掉电语义与 `_epoch.json` 的关系 | 新增 | 证实 | 同意 | 部分正确：默认安全，但文档示例有隐患 | 回读 kvcat-meta 的 durability | R2-13、R2-01 |

处理判定的变化：

- 改为「正确」的 9 项：事实 1、12、15、16、18、19、20、22、24。
- 由「不正确」改为「部分正确」：事实 25。
- 由「部分正确」变为「不正确」：事实 3、5，原因都是 bucket-init 的回归。
- 本轮新增 10 项中，判为不正确的 2 项：事实 28、34。

---

## 一、复查的第一轮事实（20 项）

### 事实 1：NIXL OBJ / aws-sdk-cpp 是否折叠对象键中的 `//` 与前导 `/`；P0 基线是否需要 NormalizedObjTier（G0-8）

- **结论**：证实（VERIFIED_TRUE），与第一轮相同。核验者同意，并做了补充。
- **答案**：
  - SDK 默认不保留路径分隔符，空段会被丢弃，所以基线默认不需要 NormalizedObjTier。
  - 新的 obj-baseline 删除了 client 键，access_mode 改为 readwrite，形态与 v0.35.0 内置 obj 层的构造函数一致。
  - access_key/secret_key 为空时，走 SDK 默认的凭据链。
- **主要证据**：
  - deploy/vllm/obj-baseline.json:13-30：没有 client；:25 `"prefix": ""`；:28 `"access_mode": "readwrite"`。
  - vllm-0.35.0 vllm/v1/kv_offload/tiering/obj/manager.py:133-145 的构造参数；:202 `root_dir = f"{prefix}/" if prefix else ""`。
  - obj/config.py:42-50、:63-70：空凭据不下发。
  - tiering/factory.py:71 弹出 module_path，:91-97 把其余键以 **config 透传，:164-168 注册了 obj。
  - deploy/rustfs/bucket-init.sh:25 的默认列表中包含 kv-baseline。
- **核验补充**：bucket-init 在第一个桶就会退出（R2-13），所以 kv-baseline 实际不会由脚本创建。
- **pkvrfs 的处理**：模板已经可以被 v0.35.0 构造。tools/smoke_keyname 仍只检查字符串，G0-8 仍需在真实 RustFS 上实测。判定：**正确**（第一轮为部分正确）。
- **需执行的测量**：
  - 用 obj-baseline 写入若干块，然后执行 `aws s3api list-objects-v2 --bucket kv-baseline --query 'Contents[].Key'`。
  - 通过标准：键中没有 `//` 和前导 `/`，且 HEAD 命中数与写入数一致。

### 事实 2：lockless 桶上 If-None-Match:* 条件 PUT 与条件 DeleteObjects 的语义，以及删除吞吐

- **结论**：部分证实（PARTIAL），与第一轮相同；对本层的适用范围有变化。核验者同意。
- **答案**：
  - RustFS 的语义不变：
    - lockless 下的条件 PUT 不能当作原子创建使用。
    - DeleteObjects 走加锁路径，需要 Content-MD5，每批最多 1000 个键，逐对象的条件只评估 ETag。
  - 本层的变化：
    - 新部署不再有 lockless 桶，条件 PUT 的问题对本层不再适用。普通桶上的语义见事实 31。
    - DeleteObjects 仍不带条件发送。新解析器对 `<Deleted>` 处理正确，但把 `<Error>` 中的 Code 与 Key 解反了（事实 27、R2-09）。
  - 普通桶的删除吞吐仍需实测：
    - PR #9307 给出对象桶约 341 obj/s。该测试的对象大小未知，只能作量级参考。
    - 按模板参数（usage 0.86→0.75、153.6 TB、EC 1.25、20 MiB 对象），一轮 GC 约 644,531 个对象，按 341 obj/s 约需 1,890 s，即约 31.5 min。
- **主要证据**：
  - deploy/rustfs/rustfs.env:14 `RUSTFS_LOCKLESS_CACHE_BUCKETS=`。
  - crates/kvs3-common/src/s3/http1.rs:566-583：带 content-md5，没有条件元素；:299-356 parse_delete_result。
  - crates/kvs3-kvcat/src/gc.rs:309-355。
  - rustfs-1.1.0 rustfs/src/app/object/put.rs:2091-2100；delete.rs:651-656。
  - ext-P5/pr_9307.json：「Deletes: 1,818 objects/s against 341 on an object bucket」。
- **核验补充**：复算 (0.86−0.75)×153.6e12 ÷ 26,214,400 B（20 MiB×1.25）≈ 644,531 个，÷ 341 obj/s ≈ 1,890 s ≈ 31.5 min。
- **pkvrfs 的处理**：不使用条件 PUT，也不使用条件删除；靠 kvcat 的 claim 和普通桶的写锁避免同键并发；GC 只在 Deleted 或 NoSuchKey 时 purge。判定：**部分正确**（解析器依赖元素顺序，见 R2-09）。
- **需执行的测量**：
  - `warp delete --host <rustfs>:9000 --bucket <普通桶> --obj.size 20MiB --objects 20000 --batch 1000 --concurrent 4`。
  - 通过标准：≥75 obj/s（预期 PUT 速率的 1.5 倍）。同时记录一轮 GC 的删除耗时。

### 事实 3：file-sync 与 strict 在 16–20 MiB 对象上的吞吐差异；2 MiB shard 下每个在途 GET 的内存占用

- **结论**：需实测（NEEDS_MEASUREMENT），与第一轮相同。核验者同意，并确认「部署侧比第一轮更差」。
- **答案**：
  - 静态结论不变：EC 块为 8×2 MiB = 16 MiB；durability 分进程级和桶级两层。
  - 部署侧变差了：bucket-init.sh 设置 durability 的 PUT 不再带请求体，RustFS 返回 400，脚本随即退出。桶级的 file-sync 根本设不上，所有桶都沿用 rustfs.env 的进程级 strict。第一轮的脚本在 curl ≥8 的主机上能设置成功，新脚本在任何主机上都不能。
  - 仓库中仍然没有 file-sync 与 strict 的 A/B 基准。
- **主要证据**：deploy/rustfs/rustfs.env:5 `RUSTFS_DURABILITY_MODE=strict`、:6 `RUSTFS_ERASURE_SHARD_BYTES=2097152`；bucket-init.sh:19、:27；rustfs-1.1.0 rustfs/src/admin/handlers/durability.rs:83-86。
- **pkvrfs 的处理**：所依赖的桶级 file-sync 设置无法生效（R2-13）。判定：**不正确**（第一轮为部分正确）。
- **需执行的测量**：
  1. 两个桶分别设为 file-sync 和 strict，用 `GET /rustfs/admin/v3/bucket-durability/<b>` 回读确认。注意：未设置的桶回读也返回 200，必须检查 mode 字段（事实 34）。
  2. 跑 `warp put --obj.size 20MiB --concurrent 24 --duration 3m` 与 `warp get --obj.size 20MiB --concurrent 256`，记录吞吐、p99 和 RustFS 的 VmRSS。
  3. 通过标准：PUT 吞吐差 <5% 时统一用 strict；ΔRSS/256 ≤64 MiB。

### 事实 4：自研引擎单实例 HTTP GET 能否达到 ≥10 GB/s；RustFS GET 响应是否总是定长

- **结论**：部分证实（PARTIAL）：定长结论不变，吞吐需实测。核验者同意。
- **答案**：
  - 实现上的变化：
    - ShortBody、Chunked、MissingContentLength 改为 transient：计入熔断，不再上报。C-1/C-2 的对应部分已改正。
    - 响应体按 Content-Length 预分配，但仍经 64 KiB 中转缓冲拷进 Vec，再整体算 xxh3，再拷进槽位。
    - 每个 host 的空闲连接仍为 8 条。
  - ZC-1/3/4 已声明延后。
  - 本轮新增的活跃读作业上限是 4 个，下述基准中的「4 个并发作业」恰好测到实例级上限（R2-18、EF-3）。
- **主要证据**：
  - crates/kvs3-common/src/s3/http1.rs:269 `body = Vec::with_capacity(expected.min(1 << 30));`；:275-289 64 KiB 分块读取循环；:51-55 `Self::new(8)`；:407 S3Store 使用 HttpClient::default()。
  - crates/kvs3-engine/src/get.rs:123-130：ShortBody 等 → record_error + FAIL_TRANSIENT；:169-197：verify_get 之后才 write_slot。
- **pkvrfs 的处理**：错误分类与服务端的定长行为一致；数据路径仍有多次用户态遍历。判定：**部分正确**。
- **需执行的测量**：
  1. 与第一轮相同：先写入 4000 个 20 MiB 对象；设置 io.threads=10、max_inflight_reads=32；同时提交 4 个各 512 键的 submit_get 作业，持续 60 s。通过标准：≥10 GB/s，kvs3-io 总 CPU ≤10 核，0 次校验失败。
  2. 补充：再用 ≥5 个并发作业跑一遍，用 `pidstat -t -p <pid> 1` 记录各 kvs3-io 线程的 CPU，用于确认 EF-3 的 WORSE 判定。

### 事实 5：RustFS admin API 的 SigV4 service 名与 curl `--aws-sigv4` 写法

- **结论**：部分证实（PARTIAL）。核验者同意，并补充一点：RustFS 自己的文档示例带有 -d。
- **答案**：
  - 结论不变：service 为 s3，curl 需要 ≥8.0.0。
  - 新脚本加了 curl ≥8.0.0 的检查和状态码检查，但两个 admin PUT 不再带 JSON 请求体。RustFS 1.1.0 对空请求体返回 400 InvalidRequest，check_admin 返回 1，脚本在第一个桶就退出。
  - GET 回读只看是否 200，而对未设置的桶也会返回 200。
- **主要证据**：
  - deploy/rustfs/bucket-init.sh:10 `ADM=(--aws-sigv4 "aws:amz:us-east-1:s3" ...)`；:11-15 版本检查；:19 没有 -d；:27-30。
  - rustfs-1.1.0 rustfs/src/admin/handlers/durability.rs:83-86；etag.rs:84-87；durability.rs:49-55（GET 返回 `mode: Option<String>`）。
  - ext-P5/durability-modes_1.1.0.md:190 的示例带 `-d '{"mode":"file-sync"}'`。
- **pkvrfs 的处理**：签名方式和版本门槛正确，但 admin 调用本身无法成功（R2-13）。判定：**不正确**（第一轮为部分正确）。
- **需执行的测量**：
  - 修好请求体后执行 `curl -v --aws-sigv4 'aws:amz:us-east-1:s3' --user AK:SK -X PUT -H 'content-type: application/json' --data-binary '{"algorithm":"xxh3"}' http://<rustfs>:9000/rustfs/admin/v3/bucket-etag/<b>`。
  - 预期返回 200，GET 回读 algorithm=xxh3；在 curl 7.x 上预期 403。

### 事实 7：vLLM 中是否还有按连接器名判断的逻辑；may_load_async 的队首阻塞（HOL）行为

- **结论**：证实（VERIFIED_TRUE），复查后结论不变。核验者同意。
- **答案**：vLLM 侧结论不变。python/kvs3/connector.py 没有修改，仍从不存在的 `vllm.v1.kv_connector.v1.offloading_connector` 导入；整改记录明确把 I-6 延后。
- **主要证据**：
  - python/kvs3/connector.py:6 `from vllm.v1.kv_connector.v1.offloading_connector import OffloadingConnector`。
  - vllm-0.35.0 中，OffloadingConnector 实际位于 vllm/distributed/kv_transfer/kv_connector/v1/offloading_connector.py；vllm/v1/kv_connector 目录不存在。
  - dev-docs/REVIEW_REMEDIATION_2026-12-22.md：「明确延后：…I-4/I-5/I-6/I-11」。
- **pkvrfs 的处理**：未修改。判定：**不正确**。

### 事实 8：warm-up 请求的 priority 语义；DP 路由头

- **结论**：证实（VERIFIED_TRUE），复查后结论不变。核验者同意。
- **答案**：python/kvs3/tools/warmup.py 没有修改：不发 priority；max_offload_tokens 仍放在请求顶层，会被 vLLM 忽略。I-11 延后。
- **主要证据**：python/kvs3/tools/warmup.py:11-20，其中 `"max_offload_tokens": 0` 位于请求顶层，没有 priority。
- **pkvrfs 的处理**：未修改。判定：**不正确**。

### 事实 9：600 万对象下 RustFS 的 LIST/HEAD 性能，即 kvcat 重启对账所需时间

- **结论**：需实测（NEEDS_MEASUREMENT）。核验者同意，并做了补充。
- **答案**：
  - 已改进：
    - 启动对账改为在绑定端口之后后台执行。
    - 对账只 HEAD 状态未知的键，已知为 Present 或 Tomb 的直接跳过。HEAD 数从「全部非 Present 的键」降为「孤儿数」。
  - 仍未解决：
    - 绑定端口之前，仍同步执行 load_all_persisted 和 load_epoch。前者要下载每个 ns 的完整状态，再做 zstd 解压和 serde_json 解析。
    - 每小时一次的对账仍是串行的：先对 kv/ 做全量 LIST，再逐个 ns LIST。
- **主要证据**：crates/kvs3-kvcat/src/main.rs:100-108 在绑定端口前加载状态与 epoch；:186-202 绑定之后才 spawn reconcile_all。reconcile.rs:91-100 跳过已知的键；:222-251 discover_namespaces 全量 LIST；:253-276。
- **核验补充**：如果持久化状态因 LIST/GET 错误被静默跳过（R2-30），HEAD 数会退回到全部对象。
- **pkvrfs 的处理**：阻塞启动的部分只剩状态加载；LIST 仍是串行的。判定：**部分正确**。
- **需执行的测量**：
  1. 灌入 600 万个 `kv/<ns>/<hh>/<hh>/<hex>-g0.kv` 小对象。
  2. 测量全量翻页 LIST 的时间。
  3. 测量 600 万对象的 state-latest.zst 下载加解析的时间，即绑定端口前的阻塞时间。
  4. 分别在保留与删除持久化状态的情况下，测量 kvcat 从重启到 /v1/healthz 返回 200 的时间。
  5. 通过标准：有持久化状态时 ≤60 s。

### 事实 12：RustFS 对本层对象的 GET（含 404/5xx 错误响应）是否总是定长、从不 chunked

- **结论**：证实（VERIFIED_TRUE），与第一轮相同。核验者同意。
- **答案**：RustFS 侧的结论不变。新引擎把 Chunked、MissingContentLength、ShortBody 都归为 transient：计入熔断，不标 absent，也不上报。传输中断不再导致有效对象被打上墓碑。
- **主要证据**：
  - crates/kvs3-engine/src/get.rs:123-130：`StoreError::Chunked | StoreError::MissingContentLength | StoreError::ShortBody { .. } => { inner.metrics.verify_fail("len"); … record_error(now_s, elapsed); return FAIL_TRANSIENT; }`。
  - http1.rs:247-266：拒绝 chunked 和缺少长度的响应。
- **pkvrfs 的处理**：与服务端行为一致，误删的路径已经移除。判定：**正确**（第一轮为部分正确）。

### 事实 14：DeleteObjects 是否需要 Content-MD5 或 x-amz-checksum-*；返回语义

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - 需要校验头（属于 httpChecksumRequired）。每批最多 1000 个键；每个键在结果中恰好出现一次，要么在 Deleted 中，要么在 Error 中。
  - 补充两点：
    - 无条件删除时，不存在的键以 `<Deleted>` 返回，不会出现 NoSuchKey 的 Error。
    - RustFS 布局下，`<Error>` 的子元素按 Code、Key、Message 的顺序排列。
  - 新实现仍然发送 Content-MD5，每批 ≤1000 个键，用 quick-xml 区分 Deleted 与 Error，只在 Deleted 或 NoSuchKey 时 purge：
    - Deleted 路径是正确的。
    - Error 路径把 key 和 code 解反了。不过非 NotFound 的错误本来就不该 purge，所以目前不会导致误删。
- **主要证据**：
  - crates/kvs3-common/src/s3/http1.rs:574-580 发送 content-md5；:299-356 解析结果。
  - crates/kvs3-kvcat/src/gc.rs:309-330。
  - rustfs-1.1.0 rustfs/src/app/object/delete.rs:651-656、:1143-1164。
  - gateway@616a885 generated/codec/ops/delete_objects.rs:159-174、:233。
- **pkvrfs 的处理**：purge 的决策正确，但解析器依赖元素顺序（R2-09）。判定：**部分正确**。

### 事实 15：lockless 桶上同键并发 PUT 的可见性

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - RustFS 的 lockless 语义不变：同一个键的写入不串行化，竞争提交可能让对象失去读 quorum。
  - pkvrfs 已满足避免这种情况的前提：
    - 不再使用 lockless 桶。
    - claim 失败或超时时不写入。
    - claim 的 TTL = max(60, put_timeout_ms/1000+10)，覆盖 PUT 作业的总时限（默认 20 s）；kvcat 直接采用请求中带来的 TTL。
- **主要证据**：deploy/rustfs/rustfs.env:12-14；crates/kvs3-engine/src/put.rs:33、:44、:66-82；kvcat state.rs:641；ext-P5/lockless_cache_1.1.0.rs:24-28。
- **pkvrfs 的处理**：前提已满足（普通桶 + 唯一写者），见 I-8 的修复核验。判定：**正确**（第一轮为部分正确）。

### 事实 16：RustFS 的时钟偏差容忍窗口

- **结论**：证实（VERIFIED_TRUE），窗口不变，仍为前后各 15 min。核验者同意，并补充了 PUT 与探针的行为。
- **答案**：
  - GET：新引擎对 200、404 以外的状态（包括 403 RequestTimeTooSkewed），记一次熔断错误并返回 FAIL_CONFIG，既不标 absent，也不上报。后果从「全舰队打墓碑并删除有效对象」，变为「该实例的读熔断打开，相当于全部 MISS」。
  - PUT：遇到 403 同样返回 FAIL_CONFIG，并记一次写熔断错误。
  - 探针：LIST 探针同样得到 403，熔断会一直打开，直到时钟被修正。
  - kvcat 主机自身：如果 kvcat 主机的时钟偏差超出窗口，启动时 GET `_epoch.json` 会得到 403，进程退出。这与 R2-14 是同一条路径，故障是显性的。
- **主要证据**：crates/kvs3-engine/src/get.rs:159-165；put.rs:256-267；lib.rs:932-945；crates/kvs3-kvcat/src/state.rs:962-964；main.rs:102-107。
- **pkvrfs 的处理**：不会再因时钟偏差而删除有效对象。判定：**正确**（第一轮经核验更正为不正确）。

### 事实 17：vLLM 对二级层 lookup() 的调用对象与频率

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - vLLM 侧的调用模式不变。
  - 实现上，maybe_present 和 contiguous_present 改为只取一次 presence 读锁，absent 的过期清理移到每秒运行一次的 timer_loop 中。
  - 但每次 lookup 仍要跨一次 FFI 并取锁；批量化（ZC-7）与 EF-11 都已延后。
- **主要证据**：crates/kvs3-engine/src/lib.rs:1263-1268 `self.inner.presence.read().unwrap().maybe_present(&kid, now)`；:1288-1303；:915 `inner.presence.write().unwrap().prune_expired(now_ms);`。
- **pkvrfs 的处理**：每次调用的固定成本降低了，调用结构没有变。判定：**部分正确**。
- **需执行的测量**：
  - 读取 `vllm:kv_offload_tiering_lookup_sync_delay_seconds{tier=RustFSKVTier}`。
  - 通过标准：p99 ≤10 µs/块；2048 块的请求首轮合计 ≤4 ms。

### 事实 18：v0.35.0 是否在 store 作业的 JobResult 返回之前一直 pin 住级联源槽位

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：契约不变。实现上：
  - PUT 先取 put_sem，再借用槽位切片直接发送，去掉了整行拷贝。这正是依赖了上述 pin。
  - drain 一直等到 active_jobs==0 才返回。
  - close 先等在途作业结束，再清除 slot_region。
- **主要证据**：crates/kvs3-engine/src/put.rs:147-165（取得许可后才 slot_slice）、:208-212 `s3.put(&inner.cfg.bucket, &obj_key, body, &headers)`；lib.rs:1532-1610 drain（其中 :1582-1606 等待 active_jobs==0）；:1636-1666 close。
- **pkvrfs 的处理**：正常路径和 drain 路径下，都在 JobResult 返回之前完成对槽位的读取。判定：**正确**（第一轮为部分正确）。

### 事实 19：失败晋升的槽位是否立即释放、此后不再以该键被读取

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - 契约不变。
  - GET 在写槽位之前检查截止期，并在作业结束之后才推送 Completion。
  - drain 与 close 不再在作业仍在途时返回，「迟到写入槽位」这条例外路径已经关闭。
- **主要证据**：crates/kvs3-engine/src/get.rs:192-197 `if Instant::now() >= job.deadline { return FAIL_CANCELLED; } if region.write_slot(slot, &resp.body).is_err() {`；get.rs:206-239；lib.rs:1584-1604。
- **pkvrfs 的处理**：不产生 deferred_release，也不再有迟到的写入。判定：**正确**（第一轮为部分正确）。

### 事实 20：NONE_HASH 在 tier 构造时与首个请求时是否可用

- **结论**：证实（VERIFIED_TRUE）。核验者同意，并更正了 F7 的附注。
- **答案**：
  - 时序结论不变：tier 构造时不可用，首个请求时可用。
  - 实现上：
    - 首个 on_new_request 时，verify_nonehash 写入 fp 并置位 nh_dirty，心跳循环随后重新注册描述符。
    - 计算 ns_id 时排除了 none_hash_fp，fp 只用于跨实例核对。
    - NONE_HASH 为空时进入 miss_only。
- **主要证据**：crates/kvs3-engine/src/lib.rs:1484-1503、:777-783；crates/kvs3-common/src/ns.rs:52-58。
- **核验更正**：F7 的附注称「kvcat 不可达时，重新注册会走 S3 回退并遇到 R2-12 的 403」，这不准确。nh_dirty 触发的重新注册位于心跳成功的分支内（lib.rs:777-783），此时 kvcat 是可达的，通常能经 kvcat 注册成功。只有 register 调用本身超时或传输失败（lib.rs:467-471）时才会走 S3 回退，属于边缘情况。
- **pkvrfs 的处理**：fp 已回注 kvcat，参与描述符比对。判定：**正确**（第一轮为部分正确）。以首个注册者为准、且被持久化所带来的运维风险，见 R2-06。

### 事实 22：自定义 SecondaryTierManager 的构造契约与 drain_jobs 契约

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - 契约不变。drain_jobs 调用 `drain(cancel_queued=True)`：
    - 尚未开始的作业，直接以失败完成。
    - 在途的作业，等它们结束；每个作业都受各自的截止期约束。
    - 等到 active_jobs==0 才返回，不再在 21 s 时截断。
  - 构造侧没有修改，公开属性仍靠回退读取（见事实 23）。
- **主要证据**：python/kvs3/vllm_tier.py:338-339；crates/kvs3-engine/src/lib.rs:1532-1610（取消排队作业并推送 FAIL_CANCELLED，随后循环等待 `active_jobs == 0`）；vllm-0.35.0 tiering/base.py:408-426。
- **pkvrfs 的处理**：符合「阻塞到每个作业完成或失败，不中止在途拷贝」的契约，也不产生 deferred_release。判定：**正确**（第一轮为部分正确）。另注：多进程模式下 pause/sleep 等的是 has_work() 变为假；存储挂起时，它会被积压的 PUT 拖住（R2-37）。

### 事实 23：OffloadingSpec / ReqContext 是否提供本层读取的属性

- **结论**：部分证实（PARTIAL），复查后结论不变。核验者同意。
- **答案**：
  - 结论不变，读取方式也没有修改：
    - tp_size 恒为 1。
    - mla_single_copy 恒为 False。
    - instance_id 取自进程内对象地址，每次运行都不同。
  - I-4、I-5 已声明延后。
- **主要证据**：python/kvs3/vllm_tier.py:102-104：`getattr(offloading_spec, "tp_size", 1)`、`"mla_single_copy", False`、`"instance_id", f"inst-{id(self)}"`。
- **pkvrfs 的处理**：未修改。判定：**部分正确**。

### 事实 24：deploy/rustfs 中的 RustFS 1.1.0 环境变量是否存在、是否生效

- **结论**：证实（VERIFIED_TRUE）。第一轮为部分证实，因为当时卷配置会被覆盖。核验者同意，并做了补充。
- **答案**：
  - 变量都存在。
  - ExecStart 改为 `rustfs server` 之后不再带位置参数，volumes 取自 RUSTFS_VOLUMES，2×10 EC:2 布局可以生效。
  - lockless 名单改为空。
  - deploy/README.md:12 仍写着旧的 `rustfs /mnt`。
- **主要证据**：deploy/rustfs/rustfs.service:8 `ExecStart=/usr/local/bin/rustfs server`；rustfs.env:2-3、:14；rustfs-1.1.0 rustfs/src/config/cli.rs:37-50（server 是已知子命令，参数原样保留）、:1503-1511 `env = "RUSTFS_VOLUMES"`；上游 deploy/build/rustfs.service:24 `ExecStart=/usr/bin/rustfs server`。
- **核验补充**：本仓库的单元缺少上游的 Type=notify-reload、NotifyAccess=main 和 RestartSec=10s（上游 :11-13、:40-41）。这会影响 R2-14 的修复方式，但不影响本事实的结论。
- **pkvrfs 的处理**：与上游写法一致。判定：**正确**（第一轮为部分正确）。

### 事实 25：实例 IAM 策略能否满足引擎在 kvcat 不可达时的 S3 回退，以及熔断探针的需要

- **结论**：部分证实（PARTIAL）。第一轮为否定。核验者同意，并做了补充。
- **答案**：
  - 已满足：
    - 熔断探针改为 ListObjectsV2(prefix=kv/, max-keys=1)，满足新增的 ListBucket 语句的条件（事实 26）。
    - 快照回退读的是 `kvcat-meta/<ns>/snap-latest`，GetObject 已授权，桶名也可以配置。
  - 仍不满足：register 的 S3 回退。它先 GET `_ns/<ns>.json`；这个对象从未存在时，由于 ListBucket 带有 s3:prefix 条件，RustFS 返回 403 而不是 404，代码直接返回 Err，走不到新授权的 PUT（R2-12）。
  - 另外，IAM 中仍然写死了 kvcat-meta。
- **主要证据**：deploy/iam/instance-policy.json:14-27、:28-37、:38-46；crates/kvs3-engine/src/lib.rs:932-945、:401-411、:474-480 `if existing.status == 404 {`、:512-513；rustfs-1.1.0 storage/authorization/decision.rs:505-517；rustfs/src/storage/access_owned/tests/object_read.rs:32-80。
- **核验补充**：S3 快照回退只对 kvcat 已经持久化了 snap-latest 的 ns 有效。如果该对象不存在，由于实例对 kvcat-meta 没有 ListBucket 权限，同样得到 403；而任何非 200 都会让 fetch_snapshot 返回 Err，在 register 之前就已失败。
- **pkvrfs 的处理**：snap-latest 存在时，探针和快照回退可用；注册回退不可用。判定：**部分正确**（第一轮为不正确）。

---

## 二、新增事实（26–35）

### 事实 26：熔断探针用的 ListObjectsV2 在 RustFS 1.1.0 需要什么权限；deploy/iam 是否授予

- **结论**：证实（VERIFIED_TRUE）。核验者同意，并补充了解码与键名的细节。
- **答案**：
  - ListObjectsV2 按 s3:ListBucket 授权。当策略语句引用 s3:prefix 时，资源取 `<bucket>/`，条件值取自查询串中解码后的 prefix（例如 kv%2F 解码为 kv/）。
  - 探针发送 prefix=kv/，满足 `StringLike s3:prefix kv/*`（`*` 可以匹配空串），所以实例账号获准。
  - 桶里没有任何对象时，探针同样返回 200。也就是说，探针只反映可达性与权限，不反映数据。
- **主要证据**：
  - crates/kvs3-engine/src/lib.rs:934-941：`s3.list(&inner.cfg.bucket, Some("kv/"), Some(1), None)` … `Ok(Ok(resp)) => resp.status == 200`。
  - deploy/iam/instance-policy.json:14-27。
  - rustfs-1.1.0 crates/policy/src/policy/statement.rs:67-80、:557-562。
  - rustfs/src/auth/facts.rs:65-80、:432-447（list_query_pairs 做解码）、:461-475。
  - crates/policy/src/policy/utils/wildcard.rs（is_match）；key_name.rs:120-122。
- **pkvrfs 的处理**：探针与 IAM 一致；docs/ops-runbook.md:6 也写明了 403 表示缺少 ListBucket。但 :7-8 仍写 HEAD 探针，部署文档描述的仍是没有 ListBucket 的策略（R2-26）。判定：**正确**。
- **需执行的测量**：用实例账号执行 `aws s3api list-objects-v2 --bucket kv-llama31-70b --prefix kv/ --max-keys 1`，预期 200；去掉 --prefix 后预期 403。

### 事实 27：RustFS 1.1.0 DeleteObjects 响应的 XML 形状（Deleted/Error、Quiet 模式）与新的 quick-xml 解析器是否匹配

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - RustFS 生产栈启用了 rustfs_profile，DeleteObjects 使用 RustFS 的 legacy 布局：
    - 输出紧凑、无缩进，根元素为 `<DeleteResult xmlns=...>`。
    - 非 Quiet 模式下，每个成功的键对应一个 `<Deleted><Key>…</Key></Deleted>`；无条件删除时，不存在的键也归入 Deleted。
    - 桶未开版本时，Deleted 内只有 Key；只有 delete_marker 为真时才输出 DeleteMarker。
    - Quiet=true 时只返回 Error。
    - `<Error>` 的子元素被重排为 Code、Key、Message、VersionId。
  - pkvrfs 不发送 Quiet，所以 `<Deleted>` 的解析是正确的；但解析器把段内第一段文本当作 Key，导致 `<Error>` 中的 key 和 code 解反。
- **主要证据**：
  - rustfs-1.1.0 rustfs/src/server/gateway_stack.rs:316-317 `.rustfs_profile()`；rustfs/src/app/object/delete.rs:651-656、:992（预先 stat 遇到 NotFound 不计错误）、:1143-1164、:1149（只有 delete_marker 为真时才输出）。
  - gateway@616a885 crates/gateway/src/builder/rustfs_profile.rs:171-185、:334；view_policy.rs:357-368；generated/codec/ops/delete_objects.rs:89-105、:141-174、:232-233；crates/xml/src/write.rs:118-137；crates/xml/src/layout_tests.rs:49-68。
  - conformance/goldens/rustfs/c-object-0004.xml：`<Deleted><Key>batch/absent</Key></Deleted>`。
  - pkvrfs crates/kvs3-common/src/s3/http1.rs:327-331。
- **pkvrfs 的处理**：当前的 purge 决策是正确的，但 Error 的归属是错的（R2-09）。判定：**部分正确**。
- **需执行的测量**：抓取一次包含无权限键的 DeleteObjects 响应，确认子元素顺序为 `<Error><Code>AccessDenied</Code><Key>…</Key>`。

### 事实 28：RustFS 对缺失对象的 GET/HEAD 语义（NoSuchKey 与 NoSuchBucket、403 与 404、未开版本），以及 kvcat 复核和引擎分类所依赖的前提

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - **机制**：对于不带 versionId 的 GET/HEAD，如果对象不存在（NoSuchKey），RustFS 会额外做一次 ListBucket 授权，以决定能否透露「对象不存在」。这次授权会清空 list query，带 s3:prefix 条件的 ListBucket 语句因为条件键缺失而不生效，结果是 403 AccessDenied。RustFS 自带的单测 missing_object_read_permissions_ignore_list_query_conditions 断言的正是这个行为。
  - **后果**：按交付的 instance 与 kvcat 两份策略，两类账号读缺失对象时看到的都是 403，不会看到 404 NoSuchKey。
  - **其他细节**：
    - HEAD 没有响应体，无法区分 NoSuchKey 与 NoSuchBucket。
    - 上述披露检查只对 NoSuchKey 生效，桶不存在时仍返回 404。因此 kvcat 的复核在「桶不存在」时能确认 absent，在「键不存在」时反而确认不了。
    - 桶未开版本，删除不会留下 delete marker，也就不会走 x-amz-delete-marker 分支。
- **主要证据**：
  - rustfs-1.1.0 rustfs/src/app/object/get.rs:5301 与 head.rs:515：`envelope.check_list_bucket_on_missing_key = input.version_id.is_none();`。
  - app/object/shared.rs:85-103；storage/authorization/decision.rs:505-517（`facts.clear_list_query();`）；auth/facts.rs:326-328、:461-475。
  - crates/policy/src/policy/function/string.rs:141-194。
  - rustfs/src/storage/access_owned/tests/object_read.rs:32-80。
  - deploy/iam/instance-policy.json:14-27；kvcat-policy.json:15-30。
  - pkvrfs get.rs:138-166；gc.rs:78-108；lib.rs:474-480。
- **pkvrfs 的处理**：引擎只认 404+NoSuchKey，kvcat 只认 HEAD 404，而在交付的 IAM 下两者都不会出现（R2-12）。判定：**不正确**。
- **需执行的测量**：用实例账号执行 `aws s3api head-object --bucket kv-llama31-70b --key kv/no-such` 和 `get-object --key _ns/no-such.json`，预期都是 403；去掉 ListBucket 的 Condition 后，预期为 404。

### 事实 29：普通（非 lockless）桶上同键并发 PUT 的可见性，以及改用普通桶的开销

- **结论**：证实（VERIFIED_TRUE）；开销需实测。核验者同意。
- **答案**：
  - 普通桶的加锁方式：PUT 在提交阶段取对象级命名空间写锁（put_object_commit），DELETE 也取写锁，GET/HEAD 取读锁。
  - 由此得到的语义：
    - 同一个键的并发提交被串行化，后提交的覆盖先提交的。
    - 读不会看到半提交的状态，也不会出现 lockless 下的读 quorum 丢失。
    - 写前置条件在提交锁内做权威求值。
  - 代价：每次 GET/PUT 都要加锁并读取桶元数据。RustFS 文档称，KV 卸载负载曾因此出现桶级的锁竞争，后来由 reader-count widening 和 lockless 模式缓解。本层是 16–20 MiB 的对象、550–700 GET/s，开销大小需实测。
- **主要证据**：
  - rustfs-1.1.0 crates/ecstore/src/set_disk/ops/object.rs:6014-6024：`acquire_write_lock_diag("put_object_commit", bucket, object)`。
  - 同文件 :3034-3047：GET 取读锁。
  - 同文件 :5178-5183：注释「the authoritative precondition evaluation happens under the commit namespace lock below」；:6035-6041。
  - ext-P5/lockless_cache_1.1.0.rs:15-34；ext-P5/docs_architecture_kv-cache-buckets.md:15。
- **pkvrfs 的处理**：默认部署已改为普通桶（rustfs.env:12-14），再加上 kvcat claim，保证同一个键不会被并发写入。判定：**正确**。
- **需执行的测量**：
  - 在同一个 RustFS 上分别建一个普通桶和一个 lockless 桶，各跑 `warp get --obj.size 20MiB --concurrent 256 --duration 3m` 与 `warp put --obj.size 20MiB --concurrent 24`，比较吞吐与 p99。
  - 通过标准：普通桶的 GET 吞吐下降 <5%，p99 增加 <10%。

### 事实 30：移除 kv/ 前缀上的 30 天 ILM 后，是否仍有对象泄漏路径

- **结论**：部分证实（PARTIAL）。核验者同意，并补充：桶错配不只会造成泄漏。
- **答案**：
  - 按文档规定的「一个 kvcat 对应一个桶」部署时，kv/ 前缀下没有永久泄漏：
    - 已经 PUT 但未 publish 的对象，会在每小时的对账中经 HEAD 收编为 Present，之后可以被 GC。
    - DeleteObjects 未确认删除的墓碑会保留下来，下一轮重试。
    - kvcat 重启后丢失的墓碑，会被当作孤儿重新收编。
  - 仍存在的泄漏路径：
    1. **实例写入的桶与 kvcat 的 s3_bucket 不一致。** 描述符中不含桶名，kvcat 发现不了这种错配。5 个 vLLM 模板都指向同一个 catalog_url，而 kvcat.toml 只配置了 kv-llama31-70b。结果是：其他桶中的对象永远不会被列举或删除；GC 把删除请求发到错误的桶，RustFS 以 Deleted 返回后，条目随即被 purge。以前 30 天 ILM 至少能兜底，现在没有了。
    2. kvcat-meta 中已退役 namespace 的 state/snap 文件没有删除路径。这一点与 ILM 无关。
    3. kvcat 不可用时 GC 停止；但此时 claim 也会失败，不会有新的写入。
- **核验补充**：kvcat 的 usage 取自全部卷的 statvfs。在错误的桶里「删除」并不释放空间，于是每个 tick 都会继续淘汰，其中包括 s3_bucket 里的有效对象，最终可能把该桶清空，并触发 ew 停写（R2-31）。
- **主要证据**：
  - crates/kvs3-kvcat/src/reconcile.rs:74、:87-136、:226-231。
  - gc.rs:308 `let bucket = state.cfg.s3_bucket.clone();`、:327-330。
  - dwpd.rs:242-262。
  - python/kvs3/namespace.py:81-90：fields 中没有 bucket。
  - deploy/kvcat/kvcat.toml:10 `s3_bucket = "kv-llama31-70b"`。
  - deploy/vllm/dsv3.json:30-32；llama31-8b、qwen3-32b 模板的 :30 桶各不相同，:32 的 catalog_url 相同。
  - docs/install-deploy.md:140：「共享 kvcat 时 … 两者必须写同一 bucket」。
  - bucket-init.sh:31 只剩 AbortIncompleteMultipartUpload。
  - rg 显示 delete_objects 只在 gc.rs 和 reconcile.rs 中被调用，snapshot.rs 没有删除代码。
- **pkvrfs 的处理**：拓扑正确时没有泄漏；但没有任何机制阻止桶错配，而 ILM 兜底已经去掉了。判定：**部分正确**。
- **需执行的测量**：
  - 灌入一批不 publish 的对象（模拟 PUT 之后崩溃），等待一次每小时对账，确认 kvcat_objects 增加，且这些对象之后能被 GC 删除。
  - 建议：在注册描述符中加入桶名，并让 kvcat 拒绝桶不一致的实例。

### 事实 31：普通桶上 RustFS 对 If-None-Match:* 的处理（如果使用的话）

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - pkvrfs 不发送 If-None-Match：在新快照的 crates/ 与 python/ 中 rg 没有命中。
  - 在普通桶上，RustFS 1.1.0 的写前置条件在提交命名空间锁内做权威求值，锁外只做快速失败的预检。因此 `If-None-Match: *` 在普通桶上具有原子的「不存在才创建」语义；在 lockless 桶上则不具有（事实 2）。
  - 这可以作为 kvcat 不可用时的去重手段，替代 allow_unclaimed_writes 的本地判重。
- **主要证据**：rustfs-1.1.0 crates/ecstore/src/set_disk/ops/object.rs:5178-5193（锁外预检）、:6035-6041（锁内 check_write_precondition）；rustfs put.rs:2091-2100（lockless 判定与条件头无关）。
- **pkvrfs 的处理**：未使用，目前依靠 kvcat claim。判定：**不适用**。
- **需执行的测量**：
  - 两台客户端各开 64 个并发，对同一个新键做 1000 轮 `If-None-Match: *` 的 PUT。
  - 通过标准：每轮恰好 1 个 200，其余都是 412。

### 事实 32：RustFS 侧是否有组件期望或使用 kvcat 的 Bearer 令牌

- **结论**：证实（VERIFIED_TRUE）：没有。核验者同意。
- **答案**：
  - RustFS 不调用 kvcat。S3 请求和 admin 请求都只用 SigV4；admin 接口只接受签在请求头里的 SigV4。
  - Bearer 只用在「引擎 → kvcat」这一段：
    - 除 /v1/healthz 和 /metrics 外，kvcat 的数据面接口都校验 auth_token。
    - admin 接口校验 admin_token；admin_token 未配置时，回退为数据 token。
    - 令牌经明文 HTTP 发送（TLS 在配置校验阶段就被拒绝）；同一个 data token 分发到所有 GPU 节点。
- **主要证据**：crates/kvs3-kvcat/src/api.rs:20-36、:57-91（check_auth、check_admin_auth）、:93-103（healthz、metrics 不校验）、:166-171（/v1/epoch 校验）；crates/kvs3-engine/src/kvcat_client.rs:38-40；crates/kvs3-engine/src/config.rs:138-143（拒绝非 http://）；第一轮事实 5（gateway admin.rs:221-231，admin 只接受头签名 SigV4）。
- **pkvrfs 的处理**：RustFS 侧不需要任何令牌配置。明文传输令牌、admin 令牌回退的风险，见 SE-1 残留与 R2-24。判定：**正确**。

### 事实 33：kvcat-meta 桶存放哪些对象（`_epoch.json`、快照、状态），以及 IAM 是否覆盖

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - kvcat 在 kvcat_meta_bucket 中写三类对象：
    - 桶根下的 `_epoch.json`：启动时读取；404 时，按已加载的 fenced 描述推导出 epoch 并写入；bump 时先写文件，成功后再改内存。
    - `kvcat-meta/<ns>/snap-latest`：JSON 快照，供引擎的 S3 回退读取。
    - `kvcat-meta/<ns>/state-latest.zst`：zstd 压缩的完整状态；启动时 LIST `kvcat-meta/` 前缀，然后逐个加载。
  - 后两类每 5 min 写一次。引擎只读 snap-latest，桶名取自 catalog_meta_bucket（默认 kvcat-meta）。
  - IAM 覆盖情况：
    - kvcat-policy 只覆盖 `kvcat-meta/kvcat-meta/*`，不含 `_epoch.json`（R2-10）。
    - 实例策略中 `kvcat-meta/*` 的 GET 覆盖了 snap-latest。
    - 两份 IAM 都写死了桶名 kvcat-meta；使用自定义的 kvcat_meta_bucket（如 install-deploy.md:306 测试环境用的 kvcat-meta-bench4）时需要同步修改。
- **主要证据**：crates/kvs3-kvcat/src/state.rs:952、:989、:1010（`"_epoch.json"`）；snapshot.rs:7-13、:15-57、:88-139；main.rs:100-108、:121-135；crates/kvs3-engine/src/lib.rs:401-404；deploy/iam/kvcat-policy.json:31-42；instance-policy.json:38-46；docs/install-deploy.md:306。
- **pkvrfs 的处理**：快照与状态文件的权限是对的；`_epoch.json` 不在授权范围内。三类对象都没有按数据桶分区，多个模型共用 meta 桶时会互相覆盖（R2-01、R2-29）。判定：**部分正确**。

### 事实 34：RustFS bucket-durability / bucket-etag 的 admin PUT 是否要求 JSON 请求体；GET 回读能否用于校验

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - 要求请求体。两个 handler 都会读取完整的请求体：空体直接返回 InvalidRequest（400）；非空时按 JSON 解析 `{"mode":…}` 或 `{"algorithm":…}`。
  - GET 返回 `{"bucket":…, "mode" 或 "algorithm": null 或 "…"}`。未设置时值为 null，状态码仍是 200，所以只看状态码无法判断设置是否生效。
  - 认证要求 ConfigUpdateAdminAction。
- **主要证据**：rustfs-1.1.0 rustfs/src/admin/handlers/durability.rs:44-55、:83-88、:124-145、:161-219、:255-262（自带单测断言空请求体报错）；etag.rs:45-56、:84-89；ext-P5/durability-modes_1.1.0.md:190。
- **pkvrfs 的处理**：bucket-init.sh:19 不带请求体，:29-30 的回读只看是否 200（R2-13）。判定：**不正确**。

### 事实 35：RustFS file-sync 模式下覆盖写的掉电语义，及其与 kvcat-meta / `_epoch.json` 的关系

- **结论**：证实（VERIFIED_TRUE）。核验者同意。
- **答案**：
  - RustFS 文档写明：
    - file-sync 模式下，payload 与最终的 xl.meta 内容在应答前完成同步，但提交时的 rename 以及新建的祖先目录项不会单独 fsync。
    - 突然掉电后，「刚确认的新对象名可能消失，覆盖写可能回退到之前的命名空间状态」。
    - 只有 strict 模式保证每块盘上已确认的写入不丢。
  - kvcat 的 epoch 栅栏依赖 `_epoch.json` 原地覆盖写的单调递增。
  - 目前默认是安全的：rustfs.env 的进程级模式是 strict，bucket-init 的默认桶列表也不含 kvcat-meta。
  - 隐患在文档示例：install-deploy.md:232 把 kvcat-meta 放进了 KVS3_BUCKETS。一旦 bucket-init 的请求体问题被修好，kvcat-meta 就会被设成 file-sync。单机 RustFS 整机掉电后，epoch 可能回退，复活旧权重的命名空间。这属于 C-3 类风险，后果与 R2-01 相同。
- **主要证据**：ext-P5/durability-modes_1.1.0.md 中 file-sync 的段落（:71）；deploy/rustfs/rustfs.env:5；bucket-init.sh:25、:27；docs/install-deploy.md:231-232；crates/kvs3-kvcat/src/state.rs:1001-1022。
- **pkvrfs 的处理**：默认配置安全，文档示例有隐患。已并入 R2-13 的修复建议：kvcat-meta 保持 strict。判定：**部分正确**。
- **需执行的测量**：不建议做掉电实测。回读 `GET /rustfs/admin/v3/bucket-durability/kvcat-meta`，确认结果为 null（即继承 strict）或显式为 strict。

---

## 三、本轮未复查的第一轮事实（沿用第一轮）

以下 5 项本轮没有重新调查，结论沿用第一轮 FACTS.md。整理时我核对了相关代码文件在新快照中是否有变化，结果如下（只做了文件比对和定位，没有重新调查结论本身）：

| # | 第一轮结论 | 第一轮处理 | 新快照核对 |
|---|---|---|---|
| 6 RDMA 元数据头、NIXL 互通、/dev/shm 注册耗时 | 部分证实：元数据头会随 RDMA 回复返回；互通与注册耗时需实测 | 不适用（未实现） | crates/kvs3-engine/src/rdma.rs 与 verify.rs 都与第一轮逐字节相同；await_releases 仍为空实现（lib.rs:1611-1616）；release_token 恒为 0。第一轮指出的问题仍然成立：verify.rs:58-60 要求 Content-Length==row_bytes，将来接入 RDMA 时需要改用 x-amz-rdma-bytes-transferred 与 kv-len 校验 |
| 10 cpu.retain 能否经 HTTP 请求传入 | 否定：只能经 Python API 传入 | 不适用（未实现） | python/kvs3 中仍没有任何 kv_hints 或 retain 相关代码（rg 无命中） |
| 11 GET/HEAD 是否返回 x-amz-meta-* | 证实 | 正确 | 元数据头在 put.rs:174-197 生成；http1.rs:525-542 统一转小写，并加 x-amz-meta- 前缀；verify.rs 与第一轮相同，按小写名比对 |
| 13 明文 HTTP 上的 UNSIGNED-PAYLOAD；未签名的 x-amz-* 头 | 证实：接受 UNSIGNED-PAYLOAD；未签名的 x-amz-* 头返回 403 | 正确 | crates/kvs3-common/src/s3/sigv4.rs 与第一轮逐字节相同；http1.rs:437、448 仍使用 UNSIGNED-PAYLOAD。由此带来的完整性弱点见 SE-3，本轮未修 |
| 21 kv_load_failure_policy 的语义 | 证实 | 正确 | 全部 deploy/vllm 模板的第 4 行仍为 `"kv_load_failure_policy": "recompute"`；python/kvs3/tools/lint.py 与第一轮相同，:33-34 仍做校验 |

---

## 四、小结

- **与 RustFS 的协议层集成**：
  - 第一轮的主要问题已改正。错误分类改对了：事实 12 由「部分正确」改为「正确」，事实 16 由「不正确」改为「正确」；事实 4 的错误分类部分也已正确，只因数据路径仍有多次用户态遍历而维持「部分正确」。截断、缺长度、时钟偏差导致的 403 都不再触发删除。lockless 的前提也已满足（事实 15、29）。
  - 新问题集中在三处：
    - IAM 与缺失对象的语义（事实 25、28）：在交付的 IAM 下，缺失对象返回 403，新的 NoSuchKey/HEAD-404 自愈链路和 S3 注册回退都走不通（R2-12）。
    - admin API 的请求体（事实 5、34）：bucket-init 无法完成（R2-13）。
    - DeleteObjects 的元素顺序（事实 14、27，R2-09）。
- **与 vLLM v0.35.0 的契约**：
  - store 源槽位的 pin、失败晋升的释放、drain 契约现在都已满足（事实 18、19、22）。GET 零拷贝改造在契约上可行，前提也已具备。
  - NONE_HASH 的回注已经生效（事实 20），但「以首个注册者为准且被持久化」带来运维风险（R2-06）。
  - OffloadingSpec 的属性（事实 23）、连接器的导入路径（事实 7）、warm-up（事实 8）都没有改。
- **部署层**：
  - rustfs.service 的卷参数已经生效（事实 24）；探针所需的权限与 IAM 匹配（事实 26）。
  - 仍有四个问题：
    - kvcat 的 IAM 不覆盖 `_epoch.json`，kvcat 无法启动（事实 33，R2-10）。
    - bucket-init 无法完成，桶级 durability 与 ETag 设不上（事实 3、5、34）。
    - 写到错误桶的对象没有 ILM 兜底，还会引发本桶的过度淘汰（事实 30，R2-31）。
    - file-sync 的掉电语义对 `_epoch.json` 有潜在风险（事实 35）。
- **仍需实测**：
  - 量级类：事实 2（普通桶删除吞吐）、3（file-sync 与 strict 的 A/B）、4（引擎单实例 ≥10 GB/s，以及 ≥5 个作业时的线程 CPU）、9（600 万对象的对账与重启耗时）、17（lookup 阻塞时长直方图）、29（普通桶相对 lockless 的开销）、31（If-None-Match 的竞争语义）。
  - 确认性检查：事实 1、26、27、28、30、35，各条目中已给出命令与通过标准。
