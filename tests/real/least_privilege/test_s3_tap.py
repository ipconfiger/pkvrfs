"""Unit tests for the EN-09 recording proxy classification/allowance logic."""
from __future__ import annotations

import http.client
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from real.least_privilege.s3_tap import Call, Rule, S3Tap
from support import keyspace

NS = "0123456789abcdef"
INST = "0123456789abcdef"
HASH = "0" * 64
ROW_KEY = f"kv/{NS}/00/00/{HASH}-g0.kv"
PROBE_KEY = f"kv/_kvs3_probe/{INST}"
SNAP_NEW = f"kvcat-meta/kvcat-meta/{NS}/snap-latest"
SNAP_OLD = f"kvcat-meta/{NS}/snap-latest"


class UpstreamState:
    def __init__(self):
        self.requests = []
        self.objects = set()
        self.lock = threading.Lock()


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    state: UpstreamState = None  # set by fixture

    def log_message(self, *args):
        pass

    def _record(self, body=b""):
        with self.state.lock:
            self.state.requests.append({
                "method": self.command,
                "path": self.path,
                "host": self.headers.get("Host"),
                "body": body,
            })

    def _key(self):
        p = urllib.parse.urlsplit(self.path).path.lstrip("/")
        return urllib.parse.unquote(p.split("/", 1)[1]) if "/" in p else ""

    def _bucket(self):
        p = urllib.parse.urlsplit(self.path).path.lstrip("/")
        return urllib.parse.unquote(p.split("/", 1)[0]) if p else ""

    def _send(self, status, body=b"", headers=None, head_only=False):
        self.send_response(status)
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("x-amz-request-id", "rid-test")
        self.end_headers()
        if body and not head_only:
            self.wfile.write(body)

    def _handle(self):
        length = int(self.headers.get("Content-Length", "0") or 0)
        body = self.rfile.read(length) if length else b""
        self._record(body)
        split = urllib.parse.urlsplit(self.path)
        path = split.path
        query = urllib.parse.parse_qs(split.query, keep_blank_values=True)
        bucket = self._bucket()
        key = self._key()
        full = (bucket, key)

        if path == "/kv-lp/chunkedthing":
            self.send_response(200)
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            self.wfile.write(b"5\r\nhello\r\n0\r\n\r\n")
            self.wfile.flush()
            return

        if self.command == "POST" and "delete" in query:
            xml = (
                "<DeleteResult><Deleted><Key>" + ROW_KEY + "</Key></Deleted>"
                "<Error><Key>" + PROBE_KEY + "</Key><Code>AccessDenied</Code></Error>"
                "</DeleteResult>"
            ).encode()
            self._send(200, xml, {"Content-Type": "application/xml"})
            return

        if self.command == "GET" and key == "" and query.get("list-type") == ["2"]:
            self._send(200, b"<ListBucketResult/>", {"Content-Type": "application/xml"})
            return

        if self.command in ("GET", "HEAD"):
            if path.endswith("/denied"):
                self._send(403, b"<Error><Code>AccessDenied</Code></Error>",
                           {"Content-Type": "application/xml"}, head_only=self.command == "HEAD")
                return
            if path.startswith("/kvcat-meta/") and path.endswith("/snap-latest"):
                # Simulate RustFS's auth-before-existence 403 for engine reads.
                self._send(403, b"<Error><Code>AccessDenied</Code></Error>",
                           {"Content-Type": "application/xml"}, head_only=self.command == "HEAD")
                return
            self._send(200, b"payload-bytes", head_only=self.command == "HEAD")
            return

        if self.command == "PUT":
            with self.state.lock:
                self.state.objects.add(full)
            self._send(200, b"")
            return

        if self.command == "POST":
            if "uploads" in query or "uploadId" in query:
                self._send(200, b"<InitiateMultipartUploadResult/>")
            else:
                self._send(400, b"")
            return

        if self.command == "DELETE":
            if "uploadId" in query:
                self._send(204, b"")
                return
            with self.state.lock:
                self.state.objects.discard(full)
            self._send(200, b"")
            return

        self._send(405, b"")

    do_GET = do_HEAD = do_PUT = do_POST = do_DELETE = _handle


@pytest.fixture
def upstream():
    state = UpstreamState()
    handler = type("BoundHandler", (Handler,), {"state": state})
    srv = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    try:
        yield srv.server_address[0], srv.server_address[1], state
    finally:
        srv.shutdown()
        srv.server_close()


@pytest.fixture
def tap(upstream):
    host, port, state = upstream
    proxy = S3Tap(host, port,
                  {"ak-engine": "engine", "ak-kvcat": "kvcat"},
                  exists_probe=lambda b, k: (
                      b != "kvcat-meta" or k not in state.objects))
    proxy.start()
    try:
        yield proxy, state
    finally:
        proxy.stop()


def request(tap_url: str, method: str, path: str, *, ak: str = "ak-engine",
            body: bytes = b"", extra_headers: dict | None = None):
    parsed = urllib.parse.urlsplit(tap_url)
    conn = http.client.HTTPConnection(parsed.hostname, parsed.port, timeout=5)
    headers = {
        "Authorization": f"AWS4-HMAC-SHA256 Credential={ak}/20260101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=x",
    }
    if body:
        headers["Content-Length"] = str(len(body))
    if extra_headers:
        headers.update(extra_headers)
    conn.request(method, path, body=body if body else None, headers=headers)
    resp = conn.getresponse()
    data = resp.read()
    status = resp.status
    conn.close()
    return status, data


def wait_calls(tap: S3Tap, n: int, timeout: float = 2.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if len(tap.calls) >= n:
            return
        time.sleep(0.01)
    raise AssertionError(f"only {len(tap.calls)} calls recorded")


def test_action_family_host_and_denied(tap):
    proxy, state = tap
    status, body = request(proxy.url, "GET", f"/kv-lp/{ROW_KEY}")
    assert status == 200 and body == b"payload-bytes"
    wait_calls(proxy, 1)
    c = proxy.calls[-1]
    assert (c.account, c.action, c.bucket, c.key, c.family, c.status) == (
        "engine", "GetObject", "kv-lp", ROW_KEY, "row", 200)
    assert c.request_id == "rid-test"
    assert state.requests[-1]["host"] == f"127.0.0.1:{proxy.port}"
    assert state.requests[-1]["path"] == f"/kv-lp/{ROW_KEY}"

    request(proxy.url, "HEAD", f"/kv-lp/{ROW_KEY}")
    wait_calls(proxy, 2)
    assert proxy.calls[-1].action == "GetObject"
    assert proxy.calls[-1].status == 200

    request(proxy.url, "PUT", f"/kv-lp/{ROW_KEY}", body=b"abc")
    wait_calls(proxy, 3)
    assert proxy.calls[-1].action == "PutObject"

    request(proxy.url, "POST", f"/kv-lp/{ROW_KEY}?uploads")
    wait_calls(proxy, 4)
    assert proxy.calls[-1].action == "PutObject"

    request(proxy.url, "PUT", f"/kv-lp/{ROW_KEY}?partNumber=1&uploadId=u1", body=b"x")
    wait_calls(proxy, 5)
    assert proxy.calls[-1].action == "PutObject"

    request(proxy.url, "DELETE", f"/kv-lp/{ROW_KEY}?uploadId=u1")
    wait_calls(proxy, 6)
    assert proxy.calls[-1].action == "AbortMultipartUpload"

    request(proxy.url, "DELETE", f"/kv-lp/{ROW_KEY}")
    wait_calls(proxy, 7)
    assert proxy.calls[-1].action == "DeleteObject"

    request(proxy.url, "GET", "/kv-lp?list-type=2")
    wait_calls(proxy, 8)
    assert proxy.calls[-1].action == "ListBucket"
    assert proxy.calls[-1].family == keyspace.BUCKET_LIST_DATA

    request(proxy.url, "GET", f"/kv-lp/{ROW_KEY}/denied")
    wait_calls(proxy, 9)
    c = proxy.calls[-1]
    assert c.status == 403 and c.code == "AccessDenied"
    assert any(x is c for x in proxy.denied())

    request(proxy.url, "GET", "/kv-lp/random/thing")
    wait_calls(proxy, 10)
    assert proxy.calls[-1].family == "UNKNOWN"
    assert any(x is proxy.calls[-1] for x in proxy.unknown())


def test_multi_delete_expands_per_key(tap):
    proxy, _ = tap
    req_xml = (
        "<Delete><Object><Key>" + ROW_KEY + "</Key></Object>"
        "<Object><Key>" + PROBE_KEY + "</Key></Object></Delete>"
    ).encode()
    status, _ = request(proxy.url, "POST", "/kv-lp?delete", body=req_xml,
                        ak="ak-kvcat")
    assert status == 200
    wait_calls(proxy, 2)
    calls = proxy.calls[-2:]
    assert [c.action for c in calls] == ["DeleteObject", "DeleteObject"]
    assert [c.family for c in calls] == ["row", "probe"]
    assert calls[0].code == "" and calls[0].status == 200
    assert calls[1].code == "AccessDenied" and calls[1].status == 200
    assert any(c is calls[1] for c in proxy.denied())


def test_allowed_403_only_for_missing_snapshot(tap):
    proxy, state = tap
    status, _ = request(proxy.url, "GET", f"/kvcat-meta/{SNAP_NEW}")
    assert status == 403
    wait_calls(proxy, 1)
    assert len(proxy.allowed_403) == 1
    assert proxy.denied() == []

    status, _ = request(proxy.url, "GET", f"/kvcat-meta/{SNAP_OLD}")
    assert status == 403
    wait_calls(proxy, 2)
    assert len(proxy.allowed_403) == 2
    assert proxy.calls[-1].family == "meta-snap-v1"
    assert proxy.denied() == []

    # Snapshot exists (kvcat PUT through tap, and upstream state): a 403 is
    # now a real denial, not the allowed fallback.
    request(proxy.url, "PUT", f"/kvcat-meta/{SNAP_NEW}", ak="ak-kvcat", body=b"snap")
    wait_calls(proxy, 3)
    assert proxy.calls[-1].action == "PutObject"
    request(proxy.url, "GET", f"/kvcat-meta/{SNAP_NEW}")
    wait_calls(proxy, 4)
    assert len(proxy.allowed_403) == 2
    assert any(c is proxy.calls[-1] for c in proxy.denied())

    # A 403 for a non-snapshot family is always denied.
    request(proxy.url, "GET", f"/kv-lp/{ROW_KEY}/denied")
    wait_calls(proxy, 5)
    assert len(proxy.allowed_403) == 2
    assert any(c is proxy.calls[-1] for c in proxy.denied())


def test_rule_injection_503_drops_body_and_does_not_forward(tap):
    proxy, state = tap
    before = len(state.requests)
    rule = proxy.add_rule(Rule(method="PUT", path_prefix="/kv-lp/kv/", status=503))
    status, body = request(proxy.url, "PUT", f"/kv-lp/{ROW_KEY}", body=b"payload")
    assert status == 503
    assert rule.hits == 1
    assert len(state.requests) == before
    assert len(proxy.calls) == 0
    proxy.clear_rules()
    status, _ = request(proxy.url, "PUT", f"/kv-lp/{ROW_KEY}", body=b"payload")
    assert status == 200
    wait_calls(proxy, 1)
    assert proxy.calls[-1].status == 200


def test_chunked_response_is_rejected(tap):
    proxy, _ = tap
    with pytest.raises(Exception):
        request(proxy.url, "GET", "/kv-lp/chunkedthing")
    deadline = time.time() + 2
    while time.time() < deadline and not proxy.errors:
        time.sleep(0.01)
    assert any("分块响应" in e for e in proxy.errors)


def test_phase_filter_and_calls_jsonl(tap, tmp_path):
    proxy, _ = tap
    proxy.set_phase("lp-01")
    request(proxy.url, "GET", f"/kv-lp/{ROW_KEY}")
    wait_calls(proxy, 1)
    proxy.set_phase("lp-08")
    request(proxy.url, "GET", f"/kv-lp/{ROW_KEY}")
    wait_calls(proxy, 2)
    only1 = proxy.calls_for_phases({"lp-01"})
    assert len(only1) == 1
    out = tmp_path / "calls.jsonl"
    assert proxy.write_calls_jsonl(out) == 2
    lines = out.read_text().strip().splitlines()
    assert len(lines) == 2 and '"phase": "lp-01"' in lines[0]
