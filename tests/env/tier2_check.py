#!/usr/bin/env python3
"""Tier-2 quick check (5 min budget): connectivity, key names, 20 MiB PUT/GET, lockless config."""
from __future__ import annotations

import hashlib
import hmac
import json
import os
import socket
import sys
import time
import urllib.error
import urllib.parse
import urllib.request


def uri_encode(s: str, slash: bool = True) -> str:
    safe = "-_.~" if slash else "-_.~/"
    return urllib.parse.quote(s, safe=safe)


def sign(method: str, path: str, query: str, headers: dict, payload_hash: str,
         ak: str, sk: str, region: str = "us-east-1") -> dict:
    now = time.gmtime()
    amz_date = time.strftime("%Y%m%dT%H%M%SZ", now)
    date = amz_date[:8]
    h = dict(headers)
    h["x-amz-date"] = amz_date
    h["x-amz-content-sha256"] = payload_hash
    lower = {k.lower(): v.strip() for k, v in h.items()}
    signed = sorted(lower)
    canonical_headers = "".join(f"{k}:{lower[k]}\n" for k in signed)
    signed_headers = ";".join(signed)
    pairs = []
    for part in query.split("&") if query else []:
        k, _, v = part.partition("=")
        pairs.append((uri_encode(urllib.parse.unquote(k)), uri_encode(urllib.parse.unquote(v))))
    pairs.sort()
    canonical_query = "&".join(f"{k}={v}" for k, v in pairs)
    canonical_request = "\n".join([method, uri_encode(path, False) if path.startswith("/") else "/" + uri_encode(path, False),
                                   canonical_query, canonical_headers, signed_headers, payload_hash])
    scope = f"{date}/{region}/s3/aws4_request"
    sts = "\n".join(["AWS4-HMAC-SHA256", amz_date, scope, hashlib.sha256(canonical_request.encode()).hexdigest()])
    def hm(key: bytes, msg: str) -> bytes:
        return hmac.new(key, msg.encode(), hashlib.sha256).digest()
    key = hm(hm(hm(hm(("AWS4" + sk).encode(), date), region), "s3"), "aws4_request")
    sig = hmac.new(key, sts.encode(), hashlib.sha256).hexdigest()
    h["Authorization"] = (f"AWS4-HMAC-SHA256 Credential={ak}/{scope}, "
                          f"SignedHeaders={signed_headers}, Signature={sig}")
    return h


def load_creds() -> tuple[str, str]:
    path = os.environ.get("KVS3_TIER2_CREDS_FILE", "/etc/kvs3/creds.json")
    if os.path.isfile(path):
        with open(path) as fh:
            d = json.load(fh)
        return d["access_key_id"], d["secret_access_key"]
    ak = os.environ.get("AWS_ACCESS_KEY_ID")
    sk = os.environ.get("AWS_SECRET_ACCESS_KEY")
    if not ak or not sk:
        raise SystemExit(f"no credentials: set KVS3_TIER2_CREDS_FILE or AWS env (checked {path})")
    return ak, sk


def s3_request(endpoint: str, method: str, bucket: str, key: str, body: bytes | None,
               ak: str, sk: str, extra_headers: dict | None = None) -> tuple[int, bytes]:
    parsed = urllib.parse.urlparse(endpoint)
    host = parsed.netloc
    path = f"/{bucket}/{key}"
    headers = {"host": host}
    if extra_headers:
        headers.update(extra_headers)
    signed = sign(method, path, "", headers, "UNSIGNED-PAYLOAD", ak, sk)
    url = endpoint.rstrip("/") + urllib.parse.quote(path, safe="/-_.~")
    req = urllib.request.Request(url, data=body, headers=signed, method=method)
    try:
        with urllib.request.urlopen(req, timeout=120) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as exc:
        return exc.code, exc.read()


def probe_default_credentials(endpoint: str) -> int:
    """Equivalent of check-credentials.sh probe: public defaults must return 403."""
    parsed = urllib.parse.urlparse(endpoint)
    host = parsed.netloc
    headers = sign("GET", "/", "", {"host": host}, "UNSIGNED-PAYLOAD",
                   "rustfsadmin", "rustfsadmin")
    url = endpoint.rstrip("/") + "/"
    req = urllib.request.Request(url, headers=headers, method="GET")
    try:
        with urllib.request.urlopen(req, timeout=10) as resp:
            return resp.status
    except urllib.error.HTTPError as exc:
        return exc.code
    except Exception:  # noqa: BLE001
        return 0


def main() -> int:
    endpoint = os.environ.get("KVS3_TIER2_ENDPOINT", "http://10.10.0.10:9000")
    bucket = os.environ.get("KVS3_TIER2_BUCKET", "kv-llama31-70b")
    code = probe_default_credentials(endpoint)
    if code != 403:
        print(f"[fail] endpoint {endpoint} 对公开默认凭据返回 {code}（需要 403）", file=sys.stderr)
        return 1
    print("[ok] public default credentials rejected (403)")
    ak, sk = load_creds()
    t0 = time.time()
    # Connectivity.
    parsed = urllib.parse.urlparse(endpoint)
    with socket.create_connection((parsed.hostname, parsed.port or 80), timeout=5):
        pass
    print(f"[ok] TCP connectivity to {endpoint}")
    # Key name rejection for // and leading /.
    for bad in ["kv//bad", "/kv/leading-bad"]:
        status, body = s3_request(endpoint, "PUT", bucket, bad, b"x", ak, sk)
        if status not in (400, 403):
            print(f"[fail] invalid key {bad!r} returned {status}: {body[:120]!r}", file=sys.stderr)
            return 1
    print("[ok] key name checks (// and leading / rejected)")
    # 20 MiB object PUT + GET using the fixed engine probe key (no fake namespace).
    key = f"kv/_kvs3_probe/{os.urandom(8).hex()}"
    payload = bytes([0xA5]) * (20 * 1024 * 1024)
    status, body = s3_request(endpoint, "PUT", bucket, key, payload, ak, sk,
                              {"content-type": "application/octet-stream"})
    if status != 200:
        print(f"[fail] PUT 20 MiB returned {status}: {body[:200]!r}", file=sys.stderr)
        return 1
    status, got = s3_request(endpoint, "GET", bucket, key, None, ak, sk)
    if status != 200 or len(got) != len(payload) or hashlib.sha256(got).digest() != hashlib.sha256(payload).digest():
        print(f"[fail] GET 20 MiB status={status} len={len(got)}", file=sys.stderr)
        return 1
    print(f"[ok] 20 MiB PUT/GET roundtrip in {time.time() - t0:.2f}s")
    # Lockless bucket configuration check.
    lockless = os.environ.get("KVS3_LOCKLESS_BUCKETS", "")
    if lockless:
        buckets = {b.strip() for b in lockless.split(",") if b.strip()}
        if bucket not in buckets:
            print(f"[fail] bucket {bucket!r} is not in RUSTFS_LOCKLESS_CACHE_BUCKETS={lockless!r}", file=sys.stderr)
            return 1
        print("[ok] lockless bucket configured")
    else:
        print("[warn] KVS3_LOCKLESS_BUCKETS not set; verify RUSTFS_LOCKLESS_CACHE_BUCKETS on the storage server")
    # kvcat health if configured.
    catalog = os.environ.get("KVS3_TIER2_CATALOG_URL", "http://10.10.0.10:7070")
    try:
        with urllib.request.urlopen(catalog.rstrip("/") + "/v1/healthz", timeout=5) as resp:
            if resp.status != 200:
                raise RuntimeError(resp.status)
        print("[ok] kvcat healthz")
    except Exception as exc:  # noqa: BLE001
        print(f"[fail] kvcat unreachable at {catalog}: {exc}", file=sys.stderr)
        return 1
    print(f"tier2 check OK in {time.time() - t0:.2f}s")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
