"""EN-10 claims registry, ABBA judge, perf-path guard and freshness unit tests."""
from __future__ import annotations

import dataclasses
import datetime as dt
import json
import math
import random
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT / "ci") not in sys.path:
    sys.path.insert(0, str(ROOT / "ci"))

import abba  # noqa: E402
import check_claims  # noqa: E402
import nightly_freshness  # noqa: E402
import nightly_perf  # noqa: E402
import perf_guard  # noqa: E402

TODAY = dt.date(2026, 12, 29)


def _claim_doc(**over):
    base = {
        "id": "get-job",
        "metric": "throughput_bytes_per_s",
        "op": ">=",
        "value": 10.35,
        "unit": "GB/s",
        "gate": "GN-03",
        "status": "proven",
        "evidence": "proof/results/GN-03/get.json",
        "build_id": "abc123",
        "measured_at": "2026-12-20",
        "max_age_days": 90,
    }
    base.update(over)
    return {"claim": [base]}


def _evidence(root: Path, *, value=12.0, valid=True, build_id="abc123",
              measured_at="2026-12-20"):
    p = root / "proof" / "results" / "GN-03" / "get.json"
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(json.dumps({
        "valid": valid,
        "build_id": build_id,
        "measured_at": measured_at,
        "metrics": {"throughput_bytes_per_s": value},
    }), encoding="utf-8")


def _write(tmp_path, doc, readme="clean text\n"):
    root = tmp_path
    (root / "proof").mkdir(parents=True, exist_ok=True)
    (root / "README.md").write_text(readme, encoding="utf-8")
    cp = root / "proof" / "claims.toml"
    lines = []
    for c in doc["claim"]:
        lines.append("[[claim]]")
        for k, v in c.items():
            lines.append(f"{k} = {json.dumps(v)}")
        lines.append("")
    cp.write_text("\n".join(lines), encoding="utf-8")
    return root, cp


def test_en10_1_missing_evidence_is_red(tmp_path):
    root, cp = _write(tmp_path, _claim_doc())
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert any("证据文件不存在" in e for e in errors), errors


def test_en10_1_valid_evidence_passes(tmp_path):
    root, cp = _write(tmp_path, _claim_doc())
    _evidence(root)
    errors, warnings = check_claims.run(root, TODAY, cp, ["README.md"])
    assert errors == []
    assert warnings == []


def test_en10_1_expired_evidence_is_red(tmp_path):
    root, cp = _write(tmp_path, _claim_doc(measured_at="2026-08-01"))
    _evidence(root)
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert any("过期" in e for e in errors), errors


def test_en10_1_near_expiry_warns_but_passes(tmp_path):
    root, cp = _write(tmp_path, _claim_doc(measured_at="2026-10-10"))
    _evidence(root)
    errors, warnings = check_claims.run(root, TODAY, cp, ["README.md"])
    assert errors == []
    assert any("到期" in w for w in warnings), warnings


def test_en10_1_value_mismatch_is_red(tmp_path):
    root, cp = _write(tmp_path, _claim_doc())
    _evidence(root, value=9.0)
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert any("不满足" in e for e in errors), errors


def test_en10_1_unmarked_doc_line_is_red(tmp_path):
    root, cp = _write(tmp_path, _claim_doc(status="target", evidence="", build_id="",
                                          measured_at=""), readme="throughput is 10.35 GB/s\n")
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert any("未登记" in e for e in errors), errors


def test_en10_1_marked_claim_matches_value(tmp_path):
    doc = _claim_doc(status="target", evidence="", build_id="", measured_at="")
    root, cp = _write(tmp_path, doc,
                      readme="目标吞吐 10.35 GB/s <!-- claim: get-job -->\n")
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert errors == [], errors
    # Wrong numeric value on a claim-marked line is red.
    (root / "README.md").write_text("目标吞吐 9.00 GB/s <!-- claim: get-job -->\n", encoding="utf-8")
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert any("数值不符" in e for e in errors), errors


def test_en10_1_target_must_say_target_and_gib_is_not_gb(tmp_path):
    doc = _claim_doc(status="target", evidence="", build_id="", measured_at="")
    root, cp = _write(tmp_path, doc, readme="achieved 10.35 GB/s <!-- claim: get-job -->\n")
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert any("目标" in e for e in errors), errors
    (root / "README.md").write_text("目标 10.35 GiB/s <!-- claim: get-job -->\n", encoding="utf-8")
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert any("数值不符" in e for e in errors), errors


def test_en10_1_no_claim_marker_allows_historical_statement(tmp_path):
    root, cp = _write(tmp_path, _claim_doc(status="target", evidence="", build_id="",
                                          measured_at=""),
                      readme="historical test 5 ms <!-- no-claim: 历史记录，无归档证据 -->\n")
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert errors == [], errors


def test_en10_1_unit_conversion_and_unknown_ids(tmp_path):
    doc = _claim_doc(status="target", evidence="", build_id="", measured_at="")
    root, cp = _write(tmp_path, doc, readme="目标 10350 MB/s <!-- claim: get-job -->\n")
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert errors == [], errors
    (root / "README.md").write_text("目标 1 GB/s <!-- claim: nope -->\n", encoding="utf-8")
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert any("未知 claim id" in e for e in errors), errors


def test_en10_1_registry_structure_rejects_bad_gate_unit_duplicate(tmp_path):
    root, cp = _write(tmp_path, _claim_doc(gate="XX-99", unit="widgets"))
    _evidence(root)
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert any("gate" in e for e in errors) and any("unit" in e for e in errors)
    # Duplicate claim id is rejected explicitly.
    doc = _claim_doc(status="target", evidence="", build_id="", measured_at="")
    doc["claim"].append(dict(doc["claim"][0]))
    root2, cp2 = _write(tmp_path / "dup", doc)
    errors, _ = check_claims.run(root2, TODAY, cp2, ["README.md"])
    assert any("重复" in e and "get-job" in e for e in errors), errors


def test_c229_check_claims_narrow_exemption_and_no_claim_rules(tmp_path):
    doc = _claim_doc(status="target", evidence="", build_id="", measured_at="")
    root, cp = _write(tmp_path, doc, readme="historical 5 ms <!-- no-claim: ok -->\n")
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert any("no-claim 理由过短" in e for e in errors), errors
    (root / "README.md").write_text("historical 5 ms <!-- no-claim: 非性能/证明声明 -->\n", encoding="utf-8")
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert any("过于笼统" in e for e in errors), errors
    (root / "README.md").write_text(
        "all code-level items are implemented and checked by local gates; 99% <!-- no-claim: 本地状态摘要 -->\n",
        encoding="utf-8")
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert any("完成/验收类陈述" in e for e in errors), errors
    # Config-reference generated blocks are exempt but hand-written lines are not.
    docs = root / "docs"
    docs.mkdir()
    (docs / "config-reference.md").write_text(
        "<!-- BEGIN CONFIG SCHEMA -->\n| key | 5 GB/s |\n<!-- END CONFIG SCHEMA -->\n"
        "hand-written claim 15 GB/s\n", encoding="utf-8")
    (root / "README.md").write_text("clean\n", encoding="utf-8")
    errors, _ = check_claims.run(root, TODAY, cp,
                                 ["docs/config-reference.md", "README.md"])
    assert any("config-reference.md:4" in e for e in errors), errors
    (docs / "config-reference.md").write_text(
        "<!-- BEGIN CONFIG SCHEMA -->\n| key | 5 GB/s |\n<!-- END CONFIG SCHEMA -->\n"
        "目标 10.35 GB/s <!-- claim: get-job -->\n", encoding="utf-8")
    errors, _ = check_claims.run(root, TODAY, cp,
                                 ["docs/config-reference.md", "README.md"])
    assert errors == [], errors
    # The real repository passes with the narrowed exemption.
    real_errors, _ = check_claims.run(ROOT, dt.date(2026, 12, 31))
    assert real_errors == [], real_errors


def test_en10_9_target_records_but_proven_is_red(tmp_path):
    failing = {"valid": True, "build_id": "abc123", "measured_at": "2026-12-20",
               "metrics": {"throughput_bytes_per_s": 1.0}}
    root, cp = _write(tmp_path, _claim_doc(status="target", evidence="", build_id="",
                                          measured_at=""))
    _evidence(root, value=1.0)
    errors, _ = check_claims.run(root, TODAY, cp, ["README.md"])
    assert errors == []
    root2, cp2 = _write(tmp_path / "proven", _claim_doc(status="proven"))
    _evidence(root2, value=1.0)
    errors, _ = check_claims.run(root2, TODAY, cp2, ["README.md"])
    assert any("不满足" in e for e in errors), errors


@dataclasses.dataclass
class _Leg:
    side: str
    metrics: dict


def _simulate(cv: float, deg: float, limit: float, n: int, reps: int) -> dict:
    sigma = math.sqrt(math.log(1 + cv * cv))
    verdicts = {"red": 0, "green": 0, "inconclusive": 0}
    for seed in range(n):
        leg_rng = random.Random(1000 + seed)

        def run_leg(artifact, side, scn):
            return _Leg(side, {"tp": artifact[side] * math.exp(leg_rng.gauss(0, sigma))})

        scn = abba.Scenario(
            id=f"sim-{seed}", metric="tp", better="higher", limit=limit,
            rng=random.Random(5000 + seed), reps=reps,
        )
        verdict, _, _ = abba.judge(
            scn, {"A": 1.0, "B": 1.0}, {"A": 1.0, "B": 1.0 - deg}, run_leg,
            n0=6, step=2, nmax=12,
        )
        verdicts[verdict] += 1
    return verdicts


def test_en10_2_abba_synthetic_false_positive_and_detection():
    # CV 1.5%, limit 3%: A/A false red <= 0.1%; 5% degradation detected >= 99%.
    aa = _simulate(0.015, 0.0, 0.03, 1000, reps=200)
    five = _simulate(0.015, 0.05, 0.03, 1000, reps=200)
    assert aa["red"] <= 1, aa
    assert five["red"] >= 990, five


def test_c235_perf_guard_self_test_and_loom_assertions(monkeypatch):
    assert perf_guard.main(["--test"]) == 0
    # The self-test must return non-zero when a check regresses.
    monkeypatch.setattr(perf_guard, "check", lambda *a, **k: (True, "broken"))
    assert perf_guard.main(["--test"]) == 1
    robust = (ROOT / ".github" / "workflows" / "nightly-robust.yml").read_text(encoding="utf-8")
    assert "grep -Eq 'test result: ok\\. [1-9]' /tmp/loom-normal.log" in robust
    assert "error\\[E[0-9]" in robust
    assert "slot_lease_model.*FAILED" in robust
    assert "grep -Eq 'running [1-9][0-9]* test' /tmp/loom-normal.log" in robust
    assert "grep -Eq 'running [1-9][0-9]* test' /tmp/loom-planted.log" in robust


def test_en10_6_7_perf_guard():
    patterns = ["crates/kvs3-engine/src/"]
    read_path = ["crates/kvs3-engine/src/get.rs"]
    status = [{
        "context": "perf/abba",
        "state": "success",
        "creator": {"login": "github-actions[bot]"},
        "description": "patch-id abc123",
    }]
    ok, _ = perf_guard.check(read_path, patterns, [], "abc123")
    assert not ok
    ok, _ = perf_guard.check(read_path, patterns, status, "abc123")
    assert ok
    # Only syncing main (no perf path touched) keeps existing status irrelevant.
    ok, _ = perf_guard.check(["docs/install-deploy.md"], patterns, [], "abc123")
    assert ok
    # Changing a read path changes the patch-id; old status no longer matches.
    ok, _ = perf_guard.check(read_path, patterns, status, "def456")
    assert not ok
    # Non-bot statuses are ignored.
    forged = [dict(status[0], creator={"login": "someone"})]
    ok, _ = perf_guard.check(read_path, patterns, forged, "abc123")
    assert not ok
    # Test directories are exempt.
    ok, _ = perf_guard.check(["crates/kvs3-engine/src/tests/foo.rs"], patterns, [], "abc")
    assert ok
    # perf-exempt label acknowledged.
    ok, _ = perf_guard.check(read_path, patterns, [], "abc123", labels=["perf-exempt"])
    assert ok


def test_en10_gate_health_and_freshness():
    health = {
        "gates": {
            "GN-03": {"max_interval_hours": 48},
            "GN-04": {"max_interval_hours": 48, "paused_until": "2027-01-02T00:00:00+00:00"},
        }
    }
    now = dt.datetime(2026, 12, 29, 12, 0, tzinfo=dt.timezone.utc)
    fresh = {"gates": {"GN-03": {"last_success": "2026-12-29T00:00:00+00:00"}}}
    stale, warnings = nightly_freshness.evaluate(fresh, health, now)
    # GN-04 is paused; GN-03 is fresh.
    assert stale == [] and warnings == []
    old = {"gates": {"GN-03": {"last_success": "2026-12-20T00:00:00+00:00"}}}
    stale, _ = nightly_freshness.evaluate(old, health, now)
    assert any("GN-03" in s for s in stale)
    missing, warnings = nightly_freshness.evaluate({}, health, now)
    assert missing == [] and any("GN-03" in w for w in warnings)


def test_c230_nightly_perf_run_invokes_real_hot_binary(tmp_path):
    import os
    import stat
    hot = tmp_path / "hot"
    hot.write_text('''#!/usr/bin/env python3
import json, sys
cases = ["object_key", "key_id", "xxh3_256k", "sigv4_sign", "http_head",
         "presence_2048", "delta_apply_4096", "budget_grant", "completion_poll",
         "snapshot_decode_100k", "kvcat_claim_64", "kvcat_delta_merge"]
if len(sys.argv) > 1 and sys.argv[1] == "--list":
    print(json.dumps(cases)); raise SystemExit(0)
case = sys.argv[1]; n = int(sys.argv[2])
print(json.dumps({"schema": "kvs3-hot/1", "case": case, "n": n,
                  "allocs": n * 2, "alloc_bytes": n * 16,
                  "checksum": "0000000000000000"}))
''', encoding="utf-8")
    hot.chmod(hot.stat().st_mode | stat.S_IXUSR)
    out = tmp_path / "out"
    rc = nightly_perf.main(["--run", "GN-03", "--hot-bin", str(hot),
                            "--out-dir", str(out), "--n", "2"])
    assert rc == 0
    rec = json.loads((out / "gn03-hot.json").read_text(encoding="utf-8"))
    assert rec["schema"] == "kvs3-result/1" and rec["gate"] == "GN-03"
    assert rec["valid"] is True and rec["backend"] == "hot"
    assert len(rec["build_id"]) == 40
    assert rec["metrics"]["hot.key_id.allocs_per_op"]["value"] == 2.0
    assert rec["metrics"]["hot.key_id.alloc_bytes_per_op"]["value"] == 16.0
    assert "object_key" in rec["cases"] and "http_head" in rec["cases"]
    # Missing binary fails closed with an explicit error (not a stub success).
    rc = nightly_perf.main(["--run", "GN-03", "--hot-bin",
                            str(tmp_path / "missing-hot"),
                            "--out-dir", str(tmp_path / "out2")])
    assert rc == 78
    # Broken binary fails with a real error.
    bad = tmp_path / "bad-hot"
    bad.write_text("#!/bin/sh\nexit 3\n", encoding="utf-8")
    bad.chmod(bad.stat().st_mode | stat.S_IXUSR)
    assert nightly_perf.main(["--run", "GN-04", "--hot-bin", str(bad),
                              "--out-dir", str(tmp_path / "out3")]) == 1
    src = (ROOT / "ci" / "nightly_perf.py").read_text(encoding="utf-8")
    assert "not implemented" not in src
    # Workflows build the real hot binary before invoking --run.
    nperf = (ROOT / ".github" / "workflows" / "nightly-perf.yml").read_text(encoding="utf-8")
    assert nperf.count("cargo build --locked --release -p kvs3-bench --bin hot") >= 3
    assert "ci/nightly_perf.py --run GN-05" in nperf


def test_en10_perf_gate_freshness_meta_and_gate_enforcement(tmp_path):
    import subprocess
    import gate as gate_mod
    # Stale nightly gates make a perf-path PR red.
    ok, msg = perf_guard.check(
        ["crates/kvs3-engine/src/get.rs"], ["crates/kvs3-engine/src/"],
        [{"context": "perf/abba", "state": "success",
          "creator": {"login": "github-actions[bot]"}, "description": "abc123"}],
        "abc123", freshness_stale=["GN-03: stale 100h > 48h"])
    assert not ok and "freshness" in msg
    # CLI --not-pr writes a non-applicable verdict for gate.
    meta = tmp_path / "out" / "perf-gate.json"
    res = subprocess.run([sys.executable, str(ROOT / "ci" / "perf_guard.py"),
                          "--not-pr", "--out-json", str(meta)],
                         capture_output=True, text=True)
    assert res.returncode == 0, res.stderr
    doc = json.loads(meta.read_text(encoding="utf-8"))
    assert doc["schema"] == "kvs3-perf-gate/1" and doc["ok"] is True
    assert doc["applicable"] is False
    # CLI --changed-files/--statuses writes verdict.
    changed = tmp_path / "changed.txt"
    changed.write_text("crates/kvs3-engine/src/get.rs\n", encoding="utf-8")
    statuses = tmp_path / "statuses.json"
    statuses.write_text("[]", encoding="utf-8")
    meta2 = tmp_path / "out" / "perf-gate-fail.json"
    res = subprocess.run([sys.executable, str(ROOT / "ci" / "perf_guard.py"),
                          "--changed-files", str(changed), "--statuses", str(statuses),
                          "--patch-id", "abc", "--out-json", str(meta2)],
                         capture_output=True, text=True)
    assert res.returncode == 1
    doc2 = json.loads(meta2.read_text(encoding="utf-8"))
    assert doc2["applicable"] is True and doc2["ok"] is False
    # gate.py enforces the perf metadata from result-lint when enabled.
    results = tmp_path / "results"
    (results / "result-lint").mkdir(parents=True)
    (results / "result-lint" / "perf-gate.json").write_text(
        json.dumps({"schema": "kvs3-perf-gate/1", "ok": False,
                    "message": "PR touches performance paths"}), encoding="utf-8")
    cfg = {"jobs": {"lint": {}}, "perf": {"enabled": True, "meta": "perf-gate.json"}}
    errs = gate_mod.check(cfg, {"lint": {"result": "success"}}, results, tmp_path,
                          dt.date(2026, 12, 30), check_workflow=False)
    assert any("perf" in e for e in errs), errs
    (results / "result-lint" / "perf-gate.json").unlink()
    errs = gate_mod.check(cfg, {"lint": {"result": "success"}}, results, tmp_path,
                          dt.date(2026, 12, 30), check_workflow=False)
    assert any("perf" in e and "缺" in e for e in errs), errs
    # nightly_freshness writes a status file for perf_guard.
    health = tmp_path / "health.toml"
    health.write_text('[gates.GN-03]\nmax_interval_hours = 48\n', encoding="utf-8")
    fresh = tmp_path / "fresh.json"
    fresh.write_text(json.dumps({"gates": {"GN-03": {
        "last_success": "2026-12-29T20:00:00Z"}}}), encoding="utf-8")
    status = tmp_path / "status.json"
    rc = nightly_freshness.main([
        "--freshness", str(fresh), "--health", str(health),
        "--now", "2026-12-30T00:00:00+00:00", "--status-file", str(status)])
    assert rc == 0
    assert json.loads(status.read_text(encoding="utf-8"))["stale"] == []
    stale_fresh = tmp_path / "stale.json"
    stale_fresh.write_text(json.dumps({"gates": {"GN-03": {
        "last_success": "2026-12-20T00:00:00Z"}}}), encoding="utf-8")
    status2 = tmp_path / "status2.json"
    rc = nightly_freshness.main([
        "--freshness", str(stale_fresh), "--health", str(health),
        "--now", "2026-12-30T00:00:00+00:00", "--strict",
        "--status-file", str(status2)])
    assert rc == 1
    assert json.loads(status2.read_text(encoding="utf-8"))["stale"]
