#!/usr/bin/env python3
"""Nightly gate freshness check (EN-10 design 6 / R-10).

Reads proof/results/freshness.json, written by a read-only workflow step from
the Actions API: {"gates": {"GN-03": {"last_success": "ISO8601"}, ...}}.
Missing file or missing gate is reported as a warning, never fabricated.
"""
from __future__ import annotations

import argparse
import datetime as dt
import json
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

# Gate -> nightly workflow that records its latest successful run.  Gates not
# covered here are reported as missing by evaluate() rather than fabricated.
GATE_WORKFLOWS = {
    "GN-01": "nightly-contract.yml",
    "GN-02": "nightly-rustfs.yml",
    "GN-03": "nightly-perf.yml",
    "GN-04": "nightly-perf.yml",
    "GN-05": "nightly-perf.yml",
    "GN-09": "nightly-image.yml",
    "GN-10": "nightly-image.yml",
    "GN-11": "nightly-image.yml",
    "GN-06": "nightly-robust.yml",
    "GN-07": "nightly-robust.yml",
    "GN-08": "nightly-robust.yml",
    "GW-01": "weekly-gpu.yml",
    "GW-02": "weekly-gpu.yml",
    "GP-01": "ci.yml",
    "GP-02": "ci.yml",
    "GP-03": "ci.yml",
    "GP-04": "ci.yml",
    "GP-05": "ci.yml",
    "GP-11": "ci.yml",
}


def collect_from_gh(repo: str, health: dict) -> tuple[dict, list[str]]:
    errors: list[str] = []
    gates: dict[str, dict] = {}
    for gate in sorted((health.get("gates") or {}).keys()):
        wf = GATE_WORKFLOWS.get(gate)
        if not wf:
            continue
        url = f"repos/{repo}/actions/workflows/{wf}/runs?status=success&per_page=1"
        try:
            res = subprocess.run(
                ["gh", "api", url, "--jq", ".workflow_runs[0].updated_at // empty"],
                capture_output=True, text=True, check=True,
            )
        except (OSError, subprocess.CalledProcessError) as exc:
            errors.append(f"{gate}: gh api {wf} failed: {exc}")
            continue
        ts = res.stdout.strip()
        if ts:
            gates[gate] = {"last_success": ts}
    return {
        "schema": "kvs3-freshness/1",
        "collected_at": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "gates": gates,
    }, errors


def evaluate(freshness: dict, health: dict, now: dt.datetime,
             warn_hours: float = 48.0) -> tuple[list[str], list[str]]:
    warnings: list[str] = []
    stale: list[str] = []
    gates = freshness.get("gates", {}) if isinstance(freshness, dict) else {}
    for gate, spec in (health.get("gates") or {}).items():
        if not isinstance(spec, dict):
            continue
        if spec.get("paused_until"):
            try:
                paused = dt.datetime.fromisoformat(str(spec["paused_until"]))
                if paused.tzinfo is None:
                    paused = paused.replace(tzinfo=dt.timezone.utc)
                if now < paused:
                    continue
            except ValueError:
                pass
        item = gates.get(gate) if isinstance(gates, dict) else None
        last = item.get("last_success") if isinstance(item, dict) else None
        if not last:
            warnings.append(f"{gate}: no successful run recorded")
            continue
        try:
            ts = dt.datetime.fromisoformat(str(last).replace("Z", "+00:00"))
        except ValueError:
            warnings.append(f"{gate}: invalid last_success {last!r}")
            continue
        if ts.tzinfo is None:
            ts = ts.replace(tzinfo=dt.timezone.utc)
        age_h = (now - ts).total_seconds() / 3600.0
        limit = float(spec.get("max_interval_hours", warn_hours))
        if age_h > max(warn_hours, limit):
            stale.append(f"{gate}: stale {age_h:.1f}h > {limit}h")
    return stale, warnings


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="nightly_freshness")
    p.add_argument("--freshness", default=str(ROOT / "proof" / "results" / "freshness.json"))
    p.add_argument("--health", default=str(ROOT / "ci" / "gate-health.toml"))
    p.add_argument("--now", default=None)
    p.add_argument("--strict", action="store_true", help="exit 1 on stale gates")
    p.add_argument("--collect-gh", action="store_true",
                   help="refresh freshness JSON from GitHub Actions API (read-only)")
    p.add_argument("--repo", default=None, help="owner/repo for --collect-gh")
    p.add_argument("--out", default=None, help="output path for --collect-gh")
    p.add_argument("--status-file", default=None,
                   help="write stale/warning status JSON for perf_guard --freshness")
    args = p.parse_args(argv)
    now = (
        dt.datetime.fromisoformat(args.now).replace(tzinfo=dt.timezone.utc)
        if args.now
        else dt.datetime.now(dt.timezone.utc)
    )
    health_path = Path(args.health)
    if not health_path.is_file():
        print(f"nightly_freshness: missing {health_path}", file=sys.stderr)
        return 1
    health = tomllib.loads(health_path.read_text(encoding="utf-8"))
    freshness_path = Path(args.freshness)
    freshness: dict = {}
    if args.collect_gh:
        if not args.repo:
            print("nightly_freshness: --collect-gh requires --repo", file=sys.stderr)
            return 2
        doc, collect_errors = collect_from_gh(args.repo, health)
        out_path = Path(args.out) if args.out else freshness_path
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(doc, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        if collect_errors:
            for e in collect_errors:
                print(f"warning: {e}", file=sys.stderr)
        freshness = doc
    elif freshness_path.is_file():
        try:
            freshness = json.loads(freshness_path.read_text(encoding="utf-8"))
        except json.JSONDecodeError as exc:
            print(f"nightly_freshness: invalid freshness file: {exc}", file=sys.stderr)
            return 1
    stale, warnings = evaluate(freshness, health, now)
    for w in warnings:
        print(f"warning: {w}", file=sys.stderr)
    for s in stale:
        print(f"stale: {s}", file=sys.stderr)
    if args.status_file:
        sp = Path(args.status_file)
        sp.parent.mkdir(parents=True, exist_ok=True)
        sp.write_text(json.dumps({"schema": "kvs3-freshness-status/1",
                                  "stale": stale, "warnings": warnings},
                                 indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return 1 if (args.strict and stale) else 0


if __name__ == "__main__":
    raise SystemExit(main())
