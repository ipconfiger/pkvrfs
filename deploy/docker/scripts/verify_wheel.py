#!/usr/bin/env python3
"""Fail closed if a kvs3 wheel is stale, wrong shape, or contains pycache."""
import hashlib
import os
import re
import sys
import zipfile


def _parse_args(argv):
    whl = None
    expected_version = None
    expected_build_id = None
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg == "--version":
            i += 1
            if i >= len(argv):
                print("verify_wheel: --version requires a value", file=sys.stderr)
                return None, None, None, 2
            expected_version = argv[i]
        elif arg.startswith("--version="):
            expected_version = arg.split("=", 1)[1]
        elif arg == "--build-id":
            i += 1
            if i >= len(argv):
                print("verify_wheel: --build-id requires a value", file=sys.stderr)
                return None, None, None, 2
            expected_build_id = argv[i]
        elif arg.startswith("--build-id="):
            expected_build_id = arg.split("=", 1)[1]
        elif arg.startswith("-"):
            print(f"verify_wheel: unknown option {arg}", file=sys.stderr)
            return None, None, None, 2
        elif whl is None:
            whl = arg
        elif expected_version is None:
            expected_version = arg
        else:
            print(f"verify_wheel: unexpected argument {arg}", file=sys.stderr)
            return None, None, None, 2
        i += 1
    return whl, expected_version, expected_build_id, 0


def main():
    whl, expected_version, expected_build_id, err = _parse_args(sys.argv[1:])
    if err:
        return err
    if not whl:
        print("usage: verify_wheel.py WHEEL [EXPECTED_VERSION] "
              "[--version VERSION] [--build-id 40HEX[-dirty]]", file=sys.stderr)
        return 2
    if expected_build_id is not None and not re.fullmatch(r"[0-9a-f]{40}(-dirty)?", expected_build_id):
        print(f"verify_wheel: invalid build id {expected_build_id!r}", file=sys.stderr)
        return 1
    if not os.path.isfile(whl):
        print(f"verify_wheel: missing {whl}", file=sys.stderr)
        return 1
    if not re.search(r"kvs3-\d[^/]*-cp312-abi3-manylinux_2_34_x86_64\.whl$", os.path.basename(whl)):
        print(f"verify_wheel: unexpected wheel filename {os.path.basename(whl)}", file=sys.stderr)
        return 1
    with zipfile.ZipFile(whl) as z:
        names = z.namelist()
        native = z.read("kvs3/_native.abi3.so") if "kvs3/_native.abi3.so" in names else b""
        dist_infos = sorted({n.split("/", 1)[0] for n in names if n.endswith(".dist-info/METADATA")})
        if len(dist_infos) != 1:
            print(f"verify_wheel: expected one dist-info METADATA, got {dist_infos}", file=sys.stderr)
            return 1
        dist = dist_infos[0]
        meta_text = z.read(f"{dist}/METADATA").decode("utf-8", errors="replace")
        req_py = [ln.split(":", 1)[1].strip() for ln in meta_text.splitlines()
                  if ln.lower().startswith("requires-python:")]
        if not req_py or not re.search(r">=\s*3\.12", req_py[0]):
            print(f"verify_wheel: Requires-Python must include >=3.12 (got {req_py!r})",
                  file=sys.stderr)
            return 1
        record_path = f"{dist}/RECORD"
        if record_path not in names:
            print(f"verify_wheel: missing {record_path}", file=sys.stderr)
            return 1
        import base64
        import csv
        import io
        rows = list(csv.reader(io.StringIO(z.read(record_path).decode("utf-8"))))
        listed = set()
        for row in rows:
            if not row:
                continue
            rel = row[0]
            listed.add(rel)
            if rel == record_path:
                continue
            if rel not in names:
                print(f"verify_wheel: RECORD references missing file {rel}", file=sys.stderr)
                return 1
            data = z.read(rel)
            if len(row) >= 3 and row[2]:
                try:
                    if int(row[2]) != len(data):
                        print(f"verify_wheel: RECORD size mismatch for {rel}", file=sys.stderr)
                        return 1
                except ValueError:
                    print(f"verify_wheel: bad RECORD size for {rel}", file=sys.stderr)
                    return 1
            if len(row) >= 2 and row[1]:
                if not row[1].startswith("sha256="):
                    print(f"verify_wheel: unsupported RECORD hash for {rel}: {row[1]}",
                          file=sys.stderr)
                    return 1
                import hashlib as _h
                want = row[1].split("=", 1)[1]
                got = base64.urlsafe_b64encode(_h.sha256(data).digest()).rstrip(b"=").decode("ascii")
                if got != want:
                    print(f"verify_wheel: RECORD hash mismatch for {rel}", file=sys.stderr)
                    return 1
        unlisted = sorted(set(names) - listed - {record_path})
        if unlisted:
            print(f"verify_wheel: files missing from RECORD: {unlisted[:5]}", file=sys.stderr)
            return 1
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
    if expected_build_id:
        if expected_build_id.encode("ascii") not in native:
            print(f"verify_wheel: build id {expected_build_id} not found in kvs3/_native.abi3.so",
                  file=sys.stderr)
            return 1
    h = hashlib.sha256()
    with open(whl, "rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    print(f"verify_wheel: ok {os.path.basename(whl)} sha256={h.hexdigest()}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())