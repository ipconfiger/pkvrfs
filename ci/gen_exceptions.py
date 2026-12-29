#!/usr/bin/env python3
"""Generate and validate tool ignore lists from ci/exceptions.toml (EN-15).

`--check` validates the registry and compares generated outputs (cargo ignore
list in deny.toml, ci/generated/pip-ignore.txt, ci/generated/trivyignore) with
the checked-in files.  `--hits FILE` (JSON {scope: [package,...]}) also flags
entries that no longer match any finding.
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
SCOPES = {"cargo", "pip", "image", "image-base"}
MAX_DAYS = 90
REQUIRED = ("id", "scope", "package", "reason", "owner", "expires")


def validate(doc: dict, today: dt.date) -> list[str]:
    errors: list[str] = []
    entries = doc.get("exception")
    if entries is None:
        entries = []
    if not isinstance(entries, list):
        return ["exceptions: [[exception]] must be an array"]
    seen: set[str] = set()
    for i, entry in enumerate(entries):
        if not isinstance(entry, dict):
            errors.append(f"exception[{i}]: not a table")
            continue
        missing = [k for k in REQUIRED if not isinstance(entry.get(k), str) or not entry.get(k, "").strip()]
        if missing:
            errors.append(f"exception[{i}]: missing fields {missing}")
            continue
        eid = entry["id"]
        if eid in seen:
            errors.append(f"exception {eid}: duplicate id")
        seen.add(eid)
        if entry["scope"] not in SCOPES:
            errors.append(f"exception {eid}: unknown scope {entry['scope']!r}")
        try:
            exp = dt.date.fromisoformat(entry["expires"])
        except ValueError:
            errors.append(f"exception {eid}: invalid expires {entry['expires']!r}")
            continue
        if exp < today:
            errors.append(f"exception {eid}: expired on {exp}")
        elif (exp - today).days > MAX_DAYS:
            errors.append(f"exception {eid}: expires more than {MAX_DAYS} days ahead ({exp})")
    return errors


def generated(doc: dict) -> dict[str, str]:
    entries = doc.get("exception") or []
    cargo = sorted({e["id"] for e in entries if e.get("scope") == "cargo"})
    pip = sorted({f"{e['package']} {e['id']}" for e in entries if e.get("scope") == "pip"})
    trivy = []
    for e in entries:
        if e.get("scope") in ("image", "image-base"):
            trivy.append(f"{e['id']} {e['package']} {e['scope']}")
    return {
        "cargo": json.dumps(cargo),
        "pip": "\n".join(pip) + ("\n" if pip else ""),
        "trivy": "\n".join(sorted(trivy)) + ("\n" if trivy else ""),
    }


def check_hits(doc: dict, hits: dict[str, list[str]]) -> list[str]:
    errors: list[str] = []
    for e in doc.get("exception") or []:
        scope, pkg = e.get("scope"), e.get("package")
        if scope == "cargo":
            continue  # advisory ids are matched by cargo-deny itself
        matched = hits.get(str(scope), [])
        if pkg not in matched and f"{pkg}:{e.get('id')}" not in matched:
            errors.append(f"exception {e.get('id')}: no longer matches any {scope} finding for {pkg}")
    return errors


def check(root: Path, today: dt.date, hits: dict | None = None) -> list[str]:
    path = root / "ci" / "exceptions.toml"
    try:
        doc = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        return [f"exceptions: {exc}"]
    errors = validate(doc, today)
    if hits is not None:
        errors.extend(check_hits(doc, hits))
    gen = generated(doc)
    deny = root / "deny.toml"
    if deny.is_file():
        m = re.search(r"^ignore\s*=\s*(\[[^\n]*\])", deny.read_text(encoding="utf-8"), re.M)
        current = json.loads(m.group(1)) if m else None
        if current != json.loads(gen["cargo"]):
            errors.append("deny.toml ignore list differs from generated exceptions")
    for scope, fname in (("pip", "pip-ignore.txt"), ("trivy", "trivyignore")):
        p = root / "ci" / "generated" / fname
        if not p.is_file() or p.read_text(encoding="utf-8") != gen[scope]:
            errors.append(f"ci/generated/{fname} differs from generated exceptions")
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="gen_exceptions")
    p.add_argument("--root", default=str(ROOT))
    p.add_argument("--today", default=None)
    p.add_argument("--check", action="store_true")
    p.add_argument("--write", action="store_true")
    p.add_argument("--hits", default=None)
    args = p.parse_args(argv)
    root = Path(args.root).resolve()
    today = dt.date.fromisoformat(args.today) if args.today else dt.date.today()
    path = root / "ci" / "exceptions.toml"
    try:
        doc = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        print(f"exceptions: {exc}", file=sys.stderr)
        return 1
    hits = json.loads(Path(args.hits).read_text(encoding="utf-8")) if args.hits else None
    if args.write:
        errors = validate(doc, today)
        if errors:
            for e in errors:
                print(e, file=sys.stderr)
            return 1
        gen = generated(doc)
        (root / "ci" / "generated").mkdir(parents=True, exist_ok=True)
        (root / "ci" / "generated" / "pip-ignore.txt").write_text(gen["pip"], encoding="utf-8")
        (root / "ci" / "generated" / "trivyignore").write_text(gen["trivy"], encoding="utf-8")
        deny = root / "deny.toml"
        text = deny.read_text(encoding="utf-8")
        text = re.sub(r"^ignore\s*=\s*\[[^\n]*\]", f"ignore = {gen['cargo']}", text, count=1, flags=re.M)
        deny.write_text(text, encoding="utf-8")
        print("gen_exceptions: generated")
        return 0
    errors = check(root, today, hits)
    for e in errors:
        print(e, file=sys.stderr)
    return 0 if not errors else 1


if __name__ == "__main__":
    raise SystemExit(main())
