"""EN-33 conditional feature matrix/placeholders/tamper coverage."""
from __future__ import annotations

import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def test_en33_conditional_matrix_defaults_off_and_not_run():
    doc = tomllib.loads((ROOT / "deploy" / "conditional-matrix.toml").read_text(encoding="utf-8"))
    feats = {f["name"]: f for f in doc["feature"]}
    assert set(feats) == {"seg2", "rdma", "mac_v2"}
    for name, f in feats.items():
        assert f["default"] == "off"
        assert f["status"] == "not-run"
        assert f["evidence"] and f["rollout"] and f["rollback"], name
    assert "<=10" in feats["seg2"]["rollback"] or "10 min" in feats["seg2"]["rollback"]
    assert "30" in feats["rdma"]["rollback"] or "10 min" in feats["rdma"]["rollback"]


def test_en33_ch18_fleet_and_tamper_cases():
    fleet = tomllib.loads((ROOT / "tests" / "real" / "conditional" / "fleet-r5.5.toml").read_text(encoding="utf-8"))
    assert fleet["status"] == "not-run"
    assert len(fleet["instance"]) == 8
    inst = {i["id"]: i for i in fleet["instance"]}
    assert inst[8]["release"] == "R5.4" and inst[8]["start_after_first_segment"] is True
    assert inst[7]["mac_v2"] == "require"
    assert inst[5]["transport"] == "rdma"
    tamper = tomllib.loads((ROOT / "tests" / "real" / "conditional" / "tamper_cases.toml").read_text(encoding="utf-8"))
    assert tamper["status"] == "not-run"
    assert len(tamper["case"]) == 22
    groups = {}
    for c in tamper["case"]:
        groups[c["group"]] = groups.get(c["group"], 0) + 1
    assert groups == {"seg-index": 6, "seg-content": 6, "mac": 6, "rdma": 4}
    assert not list((ROOT / "proof" / "conditional").glob("*/ROLL.json"))
