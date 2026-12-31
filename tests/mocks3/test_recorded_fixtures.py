"""Replay real RustFS-recorded error fixtures against mocks3 (EN-12/MS-06)."""
from __future__ import annotations

import base64
import json
import os
import re
from pathlib import Path

import pytest

from support.harness import MockS3
from support.s3_raw import Creds, RawS3

ROOT = Path(__file__).resolve().parents[2]
RECORDED = Path(
    os.environ.get(
        "KVS3_FIXTURES_RECORDED",
        str(ROOT / "tests" / "mocks3" / "fixtures" / "recorded"),
    )
)
ACCOUNTS = ROOT / "tests" / "mocks3" / "fixtures" / "accounts.json"
ADMIN = Creds("mocks3admin", "mocks3adminsecret")
DENIED = Creds("kvs3denied", "kvs3deniedsecret")


def _normalize(body: bytes) -> bytes:
    text = body.decode("utf-8", errors="replace")
    text = re.sub(
        r"<RequestId>[^<]*</RequestId>",
        "<RequestId>&lt;REQUEST_ID&gt;</RequestId>",
        text,
    )
    text = re.sub(
        r"<HostId>[^<]*</HostId>",
        "<HostId>&lt;HOST_ID&gt;</HostId>",
        text,
    )
    return text.encode("utf-8")


def _code(body: bytes) -> bytes:
    m = re.search(rb"<Code>([^<]+)</Code>", body)
    assert m is not None, body
    return m.group(1)


def test_recorded_rustfs_fixtures_match_mocks3():
    manifest_path = RECORDED / "manifest.json"
    if not manifest_path.exists():
        pytest.skip(
            "no RustFS-recorded fixtures present; run tests/mocks3/record_fixtures.py "
            "against a real RustFS 1.1.0 endpoint to populate fixtures/recorded"
        )
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    assert manifest.get("schema") == "kvs3-fixture-record/1"
    bucket = manifest["bucket"]
    proc = MockS3(
        accounts=str(ACCOUNTS),
        strict_buckets=True,
        buckets=[bucket],
    )
    try:
        raw = RawS3(proc.url)
        status, _, body = raw.request(
            "PUT", f"/{bucket}/kv/cond.kv", creds=ADMIN, body=b"x"
        )
        assert status == 200, body
        for stem, case in manifest["cases"].items():
            rec_status = int(
                (RECORDED / case["status_file"]).read_text(encoding="utf-8")
                .strip()
                .split("/")[1]
            )
            rec_body = (RECORDED / case["body_file"]).read_bytes()
            assert rec_status == case["status"] == case["expected_status"], stem
            assert _code(rec_body) == case["code"].encode() == case["expected_code"].encode()
            creds = DENIED if case["actor"] == "denied" else ADMIN
            req_body = base64.b64decode(case["body_b64"])
            status, headers, resp = raw.request(
                case["method"],
                case["path"],
                case["query"],
                creds=creds,
                headers=case["headers"],
                body=req_body,
            )
            assert status == rec_status, stem
            assert "xml" in headers.get("content-type", ""), (stem, headers)
            norm = _normalize(resp)
            assert _code(norm) == _code(rec_body), stem
            assert norm == rec_body, f"{stem}: mocks3 body diverges from recorded RustFS fixture"
    finally:
        proc.stop()
