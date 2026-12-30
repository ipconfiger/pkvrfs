# Reviewer R05 — Engine observability, metrics, presence, logging

**Overall:** The current implementation has several real metric-correctness and lifecycle defects despite the R5 handoff claiming EN-14/EN-22 closure. Most importantly: engine cumulative counters are re-added to Prometheus on every scrape (and register_rejected_total is emitted twice), the EN-14 descriptor/frame contract is not implemented so Emitter is dead/broken, a concurrent namespace switch can leave old delta entries applied and clobber ctrl.seq, and EN-22 structured logging still performs synchronous rate-limited stderr writes with generic log_raw events and a non-functional Python native bridge. Monitoring and consistency tests are largely false-green (Kvs3ReadRetries can never evaluate; metrics tests only check name acceptance).

**Scope:** Engine observability: crates/kvs3-engine/src/metrics.rs, crates/kvs3-engine/src/lib.rs stats/metrics exposure, python/kvs3/metrics.py, python/kvs3/obslog.py, presence/cooldown state and delta/switch paths, structured logging/trace paths, EN-14/EN-22 design and EN-23 monitoring/test consistency at HEAD c207e92.

## Checks performed
- Read crates/kvs3-engine/src/metrics.rs, crates/kvs3-engine/src/lib.rs (stats_map 2227-2652, fail/log_event, apply_delta_batched/delta_loop, attempt_switch/spawn_switch_task, Engine::stats/log_event/submit_get_packed), python/kvs3/metrics.py, python/kvs3/vllm_tier.py, crates/kvs3-common/src/obs.rs, python/kvs3/obslog.py, python/kvs3/identity.py, python/kvs3/config.py, python/kvs3/request_state.py, crates/kvs3-engine/src/presence.rs
- Read design/claims: dev-docs/review_r5/design/tier-policy.md (EN-14), delivery.md (EN-22/EN-23), data-plane.md DP-15, R5_DEV_PLAN.md §3.8, docs/handoff-r5.md, docs/config-reference.md, docs/architecture.md, docs/ops-runbook.md, deploy/monitoring/slo.toml, alerts.yml, dashboards, ci/check_monitoring.py
- Imported the built native module: _native.engine_metric_descs() returned 9 2-tuples; hasattr(_native, 'log_event') is False while hasattr(_native.Engine, 'log_event') is True; obslog.install_logging() returned False
- Simulated _fill_real_stats over two flush cycles with cumulative engine values: config_errors_total=4 for engine value 2; register_rejected_total duplicate=24 for engine value 6; get_retries=14 for value 7
- Ran python3 ci/check_monitoring.py (prints ok, exit 0) despite missing metrics/dead alert expression
- Read tests/unit/test_metrics_defs.py, tests/unit/test_r51_tier.py, tests/unit/test_r53_tools.py, tests/contract/test_contract_mock.py; verified no tests/vllm_contract/expected_metrics.toml exists

## Findings

### R05-F1: Engine cumulative counters are re-emitted as fresh increments every get_stats scrape, overcounting Prometheus counters

- **Severity:** high
- **Category:** metrics-correctness
- **Confidence:** high
- **Claim:** stats_map returns cumulative engine counter values, but _fill_real_stats forwards every engine counter except verify_fail to increase_counter without differencing, so each 1 Hz get_stats flush adds the full cumulative value again.
- **Evidence:** crates/kvs3-engine/src/lib.rs:2483-2486 (config_error cumulative), 2554-2556 (verify_fail), 2557-2583 (still cumulative counters), 2619-2630 (publish_replayed_total, log_dropped_total cumulative), 2635-2644 (load/write/register cumulative); python/kvs3/vllm_tier.py:1391-1397 only computes a delta for verify_fail; python/kvs3/metrics.py:291-334 forwards load_outcome_total/write_rows_total/register_rejected_total/get_retries_total/config_error/numa_bind_failures and md.type==counter keys via increase_counter. Reproduction with two identical flushes of {config_error:2, log_dropped_total:3, load_outcome_total:ok:4, write_rows_total:written:5, get_retries_total:timeout:7} gave config_errors_total=4, log_dropped_total=6, load_outcome_total{ok}=8, write_rows_total{written}=10, get_retries_total{timeout}=14.
- **Impact:** Prometheus counters for engine error/retry/write/publish/log/panic/register events grow multiple times faster than actual events (rate() and increase() wrong); alerts such as Kvs3LogDropped, Kvs3ReadRetries and rollout gates can fire spuriously or stay red after one event; dashboards using load_outcome_total/write_rows_total are wrong.
- **Recommended fix:** Track the previous cumulative value per engine counter key in the tier (or implement the design's Rust frame + Emitter subtraction), and pass only deltas to increase_counter; reset baselines on engine generation change. Do the same for current per-label maps.
- **Verification:** Add a unit test calling _get_stats twice with an unchanged cumulative stats dict and asserting the second vLLM stats object contains zero deltas for every counter (except a real increase), and assert a single log_dropped_total event yields one increment rather than one per scrape.

### R05-F2: register_rejected_total is emitted and counted twice per reason

- **Severity:** medium
- **Category:** metrics-correctness
- **Confidence:** high
- **Claim:** stats_map inserts both register_rejected_total:<reason> and register_rejected:<reason>, and _fill_real_stats maps both prefixes to the same register_rejected_total{reason} counter, doubling the value on every scrape.
- **Evidence:** crates/kvs3-engine/src/lib.rs:2641-2644 inserts both keys with the same count; python/kvs3/metrics.py:299-309 handles both 'register_rejected_total:' and 'register_rejected:' prefixes by calling stats.increase_counter(PREFIX + 'register_rejected_total', ...). Reproduction with engine value 6 emitted counter value 24 across two flushes (6 * 2 aliases * 2 flushes).
- **Impact:** register_rejected_total{reason} is at least 2x the real rejection count even after fixing cumulative delta handling; rejection alerts/operations counts are misleading.
- **Recommended fix:** Remove the legacy register_rejected:<reason> key from stats_map (or the alias branch from _fill_real_stats) and assert in tests that one reason produces exactly one counter series/update.
- **Verification:** Feed a single register_rejected reason value into _fill_real_stats once and assert increase_counter is called once for register_rejected_total{reason=...} with that exact value.

### R05-F3: EN-14 metric descriptor/frame contract is not implemented; engine_metric_descs returns wrong shape and Emitter is dead/broken

- **Severity:** high
- **Category:** implementation-vs-design
- **Confidence:** high
- **Claim:** Rust engine_metric_descs returns only 9 (name, kind) two-tuples instead of the designed 4-tuple (name, kind, labels, help) full descriptor table, no Rust stats_frame/drain_samples/frame_loop exists, _engine_metric_defs silently discards every descriptor, and Emitter raises ValueError when constructed with the real native descriptors.
- **Evidence:** crates/kvs3-engine/src/lib.rs:6889-6904 returns Vec<(String, String)> with 9 entries (and labels e.g. prefault_blocks as counter while python/kvs3/metrics.py:66-69 defines it gauge); python/kvs3/metrics.py:216-236 unpacks 4 values and catches (TypeError, ValueError) with continue, so _engine_metric_defs() returns []; python/kvs3/metrics.py:483-504 Emitter.__init__ unpacks name, kind, labels, _help with no catch; `import kvs3._native; _native.engine_metric_descs()` confirmed 9 2-tuples and `dir(_native.Engine)` has only `stats` (no stats_frame), while Không design requires Engine::stats_frame/drain_samples and 4-tuples (dev-docs/review_r5/design/tier-policy.md:1220-1251, 1325-1346); python/kvs3/vllm_tier.py:1378-1390 only attempts Emitter when hasattr(eng,'stats_frame') and swallows construction exceptions.
- **Impact:** The EN-14 native frame path, descriptor-driven definition merging and object/control-plane latency samples are unreachable; Emitter default construction against the real native module throws ValueError (latent crash if a stats_frame engine is used); descriptor kind/name drift is not detected by any gate. Handoff claims EN-14 implemented (docs/handoff-r5.md:11).
- **Recommended fix:** Either implement the designed single-source DESCS/DESC + stats_frame/drain_samples/frame_loop/Ring and return complete 4-tuples from a module-level engine_metric_descs, or align Python/docs/tests to the actual stats() path and remove/repair Emitter. Add tests comparing engine_metric_descs arity/length to stats_frame and descriptor kinds to MetricDef.
- **Verification:** Run a test that calls _native.engine_metric_descs(), constructs Emitter with default descs against a stub engine exposing stats_frame, and asserts no exception; assert every descriptor name/kind exists in vllm_metric_definitions and matches the frame value index.

### R05-F4: Presence delta batching can be corrupted by concurrent namespace switch/snapshot and clobbers ctrl.seq

- **Severity:** high
- **Category:** concurrency/lifecycle
- **Confidence:** high
- **Claim:** apply_delta_batched releases the presence write lock between 256-entry chunks without checking applied sequence/namespace/generation, and delta_loop unconditionally sets ctrl.seq=d.seq after the batch without rechecking ns/generation, so an epoch switch or snapshot applied during the batch lets old-namespace delta entries be applied after reset and overwrites the new namespace seq.
- **Evidence:** crates/kvs3-engine/src/lib.rs:3938-3986 releases/reacquires presence.write() per add/remove chunk and per tentative replacement with no epoch/ns/applied check; delta_loop checks ns/generation only before apply at 4048-4054, calls apply_delta_batched at 4065, then sets ctrl.seq=d.seq at 4066-4071; attempt_switch resets presence and installs snapshot at 3399-3418; spawn_switch_task runs concurrently at 3446-3453 from heartbeat loop 4426-4453; engine runtime is multi-thread (5845-5849). Design DP-15 explicitly requires rechecking applied state after each re-lock and warns stale delta tails re-add removed keys (dev-docs/review_r5/design/data-plane.md:1708-1717).
- **Impact:** Under an epoch/namespace switch or snapshot reload while a large delta (>256 adds/removes) is being applied, the new namespace's presence can be polluted with old-namespace keys and ctrl.seq can regress/mismatch, causing wrong presence answers, duplicate/missed delta replay, and cross-namespace catalog state corruption.
- **Recommended fix:** Add the design's applied token (namespace id, generation, timeline, starting seq) and verify it under each presence write lock before applying a chunk; on mismatch discard remaining chunks. Recheck ns/generation and expected seq before updating ctrl.seq, ideally under the same synchronization as the presence commit; serialize snapshot/switch and delta application.
- **Verification:** Add a test with a delta of >256 entries that installs a newer snapshot or performs switch_epoch between chunks, asserting no old keys survive and ctrl.seq equals the new snapshot seq; add a loom/unit race test for delta vs switch.

### R05-F5: EN-22 logging still writes synchronously via eprintln under a global mutex, and log_dropped_total counts rate-limit suppression rather than queue/write drops

- **Severity:** high
- **Category:** observability/logging
- **Confidence:** high
- **Claim:** obs::log_event performs a global Mutex<HashMap> rate-limit update and synchronous eprintln! on the calling tokio/scheduler thread with no bounded queue or writer thread, while LOG_DROPPED_TOTAL is incremented for rate-limited repeats; the alert/runbook describe queue-full or output-failure drops.
- **Evidence:** crates/kvs3-common/src/obs.rs:77-102 global ratelimit().lock() and line 94 LOG_DROPPED_TOTAL.fetch_add on suppression; obs.rs:144 eprintln!('{line}') directly on caller; no writer thread/try_send/dropped queue exists in the file; docs/ops-runbook.md:291-293 says the alert means '日志队列满或输出失败' and to check a blocked stderr/journal pipe; deploy/monitoring/slo.toml:236 alert uses increase(log_dropped_total[5m]) > 0; design EN-22 requires bounded 1024-entry queue, dedicated writer thread and dropped counter for queue-full/write failure (dev-docs/review_r5/design/delivery.md:672-730).
- **Impact:** If stderr/journal is a full or slow pipe, the engine's tokio worker blocks in write(2), stalling I/O data plane (the exact RC-50 failure EN-22 was meant to remove); under error storms all threads serialize on the global mutex. Meanwhile ordinary repeated events increment log_dropped_total and trigger Kvs3LogDropped even though output is not blocked, while actual blocked writes are never counted/dropped.
- **Recommended fix:** Implement the designed bounded non-blocking queue + dedicated writer thread (or equivalent std::sync::mpsc try_send writer) and keep suppressed-event counts separate from dropped-line counts; update alert/runbook semantics and add EN22-2/EN22-4 style tests with a full pipe and burst traffic.
- **Verification:** Unit test 8 threads logging 100k events to an event/ep key asserts no caller blocks and dropped count only counts actual queue-full/write failures; integration test with stderr attached to a full pipe asserts throughput and non-zero drop metric.

### R05-F6: Legacy engine logs collapse to generic event 'log' with empty correlation fields; required engine events and req16/job_id/S3 request IDs are never emitted

- **Severity:** medium
- **Category:** observability/trace
- **Confidence:** high
- **Claim:** log_raw always emits event='log' with default LogCtx (empty req16/job_id/ep/status/s3_request_id), and engine call sites still use log_raw for dozens of paths; submit_get_packed accepts req16 but discards it and Python never passes it, so the EN-22 correlation chain and required event catalogue are absent.
- **Evidence:** crates/kvs3-common/src/obs.rs:168-171 log_raw builds LogCtx::default() and calls log_event('log','info',...); many engine call sites e.g. crates/kvs3-engine/src/lib.rs:1856-1858 record_config_error, get.rs:619-622 auth reload, and 58 grep matches of log_raw(format! ...; crates/kvs3-engine/src/lib.rs:6334-6348 submit_get_packed declares req16 but `let _ = req16;`; python/kvs3/vllm_tier.py:887-890 omits req16 when calling submit_get_packed; no Rust FailureNote/S3 request-id capture in crates/kvs3-engine/src (grep s3_request_id/request_id only finds empty logging fields); design EN-22 requires per-event names, req16/job_id/s3_request_id and events such as load_done/get_failed/store_failed/report_failed/s3_auth_rejected (dev-docs/review_r5/design/delivery.md:748-798).
- **Impact:** All raw engine messages share the rate-limit key ('log',''), so only one unrelated engine error line per second can appear (others are suppressed and counted as dropped); log lines lack vLLM request id, job id, endpoint/status and S3 request id, so kvs3 logs --req cannot trace a failed load to engine/S3; ops runbooks/event queries for documented events return nothing.
- **Recommended fix:** Replace log_raw call sites with event-specific log_event calls carrying LogCtx (req16, job_id, key16, endpoint, status, s3_request_id) per the EN-22 event table; pass and retain req16 in the Python->Rust submit path and failure note; add tests asserting required events and correlation fields appear.
- **Verification:** Inject a GET 500 and assert the emitted line has event=get_failed/load_done, req16 matching the request, job_id and s3_request_id; assert log_dropped_total does not increase for two different events in the same second.

### R05-F7: Python structured logging bridge is non-functional: _native.log_event is not a module function and Engine::log_event discards kv

- **Severity:** medium
- **Category:** observability/logging
- **Confidence:** high
- **Claim:** obslog._native_log_event and install_logging look for a module-level _native.log_event, but the extension only exposes Engine.log_event and log_event is not a module pyfunction, so install_logging() returns False and Python events never reach the native JSON/rate-limit path; the Engine method also ignores kv.
- **Evidence:** python/kvs3/obslog.py:141-153 does getattr(_native,'log_event',None) and calls fn(event, level, msg=..., req16=..., kv=...); obslog.py:214-229 returns False when missing; crates/kvs3-engine/src/lib.rs:6150-6162 defines log_event only as a #[pymethods] method on Engine (`let _ = kv;`) and no module-level log_event is registered in the #[pymodule] table (lib.rs:6916-6927); runtime check: module has log_event False, Engine has log_event True, install_logging() returned False; tests/unit/test_r53_tools.py:202-219,259-266 monkeypatch kvs3._native with a fake object exposing static log_event, masking the real API mismatch.
- **Impact:** Python tier events (engine_start, tier_layout, config_note, admission_deny, tentative_timeout, etc.) are not JSON-formatted/shared with the engine queue, lose their kv dict, and are not rate-limited by the native path; even if wired to Engine.log_event, kv fields are dropped. The monkeypatched test therefore falsely reports the bridge working.
- **Recommended fix:** Expose a module-level log_event pyfunction (or explicitly pass/route through the Engine instance) that accepts event/level/msg/req16/kv, serialize kv in obs.rs, and make install_logging/_native_log_event use the real API. Update the test to assert against the actual built native module or fail if log_event is absent.
- **Verification:** Import real kvs3._native and assert callable(function log_event); call install_logging() and verify a JSON line with event/kv/req16 is emitted; remove monkeypatch of fake Native and run test.

### R05-F8: R5.1/DP-15 metrics are missing or have mismatched labels: object_seconds, admit_bandwidth_bytes_per_s, read_permits and others are never emitted

- **Severity:** medium
- **Category:** implementation-vs-design
- **Confidence:** high
- **Claim:** Despite being defined/accepted in the metric table, object_seconds is never observed in the real path, admit_bandwidth_bytes_per_s and read_permits are never set (the engine emits differently named read_permits_in_use/read_permits_cwnd instead), and several design-mandated labels/names are absent (kind labels, control_lock_hot, publish_queue_len).
- **Evidence:** python/kvs3/metrics.py:37 object_seconds, 77 admit_bandwidth_bytes_per_s (no kind label), 78 read_permits (no labels/never set), 443-448 sample series only used by Emitter; grep over python/kvs3 and crates/kvs3-engine finds no observation/set for object_seconds, admit_bandwidth_bytes_per_s, or read_permits; python/kvs3/vllm_tier.py only observes request_seconds/queue_seconds/service_seconds for get/put (955-958,1196-1198); crates/kvs3-engine/src/lib.rs:2585-2586 emits read_permits_in_use/read_permits_cwnd; design requires admit_bandwidth_bytes_per_s{kind}, read_permits{kind}, object_seconds{op,phase} and DP-15 control_lock_hot/publish_queue_len (dev-docs/review_r5/R5_DEV_PLAN.md:575, dev-docs/review_r5/design/tier-policy.md:1268/1336, dev-docs/review_r5/design/data-plane.md:1706).
- **Impact:** Dashboards/acceptance checks expecting these series have no data; read_permits contract is split into non-standard names; object/control-plane latency cannot be measured; DP-15 lock/queue diagnostics are absent.
- **Recommended fix:** Emit object_seconds samples from GET/PUT execution (or finish the Ring/Emitter implementation), set admit_bandwidth_bytes_per_s{kind} from probe/grant/offer values, expose read_permits{kind=granted|in_use|cwnd} under the designed name (or update design/docs/tests), and add control_lock_hot/publish_queue_len if DP-15 remains claimed closed.
- **Verification:** Drive a real engine GET/PUT and a probe, then assert Prometheus series exist with the designed names/labels; add a test asserting every R5_DEV_PLAN tier metric has at least one emission path and label set matching its definition.

### R05-F9: Monitoring alert Kvs3ReadRetries can never evaluate because requests_total{op="get",result="ok"} is never emitted and label sets do not match

- **Severity:** medium
- **Category:** monitoring-false-green
- **Confidence:** high
- **Claim:** requests_total is only emitted for parse-invalid requests, never for op=get/result=ok, and the alert compares get_retries_total (reason label) to requests_total{op,result} without matching labels, so the Kvs3ReadRetries expression returns no series and can never fire; check_monitoring only validates the name exists in definitions.
- **Evidence:** deploy/monitoring/slo.toml:180 (expression), generated alerts.yml:266; python/kvs3/request_state.py:368 only metrics.inc('requests_total', {'op':'parse','result':'invalid'}); grep shows no other requests_total emission; python/kvs3/metrics.py:60 defines get_retries_total with label ('reason',) and 35 requests_total with ('op','result'); ci/check_monitoring.py:25-32 collects names from all MetricDefs so the undefined series name still passes; ci/check_monitoring.py exits 0.
- **Impact:** The P2 read-retry alert is permanently silent (false green) even if GET retries explode; rollout gates/runbook rely on it. Similarly the monitoring checker cannot catch metrics that are defined but never emitted.
- **Recommended fix:** Instrument requests_total{op,result} for GET/control operations as designed (or change the alert to a valid denominator such as sum(rate(requests_total{op="get"}[5m])) using emitted labels with vector matching via sum/rate), and add promtool tests that exercise the rule with sample series and a CI check for emission paths.
- **Verification:** Run promtool test rules with a synthetic get_retries series and emitted requests_total{op=get,result=ok} and assert Kvs3ReadRetries fires only when intended; verify alert expression on a real scrape contains both vectors.

### R05-F10: log_event truncation can emit invalid JSON and can panic on a non-UTF-8 char boundary

- **Severity:** low
- **Category:** logging-correctness
- **Confidence:** medium
- **Claim:** obs::log_event builds an arbitrary-size JSON line from up to 256-char msg and 12 kv entries, then if line.len()>3072 calls String::truncate(3072) and appends '}', which cuts JSON strings/objects and can panic when byte 3072 falls inside a multibyte UTF-8 character.
- **Evidence:** crates/kvs3-common/src/obs.rs:107-143 builds line with esc(msg,256) and up to 12 kv pairs (each value esc(v,64), key esc(k,32)), then 138-142 truncates at byte 3072 and pushes '}'; esc preserves non-ASCII characters (>0x20), and Rust String::truncate requires a char boundary. Design EN22-6 requires legal JSON <=3072 bytes with msg truncated rather than whole-line truncation (dev-docs/review_r5/design/delivery.md:720-746 and test table EN22-6).
- **Impact:** With long populated fields, logs become malformed JSON and downstream JSON parsers/log collectors drop or misparse them; a multi-byte boundary can panic inside the logging path (potentially turning a log call into a process panic).
- **Recommended fix:** Encode with a bounded JSON serializer or truncate individual string fields to a precomputed budget on char boundaries before assembling; never truncate the final serialized JSON, and assert len<=3072 and json.loads succeeds in tests.
- **Verification:** Unit test with 12 max-length kv fields and 256-char msg containing multibyte/control/quote characters: assert output length <=3072, valid JSON, and no panic; include a UTF-8 boundary case crossing byte 3072.

### R05-F11: engine_failed event fields are passed in the wrong argument order

- **Severity:** low
- **Category:** logging-correctness
- **Confidence:** high
- **Claim:** EngineInner::fail calls logging::log_event with reason as msg and the actual panic/error message as status because logging::log_event takes (event, level, msg, req16, key16, ep, status), so engine_failed logs mislabel fields and truncate the real message to 32 chars.
- **Evidence:** crates/kvs3-engine/src/lib.rs:1268-1272: fail(reason, msg) calls logging::log_event('engine_failed','error', reason, '', '', '', msg); crates/kvs3-engine/src/logging.rs:6-15 defines parameter 3 as msg and parameter 7 as status; crates/kvs3-common/src/obs.rs:109-125 writes status with esc(status,32) and msg with esc(msg,256); callers pass what=panic component and msg=panic text at lib.rs:5384,5403 and reason='loop_give_up', name at 3545.
- **Impact:** Failure diagnostics lose the panic text after 32 chars and put it under status; msg contains only the component name, degrading crash triage and contradicting the structured schema.
- **Recommended fix:** Call logging::log_event('engine_failed','error', msg, '', '', '', reason) or add a typed event with explicit reason/component kv fields; include the message in msg and reason in a dedicated field.
- **Verification:** Trigger Engine::guard panic or unit-call fail and parse the emitted JSON; assert msg contains the panic text and status/reason fields match expected schema.

### R05-F12: Metric-registry consistency tests are false-green and miss the actual metric defects

- **Severity:** medium
- **Category:** test-quality
- **Confidence:** high
- **Claim:** The consistency test only feeds every stats_map key with value 1.0 into _fill_real_stats and asserts at least one call, without checking metric names/labels, duplicate emission, cumulative delta semantics, or emission reachability; contract metrics tests assert every definition appears in render_prometheus, which always prints zero lines, and the designed expected_metrics.toml is absent.
- **Evidence:** tests/unit/test_metrics_defs.py:128-164 builds {k:1.0 for k in keys} and only asserts stats.calls; it does not simulate two flushes or unique (metric,label) targets; tests/unit/test_r51_tier.py:231-287 tests Emitter with synthetic explicit descs and fake stats_frame, not native engine_metric_descs/stats_frame; tests/contract/test_contract_mock.py:242-252 asserts each full_name is present in render_prometheus output, and python/kvs3/metrics.py:424-437 emits '# TYPE' and '0' lines for every definition regardless of emission; design requires tests/vllm_contract/expected_metrics.toml and EN14-1/2/3/5 contract checks (dev-docs/review_r5/design/tier-policy.md:1331-1365), and find shows the file does not exist.
- **Impact:** The gate stays green while cumulative counters overcount, register_rejected double-counts, engine descriptors are incompatible, and several metrics are never emitted; regressions in observability are not caught before release.
- **Recommended fix:** Add tests that (a) call _get_stats twice and assert exact counter deltas/one update per series, (b) assert unique stats_map key->metric+label mappings, (c) construct native engine_metric_descs and compare to MetricDef/frame, (d) verify metrics are actually emitted via real stats paths, and (e) add expected_metrics.toml contract checks as designed.
- **Verification:** Temporarily assert duplicate register_rejected increments and two-flush cumulative values fail in the new tests; run real native descriptor/frame equivalence test and promtool-based monitoring tests.

### R05-F13: features.log_level is documented and registered but never read by engine or Python logging

- **Severity:** low
- **Category:** config-observability
- **Confidence:** high
- **Claim:** features.log_level is defined in the feature registry and documented as consumer 'both', but no Rust engine, kvcat, or Python logger code reads it; Obs/log_event has no min_level and install_logging has no level filtering.
- **Evidence:** python/kvs3/features.py:117 registers FeatureSpec('log_level',...); docs/config-reference.md:232 documents it; grep over crates/kvs3-engine/src, crates/kvs3-kvcat/src and python/kvs3 finds no log_level consumer; crates/kvs3-common/src/obs.rs has no min_level field (design requires min_level at delivery.md:686-711).
- **Impact:** Operators cannot reduce/increase log verbosity via the documented configuration key; setting log_level has no effect.
- **Recommended fix:** Wire log_level into the native logger min_level and Python handler construction (with the design default info and clamping), or remove the feature key/docs if not supported; add a test changing the value and observing filtering behavior.
- **Verification:** Configure log_level='error', emit an info event/log, assert it is suppressed while error is emitted in both Rust and Python paths.

### R05-F14: identity.py emits an unregistered secret_reload_failed_total metric that is silently swallowed and would use an unbounded file label

- **Severity:** low
- **Category:** metrics-correctness
- **Confidence:** high
- **Claim:** The HMAC/gateway secret loaders call metrics.inc('secret_reload_failed_total', {'file': absolute_path}) but that name is not defined in _METRIC_DEFS; the exception is swallowed by try/except, so the event is never exported (and if registered, the file label would create unbounded cardinality per path).
- **Evidence:** python/kvs3/identity.py:184-191 and 288-295 call self.metrics.inc('secret_reload_failed_total', {'file': str(path)}) inside try/except Exception; python/kvs3/metrics.py `_METRIC_DEFS` contains no secret_reload_failed_total; python/kvs3/metrics.py:280-282 looks up defs[name] and would KeyError if the exception wrapper were removed.
- **Impact:** Identity/secret reload failures have no metric; the bug is hidden by the broad exception catch, and an unbounded file label would violate label-cardinality discipline if naively registered.
- **Recommended fix:** Register a bounded metric (or reuse an existing config/secret error counter with a fixed reason label), remove the per-path label, and assert all Python metric names exist in _METRIC_DEFS in tests.
- **Verification:** Force a secret reload failure in a test and assert the documented metric increments; scan all metrics.inc/set_gauge/observe names against _METRIC_DEFS.

### R05-F15: Docs still claim removed prefetch metrics are exported as gauges and prefetch_window is supported

- **Severity:** low
- **Category:** docs-claims
- **Confidence:** high
- **Claim:** docs/config-reference.md documents prefetch_window as valid and says prefetch_requests/prefetch_hits/prefetch_drops are exported as Python gauges, and docs/architecture.md says they are exported, while TierConfig rejects nonzero prefetch_window and _METRIC_DEFS no longer defines those metrics (and _fill_real_stats explicitly skips them).
- **Evidence:** docs/config-reference.md:150-152, docs/architecture.md:73-75; python/kvs3/config.py:522-527 raises ConfigError for prefetch_window != 0; python/kvs3/metrics.py has no prefetch_requests/hits/drops definitions (tests/unit/test_metrics_defs.py:31-36 asserts they are absent); python/kvs3/metrics.py:325-327 skips those engine_stats keys in _fill_real_stats; crates/kvs3-engine/src/lib.rs:2394-2404 still emits raw prefetch keys in stats_map but they never reach vLLM metrics.
- **Impact:** Operators following config-reference configure an unsupported feature and expect nonexistent Prometheus series; this is a documentation/contract mismatch with an already completed removal (DP-17/R5.1).
- **Recommended fix:** Update config-reference and architecture to mark prefetch removed and list no prefetch metrics (or remove stale raw stats_map keys), and ensure docs/EN-25 describe output matches the actual metric/feature registry.
- **Verification:** Compare docs/config-reference metric/feature tables and docs/architecture claims against _METRIC_DEFS and TierConfig.parse tests; add a docs parity check if desired.

## Rejected / uncertain
- Absent/corrupt report buffers silently drop entries when REPORT_BUF_CAP is full (crates/kvs3-engine/src/lib.rs:1893-1898, 1906-1911) and requeue overflow drops them without metric (4640-4651); docs only promise counting drops for access reports, so I did not classify this as a confirmed bug, but it is a possible missing report-loss signal.
- presence_hold_us_max is only updated in apply_delta_batched (crates/kvs3-engine/src/lib.rs:3950-3985), not other presence write-lock sites (e.g. put.rs:91, lib.rs:3406,3694,4945); whether the design's 'presence write-lock hold' means all presence writers or only delta batching is unclear.
- Emitter.collect parses the frame generation but discards it (python/kvs3/metrics.py:515-525), so a counter reset after engine restart with new > old would emit a cross-restart delta; design includes generation in the frame but does not state exact rollback semantics, so this is flagged as uncertain rather than reported.
- No real vLLM 0.35 / real RustFS runtime scrape was run in this environment (pytest is not installed in the active Python 3.15 interpreter); counter-to-Prometheus behavior was validated from the vLLM-shaped stats API and design contract plus direct Python simulation.
- Other monitoring gaps (kvcat pending metrics exported not yet, e.g. kvs3_kvcat_log_dropped_total) are explicitly tracked in deploy/monitoring/pending-metrics.toml and not counted as new implementation bugs here.
