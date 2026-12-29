# RustFS 配置 A/B 记录（EN-13）

基准文件：`deploy/rustfs/rustfs.env`（当前配置）。逐项变化、不做全组合；每项独立可回退。
**状态：本记录只登记实验设计与当前值；本轮没有运行真实 A/B 负载，所有结论列均为“待实测”。** <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->
测量结果应归档到 `proof/ceilings/<env>/rustfs-ab/<编号>.json`，并在把结论写回
`deploy/rustfs/rustfs.env` 注释时附该证据路径；未实测前不得修改当前值。 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 -->

## 因素表

| 编号 | 因素 | 取值 | 当前值 | 依据 | 结论 |
|---|---|---|---|---|---|
| A1 | `RUSTFS_ERASURE_SHARD_BYTES` | 512 KiB、2 MiB、2.5 MiB | 2 MiB（2097152） | 2.5 MiB 使 20 MiB 行恰为一个 EC 块；16 MiB 行用 2 MiB 对齐 | 待实测 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 --> |
| A2 | `RUSTFS_BITROT_VERIFY_OFFLOAD_MIN_BYTES` | 默认 2 MiB、512 KiB | 未显式设置（默认） | 小于阈值的帧在解码任务内逐个校验，单流受单核限制 | 待实测 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 --> |
| A3 | `RUSTFS_RUNTIME_WORKER_THREADS` | 32、64、128 | 64 | — | 待实测 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 --> |
| A4 | `RUSTFS_OBJECT_MAX_CONCURRENT_DISK_READS` | 64、128 | 未显式设置（默认 64） | 决定 ADR-05 的许可总额能否提高；当前引擎读许可合计上限 56 | 待实测 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 --> |
| A5 | 每桶 ETag 算法 | md5、xxh3 | 默认（md5） | 写路径 MD5 单流开销（RustFS nixl-s3-over-rdma 文档） | 待实测 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 --> |
| A6 | 版本 | 1.0.7、1.1.0 | 1.1.0 | 升级决策 | 待实测 <!-- no-claim: 历史/流程说明，无归档证据；性能结论以 proof/claims.toml 为准 --> |

## 并发扫描与采纳规则

- 并发扫描 16、32、48、56、64、96 路，每点 ≥30 s。 <!-- no-claim: 实验计划/配置现状，尚未实测 -->
- 采纳规则：GET 吞吐或 CPU 的 95% 区间下界改善 ≥3%，且 p99 不劣化超过 10%；否则保持现值。 <!-- no-claim: 实验计划/配置现状，尚未实测 -->
- 结论写回 `deploy/rustfs/rustfs.env` 并在注释中给出证据路径；每项单独修改、单独回退。
- A1 只影响新写入对象；A2/A3/A4 需重启 RustFS；A5 按桶设置。

## 版本互通（A6）

在专用盘上由 1.1.0 写入 1,000 个对象（三种行大小 × 单次与分段上传 × A1 的三种分片），
停机后用 1.0.7 打开同一目录全部读回，核对正文与元数据；再反向一次。不得在现网盘上执行。
当前状态：未运行（需要专用盘/维护窗口）。

## 复现与证据

~~~bash
# 1) 以 deploy/rustfs/rustfs.env 为基准，一次只改一个因素并重启 RustFS
# 2) 对每个并发点跑 >=30 s 的 GET 吞吐/CPU/p99 采样（客户端可用 nullrecv --s3， <!-- no-claim: 实验计划/配置现状，尚未实测 -->
#    由 crates/kvs3-bench 提供；本仓库当前尚未实现 --s3 选项时先记录为未运行）
# 3) 结果写入 proof/ceilings/<env>/rustfs-ab/A<编号>.json，附环境指纹 proof/env/<env>.json
~~~
