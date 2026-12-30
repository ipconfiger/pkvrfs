# Reviewer R14 — Python gateway/identity/hints/weights/namespace/obs

**Overall:** Several concrete, high-impact defects exist in the focus area, plus major implementation-vs-design and false-green test gaps. Most urgent: untrusted non-ASCII hint sig crashes hint verification (TypeError) instead of rejecting; the EN-22 Python log bridge points at a nonexistent module-level _native.log_event so structured logging is never enabled; the native fallback metrics path over-counts all cumulative engine counters every scrape (and double-counts register_rejected); the example gateway accepts captured signed hints without rid/replay verification and re-signs them; and CS-05 fenced mode is not functional end-to-end (Rust engine has no fence_drain/fp_request/submit_weights_fp, weights_version writes JSON that the old engine compares as a literal string, and WeightsVerifier's fenced path is dead/untested). Lower-severity but concrete issues remain in HintKeys secret handling/normalization, weights subprocess lifecycle, namespace-adjacent PYTHONPATH, obslog filtering, identity metrics, and docs.

**Scope:** HEAD c207e92 (main, clean): Python focus area python/kvs3/gateway/{plugin,classify,__init__}.py, python/kvs3/{identity,hints,weights,namespace,compat,obslog,metrics}.py, examples/gateway/server.py, callers in request_state.py/vllm_tier.py/tools/weights_version.py, nearby tests, and the Rust FFI/engine facts needed to validate these modules. Read-only; no files modified.

## Checks performed
- git log --oneline -6; git status --short (HEAD c207e92, clean)
- Read python/kvs3/identity.py, hints.py, weights.py, namespace.py, compat.py, obslog.py, metrics.py, gateway/plugin.py, gateway/classify.py, examples/gateway/server.py, request_state.py, vllm_tier.py relevant sections, tools/weights_version.py, tools/issue_token.py
- Read design sections: tier-policy.md SE-05/CS-01/CS-05/EN-14, delivery.md EN-22, fleet.md AV-09/AV-12, R5_DEV_PLAN
- Grepped/read Rust engine: crates/kvs3-engine/src/lib.rs (set_block, fence, stats_map, engine_metric_descs, pyo3 module, log_event), config.rs, kvs3-kvcat state.rs register response, kvs3-common ns.rs/key.rs/obs.rs
- Introspected installed _native module and Engine attributes with Python; confirmed no module log_event/stats_frame/fence_drain/fp_request
- Reproduced TypeError for non-ASCII sig in hints.verify_hint with python3
- Scanned Python metric names against build_metric_definitions; only secret_reload_failed_total is undefined
- Inspected tests: test_packed_hints_security.py, test_r50_weights.py, test_r51_tier.py, test_r52_tier.py, test_r53_tools.py, test_metrics_defs.py, test_vllm_tier.py, test_request_state.py, fake_engine.py, ci/test-manifest/*

## Findings

### R14-F1: Non-ASCII sig in hint payload raises TypeError instead of bad_sig, crashing request parsing/gateway

- **Severity:** high
- **Category:** security/availability
- **Confidence:** high
- **Claim:** hints._check_common_fields accepts a non-empty non-control Unicode `sig` (only _has_control <0x20/0x7F is checked), and verify_hint then calls hmac.compare_digest(str_sig, str_expected), which raises TypeError for non-ASCII strings. Neither ReqState.parse nor gateway _accept_client_hints catches this.
- **Evidence:** python/kvs3/hints.py:152-154 (sig validation), hints.py:182-189 (compare_digest on str); callers python/kvs3/request_state.py:353-355 and python/kvs3/gateway/plugin.py:49; repro: hints.verify_hint({... 'sig': 'é'}, b'k', now=1700000000) -> TypeError: comparing strings with non-ASCII characters is not supported
- **Impact:** Any client able to send kv_transfer_params.kvs3 (signed or gateway trust modes) can trigger an uncaught exception in ReqState.parse/_on_new_request, failing or destabilizing the vLLM scheduling path; through the example gateway the same payload raises in rewrite() and yields an unhandled 500. Rejection metrics and auto fallback are bypassed.
- **Recommended fix:** Validate `sig` as exactly 64 lowercase hex characters (matching sign_hint output) or compare bytes: `expected_b = hmac.new(...).digest(); hmac.compare_digest(sig.encode('ascii'), expected_hex.encode('ascii'))` inside a safe guard; catch Unicode/TypeError and return (False, 'bad_sig'). Add a regression test with non-ASCII and wrong-length sig values.
- **Verification:** Run: python3 -c "import sys;sys.path.insert(0,'python');from kvs3 import hints;d={'v':2,'class':'shared','tenant':'t','persist':False,'max_offload_tokens':4,'ts':1700000000,'nonce':'nonce-8x','digest':'d','rid':'0123456789abcdef0123456789abcdef','sig':'é'}; print(hints.verify_hint(d,b'k',now=1700000000))" — currently raises TypeError; after fix must return (False, 'bad_sig' or 'bad_fields').

### R14-F2: CS-05 fenced state machine is not implemented end-to-end: engine lacks fence_drain/fp_request/submit_weights_fp and weights_version JSON is incompatible with the engine's plain-version comparison

- **Severity:** high
- **Category:** implementation-vs-design
- **Confidence:** high
- **Claim:** At HEAD the Rust Engine exposes only old `fence()`/`fence_for_epoch()` APIs (no `fence_drain`, `fp_request`, or `submit_weights_fp`), so WeightsVerifier._new_ffi is false on the real assembly and `_run_new` never executes; vllm_tier falls back to old `Engine.fence()`. The new weights_version tool writes JSON `{state:'loading'|'ready',version,...}` while the engine's weights_version_confirmed reads the raw trimmed file content and compares it to epoch/fenced strings, so a JSON version file can never be confirmed by the current engine. No acks are written, so `weights_version begin --expect N` cannot succeed with the real engine.
- **Evidence:** Design requirements: dev-docs/review_r5/design/tier-policy.md:2064-2073,2110-2114; HEAD Rust: crates/kvs3-engine/src/lib.rs:2954-2984 (read/compare raw text), lib.rs:4360-4445 (old heartbeat fencing), lib.rs:6691-6706 (fence only); Python: python/kvs3/weights.py:99 (_new_ffi), weights.py:391-435 (_run_new), python/kvs3/vllm_tier.py:1291-1300 (fallback self._eng.fence()); tool writes JSON: python/kvs3/tools/weights_version.py:90-104; installed _native.Engine dir has no fence_drain/fp_request/submit_weights_fp.
- **Impact:** The handoff and design claim CS-05 is implemented, but fenced deployments using the new version-file flow cannot confirm a new version or collect acks; the Python fenced verifier path is dead code and its tests only exercise old fence/legacy behavior. Rolling weight updates either stay fenced or continue with old semantics.
- **Recommended fix:** Implement the Rust CS-05 FFI/state machine (fence.rs decide(), fence_drain, fp_request, submit_weights_fp, JSON-aware version parsing, ack nonce/state) and add a contract/engine test that drives WeightsVerifier against the real Engine; until then do not claim CS-05 is complete.
- **Verification:** grep -R 'fn fence_drain\|fn fp_request\|fn submit_weights_fp' crates/kvs3-engine/src returns nothing; python3 -c "import sys;sys.path.insert(0,'python');from kvs3 import _native;print(hasattr(_native.Engine,'fp_request'),hasattr(_native.Engine,'fence_drain'))" prints False False; inspect tests/unit/test_r50_weights.py and tests/support/fake_engine.py (no fp_request).

### R14-F3: EN-22 Python log bridge targets nonexistent `_native.log_event` module function; structured logging and fallback handler are never installed

- **Severity:** high
- **Category:** observability/protocol
- **Confidence:** high
- **Claim:** obslog._native_log_event and install_logging require a module-level `_native.log_event`, but the pyo3 module registers only Engine/Completion and four functions; `log_event` exists only as an `Engine` method (which also discards `kv`). install_logging(force=False) therefore returns False and vllm_tier calls it without force, so no ObsLogHandler/fallback rate-limited JSON handler is installed.
- **Evidence:** python/kvs3/obslog.py:141-153 (`fn = getattr(_native, 'log_event', None)`), obslog.py:214-229 (`has_native` check and early return); python/kvs3/vllm_tier.py:215 (`obslog.install_logging()`); crates/kvs3-engine/src/lib.rs:6150-6162 (Engine::log_event method, `let _ = kv`), lib.rs:6916-6925 (pymodule registration lacks log_event); installed `dir(_native)` has no `log_event`; tests fake this with a monkeypatched module (tests/unit/test_r53_tools.py:202-209).
- **Impact:** In production, Python log events such as engine_start, tier_layout, config_note, admission_deny, and hints are not sent to the structured Rust logger or its rate limiter; INFO events may be dropped entirely by logging's lastResort handler, and `configure check --runtime-log` cannot rely on structured output. Even if an Engine instance were used, kv fields would be dropped by Engine::log_event.
- **Recommended fix:** Add a module-level `#[pyfunction]` `log_event(event, level, msg='', req16='', kv=None)` that maps kv to the Rust obs logger and register it with `m.add_function(wrap_pyfunction!(log_event, m)?)`, or explicitly bind the Engine method in vllm_tier; ensure `install_logging` installs a fallback handler when native logging is unavailable if EN-22 requires fallback; add a test against the real `_native` module rather than a fake.
- **Verification:** python3 -c "import sys;sys.path.insert(0,'python');from kvs3 import _native;print(hasattr(_native,'log_event'), [a for a in dir(_native.Engine) if 'log' in a])" -> False ['log_event']; then run vllm_tier init with an event and check no ObsLogHandler is attached.

### R14-F4: Fallback metrics path re-adds cumulative engine counters every scrape and double-counts register_rejected aliases

- **Severity:** high
- **Category:** metrics/correctness
- **Confidence:** high
- **Claim:** The real Engine has no stats_frame, so _get_stats uses the stats() fallback. It only converts keys starting with 'verify_fail:' to deltas; all other cumulative stats_map counters (load_outcome_total, write_rows_total, register_rejected_total/register_rejected, get_retries_total, slot_conflict, panics_total, etc.) are passed unchanged to _fill_real_stats, which calls increase_counter() every scrape. Additionally stats_map emits both `register_rejected_total:{reason}` and `register_rejected:{reason}`, and _fill_real_stats matches both prefixes, adding the same value twice per scrape.
- **Evidence:** python/kvs3/vllm_tier.py:1388-1416 (only verify_fail delta loop, then make_connector_stats(snapshot, eng_stats)); python/kvs3/metrics.py:291-334 (increase_counter for cumulative engine stats), metrics.py:299-309 (both aliases match); crates/kvs3-engine/src/lib.rs:2227-2650 (stats_map returns cumulative atomics), lib.rs:2635-2643 (load/write/register aliases, both register_rejected keys).
- **Impact:** Prometheus counters exported through real vLLM stats over-count cumulatively: e.g. a counter with value V reported on every 1s scrape adds V repeatedly, growing O(n^2); register_rejected is doubled on each scrape. Dashboards/SLOs and alert thresholds on these counts are wrong.
- **Recommended fix:** Delta every cumulative engine counter keyed by name (store last seen values), or implement the EN-14 stats_frame/Emitter path; remove one of the duplicate register_rejected key aliases or explicitly dedupe in _fill_real_stats; add a two-scrape test with a non-zero engine counter asserting the second report is the delta/no-change, not the full value.
- **Verification:** In a unit test set eng.stats_data={'register_rejected_total:descriptor':3,'register_rejected:descriptor':3,'load_outcome_total:ok':5}; call tier.get_stats() twice with _next_emit=0; observe second snapshot still reports counters. Current code path is clear from vllm_tier.py:1388-1416 and metrics.py:299-309; engine lacks stats_frame as verified by `_native.Engine` dir.

### R14-F5: Gateway accepts captured signed client hints without rid/replay verification and re-signs them, bypassing SE-05 replay protection

- **Severity:** high
- **Category:** security/protocol
- **Confidence:** high
- **Claim:** plugin._accept_client_hints verifies a client-supplied signed `kvs3` dict with `hints.verify_hint(raw, hmac_key, now=now)` and no req_id/replay argument, then rewrite takes its class/persist/max_offload_tokens and emits a brand-new signed v2 hint with fresh rid/nonce/ts. A captured signed hint from the same tenant can therefore be submitted on arbitrary new requests for up to 60 seconds and will be re-signed and forwarded to the engine, defeating the rid binding and ReplayTable.
- **Evidence:** python/kvs3/gateway/plugin.py:34-50 (`verify_hint(raw, hmac_key, now=now)` with no req_id/replay), plugin.py:63-64,78-103 (accepts client fields and signs fresh hint with new rid at line 69/101); hints.py:191-199 (rid/replay only checked when req_id/replay passed); existing test confirms signed client hint accepted: tests/unit/test_packed_hints_security.py:220-228.
- **Impact:** SE-05 goal 'a captured hint cannot be used on another request' is violated at the gateway: an attacker who obtains one signed hint can cause new requests for the same tenant to inherit class=shared/never, persist=true, and max_offload_tokens within the 60s window, bypassing the engine's replay/rid checks.
- **Recommended fix:** Do not honor client-supplied `kv_transfer_params.kvs3` at the gateway unless explicitly trusted_source; otherwise verify the incoming rid against the request (e.g. X-Request-Id), run a ReplayTable on the gateway keyed by nonce, and preserve/reject rather than re-signing a captured hint; add a test replaying a gateway-signed hint through rewrite().
- **Verification:** Test: obtain `out = plugin.rewrite({...}, 't1', hmac_key=k, now=t0, ...)`; then call `plugin.rewrite({'prompt':'new','kv_transfer_params':{'kvs3':out['kv_transfer_params']['kvs3']}}, 't1', hmac_key=k, now=t0+1)` — current code accepts it and emits a new rid/ts/nonce; desired behavior is rejection.

### R14-F6: Gateway tenant loader accepts empty API keys (empty-Bearer auth bypass) and missing secrets/duplicate keys

- **Severity:** high
- **Category:** security/auth
- **Confidence:** high
- **Claim:** load_tenants maps `api_key` via sha256(str(item.get('api_key','')).encode()) without rejecting empty values and does not validate salt_key/hmac_key/name uniqueness. authenticate accepts `Authorization: Bearer ` because startswith('Bearer ') is true and token.strip() is empty, matching sha256(''). Missing salt_key yields hmac key b'' and a predictable shared cache_salt across tenants.
- **Evidence:** examples/gateway/server.py:32-53 (load_tenants key derivation; authenticate token = auth_header[7:].strip(), digest lookup); tests contain no server tests (grep examples.gateway in tests returns nothing).
- **Impact:** A tenants.toml entry with omitted/empty api_key lets any unauthenticated client authenticate as that tenant with 'Authorization: Bearer ' (and duplicate empty keys collide, last wins); omitted salt_key breaks tenant cache isolation. The example is explicitly the SE-05 gateway, so this is an actionable auth bug.
- **Recommended fix:** Reject empty/non-string api_key, salt_key, hmac_key, and duplicate tenant names/keys at load time (raise or fail startup); require non-empty salts and compare in constant time; add unit tests for empty Bearer and missing keys.
- **Verification:** Create a tenants TOML with name='acme' and omit api_key/salt_key; current authenticate('Bearer ', tenants) returns the tenant dict; after fix load_tenants raises a config error.

### R14-F7: Weights ack `boot` is always empty because KVS3_BOOT_ID is never set/passed, so weights_version commit cannot detect mid-update instance restarts

- **Severity:** high
- **Category:** data-integrity/weights
- **Confidence:** high
- **Claim:** WeightsVerifier._write_ack writes `'boot': os.environ.get('KVS3_BOOT_ID', '')`, but no code or deployment file sets KVS3_BOOT_ID. vllm_tier computes `self._boot_id = identity.boot_id()` but does not pass it to WeightsVerifier. tools/weights_version.commit compares each current ack's boot to the boot recorded by `begin` and refuses commit if changed; with both values always empty the check never triggers.
- **Evidence:** python/kvs3/weights.py:313-329 (boot from env); python/kvs3/vllm_tier.py:198 (self._boot_id = identity.boot_id()), vllm_tier.py:302-312 (WeightsVerifier constructed without boot); python/kvs3/tools/weights_version.py:96-105 (begin records boot), weights_version.py:132-141 (commit boot-change refusal); grep KVS3_BOOT_ID across python/crates/docs/deploy finds no setter except weights.py:322.
- **Impact:** CS05-9 requires commit to reject when an instance restarted during a two-phase update (it could have loaded old disk weights and be fenced under the new version). With boot empty, commit proceeds silently, risking publishing `ready` while an instance has mismatched weights/namespace.
- **Recommended fix:** Pass the process boot id into WeightsVerifier (e.g., vllm_tier passes self._boot_id, or the verifier uses identity.boot_id()) and write it in ack payloads; ensure begin/commit compare non-empty boot values and fail closed if boot is missing for an instance; add a test with two different boots.
- **Verification:** Create a version file with a mock fp_request/ack flow (or call WeightsVerifier._write_ack with a version_file); inspect generated ack JSON: currently `{"boot":"",...}`; after fix it must contain the same non-empty boot as identity.boot_id() and commit must return 1 when it changes between begin and commit.

### R14-F8: WeightsVerifier._run_new wedges pending pairs after transient resolve/subprocess failures and never retries

- **Severity:** medium
- **Category:** weights/lifecycle
- **Confidence:** medium
- **Claim:** When `_start_proc` finds no model directory or Popen raises OSError, `_proc` is/stays None while `_pending_pair` was already set. `_finish_proc` immediately returns because `_proc is None`; fp_request keeps returning the same pair and line 421 skips restarting because `(dn,fn) == _pending_pair`. The same stuck state occurs if the fingerprint subprocess exits non-zero or emits invalid JSON (payload parse fails and _finish_proc simply returns).
- **Evidence:** python/kvs3/weights.py:333-350 (_finish_proc returns on parse error), weights.py:366-389 (_start_proc returns without proc on missing dir/OSError), weights.py:399-428 (pending pair handling and equality guard).
- **Impact:** A transient failure (model mount not ready, subprocess OOM/nonzero, bad JSON) leaves the fenced verifier permanently with no result and the instance blocked/miss-only until an unrelated version-file/drain change produces a different (drain_no,file_no); no retry/backoff despite design expecting retry behavior.
- **Recommended fix:** Track a compute failure state; clear/retry `_pending_pair` with backoff when _start_proc cannot start or _finish_proc fails (and submit/emit an unverifiable/blocked result as appropriate); do not suppress restart solely because (dn,fn) equals the pending pair; add tests for missing dir, nonzero exit, malformed JSON, then recovery.
- **Verification:** Construct WeightsVerifier with a fake engine exposing fp_request returning a constant pair, patch _resolve_dir to return None, run _run_new briefly: observe `_pending_pair` remains set and no second _start_proc attempt occurs; after restoring dir, pair still never recomputed.

### R14-F9: WeightsVerifier._run_new leaks fingerprint subprocesses and can cache/submit a stale fp under a new directory signature

- **Severity:** medium
- **Category:** weights/concurrency
- **Confidence:** medium
- **Claim:** On a new pair, _start_proc overwrites self._proc without terminating the old subprocess; loading state (pair None) also does not terminate a running subprocess, contrary to design 'terminate on loading or new pair'. _finish_proc computes `sig = self._fp_signature()` after the old process exits and submits/caches the old process's fp under that new signature; _run_new also reuses a signature cached up to 1s earlier (computed before fp_request) to decide whether `_last_fp` can be reused for a new pair.
- **Evidence:** python/kvs3/weights.py:366-389 (Popen assigned to self._proc without closing prior), weights.py:399-408 (no cancel on pair change/None), weights.py:351-358 (sig current at finish, _last_fp_sig updated with old fp), weights.py:394-398,419-423 (stale sig computed before fp_request); design: tier-policy.md:2069,2078 (recompute sig on new pair; terminate subprocess on loading/new pair).
- **Impact:** Fingerprint subprocesses leak (potential CPU/IO storm on repeated version/drain changes); stale fp can be submitted/cached for a newer file_no/signature, and the 1s stale-signature reuse can reuse old weights fingerprint after disk changes, risking wrong namespace/weights identity if engine accepts it.
- **Recommended fix:** Terminate/close any existing `_proc` before starting a new one and when pair is None/loading; record the signature used when launching each proc and only submit if current signature matches (otherwise discard and recompute); recompute signature immediately after receiving a new pair before reusing `_last_fp`; add lifecycle tests with a slow fake subprocess and changing signatures.
- **Verification:** Unit test with a FakeEngine whose fp_request returns pair A, then pair B while A's subprocess still sleeps; assert old process is terminated and _last_fp is not reused when directory signature changes. Inspect self._proc handling at weights.py:384-389.

### R14-F10: engine_metric_descs return shape (2-tuples) mismatches Python expectation (4-tuples), dropping all engine metric definitions and raising in Emitter

- **Severity:** medium
- **Category:** metrics/FFI
- **Confidence:** high
- **Claim:** Rust `engine_metric_descs()` returns Vec<(String,String)> (name, kind only), while Python `_engine_metric_defs` unpacks `(name,kind,labels,help)` and silently `continue`s on ValueError/TypeError, dropping every descriptor; `Emitter.__init__` unpacks the same 4-tuple without try/except, so constructing Emitter against the real module raises ValueError (vllm_tier catches and leaves Emitter None). The real Engine also lacks stats_frame/drain_samples, so the EN-14 frame path is nonfunctional.
- **Evidence:** crates/kvs3-engine/src/lib.rs:6889-6904 (returns Vec<(String,String)>); python/kvs3/metrics.py:216-236 (2-tuple skipped silently), metrics.py:488-502 (Emitter unguarded 4-unpack); python/kvs3/vllm_tier.py:1378-1385 (Emitter exception swallowed); tests use fake 4-tuples (tests/unit/test_r51_tier.py:250-265) and do not call the real _native descriptor shape.
- **Impact:** Engine descriptor metadata/ordering never reaches vLLM metric definitions; Emitter cannot initialize against the real module; tests pass only because they inject hand-written 4-tuples. Combined with missing stats_frame, EN-14 histogram/sample emission is absent.
- **Recommended fix:** Choose one descriptor ABI: return `(name, kind, labels, help)` from Rust with labels/help populated, or make Python accept both 2- and 4-tuples (and avoid silent drops); add a test that imports the real `_native.engine_metric_descs()` and validates each tuple shape.
- **Verification:** python3 -c "import sys;sys.path.insert(0,'python');from kvs3 import _native,metrics;print(_native.engine_metric_descs()[:1]); print(metrics._engine_metric_defs())" — currently prints 2-tuple and [] (if module loaded from source build); Emitter(descs=_native.engine_metric_descs()) raises ValueError.

### R14-F11: Weights fingerprint subprocess PYTHONPATH computation is off by one directory, so source-tree runs fail to import kvs3

- **Severity:** medium
- **Category:** weights/deployment
- **Confidence:** high
- **Claim:** Both _compute and _start_proc compute pkg_root with three dirname() calls from python/kvs3/weights.py, yielding the repository root, then check os.path.isdir(pkg_root/'kvs3') which is false for this layout; they should point PYTHONPATH at /repo/python. Consequently subprocess `python -m kvs3.tools.fingerprint` fails with ModuleNotFoundError unless kvs3 is installed or PYTHONPATH is already exported.
- **Evidence:** python/kvs3/weights.py:191-199 and 374-382; actual path: /home/alex/Projects/KVS3/python/kvs3/weights.py -> /home/alex/Projects/KVS3 (three dirname) has no kvs3 directory, while /home/alex/Projects/KVS3/python has kvs3.
- **Impact:** Running from the source checkout (as local tests/dev do) without an installed kvs3 package makes weights verification always unverifiable; in strict/fenced mode this blocks the instance permanently. Deployment with kvs3 installed may mask the bug.
- **Recommended fix:** Use `pkg_root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))` (parent of the kvs3 package) or add the directory containing `kvs3` to PYTHONPATH; refactor into one helper used by both paths; add a subprocess test with PYTHONPATH unset in the source tree.
- **Verification:** python3 -c "import os; p=os.path.abspath('python/kvs3/weights.py'); r=os.path.dirname(os.path.dirname(os.path.dirname(p))); print(r, os.path.isdir(os.path.join(r,'kvs3'))); q=os.path.dirname(os.path.dirname(p)); print(q, os.path.isdir(os.path.join(q,'kvs3')))" -> first False, second True; simulate subprocess with env PYTHONPATH unset and python -m kvs3.tools.fingerprint --model ... fails.

### R14-F12: Non-UTF-8 secret/key files raise uncaught UnicodeDecodeError, crashing init or killing reload threads

- **Severity:** medium
- **Category:** security/lifecycle
- **Confidence:** high
- **Claim:** identity.SecretFile._read, identity.TokenFile.reload, and hints.HintKeys._poll_once read with encoding='utf-8' but catch only OSError; a binary/partially written/non-UTF-8 key file raises UnicodeDecodeError. In constructors (SecretFile/HintKeys call reload/_poll_once synchronously) this propagates and crashes tier startup; in the background threads it kills the reload thread, leaving old keys with no further polling or metric.
- **Evidence:** python/kvs3/identity.py:156-160 (_read open/read, only except OSError), identity.py:280-289 (TokenFile), python/kvs3/hints.py:241-246 (HintKeys _poll_once), hints.py:224 (synchronous initial poll), identity.py:129/238 and hints.py:225 (background threads).
- **Impact:** A malformed/partially rotated key file can crash the vLLM tier process at startup or silently stop secret rotation (thread death), contrary to AV-12 requirement to retain old values and alert on invalid content.
- **Recommended fix:** Catch (OSError, UnicodeError) around file reads (or read bytes and decode explicitly), treat decode errors as invalid content: keep last good keys, record reload failure metric/log, and keep background thread alive; add tests with invalid UTF-8 bytes for all three loaders.
- **Verification:** Write b'\xff\xfe' to a 0600 file and construct FleetKeyFile/HintKeys: observe UnicodeDecodeError escaping __init__; after fix should preserve previous/empty keys, count failure, and thread still alive.

### R14-F13: HintKeys secret handling diverges from gateway/request_state and lacks runtime file-permission validation

- **Severity:** medium
- **Category:** security/key-management
- **Confidence:** high
- **Claim:** HintKeys strips env `KVS3_GATEWAY_HMAC_KEY` (`env.strip()`), while gateway._resolve_hmac_key and request_state._load_hmac_key use the raw env bytes; a key with leading/trailing whitespace signs with one byte string and verifies with another, making every signed hint bad_sig. Also HintKeys._poll_once does not check regular-file/0600/owner on reload and silently truncates >2 lines (`lines[:2]`), unlike SecretFile's checks and AV-12 invalid-content rules.
- **Evidence:** python/kvs3/hints.py:217-220 (strip env), hints.py:231-253 (no stat mode/owner/regular check; lines[:2]); gateway/plugin.py:25-31 (raw env.encode); request_state.py:34-37 (raw env.encode; file path strips); identity.py:152-155 (SecretFile enforces 0600/owner); design SE-04/AV-12 require credential checks before swap.
- **Impact:** Operators using env secrets with a trailing newline (common in generated env files/containers) get silent 100% hint rejection; rotations to a world-readable or symlink key file are accepted without validation; malformed >2-line key files are silently interpreted instead of rejected.
- **Recommended fix:** Normalize secrets consistently everywhere (either strip once and document, or reject whitespace; sign/verify must use identical bytes); enforce stat.S_ISREG/0600/owner checks and reject >2 non-empty lines in HintKeys like SecretFile; add tests for whitespace env and bad-permission/3-line files.
- **Verification:** Set KVS3_GATEWAY_HMAC_KEY='secret\n'; sign hmac key from plugin._resolve_hmac_key(None) and verify with HintKeys.current(): signatures differ. chmod 0644 a new key file and call HintKeys._poll_once(): current code still loads the new keys.

### R14-F14: Gateway server session affinity lookup is case-sensitive for X-Session-Id while classification is case-insensitive

- **Severity:** medium
- **Category:** gateway/API
- **Confidence:** high
- **Claim:** server.pick_upstream reads only headers.get('X-Session-Id') or headers.get('x-session-id'), so the common spelling 'X-Session-ID' (used by the plugin test itself) yields session_id None and routes by prompt hash; classify._session_header does a case-insensitive scan and marks the request class=session. HTTP header names are case-insensitive.
- **Evidence:** examples/gateway/server.py:88-96 (case-sensitive get); python/kvs3/gateway/classify.py:51-57 (lower() scan); test_gateway_tools.py:90 uses headers={'X-Session-ID': 'sess'} and expects class session.
- **Impact:** Clients sending mixed-case X-Session-ID get session classification but no session affinity: requests with the same session can hash to different upstream instances depending on prompt, defeating KV cache locality.
- **Recommended fix:** Reuse classify._session_header(headers) or perform a case-insensitive header scan in pick_upstream; add a test with X-Session-ID mixed case asserting same upstream for different prompts.
- **Verification:** Call pick_upstream(['u1','u2'], {'prompt':'a'}, {'X-Session-ID':'sess'}) and same with prompt 'b': current code may choose different instances; after fix both hash by session.

### R14-F15: Gateway GET /v1/models branch forwards without upstream Authorization or sanitized headers

- **Severity:** low
- **Category:** gateway/API
- **Confidence:** high
- **Claim:** The POST branch builds out_headers via sanitize_headers(headers, upstream_key) and sets Authorization Bearer upstream_key, but the GET branch calls session.get(target) with no headers at all, so --upstream-key authentication is never sent for /v1/models.
- **Evidence:** examples/gateway/server.py:119-126 (GET session.get(target) no headers) vs server.py:64-68,131-141 (POST sanitize_headers + Authorization).
- **Impact:** When vLLM upstream requires the configured gateway upstream key, authenticated clients' GET /v1/models returns 401/forbidden; inconsistent with the gateway cleaning/replacement contract.
- **Recommended fix:** Build sanitized headers (with upstream Authorization if configured, stripping client Authorization) for GET requests too; add a test with fake upstream asserting Authorization present and client headers stripped.
- **Verification:** Run example gateway with --upstream-key k and a stub upstream that requires Bearer k; GET /v1/models currently sends no Authorization and receives 401.

### R14-F16: SE-05/CS-05/EN-22/EN-14 tests are false-green and omit the integration paths where bugs live

- **Severity:** medium
- **Category:** test-quality
- **Confidence:** high
- **Claim:** Local gates do not exercise the real wire boundaries: obslog test monkeypatches kvs3._native with a fake module exposing log_event; weights verifier tests use FakeEngine lacking fp_request and only test legacy run(); SE-05 tests check golden signature/bind and direct ReplayTable but not replay through gateway/rewrite, expiry window, HintKeys polling thread or file permissions; there are no tests importing examples/gateway/server.py; metrics defs test only passes synthetic key=1 values to _fill_real_stats (no two-scrape delta or real engine_metric_descs shape).
- **Evidence:** tests/unit/test_r53_tools.py:202-219,259-266 (fake _native.log_event); tests/unit/test_r50_weights.py:149-230 and tests/support/fake_engine.py (no fp_request; legacy path); tests/unit/test_r51_tier.py:404-475 (golden/bind/direct ReplayTable/HintKeys manual _poll_once only); grep for examples.gateway tests returns none; tests/unit/test_metrics_defs.py:128-164 synthetic _fill_real_stats.
- **Impact:** CI is green while production paths for structured logging, fenced weights verification, gateway server auth/routing, hint replay protection, and metric deltas are broken or untested; handoff claims are not backed by executable evidence.
- **Recommended fix:** Add tests against the real built _native module (or a contract test asserting its exported symbols), a fake engine implementing fp_request/submit_weights_fp for _run_new, gateway server tests for auth/session/GET and replay-through-rewrite, stateful metric two-scrape tests, and HintKeys rotation/permission/UTF-8 tests; wire them into ci/test-manifest.
- **Verification:** Inspect ci/test-manifest/py-unit.txt: only helper tests listed for gateway/hints/weights; run pytest collection for tests/unit/test_gateway_tools.py etc and note no server tests; grep tests for fp_request/log_event fake patterns.

### R14-F17: identity helpers emit undefined metric secret_reload_failed_total (and omit AV-12 secret_generation)

- **Severity:** low
- **Category:** metrics/identity
- **Confidence:** high
- **Claim:** SecretFile.reload and TokenFile.reload increment 'secret_reload_failed_total' with a file label, but metrics.py defines no such MetricDef; if these helpers are used with a production metrics object, _fill_real_stats does defs[name] / assert and raises KeyError or AssertionError. Design AV-12 also specifies secret_generation{file}, which the Python mirror does not implement.
- **Evidence:** python/kvs3/identity.py:189 and 293; python/kvs3/metrics.py:34-166 (_METRIC_DEFS has no secret_reload_failed_total/secret_generation); metrics.py:280-282 and 329-330 lookup/assert; script scanning all Python metric names finds only secret_reload_failed_total undefined.
- **Impact:** Currently identity loaders are mainly tools/tests without metrics, so impact is latent; if wired into a tier metrics object, a reload failure or scrape path raises instead of recording, and the designed secret_generation gauge is unavailable for rotation verification.
- **Recommended fix:** Add MetricDef('secret_reload_failed_total','counter',('file',),...) (and prefer bounded labels or document high-cardinality file paths) and implement secret_generation{file} as designed, with tests ensuring all metric names emitted by Python exist in definitions.
- **Verification:** Run a metrics scrape after constructing SecretFile(bad_path, metrics=Metrics()) and calling reload(); or invoke _fill_real_stats(FakeStats(), Metrics(), {'secret_reload_failed_total:...'}) — currently name lookup fails.

### R14-F18: obslog filter_kv drops designed weights_verdict fields content and dir

- **Severity:** low
- **Category:** observability
- **Confidence:** high
- **Claim:** _EVENT_KV['weights_verdict'] only allows verdict/expected/actual/latency_ms, and _ALL_KV_ALLOWED does not include content or dir, so filter_kv('weights_verdict', {...content, dir}) drops those two fields even though EN-22 and weights._publish define them as weights_verdict fields.
- **Evidence:** python/kvs3/obslog.py:45 (event-specific set), obslog.py:54-64 (_ALL_KV_ALLOWED lacks content/dir), obslog.py:78-101 (filter); python/kvs3/weights.py:237-248 (publishes verdict/expected/actual/content/dir/latency_ms); design delivery.md EN-22 event field list includes content/dir.
- **Impact:** Structured weights_verdict logs lose the actual content digest and model directory needed to diagnose mismatches; current text logger avoids filter only because native bridge is dead, which is itself a bug.
- **Recommended fix:** Add 'content' and 'dir' to the weights_verdict allowed set (and ensure value length/control escaping is applied; dir is a path and should perhaps be redacted or truncated per design); add filter_kv test for all designed event fields.
- **Verification:** call obslog.filter_kv('weights_verdict', {'verdict':'mismatch','expected':'a','actual':'b','content':'c','dir':'/m','latency_ms':1}) -> current output lacks content/dir.

### R14-F19: Docs still document gateway_sig and kvs3.tenant metadata despite SE-05 requiring correction

- **Severity:** low
- **Category:** documentation-vs-code
- **Confidence:** high
- **Claim:** docs/config-reference.md still says kvs3.tenant writes metadata/tenant dimension and documents signature field as gateway_sig, and docs/migration-r3.md repeats gateway_sig; code uses `sig` (hints._REQUIRED_TYPES/sign_hint) and tenant is parsed into ReqState but never written to metadata/metrics.
- **Evidence:** docs/config-reference.md:446,455; docs/migration-r3.md:63; design tier-policy.md:1800 explicitly lists these as known documentation defects to correct; python/kvs3/hints.py:16-17,54-63 (sig field).
- **Impact:** Operators/tooling following config-reference will use a nonexistent gateway_sig field and assume tenant auditing/metadata that does not exist, causing misconfigured trust modes and false isolation expectations.
- **Recommended fix:** Update config-reference and migration-r3 to use `sig`, document v2 fields/rid/ts/nonce and key rotation, and state tenant is only used for hint validation/selection unless code adds metadata/audit support.
- **Verification:** grep -R 'gateway_sig\|写入 metadata/tenant' docs/ finds the stale lines; grep code for tenant usage shows ReqState.tenant only assigned in request_state.py:365 and never emitted.

### R14-F20: identity.parse_registration_error does not match actual kvcat 409 mismatch body format

- **Severity:** low
- **Category:** protocol/identity
- **Confidence:** high
- **Claim:** Python parse_registration_error maps 409 by substring-searching duplicate/descriptor/bucket/row_bytes/seg2_read and otherwise returns 'conflict'; actual kvcat register 409 responses are `{"status":"mismatch","fields":["ns_id"|"model_fp"|"ns_limit"|...]}` which contain none of those substrings, so Python returns 'conflict' whereas Rust register_field_reason maps ns_id/unknown fields to 'descriptor'. Tests pass only a fabricated `{"error":"duplicate_instance"}` body.
- **Evidence:** python/kvs3/identity.py:91-105; crates/kvs3-kvcat/src/state.rs:3160-3202 (RegisterResponse status='mismatch', fields); crates/kvs3-engine/src/lib.rs:2984-2993 (register_field_reason); tests/unit/test_r52_tier.py:141-144 (fake body).
- **Impact:** Python registration helpers/future tooling misclassify kvcat 409 reasons, producing wrong register_rejected_total labels and obscuring duplicate/descriptor failures; helper disagrees with the Rust engine that actually performs registration.
- **Recommended fix:** Parse the JSON body's `fields` array (and `status`) rather than substring matching, mirror register_field_reason's mapping (ns_id/unknown -> descriptor, ns_limit -> descriptor or its own reason, duplicate -> duplicate_instance), and add tests using real kvcat response shapes.
- **Verification:** Call identity.parse_registration_error(409, json.dumps({'status':'mismatch','fields':['ns_id']})) -> currently returns 'conflict'; after fix should match Rust reason 'descriptor' (or configured mapping).

### R14-F21: weights_version _read_acks exposes internal _begin.json as an instance acknowledgement

- **Severity:** low
- **Category:** weights/tooling
- **Confidence:** high
- **Claim:** _read_acks lists all non-dot entries in `<file>.ack`, but begin writes `_begin.json` into that same directory; the leading underscore is not filtered, so show reports `{"inst16":"_begin.json",...}` as an instance ack and begin/commit iterate it (harmless for nonce/boot matching only because its keys differ, but output is misleading).
- **Evidence:** python/kvs3/tools/weights_version.py:47-65 (_read_acks filters only startswith('.')), weights_version.py:103-105 (writes `<file>.ack/_begin.json`), weights_version.py:156-160 (show prints _read_acks).
- **Impact:** Operators see a bogus instance ack and may miscount/parse show output; subtle if a future tool counts records from _read_acks directly (e.g., begin/commit could count _begin-derived entries).
- **Recommended fix:** Store `_begin.json` outside the ack directory or filter names starting with '_' (or a fixed reserved name) in _read_acks; add a test asserting show lists only real instance acks.
- **Verification:** Run weights_version begin with one writer ack, then show --file ...; current output includes an ack with inst16 '_begin.json'.

## Rejected / uncertain
- Gateway per-tenant hmac_key vs engine single gateway_hmac_key_file/HintKeys: server.py stores per-tenant hmac_key, but engine verifies with one configured key. If multiple tenants use distinct keys, only one can verify; I did not report this as a separate finding because the design/docs appear to intend a single shared gateway HMAC key and the example has one tenant. Worth clarifying in deployment docs.
- ReplayTable concurrency: assumed scheduler-thread-only per design; vllm_tier stores one table per tier and no concurrent access was verified, so no lock issue reported.
- Request digest not recomputed against the request body anywhere: digest is signed but only informational in current code/design; not reported as a security finding.
- WeightsVerifier legacy mode allowed-unverifiable never retries when model dir appears later: design snippet uses the same _verdict-non-None timeout rule, so ambiguous; not reported.
- CS-05 Rust-side absence may also be covered by engine reviewers; reported here because it determines correctness of the Python weights verifier/tooling in my focus area and contradicts handoff claims.
- Docs/README placeholder secrets in tenants.example.toml are examples; not reported separately beyond validation/empty-key bug.
