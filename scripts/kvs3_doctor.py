#!/usr/bin/env python3
"""Compatibility entrypoint for the kvs3 doctor self-check (EN-13).

The implementation lives in `kvs3.tools.doctor` so `kvs3 doctor`,
`python -m kvs3.tools.doctor` and this script share one codepath.
"""
from __future__ import annotations

import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def _ensure_python_path() -> None:
    for cand in (os.environ.get("KVS3_SITE"), os.path.join(ROOT, "python")):
        if cand and os.path.isdir(os.path.join(cand, "kvs3")) and cand not in sys.path:
            sys.path.insert(0, cand)


_ensure_python_path()

import kvs3.tools.doctor as _doctor  # noqa: E402

for _name in dir(_doctor):
    if not _name.startswith("__"):
        globals()[_name] = getattr(_doctor, _name)
main = _doctor.main


if __name__ == "__main__":
    raise SystemExit(main())
