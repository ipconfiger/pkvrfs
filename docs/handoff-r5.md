# R5 verification/delivery handoff notes (unowned paths)

This change implemented verification/delivery items that live in owned paths.
Remaining items for unowned files are listed here and are not faked.

## EN-22 structured logging / correlation IDs
- Rust crates/kvs3-common/src/obs.rs, engine/kvcat logging, RespMeta
  request_id, X-KVS3-Trace, credential-generation retry, Python log bridge and
  kvs3 logs live outside owned paths. mocks3 emits x-amz-request-id per response.
- log_dropped_total alert anchors are in monitoring; metric is in
  deploy/monitoring/pending-metrics.toml.

## EN-20 directory deterministic simulation
- Requires crates/kvs3-sim, kvcat env/runtime, clock/entropy/HashMap conversion,
  clippy disallowed methods, mutant patches and nightly seeds (unowned).

## EN-24 Rust cleanup (tooling delivered)
- ci/check_coverage.py, ci/check_file_size.py, ci/unused_pub.py, baselines and
  allowlists are wired into lint. File-size debt for engine lib.rs, kvcat
  state.rs, common http1.rs and mocks3 api.rs is allowlisted with owner/expiry;
  unowned splits and dead-code cleanup remain.
- Coverage baseline covered/count=0 means not measured; seed via
  cargo llvm-cov report --json --summary-only and check_coverage.py --write-baseline.

## EN-15 dependency/license/SBOM and pyo3
- deny.toml, ci/exceptions.toml, ci/gen_exceptions.py, ci/check_sbom.py,
  dependabot and dependency-gate workflow delivered.
- pyo3 upgrade (Cargo/engine), root LICENSE/NOTICE/CHANGELOG and pyproject
  license field are outside owned paths. cargo-deny/pip-audit/cosign are not
  installed locally; workflows are real but unexecuted.

## EN-19 vLLM contract v2
- ci/vllm_symbols.py, tests/vllm_contract/symbols/used.toml (21 symbols incl.
  private deps with purpose), nightly main-lane issue automation and lint
  --check-used delivered.
- 0.35.0 snapshot needs real vLLM: run inside contract image
  python3 ci/vllm_symbols.py --export tests/vllm_contract/symbols/vllm-0.35.0.json.
- Mock rewrite and semantic scan/reset/release/events tests require tests/mock_vllm,
  tests/unit or real vLLM (existing reset tests cover reset A/B/C).

## EN-12 remaining mocks3 items
- Persistence still uses atomic snapshot JSON; per-object files and real-RustFS
  fixture re-recording need a real RustFS container.
- Dual-backend semantics suite is tests/mocks3/test_semantics.py (76 cases).

## EN-25 / EN-26 Rust-side items
- ci/keyspace.toml, ci/gen_iam.py, ci/gen_config.py, ci/check_templates.py and
  docs/support-matrix.md delivered.
- Key constructor convergence in common/key.rs and kvcat --describe /
  python -m kvs3.tools.describe are unowned. Template pair check reports the
  intentional cross-host vLLM vs loopback kvcat warning; --strict-pairs errors.

## EN-28 / EN-30 / EN-31
- EN-28 systemd units, timer, stop script, k8s manifest, rootfs probe/drain and
  kvs3-serve sweep/lock/state delivered. Full drain request wait and deep
  /health_generate probe need python/kvs3/tools/serve.py (unowned); probe tier
  reads tier_ready from serve state.
- EN-30 normalize_wheel, compare_artifacts, check_prebuilt, release_preflight,
  release workflow, verify-release and support matrix delivered. Root LICENSE/
  NOTICE/CHANGELOG/pyproject and cosign infrastructure not added (unowned/no
  local cosign); workflow fails closed without cosign.
- EN-31 lost_fields and D-1..D-4 drill scripts write proof/drills records;
  live drills not run and D-4 records not-run unless KVS3_ALLOW_DEPLOY=1.

## EN-17 / SE-04 / EN-23 / EN-33 and chaos
- Docker pipeline, allowlist context, artifact recipe, production/test image
  separation, assert_image, USER 2000:0, sandbox units, sysusers/tmpfiles,
  owner migration, monitoring rules/dashboards/runbook anchors, conditional
  matrix/CH-18/tamper placeholders delivered. Real Docker builds/GN-09,
  promtool and alert drills not run locally; marked not-run.
- NIXL stub crate, live chaos with root netns, soak against real storage and
  failpoint builds remain unowned. Dry-run harnesses and stats live in
  tests/support/chaos and tests/support/soak.

## Final-wave notes
- EN-19 snapshot still pending: local /opt/kvs3/site absent; read-only SSH to GPU
  VM vm-000000000006m@z1.do.top authenticated but exec channel was rejected
  before command execution (no remote commands run). Use the export command in
  docs/vllm-symbols.md inside the contract image.
- EN-15 generators scripts/generate_sbom.py and scripts/generate_legal.py added;
  release workflow uses kvs3-kvcat/kvs3-mocks3 package names for SBOM.
- EN-18/EN-29 control-plane scenario registry (tests/support/chaos/control_scenarios.py),
  failpoint parser (failpoints.py), NIXL symbol/rule fixtures (deploy/nixl,
  tests/real/nixl_stub) added; live execution still unowned.
