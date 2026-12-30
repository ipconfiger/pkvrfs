#!/usr/bin/env python3
"""Mechanically verify the code-review archive consistency at HEAD c207e92."""
from __future__ import annotations

import glob
import json
import sys
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def load(path: Path):
    return json.loads(path.read_text(encoding="utf-8"))


def main() -> int:
    errors: list[str] = []
    raw_files = sorted((ROOT / "raw").glob("reviewer-*.json"))
    if len(raw_files) != 20:
        errors.append(f"expected 20 raw reviewer json files, got {len(raw_files)}")
    raw_ids: list[str] = []
    for f in raw_files:
        d = load(f)
        rid = d.get("reviewer", "")
        for i, finding in enumerate(d.get("findings", []), 1):
            fid = f"{rid}-F{i}"
            if not finding.get("title") or not finding.get("claim") or not finding.get("evidence"):
                errors.append(f"raw finding missing required fields: {fid}")
            raw_ids.append(fid)
    raw_set = set(raw_ids)
    if len(raw_set) != len(raw_ids):
        errors.append("duplicate raw finding ids")

    stage1 = load(ROOT / "dedupe" / "stage1_claims.json")
    stage1_ids = [c["id"] for c in stage1]
    if len(stage1_ids) != len(set(stage1_ids)):
        errors.append("duplicate stage1 claim ids")
    stage_ids_from_findings: list[str] = []
    for c in stage1:
        for sid in c.get("source_findings", []):
            stage_ids_from_findings.append(sid)
    if Counter(stage_ids_from_findings) != Counter(raw_ids):
        errors.append(
            "stage1 source_findings coverage mismatch: "
            f"missing={len(raw_set - set(stage_ids_from_findings))} "
            f"extra={len(set(stage_ids_from_findings) - raw_set)}"
        )

    deduped = load(ROOT / "dedupe" / "claims_deduped.json")
    deduped_ids = [c["id"] for c in deduped]
    if len(deduped_ids) != len(set(deduped_ids)):
        errors.append("duplicate deduped claim ids")
    source_claim_ids: list[str] = []
    source_finding_ids: list[str] = []
    for c in deduped:
        source_claim_ids.extend(c.get("source_claim_ids", []))
        source_finding_ids.extend(c.get("source_findings", []))
        if not c.get("source_claim_ids") or not c.get("source_findings"):
            errors.append(f"deduped claim missing provenance: {c.get('id')}")
    if Counter(source_claim_ids) != Counter(stage1_ids):
        errors.append(
            "deduped source_claim_ids coverage mismatch: "
            f"missing={len(set(stage1_ids) - set(source_claim_ids))} "
            f"extra={len(set(source_claim_ids) - set(stage1_ids))}"
        )
    if Counter(source_finding_ids) != Counter(raw_ids):
        errors.append(
            "deduped source_findings coverage mismatch: "
            f"missing={len(raw_set - set(source_finding_ids))} "
            f"extra={len(set(source_finding_ids) - raw_set)}"
        )

    verdicts = load(ROOT / "fact_audit" / "verdicts.json")
    if set(verdicts) != set(deduped_ids):
        errors.append(
            f"verdict coverage mismatch: missing={len(set(deduped_ids)-set(verdicts))} "
            f"extra={len(set(verdicts)-set(deduped_ids))}"
        )
    allowed_verdicts = {"CONFIRMED", "PARTIAL", "REJECTED"}
    allowed_sev = {"critical", "high", "medium", "low", "none"}
    for cid, v in verdicts.items():
        if v.get("verdict") not in allowed_verdicts:
            errors.append(f"bad verdict for {cid}: {v.get('verdict')}")
        if v.get("severity_assessment") not in allowed_sev:
            errors.append(f"bad severity for {cid}: {v.get('severity_assessment')}")
        if not v.get("fact_check") or not v.get("evidence"):
            errors.append(f"missing fact_check/evidence for {cid}")

    summary_path = ROOT / "SUMMARY.json"
    summary = load(summary_path) if summary_path.is_file() else {}
    verdict_counts = Counter(v["verdict"] for v in verdicts.values())
    sev_after = Counter(v["severity_assessment"] for v in verdicts.values())
    sev_orig = Counter(c["severity"] for c in deduped)
    expected = {
        "raw_reviewers": 20,
        "raw_findings": len(raw_ids),
        "stage1_claims": len(stage1),
        "deduped_claims": len(deduped),
        "verdicts": len(verdicts),
        "verdict_counts": dict(verdict_counts),
        "severity_original": dict(sev_orig),
        "severity_after_audit": dict(sev_after),
    }
    if summary:
        for k, v in expected.items():
            if summary.get(k) != v:
                errors.append(f"SUMMARY.json {k}={summary.get(k)!r} != {v!r}")

    report = {
        "ok": not errors,
        "errors": errors,
        "metrics": expected,
        "files": {
            "raw_reviewers": len(raw_files),
            "fact_audit_verdict_files": len(list((ROOT / "fact_audit").glob("F*.json"))),
            "dedupe_files": len(list((ROOT / "dedupe").glob("*.json"))),
        },
    }
    out = ROOT / "support" / "audit_checks.json"
    out.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0 if not errors else 1


if __name__ == "__main__":
    raise SystemExit(main())
