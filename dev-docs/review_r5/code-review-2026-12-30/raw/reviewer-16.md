# Reviewer R16 — Deploy/IAM/RustFS/Docker/systemd and least privilege

**Overall:** The deploy/IAM layer has several high-impact gaps: the kvcat systemd template runs as kvs3-kvcat while its own config/comments tell operators to create token files as root:root 0600; the vLLM systemd watchdog and stop scripts invoke a host kvs3 CLI/state file while state lives in a container tmpfs; the kvcat template enables smart_log metering with no smart_devices and the service's PrivateDevices hardening plus a major:minor key bug makes the write meter permanently fail, which gates writes; the Docker quick-start instructs root:root 0600 credentials for a UID-2000 image; and iam-init --rotate leaves old access-key users active. The IAM policies themselves are generated and pass gen_iam --check, but the LP gate's Python key mirror diverges from ci/keyspace.toml (since values, extra NO_CURRENT_CALLER cells) and its 403 exception masks a permanently unauthorized legacy snapshot GET from the engine.

**Scope:** Deploy/IAM/RustFS/Docker/systemd/least-privilege focus: ci/keyspace.toml, deploy/iam/*.json, deploy/rustfs/*, deploy/kvcat/*, deploy/vllm/*, deploy/docker/*, tests/real/least_privilege/*, tests/support/keyspace.py, ci/gen_iam.py, deploy/verify-release.sh, relevant docs/design references at HEAD c207e92.

## Checks performed
- Read ci/keyspace.toml, ci/gen_iam.py, deploy/iam/{instance,kvcat}-policy.json, deploy/iam/README.md, deploy/iam/archive/* and ran python3 ci/gen_iam.py --check (rc=0)
- Read deploy/rustfs/{iam-init.sh,bucket-init.sh,check-credentials.sh,rustfs.service,rustfs.env,migrate-owner.sh,irq.sh}
- Read deploy/kvcat/{kvcat.service,kvcat.toml}, deploy/sysusers.d/kvs3.conf, deploy/tmpfiles.d/kvs3.conf and kvcat config/dwpd/state/api code paths they invoke
- Read deploy/vllm/{kvs3-vllm@.service,kvs3-vllm-live@.service,kvs3-vllm-live@.timer,vllm-stop.sh,k8s/statefulset.yaml} and python/kvs3/tools/serve.py plus rootfs kvs3 CLI
- Read deploy/docker/{Dockerfile,build-image.sh,README.md,scripts/*}, .dockerignore, deploy/verify-release.sh, .github/workflows/{release,nightly-image,nightly-rustfs}.yml
- Read tests/real/least_privilege/*, tests/support/keyspace.py, tests/contract/{test_en25_keyspace_templates,test_iam_matrix,test_en28_supervision,test_en30_release,test_deploy_contract}.py
- Checked policy coverage with tests/support/iam_eval.py for new vs legacy snapshot keys and traced engine fetch_snapshot fallback keys

## Findings

### R16-F1: kvcat token files are documented as root:root 0600 but kvcat.service runs as kvs3-kvcat

- **Severity:** high
- **Category:** credential-handling/systemd
- **Confidence:** high
- **Claim:** deploy/kvcat/kvcat.service runs kvcat as User=kvs3-kvcat, while deploy/kvcat/kvcat.toml and docs/install-deploy.md instruct generating auth_token_file/admin_token_file as root:root 0600; kvcat reads them in-process and will fail EACCES at startup.
- **Evidence:** deploy/kvcat/kvcat.service:8-9 (User/Group=kvs3-kvcat); deploy/kvcat/kvcat.toml:7-14 ('Auth token files are mandatory (0600, root:root)' + openssl commands run without chown); docs/install-deploy.md:161-166 same generation; crates/kvs3-kvcat/src/config.rs:599-611 read_token_file does std::fs::read_to_string(path) as the process user; crates/kvs3-kvcat/src/main.rs:147-151 exits 2 on token load error, while kvcat.service:14 only prevents restart on exit 78 (so it restarts forever). Design delivery.md:60-61 explicitly requires /etc/kvs3/{kvcat.token,kvcat-admin.token} kvs3-kvcat 0600 and kvcat.toml root:kvs3-kvcat 0640.
- **Impact:** Following the shipped template/docs on a fresh non-root deployment makes kvcat exit with 'invalid token file ... Permission denied' and loop under Restart=always; admin/data endpoints never come up and the write/lease gates cannot run.
- **Recommended fix:** Change the template comment and install instructions to create the token files owned by kvs3-kvcat mode 0600 (or install via LoadCredential / ExecStartPre chown as root), set kvcat.toml 0640 root:kvs3-kvcat, and update docs/install-deploy.md; add a startup test running kvcat --check-config as the service user with 0600 root-owned vs service-owned token files.
- **Verification:** There is no token ownership check in code (config.rs:599-625 checks only mode), so reproduce by creating /etc/kvs3/kvcat.token mode 0600 root:root and running `sudo -u kvs3-kvcat /usr/local/bin/kvcat --check-config --config /etc/kvs3/kvcat.toml`; expect exit 2 with Permission denied.

### R16-F2: vLLM systemd watchdog and ExecStop invoke host kvs3 against container-private state; drain and liveness kill never work

- **Severity:** high
- **Category:** systemd/lifecycle
- **Confidence:** high
- **Claim:** kvs3-vllm-live@.service and vllm-stop.sh run /usr/local/bin/kvs3 on the host, but that CLI/state file exists only inside the container tmpfs (--tmpfs /run/kvs3-serve); additionally the wheel/Python `kvs3 drain` requires --port while vllm-stop.sh passes no arguments.
- **Evidence:** deploy/vllm/kvs3-vllm-live@.service:7 runs `/usr/local/bin/kvs3 probe live` on host then `docker kill kvs3-%i`; deploy/vllm/kvs3-vllm@.service:15 gives the container a private `--tmpfs /run/kvs3-serve`; :18 runs `kvs3 serve` inside the container; deploy/vllm/vllm-stop.sh:9-10 runs `timeout 60 kvs3 drain` on host; deploy/docker/Dockerfile:44 installs /usr/local/bin/kvs3 only into the image (no host install in docs); deploy/docker/rootfs/usr/local/bin/kvs3:171-198 returns 3 when /run/kvs3-serve/state.json is absent and :201-215 writes that host state file; python/kvs3/tools/serve.py:228-236 'drain' subcommand requires --port (argparse exits 2 without it).
- **Impact:** On a host without the container CLI, probe returns 127/not-10 and docker kill is never issued, so a wedged vLLM instance is never restarted by the 60 s timer. On stop, drain either errors (missing host CLI or required --port) or alters a host state file invisible to the container, so requests are not drained and readiness is not cleared before SIGTERM/docker stop -t 170.
- **Recommended fix:** Run the probe and drain inside the container namespace (e.g. `docker exec kvs3-%i kvs3 probe live` / `docker exec kvs3-%i kvs3 drain`) or mount a shared state directory; make vllm-stop.sh suppress expected absence of the container and verify state inside the container; align `kvs3 drain` argparse defaults and cover both scripts with a fake-docker execution test in test_en28_supervision.py.
- **Verification:** Run vllm-stop.sh with a stub `docker` that records args and no host `kvs3`; observe it only calls `docker stop -t 170` and never drains. With a host copy of rootfs kvs3, `KVS3_SERVE_STATE_FILE=/tmp/state.json kvs3 probe live` against an absent file exits 3; `python -m kvs3.tools.serve drain` without --port exits 2.

### R16-F3: Template kvcat smart_log meter fails permanently; write gate blocks all claims after ~30 s

- **Severity:** high
- **Category:** deploy-config/data-integrity
- **Confidence:** high
- **Claim:** deploy/kvcat/kvcat.toml enables write_meter_source='smart_log' with volumes but no [features] smart_devices; read_write_meter derives 'major:minor' strings via device_for_volume, but block_stat_path can only stat /dev/<name> or the literal string, so every read fails; PrivateDevices=yes additionally removes block device nodes if smart_devices are configured.
- **Evidence:** deploy/kvcat/kvcat.toml:21-25 (write_meter_source = 'smart_log', volumes /mnt/nvme0..19, no features block); crates/kvs3-kvcat/src/dwpd.rs:302-312 device_for_volume returns format!("{major}:{minor}"); dwpd.rs:281-291 block_stat_path stats `/dev/{name}` then `dev` literally, failing for `259:0`; dwpd.rs:331-350 errors count all devices and return Err; crates/kvs3-kvcat/src/state.rs:3409-3434 converts the Err to MeterState::Failed and sets WRITE_GATE_METER_WRITE; crates/kvs3-kvcat/src/state.rs:3641 makes heartbeat write_enabled false and crates/kvs3-kvcat/src/api.rs:548-550 returns 'busy' for claims when write_gate_bits()!=0; deploy/kvcat/kvcat.service:27 PrivateDevices=yes hides /dev/nvme* that block_stat_path requires.
- **Impact:** In the shipped deployment the write meter fails on every tick; once meter_write_since is stale >=30 s (dwpd.rs:254-265), WRITE_GATE_METER_WRITE is set and all new put claims/heartbeat write grants are rejected while reads continue, with /v1/readyz degraded=['meter_write']. A broken /dev visibility or missing device list silently stops the write tier.
- **Recommended fix:** In the template set explicit [features] smart_devices (and allow those devices in kvcat.service via DeviceAllow/PrivateDevices=no or support /sys/class/block lookup); fix block_stat_path to accept an already-resolved 'major:minor' string (or make device_for_volume return /dev node names resolvable without opening devices) and add a unit/integration test constructing Config from deploy/kvcat/kvcat.toml with fake sysfs.
- **Verification:** Compute on a host: `python3` equivalent device number for /mnt/nvme0 is e.g. 259:0; `std::fs::metadata("/dev/259:0")` fails, so read_sysfs_write_bytes('259:0') returns Err. Run kvcat with the template against mock S3 and a symlinked /sys/dev/block or inspect meter_write gate after 30 s; assert claims become busy.

### R16-F4: Docker/install docs create credentials root:root 0600 while runtime image is UID 2000

- **Severity:** high
- **Category:** container/credentials
- **Confidence:** high
- **Claim:** deploy/docker/README.md line 58 says the image runs as root and line 51-52 installs creds.json/kvcat.token root:root 0600, but Dockerfile sets USER 2000:0 and the bind-mounted /etc/kvs3 directory is created root-owned 0755; the container UID 2000 cannot read those files nor write generated config.
- **Evidence:** deploy/docker/Dockerfile:96 `USER 2000:0`; deploy/docker/README.md:50-52 `sudo install -m 0600 -o root -g root creds.json ...` and `... kvcat.token ...`; README.md:58 'Image runs as root ... root:root 0600'; README.md:75 bind mount `/srv/kvs3/<model>/etc:/etc/kvs3`; README.md:103-111 generate writes `/etc/kvs3/vllm-config.json`; README.md:171-176 itself later says production image runs as UID 2000 and creds must be owned by 2000:0; docs/install-deploy.md:320-321 comment says owner=vLLM runtime user but command uses `-o root -g root`; deploy/vllm/kvs3-vllm@.service:12,16 uses `--user 2000:0` with the same host dir mounted :ro.
- **Impact:** Following the published quick-start yields Permission denied reading /etc/kvs3/creds.json and /etc/kvs3/kvcat.token and writing /etc/kvs3/vllm-config.json, so `configure generate` and vLLM startup fail.
- **Recommended fix:** Make quick-start and install docs consistent with SE-04: create /srv/kvs3/<model>/etc owned 2000:0 mode 0750 (or 0755) and files owned 2000:0 mode 0600 (or root:0 0640 if group 0 is intended), remove the stale 'Image runs as root' line, and update docs/install-deploy.md:321; add a docker run smoke check reading creds as UID 2000.
- **Verification:** Create a temp host dir root:root 0755 with creds 0600 root:root, run `docker run --rm --user 2000:0 -v /tmp/etc:/etc/kvs3:ro <image> cat /etc/kvs3/creds.json`; expect Permission denied. Also run configure generate writing inside a root-owned rw bind dir as UID 2000.

### R16-F5: iam-init --rotate generates new access keys and never disables/deletes old users, leaving rotated-out credentials valid

- **Severity:** high
- **Category:** iam/credential-rotation
- **Confidence:** high
- **Claim:** When --rotate is set, deploy/rustfs/iam-init.sh skips reading existing credentials, generates a new INSTANCE_AK/KVCAT_AK and new secrets, calls add-user/set-user-or-group-policy only for the new access keys, and never calls a delete-user/disable API for the old users.
- **Evidence:** deploy/rustfs/iam-init.sh:49 usage '--rotate replace existing account keys'; :279-284 only reads existing creds when ROTATE=0; :286-293 generates new access keys and secrets; :295-296 overwrites creds files; :364-371 only PUT add-canned-policy/add-user/set-user-or-group-policy for the new keys; grep of script shows no delete-user or status=disabled call. Design delivery.md:270 says repeat updates policy without changing keys and --rotate replaces them.
- **Impact:** After rotation, the old access key/secret pair remains an enabled least-privilege account in RustFS, so a compromised or retired credential keeps full platform access indefinitely. Operators believing rotation revoked old access are misled.
- **Recommended fix:** Either rotate the secret for the same accessKey (update user with same accessKey/new secretKey) or, after successfully creating the new user and policy, disable/delete the old accessKey user (e.g. PUT add-user with old accessKey status=disabled, or delete-user if supported); record old/new keys and test rotation end-to-end on RustFS 1.1.0 (old key -> 403, new key -> 200).
- **Verification:** Run iam-init.sh --rotate against the real RustFS container fixture, capture old AK/SK, then use the old keys for a ListBucket/GetObject request; current script leaves them authorized instead of returning InvalidAccessKeyId/403.

### R16-F6: Engine still probes unauthorized legacy snapshot key; LP tap/LP-07 masks the 403 as allowed

- **Severity:** medium
- **Category:** iam-call-coverage/test-quality
- **Confidence:** high
- **Claim:** instance-policy.json intentionally grants engine Get only on kvcat-meta/kvcat-meta/kv-*/*/snap-latest (new layout), but fetch_snapshot still loops over the pre-R3 key kvcat-meta/{ns}/snap-latest, which is denied by the policy; s3_tap treats any missing meta-snap-v1 403 as the single allowed 403 and LP-07 explicitly requires both keys, so the gate passes with a permanently unauthorized call.
- **Evidence:** crates/kvs3-engine/src/lib.rs:2836-2839 fallback keys include `format!("kvcat-meta/{ns_id}/snap-latest")`; deploy/iam/instance-policy.json:5-12 resource `arn:aws:s3:::kvcat-meta/kvcat-meta/kv-*/*/snap-latest`; tests/support/iam_eval.py policy_allows returns False for key `kvcat-meta/0123456789abcdef/snap-latest` (verified with python evaluator); deploy/iam/README.md:45-47 says instance no longer has access to pre-R3 layout; tests/real/least_privilege/s3_tap.py:697-705 marks any engine Get meta-snap-v1 403 allowed if object missing; tests/real/least_privilege/test_least_privilege.py:730-743 requires both new and old keys to appear as allowed_403; tests/support/keyspace.py:135-138 classifies both as meta-snap-v1.
- **Impact:** Every cold start with kvcat unreachable (S3 fallback) makes a guaranteed 403 request on a key the design says is not authorized. The test harness cannot distinguish a true missing-new-snapshot 403 (policy allowed but no ListBucket) from a policy-denied 403 on the legacy key, so dropping the new snapshot grant on the engine could be excused whenever the object is absent; LP-07 also locks in the unauthorized call.
- **Recommended fix:** Remove the legacy key from engine fetch_snapshot (or explicitly document/authorize a migration key with a test), and make s3_tap classify 403 using the actual policy/tests/support/iam_eval.py or restrict the allowed-403 exception to the new-layout key; LP-07 should assert the legacy key is not requested or is rejected as a real denial.
- **Verification:** Add a tap/LP check `assert policy_allows(instance_policy, 's3:GetObject', arn('kvcat-meta','kvcat-meta/0123456789abcdef/snap-latest')) is False` and assert no allowed_403 key matches `^kvcat-meta/[0-9a-f]{16}/snap-latest$`; current LP-07 requires that key.

### R16-F7: iam-init writes new credential files before RustFS admin calls succeed, with no rollback

- **Severity:** medium
- **Category:** rollout/rollback
- **Confidence:** high
- **Claim:** deploy/rustfs/iam-init.sh generates and atomically replaces /etc/kvs3/creds.json and /etc/kvs3/kvcat.env at lines 295-296 before issuing admin API calls at 364-371; if any policy/user/policy-binding call fails (404->exit 78, network/5xx->nonzero), the credential files already contain keys that RustFS does not know.
- **Evidence:** deploy/rustfs/iam-init.sh:286-296 generate and write_instance_creds/write_kvcat_env before :298-371 admin requests; admin_expect:331-335 exits 78 on 404/405/501 and :337-339 returns 1 on other errors; add_user is after policy creation; no backup/restore of previous files on failure.
- **Impact:** On a fresh deployment or with --rotate, a failed/partial admin call leaves services reading new credentials while the old users/keys remain active in RustFS, causing kvcat/vLLM S3 authentication failures and requiring manual recovery; there is no rollback path for the files.
- **Recommended fix:** Stage new credentials to 0600 temp files, perform all admin API operations, verify both new accounts can authenticate/policy readback, then atomically move files into place; keep backups of previous files and restore them on any failure; ensure exit code 78/timeout paths preserve old received credentials.
- **Verification:** Point RUSTFS_ENDPOINT at a stub that returns 404 for add-canned-policy after credentials exist (or kill network mid-run) and compare /etc/kvs3/creds.json before/after; current script overwrites it despite admin failure.

### R16-F8: keyspace registry and Python key mirror diverge; LP-10 under-tests allowed cells and seg2 since is wrong

- **Severity:** medium
- **Category:** iam-registry/test-quality
- **Confidence:** high
- **Claim:** ci/keyspace.toml is the authoritative EN-25 source, but tests/support/keyspace.py hardcodes a different `since` table and extra NO_CURRENT_CALLER exceptions; LP-10 computes expected allowed cells from the Python copy, so policy-allowed cells marked >R5.0 only in Python are exempt from observation, and seg2/seg-v1 are registered since R5.1 instead of design R5.5.
- **Evidence:** ci/keyspace.toml:83-135 sets meta-v2/lease/rules/meta-probe/v1-frozen since R5.0 (seg2/seg-v1 :144,:153 since R5.1); tests/support/keyspace.py:92-115 sets meta-v2 R5.1, lease R5.2, rules R5.3, meta-probe/v1-frozen R5.2, seg2/seg-v1 R5.5; keyspace.py:120-129 exempts 4 NO_CURRENT_CALLER cells whereas design delivery.md:401 lists only kvcat ns-descriptor; test_lp:866-869 uses keyspace.all_allowed_object_cells(release='R5.0') from Python; test_keyspace.py:52-63 compares only keyspace.py/iam_eval.py and not ci/keyspace.toml; design delivery.md:380 says keyspace.py should read ci/keyspace.toml; R5_DEV_PLAN.md:340-341 says seg2 R5.5 and seg/v1 not authorized.
- **Impact:** LP-10 reports missing_allowed only for the Python-copied R5.0 families, so regressions removing kvcat Get/Put on lease/rules/meta-probe/v1-frozen/meta-v2 fields are not caught; extra NO_CURRENT_CALLER entries hide three allowed cells from observation. The registry also marks seg2/seg-v1 as R5.1, so future gen_iam --release R5.1 would emit segment grants earlier than the design R5.5 gate.
- **Recommended fix:** Make tests/support/keyspace.py load ci/keyspace.toml (or generate constants from it), align `since` values with the registry/design (seg2/seg-v1 R5.5, seg-v1 empty), reduce NO_CURRENT_CALLER to the documented set, and add a contract test comparing every family since/action/bucket_kind between ci/keyspace.toml, keyspace.py, iam_eval.py and both generated policies for each release.
- **Verification:** Run a script comparing `families_for_release('R5.0')` in keyspace.py vs gen_iam families since<=R5.0; currently lease/rules/meta-probe/v1-frozen/meta-v2-state/meta-v2-snap are present in the generated R5.0 policies but absent from keyspace.py's expected R5.0 cells. Check `gen_iam.py --release R5.1` registry output and compare with R5_DEV_PLAN.md:340.

### R16-F9: kvcat template does not enable admin_listen; documented kvcat_admin port 7071 is never bound and admin endpoints remain on 7070

- **Severity:** medium
- **Category:** deploy/systemd/security
- **Confidence:** high
- **Claim:** ci/keyspace.toml registers kvcat_admin=7071 and design fleet.md specifies default admin_listen=127.0.0.1:7071 with /v1/admin/* returning 404 on the data port, but deploy/kvcat/kvcat.toml has no [features] admin_listen setting and main.rs only binds the separate admin listener when admin_listen_set is true; the main router unconditionally registers /v1/admin/* routes.
- **Evidence:** ci/keyspace.toml:155-158 ports kvcat=7070, kvcat_admin=7071; deploy/kvcat/kvcat.toml full template has no [features] table or admin_listen; crates/kvs3-kvcat/src/main.rs:741-765 only creates admin listener if cfg.parsed_features.admin_listen_set && !empty && != cfg.listen; crates/kvs3-kvcat/src/features.rs:326 default string is 127.0.0.1:7071 but :331 admin_listen_set=false; crates/kvs3-kvcat/src/api.rs:40-46 registers /v1/admin/* on the main router; design fleet.md:1581-1583 says data port /v1/admin/* returns 404 and admin is on 7071.
- **Impact:** Deploying the shipped template leaves port 7071 unbound and exposes admin endpoints on the data/control port 7070, contrary to the SE-03/registry documentation; clients/docs expecting 7071 admin access fail, and port-level separation of admin token traffic is absent.
- **Recommended fix:** Add `[features]` with `admin_listen = "127.0.0.1:7071"` (and an explicit admin_listen='' option for merged mode) to deploy/kvcat/kvcat.toml, make main.rs honor the default when unset, and return 404/pointer on data-port /v1/admin/* per fleet.md; update docs/config-reference and add a config contract assertion on port bindings.
- **Verification:** Start kvcat with deploy/kvcat/kvcat.toml and inspect listening sockets/log: no `kvcat admin listening on 127.0.0.1:7071` line and port 7071 absent; curl `/v1/admin/...` on 7070 returns auth response rather than 404.

### R16-F10: Dockerfile defaults to hold and has no HEALTHCHECK despite EN-28 design default serve + probe

- **Severity:** low
- **Category:** container/design-gap
- **Confidence:** high
- **Claim:** EN-28 design says hold remains only an explicit debug mode and the default CMD changes to serve with a HEALTHCHECK using probe live; current Dockerfile still has CMD ["hold"] and no HEALTHCHECK, and kvs3-entrypoint also defaults to hold when no args.
- **Evidence:** deploy/docker/Dockerfile:96-98 USER 2000:0, ENTRYPOINT kvs3-entrypoint, CMD ["hold"]; no HEALTHCHECK line in Dockerfile; deploy/docker/rootfs/usr/local/bin/kvs3-entrypoint:3-4 sets hold if no args; design delivery.md:1302 'hold 保留为显式调试模式，不再是默认命令；默认命令改为 serve', delivery.md:1291/1296 probe live + HEALTHCHECK, delivery.md:1310 change list CMD ['serve'] + probe command.
- **Impact:** A bare `docker run <image>` starts an idle hold container instead of serving, and orchestrators using image defaults get no liveness healthcheck; documentation and design disagree about default behavior.
- **Recommended fix:** Set Dockerfile CMD to ["serve"] (or require explicit serve args and fail otherwise), add HEALTHCHECK with the probe live non-10 wrapper, keep hold explicit for the legacy docker-exec workflow, and update README/install docs plus contract test checks for CMD/HEALTHCHECK.
- **Verification:** `docker inspect` the built production image Config.Cmd/Healthcheck (or parse Dockerfile): currently Cmd=['hold'] and Healthcheck=null; design delivery.md:1310 expects serve + probe command.

### R16-F11: migrate-owner.sh reports done even if rustfs fails to restart and leaves service stopped on abort

- **Severity:** low
- **Category:** ops-script/rollback
- **Confidence:** high
- **Claim:** After stopping rustfs and chowning disks, migrate-owner.sh runs `systemctl start rustfs.service || true` and then prints done/exit 0, masking a failed restart; if the time estimate exceeds MAX_SECONDS it exits 1 before starting rustfs, leaving storage offline.
- **Evidence:** deploy/rustfs/migrate-owner.sh:25-27 stops rustfs; :46-50 exits 1 when estimate exceeds budget with service still stopped; :62 `systemctl start rustfs.service || true`; :64 echoes done unconditionally; deploy/README.md:55 describes stopping rustfs and aborting if window exceeded.
- **Impact:** An operator can see a successful migration exit while RustFS is not running (credentials/unit failure), or an aborted migration leaves the storage service stopped after the first disk has already been chowned; restart failure is not surfaced in exit status.
- **Recommended fix:** Make `systemctl start` failure fatal to the script (capture return code, print `systemctl status`/journal hint, exit non-zero) and on budget-exceeded check state/start rustfs explicitly (or print a clear manual restart requirement and return distinct code); add a shell-level test with a stub systemctl that fails start.
- **Verification:** Run migrate-owner.sh --dry-run to see no stop; then with a fake systemctl returning failure for start and DRY_RUN=0 on a temp disk list, verify script still echoes done and exits 0.

### R16-F12: verify-release.sh only checks build_id substrings in SBOM/provenance, not subject digest; EN30-4 mocks cosign

- **Severity:** low
- **Category:** release-verification/test-quality
- **Confidence:** medium
- **Claim:** verify-release.sh verifies SHA256SUMS signature and file hashes, but for SBOMs and provenance it only checks that the build_id string appears/equals MANIFEST build_id, not that SBOM metadata/provenance subject digest matches the verified artifact digest; the contract test fakes cosign and only tests hash/signature failure.
- **Evidence:** deploy/verify-release.sh:42-50 loops sboms checking `if build_id not in s.read_text()` and `prov.get("build_id") != build_id`; no component/subject digest check against MANIFEST/wheel/kvcat hashes; design delivery.md:1408-1410 says provenance is SLSA v1/SBOM as attestations and verify-release must verify SBOM/provenance subject digest; tests/contract/test_en30_release.py:157-174 replaces cosign with a shell script returning ok/bad and only tampers provenance bytes.
- **Impact:** A release bundle with a syntactically present but stale/unrelated SBOM or provenance.json (same build_id string but wrong component set/subject hashes) passes verify-release.sh; the contract test cannot detect broken cosign identity-regexp/issuer handling because cosign is mocked.
- **Recommended fix:** Extend verify-release.sh to parse SBOM metadata/subject properties and provenance predicate subject digests and assert they match the actual manifest file hashes (and artifact build_id), or verify cosign attestations via `cosign verify-attestation`/bundle; add a negative test where build_id is preserved but SBOM/provenance subject digest is altered and a real/fake cosign that records arguments verifies identity/issuer options.
- **Verification:** Modify a copy of a release dir: keep build_id in provenance/SBOM but change a subject hash or remove components; current verify-release.sh still succeeds, a strengthened check must fail.

### R16-F13: Artifact build installs maturin from PyPI without hash pin despite reproducibility design

- **Severity:** low
- **Category:** build-reproducibility
- **Confidence:** medium
- **Claim:** deploy/docker/scripts/build-artifacts.sh (and ci/build_artifacts.sh plus nightly-rustfs workflow) installs maturin with only a version specifier and no hash constraint, while EN-30 design explicitly requires maturin pinned with hash constraints.
- **Evidence:** deploy/docker/scripts/build-artifacts.sh:70-73 `pip install --quiet --disable-pip-version-check "maturin==$MATURIN_VERSION"`; ci/build_artifacts.sh:90-92 same; .github/workflows/nightly-rustfs.yml:24 `pip install 'maturin>=1,<2' pytest`; design delivery.md:1375 table row 'maturin 按带哈希约束'.
- **Impact:** Network-fetched builder wheel can change contents/compromise without repository change; two builds with same version can fetch different wheel contents if index compromised or republished, undermining the byte-for-byte reproducibility gate and supply-chain trust claimed by EN-30/EN-17.
- **Recommended fix:** Add a hash-locked requirements file (e.g. ci/requirements-build.txt with maturin==1.17.1 --hash=... for the manylinux platform) and use `pip install --require-hashes`, pinned in the builder image or cached; also pin pytest/maturin in nightly-rustfs and document the update process.
- **Verification:** Inspect the builder command/requirements: no --hash/--require-hashes exists; a fake local index serving a different maturin==1.17.1 wheel is accepted by pip.

### R16-F14: bucket-init silently skips durability/etag configuration on non-JSON HTTP 200 and exits 0

- **Severity:** low
- **Category:** rustfs-compat/false-green
- **Confidence:** medium
- **Claim:** bucket-init.sh treats an HTTP 200 non-JSON response from the durability admin route as an old/unsupported RustFS and skips durability/etag for all buckets with only a WARN, exiting 0, despite README saying RustFS 1.1.0 requires all admin steps succeed.
- **Evidence:** deploy/rustfs/bucket-init.sh:165-173 GET bucket-durability; on code 200 calls json_valid_file; if non-JSON sets ADMIN_CAPABILITY=unsupported and warns; :207-212 then skips configure_bucket_admin for every bucket; deploy/README.md:40 says RustFS 1.1.0 requires admin steps all succeed; docs/migration-r3.md:51-55 says 1.1.0 PUT/GET must succeed and fail missing steps.
- **Impact:** A 1.1.0 deployment behind a proxy/HTML response or with a broken/unauthorized admin route (200 HTML page) silently leaves buckets on default durability/etag instead of failing preflight; lifecycle still runs and script returns success, giving false confidence that durability/etag configuration was applied.
- **Recommended fix:** Distinguish explicit 404/405/501 or RustFS 1.0.x version detection from 200-but-invalid JSON; on HTTP 200 non-JSON fail (exit non-zero) unless KVS3_RUSTFS_COMPAT_1_0=1, and log the response snippet; add a shell test with a stub curl returning 200 HTML to assert failure.
- **Verification:** Fake RUSTFS_ENDPOINT/curl returning `HTTP 200 text/html` for GET /rustfs/admin/v3/bucket-durability/<bucket>; run bucket-init with KVS3_BUCKETS=kv-test and observe exit 0 with WARN and no PUT/GET durability/etag calls.

## Rejected / uncertain
- RustFS 1.0.7 compatibility of Type=notify and 1.1.0-only env vars is unverified: rustfs.service uses Type=notify (verified in design only against rustfs-1.1.0 source) and rustfs.env unconditionally sets RUSTFS_DURABILITY_MODE/RUSTFS_ERASURE_SHARD_BYTES/RUSTFS_OBJECT_* variables; no RustFS 1.0.7 binary/source is available in the repo to confirm whether 1.0.7 accepts/ignores them or sends sd_notify. This is a compatibility risk, not confirmed as a failure.
- AbortMultipartUpload is intentionally absent from R5 IAM policies until RDMA PUT is approved (R5_DEV_PLAN §3.1 says '仅 RDMA PUT 放行后另加 Abort'); not counted as an R5.0 bug, but enabling rdma via KVS3_TRANSPORT_MODE without updating IAM leaves failed multipart uploads unaborted (403).
- deploy/rustfs/iam-init.sh does not validate policy coverage against ci/keyspace.toml at runtime; gen_iam --check covers generated templates, but iam-init accepts arbitrary --policy-dir overrides without checking they cover expected families. Not reported as a separate finding because archived rollback policies are intentionally older.
- deploy/tmpfiles.d/kvs3.conf:6 names user 'vllm' which deploy/sysusers.d/kvs3.conf does not create; systemd-tmpfiles may fail to chown/create /run/kvs3-serve on a fresh host. Current kvs3-vllm@ uses a container tmpfs and k8s uses emptyDir so runtime impact appears limited; left as low-confidence deploy hygiene.
- deploy/sysusers.d/kvs3.conf creates rustfs/kvs3-kvcat without uid/gid/home; assumed systemd-sysusers creates matching groups. Could affect chown in migrate-owner.sh if group creation differs on older systemd; not reported as a confirmed bug.
- deploy/rustfs/bucket-init.sh does not create/configure KVS3_TEMP_BUCKET(S) while iam-init.sh includes them in policy expansion; docs (install-deploy.md:191) assign temp-bucket replication/durability setup to the operator, so this is a documentation/automation gap rather than a confirmed code defect.
