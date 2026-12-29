"""EN-23 SLO/monitoring generator, metrics and runbook contract tests."""
from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "ci"))
import check_monitoring  # noqa: E402
import gen_slo_rules  # noqa: E402


def test_en23_1_generated_rules_in_sync_and_metrics_known():
    assert check_monitoring.check(ROOT) == []
    mon = ROOT / "deploy" / "monitoring"
    cfg = gen_slo_rules.load_cfg(mon / "slo.toml")
    assert len(cfg["slo"]) == 6
    metrics = check_monitoring._tier_metrics(ROOT) | check_monitoring._kvcat_metrics(ROOT)
    assert "vllm:kv_offload_rustfs_cold_hit_requests_total" in metrics
    assert "kvs3_kvcat_http_request_seconds_bucket" in metrics
    alerts = (mon / "alerts.yml").read_text(encoding="utf-8")
    for name in ("Kvs3NoWriter", "Kvs3SloBurnFast", "Kvs3SloBurnMedium",
                 "Kvs3SloBurnSlow", "Kvs3SloRequestFailures", "Kvs3SloWriteBudget"):
        assert f"- alert: {name}" in alerts


def test_en23_burn_thresholds_and_time_scale():
    cfg = gen_slo_rules.load_cfg(ROOT / "deploy" / "monitoring" / "slo.toml")
    alerts = gen_slo_rules.generate(cfg, scale=1.0)["alerts.yml"]
    # claim_latency: target 0.99 -> error budget 0.01; fast 14.4*0.01 = 0.144
    assert "0.144" in alerts
    # medium 6*0.01=0.06, slow 1*0.01=0.01
    assert "0.06" in alerts
    assert "[3d]" in alerts and "> 0.01" in alerts
    ordinary = gen_slo_rules.generate(cfg, scale=1.0)["alerts.yml"]
    scaled = gen_slo_rules.generate(cfg, scale=60.0)["alerts.yml"]
    assert "[1h]" in ordinary and "[1m]" in scaled
    assert "[5m]" in ordinary and "[5s]" in scaled
    assert "[3d]" in ordinary and "[72m]" in scaled  # 3d/60 = 72m
    # SLI 1m rate window must not be scaled.
    rules_scaled = gen_slo_rules.generate(cfg, scale=60.0)["rules.yml"]
    assert "[1m]" in rules_scaled


def test_en23_3_dashboards_and_rollout_gates():
    mon = ROOT / "deploy" / "monitoring"
    for name in ("benefit", "link", "correctness", "health"):
        doc = json.loads((mon / "dashboards" / f"{name}.json").read_text(encoding="utf-8"))
        assert doc["title"] and len(doc["panels"]) >= 3
    gates = (mon / "rollout-gates.yml").read_text(encoding="utf-8")
    assert gates.count("- alert: Kvs3Rollback") == 6
    assert 'gate: "rollback"' in gates


def test_en23_5_runbook_anchors_have_three_sections():
    cfg = gen_slo_rules.load_cfg(ROOT / "deploy" / "monitoring" / "slo.toml")
    anchors = {s["runbook"] for s in cfg["slo"]}
    anchors |= {a["runbook"] for a in cfg["alert"]}
    anchors |= {a["runbook"] for a in cfg["rollout_gate"]}
    assert check_monitoring.check_runbook(ROOT, anchors) == []
    text = (ROOT / "docs" / "ops-runbook.md").read_text(encoding="utf-8")
    # Removing a section makes monitoring check fail (EN23-5).
    assert "rb-slo-claim-latency" in text.lower()
