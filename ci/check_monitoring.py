#!/usr/bin/env python3
"""Validate EN-23 monitoring rules/dashboards/rungook anchors against metric exports."""
from __future__ import annotations

import argparse
import ast
import datetime as dt
import json
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "ci"))
import gen_slo_rules  # noqa: E402

PREFIX = "vllm:kv_offload_rustfs_"
PENDING_PATH = "deploy/monitoring/pending-metrics.toml"
EXTERNAL_PATH = "deploy/monitoring/external-metrics.txt"


def _tier_metrics(root: Path) -> set[str]:
    text = (root / "python" / "kvs3" / "metrics.py").read_text(encoding="utf-8")
    out: set[str] = set()
    for m in re.finditer(r'MetricDef\("([a-z0-9_]+)",\s*"(counter|gauge|histogram)"', text):
        name, kind = m.group(1), m.group(2)
        out.add(PREFIX + name)
        if kind == "histogram":
            for suffix in ("_bucket", "_count", "_sum"):
                out.add(PREFIX + name + suffix)
    engine = (root / "crates" / "kvs3-engine" / "src" / "lib.rs").read_text(encoding="utf-8")
    m = re.search(r"fn engine_metric_descs\(\).*?\n\}", engine, re.S)
    if m:
        for n in re.findall(r'\("([a-z0-9_]+)"\.into\(\),\s*"(?:counter|gauge)"', m.group(0)):
            out.add(PREFIX + n)
    return out


def _tier_metric_labels(root: Path) -> dict[str, set[str]]:
    """Label names declared for tier metrics (histogram suffixes share labels)."""
    text = (root / "python" / "kvs3" / "metrics.py").read_text(encoding="utf-8")
    out: dict[str, set[str]] = {}
    for m in re.finditer(
            r'MetricDef\("([a-z0-9_]+)",\s*"(counter|gauge|histogram)",\s*(\([^)]*\))',
            text):
        name, kind, raw = m.group(1), m.group(2), m.group(3)
        try:
            labels = set(ast.literal_eval(raw))
        except (ValueError, SyntaxError):
            labels = set()
        full = PREFIX + name
        out[full] = labels
        if kind == "histogram":
            for suffix in ("_bucket", "_count", "_sum"):
                out[full + suffix] = labels
    return out


_SELECTOR_RE = re.compile(
    r"(?P<metric>vllm:[a-z0-9_:]+|kvs3_kvcat_[a-z0-9_:]+)\{(?P<body>[^}]*)\}"
)


def check_label_matchers(rel: str, text: str, labels_by_metric: dict[str, set[str]]) -> list[str]:
    errors: list[str] = []
    for m in _SELECTOR_RE.finditer(text):
        metric = m.group("metric")
        declared = labels_by_metric.get(metric)
        if declared is None:
            continue
        for name in re.findall(r"([A-Za-z_][A-Za-z0-9_]*)\s*=", m.group("body")):
            if name not in declared:
                errors.append(
                    f"{rel}: metric {metric} has no label {name!r} (declared: {sorted(declared)})"
                )
    return errors


def _kvcat_metrics(root: Path) -> set[str]:
    out: set[str] = set()
    for rel in ("crates/kvs3-kvcat/src/state.rs", "crates/kvs3-kvcat/src/metrics.rs"):
        text = (root / rel).read_text(encoding="utf-8")
        out.update(re.findall(r"kvs3_kvcat_[a-z0-9_]+", text))
        for name in re.findall(r'add\(\s*&mut out,\s*"([a-z0-9_]+)"', text):
            out.add("kvs3_kvcat_" + name)
        for hist in ("http_request_seconds", "lock_hold_seconds",
                     "snapshot_build_seconds", "reconcile_seconds",
                     "gc_delete_seconds", "wal_flush_seconds"):
            base = "kvs3_kvcat_" + hist
            for suffix in ("_bucket", "_count", "_sum"):
                out.add(base + suffix)
    return {n for n in out if len(n) > len("kvs3_kvcat_")}


def load_external(root: Path) -> set[str]:
    p = root / EXTERNAL_PATH
    if not p.is_file():
        return set()
    return {
        line.strip()
        for line in p.read_text(encoding="utf-8").splitlines()
        if line.strip() and not line.startswith("#")
    }


def load_pending(root: Path, today: dt.date | None = None,
                 errors: list[str] | None = None) -> dict[str, dict]:
    p = root / PENDING_PATH
    if not p.is_file():
        return {}
    doc = tomllib.loads(p.read_text(encoding="utf-8"))
    out = {}
    today = today or dt.date.today()
    for entry in doc.get("pending", []) or []:
        if not (isinstance(entry, dict) and entry.get("metric")):
            continue
        metric = str(entry["metric"])
        if errors is not None:
            expires = entry.get("expires")
            if not isinstance(expires, str) or not expires.strip():
                errors.append(f"pending metric {metric} has no expires date in {PENDING_PATH}")
            else:
                try:
                    exp = dt.date.fromisoformat(expires)
                except ValueError:
                    errors.append(f"pending metric {metric}: invalid expires {expires!r}")
                else:
                    if exp < today:
                        errors.append(f"pending metric {metric}: expired {expires}")
        out[metric] = entry
    return out


METRIC_RE = re.compile(
    r"(?:(?:vllm:[a-z0-9_:]+|kvs3_kvcat_[a-z0-9_:]+|kvs3:[a-z0-9_:]+|node_[a-z0-9_]+))"
)


def referenced_metrics(text: str) -> set[str]:
    out = set()
    for m in METRIC_RE.finditer(text):
        name = m.group(0).rstrip(",)}")
        if name.startswith("kvs3:slo_bad"):
            continue
        out.add(name)
    return out


def _heading_anchor(text: str) -> str:
    text = re.sub(r"<!--.*?-->", "", text)
    slug = text.strip().lower()
    slug = re.sub(r"[^\w\- ]", "", slug)
    return slug.replace(" ", "-")


def check_runbook(root: Path, anchors: set[str]) -> list[str]:
    errors: list[str] = []
    path = root / "docs" / "ops-runbook.md"
    if not path.is_file():
        return ["missing docs/ops-runbook.md"]
    lines = path.read_text(encoding="utf-8").splitlines()
    sections: dict[str, tuple[int, list[str]]] = {}
    current = None
    for i, line in enumerate(lines):
        m = re.match(r"^(#+)\s+(.*)$", line)
        if m:
            if current:
                sections[current[0]] = (current[1], lines[current[1]:i])
            current = (_heading_anchor(m.group(2)), i + 1)
    if current:
        sections[current[0]] = (current[1], lines[current[1]:])
    for anchor in sorted(anchors):
        if anchor not in sections:
            errors.append(f"missing runbook section for #{anchor}")
            continue
        body = "\n".join(sections[anchor][1])
        for needle in ("判断", "处置", "升级"):
            if needle not in body:
                errors.append(f"runbook section #{anchor} missing {needle}")
    return errors


def monitoring_texts(root: Path, mon: Path) -> dict[str, str]:
    texts = {}
    for rel in ("rules.yml", "alerts.yml", "rollout-gates.yml"):
        p = mon / rel
        if p.is_file():
            texts[rel] = p.read_text(encoding="utf-8")
    ddir = mon / "dashboards"
    if ddir.is_dir():
        for p in sorted(ddir.glob("*.json")):
            texts["dashboards/" + p.name] = p.read_text(encoding="utf-8")
    return texts


def check(root: Path = ROOT, today: dt.date | None = None) -> list[str]:
    errors: list[str] = []
    today = today or dt.date.today()
    mon = root / "deploy" / "monitoring"
    if not (mon / "slo.toml").is_file():
        return ["missing deploy/monitoring/slo.toml"]
    cfg = gen_slo_rules.load_cfg(mon / "slo.toml")
    errors.extend(gen_slo_rules.check(mon, 1.0))
    exports = _tier_metrics(root) | _kvcat_metrics(root)
    external = load_external(root)
    pending = load_pending(root, today, errors)
    labels_by_metric = _tier_metric_labels(root)
    for name in sorted(pending):
        if name in exports or name in external:
            errors.append(f"pending metric {name} is now exported; remove from {PENDING_PATH}")
    allowed = exports | external | set(pending)
    texts = monitoring_texts(root, mon)
    for rel, text in texts.items():
        if rel.endswith(".json"):
            try:
                doc = json.loads(text)
            except json.JSONDecodeError as exc:
                errors.append(f"{rel}: invalid JSON: {exc}")
                continue
            exprs = [p.get("expr", "") for p in doc.get("panels", []) if isinstance(p, dict)]
            metrics = set().union(*(referenced_metrics(e) for e in exprs)) if exprs else set()
            for e in exprs:
                errors.extend(check_label_matchers(rel, e, labels_by_metric))
            if not doc.get("title") or not doc.get("panels"):
                errors.append(f"{rel}: dashboard missing title or panels")
        else:
            metrics = referenced_metrics(text)
        for m in sorted(metrics):
            if m not in allowed:
                errors.append(f"{rel}: unknown metric {m}")
        if not rel.endswith(".json"):
            errors.extend(check_label_matchers(rel, text, labels_by_metric))
    # SLOs must be computable from exported/external series; pending metrics may
    # only back alerts/rollout gates until they are actually exported.
    for m in sorted(referenced_metrics(texts.get("rules.yml", ""))):
        if m in pending:
            errors.append(f"rules.yml: pending metric {m} cannot satisfy an SLO")
    anchors: set[str] = set()
    for rel in ("alerts.yml", "rollout-gates.yml"):
        text = texts.get(rel, "")
        for anchor in re.findall(r"docs/ops-runbook\.md#([a-z0-9-]+)", text):
            anchors.add(anchor)
        if "runbook_url" not in text and rel == "alerts.yml":
            errors.append(f"{rel}: missing runbook_url annotations")
    anchors.update(str(s.get("runbook")) for s in cfg.get("slo", []) if s.get("runbook"))
    anchors.update(str(a.get("runbook")) for a in cfg.get("alert", []) if a.get("runbook"))
    anchors.update(str(a.get("runbook")) for a in cfg.get("rollout_gate", []) if a.get("runbook"))
    errors.extend(check_runbook(root, anchors))
    # Alert names required by the design table must exist.
    alerts_text = texts.get("alerts.yml", "")
    required_alerts = [
        "Kvs3NoWriter", "Kvs3MeterBlind", "Kvs3MeterDegraded", "Kvs3DeleteMismatch",
        "Kvs3DiskEmergency", "Kvs3VerifyFail", "Kvs3NoneHashMismatch", "Kvs3UnitFailed",
        "Kvs3InstanceMissOnly", "Kvs3WeightsMismatch", "Kvs3WeightsUnverified",
        "Kvs3WeightsStalled", "Kvs3EngineStalled", "Kvs3BreakerOpen", "Kvs3EndpointEjected",
        "Kvs3ReadRetries", "Kvs3WalLag", "Kvs3GcParked", "Kvs3SnapshotFailing",
        "Kvs3GraceViolation", "Kvs3FencingDegraded", "Kvs3VersionSkew", "Kvs3ConfigDrift",
        "Kvs3LogDropped",
    ]
    for name in required_alerts:
        if f"- alert: {name}" not in alerts_text:
            errors.append(f"alerts.yml missing required alert {name}")
    for level in ("Fast", "Medium", "Slow"):
        if f"- alert: Kvs3SloBurn{level}" not in alerts_text:
            errors.append(f"alerts.yml missing SLO burn alert Kvs3SloBurn{level}")
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="check_monitoring")
    p.add_argument("--root", default=str(ROOT))
    args = p.parse_args(argv)
    errors = check(Path(args.root).resolve())
    for e in errors:
        print(e, file=sys.stderr)
    if errors:
        print(f"check_monitoring: {len(errors)} error(s)", file=sys.stderr)
        return 1
    print("check_monitoring: ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
