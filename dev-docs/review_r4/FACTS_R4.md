# 事实核查报告（Oracle）

- 被核查对象：四份独立评审报告（em.md / ee.md / cm.md / am.md），共 64 个 claim ID（EM-01..14、EE-01..17、CM-01..19、ARC-01..14）
- 仓库：`/home/alex/Projects/KVS3`，HEAD `7def267`（main），工作区仅多出未跟踪的 `dev-docs/review/`、`dev-docs/review_r2/`
- 方法：对每条 claim 用 `rg`/`nl -ba`/`sed`/`python3` 亲自核对当前 HEAD 源码、CI、部署模板、测试与文档；并用一个零依赖最小 crate 在 `/tmp/opencode/ct-check` 独立复现了 `cargo test` 不产出 `target/debug/<bin>` 的行为；读取 `benches/results/*.json` 与本地 `dist/` wheel METADATA 做算术/事实核对。未运行 cargo test/pytest/benchmark，未修改仓库。

## 1. 总览

| 状态 | 数量 |
|---|---:|
| CONFIRMED | 63 |
| PARTIAL | 1（CM-19） |
| REJECTED | 0 |
| UNVERIFIED | 0（无整条 UNVERIFIED；部分条目含 UNVERIFIED 子项，已标注） |

- 严重度调整：2 条（EE-05 high→medium；CM-16 low/medium→low）。无上调。
- 跨报告合并组：12 组（见 §3）。
- 关键结论：
  1. **四份报告质量很高**：64 条中 63 条完全成立，唯一 PARTIAL（CM-19）也仅是“3 个而非 4 个 crate 根有 `allow(dead_code)`”及两处行号偏移；未发现把预期设计或已缓解项误判为缺陷的情况。
  2. **EM-01 的核心前提已被本核查独立实验证实**：`cargo test -q --offline` 后 `target/debug/` 只有 `build/deps/examples/incremental`，无二进制产物；干净 runner 上 `ci.yml:44` 的 engine/e2e/mocks3 测试必然失败。
  3. **最高风险集中在三处**：kvcat 数据面 API 信任边界（CM-02/07/10，可引导 GC 删除对象）、部署级一致性（IAM 缺 `seg/*`、bucket 校验死代码、多模型桶共享单 kvcat），以及 CI 干净复现（二进制/numpy/双 CI 漂移）。
  4. **所有性能量化均为静态估算**，且 `benches/results/*.json` 的 build_id（`32b6a4e`/`91ca0ab`/`adf7b34`）全部非 HEAD `7def267`，不能作为当前性能证据。
  5. 个别影响表述需收窄：CM-02 的“任意对象删除”在最小权限 IAM 下被 kvcat-policy 的 `kv-*/kv/*` 资源约束（但 `kv/*` 内跨 namespace 删除与 IAM 更宽部署下的任意 key 删除成立）；EE-13 的放大取决于服务端/代理忽略 Range（RustFS 真机行为 UNVERIFIED）。
  6. 四份报告的评分（均 3/5）、测试数量（Rust 367、Python 177：unit 135 / contract 18 / engine 12 / e2e 6 / mocks3 2 / real 4）与“主要优势”除一处数字错误（EE 报告优势 3 的 325.8µs/1285.8µs）外均准确。

## 2. 逐条判定

### EM

| ID | Status | Final severity | 核查结论 / 更正后的准确证据 |
|---|---|---|---|
| EM-01 | CONFIRMED | high | 全部核实。`ci.yml:24` 仅 `cargo test --workspace`、`:28` 仅构建 engine wheel、`:44` 直接跑 tests/engine/e2e/mocks3；`harness.py:19-21` 默认 `target/debug/{mocks3,kvcat}`，`:147/:215` 直接 spawn。本核查用最小 crate 复现：`cargo test` 后 `target/debug/` 无二进制（只有 deps/）。`ci/pipeline.yml:13,18-19` 同样不构建。行号全部准确。 |
| EM-02 | CONFIRMED | high | `ci.yml:27` 只装 `maturin pytest pytest-cov`；`test_mock_vllm_contract.py:9` 直接 `import numpy`；`tests/mock_vllm/.../tiering/base.py:8-11` 可选硬依赖分支；`pyproject.toml` 无任何 test 依赖声明；README:38 构建步骤也未装 numpy。全仓 numpy 直接 import 仅此一处测试文件。 |
| EM-03 | CONFIRMED | high | `ci/pipeline.yml:9-10` ruff/mypy 在 `ci.yml`（19-48 行）中完全没有；pyproject 无 ruff/mypy 配置；pipeline PR 阶段（:16-19）不跑 e2e 而 GitHub 每次 push/PR 跑（:44）；release 阶段（:37-40）无 wheel 构建。行号准确（ci.yml 终行 48，报告写 47，无害偏差）。 |
| EM-04 | CONFIRMED | high | `conftest.py:11-14` 将 `tests/mock_vllm` 插到 sys.path 前部（最终顺序 tests → mock_vllm → python，均先于 site-packages），`:31-34` 导入的 vllm 即 mock；`test_mock_vllm_contract.py:1,9,14-18` 属实；`tests/real/test_real_components.py:36-39` 未设 env 即 skip，4 个用例在 :181/:216/:244/:272；`tier3_real.sh:45-48` skip 时 pytest 退出 0（报告写 45-47，实际含第 48 行）；ci.yml 无 tests/real。 |
| EM-05 | CONFIRMED | medium | `build.rs:4-24` git 失败回退 `"unknown"`；`build-image.sh:167-180` 上下文不含 `.git`，`:189-194` build-args 无 KVS3_BUILD_ID；`Dockerfile:30` apt 列表无 git、`:45-52` 在 /src 构建、`:82-89` labels 无 commit；`build-image.sh:225-240` manifest 无 commit。静态推导 `__build_id__`="unknown" 成立。 |
| EM-06 | CONFIRMED | medium | 无 `rust-toolchain.toml`、`Cargo.toml:10-13` 无 rust-version；`ci.yml:13` `dtolnay/rust-toolchain@stable` 浮动 vs `Dockerfile:2`/`build-image.sh:11` 固定 1.98.0；`Dockerfile:32-34` curl\|sh 无校验和；`:43`/`ci.yml:27` `maturin>=1,<2`；`:52` maturin build 无 `--locked`（`:50` cargo build 才有）；actions `@v4/@v5`。全部属实。 |
| EM-07 | CONFIRMED | medium | 无 LICENSE/CHANGELOG/SECURITY（已 ls 确认）；版本 5 处分散（Cargo.toml:11、pyproject:7、`__init__.py:11`、Dockerfile:3、build-image.sh:8,12）无一致性测试；本地 `dist/kvs3-0.1.0-...whl` METADATA 实测 `Requires-Python: >=3.10` 与 pyproject `>=3.12` 不符；`verify_wheel.py:18-46` 只查文件名/必备文件/pycache/dist-info 版本目录，不查 Requires-Python；`build-image.sh:129-139` `--prebuilt` 接受任意 `dist/kvs3-*.whl`。 |
| EM-08 | CONFIRMED | medium | `ci.yml:40` 仅 `pytest tests/unit --cov`；`conftest.py:328-342` EngineFactory 用 FakeEngine 替换 `_native.Engine`；`dev-docs/kvs3-dev-plan.md:1755` 要求 Python 与 crates/ 行覆盖 ≥80%，CI 无 cargo llvm-cov。行号准确。 |
| EM-09 | CONFIRMED | medium | `README.md:44-46`、`install-deploy.md:3-5,39,288` 声称真机已测；`tests/real` 默认 skip；`.gitignore:9` 忽略 `benches/results/`；`run_g0.sh:5-12` 写入该目录。仓库内确无可追溯的原始结果（仅 4 个 JSON 且 build_id 非 HEAD）。 |
| EM-10 | CONFIRMED | medium | `install-deploy.md:41` 明确仅 http://、配置拒绝 https（`engine/config.rs:414-419`）、`README.md:114`；`kvcat.toml:2-5` 注释流量为 HTTP（且模板默认 127.0.0.1、仅注释建议防火墙）；`api.rs:23-24` healthz/metrics 与数据路由同 router 且 handler（:88-93）不校验 token；`install-deploy.md:284` 明示无需鉴权。行号准确。 |
| EM-11 | CONFIRMED | medium | `kvcat.service:7-12`、`rustfs.service:6-11` 无 User=/NoNewPrivileges/ProtectSystem 等；`Dockerfile:73` runtime `USER root` 直到 `:122` 未切换；`docker/README.md:58` 自认 root 运行。属实。 |
| EM-12 | CONFIRMED | medium | `install-deploy.md:350,357-358,410,423,436,440` 与 `config-reference.md:392` 引证全部逐一核实；`relay_client.py/relay_agent.py/stop_vllm.sh/start_vllm_*/KVS3_RELAY_*` 在仓库内零实现（find/grep 确认，仅文档提及）。 |
| EM-13 | CONFIRMED | medium | ci.yml 无任何 docker 任务；`build-image.sh:167-180` 组装 `$CTX` 未复制根 `.dockerignore`（该文件对实际构建无效）；`Dockerfile:46-47` 需脚本生成的 `scripts/`、`src/`，`:62-63` artifacts 阶段、`:75` COPY artifacts、`:96` 仅复制 provenance 无 `sha256sum -c`。属实。 |
| EM-14 | CONFIRMED | low | `.github/` 仅 `workflows/ci.yml`；无 dependabot/renovate/deny.toml/cargo-audit/pip-audit/SBOM/SECURITY。属实。 |

### EE

| ID | Status | Final severity | 核查结论 / 更正后的准确证据 |
|---|---|---|---|
| EE-01 | CONFIRMED | high | `kvcat/config.rs:93-95` 默认 500ms；`main.rs:246-297` 每 tick 或 notify 遍历全部 ns，cache miss 即 `build_snapshot_cached`；publish `state.rs:1899`、report `:1995`、gc `gc.rs:552`、retire `:2472` 均唤醒；`gather_present_keys`（1425-1476）4096 批、每 key `to_vec()`；`Fuse16::build`（fuse16.rs:57-75）多次尝试分配。量化为估算但已标注假设。 |
| EE-02 | CONFIRMED | high | `snapshot.rs:228-246` `from_ns` 深拷贝 objs/child_count/claims/frontier/log/snapshot；`:369-376` 在 `namespaces.read()` 内调用（读锁阻塞写者）；WAL_MAX_BYTES=32MiB/WAL_MAX_OPS=200k（:14-15），累计超限走 Full（:554-562 → :580-596）；增量持久化默认 30s（config.rs:111-113）、周期全量 300s（:114-116）。 |
| EE-03 | CONFIRMED | high | `reconcile.rs:313-324` 每 LIST 页重建 `referenced`（遍历全部 objs），`:342-358` 每 1000 孤儿 chunk 再重建；`reconcile_ns` 末尾调用（:262）；小时循环 `main.rs:394-410`。更正：启动 reconcile 的 spawn 在 `main.rs:422-428`（报告写的 208-211 实为 GC 循环），结论不受影响。 |
| EE-04 | CONFIRMED | high | `lib.rs:222-244` 每 incoming 全队列 `position`；`:257-270` dedupe 线性查找；`flush_pending_publishes` 在 control 锁内 dedupe（:2907-2917）；入队 `enqueue_publishes` 持 control 锁（实际在 **1240-1258**，报告写 1201-1219，该区间实为 queue_frontier/mark_absent，结论不变）；cap 4096（:148）；`get_s3_and_mac_key` :880-886、`queue_access_raw` 实际 **1156-1173**（报告写 1123）。 |
| EE-05 | CONFIRMED（严重度下调） | **medium** | 锁序列逐一核实：presence 读（get.rs:327）、slot_region 读（:333）、budget（:355 与结算 :37-53）、get_sem（:382）、ns 读（:396）、prefetch（:413）、breaker（:428/:730）、presence 读+条件写（:733-734）、control×2（:447→lib.rs:880；:436/:747→lib.rs:1156-1173）。分配计数与引用行号属实。**调整理由**：纯常数因子开销、无正确性影响、竞争量级未实测，high 偏高。 |
| EE-06 | CONFIRMED | medium | `state.rs:1910-1955` 写锁内每 key `old_leaf=(order,t_access,key.clone())`（:1925）+ leaf_index remove/insert（:1945-1947）；`lib.rs:157` REPORT_ACCESS_CAP=16384；1Hz report_loop（lib.rs:2822+）在 control 锁下 take buffer；`api.rs:218-228` async handler 内同步调用。属实。 |
| EE-07 | CONFIRMED | medium | `get.rs:1136-1177`：先格式化 kid 并 clone `kids_req`（:1136-1155），在任何本地检查前调 `kvcat.segmap`（:1160）；cooldown 检查在 :1199、prefetch 在 :1219-1223；失败整 job FAIL_TRANSIENT（:1168-1177）；`kvcat_client.rs:296-299` `keys.to_vec()`；`state.rs:1807-1828` 每 key 5 字段 clone。属实。 |
| EE-08 | CONFIRMED | medium | `prefetch_one`（get.rs:143-301）直接 `vec![0u8; row_bytes]`（:242）+ `get_into_rdma(..., None)`（:246），无 budget/get_sem；仅 `PREFETCH_MAX_ENTRIES=64`/`256MiB`（lib.rs:163-165）约束；入队 spawn（lib.rs:3586-3616）；命中 memcpy（get.rs:425,1234）。属实。 |
| EE-09 | CONFIRMED | medium | `delta()`（state.rs:1723-1802）持读锁合并/clone/`keys.sort()`（:1767）/逐 key clone（:1770-1772）/tentative clone（:1783-1795）；`DELTA_POLL_MS=1000`（engine config.rs:8，lib.rs:2517 使用）；`retire()`（state.rs:2463-2475）写锁内 `present_keys()` 全量 clone（:320-322）+ `tombstone_batch` 二次 clone（:699-710）；`api.rs:294-299` 同步执行。属实。 |
| EE-10 | CONFIRMED | medium | `lookup()`（vllm_tier.py:320-390）每键 metrics.inc（:367 等）→ `_labels_key`（metrics.py:208-211）sorted tuple；`lookup_probe`（lib.rs:3818-3835）1 次读锁但 `is_tentative_key`（presence.rs:520-526）重复 maybe_present/absent/cooldown 探测；`prefix_info` 缓存键 `(id(positions), len(positions))`（request_state.py:78-90），prefix 增长即整体重算。bench 数字核实：profile JSON 中 present new 2.054→1.925µs、absent old_sim 0.329-0.334→new 1.241-1.245µs，与报告一致。 |
| EE-11 | CONFIRMED | medium | `_count_inflight`（vllm_tier.py:580-581）全量扫描；调用点 :460、:531、:578、每条 completion :665。属实。 |
| EE-12 | CONFIRMED | medium | `gc.rs:574-615` 每 tick 遍历 durable_due_index/temp_due_index/gc_retry_due 计 backlog（读锁下）；淘汰每 tombstone 扫全部 ns `leaf_index.first()` 并 clone（:495-537）；backlog 时主循环 500ms（main.rs:186-221）；`gc_max_purges_per_tick=2000`（config.rs:99-101）。属实。 |
| EE-13 | CONFIRMED | medium | `http1.rs:1138-1154` 200 时 `stream_origin=0`、`range_ignored=true`；`:1170-1189` 对 gap 无界 `discard`（到首个目标偏移）；`get.rs:1011-1012` 仅计数照常完成；`segment_max_bytes` 默认 268435456=256MiB（engine config.rs:553-557）。触发前提（服务端忽略 Range）属 UNVERIFIED 子项，报告已注明。 |
| EE-14 | CONFIRMED | medium | `put.rs:350-385` `Vec::with_capacity(row*key_count)` + 逐行 `extend_from_slice`（vs legacy upload_one 借用 slice）；失败路径 `delete_object_best_effort` 1s（:228-237，:516 先删）再 `fallback_upload_members` 串行 for（:197-222）。属实。 |
| EE-15 | CONFIRMED | medium | 4 个结果文件 build_id 实测 `32b6a4e`/`91ca0ab`/`91ca0ab`/`adf7b34`，均非 `7def267`；`loopback_bench.py:100` `sleep(0.0002)`；`:116-117` `submit_put(..., json.dumps(meta))` legacy JSON 路径（bench 配置未设 segment_max_chunks，默认 0）；mocks3 GET `obj.body.clone()`（api.rs:299）+ Range 再切片 `to_vec()`（:306）；`profile_segments.py:126` `CountingEngine(FakeEngine)`（:297 自认非真实 _native）。数字引用核实：profile-1797989856 loopback GET 3.51/4.15 GiB/s、0.278ms/对象。 |
| EE-16 | CONFIRMED | low | `put.rs:841-857` 10 项 BTreeMap；`http1.rs:2045-2053` 重建 `x-amz-meta-*` map；`:1553-1578` signed_headers clone/sign；`:467-478` build_head、`:602-613` read_head 8KB buf；`:1708-1720` raw_path format + canonical_uri 后签名内再 `push_canonical_uri`（sigv4.rs:357）；`:988` 成功路径仍构造 `IntoResponse.xxh3`；`:1183` `format!("{:016x}")`；`get.rs:1043` 用分配版 `kv_mac_hex_with_key`（栈缓冲版在 xxh3.rs:39-56）。全部属实。 |
| EE-17 | CONFIRMED | low | `expire_queued`（lib.rs:2331-2355）drain 重建 Vec，调用点 timer :3106 与 dispatcher :3273；`select_next_job` 线性扫描+`remove(i)`（:3224-3266），队列 cap 1024（:3470）；heartbeat 每秒 O(n) 扫 queued reads（:2615-2626）；kvcat heartbeat 持 instances 写锁、每心跳重建 active_ids 并对全实例重算 shares（state.rs:2127-2193）。属实。 |

### CM

| ID | Status | Final severity | 核查结论 / 更正后的准确证据 |
|---|---|---|---|
| CM-01 | CONFIRMED | high | `instance-policy.json:10-12,29-31` 仅 `kv-*/kv/*`、`kv-*/_ns/*`；`kvcat-policy.json:11-13` 同；两份均无 `seg/*`；segment 写 `seg/{ns}/...`（key.rs:311-320、put.rs:342-343）；kvcat 删段 gc.rs:753-766；`deploy/iam/README.md` 全文无 seg。属实。 |
| CM-02 | CONFIRMED | high | `api.rs:192-203` publish 直接收 `ObjMeta`，`state.rs:1875-1902` publish/`insert_present` 无 key/seg/len 校验；`/report`（api.rs:218-228）任意 key；GC 用 `o.seg` 原串作对象 key（gc.rs:753-766）、legacy 解析失败回退原 kid（:17-22）；claim `ttl_s.max(1)*1000`（state.rs:1841）与 `now_ms+ttl_ms`（:1865）无 checked 溢出保护（debug panic/release 回绕）。**影响收窄说明**：最小权限 IAM 下物理删除被 `kv-*/kv/*` 资源约束，但 `kv/{其它ns}/...` 形式的 seg/key 可跨 namespace 删除，且 IAM 更宽/共享桶部署下为任意 key 删除；前提是持有 data token（实例本就持有）。 |
| CM-03 | CONFIRMED | high | `drain_jobs`（vllm_tier.py:683-692）先 `_flush_bucket`（:505-531 提交 synthetic store，50ms 窗口）后 `self._eng.drain(cancel_queued=True)`（:686）；engine `drain`（lib.rs:4217-4225）立即 `fail_queued_puts(FAIL_CANCELLED)`（:2390-2416）；测试仅断言 `["put","drain"]` 顺序（test_segment_coalesce.py:263-291）。属实。 |
| CM-04 | CONFIRMED | medium | `verify_pending_tombstones` 固定 `object_key_for_kid`（gc.rs:202），取 expected 时只取 len/xxh3/durability 不用 `o.seg`（:203-213）；`verify_one` HEAD 404 → `Some(true)`（:129-131）；确认后直接 tombstone（:233-238）；测试 `gc.rs:2966-2978` 以“legacy key missing (404) -> confirmed”固化该行为。属实。 |
| CM-05 | CONFIRMED | medium | 物理删除在 namespaces 锁外 `buffer_unordered`（gc.rs:858-871），结果应用时重拿写锁（:898）且 purge 前只检查 meta 仍为 Tomb（:924）——元数据不误清，但 **S3 DELETE 已按旧目标发出**；`insert_present_impl` 允许 Tomb→Present（state.rs:893-915）。窗口内 re-publish 后被删：新对象物理丢失而状态 Present。窄窗口竞态，成立。 |
| CM-06 | CONFIRMED | medium | `apply_wal_to_ns` 以 `now_ms` 调 `replay_add_present/replay_remove`（snapshot.rs:210-218）；`replay_add_present` 传 now_ms 作 t_store（state.rs:786-788），`insert_present_impl` 写 t_store/t_access（:830-831）；`replay_remove` 生成新 at_ms（:791-793）；`ops-runbook.md:120-122` 自认 t_store 重置；`snapshot.rs:2274+` 测试只断言 durability/key 不断言时间戳。属实。 |
| CM-07 | CONFIRMED | medium | 路由 `/v1/ns/{ns}/...`（api.rs:25-37）无白名单/上限/格式校验；`ensure_ns`（state.rs:1363-1377）被 snapshot/delta/claim/publish/report 全部调用；持久化循环遍历全部 ns 写 state+snapshot（snapshot.rs:410-431、main.rs:306-341），且快照构建循环（main.rs:281-294）会对每个新 ns 构建缓存。影响成立。 |
| CM-08 | CONFIRMED | medium | `enqueue_get`（lib.rs:3469-3507）：queue 锁内 `deadline_s.is_finite() && >0` 后 `Duration::from_secs_f64` + `now + Duration`（:3503）——`1e300` 等大有限值 panic 且锁中毒；`row_bytes==0` 仅当 JSON 与 Python 两侧均 0 才成立（config.rs:399-401；Python row_bytes 为运行时注入字段、无校验），属边缘退化输入，报告已将其列为次要点。主 panic 向量成立。 |
| CM-09 | CONFIRMED | medium | 大量 `.lock().unwrap()`（engine lib.rs:3469/3820/4142；kvcat state.rs:1392-1408 等）；dispatcher `catch_unwind` 仅包 job future（lib.rs:3313-3355），不清中毒。属实。 |
| CM-10 | CONFIRMED | medium | `Durability::parse` 仅 "temp"（大小写不敏感）命中，否则 Durable（state.rs:98-106）；`Class::parse` 未知值→Auto（:57-64）；publish 入口不校验（api.rs:192-203、state.rs:1875-1890）。属实。 |
| CM-11 | CONFIRMED | medium | `EngineConfig` `#[serde(default)]` 无 deny_unknown_fields（config.rs:303-305），endpoints/bucket 无非空校验（空 endpoints 到 `http1.rs` `endpoint()` `% len` 处运行时 panic）；kvcat `validate`（config.rs:326-405）不校验 write_meter_source（dwpd.rs:248-258 未知值走 SMART 分支）、verify_max_queue、temp_bucket 名；Python `_get_float`（config.py:86-95）NaN 比较为 false 可通过。全部属实。 |
| CM-12 | CONFIRMED | medium | `start`（lib.rs:3723-3779）：GIL 释放下 `started.load`（:3724）→ 构建 runtime → `started.store`（:3776）非原子，可双启动；已启动则新 region 被忽略（:3724-3726）；`startup_probe=="fail"` 失败时 slot_region（:3762）与 dispatcher（:3763）已设置才 shutdown；无 `impl Drop for Engine`（grep 确认）；close（:4309-4358）不 await RDMA releases（`await_rdma_releases` 存在于 :1128 但 close 未调用）。属实。 |
| CM-13 | CONFIRMED | medium | verify 的 expected=(len,xxh3) 在派发时读取（gc.rs:203-213），异步完成后直接 `st.tombstone(&item.key, now_ms)`（:233-238），未比较当前对象是否已变更/重新发布。属实（与 CM-05 同根，见合并组）。 |
| CM-14 | CONFIRMED | low | `reclaim_namespaces` 只删 `snap_key`+`state_key`（gc.rs:320-326），不清理 `wal/` 与 legacy `wal-latest.zst`；`forget_namespace_runtime` 仅内存（state.rs:1713-1721）；`list_persisted_namespaces_checked` 仅当新布局列表为空才扫 legacy（snapshot.rs:960-989）。属实。 |
| CM-15 | CONFIRMED | low | `verify_hint`（hints.py:46-78）只校验 ts 窗口/字段格式/HMAC，无 nonce 去重、digest 不与请求绑定；`mode=="all"` 时 `_validate_hint_fields` invalid 不置 rejected，`:150-151` 仍取客户端 `max_offload_tokens`（request_state.py:119-120,148-153）。属实。 |
| CM-16 | CONFIRMED（严重度下调） | **low** | `parse_amz_date` 检查 `len==16` 后 `&s[8..9]`/`s[a..b]` 字节切片（sigv4.rs:52-70）、`percent_decode` `&s[i+1..i+3]`（:188-204），多字节跨界 panic 属实。**调整理由**：远程可达性取决于 `HeaderValue::to_str`（非 ASCII 即 None）与 URI 解析，报告亦标 UNVERIFIED，故取 low。 |
| CM-17 | CONFIRMED | low | 文档 4 处仍写 `wal-latest.zst`（config-reference.md:343,365；architecture.md:19-26；ops-runbook.md:76-85）；实现为 `wal/{state_id}-{first}-{last}.zst`（snapshot.rs:45-56）且全量后清理（snapshot.rs:397→cleanup_wal_objects:336-341）。属实。 |
| CM-18 | CONFIRMED | medium | `test_coverage_extras.py:100-116` CLI smoke；`test_engine.py:405-408,433-436,528-529` hasattr/库存在性 skip；real 测试默认 skip；pipeline.yml:9-10 有 ruff/mypy 而 ci.yml 无；`test_deploy_contract.py:62-72` 断言 `_epoch/`、kvcat-meta 存在但无 seg/*。属实。 |
| CM-19 | **PARTIAL** | low | 主体成立：lib.rs 11710 行、`#[cfg(test)]` 从 4375 行（63%）；gc.rs 1027/2998、snapshot.rs 1179/3074、state.rs 2478/3687、http1.rs 2241/4002；`constant_time_eq` 重复（sigv4.rs:695、kvcat api.rs:46）、URL 解析重复（sigv4.rs:677、http1.rs:1203）。**修正**：`allow(dead_code)` 只有 **3 个** crate 根（engine lib.rs:1、kvcat lib.rs:1、mocks3 main.rs:1；`kvs3-common/src/lib.rs` 没有）；行号小偏移 snapshot.rs 1179（报告 1180）、state.rs 2478（报告 2479）。 |

### ARC

| ID | Status | Final severity | 核查结论 / 更正后的准确证据 |
|---|---|---|---|
| ARC-01 | CONFIRMED | high | 实例策略 meta 只读三资源（instance-policy.json:38-42：`_epoch/*`、`kvcat-meta/kvcat-meta/*/snap-latest`、`kvcat-meta/????????????????/snap-latest`）——新布局 `kvcat-meta/<bucket>/<ns>/snap-latest`（snapshot.rs:17-19、engine 回退键 lib.rs:1774-1777）不匹配 → 403；kvcat meta 仅 Get/Put（kvcat-policy.json:44-53）而 cleanup_wal_objects 要 DeleteObjects（snapshot.rs:336-341）、回收要删 meta（gc.rs:324-326）；legacy epoch 文件是根级 `_epoch.json`（state.rs:2307-2318），不被 `_epoch/*` 覆盖。全部属实。 |
| ARC-02 | CONFIRMED | high | engine 顶层写 `"bucket"`（lib.rs:1928-1935）；kvcat 反序列化为 `Descriptor`（api.rs:239-243），结构无 bucket 字段（ns.rs:74-82）顶层未知字段被丢弃；`register` 查 `descriptor.fields.get("bucket")`（state.rs:2046-2057）；Python `Namespace.build` fields 不含 bucket（namespace.py:66-94）；`qwen3-32b.json:30-32`（kv-qwen3-32b）、`dsv3.json:30-32`（kv-dsv3）、kvcat.toml:18 单 `s3_bucket=kv-llama31-70b` 且 catalog_url 均指同一 :7070。属实。 |
| ARC-03 | CONFIRMED | high | segment 对象头仅 kv-seg/kv-ns/kv-writer/kv-row/kv-chunks/kv-durability（put.rs:392-398），chunk 级 seg_off/xxh3/mac 只在 kvcat Obj（state.rs:148-159）；reconcile 仅从 `kv/{ns}/` 采纳（reconcile.rs:93,34-68），`seg/` 只做孤儿清扫、1h 删除（:290 SEG_GRACE_MS=3600000、:313-360）；WAL 默认 30s（main.rs:298-341）；GET 无 segmap 条目走 legacy（get.rs:1193-1196）。属实。 |
| ARC-04 | CONFIRMED（阈值 UNVERIFIED） | high | `from_ns` 读锁内克隆（snapshot.rs:228-246,369-376）；结果经同一 `MAX_RESPONSE_BODY=64MiB` buffered 客户端读取（http1.rs:116）；load 失败 mark_ns_failed → 12 次重试后 `exit(2)`（main.rs:109-127，403 立即退出）；runbook 确实只写了 snapshot ~22M keys 触顶（ops-runbook.md:25-26），未覆盖 state-latest。阈值估算（75万–110万对象）为假设，报告已标注 UNVERIFIED。 |
| ARC-05 | CONFIRMED | high | 单 kvcat 进程持有全部 ns（main.rs:412-452、state.rs:1279-1315）；state/WAL 无条件 PUT（snapshot.rs:380-386,611-619），仅 epoch 条件写（state.rs:2336-2359）；docs 明示迁移期单写者（migration-r3.md:26）；segmap 失败整 job FAIL_TRANSIENT（get.rs:1153-1177）。属实。 |
| ARC-06 | CONFIRMED | medium | 与 CM-04 同一事实（gc.rs:202,206-213,129-131）。属实，合并处理。 |
| ARC-07 | CONFIRMED | medium | `set_flags` 仅内存 instances map（state.rs:2209-2219）；`instances` 纯内存（:1282,1336）；`PersistedNsState` 无 instances（snapshot.rs:117-132；注意 ns 级 read/write_enabled 确有持久化 :129-130，报告仅指 instance 级，准确）；heartbeat 自动重插（:2127-2135）；实例 ID 缺省 `hostname:pid:dp_rank`（compat.py:193-202）。属实。 |
| ARC-08 | CONFIRMED | medium | `PersistedWal`（snapshot.rs:138-145）与 `PersistedNsState`（:117-132）无 schema_version；`Obj.durability/seg/seg_off/mac` `#[serde(default)]`（state.rs:148-159）；snapshot 仅 `KVS3SNP2` magic（snapfmt.rs:14）；kvcat/engine HTTP 路由无版本/能力协商（api.rs:21-39）。属实。 |
| ARC-09 | CONFIRMED | medium | segment 路径 `if let Some(mk) = mac_key { if !row.mac.is_empty() {...} }`（get.rs:1040-1048）——mac 为空即跳过校验；legacy 路径配置 mac_key 时头不匹配即 Err（http1.rs:718-733）、verify.rs:78-88 同。fail-open/fail-closed 不一致属实。 |
| ARC-10 | CONFIRMED | medium | engine 按 `write_policy.temp_bucket` 路由（config.rs:143-155,390-396；lib.rs put_bucket_for :852-859）；kvcat 按自身 `temp_bucket`（kvcat config.rs:126-133）；register/heartbeat 不携带 temp_bucket/catalog_meta_bucket（state.rs:2103-2206；register 仅 diff fields）。无握手属实。 |
| ARC-11 | CONFIRMED | medium | `ObjectStore` 仅 buffered get/put/put_conditional/head/delete/list（s3/mod.rs:190-227），`put_conditional` 默认实现忽略 if_match 无条件 PUT（:210-213）；engine 直接 `Arc<S3Store>` 并用 trait 外 API（lib.rs:1721-1730）；HTTPS 拒绝（http1.rs:27,1207；config.rs:414-419）。属实。 |
| ARC-12 | CONFIRMED | medium | mocks3 路由仅 bucket list/delete + get/head/put（api.rs:44-68），无 multipart/If-Match；`rustfs_rules.rs:2-13` 仅拒空/前导 /、//、NUL；对照 http1.rs 客户端侧 multipart 存在（:1845+）。属实。 |
| ARC-13 | CONFIRMED | medium | `plugin.py:53-95` 仅库函数，deploy/ 无 gateway 文件（find 确认）；`ReqState.tenant`（request_state.py:157）在 policies/vllm_tier/metrics 中零消费（grep 确认）；文档写 `gateway_sig`（config-reference.md:417、migration-r3.md:63），代码字段为 `sig`（hints.py:10）。属实。 |
| ARC-14 | CONFIRMED | low | `architecture.md:192` "Bytes are written to the slot only after all checks pass" 与实现不符：http1.rs:960-986 先写 dst（:969 起）再校验 xxh3（:985-986）；`get.rs:518-519` 注释同样不准确（仅头部校验先于写入）；WAL 命名漂移同 CM-17。属实。 |

## 3. 跨报告去重与合并组

| Group | Original IDs | 合并后标题 | 最终严重度 | 状态 |
|---|---|---|---|---|
| MG-1 | EM-01, EM-02, EM-03 | CI 在干净 checkout 不可复现：缺测试二进制/numpy、ruff/mypy 缺失、双 CI 定义漂移 | high | CONFIRMED |
| MG-2 | EM-04, CM-18 | mock_vllm 契约自证 + FFI/RDMA capability-skip + 真实组件无 CI 门禁 | high | CONFIRMED |
| MG-3 | CM-01, ARC-01 | IAM/存储布局漂移：缺 `seg/*`、meta DeleteObject、legacy `_epoch.json`、新 snap 回退路径 | high | CONFIRMED |
| MG-4 | CM-02, CM-07, CM-10 | kvcat 数据面 API 输入信任边界缺失（key/seg 无校验、ns 无界、durability/class 静默回退） | high | CONFIRMED |
| MG-5 | CM-04, ARC-06 | segment chunk 的 verify/墓碑核实查 legacy `kv/` key，404 即确认 | medium | CONFIRMED |
| MG-6 | CM-05, CM-13 | GC 异步删除/verify 墓碑应用缺少对象版本复核，与 re-publish 存在窄窗口竞态 | medium | CONFIRMED |
| MG-7 | EE-02, ARC-04 | kvcat 单片 state：读锁内整表深拷贝 + 64MiB 响应上限处的启动硬悬崖 | high | CONFIRMED（阈值 UNVERIFIED） |
| MG-8 | EE-06, EE-09 | kvcat report/delta/retire 在 namespace 锁内的克隆/排序/重排开销 | medium | CONFIRMED |
| MG-9 | CM-08, CM-09 | FFI 边界可 panic（持 queue 锁）+ 全局 `.lock().unwrap()` 中毒不可恢复 | medium | CONFIRMED |
| MG-10 | CM-17, ARC-14 | 文档/注释与实现漂移（WAL 分段命名、槽位"校验后才写"断言） | low | CONFIRMED |
| MG-11 | EE-10, EE-11 | Python 调度热路径每键/每轮开销（metrics 标签、重复探测、prefix 重算、O(J) inflight 扫描） | medium | CONFIRMED |
| MG-12 | EM-10, ARC-11（传输部分） | 数据/控制面明文 HTTP、无 TLS、`ObjectStore` 无法替换为 TLS 后端（ARC-11 的 put_conditional/抽象点独立保留） | medium | CONFIRMED |

其余 ID 无同根重复，独立成条（EE-01 与 MG-7 相邻但根因不同：快照缓存重建 vs 持久化克隆；EE-07 与 ARC-05 相邻：前者是每 job 同步 RTT，后者是 SPOF/无 fencing）。

## 4. 已落实的合并条目（可直接落档）

### OR-01 [high] CI 在干净 checkout 不可复现：缺测试二进制与 numpy、ruff/mypy 门禁缺失、双 CI 定义漂移
- Sources: EM-01, EM-02, EM-03（MG-1）
- Dimensions: 工程
- Verified evidence: `.github/workflows/ci.yml:24,27,28,40,44`；`tests/support/harness.py:19-21,147,215`；`tests/engine/test_engine.py:29`；`tests/e2e/test_e2e_mock_vllm.py:16-17`；`tests/unit/test_mock_vllm_contract.py:9`；`pyproject.toml`（无 test 依赖）；`ci/pipeline.yml:9-10,13,18-19,37-40`
- Verified behavior & impact: `cargo test --workspace` 不产出 `target/debug/{mocks3,kvcat}`（本核查以最小 crate 复现）；CI 的 pytest 步骤在干净 runner 上 FileNotFoundError/等待超时；numpy 未声明未安装；ruff/mypy 只存在于不被任何 runner 执行的 `ci/pipeline.yml`；pipeline PR 阶段不含 e2e 而 GitHub 每次 push/PR 跑 e2e。触发前提：干净 runner/新开发者。
- Recommendation: pytest 前显式 `cargo build -p kvs3-mocks3 -p kvs3-kvcat`；`pyproject.toml` 增加 `[project.optional-dependencies].test` 并以 `pip install -e '.[test]'` 安装；以 `ci.yml` 为单一权威，ruff/mypy 入 GitHub 门禁；harness 对缺失二进制 fail-fast。
- Confidence: high
- Status: CONFIRMED

### OR-02 [high] kvcat 数据面 API 输入信任边界缺失：可引导 GC 删除对象、ns 无界创建、durability 静默回退
- Sources: CM-02, CM-07, CM-10（MG-4）
- Dimensions: 代码 / 架构
- Verified evidence: `crates/kvs3-kvcat/src/api.rs:192-203,218-228,25-37`；`state.rs:1875-1902,1363-1377,1841,1865,98-106,57-64`；`gc.rs:17-22,753-766`；`dwpd.rs:248-258`
- Verified behavior & impact: `/publish`、`/report`、`/segmap` 不校验 key 格式/`seg` 前缀/len；GC 以 `o.seg` 原串作删除对象、legacy 解析失败回退原 kid；先 publish 任意 key 再 report absent 即可 tombstone→物理删除该 key 字符串（最小权限 IAM 下物理删除限于 `kv-*/kv/*`，但 `kv/{其它ns}/...` 可跨 namespace 删除；IAM 更宽/共享桶部署为任意 key）。任意 ns 触发 `ensure_ns` → 内存 map、快照构建循环（main.rs:281-294）与持久化循环（snapshot.rs:410-431）对该 ns 全面写放大。`durability/class` 未知值静默回退 Durable/Auto。claim TTL `ttl_s.max(1)*1000`、`now_ms+ttl_ms` 无溢出保护。触发前提：持有 data token（实例本就持有；共享 kvcat 的多租户下即跨租户）。
- Recommendation: API 层白名单校验 ns（数量/长度/格式）、key 必须 `key_id` 格式、`seg` 必须形如 `seg/{ns}/...seg` 且 `seg_off/len` 合理；`Durability::parse`/`Class::parse` 返回 Result 并在 publish 入口 400；claim TTL 用 checked_mul/上限。
- Confidence: high
- Status: CONFIRMED

### OR-03 [high] IAM 模板与存储布局漂移：缺 `seg/*`、meta DeleteObject、legacy `_epoch.json`、新 snap 回退路径
- Sources: CM-01, ARC-01（MG-3）
- Dimensions: 工程 / 架构
- Verified evidence: `deploy/iam/instance-policy.json:10-12,29-31,38-42`；`deploy/iam/kvcat-policy.json:11-13,44-53`；`crates/kvs3-common/src/key.rs:311-320`；`put.rs:342-343`；`get.rs:996`；`gc.rs:753-766`；`snapshot.rs:17-23,336-341`；`state.rs:2307-2318`；`lib.rs:1774-1777`
- Verified behavior & impact: 启用 segment 后 PUT 403→回退 legacy（写放大），GET 持续 FAIL_TRANSIENT，GC 删段失败退避；全量持久化后 WAL 清理（DeleteObjects on kvcat-meta）与 ns 回收持续失败；legacy 升级场景读根级 `_epoch.json` 403；kvcat 故障时引擎 S3 快照回退键 `kvcat-meta/<bucket>/<ns>/snap-latest` 不被实例策略覆盖（403）。
- Recommendation: 两份策略资源加 `kv-*/seg/*`（instance Get/Put；kvcat Get/Put/Delete）；kvcat meta 加 `s3:DeleteObject` 与 `kvcat-meta/_epoch.json`；实例加 `kvcat-meta/kv-*/.../snap-latest`；`test_deploy_contract.py` 增加逐路径断言。
- Confidence: high
- Status: CONFIRMED

### OR-04 [high] mock_vllm 契约测试自证 + capability-skip + 真实组件无门禁
- Sources: EM-04, CM-18（MG-2）
- Dimensions: 工程 / 代码
- Verified evidence: `tests/conftest.py:11-14,31-34,328-342`；`tests/unit/test_mock_vllm_contract.py:1,9,14-18`；`tests/real/test_real_components.py:36-50,181-311`；`tests/env/tier3_real.sh:45-48`；`tests/unit/test_coverage_extras.py:100-116`；`tests/engine/test_engine.py:405-408,433-436,528-529`；`tests/contract/test_deploy_contract.py:62-72`
- Verified behavior & impact: conftest 把 `tests/mock_vllm` 置于 site-packages 之前，`import vllm` 即 mock 自身，TS-1 契约测试自证；real 4 用例默认 skip 且 `tier3_real.sh` skip 时退出 0；engine FFI/RDMA 关键测试按 hasattr/库存在性 skip；CI 无 tests/real。签名/字段漂移不会被门禁拦截。
- Recommendation: 增加 CPU-only 固定 `vllm==0.35.0` 接口快照比对；构建后强制断言 FFI API 存在去掉 capability-skip；real gate 进 nightly 并要求非零真实用例通过，SKIP 与 PASS 可区分。
- Confidence: high
- Status: CONFIRMED

### OR-05 [high] `drain_jobs` 先 flush 合并写再被 `cancel_queued=True` 取消
- Sources: CM-03
- Dimensions: 代码
- Verified evidence: `python/kvs3/vllm_tier.py:683-692,505-531`；`crates/kvs3-engine/src/lib.rs:4217-4225,2390-2416`；`tests/unit/test_segment_coalesce.py:263-291`
- Verified behavior & impact: drain 对每个 `_pending_stores` 调 `_flush_bucket`（提交 synthetic PUT，50ms 合并窗口），随后 engine drain 立即对**所有 queued puts** `fail_queued_puts(FAIL_CANCELLED)`——刚提交的 store 大概率仍在队列中被取消且不落 kvcat，chunk 丢失；FakeEngine 测试只验证调用顺序，未模拟取消。触发前提：真实 Engine + 权重切换/fenced drain/关闭时有 pending stores。
- Recommendation: drain 前先提交并等待新作业完成，或对 synthetic store 走不取消路径；补真实 Engine 集成测试断言 flush 作业成功完成。
- Confidence: high
- Status: CONFIRMED

### OR-06 [high] publish 队列线性 merge + O(Q²) dedupe，且在全局 control 锁内执行
- Sources: EE-04
- Dimensions: 效率
- Verified evidence: `crates/kvs3-engine/src/lib.rs:222-244,257-270,2907-2917,1240-1258,148,880-886,1156-1173`
- Verified behavior & impact: `merge_publish_into_with_drops` 每 incoming O(Q)；`dedupe_publish_queue` 最坏 O(Q²/2)≈8.4M 次比较（Q=4096）；两者均在 `inner.control.lock()` 内（flush :2912、入队 :1244），同时阻塞 GET 的 `get_s3_and_mac_key`（:880）与 access 上报（:1156-1173）。触发前提：kvcat 慢/重启导致积压。
- Recommendation: 用 `HashMap<(String,String), usize>` 维护键→下标实现 O(n) merge/dedupe；或先把队列 swap 出锁外处理。
- Confidence: high
- Status: CONFIRMED

### OR-07 [high] kvcat 持续写入下按 500ms 重建全量快照
- Sources: EE-01
- Dimensions: 效率 / 架构
- Verified evidence: `crates/kvs3-kvcat/src/config.rs:93-95`；`main.rs:246-297`；`state.rs:1425-1476,1483-1551,1899,1995`；`gc.rs:552`；`state.rs:2472`；`fuse16.rs:57-75`
- Verified behavior & impact: publish/report/GC/retire 均唤醒快照循环；seq 变化使缓存失效后每 ~0.5-1s 全量 `gather_present_keys`（4096 批、每 key `to_vec()`）+ `Fuse16::build`。N=1M（key≈73B 假设）时单次构建约 1M 次 key Vec 分配 + ~32MB items + 临时数组，耗时百 ms 级、长期占用单核并造成分配抖动。量化为静态估算。
- Recommendation: 按"新 delta 增量 > 阈值/接近持久化周期"门控重建；gather 预分配并复用；或基于 WAL 增量构建。
- Confidence: high
- Status: CONFIRMED

### OR-08 [high] kvcat 单片 state：读锁内整表深拷贝 + 64MiB 响应上限处的启动硬悬崖
- Sources: EE-02, ARC-04（MG-7）
- Dimensions: 效率 / 架构
- Verified evidence: `snapshot.rs:228-246,369-376,14-15,554-596`；`http1.rs:116`；`main.rs:109-127`；`docs/ops-runbook.md:25-26`
- Verified behavior & impact: 全量持久化在 `namespaces.read()` 内 `from_ns` 克隆全部 objs/child_count/claims/frontier/log（阻塞该 ns 全部写锁；1M 对象估 4M 短 String、瞬时内存约 200-400MB，假设）；WAL 累计超 200k ops/32MiB 回退全量；state 读取经同一 64MiB buffered 客户端，超限 → load 失败 → 12 次重试后 `exit(2)`（整目录拒绝启动而非降级）；runbook 仅提示 snapshot ~22M keys 触顶、未覆盖 state-latest。**64MiB 具体阈值（估 75万–110万对象）UNVERIFIED，需实测。**
- Recommendation: state 读写改流式/分片（按对象分片或分块），`from_ns` 深拷贝移出读锁（Arc 快照/短锁分批序列化）；持久化前对压缩大小预检并告警。
- Confidence: high（结构性）/ medium（阈值）
- Status: CONFIRMED

### OR-09 [high] reconcile `sweep_segments` 每个 LIST 页/每批孤儿 O(N) 重扫全部 objs
- Sources: EE-03
- Dimensions: 效率
- Verified evidence: `crates/kvs3-kvcat/src/reconcile.rs:313-324,342-358,262`；`main.rs:422-428,394-410`
- Verified behavior & impact: 每收一页 seg LIST（1000 keys）与每 1000 孤儿 chunk 都重建 `referenced` HashSet（遍历全部 objs，读锁下）；N=1M、125k seg 对象 → 125 页 ×1M 迭代；启动 reconcile（main.rs:422-428）与小时循环（:394-410）都触发；即使无 segment 对象也至少 1 次 O(N) 扫描。量化为估算。
- Recommendation: sweep 开头一次性构造 referenced（或复用 `seg_refs`），页循环只做 O(page) 判断；无候选跳过。
- Confidence: high
- Status: CONFIRMED

### OR-10 [high] 单 kvcat 控制面 SPOF：无 HA/写 fencing，segmap 故障放大
- Sources: ARC-05（EE-07 部分重叠）
- Dimensions: 架构
- Verified evidence: `main.rs:412-452`；`state.rs:1279-1315`；`snapshot.rs:380-386,611-619`；`state.rs:2336-2359`（仅 epoch 条件写）；`get.rs:1153-1177`；`docs/migration-r3.md:26`
- Verified behavior & impact: 单进程单 `RwLock<HashMap>`；state/WAL 无条件覆盖写（双 kvcat 双活会静默回退 seq）；kvcat 宕机期间 claim/publish/report 全停，segment GET 整 job 失败（数据明明在 S3）。
- Recommendation: 文档化"单写者+快速重启"SLO；为 state/WAL 引入条件写/租约对象（对齐 epoch）；segmap 多副本只读缓存；segmap 失败降级 legacy 作为可选开关。
- Confidence: high
- Status: CONFIRMED

### OR-11 [high] segment 元数据不自描述：WAL 回滚/丢失后无法对账，1h 后被孤儿清扫
- Sources: ARC-03
- Dimensions: 架构
- Verified evidence: `put.rs:392-398`；`state.rs:148-159`；`reconcile.rs:93,34-68,290,313-360`；`main.rs:298-341`；`get.rs:1193-1196`
- Verified behavior & impact: segment 对象头无每 chunk 元数据；kvcat 非正常退出/WAL 被忽略（RPO≈30s）丢 chunk 索引 → segmap 空 → legacy 404 → 误报 absent；reconcile 只采纳 `kv/` 对象，未引用 segment 1h 后物理删除。静默冷缓存丢失，随写入速率放大。
- Recommendation: 最小修复：WAL 失效/未对齐时阻止 segment 孤儿清扫（只隔离不删）并在启动告警 RPO；长期：每 chunk 元数据内嵌/索引对象并支持 reconcile 采纳。
- Confidence: high
- Status: CONFIRMED

### OR-12 [high] bucket 绑定校验为死代码；部署模板把多模型桶指向同一 kvcat
- Sources: ARC-02
- Dimensions: 架构 / 工程
- Verified evidence: `lib.rs:1928-1935`；`api.rs:239-243`；`ns.rs:74-82`；`state.rs:2046-2057`；`python/kvs3/namespace.py:66-94`；`deploy/kvcat/kvcat.toml:18`；`deploy/vllm/qwen3-32b.json:30-32`；`deploy/vllm/dsv3.json:30-32`
- Verified behavior & impact: engine 把 `bucket` 写在 descriptor 顶层，serde 反序列化到无该字段的 `Descriptor` 时丢弃；`register` 检查 `fields.get("bucket")` 而真实路径 fields 永不含 bucket → 409 mismatch 永不触发（单测用人工 fields 覆盖了假路径）。多模型模板共享 :7070 + kvcat 单 `s3_bucket`：GC/持久化/reconcile 作用于错误桶（他桶孤儿累积、本桶僵尸删除流量、meta 分区错位、S3 快照回退失效）。
- Recommendation: 把 bucket 放入 `fields`（或 `Descriptor` 显式承载并校验）；增加真实 engine→kvcat 注册单测；模板提供每模型独立 kvcat。
- Confidence: high
- Status: CONFIRMED

### OR-13 [medium] kvcat report/delta/retire 在 namespace 锁内的克隆/排序/重排开销
- Sources: EE-06, EE-09（MG-8）
- Dimensions: 效率
- Verified evidence: `state.rs:1910-1955,1723-1802,2463-2475,320-322,699-710`；`lib.rs:157,2822+`；`api.rs:218-228,294-299`；engine `config.rs:8`（DELTA_POLL_MS=1000）
- Verified behavior & impact: report 每 key 写锁内 2 次 String 分配 + leaf_index remove/insert（1Hz×16384 keys/引擎上限）；delta 每次轮询读锁内合并/clone/sort（引擎落后时 O(entries+K logK)）；retire 写锁内 ~1M clone + 3 份 key 列表，tokio worker 上同步执行。多实例下重复计算并阻塞写锁。量化为估算。
- Recommendation: leaf_index 惰性/冷却更新；delta 按 (ns,since) 缓存或锁外合并排序；retire 分批后台化 + spawn_blocking。
- Confidence: high
- Status: CONFIRMED

### OR-14 [medium] segment GET 在 prefetch/cooldown 检查前同步调用 segmap，每 job 一次 RTT 与重复克隆
- Sources: EE-07
- Dimensions: 效率
- Verified evidence: `get.rs:1136-1177,1199,1219-1224`；`kvcat_client.rs:296-299`；`state.rs:1807-1828`
- Verified behavior & impact: segmap 在任何本地检查之前调用（与 S3 GET 同关键路径），即使 prefetch 命中/cooldown 快失败也先付 RTT；失败整 job FAIL_TRANSIENT；`keys.to_vec()` + kvcat 侧逐 key 5 字段 clone。开启 segment 时 kvcat QPS 线性放大。
- Recommendation: 先 cooldown/prefetch，剩余 key 才调 segmap；去掉 `to_vec()`；中期本地缓存 seg 元数据，segmap 兜底。
- Confidence: high
- Status: CONFIRMED

### OR-15 [medium] prefetch 绕过 read budget/get_sem，scratch 拷贝且上限 64×row/256MiB
- Sources: EE-08
- Dimensions: 效率
- Verified evidence: `get.rs:143-301`（:242,:246）；`lib.rs:163-165,3586-3616`；`get.rs:417-438,1233-1234`
- Verified behavior & impact: prefetch 直接 S3 GET 到 `vec![0u8; row_bytes]`，不计 `inflight_read_bytes`、不取 get_sem、不检查 budget；上限仅 PrefetchCache 64 项/256MiB；叠加在 `max_inflight_reads=32` 之上；命中路径再 memcpy 且不计 zero_copy。读准入 ETA 低估。
- Recommendation: prefetch 纳入同一 budget/semaphore 或设独立限额并计入 inflight；命中移交数据避免二次拷贝。
- Confidence: high
- Status: CONFIRMED

### OR-16 [medium] GC 每 tick 全量 backlog 遍历；逐 tombstone 扫描全部 namespace
- Sources: EE-12
- Dimensions: 效率
- Verified evidence: `gc.rs:574-615,495-541`；`main.rs:186-221`；`config.rs:99-101`
- Verified behavior & impact: 有 backlog 时每 500ms 遍历全部 due/retry 索引计数（读锁下）；淘汰每条 tombstone 对 M 个 ns 各做 `leaf_index.first()` + key 元组 clone；1M due 墓碑 × `gc_max_purges_per_tick=2000` 排空 ~250s 的持续扫描。量化为估算。
- Recommendation: backlog 改维护计数/淘汰时扣减；候选改全局最小堆/每 ns 缓存 top。
- Confidence: high
- Status: CONFIRMED

### OR-17 [medium] GET 单对象热路径锁 fan-out 与每对象堆分配
- Sources: EE-05（严重度 high→medium）
- Dimensions: 效率
- Verified evidence: `get.rs:327,333,355,382,396,411-415,428-430,447,730-747`；`lib.rs:880-886,1156-1173`；`get.rs:32-58`
- Verified behavior & impact: 单次成功 GET 约 9-12 次锁/信号量操作（budget×2、control×2、breaker、prefetch、presence×2、slot_region、ns、get_sem），其中 budget/control/prefetch/breaker 为全局 Mutex；另有约 14 次小堆分配（路径/签名/头构造）。多 tokio worker 高 QPS 下竞争集中。**修正**：常数因子、无正确性影响、量级未实测 → medium。
- Recommendation: s3/mac key/breaker 计数改 ArcSwap/原子；access 上报改 sharded ring；合并 budget 结算；成功路径预分配。
- Confidence: high
- Status: CONFIRMED

### OR-18 [medium] Range 被忽略（200）时从 0 无界 discard 到首个目标偏移
- Sources: EE-13
- Dimensions: 效率
- Verified evidence: `http1.rs:1138-1154,1170-1189`；`get.rs:1011-1012`；engine `config.rs:553-557`（segment_max_bytes 默认 256MiB）
- Verified behavior & impact: 200 响应（服务端/代理忽略 Range）时逐行先 `discard(gap)` 再读入；偏移靠后的小 span 请求要读取并丢弃 0..row.off 全部字节（数十倍带宽/CPU 放大并占满 get timeout）。触发前提：真实 RustFS/代理返回 200（UNVERIFIED，mocks3 支持 206）。
- Recommendation: 200 且 `req_start` 超阈值（如 >2×span）时直接失败并标记 `range_ignored` 触发上层回退/禁用 segment。
- Confidence: high（行为）/ low（实际触发面）
- Status: CONFIRMED

### OR-19 [medium] segment PUT 额外整组 memcpy；失败回退串行逐 key 且先等 1s delete
- Sources: EE-14
- Dimensions: 效率
- Verified evidence: `put.rs:350-385,392-398,492-517,197-222,228-237`
- Verified behavior & impact: segment 组先拼装 `row*key_count` 堆缓冲（8×20MiB=160MiB 多一次 memcpy，估 8-16ms）；失败路径先 1s 超时的 best-effort delete 再串行 `upload_one`（无并发窗口），放大尾延迟与重复写流量。
- Recommendation: 回退改用 `perform_uploads` 并发窗口；delete 移后台/并行；大组考虑 vectored I/O 或缩小默认组。
- Confidence: high
- Status: CONFIRMED

### OR-20 [medium] segment chunk 的 verify/墓碑核实查 legacy `kv/` key，404 即"确认缺失"
- Sources: CM-04, ARC-06（MG-5）
- Dimensions: 代码
- Verified evidence: `gc.rs:202,203-213,129-131,233-238`；测试固化 `gc.rs:2966-2978`
- Verified behavior & impact: `verify_pending_tombstones` 对任意 key 都构造 `object_key_for_kid`（不用 `o.seg`）；segment chunk 的 legacy key 不存在 → HEAD 404 → `Some(true)` → 直接 tombstone，verify 保护对 segment 失效；一次误报即可删除健康 chunk 元数据（末引用时进而删整个 segment 对象）。
- Recommendation: `PendingVerify` 携带 `seg/seg_off`，segment 用 HEAD/Range GET 校验对应行；补"segment 存在时应 rejected"的单测（当前测试固化了错误语义）。
- Confidence: high
- Status: CONFIRMED

### OR-21 [medium] GC 异步删除/verify 墓碑缺少对象版本复核，与 re-publish 存在窄窗口竞态
- Sources: CM-05, CM-13（MG-6）
- Dimensions: 代码
- Verified evidence: `gc.rs:858-871,898-935`（:924 仅检查 meta 状态）；`state.rs:893-915`（Tomb→Present）；`gc.rs:203-213,233-238`（verify 用派发时的 expected）
- Verified behavior & impact: 物理删除在锁外进行，结果应用时仅检查 meta 是否仍为 Tomb；若删除执行期间同 key re-publish（Tomb→Present），DELETE 落在新 PUT 之后 → 新对象被物理删除而状态 Present（"Present 但对象不存在"）。verify 异步完成后也不比较当前 xxh3/len 是否已变更。窄窗口、需真实并发注入验证。
- Recommendation: 删除携带版本/xxh3 并在应用前复核；verify 命中后在写锁内比较当前对象与验证目标一致才 tombstone。
- Confidence: medium（竞态需运行复现）
- Status: CONFIRMED

### OR-22 [medium] WAL replay 重置 Temp t_store、tombstone at_ms 与 LRU t_access
- Sources: CM-06
- Dimensions: 代码
- Verified evidence: `snapshot.rs:180-224`（:212,:215）；`state.rs:786-793,830-831`；`docs/ops-runbook.md:120-122`；`snapshot.rs:2274+`（测试不断言时间戳）
- Verified behavior & impact: 重启回放把回放时间当作 t_store/t_access/at_ms → Temp TTL 重新起算、tombstone 宽限延长、LRU 顺序污染；文档已承认未修复。触发前提：每次 kvcat 重启且存在 WAL 增量。
- Recommendation: Delta/ObjMeta 携带原始时间戳，replay 恢复原值；至少补时间戳断言测试并文档化多次重启的语义。
- Confidence: high
- Status: CONFIRMED

### OR-23 [medium] FFI `deadline_s` 可在 queue 锁内 panic + 全仓 `.lock().unwrap()` 中毒不可恢复
- Sources: CM-08, CM-09（MG-9）
- Dimensions: 代码
- Verified evidence: `lib.rs:3469,3484-3507`；`config.rs:399-401`；`lib.rs:3313-3355`（catch_unwind 仅包 job）；kvcat `state.rs:1392-1408` 等
- Verified behavior & impact: `Duration::from_secs_f64(1e300)`/`Instant` 加法溢出 panic 时持有 queue Mutex → 中毒，后续所有 `.unwrap()` 持续 panic（engine 与 kvcat 全部锁路径同模式）；dispatcher 的 catch_unwind 不重建锁。异常/恶意 Python 调用即可使引擎永久失效。`row_bytes=0` 仅在两侧配置均 0 的退化输入下成立（次要）。
- Recommendation: 入口 clamp `deadline_s`（复用 deadline_cap），`Duration::try_from_secs_f64`+`Instant::checked_add`；引入 parking_lot 或 `unwrap_or_else(|e| e.into_inner())` 恢复策略。
- Confidence: high
- Status: CONFIRMED

### OR-24 [medium] 配置校验缺口：未知字段吸收、空 endpoints、NaN 浮点、kvcat 枚举未校验
- Sources: CM-11
- Dimensions: 代码
- Verified evidence: `engine/config.rs:303-305,414-419`；`http1.rs` `endpoint()`（`% endpoints.len()`，空 Vec 运行时 panic）；kvcat `config.rs:326-405`；`dwpd.rs:248-258`；`python/kvs3/config.py:86-95`
- Verified behavior & impact: engine config 无 `deny_unknown_fields`、endpoints/bucket 可空（Python 侧才拦截）；kvcat validate 不校验 write_meter_source/verify_max_queue/temp_bucket；Python `_get_float` 对 NaN 比较恒 false 可通过（NaN to_json 后 Rust serde 拒绝，表现为启动失败）。
- Recommendation: Rust 配置加 `deny_unknown_fields` + endpoint/bucket 非空；kvcat 校验所有枚举/上界；Python `_get_float` 加 `math.isfinite`。
- Confidence: high
- Status: CONFIRMED

### OR-25 [medium] `Engine::start`/`close` 生命周期竞态与遗留状态
- Sources: CM-12
- Dimensions: 代码
- Verified evidence: `lib.rs:3723-3779`（:3724 load、:3762-3763 先设 slot_region/dispatcher、:3776 store）；`lib.rs:4309-4358`（close）；无 `impl Drop for Engine`；`lib.rs:1128`（await_rdma_releases 未被 close 调用）
- Verified behavior & impact: GIL 已释放（allow_threads）下 check-then-act 非原子 → 并发 start 可双 runtime/双 dispatcher；二次 start 静默忽略新 region；startup_probe=fail 失败时 slot_region/dispatcher 已残留；无 Drop 兜底，close 不等待 RDMA release 窗口。
- Recommendation: CAS 状态机（Starting/Started/Closed）保护；失败路径完整回滚；实现幂等 Drop；close 内先 `await_rdma_releases`。
- Confidence: high
- Status: CONFIRMED

### OR-26 [medium] 基准结果与 HEAD 不一致，且存在测量污染
- Sources: EE-15
- Dimensions: 效率 / 工程
- Verified evidence: `benches/results/loopback-1797937931.json`（build 32b6a4e）、`profile-1797988695.json`/`profile-after.json`（91ca0ab）、`profile-1797989856.json`（adf7b34），HEAD=7def267；`benches/loopback_bench.py:100,116-117`；`mocks3/api.rs:299,306`；`benches/profile_segments.py:126,297`
- Verified behavior & impact: 全部结果非当前 HEAD；GET 数字（3.51/4.15 GiB/s、0.278ms）反映 mocks3 双重拷贝 + 0.2ms 轮询 + legacy JSON PUT（bench 未启用 segment/RDMA）；tier_lookup 用 FakeEngine（文件内 note 自认）。
- Recommendation: 以 HEAD 重建后重跑并把 build_id/config hash 作断言；提供 engine-only/segment/RDMA 场景；计时用完成回调而非 0.2ms 轮询。
- Confidence: high
- Status: CONFIRMED

### OR-27 [medium] Python 调度热路径每键/每轮开销
- Sources: EE-10, EE-11（MG-11）
- Dimensions: 效率
- Verified evidence: `vllm_tier.py:320-390,460,531,578,580-581,665`；`metrics.py:208-211,226-228`；`lib.rs:3818-3835`；`presence.rs:520-526`；`request_state.py:78-90`
- Verified behavior & impact: 每键 metrics 标签 tuple 构造；`lookup_probe` 内 `is_tentative` 重复 presence 探测；prefix_info 缓存键 `(id,len)` 使 prefix 增长时 O(P) 全量重算（整请求 O(P²)）；`_count_inflight` 每次 submit/每条 completion O(J) 扫描。bench 数据显示 absent lookup 反而更慢（0.33→1.24µs/key）。量化基于仓库内（非 HEAD）bench。
- Recommendation: 预计算 label key 常量；`lookup_probe` 单次哈希合并；维护整型 inflight 计数；prefix_info 增量缓存。
- Confidence: high
- Status: CONFIRMED

### OR-28 [medium] 镜像构建丢失源码 commit，`__build_id__` 必为 `unknown`
- Sources: EM-05
- Dimensions: 工程
- Verified evidence: `crates/kvs3-engine/build.rs:4-24`；`build-image.sh:167-180,189-194,225-240`；`Dockerfile:30,45-52,82-89`
- Verified behavior & impact: 构建上下文无 `.git`、builder 未装 git、无 KVS3_BUILD_ID build-arg；manifest/labels 均无 commit。镜像 wheel `__build_id__` 静态推导为 unknown，provenance 只能靠 built_at，`harness.native_build_status` 的 stale 判断失效。
- Recommendation: `build-image.sh` 传 `KVS3_BUILD_ID=$(git rev-parse HEAD)`（含脏标记），build.rs 优先读 env；commit 写入 wheel 元数据/manifest/labels/SHA256SUMS 并校验。
- Confidence: high（静态推导）/ 中（实际镜像值未构建验证）
- Status: CONFIRMED

### OR-29 [medium] 工具链与构建工具未固定；maturin 构建未 `--locked`
- Sources: EM-06
- Dimensions: 工程
- Verified evidence: `Cargo.toml:10-13`（无 rust-version）；`ci.yml:12-13,16,27-28`；`Dockerfile:2,32-34,43,52`；`build-image.sh:11`
- Verified behavior & impact: CI 浮动 stable vs 镜像 1.98.0；rustup 安装脚本无校验和；maturin 浮动 `>=1,<2`；maturin build（Dockerfile:52）无 `--locked`（Cargo.lock 在 wheel 构建阶段仍可被解析更新）；actions 用 tag 引用。
- Recommendation: 提交 `rust-toolchain.toml`+MSRV；固定 maturin 精确版本与 actions SHA；maturin 加 `--locked`；rustup 校验和或 digest 固定 builder。
- Confidence: high
- Status: CONFIRMED

### OR-30 [medium] 发布合规与版本治理不足；过期预构建 wheel 可绕过校验
- Sources: EM-07
- Dimensions: 工程
- Verified evidence: 无 LICENSE/CHANGELOG/SECURITY（ls 确认）；`Cargo.toml:13` 声明 Apache-2.0；版本 5 处分散；本地 `dist/kvs3-0.1.0-...whl` METADATA 实测 `Requires-Python: >=3.10` vs pyproject `>=3.12`；`verify_wheel.py:18-46` 不查 Requires-Python/build_id；`build-image.sh:129-139` `--prebuilt` 接受任意 `dist/kvs3-*.whl`
- Verified behavior & impact: `--prebuilt` 路径可装入来源/约束漂移的 wheel；版本升级易漏改。
- Recommendation: 补 LICENSE/CHANGELOG/SECURITY 与 pyproject license 字段；单点版本生成或一致性测试；verify_wheel 校验 Requires-Python 与 build_id；过期 wheel 默认拒绝。
- Confidence: high
- Status: CONFIRMED

### OR-31 [medium] "100% 覆盖率"仅统计 Python unit + FakeEngine
- Sources: EM-08
- Dimensions: 工程
- Verified evidence: `ci.yml:40`；`tests/conftest.py:328-342`；`dev-docs/kvs3-dev-plan.md:1755-1757`
- Verified behavior & impact: contract/engine/e2e 不进覆盖率；Rust 无覆盖率门禁（计划要求 Python 与 crates/ ≥80% 行覆盖），segment/durability/WAL/RDMA 等 Rust 路径无覆盖率回退保护。
- Recommendation: CI 增加 `cargo llvm-cov` 阈值；合并 Python 各层覆盖率报告；命名上明确"Python unit-only 100%"。
- Confidence: high
- Status: CONFIRMED

### OR-32 [medium] 文档声称的真机/benchmark 验证在仓库内不可追溯
- Sources: EM-09
- Dimensions: 工程
- Verified evidence: `README.md:44-46`；`docs/install-deploy.md:3-5,39,288`；`.gitignore:9`；`benches/run_g0.sh:5-12`；`tests/real/test_real_components.py:36-50`
- Verified behavior & impact: 仓库无原始测试报告/benchmark 证据（现有 4 个结果文件 build_id 均非 HEAD）；发布评审者无法复现或核验"已测试"声明。
- Recommendation: 提交脱敏结果摘要与原始证据（commit/镜像 digest/版本/命令/指标）到 `docs/reports/`，文档引用具体文件；nightly 真机结果作为发布记录。
- Confidence: high
- Status: CONFIRMED

### OR-33 [medium] 数据/控制面仅明文 HTTP，`ObjectStore` 不可替换、`put_conditional` 默认无条件写
- Sources: EM-10, ARC-11（MG-12；ARC-11 的条件写/抽象点独立在此强调）
- Dimensions: 架构 / 工程
- Verified evidence: `docs/install-deploy.md:41,284`；`README.md:48-61,114`；`deploy/kvcat/kvcat.toml:2-5`（模板注释仅"建议防火墙"，非强制）；`api.rs:23-24,88-93`（healthz/metrics 无鉴权）；`engine/config.rs:414-419`；`http1.rs:27,1207`；`s3/mod.rs:190-227`（:210-213 默认忽略 if_match）；`lib.rs:1721-1730`
- Verified behavior & impact: Bearer/SigV4/对象元数据明文传输，跨主机/多租户网络可被窃听篡改；模板对多机监听 0.0.0.0 只给注释建议；`put_conditional` trait 默认实现无条件 PUT——未来新增未覆写该方法的 store 会让 epoch CAS 静默退化为覆盖写（fencing 失效）。
- Recommendation: runbook 硬性网络隔离 + TLS 终止/mTLS 示例；metrics/healthz 限监听或可选 token；`put_conditional` 默认返回 StoreError 而非无条件写；数据面能力收进 trait/独立 DataPlaneStore。
- Confidence: high
- Status: CONFIRMED

### OR-34 [medium] systemd 服务与容器均以 root 运行，无沙箱加固
- Sources: EM-11
- Dimensions: 工程
- Verified evidence: `deploy/kvcat/kvcat.service:7-12`；`deploy/rustfs/rustfs.service:6-11`；`Dockerfile:73,122`；`deploy/docker/README.md:58`
- Verified behavior & impact: 无 `User=/NoNewPrivileges/ProtectSystem/PrivateTmp` 等；vLLM 容器 root 运行（自认"matches upstream"）；进程被利用即宿主/容器 root + 全部挂载凭据。
- Recommendation: 专用系统用户 + systemd 沙箱指令；容器提供非 root 选项与只读挂载。
- Confidence: high
- Status: CONFIRMED

### OR-35 [medium] 文档引用的中继/启停脚本与 `KVS3_RELAY_*` 不在仓库
- Sources: EM-12
- Dimensions: 工程
- Verified evidence: `docs/install-deploy.md:350,357-358,410,423,436,440`；`docs/config-reference.md:392`；grep/find 确认零实现
- Verified behavior & impact: 按文档排障（"空闲 10s verify_fail/tombstone"）拿不到修复版脚本，事故结论不可验证，存在"看似已修复实际未部署"风险。
- Recommendation: 脚本纳入仓库或标注环境自备 + 版本哈希；移除无实现的 env 表项；CI 加文档引用存在性检查。
- Confidence: high
- Status: CONFIRMED

### OR-36 [medium] Docker 构建无 CI；`.dockerignore` 对实际构建无效；runtime 不校验产物哈希
- Sources: EM-13
- Dimensions: 工程
- Verified evidence: `ci.yml:8-48`（无 docker 任务）；`build-image.sh:167-180`（未复制 .dockerignore）；`Dockerfile:46-47,62-63,75,96`
- Verified behavior & impact: 镜像脚本/模板改动只能人工构建时暴露；直接按 Dockerfile 构建因缺 `src/`/`artifacts/` 失败；镜像内产物完整性依赖外部脚本，安装前无 `sha256sum -c`。
- Recommendation: nightly 至少跑一次 `build-image.sh --dry-run` + `--prebuilt` runtime 构建/smoke；上下文复制 `.dockerignore`；Dockerfile 安装前校验 SHA256SUMS。
- Confidence: high
- Status: CONFIRMED

### OR-37 [medium] segment GET 的 MAC 校验在空 `mac` 时 fail-open，与 legacy fail-closed 不一致
- Sources: ARC-09
- Dimensions: 代码 / 架构
- Verified evidence: `get.rs:1040-1048`；`http1.rs:718-733`；`verify.rs:78-88`
- Verified behavior & impact: 配置 `mac_key` 时 segment 行仅 `!row.mac.is_empty()` 才校验——先写 segment 后开 MAC、或迁移丢字段时，legacy 拒读而 segment 静默接受，破坏统一完整性边界。
- Recommendation: `mac_key` 存在时 segment 空 mac 按 FAIL_CORRUPT 处理（与 legacy 对齐）；迁移期显式兼容开关 + 补测试。
- Confidence: high
- Status: CONFIRMED

### OR-38 [medium] temp_bucket / meta bucket / bucket 跨进程配置无握手校验
- Sources: ARC-10
- Dimensions: 架构
- Verified evidence: `engine/config.rs:143-155,390-396`；`lib.rs:852-859`；`python/kvs3/config.py:601-623`；kvcat `config.rs:126-133`；`state.rs:2103-2206`；`api.rs:230-249`
- Verified behavior & impact: 两侧 temp_bucket 各自路由（PUT 写 A 桶、TTL/GC/verify 在 B 桶 → 孤儿泄漏或 404 误 tombstone）；register/heartbeat 不携带 bucket/temp_bucket/catalog_meta_bucket，错配零提示（叠加 OR-12 后 bucket 校验也是死代码）。
- Recommendation: register/heartbeat 上报三桶配置并 409 mismatch；`kvs3.tools.lint` 增加跨文件 preflight。
- Confidence: high
- Status: CONFIRMED

### OR-39 [medium] state/WAL/协议无 schema 版本与降级护栏
- Sources: ARC-08
- Dimensions: 架构
- Verified evidence: `snapshot.rs:117-132,138-145`；`state.rs:148-159`；`snapfmt.rs:14`；`api.rs:21-39`
- Verified behavior & impact: 旧版本 serde 忽略新字段并可在下次 persist 以无 `seg/durability` 的 state 覆盖（叠加 OR-11 的 1h 清扫 → segment 索引永久丢失）；HTTP 协议无版本/能力协商。
- Recommendation: state/WAL/snapshot 加 `format_version`，读到更高版本 fail-closed 不写回；register/heartbeat 响应带能力字段并记录兼容矩阵。
- Confidence: high
- Status: CONFIRMED

### OR-40 [medium] instance 级读写开关仅内存，kvcat 重启/实例重启后默认重新开放
- Sources: ARC-07
- Dimensions: 架构
- Verified evidence: `state.rs:2209-2219,1282,1336,2127-2135`；`snapshot.rs:117-132`（ns 级 read/write_enabled 有持久化 :129-130，instance 级无）；`compat.py:193-202`
- Verified behavior & impact: admin flags 关闭某实例后 kvcat 重启即丢失；实例 ID 缺省 `hostname:pid:dp_rank`，vLLM 重启换 pid 后旧标记自然失效。
- Recommendation: 按稳定 `engine_id` 持久化 instance flags；新实例默认策略可配置（fail-closed 或保留期）。
- Confidence: high
- Status: CONFIRMED

### OR-41 [medium] mocks3 未实现 multipart/If-Match，键名校验过宽
- Sources: ARC-12
- Dimensions: 工程 / 代码
- Verified evidence: `crates/kvs3-mocks3/src/api.rs:44-68`；`rustfs_rules.rs:2-13`；`http1.rs:1845+`（客户端侧 multipart 存在）
- Verified behavior & impact: RDMA PUT 的 multipart 三阶段/Abort、epoch 条件写 412 路径无法在 tier-1 回归；键名边界 bug 可能只在真实 RustFS 暴露。
- Recommendation: mocks3 实现最小 multipart/If-Match/更严键名规则；RDMA PUT 控制流测试放 mocks3 集成层。
- Confidence: high
- Status: CONFIRMED

### OR-42 [medium] 多租户 gateway 仅库函数；`tenant` 未被消费；文档字段名漂移
- Sources: ARC-13
- Dimensions: 架构
- Verified evidence: `gateway/plugin.py:53-95`；`request_state.py:157`（tenant 解析，policies/metrics 零消费）；`docs/config-reference.md:417`、`docs/migration-r3.md:63`（写 `gateway_sig`）vs `hints.py:10`（字段为 `sig`）；deploy/ 无 gateway 文件
- Verified behavior & impact: 直连部署下 tenant 隔离无代码保证；文档字段漂移误导网关实现。
- Recommendation: 提供可运行 gateway 集成示例或把租户下沉到 namespace 生成；tenant 进指标/审计或删除；统一字段名。
- Confidence: high
- Status: CONFIRMED

### OR-43 [low] 命名空间回收遗留 WAL；legacy 发现条件偏窄
- Sources: CM-14
- Dimensions: 代码
- Verified evidence: `gc.rs:284-326`（:320-323 仅删 snap/state）；`state.rs:1713-1721`；`snapshot.rs:960-989`
- Verified behavior & impact: 回收后 meta 桶残留孤儿 WAL 对象；新旧布局并存时 legacy ns 不会被加载（互斥回退而非合并）。
- Recommendation: 回收复用 `cleanup_wal_objects`；legacy 列表与分区列表合并去重。
- Confidence: high
- Status: CONFIRMED

### OR-44 [low] 签名 hint 无 nonce 重放保护、digest 未绑定请求；`all` 模式无效 hint 仍取客户端 max_off
- Sources: CM-15
- Dimensions: 代码
- Verified evidence: `hints.py:46-78`；`request_state.py:119-120,148-153`
- Verified behavior & impact: 300s 窗口内截获的 hint 可重放影响 class/durability/persist/max_offload；`all` 模式 invalid 不置 rejected，客户端 max_offload_tokens 仍生效。
- Recommendation: 引擎侧校验请求摘要 + nonce 去重；invalid 时置 rejected 并忽略客户端 max_off。
- Confidence: medium
- Status: CONFIRMED

### OR-45 [low] SigV4 解析器按字节下标切 `&str`，非 ASCII 输入可 panic
- Sources: CM-16（严重度 low/medium→low）
- Dimensions: 代码
- Verified evidence: `sigv4.rs:52-70`（`&s[8..9]`、`s[a..b]`）；`:188-204`（`&s[i+1..i+3]`）
- Verified behavior & impact: 库内确定 panic；远程可达性受 `HeaderValue::to_str`/URI 解析 ASCII 约束（UNVERIFIED），主要风险在测试与未来调用方。
- Recommendation: 先 `is_ascii()` 校验或全程按字节解析；补恶意 UTF-8 单测。
- Confidence: high（库内）/ low（远程）
- Status: CONFIRMED

### OR-46 [low] 文档/注释与实现漂移：WAL 命名与槽位"校验后才写"断言
- Sources: CM-17, ARC-14（MG-10）
- Dimensions: 工程 / 代码
- Verified evidence: `docs/architecture.md:19-26,192`；`docs/config-reference.md:343,365`；`docs/ops-runbook.md:76-85`；`get.rs:518-519`；`http1.rs:960-986`（:969 先写 dst、:985 才校验）；`snapshot.rs:45-56,397`
- Verified behavior & impact: 运维按文档找 `wal-latest.zst` 会找错对象、误判 RPO；"槽位在失败时保持原值"的错误认知影响异常恢复设计。
- Recommendation: 同步四份文档为 `wal/{state_id}-{first}-{last}.zst` 与"头部校验后流式写入、xxh3/MAC 失败则 job 失败（槽位可能已被覆盖）"；文档路径纳入契约测试。
- Confidence: high
- Status: CONFIRMED

### OR-47 [low] HTTP/PUT 每对象多层 BTreeMap/路径/签名分配；segment 行级 MAC 用分配版
- Sources: EE-16
- Dimensions: 效率
- Verified evidence: `put.rs:841-857`；`http1.rs:2045-2053,1553-1578,467-478,602-613,1708-1720,988,1183`；`sigv4.rs:354-360,495-505`；`get.rs:1043`；`xxh3.rs:39-56`
- Verified behavior & impact: legacy PUT 每对象估 60+ 次小分配 + 2 次 header map；GET 约 14 次；同路径编码两次；小 row/高 QPS 下放大 CPU。
- Recommendation: 引擎直构 lowercase `x-amz-meta-*`；签名复用 encoded path；删无用 `IntoResponse.xxh3`；segment MAC 改 `*_into` 栈缓冲。
- Confidence: high
- Status: CONFIRMED

### OR-48 [low] dispatcher 每轮 O(n) 过期重建；kvcat heartbeat O(N²) shares
- Sources: EE-17
- Dimensions: 效率
- Verified evidence: `lib.rs:2331-2355,3224-3266,3470,2615-2626,3106,3273`；`state.rs:2127-2193`
- Verified behavior & impact: 队列满 1024 时每轮全量重建 Vec + 线性扫描 + `remove(i)` 平移；N 实例每秒 N×O(N) shares 重算且全局写锁串行。
- Recommendation: `retain` 原地过期；读队列按 priority 堆；shares 只在需求/实例集变化或固定节拍重算。
- Confidence: high
- Status: CONFIRMED

### OR-49 [low] 缺依赖漏洞/许可证扫描、SBOM 与更新策略
- Sources: EM-14
- Dimensions: 工程
- Verified evidence: `.github/` 仅 `workflows/ci.yml`；无 dependabot/renovate/deny.toml/cargo-audit/pip-audit/SBOM/SECURITY；`Cargo.lock` 为 v4 但无审计
- Verified behavior & impact: CVE/许可证变化无门禁；发布无 SBOM。
- Recommendation: cargo-deny/pip-audit 定时任务；Dependabot；镜像构建产出 SBOM；SECURITY 文件。
- Confidence: high
- Status: CONFIRMED

### OR-50 [low] 超大单体文件与 crate 级 dead_code 豁免、重复 helper
- Sources: CM-19（PARTIAL：allow(dead_code) 为 3 个 crate 根而非 4 个；snapshot.rs 1179、state.rs 2478）
- Dimensions: 代码
- Verified evidence: `lib.rs:1,4375,11710`（测试 63%）；`gc.rs:1027/2998`；`snapshot.rs:1179/3074`；`state.rs:2478/3687`；`http1.rs:2241/4002`；`constant_time_eq` sigv4.rs:695 与 kvcat api.rs:46；URL 解析 sigv4.rs:677 与 http1.rs:1203
- Verified behavior & impact: 编译/审阅成本高；`allow(dead_code)` 掩盖废弃分支；重复 helper 行为漂移风险。
- Recommendation: 拆分 engine lib.rs、测试外移；局部化 dead_code 豁免；合并公共 helper。
- Confidence: high
- Status: PARTIAL（见 §2 CM-19 修正点）

## 5. 报告中的其他事实错误 / 表述更正

1. **EE 报告"主要优势 3"数字错误**：写"325.8µs vs 1285.8µs（profile-1797989856.json）"；实测该文件 `ffi_packed_batch_us=50.4`、`ffi_packed_single_wrapper_2048_us=1327.8`、`legacy_single_key_2048_us=392.6`。结论方向（packed 批量显著更快）不变，数字需更正。
2. **CM-19 "四个 crate 根有 `#![allow(dead_code)]`"**：实际 3 个（engine `lib.rs:1`、kvcat `lib.rs:1`、mocks3 `main.rs:1`；`kvs3-common/src/lib.rs` 无）。
3. **EE-04 行号**：`enqueue_publishes` 在 `lib.rs:1240-1258`（报告 1201-1219 为 queue_frontier/mark_absent 区域）；`queue_access_raw` 在 1156-1173（报告 1123）。
4. **EE-03 行号**：启动 reconcile 的 spawn 在 `main.rs:422-428`（报告引 208-211，该处为 GC 循环）；小时循环 394-410 引证正确。
5. **CM-19 行号偏移**：`snapshot.rs` 测试起点 1179（报告 1180）、`state.rs` 2478（报告 2479）。
6. **EM-04/EM-03 小偏差**：`tier3_real.sh` 相关行为到第 48 行（报告 45-47）；`ci.yml` 实际 48 行（报告引 19-47/22-49）。均不影响结论。
7. **EE 报告优势 2 笔误**："`lib.rs:1156-1134`"应为 1156-1173（queue_access_raw）。
8. **EM-10 表述收窄**：`kvcat.toml:2-4` 实际是注释"建议用防火墙/安全组限制端口"，模板默认仍是 127.0.0.1:7070；"没有强制"成立，但"模板本身监听 0.0.0.0"的读法需修正为"模板注释建议多机时显式设 0.0.0.0"。
9. **CM-02 影响收窄**：最小权限 IAM（kvcat-policy 仅 `kv-*/kv/*` Delete）下"删除任意桶对象"受限；但 `kv/{其它ns}/...` 跨 namespace 删除、以及 IAM 更宽/共享桶部署下的任意 key 删除成立。
10. **ARC-07 精确化**：`PersistedNsState` 持久化了 **ns 级** read/write_enabled（snapshot.rs:129-130），仅 **instance 级** flags 不持久化——报告表述已正确限定为 instance 级，此点为补充确认而非更正。
11. **CM-08 收窄**：`row_bytes=0` 需 JSON 与 Python 两侧均 0 才成立（Python row_bytes 为运行时注入、无校验），属退化输入；deadline panic 主向量不受影响。

## 6. 仅能运行 / 外部验证的事项

- 完整 GitHub CI 在真实干净 runner 上的逐步结果（numpy 是否预装、失败点顺序）——`cargo test` 不产出 bin 已被最小实验证实，但整条 CI 未跑。
- 1M/75万/22M 规模下快照重建、`from_ns` 克隆、state-latest 64MiB 阈值、reconcile/GC 的实测耗时与内存（`KVS3_PROFILE_N ... profile_` 未执行）。
- 真实 vLLM 0.35.0 兼容性（`compat.py` 属性探测、`drain_jobs` 调用时机、50ms 合并 liveness）与 mock↔real 完整 API/ABI 差异。
- 真实 RustFS 1.0.7/1.1.0：IAM 对 `seg/*`/meta Delete/`_epoch.json` 的实际拒绝行为、Range 206/200 行为（OR-18 触发面）、If-Match ETag 语义、multipart 与连接复用。
- NIXL/UCX RDMA：metadata 大小、decline/uncertain/deferred release 实际开销。
- CM-16 panic 的远程可达性（http::Uri/HeaderValue 对非 ASCII 的拒绝行为；建议 fuzz）。
- CM-03/CM-05/CM-13 竞态与 OR-22 重启漂移的并发/故障注入复现频率。
- 以 HEAD 重建 `_native`/mocks3 后重跑 benchmark（现有结果全部不可用）。
- 多实例（N≥100）下 heartbeat/delta/report 的 kvcat CPU 与锁等待压测。

## 7. 结论与 Top 优先级

**总体判断**：四份报告事实质量极高（63/64 CONFIRMED、1 PARTIAL、0 REJECTED），彼此交叉印证且无互相矛盾；评分 3/5 及其依据与仓库现状相符。最危险的不是单点 bug，而是三条系统性缺口：① kvcat 数据面信任边界（数据 token 即可引导删除/无界 ns/静默 durability 回退）；② 部署级一致性（IAM 布局漂移 + bucket 校验死代码 + 多桶共享单 kvcat），会让 segment/durability 等 R3 新特性在真实部署中"默认即坏"；③ CI 干净复现与真实环境门禁缺失，使上述问题不会被 PR 拦截。

**P0（在默认启用 R3 特性 / 多租户 / 正式发布之前）**
1. OR-02：kvcat publish/report/seg 输入白名单 + durability/class 严格解析 + ns 上限（CM-02/07/10）。
2. OR-03：IAM 补 `seg/*`、meta DeleteObject、`_epoch.json`、新 snap 路径，并加契约断言（CM-01/ARC-01）。
3. OR-01：修复 CI 干净复现（构建 kvcat/mocks3、声明 numpy、单一 CI 来源 + ruff/mypy）（EM-01/02/03）。
4. OR-05：修复 `drain_jobs` 取消合并写并补真实 Engine 测试（CM-03）。

**P1（生产化前必须）**
5. OR-12 + OR-38：bucket/temp_bucket/meta 握手校验与每桶独立 kvcat 拓扑（ARC-02/ARC-10）。
6. OR-11 + OR-39：segment 元数据可恢复（孤儿清扫保护/自描述）+ state/WAL 版本化 fail-closed（ARC-03/ARC-08）。
7. OR-20 + OR-21：verify 按对象（含 seg）校验并复核版本，消除 GC/re-publish 竞态（CM-04/ARC-06/CM-05/CM-13）。
8. OR-07/OR-08/OR-09：kvcat 规模化三项（快照重建门控、锁外序列化/分片、sweep 单次构造）（EE-01/EE-02/ARC-04/EE-03）。
9. OR-23：FFI 边界 clamp + 锁中毒恢复策略（CM-08/CM-09）。
10. OR-04：契约测试去自证、真实组件进 nightly 门禁（EM-04/CM-18）。

**P2（质量与运维收敛）**
11. 性能类：OR-06/13/14/15/16/17/19/26/27/47/48（publish 队列、kvcat 持锁开销、segmap/prefetch、GC 扫描、GET 锁 fan-out、segment PUT、基准重建、Python 热路径、分配、dispatcher/heartbeat）。
12. 安全基线：OR-33/34/37/44/45（TLS/明文、root 运行、MAC fail-open、hint 重放、SigV4 panic）。
13. 文档与治理：OR-28/29/30/31/32/35/36/40/41/42/43/46/49/50（provenance、工具链、发布合规、覆盖率口径、证据归档、脚本、Docker CI、flags 持久化、mocks3 语义、gateway、WAL 残留、文档漂移、扫描、单体文件）。

**总评**：仓库工程纪律（有界队列、fail-closed 配置/凭据、WAL/epoch 校验、针对性回归测试）明显高于同规模原型水平，但"可审计发布"与"多租户默认安全"两个宣称在当前 HEAD 均不成立；按 P0→P1 修复后，现有报告所述的其余问题大多为可控的渐进改进。