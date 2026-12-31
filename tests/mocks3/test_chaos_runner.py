"""C258: chaos Runner must evaluate scenario.checks and fail closed."""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

from support.chaos import scenarios
from support.chaos.checks import Ok
from support.chaos.runner import _CHECK_SPECS, Runner, evaluate_scenario_checks
from support.chaos.world import World

ROOT = Path(__file__).resolve().parents[2]


def _scn(sid: str):
    return next(s for s in scenarios.SCENARIOS if s.id == sid)


def test_live_runner_without_load_fn_fails_closed():
    scn = _scn("CH-08")  # no-op steps, safe with a dry-run world
    world = World("t-live", dry_run=True)
    rec = Runner(scn, world, dry_run=False).run()
    assert rec["ok"] is False and rec["verdict"] == "fail"
    assert any("no request measurements" in f for f in rec["failed"])


def test_every_declared_scenario_check_has_evaluator_and_dry_run_passes():
    for scn in scenarios.SCENARIOS:
        for name in scn.checks:
            assert name in _CHECK_SPECS, (scn.id, name)
        world = World(f"dry-{scn.id}", dry_run=True)
        rec = Runner(scn, world, dry_run=True).run()
        assert rec["scenario"] == scn.id
        assert rec["ok"] is True, rec["failed"]
        assert rec["verdict"] == "pass"
        assert len(rec["checks"]) == len(scn.checks)
        assert all(c["ok"] for c in rec["checks"])


def test_failed_request_and_telemetry_violation_fail_checks():
    scn = _scn("CH-01")
    world = World("violate", dry_run=True)

    def load(_scn, w):
        w.telemetry.update({
            "ejects": 3,
            "breakers_open": 1,
            "admission_bandwidth_drop": 0,
        })
        return [Ok(ttft=1.0, hit=1)]

    rec = Runner(scn, world, dry_run=True).run(load_fn=load)
    assert rec["ok"] is False and rec["verdict"] == "fail"
    failed = {f.split()[1].rstrip(":") for f in rec["failed"] if f.startswith("check ")}
    assert {"no-eject", "no-breaker-open", "admission-bandwidth-drop"} <= failed


def test_generic_checks_fail_on_failed_responses():
    scn = _scn("CH-08")
    world = World("failed-resp", dry_run=True)
    from support.chaos.checks import Failed

    def load(_scn, _w):
        return [Failed("boom")]

    rec = Runner(scn, world, dry_run=True).run(load_fn=load)
    assert rec["ok"] is False
    assert any("generic:" in f and "request failures" in f for f in rec["failed"])


def test_cli_dry_run_pass_fail_and_list(tmp_path):
    env = os.environ.copy()
    env["PYTHONPATH"] = os.pathsep.join(
        [str(ROOT / "tests"), env.get("PYTHONPATH", "")]
    )
    out = tmp_path / "chaos.json"
    ok = subprocess.run(
        [sys.executable, "-m", "support.chaos.run", "--dry-run",
         "--scenario", "CH-01", "--run-dir", str(tmp_path), "--json-out", str(out)],
        cwd=str(ROOT), env=env, capture_output=True, text=True, timeout=60,
    )
    assert ok.returncode == 0, ok.stderr
    doc = json.loads(out.read_text(encoding="utf-8"))
    assert doc["scenarios"][0]["ok"] is True

    bad = subprocess.run(
        [sys.executable, "-m", "support.chaos.run", "--dry-run",
         "--scenario", "CH-01", "--set", "ejects=2"],
        cwd=str(ROOT), env=env, capture_output=True, text=True, timeout=60,
    )
    assert bad.returncode == 1
    assert "no-eject" in bad.stderr

    listed = subprocess.run(
        [sys.executable, "-m", "support.chaos.run", "--list"],
        cwd=str(ROOT), env=env, capture_output=True, text=True, timeout=60,
    )
    assert listed.returncode == 0
    ids = [s["id"] for s in json.loads(listed.stdout)]
    assert "CH-01" in ids and "CH-15" in ids
