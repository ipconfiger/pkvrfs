"""EN-31 lost-field detection and drill script contracts."""
from __future__ import annotations

import json
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def test_en31_2_3_lost_fields_detects_old_fields_and_allows_known_loss():
    before = {
        "objects": {
            "kv/aa/x.kv": {
                "durability": "temp", "seg": "seg/1", "mac": "deadbeef",
                "state_id": "s1", "mod_seq": 7, "len": 128,
            }
        },
        "meta": {"seq": 9},
    }
    after_full = json.loads(json.dumps(before))
    after_full["objects"]["kv/aa/x.kv"]["mod_seq"] = 0
    after_partial = json.loads(json.dumps(before))
    after_partial["objects"]["kv/aa/x.kv"].pop("durability")
    after_partial["objects"]["kv/aa/x.kv"].pop("seg")
    after_partial["objects"]["kv/aa/x.kv"]["mac"] = ""
    after_partial["objects"]["kv/aa/x.kv"]["state_id"] = ""
    after_partial["objects"]["kv/aa/x.kv"]["mod_seq"] = 0
    from scripts.compat import lost_fields as lf
    lost = lf.lost_fields(before, after_partial, {})
    joined = " ".join(lost)
    for field in ("durability", "seg", "mac", "state_id"):
        assert field in joined, lost
    assert lf.lost_fields(before, after_full, {"objects.<key>.mod_seq"}) == []
    assert lf.lost_fields(before, after_partial,
                          {"objects.<key>.durability": "v1 format", "objects.<key>.seg": "v1",
                           "objects.<key>.mac": "v1", "objects.<key>.state_id": "v1",
                           "objects.<key>.mod_seq": "v1"}) == []


def test_en31_drill_scripts_dry_run_and_records(tmp_path):
    for script, extra in (
        ("manifest_restore.sh", ["--ns", "kv-tier1"]),
        ("export_v1.sh", ["--ns", "kv-tier1"]),
        ("rebuild.sh", []),
        ("rollback_l2.sh", []),
    ):
        out = tmp_path / f"{script}.json"
        env = {"PATH": "/usr/bin:/bin", "PREV_GENERATION": "1",
               "CANDIDATE_TAG": "kvs3:cand", "PREVIOUS_TAG": "kvs3:prev"}
        import os
        r = subprocess.run(
            ["bash", str(ROOT / "scripts" / "drills" / script), "--dry-run",
             "--out", str(out), *extra],
            capture_output=True, text=True, env={**os.environ, **env},
            cwd=str(ROOT),
        )
        assert r.returncode == 0, (script, r.stderr)
        doc = json.loads(out.read_text(encoding="utf-8"))
        assert doc["schema"] == "kvs3-drill/1"
        assert doc["status"] == "dry-run"
        assert doc["limit_seconds"] > 0
        assert doc["commands"]
    # rollback_l2 real path marks not-run instead of faking success.
    out = tmp_path / "real-d4.json"
    r = subprocess.run(
        ["bash", str(ROOT / "scripts" / "drills" / "rollback_l2.sh"), "--out", str(out)],
        capture_output=True, text=True,
        env={"PATH": "/usr/bin:/bin", "CANDIDATE_TAG": "a", "PREVIOUS_TAG": "b"},
        cwd=str(ROOT),
    )
    assert r.returncode == 1
    doc = json.loads(out.read_text(encoding="utf-8"))
    assert doc["status"] == "not-run" and doc["passed"] is False


def test_en31_versions_toml_and_runbook_sections():
    import tomllib
    doc = tomllib.loads((ROOT / "scripts" / "compat" / "versions.toml").read_text(encoding="utf-8"))
    assert doc["version"][0]["status"] == "not-built"
    runbook = (ROOT / "docs" / "ops-runbook.md").read_text(encoding="utf-8")
    for heading in ("### D-1", "### D-2", "### D-3", "### D-4"):
        assert heading in runbook
    matrix = (ROOT / "docs" / "upgrade-rollback-matrix.md").read_text(encoding="utf-8")
    assert "not-run" in matrix and "C-06" in matrix and "D-1" in matrix
