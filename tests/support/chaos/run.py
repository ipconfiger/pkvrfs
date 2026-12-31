"""CLI entrypoint for EN-18 data-plane chaos scenarios.

Usage:
  python -m support.chaos.run --dry-run              # deterministic CI short run
  python -m support.chaos.run --short --scenario CH-01
  python -m support.chaos.run --scenario CH-01 --set ejects=2 --dry-run
  python -m support.chaos.run --mode live            # fails closed without load_fn

Exits 0 only when every selected scenario's checks and generic checks pass;
non-zero on any failed check, step error, or missing live measurements.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from . import scenarios
from .runner import Runner
from .world import World


def _parse_value(raw: str):
    low = raw.lower()
    if low in ("true", "false"):
        return low == "true"
    try:
        return float(raw)
    except ValueError:
        return raw


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="support.chaos.run")
    p.add_argument("--scenario", action="append", default=[],
                   help="scenario id (repeatable; default all)")
    p.add_argument("--list", action="store_true")
    p.add_argument("--dry-run", action="store_true",
                   help="deterministic simulated run (no root/network mutation)")
    p.add_argument("--short", action="store_true",
                   help="alias for deterministic short CI run")
    p.add_argument("--mode", choices=("dry-run", "short", "live"), default=None)
    p.add_argument("--run-dir", default=None)
    p.add_argument("--json-out", default=None)
    p.add_argument("--set", action="append", default=[], metavar="METRIC=VALUE",
                   help="override telemetry observation (for deterministic tests)")
    args = p.parse_args(argv)

    by_id = {s.id: s for s in scenarios.SCENARIOS}
    if args.list:
        print(json.dumps([{"id": s.id, "backend": s.backend,
                           "checks": list(s.checks)} for s in scenarios.SCENARIOS],
                         indent=2, sort_keys=True))
        return 0

    mode = args.mode
    if mode is None:
        mode = "dry-run" if (args.dry_run or args.short) else "live"
    simulated = mode in ("dry-run", "short")
    if not simulated:
        print(
            "chaos: live mode needs an embedded load_fn/root harness; refusing to "
            "mutate host network state without one",
            file=sys.stderr,
        )
        return 1
    selected = args.scenario or [s.id for s in scenarios.SCENARIOS]
    missing = [sid for sid in selected if sid not in by_id]
    if missing:
        print(f"chaos: unknown scenario(s): {', '.join(missing)}", file=sys.stderr)
        return 2

    overrides = {}
    for item in args.set:
        if "=" not in item:
            print(f"chaos: bad --set {item!r} (expected KEY=VALUE)", file=sys.stderr)
            return 2
        k, v = item.split("=", 1)
        overrides[k] = _parse_value(v)

    records = []
    failed = False
    for sid in selected:
        scn = by_id[sid]
        world = World(f"cli-{sid}", dry_run=simulated)
        world.telemetry.update(overrides)
        rec = Runner(scn, world, run_dir=Path(args.run_dir) if args.run_dir else None,
                     dry_run=simulated).run()
        records.append(rec)
        if not rec["ok"]:
            failed = True
            print(f"FAIL {sid}: {rec['verdict']} ({len(rec['failed'])} failed)", file=sys.stderr)
            for reason in rec["failed"]:
                print(f"  - {reason}", file=sys.stderr)
        else:
            print(f"PASS {sid}: {len(rec['checks'])} checks")
    if args.json_out:
        Path(args.json_out).write_text(
            json.dumps({"mode": mode, "scenarios": records}, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
