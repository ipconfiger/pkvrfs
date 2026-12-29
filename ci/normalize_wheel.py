#!/usr/bin/env python3
"""Normalize a wheel for reproducible builds (EN-30).

Reorders entries deterministically (dist-info last), fixes timestamps to
SOURCE_DATE_EPOCH (>=1980), normalizes permissions, and rewrites RECORD hashes.
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import sys
import time
import zipfile
from pathlib import Path


def b64url_nopad(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def normalize(src: Path, dst: Path, epoch: int) -> None:
    stamp = time.gmtime(max(int(epoch), 315532800))[:6]
    with zipfile.ZipFile(src) as zi:
        files = {i.filename: zi.read(i) for i in zi.infolist() if not i.is_dir()}
    rec = next((n for n in files if n.endswith(".dist-info/RECORD")), None)
    if rec is None:
        raise ValueError("wheel missing .dist-info/RECORD")
    rows = [
        f"{n},sha256={b64url_nopad(hashlib.sha256(d).digest())},{len(d)}"
        for n, d in sorted(files.items()) if n != rec
    ]
    files[rec] = ("\n".join([*rows, f"{rec},,"]) + "\n").encode("utf-8")
    names = sorted(files, key=lambda n: (".dist-info/" in n, n))
    dst.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(dst, "w") as zo:
        for n in names:
            info = zipfile.ZipInfo(n, stamp)
            info.external_attr = (0o100755 if n.endswith(".so") else 0o100644) << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            zo.writestr(info, files[n], zipfile.ZIP_DEFLATED, 6)


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="normalize_wheel")
    p.add_argument("src")
    p.add_argument("dst")
    p.add_argument("--epoch", type=int, default=int(__import__("os").environ.get("SOURCE_DATE_EPOCH", "315532800")))
    args = p.parse_args(argv)
    try:
        normalize(Path(args.src), Path(args.dst), args.epoch)
    except Exception as exc:  # noqa: BLE001
        print(f"normalize_wheel: {exc}", file=sys.stderr)
        return 1
    print(f"normalize_wheel: wrote {args.dst}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
