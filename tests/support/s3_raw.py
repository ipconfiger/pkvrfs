"""Independent AWS SigV4 raw-HTTP S3 client for mocks3 / RustFS semantics tests.

The signer is intentionally independent of the Rust client under test.  Only
stdlib HTTP is used so the dual-backend suite can run against both mocks3 and a
real RustFS 1.1.0 container.
"""
from __future__ import annotations

import hashlib
import hmac
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass


def _uri_encode(s: str, slash: bool = True) -> str:
    safe = "-_.~" if slash else "-_.~/"
    return urllib.parse.quote(s, safe=safe)


def sign_request(
    method: str,
    path: str,
    query: str,
    headers: dict,
    payload: bytes,
    ak: str,
    sk: str,
    region: str = "us-east-1",
    amz_date: str | None = None,
) -> dict:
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
        pairs.append(
            (
                _uri_encode(urllib.parse.unquote(k)),
                _uri_encode(urllib.parse.unquote(v)),
            )
        )
    pairs.sort()
    canonical_query = "&".join(f"{k}={v}" for k, v in pairs)
    canonical_request = "\n".join(
        [
            method,
            "/" + _uri_encode(path.lstrip("/") if path.startswith("/") else path, False),
            canonical_query,
            canonical_headers,
            signed_headers,
            payload_hash,
        ]
    )
    scope = f"{date}/{region}/s3/aws4_request"
    string_to_sign = "\n".join(
        [
            "AWS4-HMAC-SHA256",
            amz_date,
            scope,
            hashlib.sha256(canonical_request.encode()).hexdigest(),
        ]
    )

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
    return out


@dataclass
class Creds:
    ak: str
    sk: str
    region: str = "us-east-1"


class RawS3:
    """Minimal unsigned-request helper with explicit per-call credentials."""

    def __init__(self, endpoint: str):
        self.endpoint = endpoint.rstrip("/")
        self.host = urllib.parse.urlparse(self.endpoint).netloc

    def request(
        self,
        method: str,
        path: str,
        query: str = "",
        *,
        creds: Creds | None = None,
        headers: dict | None = None,
        body: bytes | None = None,
        sign: bool = True,
        amz_date: str | None = None,
        timeout: float = 10,
    ) -> tuple[int, dict[str, str], bytes]:
        h = {"host": self.host}
        for k, v in (headers or {}).items():
            h[k.lower()] = v
        payload = body or b""
        if sign and creds is not None:
            h = sign_request(
                method,
                path,
                query,
                h,
                payload,
                creds.ak,
                creds.sk,
                creds.region,
                amz_date=amz_date,
            )
        url_path = urllib.parse.quote(path, safe="/-_.~")
        url = self.endpoint + url_path
        if query:
            url += "?" + query
        req = urllib.request.Request(url, data=body if method in ("PUT", "POST") else None,
                                     headers=h, method=method)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                return resp.status, {k.lower(): v for k, v in resp.headers.items()}, resp.read()
        except urllib.error.HTTPError as exc:
            return exc.code, {k.lower(): v for k, v in exc.headers.items()}, exc.read()
