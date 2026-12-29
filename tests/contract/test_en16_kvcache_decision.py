"""EN-16 decision report contract (GP-11): five thresholds + explicit non-run markers."""
from __future__ import annotations

import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SPIKE = ROOT / "proof" / "spikes" / "kvcache-engine"


def test_report_has_all_five_thresholds_with_rounds_and_commands():
    text = (SPIKE / "REPORT.md").read_text(encoding="utf-8")
    for tid in ("T1", "T2", "T3", "T4", "T5"):
        row = next((ln for ln in text.splitlines() if ln.startswith(f"| {tid} ")), None)
        assert row is not None, f"missing threshold row {tid}"
        cols = [c.strip() for c in row.strip("|").split("|")]
        assert len(cols) >= 7, f"{tid} row must include measured/rounds/evidence columns"
        assert cols[4], f"{tid} missing measured cell"
        assert cols[5], f"{tid} missing rounds cell"
        assert cols[6], f"{tid} missing evidence/command cell"
    assert "复现命令" in text
    assert "不采用" in text
    assert "未运行" in text
    # No fabricated positive measured result.
    assert not re.search(r"实测值[^\n]*d+\s*(GB/s|ms|%)", text)


def test_results_json_is_marked_not_measured():
    doc = json.loads((SPIKE / "results.json").read_text(encoding="utf-8"))
    assert doc["schema"] == "kvs3-en16-results/1"
    assert doc["measured"] is False
    assert doc["status"] == "static-analysis-only"
    assert set(doc["thresholds"]) == {"T1", "T2", "T3", "T4", "T5"}
    for tid, entry in doc["thresholds"].items():
        assert entry["measured"] is None, tid
        assert entry["rounds"] == [], tid
        assert entry["verdict"] == "not-run", tid
        assert entry["pass_condition"], tid


def test_env_json_records_source_evidence():
    doc = json.loads((SPIKE / "env.json").read_text(encoding="utf-8"))
    assert doc["rustfs"]["version"] == "1.1.0"
    assert doc["rustfs"]["hit-promotion-in-source"] is False
    assert len(doc["source_refs"]) >= 5
