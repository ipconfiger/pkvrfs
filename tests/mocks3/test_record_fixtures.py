"""Regression tests for the RustFS fixture recorder (tests/mocks3/record_fixtures.py)."""
from __future__ import annotations

import importlib.util
import json
import re
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "tests" / "mocks3" / "record_fixtures.py"


def _load_recorder():
    spec = importlib.util.spec_from_file_location("record_fixtures", SCRIPT)
    mod = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(mod)
    return mod


def _error(code: str, message: str, key: str | None = None) -> bytes:
    body = f"<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>{code}</Code><Message>{message}</Message>"
    if key:
        body += f"<Key>{key}</Key>"
    body += "<RequestId>rustfs-req-id</RequestId></Error>"
    return body.encode()


class _FakeRustFS:
    def __init__(self, admin_ak: str, denied_ak: str):
        self.admin_ak = admin_ak
        self.denied_ak = denied_ak
        self.bucket = False
        self.cond = False
        self.requests: list[dict] = []
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), self._handler())
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    @property
    def url(self) -> str:
        host, port = self.server.server_address[:2]
        return f"http://{host}:{port}"

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)

    def _handler(self):
        fake = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):  # noqa: D401 - silence server logs
                return

            def _ak(self) -> str:
                auth = self.headers.get("Authorization", "")
                m = re.search(r"Credential=([^/]+)/", auth)
                return m.group(1) if m else ""

            def _record(self, method: str):
                length = int(self.headers.get("Content-Length", "0") or 0)
                body = self.rfile.read(length) if length else b""
                fake.requests.append({
                    "method": method,
                    "path": self.path,
                    "ak": self._ak(),
                    "headers": {k.lower(): v for k, v in self.headers.items()},
                    "body": body,
                })
                return body

            def _reply(self, status: int, body: bytes = b"", headers: dict | None = None):
                self.send_response(status)
                self.send_header("Content-Type", "application/xml")
                self.send_header("Content-Length", str(len(body)))
                for k, v in (headers or {}).items():
                    self.send_header(k, v)
                self.end_headers()
                if body and self.command != "HEAD":
                    self.wfile.write(body)

            def do_HEAD(self):
                body = self._record("HEAD")
                del body
                if self.path == "/kv-fixtures":
                    self._reply(200 if fake.bucket else 404)
                else:
                    self._reply(404, _error("NoSuchKey", "The specified key does not exist."))

            def do_PUT(self):
                body = self._record("PUT")
                ak = self._ak()
                if self.path == "/kv-fixtures":
                    if ak == fake.admin_ak:
                        fake.bucket = True
                        self._reply(200)
                    else:
                        self._reply(403, _error("AccessDenied", "Access Denied"))
                    return
                if self.path == "/kv-fixtures/kv/cond.kv":
                    if self.headers.get("If-Match") == '"deadbeef"':
                        self._reply(
                            412,
                            _error(
                                "PreconditionFailed",
                                "At least one of the pre-conditions you specified did not hold.",
                                "kv/cond.kv",
                            ),
                        )
                        return
                    if ak == fake.admin_ak:
                        fake.cond = True
                        self._reply(200)
                    else:
                        self._reply(403, _error("AccessDenied", "Access Denied"))
                    return
                del body
                self._reply(404, _error("NoSuchBucket", "The specified bucket does not exist."))

            def do_GET(self):
                self._record("GET")
                ak = self._ak()
                if not fake.bucket:
                    self._reply(
                        404,
                        _error("NoSuchBucket", "The specified bucket does not exist."),
                    )
                    return
                if self.path == "/kv-fixtures/bad//key":
                    self._reply(
                        400,
                        _error("InvalidObjectName", "The object name is invalid.", "/bad//key"),
                    )
                    return
                if self.path == "/kv-fixtures/kv/cond.kv":
                    if ak == fake.denied_ak:
                        self._reply(
                            403,
                            _error("AccessDenied", "Access Denied", "kv/cond.kv"),
                        )
                    elif fake.cond:
                        self._reply(200, b"x")
                    else:
                        self._reply(404, _error("NoSuchKey", "The specified key does not exist."))
                    return
                if self.path == "/kv-fixtures/kv/ns/aa/bb/missing.kv":
                    self._reply(
                        404,
                        _error(
                            "NoSuchKey",
                            "The specified key does not exist.",
                            "kv/ns/aa/bb/missing.kv",
                        ),
                    )
                    return
                self._reply(404, _error("NoSuchKey", "The specified key does not exist."))

        return Handler


def test_recorder_creates_bucket_precondition_and_uses_denied_account(tmp_path):
    mod = _load_recorder()
    out = tmp_path / "recorded"
    with _FakeRustFS("admin-ak", "denied-ak") as fake:
        rc = mod.main([
            "--endpoint", fake.url,
            "--bucket", "kv-fixtures",
            "--access-key", "admin-ak",
            "--secret-key", "admin-secret",
            "--denied-access-key", "denied-ak",
            "--denied-secret-key", "denied-secret",
            "--out", str(out),
        ])
        assert rc == 0
        reqs = fake.requests

    # Bucket and precondition target must be created before the cases.
    put_bucket = [r for r in reqs if r["method"] == "PUT" and r["path"] == "/kv-fixtures"]
    assert len(put_bucket) == 1 and put_bucket[0]["ak"] == "admin-ak"
    precondition_puts = [
        r for r in reqs
        if r["method"] == "PUT" and r["path"] == "/kv-fixtures/kv/cond.kv"
        and "if-match" not in r["headers"]
    ]
    assert len(precondition_puts) == 1
    assert reqs.index(put_bucket[0]) < reqs.index(precondition_puts[0])

    # AccessDenied must come from the low-privilege account, not a bad signature.
    denied_reqs = [r for r in reqs if r["ak"] == "denied-ak"]
    assert len(denied_reqs) == 1
    assert denied_reqs[0]["method"] == "GET"
    assert denied_reqs[0]["path"] == "/kv-fixtures/kv/cond.kv"
    assert not any(
        "wrong-secret" in json.dumps(r["headers"]) for r in reqs
    )

    manifest = json.loads((out / "manifest.json").read_text(encoding="utf-8"))
    cases = manifest["cases"]
    assert cases["not_found"]["status"] == 404
    assert cases["access_denied"]["status"] == 403
    assert cases["access_denied"]["actor"] == "denied"
    assert cases["bad_name"]["status"] == 400
    assert cases["precondition_failed"]["status"] == 412
    for stem, case in cases.items():
        assert (out / case["status_file"]).read_text(encoding="utf-8").strip() == f"HTTP/{case['status']}"
        body = (out / case["body_file"]).read_bytes()
        assert f"<Code>{case['code']}</Code>".encode() in body
        assert b"<RequestId>&lt;REQUEST_ID&gt;</RequestId>" in body
        headers = json.loads((out / case["headers_file"]).read_text(encoding="utf-8"))
        assert "content-type" in headers
        assert stem in manifest["cases"]


def test_recorder_requires_denied_account_and_reports_not_run():
    mod = _load_recorder()
    rc = mod.main([
        "--endpoint", "http://127.0.0.1:1",
        "--access-key", "a",
        "--secret-key", "b",
    ])
    assert rc == 78
