#!/usr/bin/env python3
"""Compare two artifact builds by SHA256SUMS (EN-30)."""
from __future__ import annotations

import argparse
import sys
from pathlib import Path


def load_sums(path: Path) -> dict[str, str]:
    out = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            raise ValueError(f"bad SHA256SUMS line: {line!r}")
        digest, name = parts
        out[name.lstrip("*")] = digest
    return out


def compare(a: Path, b: Path) -> list[str]:
    sa, sb = load_sums(a), load_sums(b)
    errors = []
    for name in sorted(set(sa) | set(sb)):
        if name not in sa:
            errors.append(f"only in B: {name}")
        elif name not in sb:
            errors.append(f"only in A: {name}")
        elif sa[name] != sb[name]:
            errors.append(f"hash differs: {name} A={sa[name]} B={sb[name]}")
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="compare_artifacts")
    p.add_argument("a")
    p.add_argument("b")
    args = p.parse_args(argv)
    try:
        errors = compare(Path(args.a), Path(args.b))
    except Exception as exc:  # noqa: BLE001
        print(f"compare_artifacts: {exc}", file=sys.stderr)
        return 1
    for e in errors:
        print(e, file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
