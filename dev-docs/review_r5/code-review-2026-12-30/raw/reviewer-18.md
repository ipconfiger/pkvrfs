# Reviewer R18 — Mocks3/bench/loadgen/test harness fidelity

**Overall:** The test doubles and load/bench tools contain several concrete fidelity and false-green defects: mocks3 error bodies disagree with their own x-amz-request-id header, single-object DELETE and multipart paths bypass fault injection/stats, bucket and save persistence are not concurrency-safe, LIST omits LastModified/delimiter and still clones full bodies, the fixture recorder records wrong RustFS cases while tests pin mock-authored XML, FakeKvcat returns JSON for the binary snapshot endpoint (making the 410 reload test pass without a successful reload), benchpeer has a pwrite offset bug, leaves query values percent-encoded, races conditional PUTs, and applies PUT faults after committing, the harness waits on kvcat healthz instead of readyz, the dual-backend suite does not reset RustFS state and several cases never exercise RustFS, and loadgen audit/drive have credential and validity gaps.

**Scope:** Read-only review of HEAD c207e92 focusing on crates/kvs3-mocks3/src/*, crates/kvs3-bench/src/*, crates/kvs3-loadgen/src/*, tests/support/*, tests/engine/fake_kvcat.py, tests/mocks3/*, with relevant callers/tests in kvcat/engine/common inspected for confirmation.

## Checks performed
- Read handoff-r5.md, R5_DEV_PLAN/verification/delivery sections for EN-06/07/12/13/18/29/31 and CP-13 requirements
- Read crates/kvs3-mocks3/src/{api,faults,store,persist,iam,rustfs_rules,main}.rs and tests/mocks3/* plus tests/contract/test_en12_persistence.py
- Read crates/kvs3-bench/src/{bodies,rules,server,hostcpu}.rs and bins plus tests
- Read crates/kvs3-loadgen/src/{drive,audit,vs3,record,compare,keys,gen_state,main}.rs
- Read tests/support/{harness,s3_raw,iam_eval,keyspace,fake_engine,redlist}.py and tests/support/chaos/* plus tests/engine/fake_kvcat.py and tests/engine/test_engine.py
- Inspected kvcat healthz/readyz/role middleware, kvcat LIST/LastModified usage, engine kvcat_client snapshot decoding, and kvs3-common build_query/encoding to verify triggers
- Ran a small read-only Python probe launching target/debug/mocks3 to sanity-check signed special-character PUT behavior

## Findings

### R18-F1: mocks3 error body RequestId is hardcoded to "mocks3" and disagrees with the unique x-amz-request-id header

- **Severity:** medium
- **Category:** protocol/fidelity
- **Confidence:** high
- **Claim:** Every mocks3 error XML contains <RequestId>mocks3</RequestId> even though the add_request_id middleware emits a unique x-amz-request-id response header, violating the delivery requirement that the header and body request id match.
- **Evidence:** crates/kvs3-mocks3/src/api.rs:42-59 generates a unique id and inserts it as x-amz-request-id; crates/kvs3-mocks3/src/rustfs_rules.rs:50-58 hardcodes <RequestId>mocks3</RequestId>; crates/kvs3-mocks3/src/api.rs:230-233 builds errors via error_xml without passing RequestId. Design: dev-docs/review_r5/design/delivery.md:667,792 requires a unique x-amz-request-id consistent with the error body.
- **Impact:** Operators/tests cannot correlate an S3 error body with its HTTP response header; fixtures and tests encode the wrong id. Any end-to-end assertion that error RequestId == x-amz-request-id will fail on every error.
- **Recommended fix:** Pass the RequestId from request extensions into s3_error/error_xml (or add a response middleware that rewrites the placeholder), and update sample fixtures/tests to assert header/body equality with a per-request unique id.
- **Verification:** Send a signed GET for a missing key to mocks3 and compare the response x-amz-request-id header with the <RequestId> element in the body; add a unit/integration assertion in tests/mocks3.

### R18-F2: DeleteObjects requires s3:ListBucket in addition to per-key s3:DeleteObject

- **Severity:** medium
- **Category:** protocol/API
- **Confidence:** high
- **Claim:** mocks3 rejects the entire DeleteObjects request with 403 when the account lacks s3:ListBucket, before checking per-key s3:DeleteObject as required by the EN-12 action map.
- **Evidence:** crates/kvs3-mocks3/src/api.rs:1050-1052 returns denied() if !can(..., "s3:ListBucket", bucket); per-key s3:DeleteObject checks only occur later at api.rs:1088-1094. Design dev-docs/review_r5/design/verification.md:1209 maps DeleteObjects to per-key s3:DeleteObject and specifies verify->authz->object order; no bucket-level ListBucket gate is specified.
- **Impact:** A least-privilege account granted only s3:DeleteObject cannot use DeleteObjects on mocks3, whereas the same credential behaves differently on RustFS/real S3; the IAM semantic suite cannot catch this because the fixture policies all grant ListBucket.
- **Recommended fix:** Remove the bucket-level s3:ListBucket gate from delete_bucket_objects and rely on bucket_missing plus per-key s3:DeleteObject authorization (plus any explicit existence check appropriate after authz); add a semantic case for an account with DeleteObject but no ListBucket.
- **Verification:** Add a policy/account with only s3:DeleteObject for a key and POST ?delete=; assert 200 with <Deleted> on both mocks3 and RustFS.

### R18-F3: mocks3 fault injection and stats are bypassed on single DELETE, multipart POST, and non-first DeleteObjects keys

- **Severity:** medium
- **Category:** fault-injection/fidelity
- **Confidence:** high
- **Claim:** mocks3 applies DELETE/ PUT fault rules inconsistently: single-object DELETE and multipart POST never call match_rule/stats, and batch DeleteObjects matches a fault rule only against the first key in the request.
- **Evidence:** crates/kvs3-mocks3/src/api.rs:930-984 (delete_object_or_abort) has no st.store.stats.begin, no match_rule("DELETE", ...), no apply_action_delay, and no action_status_response; crates/kvs3-mocks3/src/api.rs:800-928 (multipart_post) has no stats.begin/match_rule/apply_action_delay/status; crates/kvs3-mocks3/src/api.rs:1065-1074 matches DELETE rules only with first_key and returns whole-request action/status. Only put_object_inner/get/head/list paths use the guard and fault matcher.
- **Impact:** Tests/chaos cannot inject DELETE failures through single-object DELETE (used by cleanup/GC/abort) or Complete/Initiate faults; a DELETE fault rule keyed to a non-first object never fires; /_mock/stats omits DELETE/POST activity. This hides failure paths and makes metrics incomplete.
- **Recommended fix:** Add the same stats guard, match_rule/op delay/status handling, and (for DeleteObjects) per-key fault evaluation to delete_object_or_abort and multipart_post; define whether a batch fault applies per key or whole request and test both.
- **Verification:** POST a DELETE fault for a key to mocks3 then issue DELETE /bucket/key and assert the configured status/delay and stats count; POST a DeleteObjects request whose second key matches a fault rule and assert per-key error/status behavior.

### R18-F4: mocks3 does not persist buckets; strict-buckets state is lost on restart and admin-created buckets are not saved

- **Severity:** medium
- **Category:** persistence/data-integrity
- **Confidence:** high
- **Claim:** The persistence format stores only objects, not the bucket set, so bucket metadata (especially empty buckets under --strict-buckets) disappears across a --data-dir restart; the admin create-bucket route also skips save().
- **Evidence:** crates/kvs3-mocks3/src/store.rs:223-230 reconstructs buckets only from snap.objects; crates/kvs3-mocks3/src/store.rs:235-236 create_bucket stores only in memory; crates/kvs3-mocks3/src/api.rs:1242-1245 create_bucket_admin does not call save; crates/kvs3-mocks3/src/persist.rs:52-83 saves only per-object files and .meta.json, with no bucket record; import_snapshot at store.rs:362-369 likewise rebuilds buckets only from objects.
- **Impact:** A strict-buckets mocks3 restarted before any object write returns NoSuchBucket for previously created buckets, unlike RustFS; bucket/create/delete lifecycle tests with persistence can report false failures or hide missing bucket persistence.
- **Recommended fix:** Persist a bucket manifest (e.g. <dir>/buckets.json or fields in .meta.json) atomically with objects, load it in with_strict, and ensure create_bucket/delete_bucket/admin create all save under the persistence lock.
- **Verification:** Start MockS3(accounts=..., strict_buckets=True, data_dir=D), create bucket B via admin and via signed PUT, stop and restart with same D; assert HEAD/GET bucket and LIST succeed and uncreated bucket still returns NoSuchBucket.

### R18-F5: mocks3 persistence save_snapshot races with concurrent mutations/deletes and uses a non-unique temp meta path

- **Severity:** medium
- **Category:** concurrency/lifecycle
- **Confidence:** medium
- **Claim:** MockStore::save serializes neither the snapshot read nor save_snapshot, and several callers call it after releasing cond_lock; concurrent saves share .meta.tmp-<pid> and can interleave object writes with stale-file cleanup, resurrecting deleted objects or removing newly written files.
- **Evidence:** crates/kvs3-mocks3/src/store.rs:257-260 save() takes no lock and snapshots memory separately; store.rs:315-335 delete_one returns without saving while holding cond_lock; crates/kvs3-mocks3/src/api.rs:977-979 and 1097-1107 call save() after delete_one; crates/kvs3-mocks3/src/persist.rs:43 uses .meta.tmp-{process::id()} (same path for concurrent saves in one process) and persist.rs:73-82 removes any .json not in that save's keep set.
- **Impact:** Under concurrent PUT/DELETE/DeleteObjects with --data-dir, the on-disk object set can diverge from live memory (e.g. a deleted object file recreated by an earlier save after a later cleanup), and restart loads resurrected objects; concurrent saves can also rename/corrupt the shared meta temp file.
- **Recommended fix:** Add a dedicated persistence mutex in MockStore and hold it across snapshot+write+cleanup; call save while cond_lock is held (or make delete_one save internally), and make meta temp filenames unique (reuse TMP_SEQ) then fsync/rename atomically.
- **Verification:** Stress test with --data-dir: concurrent PUTs and DeleteObjects/Deletes on disjoint keys, then stop and restart and compare loaded objects to the live snapshot; also run two concurrent admin snapshot imports/puts and check for errors/corruption.

### R18-F6: mocks3 LIST response omits LastModified and delimiter/CommonPrefixes despite CP-13 requirements

- **Severity:** medium
- **Category:** protocol/API
- **Confidence:** high
- **Claim:** mocks3 LIST XML emits only Key/Size/ETag and ignores delimiter; list_bucket_inner has no delimiter/ListOpts support and MemoryStore::list_sync cannot produce common prefixes or last-modified times.
- **Evidence:** crates/kvs3-mocks3/src/rustfs_rules.rs:68-101 list_xml has no <LastModified> and no <CommonPrefixes>; crates/kvs3-mocks3/src/api.rs:1137-1166 parses only prefix/max-keys/continuation-token/start-after and passes only (key,len,etag); crates/kvs3-common/src/s3/memory.rs:166-188 list_sync signature has no delimiter and StoredObject has no last_modified. Design catalog.md:1522,1545 and CP-13 require ListOpts delimiter, common_prefixes, and last_modified (already added by CP-02).
- **Impact:** S3 clients using delimiter=/ receive a flat listing without CommonPrefixes; kvcat's WAL cleanup relies on ListEntry.last_modified to retain segments for 7 days (crates/kvs3-kvcat/src/snapshot.rs:413), so mocks3 always yields None and tests cannot detect retention bugs; reconcile adoption timestamps are untestable against mocks3.
- **Recommended fix:** Extend MemoryStore/StoredObject with last_modified and list options (prefix/delimiter/token), implement CommonPrefixes and LastModified XML in list_xml, and add semantic cases for delimiter and LastModified parsing.
- **Verification:** PUT objects with delimiter=/, list and compare XML with RustFS 1.1.0; assert <LastModified> is present and parsed to a non-None timestamp by S3Store::list on mocks3.

### R18-F7: mocks3 GET and LIST still clone full object bodies despite EN-12 storage-kernel/EN12-6 requirement

- **Severity:** medium
- **Category:** performance/design-gap
- **Confidence:** high
- **Claim:** MemoryStore::get_sync and list_sync return cloned StoredObject values (including Vec<u8> bodies), and mocks3 GET clones the body again before streaming; LIST of large rows copies every row body even though only size/etag are needed.
- **Evidence:** crates/kvs3-common/src/s3/memory.rs:142-149 get_sync clones the map value; crates/kvs3-common/src/s3/memory.rs:174-180 list_sync clones each StoredObject; crates/kvs3-mocks3/src/api.rs:499 and 518 call get() then obj.body.clone(); crates/kvs3-mocks3/src/api.rs:1158-1165 calls list_sync and discards bodies after cloning. Design verification.md:1160-1172 and 1253 (EN12-6) require Bytes/Arc sharing, list_sync not cloning bodies, and <=64 MiB resident increase for 512 concurrent GETs.
- **Impact:** Each GET makes two full-body copies, and a 1000-key LIST page of 20 MiB rows can allocate ~20 GiB transiently; this can OOM the mock and contradicts the claimed EN-12 storage/perf fix, while semantic tests do not measure it.
- **Recommended fix:** Switch StoredObject bodies to Bytes/Arc, return headers/metadata or clones of cheap handles from get_sync/list_sync, and have mocks3 send ranges/slices without cloning; add the EN12-6 concurrency/memory check.
- **Verification:** Inspect allocation behavior or run a test with 64x20 MiB objects and 512 concurrent GETs plus a 1000-row LIST; measure RSS delta and assert the design bound.

### R18-F8: Fixture recorder records wrong RustFS cases and tests never consume recorded fixtures

- **Severity:** medium
- **Category:** test-quality/false-green
- **Confidence:** high
- **Claim:** record_fixtures.py does not create the bucket or precondition object, mislabels wrong-secret 403 as access_denied, writes into tests/mocks3/fixtures/recorded, and the Rust tests still assert hand-written mocks3 RequestId fixtures instead of recorded RustFS bodies.
- **Evidence:** tests/mocks3/record_fixtures.py:46-62 uses PUT precondition_failed on nonexistent /bucket/kv/cond.kv (If-Match on missing key returns 404 NoSuchKey, not 412 PreconditionFailed), access_denied uses Creds(access_key, "wrong-secret") (signature failure, not IAM AccessDenied), never creates args.bucket (could return NoSuchBucket instead of NoSuchKey), and default --out is fixtures/recorded; crates/kvs3-mocks3/src/rustfs_rules.rs:144-145,187-195 assert SAMPLE_404_BODY/SAMPLE_BAD_NAME_BODY (with <RequestId>mocks3</RequestId>) equal tests/mocks3/fixtures/sample_404.xml/sample_bad_name.xml; tests/contract/test_en12_persistence.py:44-52 only checks fail-closed exit 78 and source substrings.
- **Impact:** The 'real RustFS fixture recording' path would record incorrect status/body pairs if run, and the current fixture tests are circular (mock output compared with mock-authored file), giving false confidence in error-body fidelity.
- **Recommended fix:** Create the fixture bucket and precondition object before cases, use a real low-privilege account/policy for AccessDenied, record status+headers+body, and wire tests to compare against recorded artifacts (or clearly mark hand-written fixtures and remove the real-RustFS claim).
- **Verification:** Run record_fixtures.py against RustFS 1.1.0 and assert recorded precondition is 412 with PreconditionFailed, access_denied is policy AccessDenied, not_found is NoSuchKey, and make a contract test load/compare the recorded files.

### R18-F9: FakeKvcat returns JSON from /snapshot while engine requires binary KVS3SNP2, making snapshot-reload test false-green

- **Severity:** high
- **Category:** test-double/false-green
- **Confidence:** high
- **Claim:** FakeKvcat's /v1/ns/{ns}/snapshot endpoint returns a JSON object, but the engine's snapshot client decodes KVS3SNP2 binary; the 410 reload test only checks snapshot_calls and read_ready, so it passes while snapshot decoding fails and no state is applied.
- **Evidence:** tests/engine/fake_kvcat.py:74-78 sends JSON {ns,seq,keys,filter,built_at_ms}; crates/kvs3-engine/src/kvcat_client.rs:778-789 requests GET /v1/ns/{ns}/snapshot and calls decode_snapshot_bytes; crates/kvs3-engine/src/lib.rs:4073-4100 logs snapshot reload failure and sets catalog_down_start while read_ready stays true; tests/engine/test_engine.py:275-285 only waits for snapshot_calls to increase and asserts read_ready is true.
- **Impact:** The engine's 410 -> snapshot reload -> apply_decoded_snapshot path is not actually exercised by the Python engine tests; a broken snapshot decoder/applier or wrong content type would still pass this test, and the engine enters a catalog-down state invisibly.
- **Recommended fix:** Make FakeKvcat encode a valid minimal KVS3SNP2 snapshot (using kvs3.snapfmt format or a tiny fixture) with configurable seq/keys, and assert the engine cleared catalog_down_start / applied expected presence instead of only counting HTTP calls.
- **Verification:** Run test_en11 with a deliberately corrupt snapshot from FakeKvcat and confirm the test fails; then return valid binary snapshot and assert a known key becomes present/hit after reload.

### R18-F10: benchpeer BodyStore::write_body double-advances pwrite offset on partial writes

- **Severity:** medium
- **Category:** correctness/data-integrity
- **Confidence:** high
- **Claim:** write_body passes offset `off + (n - left)` to pwrite and also increments `off += r`, so a short pwrite writes the next chunk at an advanced-by-2r offset, leaving gaps/wrong bytes and mismatching the recorded xxh3.
- **Evidence:** crates/kvs3-bench/src/bodies.rs:118-145: `let mut off = written; let mut left = n; ... libc::pwrite(fd, buf.as_ptr(), left, off + (n - left)); ... left -= r; off += r;`. For r<n, next offset is written + 2r instead of written + r.
- **Impact:** Under any short pwrite (signal/partial write on memfd) the generated benchmark object body is corrupted while its advertised xxh3 is computed from the correct source buffer, causing false xxh3/spot-check failures and invalid measurements.
- **Recommended fix:** Use either `off` alone (increment off by r and pass off) or `written + (n - left)` (do not also increment off), and add a unit test with a forced short-write wrapper.
- **Verification:** Refactor pwrite loop to one offset variable; construct a test/helper that forces pwrite to return fewer bytes and verify the resulting file equals the expected pattern and xxh3.

### R18-F11: benchpeer parse_query leaves query values percent-encoded, breaking LIST/MaxKeys/continuation semantics for standard S3 clients

- **Severity:** high
- **Category:** protocol/API
- **Confidence:** high
- **Claim:** benchpeer decodes query keys but stores values verbatim (`v.to_string()`), so an encoded prefix such as kvs3-common build_query's `prefix=kv%2F...` is matched literally instead of being decoded to `kv/...`.
- **Evidence:** crates/kvs3-bench/src/server.rs:955-967: `Some((k, v)) => (percent_decode(k), v.to_string())`; handle_bucket reads params.get("prefix") at server.rs:997-1013 and filters keys with `k.starts_with(prefix.as_str())`; crates/kvs3-common/src/s3/sigv4.rs:187-193 build_query percent-encodes all parameter values, and http1.rs:2702-2713 uses it for list().
- **Impact:** A standard S3 client listing a prefix containing '/' (and any encoded token/prefix) gets an empty or wrong page from benchpeer; LIST-based tests/audits against benchpeer silently see no keys.
- **Recommended fix:** Percent-decode query values as well as keys (prefer RFC3986 decoding for S3 query strings; '+' handling should match S3, not form-encoding, or be documented/tested), and add a decode test with prefix=kv%2Fns%2F.
- **Verification:** Run S3Store::list against benchpeer with prefix `kv/ns/` and existing memory/virtual objects; assert matching entries are returned, plus a unit test for parse_query("prefix=kv%2Fns%2F").

### R18-F12: benchpeer memory-table conditional PUT is not atomic (separate lock acquisitions)

- **Severity:** high
- **Category:** concurrency/conditional-put
- **Confidence:** high
- **Claim:** handle_memory_object PUT reads existing under one lock, checks If-None-Match/If-Match, then inserts under a second lock, allowing two concurrent If-None-Match:* writers to both observe absence and both return 200.
- **Evidence:** crates/kvs3-bench/src/server.rs:1142 `let existing = shared.memory.lock().unwrap().get(key).cloned();`, conditional checks at 1148-1171, then a separate `shared.memory.lock().unwrap().insert(...)` at 1188.
- **Impact:** Violates the one-winner requirement for conditional writes (EN12-2/AV-02); concurrent kvcat/engine state or probe writes against benchpeer can both succeed, masking fencing/data-loss bugs in benchmarks and tests.
- **Recommended fix:** Hold one memory-table guard across the existence check and insert for all PUTs; add a concurrent If-None-Match:* test expecting exactly one 200 and N-1 412s.
- **Verification:** Launch benchpeer and fire 64 concurrent PUTs with If-None-Match:* to the same memory key; assert one 200 and 63 412 responses; inspect lock scope.

### R18-F13: benchpeer applies PUT faults after inserting memory-table objects

- **Severity:** medium
- **Category:** fault-injection/fidelity
- **Confidence:** high
- **Claim:** handle_memory_object inserts the object and increments put stats before selecting a PUT fault action, so an injected Error/Reset/Truncate response still commits the object.
- **Evidence:** crates/kvs3-bench/src/server.rs:1188 inserts the MemObj, 1189 increments stats.put, then 1190-1194 calls select_action("PUT", key) and 1195-1205 passes the action to send_payload, which for Action::Error returns 503/500 after the write.
- **Impact:** A client receiving an injected PUT failure sees the object persisted; retrying with If-None-Match:* then returns 412, unlike mocks3/real S3 where an error PUT (unless explicit apply_then_error) does not write. Fault tests on benchpeer therefore observe wrong state.
- **Recommended fix:** Select the fault action before mutation and return Error/Reset/Blackhole without inserting; only apply the write for successful actions (or add an explicit apply_then_error field like mocks3).
- **Verification:** Set a PUT error rule on a benchpeer memory key, send PUT (expect 503), then GET/If-None-Match PUT and verify the object was not created; add a unit test in server.rs.

### R18-F14: KVCat harness waits on /v1/healthz instead of /v1/readyz, allowing tests to run during kvcat Loading state

- **Severity:** medium
- **Category:** test-harness/lifecycle
- **Confidence:** high
- **Claim:** tests/support/harness.py starts kvcat and waits only for /v1/healthz, which returns 200 unconditionally even while role_mw returns 503 loading for data routes; the design explicitly requires waiting on /v1/readyz.
- **Evidence:** tests/support/harness.py:321-323 waits on `self.url + "/v1/healthz"`; crates/kvs3-kvcat/src/api.rs:256-258 healthz returns status ok unconditionally; api.rs:260-267 readyz returns 503 until ready; api.rs:77-88 role_mw returns gate_error(503,"loading") for non-health routes while Role::Loading. Design catalog.md:316 instructs changing harness wait to /v1/readyz.
- **Impact:** Tests/e2e start engines or issue snapshot/register requests immediately after harness start and can observe flaky 503 loading responses or treat kvcat as ready before state load finishes; failures depend on machine speed.
- **Recommended fix:** Wait for GET /v1/readyz to return 200 (and parse ready) in KVCat.start, with a fallback only for binaries lacking the route if needed; add a test that readyz is required.
- **Verification:** Delay kvcat state load (large state dir) and assert KVCat.start does not return until /v1/readyz is 200; then issue a data-route request immediately and verify no 503 loading.

### R18-F15: Dual-backend semantics suite has no RustFS reset and test_list_09 assumes an empty shared bucket

- **Severity:** medium
- **Category:** test-quality/compatibility
- **Confidence:** high
- **Claim:** In rustfs backend mode, Backend.reset() does nothing because proc is None while the fixture is module-scoped; test_list_09_empty_bucket then lists the whole bucket expecting zero keys after earlier tests have written many keys.
- **Evidence:** tests/mocks3/test_semantics.py:58-62 reset only acts when self.proc is not None; tests/mocks3/test_semantics.py:95-103 rustfs branch yields Backend("rustfs", endpoint) with proc=None; sem fixture is function-scoped but _backend module-scoped at 111-114; tests/mocks3/test_semantics.py:480-482 asserts <KeyCount>0</KeyCount> for list-type=2 with no prefix, after earlier tests (e.g. list_01/04/name_01) PUT objects into BUCKET.
- **Impact:** The RustFS GN-02 run will fail or be order-dependent on test_list_09 and any future whole-bucket test; conversely mocks3 passes because reset clears everything, so the two backends are not running equivalent tests.
- **Recommended fix:** Make each semantic test use a unique prefix and avoid whole-bucket emptiness assumptions, or implement rustfs reset/cleanup (delete known test keys or use a fresh bucket/prefix per test); assert only keys under the test prefix.
- **Verification:** Run tests/mocks3/test_semantics.py with KVS3_SEMANTICS_BACKEND=rustfs against a live RustFS and observe test_list_09 after preceding tests; fix and rerun both backends.

### R18-F16: Overload and fault-specific semantics cases silently do not exercise RustFS backend

- **Severity:** medium
- **Category:** test-quality/false-green
- **Confidence:** high
- **Claim:** test_cond_12/test_cond_13 return without assertions when backend != mocks3, and the overload test always creates a new mocks3 process ignoring _backend; therefore the RustFS GN-02 run reports these cases as passing without testing RustFS overload or fault semantics.
- **Evidence:** tests/mocks3/test_semantics.py:305-329 early `if sem.kind != "mocks3": return`; tests/mocks3/test_semantics.py:775-783 defines overload test with no _backend dependency and constructs MockS3(..., read_permits=1) unconditionally; design verification.md:1218-1224 includes overload and fault groups in the dual-backend 78-case suite.
- **Impact:** GN-02's claimed 78-case parity against real RustFS omits SlowDown/overload behavior and silently counts fault-only cases as passed; RustFS-specific permit/degraded semantics are never validated.
- **Recommended fix:** Mark mocks3-only fault cases as skipped (or put them in a mocks3-only suite), and implement backend-aware overload cases (e.g. RustFS load/concurrency SlowDown) or document/waive them explicitly in waivers.toml; assert test selection counts per backend.
- **Verification:** Run the semantics suite with KVS3_SEMANTICS_BACKEND=rustfs and inspect skip/pass reporting; add a manifest check that no test returns silently based on backend.

### R18-F17: loadgen audit CLI hardcodes loadgen/loadgen credentials and cannot authenticate to strict mocks3/RustFS

- **Severity:** medium
- **Category:** loadgen/correctness
- **Confidence:** high
- **Claim:** kvs3-loadgen audit has no credential options and always signs S3 requests with access_key_id=loadgen/secret=loadgen, so it receives 403 and exits 2 against any least-privilege mocks3 or RustFS deployment.
- **Evidence:** crates/kvs3-loadgen/src/audit.rs:298-315 parses only --s3/--endpoint/--meta-bucket/--bucket/--ns/window/grace/head-sample/out; audit.rs:327-331 constructs Credentials { access_key_id: "loadgen", secret_access_key: "loadgen" }; the S3Store at 339-345 signs all LIST/HEAD/GET with these creds. Design delivery.md:1489 D-4 requires `kvs3-loadgen audit` during rollback against the candidate deployment, and strict mocks3/RustFS accounts reject unknown credentials.
- **Impact:** The audit/rollback verification cannot run against the real deployment or strict test accounts, so D-4/EN-07 bidirectional audit evidence cannot be produced; the tool only works against unauthenticated/accept-any vs3 endpoints.
- **Recommended fix:** Add --access-key/--secret-key/--credentials-file or AWS env resolution (matching other tools) using the kvcat or least-privilege account, and fail with a clear error when unaudited endpoints return 403; add a CLI test with --accounts/strict mocks3.
- **Verification:** Run kvs3-loadgen audit against a strict mocks3 instance started with accounts.json; verify 403 before the fix and clean exit 0/1 after passing the kvcat credentials.

### R18-F18: loadgen drive always emits valid:true with hardcoded env/artifact fields and no assertions

- **Severity:** medium
- **Category:** benchmark/metric-definition
- **Confidence:** high
- **Claim:** kvs3-loadgen drive constructs a kvs3-result/1 record with valid=true, invalid=[], asserts=[], env="0000000000000000", and zero artifact_sha256 default regardless of whether claims/snapshots/traffic succeeded.
- **Evidence:** crates/kvs3-loadgen/src/drive.rs:766-790 sets `"env": "0000000000000000"`, `"artifact_sha256": ...unwrap_or("0".repeat(64))`, `"valid": true`, `"invalid": []`, `"asserts": []`; metrics computed from possibly empty vectors (claim_total/snap_total can be 0) and no failure checks. Other result producers use hoststat fingerprint/env_id and asserts (hostcpu.rs:397-490, selftest in hoststat.rs:100-130).
- **Impact:** A dead/unreachable kvcat or a zero-traffic run produces a schema-valid, valid=true result that can be ingested by gates as evidence; environment attribution is wrong and metric `n`/ratios cannot be trusted for GN-04.
- **Recommended fix:** Populate env from hoststat fingerprint/env_id, fail/validate when claim_total/snapshot_total/traffic is zero or error ratios exceed thresholds, add gate assertions, and record actual errors in `invalid`.
- **Verification:** Run loadgen drive with --kvcat http://127.0.0.1:1 for a short duration; verify the current output says valid=true with env all zeros, then assert new behavior marks invalid and exits non-zero (or sets valid=false).

## Rejected / uncertain
- Reviewed whether benchpeer's empty LIST for prefix kv/ is intentional for synthetic rows; it is a deliberate simplification in handle_bucket (server.rs:1008) and was not reported separately, though it remains inconsistent with synthetic GET 200 and would break LIST-based audits against benchpeer.
- Reviewed mocks3 FaultEngine::match_rule merging all matching rules vs its doc comment; docs/protocol.md:64-65 explicitly says 'all matching rules are merged', so this was not reported despite the stale doc comment.
- Reviewed mocks3 conditional DeleteObject with If-Match on a missing key returning 204 (store.rs:323-333); RustFS 1.0.7/1.1.0 behavior for conditional delete on a missing key was not confirmed from source/tests, so this is left unasserted.
- Reviewed vs3 meta PUT/list/delete paths and virtual LIST ordering/pagination; no concrete failure was confirmed beyond performance concerns, so not reported.
- Reviewed tests/support/chaos scenarios (CH-08 corrupt step is a no-op lambda, Runner does not evaluate scn.checks); the handoff explicitly describes chaos as dry-run scaffolding with external evidence unrun, so this is noted as a scope/coverage limit rather than a reported bug.
- Reviewed tests/support/keyspace.py and iam_eval.py against ci/keyspace.toml and policies; no clear correctness bug was confirmed within the available time.
- Did not review dev-docs/review_r5/code-review-2026-12-30/ or other reviewers' reports per instructions.
