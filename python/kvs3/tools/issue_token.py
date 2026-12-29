"""Issue per-instance HMAC tokens from a fleet key file (AV-09 helper).

Usage:
  python -m kvs3.tools.issue_token --key-file F --instance A [--instance B]
Outputs one line per instance: "<instance_id> <token>".
"""
from __future__ import annotations

import argparse
import sys
from typing import Optional

from .. import identity


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(prog="python -m kvs3.tools.issue_token")
    parser.add_argument("--key-file", required=True)
    parser.add_argument("--instance", action="append", default=[])
    args = parser.parse_args(argv)
    if not args.instance:
        parser.error("at least one --instance is required")
    sf = identity.FleetKeyFile(args.key_file)
    keys = sf.current_keys()
    if not keys:
        print("issue_token: cannot read fleet key file", file=sys.stderr)
        return 1
    key = keys[0]
    for inst in args.instance:
        print(f"{inst} {identity.derive_instance_token(key, inst)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
