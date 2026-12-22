from __future__ import annotations

import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse


class _FakeKvcatServer(ThreadingHTTPServer):
    # Python's default backlog is 5, which stalls bursts of 8+ concurrent
    # claim/publish requests from the engine (R2-08/R2-11 tests).
    request_queue_size = 128
    daemon_threads = True


class FakeKvcat:
    """Configurable in-process fake kvcat implementing all engine-facing routes."""

    def __init__(self):
        self.snapshot_seq = 0
        self.snapshot_calls = 0
        self.delta_calls = 0
        self.delta_410_remaining = 0
        self.delta_seqs = []
        self.claim_results = None
        self.claim_status = 200
        self.claim_calls = []
        self.publish_status = 200
        self.publish_calls = []
        self.report_calls = []
        self.frontier_count = 0
        self.register_status = 200
        self.register_calls = []
        self.heartbeat_calls = []
        self.heartbeat_read_grant = 100000000.0
        self.heartbeat_write_grant = 1000000.0
        self.heartbeat_read_enabled = True
        self.heartbeat_write_enabled = True
        self.heartbeat_hang_ms = 0
        self.epoch = 0
        self.generation = "gen-0"
        self.heartbeat_epoch_ok_override = None
        self.weights_version = None
        self.lock = threading.Lock()
        fake = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                return

            def _send(self, status, obj):
                body = json.dumps(obj).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                try:
                    self.wfile.write(body)
                except BrokenPipeError:
                    pass

            def _body(self):
                n = int(self.headers.get("Content-Length", "0"))
                return json.loads(self.rfile.read(n).decode()) if n else {}

            def do_GET(self):
                u = urlparse(self.path)
                path = u.path
                with fake.lock:
                    if path.endswith("/snapshot"):
                        fake.snapshot_calls += 1
                        res = {"ns": path.split("/")[3], "seq": fake.snapshot_seq, "keys": 0,
                               "filter": None, "built_at_ms": 0}
                        self._send(200, res)
                        return
                    if path == "/v1/epoch":
                        self._send(200, {"epoch": fake.epoch, "generation": fake.generation})
                        return
                    if path.endswith("/delta"):
                        q = parse_qs(u.query)
                        since = int(q.get("since", ["0"])[0])
                        fake.delta_calls += 1
                        fake.delta_seqs.append(since)
                        if fake.delta_410_remaining > 0:
                            fake.delta_410_remaining -= 1
                            self._send(410, {"error": "too_far_behind", "oldest_seq": 1})
                            return
                        self._send(200, {"seq": fake.snapshot_seq, "adds": [], "removes": []})
                        return
                self._send(404, {"error": "not_found", "message": path})

            def do_POST(self):
                path = urlparse(self.path).path
                body = self._body()
                with fake.lock:
                    if path.endswith("/claim"):
                        fake.claim_calls.append(body)
                        if fake.claim_status != 200:
                            self._send(fake.claim_status, {"error": "err", "message": "claim down"})
                            return
                        keys = body.get("keys", [])
                        if fake.claim_results is None:
                            results = ["granted"] * len(keys)
                        elif isinstance(fake.claim_results, list):
                            results = list(fake.claim_results)[:len(keys)]
                        else:
                            results = [fake.claim_results] * len(keys)
                        self._send(200, {"results": results})
                        return
                    if path.endswith("/publish"):
                        fake.publish_calls.append(body)
                        if fake.publish_status != 200:
                            self._send(fake.publish_status, {"error": "err", "message": "publish down"})
                            return
                        self._send(200, {"published": len(body.get("objs", [])), "skipped": 0})
                        return
                    if path.endswith("/report"):
                        fake.report_calls.append(body)
                        counts = [{"key": f.get("key"), "count": fake.frontier_count} for f in body.get("frontier", [])]
                        self._send(200, {"frontier_counts": counts})
                        return
                    if path.endswith("/register"):
                        fake.register_calls.append(body)
                        if fake.register_status == 409:
                            self._send(409, {"status": "mismatch", "fields": ["model_fp"]})
                        elif fake.register_status != 200:
                            self._send(fake.register_status, {"error": "err", "message": "register down"})
                        else:
                            self._send(200, {"status": "ok"})
                        return
                    if path.endswith("/heartbeat"):
                        fake.heartbeat_calls.append(body)
                        hang = fake.heartbeat_hang_ms
                        if hang:
                            self.lock.release()
                            time.sleep(hang / 1000.0)
                            self.lock.acquire()
                        epoch = fake.epoch
                        req_epoch = body.get("epoch")
                        if fake.heartbeat_epoch_ok_override is not None:
                            epoch_ok = fake.heartbeat_epoch_ok_override
                        else:
                            epoch_ok = True if req_epoch is None else req_epoch == epoch
                        resp = {
                            "read_grant_bytes_per_s": fake.heartbeat_read_grant,
                            "write_grant_bytes_per_s": fake.heartbeat_write_grant,
                            "read_enabled": fake.heartbeat_read_enabled,
                            "write_enabled": fake.heartbeat_write_enabled,
                            "epoch": epoch,
                            "epoch_ok": epoch_ok,
                            "share_ttl_s": 5,
                            "generation": fake.generation,
                        }
                        if fake.weights_version is not None:
                            resp["weights_version"] = fake.weights_version
                        self._send(200, resp)
                        return
                self._send(404, {"error": "not_found", "message": path})

        self.server = _FakeKvcatServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_address[1]
        self.url = f"http://127.0.0.1:{self.port}"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def stop(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=2)
