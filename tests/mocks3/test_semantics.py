"""EN-12 dual-backend S3 semantics suite (mocks3 by default, RustFS via env).

Select the backend with command-line-style environment variables:

  KVS3_SEMANTICS_BACKEND=mocks3|rustfs
  KVS3_SEMANTICS_ENDPOINT=http://host:9000
  KVS3_SEMANTICS_ACCOUNTS=<accounts.json>     # mocks3 only (optional)
  KVS3_SEMANTICS_INSTANCE_AK/SK, KVS3_SEMANTICS_KVCAT_AK/SK,
  KVS3_SEMANTICS_ADMIN_AK/SK                  # rustfs credentials
  KVS3_SEMANTICS_BUCKET / KVS3_SEMANTICS_META_BUCKET

For every case the expected status code, error code and response headers are
declared here from observed RustFS 1.1.0 behaviour (design/verification.md
EN-12).  Known divergences live in waivers.toml.
"""
from __future__ import annotations

import base64
import datetime
import hashlib
import json
import os
import re
import time
import tomllib
import urllib.parse
import uuid
from pathlib import Path

import pytest

from support.harness import MockS3, TEST_AK, TEST_SK
from support.s3_raw import Creds, RawS3

ROOT = Path(__file__).resolve().parents[2]
ACCOUNTS = ROOT / "tests" / "mocks3" / "fixtures" / "accounts.json"
WAIVERS = ROOT / "tests" / "mocks3" / "waivers.toml"
BUCKET = os.environ.get("KVS3_SEMANTICS_BUCKET", "kv-tier1")
META = os.environ.get("KVS3_SEMANTICS_META_BUCKET", "kvcat-meta")

INSTANCE = Creds(
    os.environ.get("KVS3_SEMANTICS_INSTANCE_AK", TEST_AK),
    os.environ.get("KVS3_SEMANTICS_INSTANCE_SK", TEST_SK),
)
KVCAT = Creds(
    os.environ.get("KVS3_SEMANTICS_KVCAT_AK", "kvs3kvcat"),
    os.environ.get("KVS3_SEMANTICS_KVCAT_SK", "kvs3kvcatsecret"),
)
ADMIN = Creds(
    os.environ.get("KVS3_SEMANTICS_ADMIN_AK", "mocks3admin"),
    os.environ.get("KVS3_SEMANTICS_ADMIN_SK", "mocks3adminsecret"),
)


def load_waivers() -> dict:
    if not WAIVERS.is_file():
        return {}
    with WAIVERS.open("rb") as fh:
        doc = tomllib.load(fh)
    return dict(doc.get("waivers", {}))


def _waive_non_mocks3(sem, case: str) -> None:
    """Explicitly waive a mocks3-fault-only case; never return silently."""
    if sem.kind == "mocks3":
        return
    waiver = load_waivers().get(case)
    if not waiver:
        pytest.fail(f"{case}: no waiver registered for {sem.kind} backend")
    missing = [k for k in ("reason", "owner", "expires") if not waiver.get(k)]
    if missing:
        pytest.fail(f"{case}: waiver missing {', '.join(missing)}")
    try:
        expires = datetime.date.fromisoformat(str(waiver["expires"]))
    except ValueError:
        pytest.fail(f"{case}: invalid waiver expiry {waiver['expires']!r}")
    if expires < datetime.date.today():
        pytest.fail(f"{case}: waiver expired on {expires.isoformat()}")
    pytest.skip(
        f"{case} waived for {sem.kind}: {waiver['reason']} "
        f"(owner={waiver['owner']}, expires={expires.isoformat()})"
    )


class Backend:
    def __init__(self, kind: str, endpoint: str, proc: MockS3 | None = None):
        self.kind = kind
        self.endpoint = endpoint
        self.raw = RawS3(endpoint)
        self.proc = proc
        self._touched: set[tuple[str, str]] = set()

    def _ensure_bucket(self, bucket: str) -> None:
        status, _, body = self.raw.request("HEAD", f"/{bucket}", creds=ADMIN)
        if status in (200, 204, 409):
            return
        if status == 404:
            status, _, body = self.raw.request(
                "PUT", f"/{bucket}", creds=ADMIN, body=b""
            )
            if status in (200, 204, 409):
                return
        raise RuntimeError(f"rustfs bucket {bucket} unavailable (status {status}): {body!r}")

    def reset(self):
        if self.proc is not None:
            self._touched.clear()
            self.proc.reset()
            self.proc.create_bucket(BUCKET)
            self.proc.create_bucket(META)
            return
        # Real RustFS: delete every object this run created so tests are
        # order-independent and do not depend on a pre-empty shared bucket.
        for bucket, key in sorted(self._touched):
            status, _, body = self.raw.request(
                "DELETE", f"/{bucket}/{key}", creds=ADMIN
            )
            if status not in (200, 204, 404):
                raise RuntimeError(
                    f"rustfs reset failed deleting {bucket}/{key} (status {status}): {body!r}"
                )
        self._touched.clear()
        self._ensure_bucket(BUCKET)
        self._ensure_bucket(META)

    def admin_json(self, method: str, path: str, body=None) -> tuple[int, dict]:
        import urllib.request
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(
            self.endpoint + path,
            data=data,
            headers={"Content-Type": "application/json"},
            method=method,
        )
        with urllib.request.urlopen(req, timeout=10) as r:
            raw = r.read()
            return r.status, (json.loads(raw) if raw else {})

    def s3(self, method: str, bucket: str, key: str, *, creds: Creds | None,
           query: str = "", headers: dict | None = None, body: bytes | None = None,
           sign: bool = True, amz_date: str | None = None):
        path = f"/{bucket}"
        if key:
            path += "/" + key
        resp = self.raw.request(
            method,
            path,
            query,
            creds=creds,
            headers=headers,
            body=body,
            sign=sign,
            amz_date=amz_date,
        )
        if key and resp[0] < 300:
            if method in ("PUT", "POST"):
                self._touched.add((bucket, key))
            elif method == "DELETE":
                self._touched.discard((bucket, key))
        return resp


@pytest.fixture(scope="module")
def _backend():
    kind = os.environ.get("KVS3_SEMANTICS_BACKEND", "mocks3")
    if kind == "rustfs":
        endpoint = os.environ.get("KVS3_SEMANTICS_ENDPOINT")
        if not endpoint:
            raise RuntimeError("KVS3_SEMANTICS_ENDPOINT required for rustfs backend")
        yield Backend("rustfs", endpoint)
        return
    proc = MockS3(accounts=str(ACCOUNTS), strict_buckets=True, buckets=[BUCKET, META])
    try:
        yield Backend("mocks3", proc.url, proc)
    finally:
        proc.stop()


@pytest.fixture
def sem(_backend):
    _backend.reset()
    return _backend


@pytest.fixture
def key(sem):
    return f"kv/sem/{uuid.uuid4().hex[:10]}"


def _md5_b64(body: bytes) -> str:
    return base64.b64encode(hashlib.md5(body).digest()).decode()


def _delete_body(items: list[dict], quiet: bool = False) -> bytes:
    parts = ["<Delete>"]
    if quiet:
        parts.append("<Quiet>true</Quiet>")
    for it in items:
        inner = f"<Key>{it['key']}</Key>"
        if it.get("etag"):
            inner += f"<ETag>{it['etag']}</ETag>"
        parts.append(f"<Object>{inner}</Object>")
    parts.append("</Delete>")
    return "".join(parts).encode()


def _delete(sem, items, creds=KVCAT, quiet=False):
    body = _delete_body(items, quiet)
    return sem.s3(
        "POST",
        BUCKET,
        "",
        creds=creds,
        query="delete=",
        headers={"content-md5": _md5_b64(body)},
        body=body,
    )


# ---------------------------------------------------------------- basic 8


def test_basic_01_metadata_roundtrip(sem, key):
    headers = {"x-amz-meta-kv-ns": "ns1", "x-amz-meta-kv-key": "abcd-g0"}
    s, _, _ = sem.s3("PUT", BUCKET, key, creds=INSTANCE, headers=headers, body=b"payload")
    assert s == 200
    s, h, b = sem.s3("GET", BUCKET, key, creds=INSTANCE)
    assert s == 200 and b == b"payload"
    assert h["x-amz-meta-kv-ns"] == "ns1"
    assert h["x-amz-meta-kv-key"] == "abcd-g0"


def test_basic_02_empty_object(sem, key):
    assert sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"")[0] == 200
    s, h, b = sem.s3("GET", BUCKET, key, creds=INSTANCE)
    assert s == 200 and b == b"" and h["content-length"] == "0"


def test_basic_03_overwrite_updates_body_and_etag(sem, key):
    assert sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"one")[0] == 200
    e1 = sem.s3("HEAD", BUCKET, key, creds=INSTANCE)[1]["etag"]
    assert sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"two")[0] == 200
    s, h, b = sem.s3("GET", BUCKET, key, creds=INSTANCE)
    assert s == 200 and b == b"two"
    assert h["etag"] != e1


def test_basic_04_head_and_get_headers_agree(sem, key):
    sem.s3(
        "PUT",
        BUCKET,
        key,
        creds=INSTANCE,
        headers={"x-amz-meta-kv-ns": "n" , "x-amz-meta-kv-len": "7"},
        body=b"1234567",
    )
    _, gh, _ = sem.s3("GET", BUCKET, key, creds=INSTANCE)
    _, hh, hb = sem.s3("HEAD", BUCKET, key, creds=INSTANCE)
    assert hb == b""
    for field in ("etag", "content-length", "content-type", "x-amz-meta-kv-ns", "x-amz-meta-kv-len"):
        assert hh[field] == gh[field], field


def test_basic_05_etag_format(sem, key):
    s, h, _ = sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"etag-test")
    assert s == 200
    etag = h["etag"]
    assert etag.startswith('"') and etag.endswith('"')
    inner = etag.strip('"')
    assert len(inner) == 32 and all(c in "0123456789abcdef" for c in inner)
    assert inner == hashlib.md5(b"etag-test").hexdigest()


def test_basic_06_request_id_present(sem, key):
    s, h, _ = sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    assert s == 200 and h.get("x-amz-request-id")


def test_basic_07_missing_object_404_nosuchkey(sem, key):
    s, _, b = sem.s3("GET", BUCKET, key, creds=INSTANCE)
    assert s == 404 and b"NoSuchKey" in b


def test_basic_07b_error_request_id_matches_header(sem, key):
    s, h, b = sem.s3("GET", BUCKET, key, creds=INSTANCE)
    assert s == 404
    rid = h.get("x-amz-request-id")
    assert rid, h
    assert f"<RequestId>{rid}</RequestId>".encode() in b, (rid, b[:400])
    # Unique per response.
    s2, h2, b2 = sem.s3("GET", BUCKET, key, creds=INSTANCE)
    assert s2 == 404 and h2.get("x-amz-request-id") != rid
    assert f"<RequestId>{h2['x-amz-request-id']}</RequestId>".encode() in b2
    s, _, b = sem.s3("HEAD", BUCKET, key, creds=INSTANCE)
    assert s == 404


def test_basic_08_list_sees_written_key(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    s, _, b = sem.s3(
        "GET", BUCKET, "", creds=INSTANCE,
        query="list-type=2&prefix=" + urllib.parse.quote(key, safe=""),
    )
    assert s == 200 and key.encode() in b


# ------------------------------------------------------------ conditions 14


def _put_cond(sem, key, *, body=b"x", if_match=None, if_none=None, creds=INSTANCE):
    headers = {}
    if if_match is not None:
        headers["if-match"] = if_match
    if if_none is not None:
        headers["if-none-match"] = if_none
    return sem.s3("PUT", BUCKET, key, creds=creds, headers=headers, body=body)


def test_cond_01_if_none_star_missing_writes(sem, key):
    assert _put_cond(sem, key, if_none="*")[0] == 200


def test_cond_02_if_none_star_existing_412(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    s, _, b = _put_cond(sem, key, body=b"y", if_none="*")
    assert s == 412 and b"PreconditionFailed" in b


def test_cond_03_if_none_etag_returns_501(sem, key):
    s, h, _ = sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    etag = h["etag"]
    s, _, _ = _put_cond(sem, key, body=b"y", if_none=etag)
    assert s == 501


def test_cond_04_if_match_missing_star_404(sem, key):
    s, _, b = _put_cond(sem, key, if_match="*")
    assert s == 404 and b"NoSuchKey" in b


def test_cond_05_if_match_missing_etag_404(sem, key):
    s, _, b = _put_cond(sem, key, if_match='"0123456789abcdef0123456789abcdef"')
    assert s == 404 and b"NoSuchKey" in b


def test_cond_06_if_match_wrong_etag_412(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    s, _, b = _put_cond(sem, key, body=b"y", if_match='"deadbeef"')
    assert s == 412 and b"PreconditionFailed" in b


def test_cond_07_if_match_right_etag_200(sem, key):
    _, h, _ = sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    s, h2, _ = _put_cond(sem, key, body=b"y", if_match=h["etag"])
    assert s == 200 and h2["etag"] != h["etag"]


def test_cond_08_both_headers_mismatch_412(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    s, _, _ = _put_cond(sem, key, body=b"y", if_match='"bad"', if_none="*")
    assert s == 412


def test_cond_09_both_headers_star_conflict_412(sem, key):
    _, h, _ = sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    s, _, _ = _put_cond(sem, key, body=b"y", if_match=h["etag"], if_none="*")
    assert s == 412


def test_cond_10_read_modify_write_loop(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"0")
    for i in range(1, 4):
        _, h, b = sem.s3("GET", BUCKET, key, creds=INSTANCE)
        assert b == str(i - 1).encode()
        s, _, _ = _put_cond(sem, key, body=str(i).encode(), if_match=h["etag"])
        assert s == 200
    assert sem.s3("GET", BUCKET, key, creds=INSTANCE)[2] == b"3"


def test_cond_11_if_match_star_existing_succeeds(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    assert _put_cond(sem, key, body=b"y", if_match="*")[0] == 200


def test_cond_12_ignore_conditions_fault_overwrites(sem, key):
    _waive_non_mocks3(sem, "cond_12")
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    sem.admin_json(
        "POST",
        "/_mock/faults",
        {"rules": [{"id": "ic", "op": "PUT", "key": key, "ignore_conditions": True}]},
    )
    s, _, _ = _put_cond(sem, key, body=b"y", if_match='"bad"')
    assert s == 200
    assert sem.s3("GET", BUCKET, key, creds=INSTANCE)[2] == b"y"


def test_cond_13_apply_then_error_writes_object(sem, key):
    _waive_non_mocks3(sem, "cond_13")
    sem.admin_json(
        "POST",
        "/_mock/faults",
        {"rules": [{"id": "ate", "op": "PUT", "key": key, "status": 500, "apply_then_error": True}]},
    )
    assert sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"done")[0] == 500
    sem.admin_json("DELETE", "/_mock/faults")
    assert sem.s3("GET", BUCKET, key, creds=INSTANCE)[2] == b"done"


def test_cond_14_conditional_overwrite_after_delete(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    assert sem.s3("DELETE", BUCKET, key, creds=KVCAT)[0] == 204
    assert _put_cond(sem, key, body=b"z", if_none="*")[0] == 200


# ---------------------------------------------------------------- range 9


def _range(sem, key, value, creds=INSTANCE):
    return sem.s3("GET", BUCKET, key, creds=creds, headers={"range": value})


def test_range_01_closed(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"0123456789")
    s, h, b = _range(sem, key, "bytes=2-5")
    assert s == 206 and b == b"2345" and h["content-range"] == "bytes 2-5/10"


def test_range_02_open_ended(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"0123456789")
    s, h, b = _range(sem, key, "bytes=7-")
    assert s == 206 and b == b"789" and h["content-range"] == "bytes 7-9/10"


def test_range_03_suffix(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"0123456789")
    s, h, b = _range(sem, key, "bytes=-3")
    assert s == 206 and b == b"789" and h["content-range"] == "bytes 7-9/10"


def test_range_04_suffix_zero_ignored(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"0123456789")
    s, h, b = _range(sem, key, "bytes=-0")
    assert s == 200 and b == b"0123456789" and "content-range" not in h


def test_range_05_out_of_range_416(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"0123456789")
    s, h, _ = _range(sem, key, "bytes=20-30")
    assert s == 416 and h["content-range"] == "bytes */10"


def test_range_06_end_truncated(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"0123456789")
    s, h, b = _range(sem, key, "bytes=8-99")
    assert s == 206 and b == b"89" and h["content-range"] == "bytes 8-9/10"


def test_range_07_empty_object_range_416(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"")
    s, _, _ = _range(sem, key, "bytes=0-1")
    assert s == 416


def test_range_08_multi_range_ignored(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"0123456789")
    s, h, b = _range(sem, key, "bytes=0-1,3-4")
    assert s == 200 and b == b"0123456789" and "content-range" not in h


def test_range_09_unparsable_ignored(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"0123456789")
    for bad in ("bytes=abc", "bytes=5-2", "items=0-1", ""):
        s, h, b = _range(sem, key, bad)
        assert s == 200, bad
        assert b == b"0123456789"
        assert "content-range" not in h


# ----------------------------------------------------------------- list 9


def _list(sem, query, creds=INSTANCE, bucket=None):
    return sem.s3("GET", bucket or BUCKET, "", creds=creds, query=query)


def test_list_01_continuation_token(sem, key):
    base = key + "/"
    for suffix in ("a", "b", "c"):
        sem.s3("PUT", BUCKET, base + suffix, creds=INSTANCE, body=b"x")
    prefix = urllib.parse.quote(base, safe="")
    s, _, b = _list(sem, f"list-type=2&prefix={prefix}&max-keys=2")
    assert s == 200
    xml = b.decode()
    assert "<NextContinuationToken>" in xml
    token = xml.split("<NextContinuationToken>")[1].split("</NextContinuationToken>")[0]
    s, _, b = _list(sem, f"list-type=2&prefix={prefix}&continuation-token={urllib.parse.quote(token, safe='')}")
    assert s == 200 and (base + "c").encode() in b


def test_list_02_start_after(sem, key):
    base = key + "/"
    for suffix in ("a", "b", "c"):
        sem.s3("PUT", BUCKET, base + suffix, creds=INSTANCE, body=b"x")
    prefix = urllib.parse.quote(base, safe="")
    s, _, b = _list(
        sem,
        f"list-type=2&prefix={prefix}&start-after={urllib.parse.quote(base + 'a', safe='')}",
    )
    assert s == 200
    assert (base + "a").encode() not in b
    assert (base + "b").encode() in b and (base + "c").encode() in b


def test_list_03_prefix_boundary(sem, key):
    for suffix in ("x", "x2", "y"):
        sem.s3("PUT", BUCKET, key + suffix, creds=INSTANCE, body=b"x")
    prefix = urllib.parse.quote(key + "x", safe="")
    s, _, b = _list(sem, f"list-type=2&prefix={prefix}")
    assert s == 200
    assert (key + "x").encode() in b and (key + "x2").encode() in b
    assert (key + "y").encode() not in b


def test_list_04_special_characters(sem, key):
    special = key + "/sp ace+&=%é"
    assert sem.s3("PUT", BUCKET, special, creds=INSTANCE, body=b"x")[0] == 200
    prefix = urllib.parse.quote(key + "/", safe="")
    s, _, b = _list(sem, f"list-type=2&prefix={prefix}")
    assert s == 200
    assert b"sp ace+&amp;=%" in b


def test_list_05_empty_result(sem, key):
    s, _, b = _list(sem, "list-type=2&prefix=" + urllib.parse.quote(key + "/none/", safe=""))
    assert s == 200 and b"<KeyCount>0</KeyCount>" in b


def test_list_06_max_keys_over_limit_clamped(sem, key):
    s, _, b = _list(sem, "list-type=2&max-keys=5000")
    assert s == 200 and b"<MaxKeys>1000</MaxKeys>" in b


def test_list_07_max_keys_zero(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    s, _, b = _list(
        sem,
        "list-type=2&prefix=" + urllib.parse.quote(key, safe="") + "&max-keys=0",
    )
    assert s == 200 and b"<KeyCount>0</KeyCount>" in b


def test_list_08_negative_max_keys_rejected(sem):
    s, _, _ = _list(sem, "list-type=2&max-keys=-1")
    assert s == 400


def test_list_09_empty_bucket(sem, key):
    # Prefix-scoped so a shared RustFS bucket with other objects cannot make
    # this order-dependent.
    prefix = urllib.parse.quote(key + "/empty/", safe="")
    s, _, b = _list(sem, f"list-type=2&prefix={prefix}")
    assert s == 200 and b"<KeyCount>0</KeyCount>" in b


def test_list_10_last_modified_and_common_prefixes(sem, key):
    base = key + "/"
    sem.s3("PUT", BUCKET, base + "a", creds=INSTANCE, body=b"x")
    sem.s3("PUT", BUCKET, base + "dir/b", creds=INSTANCE, body=b"y")
    sem.s3("PUT", BUCKET, base + "dir/c", creds=INSTANCE, body=b"z")
    prefix = urllib.parse.quote(base, safe="")
    s, _, body = _list(sem, f"list-type=2&prefix={prefix}&delimiter=%2F")
    assert s == 200
    xml = body.decode()
    assert f"<Key>{base}a</Key>" in xml
    assert f"<CommonPrefixes><Prefix>{base}dir/</Prefix></CommonPrefixes>" in xml
    assert f"<Key>{base}dir/b</Key>" not in xml
    m = re.search(r"<Key>" + re.escape(base + "a") + r"</Key>.*?<LastModified>([^<]+)</LastModified>", xml)
    assert m, xml
    ts = m.group(1)
    assert ts.endswith("Z") and "T" in ts, ts
    datetime.datetime.fromisoformat(ts.replace("Z", "+00:00"))


# --------------------------------------------------------------- delete 8


def test_delete_01_mixed_existing_and_missing_echoed(sem, key):
    a, b_ = key + "-a", key + "-b"
    sem.s3("PUT", BUCKET, a, creds=INSTANCE, body=b"x")
    s, _, body = _delete(sem, [{"key": a}, {"key": b_}])
    assert s == 200
    xml = body.decode()
    assert f"<Deleted><Key>{a}</Key></Deleted>" in xml
    assert f"<Deleted><Key>{b_}</Key></Deleted>" in xml
    assert sem.s3("GET", BUCKET, a, creds=INSTANCE)[0] == 404


def test_delete_02_quiet_omits_deleted(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    s, _, body = _delete(sem, [{"key": key}], quiet=True)
    assert s == 200 and b"<Deleted>" not in body


def test_delete_03_per_key_etag_match(sem, key):
    _, h, _ = sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    s, _, body = _delete(sem, [{"key": key, "etag": h["etag"]}])
    assert s == 200 and key.encode() in body
    assert sem.s3("GET", BUCKET, key, creds=INSTANCE)[0] == 404


def test_delete_04_per_key_etag_mismatch(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    s, _, body = _delete(sem, [{"key": key, "etag": '"deadbeef"'}])
    assert s == 200
    assert b"PreconditionFailed" in body
    assert sem.s3("GET", BUCKET, key, creds=INSTANCE)[0] == 200


def test_delete_05_per_key_denied_instance(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    s, _, body = _delete(sem, [{"key": key}], creds=INSTANCE)
    assert s == 200
    assert b"AccessDenied" in body
    assert sem.s3("GET", BUCKET, key, creds=INSTANCE)[0] == 200


def test_delete_06_thousand_keys_accepted(sem):
    items = [{"key": f"kv/sem/absent-{i}"} for i in range(1000)]
    s, _, body = _delete(sem, items)
    assert s == 200 and body.count(b"<Deleted>") == 1000


def test_delete_07_thousand_and_one_rejected(sem):
    items = [{"key": f"kv/sem/absent-{i}"} for i in range(1001)]
    s, _, _ = _delete(sem, items)
    assert s == 400


def test_delete_08_single_delete_idempotent(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    assert sem.s3("DELETE", BUCKET, key, creds=KVCAT)[0] == 204
    assert sem.s3("DELETE", BUCKET, key, creds=KVCAT)[0] == 204


# ------------------------------------------------------------- multipart 8


def _init_upload(sem, key, creds=ADMIN, headers=None):
    s, _, b = sem.s3("POST", BUCKET, key, creds=creds, query="uploads", headers=headers, body=b"")
    assert s == 200, b
    xml = b.decode()
    upload_id = xml.split("<UploadId>")[1].split("</UploadId>")[0]
    return upload_id


def _upload_part(sem, key, upload_id, part, body, creds=ADMIN):
    s, h, _ = sem.s3(
        "PUT", BUCKET, key, creds=creds,
        query=f"partNumber={part}&uploadId={urllib.parse.quote(upload_id, safe='')}",
        body=body,
    )
    assert s == 200
    return h["etag"]


def _complete(sem, key, upload_id, parts, creds=ADMIN, headers=None):
    inner = "".join(
        f"<Part><PartNumber>{n}</PartNumber><ETag>{et}</ETag></Part>" for n, et in parts
    )
    body = f"<CompleteMultipartUpload>{inner}</CompleteMultipartUpload>".encode()
    return sem.s3(
        "POST", BUCKET, key, creds=creds,
        query=f"uploadId={urllib.parse.quote(upload_id, safe='')}",
        headers=headers, body=body,
    )


def test_mp_01_single_part(sem, key):
    uid = _init_upload(sem, key)
    et = _upload_part(sem, key, uid, 1, b"hello")
    s, _, b = _complete(sem, key, uid, [(1, et)])
    assert s == 200 and b"<ETag>" in b
    assert sem.s3("GET", BUCKET, key, creds=INSTANCE)[2] == b"hello"


def test_mp_02_multi_part_ordered(sem, key):
    uid = _init_upload(sem, key)
    e1 = _upload_part(sem, key, uid, 1, b"aa")
    e2 = _upload_part(sem, key, uid, 2, b"bb")
    assert _complete(sem, key, uid, [(1, e1), (2, e2)])[0] == 200
    assert sem.s3("GET", BUCKET, key, creds=INSTANCE)[2] == b"aabb"


def test_mp_03_complete_out_of_order(sem, key):
    uid = _init_upload(sem, key)
    e1 = _upload_part(sem, key, uid, 1, b"aa")
    e2 = _upload_part(sem, key, uid, 2, b"bb")
    assert _complete(sem, key, uid, [(2, e2), (1, e1)])[0] == 200
    assert sem.s3("GET", BUCKET, key, creds=INSTANCE)[2] == b"aabb"


def test_mp_04_missing_part_rejected(sem, key):
    uid = _init_upload(sem, key)
    e1 = _upload_part(sem, key, uid, 1, b"aa")
    s, _, b = _complete(sem, key, uid, [(1, e1), (2, '"' + "0" * 32 + '"')])
    assert s == 400 and b"InvalidPart" in b


def test_mp_05_abort_then_write_fails(sem, key):
    uid = _init_upload(sem, key)
    s, _, _ = sem.s3(
        "DELETE", BUCKET, key, creds=ADMIN,
        query=f"uploadId={urllib.parse.quote(uid, safe='')}",
    )
    assert s == 204
    s, _, b = sem.s3(
        "PUT", BUCKET, key, creds=ADMIN,
        query=f"partNumber=1&uploadId={urllib.parse.quote(uid, safe='')}", body=b"x",
    )
    assert s == 404 and b"NoSuchUpload" in b


def test_mp_06_unknown_upload_id_404(sem, key):
    s, _, b = _complete(sem, key, "does-not-exist", [(1, '"' + "0" * 32 + '"')])
    assert s == 404 and b"NoSuchUpload" in b


def test_mp_07_metadata_preserved_from_create(sem, key):
    uid = _init_upload(sem, key, headers={"x-amz-meta-kv-ns": "nsmp"})
    et = _upload_part(sem, key, uid, 1, b"zz")
    assert _complete(sem, key, uid, [(1, et)])[0] == 200
    h = sem.s3("HEAD", BUCKET, key, creds=INSTANCE)[1]
    assert h["x-amz-meta-kv-ns"] == "nsmp"


def test_mp_08_complete_honours_conditions(sem, key):
    uid = _init_upload(sem, key)
    et = _upload_part(sem, key, uid, 1, b"x")
    s, _, b = _complete(sem, key, uid, [(1, et)], headers={"if-match": "*"})
    assert s == 404 and b"NoSuchKey" in b
    # Object still absent and upload can be completed without condition.
    assert _complete(sem, key, uid, [(1, et)])[0] == 200
    assert sem.s3("GET", BUCKET, key, creds=INSTANCE)[2] == b"x"


# ---------------------------------------------------------------- naming 7


def test_name_01_valid_path_with_dotfile(sem, key):
    k = key + "/.hidden"
    assert sem.s3("PUT", BUCKET, k, creds=INSTANCE, body=b"x")[0] == 200


def test_name_02_length_1024_ok(sem):
    k = "kv/" + "a" * 1021
    assert len(k) == 1024
    assert sem.s3("PUT", BUCKET, k, creds=INSTANCE, body=b"x")[0] == 200


def test_name_03_length_1025_rejected(sem):
    k = "kv/" + "a" * 1022
    s, _, b = sem.s3("PUT", BUCKET, k, creds=INSTANCE, body=b"x")
    assert s == 400 and b"InvalidObjectName" in b


def test_name_04_dot_segment_rejected(sem):
    s, _, b = sem.s3("PUT", BUCKET, "kv/a/./b", creds=INSTANCE, body=b"x")
    assert s == 400 and b"InvalidObjectName" in b


def test_name_05_dotdot_segment_rejected(sem):
    s, _, b = sem.s3("PUT", BUCKET, "kv/a/../b", creds=INSTANCE, body=b"x")
    assert s == 400 and b"InvalidObjectName" in b


def test_name_06_trailing_space_valid(sem, key):
    k = key + " "
    assert sem.s3("PUT", BUCKET, k, creds=INSTANCE, body=b"x")[0] == 200


def test_name_07_control_nul_rejected(sem):
    s, _, b = sem.s3("PUT", BUCKET, "kv/a\x00b", creds=INSTANCE, body=b"x")
    assert s == 400 and b"InvalidObjectName" in b


# ------------------------------------------------------------ permissions 12


def _put_admin(sem, bucket, key, body=b"x"):
    s, _, b = sem.s3("PUT", bucket, key, creds=ADMIN, body=body)
    assert s == 200, (s, b)


def test_perm_01_instance_get_row_allowed(sem, key):
    _put_admin(sem, BUCKET, key)
    assert sem.s3("GET", BUCKET, key, creds=INSTANCE)[0] == 200


def test_perm_02_instance_put_row_allowed(sem, key):
    assert sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")[0] == 200


def test_perm_03_instance_delete_row_denied(sem, key):
    _put_admin(sem, BUCKET, key)
    s, _, b = sem.s3("DELETE", BUCKET, key, creds=INSTANCE)
    assert s == 403 and b"AccessDenied" in b


def test_perm_04_kvcat_get_row_allowed(sem, key):
    _put_admin(sem, BUCKET, key)
    assert sem.s3("GET", BUCKET, key, creds=KVCAT)[0] == 200


def test_perm_05_kvcat_put_row_denied(sem, key):
    s, _, b = sem.s3("PUT", BUCKET, key, creds=KVCAT, body=b"x")
    assert s == 403 and b"AccessDenied" in b


def test_perm_06_kvcat_delete_row_allowed(sem, key):
    _put_admin(sem, BUCKET, key)
    assert sem.s3("DELETE", BUCKET, key, creds=KVCAT)[0] == 204


def test_perm_07_instance_meta_state_denied(sem):
    mkey = f"kvcat-meta/{BUCKET}/n1/state-latest.zst"
    _put_admin(sem, META, mkey)
    s, _, b = sem.s3("GET", META, mkey, creds=INSTANCE)
    assert s == 403 and b"AccessDenied" in b


def test_perm_08_instance_meta_snap_allowed(sem):
    mkey = f"kvcat-meta/{BUCKET}/n1/snap-latest"
    _put_admin(sem, META, mkey)
    assert sem.s3("GET", META, mkey, creds=INSTANCE)[0] == 200


def test_perm_09_kvcat_meta_state_allowed(sem):
    mkey = f"kvcat-meta/{BUCKET}/n1/state-latest.zst"
    _put_admin(sem, META, mkey)
    assert sem.s3("GET", META, mkey, creds=KVCAT)[0] == 200


def test_perm_10_kvcat_lease_delete_denied(sem):
    lkey = f"kvcat-meta/{BUCKET}/LEASE"
    _put_admin(sem, META, lkey)
    s, _, b = sem.s3("DELETE", META, lkey, creds=KVCAT)
    assert s == 403 and b"AccessDenied" in b


def test_perm_11_default_or_wrong_credentials_denied(sem):
    bogus = Creds("minioadmin", "minioadmin")
    s, _, b = sem.s3("GET", BUCKET, "kv/x", creds=bogus)
    assert s == 403 and b"AccessDenied" in b
    s, _, b = sem.s3("GET", BUCKET, "kv/x", creds=None, sign=False)
    assert s == 403


def test_perm_12_clock_skew(sem, key):
    sem.s3("PUT", BUCKET, key, creds=INSTANCE, body=b"x")
    old = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(time.time() - 7200))
    s, _, _ = sem.s3("GET", BUCKET, key, creds=INSTANCE, amz_date=old)
    assert s == 403
    recent = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(time.time() - 600))
    s, _, _ = sem.s3("GET", BUCKET, key, creds=INSTANCE, amz_date=recent)
    assert s == 200
    # Missing object with instance ListBucket -> 404, without ListBucket -> 403.
    s, _, _ = sem.s3("GET", BUCKET, key + "-missing", creds=INSTANCE)
    assert s == 404


# ---------------------------------------------------------------- overload 3


def test_overload_01_02_03_permits_degraded_and_slowdown(sem):
    """Primary permit held -> degraded channel; both full -> 503 SlowDown.

    Uses a dedicated server with --read-permits=1 and a GET fault that hangs
    20 s so two in-flight requests hold the primary and degraded permits.
    """
    _waive_non_mocks3(sem, "overload_01_02_03_permits_degraded_and_slowdown")
    import threading

    proc = MockS3(accounts=str(ACCOUNTS), strict_buckets=True, buckets=[BUCKET], read_permits=1)
    try:
        raw = RawS3(proc.url)
        s, _, _ = raw.request("PUT", f"/{BUCKET}/kv/hold", creds=ADMIN, body=b"x")
        assert s == 200
        proc.set_faults([{"id": "hold", "op": "GET", "key": "kv/hold", "hang_ms": 20000, "times": 2}])

        def bg_get():
            try:
                raw.request("GET", f"/{BUCKET}/kv/hold", creds=INSTANCE, sign=True, timeout=60)
            except Exception:  # noqa: BLE001 - server stops while handler sleeps
                pass

        t1 = threading.Thread(target=bg_get, daemon=True)
        t1.start()
        time.sleep(0.4)
        # Second request waits 5 s for the primary permit then enters the
        # degraded channel, where the second fault match keeps it sleeping.
        t2 = threading.Thread(target=bg_get, daemon=True)
        t2.start()
        time.sleep(5.8)
        # Both channels are now occupied; a third request waits 5 s and gets 503.
        t0 = time.monotonic()
        s, _, b = raw.request("GET", f"/{BUCKET}/kv/hold", creds=INSTANCE)
        elapsed = time.monotonic() - t0
        assert s == 503 and b"SlowDown" in b
        assert elapsed >= 4.5
    finally:
        proc.stop()


def test_waivers_have_owner_expiry_and_reason():
    waivers = load_waivers()
    required = {
        "cond_12",
        "cond_13",
        "overload_01_02_03_permits_degraded_and_slowdown",
    }
    assert required <= set(waivers), sorted(waivers)
    today = datetime.date.today()
    for case in required:
        w = waivers[case]
        assert w.get("reason") and w.get("owner") and w.get("expires"), case
        assert datetime.date.fromisoformat(str(w["expires"])) >= today, case
