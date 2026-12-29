"""EN-32 GA evidence matrix regression tests (synthetic fixtures)."""
from __future__ import annotations

import datetime as dt
import importlib.util
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("ga_report", ROOT / "ci" / "ga_report.py")
ga = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(ga)
TODAY = dt.date(2026, 12, 29)
VERSION = "0.5.4"
BUILD = "a" * 40


def _setup(root: Path, *, claim_status="proven", measured="2026-12-20",
           claim_build=BUILD, evidence_build=BUILD):
    (root / "proof" / "results").mkdir(parents=True)
    (root / "proof" / "results" / "gn.json").write_text(json.dumps({
        "valid": True, "build_id": evidence_build,
        "metrics": {"throughput_bytes_per_s": 12.0},
    }), encoding="utf-8")
    (root / "proof" / "claims.toml").write_text(
        "[[claim]]\n"
        "id = \"get-job\"\n"
        "metric = \"throughput_bytes_per_s\"\n"
        "op = \">=\"\n"
        "value = 10.35\n"
        "unit = \"GB/s\"\n"
        "gate = \"GN-03\"\n"
        f"status = \"{claim_status}\"\n"
        "evidence = \"proof/results/gn.json\"\n"
        f"build_id = \"{claim_build}\"\n"
        f"measured_at = \"{measured}\"\n"
        "max_age_days = 90\n",
        encoding="utf-8")
    (root / "proof" / "red").mkdir(parents=True)
    (root / "proof" / "red" / "index.toml").write_text(
        '[[red]]\nrc="RC-1"\nstate="green"\n', encoding="utf-8")
    (root / "ci").mkdir(parents=True)
    (root / "ci" / "skip-allowlist.toml").write_text("allow = []\n", encoding="utf-8")
    gdir = root / "proof" / "ga" / VERSION
    (gdir / "soak").mkdir(parents=True)
    (gdir / "drills").mkdir(parents=True)
    for name in ("gates.json", "release.json"):
        (gdir / name).write_text("{}", encoding="utf-8")
    for name in ("open-issues.md", "DECISION.md"):
        (gdir / name).write_text("ok\n", encoding="utf-8")
    return root


def test_en32_1_clean_evidence_passes_and_writes_index(tmp_path):
    root = _setup(tmp_path)
    errors, rows = ga.check_evidence(root, VERSION, BUILD, TODAY)
    assert errors == [], errors
    out = ga.write_index(root, VERSION, BUILD, rows)
    doc = json.loads(out.read_text(encoding="utf-8"))
    assert doc["candidate_build_id"] == BUILD and doc["kpis"][0]["id"] == "get-job"


def test_en32_1_missing_expired_and_wrong_build_fail(tmp_path):
    root = _setup(tmp_path, claim_status="target")
    errors, _ = ga.check_evidence(root, VERSION, BUILD, TODAY)
    assert any("not proven" in e for e in errors), errors
    root2 = _setup(tmp_path / "expired", measured="2026-08-01")
    errors, _ = ga.check_evidence(root2, VERSION, BUILD, TODAY)
    assert any("expired" in e for e in errors), errors
    root3 = _setup(tmp_path / "build", evidence_build="b" * 40)
    errors, _ = ga.check_evidence(root3, VERSION, BUILD, TODAY)
    assert any("build_id mismatch" in e for e in errors), errors


def test_en32_missing_matrix_file_and_open_red_fail(tmp_path):
    root = _setup(tmp_path)
    (root / "proof" / "ga" / VERSION / "DECISION.md").unlink()
    errors, _ = ga.check_evidence(root, VERSION, BUILD, TODAY)
    assert any("DECISION.md" in e for e in errors), errors
    root2 = _setup(tmp_path / "red")
    (root2 / "proof" / "red" / "index.toml").write_text(
        '[[red]]\nrc="RC-9"\nstate="red"\n', encoding="utf-8")
    errors, _ = ga.check_evidence(root2, VERSION, BUILD, TODAY)
    assert any("RC-9" in e for e in errors), errors
