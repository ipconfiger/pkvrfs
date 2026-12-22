"""kvs3-smoke-keyname: Day-1 key name validation tool."""
from __future__ import annotations

import argparse
import sys
from typing import Iterable, Optional


def bad_key_names(keys: Iterable[str]) -> list[str]:
    bad = []
    for k in keys:
        if not isinstance(k, str) or not k or k.startswith("/") or "//" in k:
            bad.append(k)
    return bad


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(prog="kvs3-smoke-keyname")
    parser.add_argument("keys", nargs="*")
    args = parser.parse_args(argv)
    bad = bad_key_names(args.keys)
    if bad:
        for k in bad:
            print(f"invalid key name: {k!r}", file=sys.stderr)
        return 1
    print("ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
