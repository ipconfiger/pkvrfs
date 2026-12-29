"""Fixtures for the EN-09 least-privilege gate (RustFS 1.1.0 container).

Unit tests (test_keyspace.py / test_s3_tap.py) run everywhere.  The real gate
tests in test_least_privilege.py skip cleanly unless KVS3_ENABLE_REAL_RUSTFS=1;
GN-02 sets KVS3_REQUIRE_RUSTFS=1 so a missing docker/image/container fails.
"""
from __future__ import annotations

import dataclasses
import hashlib
import importlib.util
import json
import os
import secrets
import shlex
import shutil
import socket
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
LP_DIR = Path(__file__).resolve().parent

# Load tests/conftest.py helpers under a private name so harness.make_real_tier
# can still resolve `from conftest import ...` when this local conftest is
# installed as the active `conftest` module.
_ROOT_CONFTEST = None
try:
    _spec = importlib.util.spec_from_file_location(
        "_kvs3_root_conftest", ROOT / "tests" / "conftest.py")
    _mod = importlib.util.module_from_spec(_spec)
    assert _spec and _spec.loader
    _spec.loader.exec_module(_mod)
    _ROOT_CONFTEST = _mod
except Exception:  # noqa: BLE001
    _ROOT_CONFTEST = None
if _ROOT_CONFTEST is not None:
    ROW_BYTES = _ROOT_CONFTEST.ROW_BYTES
    make_spec = _ROOT_CONFTEST.make_spec
    tier_cfg_dict = _ROOT_CONFTEST.tier_cfg_dict
    make_key = _ROOT_CONFTEST.make_key
    make_view = _ROOT_CONFTEST.make_view
    make_req_ctx = _ROOT_CONFTEST.make_req_ctx
    make_job = _ROOT_CONFTEST.make_job

from real.least_privilege.s3_client import S3Result, create_bucket, head_object, put_object  # noqa: E402
from real.least_privilege.s3_tap import S3Tap  # noqa: E402


def _env_true(name: str) -> bool:
    return os.environ.get(name, "").strip().lower() in ("1", "true", "yes", "on")


def _versions() -> dict[str, str]:
    out: dict[str, str] = {}
    path = LP_DIR / "versions.env"
    if not path.exists():
        return out
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        out[k.strip()] = v.strip().strip('"').strip("'")
    return out


def _free_port() -> int:
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


@dataclasses.dataclass
class Account:
    name: str
    access_key: str
    secret_key: str


@dataclasses.dataclass
class RealRustfsEnv:
    endpoint: str
    port: int
    tap: S3Tap
    admin: Account
    engine: Account
    kvcat: Account
    instance_creds_file: str
    kvcat_env_file: str
    data_buckets: list[str]
    meta_bucket: str
    tmp: str
    out_dir: str
    container_name: str
    versions: dict[str, str]
    bucket_lp: str = "kv-lp"
    bucket_lp5: str = "kv-lp5"
    bucket_lp6: str = "kv-lp6"
    bucket_lp7: str = "kv-lp7"
    bucket_lp8: str = "kv-lp8"


def _fail_or_skip(message: str):
    if _env_true("KVS3_REQUIRE_RUSTFS"):
        pytest.fail(message)
    pytest.skip(message)


def _docker(*args, timeout: float = 120.0) -> subprocess.CompletedProcess:
    return subprocess.run(["docker", *args], capture_output=True, text=True,
                          timeout=timeout)


def _resolve_image(versions: dict[str, str]) -> str:
    image = os.environ.get("KVS3_RUSTFS_IMAGE") or versions.get(
        "RUSTFS_IMAGE", "rustfs/rustfs:1.1.0")
    digest = os.environ.get("KVS3_RUSTFS_IMAGE_DIGEST") or versions.get(
        "RUSTFS_IMAGE_DIGEST", "")
    if digest.startswith("sha256:") and len(digest) == 71 and all(
            c in "0123456789abcdef" for c in digest[7:]):
        return f"{image}@{digest}"
    return image


def _wait_rustfs_ready(endpoint: str, container: str, timeout: float = 90.0):
    deadline = time.time() + timeout
    url = endpoint + "/health/ready"
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=1.0) as r:
                if r.status == 200:
                    return
        except Exception:  # noqa: BLE001
            pass
        try:
            st = _docker("inspect", "-f", "{{.State.Running}}", container, timeout=10)
            if st.returncode == 0 and st.stdout.strip() == "false":
                logs = _docker("logs", "--tail", "80", container, timeout=10)
                raise RuntimeError(
                    f"RustFS container exited before ready:\n{logs.stdout}\n{logs.stderr}")
        except RuntimeError:
            raise
        except Exception:  # noqa: BLE001
            pass
        time.sleep(0.25)
    logs = _docker("logs", "--tail", "120", container, timeout=10)
    raise RuntimeError(
        f"RustFS not ready at {url} within {timeout:.0f}s:\n{logs.stdout}\n{logs.stderr}")


def _read_kvcat_env(path: str) -> tuple[str, str]:
    ak = sk = ""
    for line in open(path, encoding="utf-8"):
        line = line.strip()
        if line.startswith("AWS_ACCESS_KEY_ID="):
            ak = line.split("=", 1)[1].strip().strip('"').strip("'")
        elif line.startswith("AWS_SECRET_ACCESS_KEY="):
            sk = line.split("=", 1)[1].strip().strip('"').strip("'")
    return ak, sk


@pytest.fixture(scope="session")
def versions() -> dict[str, str]:
    return _versions()


@pytest.fixture(scope="session")
def rustfs_log_dir(tmp_path_factory) -> str:
    out = os.environ.get("KVS3_LP_OUT")
    if out:
        path = os.path.abspath(out)
    else:
        path = str(tmp_path_factory.mktemp("lp-out"))
    os.makedirs(path, exist_ok=True)
    return path


@pytest.fixture(scope="session")
def real_rustfs(versions, rustfs_log_dir):
    if not _env_true("KVS3_ENABLE_REAL_RUSTFS"):
        pytest.skip("set KVS3_ENABLE_REAL_RUSTFS=1 to run the real RustFS 1.1.0 gate")
    docker = shutil.which("docker")
    if not docker:
        _fail_or_skip("docker is not installed; GN-02 requires the RustFS 1.1.0 container")
    image_ref = _resolve_image(versions)
    inspect = subprocess.run(["docker", "image", "inspect", image_ref],
                             capture_output=True, text=True)
    if inspect.returncode != 0:
        if _env_true("KVS3_RUSTFS_PULL"):
            pull = _docker("pull", image_ref, timeout=600)
            if pull.returncode != 0:
                _fail_or_skip(
                    f"cannot pull RustFS image {image_ref}: "
                    f"{pull.stdout[-500:]} {pull.stderr[-500:]}")
        else:
            _fail_or_skip(
                f"RustFS image {image_ref} is not present locally "
                "(set KVS3_RUSTFS_PULL=1 or provide KVS3_RUSTFS_IMAGE)")

    base = os.environ.get("KVS3_LP_TMP")
    if base:
        tmp = os.path.join(base, f"run-{os.getpid()}")
        os.makedirs(tmp, exist_ok=True)
    else:
        import tempfile
        tmp = tempfile.mkdtemp(prefix="kvs3-lp-", dir="/tmp/opencode")
    creds_dir = os.path.join(tmp, "rustfs-creds")
    data_dir = os.path.join(tmp, "rustfs-data")
    acct_dir = os.path.join(tmp, "accounts")
    os.makedirs(creds_dir, exist_ok=True)
    os.makedirs(data_dir, exist_ok=True)
    os.makedirs(acct_dir, exist_ok=True)
    os.chmod(tmp, 0o755)
    os.chmod(creds_dir, 0o755)
    # Design requires the mounted credential files to be readable by UID 10001.
    os.chmod(data_dir, 0o777)

    admin_ak = "lpadmin" + secrets.token_hex(4)
    admin_sk = secrets.token_hex(32)
    ak_path = os.path.join(creds_dir, "access-key")
    sk_path = os.path.join(creds_dir, "secret-key")
    with open(ak_path, "w", encoding="utf-8") as fh:
        fh.write(admin_ak + "\n")
    with open(sk_path, "w", encoding="utf-8") as fh:
        fh.write(admin_sk + "\n")
    for p in (ak_path, sk_path):
        os.chmod(p, 0o444)

    port = _free_port()
    endpoint = f"http://127.0.0.1:{port}"
    container = f"kvs3-lp-rustfs-{os.getpid()}-{port}"
    cmd = [
        "run", "-d", "--name", container,
        "--user", "10001:10001",
        "-p", f"127.0.0.1:{port}:9000",
        "-v", f"{creds_dir}:/creds:ro",
        "-v", f"{data_dir}:/data",
        "-e", "RUSTFS_ACCESS_KEY_FILE=/creds/access-key",
        "-e", "RUSTFS_SECRET_KEY_FILE=/creds/secret-key",
        "-e", "RUSTFS_VOLUMES=/data",
        "-e", "RUSTFS_ADDRESS=0.0.0.0:9000",
        "-e", "RUSTFS_CONSOLE_ENABLE=false",
        "-e", "RUSTFS_LOCKLESS_CACHE_BUCKETS=",
        image_ref,
    ]
    if os.environ.get("KVS3_RUSTFS_DOCKER_CMD"):
        cmd.extend(shlex.split(os.environ["KVS3_RUSTFS_DOCKER_CMD"]))
    run = _docker(*cmd, timeout=120)
    if run.returncode != 0:
        _fail_or_skip(f"docker run failed for {image_ref}: {run.stderr[-800:]}")

    tap = None
    try:
        try:
            _wait_rustfs_ready(endpoint, container, timeout=90)
        except Exception as exc:  # noqa: BLE001
            logs = _docker("logs", "--tail", "120", container, timeout=10)
            _fail_or_skip(f"{exc}\nlogs:\n{logs.stdout}\n{logs.stderr}")

        admin = Account("admin", admin_ak, admin_sk)
        # Fresh buckets.  Every data bucket has its own policy because iam-init
        # renders the kv-* placeholders from KVS3_BUCKETS.
        data_buckets = ["kv-lp", "kv-lp5", "kv-lp6", "kv-lp7", "kv-lp8"]
        meta_bucket = "kvcat-meta"
        for bucket in [meta_bucket, *data_buckets]:
            res = create_bucket(endpoint, bucket, ak=admin_ak, sk=admin_sk)
            if res.status not in (200, 204, 409):
                _fail_or_skip(
                    f"create bucket {bucket} failed: HTTP {res.status} {res.text[:300]}")

        # HEAD-control variant can pre-seed the partition epoch file (to let
        # LP-04/LP-05 fail on their own gaps instead of stopping at LP-01).
        if _env_true("KVS3_HEAD_PRESEED_EPOCH"):
            for bucket in data_buckets:
                body = json.dumps({
                    "version": 1, "epoch": 0, "generation": "", "bucket": bucket,
                }).encode()
                res = put_object(endpoint, meta_bucket,
                                 f"_epoch/{bucket}.json", body,
                                 ak=admin_ak, sk=admin_sk)
                if res.status not in (200, 204):
                    _fail_or_skip(
                        f"pre-seed epoch failed: HTTP {res.status} {res.text[:200]}")

        iam_script = ROOT / "deploy" / "rustfs" / "iam-init.sh"
        check_script = ROOT / "deploy" / "rustfs" / "check-credentials.sh"
        iam_env = os.environ.copy()
        iam_env.update({
            "RUSTFS_ENDPOINT": endpoint,
            "RUSTFS_ADMIN_AK": admin_ak,
            "RUSTFS_ADMIN_SK": admin_sk,
            "KVS3_BUCKETS": " ".join(data_buckets),
            "KVS3_META_BUCKET": meta_bucket,
            "KVS3_CREDS_DIR": acct_dir,
            "KVS3_IAM_OUT_DIR": os.path.join(acct_dir, "iam"),
            "KVS3_CHECK_CREDENTIALS": str(check_script),
        })
        iam_env.pop("KVS3_TEMP_BUCKET", None)
        iam_env.pop("KVS3_TEMP_BUCKETS", None)
        iam = subprocess.run([str(iam_script)], env=iam_env,
                             capture_output=True, text=True, timeout=120)
        if iam.returncode != 0:
            _fail_or_skip(
                f"iam-init.sh failed rc={iam.returncode}: "
                f"{iam.stdout[-500:]} {iam.stderr[-500:]}")
        instance_creds_file = os.path.join(acct_dir, "creds.json")
        kvcat_env_file = os.path.join(acct_dir, "kvcat.env")
        with open(instance_creds_file, encoding="utf-8") as fh:
            inst = json.load(fh)
        engine_ak = inst["access_key_id"]
        engine_sk = inst["secret_access_key"]
        kvcat_ak, kvcat_sk = _read_kvcat_env(kvcat_env_file)
        if not (engine_ak and engine_sk and kvcat_ak and kvcat_sk):
            _fail_or_skip("iam-init.sh did not write account credentials")
        if engine_ak in ("rustfsadmin", "minioadmin") or kvcat_ak in (
                "rustfsadmin", "minioadmin"):
            _fail_or_skip("iam-init.sh produced public default account credentials")

        def exists_probe(bucket: str, key: str) -> bool | None:
            res = head_object(endpoint, bucket, key, ak=admin_ak, sk=admin_sk,
                              timeout=5.0)
            if res.status == 404:
                return True   # missing
            if res.status == 200:
                return False  # exists
            return None

        tap = S3Tap("127.0.0.1", port,
                    {engine_ak: "engine", kvcat_ak: "kvcat"},
                    meta_bucket=meta_bucket,
                    exists_probe=exists_probe)
        tap.start()

        env = RealRustfsEnv(
            endpoint=endpoint, port=port, tap=tap, admin=admin,
            engine=Account("engine", engine_ak, engine_sk),
            kvcat=Account("kvcat", kvcat_ak, kvcat_sk),
            instance_creds_file=instance_creds_file,
            kvcat_env_file=kvcat_env_file,
            data_buckets=data_buckets, meta_bucket=meta_bucket,
            tmp=tmp, out_dir=rustfs_log_dir, container_name=container,
            versions=versions,
        )
        _register_head_context(tap=tap, out_dir=rustfs_log_dir)
        try:
            yield env
        finally:
            tap.stop()
            try:
                logs = _docker("logs", container, timeout=20)
                with open(os.path.join(rustfs_log_dir, "rustfs.log"), "w",
                          encoding="utf-8") as fh:
                    fh.write(logs.stdout)
                    fh.write(logs.stderr)
            except Exception:  # noqa: BLE001
                pass
    finally:
        if tap is not None:
            try:
                tap.stop()
            except Exception:  # noqa: BLE001
                pass
        _docker("rm", "-f", container, timeout=30)
        shutil.rmtree(data_dir, ignore_errors=True)


# ---------------------------------------------------------------------------
# HEAD-control archive (proof/red/RC-41.json)

_HEAD_CONTEXT = {
    "enabled": _env_true("KVS3_HEAD_CONTROL"),
    "results": [],
    "tap": None,
    "out_dir": None,
    "started_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
}


def _register_head_context(*, tap=None, out_dir=None):
    _HEAD_CONTEXT["tap"] = tap
    _HEAD_CONTEXT["out_dir"] = out_dir


def pytest_runtest_logreport(report):
    if not _HEAD_CONTEXT["enabled"]:
        return
    if report.when == "call" or (report.when == "setup" and report.failed):
        _HEAD_CONTEXT["results"].append({
            "nodeid": report.nodeid,
            "when": report.when,
            "outcome": report.outcome,
            "longrepr": str(report.longrepr)[-2000:] if report.failed else "",
        })


def pytest_sessionfinish(session, exitstatus):
    if not _HEAD_CONTEXT["enabled"]:
        return
    tap = _HEAD_CONTEXT.get("tap")
    out_dir = _HEAD_CONTEXT.get("out_dir") or str(ROOT / "proof" / "red")
    if tap is not None:
        try:
            tap.write_calls_jsonl(os.path.join(out_dir, "calls.jsonl"))
        except Exception:  # noqa: BLE001
            pass
    preseed = _env_true("KVS3_HEAD_PRESEED_EPOCH")
    expected_red = ([] if preseed else ["LP-01"]) + ["LP-04", "LP-05"]
    if os.environ.get("KVS3_HEAD_EXPECT_RED"):
        expected_red = [x.strip() for x in os.environ["KVS3_HEAD_EXPECT_RED"].split(",")
                        if x.strip()]
    results = list(_HEAD_CONTEXT.get("results", []))
    def outcome_for(token: str) -> str | None:
        for r in results:
            if token.lower().replace("-", "_") in r["nodeid"].lower():
                return r["outcome"]
        return None
    checks = []
    for token in expected_red:
        got = outcome_for(token)
        checks.append({"id": f"RC-41-{token}", "expected": "failed",
                       "observed": got, "pass": got == "failed"})
    try:
        from kvs3 import _native
        bid = getattr(_native, "__build_id__", None)
        build_id = str(bid() if callable(bid) else (bid or ""))
    except Exception:  # noqa: BLE001
        build_id = ""
    native = ROOT / "python" / "kvs3" / "_native.abi3.so"
    artifact_sha = ""
    if native.exists():
        h = hashlib.sha256()
        with open(native, "rb") as fh:
            for chunk in iter(lambda: fh.read(1024 * 1024), b""):
                h.update(chunk)
        artifact_sha = h.hexdigest()
    record = {
        "schema": "kvs3-result/1",
        "scenario": "least-privilege-head-control",
        "gate": "GN-02",
        "path": "loopback",
        "build_id": build_id,
        "artifact_sha256": artifact_sha,
        "env": hashlib.sha256(
            (LP_DIR / "versions.env").read_bytes() if (LP_DIR / "versions.env").exists()
            else b"").hexdigest()[:16],
        "started_at": _HEAD_CONTEXT["started_at"],
        "warmup_s": 0.0,
        "measure_s": 0.0,
        "valid": True,
        "invalid": [],
        "metrics": {},
        "asserts": checks,
        "head_preseed_epoch": preseed,
        "tests": results,
        "calls_jsonl": os.path.join(out_dir, "calls.jsonl"),
    }
    dest = ROOT / "proof" / "red" / "RC-41.json"
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(json.dumps(record, indent=2, sort_keys=True) + "\n",
                    encoding="utf-8")
