# kvs3 — RustFS(S3) cold KV tier for vLLM multi-instance deployments

Implementation of the plan in dev-docs/kvs3-dev-plan.md and the design in
dev-docs/vLLM-KV-FINAL_PLAN.md.

## Documentation

- docs/install-deploy.md — 安装、构建、部署、配置速查、Tier-1/Tier-2、现网测试环境映射、验证、升级/回滚/故障排查
- docs/config-reference.md — TierConfig / kvcat / 请求级参数 / 凭据与环境变量完整字段、默认值、校验规则
- docs/model-adaptation.md — 不同模型/TP/量化/MLA 的适应性配置、T0.7 标定流程、B* 计算与配置模板对照
- docs/architecture.md — 组件与数据布局
- docs/protocol.md — 键格式、元数据、kvcat/引擎协议
- docs/ops-runbook.md — 运维开关、故障处理、升级/回滚演练
- deploy/README.md — deploy/ 模板到目标路径映射与部署前必改项
- deploy/docker/README.md — vLLM 0.35.0 + kvs3 单镜像构建/打包脚本与 docker exec 全流程

## Layout

- crates/kvs3-common — keys, namespace hashing, fuse16 filter, S3 protocol types,
  minimal HTTP/1.1 client, SigV4 signer/verifier, memory store, xxh3.
- crates/kvs3-engine — PyO3 + tokio data-plane engine (kvs3._native.Engine):
  presence filter, SRPT scheduler, deadline/cancel, slot safety, breaker, budget, kvcat client.
- crates/kvs3-kvcat — directory service: snapshots/deltas, claim/publish/report,
  frontier counts, weighted max-min shares, DWPD token bucket, leaf-first LRU GC, epoch/fence,
  persistence and reconciliation.
- crates/kvs3-mocks3 — tier-1 mock S3 backend with fault rules and admin API.
- python/kvs3 — RustFSKVTier, config, namespace, policies, metrics,
  gateway plugin, tools (python -m kvs3.tools.configure/fingerprint/lint/warmup/smoke_keyname).
- deploy/, tests/, benches/, ci/, docs/.

## Build & test

**All local builds, tests, CI checks and e2e runs must execute in the dev container; do not run project code or tests on the host desktop session** (see `dev-docs/事故报告-2026-12-30-OpenCode自动恢复导致会话被杀.md`). The container has a private PID namespace, the pinned Rust/Python toolchains and `/proc`-sweep isolation for `kvs3 hold`.

~~~bash
# Build/refresh the dev image once (optional if KVS3_BUILD_PROXY is needed)
KVS3_BUILD_PROXY=http://proxy.example:7890 scripts/dev-container.sh build

scripts/dev-container.sh test-rust      # cargo test --workspace
scripts/dev-container.sh test-python    # pytest tests/unit against built wheel
scripts/dev-container.sh test-integration # contract + engine + mocks3
scripts/dev-container.sh test-e2e       # tests/e2e
scripts/dev-container.sh gate           # lint/static checks + clippy + fmt
scripts/dev-container.sh exec <command...>
~~~

The wrapper mounts the repository at `/work` and keeps cargo/target/wheel caches in Docker volumes; it never invokes project tools on the host.

vLLM is mocked by tests/mock_vllm (v0.35.0 shape) for unit/contract/CI tests; both
real vLLM 0.35.0 e2e (Qwen1.5B on RTX 4090) and RustFS deployment paths are documented
in docs/install-deploy.md; measured evidence is tracked in proof/claims.toml.

**Transport scope / deployment switch:** all kvcat control traffic always uses HTTP/1.1 over
TCP. Data path defaults to HTTP/1.1 and can be switched per deployment with `rdma.mode`
(`http` / `get` / `rdma`) or the `KVS3_TRANSPORT_MODE=http|get|rdma` environment override:
- `http`: pure HTTP GET/PUT (default).
- `get`: optional RustFS NIXL RDMA GET; PUT stays HTTP.
- `rdma`: RDMA GET plus safe multipart RDMA PUT (CreateMultipartUpload HTTP → UploadPart RDMA
  from the registered slot → verify reply/bytes/ETag → Complete HTTP; decline/ignore falls back to
  HTTP PutObject; direct RDMA PutObject is never used because a declined empty-body PUT could write
  a 0-byte poison object).
The engine dynamically loads `libnixl_capi.so`, registers the slot region with NIXL/UCX and sends
signed `x-rustfs-nixl-agent/metadata/buffer` headers. RDMA GET checks the slot's xxh3/MAC after
the transfer, falls back to HTTP on decline, and uses `release_token`/`deferred_release` for
uncertain transfers. Requires RustFS built with `--features nixl` + `RUSTFS_NIXL_ENABLE=true` and
RDMA NICs/NIXL 1.6 (see docs/install-deploy.md, docs/architecture.md, docs/protocol.md).

## Quick start: Tier-1 local mock environment

~~~bash
cargo build -p kvs3-mocks3 -p kvs3-kvcat
tests/env/tier1.sh up
tests/env/tier1.sh status
tests/env/tier1.sh down
~~~

## Quick start: Docker image (vLLM 0.35.0 + kvs3)

~~~bash
# One-command image build/pack (default writes dist/kvs3-<版本>-vllm0.35.0-linux-amd64.tar.gz + .sha256)
deploy/docker/build-image.sh

# Or use prebuilt artifacts (offline, no builder stage)
deploy/docker/build-image.sh --prebuilt --offline \
  --wheel dist/kvs3-<版本>-cp312-abi3-manylinux_2_34_x86_64.whl \
  --kvcat target/release/kvcat --mocks3 target/release/mocks3 --no-save
~~~

The image runs as an idle toolbox (kvs3 hold), and all model operations are direct
docker exec commands. A read-only deployment self-check is available with
`docker run --rm <image> doctor` (or `kvs3 doctor` for the standalone script): kvs3 configure plan, kvs3 configure generate --out /etc/kvs3/vllm-config.json,
kvs3 serve <vllm serve args>, kvs3 configure check --runtime-log /var/log/kvs3/vllm.log
(or convenience kvs3 check). See deploy/docker/README.md for two-host runbook.

## Quick start: Tier-2 / production deployment

Generate/validate a model-adapted config with the offline tool:

~~~bash
python -m kvs3.tools.configure plan --model-dir /path/to/model --revision r --quant bf16 --base site.json
python -m kvs3.tools.configure generate --base site.json --model-dir /path/to/model \
  --revision r --quant bf16 --calibration calibration.json --out vllm-config.json
python -m kvs3.tools.configure check --config vllm-config.json --model-dir /path/to/model \
  --revision r --quant bf16 --calibration calibration.json
~~~

See docs/install-deploy.md, docs/model-adaptation.md and deploy/README.md. Typical order:

1. Build binaries (kvcat, mocks3) and wheel (maturin build --release --manifest-path crates/kvs3-engine/Cargo.toml).
2. Initialize RustFS buckets (deploy/rustfs/*, deploy/iam/*) and deploy kvcat (deploy/kvcat/*).
3. Install kvs3 wheel/site on GPU nodes, prepare 0600 credentials file, generate model_fp,
   fill deploy/vllm template or config JSON, pass --kv-transfer-config to vLLM.
4. Verify: python -m kvs3.tools.lint, tests/env/tier2.sh check, kvcat/vLLM health+metrics, A→B e2e.
5. Tier-2 quick gate: tests/env/tier2.sh check (KVS3_TIER2_ENDPOINT/BUCKET/CREDS_FILE/CATALOG_URL).

## Key configuration requirements

- vLLM config JSON must not contain plaintext AK/SK; credentials_file must be 0600 owned by service user.
- kv_load_failure_policy=recompute; namespace.hash_algo=sha256_cbor; model_fp 16-hex matches fingerprint tool.
- Current minimal S3 HTTP client supports http:// only (no HTTPS).
- Shared kvcat: all instances use the same bucket/namespace; catalog_url points to reachable kvcat.
- kvcat requires 0600 auth_token_file and admin_token_file (generate with umask 077); the engine sends catalog_token_file as Bearer and uses catalog_meta_bucket for metadata fallback. Default kvcat listen is 127.0.0.1:7070.
- cpu_bytes_to_use consumes real pinned memory and /dev/shm; size host memory/limits accordingly.
- Full schema and constraints: docs/config-reference.md.
