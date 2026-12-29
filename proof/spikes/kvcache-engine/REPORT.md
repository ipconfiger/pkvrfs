# EN-16 kv-cache 桶引擎对照实验报告（决策稿）

- 上游基线：RustFS 1.1.0（`bucket-engines` 特性，非默认构建）
- 结论：**不采用（保持现有 EC/普通对象桶路径）**。条件：只有 T5 与 T4 在目标硬件上
  同时通过、且 T1/T2/T3 全部满足 ADR-21 阈值时，才提出新决策草案；本稿结论基于
  RustFS 1.1.0 源码静态证据，**尚未在实验集群运行负载**（下表中 `实测值` 均标记
  `未运行`，不得当作已验证数据引用）。
- 关联：RC-89 / ADR-21；结果目录 `proof/spikes/kvcache-engine/`。

## 1. 五项阈值与判定

| 阈值 | 测法（摘要） | 通过条件 | 源码预判/静态结论 | 实测值 | 轮次 | 证据/命令 |
|---|---|---|---|---|---|---|
| T5 携带校验元数据 | 值尾部附 128 B 自描述尾（ns、键、父键、长度、xxh3、crc32）；客户端一次 GET 收“行＋128 B”，尾部落入栈缓冲，行直写目标 | 无额外往返、无额外用户态拷贝，五种篡改全部识别 | **不通过（静态）**：kv-cache 桶写入元数据只有长度与 RDMA 参数（`rustfs-1.1.0:crates/bucket-engine/src/engine.rs:72-75`），原生不支持 `x-amz-meta-kv-*`；尾部方案只是候选，需 T5 负载证明 | 未运行（需实验集群） | 0 | `proof/spikes/kvcache-engine/results.json`；`tests/spikes/kvcache_engine/`（待硬件） |
| T4 热前缀存活 | 每盘限 200 GB 分区，共 4 TB；先写满，再写入 2 倍容量；期间 10% 热集每 5 分钟完整重读一遍 | 结束时热集命中率 ≥95% | **不通过（静态）**：淘汰只按段的最新**写入**时间排序（`rustfs-1.1.0:crates/kvcache/src/store.rs:405`）；设计文档所述“命中提升”在两处源码目录均检索不到（0 命中），2 倍容量写入会淘汰热集 | 未运行（需实验集群） | 0 | 同上 |
| T3 回收速率 | 从高水位回收到低水位的同样字节数；EC 侧用 `DeleteObjects`，1,000 键 × 4 并发 | 字节/秒比值 ≥10 | **预计通过（静态）**：kv-cache 按段顺序回收、无 EC 解码开销，但需实测确认 | 未运行（需实验集群） | 0 | 同上 |
| T1 GET 吞吐 | 同机同客户端，16、20、1.75 MiB 三种行，56 路在途，各 3 轮 × 120 s | 中位数比值 ≥0.95 | **不确定（静态）**：段粒度为 1 GiB，只接受 1 副本（`rustfs-1.1.0:rustfs/src/kvcache_engine/config.rs:81`），每盘一把写锁覆盖追加全过程（`rustfs-1.1.0:crates/kvcache/src/store.rs:469`）；读路径多拷贝一次（`rustfs-1.1.0:rustfs/src/kvcache_engine/mod.rs:297`） | 未运行（需实验集群） | 0 | 同上 |
| T2 GET p99 | 同 T1 | ≤EC 的 1.05 倍（5% 为测量噪声容差） | **不确定（静态）**：同 T1 的锁与额外拷贝影响尾延迟 | 未运行（需实验集群） | 0 | 同上 |

> 说明：`T4` 与 `T5` 是最可能不通过的两项，按设计次序应先跑；由于本稿没有硬件实测，
> 任何“未运行”单元格都不是“通过”。本报告不更新 ADR-21 的正式结论段，待实验数据归档后
> 由单独 PR 更新。

## 2. 公平性与工作量

- 同一提交、同一编译参数，只差 `bucket-engines` 特性开关；同一组盘与文件系统，两轮之间重建文件系统；
  客户端用 EN-13 的 `nullrecv --s3`（存储机本机与跨机各测一组，不经引擎）；环境指纹随结果保存。
- T4 先写满 4 TB 再写 8 TB（共 12 TB，按 4 GB/s 约 50 分钟，推导），热集重读另占约 1.3 GB/s；
  总时间盒 4 人日；T5 或 T4 不通过后其余三项各只跑一轮归档。
- 只在测试集群运行，不接触现网数据；实验桶独立命名，结束即删。

## 3. 复现命令（待实验集群执行，占位明确）

以下命令为待执行清单，**尚未运行**：

~~~bash
# 1) 以 bucket-engines 特性构建 RustFS 1.1.0；记录同一 env 指纹
#    （环境指纹工具见 proof/env/README.md）
# 2) 创建带 x-rustfs-bucket-engine 头的实验桶（默认配置：段 1 GiB，水位 0.80/0.70/0.90）
# 3) T5/T4 先行：尾部校验与热集回放脚本
python3 tests/spikes/kvcache_engine/t5_trailer.py --endpoint http://<storage>:9000 --bucket <exp>
python3 tests/spikes/kvcache_engine/t4_hot_set.py --disk /mnt/nvme0 --partition-gb 200 --seconds 3600
# 4) T3/T1/T2：
python3 tests/spikes/kvcache_engine/t3_reclaim.py --bucket <exp> --keys 1000 --concurrency 4
python3 tests/spikes/kvcache_engine/t1_t2_get.py --row-sizes 1835008,16777216,20971520 --inflight 56 --rounds 3 --seconds 120
# 5) 归档：results.json 与 env.json 写入 proof/spikes/kvcache-engine/，随后更新本报告
~~~

脚本路径 `tests/spikes/kvcache_engine/` 尚未创建（实施阶段按 EN-16 设计 1 补齐），
本次提交只落盘决策稿与阈值表。`results.json` 中 `rounds` 为空数组、`measured=false`。

## 4. 对 CP-09/CP-12/CP-13 的影响

不采用 kv-cache 桶引擎，因此 CP-09/CP-12/CP-13 继续基于普通 EC 对象桶设计与实现；
无须新增条件写/元数据兼容分支。若未来复评五项全部通过，再另行提出决策草案与影响清单。
