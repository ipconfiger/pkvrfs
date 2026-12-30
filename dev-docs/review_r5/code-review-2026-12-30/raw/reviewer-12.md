# Reviewer R12 — Python vLLM tier core flow

**Overall:** The v2 admission/plan skeleton is mostly present, but the default v1 tentative path is broken, the v2 wait path has a stale-wait/lifecycle defect, VMain key/position handling is incomplete, and hint validation can raise on untrusted input. Cache invalidation for same-length position rewrites is stale. Several event/metrics/store-result mappings diverge from DP-01, and multiple tests are vacuous or do not cover the failing paths.

**Scope:** python/kvs3/{vllm_tier,request_state,policies,packed,hints}.py and their unit/contract tests at HEAD c207e92; design comparison against dev-docs/review_r5/design/tier-policy.md (DP-01/DP-09/DP-10/DP-16/DP-17/SE-05/EN-27), docs/handoff-r5.md, and tests/vllm_contract.

## Checks performed
- Read python/kvs3/vllm_tier.py (full), request_state.py (full), policies.py (full), packed.py (full), hints.py (full), compat.py, features.py, config.py relevant sections.
- Read tests/unit/test_vllm_tier.py, test_r51_tier.py, test_r52_tier.py, test_policies.py, test_request_state.py, test_packed_hints_security.py, test_segment_coalesce.py, test_w8_python.py, test_compat.py, tests/vllm_contract/*.
- Read design sections DP-01/DP-09/DP-10/DP-16/DP-17/SE-05/EN-27 in dev-docs/review_r5/design/tier-policy.md and docs/handoff-r5.md.
- Ran read-only Python snippets against current source with mock_vllm/FakeEngine to confirm: verify_hint TypeError/UnicodeEncodeError; v1 HIT->tentative MISS and RETRY->present HIT; v2 prefix HIT+tentative sets retry/wait_t0; decide(rows=0,min_load=0,throughput) returns Verdict(True,'eta'); sync_chain stale after same-length position replacement; on_request_keys unaligned key in chain vs filtered compat.prefix_keys; WritePolicy.plan duplicate keys [9,2,2].
- Inspected engine admission_probe/tentative_probe/run_from_raw, put.rs exists outcomes, and get.rs uncertain/release token paths; inspected engine residual prefetch API for DP-17 claim check.

## Findings

### R12-F1: Non-ASCII sig / lone-surrogate hint fields raise TypeError/UnicodeEncodeError instead of rejecting the hint

- **Severity:** high
- **Category:** security/robustness
- **Confidence:** high
- **Claim:** verify_hint() passes an unchecked Unicode sig str to hmac.compare_digest and encodes unchecked tenant strings, so a client-supplied hint with a non-ASCII sig or a JSON surrogate raises out of ReqState.parse/on_new_request instead of returning (False, bad_fields).
- **Evidence:** python/kvs3/hints.py:152-154 only checks non-empty/_has_control for sig (no ASCII/hex/64-length check); python/kvs3/hints.py:133-136 calls tenant.encode('utf-8') unguarded; python/kvs3/hints.py:182-188 calls hmac.compare_digest(sig, expected); python/kvs3/request_state.py:353-355 calls verify_hint with no try/except during on_new_request. Verified locally: verify_hint(dict(valid_sig, sig='é'*64), key) -> TypeError: comparing strings with non-ASCII characters is not supported; tenant='\ud800' -> UnicodeEncodeError. Default trust_client_hints='signed' (config.py:295).
- **Impact:** An unauthenticated request body with kv_transfer_params.kvs3 can force an unhandled exception on the scheduler request-creation path (or 500 in gateway callers), bypassing the intended reject-and-fallback-to-auto behavior.
- **Recommended fix:** Validate sig with an ASCII hex regex (64 hex chars) and validate/enforce UTF-8 encodability for tenant/nonce/digest/class (or catch UnicodeError/TypeError and return bad_fields); make verify_hint never raise for untrusted input. Add tests for non-ASCII sig and surrogate tenant/class/nonce.
- **Verification:** Run hints.verify_hint(dict(hints.sign_hint(base,b'k'), sig='é'*64), b'k') and tenant='\ud800'; both should return (False,'bad_fields') and not raise. Run tests/unit/test_request_state.py and tests/unit/test_packed_hints_security.py.

### R12-F2: Default v1 tentative path suppresses waiting after a HIT and allows HITs after RETRY

- **Severity:** high
- **Category:** correctness/protocol/DP-10
- **Confidence:** high
- **Claim:** _lookup_v1 sets st.v1_hit_or_retry=True on every HIT; _v1_tentative treats that flag as already-RETRY and returns None, which _lookup_v1 turns into MISS without calling _try_wait. Conversely, after a real RETRY from the first tentative key, subsequent present keys in the same step are not suppressed and return HIT.
- **Evidence:** python/kvs3/vllm_tier.py:735-738 sets st.v1_hit_or_retry=True on HIT; :667-672 returns None when st.v1_hit_or_retry; :741-746 converts None/_TENTATIVE_MISS to LookupResult.MISS before caching; :752-760 and :727-738 have no RETRY-suppression guard. Verified with FakeEngine: positions {k1:4,k2:8}, k1 present, k2 tentative -> lookup(k1)=HIT, lookup(k2)=MISS with tentative_calls=[]; k1 tentative(10ms ETA, prefill a=0.2) -> lookup(k1)=RETRY, lookup(k2 present)=HIT. Design DP-10 table requires previous rows HIT -> tentative key RETRY, and RETRY -> thereafter MISS. Default features.py sets read_exec='v1'/admission_bw='v1', so this is the default tier path. tests/vllm_contract/test_scan.py:114-121 (test_scan_a_retry_defers_after_hit) expects RETRY after HIT (prefix=None).
- **Impact:** With default features, requests whose prefix has any cold hit followed by a tentative key never evaluate bounded waiting and return MISS instead of RETRY; after a RETRY, keys beyond the tentative gap can still be reported HIT, violating V1/DP-10 scan semantics and causing extra/inconsistent HIT counts and scans.
- **Recommended fix:** Separate v1_retried from v1_hit (or track the first tentative result per step). Call _try_wait on the first tentative key even after earlier HITs in the step; once a RETRY has been returned, return MISS for every remaining lookup in that step without caching or FFI. Add unit tests for HIT->tentative and tentative->present sequences.
- **Verification:** Unit test with FakeEngine as in the local reproduction: k1 present/k2 tentative after same step; expect HIT then RETRY (or MISS per design table) and tentative_probe called once. Run contract test tests/vllm_contract/test_scan.py::test_scan_a_retry_defers_after_hit under v1.

### R12-F3: v2 waits after admitting a prefix and leaves wait_t0 stale when p.loads blocks _try_wait

- **Severity:** medium
- **Category:** concurrency/lifecycle/metrics/DP-10
- **Confidence:** high
- **Claim:** In _replan's v.ok branch, _try_wait is called after prefix [i,hi) is admitted; it sets p.wait_t0 and p.retry=hi and returns -1, so the request returns RETRY at the tentative boundary instead of DP-10's prefix HIT then MISS/re-evaluate after load completes. Later, when p.loads>0, _try_wait returns hi immediately without ending/clearing wait_t0, so elapsed load time accumulates into waited and can force timeout/wait_over on the next evaluation.
- **Evidence:** python/kvs3/vllm_tier.py:618-637: v.ok sets admit interval and calls _try_wait(st,p,i,hi,...) when flags&2 and run>0 and hi==i+run; :510-511 returns hi for p.loads without _end_wait; :541-548 sets p.wait_t0 and p.retry=hi; :486-492 computes waited from wait_t0. Verified v2 prefix hit (k1 present) + k2 tentative: first lookup returns HIT with plan.retry=1 and wait_t0 set; lookup(k2) returns RETRY. Design tier-policy DP-10 table: admitted prefix followed by tentative key -> prefix HIT, thereafter MISS, no wait; re-evaluate after load completes.
- **Impact:** Requests with an admitted prefix before a tentative key are marked RETRY and charged wait budget while the prefix load is in flight; if next scan happens after p.loads returns, wait_t0 is stale, tentative_wait_seconds is inflated, and wait_over/timeout can trigger prematurely, disabling later tentative waiting for that request.
- **Recommended fix:** Do not call _try_wait in the v.ok branch when hi>i (leave boundary tentative key MISS and re-evaluate on a later step); alternatively pause/resume wait and finalize/clear wait_t0 whenever _try_wait returns early due to p.loads. Add a test where prefix hit + tentative then prefix load completes, asserting no stale wait_t0/timeout and per-table behavior.
- **Verification:** Extend test_r51_tier DP10 test with k1 present/k2 tentative (v2), call lookup(k1) then submit_load(k1), advance steps/completion, and assert tentative_total result and wait_t0==0 until a real wait; inspect plan.retry/wait_t0.

### R12-F4: sync_chain/prefix_info cache misses same-length in-place position rewrites and uses id(ctx) on main

- **Severity:** high
- **Category:** data-integrity/cache/lifecycle
- **Confidence:** high
- **Claim:** ReqState.sync_chain returns early on chain_synced and unchanged len(positions), bypassing PrefixChain.sync's same-length last-key check/_rebuild. prefix_info's cache key (id(positions), len(positions)) likewise misses in-place same-length value replacement, and for contexts without _offload_key_positions uses ('ctx', id(ctx)), which is stale for reused ctx and always-invalidating for fresh main ReqContext objects.
- **Evidence:** python/kvs3/request_state.py:309-310 if self.chain_synced and cur_len == self.chain_seen_len: return self.chain; PrefixChain.sync same-length tail check at :140-150 and _rebuild at :177-215 (DP-16 says _rebuild handles hash recompute at same position); prefix_info cache at :263-275; design EN-27 explicitly says request state must not use id(ctx) on main. Verified: after syncing {k1:4,k2:8}, mutating ctx._offload_key_positions to {k1:4,k3:8} and calling st.sync_chain leaves chain.keys==[k1,k2], chain_synced=True, chain_seen_len=2.
- **Impact:** After preemption/block-hash recomputation or any same-length position rewrite, lookup/submit use stale chain keys, positions and parents; v2 index_of can miss new keys, v1 present_batch/admit can probe stale keys, and submit_get/_put can send wrong parent metadata. On main, id(ctx) also defeats the DP-16 cache per step.
- **Recommended fix:** Track a source revision/dict identity plus last-key/position or always run the cheap PrefixChain.sync tail check when positions may have changed; invalidate prefix_info on any position/key change (e.g., compare last item or version counter). For main use chain/req_id-based state with on_request_keys updates instead of id(ctx). Add DP16-3 tests through ReqState.sync_chain/prefix_info, not only PrefixChain directly.
- **Verification:** Reproduce with ReqState as above and then run lookup/submit_load for k3; assert chain keys/ordered/parents follow {k1,k3}. Add unit test replacing a last/middle value in the same positions dict without changing its length.

### R12-F5: on_request_keys appends unvalidated/unaligned VMain keys to PrefixChain, desynchronizing chain indices from prefix_info

- **Severity:** medium
- **Category:** compatibility/EN-27/data-integrity
- **Confidence:** high
- **Claim:** on_request_keys uses positions only for an aligned truncation check, then calls st.chain.extend(keys_l) on all keys; PrefixChain.extend ignores positions and accepts boundary/unaligned keys and non-contiguous order. compat.prefix_keys filters keys with pos%tpc!=0, so chain indices and ordered-prefix indices diverge; submit_load run path and submit_store fast path also assume pos=(idx+1)*tpc and parent=chain[idx-1].
- **Evidence:** python/kvs3/vllm_tier.py:786-813 (loop filters p%tpc only for truncation, ok = st.chain.extend(keys_l) at :807), python/kvs3/request_state.py:115-134 (extend ignores positions), python/kvs3/compat.py:76-93 (prefix_keys drops unaligned keys), python/kvs3/vllm_tier.py:865-874 and :1031-1035 (position/parent inferred from chain index). Verified with MainReqContext keys [k1] pos4 then on_request_keys([k1,k3],{k1:4,k3:6}): chain has 2 keys [k1,k3] and chain_synced=True while compat.prefix_keys(...,tpc=4) returns only [k1]; request_state.index_of returns chain index 1 for k3 and later aligned keys are offset. Also positions is only used when a dict (:792); a list or missing ctx getter skips truncation, and swallowed exceptions (:814-815) can leave a partially mutated chain with old chain_synced.
- **Impact:** On vLLM main, a partial-block/boundary key or non-contiguous key report shifts chain indices; v2 admission_probe is called with start >= prefix length (later keys miss) and run FFI submits wrong positions/parents; chain truncation on same-position changed keys can be skipped.
- **Recommended fix:** In on_request_keys validate each key position (p>0, p%tpc==0, expected (idx+1)*tpc), filter unaligned keys, and rebuild/truncate on gaps or changed keys using the positions sequence; pass positions to extend or implement a PrefixChain.extend_with_positions matching sync's rules. Handle dict and sequence forms, and on any exception clear chain_synced before returning. Add EN27-7 tests with unaligned/gapped/out-of-order keys and a list positions argument.
- **Verification:** Unit test using MainReqContext with positions {k1:4,k3:6,k2:8} and on_request_keys; assert chain.keys == [k1,k2] and index_of(k2)==1; then lookup(k2) under v2 returns HIT/proper probe start.

### R12-F6: VMain job.positions is never used; load/store/cut positions rely on ctx.get_offload_key_position

- **Severity:** medium
- **Category:** compatibility/API/EN-27
- **Confidence:** medium
- **Claim:** compat.VMain.job_position (which reads job.positions) is dead code; _submit_load, _submit_store fallback planning and _on_load_failed use ctx.get_offload_key_position, so main jobs carrying positions only on the job lose positions or default them to 0.
- **Evidence:** python/kvs3/compat.py:294-300 defines job_position(job, ctx, key) reading job.positions; grep shows no callers. python/kvs3/vllm_tier.py:832,838-848 uses ctx.get_offload_key_position for first_pos/positions; :1254,1264 uses ctx getter for cut/invalidating decided; policies.py:303-304 uses ctx getter in generic plan. Design EN-27 M2 says main jobs carry positions and on_request_keys pushes positions. A missing getter/None entry yields position 0 (and cut_pos=0 on failure).
- **Impact:** On main (or any ctx without the 0.35 private positions getter), load/store request positions and parents are wrong, and the first failed load sets cut=0, permanently disabling all later cold reads for that request.
- **Recommended fix:** Route position lookup through compat.API.job_position(job, ctx, k) with ctx fallback in submit_load/_submit_store/_on_load_failed; build prev/parent maps from job.positions/on_request_keys chain. Add a main-shaped TransferJob test where job.positions is the only source of positions.
- **Verification:** Create a MainReqContext-like ctx without get_offload_key_position and a job with positions={k1:64,k2:128}; submit_load and assert engine receives positions [64,128] and parent [b'',k1]; fail k1 and assert cut_pos==64 not 0.

### R12-F7: ReadPolicy treats rows==0 as admissible when min_load_tokens=0 in throughput mode

- **Severity:** medium
- **Category:** correctness/policy
- **Confidence:** high
- **Claim:** decide() only rejects L < min_load_tokens; with min_load_tokens=0 (allowed config, used by contract driver) and mode=throughput with positive ttft_budget_s, rows=0 returns Verdict(True,'eta'). _replan's v.ok branch then records admission/hit and first_hit_at for a missing key, takes the admit path before tentative/frontier handling, and returns MISS only because hi==i. ReadPolicy.admit has the same zero-row gap.
- **Evidence:** python/kvs3/policies.py:107-119 (if L < rp.min_load_tokens is false when both are 0; returns eta <= rp.ttft_budget_s); python/kvs3/vllm_tier.py:617-637 (v.ok uses decide result; records read_admission_total admit/hit, sets hit_c/hit_L; skips line 639 tentative branch when run==0); policies.py:154-171. docs/config-reference.md:142 allows min_load_tokens >=0; tests/vllm_contract/driver.py:119-128 sets mode=throughput,min_load_tokens=0. Verified ReadPolicy.decide(0,0,0,1e9,0.0) returns Verdict(ok=True, reason='eta').
- **Impact:** With min_load_tokens=0 and throughput mode (including contract-driver configs when v2 is enabled), cold missing rows and tentative-boundary rows are reported as admitted/hit in metrics and first_hit_at/cold_hit SLO, and the tentative branch (DP10 wait/frontier) is bypassed for run=0; best_rows discovery with total_rows<=0 can similarly mark disc_ok.
- **Recommended fix:** In ReadPolicy.decide return Verdict(False,'absent') immediately when rows==0 (before min_load check), and in admit reject n==0; guard _discover when total_rows==0. Add tests for min_load_tokens=0 with missing and tentative rows in throughput mode.
- **Verification:** pytest a case using make_cfg(..., read_policy={'mode':'throughput','min_load_tokens':0,...}) with admission_bw=v2 and a missing key; assert no read_admission admit/hit, no first_hit_at, and lookup_decisions_total hit not incremented.

### R12-F8: Stored KV events omit exists/skipped-but-present rows in the non-coalesced path

- **Severity:** medium
- **Category:** events/protocol/DP-01
- **Confidence:** high
- **Claim:** For a normal store completion, event keys are built as codes==FAIL_OK rather than c.ok. Engine exists/skipped rows have ok=true and failures=7, so those rows are excluded from stored events; the coalesced path uses c_ok and does emit them, making behavior inconsistent and violating D3 (events by ok flags; existing rows should emit).
- **Evidence:** python/kvs3/vllm_tier.py:1213-1221 (bad_now/ok from codes == FAIL_OK; ok passed to _record_store_result), :946-947 appends stored_event only for ok; coalesced parts path :1202-1210 uses c_ok[off:end]. Engine put.rs:1520-1525 and :1600-1607 set outcomes[i]=FAIL_SKIPPED; ok[i]=true for exists. Design tier-policy.md D3 (:134) requires exists ok=true/failures=7 and events by ok.
- **Impact:** With enable_kv_events=True, rows already present in the layer are missing from the event stream, so downstream cache-event consumers do not learn they are present; results differ depending on whether segment coalescing is enabled.
- **Recommended fix:** Build the event key list from c_ok (indexes where completion.ok is true), independently of failure codes; keep failures for success/result classification. Add a unit/contract test with ok=[True], failures=(7,), outcome='skipped' and enable_kv_events=True asserting one stored_event containing the key.
- **Verification:** Unit test with enable_kv_events=True, store completion ok=[True], failures=(7,), outcome='skipped'; assert take_events() returns one event with key.

### R12-F9: Coalesced store parts over-report transfer_bytes for exists/skipped ok rows

- **Severity:** medium
- **Category:** metrics/backpressure/data-integrity
- **Confidence:** high
- **Claim:** The store_parts branch computes transfer_bytes as len(part_ok)*row_bytes, where part_ok is derived from completion.ok. An exists row has ok=true/failures=7 but transfers 0 bytes, so coalesced stores report row_bytes for a zero-transfer skip to JobResult and bytes_total, and repeat whole-job latency.
- **Evidence:** python/kvs3/vllm_tier.py:1202-1210 passes len(part_ok) * self._cfg.row_bytes to _record_store_result; engine put.rs:1520-1525/1600-1607 marks exists ok=true failures=7 and put.rs:1909 notes exists/dedup keys transfer 0 bytes (bytes=written_count*row_bytes); _record_store_result :948-958 puts transfer_bytes into job_result and bytes_total/request_seconds. test_segment_coalesce.py:73-86 covers ok=[True,False,False] failures=(0,7,2), not ok=true+failures=7.
- **Impact:** When coalescing is enabled (segment_max_chunks>=2), exists/skipped rows are reported as transferred bytes to vLLM and bytes_total, contrary to DP-01-2 (successful skip with 0 bytes; zero-byte samples ignored by backpressure). Known RC-16 covers duplicated latency, but this byte over-count is a separate false-data path.
- **Recommended fix:** Compute per-part transfer bytes from rows actually written (e.g., codes==FAIL_OK/actual byte split) rather than ok flags, or report 0 per part for coalesced jobs as CS-08 specifies; add a coalesced test with an exists key (ok=true, failures=7) asserting transfer_bytes 0 and bytes_total unchanged.
- **Verification:** Extend tests/unit/test_segment_coalesce.py with a synthetic job completion ok=[True,True], failures=(0,7), bytes=row_bytes, outcome='partial'; assert the exists part JobResult.transfer_bytes==0 and bytes_total == row_bytes.

### R12-F10: WritePolicy.plan emits duplicate keys/slots for duplicate job keys; test hides it with a set assertion

- **Severity:** medium
- **Category:** write-admission/data-integrity/test-quality
- **Confidence:** high
- **Claim:** L4 dedup checks only present.get(key,False) and not keys already added to out/reserved, so duplicate keys in job.keys are appended to Plan.keys/chunk_ids/pos multiple times. The unit test intended to exercise duplicate job keys asserts only set(plan.keys), so it passes with duplicates.
- **Evidence:** python/kvs3/policies.py:331-362 (L4 if present.get(key, False) then append; reserved.add(key) is only used for parent presence at :344, never for key dedup); tests/unit/test_packed_hints_security.py:74-80 (job = make_job(1, [k2, extra, k2], ...); assert set(plan.keys) == {k2, extra}). Verified plan keys are [9,2,2] (len 3, chunk_ids [101,100,102], pos [0,8,8]) for job [k2,extra,k2] with present={k1}.
- **Impact:** If a TransferJob contains duplicate keys (multi-prompt/retry or malformed upstream job), the engine receives duplicate key/slot rows in one PUT job, risking duplicate claims/writes/bytes accounting and confusing completion mapping; tests cannot catch this.
- **Recommended fix:** In plan L4 also skip if key in reserved (or maintain an out_key set); keep required slot/chunk handling explicit. Change the test to assert exact list length/order and add a duplicate-key plan_fast/generic equivalence case.
- **Verification:** Unit test make_job([k2, extra, k2]) and assert len(plan.keys)==2; verify submit_put_typed rejects/handles duplicates if upstream can send them.

### R12-F11: lookup_decisions_total{decision='hit'} is suppressed by admission decision dedup

- **Severity:** low
- **Category:** metrics
- **Confidence:** medium
- **Claim:** _count_admission returns early when last_admit/last_reason are unchanged, before incrementing both read_admission_total and lookup_decisions_total hit. Design only specifies dedup for read_admission_total and says lookup_decisions_total hit accumulates admitted rows; multi-step admissions with the same reason (max_load_tokens splits, growing prefix after load) only record the first interval.
- **Evidence:** python/kvs3/vllm_tier.py:466-477: if p.last_admit == decision and p.last_reason == reason: return precedes if decision == 'admit': inc lookup_decisions_total ... max(1, rows); design tier-policy.md:1005. Also the inside-admitted-interval branch at vllm_tier.py:613-615 never calls _count_admission for rows returned HIT after a step.
- **Impact:** lookup hit metrics underreport cold-tier hits for requests admitted across multiple intervals (e.g., max_load_tokens=1024 with 8K prefix), skewing hit-rate/KPI monitoring.
- **Recommended fix:** Deduplicate only the read_admission_total increment; increment lookup_decisions_total hit by newly admitted rows whenever an admission happens (and decide/account for previously admitted rows if per-lookup hit counts are required). Add a test admitting the same request in two steps with the same reason and assert two hit increments.
- **Verification:** Unit test with max_load_tokens=8 and 3 keys, v2, min_load=4; admit first 2 then next rows in a later step; assert lookup_decisions_total hit total equals admitted rows across steps.

### R12-F12: PrefixChain.single_group never returns to True after clear/rebuild

- **Severity:** low
- **Category:** lifecycle/performance
- **Confidence:** medium
- **Claim:** PrefixChain sets single_group=False on any group mismatch, but __init__ is the only place setting it True; _clear() and successful _rebuild()/extend() never restore it. index_of and compat.VMain.sync_chain therefore stay in fallback/discover mode forever after a multi-group or transient mismatch.
- **Evidence:** python/kvs3/request_state.py:97 initializes True; :126-128 and :198-200 set False; _clear() :99-103 does not touch single_group; _rebuild success path :206-215 does not set True; consumers :289 (self.chain.single_group) and compat.py:291 returns st.chain.single_group.
- **Impact:** Requests that transition from multi-group/mismatch back to a single chain (or get cleared/repopulated) permanently lose chain fast-path/index_of and, on VMain, remain on the discover path.
- **Recommended fix:** Reset single_group=True in _clear() and when _rebuild successfully validates a single group; add a transition test multi-group -> single-group.
- **Verification:** PrefixChain test: sync({g0:4,g1:4}) False, then sync({g0:4}) and assert chain.single_group is True and index_of returns 0.

### R12-F13: DP-17 prefetch removal incomplete/claim mismatch and test is vacuous

- **Severity:** low
- **Category:** implementation-vs-design/test-quality
- **Confidence:** high
- **Claim:** handoff-r5.md claims DP-17 implemented, but Python still registers/docs prefetch_unsafe while the native engine still exposes PrefetchCache/submit_prefetch/clear_prefetch/prefetch_fail paths; test_w8_python check against submit_prefetch is or True and uses FakeEngine, so it can never fail.
- **Evidence:** docs/handoff-r5.md:11 claims DP-17 in Python/tier; python/kvs3/features.py:98 registers FeatureSpec('prefetch_unsafe',...), :180-188 only special-cases it as unknown on input; docs/config-reference.md:213 and ci/features.toml:29 still list it; crates/kvs3-engine/src/lib.rs:1053 PrefetchCache, :5648 submit_prefetch_batch, :6385 submit_prefetch, :6420 clear_prefetch, get.rs:140 prefetch_fail; tests/unit/test_w8_python.py:29 assert not hasattr(eng, 'submit_prefetch') or True is tautological and tests FakeEngine (via build_tier), not _native.Engine. Design DP-17 deletion list requires removing these and prefetch_unsafe.
- **Impact:** The claimed removal is not true: dead/unbounded prefetch cache and FFI paths remain in the shipped engine/registry/docs, and the test cannot detect their presence or future regressions.
- **Recommended fix:** Either complete the DP-17 deletion (engine prefetch cache/FFI and feature registry/docs/ci entry) or correct handoff/design status; make the test call the real native Engine and assert method/attribute absence without an or True escape.
- **Verification:** grep the listed symbols in crates/kvs3-engine/src and python/kvs3/features.py; run a real _native.Engine hasattr check in test_w8 after building native.

### R12-F14: Vacuous assertions and reduced coverage in tier unit tests

- **Severity:** low
- **Category:** test-quality/false-green
- **Confidence:** high
- **Claim:** Several focus tests contain assertions that can never fail or pass for the wrong reason, hiding the defects above: or True metric checks, lookup==HIT or hi==0 (passes on RETRY with hi=0), and frontier is not None or cut==1<<30 (default cut makes it true even if frontier never registered). DP16-4 random plan_fast test runs 500 iterations vs design 100,000 and lacks multi-group/frontier-missing cases; contract scan RETRY-after-HIT sequence has no matching unit test.
- **Evidence:** tests/unit/test_vllm_tier.py:243 and :344 assert (...) in tier._metrics.counters or True; tests/unit/test_r51_tier.py:198 assert tier.lookup(k1, ctx) == LookupResult.HIT or st.plan.hi == 0; :209 assert st.frontier_key is not None or st.plan.cut == 1 << 30; tests/unit/test_r51_tier.py:354-405 500 iteration loop; tests/vllm_contract/test_scan.py:114-121 expects RETRY after HIT; tests/unit/test_packed_hints_security.py:80 set-only assertion.
- **Impact:** Regressions in metrics, tentative wait/frontier semantics, duplicate-key handling and DP16 equivalence can pass unit tests green; contract expectations contradict current v1 behavior without a local failing unit test.
- **Recommended fix:** Replace tautologies with exact assertions (specific counter present, expected retry/hi and frontier index), add HIT->tentative and RETRY->present cases, assert exact plan key lists, and expand plan_fast random coverage to the design-stated scale/cases or align the design claim.
- **Verification:** Run the focused tests after replacing assertions; temporarily break the corresponding code paths and confirm tests fail.

## Rejected / uncertain
- _try_wait wait_cap==0 path returns hi+max(rows,1) (vllm_tier.py:518-519) while design pseudo-code returns hi; with rows=0 it skips one index. Reachability/semantics are ambiguous, so not reported as a defect.
- _lookup_v1 cut_pos bypass: after st.cut_pos is set, d=False still falls into the tentative branch (vllm_tier.py:706-710,741-746), and RETRY in the d-is-False branch resets st.cut_pos=None (752-760). Requires a key beyond a load-failure cut to become tentative; narrow but potentially real.
- packed.decode_offsets uses native-endian array('I') while offsets_bytes encodes little-endian (packed.py:19-29); no current callers use decode_offsets, so only a latent portability issue.
- HintKeys._poll_once emits key_reload_failed every second while the key file is empty/invalid (hints.py:241-250); minor metric spam, not a correctness issue.
- Gateway _resolve_hmac_key does not strip whitespace/newline from KVS3_GATEWAY_HMAC_KEY while HintKeys does (gateway/plugin.py:22-29 vs hints.py:217-220); possible signature mismatch if env secret has whitespace; gateway outside this lens.
- General submit_get_packed/submit_put_typed ValueError is not wrapped like run APIs (vllm_tier.py:884-893,1082-1088), leaving _jobs entries if raised; valid vLLM jobs should not trigger layout validation errors, so likelihood low.
- PrefixChain._rebuild skips duplicate keys across distinct positions (request_state.py:208-213), which can shift indices; vLLM hash chains normally prevent duplicate offload keys.
- Coalesced drain flush+cancel_queued (RC-74) remains; design assigns that to CS-08/P4, outside R5 P1-P3, so not counted as a new defect.
- Contract test test_scan_a_retry_defers_after_hit was not executed against real vLLM here (no vllm/pytest installed); its expectation is used only as corroboration for the code-level v1 behavior verified with FakeEngine.
