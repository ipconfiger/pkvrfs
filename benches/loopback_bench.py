#!/usr/bin/env python3
"""Deprecated loopback benchmark.

EN-06 replaced this script with the zero-copy peer and engine driver:

    crates/kvs3-bench/py/engine_bench.py

Run `python3 crates/kvs3-bench/py/engine_bench.py --help` for scenarios.
`benches/profile_segments.py` remains until CS-06 reworks segment profiling.
"""
import sys

print(
    "benches/loopback_bench.py was removed by EN-06; use "
    "crates/kvs3-bench/py/engine_bench.py",
    file=sys.stderr,
)
raise SystemExit(2)
