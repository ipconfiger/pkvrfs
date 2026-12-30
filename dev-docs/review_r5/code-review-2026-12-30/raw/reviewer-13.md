# Reviewer R13 — Python config/features/schema/tooling parity

**Overall:** Python parsing and the configure/lint/fingerprint tools are mostly functional and tests are extensive, but EN-26 single-source validation is not actually wired end-to-end: the generated validator disagrees with TierConfig.parse, the Rust generated config is absent, CI freshness checks are false-green for Rust/docs, and several defaults/docs/features have drifted from design/implementation. I also found concrete CLI exit/path bugs and a credential-scanning gap.

**Scope:** Python config/features/schema/tooling parity (HEAD c207e92): python/kvs3/config.py, features.py, _schema_gen.py, _paths.py, tools/{configure,lint,gen_config,fingerprint}.py, schema/config.json, related tests/CI/docs, and adjacent Rust config/engine defaults and deploy templates referenced by the schema/design.

## Checks performed
- Read all focused Python files, schema/config.json, ci/gen_config.py, ci/check_features.py, design/tier-policy.md EN-04/EN-26/CS-04/CS-01, docs/config-reference.md, deploy/vllm templates
- Ran schema-vs-parser acceptance matrix on null objects, partial prefill_cost, zero bounds (found validate accepts cases parse rejects)
- Verified Python accepts https catalog_url/catalog_urls with control_tls=off while Rust EngineConfig::parse rejects (config.rs and read_exec.rs test)
- Ran python3 ci/gen_config.py --check and ci/check_features.py; inspected gen_config --check missing-file behavior and docs/config-reference markers
- Confirmed crates/kvs3-engine/src/config_gen.rs is absent and Rust config.rs is handwritten with serde(default), zero replacement branches, and temp durability default
- Grepped all call sites of _native.validate_config and features.log_level; confirmed none in tests/Python and none for log_level outside registration/docs
- Verified deploy/vllm/*.json have no durability_by_class despite CS-04 design requirement
- Verified golden fingerprint sample matches expected digest (no finding)
- Reproduced configure fingerprint PermissionError escaping build_plan_core without ConfigureError wrapping
- Reproduced configure check failure on config with non-default features.fp_extras when check uses default CLI extras
- Checked lint._find_credential_keys against documented access_key/secret_key names
- Tested trailing-newline acceptance for bucket/model_fp/catalog_url in schema and TierConfig.parse

## Findings

### R13-F1: Generated schema validator accepts configs that TierConfig.parse rejects

- **Severity:** high
- **Category:** schema/validation-parity
- **Confidence:** high
- **Claim:** _schema_gen.validate accepts invalid object forms and values that TierConfig.parse rejects: null object sections (io/write_policy/breaker/read_policy.prefill_cost), partial or empty read_policy.prefill_cost, and 0 for fields parser requires > 0.
- **Evidence:** python/kvs3/_schema_gen.py:155-196 (if raw is None: raw = {} at 159-160; absent object children fall to defaults at 188-193); schema/config.json:568-595 (prefill_cost children lack required:true); schema/config.json:217-220,447-460,503-506,531-534 use min:0; python/kvs3/config.py:391-399,494-495,504-519,528-536 enforce >0 and both prefill_cost keys.
- **Impact:** validate(raw) is not a faithful gate for Python acceptance; generated/Rust validation can accept configs that fail TierConfig.parse (e.g. prefill_cost={}, io=null, high_water_s=0) and vice versa, breaking EN-26 parity and misleading lint/doctor callers.
- **Recommended fix:** Mark prefill_cost subkeys required or remove its default; make object validation reject null unless nullable; encode strict bounds in schema (exclusive_min or parser alignment); have TierConfig.parse consume the validated/default-filled object instead of re-implementing defaults; add differential tests for these edge cases.
- **Verification:** Run Python: for raw base config, mutate to read_policy.prefill_cost={}, io=None, write_policy=None, breaker=None, backpressure.high_water_s=0, breaker.p99_s=0, read_policy.deadline_beta=0, read_policy.ttft_budget_s=0: _schema_gen.validate(raw) succeeds while TierConfig.parse(raw) raises ConfigError for every case.

### R13-F2: Python accepts https catalog URLs with control_tls=off while engine rejects them

- **Severity:** high
- **Category:** config-parity/security
- **Confidence:** high
- **Claim:** TierConfig.parse accepts https:// catalog_url and features.catalog_urls entries when features.control_tls is off/omitted, but Rust EngineConfig::parse rejects https catalogue URLs unless control_tls=on; kvs3-configure validation only checks endpoints for https.
- **Evidence:** python/kvs3/config.py:418-421 (catalog_url regex allows https) and 736-759 (scheme check only under control_tls==on); python/kvs3/tools/configure.py:1096-1101 (only endpoints checked for https); crates/kvs3-engine/src/config.rs:548-584 (allowed_url rejects https when tls_on false; test crates/kvs3-engine/src/tests/read_exec.rs:1273-1280 expects Err).
- **Impact:** kvs3-lint and configure generate/check accept and emit a config whose to_json sends https + control_tls=off; the engine then fails startup (configure generate returns 0 and writes an unusable config). Conversely Python requires a nonempty existing CA when control_tls=on while engine accepts absent/empty CA (config.rs:586-590).
- **Recommended fix:** Enforce the same scheme gate in Python: reject https:// catalog_url/catalog_urls unless control_tls==on (and align CA requirement semantics); add both-direction parity tests between TierConfig.parse and EngineConfig::parse.
- **Verification:** Construct a valid tier config with catalog_url='https://cat:7070' and no features: TierConfig.parse succeeds and to_json has features.control_tls='off'; EngineConfig::parse on the same JSON fails. Same for features.catalog_urls=['https://cat:7070'] with control_tls=off. configure check on such a config reports no error.

### R13-F3: CS-04 durability_by_class default diverges across schema/Python, Rust engine, templates and docs

- **Severity:** high
- **Category:** config-defaults/data-integrity
- **Confidence:** high
- **Claim:** Schema and Python default write_policy.durability_by_class to all durable, but Rust config.rs still defaults auto/session to temp and its tests assert that; none of the five deploy/vllm templates explicitly writes durability_by_class despite CS-04 requiring it, and docs still document the temp default.
- **Evidence:** schema/config.json:711-717 default all durable; python/kvs3/config.py:55 all durable; crates/kvs3-engine/src/config.rs:104-112 default_durability_by_class temp for auto/session; crates/kvs3-engine/src/tests/config.rs:42-50 assert temp default; deploy/vllm/llama31-70b.json:72-80 and deploy/vllm/session-pool.json:70-78 lack durability_by_class; design dev-docs/review_r5/design/tier-policy.md:1404-1408,1461 requires both languages + five templates explicit all-durable; docs/config-reference.md:170,389 still say temp.
- **Impact:** Mixed-version/rolling deployments and direct engine construction use temp durability (short TTL expiry, the behavior CS-04/P2 was meant to remove) while Python-generated configs use durable; operator docs and templates contradict the intended behavior and the single-source schema.
- **Recommended fix:** Change Rust default_durability_by_class to all durable (or generate it from schema), update engine tests, explicitly add durability_by_class all-durable to all five templates, and update docs/config-reference + architecture/ops docs; add a schema/Rust default parity test.
- **Verification:** grep -n durability_by_class deploy/vllm/*.json -> no matches; compare schema/config.json:713-717 with crates/kvs3-engine/src/config.rs:106-110; run cargo test config tests (currently asserts auto->temp).

### R13-F4: gen_config freshness gate is false-green for missing Rust/docs artifacts

- **Severity:** high
- **Category:** ci/generated-artifacts
- **Confidence:** high
- **Claim:** ci/gen_config.py invokes the generator with only --check (no --rust-out/--docs-out) and returns 0 if the tool is missing; gen_config.py --check silently treats non-existent rust/docs output files as fresh, render_rust is only a stub, and docs/config-reference.md has no CONFIG SCHEMA marker, so missing/stale EN-26 artifacts pass CI.
- **Evidence:** ci/gen_config.py:23-31; python/kvs3/tools/gen_config.py:338-353 (missing rust/docs paths only checked if is_file() at 343-350; py checked with not is_file at 341); gen_config.py:284-298 render_rust is a stub; gen_config.py:301-321 render_docs emits markers and would overwrite a whole file; docs/config-reference.md:208 has only BEGIN FEATURES; crates/kvs3-engine/src/config_gen.rs does not exist; .github/workflows/ci.yml:98-102 invokes only the wrapper.
- **Impact:** EN-26's required Rust config_gen.rs and generated docs table are neither generated nor freshness-checked; schema changes can leave engine code/docs stale while CI stays green, and passing --docs-out docs/config-reference.md would clobber the entire reference instead of replacing a marked section.
- **Recommended fix:** Pass explicit repo output paths from ci/gen_config.py, treat missing outputs as stale, implement real Rust struct/check generation and marker-spliced docs update, fail rather than skip when the generator is absent, and add EN26-2/EN26-5 tests for all three artifacts.
- **Verification:** Run python ci/gen_config.py --check (exit 0 while config_gen.rs absent and docs has no marker); run python -m kvs3.tools.gen_config --check --rust-out /tmp/no-such --docs-out /tmp/no-such (expect cleanup but returns 0 because missing files are skipped).

### R13-F5: Rust engine still hand-parses config; validate_config accepts configs Python rejects and EN-26 acceptance criteria remain unmet

- **Severity:** medium
- **Category:** schema-parity/test-gap
- **Confidence:** high
- **Claim:** _native.validate_config delegates to handwritten EngineConfig::parse, which uses serde(default) without deny_unknown_fields, silently normalizes zeros, and does not reject values Python rejects (e.g. prefetch_window>0, missing/empty endpoints); no test calls validate_config and the required >=200-case differential suite is absent, while config.py still has 27 _get_int defaults and config.rs still has serde(default =) attributes/zero-replacement branches.
- **Evidence:** crates/kvs3-engine/src/config.rs:438-465 (EngineConfig no deny_unknown_fields, serde(default)), 466-495, 633-640 (zero replacement); config.rs:334,350 prefetch_window parsed but never rejected; crates/kvs3-engine/src/lib.rs:6881-6887 validate_config delegates to EngineConfig::parse; design dev-docs/review_r5/design/tier-policy.md:2210,2234,2264,2272; python/kvs3/config.py contains 27 _get_int( calls; tests/unit/test_r52_tier.py:24-73 only exercises _schema_gen/TierConfig; grep shows no _native.validate_config call in tests/Python.
- **Impact:** The engine-side validation route used by tests/doctor/differential checks accepts configs Python rejects (unknown keys ignored, zero values silently defaulted, prefetch_window nonzero accepted, empty endpoints accepted), so EN-26 cross-language acceptance parity and the stated zero-handwritten-defaults acceptance gate are not delivered.
- **Recommended fix:** Generate config_gen.rs from schema (or at minimum add deny_unknown_fields + generated range/enum/required checks), remove zero replacement branches and normalize io.segment_max_bytes=0 in Python (zero_is_default is currently dead metadata: schema/config.json:414, no reference in generated validator or config.rs), add the >=200-case differential test and use validate_config in lint/configure/doctor.
- **Verification:** Inspect EngineConfig::parse and grep tests for validate_config; call _native.validate_config on {'endpoints':[],'bucket':'b1','io':{'threads':0},'read_policy':{'prefetch_window':5}} (returns Ok by code) and compare TierConfig.parse (rejects); grep -c _get_int python/kvs3/config.py -> 27; grep serde(default = crates/kvs3-engine/src/config.rs -> 5.

### R13-F6: features.log_level is accepted and forwarded but has no consumer

- **Severity:** medium
- **Category:** feature-registry/implementation-gap
- **Confidence:** high
- **Claim:** features.log_level is registered as consumer 'both' and documented, but no Python or Rust code reads it; Rust FeaturesCfg has no log_level field, obslog.install_logging takes no config, and grep finds log_level only in features.py/ci/docs.
- **Evidence:** python/kvs3/features.py:117; docs/config-reference.md:232; python/kvs3/obslog.py:208-228 (no level/min-level handling); crates/kvs3-engine/src/config.rs:360-378 (FeaturesCfg lacks log_level); design dev-docs/review_r5/design/delivery.md:798 requires tier/kvcat features.log_level default info with invalid-value clamping; grep -R log_level finds no consumer outside python/kvs3/features.py and ci/features.toml/docs.
- **Impact:** Setting features.log_level=debug/error is accepted, emitted in to_json, and silently ignored; EN-22 logging-level control and feature-registry contract are not implemented, and config docs overstate supported behavior.
- **Recommended fix:** Implement log-level resolution from cfg.features.log_level in tier obslog and engine/kvcat logging (and include log_level in generated FeaturesCfg), or remove/disable the feature until implemented; add a test that changing log_level changes emitted log filtering.
- **Verification:** grep -R 'log_level' python/kvs3 crates | grep -v features.py/features.toml/docs; inspect FeaturesCfg fields; construct TierConfig with features.log_level='debug' and observe logger/obs minimum level is unchanged.

### R13-F7: check_features.py is not wired into CI and its unit test never checks real docs

- **Severity:** medium
- **Category:** test-quality/false-green
- **Confidence:** high
- **Claim:** ci/check_features.py is not invoked by any CI workflow, and tests/unit/test_r50_features.py validates check_docs only against a synthetic docs.md built from features.markdown(), never against the real docs/config-reference.md; feature-table drift can pass CI.
- **Evidence:** .github/workflows/ci.yml:95-102 lists gen_iam/gen_config/gen_support_matrix but not check_features; tests/unit/test_r50_features.py:242-277 builds tmp_path/docs.md at 252-255 and tampers only that; ci/check_features.py:1-215 (GP-04) has no workflow call (grep find check_features only in tests and file).
- **Impact:** The EN-04 GP-04 consistency gate is dead in CI; changes to features.REGISTRY or docs/config-reference.md feature table would not be caught by CI (real docs table currently matches only because it was manually synced).
- **Recommended fix:** Add `python ci/check_features.py` to the lint workflow and add a unit assertion calling check_docs on the real docs/config-reference.md path; keep tamper tests as well.
- **Verification:** grep -n check_features .github/workflows/*; run python3 ci/check_features.py (currently 0 even though it only compares the FEATURES marker block); tamper features.markdown in registry without updating docs/config-reference and run pytest test_r50_features (no real docs check fails).

### R13-F8: docs/config-reference.md main config tables contradict current implementation

- **Severity:** medium
- **Category:** docs/config-parity
- **Confidence:** high
- **Claim:** docs/config-reference.md still documents prefetch_window as supported (>=0), durability_by_class default as temp, and prefix_closed as active, while current Python rejects any nonzero prefetch_window, defaults durability_by_class to all durable, and treats prefix_closed as no effect.
- **Evidence:** docs/config-reference.md:150 (prefetch_window supported), 152, 162 (prefix_closed active), 170,173,389 (durability_by_class temp default); python/kvs3/config.py:522-527 rejects prefetch_window != 0; schema/config.json:644-650 marks prefix_closed consumer none/no effect and schema/config.json:711-717 + config.py:55 default durable; python/kvs3/config.py only parses/stores prefix_closed (593) with no behavior; docs example 329-333 still shows temp map.
- **Impact:** Operators following docs will set prefetch_window expecting prefetch support (startup failure), believe auto/session default to temp (wrong on new Python/schema, changing capacity/TTL expectations), and may rely on prefix_closed behavior that does not exist.
- **Recommended fix:** Update config-reference read_policy/write_policy tables and example to current schema (prefetch_window removed/must be 0, durability_by_class default all durable, prefix_closed deprecated/no effect), and generate/verify these sections from schema rather than hand-maintaining them.
- **Verification:** Compare docs/config-reference.md lines 150,162,170,329-333 with schema/config.json:558-566,644-650,711-717 and config.py:55,522-527; run generator docs output and compare.

### R13-F9: kvs3-lint credential scan misses documented access_key/secret_key names

- **Severity:** medium
- **Category:** security/config-validation
- **Confidence:** high
- **Claim:** _CRED_KEYS does not include `access_key` or `secret_key`, although docs promise kvs3-lint scans access_key/secret_key/access_key_id/aws_* keys and rejects credentials in config JSON.
- **Evidence:** python/kvs3/tools/lint.py:12 (_CRED_KEYS has access_key_id, secret_access_key, session_token, aws_access_key_id, aws_secret_access_key only) and 15-26; docs/config-reference.md:435 says scanning access_key_id/secret_key/aws_*; docs/install-deploy.md:146 promises config JSON must not contain plaintext AK/SK and kvs3-lint rejects it.
- **Impact:** Plaintext credentials stored under kvsat-style names `access_key`/`secret_key` (or `aws_secret_key`) in a vllm config/extra config are not flagged, so secrets can remain in generated config/report files undetected.
- **Recommended fix:** Add access_key, secret_key, aws_secret_key (and common variants) to _CRED_KEYS or scan normalized key names containing secret/access_key; add a test with nested access_key/secret_key fields.
- **Verification:** python -c 'from kvs3.tools.lint import _find_credential_keys; print(_find_credential_keys({"a":{"secret_key":"x"},"access_key":"y"}))' prints [] today; lint_config on a config containing those keys reports no credential error.

### R13-F10: configure fingerprint OSError escapes as traceback/exit 1 instead of documented exit 2

- **Severity:** medium
- **Category:** cli-exit-behavior
- **Confidence:** high
- **Claim:** build_plan_core and cmd_check catch only fingerprint.FingerprintError around compute_fingerprint; fingerprint helpers raise OSError (PermissionError, missing shard, disappearing file) that propagates out of configure.main, producing a traceback and shell exit 1 instead of documented input/IO exit 2.
- **Evidence:** python/kvs3/tools/configure.py:983-993 and 1281-1290 catch only fingerprint.FingerprintError; python/kvs3/tools/fingerprint.py:156-158 and 190-191 call os.path.getsize/os.open; configure.py:1448-1459 main catches only ConfigureError; docs/model-adaptation.md:54 and docs/config-reference.md:508 document exit 2 for input/IO errors.
- **Impact:** Automation/supervisors misclassify an unreadable or disappearing model shard as a validation/config error (exit 1) and emit an uncaught Python traceback instead of the documented CLI error.
- **Recommended fix:** Catch (fingerprint.FingerprintError, OSError) in both configure call sites and wrap as ConfigureError (or have fingerprint helpers wrap OSError), and add a test with an unreadable shard/calibration file.
- **Verification:** Create a model dir with valid config.json and a chmod 000 model.safetensors; python -m kvs3.tools.configure plan --model-dir ... --revision r --quant q raises PermissionError out of c.build_plan_core/main instead of printing `configure: ...` and returning 2.

### R13-F11: configure check ignores stored features.fp_extras and --full-hash is a silent no-op

- **Severity:** medium
- **Category:** cli/config-roundtrip
- **Confidence:** high
- **Claim:** generate writes non-default fp_extras into features.fp_extras and computes model_fp from CLI extras, but cmd_check always recomputes expected_fp from CLI extras (default --hf-overrides '{}', --attn-backend FLASH_ATTN), so a config generated with non-default extras fails check unless every flag is repeated; --full-hash is parsed but compute_fingerprint deletes it, so the flag has no effect/output.
- **Evidence:** python/kvs3/tools/configure.py:1371-1376 argparse defaults; 1023-1028 apply_plan_to_config writes features.fp_extras (see 1016-1030); 1284-1288 cmd_check computes expected_fp from _fp_extras_from_ns(ns); 983-993 generate uses same; fingerprint.py:324-333 `del revision, full_hash` and returns only model_fp; docs/model-adaptation.md check example omits --hf-overrides.
- **Impact:** A valid config created by configure generate with custom --hf-overrides is reported E_MODEL_FP_MISMATCH by configure check unless the operator repeats exact hidden CLI extras, making the generate->check workflow unreliable; --full-hash silently provides no full hashes despite exposing the flag.
- **Recommended fix:** In cmd_check, read and use config tier.features.fp_extras when present (or compare CLI extras against it and error explicitly); either implement full_hash reporting in configure report/output or remove --full-hash; add a generate->check roundtrip test with non-default hf_overrides.
- **Verification:** Compute model_fp with extras {'quant':'q','attn_backend':'FLASH_ATTN','hf_overrides':{'x':1}}, place it in a valid config with features.fp_extras set to those extras, then run configure check --config ... --model-dir ... --revision r --quant q --json: returns 1 E_MODEL_FP_MISMATCH (verified). Running with --full-hash produces no full_hash field in report.

### R13-F12: configure generate output-path checks omit --kvcat-out collisions

- **Severity:** low
- **Category:** cli/io
- **Confidence:** high
- **Claim:** _check_output_paths validates only --out vs --report; --kvcat-out is not checked for collision with --out, --report, or '-', and is written without --force/existing checks, so it can overwrite the generated config or concatenate JSON and TOML on stdout.
- **Evidence:** python/kvs3/tools/configure.py:1171-1175 (_check_output_paths only out/report); 1196 calls it before generate; 1220-1234 writes out config, then kvcat_out, then report; 1428-1433 argparse options.
- **Impact:** `generate --out cfg.json --kvcat-out cfg.json` writes config then overwrites it with kvcat TOML while returning 0; `--out - --kvcat-out -` emits concatenated JSON+TOML on stdout; `--report <kvcat-out>` is overwritten by report last. Natural in-place `--kvcat-base x --kvcat-out x` also overwrites base without --force check.
- **Recommended fix:** Validate --kvcat-out against --out and --report (including '-' collisions) and apply --force/existing-file policy consistently; add CLI tests for all collision combinations.
- **Verification:** Run configure generate with a valid base/model/calibration and --out /tmp/x --kvcat-out /tmp/x; inspect /tmp/x is TOML not JSON and exit code is 0. Run with --out - --kvcat-out - and observe stdout begins with JSON then contains TOML.

### R13-F13: Regex validation accepts trailing newline in bucket/model_fp/catalog_url

- **Severity:** low
- **Category:** config-acceptance-edge
- **Confidence:** high
- **Claim:** Patterns use ^...$ with re.match, so Python $ matches before a final newline; _schema_gen.validate and TierConfig.parse both accept bucket, model_fp, and catalog_url values with a trailing newline, and the engine has no equivalent pattern re-check.
- **Evidence:** python/kvs3/config.py:16-20 (_BUCKET_RE/_CATALOG_RE/_HEX16_RE use $); config.py uses re.match at 411,419,440; python/kvs3/_schema_gen.py:121-133 uses re.match(pattern, value) with $ patterns from schema/config.json; crates/kvs3-engine/src/config.rs parse has no bucket/model_fp regex validation (only catalog_url startswith/http check at 548-568).
- **Impact:** Malformed values with trailing newline pass validation and are forwarded into namespace identity/HTTP URLs/S3 paths; at minimum this creates inconsistent config acceptance and potential request-line/log injection depending on downstream URL handling.
- **Recommended fix:** Use re.fullmatch or \Z anchors (and strip/reject control characters) in both schema generator and config.py; add tests for trailing-newline/control characters in bucket, model_fp, catalog_url, temp_bucket.
- **Verification:** Construct valid base config and set bucket='kv-tier1\n', namespace.model_fp='a1b2c3d4e5f60718\n', or catalog_url='http://127.0.0.1:7070\n': both _schema_gen.validate and TierConfig.parse succeed and preserve the newline.

## Rejected / uncertain
- DP-19/DP-20 rdma feature behavior: design says rdma=on can coexist with read_exec=v2 after DP-20, but R5_DEV_PLAN lists DP-19/20 as P5 and handoff does not claim them; current features.py:225-242 clamps read_exec v2 if rdma_mode != http and clamps rdma off otherwise, and config.py:700 still requires rdma_unsafe. Not reported as a current P1-P3 defect, but it will need updating when DP-20 lands.
- python/kvs3/config.py _validate_secret_file uses os.getuid() while _validate_credentials_file uses os.geteuid(); difference only matters in setuid contexts and docs mention euid for credentials; low/uncertain.
- python/kvs3/_paths.py find_repo_root fallback here.parents[2] is not the repo root for an installed wheel outside a checkout; only matters when no marker is found and tools then fail reading assets anyway; uncertain practical impact.
- Features immutability is shallow (Features.catalog_urls returns the internal list; as_dict is shallow); could allow mutation despite docstring 'immutable', but no code mutates it; style/low.
- configure.validate_config_for_tool structural_only explicitly skips secret/CA permission/existence checks when credentials are not on host; this is documented behavior (CREDENTIALS_UNVERIFIED), not reported as a bug.
- lint_config treats empty-string namespace.tenant_partition as not None and requires a MAC key; may be intentional conservative behavior, not reported.
