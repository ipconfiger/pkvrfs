# Reviewer R17 — CI/gate/workflows/artifacts/fuzz/release governance

**Overall:** The CI gate core is reasonably structured, but the release pipeline has several hard blockers, several designed gates are never executed by any workflow, and baseline/nightly artifact verification fails open. The most severe findings make release.yml unable to complete publish and make prebuilt artifacts lose executable bits; nightly GN-01/GN-02 suites currently have no gate manifest or gate.py invocation; EN-24/EN-10/GP-04 wiring and claims coverage have concrete gaps.

**Scope:** CI/gate/workflows/artifacts/fuzz/release governance at HEAD c207e92: .github/workflows/*, .github/actions/setup/action.yml, ci/* scripts/TOML/env, ci/test-manifest/*, fuzz targets/lockfile/corpus, proof/red registry, and EN-01/EN-08/EN-10/EN-15/EN-24/EN-30 design clauses.

## Checks performed
- Read .github/workflows/{ci,release,baseline,dependency-gate,nightly-contract,nightly-image,nightly-perf,nightly-robust,nightly-rustfs,perf-ab,weekly-gpu}.yml and .github/actions/setup/action.yml, .github/actionlint.yaml, dependabot.yml
- Read ci/gate.py, ci/check_claims.py, ci/fetch_artifacts.sh, ci/build_artifacts.sh, ci/release_preflight.py, ci/check_prebuilt.py, ci/compare_artifacts.py, ci/red.py, ci/perf_guard.py, ci/nightly_freshness.py, ci/hot_icount.py, ci/check_features.py, ci/check_coverage.py, ci/check_sbom.py, ci/check_docs.py
- Read deploy/docker/scripts/build-artifacts.sh, deploy/docker/build-image.sh, deploy/verify-release.sh, scripts/generate_legal.py, proof/claims.toml, proof/red/index.toml and archives, fuzz/Cargo.toml, fuzz/Cargo.lock, fuzz/fuzz_targets/*.rs, fuzz/corpus/*
- Ran python3 ci/check_claims.py, ci/check_docs.py, ci/gate.py --check-config, ci/gate.py --self-test, ci/check_features.py, ci/check_coverage.py, ci/nightly_freshness.py, ci/perf_guard.py --test, ci/nightly_perf.py --check, ci/check_templates.py
- Ran cargo metadata --locked --format-version 1 (root) and cargo metadata --locked --format-version 1 --manifest-path fuzz/Cargo.toml (fails with lock stale)
- Checked runner-images Ubuntu2404-Readme for cosign absence; checked actions/upload-artifact documented permission-loss behavior
- Verified absence of CODEOWNERS, ci/ruleset-main.json, ci/test-manifest/gn*.txt, and crates/kvs3-bench/src/bin/hot.rs via git ls-files/find/grep

## Findings

### R17-F1: release publish job never checks out repository and calls missing deploy/verify-release.sh

- **Severity:** high
- **Category:** release-correctness
- **Confidence:** high
- **Claim:** The publish job has no actions/checkout step, yet its verify step executes `deploy/verify-release.sh release`; the downloaded release-signed artifact contains only the release directory assembled from release-artifacts-a, and does not contain deploy/verify-release.sh.
- **Evidence:** .github/workflows/release.yml:189-204 (steps start with download-artifact at :196, then :204 `deploy/verify-release.sh release`; no checkout); .github/workflows/release.yml:183-187 uploads only path `release`; deploy/docker/scripts/build-artifacts.sh:107-108 copies only deploy/vllm and deploy/kvcat config templates into out, not deploy/verify-release.sh.
- **Impact:** publish always fails before upload with `deploy/verify-release.sh: No such file or directory`, so no tag release can ever be published.
- **Recommended fix:** Add actions/checkout with persist-credentials: false in the publish job (or include deploy/verify-release.sh in the signed artifact) before invoking the script; pin checkout to the same SHA used in other jobs.
- **Verification:** Inspect publish job step list or simulate `ls deploy/verify-release.sh` after download-artifact; run actionlint/dry-run release workflow on a v*-rc tag.

### R17-F2: cosign is never installed in release attest/publish jobs

- **Severity:** high
- **Category:** release-correctness
- **Confidence:** high
- **Claim:** Both keyless-signing (attest) and release-verification (publish) steps explicitly abort when `command -v cosign` fails, but no workflow step installs cosign and the GitHub-hosted ubuntu-24.04 runner image does not list cosign.
- **Evidence:** .github/workflows/release.yml:177-182 (`command -v cosign ... exit 1`; `cosign sign-blob`); .github/workflows/release.yml:200-204 (same guard before deploy/verify-release.sh); deploy/verify-release.sh:12-16 also requires cosign; searched .github/deploy/ci for cosign install steps (only usage sites found); runner-images Ubuntu2404-Readme Tools list has no cosign.
- **Impact:** attest fails at its signing step on standard hosted runners (and publish likewise), blocking every release even after fixing the checkout path.
- **Recommended fix:** Install a pinned cosign release (SHA-256 verified) or pinned sigstore/cosign-installer action in attest and publish, and include it in the release verification docs/tool setup; keep identity/issuer checks.
- **Verification:** Run release workflow dry-run on ubuntu-24.04 or check `command -v cosign` on runner image; verify attest reaches signature upload.

### R17-F3: Release artifacts uploaded with upload-artifact lose executable bits before image/verify steps

- **Severity:** high
- **Category:** artifact-integrity
- **Confidence:** high
- **Claim:** build-a/build-b upload directory trees out-a/out-b using actions/upload-artifact's default archive mode; upload-artifact documents that file permissions are not preserved (files become 644), but downstream image and verify-release steps require executable bin/kvcat/bin/mocks3 and execute ./bin/kvcat.
- **Evidence:** .github/workflows/release.yml:67-71 and :86-90 upload `path: out-a`/`out-b` with default archive behavior; :125-135 downloads out-a and runs deploy/docker/build-image.sh --prebuilt out-a; deploy/docker/build-image.sh:157-158 require `-x` on KVCAT/MOCKS3 and :229-234 execute them; .github/workflows/release.yml:152-155 downloads release-artifacts-a into release; deploy/verify-release.sh:53 executes `./bin/kvcat --build-id`; actions/upload-artifact README Permission Loss documents 755 dirs/644 files.
- **Impact:** image job fails at build-image.sh executable checks after download; even if it passed, publish verification would fail executing bin/kvcat; release bundle cannot satisfy verify-release.sh from uploaded artifacts.
- **Recommended fix:** Upload a tar (archive: false) or tar/zip bundle preserving modes and extract in consumers, or explicitly chmod +x the expected binaries after download; add a CI check reproducing download/extract permissions.
- **Verification:** Run a minimal upload-artifact/download-artifact roundtrip on a file chmod 0755 and inspect mode; then run build-image.sh --prebuilt on the downloaded directory.

### R17-F4: Release publish glob skips nested release assets and publishes without draft/readback verification

- **Severity:** high
- **Category:** release-governance
- **Confidence:** high
- **Claim:** publish runs `gh release create "$TAG" release/*`, which shell-expands to top-level entries including directories bin/, wheel/, config/, sbom/ rather than their files; nested binaries/wheel/SBOMs are never passed as assets, and the readback loop explicitly skips non-regular top-level entries. It also creates the release immediately instead of uploading as draft and publishing only after all readbacks match.
- **Evidence:** .github/workflows/release.yml:205-216 (`gh release create "$TAG" release/* ...` at :211; readback loop `[ -f "$f" ] || continue` at :213-214); attest creates nested files in release/sbom/*.json (:159-164) and build artifacts contain release/bin, release/wheel, release/config; dev-docs/review_r5/design/delivery.md:1406 requires uploading all assets, reading back each hash, and only then publishing.
- **Impact:** Release either fails on directory arguments or publishes an incomplete release missing binaries/wheel/SBOMs; all-asset hash readback is not performed and a failed upload leaves a public release.
- **Recommended fix:** Enumerate all regular files recursively into a flat staging directory or upload each asset explicitly; create a draft release, upload, download/compare every asset hash, then publish; align notes with CHANGELOG.
- **Verification:** Dry-run the publish command against a temp release with `release/*` tree and confirm nested files absent; audit resulting release asset list against design.

### R17-F5: Release attestation omits wheel SBOM, image digest signing and release metadata required by EN-30/EN-15

- **Severity:** medium
- **Category:** release-governance
- **Confidence:** high
- **Claim:** attest generates SBOMs only for kvs3-kvcat and kvs3-mocks3, never for the wheel/kvs3-engine; it signs only SHA256SUMS, never the image digest; image job builds the image without saving/uploading a digest; MANIFEST produced by build-artifacts.sh lacks the design-required image digest and epoch fields.
- **Evidence:** .github/workflows/release.yml:156-176 (`for pkg in kvs3-kvcat kvs3-mocks3` at :161-164); :177-182 sign only release/SHA256SUMS; :117-135 image job has no digest output/save; deploy/docker/scripts/build-artifacts.sh:127-133 manifest has schema/build_id/version/toolchain/files only; dev-docs/review_r5/design/delivery.md:487 requires wheel/kvcat/image CycloneDX SBOMs, :1404 requires recording image digest, :1408 requires signing SHA256SUMS and image digest, :1409 requires three SBOMs plus manifest version/image digest/epoch.
- **Impact:** Release evidence is incomplete (missing wheel SBOM and image attestation), and verify-release.sh:42-47 only checks that at least one SBOM exists, so it would accept the incomplete bundle; KPI-67/EN-30 acceptance cannot be satisfied.
- **Recommended fix:** Generate kvs3-engine/wheel SBOM, save/upload the built image digest, sign/attest the image digest with cosign/SLSA as designed, add image digest and SOURCE_DATE_EPOCH to MANIFEST, and extend verify-release.sh to require all three SBOMs and inspect image digest.
- **Verification:** Inspect release artifact contents after a local attest simulation: count SBOM files and check signed blobs; compare MANIFEST keys to design delivery.md:1409.

### R17-F6: fetch_artifacts.sh --baseline does not bind downloaded artifact to requested commit and fails open on missing hash file

- **Severity:** high
- **Category:** artifact-integrity
- **Confidence:** high
- **Claim:** In --baseline mode fetch_artifacts.sh leaves BUILD_ID empty and only sets it from MANIFEST.json after extraction, so the manifest build_id check uses an empty expected_build and never compares against the requested baseline commit; it also treats ARTIFACTS.toml as optional and only checks its hash if recognized keys produce a non-empty wanted list.
- **Evidence:** ci/fetch_artifacts.sh:51-58 downloads ARTIFACTS.toml only if an asset exists; :78-93 verification is conditional on file existing and `if wanted and tar_sha not in wanted`; :103-121 sets BUILD_ID from MANIFEST when empty, so expected_build is empty in baseline mode; :165-166 simply logs baseline artifact build_id.
- **Impact:** A baseline release pointing to a different/stale commit or a release missing/tampered ARTIFACTS.toml is accepted; ABBA and red-proof comparisons can run against the wrong baseline commit without failing.
- **Recommended fix:** For --baseline, require ARTIFACTS.toml, require its tarball_sha256 key to match, and require MANIFEST.json build_id to equal (or at minimum match the full form of) the requested BASELINE commit before extraction/use; fail closed if either is absent.
- **Verification:** Create temp baseline release asset with matching ARTIFACTS.toml but MANIFEST build_id different and run `ci/fetch_artifacts.sh --baseline <commit> --no-checkout`; current code should accept it.

### R17-F7: Nightly contract and RustFS suites have no gate.py suite manifests or gate invocation

- **Severity:** high
- **Category:** gate-coverage
- **Confidence:** high
- **Claim:** NEITHER nightly-contract.yml nor nightly-rustfs.yml runs `python3 ci/gate.py --suite <suite>` despite design §2.3 requiring nightly and PR to use the same gate verdict; ci/test-manifest contains only e2e-smoke.txt, py-integration.txt, py-unit.txt and rust-test.txt (no gn01/gn02/gn03/gn04/gn05 manifests), so check_suite would fail with missing manifest.
- **Evidence:** .github/workflows/nightly-contract.yml:36-56 runs pytest --red-suite gn01, uploads result-gn01, and report job only checks needs.contract.result; .github/workflows/nightly-rustfs.yml:35-63 runs pytest tests/real/least_privilege and uploads only on failure, no gate.py; ci/gate.py:292-300 check_suite requires ci/test-manifest/<suite>.txt; `ls ci/test-manifest` shows only four non-gn files; dev-docs/review_r5/design/verification.md:101-104 states nightly uses gate.py --suite.
- **Impact:** Nightly suites can silently drop tests, skip tests, or carry unregistered xfails without the manifest/gate failure that PR jobs enforce; GN-01/GN-02 do not have the promised same-verdict semantics.
- **Recommended fix:** Add ci/test-manifest/gn01.txt and gn02.txt (plus gn03/gn04/gn05 when their runners are implemented), upload JUnit reports with always(), run `python3 ci/gate.py --suite <name> --results out` in each nightly job, and make the report/issue logic use that gate result; add check_config validation for nightly suite manifests.
- **Verification:** Run `python3 ci/gate.py --suite gn01 --results <empty-dir>` and observe missing manifest error; grep workflows for `gate.py --suite` returns none.

### R17-F8: Gate protection files required by EN-01 (CODEOWNERS and ci/ruleset-main.json) are absent

- **Severity:** high
- **Category:** workflow-security
- **Confidence:** medium
- **Claim:** The repository tracks no CODEOWNERS file and no ci/ruleset-main.json, although EN-01 design requires CODEOWNERS to protect ci/, .github/ and proof/red/ and a checked-in ruleset requiring code-owner review; gate.py and ci.yml are PR-checked-out code, so without this protection a PR can edit gate manifests/rules to pass.
- **Evidence:** dev-docs/review_r5/design/verification.md:326 (gate.py can be modified by PR; CODEOWNERS maps ci/, .github/, proof/red/ to owner), :360/:384 (ci/ruleset-main.json and CODEOWNERS in change list); `git ls-files | grep -Ei 'codeowners|ruleset-main.json'` returns no matches; `.github/` contains no CODEOWNERS; ci/gate.py has no check for either file.
- **Impact:** Unless an external branch ruleset/code-owner policy exists outside the repo, any contributor PR can alter ci/gate.py, ci/gate.toml, ci/test-manifest/*, ci/skip-allowlist.toml, or proof/red/index.toml and still obtain a green required `gate` check; this is the core EN-01 bypass threat.
- **Recommended fix:** Add CODEOWNERS covering ci/, .github/, proof/red/ and checked-in ci/ruleset-main.json (or document/enforce equivalent repository rules); add a lint check that required files exist and review branch protection via `gh api repos/.../rulesets`.
- **Verification:** Run `git ls-files | grep -Ei 'codeowners|ruleset-main'` (empty today) and `gh api repos/ipconfiger/pkvrfs/rulesets` to confirm no equivalent protection is configured.

### R17-F9: check_claims whole-file exemption hides the design-cited performance claim in docs/config-reference.md

- **Severity:** medium
- **Category:** claims-coverage
- **Confidence:** high
- **Claim:** check_claims.py exempts the entire docs/config-reference.md path, so its scan skips `docs/config-reference.md:148` ('实测大块约 15–24 GB/s'), which design EN-10 explicitly cites as an unregistered performance number, and also skips `:394` ('默认约 1.0 GB/s').
- **Evidence:** ci/check_claims.py:24-27 (`EXEMPT_PATHS = { "docs/config-reference.md" }`), :232-233 skips file; docs/config-reference.md:148 contains `实测大块约 15–24 GB/s`; :394 contains `默认约 1.0 GB/s`; dev-docs/review_r5/design/verification.md:978 cites docs/config-reference.md:148 as an example lacking provenance; proof/claims.toml has no matching entry for `1.0 GB/s` or the 15–24 range.
- **Impact:** The claims checker reports `check_claims: ok` while user-facing performance numbers in the config reference remain unregistered and cannot be traced to evidence, defeating KPI-63/GP-11 for that page.
- **Recommended fix:** Do not exempt the whole file; either exempt only the generated feature-table block, add proper claim/no-claim markers and registry entries for the cited claims, or remove the unsubstantiated numbers.
- **Verification:** Temporarily remove the EXEMPT_PATHS entry (or run the regex over docs/config-reference.md) and confirm check_claims reports unregistered lines 148 and 394; verify after fix claims run passes with markers.

### R17-F10: EN-24 coverage and GP-04 feature-registry checks exist but are not wired into CI

- **Severity:** medium
- **Category:** gate-coverage
- **Confidence:** high
- **Claim:** ci/check_features.py (GP-04 registry/docs/code consistency per tier-policy design) and ci/check_coverage.py (EN-24 ratchet) are never invoked by .github/workflows/ci.yml; rust-test never runs cargo llvm-cov or emits a --report, and py-unit only writes out/coverage.xml without threshold enforcement.
- **Evidence:** .github/workflows/ci.yml:61-106 lint steps omit check_features.py and check_coverage.py; ci.yml:120-150 rust-test has nextest only; ci.yml:242-248 generates coverage.xml only; `grep -rn 'check_features|check_coverage|llvm-cov' .github` returns no workflow invocation; ci/check_coverage.py:131-133 returns 0 when --report is absent (so wiring it lazily would be false-green); dev-docs/review_r5/design/tier-policy.md:266 says check_features.py is part of GP-04; design/verification.md:1775-1780 requires llvm-cov coverage step.
- **Impact:** ci/features.toml and docs/config-reference feature table can drift from python/kvs3/features.py, and Rust/Python coverage can regress without any gate failure; only a unit test of a temp fixture exists, not the live registry.
- **Recommended fix:** Run `python ci/check_features.py` in lint; add cargo llvm-cov nextest/report steps to rust-test and invoke check_coverage.py --report with a failure if report missing; combine/enforce Python coverage or explicitly document the Python gate.
- **Verification:** Modify a default in ci/features.toml or docs feature table and run CI lint logic mentally: no step runs check_features.py; run `python ci/check_coverage.py` exits 0 without report.

### R17-F11: EN-10 performance-path PR gate, nightly freshness check and GP-09 hot-icount are not wired; hot bench binary absent

- **Severity:** medium
- **Category:** gate-coverage
- **Confidence:** high
- **Claim:** No workflow invokes perf_guard.py with --changed-files/--statuses, nightly_freshness.py, or hot_icount.py; gate.py has no perf-path/patch-id logic; crates/kvs3-bench/src/bin/hot.rs required for GP-09 does not exist, and nightly_perf.py --run returns 78.
- **Evidence:** grep across .github for perf_guard/nightly_freshness/hot_icount finds only `perf_guard.py --test` at ci.yml:84 and nightly-perf.yml:41; ci/nightly_freshness.py and ci/hot_icount.py have no workflow callers; ci/gate.py has no perf_guard/patch-id code; `ls crates/kvs3-bench/src/bin` is benchpeer.rs hoststat.rs nullrecv.rs (no hot.rs); ci/nightly_perf.py:70-78 returns 78 for --run; design/verification.md:1052,1058-1063,1071 require hot.rs, gate perf/abba status enforcement, and nightly_freshness in lint.
- **Impact:** PRs touching ci/perf-paths.txt are not required to carry a matching perf/abba status, GP-09 instructions/allocation regressions are never measured, and stale nightly gates are not surfaced by lint as designed; the handoff claim that all P1-P3 gate code is implemented is inaccurate for this area.
- **Recommended fix:** Wire a read-only PR step to collect changed files/statuses/labels and run perf_guard.py, add its verdict to gate.py inputs; run nightly_freshness.py --strict (or warning + perf-path red) in lint; implement hot.rs and a hot-icount job with callgrind, or explicitly defer with tracked issue/evidence.
- **Verification:** Run `grep -rn 'perf_guard|nightly_freshness|hot_icount' .github/workflows` (only --test); check `test -f crates/kvs3-bench/src/bin/hot.rs` fails; verify a PR touching crates/kvs3-engine/src/get.rs has no perf/abba check in CI logs.

### R17-F12: Nightly contract main-lane never fetches kvs3 artifacts and ignores failed wheel installation

- **Severity:** medium
- **Category:** workflow-correctness
- **Confidence:** high
- **Claim:** nightly-contract.yml's main-lane job mounts the repo and runs `python3 -m pip install --no-deps --no-index dist/wheel/kvs3-*.whl || true` without any fetch_artifacts.sh step, dist/wheel does not exist in a clean checkout, it sets no KVS3_BIN_DIR/KVS3_ARTIFACTS_DIR, and the tests/vllm_contract suite requires the built extension/binaries and asserts vLLM version 0.35.0.
- **Evidence:** .github/workflows/nightly-contract.yml:117-143 (only checkout then docker run; line :142 pip install ... || true; no fetch; no KVS3_BIN_DIR env); compare contract job :24-46 which fetches artifacts and sets KVS3_BIN_DIR=/workspace/dist/bin; tests/vllm_contract/conftest.py:65-75 imports kvs3.vllm_tier and asserts vllm.__version__ == 0.35.0.
- **Impact:** The advisory main-lane cannot run the contract suite against kvs3 artifacts; it will fail on missing imports/binaries (or version assert), producing misleading repeated issues rather than a meaningful vLLM-main drift signal.
- **Recommended fix:** Fetch the kvs3 artifacts in main-lane (with actions: read), set KVS3_BIN_DIR/KVS3_ARTIFACTS_DIR/KVS3_BUILD_ID, fail on missing wheel install, and use a main-compatible test configuration/symbol-only lane until EN-27 pinning exists.
- **Verification:** Inspect main-lane step list for fetch_artifacts (absent) and run with a clean checkout; `ls dist/wheel` fails before pip install, which is swallowed by `|| true`.

### R17-F13: nightly-rustfs uses unpinned actions/tools, no permissions block, and non-locked builds on self-hosted runner

- **Severity:** medium
- **Category:** workflow-security
- **Confidence:** high
- **Claim:** nightly-rustfs.yml is the only workflow without a top-level permissions block and uses floating action tags (@v4, @stable, @v5, @v4), unpinned `maturin>=1,<2` and `pytest`, `cargo build --release` without --locked, and default checkout credentials (no persist-credentials:false).
- **Evidence:** .github/workflows/nightly-rustfs.yml:1-34 (no `permissions:` anywhere; :15 actions/checkout@v4; :16 dtolnay/rust-toolchain@stable; :17-19 actions/setup-python@v5; :24 pip install 'maturin>=1,<2' pytest; :25-26 cargo/maturin build without --locked; :54 upload-artifact@v4); grep permissions across workflows shows nightly-rustfs missing while all other workflows define it; design/verification.md:148 requires actions pinned to commits and read-only permissions.
- **Impact:** Supply-chain drift/unreviewed action upgrades can execute arbitrary code on a self-hosted runner; the job inherits repository default token permissions (potentially write-all) and can persist credentials to .git/config; builds are not reproducible/lock-checked and can pick newer Rust/maturin/pytest.
- **Recommended fix:** Pin all actions to full SHAs, set `permissions: {contents: read}`, add `persist-credentials: false` to checkout, pin maturin/pytest to versions.env/tool-versions with hashes, use cargo/maturin --locked, and run the pinned Rust toolchain.
- **Verification:** actionlint plus grep for `permissions`/@v4/--locked; run the workflow's build step and confirm `cargo metadata --locked`/`cargo build --locked` and pinned versions.

### R17-F14: Red-proof registry is trusted without archive/build-id/assertion validation; red.py archive does not enforce HEAD or failure

- **Severity:** medium
- **Category:** proof-integrity
- **Confidence:** medium
- **Claim:** ci/red.py archive's help says build-id must be HEAD but code never compares build_id to HEAD, always writes valid=true, accepts passed=true or nonnumeric actuals, and exits 0; ci/gate.py accepts any state=red entry as xfail authorization without checking its archive exists or records a failed assertion, and index.toml entries have no validation of archive contents.
- **Evidence:** ci/red.py:97 (`--build-id ... must be HEAD`), :113-115 only expands short IDs, :121-159 record with `valid: True`, `pass: passed` (may be true), returns 0; ci/gate.py:112-123 load_red filters only state red; :130-138 matches test name; :242/:273-274 allows xfailed if registered; design/verification.md:89 (`build_id 必为 HEAD`), :594 archive via red.py; proof/red/index.toml lists archives but no gate check verifies archive JSON.
- **Impact:** A PR or local run can register a new red xfail or refresh a red entry without a valid HEAD-artifact failing record (or with a passing/old-build record), weakening the strict-xfail and red-proof guarantee; a stale archive is never detected.
- **Recommended fix:** Have red.py reject non-HEAD build ids (when HEAD available), artifact-sha zeros unless explicitly allowed, and pass=true for state=red; have gate.py validate each state=red entry's archive exists, schema matches, asserts[0].pass is false, build_id is a 40-char commit, and possibly bind archive hash/build id to the current run.
- **Verification:** Run `ci/red.py archive --rc RC-03 --actual 999 --op '>=' --limit 1 --build-id 0000000000000000000000000000000000000000 --out /tmp/x.json` and observe exit 0/valid true; delete an archive and run gate; it still authorizes xfail.

### R17-F15: Version/dependency pinning parity and pip-audit coverage gaps

- **Severity:** medium
- **Category:** version-pinning
- **Confidence:** high
- **Claim:** gate.py --check-config claims versions.env/tool-versions parity but omits KVS3_NIGHTLY_VERSION and KVS3_CARGO_FUZZ_VERSION; dependency-gate hardcodes cargo-deny 0.19.4 and pip-audit 2.9.0 outside tool-versions and pip-audit audits only requirements-contract/bench, not the pytest/pytest-cov/numpy/ruff/mypy versions ci.yml installs from versions.env without hashes.
- **Evidence:** ci/gate.py:405-421 mapping lacks KVS3_NIGHTLY_VERSION/KVS3_CARGO_FUZZ_VERSION while ci/versions.env:15-16 and ci/tool-versions.toml:16-17 define them; .github/workflows/dependency-gate.yml:43,58 hardcode versions; :62-65 audit only requirements-contract.txt and requirements-bench.txt; ci.yml:42 and :225/:233 install ruff/mypy/pytest/pytest-cov/numpy from versions.env without --require-hashes or requirements files; ci/requirements-contract.txt pins pytest 9.1.1 while versions.env pins 9.2.0.
- **Impact:** Nightly/cargo-fuzz tool versions can silently diverge without --check-config failing; advisories in packages actually installed in CI are not covered by GP-08 pip-audit, and tool versions can drift outside the declared pin registry; pytest differs between unit and contract lanes.
- **Recommended fix:** Add nightly/cargo_fuzz to the parity mapping and check all workflow hardcoded tool versions against tool-versions.toml; generate hash-locked requirements-test/lint files and audit them (or add versions.env packages to pip-audit inputs); align pytest requirements-contract with tool-versions or document/automate the split.
- **Verification:** Change only ci/versions.env KVS3_NIGHTLY_VERSION and run `python ci/gate.py --check-config` (passes today); inspect pip-audit workflow inputs; compare pytest pins in requirements-contract.txt vs versions.env.

### R17-F16: fuzz/Cargo.lock is stale; fuzz builds and --locked metadata checks fail/use uncommitted lockfile

- **Severity:** medium
- **Category:** fuzz
- **Confidence:** high
- **Claim:** fuzz/Cargo.lock is out of date with the workspace crates: `cargo metadata --locked --manifest-path fuzz/Cargo.toml` exits 101 because the lock cannot be updated, and its kvs3-common/kvs3-kvcat dependency lists omit current root dependencies (e.g. futures, crc32fast, hmac, http-body-util, sha2, tower); CI/nightly fuzz commands do not use --locked.
- **Evidence:** Command `cargo metadata --locked --format-version 1 --manifest-path fuzz/Cargo.toml` at HEAD prints `error: cannot update the lock file .../fuzz/Cargo.lock because --locked was passed` (exit 101); fuzz/Cargo.lock:487-536 lists old kvs3-common/kvs3-kvcat deps missing futures/crc32fast/hmac/http-body-util/sha2/tower compared with root Cargo.lock packages; fuzz/Cargo.toml:10-15; ci.yml:396-397 and nightly-robust.yml:94-95 run `cargo +nightly fuzz run` without --locked.
- **Impact:** Committed lockfile is not usable in locked builds; fuzz jobs either fail if cargo-fuzz passes --locked or silently rewrite/update the lock and pick uncommitted dependency versions, undermining fuzz reproducibility and version pinning; no lint check catches fuzz lock drift.
- **Recommended fix:** Regenerate and commit fuzz/Cargo.lock with the current workspace, add `cargo metadata --locked --manifest-path fuzz/Cargo.toml` (or cargo fuzz with --locked if supported) to lint/fuzz jobs, and keep fuzz lock updated in the same change as workspace dependencies.
- **Verification:** Re-run `cargo metadata --locked --manifest-path fuzz/Cargo.toml` (fails today); compare root Cargo.lock packages to fuzz/Cargo.lock; rerun fuzz-smoke with --locked.

### R17-F17: Self-test checks are vacuous/false-green: perf_guard --test always exits 0 and loom planted-defect accepts any nonzero exit

- **Severity:** low
- **Category:** test-quality
- **Confidence:** high
- **Claim:** ci/perf_guard.py --test prints `check(...)[0]` (False) and unconditionally returns 0, so the lint step cannot fail on perf_guard regression; nightly-robust's planted-defect check only asserts that cargo test exits nonzero, so a compile error or unrelated test failure counts as successful defect detection; the normal loom step has no assertion that at least one test ran.
- **Evidence:** ci/perf_guard.py:119-121 (`print(check(...)[0]); return 0`); ci.yml:84 invokes it as validation; .github/workflows/nightly-robust.yml:17-18 normal `cargo test -p kvs3-sync --release --lib --locked` has no pass-count grep; :19-25 only `if rc -eq 0 then exit 1`; compare miri/asan jobs :42/:64 which grep `test result: ok\. [1-9]`; design/verification.md:965-966 requires planted defect must fail.
- **Impact:** perf_guard self-test never detects a broken check implementation; loom evidence can be produced by a build failure or a different test failure rather than a confirmed planted race, weakening EN-08/EN-10 gate confidence.
- **Recommended fix:** Make perf_guard --test assert the expected boolean and positive/negative cases; capture loom output and require the specific planted_early_release race/test failure message, and assert normal/miri-style pass count >=1 for normal loom run.
- **Verification:** Run `python ci/perf_guard.py --test; echo $?` (prints False, exits 0); simulate a compile error in planted step and observe step passes.

### R17-F18: check_prebuilt does not validate MANIFEST.json files map and accepts empty SHA256SUMS for required-file membership

- **Severity:** low
- **Category:** artifact-integrity
- **Confidence:** medium
- **Claim:** ci/check_prebuilt.py verifies SHA256SUMS entries and manifest build_id/version, but never iterates MANIFEST.json's files map; if SHA256SUMS has no entries, the required-file membership check is skipped due to `if entries and ...`, and manifest version check allows a missing version.
- **Evidence:** ci/check_prebuilt.py:27-34 reads only manifest build_id/version (version `not in (None, version)` allows absence at :33); :35-51 hashes only SHA256SUMS entries; :59-61 `if entries and rel not in entries` skips when entries empty; dev-docs/review_r5/design/delivery.md EN-30 §7 requires missing files/hash mismatch rejection for --prebuilt; deploy/docker/build-image.sh:149 calls check_prebuilt before accepting prebuilt.
- **Impact:** A prebuilt directory with a stale/forged MANIFEST.files map or empty SHA256SUMS can pass check_prebuilt (though later sha256sum -c catches empty/unsupported hashes), so the documented prebuilt validation contract is weaker than design and manifest-vs-SHA consistency is not enforced.
- **Recommended fix:** Require MANIFEST.files to be non-empty, require every manifest entry exists with matching size/sha, require SHA256SUMS entries to cover manifest entries (and required artifacts) and reject empty entries; require manifest version when --version is given.
- **Verification:** Create temp prebuilt dir with valid required files, empty/comment-only SHA256SUMS, and mismatching MANIFEST.files; run `python3 ci/check_prebuilt.py --dir ... --build-id ... --version ...` (returns 0 today).

## Rejected / uncertain
- RustFS 1.0.7 compatibility: reviewed deploy/rustfs compatibility paths and tests/real/least_privilege/versions.env (pins 1.1.0 baseline with digest); found no concrete CI/release defect specific to 1.0.7 beyond the nightly-rustfs pinning/permissions issue already reported.
- release_preflight.py CHANGELOG check uses loose substring matching across the whole file (e.g., variants '格式', 'upgrade') rather than section headings; current CHANGELOG satisfies it, so not reported as a separate defect.
- nightly-robust.yml self-hosted checkout steps omit persist-credentials:false, but workflow permissions are read-only (contents/actions read), so token exfil impact is lower than nightly-rustfs; not reported separately.
- release_preflight.py verifies only MANIFEST.build_id of downloaded GP-03 artifact (not file hashes); build-a/build-b independently rebuild and compare, so impact is limited; not reported as a separate high finding.
- ci/gen_exceptions.py --check never runs with --hits in dependency-gate, so stale exception entries are not detected by tool findings; left as a secondary gap rather than a separate finding because exceptions.toml is currently empty.
- fuzz target invariants (http1_response/sigv4/snapfmt/state_v1) were read and spot-checked; no confident target-side false-positive bug was established within review time.
- ci/check_docs.py and check_templates.py were run and passed; no concrete defect found in their current configured scope.
