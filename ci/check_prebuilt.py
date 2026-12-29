#!/usr/bin/env python3
"""Validate a prebuilt artifact directory for build-image --prebuilt (EN-30).

Requires SHA256SUMS + MANIFEST.json; rejects build id mismatch, missing files
and hash mismatches.  Never guesses wheels/binaries from dist or target.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path


def check_dir(root: Path, build_id: str, version: str | None = None) -> list[str]:
    errors: list[str] = []
    manifest_path = root / "MANIFEST.json"
    sums_path = root / "SHA256SUMS"
    if not manifest_path.is_file():
        errors.append(f"missing MANIFEST.json in {root}")
    if not sums_path.is_file():
        errors.append(f"missing SHA256SUMS in {root}")
    if errors:
        return errors
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        return [f"invalid MANIFEST.json: {exc}"]
    mid = manifest.get("build_id")
    if mid != build_id:
        errors.append(f"MANIFEST build_id {mid!r} != current build {build_id!r}")
    if version and manifest.get("version") not in (None, version):
        errors.append(f"MANIFEST version {manifest.get('version')!r} != {version!r}")
    entries = {}
    for line in sums_path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            errors.append(f"bad SHA256SUMS line: {line!r}")
            continue
        entries[parts[1].lstrip("*")] = parts[0]
    for rel, digest in entries.items():
        p = root / rel
        if not p.is_file():
            errors.append(f"missing artifact file {rel}")
            continue
        if hashlib.sha256(p.read_bytes()).hexdigest() != digest:
            errors.append(f"sha256 mismatch for {rel}")
    required = ["bin/kvcat", "bin/mocks3"]
    for rel in required:
        if not (root / rel).is_file():
            errors.append(f"missing required artifact {rel}")
    wheels = list((root / "wheel").glob("kvs3-*.whl")) if (root / "wheel").is_dir() else []
    if len(wheels) != 1:
        errors.append(f"expected exactly one wheel in wheel/, found {len(wheels)}")
    for rel in required + [str(w.relative_to(root)) for w in wheels]:
        if entries and rel not in entries:
            errors.append(f"{rel} not listed in SHA256SUMS")
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="check_prebuilt")
    p.add_argument("--dir", required=True)
    p.add_argument("--build-id", required=True)
    p.add_argument("--version", default=None)
    args = p.parse_args(argv)
    errors = check_dir(Path(args.dir), args.build_id, args.version)
    for e in errors:
        print(f"check_prebuilt: {e}", file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
