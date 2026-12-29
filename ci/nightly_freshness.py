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
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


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
    freshness = {}
    if freshness_path.is_file():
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
    return 1 if (args.strict and stale) else 0


if __name__ == "__main__":
    raise SystemExit(main())
