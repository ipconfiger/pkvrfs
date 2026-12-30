# Reviewer R15 — Python tools/CLI/describe/serve/probe/logs/doctor

**Overall:** The focused area contains several concrete correctness and false-green defects. The standalone doctor has multiple guaranteed false FAILs (conditional-write probe key collision, SigV4 bucket-path mismatch, MADV probe) and multiple permanent SKIP/false-OK paths (readyz vs healthz, permit metrics, RealContext fields, sysctl template in image, storage role). The image still runs the old rootfs kvs3/kvs3-serve implementations rather than the new Python modules, so probe/drain truth tables and state schemas diverge, and neither path injects engine_id/instance_id into the vLLM config. Tests exercise fake contexts/old scripts and miss these real paths.

**Scope:** Python tools/CLI, describe, serve/drain/probe, logs, issue_token, scripts/kvs3_doctor.py, related contract/unit tests, rootfs CLI scripts, and EN-28/EN-13/EN-22/EN-25 design contracts at HEAD c207e92 (read-only).

## Checks performed
- git rev-parse HEAD c207e92 and clean tree check
- Read python/kvs3/tools/{serve,probe,describe,logs,issue_token}.py and scripts/kvs3_doctor.py with line numbers
- Read deploy/docker/rootfs/{usr/local/bin/kvs3,opt/kvs3/bin/kvs3-serve}, Dockerfile, deploy/vllm units/scripts/k8s manifest
- Read EN-13/EN-22/EN-25/EN-28 design sections in dev-docs/review_r5/design/{verification,delivery}.md and docs/handoff-r5.md, docs/ops-runbook.md
- Read tests/contract/test_doctor.py, test_en28_supervision.py, tests/unit/test_r53_tools.py and identity/obslog/_paths/config internals
- Verified serve.load_and_lint(deploy/vllm/llama31-70b.json) fails with ValueError: kv_connector unknown key
- Verified MADV_POPULATE_READ=22 / WRITE=23 in /usr/include/asm-generic/mman-common.h and observed ctypes madvise on create_string_buffer returns EINVAL (-1) on this host
- Verified kvcat /v1/healthz always returns 200 and /v1/readyz computes readiness; verified no get_permits_total/put_permits_total metric output in kvcat renderer
- Ran no repository edits

## Findings

### R15-F1: Doctor conditional_write probe always fails because IAM probe writes the same key first

- **Severity:** high
- **Category:** correctness
- **Confidence:** high
- **Claim:** RealContext's IAM block unconditionally PUTs kv/_kvs3_probe/<sha256(ak)[:16]>, then the conditional-write block immediately does If-None-Match:* PUT on the exact same key, so first is 412 not the expected 200.
- **Evidence:** scripts/kvs3_doctor.py:500-517 (IAM probe_put PUT at 505; conditional first/second PUT same probe at 511-515); check expects first==200 at scripts/kvs3_doctor.py:254-262
- **Impact:** Against a real RustFS with working credentials and working conditional writes, doctor reports conditional_write FAIL and exits 1 on every run; a second run also sees the pre-existing key and fails even if ordering changes.
- **Recommended fix:** Use a distinct key for the conditional-write probe, or run it before the unconditional PUT, and make repeat runs deterministic (e.g. unique per-run key under kv/_kvs3_probe/ and tolerate/delete existing probe key according to policy).
- **Verification:** Unit test RealContext._collect against a fake S3 server recording request order/keys and asserting conditional first PUT targets a key not previously created in the same run.

### R15-F2: Doctor S3 SigV4 signs bucket-level paths with a trailing slash while sending paths without one

- **Severity:** high
- **Category:** protocol/API
- **Confidence:** high
- **Claim:** _s3_sign is called with f"/{bucket}/{key}" even when key is empty (canonical_path becomes /bucket/), while _s3 builds the actual URL as /bucket, causing SignatureDoesNotMatch for ListObjectsV2 and HEAD bucket.
- **Evidence:** scripts/kvs3_doctor.py:383 (canonical_path), 440 (path f"/{bucket}/{key}"), 442-443 (URL path /bucket when key empty), 467 (HEAD bucket), 503 (GET bucket list-type=2)
- **Impact:** Real RustFS will return 403 for the IAM list probe (expected 200), making check_iam FAIL on every real run; clock-skew HEAD also gets an auth error instead of a clean bucket response.
- **Recommended fix:** Compute one path value shared by signing and request URL: f"/{bucket}" when key is empty else f"/{bucket}/{key}"; add a SigV4 test covering bucket-level LIST/HEAD and key-level requests.
- **Verification:** Capture _s3_sign output and the URL in a small unit test; compare SignedHeaders/canonical path with the parsed request URL; run against a real/signed S3 mock.

### R15-F3: Doctor kvcat check probes /v1/healthz and hardcodes fencing/claim p99, producing false OK

- **Severity:** high
- **Category:** correctness
- **Confidence:** high
- **Claim:** RealContext treats /v1/healthz 200 as kvcat ready, always sets claim_p99_ms=None and fencing_mode='ok', while healthz is unconditional 200 and readyz is the readiness endpoint.
- **Evidence:** scripts/kvs3_doctor.py:474-482 and 522-529 (/v1/healthz, claim_p99_ms None, fencing_mode 'ok'); scripts/kvs3_doctor.py:239-251; crates/kvs3-kvcat/src/api.rs:256-268 (healthz always ok, readyz returns 503 when not ready)
- **Impact:** kvcat in loading/standby/draining/lease_expired/failed state or with degraded fencing/slow claims is reported OK, and check_kvcat never fails on claim p99 >10 ms or warns on fencing degraded.
- **Recommended fix:** GET /v1/readyz and fail on non-200/ready false; obtain claim p99 from actual kvcat request histogram/latency data and fencing mode from a real endpoint/metric; return SKIP when data unavailable rather than fabricating ok.
- **Verification:** Fake HTTP server returning healthz 200 + readyz 503 and degraded fencing; assert check_kvcat reports FAIL/WARN; add unit test for p99 >10 ms.

### R15-F4: Doctor permits check parses metric names kvcat never exports and cannot sum multiple kvcat processes

- **Severity:** high
- **Category:** correctness
- **Confidence:** high
- **Claim:** _parse_permits scans /metrics for lines starting get_permits_total/put_permits_total, but kvcat's Prometheus renderer emits no such metrics; these names are only config feature specs, so the permits check is always SKIP.
- **Evidence:** scripts/kvs3_doctor.py:531-548, 217-226; crates/kvs3-kvcat/src/features.rs:64-79 (FeatureSpec names only); crates/kvs3-kvcat/src/state.rs:2045-2140 metrics renderer; build_parser has a single --kvcat-url at scripts/kvs3_doctor.py:609
- **Impact:** Misconfigured permit totals (>56 get or >28 put) are never detected; the doctor reports SKIP/exit 0 even when the design's permit cap is violated.
- **Recommended fix:** Expose/read the effective permit totals via kvcat config/describe/ready endpoint or add real gauges, accept multiple --kvcat-url values and sum them, and test the parser against real kvcat /metrics text.
- **Verification:** Run kvcat /metrics sample through _parse_permits; verify no match; add test with two fake kvcat instances where the sum exceeds caps.

### R15-F5: RealContext leaves build/numa/rdma/read_latency/read_throughput permanently unpopulated and shm OK unless a flag is supplied

- **Severity:** high
- **Category:** verification
- **Confidence:** high
- **Claim:** RealContext initializes remote_build, numa, rdma, read_latency_p99_ms and read_throughput to None and never assigns them, and main maps the default --cpu-bytes-to-use=0 to None, so check_build/check_numa/check_rdma_timeout/check_read_latency/check_read_throughput always SKIP and check_shm always OK by default.
- **Evidence:** scripts/kvs3_doctor.py:411-425 (remote_build/read_latency/read_throughput/rdma None), 591 (numa None, never assigned), 608-615 (defaults), 626-629 (cpu_bytes_to_use or None), 79-87, 149-155, 187-195, 229-236, 265-287
- **Impact:** A real doctor run can exit 0 while never checking build compatibility, NUMA placement, RDMA timeout equality, first-byte latency or read throughput, and shm capacity is reported OK even without a configured cpu_bytes_to_use (ops-runbook example omits the flag).
- **Recommended fix:** Populate all check inputs in RealContext (query build/version endpoints, read config/NIC NUMA metadata, compare RDMA env/config, implement or explicitly gate read probes, derive cpu_bytes_to_use from --config) and make missing inputs explicit SKIPs tied to unimplemented features; add end-to-end RealContext tests.
- **Verification:** Instantiate RealContext against fake HTTP/S3 endpoints and assert each check's level/value; assert shm FAIL when cpu bytes from config exceeds shm with no CLI flag.

### R15-F6: Doctor cfg check returns OK when no config is provided and only json.loads provided config

- **Severity:** medium
- **Category:** correctness
- **Confidence:** high
- **Claim:** check_cfg keys only off cfg_error, which remains None when --config is omitted, and RealContext only json.load()s --config without TierConfig.parse/schema validation, so invalid or absent config is reported OK.
- **Evidence:** scripts/kvs3_doctor.py:72-76 (cfg OK if cfg_error falsy), 411 (cfg_error=None), 457-463 (only json.load when args.config truthy; early return when no sk)
- **Impact:** Invalid schema/required fields/config kinds (and a missing config entirely) produce cfg OK; also early return at line 463 skips _collect_host when credentials are absent, hiding all local host checks behind credentials.
- **Recommended fix:** Validate provided config with TierConfig.parse/lint_config (and remote build/config comparison when available); return SKIP when --config is absent; collect host checks before/independently of credential early return.
- **Verification:** Run doctor with no --config and with a structurally invalid JSON config; assert cfg is SKIP/FAIL not OK; add test using a schema-invalid config such as missing required fields.

### R15-F7: Doctor kernel check tests unaligned memory and uses MADV_POPULATE_READ (22) instead of MADV_POPULATE_WRITE (23)

- **Severity:** high
- **Category:** correctness
- **Confidence:** high
- **Claim:** RealContext calls madvise on a ctypes.create_string_buffer heap pointer (not page-aligned) with advice 22 (MADV_POPULATE_READ) rather than 23 (MADV_POPULATE_WRITE); Linux madvise returns EINVAL for unaligned addresses, making madv_populate_write False on healthy modern kernels.
- **Evidence:** scripts/kvs3_doctor.py:565-572; /usr/include/asm-generic/mman-common.h:75-76 (MADV_POPULATE_READ=22, MADV_POPULATE_WRITE=23); locally observed create_string_buffer address 0x...ae20 (mod 4096=3616) and madvise return -1 errno EINVAL while page-aligned mmap returns 0 for both 22 and 23
- **Impact:** check_kernel reports FAIL ('use kernel >= 5.14') on a healthy host and exits 1; even if aligned, the test verifies the wrong advice.
- **Recommended fix:** Use a page-aligned mapping (e.g. mmap.mmap(-1, page_size)) and advice 23, checking both rc==0 and errno/ENOSYS; alternatively read kernel version/feature probe properly.
- **Verification:** Run _collect_host on this host and assert madv_populate_write is True on a kernel supporting MADV_POPULATE_WRITE; add a unit test with a page-aligned mapping.

### R15-F8: Doctor sysctl check returns OK inside shipped image because template file is not copied

- **Severity:** medium
- **Category:** compatibility
- **Confidence:** high
- **Claim:** _sysctl_template reads <ROOT>/deploy/rustfs/sysctl.conf; inside the image ROOT is /opt/kvs3 for /opt/kvs3/scripts/kvs3_doctor.py and Dockerfile copies no deploy/rustfs/sysctl.conf, so the template is empty and check_sysctl always returns OK.
- **Evidence:** scripts/kvs3_doctor.py:32, 158-184; deploy/docker/Dockerfile:44-51 (only script copied); rootfs kvs3 doctor fallback deploy/docker/rootfs/usr/local/bin/kvs3:238-247
- **Impact:** Container doctor silently passes sysctl checks regardless of rmem_max/tcp_rmem values, defeating the documented docker run <image> doctor path.
- **Recommended fix:** Embed expected sysctl values in the script/module or copy deploy/rustfs/sysctl.conf into the image at a known path; test check_sysctl with a temp template and assert missing template is SKIP/FAIL rather than OK.
- **Verification:** Simulate ROOT=/opt/kvs3 with no deploy/rustfs/sysctl.conf, run check_sysctl with low rmem_max, observe OK; assert FAIL/WARN after fix.

### R15-F9: Doctor 60s budget does not cover RealContext network collection and timeout_s is ignored

- **Severity:** medium
- **Category:** performance
- **Confidence:** high
- **Claim:** main constructs RealContext (which performs sequential HTTP/S3 calls with timeout=5s each) before run() starts the budget, and check functions ignore their timeout_s argument; a slow/unreachable endpoint can take well over the 60s budget and there is no remaining-time enforcement.
- **Evidence:** scripts/kvs3_doctor.py:427-434 (_http urlopen timeout=5), 448-529 (up to 12+ sequential requests), 297-315 (budget_s passed but unused by checks), 327-341 (run loop), 625-629 (RealContext built before run)
- **Impact:** Violates EN-13 doctor <=60s requirement in slow/degraded environments and makes --budget-s misleading; a hung endpoint blocks main before any finding is printed.
- **Recommended fix:** Thread a deadline/remaining-budget into RealContext._http and skip probes with no time left; enforce per-check timeouts or run collection under the overall budget; add a slow-server test asserting doctor returns within budget.
- **Verification:** Fake S3/kvcat endpoints each sleeping ~5s for 12 calls; measure doctor --budget-s 10 returns promptly with SKIP/timeout findings.

### R15-F10: Doctor --role storage implements none of the advertised storage checks

- **Severity:** medium
- **Category:** implementation-gap
- **Confidence:** high
- **Claim:** args.role is used only to skip /dev/shm statvfs for non-edge; there is no L0 read sampling, disk-health check, or RustFS environment check (including RUSTFS_LOCKLESS_CACHE_BUCKETS) despite runbook and EN-13 design.
- **Evidence:** scripts/kvs3_doctor.py:550-553 (role only checked here), 611 (choices edge/storage), no other role references; docs/ops-runbook.md:10-22; dev-docs/review_r5/design/verification.md:1332
- **Impact:** Running the documented `python3 scripts/kvs3_doctor.py --role storage --json` on a storage host reports only edge checks/credential errors and never validates L0/disk/RustFS env; storage checklist is false green.
- **Recommended fix:** Implement storage-role collectors/checks and parser options, or mark the role unsupported and remove it from runbook until implemented; add role-specific contract tests.
- **Verification:** Fake role=storage context with a bad RustFS env and disk health; assert named findings appear; current code emits only generic findings.

### R15-F11: Rootfs kvs3-serve and package serve.py never inject engine_id/instance_id into vLLM config

- **Severity:** high
- **Category:** lifecycle
- **Confidence:** high
- **Claim:** rootfs kvs3-serve passes the vllm-config.json text unchanged to --kv-transfer-config and only sets KVS3_ENGINE_ID in the environment; package serve.py mutates raw_cfg['engine_id'] but with_defaults ignores it. vllm_tier/vLLM derive instance_id from config or host/pid and engine_id remains default/random, so shared mmap names do not match the sweep pattern.
- **Evidence:** deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:84-104 (no JSON rewrite), 127-154; python/kvs3/tools/serve.py:101-109, 173-186; python/kvs3/vllm_tier.py:190-197 (instance_id from config/default); deploy/vllm/llama31-70b.json:1-5 lacks engine_id/instance_id; design delivery.md:1189-1232 requires cfg['engine_id']=eid and set_default_instance_id
- **Impact:** After kill -9, vLLM's shared memory files use random UUID engine IDs (design delivery.md:1180-1190), so sweep_stale_shm's vllm_offload_<eid> pattern never finds them; restarts can fail on /dev/shm exhaustion, and instance identity changes across restarts because container hostname/pid-derived IDs replace KVS3_ENGINE_ID.
- **Recommended fix:** Parse the full vLLM config JSON, set top-level engine_id=eid, set secondary_tiers[i].instance_id if empty, optionally lint, and pass the serialized JSON to --kv-transfer-config; add tests asserting the generated argv contains the injected engine_id/instance_id.
- **Verification:** Run rewrite_args/prepare_serve with a template config and inspect parsed JSON in argv; assert engine_id and secondary_tiers[0].instance_id equal KVS3_ENGINE_ID; add e2e check that /dev/shm filename contains eid.

### R15-F12: serve.py load_and_lint rejects valid generated vLLM config and with_defaults never forwards config to vLLM

- **Severity:** high
- **Category:** correctness
- **Confidence:** high
- **Claim:** load_and_lint calls TierConfig.parse(raw) on the whole vLLM config (which has kv_connector/kv_connector_extra_config), and prepare_serve reads KVS3_CONFIG_FILE (not image KVS3_VLLM_CONFIG); even on success, with_defaults only uses cfg for port/KVS3_ENGINE_ID and never adds --kv-transfer-config/prefix-caching flags.
- **Evidence:** python/kvs3/tools/serve.py:119-130, 143-187; verified `serve.load_and_lint('deploy/vllm/llama31-70b.json')` raises ValueError: kv_connector: unknown key; deploy/docker/Dockerfile:87 sets KVS3_VLLM_CONFIG not KVS3_CONFIG_FILE; rootfs kvs3-serve:84-104 shows required flags
- **Impact:** Using the Python serve module with a real generated config fails 78, or if KVS3_CONFIG_FILE is absent launches vLLM without tier config and prefix caching; the package entrypoint cannot replace the rootfs script as designed.
- **Recommended fix:** Load the full vLLM config, validate with lint/TierConfig on the secondary tier, inject engine_id/instance_id, and build --kv-transfer-config plus prefix-caching flags; honor KVS3_VLLM_CONFIG/KVS3_VLLM_BIN; add argv tests with a real template config.
- **Verification:** Test prepare_serve with env KVS3_CONFIG_FILE pointing to deploy/vllm/llama31-70b.json and assert code 0 and argv includes --kv-transfer-config containing engine_id; test invalid schema returns 78.

### R15-F13: Rootfs kvs3 probe/drain still implement old semantics and tier_ready is never written

- **Severity:** high
- **Category:** correctness
- **Confidence:** high
- **Claim:** The image CLI's probe live returns 0 for any live pid with /health 200 and never runs /health_generate/180s timeout; probe ready returns 0 without deep_ok; probe tier reads state['tier_ready'] which no serve writer sets; drain only sets draining=true and returns immediately without waiting for running+waiting requests to reach zero.
- **Evidence:** deploy/docker/rootfs/usr/local/bin/kvs3:158-215 (probe/drain), 146 (state file); deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:107-116 (state lacks tier_ready); python/kvs3/tools/serve.py:133-140 (state lacks tier_ready); tests/contract/test_en28_supervision.py:80-85 manually injects tier_ready; design delivery.md:1291-1298, 1280
- **Impact:** A hung vLLM with live EngineCore/health 200 is never declared dead by the 60s watchdog; readiness is true before deep probe; tier probe always returns unknown (3) in deployments; systemd stop skips the 60s drain wait and aborts in-flight requests.
- **Recommended fix:** Make rootfs kvs3 delegate probe/drain to kvs3.tools.probe/serve (or port the full truth table), populate tier_ready/deep_ok consistently or query metrics in probe tier, and implement the drain wait loop; update contract tests to exercise real states instead of injecting fictional fields.
- **Verification:** Run image CLI against fake HTTP servers for /health 200 + /health_generate timeout, 503, startup-not-listening >1800s, draining state, and metrics with running requests; assert 0/10/unknown truth table and drain waits until counters zero.

### R15-F14: Rootfs and package state files use incompatible schema, clock domains, and env var names

- **Severity:** medium
- **Category:** compatibility
- **Confidence:** high
- **Claim:** Rootfs kvs3-serve writes started_at=time.time(), freed_bytes, and no deep_ok/last_probe/tier_ready; package serve/probe expect started_at=time.monotonic(), freed, deep_ok/deep_first_timeout_at/last_probe_*, and use different env vars (KVS3_SERVE_STATE_DIR vs KVS3_SERVE_STATE_FILE; package serve ignores env for state dir).
- **Evidence:** deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:23-24, 107-116; python/kvs3/tools/serve.py:133-140; python/kvs3/tools/probe.py:135-154; deploy/docker/rootfs/usr/local/bin/kvs3:146; compare design delivery.md:1286-1298
- **Impact:** Mixing the two implementations makes startup timeout arithmetic meaningless (monotonic now minus wall-clock started_at is negative, so live returns 0 indefinitely while not listening), drops probe cache/deep_ok state, and makes KVS3_SERVE_STATE_FILE/DIR overrides ineffective on one side.
- **Recommended fix:** Use one state schema and writer (the Python module), same clock basis for started_at, include all probe/tier fields, and standardize KVS3_SERVE_STATE_DIR/FILE handling; add round-trip compatibility tests.
- **Verification:** Write rootfs-shaped state (time.time started_at) and call package probe_live with is_listening=False at large monotonic now; observe 0 instead of 10 after 1800s; after unification assert 10.

### R15-F15: Systemd liveness timer and stop script invoke host kvs3 while state lives in container tmpfs

- **Severity:** high
- **Category:** lifecycle
- **Confidence:** medium
- **Claim:** The service mounts /run/kvs3-serve as a container-only tmpfs; kvs3-vllm-live@.service runs /usr/local/bin/kvs3 probe live on the host and vllm-stop.sh runs host kvs3 drain, so neither sees the container's state.json (and host kvs3 may not even be installed).
- **Evidence:** deploy/vllm/kvs3-vllm@.service:15 (--tmpfs /run/kvs3-serve...); deploy/vllm/kvs3-vllm-live@.service:7; deploy/vllm/vllm-stop.sh:9-10; contrast K8s exec probes in deploy/vllm/k8s/statefulset.yaml:56-63
- **Impact:** The watchdog never receives 10 from a hung instance and never kills it; drain silently no-ops or targets a nonexistent host state, so systemd stop skips graceful draining. Tests only assert the literal strings are present.
- **Recommended fix:** Run probes/drain inside the container via `docker exec kvs3-%i kvs3 ...`, or bind-mount a shared state directory; add a test that exercises state visibility across the host/container boundary or stubs docker exec.
- **Verification:** On a host with a running container, check whether /run/kvs3-serve/state.json exists on host (it does not) and whether systemctl start watchdog logs unknown; after fix docker exec sees state and returns 10 for a killed/hung fixture.

### R15-F16: probe_live cache/concurrency logic is not single-flight and races on deep timeout state

- **Severity:** medium
- **Category:** concurrency
- **Confidence:** high
- **Claim:** probe_live reads state/cache outside the lock and writes last_probe_at only after the deep HTTP probe completes, so concurrent callers all launch /health_generate and a success/timeout race can clear or set deep_first_timeout_at inconsistently; /health timeout is not cached at all.
- **Evidence:** python/kvs3/tools/probe.py:145-196 (read at 145, cache check 173-179, probe 180, update 184-195, reread 196), 199-213; design delivery.md:1294-1298 requires locked record of initiation time and 60s reuse; tests/unit/test_r53_tools.py:124-154 is sequential
- **Impact:** With the design's three 10s callers, each cache expiry triggers multiple simultaneous deep forward passes, and a stale timeout or success can be overwritten causing either delayed false death or missed timeout reset.
- **Recommended fix:** Under the state lock, reserve last_probe_at/claim probe ownership before issuing the network probe (other callers within 60s reuse cached result/unknown), and atomically update deep_first_timeout_at/deep_ok; add concurrent-caller tests as EN28-5 specifies.
- **Verification:** Spawn three threads calling probe_live with fake http_get that sleeps and records invocation count; assert only one deep probe per 60s window; test interleaved ok/timeout updates.

### R15-F17: serve.py drain CLI requires --port even though documented callers invoke kvs3 drain with no arguments

- **Severity:** medium
- **Category:** API/CLI
- **Confidence:** high
- **Claim:** serve.main's drain subcommand defines --port as required=True and does not read state.json to discover the port; K8s preStop and vllm-stop.sh call `kvs3 drain` with no args, and design specifies `kvs3 drain` with state file.
- **Evidence:** python/kvs3/tools/serve.py:228-236; deploy/vllm/k8s/statefulset.yaml:60-63; deploy/vllm/vllm-stop.sh:9-10; design delivery.md:1214-1234/1280
- **Impact:** If serve.py's CLI becomes the image entrypoint (as EN-13/EN-28 require), preStop/drain fails with argparse exit 2 and no drain occurs; current rootfs script avoids this only by keeping its own non-waiting drain.
- **Recommended fix:** Make --port optional and derive it from state (with --state-dir), failing clearly only if neither exists; add CLI test invoking drain with no args.
- **Verification:** Call serve.main(['drain']) with a state file containing port 8123 and fake http_get; assert it reads port 8123 and waits; current code raises SystemExit 2.

### R15-F18: Hold compatibility mode is unwired and its validation bypass is unsafe

- **Severity:** medium
- **Category:** security/lifecycle
- **Confidence:** high
- **Claim:** rootfs kvs3 hold never writes /run/kvs3-serve/hold; Dockerfile/entrypoint still default to hold; rootfs kvs3-serve rejects missing KVS3_ENGINE_ID instead of taking the hold compat branch; package prepare_serve's hold branch still uses any nonempty invalid eid unchanged and still locks/sweeps.
- **Evidence:** deploy/docker/rootfs/usr/local/bin/kvs3:108-143 (no marker write); deploy/docker/Dockerfile:98 (CMD hold); deploy/docker/rootfs/usr/local/bin/kvs3-entrypoint:3-4; deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve:127-129; python/kvs3/tools/serve.py:145,150-157; design delivery.md:1302
- **Impact:** Default container still idles in hold instead of serving; legacy hold+serve workflows fail 78; if a marker exists, KVS3_ENGINE_ID='bad id!' or path-like invalid values bypass ENGINE_ID_RE for lock filename construction and cleanup is not skipped as designed.
- **Recommended fix:** Implement hold marker write/read and serve compat branch (warn, random valid eid, skip cleanup/log to KVS3_VLLM_LOG); always validate eid before constructing paths, replacing invalid values rather than keeping them; switch default command to serve and test the hold branch.
- **Verification:** Unit test prepare_serve with hold_marker present and invalid nonempty eid; assert it is rejected or replaced with canonical random id and no sweep; test hold creates marker and default container command is serve.

### R15-F19: describe.py default keyspace asset is not shipped in the image, so python -m kvs3.tools.describe fails there

- **Severity:** medium
- **Category:** compatibility
- **Confidence:** high
- **Claim:** describe.py resolves DEFAULT_KEYSPACE via find_repo_root('ci/keyspace.toml'), but the image installs only the wheel and Dockerfile never copies ci/keyspace.toml/schema, so ROOT falls back to /opt/kvs3 and /opt/kvs3/ci/keyspace.toml does not exist.
- **Evidence:** python/kvs3/tools/describe.py:14-15, 92-100; python/kvs3/_paths.py:14-31; deploy/docker/Dockerfile:44-51 (no ci/keyspace.toml/schema copy); deploy/docker/scripts/build-artifacts.sh:83-105 wheel only
- **Impact:** The self-describing JSON command fails with exit 2 inside the shipped container even though EN-25/EN-13 reference it as the self-description source; consumers cannot inspect config/metrics/events/keyspace there.
- **Recommended fix:** Bundle ci/keyspace.toml as a package resource or copy it to a fixed path in the image, and resolve it from package data when KVS3_REPO_ROOT/repo checkout is unavailable; add an image-level import/describe test.
- **Verification:** From a directory with no ci/keyspace.toml and wheel installed under /opt/kvs3/site, run python -m kvs3.tools.describe; current code returns 2; after packaging fix returns 0 JSON.

### R15-F20: EN-13/EN-22/EN-25 CLI integration is incomplete: no cli.py/doctor.py/console script and rootfs command table omits logs/describe/issue_token

- **Severity:** medium
- **Category:** implementation-gap
- **Confidence:** high
- **Claim:** pyproject has no [project.scripts] kvs3 entrypoint and python/kvs3/tools/cli.py and doctor.py do not exist; rootfs kvs3 USAGE/dispatch has no logs/describe/issue_token commands and doctor falls back to scripts/kvs3_doctor.py. Design requires cli.py dispatch and rootfs command-table delegation.
- **Evidence:** pyproject.toml:5-18 (no [project.scripts]); python/kvs3/tools listing lacks cli.py/doctor.py; deploy/docker/rootfs/usr/local/bin/kvs3:17-32, 218-247; design verification.md:1294, 1340 and delivery.md:796, 1308; docs/ops-runbook.md:22 acknowledges doctor CLI migration pending
- **Impact:** `kvs3 logs`, `kvs3 describe`, `kvs3 issue_token` are unavailable as documented in the image (unknown command exit 2), and `kvs3 doctor` on a wheel install without the image script returns 'not available'. The handoff's claim of all P1-P3 Python tooling implemented is not met for CLI wiring.
- **Recommended fix:** Add kvs3.tools.cli delayed-dispatch table and doctor module, register [project.scripts], update rootfs kvs3/entrypoint to delegate logs/describe/issue_token/doctor, and add contract tests that invoke each command in a wheel-installed environment.
- **Verification:** In a wheel-only venv run `kvs3 doctor --help`, `kvs3 logs --help`, `kvs3 describe --help`; current code fails/absent; after fix all return 0 and dispatch.

### R15-F21: Doctor/test suite is false-green for RealContext and image/rootfs behavior

- **Severity:** medium
- **Category:** test-quality
- **Confidence:** high
- **Claim:** test_doctor.py exercises only synthetic SimpleNamespace contexts (preloading every check input), never RealContext/_s3_sign/_parse_permits/_collect_host/main; test_en28_supervision asserts literal strings and tests old rootfs scripts while manually injecting tier_ready; test_r53_tools uses fake http_get and never asserts config injection or concurrent probes.
- **Evidence:** tests/contract/test_doctor.py:18-53 (base_ctx all fields; clean accepts SKIP), 56-77, 95-99; tests/contract/test_en28_supervision.py:17-49 (substring assertions), 71-85 (manual tier_ready); tests/unit/test_r53_tools.py:45-61 (no --kv-transfer-config/engine_id assertion), 64-161 (fake http_get, sequential), 167-183
- **Impact:** All the doctor false FAIL/SKIP bugs, missing engine_id injection, rootfs probe/drain mismatch and image asset failures pass CI unnoticed.
- **Recommended fix:** Add contract tests using a local fake S3/kvcat HTTP server for RealContext (signature path, conditional key ordering, readyz, permits, host madvise), assert no unintended SKIPs on a complete context, assert argv includes injected --kv-transfer-config/engine_id, and test probe concurrency/startup/timeout and drain waiting against the actual CLI entrypoints.
- **Verification:** Run proposed tests against current code; each should fail on the specific bugs above; after fixes all pass.

### R15-F22: describe.py returns 2 for bad keyspace config despite advertising bad_config=78

- **Severity:** low
- **Category:** CLI exit codes
- **Confidence:** medium
- **Claim:** describe.main catches OSError/ValueError/TOMLDecodeError and returns 2, while its own EXIT_CODES map says bad_config=78 and delivery's exit-code table uses 78 for config parse failures; test_r53_tools encodes the 2 return.
- **Evidence:** python/kvs3/tools/describe.py:17-24, 91-100; dev-docs/review_r5/design/delivery.md:42-50; tests/unit/test_r53_tools.py:182-183
- **Impact:** Scripts/operators treating exit 2 as usage error and 78 as config error misclassify bad keyspace TOML/missing file; EXIT_CODES also omits delivery's 3/4 codes.
- **Recommended fix:** Return EXIT_CODES['bad_config'] (78) for keyspace parse/OSError and align EXIT_CODES with delivery table (or document intentional difference); update test accordingly.
- **Verification:** Call describe.main(['--keyspace','/nonexistent']) and invalid TOML; assert 78 after fix.

### R15-F23: logs.py main return expression is dead code and always returns 0

- **Severity:** low
- **Category:** CLI exit codes
- **Confidence:** medium
- **Claim:** logs.main ends with `return 0 if count or (args.req is None and args.event is None) else 0`, so the conditional has identical branches and no-match invocations always exit 0.
- **Evidence:** python/kvs3/tools/logs.py:47-55; tests/unit/test_r53_tools.py:244-257 tests only a matching filter
- **Impact:** If the CLI was intended to signal no matches (grep-like), that contract is broken and untested; dead condition suggests unfinished behavior.
- **Recommended fix:** Define and document exit codes (e.g. 0 matches, 1 no matches or always 0) and implement/test both matching and non-matching cases.
- **Verification:** Call logs.main(['--event','does_not_exist'], stdin=StringIO(...)) and observe 0; assert intended code.

### R15-F24: Kubernetes exec probes do not set timeoutSeconds for probes that can block for seconds

- **Severity:** medium
- **Category:** compatibility/deployment
- **Confidence:** medium
- **Claim:** StatefulSet probes omit timeoutSeconds (kubelet default 1s), while rootfs probe _health uses a 3s HTTP timeout and package probe_ready can take 2s + 20s deep probe; a slow /health or first deep probe causes kubelet to kill the probe and count failure.
- **Evidence:** deploy/vllm/k8s/statefulset.yaml:46-59 (no timeoutSeconds); deploy/docker/rootfs/usr/local/bin/kvs3:158-163 (3s urlopen); python/kvs3/tools/probe.py:229-249 (health 2s, deep probe deep_timeout_s+1=21s)
- **Impact:** Readiness may never become Ready if first /health_generate takes >1s, and liveness/startup probes can fail healthy instances during slow responses or 20s deep probes.
- **Recommended fix:** Set timeoutSeconds above the probe worst case (e.g. readiness 25s, liveness/startup 25s) or make probe commands respect shorter budgets; add manifest validation test.
- **Verification:** Apply manifest in a cluster or inspect kubelet probe defaults; simulate /health sleeping 2s and observe exec timeout failure with default timeoutSeconds=1.

### R15-F25: serve.prepare_serve edge cases: O_NOFOLLOW ELOOP uncaught and --dry-run deletes stale shm/writes state

- **Severity:** low
- **Category:** resource/lifecycle
- **Confidence:** high
- **Claim:** acquire_engine_lock uses O_NOFOLLOW but prepare_serve only catches BlockingIOError/Busy/PermissionError, so an existing symlink at /dev/shm/kvs3-<eid>.lock raises ELOOP OSError and crashes serve with exit 1; --dry-run still runs prepare_serve, acquiring the lock, sweeping/deleting stale shm files, and writing state before printing argv.
- **Evidence:** python/kvs3/tools/serve.py:75-83 (O_NOFOLLOW), 155-166 (except set), 241-250 (dry-run after prepare_serve); rootfs kvs3-serve:131-138 also only catches BlockingIOError/PermissionError
- **Impact:** A stale/attacker-created symlink in world-writable /dev/shm turns serve into an uncaught exit-1 restart loop (Restart=always only exempts 78); an operator dry-run unexpectedly deletes shared memory files and mutates serve state.
- **Recommended fix:** Catch OSError/ELOOP around lock open and return 78/75 with a clear message; in dry-run, validate/prepare argv without sweeping files or writing state (or document dry-run side effects and avoid lock mutation).
- **Verification:** Create a symlink /dev/shm/kvs3-e.lock -> /tmp/x and run prepare_serve with eid=e; observe traceback exit1. Run serve --dry-run with a stale file and observe it is deleted; fix should keep it.

## Rejected / uncertain
- issue_token.py was inspected but no clear requirement violation was confirmed: it uses keys[0] (current key, correct per identity.py/AV-12), prints <instance> <token> matching TokenFile format, and lacks CLI tests. Potential low-severity issues (no canonicalization/validation of --instance, exit 1 rather than 78 on unreadable key file, background SecretFile thread never stopped) were not elevated without an explicit contract.
- describe.py omits family.ctor from output keyspace families and duplicates keyspace under key_layout; the design lists self-description contents but does not explicitly require ctor, so this is at most a minor completeness gap.
- Doctor conditional_write expectation missing_if_match=404 and first=200/second=412 may not match RustFS 1.0.7 conditional semantics, which design/delivery mark as unmeasured external evidence; only the same-key collision and signature-path defects are reported as implementation bugs.
- Doctor check_nic selects the default-route interface rather than the interface routed to --endpoint and does not collect queue count/NUMA; exact failure mode depends on host routing and was not raised as a separate finding beyond the unpopulated RealContext/NUMA gap.
- Python 3.12/3.14 compatibility: inspected tomllib/typing/dataclass/ctypes usage; test_doctor.py already registers the module in sys.modules for Python 3.14 dataclass annotation resolution. No concrete 3.12/3.14 runtime incompatibility was confirmed in the focused files; the madvise failure is platform/alignment logic, not a Python-version issue.
- probe_live skips process-existence checks when state lacks an int pid and never enforces the process exists when pid is 0/missing; state writers normally include pid, so left unraised as a minor robustness gap.
- Rootfs kvs3 _cmd_check still reads /run/kvs3/vllm.port and a log file despite journald-only logging; outside the focused serve/probe/drain review, left as part of the broader rootfs-migration gap.
