# Reviewer R10 — kvcat HTTP API, auth, TLS, secrets, admin, validation

**Overall:** The kvcat control-plane trust boundary is substantially incomplete relative to the R5 design despite the handoff claiming SE-02/SE-03/AV-09/AV-12 closure. Feature parsing silently drops the SE-03 admin/TLS keys, the server has no TLS serving path, admin routes remain on the data listener, strict_parse/strict_ns/publish ownership and identity binding are not implemented as designed, and secret rotation is dead code. Several defects are directly reproducible with the built binary or by code inspection; unit tests are largely false-green for these paths. No repository files were modified.

**Scope:** HEAD c207e92 kvcat HTTP API/auth/admin/TLS/secret/config/features and deploy/kvcat plus tests

## Checks performed
- Read crates/kvs3-kvcat/src/{api,main,config,features,secret,tls,admin,overload,boot,rules}.rs and relevant state.rs/claims.rs/common key functions at HEAD c207e92
- Ran git log/wc and targeted ripgrep across crates/kvs3-kvcat, crates/kvs3-common, deploy/kvcat, docs
- Ran target/release/kvcat --config <temp config> --check-config with admin_listen/tls_cert/tls_key/control_tls/instance_tokens/fleet_key_file: observed unknown-feature warnings, config ok for ignored keys, control_tls=on failure, and acceptance of instance_tokens=require without fleet_key_file and a 5-byte fleet key
- Read design/fleet.md AV-09/AV-10/AV-12/SE-03 and design/catalog.md SE-02 acceptance tables and compared to handlers
- Inspected tests/api.rs, tests/features.rs, tests/config.rs, tests/tls.rs, tests/secret.rs, tests/admin.rs; verified no tests call admin_router or exercise instance tokens/identity/TLS serving

## Findings

### R10-F1: SE-03 admin_listen/tls_cert/tls_key features are unknown keys and silently ignored

- **Severity:** high
- **Category:** config/SE-03
- **Confidence:** high
- **Claim:** The [features] parser looks up every key in SPECS and continues on unknown keys before reaching the match arms for admin_listen/tls_cert/tls_key, so these three SE-03 keys are always ignored with only a config_unknown_feature warning and can never activate admin separation or TLS validation.
- **Evidence:** crates/kvs3-kvcat/src/features.rs:185-265 (SPECS has no admin_listen/tls_cert/tls_key entries); features.rs:367-374 (SPECS.iter().find else warning+continue); features.rs:451-460 (unreachable parse arms for admin_listen/tls_cert/tls_key); features.rs:291-297,326-331 (Features defaults admin_listen_set=false, tls empty); config.rs:478-493 validates tls_cert/tls_key; main.rs:741-767 gates admin listener on admin_listen_set; verified with target/release/kvcat --check-config producing warnings for all three keys and config ok.
- **Impact:** Operators configuring SE-03 cannot enable the separate admin listener or TLS material; admin_listen_set stays false, tls_cert/tls_key stay empty, and control_tls=on always fails validate with control_tls=on requires tls_cert and tls_key. --check-config --strict also rejects these documented keys.
- **Recommended fix:** Add SPECS entries for admin_listen (Str), tls_cert (Str), tls_key (Str) and set admin_listen_set only when explicitly configured; add parse tests asserting these fields are set and specs_json includes them.
- **Verification:** Run kvcat --config <toml with [features] admin_listen/tls_cert/tls_key> --check-config and assert no unknown-feature warning, admin_listen_set=true and tls paths populated; add tests in tests/features.rs.

### R10-F2: No server-side TLS implementation in kvcat; control plane still serves plain HTTP

- **Severity:** high
- **Category:** TLS/SE-03
- **Confidence:** high
- **Claim:** kvcat has no TLS listener at all: main.rs always calls axum::serve(listener, app) on a plain TcpListener, crates/kvs3-kvcat/Cargo.toml has no rustls/tokio-rustls dependency, and tls.rs is only a file watcher whose validate_pair accepts any file containing BEGIN CERTIFICATE/PRIVATE KEY and never sets cert_not_after_s or serves certificates.
- **Evidence:** crates/kvs3-kvcat/src/main.rs:700-727 (watcher only logs tls_cert_reloaded), main.rs:801 (axum::serve(listener, app) no TLS), crates/kvs3-kvcat/Cargo.toml:15-33 (no rustls dependency), crates/kvs3-kvcat/src/tls.rs:1-3 (comment says actual TLS termination requires rustls/axum-server), tls.rs:32-44 (substring-only PEM check, no key/cert match or expiry), tls.rs:47-62 (cert_not_after_s never assigned); grep finds no TlsListener/rustls in kvcat or tls_cert_not_after_seconds/tls_handshake_failures_total.
- **Impact:** SE-03 requirement that tokens not be visible on the wire and that certificate hot reload work without dropped requests is unimplemented; if config parsing is fixed to accept tls_cert/key, the server would still accept plaintext connections because control_tls only affects validate(), and invalid/mismatched certs are accepted by validation.
- **Recommended fix:** Implement the design's rustls TlsListener with bounded handshake permits and certified-key source, parse/validate cert+key pairing and expiry, populate cert_not_after_s plus required metrics, and reject control_tls=on if TLS runtime is unavailable rather than serving plaintext.
- **Verification:** Add an integration test starting kvcat with control_tls=on and real PEM material, asserting plaintext fails, bad cert/key reload keeps old generation, and tls_cert_not_after_seconds/tls_handshake_failures_total metrics exist.

### R10-F3: Admin API separation is not achieved: admin routes remain on the data router and admin_router is unreachable

- **Severity:** high
- **Category:** auth/admin separation
- **Confidence:** high
- **Claim:** The data router registers all /v1/admin/* routes and main never removes them from the data listener; the separate admin_router is only spawned when admin_listen_set is true (which always stays false due to the missing feature spec), and an admin_listen bind failure is only a warning while admin routes stay exposed on the data listener.
- **Evidence:** crates/kvs3-kvcat/src/api.rs:25-51 (main router includes /v1/admin/* at 40-46), api.rs:54-68 (admin_router separate), main.rs:737-767 (spawns admin_router only when admin_listen_set && nonempty && != listen; Err only eprintln at 765), design/fleet.md SE-03 section 4 says data-port /v1/admin/* must return 404 with the new address; admin_router also lacks role_mw/metrics_mw/DefaultBodyLimit and api.rs:59,585-587 has /v1/epoch using data-token check_auth on the admin listener.
- **Impact:** Management endpoints (retire/restore/flags/rules) remain on the publicly bound data listener instead of the loopback admin listener, defeating management/data separation; an operator expecting admin_listen isolation gets silent fail-open if binding the admin address fails.
- **Recommended fix:** Remove /v1/admin/* from router() and return 404 (with admin address) on the data listener when separated, enable default admin_listen=127.0.0.1:7071 unless explicitly empty, make admin bind failure fatal, and add auth/role/body-limit middleware to admin_router.
- **Verification:** Start kvcat with default/admin_listen config and assert POST /v1/admin/epoch/bump on the data port returns 404 and on admin port returns 200 with admin token; test bind conflict causes startup failure; add tests exercising admin_router.

### R10-F4: Instance-token authentication returns no Principal and never enforces identity binding

- **Severity:** high
- **Category:** auth/AV-09
- **Confidence:** high
- **Claim:** check_auth only verifies the HMAC over the X-KVS3-Instance header and returns (); handlers never compare the authenticated instance to the requested identity (heartbeat path id, claim/publish/release owner, report instance, register.instance, delta instance), so no identity_mismatch/403 check exists and a valid token for instance A can act as instance B.
- **Evidence:** crates/kvs3-kvcat/src/api.rs:190-244 (check_auth returns Result<(), Response>; HMAC computed over header value only), api.rs:518-562 (claim uses req.owner without comparing), api.rs:564-582 (release owner), api.rs:600-644 (publish owner), api.rs:685-749 (register/heartbeat path id and req), api.rs:428-452 (delta instance query), state.rs:3000-3003 (report updates arbitrary req.instance); grep finds no identity_mismatch/Principal in kvcat; design/fleet.md AV-09 section 3 requires Principal::Instance and 403 identity_mismatch for all those fields.
- **Impact:** A leaked/compromised instance token is not confined to that host: it can release/conflict/overwrite claims and report as any instance id, including targeting names visible in logs/config; heartbeat can spoof another instance's state/heartbeat; the AV09-C2 acceptance case fails.
- **Recommended fix:** Return Result<Principal, AuthErr> from check_auth (Instance(id)/Shared), reject with 403 identity_mismatch whenever a request identity field is present and differs from the Instance principal, and apply it uniformly to all handlers and delta query.
- **Verification:** Contract test: derive token for instance A, send X-KVS3-Instance: A with heartbeat path /v1/instances/B/heartbeat, claim owner=B, publish owner=B, delta instance=B; assert 401/403 (current code returns 200).

### R10-F5: AV-09 duplicate-instance admission and 5s replacement rules are not implemented

- **Severity:** high
- **Category:** lifecycle/AV-09
- **Confidence:** high
- **Claim:** Heartbeat immediately replaces an instance's boot_id and revokes the old boot's claims on any boot_id change without the design's 5s duplicate-instance rejection, register/register_with never rejects a duplicate instance with 409 duplicate_instance, and no duplicate_instance error path exists in kvcat.
- **Evidence:** crates/kvs3-kvcat/src/state.rs:3503-3518 (any non-empty boot difference sets revoke and overwrites boot_id), state.rs:3533-3544 (duplicate_boot only checks other instance ids and only disables write_enabled), state.rs:3277-3315 (register_with writes boot_id/caps into instance without duplicate check); grep shows duplicate_instance only in engine/python, not kvcat; design/fleet.md AV-09 section 2 admits Duplicate within 5s -> 409 duplicate_instance and Replaced only after 5s.
- **Impact:** Two processes with the same instance id (brief restart overlap or partition revival) alternately overwrite boot_id and revoke each other's claims on every heartbeat instead of the new process getting 409 and retrying; duplicate registrations are accepted, breaking the stable-identity contract.
- **Recommended fix:** Implement the design's InstanceRec::admit/duplicate 409 logic in register and heartbeat using last_heartbeat_ms and a 5s window, emit duplicate_instance metric/log, and only revoke claims on Replaced.
- **Verification:** Contract test: register/heartbeat instance i with boot b1 at t0, then boot b2 at t0+1s -> 409 duplicate_instance and b1 claims intact; at t0+6s -> Replaced revokes b1 claims; current code accepts and revokes immediately.

### R10-F6: strict_parse accepts non-canonical keys and non-strict mode accepts every key without skipping or metric

- **Severity:** high
- **Category:** validation/SE-02
- **Confidence:** high
- **Claim:** validate_key_strict uses kvs3_common::key::parse_key_id (which accepts uppercase hex, arbitrary even-length short hashes, leading-zero and plus-prefixed group numbers) instead of the canonical KeyId::parse_kid/validate_key_id check, returns Ok for every key when strict_parse=false rather than skipping invalid elements, and strict_would_reject_total is never emitted.
- **Evidence:** crates/kvs3-kvcat/src/api.rs:504-516 (strict flag short-circuit at 505-506; parse_key_id at 508/511), crates/kvs3-common/src/key.rs:127-147 (rfind -g, hex::decode, group_str.parse::<u32>() with no 64-char/lowercase/no-leading-zero rule), crates/kvs3-kvcat/src/kernel.rs:17-30 (KeyId::parse_kid enforces 64 lowercase hex + canonical group, unused by API); grep finds no strict_would_reject_total; design/catalog.md SE-02 section 2 requires strict_parse=true reject non-canonical keys with 400 and strict_would_reject_total{route}.
- **Impact:** Even with strict_parse=true, malformed/non-canonical keys such as AA-g1 or ab-g01 enter the catalog; with strict_parse=false invalid elements are accepted instead of skipped, so the SE-02 contract and T2 tests are unmet and catalog/GC key consistency is weakened.
- **Recommended fix:** Use crate::kernel::KeyId::parse_kid (or enforce 64 lowercase hex + canonical u32) for keys/parent, reject with 400 in strict mode, skip invalid elements and increment strict_would_reject_total in non-strict mode.
- **Verification:** Unit test claim/publish with keys AA-g1, ab-g01, short-g1 under strict_parse=true: current code returns 200/granted for AA-g1 and ab-g01; expected 400. Add metric assertion.

### R10-F7: Request validation omits ns/owner/field and list limits required by SE-02

- **Severity:** high
- **Category:** validation/SE-02
- **Confidence:** high
- **Claim:** Handlers perform no NsId/path-namespace validation, no owner/instance charset/length validation, no len/xxh3/class/durability/seg/seg_off/mac field validation, and no entry-count caps on release/segmap/report; ClaimExt and HeartbeatExt decode failures are silently replaced with defaults via unwrap_or_default.
- **Evidence:** crates/kvs3-kvcat/src/api.rs:518-562 (claim only checks req.keys.len() > 65536 and key parse), api.rs:564-582 (release has no key count/format check), api.rs:600-644 (publish only objs >4096 plus key parse), api.rs:646-682 (segmap/report no caps), api.rs:497-502,538 and 733 (ClaimExt/HeartbeatExt unwrap_or_default), api.rs:713-749 (heartbeat); state.rs:846-852 (Class::parse/Durability::parse fall back to defaults); design/catalog.md SE-02 section 2 table requires NsId path validation, owner/instance 1-128 [A-Za-z0-9._:-], len/xxh3/enums, empty seg fields before CS-06, ttl clamp, and release/claim/access/absent/corrupt limits.
- **Impact:** Authenticated or instance-token callers can submit arbitrary namespace strings and oversized/unvalidated payloads, silently coerced durability/class values, non-empty seg fields accepted under legacy mode, and malformed extension fields silently ignored; directory state and metrics are polluted and contract error behavior is wrong.
- **Recommended fix:** Introduce typed TryFrom views in kvs3-common/proto per SE-02, validate path ns, owner/instance, enums, len/xxh3, cap release/segmap/report lists, and return 400 on ClaimExt/HeartbeatExt type errors before taking locks.
- **Verification:** Send POST /v1/ns/not-hex/claim with a 200-char owner, huge ttl_s, malformed boot_id type, release 70000 keys, report >4096 access: current handler accepts many; expected 400/validated behavior.

### R10-F8: Publish ownership table is not enforced: Present rows are overwritten and Tomb rows accepted without claims

- **Severity:** high
- **Category:** data-integrity/SE-02
- **Confidence:** high
- **Claim:** publish_with_seq only rejects a publish when another owner holds a conflicting claim; insert_present_impl unconditionally replaces an existing Present row whose content differs and accepts re-publishing over any Tomb (including absent/corrupt/orphan without a claim); Deleting is not distinguished, so the SE-02 ownership table (Present different -> conflict, missing/corrupt/orphan Tomb -> needs_claim) is unimplemented.
- **Evidence:** crates/kvs3-kvcat/src/state.rs:2846-2898 (only conflict_owner check at 2868-2871), state.rs:868-952 (Present branch replaces old with new_obj and emits delta at 923-928; Tomb branch rebuilds Present at 930-951), design/catalog.md SE-02 section 3 ownership table and T3.
- **Impact:** Any data-token holder can overwrite another producer's committed Present row (different xxh3/len) with no claim and can resurrect missing/corrupt/orphan tombstones without proving a post-deletion write; this violates RC-93's no-overwrite requirement and can corrupt the content-addressed cache.
- **Recommended fix:** Implement the ownership table in the commit/publish path: reject content mismatch as conflict/skipped with publish_rejected_total{reason=conflict}, require a valid claim for missing/corrupt/orphan Tomb and reject Deleting unless takeover quarantine rules apply, and cover the 5x3 table in unit tests.
- **Verification:** Test SE-02-T3: publish key k1 Present with xxh3=aa, then publish same key different xxh3=bb with no claim; current code returns published=1 and updates snapshot; expected conflict/rejection with unchanged object.

### R10-F9: strict_ns only guards snapshot/delta and unknown namespaces can be created without the 256 cap via data routes

- **Severity:** high
- **Category:** namespace lifecycle/SE-02
- **Confidence:** high
- **Claim:** check_strict_ns is called only by snapshot and delta, while claim/release/publish/report (and segmap) create or serve unknown namespaces; ensure_ns_rotated/ensure_ns have no 256 cap (the cap exists only in register), so strict_ns=true is bypassed by POST routes and non-strict GET snapshot/delta create unlimited namespaces and per-ns metadata/locks.
- **Evidence:** crates/kvs3-kvcat/src/api.rs:295-300 (helper), api.rs:318,414 (only call sites), api.rs:322,418,445,547,580,634 (ensure_ns_rotated/ensure_ns_meta on data routes), state.rs:1913-1965 (ensure_ns/ensure_ns_rotated uncapped), state.rs:2798,2853,3011,3677 (claim/publish/report/release ensure_ns), state.rs:3201-3212 (256 cap only register), state.rs:3283-3286 (register_with ensure_ns_meta before register validation); design/catalog.md SE-02 section 4 and T4 require strict_ns 404 on other data routes and unknown GET to return empty without creating ns.
- **Impact:** A holder of the data token can create arbitrarily many namespace entries (memory, ns_meta, snapshot_build_locks, S3 persistence keys with arbitrary strings) regardless of strict_ns, and strict_ns=true is bypassed by POST /v1/ns/<unknown>/claim or publish; register_with leaks ns_meta entries even for rejected registrations beyond the 256 cap.
- **Recommended fix:** Validate path ns as NsId, enforce the 256 namespace cap in a single creation path used by all routes, call check_strict_ns on every data route including segmap/report/release/claim/publish, make snapshot/delta for unknown ns return empty/410 without ensure_ns, and move ensure_ns_meta after registration validation.
- **Verification:** With strict_ns=true send POST /v1/ns/unknown/claim with a key: current code creates ns and returns granted; expected 404. Send 1000 GET /v1/ns/xN/snapshot: current code grows state.namespaces beyond 256; expected no growth.

### R10-F10: Token authentication and overload gating run after JSON body extraction, allowing up to 8 MiB unauthenticated parsing on async workers

- **Severity:** medium
- **Category:** security/DoS/API boundary
- **Confidence:** high
- **Claim:** All handlers receive typed/Value Json extractors before calling check_auth and admit_lane, and the only pre-handler layer is DefaultBodyLimit::max(8MiB); there is no auth or lane middleware before extraction and no spawn_blocking for >256KiB bodies as designed.
- **Evidence:** crates/kvs3-kvcat/src/api.rs:25-50 (layers only body limit, role_mw, metrics_mw), api.rs:518-524 (Json(v) then check_auth), api.rs:600-606, 646-652, 666-672, 685-691, 713-719, 800-805; design/catalog.md:48 middleware order is MatchedPath -> auth -> overload -> strong parsing, and SE-02 section 2 requires >256 KiB bodies in spawn_blocking.
- **Impact:** Unauthenticated clients can force allocation/deserialization of up to 8 MiB JSON on tokio worker threads before receiving 401 and before overload lanes/backpressure apply; this is a cheap CPU/memory DoS and violates the documented middleware order.
- **Recommended fix:** Authenticate in middleware before body extractors (or use a custom extractor that checks auth/lane first), enforce a smaller pre-auth body limit, and move large request parsing to spawn_blocking; ensure auth errors precede JSON type errors.
- **Verification:** Send unauthenticated POST /v1/ns/x/publish with a large valid/invalid JSON body and instrument whether extractor runs before 401/lane; add test that an unauthenticated malformed body gets 401 without body-size-dependent work.

### R10-F11: AV-12 secret hot reload and rotation/restore commands are dead code or absent

- **Severity:** high
- **Category:** secret rotation/AV-12
- **Confidence:** high
- **Claim:** SecretFile is never referenced by the server, Config::load_token_files is called once at startup, and rotate-token/restore subcommands return not available in this build, issue-token is not recognized, rebuild only prints a JSON stub, and no /v1/admin/ns/{ns}/rollback route or secret_generation metric exists.
- **Evidence:** crates/kvs3-kvcat/src/secret.rs:5-84 (SecretFile only defined/tested; grep finds no non-test use), config.rs:429-446 (single load), main.rs:35-42 (subcommands include rotate-token/restore/rebuild but not issue-token), main.rs:850-870 (rotate-token/restore return 78; rebuild returns ok JSON only), api.rs:25-68 (no rollback route), grep finds no secret_generation metric; design/fleet.md AV-12 sections 1/2 and contract 11/12 require hot reload with two-line windows, rotate-token begin/finish, issue-token, restore, rebuild, rollback, and secret_generation{file}.
- **Impact:** Operators cannot rotate auth/admin/fleet keys without restart (AV-12 acceptance no 401 and no restart fails), cannot issue instance tokens, restore, or rebuild, and cannot roll back a namespace generation; SecretFile also accepts reloaded files without checking 0600 permissions or key charset/length (unlike the design's SE-04 credentials check).
- **Recommended fix:** Wire SecretFile into a shared periodically reloaded secret holder used by check_auth/check_admin_auth/config, enforce 0600 and 64-hex/min-length validation, implement the AV-12 subcommands and rollback route, and emit secret_generation metrics with atomic file replacement tests.
- **Verification:** Run kvcat rotate-token begin and kvcat issue-token: current exits 78/2; change token file at runtime and send requests with old/new tokens: current server never reloads and old token remains or new is 401 until restart.

### R10-F12: Config validation accepts instance_tokens=require without fleet_key_file and accepts weak non-hex fleet keys

- **Severity:** medium
- **Category:** config/auth
- **Confidence:** high
- **Claim:** validate() never checks fleet_key_file when instance_tokens is accept/require, and read_token_file does not enforce the design's >=64-hex-per-line rule for fleet keys; a validated config with instance_tokens=require and no fleet_key_file starts normally but every data request gets 401 because check_auth sees no fleet keys.
- **Evidence:** crates/kvs3-kvcat/src/config.rs:448-477 (validate token section only checks auth/admin tokens, no fleet_key_file/instance_tokens coupling and no prev/current cross comparison), config.rs:599-626 (read_token_file only checks 0600, nonempty, <=2 lines), api.rs:213-234 (keys empty -> no HMAC accepted; mode=require disables shared_ok at 210), design/fleet.md AV-09 config requires fleet_key_file 0600 and each line >=64 hex; verified target/release/kvcat --check-config with instance_tokens=require and no fleet_key_file returned config ok, and with a 5-byte fleet key returned config ok.
- **Impact:** A misconfigured require-mode deployment passes config validation and then fails closed for all instance-token requests (total data-plane outage), while a short/non-hex fleet key is accepted as the HMAC secret contrary to the design; validate also compares only current data vs current admin tokens, so rotating one file to overlap the other role's previous token can make the data token valid on admin endpoints because check_admin_auth accepts admin_token_prev.
- **Recommended fix:** In validate(), require fleet_key_file and valid >=64-hex lines when instance_tokens != off, validate all current/previous data/admin token pairs are disjoint, and enforce fleet key charset/length in read_token_file.
- **Verification:** Run check-config with instance_tokens=require and no fleet_key_file: current exits 0, expected config error; use a two-line admin file whose previous line equals data token and assert admin endpoints reject the data token or validate rejects it.

### R10-F13: Secret redaction is incomplete: Config is serializable with plaintext tokens and SecretFile Debug prints tokens

- **Severity:** medium
- **Category:** security/SE-03
- **Confidence:** high
- **Claim:** Config still derives Serialize with auth_token/admin_token/access_key/secret_key as plain Strings, Config Debug prints access_key in clear, and SecretFile derives Debug with current/previous option strings, contrary to SE-03's Secret(Box<str>) redaction and Config-drops-Serialize requirements.
- **Evidence:** crates/kvs3-kvcat/src/config.rs:141-142 (derive Serialize/Deserialize on Config), config.rs:166-182 (plaintext Option<String> token/key fields; auth_token/admin_token/access_key/secret_key serialized), config.rs:255-275 (Debug redacts auth/admin/secret_key but prints access_key), crates/kvs3-kvcat/src/secret.rs:5-6 (derive Debug with pub current/previous); design/fleet.md SE-03 section 5 requires replacing all with Secret type, dropping Config Serialize, and zero secret hits in logs/Debug/panic scans.
- **Impact:** Any diagnostic serialization of Config (e.g., future --describe/API dump) or Debug/panic formatting of SecretFile leaks bearer tokens/S3 credentials/access key; the SE03-U1 secret scan would not pass for these types.
- **Recommended fix:** Introduce/reuse kvs3_common::secret::Secret(Box<str>) with redacted Debug and expose(), remove Serialize from Config, replace all credential/token fields, and add a scan test formatting all secret-holding types and panicking inside secret holders.
- **Verification:** Run a unit test asserting Debug of Config with access_key=Some(AK) does not contain AK and serde_json::to_string(&cfg) does not contain auth_token; current code fails both and SecretFile Debug prints current/previous.

### R10-F14: Admin set_flags is in-memory only, returns 404 for unknown instances, and admin_instances omits designed fields

- **Severity:** medium
- **Category:** admin API/AV-10
- **Confidence:** high
- **Claim:** POST /v1/admin/instances/{id}/flags mutates only the in-memory Instance and returns 404 for an unknown id instead of creating a persisted flag:{id} rule and returning 200 prestaged; GET /v1/admin/instances omits build_id, token, peer, seq_lag, claims and last_error from the design's response.
- **Evidence:** crates/kvs3-kvcat/src/admin.rs:5-13 (Err unknown instance), crates/kvs3-kvcat/src/state.rs:3664-3674 (set_flags only edits instances map), crates/kvs3-kvcat/src/api.rs:897-916 (maps Err to 404), api.rs:760-786 (fields returned), design/fleet.md AV-10 requires flags converted to persisted rule, unknown id 200 prestaged, and lists required instance fields.
- **Impact:** Instance isolation set via flags is lost on kvcat restart/re-registration and cannot be pre-provisioned for an instance before it registers; operators/tools relying on the documented admin instance fields lack token/peer/build_id/last_error diagnostics.
- **Recommended fix:** Implement AV-10 flag conversion to persistent rules (id flag:{id}) through RuleSet store, return 200 for unknown ids with prestaged status, and include the documented fields in admin_instances.
- **Verification:** Call POST /v1/admin/instances/new/flags with read_enabled=false: current returns 404 and does not survive state restart; design expects 200 and enforcement on first heartbeat.

### R10-F15: PUT /v1/admin/rules applies rules in memory even when persistence fails and lacks the force guard

- **Severity:** medium
- **Category:** admin API/AV-10
- **Confidence:** high
- **Claim:** When RuleSet::store returns an error (or state.store is None), admin_put_rules sets persisted=false but still swaps the new rules into memory and returns 200, and it accepts a PUT matching more than half of active instances without the design's force=true; malformed expect_rev defaults to 0 instead of 400.
- **Evidence:** crates/kvs3-kvcat/src/api.rs:812 (expect_rev as_u64().unwrap_or(0)), api.rs:834-875 (store None => persisted true; Err => persisted=false), api.rs:876-894 (replace_rules called regardless of persisted; no force check; response returns rev/matched/active/persisted 200), design/fleet.md AV-10 write flow persist first then apply and risk note force=true when matched > half.
- **Impact:** A storage failure can make a fleet-wide isolation change appear successful (persisted=false in body, HTTP 200) but be lost on restart, violating AV-10 RPO 0; a typo in expect_rev type silently resets to 0, and a broad accidental rule can isolate more than half the fleet without confirmation.
- **Recommended fix:** Persist first and return 503/409 without replacing rules on failure, treat non-u64 expect_rev/force as 400, enforce force=true when matched > active/2, and only report persisted=true after verified conditional write.
- **Verification:** Configure a failing/mocked ObjectStore and PUT rules: current returns HTTP 200 and changes in-memory rules; expected error with rules unchanged. Send rules matching all active instances without force: current succeeds.

### R10-F16: POST /v1/ns/{ns}/report uses boot.check_read despite mutating directory state

- **Severity:** low
- **Category:** API gate status
- **Confidence:** medium
- **Claim:** report acquires the write overload lane but checks boot.check_read(&ns) rather than check_write, so it is admitted when the namespace gate is ReadOnly (e.g., truncated/frozen) and state.report mutates state (tombstone on absent/corrupt when verify disabled, verification enqueue otherwise, access updates, applied_seq).
- **Evidence:** crates/kvs3-kvcat/src/api.rs:666-682 (admit_lane write at 675, check_read at 679), crates/kvs3-kvcat/src/boot.rs:114-129 (check_read allows Ready and ReadOnly), crates/kvs3-kvcat/src/state.rs:2987-3050 (report updates instances/applied_seq, ensure_ns, tombstone/to_verify), design CP-13/freeze semantics in boot.rs comments and R5 issues.
- **Impact:** While a namespace is protected as ReadOnly/truncated (or frozen for recovery), mutating report requests are still accepted and can enqueue deletions/verification or alter applied_seq/access state; inconsistent with the write-lane gate.
- **Recommended fix:** Use check_write(&ns) for report (or explicitly allow only the frontier-only fast path during ReadOnly if the design requires it), and test report against Gate::ReadOnly/Failed.
- **Verification:** Unit test with boot.put_ns(ns, Gate::ReadOnly(...)) and POST report with corrupt key: current returns 200; expected 503/read_only unless explicitly exempted.

### R10-F17: role_mw runs before authentication and discloses leader address/holder on 407

- **Severity:** low
- **Category:** security/error boundary
- **Confidence:** medium
- **Claim:** role_mw is the outermost middleware for protected routes and returns a 421 JSON body containing lease_state.addr() and holder() for Standby (and 503 for Loading/Suspended/Draining) without calling check_auth, so unauthenticated clients can probe role and learn the leader/holder.
- **Evidence:** crates/kvs3-kvcat/src/api.rs:48-50 (metrics_mw and role_mw layers), api.rs:70-107 (role_mw returns json! error/leader/holder at 89-97 before handler auth), design/fleet.md SE-03 trust boundary/token auth expectations.
- **Impact:** An unauthenticated client on the data port can distinguish standby/loading/draining and harvest leader address/holder strings without any token; only healthz/readyz/metrics are intended to be unauthenticated.
- **Recommended fix:** Authenticate the request before returning role/leader details (or omit leader/holder for unauthenticated clients), keeping only generic 421/503 status for unauthenticated probes.
- **Verification:** Set lease role Standby and send GET /v1/ns/x/snapshot with no Authorization: current returns 421 with leader/holder; expected 401 or redacted body.

### R10-F18: API/feature/TLS test suites are false-green for the SE-02/SE-03/AV-09/AV-12 gaps

- **Severity:** medium
- **Category:** test quality
- **Confidence:** high
- **Claim:** The kvcat tests never parse admin_listen/tls_cert/tls_key, never call admin_router, never exercise instance-token HMAC/identity binding, never test strict_parse or POST strict_ns, use fake PEM strings for tls validation, and construct Config without validate/auth in most API tests.
- **Evidence:** crates/kvs3-kvcat/src/tests/api.rs:10-26 (app() leaves admin/auth config unvalidated; no admin_router/instance token tests), tests/api.rs:587-606 (strict_ns test only GET snapshot; no POST), tests/features.rs:3-21 (only segment_v1_unsafe/foo), tests/tls.rs:9-23 (writes BEGIN CERTIFICATE/abc and expects validate_pair Ok), tests/secret.rs:4-27 (reload only, no 0600/invalid key checks), tests/config.rs:4-207 (no admin_listen/tls/fleet validation cases); grep shows no test uses admin_router, instance_token_expected, or strict_parse.
- **Impact:** All the defects above (ignored SE-03 keys, plaintext/no TLS transport, missing identity binding, noncanonical strict key acceptance, unbounded ns creation, mutation under ReadOnly, weak fleet key validation) remain invisible to the local gate, producing a false-green R5 closure.
- **Recommended fix:** Add contract/unit tests for each design acceptance item: SE-03 key parsing + TLS handshake/reload, admin listener separation/404, AV-09 token binding/duplicate 409, SE-02 strict/non-strict/full validation/ns caps/ownership table, report gate, and reject weak fleet keys; assert negative cases rather than only 200 paths.
- **Verification:** Add the verification cases listed in the other findings to tests/api.rs/tests/features.rs/tests/config.rs/tests/tls.rs; they fail on current HEAD as described.

### R10-F19: deploy/kvcat token-file ownership contradicts the non-root service unit and required 0600 permissions

- **Severity:** medium
- **Category:** deploy/compatibility
- **Confidence:** high
- **Claim:** deploy/kvcat/kvcat.toml instructs creating token files as 0600 root:root, while deploy/kvcat/kvcat.service runs as User=kvs3-kvcat and Config::read_token_file requires mode exactly 0600; following the config comment makes the service unable to read its mandatory token files at startup.
- **Evidence:** deploy/kvcat/kvcat.toml:7-14 (comment 0600, root:root and auth_token_file/admin_token_file paths), deploy/kvcat/kvcat.service:7-11 (User=kvs3-kvcat, EnvironmentFile=/etc/kvs3/kvcat.env, ExecStart kvcat --config), crates/kvs3-kvcat/src/config.rs:599-609 (metadata permission check mode&0o777 == 0o600 and regular file); config.rs:429-446 load_token_files fails startup on read error.
- **Impact:** A default install following the deploy docs fails kvcat startup with token file Permission denied (exit 2) and Restart=always loops; the unit's EnvironmentFile is also mandatory while the config comment suggests EnvironmentFile=- (optional), so credential-less configs with access_key/secret_key still need an env file.
- **Recommended fix:** Change the deploy comment/runbook to create token files owned by kvs3-kvcat (or a dedicated group with accepted mode, updating the strict 0600 check consistently), make EnvironmentFile optional with '-' or require it explicitly in docs, and add an install smoke test running the unit's user against generated files.
- **Verification:** Create /etc/kvs3/kvcat.token mode 0600 owned root:root, run kvcat as user kvs3-kvcat: current exits with permission error; chown kvs3-kvcat succeeds.

## Rejected / uncertain
- role_mw/metrics_mw MatchedPath availability: tests/api.rs route-label assertions show MatchedPath is available in the current layer stack, so I did not report route-gating misclassification.
- constant_time_eq early length return: standard token comparison pattern; not reported as a timing defect because token length is not treated as secret material here.
- snapshot newer_than parse failure silently defaults to 0 (api.rs:323-326) and delta wait_ms invalid silently defaults to 0 (api.rs:429-433): inconsistent with 400 semantics but lower impact and not separately enumerated.
- TlsFiles reload generation/zero-hash edge and SecretFile generation hashing only current token: noted while inspecting but not reported as standalone defects because the features are currently dead/unwired.
- admin_router lacking role_mw and using data-token check_auth for /v1/epoch: currently latent because admin_listen_set is always false; mentioned in the admin-separation finding rather than treated as an independently tested behavior.
- Report during Gate::ReadOnly is reported with medium confidence because design CP-13 may define an explicit exemption for read-side reports; the concrete mismatch is check_read vs write lane and state mutation.
- Engine-side TLS client/CA (control_tls_ca), S3/RustFS 1.0.7 conditional-write and data-plane semantics were outside this reviewer's focused lens and were not assessed.
