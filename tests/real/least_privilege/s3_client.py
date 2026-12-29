"""Minimal stdlib SigV4 S3 client for the EN-09 real RustFS fixtures.

Used only by tests to create buckets, seed/check objects and run the LP-08
denied-action matrix through s3_tap.  Credentials never leave the process.
"""
from __future__ import annotations

import hashlib
import hmac
import http.client
import time
import urllib.parse
from dataclasses import dataclass


@dataclass
class S3Result:
    status: int
    headers: dict[str, str]
    body: bytes

    @property
    def text(self) -> str:
        return self.body.decode("utf-8", errors="replace")

    def header(self, name: str, default: str = "") -> str:
        return self.headers.get(name.lower(), default)


def _uri_encode(s: str, *, slash: bool = True) -> str:
    safe = "-_.~/" if slash else "-_.~"
    return urllib.parse.quote(str(s), safe=safe)


def _hmac(key: bytes, msg: str) -> bytes:
    return hmac.new(key, msg.encode(), hashlib.sha256).digest()


def _query_pairs(query) -> list[tuple[str, str]]:
    if not query:
        return []
    if isinstance(query, str):
        pairs = urllib.parse.parse_qsl(query, keep_blank_values=True)
    elif isinstance(query, dict):
        pairs = []
        for k, vals in query.items():
            if isinstance(vals, (list, tuple)):
                for v in vals:
                    pairs.append((str(k), "" if v is None else str(v)))
            else:
                pairs.append((str(k), "" if vals is None else str(vals)))
    else:
        pairs = [(str(k), "" if v is None else str(v)) for k, v in query]
    return pairs


def _canonical_query(pairs: list[tuple[str, str]]) -> str:
    enc = sorted((_uri_encode(k, slash=False), _uri_encode(v, slash=False))
                 for k, v in pairs)
    return "&".join(f"{k}={v}" for k, v in enc)


def request(base_url: str, method: str, bucket: str, key: str | None = None,
            *, ak: str, sk: str, query=None, body: bytes = b"",
            headers: dict | None = None, region: str = "us-east-1",
            timeout: float = 30.0, sign: bool = True) -> S3Result:
    method = method.upper()
    parsed = urllib.parse.urlsplit(base_url)
    host = parsed.netloc
    path = "/" + urllib.parse.quote(bucket, safe="-_.~")
    if key is not None:
        path += "/" + urllib.parse.quote(key, safe="/-_.~")
    pairs = _query_pairs(query)
    canonical_query = _canonical_query(pairs)
    target = path + ("?" + canonical_query if canonical_query else "")
    if parsed.path and parsed.path != "/":
        # base_url should be scheme://host:port; keep path empty in fixtures.
        target = parsed.path.rstrip("/") + target

    raw_headers = {"host": host}
    if headers:
        raw_headers.update({k.lower(): str(v) for k, v in headers.items()})
    if body or method in ("PUT", "POST"):
        raw_headers.setdefault("content-type", "application/octet-stream")
    if sign:
        now = time.gmtime()
        amz_date = time.strftime("%Y%m%dT%H%M%SZ", now)
        date = amz_date[:8]
        payload_hash = hashlib.sha256(body).hexdigest()
        raw_headers["x-amz-date"] = amz_date
        raw_headers["x-amz-content-sha256"] = payload_hash
        lower = {k: " ".join(v.strip().split()) for k, v in raw_headers.items()}
        signed = sorted(lower)
        canonical_headers = "".join(f"{k}:{lower[k]}\n" for k in signed)
        signed_headers = ";".join(signed)
        canonical_request = "\n".join([
            method, path, canonical_query,
            canonical_headers, signed_headers, payload_hash,
        ])
        scope = f"{date}/{region}/s3/aws4_request"
        sts = "\n".join([
            "AWS4-HMAC-SHA256", amz_date, scope,
            hashlib.sha256(canonical_request.encode()).hexdigest(),
        ])
        k = _hmac(("AWS4" + sk).encode(), date)
        k = _hmac(k, region)
        k = _hmac(k, "s3")
        k = _hmac(k, "aws4_request")
        sig = hmac.new(k, sts.encode(), hashlib.sha256).hexdigest()
        raw_headers["authorization"] = (
            f"AWS4-HMAC-SHA256 Credential={ak}/{scope}, "
            f"SignedHeaders={signed_headers}, Signature={sig}"
        )
    if body or method in ("PUT", "POST"):
        raw_headers["content-length"] = str(len(body))

    conn = http.client.HTTPConnection(parsed.hostname, parsed.port or 80,
                                      timeout=timeout)
    try:
        conn.request(method, target, body=body if body else None,
                     headers=raw_headers)
        resp = conn.getresponse()
        data = resp.read()
        hdrs = {k.lower(): v for k, v in resp.getheaders()}
        return S3Result(resp.status, hdrs, data)
    finally:
        conn.close()


def head_object(base_url: str, bucket: str, key: str, **kw) -> S3Result:
    return request(base_url, "HEAD", bucket, key, **kw)


def get_object(base_url: str, bucket: str, key: str, **kw) -> S3Result:
    return request(base_url, "GET", bucket, key, **kw)


def put_object(base_url: str, bucket: str, key: str, body: bytes, **kw) -> S3Result:
    return request(base_url, "PUT", bucket, key, body=body, **kw)


def delete_object(base_url: str, bucket: str, key: str, **kw) -> S3Result:
    return request(base_url, "DELETE", bucket, key, **kw)


def create_bucket(base_url: str, bucket: str, **kw) -> S3Result:
    return request(base_url, "PUT", bucket, None, **kw)


def list_objects(base_url: str, bucket: str, prefix: str | None = None, **kw) -> S3Result:
    query = {"list-type": "2"}
    if prefix is not None:
        query["prefix"] = prefix
    return request(base_url, "GET", bucket, None, query=query, **kw)
