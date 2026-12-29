"""mocks3 IAM / SigV4 contract tests (TS-3) loaded from deploy/iam/*.json."""
from __future__ import annotations

import hashlib
import hmac
import time
import urllib.error
import urllib.parse
import urllib.request

import pytest

from support.harness import TEST_AK, TEST_SK, MockS3
from support.iam_eval import arn, has_list_bucket_prefix_condition, load_policy, policy_allows


def test_iam_policies_least_privilege_matrix():
    inst = load_policy("instance-policy.json")
    kvcat = load_policy("kvcat-policy.json")
    assert inst["Version"] == "2012-10-17" and kvcat["Version"] == "2012-10-17"
    # R2-12: ListBucket must not carry an s3:prefix condition (missing -> 404).
    assert not has_list_bucket_prefix_condition(inst)
    assert not has_list_bucket_prefix_condition(kvcat)

    # Instance account: read/write its kv data + namespace descriptor, read only meta snapshots.
    assert policy_allows(inst, "s3:GetObject", arn("kv-tier1", "kv/ns/aa/bb/ab-g0.kv"))
    assert policy_allows(inst, "s3:PutObject", arn("kv-tier1", "kv/ns/aa/bb/ab-g0.kv"))
    assert policy_allows(inst, "s3:GetObject", arn("kv-tier1", "_ns/ns.json"))
    assert policy_allows(inst, "s3:PutObject", arn("kv-tier1", "_ns/ns.json"))
    assert not policy_allows(inst, "s3:DeleteObject", arn("kv-tier1", "kv/x"))
    assert not policy_allows(inst, "s3:PutObject", arn("kvcat-meta", "_epoch/kv-tier1.json"))
    assert not policy_allows(inst, "s3:GetObject", arn("kvcat-meta", "_epoch/kv-tier1.json"))
    assert policy_allows(inst, "s3:ListBucket", arn("kv-tier1"))
    # Missing object semantics: with ListBucket granted -> 404, without -> 403.
    def missing_status(policy):
        can_list = policy_allows(policy, "s3:ListBucket", arn("kv-tier1"))
        can_get = policy_allows(policy, "s3:GetObject", arn("kv-tier1", "kv/missing"))
        if not can_get:
            return 403
        return 404 if can_list else 403
    assert missing_status(inst) == 404
    assert missing_status(kvcat) == 404
    # Simulated policy without ListBucket yields 403 on missing object.
    no_list = {"Statement": [s for s in inst["Statement"]
                             if not any("ListBucket" in a for a in (
                                 s.get("Action") if isinstance(s.get("Action"), list) else [s.get("Action", "")]))]}
    assert missing_status(no_list) == 403

    # kvcat account: read/delete data rows, read namespace descriptors, read/write epoch + meta state.
    assert policy_allows(kvcat, "s3:GetObject", arn("kv-tier1", "kv/ns/aa/bb/ab-g0.kv"))
    assert not policy_allows(kvcat, "s3:PutObject", arn("kv-tier1", "kv/ns/aa/bb/ab-g0.kv"))
    assert policy_allows(kvcat, "s3:DeleteObject", arn("kv-tier1", "kv/ns/aa/bb/ab-g0.kv"))
    assert policy_allows(kvcat, "s3:GetObject", arn("kv-tier1", "_ns/ns.json"))
    assert not policy_allows(kvcat, "s3:PutObject", arn("kv-tier1", "_ns/ns.json"))
    assert policy_allows(kvcat, "s3:ListBucket", arn("kv-tier1"))
    assert policy_allows(kvcat, "s3:ListBucket", arn("kvcat-meta"))
    assert policy_allows(kvcat, "s3:GetObject", arn("kvcat-meta", "_epoch/kv-tier1.json"))
    assert policy_allows(kvcat, "s3:PutObject", arn("kvcat-meta", "_epoch/kv-tier1.json"))
    assert policy_allows(kvcat, "s3:GetObject", arn("kvcat-meta", "kvcat-meta/kv-tier1/ns-1/state-latest.zst"))
    assert policy_allows(kvcat, "s3:PutObject", arn("kvcat-meta", "kvcat-meta/kv-tier1/ns-1/state-latest.zst"))
    assert policy_allows(kvcat, "s3:DeleteObject", arn("kvcat-meta", "kvcat-meta/kv-tier1/ns-1/state-latest.zst"))
    # LEASE/RULES remain immutable to delete via explicit Deny.
    assert not policy_allows(kvcat, "s3:DeleteObject", arn("kvcat-meta", "kvcat-meta/kv-tier1/LEASE"))
    # Instance account must not be able to mutate shared meta state.
    assert not policy_allows(inst, "s3:DeleteObject", arn("kvcat-meta", "kvcat-meta/kv-tier1/ns-1/state-latest.zst"))


def _uri_encode(s: str, slash: bool = True) -> str:
    safe = "-_.~" if slash else "-_.~/"
    return urllib.parse.quote(s, safe=safe)


def sign_request(method: str, path: str, query: str, headers: dict, payload: bytes,
                 ak: str, sk: str, region: str = "us-east-1", amz_date: str | None = None,
                 tamper: str | None = None) -> dict:
    """Independent AWS SigV4 signer (not importing the Rust implementation)."""
    now = time.gmtime()
    if amz_date is None:
        amz_date = time.strftime("%Y%m%dT%H%M%SZ", now)
    date = amz_date[:8]
    payload_hash = hashlib.sha256(payload).hexdigest()
    h = {k.lower(): v for k, v in headers.items()}
    h["x-amz-date"] = amz_date
    h["x-amz-content-sha256"] = payload_hash
    signed = sorted(h)
    canonical_headers = "".join(f"{k}:{h[k].strip()}\n" for k in signed)
    signed_headers = ";".join(signed)
    pairs = []
    for part in query.split("&") if query else []:
        k, _, v = part.partition("=")
        pairs.append((_uri_encode(urllib.parse.unquote(k)), _uri_encode(urllib.parse.unquote(v))))
    pairs.sort()
    canonical_query = "&".join(f"{k}={v}" for k, v in pairs)
    canonical_request = "\n".join([
        method,
        "/" + _uri_encode(path.lstrip("/") if path.startswith("/") else path, False),
        canonical_query,
        canonical_headers,
        signed_headers,
        payload_hash,
    ])
    scope = f"{date}/{region}/s3/aws4_request"
    string_to_sign = "\n".join([
        "AWS4-HMAC-SHA256", amz_date, scope,
        hashlib.sha256(canonical_request.encode()).hexdigest(),
    ])
    def _hm(key: bytes, msg: str) -> bytes:
        return hmac.new(key, msg.encode(), hashlib.sha256).digest()
    signing_key = _hm(_hm(_hm(_hm(("AWS4" + sk).encode(), date), region), "s3"), "aws4_request")
    sig = hmac.new(signing_key, string_to_sign.encode(), hashlib.sha256).hexdigest()
    out = dict(headers)
    out["x-amz-date"] = amz_date
    out["x-amz-content-sha256"] = payload_hash
    out["Authorization"] = (
        f"AWS4-HMAC-SHA256 Credential={ak}/{scope}, SignedHeaders={signed_headers}, Signature={sig}"
    )
    if tamper == "header":
        out["x-amz-meta-tampered"] = "1"
    return out


def _http(method: str, url: str, headers: dict, body: bytes | None = None):
    req = urllib.request.Request(url, data=body, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=5) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as exc:
        return exc.code, exc.read()


@pytest.fixture
def mocks3():
    s = MockS3()
    try:
        yield s
    finally:
        s.stop()


def test_independent_sigv4_against_mocks3(mocks3):
    host = f"127.0.0.1:{mocks3.port}"
    path = "/kv-tier1/kv/missing"
    url = f"http://{host}/kv-tier1/kv/missing"
    headers = sign_request("GET", path, "", {"host": host}, b"", TEST_AK, TEST_SK)
    status, body = _http("GET", url, headers)
    assert status == 404 and b"NoSuchKey" in body
    # Wrong secret is rejected.
    bad = sign_request("GET", path, "", {"host": host}, b"", TEST_AK, "wrong-secret")
    status, body = _http("GET", url, bad)
    assert status == 403 and b"AccessDenied" in body
    # Expired timestamp is rejected.
    old_date = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(time.time() - 7200))
    expired = sign_request("GET", path, "", {"host": host}, b"", TEST_AK, TEST_SK, amz_date=old_date)
    status, _ = _http("GET", url, expired)
    assert status == 403
    # Tampering with a signed header after signing invalidates the signature.
    signed_h = sign_request("GET", path, "", {"host": host, "x-amz-meta-kv-key": "orig"},
                            b"", TEST_AK, TEST_SK)
    signed_h["x-amz-meta-kv-key"] = "changed"
    status, _ = _http("GET", url, signed_h)
    assert status == 403
    # PUT then GET roundtrip with independent signatures.
    put_path = "/kv-tier1/kv/ns/aa/bb/abcd-g0.kv"
    put_headers = sign_request("PUT", put_path, "", {"host": host,
                                                     "x-amz-meta-kv-key": "abcd-g0"},
                               b"payload", TEST_AK, TEST_SK)
    status, _ = _http("PUT", f"http://{host}{put_path}", put_headers, body=b"payload")
    assert status in (200, 204)
    get_headers = sign_request("GET", put_path, "", {"host": host}, b"", TEST_AK, TEST_SK)
    status, body = _http("GET", f"http://{host}{put_path}", get_headers)
    assert status == 200 and body == b"payload"
