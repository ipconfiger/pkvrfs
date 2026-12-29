#!/usr/bin/env python3
"""Generate docs/support-matrix.md from ci/support.toml (EN-30)."""
from __future__ import annotations

import argparse
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def render(doc: dict) -> str:
    lines = [
        "# kvs3 support matrix (EN-30)",
        "",
        "Generated from ci/support.toml by ci/gen_support_matrix.py. Cells marked",
        "\"not-run\" have no recorded nightly green result yet; do not read them as",
        "evidence of support.",
        "",
        "| Component | Version/layout | Gate | Last green | Note |",
        "|---|---|---|---|---|",
    ]
    for c in doc.get("cell", []):
        lines.append(
            f"| {c.get('component', '')} | {c.get('version', '')} | {c.get('gate', '')} "
            f"| {c.get('last_green', 'not-run')} | {c.get('note', '')} |"
        )
    return "\n".join(lines) + "\n"


def check(root: Path) -> list[str]:
    doc = tomllib.loads((root / "ci" / "support.toml").read_text(encoding="utf-8"))
    target = root / "docs" / "support-matrix.md"
    if not target.is_file() or target.read_text(encoding="utf-8") != render(doc):
        return ["docs/support-matrix.md differs from generated output"]
    return []


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="gen_support_matrix")
    p.add_argument("--root", default=str(ROOT))
    p.add_argument("--write", action="store_true")
    args = p.parse_args(argv)
    root = Path(args.root).resolve()
    doc = tomllib.loads((root / "ci" / "support.toml").read_text(encoding="utf-8"))
    if args.write:
        (root / "docs" / "support-matrix.md").write_text(render(doc), encoding="utf-8")
        return 0
    errors = check(root)
    for e in errors:
        print(e, file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
