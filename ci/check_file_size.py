#!/usr/bin/env python3
"""Non-test source file size gate (EN-24): max 2,500 lines.

Temporary allowlist entries require path, reason, owner and expires; expired
entries fail.  The four current debt files belong to unowned Rust crates and are
tracked for handoff to the engine/kvcat/common owners.
"""
from __future__ import annotations

import argparse
import datetime as dt
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MAX_LINES = 2500


def source_files(root: Path) -> list[Path]:
    out = []
    for base in sorted((root / "crates").glob("*/src")):
        if not base.is_dir():
            continue
        for p in sorted(base.rglob("*.rs")):
            rel = p.relative_to(root).as_posix()
            if "/tests/" in rel or rel.endswith("_test.rs") or p.name == "mod.rs" and "/tests/" in rel:
                continue
            out.append(p)
    return out


def load_allowlist(path: Path, today: dt.date) -> tuple[dict[str, dict], list[str]]:
    errors: list[str] = []
    if not path.is_file():
        return {}, errors
    try:
        doc = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        return {}, [f"file-size allowlist: {exc}"]
    out = {}
    for i, entry in enumerate(doc.get("allow", []) or []):
        if not isinstance(entry, dict):
            errors.append(f"file-size allowlist[{i}]: not a table")
            continue
        missing = [k for k in ("path", "reason", "owner", "expires")
                   if not isinstance(entry.get(k), str) or not entry.get(k, "").strip()]
        if missing:
            errors.append(f"file-size allowlist[{i}]: missing {missing}")
            continue
        try:
            exp = dt.date.fromisoformat(entry["expires"])
        except ValueError:
            errors.append(f"file-size allowlist {entry['path']}: bad expires")
            continue
        if exp < today:
            errors.append(f"file-size allowlist {entry['path']}: expired {exp}")
            continue
        out[entry["path"]] = entry
    return out, errors


def check(root: Path, today: dt.date, allow_path: Path | None = None) -> list[str]:
    allow_path = allow_path or root / "ci" / "file-size-allowlist.toml"
    allowed, errors = load_allowlist(allow_path, today)
    seen = set()
    for p in source_files(root):
        rel = p.relative_to(root).as_posix()
        seen.add(rel)
        lines = len(p.read_text(encoding="utf-8", errors="ignore").splitlines())
        if lines > MAX_LINES:
            if rel in allowed:
                continue
            errors.append(f"{rel}: {lines} lines > {MAX_LINES}")
    for rel in sorted(set(allowed) - seen):
        errors.append(f"file-size allowlist entry no longer matches a file: {rel}")
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="check_file_size")
    p.add_argument("--root", default=str(ROOT))
    p.add_argument("--allowlist", default=None)
    p.add_argument("--today", default=None)
    args = p.parse_args(argv)
    today = dt.date.fromisoformat(args.today) if args.today else dt.date.today()
    errors = check(Path(args.root).resolve(), today,
                   Path(args.allowlist) if args.allowlist else None)
    for e in errors:
        print(e, file=sys.stderr)
    return 0 if not errors else 1


if __name__ == "__main__":
    raise SystemExit(main())
