#!/usr/bin/env python3
"""Detect unreferenced public functions in kvs3-common (EN-24).

Public functions do not trigger rustc dead_code, so this script scans
`pub fn` definitions in crates/kvs3-common/src and requires at least one
reference outside the defining file and outside test code.  Entries may be
allowlisted in ci/unused-pub-allowlist.toml with reason/owner/expires.
"""
from __future__ import annotations

import argparse
import datetime as dt
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FN_RE = re.compile(r"^\s*pub\s+(?:unsafe\s+)?(?:async\s+)?fn\s+([A-Za-z0-9_]+)", re.M)


def definitions(root: Path) -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    base = root / "crates" / "kvs3-common" / "src"
    if not base.is_dir():
        return out
    for p in sorted(base.rglob("*.rs")):
        rel = p.relative_to(root).as_posix()
        if "/tests/" in rel:
            continue
        text = p.read_text(encoding="utf-8", errors="ignore")
        for name in FN_RE.findall(text):
            out.setdefault(name, []).append(rel)
    return out


def _files(root: Path) -> list[Path]:
    out = []
    for base in (root / "crates", root / "fuzz", root / "tests"):
        if base.is_dir():
            out.extend(p for p in base.rglob("*.rs"))
    return out


def references(name: str, root: Path) -> int:
    pattern = re.compile(rf"\b{re.escape(name)}\b")
    count = 0
    for p in _files(root):
        rel = p.relative_to(root).as_posix()
        if "/tests/" in rel or rel.endswith("_test.rs"):
            continue
        text = p.read_text(encoding="utf-8", errors="ignore")
        # skip the defining pub fn line itself
        hits = len(pattern.findall(text))
        if hits == 0:
            continue
        if "crates/kvs3-common/src" in rel:
            hits -= len(re.findall(rf"pub\s+(?:unsafe\s+)?(?:async\s+)?fn\s+{re.escape(name)}\b", text))
        count += hits
    return count


def load_allow(path: Path, today: dt.date) -> tuple[set[str], list[str]]:
    if not path.is_file():
        return set(), []
    doc = tomllib.loads(path.read_text(encoding="utf-8"))
    allow = set()
    errors = []
    for entry in doc.get("allow", []) or []:
        if not isinstance(entry, dict):
            continue
        name = entry.get("function")
        if not name:
            continue
        exp = entry.get("expires")
        try:
            d = dt.date.fromisoformat(str(exp))
        except ValueError:
            errors.append(f"unused-pub allowlist {name}: bad expires")
            continue
        if d < today:
            errors.append(f"unused-pub allowlist {name}: expired {d}")
            continue
        if not entry.get("owner") or not entry.get("reason"):
            errors.append(f"unused-pub allowlist {name}: missing owner/reason")
            continue
        allow.add(str(name))
    return allow, errors


def check(root: Path, today: dt.date, allow_path: Path | None = None) -> list[str]:
    allow_path = allow_path or root / "ci" / "unused-pub-allowlist.toml"
    allowed, errors = load_allow(allow_path, today)
    defs = definitions(root)
    for name in sorted(defs):
        if name in allowed:
            continue
        if references(name, root) == 0:
            errors.append(f"unused pub fn in kvs3-common: {name} ({', '.join(defs[name])})")
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="unused_pub")
    p.add_argument("--root", default=str(ROOT))
    p.add_argument("--allowlist", default=None)
    p.add_argument("--today", default=None)
    args = p.parse_args(argv)
    today = dt.date.fromisoformat(args.today) if args.today else dt.date.today()
    errors = check(Path(args.root).resolve(), today,
                   Path(args.allowlist) if args.allowlist else None)
    for e in errors:
        print(e, file=sys.stderr)
    if errors:
        print(f"unused_pub: {len(errors)} unreferenced public function(s)", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
