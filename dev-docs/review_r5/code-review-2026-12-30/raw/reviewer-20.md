# Reviewer R20 — Cross-cutting architecture/reliability/efficiency/security

**Overall:** The R5 P1-P3 code contains substantial new machinery, but several cross-boundary contracts are either not wired or are bypassed: default feature flips are absent, v2 persistence is a full-rewrite shadow without WAL, GC bypasses the sanctioned delete/audit/quarantine path, instance-token and admin-listener security boundaries do not match SE-03/AV-09, and the real Rust<->Python FFI metric/Completion contracts diverge from the tested mocks. The current default deployment still behaves largely like pre-R5 despite the handoff's 'all P1-P3 implemented' statement.

**Scope:** Cross-cutting architecture/reliability/efficiency/security review of HEAD c207e92: engine read/write lifecycle, kvcat persistence/GC/auth/deploy, Python tier/protocol/FFI boundaries, feature defaults and operational CLI paths. Read-only; no repository files modified.

## Checks performed
- Inspected git log/diff range 7888cbd..c207e92 and relevant R5 design sections (design/*.md, R5_DEV_PLAN.md, R5_ISSUES.md).
- Traced engine read path: read_exec.rs, get.rs, budget.rs, lib.rs read_exec/queued/drain/close/heartbeat, kvs3-sync job_state/gate/publish.
- Traced kvcat persistence/GC/boot/lease/auth/feature code: persist2/runtime.rs, snapshot.rs, gc.rs, deleter.rs, delete.rs, state.rs, api.rs, main.rs, boot.rs, features.rs, config.rs.
- Traced Python tier/FFI/metrics/security: features.py, policies.py, vllm_tier.py, request_state.py, hints.py, obslog.py, metrics.py, identity.py, gateway/plugin.py.
- Checked deploy templates, CI keyspace/IAM, and drill scripts for false-green/unsupported commands.
- Verified absence/presence of symbols with grep (append_wal, delete::, kernel::, stats_frame, drain_samples, max_objects, etc.).

## Findings

### R20-F1: R5 P1-P3 default feature flips are absent; default deployment still runs pre-R5 paths

- **Severity:** high
- **Category:** completeness/defaults
- **Confidence:** high
- **Claim:** Both Python and kvcat feature registries still default to pre-R5 values (read_exec=v1, read_stop=false, admission_bw=v1, endpoint_health=observe, get_retries=0, write_partial_grant=false, hot_ready=false; snapshot_mode=exact, filter_bf16=false, state_format=v1, delete_mode=legacy, lease=off, instance_tokens=off), and deploy/vllm/*.json contain no features block, so none of the R5.1/R5.2/R5.3 default flips required by design §3.6 are active.
- **Evidence:** python/kvs3/features.py:103-123; crates/kvs3-kvcat/src/features.rs:81-244 (lease off line83, snapshot_mode exact line91, state_format v1 line107, delete_mode legacy line115, max_objects line126); crates/kvs3-engine/src/config.rs:404-428 (Feat::resolve requires opt-in v2/true); deploy/vllm/*.json have no 'features' key.
- **Impact:** Default deployments still use the v1 single-task GET path, old admission/retry/endpoint/partial-write behavior, legacy kvcat state/delete/lease and no instance-token auth, so P1/P2/P3 exit criteria and default-deployment benefits (KPI-01/07/08/11/20/24/42/43-46) are not achieved despite handoff-r5 claiming all code-level P1-P3 items implemented.
- **Recommended fix:** Apply the §3.6 default flip PRs on both sides (with rollback-safe feature containers), update deploy templates, and add a contract test asserting default resolved Feat/kvcat features match §3.6.
- **Verification:** Load default deploy template into EngineConfig and kvcat Config and assert Feat::resolve/kvcat defaults; grep deploy/vllm templates for features.

### R20-F2: Instance-token 'require' mode still accepts shared token and token identity is never bound to request identity

- **Severity:** high
- **Category:** security/authentication
- **Confidence:** high
- **Claim:** check_auth returns Ok for any matching shared auth_token even when instance_tokens=require (final `if shared_ok { return Ok(()) }` is unconditional), and when an instance token is used the verified X-KVS3-Instance header is never compared to the request's owner/path/body instance, so one valid engine token can act as any instance.
- **Evidence:** crates/kvs3-kvcat/src/api.rs:190-244 (line 210 skips early shared return only for require, but lines 236-238 still accept shared_ok; lines 213-234 validate HMAC for header 'inst' only); handlers use req.owner/path id without binding: claim api.rs:551-559, publish api.rs:635, heartbeat api.rs:713-742.
- **Impact:** Turning on AV-09 instance_tokens=require does not actually require instance tokens while auth_token is configured (validate requires auth_token), and a compromised engine token can release/claim/publish/heartbeat under another instance id, undermining fleet identity/fencing.
- **Recommended fix:** In require mode reject shared tokens unconditionally; compute the expected instance id from the request (heartbeat path id, claim/publish/report/register fields) and compare it with the authenticated header identity; add negative auth tests for both cases.
- **Verification:** Unit/contract test: with instance_tokens=require and auth_token configured, send shared token -> expect 401; send token for instance A to path/owner B -> expect 401/403.

### R20-F3: GC bulk purge bypasses delete_checked, so delete_mode=audit and takeover quarantine do not protect data objects

- **Severity:** high
- **Category:** data-integrity/security
- **Confidence:** high
- **Claim:** The main GC purge path calls deleter::delete_on directly instead of delete_checked, bypassing both delete_mode=audit and deletes_allowed takeover-quarantine checks.
- **Evidence:** crates/kvs3-kvcat/src/gc.rs:952-959 (`delete_on(store.as_ref(), timeout, &bucket, &keys)`); crates/kvs3-kvcat/src/deleter.rs:65-85 contains the only delete_mode=audit and deletes_allowed checks before delete_on; `delete_mode` is referenced nowhere else in non-test kvcat code.
- **Impact:** With delete_mode=audit, GC still deletes physical objects; during the 20s AV-04 takeover quarantine the new/old writer can issue bulk deletes, risking deletion of objects re-published by the other writer (RC-72/RC-75 class data loss).
- **Recommended fix:** Route all GC purges through delete_checked (or factor a guard enforced inside delete_on) and add tests that audit mode and quarantine produce zero S3 deletes.
- **Verification:** Run gc_tick in audit mode / with quarantine_until_ms in future and assert ObjectStore::delete_objects is not called; grep for direct delete_on callers.

### R20-F4: CP-12 delete state machine module is dead code; delete_mode=on is not distinguishable from legacy in claim/delete paths

- **Severity:** high
- **Category:** completeness/data-integrity
- **Confidence:** high
- **Claim:** crates/kvs3-kvcat/src/delete.rs defines DeleteEntry/DeleteState/backoff but is never referenced outside its own tests; delete_mode only has special handling for 'audit' in deleter.rs, and claim_full treats all Tomb objects outside quarantine as 'tombstoned' regardless of delete_mode or revivability.
- **Evidence:** crates/kvs3-kvcat/src/delete.rs:1-240; grep for `delete::` in crates/kvs3-kvcat/src returns no non-test references; crates/kvs3-kvcat/src/deleter.rs:73-75 only checks 'audit'; crates/kvs3-kvcat/src/state.rs:2815-2819 returns "tombstoned" for any Tomb when not quarantined.
- **Impact:** ADR-15's Present->Tomb->Deleting->PURGE durable-intent-before-delete, generation recheck, LRU/TTL revival exists/claim semantics and 30-minute parked accounting are not active; crashes between S3 delete and catalog update still replicate RC-72/RC-30 behavior, and delete_mode=on silently means legacy.
- **Recommended fix:** Wire DeleteEntry state machine into GC/claim/publish/persistence, gate deletions on durable DEL_INTENT, implement revival/tombstoned rules by delete_mode, and add state-machine + crash-recovery tests.
- **Verification:** Grep for DeleteMode/DeleteEntry usage; test claiming an LRU/TTL Tomb in delete_mode=on returns 'exists' and publishes DEL_INTENT before S3 delete.

### R20-F5: v2 persistence writes a full 256-shard checkpoint on every incremental cycle, emits no v2 WAL, and hardcodes row_bytes=128

- **Severity:** high
- **Category:** performance/data-integrity
- **Confidence:** high
- **Claim:** persist_incremental_all calls persist_v2_ns on every default 30s cycle; persist_v2_ns serializes the entire namespace into 256 shards, calls checkpoint_shard for each nonempty shard (each commits MANIFEST and a manifest copy), never calls V2Runtime::append_wal/flush_journal in production, and passes literal row_bytes=128.
- **Evidence:** crates/kvs3-kvcat/src/snapshot.rs:658-706 (line 666 `(ns_state_to_recs(st), 128u64)`, lines 692-705 full shard loop); snapshot.rs:777-796 calls persist_v2_ns every persist_incremental_all; main.rs:561-602 persist loop default 30s; crates/kvs3-kvcat/src/persist2/runtime.rs:226-280 (commit_manifest per shard); grep shows append_wal/flush_journal only defined in runtime.rs and used in tests.
- **Impact:** At state_format=shadow/v2 a 10M-object namespace requires rewriting ~1.28GB of checkpoint data plus ~512 metadata PUTs per 30s cycle, instead of CP-10's 4,096s shard rotation; crash mid-cycle leaves shards at mixed base_seq with no v2 WAL to replay, and checkpoint keys are never cleaned/retained via prev; manifest row_bytes is wrong (128 instead of actual row size).
- **Recommended fix:** Implement incremental v2 WAL append + rotating checkpoint shards within ckpt_round_s, remove full-namespace re-checkpoint from the incremental path, store actual row_bytes, and add crash/restart and write-amplification tests.
- **Verification:** Run a 100k-object namespace with state_format=shadow through one incremental persist and count checkpoint objects/manifest PUTs; grep production callers of append_wal/flush_journal.

### R20-F6: recover_v2 silently skips missing checkpoint shards and its manifest.prev fallback is dead code

- **Severity:** high
- **Category:** data-integrity
- **Confidence:** high
- **Claim:** When a shard object is missing (404), recover_v2 tries manifest.prev copies, but manifest.prev is never populated anywhere; the result `recovered` is ignored (`let _ = recovered;`) and recovery succeeds with a partial namespace.
- **Evidence:** crates/kvs3-kvcat/src/persist2/runtime.rs:567-599 (lines 576-598 fallback and `let _ = recovered;`); grep shows `manifest.prev` is only read at runtime.rs:579 and never assigned in runtime.rs/snapshot.rs.
- **Impact:** A lost or truncated shard (1/256 of keys) is silently omitted from the loaded directory, causing the server to report those objects absent; a missing shard cannot be detected by boot and violates the requirement that written state be loadable by itself. The documented previous-generation fallback never runs.
- **Recommended fix:** Fail closed or restore from a recorded previous generation; populate/rotate manifest.prev on manifest commits; add test with one shard deleted/corrupted.
- **Verification:** Create v2 state, delete one ckpt object, run recover_v2 and assert the result is an error or complete recovery, not a partial BTreeMap.

### R20-F7: v2 MANIFEST CAS conflict discards the checkpoint shard update being committed

- **Severity:** medium
- **Category:** concurrency/data-integrity
- **Confidence:** high
- **Claim:** On MANIFEST CAS conflict, commit_manifest replaces self.manifest with the server copy and then calls commit_manifest_with; commit_manifest_with ignores its `_body` argument and re-clones self.manifest (the server copy), so the shard entry set by checkpoint_shard before the conflict is lost.
- **Evidence:** crates/kvs3-kvcat/src/persist2/runtime.rs:349-398 (line 370 `self.manifest = cur`; lines 383-387 build body2 then call helper; lines 392-398 helper ignores `_body` and clones `self.manifest`), with shard update at runtime.rs:272-278.
- **Impact:** Under any concurrent writer or CAS conflict (e.g., lease off/rotating, stale ETag), the new shard object is written but not referenced by MANIFEST; subsequent recovery misses those records and the checkpoint key is orphaned.
- **Recommended fix:** Retry CAS using the caller's intended manifest state/body (merge cur generation/etag without dropping pending shard/metadata fields), and add a conflict-injection test.
- **Verification:** Inject CondPut::Conflict once with a changed server generation and assert the committed MANIFEST contains the new shard entry.

### R20-F8: Admin API is mounted on the public data listener and the default admin_listen is never activated

- **Severity:** high
- **Category:** security/deployment
- **Confidence:** high
- **Claim:** The main `router` always mounts /v1/admin/* routes, and the separate admin listener is spawned only when `admin_listen_set` is true; admin_listen defaults to 127.0.0.1:7071 with admin_listen_set=false and deploy/kvcat/kvcat.toml does not set it. This contradicts design fleet.md:1578-1583 (data port returns 404 for /v1/admin/*, default admin_listen 127.0.0.1:7071).
- **Evidence:** crates/kvs3-kvcat/src/api.rs:25-51 (main router mounts lines 40-46); api.rs:53-68; crates/kvs3-kvcat/src/main.rs:740-744 (condition on admin_listen_set); crates/kvs3-kvcat/src/features.rs:326-331,451-453 (default 127.0.0.1:7071 but set=false); deploy/kvcat/kvcat.toml has no [features] admin_listen.
- **Impact:** A kvcat bound to a non-loopback `listen` exposes admin endpoints (epoch bump, flags, rules, retire) on the same port/network as the data plane; the intended localhost-only admin socket is not started by default, and the design's 404 safety net is absent.
- **Recommended fix:** Remove /v1/admin/* from the data router (return 404) and always start the admin listener from admin_listen when distinct from listen; update config default/template and add a route-matrix test.
- **Verification:** Start kvcat with default config and request GET /v1/admin/instances on `listen` -> expect 404; request on admin_listen -> expect 200/401 as appropriate.

### R20-F9: kvcat rebuild reports success without doing work; restore/rotate-token commands and admin rollback/none_hash routes are missing

- **Severity:** high
- **Category:** operational-completeness/false-success
- **Confidence:** high
- **Claim:** `kvcat rebuild` validates only --bucket and prints {"ok": true} returning 0 without listing/rebuilding anything; `restore` and `rotate-token` return 78 'not available'; api.rs has no /v1/admin/ns/{ns}/rollback or /v1/admin/none_hash/reset routes. Drill scripts invoke unsupported args (`restore --generation`, `export-v1 --out`), so real drills cannot succeed.
- **Evidence:** crates/kvs3-kvcat/src/main.rs:850-871; crates/kvs3-kvcat/src/api.rs:26-46 (routes list ends at gc/retry); scripts/drills/manifest_restore.sh:41 (`kvcat restore --ns ... --generation`), scripts/drills/export_v1.sh:44 (`kvcat export-v1 ... --out`); design fleet.md:1414-1476 requires all commands + rollback route.
- **Impact:** Disaster recovery (KPI-28/GR-04) and AV-12 substitutes report success or are unavailable; automated drills/runbooks can falsely record a passing rebuild while no catalog was rebuilt, and the documented rollback/none_hash reset APIs return 404.
- **Recommended fix:** Implement the documented commands/routes or return nonzero not-implemented (never `ok:true`) and align drill scripts; add CLI/HTTP integration tests that assert actual effects.
- **Verification:** Run `kvcat rebuild --bucket X` against a bucket containing kv objects and assert no change; request rollback route; run drill scripts without --dry-run against a test kvcat.

### R20-F10: AV-12 secret rotation/hot-reload is not implemented on either kvcat or engine

- **Severity:** high
- **Category:** security/lifecycle
- **Confidence:** high
- **Claim:** kvcat loads auth/admin/fleet token files only once at startup; kvcat::secret::SecretFile and its reload_if_changed are unused; engine loads catalog_token_file only during initial init; no secret_generation/restore_seconds metrics or secret_reloaded events exist and rotate-token/issue-token subcommands are absent.
- **Evidence:** crates/kvs3-kvcat/src/config.rs:428-445 (load once in main); crates/kvs3-kvcat/src/secret.rs:6-54 with no non-test callers (grep); crates/kvs3-kvcat/src/main.rs has only TLS watcher at 701-726; crates/kvs3-engine/src/lib.rs:2886-2904, 3246; grep for secret_generation/restore_seconds/secret_reloaded returns nothing.
- **Impact:** Rotating fleet/token keys requires fleet-wide restart, and engine 401 does not reload catalog token; a rotated file is stale until restart, recreating the RC-86 operational gap AV-12 was meant to close.
- **Recommended fix:** Wire SecretFile watchers into kvcat config/auth and engine catalog token (1s mtime/inode/length poll, retain last good on invalid), implement 401 single reload+retry, export secret_generation, add rotate-token/issue-token.
- **Verification:** Rewrite token file while kvcat/engine run and verify new token accepted within 2s without restart; check secret_generation metric/event.

### R20-F11: Many declared kvcat features are parsed but never consumed; multi-bucket scheduling (AV-08) is not implemented

- **Severity:** high
- **Category:** completeness/configuration
- **Confidence:** high
- **Claim:** max_objects, delta_log_max_changes, ckpt_round_s, reconcile_pages_per_s, ha, read_focus, and rule_bucket appear only in features.rs parsing/defaults; no non-test code reads them. features.buckets is used only as an allowlist, and hier_share has no production caller.
- **Evidence:** crates/kvs3-kvcat/src/features.rs:121-156,218-244; grep across crates/kvs3-kvcat/src excluding features.rs/tests yields no refs for those names; state.rs:1906 only allowed_bucket uses cfg.buckets(); crates/kvs3-kvcat/src/shares.rs:159-209 hier_share only referenced in tests/shares.rs; config.rs:367-380 buckets() only config/allowlist.
- **Impact:** Operators can configure CS-04 capacity protection (max_objects), CP-04 delta log bound, CP-10 checkpoint pacing, CP-13 reconcile pace, AV-07 HA, DP-18 read_focus, AV-10 rule_bucket and AV-08 multi-bucket allocation and receive no effect or warning, while the design's scale/HA/capacity guarantees remain unmet.
- **Recommended fix:** Implement each behavior or reject/mark feature unsupported with a warning/metric; wire buckets()/hier_share into per-bucket allocation and accounting; add behavior tests per feature rather than parser-only tests.
- **Verification:** For each feature set a non-default value and assert observable behavior (e.g. max_objects stops eviction/writes; delta_log_max_changes trims log; buckets allocates shares).

### R20-F12: CP-09 compact directory kernel is not integrated; live directory remains the String-keyed legacy kernel

- **Severity:** high
- **Category:** scale/memory
- **Confidence:** high
- **Claim:** kernel.rs documents that the live directory still uses the legacy String kernel and exposes KeyId/Slab/time-wheel types with no production references; NsState continues to use HashMap<String, Obj>, BTreeSet<String> present_keys/leaf indexes and string key tables.
- **Evidence:** crates/kvs3-kvcat/src/kernel.rs:1-4 (explicit comment), no `kernel::`/Kernel refs outside kernel.rs; crates/kvs3-kvcat/src/state.rs:207-277 (HashMap<String, Obj>, String-keyed BTreeSets).
- **Impact:** RC-33/KPI-26 (<=200 B/object, 10M objects <=2.5GB RSS) cannot be met; 10M-object state remains multi-GB and String churn/persistence sizes remain large, blocking P2 exit criteria.
- **Recommended fix:** Either migrate NsState/state persistence to the compact KeyId/Slab kernel (with serialization format v2) or explicitly mark CP-09/10M target unimplemented; add RSS/object memory measurement test.
- **Verification:** Run 1M/10M object memory benchmark and inspect NsState layout/serialized size; check whether KeyId/Slab is used by state.rs.

### R20-F13: Rust engine metric FFI contract diverges from Python Emitter: engine_metric_descs is 2-tuples and stats_frame/drain_samples are missing

- **Severity:** high
- **Category:** protocol/observability/false-green
- **Confidence:** high
- **Claim:** Rust engine_metric_descs returns 9 (name, kind) 2-tuples, while Python Emitter and _engine_metric_defs unpack 4-tuples; Rust Engine defines neither stats_frame nor drain_samples, so vllm_tier._get_stats never constructs Emitter in real native deployments. Tests use a fake engine with stats_frame/drain_samples and 4-tuple descs, masking the mismatch.
- **Evidence:** crates/kvs3-engine/src/lib.rs:6889-6904 (2-tuples); python/kvs3/metrics.py:219-230, 490-508 (`name, kind, labels, help_text = item`; has_native requires hasattr stats_frame); python/kvs3/metrics.py:514,541; python/kvs3/vllm_tier.py:1378-1385; tests/unit/test_r51_tier.py:250-266 fake Eng.
- **Impact:** New engine metrics/histograms and per-step samples are not exported to vLLM in production (Emitter permanently disabled), EN-14/DP-16 observability is false-green, and any future 4-tuple fix still lacks stats_frame/drain_samples.
- **Recommended fix:** Implement stats_frame()/drain_samples() on Engine and return 4-tuples (name, kind, labels, help) from engine_metric_descs; add contract test against real _native rather than a fake engine.
- **Verification:** In an installed-wheel contract test, call `_native.engine_metric_descs()` and construct Emitter with Engine; assert len(descs)>0 and stats_frame/drain_samples exist and decode samples.

### R20-F14: Real _native.Completion lacks the `merged` field required by §3.3/CS-08; only mock Completion has it

- **Severity:** medium
- **Category:** protocol/API
- **Confidence:** high
- **Claim:** CompletionData/Completion in Rust has no merged field or getter, and Python never reads c.merged; design §3.3 requires `merged: bool` (default false) and says Python must report 0 bytes for merged segment writes, while tests only construct the mock vLLM Completion with merged=True.
- **Evidence:** crates/kvs3-engine/src/lib.rs:472-485, 5297-5318 (no merged); python/kvs3/vllm_tier.py:939-985, 1170-1197 (_record_store_result ignores merged); tests/mock_vllm/vllm/v1/kv_offload/tiering/base.py:83,104; tests/unit/test_r50_dp01.py:17-28 tests mock only.
- **Impact:** Segment/merged store completions report nonzero transfer bytes/time to vLLM backpressure (double counting), and the FFI contract test is false-green because it never inspects the real native Completion.
- **Recommended fix:** Add merged to CompletionData/Completion with PyO3 getter, set it for merged/segment synthetic jobs, use it in _record_store_result to report 0 bytes, and test the real _native object.
- **Verification:** Instantiate real `_native.Completion` and assert hasattr(c,'merged'); submit a coalesced store and assert JobResult transfer bytes/backpressure behavior.

### R20-F15: Engine::log_event discards Python kv fields; shared logger can panic on UTF-8 truncation

- **Severity:** medium
- **Category:** observability/robustness
- **Confidence:** high
- **Claim:** The PyO3 Engine::log_event ignores its kv argument and calls logging::log_event with an empty kv slice, so EN-22 structured fields from Python are dropped; obs::log_event truncates at byte 3072 with String::truncate, which panics if that byte is not a UTF-8 char boundary.
- **Evidence:** crates/kvs3-engine/src/lib.rs:6152-6162 (`let _ = kv; logging::log_event(..., "", "", "")`); crates/kvs3-engine/src/logging.rs:16-25 forwards to log_event_flat with &[]; crates/kvs3-common/src/obs.rs:138-143 `line.truncate(3072)`, while esc() limits by chars and preserves non-ASCII.
- **Impact:** admission_deny/tentative_timeout/weights_verdict etc. lose all structured kv fields over the native log bridge, and a >3KiB JSON line with multibyte values can panic the logging/background call path.
- **Recommended fix:** Convert the Python dict to bounded (&str,&str) pairs (whitelist/truncate) before calling obs::log_event, and truncate on a char boundary (or back up to is_char_boundary).
- **Verification:** Call `_native.log_event` with a kv dict and capture stderr to assert fields appear; fuzz/property test obs::log_event with multibyte long strings >3KiB.

### R20-F16: BwEstimator accepts invalid samples: blocked=0 hardcoded, job elapsed includes permit/retry waits, 40s growth not 30s

- **Severity:** medium
- **Category:** admission/performance
- **Confidence:** high
- **Claim:** ReadExec::finish always constructs Sample with blocked: 0.0 and computes rate as rx/elapsed where started is the first-row dispatch time (so subsequent permit waits/retries/abort time lower the rate); budget.rs gates valid samples on blocked<0.05 but never sees nonzero; cap() raises exploration cap only 40s after last valid sample, not the designed 30s.
- **Evidence:** crates/kvs3-engine/src/read_exec.rs:794-817 (blocked: 0.0; secs = started.elapsed); read_exec.rs:755-764 sets started on first row dispatch; crates/kvs3-engine/src/budget.rs:42-50, 59-75 (blocked>=0.05 guard; valid_ms + 40_000).
- **Impact:** Congestion-stalled jobs (permit/retry waits) produce low-rate 'valid' samples that shrink cap_est for 40-50s and suppress cold admission; partial/aborted jobs with >=8 ok rows also count, contradicting ADR-04's sample validity rules.
- **Recommended fix:** Measure blocked/queue time and bytes over service-active time, exclude jobs blocked >=5% or aborted before completion, and raise at valid_ms+30_000; add tests for blocked samples and growth timing.
- **Verification:** Unit test BwEstimator with blocked>=0.05 sample does not change cap; verify cap halves/grows after 30s; integration test draining permits does not lower cap.

### R20-F17: Fencing degraded mode is only a metric/log; HA and state_format=v2 are not blocked when conditional writes fail (RustFS 1.0.7)

- **Severity:** high
- **Category:** compatibility/data-integrity
- **Confidence:** medium
- **Claim:** When probe_fencing returns Degraded/Unknown, main only stores fencing_mode and logs; there is no config/boot gate that restricts to single instance + flock or forbids ha/state_format=v2, and the `ha` feature is never read. On RustFS 1.0.7 where conditional-write semantics are unverified, the design's degradation contract (ADR-12: degraded = single instance + flock, no standby, no v2) is not enforced.
- **Evidence:** crates/kvs3-kvcat/src/main.rs:253-276 (lease mode path) and 679-698 (lease off path) only set st.fencing_mode; grep for fencing_mode shows only metric reads; crates/kvs3-kvcat/src/features.rs:218-224 `ha` default false with no non-test reader; config.rs validate has no degradation check.
- **Impact:** Deploying on RustFS 1.0.7 can run two kvcat writers and/or v2 state with no fencing even after the self-check reports degraded, risking silent catalog overwrite/split-brain; the compatibility-matrix promise for 1.0.7 is not implemented.
- **Recommended fix:** After the fencing probe, enforce degraded mode: require acquired flock for single-instance serving, refuse state_format=v2/HA/lease standby, and expose/validate configuration accordingly; add a degraded-store test.
- **Verification:** Inject Unsupported/501 conditional-write store with state_format=v2 and ha=true and assert startup/readyz refuses; check two-instance behavior against a degraded mock.

### R20-F18: RegisterResponse authority hardcodes row_bytes=0 and state_format=v1; register does not reject duplicate_instance or revoke old-boot claims

- **Severity:** medium
- **Category:** protocol/lifecycle
- **Confidence:** high
- **Claim:** KvcatState::authority always returns row_bytes: 0 and state_format: "v1" regardless of configured state_format/ns metadata; register_with simply overwrites inst.boot_id/caps and never returns 409 duplicate_instance or revokes old-boot claims when a new boot registers for an id whose old boot recently heartbeated.
- **Evidence:** crates/kvs3-kvcat/src/state.rs:3138-3148; state.rs:3277-3314 (boot_id/caps assignment, no duplicate check); heartbeat later detects boot change and revokes claims only opportunistically at state.rs:3513-3515; design §3.4/ADR-20 requires authority fields and 409 duplicate_instance within 5s.
- **Impact:** Engines cannot learn actual authority row_bytes/state_format (row/state validation gaps), and two live processes sharing an instance id can alternate boot_id and revoke each other's claims instead of one being rejected at registration, causing churn/duplicate writes.
- **Recommended fix:** Populate Authority from cfg/ns metadata (row_bytes, state_format, temp TTL/grace), implement duplicate_instance 409 against live heartbeat window, and revoke old-boot claims atomically; add tests.
- **Verification:** Register two boot_ids for same instance within 5s -> expect 409; inspect register response authority after configuring state_format=v2 and row_bytes; assert old claims revoked only after accepted new registration.

### R20-F19: Engine capability advertisement omits bf16/seg2_read and unconditionally advertises unimplemented mac_v2

- **Severity:** medium
- **Category:** protocol/completeness
- **Confidence:** high
- **Claim:** Register sends only snap_fuzzy/timeline/permits/publish_replay; heartbeat sends snap_fuzzy/timeline/permits/publish_replay/mac_v2. `bf16` and `seg2_read` are never advertised even if configured, while `mac_v2` is advertised even though the engine implements no MAC v2 feature/verification (only config field exists). The engine also never requests ?filter=bf16, so CP-05's bf16 snapshot is server-only dead code.
- **Evidence:** crates/kvs3-engine/src/lib.rs:3085-3090; lib.rs:4240-4247; grep shows no mac_v2/bf16/snapfmt bf16 implementation in engine; python/kvs3/features.py:118-123; design §3.4/§3.6.
- **Impact:** Capability negotiation is wrong in both directions: kvcat cannot gate seg2/bf16 clients on real capability, and peers may assume MAC v2 support that does not exist. Turning on filter_bf16 has no usable client path.
- **Recommended fix:** Compute caps from resolved features and actual implementation; only advertise implemented capabilities; implement bf16 snapshot client decode/request if CP-05 is claimed; add contract test asserting advertised caps match configured features.
- **Verification:** Inspect RegisterRequest/HeartbeatRequest caps with each feature toggled; request snapshot?filter=bf16 and verify engine decodes it.

### R20-F20: drain_jobs flushes pending merged stores then immediately cancels queued PUTs, and engine drain ignores flush_ms and does not flush publish queue

- **Severity:** medium
- **Category:** data-loss/lifecycle
- **Confidence:** medium
- **Claim:** Python drain_jobs flushes all _pending_stores via _flush_bucket (which submits PUT jobs), then calls eng.drain(cancel_queued=True); engine drain immediately fail_queued_puts with FAIL_CANCELLED before waiting, so newly flushed jobs still queued can be dropped; drain also ignores flush_ms and never flushes pending_publishes.
- **Evidence:** python/kvs3/vllm_tier.py:1271-1275; engine drain lib.rs:6629-6644 (fail_queued_puts on cancel_queued; `let _ = flush_ms`), publish loop lib.rs:4814-4866; design RC-74/§3.3.
- **Impact:** Rows waiting in the Python segment/merge buffer at reset_prefix_cache/weight-switch can be cancelled before upload, and publishes completed just before drain can remain unpublished across namespace/weight switch, recreating RC-74 partial write loss.
- **Recommended fix:** Do not cancel freshly flushed writes: drain with cancel_queued after flushing publishes, or let drain flush/wait for pending_publishes and honor flush_ms; add test that buffered rows survive drain.
- **Verification:** Submit single-chunk stores, call drain_jobs immediately, poll completions and assert upload/publish occurred; verify flush_ms=... waits for pending publishes.

### R20-F21: Duplicate background loops run in production: main spawns claim reaper/verify while runtime::run also runs them every 500ms

- **Severity:** low
- **Category:** lifecycle/performance
- **Confidence:** high
- **Claim:** main.rs spawns a 500ms claim_reaper loop and a verify_interval_ms verify loop, and also spawns kvs3_kvcat::runtime::run, which every 500ms calls claim_reaper_tick and verify_pending_tombstones again; the configured verify_interval_ms is ignored by the runtime loop.
- **Evidence:** crates/kvs3-kvcat/src/main.rs:463-507 and 728-735; crates/kvs3-kvcat/src/runtime.rs:22-47.
- **Impact:** Claim revocation and tombstone HEAD verification run at double cadence (and verify concurrency can exceed cfg.verify_concurrency), causing unnecessary S3 HEAD traffic and duplicate loop age metrics.
- **Recommended fix:** Choose one owner for these loops: either keep main loops and run runtime::run only for deterministic/simulation Env, or remove the duplicate main loops; respect verify_interval_ms.
- **Verification:** Instrument claim_reaper/verify counters per second in production config and compare to configured intervals; count duplicate calls.

### R20-F22: Credentials still derives Debug and exposes secret_access_key/session_token (SE-03 Secret type not implemented)

- **Severity:** low
- **Category:** security/credentials
- **Confidence:** high
- **Claim:** kvs3_common::s3::sigv4::Credentials derives Debug and prints secret_access_key/session_token in cleartext; the design's Secret newtype/redaction across Credentials/kvcat/engine/client tokens was not implemented (only Kvcat Config has a hand-written Debug redaction).
- **Evidence:** crates/kvs3-common/src/s3/sigv4.rs:8-12; crates/kvs3-kvcat/src/config.rs:255-277 (manual redaction only for Config); no crates/kvs3-common/src/secret.rs; design fleet.md:1585-1595.
- **Impact:** Any debug formatting/logging/panic capture of Credentials can leak the S3 secret or session token; SE-03's credential boundary/SE03-U1 assertions are not met.
- **Recommended fix:** Introduce a redacted Secret wrapper (no Display/Serialize, Debug=***, constant-time compare) for Credentials and token/key fields; add a test that Debug output contains no secret.
- **Verification:** Format `{:?}` of Credentials with a known secret and assert it is absent; grep no raw String fields in Credentials.

## Rejected / uncertain
- Boot gate race: boot.rs sets boot.listed=true before inserting the Loading NsLoad entries for discovered namespaces (boot.rs:304-311, no await between but multi-thread runtime can interleave). A request in that narrow window could see gate Ready for a persisted ns; low probability and not directly reproduced, so not reported as confirmed.
- read_exec v2 never increments budget.inflight_read_bytes (ReadGuard is only used in get.rs), so stats_map inflight_read_bytes is 0 and update_read_demand adds 0; most v2 demand uses ReadExec::demand so impact appears limited to diagnostics/mixed paths; uncertain whether any other caller relies on it.
- admin_router lacks the 8 MiB DefaultBodyLimit applied to main router (api.rs:53-68 vs 48), so admin endpoints use axum's default limit; minor unless large admin bodies are expected.
- strict_parse default false intentionally means claim/publish accept noncanonical keys; this is part of the unflipped-defaults finding rather than a separate bug.
- scripts/drills/export_v1.sh passes --out that kvcat export-v1 rejects; grouped with the CLI completeness finding rather than listed separately.
