#!/usr/bin/env python3
"""Record mocks3 error-response fixtures from a real RustFS 1.1.0 endpoint (EN-12).

Usage:
  python3 tests/mocks3/record_fixtures.py --endpoint http://host:9000 \
    --bucket kv-fixtures --access-key K --secret-key S \
    --denied-access-key DK --denied-secret-key DS \
    --out tests/mocks3/fixtures/recorded

The bucket and the precondition target object are created first; the
`access_denied` case uses a real low-privilege account that may not read
`kv/` objects (not a wrong-secret signature failure).  Each case records the
status line, response headers and normalized XML body plus a manifest that
tests/mocks3/test_recorded_fixtures.py replays against mocks3.

Normalizes dynamic `<RequestId>`/`<HostId>` values to fixed placeholders.
Exits 78 when no endpoint/credentials are configured so CI can report "not
run" instead of inventing fixtures from mocks3 itself.
"""
from __future__ import annotations

import argparse
import base64
import json
import re
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests"))
from support.s3_raw import Creds, RawS3  # noqa: E402


def normalize(body: bytes) -> bytes:
    text = body.decode("utf-8", errors="replace")
    text = re.sub(r"<RequestId>[^<]*</RequestId>", "<RequestId>&lt;REQUEST_ID&gt;</RequestId>", text)
    text = re.sub(r"<HostId>[^<]*</HostId>", "<HostId>&lt;HOST_ID&gt;</HostId>", text)
    return text.encode("utf-8")


def _ensure_bucket(raw: RawS3, bucket: str, creds: Creds) -> None:
    status, _, _ = raw.request("HEAD", f"/{bucket}", creds=creds)
    if status in (200, 204):
        return
    if status != 404:
        raise RuntimeError(f"HEAD bucket {bucket} failed with status {status}")
    status, _, body = raw.request("PUT", f"/{bucket}", creds=creds, body=b"")
    if status not in (200, 204, 409):
        raise RuntimeError(f"create bucket {bucket} failed with status {status}: {body!r}")


def _prepare_precondition_object(raw: RawS3, bucket: str, creds: Creds) -> None:
    status, _, body = raw.request(
        "PUT", f"/{bucket}/kv/cond.kv", creds=creds, body=b"x"
    )
    if status not in (200, 204):
        raise RuntimeError(f"create precondition object failed with status {status}: {body!r}")


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="record_fixtures")
    p.add_argument("--endpoint", default="")
    p.add_argument("--bucket", default="kv-fixtures")
    p.add_argument("--access-key", default="")
    p.add_argument("--secret-key", default="")
    p.add_argument("--denied-access-key", default="")
    p.add_argument("--denied-secret-key", default="")
    p.add_argument("--out", default=str(ROOT / "tests" / "mocks3" / "fixtures" / "recorded"))
    args = p.parse_args(argv)
    missing = [
        name
        for name, value in (
            ("--endpoint", args.endpoint),
            ("--access-key", args.access_key),
            ("--secret-key", args.secret_key),
        )
        if not value
    ]
    if missing:
        print(
            "record_fixtures: no real RustFS endpoint/credentials configured "
            f"(missing {', '.join(missing)}); not run",
            file=sys.stderr,
        )
        return 78
    if not args.denied_access_key or not args.denied_secret_key:
        print(
            "record_fixtures: --denied-access-key/--denied-secret-key "
            "(real low-privilege account for AccessDenied) required; not run",
            file=sys.stderr,
        )
        return 78

    raw = RawS3(args.endpoint)
    creds = Creds(args.access_key, args.secret_key)
    denied = Creds(args.denied_access_key, args.denied_secret_key)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)

    try:
        _ensure_bucket(raw, args.bucket, creds)
        _prepare_precondition_object(raw, args.bucket, creds)
    except RuntimeError as exc:
        print(f"record_fixtures: setup failed: {exc}", file=sys.stderr)
        return 2

    # stem -> (method, path, query, headers, body, expected_status, expected_code, actor)
    cases = {
        "not_found": (
            "GET", f"/{args.bucket}/kv/ns/aa/bb/missing.kv", "", {}, b"",
            404, "NoSuchKey", "admin",
        ),
        "access_denied": (
            "GET", f"/{args.bucket}/kv/cond.kv", "", {}, b"",
            403, "AccessDenied", "denied",
        ),
        "bad_name": (
            "GET", f"/{args.bucket}/bad//key", "", {}, b"",
            400, "InvalidObjectName", "admin",
        ),
        "precondition_failed": (
            "PUT", f"/{args.bucket}/kv/cond.kv", "", {"if-match": '"deadbeef"'}, b"x",
            412, "PreconditionFailed", "admin",
        ),
    }
    manifest = {
        "schema": "kvs3-fixture-record/1",
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "endpoint": args.endpoint,
        "bucket": args.bucket,
        "cases": {},
    }
    failures: list[str] = []
    for stem, (method, path, query, headers, body, exp_status, exp_code, actor) in cases.items():
        use = denied if actor == "denied" else creds
        status, resp_headers, resp_body = raw.request(
            method, path, query, creds=use, headers=headers, body=body
        )
        normalized = normalize(resp_body)
        code_match = re.search(rb"<Code>([^<]+)</Code>", normalized)
        code = code_match.group(1).decode("utf-8", errors="replace") if code_match else ""
        if status != exp_status or code != exp_code:
            failures.append(
                f"{stem}: expected {exp_status}/{exp_code}, got {status}/{code or '<no code>'}"
            )
        (out / f"{stem}.xml").write_text(f"HTTP/{status}\n", encoding="utf-8")
        (out / f"{stem}.body.xml").write_bytes(normalized)
        (out / f"{stem}.headers.json").write_text(
            json.dumps(resp_headers, indent=2, sort_keys=True), encoding="utf-8"
        )
        manifest["cases"][stem] = {
            "method": method,
            "path": path,
            "query": query,
            "headers": headers,
            "body_b64": base64.b64encode(body).decode("ascii"),
            "expected_status": exp_status,
            "expected_code": exp_code,
            "status": status,
            "code": code,
            "actor": actor,
            "status_file": f"{stem}.xml",
            "body_file": f"{stem}.body.xml",
            "headers_file": f"{stem}.headers.json",
        }
        print(f"recorded {stem} status={status} code={code}")
    (out / "manifest.json").write_text(
        json.dumps(manifest, indent=2, sort_keys=True), encoding="utf-8"
    )
    if failures:
        for line in failures:
            print(f"record_fixtures: {line}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
