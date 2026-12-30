# Reviewer R11 — kvcat fleet: lease/fencing/lifecycle/multi-bucket/quotas

**Overall:** The reviewed area has several high-severity correctness, data-integrity, and implementation-vs-design gaps despite handoff-r5.md claiming R5 P1-P3 closure (AV-02/03/04/05/08/10, CP-07/CP-13). Most serious: takeover exposes Role::Active before the asynchronous authoritative reload completes, so acknowledged writes can be discarded; GC bypasses the post-takeover deletion quarantine (and delete_mode=audit) by calling delete_on directly; the default write-meter device derivation cannot work, which can close WRITE_GATE_METER_WRITE in the supplied deployment; AV-08 multi-bucket and CP-13 lifecycle/reconcile behavior are largely unwired; v2 FENCE placement/timeline history is dead code; and graceful shutdown never calls release_once. There are also concrete lease/flock, role-gate, rules-reload, and DWPD accounting defects, plus tests that are green while the production paths are unused or untested.

**Scope:** crates/kvs3-kvcat/src/{lease,fence,lifecycle,rules,frontier,overload,dwpd}.rs, persist2/fence.rs, nearby callers state.rs/api.rs/main.rs/gc.rs/snapshot.rs/persist2/{io,runtime}.rs, and src/tests/* for these modules at HEAD c207e92. Focus: leader election, failover/takeover fencing, timeline/seq safety, read/write gates, multi-bucket registration, lifecycle freeze/retire, rules/token bucket/DWPD accounting, race windows, and implementation-vs-design claims.

## Checks performed
- git log --oneline -8 confirmed HEAD c207e92 on main
- Read lease.rs/fence.rs/lifecycle.rs/rules.rs/frontier.rs/overload.rs/dwpd.rs and persist2/fence.rs in full
- Traced callers with grep for acquire_once/renew_once/release_once, fence_ns, record_timeline, can_freeze/frozen_expired, load_rules, delete_checked/delete_on, read_write_meter, cfg.buckets(), fencing_mode
- Inspected state.rs/api.rs/main.rs/gc.rs/snapshot.rs/persist2/{io,runtime}.rs around each finding and verified current line numbers with nl -ba
- Read tests tests/{lease,fence,lifecycle,rules,frontier,overload,dwpd,persist2_fence}.rs and relevant state.rs tests
- Compared implementation against design/fleet.md AV-02/03/04/05/08/10, design/catalog.md CP-07/CP-13, design/data-plane.md DP-02, and docs/handoff-r5.md claims (read-only; no repository files modified)

## Findings

### R11-F1: Takeover serves data routes as Active before authoritative reload completes, allowing acknowledged writes to be overwritten

- **Severity:** critical
- **Category:** concurrency/lifecycle
- **Confidence:** high
- **Claim:** Lease takeover sets Role::Active inside become_active before main.rs spawns the asynchronous takeover_reauthoritative reload; role_mw therefore admits claim/publish/register/report to stale in-memory state while snapshot.rs reloads and later replaces the namespace map entry, discarding concurrent writes.
- **Evidence:** crates/kvs3-kvcat/src/lease.rs:748-756 (become_active calls self.lease.set_role(Role::Active)); crates/kvs3-kvcat/src/main.rs:289-307 (on Ok(Some(doc)) with took_over, spawns snapshot::takeover_reauthoritative asynchronously, no gate changed before spawning); crates/kvs3-kvcat/src/api.rs:80-87 (role_mw passes all routes when Role::Active); crates/kvs3-kvcat/src/snapshot.rs:1432-1457 (load_ns_boot_once per ns then map.insert(ns, st) at 1450 and persist_state_inner at 1454); design/fleet.md AV-03(4) requires each ns read-only (claim busy, publish/release/report 503) until changeover succeeds.
- **Impact:** After primary failure, a standby that already boot-loaded namespaces accepts engine claims/publishes as Active while the old state is still in memory; when takeover_reauthoritative installs the reloaded NsState, those accepted mutations are dropped and the rewritten state-latest lacks them. Acknowledged publishes are lost and read views can regress during the window (seconds for large state).
- **Recommended fix:** Introduce an explicit takeover/restoring gate: keep Role::Loading/Suspended or mark every namespace ReadOnly until takeover_reauthoritative finishes (or complete each ns before opening it). Only set Role::Active after per-ns reload+fence+persist succeeds, and retry/fail closed on takeover reload errors.
- **Verification:** Add unit/e2e test with fake store where takeover_reauthoritative is delayed; issue claim/publish immediately after acquire_once returns; assert they are rejected/busy until reload completes and that no acknowledged publish is missing from persisted state. Trace code path from lease.rs:756 -> main.rs:298 -> api.rs:86 -> snapshot.rs:1450.

### R11-F2: GC physical purges bypass post-takeover quarantine and delete_mode=audit

- **Severity:** high
- **Category:** fencing/data-integrity
- **Confidence:** high
- **Claim:** The main GC tombstone purge batch calls delete_on directly instead of delete_checked, so neither deletes_allowed() (AV-04 20 s takeover quarantine) nor delete_mode=audit is enforced for those data-bucket deletions.
- **Evidence:** crates/kvs3-kvcat/src/gc.rs:953-958 builds delete batches and calls delete_on(store.as_ref(), timeout, &bucket, &keys) directly; crates/kvs3-kvcat/src/gc.rs:954-963 uses buffer_unordered; crates/kvs3-kvcat/src/deleter.rs:73-85 has the audit return (line 74-75) and deletes_allowed check (line 78-79) only in delete_checked; crates/kvs3-kvcat/src/gc.rs:360 is the only delete_checked call in gc.rs (reclaim_namespaces).
- **Impact:** During the 20 s post-takeover window, GC still issues data-bucket DELETE requests, so an old primary's in-flight deletion or stale tombstone can delete objects that the new primary has re-published or is about to verify. In delete_mode=audit, GC also physically deletes objects despite audit mode. This directly violates AV-04(6) and CP-12 audit semantics.
- **Recommended fix:** Route the GC purge batch through delete_checked (or add an explicit deletes_allowed/audit guard before scheduling batches) and ensure all data-bucket DELETE callers go through one guarded entry point. Add a test firing GC during quarantine and in audit mode asserting zero delete_objects calls.
- **Verification:** Run gc_tick with a tombstone due for purge while state.quarantine_until_ms is in the future (or set delete_mode=audit) and a recording ObjectStore; assert no POST ?delete occurs. Source grep shows only gc.rs:958 bypassing deleter.rs.

### R11-F3: Default mount-derived write meter device string cannot be parsed, closing WRITE_GATE_METER_WRITE in standard deployments

- **Severity:** high
- **Category:** quotas/metering
- **Confidence:** high
- **Claim:** device_for_volume returns "major:minor", but read_sysfs_write_bytes/block_stat_path expects a /dev device node path and tries to stat /dev/{major}:{minor} (or the literal major:minor relative path), so every mount-derived write-meter source fails.
- **Evidence:** crates/kvs3-kvcat/src/dwpd.rs:302-312 (device_for_volume returns format!("{major}:{minor}")); crates/kvs3-kvcat/src/dwpd.rs:281-290 (block_stat_path: name = dev.strip_prefix("/dev/").unwrap_or(dev), then std::fs::metadata("/dev/{name}") or metadata(dev)); crates/kvs3-kvcat/src/dwpd.rs:293-297; crates/kvs3-kvcat/src/dwpd.rs:331-341 (devices derived from cfg.usage_volumes when smart_devices empty); crates/kvs3-kvcat/src/dwpd.rs:345-355 returns Err if errors > len/10; crates/kvs3-kvcat/src/state.rs:3409-3434 sets WRITE_GATE_METER_WRITE when w_state==Failed; deploy/kvcat/kvcat.toml:21-25 uses smart_log and volumes=/mnt/nvme* with no smart_devices.
- **Impact:** With the supplied kvcat.toml (write_meter_source=smart_log, volumes populated, smart_devices empty), all derived devices are "major:minor", read_sysfs_write_bytes fails, read_write_meter returns Err, meter_tick reaches Failed after 30 s, and WRITE_GATE_METER_WRITE stops all writes (heartbeat write_enabled=false, claims busy). Only mock or explicitly configured smart_devices avoids it.
- **Recommended fix:** Make block_stat_path accept both device node paths and "major:minor" (split_once(':') and parse the numbers), or have device_for_volume return a resolvable /dev/block/{major}:{minor} path and use /sys/dev/block/{major}:{minor}/stat directly. Add unit coverage for a mount-derived device.
- **Verification:** Add a test calling read_sysfs_write_bytes("253:0") on a host with /sys/dev/block/253:0; expect Ok, currently Err("no block device for 253:0"). Or run kvcat with template and a mounted volume: observe meter_write failure after 30 s.

### R11-F4: CP-13 namespace lifecycle (freeze/purge/orphan/7-day restore) is only helper code; production still deletes idle namespaces immediately

- **Severity:** high
- **Category:** lifecycle/implementation-vs-design
- **Confidence:** high
- **Claim:** lifecycle.rs defines Life, can_freeze, frozen_expired and shard_prefix, but no production code reads/writes life state; gc::reclaim_namespaces still deletes snap/state meta keys and removes the namespace directly, and restore_ns only clears boot load/truncated failure rather than unfreezing a frozen namespace.
- **Evidence:** crates/kvs3-kvcat/src/lifecycle.rs:1-64 (only enum/helpers; no state integration); grep shows can_freeze/frozen_expired/Life::/data_routes_registered used only in tests/lifecycle.rs; crates/kvs3-kvcat/src/gc.rs:302-391 immediate candidate selection, delete_checked of snap_key/state_key (342-360), map.remove (373-380); crates/kvs3-kvcat/src/api.rs:936-968 restore_ns only clear_ns_failed/truncated/read_enable/write_enable; crates/kvs3-kvcat/src/persist2/format.rs:159-160 has life/frozen_at_ms fields with no readers/writers outside serialization; design/catalog.md CP-13 §5 requires Frozen -> 7-day restore/purge state machine and lists MANIFEST/state-latest last deletion.
- **Impact:** Idle empty namespaces are permanently deleted instead of frozen and restorable for 7 days; data_routes_registered has no effect, no ns_frozen/ns_purged/ns_restored behavior exists, and purging does not clean WAL/v2 metadata keys (reclaim only removes snap_key/state_key at gc.rs:342-345), leaving orphan metadata objects. Handoff claims CP-13 implemented.
- **Recommended fix:** Implement the CP-13 lifecycle state persisted in NsState/MANIFEST (active/frozen/purging/orphan), freeze under the namespace write lock after rechecking empty/quiet, purge all meta keys under the persistence lock, wire restore to unfreeze, and route data routes via data_routes_registered. At minimum mark CP-13 incomplete in handoff/claims if not implementing now.
- **Verification:** Grep production callers of Life/can_freeze/frozen_expired returns none; add contract test following CP-13-T4 (register at day 6 after freeze / query day 8) and CP-13-T3 (delete failure returns to Frozen).

### R11-F5: CP-13 sharded rate-limited reconcile and reconcile_pages_per_s are not implemented

- **Severity:** medium
- **Category:** performance/implementation-vs-design
- **Confidence:** high
- **Claim:** reconcile_pages_per_s is parsed in features.rs but never used; reconcile_ns still LISTs the whole kv/{ns}/ prefix sequentially with no 16/256-shard selection and no global page token bucket.
- **Evidence:** crates/kvs3-kvcat/src/features.rs:153-160 defines reconcile_pages_per_s; grep shows no reference outside features.rs; crates/kvs3-kvcat/src/reconcile.rs:84-127 uses single prefix format!("kv/{ns}/") and loops list(...,1000) with no pacing; crates/kvs3-kvcat/src/reconcile.rs:492-537 runs namespaces serially; lifecycle.rs:59 shard_prefix is unused. Design/catalog.md CP-13 §1 requires 16/256 shards, global token bucket default 5 pages/s, random restart shard.
- **Impact:** The configured page-rate limit is ignored, large namespaces still do full-prefix scans without throttling, and each hourly reconcile blocks foreground claim latency; KPI-27/GN-04 claims cannot be met or tested. Configuration gives a false impression that pacing is active.
- **Recommended fix:** Implement shard selection and a global paced reconcile loop consuming reconcile_pages_per_s (and shard cursors), or remove/validate the unused setting and mark CP-13 reconcile work incomplete.
- **Verification:** Source grep for reconcile_pages_per_s usage; add a test with a recording store asserting page timing/shard prefixes and that reconcile_round pages stay within the configured rate.

### R11-F6: AV-08 multi-bucket configuration is accepted but runtime remains single-bucket (one lease, anchor bucket only)

- **Severity:** high
- **Category:** multi-bucket/lease
- **Confidence:** high
- **Claim:** features.buckets is parsed/validated but only used by allowed_bucket; main creates a single LeaseClient for cfg.s3_bucket, state authority/persistence/rules/lease keys all use cfg.s3_bucket, and no BucketRt/BucketSet/anchor_mismatch/per-bucket lease logic exists.
- **Evidence:** crates/kvs3-kvcat/src/config.rs:367-381 buckets(); crates/kvs3-kvcat/src/state.rs:1905-1907 allowed_bucket is the only runtime consumer (grep cfg.buckets()); crates/kvs3-kvcat/src/state.rs:1896-1903 bucket_for_ns is defined but unused; crates/kvs3-kvcat/src/main.rs:277-286 one LeaseClient with cfg.s3_bucket; crates/kvs3-kvcat/src/state.rs:3138-3148 authority returns cfg.s3_bucket; crates/kvs3-kvcat/src/boot.rs:516-530 readyz buckets: None; crates/kvs3-kvcat/src/snapshot.rs:668-678 persist_v2 uses cfg.s3_bucket; design/fleet.md AV-08 requires per-bucket LEASE, anchor rule, BucketRt, per-bucket routing/shares and readyz buckets[]. Also no anchor_mismatch string exists in source.
- **Impact:** Configuring features.buckets with multiple buckets silently uses/leases only s3_bucket: other buckets are never fenced, written, allocated shares, or reported; per-bucket failover/isolation and AV-08 tests (AV08-C1/C2/X3/X4) cannot work. A second process managing another bucket in the list can run without coordination, violating single-writer guarantees.
- **Recommended fix:** Implement AV-08 BucketRt/BucketSet with per-bucket leases anchored on the first bucket, nonce comparisons/anchor_mismatch, ns->bucket routing in state/snapshot/reconcile/gc, per-bucket shares/eviction and readyz buckets. Or reject non-empty features.buckets until implemented.
- **Verification:** Add unit/contract test configuring buckets=[A,B] and observing lease keys kvcat-meta/A/LEASE and kvcat-meta/B/LEASE, plus anchor_mismatch behavior; current code creates only cfg.s3_bucket lease.

### R11-F7: Graceful shutdown never calls LeaseClient::release_once because lease_client_slot is never populated

- **Severity:** medium
- **Category:** lease/lifecycle
- **Confidence:** high
- **Claim:** lease_client_slot is initialized to None and only assigned None at main.rs:309; the active LeaseClient is moved into the lease loop and never stored, so shutdown's slot.take() is always None and release_once is unreachable in production.
- **Evidence:** crates/kvs3-kvcat/src/main.rs:244-245 slot initialized None; crates/kvs3-kvcat/src/main.rs:277-284 client local variable; crates/kvs3-kvcat/src/main.rs:309 *slot.lock().await = None; crates/kvs3-kvcat/src/main.rs:832-835 held_client = slot.take(); if Some release_once; crates/kvs3-kvcat/src/lease.rs:996-1009 release_once writes state="released" and releases flock; design/fleet.md AV-03(5) requires writing released after final persist.
- **Impact:** On SIGTERM the lease document is never marked released and release_once is never exercised. A same-host restart may still take over via the OS-released flock path, but a cross-host standby cannot use the released immediate-takeover path and must wait 6 s for ETag stability; the documented graceful release contract is broken.
- **Recommended fix:** Share the active client (e.g., store Some(client) while active/Arc<Mutex<...>>) or send a shutdown command to the lease loop so it stops renewing, then call release_once after persist_all and before process exit; add a test that runs the shutdown sequence and asserts LEASE state=="released".
- **Verification:** Grep for assignments to lease_client_slot shows only None; instrument shutdown with fake store and observe no put_if_match state=released.

### R11-F8: become_active writes flock contents without holding flock and never retries lock, permitting false immediate takeover from a live writer

- **Severity:** medium
- **Category:** lease/concurrency/fencing
- **Confidence:** high
- **Claim:** In become_active, try_lock failure is ignored and write_contents is called unconditionally; while active the renewal loop never retries acquiring the flock. A later process can acquire the lock, read the still-live primary's nonce from the file, and treat flock_same as true for immediate takeover.
- **Evidence:** crates/kvs3-kvcat/src/lease.rs:748-762 (if !fl.is_held() { let _ = fl.try_lock(); } then write_contents regardless of result); crates/kvs3-kvcat/src/lease.rs:870-878 (standby try_lock then flock_same = is_held && read_nonce == doc.nonce, leading to immediate takeover); main.rs:312-349 renewal loop has no flock retry; design/fleet.md AV-03(3) requires holding flock and retrying every 200 ms until write succeeds. Related FlockFile::write_contents uses std::fs::write (lease.rs:652-655), truncating the path without the lock fd.
- **Impact:** Scenario: old primary P1 is paused/alive and holds flock; P2 takes over via 6 s ETag path (904-932), fails try_lock, but overwrites the lock file with its nonce; P1 exits; P3 starts, acquires flock, reads nonce==P2's LEASE nonce, and immediately takes over although P2 is alive and renewing. This causes unnecessary epoch bump/Lost on P2 and a second takeover reload window. Even without P3, the design's crash fast path is lost for the new primary.
- **Recommended fix:** Only write lock-file contents when flock is actually held; implement a 200 ms retry loop to acquire flock while active (and in standby until held), and release on lease loss. Avoid truncating lock file while unheld.
- **Verification:** Add a 3-client unit test with a shared flock path: P1 acquires lease and flock, advances clock 6 s, P2 takes over via ETag path (try_lock fails), drop/release P1's flock, P3 acquire_once; assert P3 is Standby/not immediate takeover while P2 active. Current code returns immediate takeover.

### R11-F9: timeline_history is never populated in production, so fork_seq is always 0 and stale-timeline checks are ineffective

- **Severity:** high
- **Category:** timeline/fencing/protocol
- **Confidence:** high
- **Claim:** KvcatState::record_timeline has no production caller; timeline_history remains empty, causing safe_seq_for(client_tl!=0) to return 0, heartbeat fork_seq to stay 0, and timeline_acceptable to return true for any client timeline when history is empty.
- **Evidence:** crates/kvs3-kvcat/src/state.rs:1737-1757 record_timeline definition; grep across crates/ shows only tests/state.rs:1410 calls it; crates/kvs3-kvcat/src/state.rs:1759-1775 safe_seq_for; 1777-1790 timeline_acceptable returns history.is_empty() || ...; 3655-3656 heartbeat returns fork_seq: safe_seq_for(ext.timeline).min(u64::MAX-1); crates/kvs3-kvcat/src/api.rs:434-443 delta only rejects timeline_q when timeline_acceptable false; main.rs:291-294 stores doc.writer_epoch/timeline but never records history; persist2/runtime.rs:771-790 replays FENCE history into manifest only, never into state.timeline_history; design/fleet.md AV-04(4) requires history from modes/takeovers to compute safe_seq.
- **Impact:** Every failover heartbeat with a nonzero client timeline gets fork_seq=0, forcing the engine's handle_timeline to replay all published-ring entries (seq>0) and set resync_requested (full snapshot reload) instead of using the intended fork_seq bound. delta never returns 410 timeline_changed for an old client timeline because history is empty, so stale clients proceed against the new timeline. AV-04-U1/timeline safety is effectively unimplemented.
- **Recommended fix:** Record each timeline transition with its fork_seq into timeline_history when a lease takeover/reload completes (and seed from MANIFEST/history on boot), and implement delta's since > safe_seq -> 410 timeline_changed check per design instead of only timeline_acceptable.
- **Verification:** Grep for record_timeline callers shows none in production; construct a state, set timeline=7 without record_timeline, call safe_seq_for(5) -> 0 and timeline_acceptable(5) -> true. Add test driving lease takeover then heartbeat and asserting fork_seq reflects fork point.

### R11-F10: AV-04 v2 FENCE placement is dead code and fencing_mode is never consulted on write/persist paths

- **Severity:** high
- **Category:** fencing/implementation-vs-design
- **Confidence:** high
- **Claim:** persist2::fence::fence_ns has no callers, main only writes fencing_mode and never reads it to gate writes/readyz, NsIo has no lease field, and NsIo::append never returns Append::Unconfirmed / performs the pre+post lease checks specified by AV-04.
- **Evidence:** crates/kvs3-kvcat/src/persist2/fence.rs:108-145 fence_ns; grep shows fence_ns only referenced in its definition/tests; crates/kvs3-kvcat/src/main.rs:254-275 and 680-699 only store fencing_mode; grep for fencing_mode has no read/gate except the stores; crates/kvs3-kvcat/src/persist2/io.rs:88-94 NsIo fields (no lease); crates/kvs3-kvcat/src/persist2/io.rs:140-210 append returns only Durable/Occupied and loops forever on Err; grep Append::Unconfirmed shows only match arms in io.rs/runtime.rs, never constructed; design/fleet.md AV-04 requires fence_ns on takeover and NsIo lease checks/Unconfirmed.
- **Impact:** On v2 takeover no per-ns FENCE record is placed and no manifest writer-epoch CAS/fencing occurs; only v1 takeover_reauthoritative runs. An old v2 writer's position/segment is not fenced by a FENCE record, fencing_mode=degraded/unknown has no effect on writes, and lease-expiry NotWriter errors inside append are swallowed as transient retries rather than returning Unconfirmed. AV-04's core v2 guarantee is absent.
- **Recommended fix:** Wire per-ns fence_ns into the v2 takeover path (after announcing/fencing manifest, with Superseded/NeedHigherEpoch handling), add lease to NsIo and implement pre/post check + Unconfirmed in append, gate writes on fencing_mode, and expose fencing_mode in readyz. Do not mark AV-04 complete until this is wired.
- **Verification:** Grep confirms no production caller for fence_ns and no reads of fencing_mode; run a two-writer v2 takeover test and inspect WAL for a type-11 FENCE segment (currently absent).

### R11-F11: fence_ns and commit_manifest have latent epoch/conflict bugs that can commit FENCE under old epoch or discard manifest changes

- **Severity:** medium
- **Category:** fencing/data-integrity
- **Confidence:** high
- **Claim:** Even if wired, fence_ns appends the FENCE record before updating manifest.writer_epoch (so append_wal writes the old header epoch), and commit_manifest on CAS conflict overwrites self.manifest with the loaded baseline then commit_manifest_with increments generation from that baseline, discarding the FENCE epoch/history modifications.
- **Evidence:** crates/kvs3-kvcat/src/persist2/fence.rs:130-133 (rt.append_wal before manifest.writer_epoch=new_epoch/timeline/history update); crates/kvs3-kvcat/src/persist2/runtime.rs:156-160 and 169-177 (WalHeader/FrozenSeg.writer_epoch = self.manifest.writer_epoch); crates/kvs3-kvcat/src/persist2/runtime.rs:349-387 (on Conflict loads cur, line 370 self.manifest=cur, line 373 next.generation from cur, then returns commit_manifest_with; commit_manifest_with lines 393-435 clones self.manifest=cur, losing next's epoch/timeline/history changes); fence_ns lacks manifest CAS-before-FENCE and NeedHigherEpoch/Superseded bounds checks in design/fleet.md AV-04(2).
- **Impact:** When wired, a concurrent MANIFEST update can cause the FENCE WAL segment to carry the old writer_epoch and the subsequent MANIFEST commit to drop the new epoch/history, so other writers/recovery see a stale writer_epoch/timeline. Current dead-code state hides this, but the module is claimed as AV-04 implementation.
- **Recommended fix:** Implement the design's fence_ns flow: CAS MANIFEST to new writer epoch first (checking NeedHigherEpoch), append a FENCE segment whose header uses the new epoch with fork_seq, then commit manifest preserving history; fix commit_manifest retry to rebase our intended mutations onto the loaded baseline instead of replacing self.manifest and discarding next.
- **Verification:** Unit test fence_ns with a store injecting a conflicting MANIFEST write between read and CAS; assert manifest.writer_epoch/history and FENCE header writer_epoch all equal the new epoch and no mutation is lost.

### R11-F12: Empty usage_volumes is converted from Failed to Ok, so WRITE_GATE_METER_USAGE is never set

- **Severity:** medium
- **Category:** quotas/write-gate
- **Confidence:** high
- **Claim:** meter_tick returns judge(0,0,stale)=Failed with u_failed=0 for empty volumes, then the post-processing branch `else if u_failed == 0 { MeterState::Ok }` converts it to Ok, clearing/never setting WRITE_GATE_METER_USAGE.
- **Evidence:** crates/kvs3-kvcat/src/state.rs:3362-3371 empty volumes -> (judge(0,0,stale), 0usize); crates/kvs3-kvcat/src/state.rs:3401-3408 u_failed==0 => MeterState::Ok; crates/kvs3-kvcat/src/state.rs:3433-3434 set_write_gate_bit(... Failed); crates/kvs3-kvcat/src/dwpd.rs:254-256 judge total==0 => Failed; crates/kvs3-kvcat/src/state.rs:3349-3361 accounted branch also returns u_failed 0 intentionally; design/fleet.md AV-05 §2/§3 and AV05-U5 require volumes empty => Failed/write gate set even though reads work.
- **Impact:** With usage_source=statvfs/accounted and no usage volumes (or failed tracker), kvcat boots, clears the initial METER_USAGE bit on first meter tick and keeps accepting writes with no usable usage signal; GC's current_usage unwrap_or(0.0) then sees 0 usage so watermark eviction never triggers. This defeats the fail-closed meter design and contradicts the existing test expectation of busy claims.
- **Recommended fix:** Distinguish the accounted-source intentional Ok from empty-volume failure; return a nonzero failed count for the empty-volumes branch or remove the u_failed==0 override and handle accounted explicitly so WRITE_GATE_METER_USAGE stays set.
- **Verification:** Construct KvcatState with usage_source=statvfs and usage_volumes=[], call meter_tick; assert returned u_state==Failed and write_gate_bits() & WRITE_GATE_METER_USAGE != 0 (currently Ok/0). Add claim test asserting busy.

### R11-F13: Suspended role returns 503 for heartbeat/register instead of normal write_enabled=false, and heartbeat ignores lease validity

- **Severity:** medium
- **Category:** read-write-gates/protocol
- **Confidence:** high
- **Claim:** role_mw treats Suspended as read-only for only snapshot/delta/segmap/epoch and returns 503 lease_expired for heartbeat/register, while design §1.2 requires heartbeat/register normal in Suspended with write_enabled=false; heartbeat_ext's write_enabled also never checks lease validity.
- **Evidence:** crates/kvs3-kvcat/src/api.rs:80-104 is_read matches only snapshot/delta/segmap/epoch; Suspended else gate_error(503,"lease_expired") at 103; heartbeat route is /v1/instances/{id}/heartbeat (api.rs:38) and register /v1/ns/{ns}/register (api.rs:37); crates/kvs3-kvcat/src/state.rs:3633-3641 write_enabled checks inst/ns/rules/duplicate/write_gate_bits but not lease_state.valid(); Draining at api.rs:106-107 also 503s read routes; design/fleet.md §1.2 table lines 50-57 requires Suspended heartbeat/register normal, writes 503, and Draining read routes normal.
- **Impact:** During a temporary lease expiry (e.g., RustFS restart) while the process is Suspended, engines get 503 from heartbeat instead of normal heartbeat with write_enabled=false; they cannot update grants/views and may rotate endpoints or keep stale write_enabled. Register during Suspended is rejected even though design says normal. If gate fixed alone, heartbeat would still report write_enabled=true during lease expiry.
- **Recommended fix:** Extend role_mw route classification: allow heartbeat/register for Suspended and Draining read routes; set write_enabled=false in heartbeat_ext when lease_state is Suspended (and include lease validity in claim/register write checks). Align Draining with design table (reads allowed, control writes 503).
- **Verification:** Unit/integration test set lease mode Enforce, active then expire valid_until, call heartbeat/register: assert 200 with write_enabled=false (current 503 lease_expired). Inspect state.rs:3637-3641.

### R11-F14: RULES are not reloaded on takeover, so a standby serves stale/empty rules after failover; multi-bucket RULES copies are not maintained

- **Severity:** medium
- **Category:** rules/failover
- **Confidence:** high
- **Claim:** load_rules is called only once during boot; the lease takeover path never reloads RULES and only anchor bucket is read/written, so rules changes made on the primary after backup boot are not applied after takeover, and AV-10's load-all-buckets/backfill behavior is absent.
- **Evidence:** crates/kvs3-kvcat/src/boot.rs:346-348 sole load_rules call; crates/kvs3-kvcat/src/main.rs:289-307 takeover path never calls load_rules; crates/kvs3-kvcat/src/state.rs:1849-1867 load_rules loads only cfg.s3_bucket, rev compare; crates/kvs3-kvcat/src/api.rs:835-853 admin PUT writes only cfg.s3_bucket; crates/kvs3-kvcat/src/rules.rs:197-201 RuleSet::key embeds one bucket; design/fleet.md AV-10 requires takeover read all buckets' RULES choose max rev and backfill lagging buckets; AV10-X1 requires isolation survive failover/restart.
- **Impact:** An isolation/flag rule written on primary after standby started is absent on standby; after failover, previously isolated instances become write-enabled until restart, violating AV-10's RPO-0/failover guarantee. With multi-bucket, other buckets' RULES copies are never written or considered.
- **Recommended fix:** Call load_rules (all configured buckets, max rev, backfill) after every lease acquisition/takeover before opening writes; make admin PUT write all configured buckets and reconcile rev. Add failover test AV10-X1/AV10-C1.
- **Verification:** Start state/standby, modify RULES object in fake store, invoke takeover path, assert eval_rules reflects new write=false rule; current code keeps old snapshot.

### R11-F15: PUT /admin/rules applies and returns 200 when RULES persistence fails, violating write-before-activate/RPO 0

- **Severity:** medium
- **Category:** rules/data-integrity
- **Confidence:** high
- **Claim:** admin_put_rules treats any store error as persisted=false but still replaces the in-memory RuleSet and returns HTTP 200, and force guard is not enforced; rule changes can be acknowledged without being durable.
- **Evidence:** crates/kvs3-kvcat/src/api.rs:834-875 Err(_) => persisted = false at 873; then 891-893 next.rev update, st.state.replace_rules(next), Json 200 with persisted flag; no force/over-half rejection despite design AV-10 risk note requiring force=true; design/fleet.md AV-10 write flow requires persist first then apply in memory, RPO 0.
- **Impact:** During an S3 outage or 403, an operator receives 200 and the rule is active until process restart/failover, but the durable RULES object has old rev/content; after restart or takeover the isolation disappears. Clients/automation may treat persisted=false field as success; rev has advanced in memory so retries may conflict differently.
- **Recommended fix:** On persistence error return 503/500 and do not replace in-memory rules (or revert); keep rules unchanged on failed CAS; enforce validation/force policy as designed. Add test injecting store error and asserting 503 and unchanged eval.
- **Verification:** Inject ObjectStore error on RuleSet::store for PUT /v1/admin/rules; current code returns 200 and state.rules_snapshot().rev increments.

### R11-F16: Legacy instance flags endpoint remains in-memory-only and returns 404 for unknown instances instead of persisted pre-seeded rules

- **Severity:** low
- **Category:** rules/compatibility
- **Confidence:** high
- **Claim:** POST /v1/admin/instances/{id}/flags still mutates in-memory Instance fields and returns 404 for unknown ids, rather than converting to persisted rule flag:{id} and returning 200 for pre-seeding.
- **Evidence:** crates/kvs3-kvcat/src/admin.rs:5-13 set_instance_flags -> state.set_flags or error unknown; crates/kvs3-kvcat/src/state.rs:3665-3673 only modifies map entry; crates/kvs3-kvcat/src/api.rs:910-915 maps error to 404; design/fleet.md AV-10 requires flags endpoint to create id=flag:{id} rule, delete when fully open, and unknown instances 200 pre-seeded.
- **Impact:** Isolation flags set through this endpoint are lost on kvcat restart/failover and cannot target an instance before its first heartbeat, violating AV-10 acceptance and RC-87.
- **Recommended fix:** Translate set_flags into a Rule with id flag:{id} and persist via RuleSet/ admin rules path (200 for unknown instance); or remove endpoint and update contract. Add test restart/failover preserving write_enabled=false.
- **Verification:** Call flags API for existing/unknown id, restart state/load rules: current in-memory flag gone and unknown returns 404.

### R11-F17: DWPD sliding window mishandles cumulative counter resets, undercounting writes and restoring full token-bucket rate

- **Severity:** medium
- **Category:** quotas/accounting
- **Confidence:** high
- **Claim:** DwpdTracker::record stores raw cumulative values and bytes_in_window uses saturating_sub, so when the underlying sysfs write counter resets (reboot/disk/controller reset) the window delta becomes 0 and calibrate restores base_w_avg instead of counting the new value as the design requires.
- **Evidence:** crates/kvs3-kvcat/src/dwpd.rs:119-130 record just pushes (time,cumulative); crates/kvs3-kvcat/src/dwpd.rs:132-151 bytes_in_window uses last_cum.saturating_sub(base_cum) and linear extrapolation with saturating delta; 175-193 calibrate uses dwpd_24h and resets bucket rate to base_w_avg when actual<=budget; design/fleet.md AV-05 §1 says if new value < old, current delta is new value; tests/dwpd.rs:44-95 do not cover reset.
- **Impact:** After a disk reboot or counter reset, up to 7 days of pre-reset samples mask new writes: 24h DWPD can read 0, rate calibration restores full W_avg, and 7-day alert is suppressed, allowing sustained over-budget writes (violates AV05-U2 reset requirement).
- **Recommended fix:** Track counter epochs/resets: when new cumulative < previous, treat delta as new cumulative (or rebase subsequent baselines) and truncate pre-reset samples; add unit test with reset sample sequence.
- **Verification:** Test tr.record(0,1000); tr.record(day,100); assert bytes_24h(day)==100 (currently last_cum.saturating_sub(base)=0).

### R11-F18: Fencing probe Degraded/Unknown verdicts are logged but do not gate startup/writes; Unsupported leaves enforce-mode process permanently Standby

- **Severity:** medium
- **Category:** fencing/lease
- **Confidence:** high
- **Claim:** main only records fencing_mode on Degraded/Unknown and proceeds to acquire the lease, with no flock fallback/exit-4 or retry as AV-02/AV-03 require; fencing_mode is never read by write paths, and a store returning Unsupported loops in acquire_once returning Standby forever. probe_fencing cleanup also runs outside the 2 s timeout and uses raw delete_objects.
- **Evidence:** crates/kvs3-kvcat/src/main.rs:253-276 probe result only sets fencing_mode/logs; 277-289 proceeds to LeaseClient::acquire_once regardless; 351-355 AcquireError::Unsupported logs every 1 s; crates/kvs3-kvcat/src/lease.rs:380-383 doc says Unknown caller keeps retrying and must not write; grep fencing_mode shows no reads in store/gate paths; crates/kvs3-kvcat/src/lease.rs:529-540 timeout wraps only probe body, line 532 delete_objects is outside timeout and bypasses deleter; design/fleet.md AV-02/AV-03 require degraded => flock-only or exit 4 and Unknown => no writes/retry.
- **Impact:** A store that fails or ignores conditional writes can leave an enforce-mode kvcat permanently unable to become Active (Unsupported) or, for Unknown transient failures, allow lease acquisition/Active with unverified conditional-write semantics; fencing_mode metric 2/0 does not stop writes. Probe cleanup can block lease startup beyond 2 s and leave probe objects if delete fails.
- **Recommended fix:** Implement AV-02/AV-03 verdict handling: retry Unknown with backoff while blocking writes; on Degraded require flock (exit 4 if unavailable) and use degraded lease semantics; gate writes/readyz on fencing_mode and surface degraded in readyz; put probe cleanup under timeout and use sanitized deleter path.
- **Verification:** Unit/contract test injects store ignoring If-Match / returning 503 (AV02-C2): assert degraded/unknown behavior and no Active writes; inspect main.rs:257-276 currently logs only.

### R11-F19: LeaseMode::Warn still flips role to Standby and returns 421 for all routes after observing another holder

- **Severity:** medium
- **Category:** lease/role-gate
- **Confidence:** high
- **Claim:** acquire_once unconditionally sets Role::Standby when observing another holder (lease.rs:933) even in LeaseMode::Warn; role_mw returns 421 for any non-active role, contradicting AV-03 warn semantics that warn only logs/counts and never blocks writes.
- **Evidence:** crates/kvs3-kvcat/src/lease.rs:933 self.lease.set_role(Role::Standby); crates/kvs3-kvcat/src/state.rs:1655-1661 initializes mode != Enforce as Active, but acquire_once overrides it; crates/kvs3-kvcat/src/api.rs:84-98 Role::Standby returns 421 for all non-health routes; main.rs:329/343 only exits/breaks on lost when enforce, but role remains Standby while outer loop observes; design/fleet.md AV-03 config says warn does not stop writes and continues unconditional writes.
- **Impact:** In the intended R5.2 warn rollout, a second instance (or a warn instance observing a holder) becomes Standby and returns 421 to all data/control clients instead of continuing warn behavior, breaking mixed-version/warn observation and potentially causing engines to treat the endpoint as the leader/rotate unexpectedly.
- **Recommended fix:** In Warn mode keep role Active (except maybe expose warn state via metric/log), or make role_mw compute effective behavior from LeaseMode so standby only blocks under Enforce. Add test constructing LeaseMode::Warn with an existing LEASE and asserting data routes remain allowed.
- **Verification:** Unit test two clients with lease mode Warn: second acquire_once returns Standby; assert role_mw behavior/LeaseState::role remains Active and writes allowed (current returns Standby/421).

### R11-F20: Capacity/DWPD calibration uses hardcoded 20x7.68 TB default instead of measured statvfs capacity used by GC

- **Severity:** low
- **Category:** quotas/capacity
- **Confidence:** medium
- **Claim:** w_avg() defaults to 20*7.68 TB and main calibrates DWPD against cfg.total_capacity_bytes(), while GC's effective_total uses min(total_bytes, statvfs measured); on smaller measured capacity the write budget/DWPD denominator is overstated.
- **Evidence:** crates/kvs3-kvcat/src/config.rs:399-408 hardcoded 20*7.68e12; crates/kvs3-kvcat/src/main.rs:629-645 passes cfg.total_capacity_bytes() and cfg.w_avg() to calibrate/seven_day_alert; crates/kvs3-kvcat/src/gc.rs:72-90 effective_total uses min(total_bytes, statvfs_total) or measured; design/fleet.md AV-05 §4 requires total capacity = min(measured statvfs, total_bytes) and w_avg derived from measured capacity.
- **Impact:** With a smaller test/production array (e.g., 20x3.84 TB), GC treats capacity as measured while DWPD/write rate calibration uses 20x7.68 TB default, understating actual DWPD and over-allowing writes relative to the DWPD budget; seven-day alert threshold is based on wrong capacity.
- **Recommended fix:** Compute effective capacity once per tick (min of statvfs measured and total_bytes) and use it for both GC and DWPD calibration and w_avg default derivation; add tests with configured vs measured capacities.
- **Verification:** Set total_bytes=None with smaller fake statvfs/volumes; inspect config.rs:399-407/main.rs:632 vs gc.rs:72-90 values differ.

### R11-F21: Tests are false-green for several production lifecycle/fencing/quotas paths

- **Severity:** medium
- **Category:** test-quality
- **Confidence:** high
- **Claim:** Several unit tests exercise only detached helpers/codecs while production wiring or cap boundaries are untested: lifecycle helpers have no production caller, frontier generation swap is explicitly not tested, persist2_fence tests only encode/decode, lease tests do not exercise flock race/shutdown slot, rules tests do not test takeover reload/persist failure, and dwpd tests assert old empty-volumes=Ok and omit reset handling.
- **Evidence:** crates/kvs3-kvcat/src/tests/lifecycle.rs:4-39 only Life/can_freeze/frozen_expired/shard_prefix; crates/kvs3-kvcat/src/tests/frontier.rs:16-26 comment says filling to cap is too slow and only inserts 1000 keys, so GEN_CAP swap is never exercised; crates/kvs3-kvcat/src/tests/persist2_fence.rs:4-41 only encode/decode and header layout, no fence_ns; crates/kvs3-kvcat/src/tests/lease.rs:103-165 no flock path/degraded/release-slot test; crates/kvs3-kvcat/src/tests/dwpd.rs:161-167 asserts read_usage(empty)==0.0 (design AV05-U5 expects claims busy) and has no counter reset test; crates/kvs3-kvcat/src/tests/rules.rs:54-95 only memory roundtrip, no load-on-takeover/failure path.
- **Impact:** CI can pass while key R5 behaviors are dead or broken (lifecycle helpers unused, fence_ns never called, frontier cap swap unverified, meter empty-volumes fail-open). These false greens support the handoff's P1-P3 closure claim despite the defects above.
- **Recommended fix:** Add integration/contract tests that drive production call paths and failure injection (CP-13-T3/T4, AV02-C2, AV03-X1/X2, AV04-U1/U2/X2, AV08-C1/X3, AV10-X1/C1, AV05-U1/U2/U4/U5, DP02-U4). At minimum make the existing tests target the wired code and cap boundaries.
- **Verification:** Inspect the cited tests; running cargo test with mutations reverting the production wiring still yields green for these test modules. Add an assertion that record_timeline/fence_ns/delete_checked are actually called in takeover/GC paths.

## Rejected / uncertain
- overload.rs Lane semaphore/waiting/timeout logic appears correct and matches CP-07 pseudo-code; the only design mismatch is admission occurring inside handlers after JSON body extraction/auth rather than a middleware before body read (slowloris/body-limit concern), which I did not elevate to a separate finding.
- frontier.rs two-generation swap, TTL reset, and hash-key isolation logic were traced and appear correct; the reported issue is missing boundary test coverage, not a proven functional bug (apart from tiny xxh3-low32==0 hash edge which is negligible).
- fence.rs safe_seq itself matches the design examples and tests; the problem is that state.timeline_history is never populated in production (reported separately).
- fence_ns truncates holder at 256 bytes by slicing raw UTF-8 bytes (persist2/fence.rs:119-122), which can split a multibyte character if a non-ASCII holder is supplied; likely low likelihood because holder is hostname/listen, so left as uncertain/low.
- LeaseClient::try_takeover (lease.rs:804-829) is dead code and returns Ok(AcquireError::Standby) after a successful takeover, but it currently has no callers; not reported as a separate production defect.
- Lease first-create uses Unix seconds as writer_epoch without comparing an existing MANIFEST writer_epoch (AV-03(3) requirement). Trigger requires LEASE deletion or clock rollback while metadata persists; I did not substantiate a realistic normal-path trigger, so left here as a lower-confidence gap.
- probe_fencing cleanup calls raw store.delete_objects outside the 2 s timeout and bypasses deleter::delete_on/deletable_probe_key (lease.rs:531-532); included as secondary detail under the fencing-probe finding rather than a separate finding.
- I did not read any dev-docs/review_r5/code-review-2026-12-30 files or other reviewers' reports; all conclusions are from source, tests, and design docs.
