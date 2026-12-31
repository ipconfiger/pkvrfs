"""Pass 3 python-tools lane regression tests (C168-C210)."""
from __future__ import annotations

import importlib.machinery
import importlib.util
import io
import json
import os
import subprocess
import sys
import threading
import time
from pathlib import Path

from kvs3.tools import describe, doctor, lint, logs, probe, serve

ROOT = Path(__file__).resolve().parents[2]


# ---------------------------------------------------------------------------
# C168 kvs3-lint credential key scan
# ---------------------------------------------------------------------------
def test_c168_lint_flags_access_key_and_secret_key_variants():
    obj = {
        "a": {
            "access_key": "AK",
            "secret_key": "SK",
            "aws_secret_key": "AWS-SK",
            "aws_access_key": "AWS-AK",
            "aws_region": "us-east-1",
            "nested": {"access_key_id": "ID", "secret_access_key": "S"},
        }
    }
    found = lint._find_credential_keys(obj)
    assert "a.access_key" in found
    assert "a.secret_key" in found
    assert "a.aws_secret_key" in found
    assert "a.aws_access_key" in found
    assert "a.nested.access_key_id" in found
    assert "a.nested.secret_access_key" in found
    assert "a.aws_region" not in found

    cfg = {
        "kv_load_failure_policy": "recompute",
        "a": {"access_key": "AK", "secret_key": "SK", "aws_secret_key": "X"},
        "kv_connector_extra_config": {"secondary_tiers": [{"type": "RustFSKVTier"}]},
    }
    errors = lint.lint_config(cfg, require_credentials_file=False,
                              check_credentials_file=False)
    for path in ("a.access_key", "a.secret_key", "a.aws_secret_key"):
        assert any(path in e and "credentials" in e for e in errors)


# ---------------------------------------------------------------------------
# C196 doctor budget covers RealContext collection
# ---------------------------------------------------------------------------
def test_c196_doctor_budget_bounds_real_context_collection(tmp_path, monkeypatch):
    credsf = tmp_path / "creds.json"
    credsf.write_text(json.dumps({"access_key_id": "ak", "secret_access_key": "sk"}),
                      encoding="utf-8")
    os.chmod(credsf, 0o600)
    calls = []

    def fake_urlopen(req, timeout=None):
        calls.append((req.full_url, timeout))
        time.sleep(0.02)
        raise TimeoutError("simulated slow endpoint")

    monkeypatch.setattr(doctor.urllib.request, "urlopen", fake_urlopen)
    monkeypatch.setattr(doctor, "_default_route_iface", lambda: None)
    monkeypatch.setattr(doctor, "_read_text",
                        lambda p: (_ for _ in ()).throw(OSError(p)))
    args = doctor.build_parser().parse_args([
        "--endpoint", "http://s3:9000", "--creds-file", str(credsf),
        "--kvcat-url", "http://k1:7070", "--kvcat-url", "http://k2:7070",
        "--role", "edge", "--budget-s", "0.05",
    ])
    t0 = time.monotonic()
    ctx = doctor.RealContext(args)
    elapsed = time.monotonic() - t0
    assert elapsed < 0.5
    assert calls and len(calls) <= 4
    assert all(t is not None and t <= 0.051 for _u, t in calls)
    # run() receives the remaining budget and reports SKIP after exhaustion.
    findings = doctor.run(ctx, budget_s=0.0)
    assert findings and all(f.level == "SKIP" for f in findings)


# ---------------------------------------------------------------------------
# C200 unified state schema/env/clock between rootfs and package
# ---------------------------------------------------------------------------
def test_c200_state_schema_env_and_rootfs_writer(tmp_path, monkeypatch):
    state_dir = tmp_path / "run"
    monkeypatch.setenv("KVS3_SERVE_STATE_DIR", str(state_dir))
    monkeypatch.delenv("KVS3_SERVE_STATE_FILE", raising=False)
    serve.write_serve_state(str(state_dir), pid=os.getpid(), port=8123,
                            engine_id="eng", freed=77, now=0.0)
    st = probe.read_state(str(state_dir))
    assert st is not None
    assert st["freed"] == 77 and "freed_bytes" not in st
    assert st["started_at"] == 0.0
    for key in ("deep_ok", "deep_first_timeout_at", "last_probe_at",
                "last_probe_result", "tier_ready"):
        assert key in st
    assert probe.default_state_dir() == str(state_dir)
    assert serve.default_state_dir() == str(state_dir)
    assert probe.probe_live(str(state_dir), now_fn=lambda: 1801.0,
                            is_listening=lambda p: False,
                            pid_alive=lambda p: True) == 10
    # Legacy wall-clock rootfs state is normalized onto the monotonic timeline.
    st["started_at"] = time.time() - 2000.0
    probe.write_state(str(state_dir), st)
    assert probe.probe_live(str(state_dir), now_fn=lambda: 100.0,
                            is_listening=lambda p: False,
                            pid_alive=lambda p: True) == 10

    state_file = tmp_path / "custom" / "state.json"
    monkeypatch.setenv("KVS3_SERVE_STATE_FILE", str(state_file))
    assert probe.default_state_dir() == str(state_file.parent)
    assert serve.default_state_dir() == str(state_file.parent)
    assert probe.state_path(probe.default_state_dir()) == str(state_file)

    # Rootfs kvs3-serve delegates to the package writer/schema.
    script = ROOT / "deploy" / "docker" / "rootfs" / "opt" / "kvs3" / "bin" / "kvs3-serve"
    spec = importlib.util.spec_from_loader(
        "rootfs_kvs3_serve_c200",
        importlib.machinery.SourceFileLoader("rootfs_kvs3_serve_c200", str(script)))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    mod.write_state(8124, "rootfs-e", 5)
    data = json.loads(state_file.read_text(encoding="utf-8"))
    assert data["freed"] == 5 and "freed_bytes" not in data
    assert abs(data["started_at"] - time.monotonic()) < 60.0
    assert data["deep_ok"] is False and data["tier_ready"] is False


# ---------------------------------------------------------------------------
# C201 probe_live single-flight cache and atomic timeout updates
# ---------------------------------------------------------------------------
def test_c201_probe_live_single_flight_and_token_guard(tmp_path):
    state_dir = str(tmp_path / "state")
    serve.write_serve_state(state_dir, pid=os.getpid(), port=8123,
                            engine_id="e", freed=0, now=0.0)
    deep_calls = []
    started = threading.Event()
    release = threading.Event()
    barrier = threading.Barrier(3)

    def http_get(url, timeout=2.0):
        if "/health_generate" in url:
            deep_calls.append(url)
            started.set()
            release.wait(3.0)
            return 200, "ok"
        return 200, "ok"

    results = []

    def call():
        barrier.wait()
        results.append(probe.probe_live(
            state_dir, now_fn=lambda: 0.0, http_get=http_get,
            is_listening=lambda p: True, pid_alive=lambda p: True))

    threads = [threading.Thread(target=call) for _ in range(3)]
    for t in threads:
        t.start()
    assert started.wait(2.0)
    deadline = time.monotonic() + 2.0
    while len(results) < 2 and time.monotonic() < deadline:
        time.sleep(0.01)
    release.set()
    for t in threads:
        t.join(3.0)
    assert len(deep_calls) == 1
    assert len(results) == 3
    assert results.count(0) == 1 and results.count(3) == 2

    # Sequential call inside the 60 s window reuses the cached ok result.
    assert probe.probe_live(state_dir, now_fn=lambda: 1.0,
                            http_get=http_get, is_listening=lambda p: True,
                            pid_alive=lambda p: True) == 0
    assert len(deep_calls) == 1

    # A stale in-flight completion must not overwrite a reset state.
    serve.write_serve_state(state_dir, pid=os.getpid(), port=8123,
                            engine_id="e", freed=0, now=0.0)
    started2 = threading.Event()
    release2 = threading.Event()

    def http_get2(url, timeout=2.0):
        if "/health_generate" in url:
            started2.set()
            release2.wait(3.0)
            return 200, "ok"
        return 200, "ok"

    t2 = threading.Thread(target=lambda: probe.probe_live(
        state_dir, now_fn=lambda: 0.0, http_get=http_get2,
        is_listening=lambda p: True, pid_alive=lambda p: True))
    t2.start()
    assert started2.wait(2.0)
    serve.write_serve_state(state_dir, pid=os.getpid(), port=8123,
                            engine_id="new", freed=0, now=0.0)
    release2.set()
    t2.join(3.0)
    final = probe.read_state(state_dir)
    assert final is not None and final["engine_id"] == "new"
    assert final["last_probe_result"] == ""
    assert final["probe_in_flight"] is False


# ---------------------------------------------------------------------------
# C202 drain CLI without --port reads state.json
# ---------------------------------------------------------------------------
def test_c202_drain_cli_without_port_reads_state(tmp_path, monkeypatch):
    state_dir = tmp_path / "run"
    monkeypatch.setenv("KVS3_SERVE_STATE_DIR", str(state_dir))
    monkeypatch.delenv("KVS3_SERVE_STATE_FILE", raising=False)
    for var in ("VLLM_PORT", "KVS3_VLLM_PORT"):
        monkeypatch.delenv(var, raising=False)
    serve.write_serve_state(str(state_dir), pid=os.getpid(), port=8123,
                            engine_id="e", freed=0, now=0.0)
    calls = []

    def http_get(url, timeout=2.0):
        calls.append(url)
        return 200, ("vllm:num_requests_running 0\n"
                     "vllm:num_requests_waiting 0\n")

    rc = serve.main(["drain"], http_get=http_get)
    assert rc == 0
    assert calls and calls[0].startswith("http://127.0.0.1:8123/metrics")
    st = probe.read_state(str(state_dir))
    assert st is not None and st["draining"] is True


# ---------------------------------------------------------------------------
# C204/C207 describe keyspace asset fallback and exit code 78
# ---------------------------------------------------------------------------
def test_c204_describe_packaged_keyspace_fallback(tmp_path, monkeypatch):
    assert describe.PACKAGE_KEYSPACE.is_file()
    assert (describe.PACKAGE_KEYSPACE.read_bytes()
            == (ROOT / "ci" / "keyspace.toml").read_bytes())
    monkeypatch.setattr(describe, "ROOT", tmp_path)
    monkeypatch.delenv("KVS3_KEYSPACE_TOML", raising=False)
    path = describe._resolve_default_keyspace()
    assert path == describe.PACKAGE_KEYSPACE
    data = describe.describe(path)
    assert data["keyspace"]["ports"]["kvcat"] == 7070


def test_c207_describe_bad_config_returns_78(tmp_path, capsys):
    assert describe.EXIT_CODES["bad_config"] == 78
    assert 3 in describe.EXIT_CODES.values() and 4 in describe.EXIT_CODES.values()
    bad = tmp_path / "bad.toml"
    bad.write_text("family = [\n", encoding="utf-8")
    assert describe.main(["--keyspace", str(bad)]) == 78
    assert describe.main(["--keyspace", str(tmp_path / "missing.toml")]) == 78
    assert "describe:" in capsys.readouterr().err


# ---------------------------------------------------------------------------
# C205 CLI registry, doctor module, console script, rootfs table
# ---------------------------------------------------------------------------
def test_c205_cli_registry_doctor_and_rootfs_commands(monkeypatch, capsys):
    import tomllib
    py = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    assert py["project"]["scripts"]["kvs3"] == "kvs3.tools.cli:main"
    from kvs3.tools import cli

    for cmd in ("doctor", "logs", "describe", "issue_token", "issue-token",
                "probe", "drain", "serve"):
        assert cmd in cli.REGISTRY

    called = []
    real_import = cli.importlib.import_module

    def spy(name):
        called.append(name)
        return real_import(name)

    monkeypatch.setattr(cli.importlib, "import_module", spy)
    assert cli.main(["logs", "--help"]) == 0
    assert called == ["kvs3.tools.logs"]
    assert cli.main(["describe", "--help"]) == 0
    assert cli.main(["issue_token", "--help"]) == 0
    assert cli.main(["doctor", "--help"]) == 0
    assert cli.main(["does-not-exist"]) == 2
    capsys.readouterr()

    kvs3_script = (ROOT / "deploy" / "docker" / "rootfs" / "usr" / "local"
                   / "bin" / "kvs3").read_text(encoding="utf-8")
    for needle in ("logs", "describe", "issue_token", "kvs3.tools.cli"):
        assert needle in kvs3_script
    entry = (ROOT / "deploy" / "docker" / "rootfs" / "usr" / "local"
             / "bin" / "kvs3-entrypoint").read_text(encoding="utf-8")
    for cmd in ("logs", "describe", "issue_token"):
        assert cmd in entry

    env = dict(os.environ)
    env["PYTHONPATH"] = os.pathsep.join([
        str(ROOT / "python"), str(ROOT / "tests" / "mock_vllm"),
        str(ROOT / "tests"), env.get("PYTHONPATH", ""),
    ])
    env["KVS3_SITE"] = str(ROOT / "python")
    for args in (["logs", "--help"], ["describe", "--help"],
                 ["issue_token", "--help"], ["doctor", "--help"]):
        r = subprocess.run([sys.executable, str(ROOT / "deploy" / "docker"
                                                / "rootfs" / "usr" / "local"
                                                / "bin" / "kvs3"), *args],
                           env=env, capture_output=True, timeout=30)
        assert r.returncode == 0, (args, r.stderr.decode())


# ---------------------------------------------------------------------------
# C208 logs no-match exit semantics
# ---------------------------------------------------------------------------
def test_c208_logs_no_match_exit_semantics():
    lines = json.dumps({"event": "other", "msg": "x"}) + "\nnot-json\n"
    out = io.StringIO()
    assert logs.main([], stdin=io.StringIO(lines), stdout=out) == 0
    assert "other" in out.getvalue()
    out = io.StringIO()
    assert logs.main(["--event", "missing"], stdin=io.StringIO(lines), stdout=out) == 1
    assert out.getvalue() == ""
    out = io.StringIO()
    assert logs.main(["--event", "other"], stdin=io.StringIO(lines), stdout=out) == 0
    assert "other" in out.getvalue()


# ---------------------------------------------------------------------------
# C210 prepare_serve ELOOP handling and dry-run without mutation
# ---------------------------------------------------------------------------
def test_c210_prepare_serve_eloop_and_dry_run_no_mutation(tmp_path, capsys):
    shm = tmp_path / "shm"
    shm.mkdir()
    state = tmp_path / "state"
    stale = shm / "vllm_offload_e.mmap"
    stale.write_bytes(b"x" * 4096)
    target = tmp_path / "target"
    target.write_text("x", encoding="utf-8")
    lock = shm / "kvs3-e.lock"
    lock.symlink_to(target)
    env = {"KVS3_ENGINE_ID": "e", "KVS3_AUTO_KV_CONFIG": "0"}
    code, argv = serve.prepare_serve(
        [], env=env, shm=str(shm), state_dir=str(state),
        hold_marker=str(tmp_path / "nohold"))
    err = capsys.readouterr().err
    assert code in (75, 78) and argv is None
    assert "symlink" in err and "Traceback" not in err
    lock.unlink()

    code, argv = serve.prepare_serve(
        ["--port", "8000"], env=env, shm=str(shm), state_dir=str(state),
        hold_marker=str(tmp_path / "nohold"), dry_run=True)
    assert code == 0 and argv
    assert stale.exists()
    assert not lock.exists()
    assert not (state / "state.json").exists()

    code = serve.main(["serve", "--dry-run", "--port", "8000"], env=env,
                      shm=str(shm), state_dir=str(state),
                      hold_marker=str(tmp_path / "nohold"))
    cap = capsys.readouterr()
    assert code == 0 and "vllm serve" in cap.out
    assert stale.exists()
    assert not lock.exists()
    assert not (state / "state.json").exists()
