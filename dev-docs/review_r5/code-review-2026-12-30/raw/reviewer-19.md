# Reviewer R19 — Verification/tests/claims/docs false-green risk

**Overall:** The PR gate itself is reasonably strict for the tests it runs, but several advertised verification gates are not actually connected or do not prove behavior: the EN-24 coverage ratchet is never invoked and exits 0 when given no report; Python coverage has no threshold; nightly workflows bypass gate.py --suite; real-RustFS semantics, EN-21 matrix/NIXL stub, EN-18 chaos, EN-29 soak, EN-20 simulation and EN-33 tamper/rollout are absent or placeholder-only despite docs/handoff-r5.md claiming them implemented. Tests also deliberately assert the absence of future evidence and whitelist missing metrics, which makes them green now and brittle later.

**Scope:** Verification/tests/claims/docs at HEAD c207e92: tests/**, proof/**, docs/handoff-r5.md, docs/config-reference.md, design verification claims, ci/check_claims.py, ci/check_coverage.py, ci/check_monitoring.py, ci/gate.py and CI/nightly workflows.

## Checks performed
- Read docs/handoff-r5.md, docs/config-reference.md, proof/claims.toml, design verification.md EN-01/EN-10/EN-12/EN-18/EN-19/EN-20/EN-21/EN-23/EN-24/EN-29/EN-33
- Read all tests/contract/test_en*.py, test_claims.py, test_monitoring.py, tests/mocks3/test_semantics.py, tests/support/chaos/*, tests/vllm_contract/* and conftest files
- Inspected .github/workflows/ci.yml, nightly-*.yml, release.yml and ci/gate.py, check_claims.py, check_coverage.py, check_monitoring.py, file-size/unused-pub allowlists
- Ran python3 ci/check_docs.py, ci/check_claims.py, ci/check_templates.py, ci/gen_iam.py --release R5.0 --check, ci/gen_config.py --check, ci/gen_support_matrix.py, ci/check_file_size.py, ci/unused_pub.py, ci/gate.py --check-config, ci/gate.py --self-test (all exit 0)
- Diffed test-manifest/py-unit.txt, py-integration.txt, e2e-smoke.txt against collected test function names with an AST/regex script (no drift found)
- Searched for kvs3-sim, nighty-chaos/nighly-e2e, gate.py --suite, KVS3_SEMANTICS, record_property and unwrap_used across repo/workflows

## Findings

### R19-F1: EN-24 coverage ratchet is never run in CI and check_coverage exits 0 when no report is supplied; Python coverage has no threshold

- **Severity:** high
- **Category:** CI gate loophole / false-green coverage
- **Confidence:** high
- **Claim:** ci/check_coverage.py returns 0 with 'skipping' when invoked without --report; no workflow ever runs cargo llvm-cov or invokes check_coverage.py; ci/coverage-baselines.toml has covered=0/count=0 for all crates; Python --cov output is uploaded but never checked against any threshold.
- **Evidence:** .github/workflows/ci.yml:108-150 (rust-test has only nextest debug/release and doctests; no coverage step) and :242-248 (pytest --cov=kvs3 --cov-branch --cov-report=xml:out/coverage.xml, no --cov-fail-under and no consumer of coverage.xml); ci/check_coverage.py:131-133 (`if not args.report: ... return 0`); ci/coverage-baselines.toml:6-24 (covered = 0, count = 0); dev-docs/review_r5/design/verification.md:1779,1820 require cargo llvm-cov + check_coverage in rust-test; tests/contract/test_en24_tooling.py:22-33 only calls check_coverage.check() with synthetic data, never the CLI/workflow; docs/handoff-r5.md:13 lists EN-24 implemented.
- **Impact:** KPI-65/EN-24 is unenforced: Rust coverage can regress arbitrarily without failing GP-02, and the 'Python 100% branch coverage' statement in docs/install-deploy.md:436 is not backed by any gate.
- **Recommended fix:** Add cargo llvm-cov nextest/report and `python3 ci/check_coverage.py --report ...` to rust-test (or a dedicated required job), make missing report/empty data an error instead of exit 0, seed real baselines after measurement, and add a Python coverage combine/fail-under check consumed by gate.py.
- **Verification:** Run `python3 ci/check_coverage.py` (exits 0 with 'skipping'); grep the workflows for check_coverage/llvm-cov returns no match; run `python3 ci/gate.py --check-config` does not check coverage wiring.

### R19-F2: EN-24 acceptance criteria are still unmet in-tree (dead_code exemptions, oversized files, unused pub allowlist, no unwrap lint) despite handoff claiming EN-24 implemented

- **Severity:** high
- **Category:** Implementation-vs-design / docs claim
- **Confidence:** high
- **Claim:** All four crate roots still carry #![allow(dead_code)]; four non-test source files exceed 2500 lines and are suppressed by a temporary allowlist; ci/unused-pub-allowlist.toml still has 20 entries; no clippy::unwrap_used/expect_used lint is configured; docs/handoff-r5.md does not disclose these unfinished EN-24 items.
- **Evidence:** crates/kvs3-engine/src/lib.rs:1, crates/kvs3-kvcat/src/lib.rs:1, crates/kvs3-kvcat/src/main.rs:1, crates/kvs3-mocks3/src/main.rs:1 all `#![allow(dead_code)]`; wc -l gives engine/lib.rs 6928, kvcat/state.rs 4083, common/s3/http1.rs 2930, mocks3/api.rs 2569; ci/file-size-allowlist.toml:5-27 and ci/unused-pub-allowlist.toml:5-...; design verification.md:1796 (remove four exemptions), :1812 ('豁免清单为空'), :1839 acceptance (`dead_code` exemptions 0, max file <=2500); tests/contract/test_en24_tooling.py:53-54 enshrines current repo passing via tracked allowlist; docs/handoff-r5.md:13 claims EN-24 implemented.
- **Impact:** Dead code and oversized monoliths remain invisible to the gate; the handoff's 'all P1-P3 implemented' status is factually wrong for a P2 work item.
- **Recommended fix:** Either complete the EN-24 splits/removals and delete the allowlists/exemptions, or explicitly list these as open handoff items in docs/handoff-r5.md and lower the claim; enable clippy unwrap_used/expect_used with reviewed #[expect]s.
- **Verification:** `grep -rn '#!\[allow(dead_code)\]' crates/*/src/lib.rs crates/kvs3-kvcat/src/main.rs crates/kvs3-mocks3/src/main.rs`; `wc -l` the four files; `grep -R 'unwrap_used\|expect_used' Cargo.toml crates` returns no matches.

### R19-F3: Handoff claims a kvs3-sim dry-run harness and EN-20/29/33 completion; no kvs3-sim crate exists and only placeholder fixtures/stats exist

- **Severity:** high
- **Category:** Docs/claims overstatement
- **Confidence:** high
- **Claim:** docs/handoff-r5.md:16 claims 'kvs3-sim dry-run harness' and lists EN-20/EN-29/EN-33 as implemented, but the repository contains no crates/kvs3-sim or other kvs3-sim source, no tests/soak runner/plan, no chaos/tamper runners, and the only EN-33/EN-29 tests assert status='not-run'.
- **Evidence:** docs/handoff-r5.md:3,13,16; `find`/`grep -rn kvs3-sim` finds only tests/contract/test_en18_29_handoff.py:91 (a substring assertion against the handoff text) and ci/check_coverage.py:18 (excluded path); Cargo.toml:3-12 has no kvs3-sim member; design verification.md:1580,1618,1635 require crates/kvs3-sim, :1905 requires tests/soak/{run.py,plan.toml,stats.py}, :2048 requires tests/tamper/{seg2,mac,rdma}.py; actual tests/support/soak contains only stats.py; tests/real/conditional/README.md:11-13 says real CH-18/tamper execution requires unowned runners and placeholders only validate coverage; tests/contract/test_en33_conditional.py:16,24,31,37 assert not-run/no ROLL.json.
- **Impact:** Readers of handoff-r5 will believe EN-20/EN-29/EN-33 verification exists and pass local gates; in reality KPI-66/simulation, GN-06/GN-07, CH-18 and tamper coverage have no executable implementation, and the contract test gives false confidence by checking only strings/placeholders.
- **Recommended fix:** Correct docs/handoff-r5.md to list EN-20/EN-29/EN-33 and kvs3-sim as unimplemented/handoff items (or implement the missing crates/workflows/tests), and replace the substring handoff test with a check that required artifacts actually exist and run.
- **Verification:** `find . -iname '*sim*'` outside target/.git returns nothing; `ls tests/soak` fails; grep `kvs3-sim` shows only the doc/test string; `ls .github/workflows` has no nightly-chaos.yml or nightly-e2e.yml.

### R19-F4: Chaos Runner never evaluates scenario checks and no workflow runs real chaos

- **Severity:** high
- **Category:** Test-quality / false-green
- **Confidence:** high
- **Claim:** tests/support/chaos/runner.py records events and optional load_fn results but never reads or evaluates `scenario.checks`; with no load_fn it emits results=[] and exits/returns normally even when faults were injected. The only chaos tests use dry_run=True and assert only that checks is non-empty; no nightly workflow invokes chaos.
- **Evidence:** tests/support/chaos/runner.py:35-98 (run never references scn.checks; dry_run branch only generates commands, results comes solely from load_fn); tests/support/chaos/scenarios.py:29-35 defines checks tuples; tests/contract/test_en18_29_handoff.py:16-31 and tests/contract/test_en18_chaos.py:75-107 only dry-run and `assert scn.checks`; `.github/workflows/*.yml` has no nightly-chaos.yml and `grep -n 'chaos' .github/workflows/*.yml` returns none; design verification.md:1428,1436 requires nightly-chaos.yml executing GN-06.
- **Impact:** EN-18/EN-29 chaos results would be green with zero request/fault assertions; none of CH-01..CH-19 can fail a gate today, despite handoff line 20 saying chaos is 'wired fail-closed'.
- **Recommended fix:** Extend Runner.run to evaluate scn.checks (call checks.generic_checks/specific checks), include per-check pass/fail verdict in the record, fail the process when any check fails, and add the nightly-chaos workflow (or explicitly remove the claim and mark EN-18/EN-29 unimplemented).
- **Verification:** Static: grep `\.checks` finds only test assert; run Runner on any scenario without load_fn -> record['results']==[] while no assertion fails.

### R19-F5: EN-21 e2e matrix is never executed and the NIXL stub is only substring-checked; delivery simulation and PR subset are absent

- **Severity:** high
- **Category:** Implementation-vs-design / false-green test
- **Confidence:** high
- **Claim:** The pairwise matrix exists only as checked-in JSON validated against its own generator; no e2e test consumes cases.json, tests/e2e still has the old 6 tests at ROW_BYTES=64, mocks3 has no rdma_sim/x-rustfs-nixl handling, and the NIXL stub's 20 symbols are only verified by string search in its source, not loaded/called.
- **Evidence:** deploy/e2e/matrix/README.md:8-10 says `tests/e2e/matrix` runner, `tests/e2e/long`, and NIXL delivery simulation are not implemented; tests/contract/test_en21_matrix.py:14-28 only checks factors/cases generator; tests/e2e contains only test_e2e_mock_vllm.py with 6 manifest entries (ci/test-manifest/e2e-smoke.txt:1-6) and tests/conftest.py:61 ROW_BYTES=64; crates/kvs3-mocks3/src has no rdma_sim.rs and grep x-rustfs-nixl returns nothing; tests/contract/test_en18_29_handoff.py:81-85 only asserts `fn {sym}(` strings in crates/kvs3-nixl-stub/src/lib.rs; design verification.md:1664-1765 requires EN21-1..6 execution, PR subset <=5 min, 1.75/16/20 MiB matrix, and stub dynamic library exercising RDMA FFI; docs/handoff-r5.md:13,15 claims EN-21 and stub added.
- **Impact:** RC-44 remains unaddressed: real _native x real kvcat x both backends at production row sizes and all NIXL FFI paths are never exercised; tests/real/nixl_stub/README.md is also stale (claims stub not implemented and references nonexistent tests/contract/test_en21_nixl_fixture.py).
- **Recommended fix:** Add the e2e matrix runner/long-runner and mocks3 RDMA delivery simulator, make the PR subset run via e2e-smoke with manifest update, and add an integration test that builds libnixl_capi.so and asserts register/submit/refuse/timeout symbol calls via the call log; update or remove the stale NIXL README.
- **Verification:** `grep -rn 'cases.json' tests/e2e tests/*` finds only tests/contract/test_en21_matrix.py; `ls crates/kvs3-mocks3/src`; `grep -rn x-rustfs-nixl crates tests` returns empty.

### R19-F6: EN-12 dual-backend S3 semantics suite is never run against real RustFS and silently returns early on rustfs for two cases

- **Severity:** high
- **Category:** Cross-component test gap / false-green
- **Confidence:** high
- **Claim:** The 76-case semantics suite only ever runs against mocks3 in PR; nightly-rustfs.yml invokes only tests/real/least_privilege and never sets KVS3_SEMANTICS_BACKEND=rustfs; there is no waivers.toml, and tests cond_12/cond_13 return early (passing) instead of skipping or asserting when backend is rustfs.
- **Evidence:** tests/mocks3/test_semantics.py:97-109 selects rustfs only via env var; :305-307 and :319-321 `if sem.kind != "mocks3": return`; test docstring :12-14 claims expectations from observed RustFS and divergences in waivers.toml, but `find . -name 'waivers*'` finds none; .github/workflows/nightly-rustfs.yml:35-51 runs only `pytest tests/real/least_privilege`; grep KVS3_SEMANTICS in .github/workflows and ci returns no matches; design verification.md:1210,1224 requires GN-02 to run the same suite against RustFS 1.1.0 and PR against mocks3; docs/handoff-r5.md:13 claims EN-12 implemented.
- **Impact:** RustFS-vs-mocks3 divergences (error codes, IAM 403/404, multipart/delete behavior) are never verified by any nightly job; if someone manually enables rustfs, two fault tests pass vacuously.
- **Recommended fix:** Wire the RustFS backend run into nightly-rustfs.yml (with provisioned least-privilege accounts and expected credentials), use pytest.skip/xfail or a waivers.toml with owner/expiry for mocks3-only fault cases, and make the backend selection match the designed CLI options.
- **Verification:** `grep -rn KVS3_SEMANTICS .github ci` returns nothing; inspect nightly-rustfs.yml:43-51; run `KVS3_SEMANTICS_BACKEND=rustfs ... pytest tests/mocks3/test_semantics.py -k cond_12` (requires endpoint) shows early return with no assertion.

### R19-F7: Nightly workflows bypass the shared gate.py --suite verdict and have no per-suite manifests

- **Severity:** high
- **Category:** CI gate loophole
- **Confidence:** high
- **Claim:** Design requires nightly jobs to run pytest --red-suite <name> followed by `python3 ci/gate.py --suite <name>` using ci/test-manifest/<name>.txt; no nightly workflow invokes gate.py --suite, and only four PR manifests exist (no gn01/gn02/gn03/gn04/etc.), so nightly skipped/xfailed/disappeared tests are never gated.
- **Evidence:** dev-docs/review_r5/design/verification.md:97 ('夜间与 PR 使用同一个判定器... gate.py --suite ... ci/test-manifest/<名>.txt'); ci/gate.py:292-324 implements check_suite; grep `--suite\|gate.py` in .github/workflows yields only ci.yml:104,106,415 (check-config, self-test, needs-env); `.github/workflows/nightly-contract.yml:46` runs pytest --red-suite gn01 with no gate.py step; `ls ci/test-manifest` shows only e2e-smoke.txt, py-integration.txt, py-unit.txt, rust-test.txt.
- **Impact:** Nightly green is weaker than the design: strict-xfail marks failures as expected, skipped tests and tests removed from manifests pass pytest exit 0, and no manifest equality check catches vanished nightly cases. In particular GN-01's red RC-03 xfail can never be distinguished from a missing/skipped test by a gate.
- **Recommended fix:** Add ci/test-manifest/<suite>.txt for each nightly suite and run gate.py --suite (with --red-suite) after pytest in nightly-contract, nightly-rustfs, nightly-perf etc.; upload JUnit XML to the expected results layout.
- **Verification:** `grep -rn "gate.py --suite" .github/workflows` returns nothing; `ls ci/test-manifest`; read ci/gate.py check_suite.

### R19-F8: EN-19 symbol snapshot drift is not detected: README claims nightly/main-lane compare, but nightly never does and main-lane swallows the diff; snapshot contains an extra symbol not in used.toml

- **Severity:** medium
- **Category:** Claims/evidence mismatch / false-green
- **Confidence:** high
- **Claim:** tests/vllm_contract/symbols/README.md says the nightly-contract and main-lane jobs compare exports against vllm-0.35.0.json, but nightly-contract only runs pytest; main-lane's `--compare` failure is swallowed with `|| echo SYMBOL_DIFF`, and the output file is never consumed. The checked-in snapshot has 21 symbols including OffloadingConnectorStats, which is absent from used.toml (20 symbols); export_snapshot iterates used.toml, so this snapshot cannot be regenerated from current used.toml, and the snapshot test only checks used ⊆ snapshot.
- **Evidence:** tests/vllm_contract/symbols/README.md:7-15; .github/workflows/nightly-contract.yml:36-46 (no export/compare), :129-141 (`python3 ci/vllm_symbols.py --compare ... || echo SYMBOL_DIFF > /out/main-diff.txt`); grep main-diff shows no consumer; ci/vllm_symbols.py:209-221 (export iterates used.toml); tests/vllm_contract/symbols/vllm-0.35.0.json:22 has vllm.distributed.kv_transfer.kv_connector.v1.offloading.metrics.OffloadingConnectorStats; tests/vllm_contract/symbols/used.toml has no such entry; tests/contract/test_vllm_symbols_snapshot.py:86-96 checks only `for name in sym.load_used(...): assert name in doc['symbols']`; docs/vllm-symbols.md:22-26 claims main-lane flags SYMBOL_DIFF.
- **Impact:** KPI-61's 'symbol snapshot difference 0' is not verified and stale/fabricated drift passes both tests and issue reporting; the README's provenance claim (never fabricated) is undermined by the non-reproducible snapshot contents.
- **Recommended fix:** Have nightly-contract (and main-lane) run --export in the image and fail on --compare diffs instead of swallowing them; make the snapshot schema test require exact equality with used.toml symbols; investigate/remove the extra OffloadingConnectorStats entry or add it to used.toml with a real consumer.
- **Verification:** Compare `python3 -c` sets of used.toml symbols vs vllm-0.35.0.json keys -> 20 vs 21; grep `SYMBOL_DIFF` and `main-diff` -> only written, never checked; inspect nightly-contract.yml.

### R19-F9: EN-23 monitoring gate whitelists unexported metrics via pending-metrics.toml, and kvcat --describe advertises the same nonexistent metrics

- **Severity:** medium
- **Category:** False-green test / docs claim
- **Confidence:** high
- **Claim:** Several SLO/alerts/rollout-gate PromQL expressions reference kvcat metrics that are not exported by the current tree; check_monitoring.py explicitly accepts them via deploy/monitoring/pending-metrics.toml with no expiry, so tests/contract/test_monitoring.py passes while KPI-69 '6 SLOs computable from existing metrics' is false. kvcat --describe also hardcodes some of these absent metric names.
- **Evidence:** deploy/monitoring/pending-metrics.toml:1-10 and following entries (kvs3_kvcat_lease_state, delete_audit_mismatch_total, meter_failures_total, write_gate, gc_parked_keys, snapshot_requests_total, fencing_mode, wal_flush_seconds, config_clamped_total, log_dropped_total) state metrics are not exported; ci/check_monitoring.py:141-147 unions pending into `allowed`; deploy/monitoring/slo.toml:75,89,96,187,194,201,208,215,229,236,253,271 references them; tests/contract/test_monitoring.py:14-15 asserts check_monitoring.check(ROOT)==[] and thus passes; docs/handoff-r5.md:13 claims EN-23 implemented; crates/kvs3-kvcat/src/main.rs:103-110 --describe lists kvs3_kvcat_lease_state/fencing_mode/write_gate/meter_failures_total although grep shows no exporter (pending file confirms).
- **Impact:** Production alerts/SLOs based on these names will have no series (silent/no data) and the design's SLO computability requirement is not met; pending metrics have no owner expiry to force removal and --describe misreports available metrics.
- **Recommended fix:** Either export the missing kvcat metrics or mark affected SLO/alerts as pending/not-run and fail check_monitoring for missing metrics (or require expiry in pending-metrics.toml); derive kvcat --describe metrics from actual metric registration and add a test comparing describe output to exported metric names.
- **Verification:** Grep each pending metric in crates/kvs3-kvcat/src (absent for 6+ entries); run `python3 ci/check_monitoring.py` (exit 0); inspect slo.toml references.

### R19-F10: nightly-rustfs.yml uses unpinned actions, floating Rust/pytest/maturin versions and un-locked cargo/maturin builds on a self-hosted runner

- **Severity:** medium
- **Category:** CI security / reproducibility
- **Confidence:** high
- **Claim:** Unlike all other workflows (pinned SHA actions, tool-versions.env), nightly-rustfs.yml uses actions/checkout@v4, dtolnay/rust-toolchain@stable, actions/setup-python@v5 and actions/upload-artifact@v4, installs `maturin>=1,<2` and unpinned pytest, and runs cargo/maturin without --locked on a self-hosted kvs3-cpu runner.
- **Evidence:** .github/workflows/nightly-rustfs.yml:12 (self-hosted), :15-17 unpinned actions, :24 `pip install 'maturin>=1,<2' pytest`, :25-26 `cargo build --release` and `maturin build` without --locked, :54 upload-artifact@v4; compare ci.yml:31,104 etc and .github/workflows/nightly-robust.yml:14 using pinned SHAs; design verification.md:148 states actions are pinned to commits; ci/tool-versions.toml pins maturin=1.17.1, pytest=9.2.0, rust=1.98.0.
- **Impact:** Supply-chain compromise of a tag can execute on a self-hosted runner with repository/runner credentials; GN-02 may test a wheel built with a different compiler/maturin/pytest than CI and can break reproducibility silently.
- **Recommended fix:** Pin all actions to full SHAs with persist-credentials:false, source ci/versions.env, use rust-toolchain.toml/nightly pinned toolchain, install pinned maturin/pytest versions, and pass --locked to cargo and maturin builds.
- **Verification:** Read nightly-rustfs.yml:15-26,54; run `grep -rn 'uses:' .github/workflows | grep -v '@[0-9a-f]\{40\}'` -> nightly-rustfs unpinned actions.

### R19-F11: Contract tests assert the absence of future evidence, so legitimate proof/rollout/GA records will turn CI red

- **Severity:** medium
- **Category:** Test-quality / future false-red
- **Confidence:** high
- **Claim:** tests/contract/test_en18_29_handoff.py asserts proof/claims.toml contains no `status = "proven"` and no proof/ga/*/DECISION.md; test_en33_conditional.py asserts no proof/conditional/*/ROLL.json and status not-run; test_en31_rollback_drills.py asserts versions.toml status == 'not-built'. These tests pass only while the evidence does not exist and will fail as soon as real nightly/GA/rollout evidence is recorded, while giving no assurance the evidence is valid.
- **Evidence:** tests/contract/test_en18_29_handoff.py:93-95; tests/contract/test_en33_conditional.py:16,24,31,37; tests/contract/test_en31_rollback_drills.py:77-80; docs/handoff-r5.md:19-24 says such evidence is expected to be produced later.
- **Impact:** The normal forward path (publishing baseline/GA evidence, recording ROLL.json, marking claims proven) breaks py-integration CI; tests reward leaving evidence absent rather than verifying it.
- **Recommended fix:** Replace absence assertions with conditional validation: if DECISION.md/ROLL.json/status proven exists, validate its schema/content/build-id; otherwise assert the feature is documented as not-run/pending. Do not encode 'no evidence ever' in tests.
- **Verification:** Inspect listed test lines; create a temp proof/ga/0.5/DECISION.md or set a claim proven and observe these tests fail.

### R19-F12: check_claims no-claim/EXEMPT loopholes let unregistered measured claims and the blanket handoff completion statement pass

- **Severity:** low
- **Category:** Claims gate loophole
- **Confidence:** high
- **Claim:** check_claims.py exempts all of docs/config-reference.md from claim scanning and accepts any >=2-char `<!-- no-claim: ... -->` reason to suppress lines containing claim words/units. This allows docs/config-reference.md:148 ('实测大块约 15–24 GB/s') and docs/handoff-r5.md:3 ('All code-level P1–P3 items are implemented and checked by local gates' with no-claim marker added in commit 49488ff) to pass despite making unsubstantiated verification statements; test_claims does not test duplicate-id rejection despite its name.
- **Evidence:** ci/check_claims.py:24-27 EXEMPT_PATHS, :65-67 CLAIM_WORD_RE/NOCLAIM_MARK_RE, :232-233 skip exempt path, :250-255 no-claim reason only checks len>=2; docs/config-reference.md:148 contains '实测大块约 15–24 GB/s'; docs/handoff-r5.md:3 has no-claim marker; docs/handoff-r5.md:13 lists EN-20/21/24/29/33 implemented; tests/contract/test_claims.py:152-156 (test named ...duplicate only checks gate/unit, no duplicate id); design verification.md:996-998 requires unregistered/verification statements to be marked or proven.
- **Impact:** KPI-63 'no unregistered numbers' is bypassed by a single exempt path and by boilerplate no-claim markers, which is how an overclaiming handoff survives GP-11.
- **Recommended fix:** Narrow the exemption to generated config-reference table rows (or require no measured/verification words in exempt text), validate no-claim reasons against allowed categories, explicitly deny no-claim on completion/verification claims in handoff docs, and add the missing duplicate-id test.
- **Verification:** Run `python3 ci/check_claims.py` (passes with docs/config-reference.md:148 unchanged); inspect handoff line 3 and config-reference line 148; see tests/contract/test_claims.py:152-156.

## Rejected / uncertain
- tests/vllm_contract/test_lookup_counts.py uses a `record_property` fixture that is not defined in tests/vllm_contract/conftest.py; I checked this and it appears to be a pytest built-in JUnit property fixture, so I did not report it as a missing fixture.
- tests/contract/test_en30_release.py:56-64 contains a 'tamper copy fails RECORD verification' comment with no tampering/assertion, but verify_wheel RECORD checks are covered elsewhere (test_en17_image_pipeline); treated as a minor dead-comment issue rather than a separate finding.
- docs/config-reference.md:148 is explicitly named as the motivating example of an unregistered claim in design verification EN-10 even though the same design says configuration reference tables are exempt; I report the loophole but note the design itself allows a path exemption.
- RustFS 1.0.7 compatibility statements in tests/real/least_privilege/README.md are not backed by an in-repo run record, but the handoff acknowledges hardware/external evidence gaps and the code has no local 1.0.7 container; not reported as a code defect.
- tests/real/gpu and weekly-gpu.yml were reviewed only for workflow gating; GPU math/binaries were outside this reviewer's lens and not executed.
