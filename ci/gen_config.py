#!/usr/bin/env python3
"""CI wrapper for python/kvs3/tools/gen_config.py (EN-26, priority 4).

Runs the schema generator in --check mode from the repository root so the
lint gate fails when generated Python/Rust/docs config artifacts are stale.
"""
from __future__ import annotations

import argparse
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="gen_config")
    p.add_argument("--check", action="store_true", default=True)
    p.add_argument("--write", action="store_true")
    args = p.parse_args(argv)
    tool = ROOT / "python" / "kvs3" / "tools" / "gen_config.py"
    if not tool.is_file():
        print(f"gen_config: missing generator {tool}; refusing to skip silently", file=sys.stderr)
        return 1
    env = os.environ.copy()
    cmd = [
        sys.executable,
        str(tool),
        "--schema", str(ROOT / "schema" / "config.json"),
        "--py-out", str(ROOT / "python" / "kvs3" / "_schema_gen.py"),
        "--rust-out", str(ROOT / "crates" / "kvs3-engine" / "src" / "config_gen.rs"),
        "--docs-out", str(ROOT / "docs" / "config-reference.md"),
    ]
    if not args.write:
        cmd.append("--check")
    res = subprocess.run(cmd, cwd=str(ROOT), env=env)
    return res.returncode


if __name__ == "__main__":
    raise SystemExit(main())
