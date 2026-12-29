#!/usr/bin/env python3
"""Generate Prometheus SLO rules, alerts, rollout gates and dashboards (EN-23).

Single source: deploy/monitoring/slo.toml.  `--check` fails when committed
generated files differ from the generator output; `--write` refreshes them.
`--time-scale N` scales only burn-rate windows and `for` (1m SLI rate windows
and scrape interval stay unscaled, matching the drill design).
"""
from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MON = ROOT / "deploy" / "monitoring"
OUT_FILES = ("rules.yml", "alerts.yml", "rollout-gates.yml", "prometheus.yml")


def _yaml_str(s: str) -> str:
    return json.dumps(s, ensure_ascii=False)


def parse_duration(text: str) -> int:
    m = re.fullmatch(r"(\d+(?:\.\d+)?)(ms|s|m|h|d)", str(text).strip())
    if not m:
        raise ValueError(f"bad duration {text!r}")
    n = float(m.group(1))
    unit = m.group(2)
    factor = {"ms": 0.001, "s": 1, "m": 60, "h": 3600, "d": 86400}[unit]
    return int(round(n * factor))


def format_duration(seconds: float) -> str:
    sec = max(1, int(round(seconds)))
    if sec % 86400 == 0:
        return f"{sec // 86400}d"
    if sec % 3600 == 0:
        return f"{sec // 3600}h"
    if sec % 60 == 0:
        return f"{sec // 60}m"
    return f"{sec}s"


def scale_duration(text: str, scale: float) -> str:
    if scale == 1:
        return str(text)
    # Minimum 5 s (one scrape) for alert windows/for.
    return format_duration(max(5, parse_duration(text) / scale))


def _burn_alerts(slo: dict, cfg: dict, scale: float) -> list[dict]:
    kind = slo["kind"]
    if kind not in ("event_ratio", "time_ratio"):
        return []
    burn = cfg["burn"]
    budget = max(1e-9, 1.0 - float(slo["target"]))
    levels = [
        ("Fast", "P1", burn["fast_rate"], burn["fast_long"], burn["fast_short"], burn["fast_for"]),
        ("Medium", "P1", burn["medium_rate"], burn["medium_long"], burn["medium_short"], burn["medium_for"]),
        ("Slow", "P2", burn["slow_rate"], burn["slow_long"], burn["slow_short"], burn["slow_for"]),
    ]
    out = []
    for name, severity, rate, long_w, short_w, for_w in levels:
        lw = scale_duration(long_w, scale)
        sw = scale_duration(short_w, scale)
        fw = scale_duration(for_w, scale)
        threshold = float(rate) * budget
        base = f'kvs3:slo_bad:bool{{slo="{slo["name"]}"}}'
        parts = [
            f"avg_over_time({base}[{lw}]) > {threshold:.6g}",
            f"avg_over_time({base}[{sw}]) > {threshold:.6g}",
        ]
        if kind == "event_ratio" and slo.get("event_counter"):
            parts.append(
                f'sum(increase({slo["event_counter"]}[{lw}])) >= 100'
            )
        out.append({
            "alert": f"Kvs3SloBurn{name}",
            "expr": "\n  and ".join(parts),
            "for": fw,
            "labels": {"severity": severity, "slo": slo["name"]},
            "annotations": {
                "summary": f"{slo['title']} burn rate {rate}x exceeded",
                "runbook_url": f"docs/ops-runbook.md#{slo['runbook']}",
            },
        })
    return out


def generate(cfg: dict, scale: float = 1.0) -> dict[str, str]:
    rules_docs = []
    record_rules = []
    for slo in cfg.get("slo", []):
        record_rules.append({
            "record": "kvs3:slo_bad:bool",
            "labels": {"slo": slo["name"]},
            "expr": slo["bad_expr"],
        })
    rules_docs.append("groups:\n  - name: kvs3-slo\n    rules:")
    for rec in record_rules:
        rules_docs.append(f"      - record: {rec['record']}")
        rules_docs.append(f"        expr: {_yaml_str(rec['expr'])}")
        rules_docs.append("        labels:")
        for k, v in rec["labels"].items():
            rules_docs.append(f"          {k}: {_yaml_str(v)}")
    rules_yml = "\n".join(rules_docs) + "\n"

    alerts = []
    for slo in cfg.get("slo", []):
        if slo["kind"] == "failures":
            alerts.append({
                "alert": "Kvs3SloRequestFailures",
                "expr": slo["bad_expr"],
                "for": "1m",
                "labels": {"severity": "P1", "slo": slo["name"]},
                "annotations": {
                    "summary": slo["title"],
                    "runbook_url": f"docs/ops-runbook.md#{slo['runbook']}",
                },
            })
        elif slo["kind"] == "budget":
            budget = cfg["write_budget_bytes_30d"]
            alerts.append({
                "alert": "Kvs3SloWriteBudget",
                "expr": f"increase(kvs3_kvcat_write_bytes_total[6h]) * 120 > 1.2 * {budget}",
                "for": "1m",
                "labels": {"severity": "P2", "slo": slo["name"]},
                "annotations": {
                    "summary": slo["title"],
                    "runbook_url": f"docs/ops-runbook.md#{slo['runbook']}",
                },
            })
        else:
            alerts.extend(_burn_alerts(slo, cfg, scale))
    for a in cfg.get("alert", []):
        alerts.append({
            "alert": a["name"],
            "expr": a["expr"],
            "for": scale_duration(a.get("for", "1m"), scale),
            "labels": {"severity": a.get("severity", "P2")},
            "annotations": {
                "summary": a["name"],
                "runbook_url": f"docs/ops-runbook.md#{a['runbook']}",
            },
        })
    lines = ["groups:", "  - name: kvs3-alerts", "    rules:"]
    for a in alerts:
        lines.append(f"      - alert: {a['alert']}")
        expr_lines = a["expr"].splitlines()
        lines.append(f"        expr: {_yaml_str(expr_lines[0])}")
        for extra in expr_lines[1:]:
            lines.append(f"          {_yaml_str(extra)}")
        lines.append(f"        for: {_yaml_str(a['for'])}")
        lines.append("        labels:")
        for k, v in a["labels"].items():
            lines.append(f"          {k}: {_yaml_str(v)}")
        lines.append("        annotations:")
        for k, v in a["annotations"].items():
            lines.append(f"          {k}: {_yaml_str(v)}")
    alerts_yml = "\n".join(lines) + "\n"

    gate_lines = ["groups:", "  - name: kvs3-rollout-gates", "    rules:"]
    for g in cfg.get("rollout_gate", []):
        gate_lines.append(f"      - alert: {g['name']}")
        gate_lines.append(f"        expr: {_yaml_str(g['expr'])}")
        gate_lines.append(f"        for: {_yaml_str(scale_duration('1m', scale))}")
        gate_lines.append("        labels:")
        gate_lines.append(f"          severity: {_yaml_str(g.get('severity', 'P1'))}")
        gate_lines.append(f"          gate: {_yaml_str('rollback')}")
        gate_lines.append("        annotations:")
        gate_lines.append(f"          summary: {_yaml_str(g['name'])}")
        gate_lines.append(f"          runbook_url: {_yaml_str('docs/ops-runbook.md#' + g['runbook'])}")
    gates_yml = "\n".join(gate_lines) + "\n"

    prom = f"""global:
  scrape_interval: {cfg.get('scrape_interval_s', 5)}s
  evaluation_interval: {cfg.get('scrape_interval_s', 5)}s

rule_files:
  - rules.yml
  - alerts.yml
  - rollout-gates.yml

scrape_configs:
  - job_name: kvcat
    static_configs:
      - targets: ["kvcat-host:7070"]
  - job_name: vllm-kvs3
    static_configs:
      - targets: ["vllm-host:8000"]
  - job_name: node
    static_configs:
      - targets: ["kvcat-host:9100"]
"""
    dashboards = {
        "benefit.json": {
            "title": "kvs3 benefit",
            "schema": "kvs3-dashboard/1",
            "panels": [
                {"title": "lookup decisions", "expr": "sum by (decision) (rate(vllm:kv_offload_rustfs_lookup_decisions_total[5m]))"},
                {"title": "cold hit SLO", "expr": "sum by (result) (rate(vllm:kv_offload_rustfs_cold_hit_requests_total[5m]))"},
                {"title": "read admission", "expr": "sum by (decision) (rate(vllm:kv_offload_rustfs_read_admission_total[5m]))"},
                {"title": "saved recompute proxy (tokens)", "expr": "sum(rate(vllm:prompt_tokens_total[5m]))"},
            ],
        },
        "link.json": {
            "title": "kvs3 link",
            "schema": "kvs3-dashboard/1",
            "panels": [
                {"title": "bytes", "expr": "sum by (op) (rate(vllm:kv_offload_rustfs_bytes_total[5m]))"},
                {"title": "load outcome", "expr": "sum by (outcome) (rate(vllm:kv_offload_rustfs_load_outcome_total[5m]))"},
                {"title": "endpoint state", "expr": "vllm:kv_offload_rustfs_endpoint_state"},
                {"title": "read share", "expr": "vllm:kv_offload_rustfs_read_share_bytes_per_s"},
                {"title": "catalog lag", "expr": "vllm:kv_offload_rustfs_catalog_lag_seconds"},
            ],
        },
        "correctness.json": {
            "title": "kvs3 correctness",
            "schema": "kvs3-dashboard/1",
            "panels": [
                {"title": "verify failures", "expr": "sum by (reason) (rate(vllm:kv_offload_rustfs_verify_fail_total[5m]))"},
                {"title": "delete audit mismatch", "expr": "increase(kvs3_kvcat_delete_audit_mismatch_total[5m])"},
                {"title": "grace violations", "expr": "increase(kvs3_kvcat_grace_violation_total[5m])"},
                {"title": "fencing mode", "expr": "kvs3_kvcat_fencing_mode"},
                {"title": "namespace load state", "expr": "kvs3_kvcat_ns_load_state"},
            ],
        },
        "health.json": {
            "title": "kvs3 health",
            "schema": "kvs3-dashboard/1",
            "panels": [
                {"title": "lock hold", "expr": "histogram_quantile(0.99, sum by (le, lock) (rate(kvs3_kvcat_lock_hold_seconds_bucket[5m])))"},
                {"title": "wal unflushed", "expr": "kvs3_kvcat_wal_unflushed_records"},
                {"title": "persist lag", "expr": "kvs3_kvcat_persist_lag_ms"},
                {"title": "gc backlog", "expr": "kvs3_kvcat_gc_due_backlog"},
                {"title": "rss", "expr": "kvs3_kvcat_process_resident_bytes"},
            ],
        },
    }
    out = {
        "rules.yml": rules_yml,
        "alerts.yml": alerts_yml,
        "rollout-gates.yml": gates_yml,
        "prometheus.yml": prom,
    }
    for name, doc in dashboards.items():
        out[f"dashboards/{name}"] = json.dumps(doc, indent=2, sort_keys=True) + "\n"
    return out


def load_cfg(path: Path | None = None) -> dict:
    return tomllib.loads((path or MON / "slo.toml").read_text(encoding="utf-8"))


def check(mon_dir: Path, scale: float = 1.0) -> list[str]:
    cfg = load_cfg(mon_dir / "slo.toml")
    generated = generate(cfg, scale)
    errors = []
    for rel, text in generated.items():
        path = mon_dir / rel
        if not path.is_file():
            errors.append(f"missing generated monitoring file: {rel}")
            continue
        if path.read_text(encoding="utf-8") != text:
            errors.append(f"generated monitoring file is stale: deploy/monitoring/{rel}")
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="gen_slo_rules")
    p.add_argument("--time-scale", type=float, default=1.0)
    p.add_argument("--write", action="store_true")
    p.add_argument("--check", action="store_true")
    p.add_argument("--out-dir", default=str(MON))
    args = p.parse_args(argv)
    mon = Path(args.out_dir)
    cfg = load_cfg(mon / "slo.toml")
    generated = generate(cfg, args.time_scale)
    if args.write:
        for rel, text in generated.items():
            path = mon / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
        print(f"gen_slo_rules: wrote {len(generated)} files (time_scale={args.time_scale})")
        return 0
    errors = check(mon, args.time_scale)
    for e in errors:
        print(e, file=sys.stderr)
    return 0 if not errors else 1


if __name__ == "__main__":
    raise SystemExit(main())
