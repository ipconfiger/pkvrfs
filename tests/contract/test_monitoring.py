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


def test_en23_read_retries_alert_uses_emitted_series_and_matching_labels():
    import datetime as dt
    cfg = gen_slo_rules.load_cfg(ROOT / "deploy" / "monitoring" / "slo.toml")
    alert = next(a for a in cfg["alert"] if a["name"] == "Kvs3ReadRetries")
    expr = alert["expr"]
    assert "get_retries_total" in expr
    assert "requests_total" not in expr
    assert "request_seconds_count" in expr
    assert 'op="get"' in expr
    # Both sides are aggregated so the binary comparison matches on an empty
    # label set instead of failing to match {reason} against {op,result}.
    assert expr.count("sum(") >= 2
    assert "reason=" not in expr
    # The denominator is genuinely emitted by the tier for GET requests.
    tier = (ROOT / "python" / "kvs3" / "vllm_tier.py").read_text(encoding="utf-8")
    assert '_metrics.observe("request_seconds", {"op": "get"}' in tier
    engine = (ROOT / "crates" / "kvs3-engine" / "src" / "lib.rs").read_text(encoding="utf-8")
    assert "get_retries_total:" in engine
    metrics = check_monitoring._tier_metrics(ROOT)
    assert "vllm:kv_offload_rustfs_get_retries_total" in metrics
    assert "vllm:kv_offload_rustfs_request_seconds_count" in metrics
    # Original broken comparison (no sum, mismatched labels) is rejected by the
    # label-matcher check.
    labels = check_monitoring._tier_metric_labels(ROOT)
    errors = check_monitoring.check_label_matchers(
        "alerts.yml",
        'rate(vllm:kv_offload_rustfs_get_retries_total{op="get"}[5m])',
        labels,
    )
    assert any("get_retries_total" in e and "op" in e for e in errors), errors
    assert check_monitoring.check_label_matchers(
        "alerts.yml",
        'sum(rate(vllm:kv_offload_rustfs_request_seconds_count{op="get"}[5m]))',
        labels,
    ) == []


def test_en23_pending_metrics_require_unexpired_dates():
    import datetime as dt
    today = dt.date(2026, 12, 30)
    pending = (ROOT / "deploy" / "monitoring" / "pending-metrics.toml").read_text(encoding="utf-8")
    import tomllib
    doc = tomllib.loads(pending)
    assert "expires" in pending or not doc.get("pending", [])
    for entry in doc.get("pending", []):
        assert entry.get("expires"), entry["metric"]
        assert dt.date.fromisoformat(entry["expires"]) >= today
    # Missing/expired expiry is an error, and pending cannot back an SLO.
    import tempfile
    with tempfile.TemporaryDirectory() as td:
        root = Path(td)
        (root / "deploy" / "monitoring").mkdir(parents=True)
        (root / "python" / "kvs3").mkdir(parents=True)
        (root / "crates" / "kvs3-engine" / "src").mkdir(parents=True)
        (root / "ci").mkdir()
        # Minimal copies of the files check() reads.
        for rel in ("deploy/monitoring/slo.toml", "deploy/monitoring/pending-metrics.toml",
                    "deploy/monitoring/rules.yml", "deploy/monitoring/alerts.yml",
                    "deploy/monitoring/rollout-gates.yml", "deploy/monitoring/external-metrics.txt",
                    "python/kvs3/metrics.py", "crates/kvs3-engine/src/lib.rs",
                    "crates/kvs3-kvcat/src/state.rs", "crates/kvs3-kvcat/src/metrics.rs",
                    "ci/gen_slo_rules.py", "docs/ops-runbook.md"):
            src = ROOT / rel
            if src.is_file():
                dst = root / rel
                dst.parent.mkdir(parents=True, exist_ok=True)
                dst.write_text(src.read_text(encoding="utf-8"), encoding="utf-8")
        # Missing expires -> error.
        (root / "deploy" / "monitoring" / "pending-metrics.toml").write_text(
            'schema = 1\n[[pending]]\nmetric = "kvs3_kvcat_lease_state"\n', encoding="utf-8")
        errors = check_monitoring.check(root, today)
        assert any("expires" in e for e in errors), errors
        # Expired entry -> error.
        (root / "deploy" / "monitoring" / "pending-metrics.toml").write_text(
            'schema = 1\n[[pending]]\nmetric = "kvs3_kvcat_lease_state"\n'
            'expires = "2026-01-01"\n', encoding="utf-8")
        errors = check_monitoring.check(root, today)
        assert any("expired" in e for e in errors), errors


def test_en23_5_runbook_anchors_have_three_sections():
    cfg = gen_slo_rules.load_cfg(ROOT / "deploy" / "monitoring" / "slo.toml")
    anchors = {s["runbook"] for s in cfg["slo"]}
    anchors |= {a["runbook"] for a in cfg["alert"]}
    anchors |= {a["runbook"] for a in cfg["rollout_gate"]}
    assert check_monitoring.check_runbook(ROOT, anchors) == []
    text = (ROOT / "docs" / "ops-runbook.md").read_text(encoding="utf-8")
    # Removing a section makes monitoring check fail (EN23-5).
    assert "rb-slo-claim-latency" in text.lower()
