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
import os
import re
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

DEFAULT_CASES = (
    "object_key", "key_id", "xxh3_256k", "sigv4_sign", "http_head",
    "presence_2048", "delta_apply_4096", "budget_grant", "completion_poll",
    "snapshot_decode_100k", "kvcat_claim_64", "kvcat_delta_merge",
)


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


def _parse_hot_json(stdout: str) -> dict:
    lines = [ln for ln in stdout.splitlines() if ln.strip()]
    if not lines:
        raise ValueError("hot produced no JSON output")
    doc = json.loads(lines[-1])
    if not isinstance(doc, dict) or doc.get("schema") != "kvs3-hot/1":
        raise ValueError(f"hot emitted unexpected output: {doc!r}")
    return doc


def measure_binary(hot_bin: Path, cases: list[str], n: int,
                   callgrind_dir: Path) -> dict[str, dict]:
    """Run valgrind callgrind + the real hot binary for N and 2N per case."""
    if not hot_bin.is_file() or not os.access(hot_bin, os.X_OK):
        raise FileNotFoundError(f"hot binary missing or not executable: {hot_bin}")
    out: dict[str, dict] = {}
    callgrind_dir.mkdir(parents=True, exist_ok=True)
    for case in cases:
        rows: dict[str, int] = {}
        for label, count in (("n", n), ("2n", n * 2)):
            cg = callgrind_dir / f"{hot_bin.name}-{case}-{label}.cg"
            proc = subprocess.run(
                ["valgrind", "--tool=callgrind", f"--callgrind-out-file={cg}",
                 str(hot_bin), case, str(count)],
                capture_output=True, text=True, timeout=600)
            if proc.returncode != 0:
                raise RuntimeError(
                    f"valgrind/hot {case} {count} failed rc={proc.returncode}: "
                    f"{(proc.stderr or proc.stdout).strip()[:400]}")
            if not cg.is_file():
                raise RuntimeError(f"callgrind did not write {cg}")
            instr_key = "instructions" if label == "n" else "instructions_2n"
            rows[instr_key] = (
                parse_callgrind_totals(cg.read_text(encoding="utf-8", errors="replace")))
            hot_doc = _parse_hot_json(proc.stdout)
            rows["allocs" if label == "n" else "allocs_2n"] = int(hot_doc.get("allocs", 0))
        out[case] = {"n": n, **rows}
    return out


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="hot_icount")
    p.add_argument("--input", help="JSON {case: {base:{...}, current:{...}}}")
    p.add_argument("--exempt", default=str(ROOT / "ci" / "icount-exempt.toml"))
    p.add_argument("--today", default=None)
    p.add_argument("--check-exempt", action="store_true",
                   help="validate exemptions only (no callgrind run)")
    p.add_argument("--run", action="store_true",
                   help="build real callgrind data by invoking the hot binary")
    p.add_argument("--hot-bin", default=None)
    p.add_argument("--baseline-hot-bin", default=None)
    p.add_argument("--cases", default=",".join(DEFAULT_CASES))
    p.add_argument("--n", type=int, default=10)
    p.add_argument("--out", default=str(ROOT / "out" / "gp09-hot.json"))
    args = p.parse_args(argv)
    today = dt.date.fromisoformat(args.today) if args.today else dt.date.today()
    if args.check_exempt:
        _, errors = load_exemptions(Path(args.exempt), today)
        for e in errors:
            print(e, file=sys.stderr)
        if errors:
            return 1
        print("hot_icount: exemptions ok")
        return 0
    if args.run:
        if args.n <= 0:
            print("hot_icount: --n must be positive", file=sys.stderr)
            return 2
        hot = Path(args.hot_bin) if args.hot_bin else None
        if hot is None:
            env_bin = os.environ.get("KVS3_HOT_BIN")
            if env_bin:
                hot = Path(env_bin)
            else:
                base = os.environ.get("KVS3_BIN_DIR")
                if base:
                    hot = Path(base) / "hot"
        if hot is None or not hot.is_file() or not os.access(hot, os.X_OK):
            print(
                "hot_icount: hot binary missing; build with "
                "`cargo build --locked --release -p kvs3-bench --bin hot` "
                "or pass --hot-bin",
                file=sys.stderr,
            )
            return 78
        try:
            subprocess.run(["valgrind", "--version"], capture_output=True,
                           check=True, timeout=30)
        except (OSError, subprocess.SubprocessError) as exc:
            print(f"hot_icount: valgrind is required for GP-09: {exc}", file=sys.stderr)
            return 78
        cases = [c.strip() for c in args.cases.split(",") if c.strip()]
        exemptions, errors = load_exemptions(Path(args.exempt), today)
        try:
            with tempfile.TemporaryDirectory(prefix="hot-cg-") as td:
                current = measure_binary(hot, cases, args.n, Path(td) / "cur")
                baseline = None
                if args.baseline_hot_bin:
                    base_bin = Path(args.baseline_hot_bin)
                    if base_bin.is_file() and os.access(base_bin, os.X_OK):
                        baseline = measure_binary(base_bin, cases, args.n, Path(td) / "base")
                    else:
                        print(f"hot_icount: baseline hot binary missing: {base_bin}; "
                              "recording current only", file=sys.stderr)
        except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
            print(f"hot_icount: {exc}", file=sys.stderr)
            return 1
        data = {}
        for case in cases:
            entry = {"current": current[case]}
            if baseline and case in baseline:
                entry["base"] = baseline[case]
            data[case] = entry
        if baseline:
            for case in cases:
                errs, note = compare(case, data[case].get("base", {}),
                                     data[case]["current"], exemptions, today)
                errors.extend(errs)
        out = Path(args.out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        for e in errors:
            print(e, file=sys.stderr)
        print(f"hot_icount: measured {len(cases)} case(s) -> {out}")
        return 1 if errors else 0
    if not args.input:
        print("hot_icount: no --input provided (refusing silent skip)", file=sys.stderr)
        return 1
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
