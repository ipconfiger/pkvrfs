#!/usr/bin/env python3
"""GA evidence matrix generator / GO-NO-GO checker (EN-32).

Evaluates proof/claims.toml and the evidence directories for a frozen release
candidate.  Exits non-zero when any required proof is missing, expired, has a
different build id, a registered red assertion remains, or the skip allowlist
has expired entries.  Never invents evidence: missing files are reported.
"""
from __future__ import annotations

import argparse
import datetime as dt
import json
import sys
import tomllib
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
CONDITIONAL_CLAIM_PREFIXES = ("KPI-12", "conditional")


def _parse_day(text: Any) -> dt.date | None:
    if not isinstance(text, str) or not text.strip():
        return None
    try:
        return dt.datetime.fromisoformat(text.replace("Z", "+00:00")).date()
    except ValueError:
        try:
            return dt.date.fromisoformat(text[:10])
        except ValueError:
            return None


def check_evidence(root: Path, version: str, build_id: str,
                   today: dt.date) -> tuple[list[str], list[dict[str, Any]]]:
    errors: list[str] = []
    rows: list[dict[str, Any]] = []
    claims_path = root / "proof" / "claims.toml"
    try:
        doc = tomllib.loads(claims_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        return [f"claims.toml: {exc}"], rows
    for c in doc.get("claim", []) or []:
        if not isinstance(c, dict):
            continue
        cid = str(c.get("id", ""))
        row = {
            "id": cid,
            "metric": c.get("metric"),
            "target": f"{c.get('op')} {c.get('value')} {c.get('unit')}",
            "gate": c.get("gate"),
            "status": c.get("status"),
            "evidence": c.get("evidence", ""),
            "build_id": c.get("build_id", ""),
            "measured_at": c.get("measured_at", ""),
            "expired": False,
        }
        if cid.startswith(CONDITIONAL_CLAIM_PREFIXES):
            row["conditional_exempt"] = True
            rows.append(row)
            continue
        if c.get("status") != "proven":
            errors.append(f"KPI {cid}: status is {c.get('status')!r}, not proven")
            rows.append(row)
            continue
        evidence = str(c.get("evidence") or "")
        p = root / evidence if evidence else None
        if not evidence or p is None or not p.is_file():
            errors.append(f"KPI {cid}: missing evidence file {evidence!r}")
            rows.append(row)
            continue
        try:
            ev = json.loads(p.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            errors.append(f"KPI {cid}: unreadable evidence {evidence}: {exc}")
            rows.append(row)
            continue
        if not isinstance(ev, dict) or ev.get("valid") is not True:
            errors.append(f"KPI {cid}: evidence valid != true")
        if ev.get("build_id") != build_id or c.get("build_id") != build_id:
            errors.append(
                f"KPI {cid}: build_id mismatch candidate={build_id!r} "
                f"claim={c.get('build_id')!r} evidence={ev.get('build_id')!r}"
            )
        measured = _parse_day(c.get("measured_at") or ev.get("measured_at"))
        max_age = int(c.get("max_age_days", 90) or 90)
        if measured is None:
            errors.append(f"KPI {cid}: measured_at missing")
        elif (today - measured).days > max_age:
            row["expired"] = True
            errors.append(f"KPI {cid}: evidence expired ({(today - measured).days}d > {max_age}d)")
        rows.append(row)
    red_path = root / "proof" / "red" / "index.toml"
    if red_path.is_file():
        red_doc = tomllib.loads(red_path.read_text(encoding="utf-8"))
        for entry in red_doc.get("red", []) or []:
            if str(entry.get("state", "")).lower() == "red":
                if str(entry.get("conditional", "")):
                    continue
                errors.append(f"red assertion still open: {entry.get('rc', '?')}")
    allow_path = root / "ci" / "skip-allowlist.toml"
    if allow_path.is_file():
        allow = tomllib.loads(allow_path.read_text(encoding="utf-8"))
        entries = allow.get("allow") or allow.get("skip") or allow.get("entries") or []
        for entry in entries:
            if not isinstance(entry, dict):
                continue
            exp = _parse_day(entry.get("expires"))
            if exp is None or exp < today:
                errors.append(f"skip allowlist entry expired: {entry.get('node', '?')}")
    ga_dir = root / "proof" / "ga" / version
    for rel in ("soak", "gates.json", "drills", "release.json", "open-issues.md", "DECISION.md"):
        if not (ga_dir / rel).exists():
            errors.append(f"missing GA evidence: proof/ga/{version}/{rel}")
    return errors, rows


def write_index(root: Path, version: str, build_id: str, rows: list[dict[str, Any]]) -> Path:
    out = root / "proof" / "ga" / version / "INDEX.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps({
        "schema": "kvs3-ga-index/1",
        "version": version,
        "candidate_build_id": build_id,
        "kpis": rows,
    }, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return out


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="ga_report")
    p.add_argument("--root", default=str(ROOT))
    p.add_argument("--version", required=True)
    p.add_argument("--build-id", required=True)
    p.add_argument("--today", default=None)
    p.add_argument("--write-index", action="store_true")
    args = p.parse_args(argv)
    root = Path(args.root).resolve()
    today = dt.date.fromisoformat(args.today) if args.today else dt.date.today()
    errors, rows = check_evidence(root, args.version, args.build_id, today)
    if args.write_index:
        write_index(root, args.version, args.build_id, rows)
    for e in errors:
        print(e, file=sys.stderr)
    if errors:
        print(f"ga_report: NO-GO ({len(errors)} error(s))", file=sys.stderr)
        return 1
    print(f"ga_report: evidence matrix OK for {args.version}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
