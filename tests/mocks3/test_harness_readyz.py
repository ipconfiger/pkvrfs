"""KVCat harness must wait on /v1/readyz, not the unconditional healthz."""
from __future__ import annotations

import json
import stat
import time
import urllib.request

import pytest

from support import harness

FAKE_KVCAT = r"""#!/usr/bin/env python3
import http.server
import json
import os
import re
import sys
import time

cfg_path = sys.argv[sys.argv.index("--config") + 1]
text = open(cfg_path, encoding="utf-8").read()
port = int(re.search(r'listen = "127\.0\.0\.1:(\d+)"', text).group(1))
delay = float(os.environ.get("FAKE_KVCAT_READY_DELAY", "0"))
t0 = time.monotonic()


class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        return

    def do_GET(self):
        if self.path == "/v1/healthz":
            status, body = 200, {"status": "ok"}
        elif self.path == "/v1/readyz":
            ready = time.monotonic() - t0 >= delay
            status = 200 if ready else 503
            body = {"ready": ready, "reasons": [] if ready else ["loading"]}
        else:
            status, body = 404, {"error": "not_found"}
        raw = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)


http.server.ThreadingHTTPServer(("127.0.0.1", port), H).serve_forever()
"""


@pytest.fixture
def fake_kvcat(tmp_path, monkeypatch):
    script = tmp_path / "fake_kvcat.py"
    script.write_text(FAKE_KVCAT, encoding="utf-8")
    script.chmod(script.stat().st_mode | stat.S_IXUSR)
    monkeypatch.setattr(harness, "KVCAT", script)
    return script


def test_kvcat_start_waits_for_readyz(tmp_path, fake_kvcat):
    kv = harness.KVCat(
        mocks3_url="http://127.0.0.1:1",
        config_dir=str(tmp_path),
        start=False,
        ready_timeout=5.0,
        env={"FAKE_KVCAT_READY_DELAY": "0.5"},
    )
    try:
        t0 = time.monotonic()
        kv.start()
        elapsed = time.monotonic() - t0
        assert elapsed >= 0.4, elapsed
        with urllib.request.urlopen(kv.url + "/v1/healthz", timeout=1) as r:
            assert r.status == 200
        with urllib.request.urlopen(kv.url + "/v1/readyz", timeout=1) as r:
            assert r.status == 200
            assert json.loads(r.read().decode())["ready"] is True
    finally:
        kv.stop()


def test_kvcat_start_fails_if_readyz_never_200(tmp_path, fake_kvcat):
    kv = harness.KVCat(
        mocks3_url="http://127.0.0.1:1",
        config_dir=str(tmp_path),
        start=False,
        ready_timeout=0.6,
        env={"FAKE_KVCAT_READY_DELAY": "100"},
    )
    t0 = time.monotonic()
    with pytest.raises(RuntimeError, match="not ready"):
        kv.start()
    elapsed = time.monotonic() - t0
    assert 0.4 <= elapsed < 4.0
    # start() must terminate the failed child in its error path.
    assert kv.proc is None or kv.proc.poll() is not None
