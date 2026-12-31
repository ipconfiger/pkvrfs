# R5 closure status (2026-12-29)

This handoff tracks the implemented waves and explicit open/pending items below; see the open list for what remains pending.

## Implemented in the closure waves
- Engine/common/sync: DP-03/04/05/06/07/08/11/12/13/14/15, AV-06/07/09/11/12,
  CP-06, SE-03 TLS client (rustls), EN-22 obs logging/trace, EN-25 key constructors,
  DP-15 PublishQueue/write readiness, poison-safe locks/lifecycle.
- Kvcat/fleet: DP-07/11, AV-02/03/04/05/08/09/10/12, CP-04/05/07/08/09/10/11/12/13,
  SE-02/SE-03 admin separation/TLS validation, CS-03, EN-22/25/26.
- Python/tier: DP-09/10/14/16/17, EN-14/EN-19/EN-26/EN-27/EN-28, CS-04/05, SE-05, AV-07/09/12,
  EN-22 log bridge/filter, EN-25 describe, EN-15/EN-30 root LICENSE/NOTICE/CHANGELOG.
- Verification/delivery: EN-12 per-object persistence + fixture recorder, EN-17, EN-23,
  EN-25, EN-30, EN-31, SE-04, EN-19 real vLLM 0.35 symbol snapshot
  (`tests/vllm_contract/symbols/vllm-0.35.0.json`), semantic scan/release/events
  contract tests, NIXL stub crate added to workspace, failpoint parser and
  dry-run chaos scenario definitions.

## Open / not implemented in this tree
- EN-20: deterministic directory simulation is not implemented; there is no
  `kvs3-sim` crate, no `kvs3-sim` dry-run harness, and no seeded simulation runner.
- EN-21: `tests/e2e/matrix/test_matrix.py` consumes `deploy/e2e/matrix/cases.json`
  for the mocks3 PR subset over HTTP and rdma-stub (engine dlopen of
  `libnixl_capi.so`, mocks3 `x-rustfs-nixl`/`rdma_sim`); the long/soak short-mode
  runner is `tests/e2e/long/runner.py`. Remaining open: rustfs matrix cases skip
  unless a deployed RustFS matrix endpoint/accounts are configured, and N-1
  version cases skip because only HEAD artifacts are available.
- EN-24: crate-level `#![allow(dead_code)]` exemptions remain in the four crate
  roots, four non-test files remain on the temporary file-size allowlist,
  `ci/unused-pub-allowlist.toml` is non-empty, `clippy::unwrap_used` /
  `clippy::expect_used` are not enabled, and Rust coverage baselines are not yet
  seeded from a real `cargo llvm-cov` run (the Python floor is wired below the
  combined target in the design).
- EN-29: `tests/support/chaos/runner.py` now evaluates every declared
  `scenario.checks` and fails closed on missing live measurements; the new
  `nightly-chaos.yml` workflow runs the deterministic dry-run suite (including a
  negative injected-check step) in CI. Live root/network chaos and
  `tests/support/soak/` (`run.py`/`plan.toml`) remain unrun/unimplemented
  hardware items; control-plane runner wiring is still pending.
- EN-33: `deploy/conditional-matrix.toml` and the fleet/tamper fixtures are
  `status = "not-run"` placeholders; there is no CH-18 runner, tamper runner,
  or `proof/conditional/<feature>/ROLL.json` rollout record.
- EN-23 monitoring: all kvcat metrics referenced by SLO/alerts are now
  exported; `deploy/monitoring/pending-metrics.toml` has no pending entries
  (any future entry requires an owner and ISO expiry date).

## External evidence still requires hardware/nightly environments
- Real RustFS 1.0.7/1.1.0 fixture recording: `tests/mocks3/record_fixtures.py`
  (fail-closed exit 78 without live endpoint); real-RustFS/GN-09/Docker build and
  72 h soak/chaos/live drills are wired fail-closed and remain unrun evidence,
  not fabricated hardware results.
- GN-02 nightly RustFS semantics: `nightly-rustfs.yml` job `gn02-semantics` runs
  `tests/mocks3/test_semantics.py` with `KVS3_SEMANTICS_BACKEND=rustfs` against a
  RustFS 1.1.0 container provisioned through `deploy/rustfs/iam-init.sh`; the
  mocks3-fault-only cases (cond_12, cond_13, overload) are explicitly waived in
  `tests/mocks3/waivers.toml` rather than passing vacuously.
- GPU TTFT/greedy gates (EN-11) and RoCE/hardware measurements require GPU/RoCE hosts.
- Nightly main-lane semantic contract suite runs in the contract image; EN-19 snapshot
  itself was exported from the real vLLM 0.35.0 environment on vm-000000000006m.
- `ci/tool-versions.toml` pins nightly/cargo-fuzz; Miri/ASan/TSan/fuzz jobs are wired
  in `nightly-robust.yml` and require a nightly toolchain not installed locally.
- pyo3 upgrade (RUSTSEC-2025-0020) migration plan is in `docs/pyo3-upgrade-plan.md`;
  current build remains on pyo3 0.23.5 deliberately to avoid an unvalidated API upgrade.

## R5 review remediation closure (2026-12-31)

All 270 audited R5 review claims (44 high, 145 medium, 81 low) were implemented,
tested and archived in severity order: <!-- no-claim: 文档修复轮次汇总，非性能结论 -->
- Pass 1 high: 44/44 fixed (commit `5aa8de9`; remediation/pass1 reports).
- Pass 2 medium: 163 lane entries / all audit medium claims fixed (commit `855fe0b`; remediation/pass2 reports).
- Pass 3 low: 81/81 fixed (commit `e176eba`; remediation/pass3 reports).
- Local builds/tests/e2e now run only inside the dev container
  (`scripts/dev-container.sh`, commit `560f4b7`); the host-side `kvs3 hold`
  /proc sweep was restricted to PID 1/descendants. <!-- no-claim: 工程安全说明，非性能结论 -->

Container gate evidence for `e176eba`:
- nextest workspace: 730 passed, 3 skipped; py-unit 289 passed; py-integration
  284 passed, 1 skipped; e2e 23 passed; gate/ruff/mypy/actionlint/shellcheck
  and all ci check scripts passed. <!-- no-claim: 本地工程验证记录，非性能结论 -->

Real-machine verification (build id `e176ebab7719b548035ad7e87732cb48c50750ef`):
- Release wheel + kvcat/mocks3 were built in the dev container and deployed to
  vm-000000000006m (A) / vm-000000000006q (B); RustFS host245 1.0.7 was reached
  through `vpn-client` + the 19200 relay with existing bucket
  `kv-qwen35-35b-r5-107` / meta `kvcat-meta-qwen35-35b-r5-107`.
- A 1422-token prompt completed in ~2 s and stored 3 durable objects (44,564,480 B <!-- no-claim: 实机功能验证记录，非性能结论 -->
  writes, kvcat objects 58→62); B cold-read 4 objects / 89,128,960 B via zero-copy
  in ~17.7 s (promotion success 1), output was byte-identical to A <!-- no-claim: 实机功能验证记录，非性能结论 -->
  (text sha256 `5b5ff0b51cf0d25ce7fc7350d9cd25c155b97bfd412e00dea1a47b2e5e3b43a4`).
- B metrics: `absent_keys=0`, `weights_state=0`, `load_outcome{outcome=ok}=1`;
  no verify-failure series/errors; kvcat `/v1/readyz` ready=true, tombstones=0,
  instances_active=2. Restarting kvcat recovered the namespace from RustFS 1.0.7
  (62 objects) with readyz true. <!-- no-claim: 实机功能验证记录，非性能结论 -->
- Still environment-gated / open: EN-20 deterministic simulator, real RustFS 1.1.0
  container gate, GPU/RoCE and 72h soak/chaos, and matrix N-1/rustfs-backend cases
  that require additional artifacts/configs. <!-- no-claim: 已知环境限制，非性能结论 -->
