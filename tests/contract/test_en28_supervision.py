"""EN-28 supervised vLLM deploy contract tests (no real containers)."""
from __future__ import annotations

import importlib.machinery
import importlib.util
import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEPLOY = ROOT / "deploy"
ROOTFS = DEPLOY / "docker" / "rootfs"


def test_en28_systemd_template_timer_and_stop_budget():
    unit = (DEPLOY / "vllm" / "kvs3-vllm@.service").read_text(encoding="utf-8")
    for needle in (
        "StartLimitIntervalSec=0", "ExecStartPre=-/usr/bin/docker rm -f kvs3-%i",
        "--init", "--user 2000:0", "--cap-drop ALL", "--cap-add SYS_NICE",
        "no-new-privileges:true", "--gpus", "--network host", "--ipc host",
        "--ulimit memlock=-1:-1", "--tmpfs /run/kvs3-serve:uid=2000,gid=0,mode=0750",
        "-v /run/kvs3:/run/kvs3:ro", "--log-driver journald", "mode=non-blocking",
        "max-buffer-size=8m", "-e KVS3_ENGINE_ID=%H-%i", "ExecStop=/usr/local/lib/kvs3/vllm-stop.sh %i",
        "StandardOutput=null", "StandardError=journal", "Restart=always", "RestartSec=2",
        "RestartPreventExitStatus=78", "KillMode=mixed", "TimeoutStartSec=infinity",
        "TimeoutStopSec=240",
    ):
        assert needle in unit, needle
    timer = (DEPLOY / "vllm" / "kvs3-vllm-live@.timer").read_text(encoding="utf-8")
    assert "OnUnitActiveSec=60s" in timer
    live = (DEPLOY / "vllm" / "kvs3-vllm-live@.service").read_text(encoding="utf-8")
    assert "kvs3 probe live" in live and "docker kill kvs3-%i" in live and "-eq 10" in live
    stop = (DEPLOY / "vllm" / "vllm-stop.sh").read_text(encoding="utf-8")
    for needle in ("kvs3 drain", "timeout 60", "docker stop -t 170", "kvs3-$name"):
        assert needle in stop, needle


def test_en28_k8s_manifest_fields():
    sts = (DEPLOY / "vllm" / "k8s" / "statefulset.yaml").read_text(encoding="utf-8")
    for needle in (
        "terminationGracePeriodSeconds: 240", "runAsUser: 2000", "fsGroup: 0",
        "KVS3_ENGINE_ID", "fieldPath: metadata.name", "VLLM_WORKER_SHUTDOWN_TIMEOUT_SECONDS",
        "kvs3 probe live; [ $? -ne 10 ]", "probe", "ready", "drain",
        "emptyDir", "medium: Memory", "defaultMode: 0440",
        "drop: [\"ALL\"]", "add: [\"SYS_NICE\"]",
    ):
        assert needle in sts, needle
    # C209: every exec probe must allow the multi-second rootfs/package probe
    # budget (kubelet defaults to 1s).
    assert sts.count("timeoutSeconds: 25") == 3
    assert "timeoutSeconds" in sts


def test_en28_serve_sweep_and_probe_codes(tmp_path):
    spec = importlib.util.spec_from_loader(
        "kvs3_serve",
        importlib.machinery.SourceFileLoader("kvs3_serve", str(ROOTFS / "opt" / "kvs3" / "bin" / "kvs3-serve")),
    )
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    shm = tmp_path / "shm"
    shm.mkdir()
    stale = shm / "vllm_offload_e1.mmap"
    keep = shm / "vllm_offload_e2.mmap"
    stale.write_bytes(b"x")
    keep.write_bytes(b"y")
    freed = mod.sweep_stale_shm("e1", str(shm))
    assert freed >= 0
    assert not stale.exists() and keep.exists()
    assert mod.parse_port(["--port", "8123"]) == 8123
    assert mod.parse_port(["--port=8124"]) == 8124

    # Probe exit-code contract using the rootfs kvs3 script.
    state = tmp_path / "state.json"
    env = dict(os.environ, KVS3_SERVE_STATE_FILE=str(state))
    kvs3 = str(ROOTFS / "usr" / "local" / "bin" / "kvs3")
    r = subprocess.run([sys.executable, kvs3, "probe", "live"], env=env, capture_output=True)
    assert r.returncode == 3  # state missing -> undecidable, never kills
    state.write_text(json.dumps({"pid": 99999999, "port": 1, "draining": False}), encoding="utf-8")
    r = subprocess.run([sys.executable, kvs3, "probe", "live"], env=env, capture_output=True)
    assert r.returncode == 10
    r = subprocess.run([sys.executable, kvs3, "drain", "--timeout", "0.05"],
                       env=env, capture_output=True)
    assert r.returncode == 10  # no /metrics listener -> not-ready after timeout
    assert json.loads(state.read_text())["draining"] is True
    state.write_text(json.dumps({"pid": os.getpid(), "port": 1, "draining": False, "tier_ready": True}), encoding="utf-8")
    r = subprocess.run([sys.executable, kvs3, "probe", "tier"], env=env, capture_output=True)
    assert r.returncode == 0
    state.write_text(json.dumps({"pid": os.getpid(), "port": 1, "draining": False}), encoding="utf-8")
    r = subprocess.run([sys.executable, kvs3, "probe", "tier"], env=env, capture_output=True)
    assert r.returncode == 3  # no metrics and no tier_ready -> unknown
