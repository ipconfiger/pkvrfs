"""Deploy template contracts (R2-10..15/24/26, I-7/I-8/I-9, SE-1/SE-5)."""
from __future__ import annotations

import json
import os
import re
import stat
import subprocess
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEPLOY = ROOT / "deploy"


def test_kvcat_toml_auth_and_unknown_safe_template():
    text = (DEPLOY / "kvcat" / "kvcat.toml").read_text(encoding="utf-8")
    data = tomllib.loads(text)
    assert data["insecure"] is False
    assert data["auth_token_file"] and data["admin_token_file"]
    assert data["auth_token_file"] != data["admin_token_file"]
    assert data["listen"].startswith("127.0.0.1:")
    assert data["s3_bucket"] and data["kvcat_meta_bucket"]
    # CS-02: v1 interim retention defaults are explicit in the template.
    assert data["temp_ttl_s"] == 3600
    assert data["temp_grace_s"] == 60
    assert "temp_ttl_s = max(60, min(3600" in text
    assert "516000" in text


def test_kvcat_service_restart_and_ordering():
    svc = (DEPLOY / "kvcat" / "kvcat.service").read_text(encoding="utf-8")
    assert "RestartSec=1" in svc
    assert "StartLimitIntervalSec=0" in svc


def test_c221_bucket_init_fails_on_non_json_200_unless_compat(tmp_path):
    bindir = tmp_path / "bin"
    bindir.mkdir()
    log = tmp_path / "curl.log"
    _write_fake_tool(bindir / "curl", '''#!/usr/bin/env python3
import sys
from pathlib import Path
from urllib.parse import urlparse
argv = sys.argv[1:]
if "--version" in argv:
    print("curl 8.10.0"); sys.exit(0)
out = None; write_out = None; method = "GET"; url = ""
i = 0
while i < len(argv):
    a = argv[i]
    if a == "-o": out = argv[i+1]; i += 2
    elif a == "-w": write_out = argv[i+1]; i += 2
    elif a == "-X": method = argv[i+1]; i += 2
    elif a in ("-H", "--aws-sigv4", "-K", "--data-binary"): i += 2
    elif a.startswith("-"): i += 1
    else: url = a; i += 1
sys.stdin.read()
path = urlparse(url).path
with open("__LOG__", "a", encoding="utf-8") as fh:
    fh.write(f"{method} {path}\\n")
status = 403
body = "{}"
if path == "/":
    status = 403
elif path.startswith("/rustfs/admin/v3/bucket-durability/"):
    status = 200
    body = "<html>proxy error page</html>"
else:
    status = 200
if out and out != "/dev/null":
    Path(out).write_text(body, encoding="utf-8")
if write_out is not None:
    sys.stdout.write(str(status))
else:
    sys.stdout.write(body)
'''.replace("__LOG__", str(log)))
    _write_fake_tool(bindir / "aws", "#!/bin/sh\nexit 0\n")
    script = str(DEPLOY / "rustfs" / "bucket-init.sh")
    env = {
        **os.environ,
        "PATH": f"{bindir}{os.pathsep}{os.environ['PATH']}",
        "RUSTFS_ENDPOINT": "http://fake-rustfs:9000",
        "RUSTFS_ADMIN_AK": "admin-ak-12345",
        "RUSTFS_ADMIN_SK": "admin-secret-0123456789abcdef0123456789",
        "KVS3_BUCKETS": "kv-tier1",
        "KVS3_CHECK_CREDENTIALS": str(DEPLOY / "rustfs" / "check-credentials.sh"),
    }
    env.pop("KVS3_RUSTFS_COMPAT_1_0", None)
    res = subprocess.run(["bash", script], env=env, capture_output=True, text=True)
    assert res.returncode != 0
    assert "non-JSON" in res.stderr and "KVS3_RUSTFS_COMPAT_1_0" in res.stderr
    log_text = log.read_text(encoding="utf-8")
    assert "GET /rustfs/admin/v3/bucket-durability/kv-tier1" in log_text
    assert "PUT /rustfs/admin/v3/bucket-durability" not in log_text
    # Explicit 1.0.7 compat flag skips admin durability/etag calls and succeeds.
    log.write_text("", encoding="utf-8")
    res = subprocess.run(["bash", script], env={**env, "KVS3_RUSTFS_COMPAT_1_0": "1"},
                         capture_output=True, text=True)
    assert res.returncode == 0, res.stderr
    assert "WARN" in res.stderr
    assert "/rustfs/admin/" not in log.read_text(encoding="utf-8")


def test_c218_migrate_owner_restart_failure_and_budget_abort(tmp_path):
    calls = tmp_path / "calls.log"
    bindir = tmp_path / "bin"
    bindir.mkdir()
    _write_fake_tool(bindir / "systemctl", """#!/usr/bin/env bash
printf '%s\\n' "$*" >> "$FAKE_SYSTEMCTL_LOG"
case "$1" in
  stop) exit 0 ;;
  start) exit "${FAKE_SYSTEMCTL_START_RC:-0}" ;;
esac
exit 0
""")
    _write_fake_tool(bindir / "chown", """#!/usr/bin/env bash
printf 'chown %s\\n' "$*" >> "$FAKE_SYSTEMCTL_LOG"
exit 0
""")
    disk = tmp_path / "disk0"
    disk.mkdir()
    script = str(DEPLOY / "rustfs" / "migrate-owner.sh")
    base_env = {
        **os.environ,
        "PATH": f"{bindir}{os.pathsep}{os.environ['PATH']}",
        "FAKE_SYSTEMCTL_LOG": str(calls),
    }
    user = subprocess.check_output(["id", "-un"], text=True).strip()
    # Restart failure is fatal and must not print success.
    res = subprocess.run(
        ["bash", script, "--user", user, "--disks", str(disk), "--max-seconds", "9999"],
        env={**base_env, "FAKE_SYSTEMCTL_START_RC": "1"},
        capture_output=True, text=True)
    assert res.returncode != 0
    out = res.stdout + res.stderr
    assert "done" not in res.stdout
    assert "failed to start rustfs.service" in out and "journalctl" in out
    log = calls.read_text(encoding="utf-8").splitlines()
    assert any(ln.startswith("stop rustfs.service") for ln in log)
    assert any(ln.startswith("start rustfs.service") for ln in log)
    # Exceeding the budget attempts to restart rustfs before exiting 1.
    calls.write_text("", encoding="utf-8")
    res = subprocess.run(
        ["bash", script, "--user", user, "--disks", str(disk), "--max-seconds", "-1"],
        env={**base_env, "FAKE_SYSTEMCTL_START_RC": "0"},
        capture_output=True, text=True)
    assert res.returncode == 1
    assert "exceeds maintenance window" in res.stderr
    log = calls.read_text(encoding="utf-8").splitlines()
    assert any(ln.startswith("start rustfs.service") for ln in log)
    assert "done" not in res.stdout + res.stderr


def test_bucket_init_uses_json_bodies_and_readback():
    sh = (DEPLOY / "rustfs" / "bucket-init.sh").read_text(encoding="utf-8")
    assert "--data-binary" in sh
    assert "content-type: application/json" in sh
    assert "bucket-durability" in sh and "bucket-etag" in sh
    assert "|| true" not in sh


def test_c163_c263_templates_explicit_durability_and_features():
    from kvs3.config import TierConfig  # noqa: PLC0415

    expected_tier_features = {
        "segment_v1_unsafe": False,
        "rdma_unsafe": False,
        "fenced_unversioned_unsafe": False,
        "read_exec": "v1",
        "read_stop": False,
        "admission_bw": "v1",
        "endpoint_health": "observe",
        "get_retries": 0,
        "tentative_wait_ms": 300,
        "rcv_lowat": False,
        "prefault": False,
        "cpu_auto_numa": False,
        "write_partial_grant": False,
        "hot_ready": False,
        "control_tls": "off",
        "seg2_read": False,
        "seg2_write": False,
        "rdma": "off",
        "mac_v2": "off",
    }
    all_durable = {"auto": "durable", "session": "durable", "shared": "durable"}
    checked = 0
    for path in sorted((DEPLOY / "vllm").glob("*.json")):
        doc = json.loads(path.read_text(encoding="utf-8"))
        for tier in doc["kv_connector_extra_config"]["secondary_tiers"]:
            if tier.get("type") != "RustFSKVTier":
                continue
            checked += 1
            assert tier["write_policy"]["durability_by_class"] == all_durable, path.name
            assert tier.get("features") == expected_tier_features, path.name
            assert "prefetch_unsafe" not in tier.get("features", {}), path.name
            normalized = json.loads(json.dumps(tier))
            normalized["namespace"]["model_fp"] = "9f8e7d6c5b4a3210"
            cfg = TierConfig.parse(normalized, require_credentials_file=False,
                                   check_credentials_file=False)
            assert cfg.write_policy.durability_by_class == all_durable
            for name, value in expected_tier_features.items():
                assert getattr(cfg.features, name) == value, (path.name, name)
    assert checked == 5, checked
    # C159: removed prefetch_unsafe is no longer a feature; legacy input only
    # yields an unknown-feature note, and nonzero prefetch_window is rejected.
    from kvs3.features import parse_features
    from kvs3.config import ConfigError
    notes = []
    parsed = parse_features({"prefetch_unsafe": True}, notes)
    assert any(n.kind == "unknown" and n.path == "features.prefetch_unsafe" for n in notes)
    assert "prefetch_unsafe" not in parsed.as_dict()
    assert "prefetch_unsafe" not in json.dumps(expected_tier_features)
    bad = json.loads((DEPLOY / "vllm" / "llama31-8b.json").read_text(encoding="utf-8"))
    tier = bad["kv_connector_extra_config"]["secondary_tiers"][0]
    tier["namespace"]["model_fp"] = "9f8e7d6c5b4a3210"
    tier.setdefault("read_policy", {})["prefetch_window"] = 1
    try:
        TierConfig.parse(tier, require_credentials_file=False, check_credentials_file=False)
        raise AssertionError("prefetch_window > 0 must be rejected")
    except ConfigError as exc:
        assert "prefetch" in str(exc).lower()
    # Non-kvs3 obj baseline is not forced into the kvs3 tier schema.
    obj = json.loads((DEPLOY / "vllm" / "obj-baseline.json").read_text(encoding="utf-8"))
    assert obj["kv_connector_extra_config"]["secondary_tiers"][0]["type"] == "obj"

    kvcat = tomllib.loads((DEPLOY / "kvcat" / "kvcat.toml").read_text(encoding="utf-8"))
    feats = kvcat.get("features")
    assert isinstance(feats, dict) and feats
    # §3.6 defaults at R5.0, with lease introduced as warn (not off).
    assert feats["lease"] == "warn"
    expected_kvcat = {
        "segment_v1_unsafe": False,
        "legacy_epoch_import": False,
        "snapshot_mode": "exact",
        "filter_bf16": False,
        "state_format": "v1",
        "delete_mode": "legacy",
        "strict_parse": False,
        "strict_ns": False,
        "instance_tokens": "off",
        "ha": False,
        "control_tls": "off",
        "read_focus": "off",
    }
    for k, v in expected_kvcat.items():
        assert feats[k] == v, k


def test_dockerfile_default_command_is_serve_not_hold():
    text = (DEPLOY / "docker" / "Dockerfile").read_text(encoding="utf-8")
    assert 'CMD ["serve"]' in text
    assert 'CMD ["hold"]' not in text
    # C217: EN-28 probe-live HEALTHCHECK (non-zero other than probe 10 matches
    # kubelet/systemd liveness semantics: any non-zero except 10? No: sh wrapper
    # treats anything other than 10 as healthy; see EN-28 design table).
    assert "HEALTHCHECK" in text
    assert "kvs3 probe live; [ $? -ne 10 ]" in text
    assert 'ENTRYPOINT ["/usr/local/bin/kvs3-entrypoint"]' in text
    # The entrypoint defaults to serve with no args and keeps hold explicit.
    entry = (DEPLOY / "docker" / "rootfs" / "usr" / "local" / "bin" / "kvs3-entrypoint").read_text(encoding="utf-8")
    assert 'set -- serve' in entry
    assert "hold" in entry


def test_vllm_templates_new_config_and_backpressure_watermarks():
    files = sorted((DEPLOY / "vllm").glob("*.json"))
    assert files
    found = 0
    for p in files:
        cfg = json.loads(p.read_text(encoding="utf-8"))
        assert cfg["kv_connector"] == "OffloadingConnector"
        assert cfg["kv_load_failure_policy"] == "recompute"
        tiers = cfg["kv_connector_extra_config"]["secondary_tiers"]
        kvs3 = [t for t in tiers if t.get("type") == "RustFSKVTier"]
        if not kvs3:
            continue
        found += 1
        for tier in kvs3:
            bp = tier["backpressure"]
            assert bp["high_water_s"] == 0.05
            assert bp["low_water_s"] == 0.025
            assert "failure_threshold" not in bp
            assert "failure_threshold" not in p.read_text(encoding="utf-8")
            assert tier["read_policy"]["gamma"] == 0.85
            assert tier["namespace"]["model_fp"] == "REPLACE_WITH_KVS3_FINGERPRINT"
            assert "catalog_token_file" in tier
            assert "catalog_meta_bucket" in tier
            assert "https://" not in " ".join(tier.get("endpoints", []))
            assert tier["catalog_url"].startswith("http://")
            assert "allow_unclaimed_writes" not in tier["write_policy"] or isinstance(
                tier["write_policy"]["allow_unclaimed_writes"], bool)
    assert found >= 1


def test_iam_templates_no_prefix_condition_and_epoch_access():
    for name in ("instance-policy.json", "kvcat-policy.json"):
        text = (DEPLOY / "iam" / name).read_text(encoding="utf-8")
        policy = json.loads(text)
        assert "s3:prefix" not in text
        for stmt in policy["Statement"]:
            assert "Condition" not in stmt or "s3:prefix" not in json.dumps(stmt["Condition"])
    kvcat = json.loads((DEPLOY / "iam" / "kvcat-policy.json").read_text(encoding="utf-8"))
    resources = [r for s in kvcat["Statement"] for r in (s["Resource"] if isinstance(s["Resource"], list) else [s["Resource"]])]
    assert any("_epoch/" in r for r in resources)
    assert any("kvcat-meta" in r for r in resources)


def test_tier1_script_secure_tokens_shape():
    text = (ROOT / "tests" / "env" / "tier1.sh").read_text(encoding="utf-8")
    assert "insecure = true" in text or ("auth_token_file" in text and "admin_token_file" in text)


def test_rustfs_credentials_file_only_and_unit_hardening():
    env = (DEPLOY / "rustfs" / "rustfs.env").read_text(encoding="utf-8")
    assert "RUSTFS_ACCESS_KEY_FILE=/run/credentials/rustfs.service/rustfs-access-key" in env
    assert "RUSTFS_SECRET_KEY_FILE=/run/credentials/rustfs.service/rustfs-secret-key" in env
    assert "RUSTFS_ADDRESS=10.10.0.10:9000" in env
    assert "RUSTFS_CONSOLE_ENABLE=false" in env
    for line in env.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        assert not stripped.startswith((
            "RUSTFS_ACCESS_KEY=", "RUSTFS_SECRET_KEY=",
            "RUSTFS_ROOT_USER=", "RUSTFS_ROOT_PASSWORD=",
        )), f"plaintext RustFS credential variable in template: {stripped}"

    svc = (DEPLOY / "rustfs" / "rustfs.service").read_text(encoding="utf-8")
    assert "LoadCredential=rustfs-access-key:/etc/rustfs/credentials/access-key" in svc
    assert "LoadCredential=rustfs-secret-key:/etc/rustfs/credentials/secret-key" in svc
    assert (
        "ExecStartPre=+/usr/local/lib/kvs3/check-credentials.sh files "
        "/etc/rustfs/credentials/access-key /etc/rustfs/credentials/secret-key"
    ) in svc

    check = (DEPLOY / "rustfs" / "check-credentials.sh").read_text(encoding="utf-8")
    assert "exit 78" in check
    assert "files)" in check and "probe)" in check
    assert "RUSTFS_ACCESS_KEY" in check and "RUSTFS_SECRET_KEY" in check
    assert "rustfsadmin" in check and "minioadmin" in check
    assert "--aws-sigv4 aws:amz:us-east-1:s3" in check
    assert "-K -" in check or "--user" not in check


def test_bucket_init_and_iam_init_keep_secrets_off_command_lines():
    bucket = (DEPLOY / "rustfs" / "bucket-init.sh").read_text(encoding="utf-8")
    assert "--user" not in bucket
    assert "S3_ENV" not in bucket
    assert "env -u AWS_SESSION_TOKEN" not in bucket
    assert "-K -" in bucket
    assert "check-credentials.sh" in bucket and " probe " in bucket
    assert "AWS_ACCESS_KEY_ID=\"$ADMIN_AK\"" in bucket

    iam = (DEPLOY / "rustfs" / "iam-init.sh").read_text(encoding="utf-8")
    for path in (
        "/rustfs/admin/v3/add-canned-policy?name=",
        "/rustfs/admin/v3/add-user?accessKey=",
        "/rustfs/admin/v3/set-user-or-group-policy?policyName=",
    ):
        assert path in iam
    assert '"status":"enabled"' in iam
    assert "--rotate" in iam and "--migrate-epoch" in iam and "--policy-dir" in iam
    assert "-K -" in iam and "--user" not in iam
    assert "chmod 0600" in iam
    assert "exit 78" in iam
    assert "print_manual_steps" in iam


def test_iam_archive_and_restricted_policy_shape():
    for name in ("instance-policy-7cf9893e36.json", "kvcat-policy-7cf9893e36.json"):
        assert (DEPLOY / "iam" / "archive" / name).is_file()
    inst = (DEPLOY / "iam" / "instance-policy.json").read_text(encoding="utf-8")
    kvcat = (DEPLOY / "iam" / "kvcat-policy.json").read_text(encoding="utf-8")
    for text in (inst, kvcat):
        assert "seg2/" not in text
        assert "????????????????" not in text
    # C028: instance has opt-in seg/* Put/Delete; kvcat has no seg/* grant.
    assert "kv-*/seg/*" in inst and "s3:DeleteObject" in inst
    assert "kv-*/seg/*" not in kvcat
    # Instance must not read _epoch directly; kvcat has explicit Deny for LEASE/RULES.
    assert "_epoch/" not in inst
    assert '"Effect": "Deny"' in kvcat
    assert "LEASE" in kvcat and "RULES" in kvcat


def test_version_single_source_and_build_id_wiring():
    cargo = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    version = cargo["workspace"]["package"]["version"]
    pyproject = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    assert pyproject["project"]["dynamic"] == ["version"]
    assert "version" not in pyproject["project"]

    # Code, scripts, image definition and deployment docs must not hard-code the version.
    literal_files = [
        ROOT / "pyproject.toml",
        ROOT / "python" / "kvs3" / "__init__.py",
        DEPLOY / "docker" / "Dockerfile",
        DEPLOY / "docker" / "build-image.sh",
        DEPLOY / "docker" / "README.md",
        ROOT / "README.md",
        ROOT / "docs" / "install-deploy.md",
    ]
    for path in literal_files:
        text = path.read_text(encoding="utf-8")
        assert version not in text, f"version literal {version} found in {path}"
    for rel in ("README.md", "deploy/docker/README.md", "docs/install-deploy.md"):
        assert "<版本>" in (ROOT / rel).read_text(encoding="utf-8")

    init_py = (ROOT / "python" / "kvs3" / "__init__.py").read_text(encoding="utf-8")
    assert "importlib.metadata" in init_py and "_native" in init_py and "0+unknown" in init_py

    build_id = (ROOT / "crates" / "build-support" / "build_id.rs").read_text(encoding="utf-8")
    assert "rerun-if-env-changed=KVS3_BUILD_ID" in build_id
    assert "KVS3_BUILD_ID=" in build_id
    for crate in ("kvs3-engine", "kvs3-kvcat", "kvs3-mocks3"):
        br = (ROOT / "crates" / crate / "build.rs").read_text(encoding="utf-8")
        assert 'include!("../build-support/build_id.rs")' in br and "emit();" in br

    builder = (DEPLOY / "docker" / "build-image.sh").read_text(encoding="utf-8")
    assert "status --porcelain" in builder
    assert "KVS3_BUILD_ID" in builder
    assert 'org.opencontainers.image.revision' in builder
    assert 'ai.vllm.build.commit' in builder
    assert "--build-id" in builder

    dockerfile = (DEPLOY / "docker" / "Dockerfile").read_text(encoding="utf-8")
    assert "ARG KVS3_BUILD_ID" in dockerfile
    assert "org.opencontainers.image.revision" in dockerfile
    assert "org.opencontainers.image.source" in dockerfile
    assert "ai.vllm.build.commit" in dockerfile
    assert "--build-id" in dockerfile
    wheel = (DEPLOY / "docker" / "scripts" / "verify_wheel.py").read_text(encoding="utf-8")
    assert "--build-id" in wheel

    harness = (ROOT / "tests" / "support" / "harness.py").read_text(encoding="utf-8")
    assert "--short" not in harness
    assert '"rev-parse", "HEAD"' in harness


def test_vllm_watchdog_and_stop_run_inside_container_not_host():
    live = (DEPLOY / "vllm" / "kvs3-vllm-live@.service").read_text(encoding="utf-8")
    assert "docker exec --user 2000:0 kvs3-%i kvs3 probe live" in live
    assert 'if [ "$rc" -eq 10 ]' in live
    assert "docker kill kvs3-%i" in live
    stop = (DEPLOY / "vllm" / "vllm-stop.sh").read_text(encoding="utf-8")
    assert "docker inspect" in stop
    assert 'docker exec --user 2000:0 "$container" cat /run/kvs3-serve/state.json' in stop
    assert 'docker exec --user 2000:0 "$container" kvs3 drain --port "$port" --timeout 60' in stop
    assert "command -v kvs3" not in stop
    assert "kvs3 drain >" not in stop
    sts = (DEPLOY / "vllm" / "k8s" / "statefulset.yaml").read_text(encoding="utf-8")
    assert '["kvs3", "drain", "--port", "8000", "--timeout", "60"]' in sts
    assert (DEPLOY / "vllm" / "vllm-stop.sh").stat().st_mode & stat.S_IXUSR


def _write_fake_tool(path: Path, body: str) -> Path:
    path.write_text(body, encoding="utf-8")
    path.chmod(0o755)
    return path


def test_vllm_stop_script_drains_via_docker_exec_with_container_port(tmp_path):
    log = tmp_path / "docker.log"
    body = """#!/usr/bin/env bash
printf '%s\n' "$*" >> "__LOG__"
case "$1" in
  inspect) exit 0 ;;
  exec)
    case "$*" in
      *"cat /run/kvs3-serve/state.json"*) printf '%s\n' '{"pid":1,"port":8123,"draining":false}'; exit 0 ;;
      *"kvs3 drain"*) exit 0 ;;
      *) exit 1 ;;
    esac ;;
  stop) exit 0 ;;
esac
exit 1
""".replace("__LOG__", str(log))
    fake = _write_fake_tool(tmp_path / "docker", body)
    env = {**os.environ, "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}"}
    res = subprocess.run(["bash", str(DEPLOY / "vllm" / "vllm-stop.sh"), "A"],
                         capture_output=True, text=True, env=env)
    assert res.returncode == 0, res.stderr
    calls = log.read_text(encoding="utf-8").splitlines()
    assert calls[0] == "inspect kvs3-A"
    assert "exec --user 2000:0 kvs3-A cat /run/kvs3-serve/state.json" in calls
    assert "exec --user 2000:0 kvs3-A kvs3 drain --port 8123 --timeout 60" in calls
    assert calls[-1] == "stop -t 170 kvs3-A"
    # Missing container exits 0 and never calls drain/stop.
    log.write_text("", encoding="utf-8")
    fake.write_text("#!/usr/bin/env bash\nprintf '%s\\n' \"$*\" >> \"" + str(log) + "\"\nexit 1\n",
                    encoding="utf-8")
    fake.chmod(0o755)
    res = subprocess.run(["bash", str(DEPLOY / "vllm" / "vllm-stop.sh"), "A"],
                         capture_output=True, text=True, env=env)
    assert res.returncode == 0
    assert log.read_text(encoding="utf-8").splitlines() == ["inspect kvs3-A"]


def test_vllm_live_unit_kills_only_on_explicit_10_not_timeout(tmp_path):
    unit = (DEPLOY / "vllm" / "kvs3-vllm-live@.service").read_text(encoding="utf-8")
    line = next(ln for ln in unit.splitlines() if ln.startswith("ExecStart="))
    cmd = line[len("ExecStart="):]
    log = tmp_path / "live.log"
    body = """#!/usr/bin/env bash
printf '%s\n' "$*" >> "__LOG__"
case "$1" in
  exec) exit "${FAKE_PROBE_RC:-0}" ;;
  kill) exit 0 ;;
esac
exit 1
""".replace("__LOG__", str(log))
    fake = _write_fake_tool(tmp_path / "docker", body)
    cmd = cmd.replace("/usr/bin/docker", str(fake))
    for rc, expect_kill in ((3, False), (124, False), (0, False), (10, True)):
        log.write_text("", encoding="utf-8")
        env = {**os.environ, "FAKE_PROBE_RC": str(rc)}
        res = subprocess.run(["/bin/sh", "-c", cmd], capture_output=True, text=True, env=env)
        assert res.returncode == 0, res.stderr
        calls = log.read_text(encoding="utf-8").splitlines()
        assert any("exec --user 2000:0 kvs3-%i kvs3 probe live" in c for c in calls), calls
        kills = [c for c in calls if c.startswith("kill ")]
        assert bool(kills) is expect_kill, (rc, calls)


_FAKE_CURL = """#!/usr/bin/env python3
import json
import os
import re
import sys
from pathlib import Path
from urllib.parse import parse_qs, urlparse

argv = sys.argv[1:]
if "--version" in argv:
    print("curl 8.10.0")
    sys.exit(0)
method = "GET"
out = None
write_out = None
data_file = None
url = None
i = 0
while i < len(argv):
    a = argv[i]
    if a == "-X":
        method = argv[i + 1]; i += 2
    elif a == "-o":
        out = argv[i + 1]; i += 2
    elif a == "-w":
        write_out = argv[i + 1]; i += 2
    elif a == "--data-binary":
        data_file = argv[i + 1]; i += 2
    elif a in ("-H", "--aws-sigv4", "-K"):
        i += 2
    elif a.startswith("-"):
        i += 1
    else:
        url = a; i += 1
stdin = sys.stdin.read()
m = re.search(r'user\\s*=\\s*"([^:]+):([^"]*)"', stdin)
ak, sk = (m.group(1), m.group(2)) if m else ("", "")
body_text = ""
if data_file:
    p = data_file[1:] if data_file.startswith("@") else data_file
    try:
        body_text = Path(p).read_text(encoding="utf-8")
    except OSError:
        body_text = ""
state_dir = Path(os.environ["FAKE_RUSTFS_STATE"])
state_dir.mkdir(parents=True, exist_ok=True)
state_path = state_dir / "state.json"
state = json.loads(state_path.read_text(encoding="utf-8")) if state_path.exists() else {"users": {}}
state.setdefault("users", {})
with (state_dir / "calls.jsonl").open("a", encoding="utf-8") as fh:
    fh.write(json.dumps({"method": method, "url": url, "ak": ak, "sk": sk, "body": body_text}) + "\\n")
u = urlparse(url or "")
path = u.path
qs = parse_qs(u.query)
status = 404
resp = ""
if path == "/rustfs/admin/v3/add-canned-policy":
    status = 200
elif path == "/rustfs/admin/v3/add-user":
    user = qs.get("accessKey", [""])[0]
    try:
        body = json.loads(body_text or "{}")
    except json.JSONDecodeError:
        body = {}
    if user and body.get("secretKey"):
        old = state["users"].get(user, {})
        state["users"][user] = {"sk": body["secretKey"], "status": body.get("status", "enabled"),
                                "policy": old.get("policy")}
        state_path.write_text(json.dumps(state, indent=2), encoding="utf-8")
        status = 200
    else:
        status = 400
elif path == "/rustfs/admin/v3/set-user-or-group-policy":
    user = qs.get("userOrGroup", [""])[0]
    policy = qs.get("policyName", [""])[0]
    if user in state["users"]:
        state["users"][user]["policy"] = policy
        state_path.write_text(json.dumps(state, indent=2), encoding="utf-8")
        status = 200
    else:
        status = 404
elif path == "/rustfs/admin/v3/user-info":
    user = qs.get("accessKey", [""])[0]
    if user in state["users"]:
        status = 200
        resp = json.dumps({"accessKey": user, "status": state["users"][user]["status"]})
    else:
        status = 404
        resp = "{}"
elif path == "/rustfs/admin/v3/set-user-status":
    user = qs.get("accessKey", [""])[0]
    new_status = qs.get("status", [""])[0]
    if user in state["users"] and new_status in ("enabled", "disabled"):
        state["users"][user]["status"] = new_status
        state_path.write_text(json.dumps(state, indent=2), encoding="utf-8")
        status = 200
    else:
        status = 404
elif path.startswith("/rustfs/"):
    status = 404
elif path == "/":
    status = 403 if ak == "rustfsadmin" else 404
else:
    user = state["users"].get(ak)
    reject_new = os.environ.get("FAKE_REJECT_NEW") == "1" and ak != "rustfsadmin"
    if user and user.get("status") == "enabled" and user.get("sk") == sk and not reject_new:
        status = 200
        resp = "{}"
    else:
        status = 403
if os.environ.get("FAKE_ADMIN_404") == "1" and path.startswith("/rustfs/admin/"):
    status = 404
    resp = "{}"
if out:
    try:
        Path(out).write_text(resp, encoding="utf-8")
    except OSError:
        pass
if write_out is not None:
    sys.stdout.write(str(status))
else:
    sys.stdout.write(resp)
"""


def _iam_env(tmp_path: Path):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    _write_fake_tool(bin_dir / "curl", _FAKE_CURL)
    state_dir = tmp_path / "state"
    state_dir.mkdir()
    creds_dir = tmp_path / "creds"
    env = {
        **os.environ,
        "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
        "FAKE_RUSTFS_STATE": str(state_dir),
        "RUSTFS_ENDPOINT": "http://fake-rustfs:9000",
        "RUSTFS_ADMIN_AK": "admin-ak",
        "RUSTFS_ADMIN_SK": "admin-sk-0123456789abcdef0123456789",
        "KVS3_BUCKETS": "kv-test",
        "KVS3_META_BUCKET": "kvcat-meta",
        "KVS3_INSTANCE_CREDS_FILE": str(creds_dir / "creds.json"),
        "KVS3_KVCAT_ENV_FILE": str(creds_dir / "kvcat.env"),
        "KVS3_IAM_OUT_DIR": str(creds_dir / "iam"),
    }
    return env, state_dir, creds_dir


def _iam_calls(state_dir: Path):
    path = state_dir / "calls.jsonl"
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def _iam_read_instance(path: Path):
    data = json.loads(path.read_text(encoding="utf-8"))
    return data["access_key_id"], data["secret_access_key"]


def _iam_read_kvcat(path: Path):
    vals = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            vals[k] = v
    return vals["AWS_ACCESS_KEY_ID"], vals["AWS_SECRET_ACCESS_KEY"]


def test_iam_init_rotate_validates_new_keys_before_disabling_old(tmp_path):
    env, state_dir, creds_dir = _iam_env(tmp_path)
    script = str(DEPLOY / "rustfs" / "iam-init.sh")
    inst_file = creds_dir / "creds.json"
    kvcat_file = creds_dir / "kvcat.env"
    res = subprocess.run(["bash", script], env=env, capture_output=True, text=True)
    assert res.returncode == 0, res.stderr
    old_i_ak, old_i_sk = _iam_read_instance(inst_file)
    old_k_ak, old_k_sk = _iam_read_kvcat(kvcat_file)
    assert stat.S_IMODE(inst_file.stat().st_mode) == 0o600
    assert stat.S_IMODE(kvcat_file.stat().st_mode) == 0o600
    state = json.loads((state_dir / "state.json").read_text(encoding="utf-8"))
    assert state["users"][old_i_ak]["status"] == "enabled"
    assert state["users"][old_k_ak]["status"] == "enabled"
    # Idempotent rerun without --rotate keeps keys and never disables users.
    before = len(_iam_calls(state_dir))
    res = subprocess.run(["bash", script], env=env, capture_output=True, text=True)
    assert res.returncode == 0, res.stderr
    assert _iam_read_instance(inst_file) == (old_i_ak, old_i_sk)
    assert _iam_read_kvcat(kvcat_file) == (old_k_ak, old_k_sk)
    assert not [c for c in _iam_calls(state_dir)[before:] if "set-user-status" in c["url"]]

    before = len(_iam_calls(state_dir))
    res = subprocess.run(["bash", script, "--rotate"], env=env, capture_output=True, text=True)
    assert res.returncode == 0, res.stderr
    new_i_ak, new_i_sk = _iam_read_instance(inst_file)
    new_k_ak, new_k_sk = _iam_read_kvcat(kvcat_file)
    assert new_i_ak != old_i_ak and new_k_ak != old_k_ak
    state = json.loads((state_dir / "state.json").read_text(encoding="utf-8"))
    assert state["users"][old_i_ak]["status"] == "disabled"
    assert state["users"][old_k_ak]["status"] == "disabled"
    assert state["users"][new_i_ak]["status"] == "enabled"
    assert state["users"][new_k_ak]["status"] == "enabled"
    assert state["users"][new_i_ak]["sk"] == new_i_sk
    assert state["users"][new_k_ak]["sk"] == new_k_sk
    rot = _iam_calls(state_dir)[before:]

    def first(pred):
        return next(i for i, c in enumerate(rot) if pred(c))

    add_i = first(lambda c: "add-user?accessKey=" + new_i_ak in c["url"])
    add_k = first(lambda c: "add-user?accessKey=" + new_k_ak in c["url"])
    pol_i = first(lambda c: "set-user-or-group-policy" in c["url"] and new_i_ak in c["url"])
    pol_k = first(lambda c: "set-user-or-group-policy" in c["url"] and new_k_ak in c["url"])
    val_i = first(lambda c: c["ak"] == new_i_ak and "/kv-test?" in c["url"])
    val_k = first(lambda c: c["ak"] == new_k_ak and "/kvcat-meta?" in c["url"])
    dis_i = first(lambda c: "set-user-status" in c["url"] and old_i_ak in c["url"])
    dis_k = first(lambda c: "set-user-status" in c["url"] and old_k_ak in c["url"])
    assert add_i < pol_i < val_i
    assert add_k < pol_k < val_k
    assert max(val_i, val_k) < min(dis_i, dis_k)
    # Old keys were probed after disable and must have returned non-200.
    denied_i = [c for c in rot[dis_i:] if c["ak"] == old_i_ak and "/kv-test?" in c["url"]]
    denied_k = [c for c in rot[dis_k:] if c["ak"] == old_k_ak and "/kvcat-meta?" in c["url"]]
    assert denied_i and denied_k


def test_iam_init_rotate_validation_failure_keeps_old_keys_valid(tmp_path):
    env, state_dir, creds_dir = _iam_env(tmp_path)
    script = str(DEPLOY / "rustfs" / "iam-init.sh")
    inst_file = creds_dir / "creds.json"
    kvcat_file = creds_dir / "kvcat.env"
    res = subprocess.run(["bash", script], env=env, capture_output=True, text=True)
    assert res.returncode == 0, res.stderr
    old_i = _iam_read_instance(inst_file)
    old_k = _iam_read_kvcat(kvcat_file)
    inst_bytes = inst_file.read_bytes()
    kvcat_bytes = kvcat_file.read_bytes()
    before = len(_iam_calls(state_dir))
    res = subprocess.run(["bash", script, "--rotate"], env={**env, "FAKE_REJECT_NEW": "1"},
                         capture_output=True, text=True)
    assert res.returncode != 0
    assert inst_file.read_bytes() == inst_bytes
    assert kvcat_file.read_bytes() == kvcat_bytes
    state = json.loads((state_dir / "state.json").read_text(encoding="utf-8"))
    assert state["users"][old_i[0]]["status"] == "enabled"
    assert state["users"][old_k[0]]["status"] == "enabled"
    assert not [c for c in _iam_calls(state_dir)[before:] if "set-user-status" in c["url"]]


def test_iam_init_rotate_reset_paths_without_old_credentials(tmp_path):
    # Fresh install with --rotate and no previous files creates keys without disabling anything.
    env, state_dir, creds_dir = _iam_env(tmp_path)
    script = str(DEPLOY / "rustfs" / "iam-init.sh")
    res = subprocess.run(["bash", script, "--rotate"], env=env, capture_output=True, text=True)
    assert res.returncode == 0, res.stderr
    assert (creds_dir / "creds.json").is_file()
    assert (creds_dir / "kvcat.env").is_file()
    assert not [c for c in _iam_calls(state_dir) if "set-user-status" in c["url"]]
    # Lost credential files: --rotate still succeeds (new users validated, files rewritten).
    old_i = _iam_read_instance(creds_dir / "creds.json")
    old_k = _iam_read_kvcat(creds_dir / "kvcat.env")
    (creds_dir / "creds.json").unlink()
    (creds_dir / "kvcat.env").unlink()
    res = subprocess.run(["bash", script, "--rotate"], env=env, capture_output=True, text=True)
    assert res.returncode == 0, res.stderr
    new_i = _iam_read_instance(creds_dir / "creds.json")
    new_k = _iam_read_kvcat(creds_dir / "kvcat.env")
    assert new_i[0] != old_i[0] and new_k[0] != old_k[0]
    state = json.loads((state_dir / "state.json").read_text(encoding="utf-8"))
    assert state["users"][new_i[0]]["status"] == "enabled"
    assert state["users"][new_k[0]]["status"] == "enabled"


def test_iam_init_failure_never_overwrites_existing_creds(tmp_path):
    env, state_dir, creds_dir = _iam_env(tmp_path)
    script = str(DEPLOY / "rustfs" / "iam-init.sh")
    inst_file = creds_dir / "creds.json"
    kvcat_file = creds_dir / "kvcat.env"
    res = subprocess.run(["bash", script], env=env, capture_output=True, text=True)
    assert res.returncode == 0, res.stderr
    inst_bytes = inst_file.read_bytes()
    kvcat_bytes = kvcat_file.read_bytes()
    state_before = (state_dir / "state.json").read_text(encoding="utf-8")
    # Admin API unavailable (404): old creds stay byte-identical, no user changes.
    for extra in ([], ["--rotate"]):
        res = subprocess.run(["bash", script, *extra],
                             env={**env, "FAKE_ADMIN_404": "1"},
                             capture_output=True, text=True)
        assert res.returncode == 78, (extra, res.returncode, res.stderr)
        assert inst_file.read_bytes() == inst_bytes
        assert kvcat_file.read_bytes() == kvcat_bytes
        assert (state_dir / "state.json").read_text(encoding="utf-8") == state_before


def test_en01_codeowners_ruleset_and_workflow_protection():
    codeowners = (ROOT / ".github" / "CODEOWNERS").read_text(encoding="utf-8")
    for path in ("/ci/", "/.github/", "/proof/red/"):
        assert path in codeowners, path
    assert "@ipconfiger" in codeowners
    ruleset = json.loads((ROOT / "ci" / "ruleset-main.json").read_text(encoding="utf-8"))
    assert ruleset["name"] == "main" and ruleset["target"] == "branch"
    assert ruleset["enforcement"] == "active" and ruleset["bypass_actors"] == []
    rules = {r["type"]: r for r in ruleset["rules"]}
    for need in ("deletion", "non_fast_forward", "pull_request", "required_status_checks"):
        assert need in rules, need
    checks = rules["required_status_checks"]["parameters"]["required_status_checks"]
    gate = next(c for c in checks if c["context"] == "gate")
    assert gate["integration_id"] == 15368
    params = rules["pull_request"]["parameters"]
    assert isinstance(params["required_approving_review_count"], int)
    assert isinstance(params["require_code_owner_review"], bool)
    import sys as _sys
    if str(ROOT / "ci") not in _sys.path:
        _sys.path.insert(0, str(ROOT / "ci"))
    import gate as gate_mod
    assert gate_mod.check_governance(ROOT) == []


def test_nightly_suites_invoke_gate_and_tooling_is_pinned():
    contract = (ROOT / ".github" / "workflows" / "nightly-contract.yml").read_text(encoding="utf-8")
    assert "ci/gate.py --suite gn01 --results out" in contract
    assert "if: always()" in contract
    rustfs = (ROOT / ".github" / "workflows" / "nightly-rustfs.yml").read_text(encoding="utf-8")
    assert "ci/gate.py --suite gn02 --results artifacts/least_privilege" in rustfs
    assert "if: always()" in rustfs and "junit.xml" in rustfs
    # C227: nightly manifests exist, are sorted/deduplicated, and gate.py
    # check_suite rejects missing manifests (checked in test below).
    for suite, minimum in (("gn01", 60), ("gn02", 20)):
        mp = ROOT / "ci" / "test-manifest" / f"{suite}.txt"
        assert mp.is_file(), suite
        lines = [ln for ln in mp.read_text(encoding="utf-8").splitlines() if ln.strip()]
        assert len(lines) >= minimum, (suite, len(lines))
        assert lines == sorted(set(lines)), suite
        assert all("::" in ln for ln in lines), suite
    gn01 = (ROOT / "ci" / "test-manifest" / "gn01.txt").read_text(encoding="utf-8")
    assert "test_lookup_full_hit[fake]" in gn01
    assert "test_lookup_full_hit[native]" in gn01
    assert "test_tentative_step_probe_count" in gn01
    gn02 = (ROOT / "ci" / "test-manifest" / "gn02.txt").read_text(encoding="utf-8")
    for needle in ("tests.real.least_privilege.test_least_privilege::test_lp_01_empty_buckets_startup_and_epoch",
                   "tests.real.least_privilege.test_least_privilege::test_lp_10_aggregate_gate_report",
                   "tests.real.least_privilege.test_keyspace::test_release_filter_and_allowed_cells"):
        assert needle in gn02, needle
    # C220: nightly-rustfs pins actions/tooling, declares permissions and uses
    # locked builds plus hash-verified maturin requirements.
    assert "permissions:" in rustfs and "contents: read" in rustfs
    assert "actions/checkout@f548e57e544e1ff5a4c46bf1e1b8685f8e4a348a" in rustfs
    assert "actions/setup-python@5fda3b95a4ea91299a34e894583c3862153e4b97" in rustfs
    assert "actions/upload-artifact@043fb46d1a93c77aae656e7c1c64a875d1fc6a0a" in rustfs
    assert "persist-credentials: false" in rustfs
    assert "@v4" not in rustfs and "@stable" not in rustfs and "@v5" not in rustfs
    assert "--require-hashes -r ci/requirements-maturin.txt" in rustfs
    assert "pytest==${KVS3_PYTEST_VERSION}" in rustfs
    assert "cargo build --locked --release" in rustfs
    assert "maturin build --locked --release" in rustfs
    req = (ROOT / "ci" / "requirements-maturin.txt").read_text(encoding="utf-8")
    assert re.search(r"maturin==1\.17\.1.*--hash=sha256:[0-9a-f]{64}", req, re.S)
    for rel in ("deploy/docker/scripts/build-artifacts.sh", "ci/build_artifacts.sh"):
        text = (ROOT / rel).read_text(encoding="utf-8")
        assert "--require-hashes -r" in text and "requirements-maturin.txt" in text


def test_gn02_rustfs_semantics_job_wiring():
    wf = (ROOT / ".github" / "workflows" / "nightly-rustfs.yml").read_text(encoding="utf-8")
    assert "gn02-semantics:" in wf
    assert "KVS3_SEMANTICS_BACKEND: rustfs" in wf
    assert "KVS3_SEMANTICS_BUCKET: kv-tier1" in wf
    assert "KVS3_SEMANTICS_META_BUCKET: kvcat-meta" in wf
    assert "ci/rustfs_semantics.sh artifacts/semantics" in wf
    assert "name: gn02-semantics" in wf
    script_path = ROOT / "ci" / "rustfs_semantics.sh"
    assert script_path.stat().st_mode & stat.S_IXUSR
    script = script_path.read_text(encoding="utf-8")
    for needle in (
        "tests/mocks3/test_semantics.py",
        "KVS3_SEMANTICS_BACKEND=rustfs",
        "KVS3_SEMANTICS_ENDPOINT",
        "KVS3_SEMANTICS_INSTANCE_AK",
        "KVS3_SEMANTICS_INSTANCE_SK",
        "KVS3_SEMANTICS_KVCAT_AK",
        "KVS3_SEMANTICS_KVCAT_SK",
        "KVS3_SEMANTICS_ADMIN_AK",
        "KVS3_SEMANTICS_ADMIN_SK",
        "deploy/rustfs/iam-init.sh",
        "deploy/rustfs/check-credentials.sh",
        "tests/real/least_privilege/versions.env",
        "kv-tier1",
        "kvcat-meta",
    ):
        assert needle in script, needle
    # The harness/waivers stay consistent: mocks3-only fault cases cannot pass
    # vacuously on rustfs.
    sem = (ROOT / "tests" / "mocks3" / "test_semantics.py").read_text(encoding="utf-8")
    assert sem.count("_waive_non_mocks3(sem,") >= 3
    waivers = tomllib.loads((ROOT / "tests" / "mocks3" / "waivers.toml").read_text(encoding="utf-8"))
    for case in ("cond_12", "cond_13", "overload_01_02_03_permits_degraded_and_slowdown"):
        assert case in waivers["waivers"], case
    import subprocess as _sp
    res = _sp.run(["bash", "-n", str(script_path)], capture_output=True, text=True)
    assert res.returncode == 0, res.stderr


def test_nightly_check_suite_fails_without_manifest(tmp_path):
    import datetime as dt
    import sys as _sys
    if str(ROOT / "ci") not in _sys.path:
        _sys.path.insert(0, str(ROOT / "ci"))
    import gate as gate_mod
    results = tmp_path / "results"
    results.mkdir()
    errs = gate_mod.check_suite("gn09", results, tmp_path, dt.date(2026, 12, 30))
    assert any("gn09.txt" in e for e in errs), errs


def _write_baseline_bundle(tmp_path: Path, manifest_build: str, artifact_build: str,
                           *, sha_override: str | None = None, omit_toml: bool = False,
                           create_toml: bool = True):
    import hashlib
    import tarfile
    stage = tmp_path / "stage"
    (stage / "bin").mkdir(parents=True)
    (stage / "wheel").mkdir()
    (stage / "bin" / "kvcat").write_text("kv", encoding="utf-8")
    (stage / "bin" / "mocks3").write_text("mock", encoding="utf-8")
    (stage / "wheel" / "kvs3-1.0.whl").write_text("whl", encoding="utf-8")
    files = {}
    for rel in ("bin/kvcat", "bin/mocks3", "wheel/kvs3-1.0.whl"):
        data = (stage / rel).read_bytes()
        files[rel] = {"sha256": hashlib.sha256(data).hexdigest(), "bytes": len(data)}
    (stage / "MANIFEST.json").write_text(json.dumps({
        "schema": "kvs3-artifacts/1", "build_id": manifest_build,
        "version": "1.0", "epoch": 315532800, "files": files,
    }), encoding="utf-8")
    tar_path = tmp_path / "release" / "kvs3-artifacts.tar"
    tar_path.parent.mkdir(parents=True, exist_ok=True)
    with tarfile.open(tar_path, "w") as tf:
        for p in sorted(stage.rglob("*")):
            tf.add(p, arcname=p.relative_to(stage).as_posix())
    tar_sha = hashlib.sha256(tar_path.read_bytes()).hexdigest()
    if create_toml:
        (tmp_path / "release" / "ARTIFACTS.toml").write_text(
            f'build_id = "{artifact_build}"\n'
            f'asset = "kvs3-artifacts.tar"\n'
            f'tarball_sha256 = "{sha_override or tar_sha}"\n', encoding="utf-8")
    elif omit_toml:
        (tmp_path / "release" / "ARTIFACTS.toml").unlink(missing_ok=True)
    return tar_path.parent


def _run_fetch_artifacts(tmp_path: Path, release_dir: Path, baseline: str):
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir(exist_ok=True)
    gh = bin_dir / "gh"
    gh.write_text(
        "#!/usr/bin/env bash\n"
        "set -euo pipefail\n"
        "[ \"$1\" = release ] && [ \"$2\" = download ] || exit 1\n"
        "shift 2\npattern=\"\"; dir=\"\"\n"
        "while [ $# -gt 0 ]; do\n"
        "  case \"$1\" in\n"
        "    --pattern) pattern=\"$2\"; shift 2 ;;\n"
        "    --dir) dir=\"$2\"; shift 2 ;;\n"
        "    *) shift ;;\n"
        "  esac\n"
        "done\n"
        "src=\"$FAKE_RELEASE_DIR/$pattern\"\n"
        "[ -f \"$src\" ] || { echo \"missing asset $pattern\" >&2; exit 1; }\n"
        "cp \"$src\" \"$dir/$pattern\"\n",
        encoding="utf-8")
    gh.chmod(0o755)
    env = {**os.environ, "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
           "FAKE_RELEASE_DIR": str(release_dir)}
    dest = tmp_path / "dist"
    res = subprocess.run(
        ["bash", str(ROOT / "ci" / "fetch_artifacts.sh"), str(dest),
         "--baseline", baseline, "--no-checkout"],
        capture_output=True, text=True, env=env)
    return res, dest


def test_fetch_artifacts_baseline_binds_commit_and_requires_artifacts_toml(tmp_path):
    base = "a" * 40
    other = "b" * 40
    case = tmp_path / "ok"
    case.mkdir()
    rel = _write_baseline_bundle(case, base, base)
    res, dest = _run_fetch_artifacts(case, rel, base)
    assert res.returncode == 0, res.stderr
    assert f'KVS3_BUILD_ID="{base}"' in (dest / "fetch-env.sh").read_text(encoding="utf-8")
    case = tmp_path / "wrong-manifest"
    case.mkdir()
    rel = _write_baseline_bundle(case, other, base)
    res, _ = _run_fetch_artifacts(case, rel, base)
    assert res.returncode != 0 and "build_id" in res.stderr, res.stderr
    case = tmp_path / "no-toml"
    case.mkdir()
    rel = _write_baseline_bundle(case, base, base, create_toml=False, omit_toml=True)
    res, _ = _run_fetch_artifacts(case, rel, base)
    assert res.returncode != 0, res.stderr
    case = tmp_path / "bad-sha"
    case.mkdir()
    rel = _write_baseline_bundle(case, base, base, sha_override="0" * 64)
    res, _ = _run_fetch_artifacts(case, rel, base)
    assert res.returncode != 0 and "sha256" in res.stderr, res.stderr
    case = tmp_path / "bad-build"
    case.mkdir()
    rel = _write_baseline_bundle(case, base, other)
    res, _ = _run_fetch_artifacts(case, rel, base)
    assert res.returncode != 0 and "build_id" in res.stderr, res.stderr


def test_c185_docs_use_sig_not_gateway_sig_and_tenant_not_metadata():
    ref = (ROOT / "docs" / "config-reference.md").read_text(encoding="utf-8")
    mig = (ROOT / "docs" / "migration-r3.md").read_text(encoding="utf-8")
    for text in (ref, mig):
        assert "sig" in text and "nonce" in text and "rid" in text
        assert "kv_transfer_params.kvs3.gateway_sig" not in text
        assert "字段中的 `gateway_sig`" not in text
    assert "不存在 `gateway_sig` 字段" in ref
    assert "不写入对象 metadata" in ref
    assert "不写入 metadata/tenant 维度" not in ref


def test_c114_docs_temp_grace_and_max_objects_match_kvcat_code():
    ref = (ROOT / "docs" / "config-reference.md").read_text(encoding="utf-8")
    assert "| temp_ttl_s | 3600 |" in ref
    assert "| temp_grace_s | 60 |" in ref
    assert "temp_grace_s >= 60" in ref
    assert "features.max_objects >= 10000" in ref
    cfg = (ROOT / "crates" / "kvs3-kvcat" / "src" / "config.rs").read_text(encoding="utf-8")
    assert "self.temp_grace_s < 60" in cfg
    assert "self.parsed_features.max_objects < 10_000" in cfg


def test_c231_nightly_contract_main_lane_fetches_and_installs_artifacts():
    wf = (ROOT / ".github" / "workflows" / "nightly-contract.yml").read_text(encoding="utf-8")
    main = wf.split("  main-lane:", 1)[1]
    assert "ci/fetch_artifacts.sh dist" in main
    assert "actions: read" in main
    assert "KVS3_BIN_DIR=/workspace/dist/bin" in main
    assert "KVS3_ARTIFACTS_DIR=/workspace/dist" in main
    assert "KVS3_BUILD_ID" in main
    assert "pip install --no-deps --no-index" in main
    assert "dist/wheel/kvs3-*.whl || true" not in main
    assert '"$wheel" || exit 1' in main
    assert "import kvs3._native" in main


def test_c233_version_parity_pip_audit_and_pytest_alignment():
    import tomllib as _tomllib
    tv = _tomllib.loads((ROOT / "ci" / "tool-versions.toml").read_text(encoding="utf-8"))
    env = {}
    for line in (ROOT / "ci" / "versions.env").read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line and not line.startswith("#") and "=" in line:
            k, v = line.split("=", 1); env[k] = v
    for env_key, field in (("KVS3_NIGHTLY_VERSION", "nightly"),
                           ("KVS3_CARGO_FUZZ_VERSION", "cargo_fuzz"),
                           ("KVS3_CARGO_DENY_VERSION", "cargo_deny"),
                           ("KVS3_PIP_AUDIT_VERSION", "pip_audit")):
        assert env[env_key] == tv[field], (env_key, field)
    gate = (ROOT / "ci" / "gate.py").read_text(encoding="utf-8")
    for key in ("KVS3_NIGHTLY_VERSION", "KVS3_CARGO_FUZZ_VERSION"):
        assert key in gate
    dep = (ROOT / ".github" / "workflows" / "dependency-gate.yml").read_text(encoding="utf-8")
    assert "KVS3_CARGO_DENY_VERSION" in dep and "KVS3_PIP_AUDIT_VERSION" in dep
    assert "ci/requirements-*.txt" in dep
    assert "0.19.4" not in dep and "2.9.0" not in dep
    req = (ROOT / "ci" / "requirements-contract.txt").read_text(encoding="utf-8")
    assert f"pytest=={tv['pytest']}" in req
    assert "pytest==9.1.1" not in req


def test_c234_fuzz_lock_is_current_and_ci_checks_it():
    import tomllib as _tomllib
    lock = _tomllib.loads((ROOT / "fuzz" / "Cargo.lock").read_text(encoding="utf-8"))
    pkgs = {p["name"]: p for p in lock.get("package", [])}
    assert "kvs3-fuzz" in pkgs
    assert "futures" in pkgs["kvs3-common"].get("dependencies", [])
    for dep in ("crc32fast", "hmac", "sha2"):
        assert dep in pkgs["kvs3-kvcat"].get("dependencies", [])
    for wf_path in (ROOT / ".github" / "workflows" / "ci.yml",
                    ROOT / ".github" / "workflows" / "nightly-robust.yml"):
        wf = wf_path.read_text(encoding="utf-8")
        assert "cargo +\"$KVS3_NIGHTLY_VERSION\" metadata --locked --manifest-path fuzz/Cargo.toml" in wf
        assert "cargo +\"$KVS3_NIGHTLY_VERSION\" fetch --locked --manifest-path fuzz/Cargo.toml" in wf
        assert "CARGO_NET_OFFLINE" in wf
