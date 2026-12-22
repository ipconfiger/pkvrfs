#!/usr/bin/env python3
"""Fail closed if a kvs3 wheel is stale, wrong shape, or contains pycache."""
import hashlib
import os
import re
import sys
import zipfile

def main():
    if len(sys.argv) < 2:
        print("usage: verify_wheel.py WHEEL [EXPECTED_VERSION]", file=sys.stderr)
        return 2
    whl = sys.argv[1]
    expected_version = sys.argv[2] if len(sys.argv) > 2 else None
    if not os.path.isfile(whl):
        print(f"verify_wheel: missing {whl}", file=sys.stderr)
        return 1
    if not re.search(r"kvs3-\d[^/]*-cp312-abi3-manylinux_2_34_x86_64\.whl$", os.path.basename(whl)):
        print(f"verify_wheel: unexpected wheel filename {os.path.basename(whl)}", file=sys.stderr)
        return 1
    with zipfile.ZipFile(whl) as z:
        names = z.namelist()
    required = [
        "kvs3/_native.abi3.so",
        "kvs3/tools/configure.py",
        "kvs3/tools/lint.py",
        "kvs3/tools/fingerprint.py",
        "kvs3/tools/warmup.py",
        "kvs3/vllm_tier.py",
        "kvs3/config.py",
        "kvs3/policies.py",
        "kvs3/namespace.py",
    ]
    missing = [n for n in required if n not in names]
    if missing:
        print(f"verify_wheel: stale/incomplete wheel, missing: {missing}", file=sys.stderr)
        return 1
    pycache = [n for n in names if "__pycache__" in n or n.endswith(".pyc")]
    if pycache:
        print(f"verify_wheel: wheel contains bytecode cache entries: {pycache[:3]}", file=sys.stderr)
        return 1
    if expected_version:
        meta = [n for n in names if n.startswith(f"kvs3-{expected_version}.dist-info/") and n.endswith("/METADATA")]
        if not meta:
            print(f"verify_wheel: dist-info version {expected_version} not found", file=sys.stderr)
            return 1
    h = hashlib.sha256()
    with open(whl, "rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    print(f"verify_wheel: ok {os.path.basename(whl)} sha256={h.hexdigest()}")
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
