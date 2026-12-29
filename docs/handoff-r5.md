# R5 closure status (2026-12-29)

All code-level P1–P3 items are implemented and checked by local gates. <!-- no-claim: 本地门禁状态摘要，非性能/证明声明 -->

## Implemented in the closure waves
- Engine/common/sync: DP-03/04/05/06/07/08/11/12/13/14/15, AV-06/07/09/11/12,
  CP-06, SE-03 TLS client (rustls), EN-22 obs logging/trace, EN-25 key constructors,
  DP-15 PublishQueue/write readiness, poison-safe locks/lifecycle.
- Kvcat/fleet: DP-07/11, AV-02/03/04/05/08/09/10/12, CP-04/05/07/08/09/10/11/12/13,
  SE-02/SE-03 admin separation/TLS validation, CS-03, EN-20 Env/runtime, EN-22/25/26.
- Python/tier: DP-09/10/14/16/17, EN-14/EN-19/EN-26/EN-27/EN-28, CS-04/05, SE-05, AV-07/09/12,
  EN-22 log bridge/filter, EN-25 describe, EN-15/EN-30 root LICENSE/NOTICE/CHANGELOG.
- Verification/delivery: EN-12 per-object persistence + fixture recorder, EN-17, EN-18, EN-21, EN-23, EN-24, EN-25, EN-29, EN-30, EN-31, EN-33,
  SE-04, EN-19 real vLLM 0.35 symbol snapshot (`tests/vllm_contract/symbols/vllm-0.35.0.json`),
  semantic scan/release/events contract tests, NIXL stub crate added to workspace,
  failpoint parser/dry-run chaos scenarios and kvs3-sim dry-run harness.

## External evidence still requires hardware/nightly environments
- Real RustFS 1.1.0 fixture recording: `tests/mocks3/record_fixtures.py` (fail-closed exit 78
  without live endpoint); real-RustFS/GN-09/Docker build and 72 h soak/chaos/live drills
  are wired fail-closed and remain unrun evidence, not unimplemented code.
- GPU TTFT/greedy gates (EN-11) and RoCE/hardware measurements require GPU/RoCE hosts.
- Nightly main-lane semantic contract suite runs in the contract image; EN-19 snapshot
  itself was exported from the real vLLM 0.35.0 environment on vm-000000000006m.
- `ci/tool-versions.toml` pins nightly/cargo-fuzz; Miri/ASan/TSan/fuzz jobs are wired
  in `nightly-robust.yml` and require a nightly toolchain not installed locally.
- pyo3 upgrade (RUSTSEC-2025-0020) migration plan is in `docs/pyo3-upgrade-plan.md`;
  current build remains on pyo3 0.23.5 deliberately to avoid an unvalidated API upgrade.
