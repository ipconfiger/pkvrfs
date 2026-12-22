# R3 整改与验证记录（2026-12-22）

对应 `dev-docs/review_r2/REVIEW_REPORT_R2.md` 的三项不可妥协要求：执行效率（zero copy）闭环、
全部工程债清零、全部 R2-01..R2-37 与第一轮残留/回归保护。本文件只记录实现与验证事实，不含凭据或内网地址。

## 1. 方案选择

- 4 份独立方案（plan-A/B/C/D）由 4 个独立 @oracle 盲评：A 92、D 92、B 89、C 88（三项不可妥协均 PASS）。
- 采用 A/D 共同核心设计并吸收评分意见：GET 头预校验 + 直接写槽位 + 流式 xxh3；packed FFI；
  二进制快照；kvcat GC 索引；fenced 两阶段+代际绑定；FAIL_SKIPPED；admin/data token 强制分离；
  bucket-init JSON 回读；真实组件门禁与 loopback 基准边界。

## 2. 本地门禁

- `cargo fmt --check`：通过。
- `cargo clippy --workspace --all-targets -- -D warnings`：通过。
- `cargo test --workspace`：kvs3-common 57、kvs3-engine 65、kvcat 52、mocks3 19，全部通过。
- Python：`PYTHONPATH=python pytest tests/unit tests/contract tests/e2e tests/mocks3 --cov=kvs3 --cov-branch --cov-fail-under=100`
  → 129 passed，2964 stmts / 1186 branches，行 100% / 分支 100%。
- `pytest tests/engine`：10 passed（含 FAIL_SKIPPED=7、fenced 非粘滞/失败重试、packed FFI）。
- `pytest tests/real`：默认 skip（环境变量门禁；脚本 `tests/env/tier3_real.sh`）。
- 本地 loopback 基准（`benches/loopback_bench.py`，mocks3 127.0.0.1，1 MiB × 32 对象，8 并发）：
  GET 0.94 ms/对象、约 1.04 GiB/s，零失败，minor page faults 62,178（每次运行记录 JSON 于
  `benches/results/`，gitignored）。SSH 中继只做正确性验证，不作为吞吐基准。

## 3. 真机 A/B 验证（真实 vLLM 0.35.0 + Qwen3.5-35B + RustFS 1.0.7 + 双隔离桶）

- 部署：A/B `/opt/kvs3/site` 新 wheel（`__build_id__` 校验）、A 新 kvcat release；配置指向
  新隔离桶 `kv-qwen35-35b-r3` / `kvcat-meta-qwen35-35b-r3`；保留慢中继测试覆盖参数，并设置
  单租户直连需要的 `trust_client_hints="all"` 与已验证 hybrid 模型需要的 `allow_hybrid=true`。
- 鉴权：无 token / 错 token 401；data token 访问 `/v1/epoch` 200，admin token 访问数据端点 401；
  data token 访问 admin 端点 401，admin token 访问 admin 端点 200。
- 冷读零拷贝（prompt 1912 tokens）：A 写 4 个对象（89,128,960 B），A/B 重启后冷读：
  A 19.57s / B 19.34s，输出逐字一致；A/B 均 `zero_copy_objects=4`、`zero_copy_bytes=89,128,960`
  = `tiering_chunk_hits=4` = `read_bytes_total` = `rustfs_bytes_total{op="get"}`；
  `absent_keys=0`、`verify_fail=0`；kvcat `objects=4`、`tombstones=0`、`delete_objects_total=0`、
  `claim_conflicts=0`、`instances_active=2`。
- kvcat 优雅停机/重启：SIGTERM 落盘（`shutdown persisted epoch 0`），新版本重启
  `loaded 1 persisted namespace(s)`、`objects=4`、`persisted_load_errors_total=0`（二进制 state/快照）。
- 故障不误删：A 再写入 p2（2976 tokens，新增 5 对象，总计 9）。停掉 B 的 RustFS 中继后 B 请求 p2：
  5 个 load 以 `transient` 失败并重算，promotion_job_failures+1；kvcat 仍 `objects=9`、
  `tombstones=0`、`delete_objects_total=0`、`verify_rejected_total=0`，B `absent_keys=0`、
  输出与 A 一致。恢复中继并重启 B 后再次冷读 p2：B 23.98s，`zero_copy_objects=5`、
  `zero_copy_bytes=111,411,200`、`chunk_hits=5`，输出与 A 一致，kvcat 仍无墓碑。
- 残留说明：host245 为 RustFS 1.0.7，1.1.0 admin durability/etag/lockless 专属特性未在真机启用；
  bucket-init 脚本的 1.0.7 兼容分支与 IAM/最小权限契约由本地 `tests/mocks3`、`tests/contract`
  与 `bash -n` 覆盖（未在 1.1.0 实例上跑真实 admin PUT 回读）。
