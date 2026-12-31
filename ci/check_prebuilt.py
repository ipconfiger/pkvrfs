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
    manifest_version = manifest.get("version")
    if not isinstance(manifest_version, str) or not manifest_version.strip():
        errors.append("MANIFEST missing explicit version")
    elif version and manifest_version != version:
        errors.append(f"MANIFEST version {manifest_version!r} != {version!r}")
    entries: dict[str, str] = {}
    for line in sums_path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            errors.append(f"bad SHA256SUMS line: {line!r}")
            continue
        digest, rel = parts[0], parts[1].lstrip("*")
        if len(digest) != 64 or any(c not in "0123456789abcdefABCDEF" for c in digest):
            errors.append(f"bad SHA256SUMS digest for {rel}: {digest!r}")
            continue
        entries[rel] = digest.lower()
    if not entries:
        errors.append("SHA256SUMS is empty")
    for rel, digest in entries.items():
        p = root / rel
        if not p.is_file():
            errors.append(f"missing artifact file {rel}")
            continue
        if hashlib.sha256(p.read_bytes()).hexdigest() != digest:
            errors.append(f"sha256 mismatch for {rel}")
    files_map = manifest.get("files")
    if not isinstance(files_map, dict) or not files_map:
        errors.append("MANIFEST missing files map")
        files_map = {}
    for rel, meta in sorted(files_map.items()):
        if not isinstance(meta, dict) or not meta.get("sha256"):
            errors.append(f"MANIFEST files entry {rel} missing sha256")
            continue
        sha = str(meta["sha256"]).lower()
        if len(sha) != 64 or any(c not in "0123456789abcdef" for c in sha):
            errors.append(f"MANIFEST files entry {rel} invalid sha256")
            continue
        p = root / rel
        if not p.is_file():
            errors.append(f"MANIFEST file missing from bundle: {rel}")
            continue
        data = p.read_bytes()
        if hashlib.sha256(data).hexdigest() != sha:
            errors.append(f"MANIFEST sha256 mismatch for {rel}")
        if "bytes" in meta and meta.get("bytes") != len(data):
            errors.append(f"MANIFEST bytes mismatch for {rel}")
        if rel not in entries:
            errors.append(f"{rel} not listed in SHA256SUMS")
        elif entries[rel] != sha:
            errors.append(f"MANIFEST/SHA256SUMS digest mismatch for {rel}")
    for rel in sorted(set(entries) - set(files_map) - {"MANIFEST.json"}):
        errors.append(f"{rel} listed in SHA256SUMS but missing from MANIFEST files map")
    required = ["bin/kvcat", "bin/mocks3"]
    for rel in required:
        if not (root / rel).is_file():
            errors.append(f"missing required artifact {rel}")
        if rel not in files_map:
            errors.append(f"required artifact {rel} missing from MANIFEST files map")
    wheels = list((root / "wheel").glob("kvs3-*.whl")) if (root / "wheel").is_dir() else []
    if len(wheels) != 1:
        errors.append(f"expected exactly one wheel in wheel/, found {len(wheels)}")
    for rel in required + [str(w.relative_to(root)) for w in wheels]:
        if rel not in entries:
            errors.append(f"{rel} not listed in SHA256SUMS")
        if rel not in files_map:
            errors.append(f"{rel} not in MANIFEST files map")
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
