# Reviewer R09 — kvcat persistence v1/v2, MANIFEST/WAL/checkpoint, boot/config

**Overall:** The v1 persistence path is substantially present, but v2 persistence/recovery is only a disconnected checkpoint snapshot layer: live mutations do not produce v2 WAL/FENCE records, shadow comparison/promotion/freeze is absent, and several recovery/CLI paths silently ignore damage or drop data. Many of the persist2 unit tests are shallow or false-green (e.g., the 'v2 boot/list' test actually loads v1 state-latest). Config validation misses CS-04 requirements.

**Scope:** kvcat persistence v1/v2: crates/kvs3-kvcat/src/{snapshot,boot,config}.rs, crates/kvs3-kvcat/src/persist2/{format,codec,wal,fence,io,runtime}.rs, tests persist2_*/snapshot/config, docs/config-reference.md, dev-docs/review_r5/{R5_DEV_PLAN.md,design/catalog.md,design/tier-policy.md}

## Checks performed
- Read all files in scope with nl/sed/grep at HEAD c207e92; clean tree confirmed via git log
- grep -rn for append_wal|flush_journal|fence_ns|REC_PUT|REC_TOMB outside persist2/tests: no production callers
- grep for manifest.prev, manifest.role/life/truncated, v1-frozen, promote_refused, shadow_mismatch: relevant fields unused/unimplemented
- cargo test -p kvs3-kvcat --lib persist2 -- --test-threads=1: 11 passed (shallow codec/roundtrip tests; no boot/damage/CLI tests)
- Compared implementation against R5_DEV_PLAN §3.2(4), design/catalog.md CP-10/CP-11 and design/tier-policy.md CS-04

## Findings

### R09-F1: No production code writes v2 WAL records, FENCE records, or shadow comparisons; v2 writes are full-state checkpoint snapshots only

- **Severity:** high
- **Category:** v2-persistence-write-path
- **Confidence:** high
- **Claim:** In production (non-test) code, none of append_wal, flush_journal, or fence_ns is called; the only v2 write path is snapshot.rs persist_v2_ns(), which rewrites full-state checkpoints. No publish/delete/tombstone/heat mutation emits a v2 WAL record, and no code performs CP-11 shadow digest comparison or promotion.
- **Evidence:** crates/kvs3-kvcat/src/snapshot.rs:659-707 persist_v2_ns only calls V2Runtime::open and checkpoint_shard; grep repo (excluding target and tests/persist2*) finds append_wal only in persist2/runtime.rs:146 and tests/persist2_runtime.rs, flush_journal only runtime.rs:196 and test, fence_ns only persist2/fence.rs:108 with zero callers; state.rs imports no persist2 types; no shadow_mismatch/promote_refused/v1-frozen symbols exist (grep).
- **Impact:** state_format=shadow/v2 does not get CP-10's <=1s group-commit WAL, WAL-based RPO, FENCE/timeline records, or CP-11 shadow verification/promotion. A crash after a publish and before the next persist cycle loses the change in v2 (v2 has no WAL), and shadow mode cannot detect divergence; handoff's claim that CP-10/CP-11 are implemented is not supported by the live call graph.
- **Recommended fix:** Wire v2 Journal/FENCE emission into the state mutation Commit path (or clearly gate state_format=shadow/v2 until it is wired), call fence_ns/timeline update on takeover, and implement per-shard shadow digest comparison and promotion in the persistence loop. Add end-to-end tests that mutate state and recover solely from v2 MANIFEST/checkpoint/WAL.
- **Verification:** grep -rn 'append_wal\|flush_journal\|fence_ns\|shadow_mismatch\|promote_refused' crates/kvs3-kvcat/src --include='*.rs'; publish a key under state_format=v2, crash before persist_v2_ns, recover_v2, observe key missing and no v2/wal object created.

### R09-F2: persist_v2_ns skips empty shards, leaving stale MANIFEST checkpoint references that resurrect purged objects

- **Severity:** high
- **Category:** data-integrity
- **Confidence:** high
- **Claim:** persist_v2_ns groups current objects by shard and continues past every empty shard without clearing its ShardRec; recover_v2 loads whatever checkpoint the MANIFEST still references, so objects purged from a shard (including a completely emptied namespace) are restored on recovery.
- **Evidence:** crates/kvs3-kvcat/src/snapshot.rs:692-705: `for (shard, list) in shards.iter().enumerate() { if list.is_empty() { continue; } rt.checkpoint_shard(...) }`; state.rs:739-769 purge() removes the object from st.objs; runtime.rs:563-575 recovery inserts every record from manifest.shards[shard].e/s checkpoint; runtime.rs:282-287 recompute_wal_floor tracks only shards that were checkpointed.
- **Impact:** After GC purges the last key in a shard (or all keys in a namespace), the next v2 persist leaves the old ShardRec pointing to a checkpoint containing the deleted keys. recover_v2 / export-v1 resurrects them; because no v2 WAL is written, there is no PURGE record to undo it. Data-integrity violation and possible tombstone/object mismatch.
- **Recommended fix:** Checkpoint all 256 shards, including empty ones (n=0, base_seq=current seq) so each ShardRec is overwritten with an empty checkpoint, or explicitly encode tombstones/purges in WAL. Add a test: persist shard with key, purge key, persist_v2_ns, recover_v2 and assert key absent.
- **Verification:** Unit test using MemoryStore: publish key in shard X, persist_all, purge key via NsState::purge, persist_all again, recover_v2 and check records does not contain the key.

### R09-F3: persist_v2_ns rewrites all 256 shards/manifest every incremental cycle with non-deterministic checkpoint ordering

- **Severity:** high
- **Category:** performance/atomicity
- **Confidence:** high
- **Claim:** persist_incremental_all calls persist_v2_ns even when persist_incremental_ns_locked returns Skip (no v1 changes), and persist_v2_ns reopens V2Runtime (full LIST of v2/wal/) then calls checkpoint_shard for every non-empty shard, each of which commits MANIFEST. Checkpoint bodies encode recs in HashMap iteration order, so reusing the same (writer_epoch, base_seq) key after a restart can conflict with different bytes and return an error.
- **Evidence:** crates/kvs3-kvcat/src/snapshot.rs:777-796 (else-if after Ok branch, including Skip, calls persist_v2_ns), snapshot.rs:659-705, runtime.rs:68-82 (open lists all v2/wal/ objects each call), runtime.rs:226-279 (checkpoint_shard writes then commit_manifest at line 278), runtime.rs:245 encode_checkpoint(recs); ns_state_to_recs runtime.rs:963-970 iterates HashMap st.objs, so serialized order depends on RandomState; checkpoint_shard runtime.rs:250-262 errors when existing bytes differ. Key includes writer_epoch/base_seq; v2 boot does not rotate seq (snapshot.rs:1869-1886 returns early), so base_seq can repeat across restarts.
- **Impact:** In shadow/v2 mode, every 30s persist cycle issues roughly 256 checkpoint PUT/CAS attempts, 256 MANIFEST conditional PUTs, and 256 manifest-copy PUTs per namespace even when unchanged (design: one shard per ~16s, one manifest per full round). It also performs a full LIST of v2/wal/ per cycle. After restart, repeated epoch/base_seq with a different HashMap iteration order makes checkpoint_shard return 'occupied with different bytes', turning persistence into repeated errors. Write amplification and meta-bucket load far exceed CP-10 bounds.
- **Recommended fix:** Call persist_v2_ns only when the namespace is dirty, implement the 256-shard rotation schedule (ckpt_round_s) with at most one shard per interval, cache the V2Runtime/wal position instead of re-opening/LISTing each cycle, and sort checkpoints by key (BTreeMap/order-independent encoding) before encoding. Reuse existing manifest entry without commit when nothing changed.
- **Verification:** Instrument persist_incremental_all with state_format=shadow and an idle namespace over two ticks and count PutObject/CAS calls (expect 0 after first cycle; current code ~768 per ns per tick); or restart a v2 namespace and observe checkpoint_shard returns Err on identical state with different HashMap order.

### R09-F4: MANIFEST CAS conflict retry drops local checkpoint/role/writer updates and can adopt another writer's manifest as success

- **Severity:** high
- **Category:** concurrency/data-integrity
- **Confidence:** high
- **Claim:** When commit_manifest sees Conflict/Missing, it overwrites self.manifest with the remote manifest cur and then calls commit_manifest_with, which clones self.manifest (now remote, without the caller's pending shard/role/writer_epoch changes) and writes that as the next generation. It also returns Ok when cur.generation == next.generation && cur.writer_epoch == next.writer_epoch without comparing content, so a competing writer's same-generation manifest is adopted while the caller believes its own update was committed.
- **Evidence:** crates/kvs3-kvcat/src/persist2/runtime.rs:301-397: line 305 `let mut next = self.manifest.clone()` holds local changes; conflict branch lines 360-365 returns Ok on generation+epoch match without comparing cur body; lines 370-372 `self.manifest = cur`; line 387 calls commit_manifest_with; runtime.rs:392-398 clones `self.manifest` and discards pending `next`; the `for _ in 0..4` loop always returns at line 387 (dead loop); commit_manifest also increments generation at line 303 before outcome.
- **Impact:** A transient CAS conflict (stale ETag, timeout/retry, second writer) during checkpoint_shard loses the ShardRec update, and checkpoint_shard returns Ok, so the MANIFEST never references the newly written checkpoint. On restart recovery uses the old shard state. Fence/role changes made before commit_manifest can similarly be silently dropped. A same-generation competing write can also be mistaken for ours.
- **Recommended fix:** Keep the pending manifest locally; on conflict re-read cur, verify it is our write by comparing a content hash or full expected body, re-apply pending field updates onto cur, and loop bounded retries using put_if_match with the new ETag. Never replace self.manifest with cur before preserving pending updates.
- **Verification:** Unit test with a store wrapper that returns Conflict once on first MANIFEST put (e.g., simulating a competing generation+1 with same epoch); call checkpoint_shard and assert manifest.shards[shard] still updated after commit. Inspect current code path: cur lacks shard entry and commit_manifest_with writes remote clone.

### R09-F5: recover_v2 silently ignores missing/corrupt fallback shards; manifest.prev is never populated so the 4-generation fallback is dead

- **Severity:** high
- **Category:** recovery/data-integrity
- **Confidence:** high
- **Claim:** For a ShardRec with n>0 whose checkpoint key returns 404, recover_v2 loops over manifest.prev (always empty because no code ever updates prev) and ignores the recovered=false result; it continues as if the shard were empty, without returning an error, setting fork_seq=0/truncated, or trying the retained manifest copies. Corrupted checkpoints instead return Err and fail the whole namespace.
- **Evidence:** crates/kvs3-kvcat/src/persist2/runtime.rs:576-599 (missing shard fallback; `let _ = recovered;` at line 598); format.rs:173/199 defines prev but only runtime.rs:579 reads it (grep shows no writes); runtime.rs:568-572 decode error propagates; CP-11 §5 design requires old-generation same-shard fallback and otherwise shard-empty + fork_seq=0/truncated.
- **Impact:** A missing shard checkpoint silently drops all objects in that shard from the recovered namespace; because v2 WAL is not written in production there is no later record to restore them. Boot marks the namespace Ready with partial data. Corrupt checkpoint handling fails the entire ns instead of trying prior generations, creating availability loss.
- **Recommended fix:** Maintain manifest.prev (last <=4 retained generations) on every manifest commit and write copies only as required; on shard decode error or 404 search retained manifest generations for that shard, and if none is valid mark the shard empty with truncated/fork_seq=0 and trigger the truncation rewrite path rather than silently continuing.
- **Verification:** Integration test: create v2 manifest with ShardRec n>0, delete the ckpt object, call recover_v2 -> observe Ok with records missing (and prev empty). Add a seed manifest with a previous generation in manifest/ and verify code never reads it because prev is empty.

### R09-F6: Manifest::validate is far weaker than CP-10/CP-11: empty/default manifests and unknown required features are accepted

- **Severity:** high
- **Category:** corrupted-input/format
- **Confidence:** high
- **Claim:** Manifest derives serde(default) and validate() only checks format==2 and serialized size. A MANIFEST `{}` or `{"format":2}` deserializes with empty bucket/ns, shards=[], role=primary, features=[] and validates. validate never rejects min_reader>1, unknown features, mismatched bucket/ns, wrong shards length (256), history>16/prev>4, or invalid role/life. load_manifest does not check bucket/ns identity either.
- **Evidence:** crates/kvs3-kvcat/src/persist2/format.rs:152-176 (serde(default) on Manifest), format.rs:207-216 (validate only format and MANIFEST_MAX_BYTES), format.rs:178-203 defaults (format=2, role=primary, shards=[]), format.rs:287-307 load_manifest only deserializes and validates; design R5_DEV_PLAN §3.2(4) requires validate format/min_reader/features/bucket/ns and unknown features -> Failed.
- **Impact:** A truncated/corrupt/partial MANIFEST is accepted as a valid empty primary namespace (possibly overwriting/failing to recover real data) instead of failing the namespace. Unknown min_reader/features from a future version are loaded and later written back rather than refused, violating the required forward-compat/fencing guard (RC-85). Arbitrary shards length also leads to `shard as u8` wrapping in recover_v2 line 567/570.
- **Recommended fix:** Remove or narrow serde defaults for required fields; validate bucket==expected, ns==expected, min_reader<=1, features subset of supported, role in {primary,shadow}, life valid, shards.len()==256 (or explicit v0 migration), history<=HISTORY_MAX, prev<=4; reject unknown features/min_reader with a distinct error that boot maps to Failed and that disables fallback/persist.
- **Verification:** Unit test deserialize `{}` into Manifest and call validate() (currently Ok); load_manifest with body `{"format":2,"features":["future"],"min_reader":2}` and observe Ok; test shards array with 257 entries through recover_v2 to observe shard cast wrap.

### R09-F7: WAL/checkpoint decoders ignore min_reader and accept unknown record types (including reserved type 8)

- **Severity:** medium
- **Category:** corrupted-input/format
- **Confidence:** high
- **Claim:** decode_wal_body and decode_checkpoint check format and features but never check min_reader; WalRecord::decode accepts any kind and apply_record's catch-all silently ignores unknown kinds, including design-reserved type 8 (RULES was supposed to error on read). CP-10-T1 requires unknown record types/corruptions to error rather than be ignored.
- **Evidence:** crates/kvs3-kvcat/src/persist2/codec.rs:49-55 and 158-164 (no min_reader check); persist2/wal.rs:94-116 (no kind validation); persist2/runtime.rs:788 `_ => {}`; design catalog CP-10 §1 and CP-10-T1.
- **Impact:** Future format segments with min_reader>1 are silently parsed with potentially different semantics, and a WAL containing reserved/garbled record types is accepted as a valid prefix, hiding corruption and allowing incompatible writes to proceed. Type 8 should hard-fail to avoid silently dropping reserved rule semantics.
- **Recommended fix:** Reject hdr.min_reader>1 in both codecs; validate record.kind against known set in decode_wal_body (at least reject 8 and unknown kinds); make apply_record return Result/error for unknown kinds instead of ignoring; add tests for min_reader=2 and kind 8.
- **Verification:** Construct WalHeader{min_reader:2, format:1, features:0} and valid CRC, call decode_wal_body -> currently Ok; create WalRecord{kind:8} encoded and decode -> currently Ok, apply_record -> no-op.

### R09-F8: v2 damaged WAL is treated as healthy: damaged_wal ignored by boot, no truncation/readonly rewrite/fork reset; gap lookahead only checks one id

- **Severity:** high
- **Category:** boot-gating/recovery
- **Confidence:** high
- **Claim:** recover_v2 records damaged_wal when read_wal returns Damaged, but load_ns_boot_once's v2 branch always returns BootLoadOutcome{truncated:None, wal_present:false, wal_replayed:false} on Ok(loaded), so the boot gate goes Ready without CP-11's truncated/ReadOnly rewrite, fork_seq=0, new timeline, or retention of damaged segment. read_wal's 404 gap detection only checks id+1, so a missing id whose successors id+1 and id+2 are both absent is declared Clean and later segments are silently lost.
- **Evidence:** crates/kvs3-kvcat/src/snapshot.rs:1869-1891 (v2 Ok branch ignores loaded.damaged_wal; truncated always None); persist2/runtime.rs:611-637 (damaged_wal field); persist2/io.rs:296-307 (only `self.paths.wal(id + 1)` look-ahead; design CP-11 §5 requires checking 64 successors and truncating at n-1); design CP-11 §5 truncation lifecycle.
- **Impact:** A corrupt/missing v2 WAL prefix is silently accepted as a normal Ready namespace; engines may continue on a forked timeline without fork_seq/timeline change, and late-arriving data after a >=2-id gap is silently discarded. The loaded.damaged_wal flag is only surface for CLI verify-shadow and is not actionable there either.
- **Recommended fix:** Propagate damaged_wal/read_wal reason into BootLoadOutcome.truncated (and ns_state.truncated) and implement the truncated ReadOnly rewrite path (new timeline/fork_seq=0, 256-shard rewrite, retain damaged segment 7 days); look ahead at least 64 ids per CP-11 §5 and classify only all-404 as clean end.
- **Verification:** Unit test recover_v2 with a corrupt WAL segment between valid segments: current result Ok with damaged_wal true, load_ns_boot_once returns truncated None; boot gate becomes Ready. Test gap id n missing, n+1 missing, n+2 present: read_wal returns Clean next_id=n, losing n+2.

### R09-F9: apply_record replay ignores seq gates for PURGE/RESET/DESCRIPTOR, creates orphan TOMBs, and FENCE does not update writer_epoch/timeline

- **Severity:** medium
- **Category:** replay-correctness
- **Confidence:** high
- **Claim:** REC_PURGE status 0..2 unconditionally removes a key without comparing rec.seq to entry.mod_seq; REC_RESET clears the whole map without seq/barrier semantics; REC_TOMB creates a new entry for any missing key regardless of reason (design only creates for orphan reason); REC_FENCE appends history but never updates manifest.writer_epoch, timeline, or fork_seq. Combined with wal_floor remaining at its initial value while any shard is empty, old WAL records can be replayed over newer checkpoint state.
- **Evidence:** crates/kvs3-kvcat/src/persist2/runtime.rs:660-681 (TOMB entry.or_insert default for every reason), 697-729 (PURGE remove at 711-714 no seq check; status3/4 sets mod_seq without seq comparison), 766-773 (DESCRIPTOR/RESET no seq), 775-787 (FENCE only history), 282-287 recompute_wal_floor leaves floor unchanged while any shard s==0; design CP-11 §1 replay rules.
- **Impact:** Replaying a retained old WAL after a newer checkpoint can delete re-created objects (old PURGE/RESET) or resurrect tombstones for never-present keys. On recovery manifest.writer_epoch/timeline remain stale, breaking fencing/timeline semantics expected by AV-04/CP-11.
- **Recommended fix:** Apply the design rule `rec.seq <= obj.mod_seq` before every per-key mutation including PURGE/RESET (track a manifest/log floor); make RESET a barrier that sets log floor and clears only entries with mod_seq < rec.seq; only create TOMB entries when reason==TOMB_ORPHAN; update writer_epoch/timeline/fork_seq on FENCE replay.
- **Verification:** Unit test: checkpoint object at mod_seq=10, then feed a WAL PURGE record with seq=5 status 0 -> current apply_record removes it. Feed TOMB for absent key reason=1 -> current creates record.

### R09-F10: ObjRec mapping and export_v1_json lose segment references, MAC, flags/gen and truncate seg_off; export uses fixed state_id=1

- **Severity:** high
- **Category:** data-integrity/rollback
- **Confidence:** high
- **Claim:** obj_to_rec always sets seg_ref=0, gen=0, drops MAC/flags (tomb reason/unrevivable/recheck), stores o.seg name nowhere, and truncates byte offset o.seg_off to u16 into seg_row. rec_to_obj restores seg="", seg_off=r.seg_row (byte offset becomes row), mac=""; export_v1_json hardcodes seg="", seg_off=0, mac="" and state_id=1 for every exported object/namespace.
- **Evidence:** crates/kvs3-kvcat/src/persist2/runtime.rs:914-961 obj_to_rec (flags only FLAG_SEG_REF at 939-942, gen:0 951, seg_ref:0 958, seg_row=o.seg_off.min(65535) 959); runtime.rs:973-1013 rec_to_obj (seg String::new 1008, seg_off=r.seg_row 1009, mac empty 1010); runtime.rs:863-877 export_v1_json hardcodes seg/seg_off/mac; runtime.rs:888 state_id=1; design CP-11 §10 requires new state_id and full HEAD fields.
- **Impact:** Any v2 checkpoint/recovery or export of segment-packed or MAC-enabled objects turns them into legacy row objects with wrong offsets/empty MAC/segment, so readers cannot locate/validate the data. Tombstone unrevivable/recheck/tomb-reason semantics are lost across v2 recovery, enabling deleted objects to be resurrected. Exporting repeatedly with fixed state_id=1 can also collide with existing v1 WAL/base state incarnation.
- **Recommended fix:** Define an actual segment table/SEG_NEW handling and map Obj.seg name/seg_off to seg_ref/seg_row (keeping u32 offset precision), persist MAC/flag bits/gen, and reconstruct seg/mac/flags in rec_to_obj. In export_v1_json use a fresh_state_id() and preserve segment/mac fields; add round-trip tests with seg objects, MAC, and tomb flags.
- **Verification:** Unit test: Obj with seg="seg/...", seg_off=100000, mac="kid:mac", publish -> ns_state_to_recs -> rec_to_obj: observe seg empty, seg_off equals truncated u16 (34464). export_v1_json -> run serialized JSON through decode_state_body and check seg/mac and state_id uniqueness.

### R09-F11: export-v1 CLI does not enforce lease/confirm-bucket/target/head-limit/readback and never demotes MANIFEST to shadow

- **Severity:** high
- **Category:** cli/rollback
- **Confidence:** high
- **Claim:** run_cli export-v1 never checks LEASE is released; --force bypasses bucket confirmation instead of still requiring matching --confirm-bucket; --target is not parsed at all; there is no 64MiB target=head limit, no readback verification (exit 70), no MANIFEST role=shadow update after export, and --dry-run is ignored (write still happens). It writes state-latest unconditionally via put_opts and leaves existing v1 WAL/snapshot objects.
- **Evidence:** crates/kvs3-kvcat/src/main.rs:44-92 arg parser lacks --target; main.rs:910-999 export-v1: line 911 condition `if !bucket_arg.is_empty() && bucket_arg != cfg.s3_bucket && !force` lets --force skip mismatch/missing confirm; no LEASE read; lines 971-979 unconditional put_opts; no size check or readback; no manifest update; cli_dry_run unused for export-v1. runtime.rs:841-896 export JSON uses state_id=1.
- **Impact:** Operators can corrupt an online namespace's v1 state while an active writer holds the lease, or export with mismatched bucket when using --force, violating CP-11 §10's safety contract. After export, MANIFEST remains role=primary so a subsequent v2 boot still loads v2 instead of the exported v1; target=head can write an unreadable >64MiB state; stale v1 WAL segments are not cleaned and may interact with fixed state_id=1.
- **Recommended fix:** Implement CP-11 §10: read LEASE and refuse unless released (unless --force with matching --confirm-bucket), parse --target r5.1|head, reject >64MiB for head with exit 78, verify readback (exit 70), set MANIFEST role=shadow on success, honor --dry-run, and clean/freeze v1 WAL objects. Add CLI integration tests against MemoryStore.
- **Verification:** Run `kvcat export-v1 --ns n --target r5.1` -> current binary exits 2 unknown argument. Run with --force and wrong --confirm-bucket -> current code permits write; with lease active -> no LEASE check; inspect MANIFEST role after successful export -> unchanged.

### R09-F12: verify-shadow --all is a no-op false-green and verify-shadow never compares digests

- **Severity:** medium
- **Category:** test-quality/cli
- **Confidence:** high
- **Claim:** verify-shadow sets namespaces=vec![] when --all is given, so the loop performs no work and returns 0 with no output. For a named ns it only calls recover_v2 and prints ok/damaged_wal; it never loads v1 or computes per-shard shadow digests, never exits 70 on mismatch, and exits 0 even when loaded.damaged_wal is true.
- **Evidence:** crates/kvs3-kvcat/src/main.rs:872-908: lines 873-875 `if all { vec![] }`, loop 881-907, line 898 prints damaged_wal but always exit 0; no list_persisted_namespaces_checked call, no diff_shards/commit comparison; persist2/runtime.rs:814-832 diff_shards exists but no production caller.
- **Impact:** CI/operator shadow verification can report success while checking nothing (--all) or while v2 is damaged/diverged; the R5.2/CP-11 gate 'shadow digest difference 0' has no working verifier. False-green evidence for deployment decisions.
- **Recommended fix:** When --all, list v2 namespaces (with pagination) like export-v1; for each, load both v1 state and v2 recovery at a fixed seq, compute the 256 shard digests/compare, print per-shard mismatches, and exit 70 on any mismatch or damaged WAL; add tests for both --all and mismatch paths.
- **Verification:** Run `kvcat verify-shadow --all` with a populated meta bucket -> observe no JSON lines and exit 0; run `verify-shadow --ns n` with a corrupt WAL segment -> observe `damaged_wal:true` but exit 0.

### R09-F13: v2 boot classifies transient recovery errors as permanent Failed and skips v1-path seq rotation/truncation handling

- **Severity:** high
- **Category:** boot-gating
- **Confidence:** high
- **Claim:** load_ns_boot_once v2 branch maps every recover_v2 error except the literal 'no v2 MANIFEST' to BootLoadErr::Failed, including single-attempt transient GET/LIST failures from recover_v2/load_manifest/io.get_bytes; CP-11 requires timeouts/5xx/connection/403 to retry while Loading, never Failed. On success the v2 branch returns early before seq rotation, reset_log, snapshot/filter clearing and truncated handling that the v1 path performs (snapshot.rs:1977-1985).
- **Evidence:** crates/kvs3-kvcat/src/snapshot.rs:1869-1891 (Err(e) if !e.contains("no v2 MANIFEST") => Failed; Ok branch returns at 1881-1886 with truncated None); persist2/runtime.rs:568 `io.get_bytes(...).await.map_err(...)?` single attempt; format.rs:294-302 any non-200 status returns Err; persist2/io.rs:396-410 maps any non-200 to StoreError; boot.rs:262-305 retries Failed only every 60s and marks ns failed, while snapshot.rs:1977-1985 does seq rotation only on v1 path.
- **Impact:** A transient S3 timeout/5xx during v2 recovery permanently marks the namespace Failed (503) until a 60s retry loop, instead of staying Loading with backoff. V2 namespaces also boot with unrotated seq and unreset log; combined with manifest.fork_seq never updated, old engines/checkpoints have no CP-02 §6 rotation protection. loaded_to_ns_state also ignores manifest.truncated/life/role (runtime.rs:1015-1035), so a truncated/frozen/purging namespace reports healthy Ready.
- **Recommended fix:** Have recover_v2 return structured errors distinguishing transient (timeout/5xx/403/connection/list) from corrupt/fatal-incompatible; map transient to BootLoadErr::Transient and retry with backoff while Loading; apply seq rotation/reset on v2 boot or implement the CP-11 timeline/fork contract; propagate manifest.truncated/life/role into NsState/gating.
- **Verification:** Unit test with a store wrapper returning 503 on first v2 MANIFEST GET: current load_ns_boot_once returns BootLoadErr::Failed. Compare seq after v1 vs v2 boot (v1 seq += ~1e9/now_ms*1000, v2 seq unchanged).

### R09-F14: state_format switching, role/life checks, promotion, v1 freeze and v2-only/v1-only guards are not implemented

- **Severity:** high
- **Category:** migration/compatibility
- **Confidence:** high
- **Claim:** CP-11 §8's format-switch matrix is absent: load_ns_boot_once never inspects MANIFEST.role/life/truncated; persist_v2_ns simply sets role to 'primary' for state_format=v2 without loading/comparing digests (and sets 'shadow' for shadow mode even if existing manifest is primary); there is no v1-frozen copy/delete; a namespace with MANIFEST primary is not Failed when config is v1/shadow, and a v1 config namespace listed only via v2/MANIFEST (state-latest absent) loads as an empty NsState and can later persist over it.
- **Evidence:** crates/kvs3-kvcat/src/snapshot.rs:1869-1893 (v2 branch only checks state_format string; no role/life/truncated checks); snapshot.rs:683-691 (want_role primary/shadow and unconditional commit); snapshot.rs:1919-1934 (v1 branch 404 primary+legacy -> NsState::default()); runtime.rs:1015-1035 loaded_to_ns_state ignores manifest.role/life/truncated; grep for v1-frozen/promote_refused/shadow_mismatch in crates/kvs3-kvcat/src returns nothing; boot.rs:246-305 no promotion logic.
- **Impact:** Premature or stale v2 promotion can serve unverified shadow data; reverting config to v1 can serve stale/missing v1 state or empty namespace instead of failing with the required export-v1 instruction; no v1 freeze means old binaries can read stale state after v2 becomes primary. Violates CP-11 §8, RC-85/AV-12 compatibility gates.
- **Recommended fix:** Implement the CP-11 §8 state matrix table (load both sides when needed, compare 256 digests at common seq before promoting, CAS role, freeze v1 to kvcat-meta/{bucket}/v1-frozen/{ns} then delete, fail ns if v1/shadow sees role=primary or unknown features, handle v2+no manifest+v1 as shadow then promote). Add migration tests CP-11-T6/T7/T8.
- **Verification:** Create v2 manifest role=shadow and boot with state_format=v2 -> current loads and serves it Ready (no compare/promotion refusal). Set config state_format=v1 with only v2/MANIFEST present -> current boot loads empty NsState; inspect snapshot.rs:1869/1919.

### R09-F15: Legacy namespace discovery both suppresses mixed legacy namespaces and imports all legacy namespaces without ownership verification

- **Severity:** medium
- **Category:** migration/data-integrity
- **Confidence:** high
- **Claim:** list_persisted_namespaces_checked only scans legacy kvcat-meta/{ns}/state-latest.zst when the new-format out list is completely empty. Thus once any new-format namespace exists, pre-existing legacy namespaces are silently never listed/loaded (mixed migration loses them); when none exist, it imports every legacy namespace in the shared meta bucket without the CP-11 §9 ownership HEAD check against this data bucket, solidifying foreign model namespaces (RC-91).
- **Evidence:** crates/kvs3-kvcat/src/snapshot.rs:1339-1370 (`if out.is_empty() { ... legacy list ... }`), no HEAD ownership probe in this function or load_ns_boot_once; design CP-11 §9 (only consider legacy layout if bucket partition has neither v1 nor v2; verify up to 8 Present keys via HEAD; report legacy_ns_unowned).
- **Impact:** Mixed v1/new-layout buckets can silently drop legacy namespaces from boot; a shared meta bucket used by multiple models imports all legacy namespaces into the current bucket and then persists copies under kvcat-meta/{bucket}/{ns}, causing cross-model catalog contamination (RC-91).
- **Recommended fix:** Always list both layouts, then for each legacy-only candidate run the HEAD ownership probe (sample present keys against s3_bucket) and skip/report unowned entries; don't gate legacy listing on out.is_empty(). Add tests with one new-format ns plus one legacy ns and with foreign legacy ns.
- **Verification:** Unit test MemoryStore with kvcat-meta/kv/new-ns/state-latest.zst and kvcat-meta/legacy/state-latest.zst -> list_persisted_namespaces_checked returns only new-ns (current behavior). Add foreign legacy state without matching kv/ objects -> current boot imports and persists it.

### R09-F16: MANIFEST copies are written on every commit without retention/pagination, and copy recovery picks a stale generation after 1000 copies

- **Severity:** medium
- **Category:** recovery/resource
- **Confidence:** high
- **Claim:** write_manifest_copy is called after every successful manifest commit (not hourly, no retention of 4, never updates prev) and returns Ok even when put_new fails or conflicts with different bytes. load_latest_manifest_copy lists at most 1000 keys with no pagination and sorts ascending then reverses over that single page; with >1000 generation copies, S3 returns the oldest first page and recovery chooses generation ~1000 rather than the true latest.
- **Evidence:** crates/kvs3-kvcat/src/persist2/runtime.rs:341-346 (write_manifest_copy on every Written commit), persist2/io.rs:235-245 (write copy swallows errors/conflicts and returns Ok), runtime.rs:494-535 (list max 1000, no next_token loop, sort ascending then rev), format.rs:258-264 copy key per generation; design CP-10 §4 requires hourly copy/retain 4 and prev<=4.
- **Impact:** Unbounded manifest-copy objects accumulate (one per shard commit per persist cycle); once >1000, fallback recovery of a deleted/corrupt MANIFEST silently restores a very old generation with stale shard pointers/wal_floor, causing massive state loss. Swallowed copy failures defeat the 4-generation recovery guarantee.
- **Recommended fix:** Write copies on the hourly cadence or prune to the newest 4 generations, record prev in MANIFEST, propagate copy-write errors, and paginate the manifest listing (or use lexicographically descending/HEAD latest) when selecting recovery copies. Test recovery with >1000 manifest copies and verify the newest is chosen.
- **Verification:** Unit test MemoryStore with manifest copies generations 1..1100 (keys zero-padded hex), delete MANIFEST, call load_latest_manifest_copy -> current code lists first 1000 (gen 1..1000), sorts and picks gen 1000, not 1100. Count copy puts per commit in checkpoint_shard.

### R09-F17: FENCE record encoder/decoder disagrees with the actual WAL record layout used by fence_ns and tests enshrine the wrong length convention

- **Severity:** medium
- **Category:** protocol/codec
- **Confidence:** high
- **Claim:** encode_fence_record sets len=32+holder (including seq/at_ms) and places holder at offset 36, whereas the WAL record layout is type,flags,len,seq,at_ms followed by payload len only; fences written by fence_ns use payload=epoch|nonce|holder (len=16+holder). decode_fence_record rejects real fence_ns records when holder<16 (len<32) and, when len>=32, slices holder as bytes[36..4+len], dropping the first 16 bytes of holder; WalRecord::decode on encode_fence_record output returns payload truncated. The golden test only round-trips the mutually wrong pair.
- **Evidence:** crates/kvs3-kvcat/src/persist2/fence.rs:26-75 (payload_len=8+8+8+8+holder; decode len>=32; holder_bytes=&bytes[36..4+len]), fence.rs:119-130 fence_ns payload epoch|nonce|holder, persist2/wal.rs:80-116 WalRecord layout/decoder, tests/persist2_fence.rs:12-21 asserts len==32+holder and holder at b[36..]; design R5_DEV_PLAN §3.2(4) FENCE payload is new writer_epoch, nonce, holder.
- **Impact:** Any code that uses encode_fence_record output as a WAL record fails decode; any code that decodes a fence_ns-generated WAL record gets BadLength/BadUtf8 or truncated holder, breaking fencing/takeover/quarantine tooling and CP-10-T1 golden compatibility.
- **Recommended fix:** Fix encode_fence_record to emit only the 4-byte record header's len as 16+holder (matching WalRecord::encode) and decode_fence_record to parse through WalRecord::decode / offsets 20..28 epoch, 28..36 nonce, 36..36+holder_len holder; reject holder byte truncation at UTF-8 boundaries; update golden test and add a round-trip where the encoded bytes are parsed via decode_wal_body.
- **Verification:** Encode FenceRecord with holder 'x' via encode_fence_record then call WalRecord::decode -> error payload truncated; build WalRecord{REC_FENCE, payload=epoch|nonce|holder} via WalRecord::encode and call decode_fence_record -> BadLength (holder len <16) or truncated holder.

### R09-F18: V2Runtime::open/recover reset prev_crc and next_wal incorrectly and ignore WAL LIST/floor errors

- **Severity:** medium
- **Category:** concurrency/recovery
- **Confidence:** high
- **Claim:** open always initializes prev_crc=0 even when existing WAL segments are present, and when max_existing is Some it sets next_wal=max+1 ignoring a higher manifest.wal_floor; list_max_wal_id returns None on any LIST error/non-200, silently treating existing WAL as absent. recover_v2 on WalEnd::Damaged sets next_wal=last_good+1 (which is the damaged segment id, not max_seen+1) and prev_crc=0. read_wal requires h.prev_crc == previous segment crc for every id>floor, so any segment appended after open/recovery inherits prev_crc=0 and breaks the chain.
- **Evidence:** crates/kvs3-kvcat/src/persist2/runtime.rs:80-82 (list before manifest; next_after), 122-137 (next_wal ignores manifest.wal_floor when max_existing is Some; prev_crc:0 line 136), 460-474 (list errors -> None), 620-623 (Damaged returns last_good+1, 0); persist2/io.rs:272-280 (prev_crc chain check), 286-294 last_good=id-1.
- **Impact:** Reopening an existing namespace (each persist_v2_ns call) and appending any WAL segment produces a segment whose header prev_crc=0; recovery from floor later marks it Damaged and discards it. A transient LIST error during open picks wal_id=1/floor and collides with existing WAL (Occupied error) or violates floor. Damaged recovery cannot resume cleanly at max id+1.
- **Recommended fix:** On open/recovery derive next_wal=max(wal_floor, max_existing+1), read the last WAL segment to recover its tail crc, and make list errors return Err (retry) instead of None; on Damaged compute max_seen+1 and tail crc of last_good, retaining damaged ids. Add reopen-append-recover tests.
- **Verification:** Unit test MemoryStore: rt1.open, append_wal segment1, drop rt1; rt2.open same ns, append_wal segment2; recover_v2/read_wal -> segment2 marked Damaged (prev_crc mismatch). Inject list error in open -> next_wal becomes 1 and append to existing id1 returns Occupied.

### R09-F19: Config validation omits CS-04 temp_grace_s>=60 and max_objects lower bound; config-reference is stale

- **Severity:** medium
- **Category:** config/validation
- **Confidence:** high
- **Claim:** Config::validate does not reject temp_grace_s < 60 (CS-04/CS04-2 requires reject with reason), and features.max_objects is parsed with min 0 instead of design lower bound 10,000. docs/config-reference.md still documents temp_ttl_s=300/temp_grace_s=5 and a validation section without the grace lower bound, while code defaults are 3600/60.
- **Evidence:** crates/kvs3-kvcat/src/config.rs:24-29 defaults (temp_ttl 3600, temp_grace 60), config.rs:448-596 validate has no temp_grace_s check and no max_objects check; crates/kvs3-kvcat/src/features.rs:121-126 FeatureSpec max_objects min 0 and features.rs:421-422 parse_u32_range(...,0,...); tests/config.rs:146-152 parses temp_grace_s=0 as Ok; docs/config-reference.md:356-357 defaults 300/5 and line 400 validation list; design/tier-policy.md:1419,1470,1483 (temp_grace_s<60 reject, max_objects min 10,000, CS04-2).
- **Impact:** Low temp grace values that violate the durability/grace contract are accepted at startup/--check-config, contrary CS-04/CS04-2 and the rollback/upgrade safety requirement; max_objects accepts 0/values below design bound; operators consulting config-reference see wrong defaults and validation behavior. Existing kvcat GC tests construct temp_grace_s=0 directly so they do not catch validate missing rule.
- **Recommended fix:** In Config::validate reject temp_grace_s < 60 with an explanatory error and enforce max_objects >=10,000 (or remove/feature-gate if not yet active); update docs/config-reference.md defaults and validation text; add unit tests for temp_grace_s=59/60 and max_objects bounds through Config::from_toml_str+validate.
- **Verification:** Config::from_toml_str with temp_grace_s=59 then validate() -> currently Ok; add expected Err. Inspect features.rs max_objects spec min=0; deploy template/docs values vs code defaults.

### R09-F20: Non-boot load_all_persisted_checked skips v2-only namespaces and silently ignores WAL LIST/GET errors; v2 load test actually loads v1

- **Severity:** medium
- **Category:** test-quality/loader
- **Confidence:** high
- **Claim:** load_all_persisted_checked lists namespaces from state-latest and v2/MANIFEST, but when state-latest and legacy keys are absent (v2-only namespace) it treats 404 as success/continue and never loads v2. Its replay_wal_for_ns silently returns wal_present=false/replayed=false on LIST/GET failures, marking the base state as fully persisted instead of surfacing truncation. The persist2_runtime test labeled 'Boot/list finds v2 namespace and loads it' only passes because persist_all wrote v1 state-latest, which this loader actually reads.
- **Evidence:** crates/kvs3-kvcat/src/snapshot.rs:1509-1517 (404 => clear/continue; no v2 recover call), snapshot.rs:1112-1130 (WAL list failure -> wal_present false, replayed false), snapshot.rs:1518-1534 decode failures -> failed but v2 not attempted; tests/persist2_runtime.rs:114-162 (persist_all writes v2 and v1; load_all_persisted_checked returns 1 by reading state-latest; only recover_v2 at 145 actually reads v2; assertion st.seq==loaded.last_seq passes coincidentally).
- **Impact:** Any audit or test caller relying on load_all_persisted_checked silently drops v2-only namespaces (e.g., after v1 freeze/removal), and transient WAL LIST/GET failures silently lose WAL changes without truncated marker (RC-81 behavior still present in this API). The test gives false confidence that v2 boot works.
- **Recommended fix:** Make load_all_persisted_checked delegate to state_format-aware load_ns_boot_once or add v2 recovery for 404-v1 namespaces; propagate WAL list/get transient errors as Failed/truncated rather than silently no-WAL; rewrite persist2_runtime test to delete/avoid v1 state-latest and assert v2 records are loaded.
- **Verification:** Test: write only v2 MANIFEST+checkpoint (no state-latest), call load_all_persisted_checked -> current returns 0 loaded/ignores ns. Run persist2_runtime v2_live_persist_and_load_paths with assert that no state-latest exists and observe loader still returns 1 only because it exists.

### R09-F21: takeover_reauthoritative calls persist_state_inner without persist_lock, racing with background persistence/WAL cleanup

- **Severity:** medium
- **Category:** concurrency/lifecycle
- **Confidence:** high
- **Claim:** persist_state_inner documents that the caller must hold state.persist_lock, and persist_all/persist_incremental_ns_locked acquire it; takeover_reauthoritative calls persist_state_inner directly without taking persist_lock. main spawns takeover_reauthoritative asynchronously on lease acquisition while the background persistence loop can also be running persist_all/persist_incremental_all in the same process.
- **Evidence:** crates/kvs3-kvcat/src/snapshot.rs:578-581 comment 'caller must hold persist_lock'; snapshot.rs:1432-1458 calls persist_state_inner at line 1454 without lock; main.rs:295-307 spawns takeover_reauthoritative from lease loop; main.rs:561-604 persistence loop calls persist_all/persist_incremental_all with lock.
- **Impact:** Concurrent takeover rewrite and periodic persist can interleave state-latest conditional PUTs/ETag state, mark clean/dirty state inconsistently, and cleanup_wal_objects can delete WAL segments while another persist is writing/expecting them; takeover may also run before boot has loaded namespaces (namespaces map empty) and then return without reauthoritative reload. Data-integrity/lifecycle race under lease takeovers.
- **Recommended fix:** Acquire state.persist_lock in takeover_reauthoritative (or expose a locked helper), coordinate takeover with boot completion and batch all ns rewrites under one lock; ensure lease state is active before launching takeover and add a concurrency test with lease transition + persist loop.
- **Verification:** Code trace: persist_state_inner callers listed via grep; takeover path lacks lock and is spawned async. Unit test with a paused persist_state_inner holding lock and takeover call concurrently can show overlapping state-key PUT/ETag updates.

## Rejected / uncertain
- Did not report state_format=v2 missing v1 freeze/v1-frozen as a separate item; covered under the format-switch finding. Whether deferral is intentional versus handoff's 'all P1-P3 implemented' is a scope interpretation, but the call graph shows no implementation.
- v1 WAL replay in replay_wal_for_ns intentionally treats list failure as base-state-only per existing tests (tests/snapshot.rs wal_list_failure_uses_base_state); production boot uses replay_wal_boot with retry/truncation. Reported the non-boot API risk but noted the boot path difference.
- Default temp_ttl_s/temp_grace_s in docs/config-reference.md (300/5) vs code (3600/60) may be stale docs from an earlier revision; reported as docs/config mismatch rather than separate runtime bug.
- Did not audit GC/delete state machine or lease implementation beyond the persistence interface; those may be covered by other reviewers.
- All 11 persist2 unit tests pass; full e2e/contract suites were not run (no live RustFS/vLLM in this environment). No repository files were modified.
