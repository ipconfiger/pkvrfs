# Reviewer R04 — Engine FFI/lifecycle/concurrency and kvs3-sync

**Overall:** The kvs3-sync state machines (JobState, PermitGate, PublishQueue, SlotLease) look logically sound for their covered unit cases, but the engine lifecycle/FFI/concurrency layer has several high-impact defects and design gaps: an unsynchronized readiness-bitmap race, lock poison never entering FAILED, default v1 submit/dispatcher paths ignoring FAILED/closed/drained state, a GIL/lifecycle deadlock and start/close race, missing Engine Drop, broken start-failure rollback leaking the prefault thread, incomplete FAILED state handling, in-flight publish batch loss, unguarded FFI surface, and missing required loom/AV-06 tests. The handoff claim that poison-safe locks/lifecycle and AV-06 are complete is contradicted by current code and tests.

**Scope:** Engine FFI/lifecycle/concurrency and kvs3-sync: crates/kvs3-engine/src/lib.rs, read_exec.rs, slots.rs, numa.rs, get.rs/put.rs lifecycle and slot paths, crates/kvs3-sync/src/*.rs, crates/kvs3-common/src/supervise.rs; related engine tests, Python engine/weights callers, CI workflow/manifest and R5 design docs.

## Checks performed
- Read crates/kvs3-engine/src/lib.rs in full (lifecycle/start/close/drain/fence/switch, FFI pymethods, readiness bitmap, loops, stats)
- Read crates/kvs3-engine/src/read_exec.rs, slots.rs, numa.rs, frontier.rs, and relevant get.rs/put.rs paths
- Read crates/kvs3-sync/src/{lib,lock,shim,gate,job_state,publish,slot_lease}.rs and its tests
- Read crates/kvs3-common/src/supervise.rs
- Read crates/kvs3-engine/src/tests/read_exec.rs, tests/mod.rs relevant cases, tests/engine/test_engine.py, python/kvs3/{vllm_tier,weights,tools/weights_version}.py
- Checked .github/workflows/nightly-robust.yml, ci/test-manifest/rust-test.txt, git log/show 0c7f031
- Cross-checked dev-docs/review_r5/design/{data-plane,fleet,tier-policy,verification}.md and R5_DEV_PLAN/R5_ISSUES
- No repository files were modified and no build/test commands were run

## Findings

### R04-F1: Readiness bitmap race in set_block_bit and direct block-bit writers bypass hot bits

- **Severity:** high
- **Category:** concurrency/readiness
- **Confidence:** high
- **Claim:** With features.hot_ready=true, concurrent set_block_bit calls can leave block!=0 while HOT_MISS_ONLY is cleared (or vice versa), and handle_register_ok/409/S3-fallback mutate block/write_block directly without updating hot bits, so readiness can be stale/incorrect.
- **Evidence:** crates/kvs3-engine/src/lib.rs:1564-1580 does fetch_or/fetch_and on self.block, computes new from the fetched old value, then separately fetch_or/fetch_and HOT_MISS_ONLY. Interleaving A(clear X: block=X -> 0, new=0), B(set Y: block=0 -> Y, new=Y), B hot|=MISS, A hot&=!MISS leaves block=Y but hot reports readable. Direct writers: lib.rs:2997-3000 (block.fetch_and in handle_register_ok), 3047 (block.fetch_or in handle_register_409), 3015-3028 (write_block fetch_or/and without HOT_WRITE_BLOCKED), 3134-3136,3152-3156 (S3 descriptor fallback block fetch_and). Design explicitly warns about this exact interleaving: dev-docs/review_r5/design/data-plane.md:1638-1643. Tests only do single-threaded toggles with refresh_hot: crates/kvs3-engine/src/tests/read_exec.rs:867-946.
- **Impact:** With hot_ready=true, is_read_ready/is_write_ready and admission_probe can report ready while a block reason is set (e.g. fingerprint/weights mismatch, fenced, descriptor rejection), causing reads/writes across blocked state; cleared refresh can leave engine stuck MISS-only until the 1s timer loop (or 20ms ticker when live jobs exist).
- **Recommended fix:** Serialize block+hot updates under a dedicated small lock (or update under a single authoritative lock as design specifies) and route all block/write_block writers (including register paths and temp-bucket handling) through set_block_bit; update/clear HOT_MISS_ONLY/HOT_WRITE_BLOCKED atomically. Add the missing loom model DP15-L2 including the no-lock negative variant.
- **Verification:** Add a loom/TSan test concurrently clearing one block bit and setting another with hot_ready=true, asserting !is_read_ready whenever block!=0; add a hot_ready=true test for handle_register_ok/409 clearing/setting block and write_block without refresh_hot.

### R04-F2: Poisoned locks never enter FAILED and the AV-06 test asserts the opposite

- **Severity:** high
- **Category:** failure-handling
- **Confidence:** high
- **Claim:** All engine lock poison sites call kvs3_sync::lock::note_poison() and continue with the inner value, but no path calls EngineInner::fail()/sets EXEC_FAILED on poison; the test suite explicitly expects read_ready to remain true after poisoning control.
- **Evidence:** crates/kvs3-sync/src/lock.rs:14-27 (note_poison only increments POISONED_TOTAL), 38-40/80-98; engine raw sites e.g. crates/kvs3-engine/src/lib.rs:1284-1287,1483-1486,2135-2138. EngineInner::fail is called only from Engine::guard/guard_checked (lib.rs:5384,5403) and supervise give_up; poison recovery never calls it. Test crates/kvs3-engine/src/tests/read_exec.rs:832-841 poisons control then asserts assert!(engine2.read_ready()) at line 839. Design: dev-docs/review_r5/design/data-plane.md:1391-1393 says poison must increment poisoned_total and enter FAILED (data may be inconsistent, stop serving).
- **Impact:** A panic while holding a mutex can leave multi-step state (control/queue/presence/budget) half-updated; the engine continues serving reads/writes instead of degrading to MISS-only, violating AV-06/KPI-47 and potentially returning corrupt state. The test codifies the wrong behavior (false green).
- **Recommended fix:** Have poison recovery mark the engine FAILED (e.g. set EXEC_FAILED, ready=false, log engine_failed, refresh hot) or replace raw locks with a poison type that invokes fail; include get_mut/into_inner poison counting consistently. Update av06_ffi_guard_catches_panic_and_poisoned_locks_recover to assert !read_ready and EXEC_FAILED after poisoning, and add AV06-E1 style tests across FFI entries.
- **Verification:** Poison control (and queue/budget) then call read_ready/write_ready/submit_get; assert EXEC_FAILED set, ready=false, no Python exception, and impossible/unreferenced behavior returns MISS/LOCAL completion.

### R04-F3: Default v1 submit paths ignore closed/draining/FAILED; FAILED reads execute, post-close submits hang, and FAILED code is wrong

- **Severity:** high
- **Category:** lifecycle/FFI-contract
- **Confidence:** high
- **Claim:** The legacy (default read_exec=v1) enqueue_get and submit_put_items paths never check closed, draining, or EXEC_FAILED, and dispatcher_loop only gates reads on read_breaker_closed, so jobs submitted after FFI panic still execute, jobs submitted after close/drain are stranded in the queue without a completion, and v2 FAILED submissions return FAIL_CANCELLED (4) instead of the AV-06 required FAIL_LOCAL (5).
- **Evidence:** crates/kvs3-engine/src/lib.rs:5483-5520 (enqueue_get v1 pushes q.reads with no closed/drain/EXEC check), 5536-5638 (submit_put_items queues puts with no closed/drain/EXEC check), 5147-5196 (dispatcher checks closed/draining/breaker only), get.rs:315-322/1335-1340/1697-1735 and 1682-1693 (v1 run_get_job checks closed/draining/breaker but not EXEC_FAILED), read_exec.rs:689-692 (EXEC_FAILED mapped to FAIL_CANCELLED). Design AV-06 table: dev-docs/review_r5/design/data-plane.md:1384 requires submit_get*/submit_put* in FAILED to return normally with one completion (read all 5, write all 7) and not enter the executor. Also drain(cancel_queued=false) wait loop (lib.rs:6650-6670) checks only active_jobs/exec.active, not q.reads/q.puts, while dispatcher is blocked from dispatching during draining (5153-5159), so queued legacy jobs are not drained and run after drain returns and clears draining.
- **Impact:** After an FFI panic/FAILED, default v1 reads still write vLLM slots and can succeed instead of failing; after close or drain, a submit call returns Ok with no completion, so vLLM waits until timeout; write jobs submitted after close leave pending-write marks and have no completion; v1 vs v2 behavior differs from the documented contract.
- **Recommended fix:** Add a single admission check at the top of enqueue_get/submit_put_items for closed/draining/EXEC bits that immediately pushes exactly one completion with the contract codes (and does not touch budget/presence/queue). Make dispatcher and v1 run_get_job honor EXEC_FAILED/readiness, and include queued jobs in drain waiting or cancel/fail them per cancel_queued. Map EXEC_FAILED to FAIL_LOCAL for reads per AV-06.
- **Verification:** Set EXEC_FAILED via Engine::guard panic, then submit v1 and v2 GET/PUT and assert one completion with codes 5/7 and no slot writes; call close/drain then submit and assert an immediate completion; test drain(false) with a partially queued v1 batch.

### R04-F4: start/close lifecycle lock is held across py.allow_threads and acquired while holding the GIL: deadlock and start/close race

- **Severity:** high
- **Category:** concurrency/lifecycle
- **Confidence:** high
- **Claim:** Engine::start acquires self.lifecycle while holding the Python GIL and then releases the GIL in py.allow_threads; Engine::close likewise acquires lifecycle before allow_threads, so a concurrent start/close blocks on the mutex while holding the GIL while the first thread needs the GIL to return from allow_threads (deadlock). Separately, start's closed check occurs before the lifecycle lock, allowing close to complete between check and lock, after which start creates a runtime on a closed engine; subsequent close returns early at closed.swap(true) without shutting it down. Duplicate start with a different region also returns Ok instead of a conflict error.
- **Evidence:** crates/kvs3-engine/src/lib.rs:5819 (closed check), 5833-5837 (lifecycle.lock then py.allow_threads), 5951-5955 (runtime store/started after allow_threads); 6757-6762 (close lifecycle lock before allow_threads), 6763-6765 (closed.swap early return). `start` also returns Ok at 5838-5840 whenever inner.started is true without comparing region_addr/rows/region_len. Design AV06-E4 and lifecycle state machine: dev-docs/review_r5/design/data-plane.md:1432-1450 require atomic Created->Starting->Started state machine and concurrent start/close stress without duplicate init/leaks.
- **Impact:** Two Python threads calling start/close (or start/start) can hard-deadlock; a close racing start can be ignored, leaking the runtime/threads and returning Ok from start on a closed engine; different-region duplicate start is silently accepted and leaves two region contracts inconsistent.
- **Recommended fix:** Use an explicit lifecycle state machine under a mutex: acquire the state lock inside py.allow_threads (or release GIL before blocking), revalidate closed/started under the lock, reject region conflicts with ValueError, and make close transition through Closing/Closed once with idempotent-but-complete cleanup. Add the 10^4 concurrent start/close stress test (AV06-E4).
- **Verification:** Run a Python multi-thread test alternating start and close with a slow startup (network timeout) and assert no hang and runtime/thread/fd counts stable; call start twice with different region_len and assert ValueError.

### R04-F5: Engine has no Drop implementation: prefault thread and RDMA/slot lifetime are unbounded on direct destruction

- **Severity:** high
- **Category:** resource/lifecycle
- **Confidence:** high
- **Claim:** There is no impl Drop for Engine; dropping a live Engine without calling close detaches the prefault std::thread and drops the tokio Runtime without the bounded shutdown/RDMA-isolation handling the design requires, while prefault holds an Arc<SlotRegion> with a raw vLLM pointer.
- **Evidence:** crates/kvs3-engine/src/lib.rs:5364-5370 defines Engine { inner, runtime, lifecycle } with no Drop impl (only CompletionDebt at 597 and RowLease/guards elsewhere have Drop). prefault_handle is stored at lib.rs:1254 and spawned at 5917-5929; only close sets prefault_stop and joins it (lib.rs:6842-6853). crates/kvs3-engine/src/slots.rs:356-370 spawn_prefault runs r.prefault on the raw pointer; SlotRegion holds base: *mut u8 (slots.rs:27-47). Design: dev-docs/review_r5/design/data-plane.md:1468 requires Drop for Engine with bounded wait (CLOSED, abandon in-flight rows, shutdown_timeout(200ms), leak RDMA transport if isolation pending; explicitly warns shutdown_background can race slot writes); AV06-E6/E7.
- **Impact:** Direct destruction (e.g., Python GC, exception during shutdown, test teardown without close) can leave the prefault thread reading/writing a vLLM buffer after the primary view is released (use-after-free/crash), and drops the runtime without waiting for IO threads that may still touch slots.
- **Recommended fix:** Implement Drop for Engine: mark closed, stop and join prefault, abandon/end active read jobs, wait/leak RDMA isolation as required, clear slot references, and shut runtime down with bounded shutdown_timeout; never use shutdown_background for live IO. Add ASan/AV06-E6/E7 tests for drop without close.
- **Verification:** With ASan and prefault+RDMA enabled, drop Engine while prefault/reads are active and release the Python primary view immediately; assert bounded return and no sanitizer report; check prefault thread exits.

### R04-F6: start() failure path leaks/duplicates prefault and executor state and can panic uncaught

- **Severity:** high
- **Category:** lifecycle/rollback
- **Confidence:** high
- **Claim:** When start's startup_probe='fail' initial_init fails after spawning the prefault thread and executor/dispatcher, the error path clears slot_region/rdma/rt_handle and calls rt.shutdown_background() but never stops or joins prefault_handle or resets exec/slots; the prefault thread keeps using the old region pointer and a retry overwrites prefault_handle without joining the old thread. spawn_prefault also uses .expect(), a panic inside unguarded start.
- **Evidence:** crates/kvs3-engine/src/lib.rs:5909-5931 (exec.slots.configure, read_exec::spawn_executor, prefault spawn, dispatcher spawn), 5932-5947 (initial_init failure: rt_handle=None, slot_region=None, clear_rdma_transport, rt.shutdown_background, but no prefault_stop/join/handle cleanup), 5951-5955 (runtime stored only on success). crates/kvs3-engine/src/slots.rs:361-370 spawn_prefault uses .expect("spawn prefault thread"). Design AV06-E5: dev-docs/review_r5/design/data-plane.md:1432-1460 start failure must undo previous steps and return to Created.
- **Impact:** After a failed start, the prefault thread remains live on the raw slot region; if the caller frees the view or retries start with a new region, the old thread accesses freed memory, and retry spawns a second prefault thread without joining the first. read_exec lanes/ticker and dispatcher spawned on the old runtime are abandoned via shutdown_background and can overlap a retry's executor.
- **Recommended fix:** Implement an undo stack for start: on any failure stop+join prefault (or spawn prefault only after init commits), reset exec slots/bits/active and wait for spawned executor tasks/runtime shutdown, clear all fields, and wrap start in the FFI guard so spawn_prefault failure is contained.
- **Verification:** Force initial_init failure with features.prefault=true, then release/replace the slot buffer and retry start; assert old prefault thread stopped/joined and only one prefault thread exists, and no ASan report.

### R04-F7: Engine FAILED state is incomplete: ready metric stays 1, hot bits are not refreshed, and live jobs are not wound up

- **Severity:** medium
- **Category:** failure-handling
- **Confidence:** high
- **Claim:** EngineInner::fail() only logs, counts a panic under component 'ffi', sets EXEC_FAILED, and increments config_error; it does not set ready=false, refresh the hot bitmap, or end/halt live read jobs, so stats()['ready'] remains 1 after FAILED (and after close) and hot_ready=true reports ready until the 1s timer refresh.
- **Evidence:** crates/kvs3-engine/src/lib.rs:1268-1273 (fail body), 2645-2652 (stats ready returns self.ready), 3334/4942/6674/6702/6727/6864 are the only refresh_hot call sites (none in fail or close); ReadExec live jobs are only ended via end_all in drain/close (lib.rs:6643,6773), not in fail. Design dev-docs/review_r5/design/data-plane.md:1393 requires FAILED to stop accepting work, halt/drain in-flight jobs, and set ready metric 0.
- **Impact:** Operators/Python metrics see ready=1 after an engine panic or close; readiness probes using hot_ready stay true for up to ~1s after FAILED/panic, and in-flight v2 jobs are not halted until their hard deadline (up to 50s).
- **Recommended fix:** In fail(): store ready=false, set EXEC_FAILED, call exec.end_all(End::Unhealthy/Closed, hard/soft per policy) and refresh_hot(); ensure close also sets ready=false and refreshes. Let loops observe FAILED/closed consistently.
- **Verification:** Trigger Engine::guard panic and close with hot_ready=true and false; immediately assert read_ready/write_ready false, stats ready==0, and active v2 jobs complete promptly rather than at deadline.

### R04-F8: In-flight publish/release batches are lost on cancellation and close only flushes one batch

- **Severity:** high
- **Category:** data-integrity/lifecycle
- **Confidence:** high
- **Claim:** flush_pending_publishes removes the batch from pending_publishes with take_all/load before awaiting publish_ack and has no Drop guard to requeue it on cancellation/timeout; close wraps a single flush in a 1s timeout and then shuts the runtime, so timeout/drop of publish_loop or close's flush loses up to 32/500 uploaded objects (and release keys), and close does not loop until empty or 5s.
- **Evidence:** crates/kvs3-engine/src/lib.rs:4667-4690 (take_all + load(keep) before RPC), 4698-4710 (await publish_ack), 4711-4746 (requeue only on returned failure), 4754-4777 (releases removed before RPC), 6805-6826 (one flush_bounded call, then logs leftovers), 6872-6874 (shutdown_timeout). Design dev-docs/review_r5/design/data-plane.md:1461 requires close step 2 to loop flush publishes/releases until empty or 5s; supervision section says in-flight publish batch must be returned by Drop (design DP-15/AV-06).
- **Impact:** Objects already uploaded and acknowledged locally as successful remain unpublished when close cancels the RPC or the loop task is dropped during runtime shutdown; rows become invisible cold misses. Orphan-byte metrics are not updated for these lost batches.
- **Recommended fix:** Wrap the taken batch (and release keys) in a guard that requeues on Drop unless committed; make close loop flush_pending_publishes with a deadline until queues are empty (or 5s as designed); test cancellation after take_all and close with >batch-size pending publishes.
- **Verification:** Enqueue >32 row-mode publishes against a slow publish endpoint, call close, and assert all publishes are either acknowledged or explicitly accounted as dropped/stale, not silently lost; simulate slice cancellation after take_all and verify batch returns to queue.

### R04-F9: Segment GET failure/corrupt paths leave partial or unverified bytes in vLLM slots

- **Severity:** medium
- **Category:** data-integrity/slots
- **Confidence:** high
- **Claim:** fetch_segment_span streams directly into raw slot slices via get_range_into and, on timeout/error/non-200 or per-row length/xxh3/mac verification failure, returns failure outcomes without zeroing those target slots; commit 0c7f031 added SlotClearOnFailure only to fetch_one and read_exec::fetch_row, not this segment path.
- **Evidence:** crates/kvs3-engine/src/get.rs:1012-1021 (slot_mut targets passed to range get), 1164-1168 (get_range_into writes targets), 1184-1191 (deadline failure return), 1194-1249 (per-row len/xxh3/mac failure continues without clearing slot), 1261-1290 (non-OK/timeout/404 return), 892-903 (SlotClearOnFailure added but only used at 579 and read_exec.rs:1394).
- **Impact:** A failed or corrupt GET can leave attacker-controlled/partial bytes in the vLLM primary slot. Even if the failed key is not reported successful, the slot memory is left dirty, violating the zeroed-on-failure invariant introduced by 0c7f031 and risking stale/corrupt data if the slot is reused or inspected.
- **Recommended fix:** Clear every target row's slot unless that row is verified OK (e.g., wrap each target in a per-row clear guard or zero all targets on all failure/corruption paths, including timeout and cancellation). Add tests for partial range body/timeout and per-row xxh3/mac mismatch asserting slot bytes are zero.
- **Verification:** With segment_max_chunks>=2, inject a timeout after partial range body and a bad xxh3 row; assert returned failures and all target slot buffers are zero.

### R04-F10: Critical background loops and executor tasks are not supervised; supervisor mk() panic escapes

- **Severity:** medium
- **Category:** concurrency/supervision
- **Confidence:** high
- **Claim:** Only the seven loops in spawn_loops are wrapped in kvs3_common::supervise::supervise; dispatcher_loop, background_init, the switch retry task, and read_exec lanes/ticker are raw spawned, and supervise::supervised evaluates mk() outside catch_unwind, so panics silently kill dispatcher/executor/switch state instead of restarting or entering FAILED.
- **Evidence:** crates/kvs3-engine/src/lib.rs:3526-3634 (supervised loops), 5931 (handle.spawn(dispatcher_loop)), 5949 (handle.spawn(background_init)), 3469 (handle.spawn switch retry loop sets switch_in_flight true at 3466 and only clears at 3522/3485), crates/kvs3-engine/src/read_exec.rs:1642-1660 (handle.spawn lane/ticker), crates/kvs3-common/src/supervise.rs:138-142 (`Contain::new(AssertUnwindSafe(mk()))` evaluates mk before catch_unwind). EngineInner::fail logs note_panic("ffi") even for loop give_up at lib.rs:1268-1272. Design AV-06: dev-docs/review_r5/design/data-plane.md:1393-1410 requires all background loops supervised and give_up entering FAILED, with panics_total{component} correct.
- **Impact:** A panic in dispatcher kills all job scheduling; a panic in a read_exec lane permanently reduces concurrency; a panic in ticker removes deadlines/stop rules; a panic in the switch task leaves switch_in_flight=true and the engine permanently fenced without retries; panics in mk or raw tasks are not counted under their component.
- **Recommended fix:** Wrap dispatcher_loop, background_init, switch task, read_exec lanes and ticker in supervise/catch_unwind with appropriate give_up policies; evaluate mk() inside the async catch_unwind (or Contain::contain); pass component names to fail/note_panic consistently. Add fault-injection tests AV06-E3 for each loop.
- **Verification:** Inject a panic once in delta/dispatcher/ticker/switch and assert restart/progress, and three times in 5min in a loop and assert Engine FAILED with panics_total component named.

### R04-F11: FFI panic boundary is incomplete and CompletionDebt can double-complete on a post-accept panic

- **Severity:** medium
- **Category:** FFI/panic-safety
- **Confidence:** medium
- **Claim:** Several #[pymethods] entry points are not wrapped in guard/catch_unwind (start, stats, verify_nonehash, packed presence/absorb APIs, submit_prefetch/clear_prefetch, log_event, new), start contains a panicking expect, poll does not restore drained completions on panic, and submit paths call debt.pay() only after pushing into executor/queue so a panic between accept and pay would emit a duplicate completion.
- **Evidence:** crates/kvs3-engine/src/lib.rs:5705-5960 (start no guard; calls spawn_prefault at 5925 which has .expect at slots.rs:370), 6039-6211 (packed probes/mark/note unwrapped), 6385-6429 (submit_prefetch/clear_prefetch unwrapped), 6522-6530 (poll drain inside guard but on panic returns empty, losing already-drained completions), 6544-6593 (verify_nonehash unwrapped), 6742-6748 (stats calls stats_map unwrapped); debt.pay ordering at 5472-5480 and 5626-5638; design dev-docs/review_r5/design/data-plane.md:1376-1386 and AV-06 table rows require every pymethod guarded, poll completions restored, and exactly one completion per submit panic (AV06-E2).
- **Impact:** A Rust panic in an unwrapped pymethod is converted by PyO3 into a PanicException (BaseException) that vLLM's except Exception cannot catch, violating AV-06's EngineCore-survival contract; poll can lose completions on panic; duplicate completions break vLLM accounting if a panic occurs after enqueue but before debt.pay.
- **Recommended fix:** Wrap every #[pymethods] body with guard/guard_checked (or a single FFI macro), make poll restore drained items on unwind, and mark the CompletionDebt paid at the exact accept point with a guard that owns queue/executor insertion so panic cannot double-publish. Add fault-hook injection at the five submit positions (AV06-E2) and per-entry panic tests (AV06-E1).
- **Verification:** Inject panics in each pymethod and submit acceptance point; assert no Python BaseException PanicException, engine FAILED/MISS, and exactly one completion per job.

### R04-F12: CS-05/DP-16 FFI contract is missing from Engine and new JSON weights_version_file format is incompatible

- **Severity:** high
- **Category:** API/design-gap
- **Confidence:** high
- **Claim:** The CS-05 design requires fence_drain/fp_request/submit_weights_fp and deletion of fence/fence_for_epoch, plus submit_get_run/submit_put_run/stats_frame/drain_samples; Engine implements none of the new CS-05/DP-16 entries, so Python's WeightsVerifier disables its new state machine (_new_ffi=false) and drain_jobs falls back to old fence(); additionally read_weights_version treats the version file as plain text while tools/weights_version.py now writes JSON {state,version}, so weights_version_confirmed will not match server weights_version/epoch strings.
- **Evidence:** crates/kvs3-engine/src/lib.rs:2935-2958 (weights_version_path/read_weights_version raw trimmed text), 2961-2983 (literal equality to server_wv or epoch strings), 6687-6730 (fence and fence_for_epoch retained); grep shows no fp_request/fence_drain/submit_weights_fp/submit_get_run/submit_put_run/stats_frame/drain_samples methods in crates/kvs3-engine. python/kvs3/weights.py:99 sets _new_ffi = hasattr(engine, "fp_request") (false), lines 405/410/423 are only used when true; python/kvs3/vllm_tier.py:1292-1296 falls back to engine.fence(); python/kvs3/tools/weights_version.py:91,152 writes JSON payloads with state loading/ready and version. Design: dev-docs/review_r5/design/tier-policy.md:84-92, 2064-2081, 2110 requires new entries and deletion of fence/fence_for_epoch, with version-file state machine.
- **Impact:** The high-severity RC-65 fenced-weights defects the new design was meant to close remain in production: the new state machine is dead code in Python and the old fence() behavior is used. Any fenced deployment using weights_version_file written by the new tool cannot satisfy weights_version_confirmed (JSON text != version/epoch string), so the engine remains fenced and never switches. DP-16 hot-path FFI optimization is also absent, contradicting handoff claims that DP-16/CS-05 are implemented.
- **Recommended fix:** Implement the CS-05 engine state/FFI surface (fence_drain/fp_request/submit_weights_fp, fence_tick semantics, JSON version-file parsing with state/nonce/in_memory/fingerprint validation, removal/replacement of fence/fence_for_epoch) and the DP-16 run/stats entry points per tier-policy 2.2, or align Python to a specifically documented legacy path; add tests running the real Engine with the new tool-format JSON version file and new FFI entries.
- **Verification:** Run WeightsVerifier against a real _native.Engine with weights_version_file written by tools/weights_version.py begin/commit and a fake kvcat epoch bump; assert _new_ffi is true, fence_drain increments drain_no, fp_request returns pairs, and switch proceeds only after matching ready version/model_fp.

### R04-F13: Required loom models and AV-06 lifecycle/fault tests are missing; close helper hides failures

- **Severity:** medium
- **Category:** test-quality/false-green
- **Confidence:** high
- **Claim:** Nightly loom covers only JobState and SlotLease tests; there are no loom models for PermitGate (DP07-L1), PublishQueue (DP15-L1), readiness bitmap (DP15-L2), or relaxed settle negative variant (DP03-L2). There are no AV-06 engine tests for concurrent start/close, lock poison->FAILED, per-FFI panic, Drop/prefault/RDMA, and safe_engine_close swallows BaseException.
- **Evidence:** crates/kvs3-sync/src/tests/gate.rs:18-86 all tests #[cfg(not(loom))]; publish.rs:3-48 only non-loom; github workflow .github/workflows/nightly-robust.yml:17-25 runs kvs3-sync loom and planted_early_release only; ci/test-manifest/rust-test.txt:535-543 lists only non-loom sync tests; tests/read_exec.rs:819-842 asserts poisoned lock stays ready, 867-946 single-threaded bitmap test; crates/kvs3-engine/src/tests/mod.rs has no start/close/Drop/prefault lifecycle tests; tests/engine/test_engine.py:15-19 safe_engine_close catches BaseException silently. Design required models: dev-docs/review_r5/design/fleet.md:370 (DP07-L1), data-plane.md:504 (DP03-L2), data-plane.md:1717-1718 (DP15-L1/L2).
- **Impact:** The layout/race bugs in findings above are not caught by the gate: single-threaded bitmap tests call refresh_hot every toggle, no loom models exercise the real gate/publish/readiness races, and close panics/leaks can pass tests because BaseException is swallowed.
- **Recommended fix:** Add loom models and planted negative variants for PermitGate, PublishQueue, block/hot readiness, and JobState settle; add the AV06-E1..E7 engine tests (panic per entry, poison->FAILED, concurrent start/close, failed start rollback, Drop/ASan, prefault) and stop swallowing BaseException in test close helpers.
- **Verification:** CI loom job runs the new models and negative variants and fails when the planted defect is introduced; engine lifecycle/fault tests fail on current code for the findings above.

## Rejected / uncertain
- SlotLease::finish() underflows (wrapping fetch_sub) for an empty SlotLease and has no guard against double finish; SlotLease is currently only referenced by kvs3-sync tests, and the contract states one writer per row, so this is low-confidence as a reported defect rather than an internal API hardening issue.
- can_switch_to_target with wv_configured accepts any Some(drained_for) plus wv_ok without checking drained_for epoch/generation against the target (lib.rs:5083-5088); the unit test explicitly expects this (tests/mod.rs:650-652), and in the old flow the engine is fenced since the drain, so I did not assert it as a bug.
- Engine::drain ignores the flush_ms argument (lib.rs:6631) and does not implement the CS-08 Flushing state; CS-08 is a P5 item and Python currently does not pass flush_ms, so this may be an intentional stub rather than a current P1-P3 defect.
- stats_map holds the budget mutex across building most of the stats map and nested exec.get_retries_total/endpoints locks (lib.rs:2307-2654); I found no reverse lock order producing a deadlock, so this is a latency/contention concern rather than a proven deadlock.
- Engine::start accepts region_addr=0/non-aligned pointers when region_len is None (lib.rs:5825-5832,5844); this is unsafe if called directly via _native without Python wrapper validation, but the documented caller owns/validates the region, so I left it as an FFI hardening gap.
- Lock::get_mut poison recovery does not increment POISONED_TOTAL (kvs3-sync/src/lock.rs:42-44), unlike lock()/into_inner; minor diagnostic inconsistency, not separately reported.
- kvs3_sync PermitGate/PublishQueue/JobState algorithmic behavior inspected appears correct for the existing unit tests; no concrete logic bug found in their normal paths beyond missing loom coverage.
