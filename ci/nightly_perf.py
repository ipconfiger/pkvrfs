#!/usr/bin/env python3
"""Nightly performance gate scaffolding (EN-10).

`--check` validates the local configuration (claims registry, baseline,
perf paths, gate health, ABBA self-test) without touching hardware.
`--run <GATE>` is intentionally not implemented yet: real GN-03/GN-04 legs need
a fresh-process ABBA scenario runner against kvs3-metal artifacts (EN-10 tasks
2-4).  It exits 78 so a mis-configured enabled nightly fails loudly instead of
reporting a fabricated green.
"""
from __future__ import annotations

import argparse
import datetime as dt
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "ci"))

import abba  # noqa: E402
import check_claims  # noqa: E402
import perf_guard  # noqa: E402


def check_config() -> list[str]:
    errors: list[str] = []
    errors.extend(
        check_claims.run(
            ROOT, dt.date.today(), ROOT / "proof" / "claims.toml", []
        )[0]
    )
    baseline = ROOT / "proof" / "baselines" / "current.toml"
    if not baseline.is_file():
        errors.append("missing proof/baselines/current.toml")
    else:
        try:
            doc = tomllib.loads(baseline.read_text(encoding="utf-8"))
            if not doc.get("build_id"):
                print(
                    "nightly-perf: baseline build_id is empty (placeholder); "
                    "publish baseline artifact before enabling real runs",
                    file=sys.stderr,
                )
        except tomllib.TOMLDecodeError as exc:
            errors.append(f"baselines/current.toml: {exc}")
    for rel in ("ci/perf-paths.txt", "ci/gate-health.toml"):
        if not (ROOT / rel).is_file():
            errors.append(f"missing {rel}")
    if (ROOT / "ci" / "gate-health.toml").is_file():
        health = tomllib.loads((ROOT / "ci" / "gate-health.toml").read_text(encoding="utf-8"))
        if not health.get("gates"):
            errors.append("ci/gate-health.toml: empty gates")
    if abba._self_test() != 0:
        errors.append("ci/abba.py self-test failed")
    if perf_guard.touches_perf(["crates/kvs3-engine/src/get.rs"],
                               perf_guard.load_perf_paths(ROOT / "ci" / "perf-paths.txt")) == []:
        errors.append("ci/perf-paths.txt does not match read path")
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="nightly_perf")
    g = p.add_mutually_exclusive_group(required=True)
    g.add_argument("--check", action="store_true")
    g.add_argument("--run", metavar="GATE")
    args = p.parse_args(argv)
    if args.check:
        errors = check_config()
        for e in errors:
            print(e, file=sys.stderr)
        if errors:
            return 1
        print("nightly_perf: config ok")
        return 0
    if args.run not in ("GN-03", "GN-04", "GN-05"):
        print(f"nightly_perf: unknown gate {args.run}", file=sys.stderr)
        return 78
    print(
        f"nightly_perf: {args.run} scenario runner is not implemented in this change; "
        "requires the ABBA leg runner / kvs3-metal artifact wiring (EN-10 tasks 2-4). "
        "Refusing to report a fake green.",
        file=sys.stderr,
    )
    return 78


if __name__ == "__main__":
    raise SystemExit(main())
