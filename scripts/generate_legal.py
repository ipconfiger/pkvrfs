#!/usr/bin/env python3
"""Generate third-party NOTICE text from cargo metadata (EN-15/EN-30).

Writes to an explicit output path (release bundle/dist); it never overwrites a
root legal file automatically.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path


def render_notice(metadata: dict) -> str:
    rows = []
    for p in metadata.get("packages", []) or []:
        if not isinstance(p, dict):
            continue
        name = str(p.get("name", ""))
        version = str(p.get("version", ""))
        lic = str(p.get("license") or p.get("license_file") or "UNKNOWN")
        rows.append((name, version, lic))
    rows.sort()
    lines = [
        "kvs3 third-party notices (generated from cargo metadata)",
        "",
        "This file lists workspace and dependency packages with their declared",
        "license identifiers. Full license texts accompany release artifacts.",
        "",
    ]
    for name, version, lic in rows:
        lines.append(f"- {name} {version}: {lic}")
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="generate_legal")
    p.add_argument("--metadata", required=True)
    p.add_argument("--out", required=True)
    args = p.parse_args(argv)
    metadata = json.loads(Path(args.metadata).read_text(encoding="utf-8"))
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(render_notice(metadata), encoding="utf-8")
    print(f"generate_legal: wrote {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
