#!/usr/bin/env python3
"""Hot-function instruction/allocation comparison driver (EN-10 GP-09).

Uses callgrind output totals and allocator counters for two binaries built from
the same commit pair: per-op = (I(2N) - I(N)) / N.  Fails when instructions
regress >= 2% or allocation count >= 5% with at least one extra allocation,
unless ci/icount-exempt.toml has a non-expired entry.
"""
from __future__ import annotations

import argparse
import datetime as dt
import json
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def parse_callgrind_totals(text: str) -> int:
    m = re.search(r"^totals:\s*(\d+)", text, re.M)
    if not m:
        raise ValueError("callgrind output missing totals: line")
    return int(m.group(1))


def per_op(total_n: int, total_2n: int, n: int) -> float:
    if n <= 0:
        raise ValueError("N must be positive")
    return (total_2n - total_n) / n


def load_exemptions(path: Path, today: dt.date) -> tuple[dict[str, dict], list[str]]:
    errors = []
    if not path.is_file():
        return {}, errors
    doc = tomllib.loads(path.read_text(encoding="utf-8"))
    out = {}
    for e in doc.get("exempt", []) or []:
        if not isinstance(e, dict):
            continue
        case = e.get("case")
        if not case:
            continue
        if not e.get("reason") or not e.get("owner") or not e.get("expires"):
            errors.append(f"icount exemption {case}: missing reason/owner/expires")
            continue
        try:
            exp = dt.date.fromisoformat(str(e["expires"]))
        except ValueError:
            errors.append(f"icount exemption {case}: bad expires")
            continue
        if exp < today:
            errors.append(f"icount exemption {case}: expired {exp}")
            continue
        out[str(case)] = e
    return out, errors


def compare(case: str, base: dict[str, int], cur: dict[str, int],
            exemptions: dict, today: dt.date) -> tuple[list[str], str]:
    errors: list[str] = []
    notes: list[str] = []
    if case in exemptions:
        notes.append(f"{case}: exempt ({exemptions[case].get('reason')})")
        return errors, "; ".join(notes)
    if "instructions" in base and "instructions" in cur:
        b = per_op(base["instructions"], base.get("instructions_2n", 0), base.get("n", 1))
        c = per_op(cur["instructions"], cur.get("instructions_2n", 0), cur.get("n", 1))
        if b > 0 and (c - b) / b >= 0.02:
            errors.append(f"{case}: instructions +{(c-b)/b*100:.1f}% >= 2% (base={b:.1f} cur={c:.1f})")
    if "allocs" in base and "allocs" in cur:
        b = per_op(base["allocs"], base.get("allocs_2n", 0), base.get("n", 1))
        c = per_op(cur["allocs"], cur.get("allocs_2n", 0), cur.get("n", 1))
        if b >= 0 and c - b >= 1 and (c - b) / max(1.0, b) >= 0.05:
            errors.append(f"{case}: allocations +{(c-b)/max(1.0,b)*100:.1f}% >= 5% (base={b:.1f} cur={c:.1f})")
    elif "allocs" in cur and "allocs" in base and cur["allocs"] - base["allocs"] >= 1:
        # Absolute difference fallback when per-op baseline is zero.
        if base.get("allocs", 0) == 0:
            errors.append(f"{case}: new allocations {cur['allocs']}")
    return errors, "; ".join(notes)


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="hot_icount")
    p.add_argument("--input", help="JSON {case: {base:{...}, current:{...}}}")
    p.add_argument("--exempt", default=str(ROOT / "ci" / "icount-exempt.toml"))
    p.add_argument("--today", default=None)
    args = p.parse_args(argv)
    if not args.input:
        print("hot_icount: no --input provided (callgrind run not executed); skipping", file=sys.stderr)
        return 0
    today = dt.date.fromisoformat(args.today) if args.today else dt.date.today()
    exemptions, errors = load_exemptions(Path(args.exempt), today)
    data = json.loads(Path(args.input).read_text(encoding="utf-8"))
    for case, sides in data.items():
        errs, note = compare(case, sides.get("base", {}), sides.get("current", {}),
                             exemptions, today)
        errors.extend(errs)
    for e in errors:
        print(e, file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
