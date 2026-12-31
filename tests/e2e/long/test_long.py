"""Deterministic GN-11 long/soak model tests (short CI mode by default)."""
from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tests.e2e.long import runner  # noqa: E402


def test_kpi10_prefix_reuse_deterministic_short():
    res = runner.kpi10_prefix_reuse(prefixes=1_000)
    assert res["ok"] is True
    assert res["primary_rows_max"] <= res["primary_capacity"] <= 100
    assert res["second_occurrence_cold"] >= 900


def test_kpi48_retention_window_boundary():
    res = runner.kpi48_retention_reuse()
    assert res["early_cold_hit"] is True
    assert res["late_cold_hit"] is False


def test_kpi11_rate_limited_replay_completes_within_budget():
    res = runner.kpi11_rate_limited_replay(bytes_total=1024 * 1024,
                                            rate_bps=512 * 1024,
                                            step_s=0.05)
    assert res["replayed_bytes"] == 1024 * 1024
    assert res["within_rate_budget"] is True
    assert res["elapsed_s"] > 0


def test_long_runner_cli_short_exits_zero(tmp_path):
    out = tmp_path / "long.json"
    res = subprocess.run(
        [sys.executable, "-m", "tests.e2e.long.runner", "--short", "--out", str(out)],
        cwd=str(ROOT), capture_output=True, text=True, timeout=60,
        env={"PYTHONPATH": str(ROOT), "PATH": "/usr/bin:/bin"},
    )
    assert res.returncode == 0, res.stderr
    doc = json.loads(out.read_text(encoding="utf-8"))
    assert doc["mode"] == "short"
    assert [s["kpi"] for s in doc["scenarios"]] == ["KPI-10", "KPI-48", "KPI-11"]
    assert all(s["ok"] for s in doc["scenarios"])
