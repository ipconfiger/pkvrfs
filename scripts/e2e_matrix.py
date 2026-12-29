#!/usr/bin/env python3
"""Pairwise covering-array generator/checker for EN-21 e2e matrix."""
from __future__ import annotations

import argparse
import itertools
import json
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_DIR = ROOT / "deploy" / "e2e" / "matrix"


def load_factors(path: Path | None = None) -> dict:
    doc = tomllib.loads((path or DEFAULT_DIR / "factors.toml").read_text(encoding="utf-8"))
    factors = {k: v for k, v in doc.items()
               if k not in ("schema", "forbid", "pr_subset") and isinstance(v, list)}
    return {"factors": factors, "forbids": doc.get("forbid", []),
            "pr_subset": doc.get("pr_subset", {})}


def valid(case: dict, forbids: list[dict]) -> bool:
    for f in forbids:
        if all(case.get(k) == v for k, v in f.items()):
            return False
    return True


def all_pairs(names: list[str], levels: dict[str, list]) -> set[tuple]:
    out = set()
    for a, b in itertools.combinations(names, 2):
        for va in levels[a]:
            for vb in levels[b]:
                out.add((a, str(va), b, str(vb)))
    return out


def pair_sig(case: dict, names: list[str]) -> set[tuple]:
    out = set()
    for a, b in itertools.combinations(names, 2):
        out.add((a, str(case[a]), b, str(case[b])))
    return out


def generate(levels: dict[str, list], forbids: list[dict], *,
             fixed: dict | None = None, seed: int = 21) -> list[dict]:
    fixed = fixed or {}
    names = [n for n in levels if n not in fixed]
    domains = [[(n, v) for v in levels[n]] for n in names]
    candidates = []
    for combo in itertools.product(*domains):
        case = dict(fixed)
        case.update({n: v for n, v in combo})
        if valid(case, forbids):
            candidates.append(case)
    uncovered = set().union(*(pair_sig(c, names) for c in candidates)) if candidates else set()
    cases: list[dict] = []
    while uncovered:
        best = None
        best_gain = -1
        for case in candidates:
            sig = pair_sig(case, names)
            gain = len(sig & uncovered)
            if gain > best_gain:
                best_gain = gain
                best = case
        if best is None or best_gain <= 0:
            break
        cases.append(best)
        uncovered -= pair_sig(best, names)
    if uncovered:
        raise RuntimeError(f"cannot cover {len(uncovered)} pairs under forbids")
    return cases


def check_cover(cases: list[dict], levels: dict[str, list], forbids: list[dict],
                fixed: dict | None = None) -> list[str]:
    fixed = fixed or {}
    names = [n for n in levels if n not in fixed]
    errors = []
    for i, case in enumerate(cases):
        if not valid(case, forbids):
            errors.append(f"case {i} violates forbid rules: {case}")
        for k, v in fixed.items():
            if case.get(k) != v:
                errors.append(f"case {i}: fixed {k}={v!r} but got {case.get(k)!r}")
    covered = set()
    for case in cases:
        covered |= pair_sig(case, names)
    candidates = []
    fixed_names = [n for n in levels if n not in fixed]
    domains = [[(n, v) for v in levels[n]] for n in fixed_names]
    for combo in itertools.product(*domains):
        case = dict(fixed)
        case.update({n: v for n, v in combo})
        if valid(case, forbids):
            candidates.append(case)
    expected_pairs = set().union(*(pair_sig(c, fixed_names) for c in candidates)) if candidates else set()
    missing = expected_pairs - covered
    if missing:
        sample = sorted(missing)[:3]
        errors.append(f"uncovered {len(missing)} pairs, e.g. {sample}")
    return errors


def generate_all(spec: dict) -> tuple[list[dict], list[dict]]:
    full = generate(spec["factors"], spec["forbids"])
    pr = generate(spec["factors"], spec["forbids"], fixed=spec.get("pr_subset", {}))
    return full, pr


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="e2e_matrix")
    p.add_argument("--dir", default=str(DEFAULT_DIR))
    p.add_argument("--write", action="store_true")
    p.add_argument("--check", action="store_true")
    args = p.parse_args(argv)
    d = Path(args.dir)
    spec = load_factors(d / "factors.toml")
    full, pr = generate_all(spec)
    if args.write:
        (d / "cases.json").write_text(json.dumps({
            "schema": 1,
            "full": full,
            "pr_subset": pr,
            "counts": {"full": len(full), "pr_subset": len(pr)},
        }, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        print(f"wrote cases: full={len(full)} pr_subset={len(pr)}")
        return 0
    path = d / "cases.json"
    if not path.is_file():
        print("missing cases.json", file=sys.stderr)
        return 1
    doc = json.loads(path.read_text(encoding="utf-8"))
    errors = check_cover(doc.get("full", []), spec["factors"], spec["forbids"])
    errors += check_cover(doc.get("pr_subset", []), spec["factors"], spec["forbids"],
                          fixed=spec.get("pr_subset", {}))
    if doc.get("full") != full or doc.get("pr_subset") != pr:
        errors.append("cases.json is not the deterministic generator output")
    for e in errors:
        print(e, file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
