# Reviewer R08 — kvcat state, claims, publish/delta, GC, replay consistency

**Overall:** The focused kvcat area has multiple high-severity, independently actionable defects. Several CP-12/CP-13/CS-03/SE-02 mechanisms claimed in the handoff are either dead code or only partially wired into the live GC/reconcile/verify/publish flow, leaving data-loss races, legacy poison behavior, and false-green tests. The existing 173 kvs3-kvcat library tests all pass despite these defects.

**Scope:** crates/kvs3-kvcat/src/{state,claims,delete,gc,reconcile,verify,shares,replay}.rs, related persist2/snapshot replay paths, and their tests under crates/kvs3-kvcat/src/tests; HEAD c207e92 clean tree; read-only review

## Checks performed
- Read design requirements in dev-docs/review_r5/design/catalog.md, R5_ISSUES.md, R5_DEV_PLAN.md and docs/handoff-r5.md for CP-04/07/08/09/10/11/12/13, CS-03, SE-02.
- Inspected HEAD implementation in state.rs, claims.rs, delete.rs, gc.rs, reconcile.rs, verify.rs, shares.rs, replay.rs, deleter.rs, boot.rs, snapshot.rs, persist2/{io,runtime,format,fence}.rs and api.rs callers.
- Cross-checked call sites for delete_checked/delete_on, claim_table, verify_pending_tombstones, reconcile_ns, record_timeline, and persist2 recovery.
- Ran `cargo test -p kvs3-kvcat --lib --quiet` (HEAD c207e92): 173 passed, 0 failed.
- Verified repository remained clean (`git status --short`).

## Findings

### R08-F1: GC data-bucket deletes bypass delete_checked, skipping AV-04 takeover quarantine (and making audit-mode behavior caller-dependent)

- **Severity:** critical
- **Category:** security/data-integrity
- **Confidence:** high
- **Claim:** gc_tick issues data-bucket DELETE requests through delete_on directly at gc.rs:958, while the deletes_allowed takeover-quarantine check and the delete_mode=audit guard exist only in deleter::delete_checked at deleter.rs:65-86.
- **Evidence:** crates/kvs3-kvcat/src/gc.rs:958 `let outcomes = delete_on(store.as_ref(), timeout, &bucket, &keys).await;`; crates/kvs3-kvcat/src/deleter.rs:65-85 checks `delete_mode == "audit"` and `deletes_allowed(...)` only inside delete_checked; crates/kvs3-kvcat/src/main.rs:295-296 calls start_takeover_quarantine; other callers (reconcile.rs:259,410; snapshot.rs:466; gc.rs:360) use delete_checked.
- **Impact:** During the 20 s post-takeover quarantine designed to prevent old-owner in-flight deletes from hitting new-owner objects, any loaded tombstone that is already due is still physically deleted by gc_tick. In delete_mode=audit, GC deletes data objects while reconcile/WAL-cleanup suppress deletes through delete_checked, so behavior differs from the design's audit old-path semantics and no audit accounting is performed.
- **Recommended fix:** Route GC deletion through the single business entry point (or CP-12 delete_round) that enforces deletes_allowed and mode policy; keep the audit/non-destructive guard and CP-12 state machine consistent across all callers.
- **Verification:** Add a MemoryStore recording delete calls test: seed a due tombstone, call start_takeover_quarantine(now), run gc_tick, assert ObjectStore::delete_objects is never called. Repeat for delete_mode=audit and for the CP-12 state-machine path.

### R08-F2: GC delete planning is generation- and state-blind; a republish during an in-flight DELETE leaves directory Present with the object deleted

- **Severity:** critical
- **Category:** concurrency/data-integrity
- **Confidence:** high
- **Claim:** gc_tick removes due tombstones and plans physical deletes under one write lock, releases the lock for async S3 deletion, and only rechecks ObjState::Tomb after the DELETE returns; publish_with_seq allows a Tomb key to become Present without a claim, so a republish can interleave with the DELETE.
- **Evidence:** crates/kvs3-kvcat/src/gc.rs:677-795 collects due keys and removes them from due indexes; gc.rs:810-875 resolves object keys; gc.rs:958 issues delete_on with no lock; gc.rs:1030-1045 purges only when the current state is still Tomb. crates/kvs3-kvcat/src/state.rs:2868-2874 only checks another owner's claim and calls insert_present; state.rs:930-951 transitions Tomb to Present with no claim/reason check. No DEL_INTENT/gen field exists in state.rs:86-91 or 1401-1445.
- **Impact:** If an engine or client republishes a key after gc_tick plans its deletion and before the S3 DELETE completes, directory state becomes Present while the physical object is removed; the outcome handler skips purge because state is Present, permanently leaving a directory entry pointing at a missing object. This is exactly the CP-12-T1 / RC-72 race the design requires eliminating via Deleting state, generations, durable intent, and recheck.
- **Recommended fix:** Implement CP-12 take_due/still_deleting/settle: under one write lock verify state/gen/claim, set DEL_INTENT state to Deleting, persist intent and wait durable, recheck gen before DELETE, and reject or explicitly handle publishes racing a delete. Do not rely on the post-delete Tomb check.
- **Verification:** Use an ObjectStore with a controllable delay around delete_objects. While a planned tombstone delete is in flight, publish the same key; assert the object survives and the directory never reports Present after deletion (CP-12-T1).

### R08-F3: GC tombstones objects and appends their delta removals in separate write-lock scopes, allowing stale removals after a concurrent republish add

- **Severity:** high
- **Category:** concurrency/delta-consistency
- **Confidence:** high
- **Claim:** Temp-TTL expiry and LRU eviction call apply_tombstone under short write locks and collect removed keys in per_ns, then drop the lock and later reacquire it to call append_delta(removes); a concurrent publish between the scopes can append an add delta followed by the stale GC removal.
- **Evidence:** crates/kvs3-kvcat/src/gc.rs:498-542 applies temp expiry tombstones and fills per_ns; gc.rs:547-590 does LRU apply_tombstone; gc.rs:594-602 re-locks namespaces and calls st.append_delta(vec![], removes) without checking current state. crates/kvs3-kvcat/src/state.rs:925-927 appends a publish add delta.
- **Impact:** The ChangeLog/seq stream can contain add(key) at N+1 followed by remove(key) at N+2 while NsState reports Present. Engines consuming deltas apply the remove and drop a healthy key until a full snapshot/republish; state and delta history disagree. This violates CP-07's requirement that tombstoning and log append share one critical section.
- **Recommended fix:** Emit the tombstone delta under the same write lock as apply_tombstone (or record exact key/state and revalidate before appending; better batch tombstones and deltas in one lock). Add a test that publishes a key between tombstone application and delta commit.
- **Verification:** Add a deterministic barrier/unit test that performs apply_tombstone in a GC-equivalent lock scope, then publish, then executes the later append_delta path; assert the final log sequence reflects the current Present state and no remove follows the add.

### R08-F4: Reconcile still blind-deletes HEAD-404 and invalid-metadata objects after a full listing round (RC-75/CP-13-T1 not fixed)

- **Severity:** critical
- **Category:** data-integrity/reconcile
- **Confidence:** high
- **Claim:** reconcile_ns adds HEAD 404 results (HeadOutcome::Missing) and invalid metadata keys to invalid_keys and, after the listing loop, physically deletes them via delete_checked; there is no generation/claim recheck before deletion and HEAD 404 is not ignored as CP-13 specifies.
- **Evidence:** crates/kvs3-kvcat/src/reconcile.rs:193-214 pushes invalid_keys for Missing and Invalid (and inserts an orphan tomb for Invalid at 235-237); reconcile.rs:248-275 collects the keys and calls delete_checked / st.purge after the loop.
- **Impact:** If an object is rewritten between the HEAD request and the later batch DELETE (the exact RC-75 race), the healthy new object is deleted. The design requires HEAD 404 to be ignored entirely and invalid metadata to enter Tomb(Orphan) through the CP-12 state machine, not immediate blind deletion.
- **Recommended fix:** Ignore HeadOutcome::Missing; convert invalid metadata to Tomb(Orphan) and let CP-12 handle retry/grace/generation review; never batch physical deletions solely from earlier HEAD/list results.
- **Verification:** Add a delayed/failpoint HEAD test where the object is overwritten after HEAD 404/Invalid but before the delete batch; assert the new object survives and no DELETE is issued for the old observation. Also assert an existing test expecting immediate deletion matches the new design.

### R08-F5: Truncated reconcile never restores Tomb keys whose objects were rewritten after the tombstone, then clears truncated after one unsharded pass

- **Severity:** high
- **Category:** reconcile/data-integrity
- **Confidence:** high
- **Claim:** reconcile_ns treats every state entry matching Present or Tomb as already_known and skips HEAD for it; for truncated namespaces it never converts Tomb entries with newer LastModified back to Present, performs no reverse check for Present keys absent from LIST, and clears st.truncated at the end of the first full prefix scan.
- **Evidence:** crates/kvs3-kvcat/src/reconcile.rs:149-155 `already_known` matches `Present | Tomb` and only unknown keys are HEADed; reconcile.rs:294-300 clears `st.truncated = None` after the loop; no code checks ListEntry.last_modified or computes present_not_in.
- **Impact:** After WAL truncation lost a rewrite, a key whose directory state is Tomb but whose object was rewritten survives in S3; reconcile ignores it, clears truncated, and GC later deletes it under the old tombstone. Conversely a Present key absent from S3 is not detected by the reverse check. CP-13-T2 cannot pass.
- **Recommended fix:** Implement CP-13 sharded reconcile with completion bitmap, reverse 'present not in LIST' verification, and truncated-mode logic that HEAD-checks Tomb keys and restores them when object LastModified is newer than the tombstone; clear truncated only after all shards complete.
- **Verification:** Build a truncated namespace with a Tomb key whose S3 object exists with newer LastModified and a Present key missing from S3; run reconcile; assert Tomb becomes Present and missing Present becomes Tomb while truncated remains until all shards finish.

### R08-F6: Corrupt verification still short-circuits on matching HEAD metadata, preserving RC-71; report reasons and bucket-listable check are ignored

- **Severity:** high
- **Category:** verification/data-integrity
- **Confidence:** high
- **Claim:** verify_one returns Some(false) for a corrupt report whenever HEAD length and x-amz-meta-kv-xxh3 match expected values, without GETting the body; item.reason is never used to distinguish 404/len/xxh3/mac, verify_kind is dead code, and 404 reports do not perform the required bucket LIST max-keys=1 check.
- **Evidence:** crates/kvs3-kvcat/src/gc.rs:150-171: for item.corrupt, if meta_usable and len_match && xx_match returns Some(false); gc.rs:130-183 never reads item.reason; crates/kvs3-kvcat/src/verify.rs:47-53 defines verify_kind but no production caller uses it.
- **Impact:** A body-corrupted object whose S3 headers still match the directory (the exact case engine xxh3 reports arise from) is always rejected as a false report and never tombstoned. CS-03-T1 fails. Matching HEAD metadata is not evidence that the body is intact; conversely header-only reasons (len/ns/key) and mac are mishandled.
- **Recommended fix:** Dispatch by reason: for xxh3 always GET/Range-GET and recompute the body hash; for 404 require HEAD 404 plus LIST max-keys=1 (once per round) before confirming; for mac never confirm; use verify_kind in production.
- **Verification:** Test with a MemoryStore object carrying matching x-amz-meta-kv-xxh3/content-length metadata but flipped body bytes; report reason=xxh3; call verify_pending_tombstones and assert tombstone is created. Add a 404 test with List returning error to assert no tombstone.

### R08-F7: Verify outcomes lack generation checks and reporter isolation is never updated, so stale verdicts tombstone republished objects and bad reporters are never isolated

- **Severity:** high
- **Category:** verification/concurrency
- **Confidence:** high
- **Claim:** PendingVerify has no generation field; verify_pending_tombstones calls st.tombstone on whatever state exists after the async check without comparing the object's generation, and nothing calls KvcatState::note_reporter_verdict, so Reporter::on_verdict/isolation is only exercised by unit tests and reporters map stays empty.
- **Evidence:** crates/kvs3-kvcat/src/state.rs:1401-1411 PendingVerify fields; gc.rs:247-255 `st.tombstone(&item.key, now_ms)` without gen/state recheck; state.rs:1887-1894 note_reporter_verdict definition; grep shows no production caller; state.rs:3063-3064 reporter_isolated reads the never-populated reporters map; gc.rs:189-296 never calls note_reporter_verdict.
- **Impact:** If a key is republished/rewritten while its earlier absence/corruption check is in flight, the stale Some(true) verdict tombstones the new Present object (CS-03-T3). A mis-keyed instance that repeatedly reports healthy objects is never isolated (CS-03-T2) and can continuously fill/drop the global verify queue while useful work is delayed.
- **Recommended fix:** Carry gen (and intended state) in PendingVerify; under the write lock check both gen and state before applying a verdict. Call note_reporter_verdict(instance, rejected, now) for every confirmed/rejected verdict and re-check reporter_isolated at apply time.
- **Verification:** Race a queued verify with a republish before apply and assert the republished object remains Present. Feed 20 rejected verdicts from one instance through the production verify path and assert reporters map isolation and subsequent reports ignored.

### R08-F8: CP-12 deletion state machine is unconnected dead code; the legacy 10-failure poison path remains live and claims still answer tombstoned for all tombstones

- **Severity:** critical
- **Category:** lifecycle/data-integrity
- **Confidence:** high
- **Claim:** DeleteEntry/DeleteOutcome/DeleteMode::On are only used by tests/delete.rs; live ObjState has only Present and Tomb, claim_full returns tombstoned for every Tomb (except quarantine busy), and gc_record_delete_failure still permanently isolates keys after GC_RETRY_MAX_FAILURES=10 with no DEL_INTENT/PURGE records or X-7 resurrection/backoff.
- **Evidence:** crates/kvs3-kvcat/src/delete.rs:53-164 defines DeleteEntry but grep finds no non-test caller; crates/kvs3-kvcat/src/state.rs:30 `GC_RETRY_MAX_FAILURES=10`; state.rs:619-644 isolates after 10 failures; state.rs:2815-2819 maps ObjState::Tomb to "tombstoned" except quarantine; state.rs:86-91 ObjState lacks Deleting/reason/flags.
- **Impact:** With delete_mode=on, live behavior is still the legacy executor: no durable DEL_INTENT before DELETE, no Deleting state, no generation review, no X-7 tombstone resurrection/needs_claim rules, and after 10 AccessDenied/permanent failures a key is never retried and claim forever returns tombstoned (RC-30 / CP-12-T4). The handoff's CP-12 implementation claim is not reflected in the live path.
- **Recommended fix:** Wire the CP-12 state machine into state/gc/claims (DEL_INTENT/PURGE, Deleting, generation, tombstone reason/flags, backoff retries and quarantine) or explicitly remove dead code and mark the feature unimplemented; remove the 10-failure poison cutoff.
- **Verification:** Integration test DeleteObjects returns AccessDenied for a key for >30 min simulated time: assert claim can return X-7 response and retries continue with backoff; then switch delete_mode=on and assert DEL_INTENT is persisted before any DELETE and Deleting appears in state.

### R08-F9: publish_with_seq does not enforce SE-02 ownership/content rules: Present-with-different-content is overwritten and Tomb keys are accepted without claim/reason checks

- **Severity:** critical
- **Category:** state/data-integrity
- **Confidence:** high
- **Claim:** publish_with_seq only rejects keys actively claimed by another owner; insert_present_impl then replaces an existing Present object even when xxh3/len/class/parent differ, and accepts any Tomb object without checking reason/unrecoverable/delete_mode or 20s cleared quarantine; publish_rejected_total only has the segment_v1 reason.
- **Evidence:** crates/kvs3-kvcat/src/state.rs:2860-2879 loops objects checking only conflict_owner and calls insert_present; state.rs:871-929 Present-different branch overwrites objs and emits a delta; state.rs:930-951 Tomb branch accepts and marks Present; state.rs:1344-1347 only exports publish_rejected_total{reason="segment_v1"}.
- **Impact:** A token-holding client (or buggy engine) can replace an existing published row with different content metadata without a claim; directory now points to content whose hash/len do not match the object, causing corrupt/mis-keyed reads/data-integrity violations. It also bypasses CP-12's needs_claim/deleting/unrecoverable rules for tombstones, so late publishes can race deletes.
- **Recommended fix:** Implement the SE-02 publish ownership table: reject content changes with conflict, require claim/needs_claim where specified, reject Deleting, enforce tombstone reason/unrecoverable rules and 20s clearance, and emit per-reason reject metrics.
- **Verification:** Table-driven publish tests over absent/Present-same/Present-different/Tomb(reason)/Deleting/claim states; assert Present-different returns conflict with no objs/log change and Tomb with missing/corrupt/orphan reason without claim returns needs_claim when delete_mode=on.

### R08-F10: Same-content publish accepts durable→temp conversion and indexes it with the old durable t_store, causing immediate TTL expiry

- **Severity:** high
- **Category:** state/lifecycle
- **Confidence:** high
- **Claim:** In insert_present_impl's same-object branch, a durable object republished as temp calls temp_index_add(key, old.t_store) and stores the old t_store, although SE-02 specifies durable→temp is ignored; GC TTL then compares the old t_store against now - temp_ttl_s.
- **Evidence:** crates/kvs3-kvcat/src/state.rs:871-897: `if new_obj.durability == Durability::Temp { self.temp_index_add(key, old.t_store); }` and updates only durability/seg/seg_off/mac, leaving o.t_store unchanged; gc.rs:518-525 uses temp_index t_store cutoff.
- **Impact:** A durable object with an old t_store that receives a same-content temp publish is immediately eligible for temp TTL expiry at the next GC tick, then tombstoned/deleted despite the durable→temp operation being supposed to be ignored. This is unexpected data loss/expiry and leaves object/index t_store inconsistent with the incoming publication time.
- **Recommended fix:** Reject/ignore durable→temp same-content publishes as designed (or if accepted, update t_store/object fields consistently and emit the required PUT record); add a state test covering durable->temp and temp->durable.
- **Verification:** Publish a durable object at t_store=100, then same-content temp publish at now much later; assert state durability and GC temp expiry do not immediately tombstone it; also verify temp->durable removes temp_index.

### R08-F11: Duplicate keys within one ClaimRequest corrupt ClaimTable bitmaps/mapping and leave stale open claims

- **Severity:** medium
- **Category:** claims/protocol
- **Confidence:** high
- **Claim:** ClaimTable::grant_full processes duplicate keys in a single request as independent indices, granting both and inserting by_key only for the last index at the end; on_published/release remove only the last by_key mapping, leaving the first index's open bit set. API claim does not deduplicate keys.
- **Evidence:** crates/kvs3-kvcat/src/claims.rs:242-283 loops every index and calls batch.mark_granted; claims.rs:284-288 maps `by_key.insert(key.clone(), (bid, idx))` in order, so duplicates overwrite; claims.rs:304-313 on_published removes one index; api.rs:539-559 only checks length and validates keys, no dedup.
- **Impact:** A valid claim request with duplicate key entries returns multiple granted results for the same key, reports inflated open_count, and tentative_per_key_segments/tentative_segments can keep advertising a published key (the orphan open bit remains until batch expiry). Release/expiry accounting and gone_ver notifications are also wrong for that key.
- **Recommended fix:** Normalize/deduplicate keys per request (or reject duplicates with 400), and ensure a key maps to one index/bit with one result per unique key; add property tests with duplicates.
- **Verification:** Unit test ClaimTable::grant_full([k,k]) then on_published(k): assert open_count==0 and no tentative entry; test ClaimTable::release and expire similarly. Also check API duplicate-key request behavior.

### R08-F12: Delta log retention ignores delta_log_max_changes and publish emits a separate seq/delta per object, shrinking delta coverage to ~8,000 objects

- **Severity:** high
- **Category:** delta/performance
- **Confidence:** high
- **Claim:** The configured CP-04 key-change cap delta_log_max_changes (default 131,072) is parsed but never read outside features.rs; NsState::append_delta trims by entry count delta_log_capacity (default 8,000), while publish_with_seq calls insert_present per object and each insert emits its own append_delta/seq rather than one batch seq.
- **Evidence:** crates/kvs3-kvcat/src/features.rs:131-137 defines delta_log_max_changes; grep shows no other references; crates/kvs3-kvcat/src/state.rs:501-517 trims log by len>log_capacity; state.rs:925-927/949/967 append_delta once per inserted object; state.rs:2860-2880 loops all objs under publish; config.rs:60 default delta_log_capacity=8000.
- **Impact:** Under sustained single-key publish traffic (e.g. ~600 writes/s), the delta log covers only ~8,000 mutations (~13 s) instead of the designed ~131k key-change window; engines polling with an older since receive 410 too_far_behind and repeatedly reload full snapshots (CP-04/ADR-10 target ~18 min coverage). A single 4,096-object publish also allocates 4,096 sequence numbers/delta records instead of one batch seq, violating G-2 and increasing lock/log work.
- **Recommended fix:** Implement the ChangeLog key-change counting/floor from CP-04 and batch a publish request into one Commit/seq/delta (or documented per-object semantics with correct cap); actually consume delta_log_max_changes and test coverage of >8,000 key changes and a multi-object batch.
- **Verification:** Unit test append/publish 10,000 key changes and assert delta(since=0) still succeeds and log seq/cap behavior matches delta_log_max_changes; publish a 4,096-object batch and assert one seq/delta per design.

### R08-F13: Arbiter::settle_permits returns early when get_total==0, so PUT permits are never allocated/returned when only GET permits are disabled

- **Severity:** medium
- **Category:** shares/protocol
- **Confidence:** high
- **Claim:** settle_permits handles `total == 0` (get_total) by clearing the requester's GET fields and returning immediately, before the PUT ledger block; get_permits_total=0 is explicitly allowed by features parsing while put_permits_total is independent.
- **Evidence:** crates/kvs3-kvcat/src/shares.rs:598-606 early return when total==0; the PUT ledger is only at shares.rs:712 onward (after GET); crates/kvs3-kvcat/src/features.rs:381-385 parse_u32_range(...,0,1024) for both totals.
- **Impact:** With configuration get_permits_total=0 (documented as '0 = do not issue GET permits') and put_permits_total=28, on_heartbeat still computes put.need but settle_permits returns before writing last_put_give; output put_permits remains None/unavailable. PUT permit control silently breaks or engines run uncontrolled, depending on client fallback.
- **Recommended fix:** Do not return from settle_permits when get_total==0; skip only GET permit computation while continuing to the PUT ledger; add test with get_total=0 and put_total>0.
- **Verification:** Construct Arbiter with ArbCfg { get_total: 0, put_total: 28 }, send heartbeat with put_backlog>0/held=0; assert put_permits is Some(2/expected bounded value), not None.

### R08-F14: v2 WAL recovery treats any transient GET error as damage, and boot ignores damaged_wal and marks the namespace Ready with no truncated flag

- **Severity:** high
- **Category:** replay/data-integrity
- **Confidence:** high
- **Claim:** NsIo::read_wal converts every get_bytes error into WalEnd::Damaged (and its gap lookahead treats probe errors as absence), recover_v2 sets damaged_wal, but load_ns_boot_once's v2 branch returns truncated: None and loaded_to_ns_state ignores damaged_wal, so boot proceeds without ReadOnly/rewrite.
- **Evidence:** crates/kvs3-kvcat/src/persist2/io.rs:296-326 (Ok(None) path and Err(e) -> Damaged); persist2/runtime.rs:611-637 sets damaged=true; snapshot.rs:1869-1887 returns BootLoadOutcome { truncated: None }; runtime.rs:1015-1038 loaded_to_ns_state ignores damaged_wal.
- **Impact:** A transient 5xx/timeout/403 on a WAL GET during v2 startup discards the WAL tail and then boots normally instead of retrying or entering truncated/ReadOnly recovery; GC eviction/checkpoints can overwrite/delete state based on a shortened history, losing acknowledged updates and making engine/directory views diverge. CP-11 requires retrying transient errors and never truncating on them.
- **Recommended fix:** Distinguish transient GET/list errors from decode/crc/gap damage in read_wal, retry transient errors with backoff, look ahead beyond one id (or implement documented 64), propagate damaged/truncated into BootLoadOutcome, and perform CP-11 truncated rewrite/ReadOnly handling before Ready.
- **Verification:** Inject a one-shot 500/timeout on WAL segment GET during v2 boot; assert boot retries and recovers all records, or if persistent damage is injected assert truncated/ReadOnly and full rewrite rather than Ready.

### R08-F15: v2 apply_record compares PUT seq against the incoming payload mod_seq instead of the existing record, dropping WAL-only PUTs and allowing stale PUTs to overwrite newer checkpoints

- **Severity:** high
- **Category:** replay/data-integrity
- **Confidence:** high
- **Claim:** apply_record's REC_PUT branch checks `rec.seq <= obj.mod_seq` on the decoded incoming payload and never compares against records.get(key); if payload.mod_seq equals rec.seq (as tests and ns_state_to_recs encode), the PUT is unconditionally skipped; if payload.mod_seq is lower, it overwrites a newer checkpoint record. REC_PURGE likewise removes keys without any mod_seq check.
- **Evidence:** crates/kvs3-kvcat/src/persist2/runtime.rs:647-658; runtime.rs:697-714 removes status 0..2 without checking existing mod_seq; tests/persist2_runtime.rs:27-40 constructs ObjRec{mod_seq: seq} for WAL PUT; snapshot.rs ns_state_to_recs uses st.seq for mod_seq.
- **Impact:** A v2 WAL PUT for a key absent from the checkpoint can be lost during recovery, while an older WAL PUT/PURGE replayed over a newer checkpoint can resurrect stale metadata or delete a newer object. Overlapping WAL/shard replay (wal_floor is the minimum shard base) is a normal situation, so v2 recovery is not idempotent/monotonic.
- **Recommended fix:** In apply_record, skip any record when `rec.seq <= existing.mod_seq` for the key (using the existing BTreeMap entry), and apply PURGE status transitions only for newer seq; validate payload/gen semantics explicitly.
- **Verification:** Unit test recover_v2 with checkpoint shard containing key at mod_seq=10 plus WAL PUT at seq=5 (must not overwrite) and a WAL-only key with PUT seq=3,payload.mod_seq=3 (must appear); also replay same WAL twice and assert idempotence.

### R08-F16: persist_v2_ns skips empty shards, leaving stale checkpoint records referenced by MANIFEST and resurrecting deleted keys on recovery

- **Severity:** high
- **Category:** v2-persistence/replay
- **Confidence:** high
- **Claim:** persist_v2_ns builds 256 shard vectors and `continue`s when a shard is empty; it never writes an empty checkpoint or updates/clears manifest.shards[shard], so after all keys in a shard are deleted the old ShardRec and checkpoint remain and recover_v2 loads them.
- **Evidence:** crates/kvs3-kvcat/src/snapshot.rs:700-705 skips empty shards; snapshot.rs:692-695 maps current records; persist2/runtime.rs:553-578 iterates manifest.shards with ent.n !=0 and decodes the old checkpoint; checkpoint_shard is only called for nonempty shards at snapshot.rs:700-705.
- **Impact:** Any v2 state transition that empties a shard (retire/LRU/TTL/delete) leaves the old checkpoint in the MANIFEST; a restart reloads the deleted objects as Present, resurrecting retired/deleted keys and potentially pointing at objects GC has removed. This breaks v2 persistence correctness and shadow/primary comparisons.
- **Recommended fix:** For every shard, either write a zero-record checkpoint at the new base seq or record/clear an explicit empty ShardRec in the MANIFEST; ensure manifest.wal_floor/recompute logic handles empty shards and add delete-then-persist-then-recover tests.
- **Verification:** Populate a key in one shard, persist_v2_ns, delete it, persist_v2_ns again, then recover_v2; assert records is empty and deleted key is not Present. Also verify MANIFEST shard entry changes for emptied shards.

### R08-F17: Namespace creation is unbounded and bypasses register cap/strict_ns on read and write paths

- **Severity:** high
- **Category:** state/resource-security
- **Confidence:** high
- **Claim:** ensure_ns_rotated inserts a new namespace unconditionally with no 256-namespace cap; API snapshot/delta/claim/publish call it before any cap, while the 256 check exists only in register; claim/publish/release also lack check_strict_ns, and default strict_ns=false makes read routes create namespaces.
- **Evidence:** crates/kvs3-kvcat/src/state.rs:1945-1966 ensure_ns_rotated has no cap; state.rs:3201-3206 register is the only len>=256 check; crates/kvs3-kvcat/src/api.rs:318-322 snapshot, 414-418 delta, 547 claim, 634 publish call ensure_ns_rotated; claim/publish handlers (api.rs:518-560,600-642) do not call check_strict_ns; check_strict_ns at api.rs:295-299.
- **Impact:** A token-holding client can create unlimited namespace entries and ns_stats/ns_meta/snapshot state via repeated snapshot/delta/claim/publish paths, exhausting memory/metadata and violating SE-02-T4's no-growth/no-create expectation. With strict_ns=true, unknown namespaces can still be created by claim/publish because those routes never check strict_ns.
- **Recommended fix:** Centralize namespace creation behind a capped registry/ensure path that enforces the 256 limit for all routes and applies strict_ns everywhere; read routes must not create namespaces when strict_ns=false as designed.
- **Verification:** Send claim/publish/snapshot/delta requests for many unknown namespaces under default and strict_ns=true configs; assert namespace count/memory stays bounded, unknown ns returns 404/empty per design, and no new NsState is inserted on snapshot/delta read-only paths.

### R08-F18: SE-02 strict_parse boundary is a no-op by default: non-canonical keys and invalid lengths/classes/durability enter NsState, and strict_would_reject_total is absent

- **Severity:** high
- **Category:** state/security
- **Confidence:** high
- **Claim:** validate_key_strict returns Ok immediately whenever strict_parse=false (the default), so API claim/publish accept arbitrary key strings; state publish/claim don't validate key canonicality, row len, class/durability enums, or seg/mac fields; no strict_would_reject_total metric or skipped-element path exists.
- **Evidence:** crates/kvs3-kvcat/src/api.rs:504-516 early return when !strict_parse; features.rs:319 default strict_parse=false; crates/kvs3-kvcat/src/state.rs:853-867 constructs Obj from unvalidated meta and state.rs:2860-2879 passes every meta to insert_present; grep finds no strict_would_reject implementation.
- **Impact:** Under the default configuration, arbitrary non-canonical keys and attacker-controlled len/class/durability values enter the directory and persisted state; len directly corrupts present_bytes/tomb_bytes and GC/TTL accounting, and non-canonical keys later fail object-key parsing in GC (delete_key_rejected) leaving poisoned directory entries. Design SE-02 says both modes must keep non-canonical keys out of the directory (strict rejects; non-strict skips elements and counts strict_would_reject_total).
- **Recommended fix:** Validate all request items in the state boundary before mutation in both modes; in strict_parse=true return 400 and leave state unchanged, in false skip invalid elements and increment strict_would_reject_total; enforce row_bytes, enums, seg/mac emptiness/ownership.
- **Verification:** With default strict_parse=false, publish/claim key "foo", len=u32::MAX, unknown class; assert no NsState entry is created and strict_would_reject metric increments. With strict_parse=true assert 400 and state unchanged.

### R08-F19: Timeline history/fork_seq is never populated in production, register ignores request timeline, and delta lacks the safe_seq timeline check

- **Severity:** medium
- **Category:** protocol/state
- **Confidence:** high
- **Claim:** Production lease acquisition sets st.timeline directly and never calls record_timeline, so timeline_history stays empty and safe_seq_for returns 0; RegisterResponse always uses safe_seq_for(0) ignoring RegisterRequest.timeline; the delta handler only checks timeline_acceptable (which accepts any timeline when history is empty) and delta_wire has no client timeline/since>safe_seq check.
- **Evidence:** crates/kvs3-kvcat/src/main.rs:291-294 sets writer_epoch/timeline without record_timeline; state.rs:1737-1790 history/safe_seq functions; grep record_timeline only state.rs:1737 and tests/state.rs:1413-1414; state.rs:3265-3272 RegisterResponse fork_seq: safe_seq_for(0); api.rs:424-455 delta timeline check only timeline_acceptable; state.rs:2666-2681 delta_wire checks only since vs log_floor/seq.
- **Impact:** The CP-11/X-14 timeline contract is not enforced: after a writer-epoch switch, heartbeat/register return fork_seq=0 instead of the per-client safe fork boundary, and delta returns 200 with the new timeline instead of 410 timeline_changed when since exceeds safe_seq. Engine replay-ring behavior and AV-07 reconnect replay rely on this boundary; currently engines may over-replay or unnecessarily reload, and the protocol cannot distinguish skipped generations as designed.
- **Recommended fix:** Call record_timeline on every timeline transition/recovery (with fork_seq), use RegisterRequest.timeline to compute register fork_seq, pass client timeline into delta and return 410 timeline_changed when since > safe_seq; add tests for adjacent/skipped/multi-generation switches.
- **Verification:** Set timeline/record history, then call delta with an old timeline and since above safe_seq; assert 410 timeline_changed (not 200), and assert register with req.timeline returns the appropriate fork_seq. Test heartbeat when timeline==client timeline vs newer.

### R08-F20: CP-13 namespace lifecycle (freeze/7-day restore/purging) is dead code; GC reclaim removes namespaces directly and leaves v2 metadata behind

- **Severity:** medium
- **Category:** gc/lifecycle
- **Confidence:** high
- **Claim:** lifecycle.rs defines Life/can_freeze/frozen_expired/shard_prefix but has only unit-test callers; gc_tick's reclaim_namespaces still immediately removes any empty idle namespace after deleting only v1 snap-latest/state-latest, without freeze, 7-day retention, purging state, or v2 MANIFEST/checkpoint/WAL cleanup.
- **Evidence:** crates/kvs3-kvcat/src/gc.rs:302-380 reclaims candidates by objs/claims/idle and deletes only snap_key/state_key, then removes ns; crates/kvs3-kvcat/src/lifecycle.rs:1-65 has no production callers; grep Life/can_freeze only lifecycle.rs/tests.
- **Impact:** CP-13-T3/T4/T7 lifecycle semantics are absent: empty namespaces vanish immediately instead of freezing with a 7-day restore window, deletion failures cannot transition through Purging/Frozen, and in state_format=v2 reclaim removes the in-memory namespace while leaving MANIFEST/shards/WAL so restart reloads the namespace. v2 reclaim can also resurrect stale shard data (combined with empty-shard persistence).
- **Recommended fix:** Wire lifecycle state machine into boot/reconcile/GC: freeze empty idle namespaces, purge all metadata families under the persistence lock with Frozen fallback, retain for 7 days, and handle v2 prefix/delete semantics; remove reclaim or make it call the new lifecycle purge.
- **Verification:** Tests: freeze idle ns then register/restore before day 7 and after day 8; inject metadata delete AccessDenied -> Frozen/not removed; state_format=v2 reclaim empty ns then restart and assert it does not reappear and prefix is empty.

### R08-F21: Tests encode legacy behavior and omit the new R5 paths, producing false-green coverage for the above defects

- **Severity:** medium
- **Category:** test-quality/false-green
- **Confidence:** high
- **Claim:** tests/reconcile.rs asserts immediate physical deletion of invalid-metadata objects (opposite of CP-12/CP-13 state-machine behavior); tests/persist2_runtime.rs tests v2 roundtrip through load_all_persisted_checked (old loader) rather than boot::load_ns_boot_once/boot::run_boot, never damages WAL, and only persists nonempty single shard; tests/verify.rs tests only pure Reporter; shares tests never cover get_total=0 with put_total>0; and no test covers GC audit/quarantine bypass, GC-republish race, verify generation race, or truncated tombstone restoration.
- **Evidence:** crates/kvs3-kvcat/src/tests/reconcile.rs:58-79 expects `r.deleted == 2` and objects gone; tests/persist2_runtime.rs:142-163 uses `load_all_persisted_checked` and asserts loaded seq equality; tests/verify.rs:1-29 only tests Reporter; tests/shares.rs:273-309 tests put permits only with get_total=56; tests/gc.rs has no concurrent publish or quarantine/audit-delete assertion.
- **Impact:** `cargo test -p kvs3-kvcat --lib` passes all 173 tests while the implementation still performs the legacy blind delete, dead verify isolation, broken put-permit config, and v2 replay defects. The suite would mask regressions and gives a misleading green signal for the claimed P1-P3 closure.
- **Recommended fix:** Replace legacy-behavior assertions with design-matching tests (or remove them until implemented), add integration tests for each fix above using production boot/reconcile/GC entry points, and include negative tests for audit/quarantine, stale verify, duplicate claims, strict_parse=false, and v2 WAL damage/overlap/empty-shard recovery.
- **Verification:** Run the expanded tests after implementing fixes; confirm each new test fails on c207e92 (e.g. gc audit/quarantine delete, reconcile 404 rewrite race, verify body corruption with matching metadata, shares get=0/put>0, v2 WAL transient error).

## Rejected / uncertain
- NsState::set_log_capacity (state.rs:330-335) pops log entries without advancing log_floor, which can make delta(since) silently empty instead of 410 after shrinking capacity; boot's load_ns_boot_once currently resets the log after seq rotation so reachability is limited to load_all_persisted_checked or future callers; lower priority than reported delta/cap issues.
- features.max_objects and WRITE_GATE_OBJECTS are parsed/defined but never enforced or set anywhere in kvcat src (features.rs:121, state.rs:1554); likely CS-04 scope and might be covered by another reviewer.
- ClaimTable::tentative_segments can exceed max_keys when one contiguous group has rows > remaining max_keys (claims.rs:486-510 checks total_rows >= max_keys before adding the whole group); affects response size bounds but not state correctness.
- persist2/runtime.rs and snapshot.rs v2 paths are only used when state_format is shadow/v2; current state_format default is v1, so v2 replay bugs require non-default configuration (still reported because handoff claims CP-10/CP-11 implemented and tests exercise v2).
