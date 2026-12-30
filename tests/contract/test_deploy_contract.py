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


def test_bucket_init_uses_json_bodies_and_readback():
    sh = (DEPLOY / "rustfs" / "bucket-init.sh").read_text(encoding="utf-8")
    assert "--data-binary" in sh
    assert "content-type: application/json" in sh
    assert "bucket-durability" in sh and "bucket-etag" in sh
    assert "|| true" not in sh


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
        assert "seg/" not in text and "seg2/" not in text
        assert "????????????????" not in text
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
