#!/usr/bin/env python3
"""Record mocks3 error-response fixtures from a real RustFS 1.1.0 endpoint (EN-12).

Usage:
  python3 tests/mocks3/record_fixtures.py --endpoint http://host:9000 \
    --bucket kv-fixtures --access-key K --secret-key S --out tests/mocks3/fixtures/recorded

Normalizes dynamic `<RequestId>` values to `<REQUEST_ID>`.  Exits 78 when no
endpoint/credentials are configured so CI can report "not run" instead of
inventing fixtures from mocks3 itself.
"""
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests"))
from support.s3_raw import Creds, RawS3  # noqa: E402


def normalize(body: bytes) -> bytes:
    text = body.decode("utf-8", errors="replace")
    text = re.sub(r"<RequestId>[^<]*</RequestId>", "<RequestId>&lt;REQUEST_ID&gt;</RequestId>", text)
    text = re.sub(r"<HostId>[^<]*</HostId>", "<HostId>&lt;HOST_ID&gt;</HostId>", text)
    return text.encode("utf-8")


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="record_fixtures")
    p.add_argument("--endpoint", default="")
    p.add_argument("--bucket", default="kv-fixtures")
    p.add_argument("--access-key", default="")
    p.add_argument("--secret-key", default="")
    p.add_argument("--out", default=str(ROOT / "tests" / "mocks3" / "fixtures" / "recorded"))
    args = p.parse_args(argv)
    if not args.endpoint or not args.access_key or not args.secret_key:
        print("record_fixtures: no real RustFS endpoint/credentials configured; not run", file=sys.stderr)
        return 78
    raw = RawS3(args.endpoint)
    creds = Creds(args.access_key, args.secret_key)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    cases = {
        "not_found.xml": ("GET", f"/{args.bucket}/kv/ns/aa/bb/missing.kv", "", b""),
        "access_denied.xml": ("GET", f"/{args.bucket}/kv/ns/aa/bb/missing.kv", "", b""),
        "bad_name.xml": ("GET", f"/{args.bucket}/bad//key", "", b""),
        "precondition_failed.xml": ("PUT", f"/{args.bucket}/kv/cond.kv", "",
                                    b"x"),
    }
    for name, (method, path, query, body) in cases.items():
        headers = {"if-match": '"deadbeef"'} if name == "precondition_failed.xml" else {}
        if name == "access_denied.xml":
            c = Creds(args.access_key, "wrong-secret")
        else:
            c = creds
        status, _, resp = raw.request(method, path, query, creds=c, headers=headers, body=body)
        (out / name).write_text(f"HTTP/{status}\n", encoding="utf-8")
        (out / name.replace(".xml", ".body.xml")).write_bytes(normalize(resp))
        print(f"recorded {name} status={status}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
