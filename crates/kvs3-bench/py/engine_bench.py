#!/usr/bin/env python3
"""Engine read/write benchmark driver for kvs3 (EN-06).

Loads the release wheel's ``kvs3._native.Engine`` (no vLLM import), builds the
namespace descriptor locally from the same rules as ``kvs3.namespace``, maps
the slot region from an unpopulated ``/dev/shm`` shared mapping, and drives
the documented scenarios against ``benchpeer``. Emits ``kvs3-result/1`` JSON.

See dev-docs/review_r5/design/verification.md EN-06, §2.1, §2.2.
"""
from __future__ import annotations

import argparse
import ctypes
import hashlib
import json
import math
import mmap
import os
import shutil
import select
import signal
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

import blake3
import xxhash

import kvs3._native as native
from kvs3.config import TierConfig

MIB = 1024 * 1024
GATE_DEFAULT = "GN-03"
SCHEMA = "kvs3-result/1"

SCENARIOS = {
    "get-512x20m-1job": {"op": "get", "row_bytes": 20 * MIB, "rows": 512, "jobs": 1, "procs": 1},
    "get-128x20m-1job": {"op": "get", "row_bytes": 20 * MIB, "rows": 128, "jobs": 1, "procs": 1},
    "get-512x20m-6job": {"op": "get", "row_bytes": 20 * MIB, "rows": 512, "jobs": 6, "procs": 1},
    "get-512x16m-1job": {"op": "get", "row_bytes": 16 * MIB, "rows": 512, "jobs": 1, "procs": 1},
    "get-4096x1.75m-1job": {"op": "get", "row_bytes": int(1.75 * MIB), "rows": 4096, "jobs": 1, "procs": 1},
    "get-32x20m-16proc": {"op": "get", "row_bytes": 20 * MIB, "rows": 32, "jobs": 1, "procs": 16},
    "get-1x20m-1job": {"op": "get", "row_bytes": 20 * MIB, "rows": 1, "jobs": 1, "procs": 1},
    "put-32x20m-1job": {"op": "put", "row_bytes": 20 * MIB, "rows": 32, "jobs": 1, "procs": 1},
    "blackhole-1ep": {"op": "blackhole", "row_bytes": 20 * MIB, "rows": 128, "jobs": 1, "procs": 1, "t_rec": 0.445},
}

RC04_LIMIT = 1.035e10
RC79_T_REC = 0.445
RC79_EXTRA_LIMIT_S = 0.1 * RC79_T_REC


def canonical_json(value) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def iso8601_now() -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def percentile(sorted_values: list[float], p: float) -> float:
    if not sorted_values:
        return 0.0
    if len(sorted_values) == 1:
        return sorted_values[0]
    k = (len(sorted_values) - 1) * p
    lo = int(math.floor(k))
    hi = int(math.ceil(k))
    if lo == hi:
        return sorted_values[lo]
    return sorted_values[lo] * (hi - k) + sorted_values[hi] * (k - lo)


def cv_of(values: list[float]) -> float:
    if len(values) < 2:
        return 0.0
    mean = statistics.fmean(values)
    if mean == 0:
        return 0.0
    return statistics.stdev(values) / mean


def metric(value: float, unit: str = "", better: str = "higher", n: int = 1, cv: float = 0.0) -> dict:
    return {"value": float(value), "unit": unit, "better": better, "n": int(n), "cv": float(cv)}


def repo_root() -> Path:
    return Path(__file__).resolve().parents[3]


def find_bin(explicit: str, env_var: str, name: str) -> str:
    candidates = []
    if explicit:
        candidates.append(Path(explicit))
    env = os.environ.get(env_var)
    if env:
        candidates.append(Path(env))
    idx = os.environ.get("KVS3_BENCH_BIN_DIR")
    if idx:
        candidates.append(Path(idx) / name)
    for sub in ("release", "debug"):
        candidates.append(repo_root() / "target" / sub / name)
    found = shutil.which(name)
    if found:
        candidates.append(Path(found))
    for c in candidates:
        if c.exists() and os.access(c, os.X_OK):
            return str(c)
    raise SystemExit(f"engine_bench: {name} binary not found; build with `cargo build --release -p kvs3-bench` or pass --{name}-bin")


class Catalog:
    """Minimal in-process kvcat stub for engine startup and put claims."""

    def __init__(self):
        self.lock = threading.Lock()
        self.snapshot_calls = 0
        self.register_calls = 0
        self.claim_calls = 0
        self.publish_calls = 0
        fake = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                return

            def _send(self, status: int, obj: dict):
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
                n = int(self.headers.get("Content-Length", "0") or 0)
                if n <= 0:
                    return {}
                raw = self.rfile.read(n)
                try:
                    return json.loads(raw.decode())
                except Exception:
                    return {}

            def do_GET(self):
                u = urlparse(self.path)
                path = u.path
                with fake.lock:
                    if path.endswith("/snapshot"):
                        fake.snapshot_calls += 1
                        parts = path.split("/")
                        ns = parts[3] if len(parts) > 3 else ""
                        self._send(200, {"ns": ns, "seq": 0, "keys": 0, "filter": None, "built_at_ms": 0})
                        return
                    if path == "/v1/epoch":
                        self._send(200, {"epoch": 0, "generation": "gen-0"})
                        return
                    if path.endswith("/delta"):
                        self._send(200, {"seq": 0, "adds": [], "removes": []})
                        return
                self._send(404, {"error": "not_found", "path": path})

            def do_POST(self):
                u = urlparse(self.path)
                path = u.path
                body = self._body()
                with fake.lock:
                    if path.endswith("/register"):
                        fake.register_calls += 1
                        self._send(200, {"status": "ok"})
                        return
                    if path.endswith("/claim/release"):
                        self._send(200, {"released": len(body.get("keys", []))})
                        return
                    if path.endswith("/claim"):
                        fake.claim_calls += 1
                        keys = body.get("keys", [])
                        self._send(200, {"results": ["granted"] * len(keys)})
                        return
                    if path.endswith("/publish"):
                        fake.publish_calls += 1
                        self._send(200, {"published": len(body.get("objs", [])), "skipped": 0})
                        return
                    if path.endswith("/report"):
                        counts = [{"key": f.get("key"), "count": 0} for f in body.get("frontier", [])]
                        self._send(200, {"frontier_counts": counts})
                        return
                    if path.endswith("/heartbeat"):
                        self._send(200, {
                            "read_grant_bytes_per_s": 1e12,
                            "write_grant_bytes_per_s": 1e12,
                            "read_enabled": True,
                            "write_enabled": True,
                            "epoch": 0,
                            "epoch_ok": True,
                            "share_ttl_s": 5,
                            "generation": "gen-0",
                        })
                        return
                    if path.endswith("/segmap"):
                        self._send(200, {"entries": []})
                        return
                self._send(404, {"error": "not_found", "path": path})

        class Server(ThreadingHTTPServer):
            request_queue_size = 128
            daemon_threads = True

        self.server = Server(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def stop(self):
        try:
            self.server.shutdown()
            self.server.server_close()
            self.thread.join(timeout=2)
        except Exception:
            pass


def build_ns_json(row_bytes: int, model_fp: str = "a1b2c3d4e5f60718"):
    """Generate ns_json using namespace.py's field rules without importing vLLM."""
    fields = {
        "model_name": "kvs3-bench",
        "tokens_per_hash": 4,
        "blocks_per_file": 1,
        "kv_cache_groups": [],
        "inference_engine": "vllm",
        "canonical_layout": False,
        "replicated_layout": False,
        "tp_size": 1,
        "pp_size": 1,
        "pcp_size": 1,
        "dcp_size": 1,
        "model_fp": model_fp,
        "hash_algo": "sha256_cbor",
        "kv_cache_layout": "direct",
        "worker_kv_bytes_per_block": int(row_bytes),
        "vllm_minor": "0.35",
        "tier_fmt": 1,
        "weights_epoch": "static",
        "tenant_partition": None,
    }
    ns_id = hashlib.sha256(canonical_json(fields).encode("utf-8")).hexdigest()[:16]
    return ns_id, fields, canonical_json({"ns_id": ns_id, "fields": fields})


def write_creds(path: str) -> str:
    with open(path, "w", encoding="utf-8") as fh:
        json.dump({"access_key_id": "kvs3tier1", "secret_access_key": "kvs3tier1secret", "session_token": None}, fh)
    os.chmod(path, 0o600)
    return path


def tier_cfg_dict(creds_path: str, peer_url: str, catalog_url: str, row_bytes: int,
                  threads: int, connections: int, max_inflight_reads: int,
                  link_bytes_per_s: float) -> dict:
    return {
        "type": "RustFSKVTier",
        "module_path": "kvs3.vllm_tier",
        "locality": "REMOTE",
        "access_mode": "readwrite",
        "enable_kv_events": False,
        "backpressure": {
            "backpressure_cls": "EMABackpressureDetector",
            "policy_cls": "ThrottledDropPolicy",
            "high_water_s": 0.05,
            "low_water_s": 0.025,
        },
        "endpoints": [peer_url],
        "bucket": "kv-bench",
        "region": "us-east-1",
        "credentials_file": creds_path,
        "catalog_url": catalog_url,
        "startup_probe": "warn",
        "namespace": {
            "model_fp": "a1b2c3d4e5f60718",
            "hash_algo": "sha256_cbor",
            "weights_epoch": "static",
            "tenant_partition": None,
        },
        "io": {
            "threads": threads,
            "cpu_list": None,
            "connections": connections,
            "max_inflight_reads": max_inflight_reads,
            "max_inflight_puts": 3,
            "get_timeout_ms": 10000,
            "put_timeout_ms": 30000,
            "link_bytes_per_s": int(link_bytes_per_s),
            "fleet_size": 1,
        },
        "breaker": {"error_rate": 0.05, "p99_s": 2.0, "open_s": 30.0},
        "read_policy": {
            "mode": "ttft",
            "gamma": 1.2,
            "min_load_tokens": 1,
            "deadline_beta": 1.0,
            "deadline_floor_ms": 300,
            "deadline_cap_ms": 20000,
            "ttft_budget_s": 10.0,
            "t_fixed_s": 0.05,
            "h2d_bytes_per_s_per_gpu": 25000000000,
            "prefill_cost": {"a_s_per_tok": 5e-5, "b_s_per_tok2": 1e-9},
        },
        "write_policy": {
            "admission": "second_hit",
            "min_store_prompt_tokens": 1,
            "frontier_window_tokens": 64,
            "session_decode_blocks": False,
            "prefix_closed": True,
            "static_rate_bytes_s": 10**15,
            "max_pending_bytes": 0,
            "allow_unclaimed_writes": True,
            "enforce_write_budget": False,
            "write_burst_bytes": 10**15,
        },
    }


def http_get_json(url: str, timeout: float = 5.0) -> dict:
    req = urllib.request.Request(url)
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read().decode())


def http_post_json(url: str, body: dict, timeout: float = 5.0) -> dict:
    data = json.dumps(body).encode()
    req = urllib.request.Request(url, data=data, headers={"Content-Type": "application/json"}, method="POST")
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read().decode())


def start_benchpeer(path: str, row_bytes: int, workers: int):
    cmd = [path, "--listen", "127.0.0.1:0", "--row-bytes", str(row_bytes), "--workers", str(workers)]
    proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, bufsize=1)
    deadline = time.time() + 60.0
    line = None
    while time.time() < deadline:
        r, _, _ = select.select([proc.stdout], [], [], 0.2)
        if r:
            line = proc.stdout.readline()
            if line:
                break
        if proc.poll() is not None:
            break
    if not line:
        err = ""
        try:
            err = proc.stderr.read()  # type: ignore[union-attr]
        except Exception:
            pass
        proc.kill()
        raise SystemExit(f"engine_bench: benchpeer failed to start: {err}")
    addr = None
    for token in line.strip().split():
        if ":" in token and token.replace(".", "").split(":")[-1].isdigit():
            addr = token
    if addr is None:
        proc.kill()
        raise SystemExit(f"engine_bench: cannot parse benchpeer address from {line!r}")
    return proc, addr


def stop_proc(proc):
    if proc is None:
        return
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except Exception:
            proc.kill()
            try:
                proc.wait(timeout=3)
            except Exception:
                pass
    for stream in (proc.stdout, proc.stderr):
        try:
            if stream:
                stream.close()
        except Exception:
            pass


def hoststat_snapshot(hoststat: str, pid: int | None = None) -> dict:
    cmd = [hoststat, "snapshot"]
    if pid is not None:
        cmd += ["--pid", str(pid)]
    out = subprocess.check_output(cmd, text=True, timeout=20)
    return json.loads(out.strip().splitlines()[-1])


def hoststat_fingerprint(hoststat: str, out_dir: str | None) -> dict:
    cmd = [hoststat, "fingerprint"]
    if out_dir:
        cmd += ["--out-dir", out_dir]
    out = subprocess.check_output(cmd, text=True, timeout=30)
    return json.loads(out.strip().splitlines()[-1])


def run_nullrecv(nullrecv: str, target: str, seconds: float, connections: int, bucket: str) -> dict:
    cmd = [
        nullrecv,
        "--target", target,
        "--connections", str(connections),
        "--seconds", str(seconds),
        "--bucket", bucket,
        "--json",
    ]
    out = subprocess.check_output(cmd, text=True, timeout=seconds + 30)
    return json.loads(out.strip().splitlines()[-1])


def peer_thread_cpu_ratio(before: dict, after: dict, duration_s: float) -> tuple[float, float]:
    """Return (max per-thread CPU fraction, process CPU seconds) for peer."""
    b = {t["tid"]: t["cpu_s"] for t in before.get("threads", [])}
    max_ratio = 0.0
    for t in after.get("threads", []):
        old = b.get(t["tid"])
        if old is None:
            old = 0.0
        delta = max(0.0, t["cpu_s"] - old)
        if duration_s > 0:
            max_ratio = max(max_ratio, delta / duration_s)
    proc_before = before.get("proc_cpu_s") or 0.0
    proc_after = after.get("proc_cpu_s") or 0.0
    return max_ratio, max(0.0, proc_after - proc_before)


def peer_cpu_snap(peer_proc, peer_url: str, hoststat: str) -> dict:
    """Normalized peer CPU snapshot for local (hoststat) or remote (stats) peers."""
    if peer_proc is not None:
        return hoststat_snapshot(hoststat, peer_proc.pid)
    stats = http_get_json(peer_url + "/_peer/stats")
    return {
        "proc_cpu_s": float(stats.get("cpu_s", 0.0)),
        "threads": stats.get("threads", []),
    }


def subprocess_who_count() -> int:
    try:
        out = subprocess.check_output(["who"], text=True, timeout=2)
        return len([l for l in out.splitlines() if l.strip()])
    except Exception:
        return 0


class BenchEngine:
    def __init__(self, row_bytes: int, rows: int, seed: int, args, peer_url: str, catalog: Catalog):
        self.row_bytes = row_bytes
        self.rows = rows
        self.seed = seed
        self.ns_id, _, self.ns_json = build_ns_json(row_bytes)
        self.tmp = tempfile.mkdtemp(prefix="kvs3-bench-")
        self.creds = write_creds(os.path.join(self.tmp, "creds.json"))
        threads = args.io_threads or max(1, min(10, (os.cpu_count() or 2)))
        cfg_dict = tier_cfg_dict(
            self.creds, peer_url, catalog.url, row_bytes,
            threads=threads,
            connections=args.connections,
            max_inflight_reads=args.max_inflight_reads,
            link_bytes_per_s=args.link_bytes_per_s,
        )
        cfg = TierConfig.parse(cfg_dict)
        cfg.row_bytes = row_bytes
        cfg.tokens_per_chunk = 4
        cfg.tp_size = 1
        cfg.instance_id = f"inst-bench-{os.getpid()}-{seed & 0xffff}"
        self.cfg_json = cfg.to_json()
        self.shm_path = f"/dev/shm/kvs3-bench-{os.getpid()}-{seed & 0xffffffff}-{time.time_ns()}"
        self.fd = os.open(self.shm_path, os.O_RDWR | os.O_CREAT | os.O_EXCL, 0o600)
        self.total = rows * row_bytes
        os.ftruncate(self.fd, self.total)
        # MAP_SHARED mapping, deliberately not touched/prefilled.
        self.mm = mmap.mmap(self.fd, self.total, access=mmap.ACCESS_WRITE)
        try:
            os.close(self.fd)
            os.unlink(self.shm_path)
        except OSError:
            pass
        self.fd = -1
        addr = ctypes.addressof(ctypes.c_char.from_buffer(self.mm))
        self.eng = native.Engine(self.cfg_json, self.ns_json, row_bytes)
        self.eng.start(addr, rows, self.total)
        deadline = time.time() + args.ready_timeout_s
        while time.time() < deadline and not self.eng.read_ready():
            time.sleep(0.02)
        if not self.eng.read_ready():
            raise SystemExit(f"engine_bench: engine not ready; stats={self.eng.stats()}")
        self._jid = 1
        self._key_seq = 0
        self.slot_digests = [b""] * rows

    def next_job_id(self) -> int:
        j = self._jid
        self._jid += 1
        return j

    def key_for(self, idx: int) -> tuple[bytes, bytes, str]:
        digest = blake3.blake3(struct.pack(">QQ", self.seed & 0xFFFFFFFFFFFFFFFF, idx & 0xFFFFFFFFFFFFFFFF)).digest()
        key = digest + b"\x00\x00\x00\x00"
        kid = f"{digest.hex()}-g0"
        obj = f"kv/{self.ns_id}/{digest.hex()[:2]}/{digest.hex()[2:4]}/{kid}.kv"
        return key, digest, obj

    def submit_job(self, job_id: int, slot_slots: list[int], op: str, deadline_s: float,
                   timeout_s: float = 120.0):
        count = len(slot_slots)
        base = self._key_seq
        self._key_seq += count
        keys = []
        parents = []
        for i, slot in enumerate(slot_slots):
            key, digest, _obj = self.key_for(base + i)
            keys.append(key)
            parents.append(b"")
            self.slot_digests[slot] = digest
        if op == "get":
            pos = [(i + 1) * 4 for i in range(count)]
            self.eng.submit_get(job_id, list(slot_slots), keys, pos, parents, self.row_bytes * count, deadline_s)
        elif op == "put":
            meta = [
                {"key": f"{self.slot_digests[slot].hex()}-g0", "pos": (i + 1) * 4, "parent": "-", "class": "shared"}
                for i, slot in enumerate(slot_slots)
            ]
            self.eng.submit_put(job_id, list(slot_slots), keys, json.dumps(meta))
        else:
            raise ValueError(op)
        return time.monotonic()

    def run_batch(self, op: str, jobs: int, rows_per_job: int, deadline_s: float,
                  timeout_s: float = 180.0):
        ids = {}
        submit_mono = {}
        t_wall0 = time.perf_counter()
        for j in range(jobs):
            slots = list(range(j * rows_per_job, (j + 1) * rows_per_job))
            jid = self.next_job_id()
            submit_mono[jid] = self.submit_job(jid, slots, op, deadline_s)
            ids[jid] = slots
        done = {}
        wait_until = time.perf_counter() + timeout_s
        while len(done) < len(ids) and time.perf_counter() < wait_until:
            for c in self.eng.poll():
                if c.job_id in ids and c.job_id not in done:
                    done[c.job_id] = c
            if len(done) < len(ids):
                time.sleep(0.0002)
        wall = time.perf_counter() - t_wall0
        if len(done) < len(ids):
            raise TimeoutError(f"jobs not completed: {sorted(set(ids) - set(done))}")
        ok_rows = 0
        failed_rows = 0
        latencies_ms = []
        for jid, c in done.items():
            written = sum(1 for x in c.ok if x)
            ok_rows += written
            failed_rows += len(c.ok) - written
            fin = getattr(c, "finished_at", 0.0) or 0.0
            if fin > submit_mono[jid] and fin - submit_mono[jid] < 3600:
                lat = (fin - submit_mono[jid]) * 1000.0
            else:
                lat = wall * 1000.0
            latencies_ms.append(lat)
        return {
            "wall_s": wall,
            "ok_rows": ok_rows,
            "failed_rows": failed_rows,
            "latencies_ms": latencies_ms,
            "bytes": float(ok_rows * self.row_bytes),
            "job_count": len(done),
        }

    def spot_check(self, expected_xxh3: list[str], fraction: float = 0.01) -> tuple[int, int]:
        """Recompute xxh3 on ~fraction of slots; return (checked, mismatches)."""
        if not self.slot_digests:
            return 0, 0
        total = len(self.slot_digests)
        count = max(1, int(math.ceil(total * fraction)))
        step = max(1, total // count)
        indices = list(range(0, total, step))[:count]
        checked = 0
        mismatches = 0
        mv = memoryview(self.mm)
        for slot in indices:
            digest = self.slot_digests[slot]
            if not digest:
                continue
            expected = expected_xxh3[digest[0] % len(expected_xxh3)]
            start = slot * self.row_bytes
            got = xxhash.xxh3_64_hexdigest(mv[start:start + self.row_bytes])
            checked += 1
            if got.lower() != expected.lower():
                mismatches += 1
        return checked, mismatches

    def close(self):
        try:
            self.eng.close()
        except Exception:
            pass
        try:
            self.mm.close()
        except Exception:
            pass
        try:
            shutil.rmtree(self.tmp, ignore_errors=True)
        except Exception:
            pass


def fill_put_slots(engine: BenchEngine):
    addr = ctypes.addressof(ctypes.c_char.from_buffer(engine.mm))
    pattern = bytes([(i * 37 + 11) & 0xFF for i in range(4096)])
    for slot in range(engine.rows):
        # Fill bytes quickly with a repeating pattern using ctypes.memmove.
        row = pattern * (engine.row_bytes // len(pattern) + 1)
        row = row[:engine.row_bytes]
        ctypes.memmove(addr + slot * engine.row_bytes, row, engine.row_bytes)


def build_asserts(scenario_base: str, steady: bool, metrics: dict, blackhole_limits: dict | None = None) -> list[dict]:
    asserts = []
    if scenario_base == "get-512x20m-1job" and steady:
        val = metrics["throughput_bytes_per_s"]["value"]
        asserts.append({"id": "RC-04", "op": ">=", "limit": RC04_LIMIT, "pass": bool(val >= RC04_LIMIT)})
    if scenario_base == "blackhole-1ep":
        val = metrics.get("extra_wait_ms_p99", {}).get("value", 0.0)
        limit_ms = RC79_EXTRA_LIMIT_S * 1000.0
        asserts.append({"id": "RC-79", "op": "<=", "limit": limit_ms, "pass": bool(val <= limit_ms)})
    return asserts


def make_record(scenario: str, gate: str, path: str, build_id: str, artifact_sha256: str,
                env: str, warmup_s: float, measure_s: float, valid: bool, invalid: list[str],
                metrics: dict, asserts: list[dict]) -> dict:
    return {
        "schema": SCHEMA,
        "scenario": scenario,
        "gate": gate,
        "path": path,
        "build_id": build_id,
        "artifact_sha256": artifact_sha256,
        "env": env,
        "started_at": iso8601_now(),
        "warmup_s": float(warmup_s),
        "measure_s": float(measure_s),
        "valid": bool(valid),
        "invalid": invalid,
        "metrics": metrics,
        "asserts": asserts,
    }


def add_invalid(invalid: list[str], reason: str):
    if reason not in invalid:
        invalid.append(reason)


def z_combine(repeat_results: list[dict], key: str) -> tuple[float, int, float]:
    vals = [float(r[key]) for r in repeat_results]
    return statistics.fmean(vals), len(vals), cv_of(vals)


def aggregate_metrics(repeat_results: list[dict], latency_samples: list[float]) -> dict:
    thr, n, cv = z_combine(repeat_results, "throughput")
    cpu_h, _, cv_h = z_combine(repeat_results, "cpu_host")
    cpu_e, _, cv_e = z_combine(repeat_results, "cpu_engine")
    minf, _, cv_m = z_combine(repeat_results, "minflt_per_row")
    lat_sorted = sorted(latency_samples)
    return {
        "throughput_bytes_per_s": metric(thr, "B/s", "higher", n, cv),
        "cpu_s_per_gb_host": metric(cpu_h, "s/GB", "lower", n, cv_h),
        "cpu_s_per_gb_engine": metric(cpu_e, "s/GB", "lower", n, cv_e),
        "minflt_per_row": metric(minf, "faults/row", "lower", n, cv_m),
        "job_ms_p50": metric(percentile(lat_sorted, 0.50), "ms", "lower", max(1, len(lat_sorted)), 0.0),
        "job_ms_p99": metric(percentile(lat_sorted, 0.99), "ms", "lower", max(1, len(lat_sorted)), 0.0),
    }


def run_single_scenario(args, scenario_name: str, spec: dict, binary_paths: dict, env_id: str) -> list[dict]:
    op = spec["op"]
    row_bytes = int(args.row_bytes or spec["row_bytes"])
    rows = int(args.rows or spec["rows"])
    jobs = int(args.jobs or spec.get("jobs", 1))
    slots = rows * jobs
    peer_workers = args.peer_workers or max(2, min(4, os.cpu_count() or 2))
    build_id = legacy_build_id()
    artifact_sha = args.artifact_sha256 or sha256_of_file(native.__file__)
    global_invalid: list[str] = []
    if args.expect_build_id and build_id != args.expect_build_id:
        add_invalid(global_invalid, "build_id_mismatch")

    if args.peer_addr:
        peer_proc = None
        peer_addr = args.peer_addr
    else:
        peer_proc, peer_addr = start_benchpeer(binary_paths["benchpeer"], row_bytes, peer_workers)
    peer_url = f"http://{peer_addr}"
    catalog = Catalog()
    engine = None
    records = []
    try:
        bodies = http_get_json(peer_url + "/_peer/bodies")
        if int(bodies.get("row_bytes", 0)) != row_bytes:
            raise SystemExit(
                f"engine_bench: peer row_bytes={bodies.get('row_bytes')} != scenario {row_bytes}"
            )
        expected_xxh3 = bodies["xxh3"]
        # Peer self-check (EN-06 §3): nullrecv on loopback must exceed 1.3x link.
        threshold = 1.3 * args.link_bytes_per_s
        if args.skip_selfcheck:
            add_invalid(global_invalid, "selfcheck_not_run")
        elif args.peer_selfcheck_throughput > 0:
            if args.peer_selfcheck_throughput < threshold:
                add_invalid(global_invalid, "peer_selfcheck_below_1.3x_link")
        else:
            peer_before = peer_cpu_snap(peer_proc, peer_url, binary_paths["hoststat"])
            t0 = time.perf_counter()
            nr = run_nullrecv(binary_paths["nullrecv"], peer_addr, args.selfcheck_seconds,
                              args.selfcheck_connections, "kv-bench")
            nr_wall = max(time.perf_counter() - t0, 1e-6)
            peer_after = peer_cpu_snap(peer_proc, peer_url, binary_paths["hoststat"])
            max_ratio, _ = peer_thread_cpu_ratio(peer_before, peer_after, nr_wall)
            if max_ratio > 0.8:
                add_invalid(global_invalid, "peer_cpu>80%")
            if nr.get("throughput_bytes_per_s", 0.0) < threshold:
                add_invalid(global_invalid, "peer_selfcheck_below_1.3x_link")
            if not args.quiet:
                print(
                    f"[selfcheck] nullrecv {nr.get('gb_s', 0.0):.2f} GB/s "
                    f"(threshold {threshold / 1e9:.2f} GB/s), peer max thread {max_ratio:.2f}",
                    file=sys.stderr,
                )
        idle_rate = 0.0
        if args.idle_seconds > 0:
            a = hoststat_snapshot(binary_paths["hoststat"], os.getpid())
            t0 = time.perf_counter()
            time.sleep(args.idle_seconds)
            wall = max(time.perf_counter() - t0, 1e-9)
            b = hoststat_snapshot(binary_paths["hoststat"], os.getpid())
            idle_rate = max(0.0, (b["host_nonidle_s"] - a["host_nonidle_s"]) / wall)
        base_snap0 = hoststat_snapshot(binary_paths["hoststat"], os.getpid())
        load_baseline = base_snap0.get("load1", 0.0)
        who_baseline = subprocess_who_count()
        tcp_base = base_snap0
        engine = BenchEngine(row_bytes, slots, args.seed, args, peer_url, catalog)
        if op == "put":
            fill_put_slots(engine)
        first_rec = None
        if op == "blackhole":
            records.extend(run_blackhole(args, scenario_name, spec, engine, peer_proc, peer_url, binary_paths,
                                         build_id, artifact_sha, env_id, global_invalid, load_baseline,
                                         who_baseline, tcp_base))
            return records
        # First pass (page faults on an unpopulated mapping).
        if not args.no_first:
            peer_b0 = peer_cpu_snap(peer_proc, peer_url, binary_paths["hoststat"])
            host_b0 = hoststat_snapshot(binary_paths["hoststat"], os.getpid())
            res = engine.run_batch(op, jobs, rows, deadline_s=args.deadline_s, timeout_s=args.timeout_s)
            host_a0 = hoststat_snapshot(binary_paths["hoststat"], os.getpid())
            peer_a0 = peer_cpu_snap(peer_proc, peer_url, binary_paths["hoststat"])
            inv = list(global_invalid)
            if res["failed_rows"] > 0:
                add_invalid(inv, "engine_failures")
            if op == "get":
                checked, mismatches = engine.spot_check(expected_xxh3)
                if mismatches > 0:
                    add_invalid(inv, "xxh3_spot_check")
            else:
                checked = 0
            max_ratio, peer_cpu_s = peer_thread_cpu_ratio(peer_b0, peer_a0, res["wall_s"])
            if max_ratio > 0.8:
                add_invalid(inv, "peer_cpu>80%")
            host_delta = max(0.0, (host_a0["host_nonidle_s"] - host_b0["host_nonidle_s"])
                             - idle_rate * res["wall_s"])
            host_cpu = max(0.0, host_delta - peer_cpu_s)
            proc_cpu = max(0.0, (host_a0.get("proc_cpu_s") or 0.0) - (host_b0.get("proc_cpu_s") or 0.0))
            minflt = max(0, (host_a0.get("proc_minflt") or 0) - (host_b0.get("proc_minflt") or 0))
            gb = res["bytes"] / 1e9
            lat = res["latencies_ms"]
            metrics = {
                "throughput_bytes_per_s": metric(res["bytes"] / res["wall_s"], "B/s", "higher", 1, 0.0),
                "cpu_s_per_gb_host": metric(host_cpu / gb if gb > 0 else 0.0, "s/GB", "lower", 1, 0.0),
                "cpu_s_per_gb_engine": metric(proc_cpu / gb if gb > 0 else 0.0, "s/GB", "lower", 1, 0.0),
                "minflt_per_row": metric(minflt / max(1, res["ok_rows"]), "faults/row", "lower", 1, 0.0),
                "job_ms_p50": metric(percentile(sorted(lat), 0.50), "ms", "lower", max(1, len(lat)), 0.0),
                "job_ms_p99": metric(percentile(sorted(lat), 0.99), "ms", "lower", max(1, len(lat)), 0.0),
            }
            valid = len(inv) == 0
            first_rec = make_record(
                f"{scenario_name}-first", args.gate, args.path, build_id, artifact_sha, env_id,
                0.0, res["wall_s"], valid, inv, metrics,
                build_asserts(scenario_name, False, metrics),
            )
            records.append(first_rec)
            if not args.quiet:
                print(
                    f"[{scenario_name}-first] {res['bytes'] / res['wall_s'] / 1e9:.2f} GB/s "
                    f"fail_rows={res['failed_rows']} valid={valid} invalid={inv}",
                    file=sys.stderr,
                )
        # Steady repeats.
        repeat_results = []
        latency_samples = []
        steady_invalid = list(global_invalid)
        for r in range(args.repeat):
            warm_until = time.perf_counter() + max(0.0, args.warmup_s)
            while time.perf_counter() < warm_until:
                engine.run_batch(op, jobs, rows, deadline_s=args.deadline_s, timeout_s=args.timeout_s)
            peer_b = peer_cpu_snap(peer_proc, peer_url, binary_paths["hoststat"])
            host_b = hoststat_snapshot(binary_paths["hoststat"], os.getpid())
            tcp_b = host_b
            total_bytes = 0.0
            total_rows = 0
            total_failed = 0
            lats: list[float] = []
            t0 = time.perf_counter()
            until = t0 + args.measure_s
            while time.perf_counter() < until:
                res = engine.run_batch(op, jobs, rows, deadline_s=args.deadline_s, timeout_s=args.timeout_s)
                total_bytes += res["bytes"]
                total_rows += res["ok_rows"]
                total_failed += res["failed_rows"]
                lats.extend(res["latencies_ms"])
            wall = max(time.perf_counter() - t0, 1e-9)
            if total_failed > 0 or total_rows == 0:
                add_invalid(steady_invalid, "engine_failures")
            if op == "get":
                checked, mismatches = engine.spot_check(expected_xxh3)
                if mismatches > 0:
                    add_invalid(steady_invalid, "xxh3_spot_check")
            host_a = hoststat_snapshot(binary_paths["hoststat"], os.getpid())
            peer_a = peer_cpu_snap(peer_proc, peer_url, binary_paths["hoststat"])
            peer_ratio, peer_cpu_s = peer_thread_cpu_ratio(peer_b, peer_a, wall)
            if peer_ratio > 0.8:
                add_invalid(steady_invalid, "peer_cpu>80%")
            host_delta = max(0.0, (host_a["host_nonidle_s"] - host_b["host_nonidle_s"]) - idle_rate * wall)
            host_cpu = max(0.0, host_delta - peer_cpu_s)
            proc_cpu = max(0.0, (host_a.get("proc_cpu_s") or 0.0) - (host_b.get("proc_cpu_s") or 0.0))
            minflt = max(0, (host_a.get("proc_minflt") or 0) - (host_b.get("proc_minflt") or 0))
            if host_a.get("load1", 0.0) > load_baseline + 1.0:
                add_invalid(steady_invalid, "load1_exceeds_baseline")
            if subprocess_who_count() > who_baseline:
                add_invalid(steady_invalid, "other_login_session")
            out_delta = max(0, host_a.get("tcp_out_segs", 0) - tcp_b.get("tcp_out_segs", 0))
            ret_delta = max(0, host_a.get("retrans_segs", 0) - tcp_b.get("retrans_segs", 0))
            # §2.1 names NIC retransmission rate. Loopback has no NIC and the
            # host-wide /proc/net/snmp counters include unrelated local apps,
            # so this check applies to real network paths (100gbe/roce).
            if args.path != "loopback" and out_delta > 0 and ret_delta / out_delta > 0.0001:
                add_invalid(steady_invalid, "retrans_rate>0.01%")
            gb = total_bytes / 1e9
            repeat_results.append({
                "throughput": total_bytes / wall,
                "cpu_host": host_cpu / gb if gb > 0 else 0.0,
                "cpu_engine": proc_cpu / gb if gb > 0 else 0.0,
                "minflt_per_row": minflt / max(1, total_rows),
                "peer_cpu_ratio": peer_ratio,
            })
            latency_samples.extend(lats)
        metrics = aggregate_metrics(repeat_results, latency_samples)
        valid = len(steady_invalid) == 0
        steady_rec = make_record(
            f"{scenario_name}-steady", args.gate, args.path, build_id, artifact_sha, env_id,
            args.warmup_s, args.measure_s, valid, steady_invalid, metrics,
            build_asserts(scenario_name, True, metrics),
        )
        records.append(steady_rec)
        if not args.quiet:
            print(
                f"[{scenario_name}-steady] {metrics['throughput_bytes_per_s']['value'] / 1e9:.2f} GB/s "
                f"cv={metrics['throughput_bytes_per_s']['cv']:.4f} valid={valid} invalid={steady_invalid}",
                file=sys.stderr,
            )
    finally:
        if engine is not None:
            engine.close()
        catalog.stop()
        stop_proc(peer_proc)
    return records


def run_blackhole(args, scenario_name: str, spec: dict, engine: BenchEngine, peer_proc,
                  peer_url: str, binary_paths: dict, build_id: str, artifact_sha: str,
                  env_id: str, global_invalid: list[str], load_baseline: float,
                  who_baseline: int, tcp_base: dict) -> list[dict]:
    rows = engine.rows
    t_rec = float(spec.get("t_rec", RC79_T_REC))
    deadline_s = max(0.300, 1.0 * t_rec)
    # Steady phase before blackhole.
    warm_until = time.perf_counter() + max(0.0, args.warmup_s)
    while time.perf_counter() < warm_until:
        engine.run_batch("get", 1, rows, deadline_s=args.deadline_s, timeout_s=args.timeout_s)
    # Put all kv/ GETs into blackhole.
    http_post_json(peer_url + "/_peer/rules", {
        "rules": [{
            "id": "blackhole-all",
            "match": {"key_prefix": "kv/", "method": "GET"},
            "action": {"type": "blackhole"},
        }]
    })
    time.sleep(1.0)
    waits_ms: list[float] = []
    invalid = list(global_invalid)
    requests = args.blackhole_requests
    peer_b = peer_cpu_snap(peer_proc, peer_url, binary_paths["hoststat"])
    t_phase = time.perf_counter()
    for _ in range(requests):
        jid = engine.next_job_id()
        slots = list(range(rows))
        submit = time.monotonic()
        engine.submit_job(jid, slots, "get", deadline_s)
        wait_until = time.perf_counter() + deadline_s + 5.0
        done = None
        while time.perf_counter() < wait_until:
            for c in engine.eng.poll():
                if c.job_id == jid:
                    done = c
                    break
            if done is not None:
                break
            time.sleep(0.0002)
        elapsed = max(0.0, time.monotonic() - submit)
        if done is None:
            elapsed = max(elapsed, deadline_s)
        waits_ms.append(elapsed * 1000.0)
    phase_wall = max(time.perf_counter() - t_phase, 1e-6)
    peer_a = peer_cpu_snap(peer_proc, peer_url, binary_paths["hoststat"])
    ratio, _ = peer_thread_cpu_ratio(peer_b, peer_a, phase_wall)
    if ratio > 0.8:
        add_invalid(invalid, "peer_cpu>80%")
    waits_sorted = sorted(waits_ms)
    extra_p99_ms = percentile(waits_sorted, 0.99)
    metrics = {
        "extra_wait_ms_p99": metric(extra_p99_ms, "ms", "lower", requests, 0.0),
        "ttft_ms_p99": metric(percentile(waits_sorted, 0.99) + t_rec * 1000.0, "ms", "lower", requests, 0.0),
        "job_ms_p50": metric(percentile(waits_sorted, 0.50), "ms", "lower", requests, 0.0),
        "job_ms_p99": metric(extra_p99_ms, "ms", "lower", requests, 0.0),
        "throughput_bytes_per_s": metric(0.0, "B/s", "higher", 1, 0.0),
        "cpu_s_per_gb_host": metric(0.0, "s/GB", "lower", 1, 0.0),
        "cpu_s_per_gb_engine": metric(0.0, "s/GB", "lower", 1, 0.0),
        "minflt_per_row": metric(0.0, "faults/row", "lower", 1, 0.0),
    }
    asserts = build_asserts(scenario_name, True, metrics)
    pass_all = all(a["pass"] for a in asserts)
    if not pass_all:
        # Assertion failure is recorded in `asserts`; don't mark invalid solely for it.
        pass
    rec = make_record(
        scenario_name, args.gate, args.path, build_id, artifact_sha, env_id,
        args.warmup_s, 1.0 + requests * deadline_s, len(invalid) == 0, invalid, metrics, asserts,
    )
    if not args.quiet:
        print(
            f"[{scenario_name}] extra_wait_p99={extra_p99_ms:.1f}ms "
            f"limit={RC79_EXTRA_LIMIT_S * 1000:.1f}ms pass={pass_all}",
            file=sys.stderr,
        )
    return [rec]


def legacy_build_id() -> str:
    try:
        bid = getattr(native, "__build_id__", None)
        if callable(bid):
            bid = bid()
        return str(bid or "")
    except Exception:
        return ""


def sha256_of_file(path: str) -> str:
    h = hashlib.sha256()
    try:
        with open(path, "rb") as fh:
            for chunk in iter(lambda: fh.read(1 << 20), b""):
                h.update(chunk)
        return h.hexdigest()
    except Exception:
        return ""


def run_multi_proc(args, scenario_name: str, spec: dict, binary_paths: dict, env_id: str) -> list[dict]:
    """Run procs worker subprocesses sharing one benchpeer and aggregate steady output."""
    row_bytes = int(args.row_bytes or spec["row_bytes"])
    rows = int(args.rows or spec["rows"])
    procs = int(spec.get("procs", 1))
    peer_workers = args.peer_workers or max(2, min(4, os.cpu_count() or 2))
    if args.peer_addr:
        peer_proc = None
        peer_addr = args.peer_addr
    else:
        peer_proc, peer_addr = start_benchpeer(binary_paths["benchpeer"], row_bytes, peer_workers)
    tmpdir = tempfile.mkdtemp(prefix="kvs3-bench-mp-")
    try:
        workers = []
        for i in range(procs):
            out_dir = os.path.join(tmpdir, f"w{i}")
            os.makedirs(out_dir, exist_ok=True)
            cmd = [
                sys.executable, os.path.abspath(__file__),
                "--scenario", scenario_name,
                "--rows", str(rows), "--row-bytes", str(row_bytes),
                "--jobs", "1", "--no-first", "--skip-selfcheck",
                "--worker-mode", "--peer-addr", peer_addr,
                "--seed", str(args.seed + i * 1000003),
                "--warmup-s", str(args.warmup_s), "--measure-s", str(args.measure_s),
                "--idle-seconds", "0", "--repeat", str(args.repeat),
                "--out-dir", out_dir, "--quiet",
                "--benchpeer-bin", binary_paths["benchpeer"],
                "--nullrecv-bin", binary_paths["nullrecv"],
                "--hoststat-bin", binary_paths["hoststat"],
                "--gate", args.gate, "--path", args.path,
                "--link-bytes-per-s", str(args.link_bytes_per_s),
            ]
            if args.expect_build_id:
                cmd += ["--expect-build-id", args.expect_build_id]
            workers.append((i, out_dir, subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)))
        results = []
        for i, out_dir, proc in workers:
            _, err = proc.communicate(timeout=args.measure_s + args.warmup_s + 120)
            path = os.path.join(out_dir, f"{scenario_name}-steady.json")
            if not os.path.exists(path):
                raise SystemExit(f"engine_bench: worker {i} failed: {err}")
            with open(path, encoding="utf-8") as fh:
                results.append(json.load(fh))
        total_thr = sum(r["metrics"]["throughput_bytes_per_s"]["value"] for r in results)
        # Derive combined latency and validity.
        all_valid = all(r["valid"] for r in results)
        invalid = []
        for r in results:
            for x in r.get("invalid", []):
                add_invalid(invalid, x)
        metrics = {
            "throughput_bytes_per_s": metric(total_thr, "B/s", "higher", len(results), 0.0),
            "cpu_s_per_gb_host": metric(0.0, "s/GB", "lower", len(results), 0.0),
            "cpu_s_per_gb_engine": metric(
                statistics.fmean([r["metrics"]["cpu_s_per_gb_engine"]["value"] for r in results]) if results else 0.0,
                "s/GB", "lower", len(results), 0.0),
            "minflt_per_row": metric(
                statistics.fmean([r["metrics"]["minflt_per_row"]["value"] for r in results]) if results else 0.0,
                "faults/row", "lower", len(results), 0.0),
            "job_ms_p50": metric(
                max((r["metrics"]["job_ms_p50"]["value"] for r in results), default=0.0),
                "ms", "lower", len(results), 0.0),
            "job_ms_p99": metric(
                max((r["metrics"]["job_ms_p99"]["value"] for r in results), default=0.0),
                "ms", "lower", len(results), 0.0),
        }
        rec = make_record(
            f"{scenario_name}-steady", args.gate, args.path, legacy_build_id(),
            args.artifact_sha256 or "", env_id, args.warmup_s, args.measure_s,
            all_valid and not invalid, invalid, metrics,
            build_asserts(scenario_name, True, metrics),
        )
        return [rec]
    finally:
        stop_proc(peer_proc)
        shutil.rmtree(tmpdir, ignore_errors=True)


def run_worker(args, scenario_name: str, spec: dict, binary_paths: dict, env_id: str) -> list[dict]:
    """Worker mode for multi-proc: no selfcheck/catalog? Uses shared peer."""
    # Reuse run_single_scenario but point benchpeer at --peer-addr by a tiny shim.
    # For simplicity workers launch against the existing peer by creating a fake
    # peer process wrapper not needed: we temporarily monkeypatch nothing; instead
    # call a lean path below.
    row_bytes = int(args.row_bytes or spec["row_bytes"])
    rows = int(args.rows or spec["rows"])
    jobs = 1
    op = spec["op"]
    build_id = legacy_build_id()
    artifact_sha = args.artifact_sha256 or sha256_of_file(native.__file__)
    peer_url = f"http://{args.peer_addr}"
    catalog = Catalog()
    engine = None
    try:
        bodies = http_get_json(peer_url + "/_peer/bodies")
        expected_xxh3 = bodies["xxh3"]
        base_snap0 = hoststat_snapshot(binary_paths["hoststat"], os.getpid())
        load_baseline = base_snap0.get("load1", 0.0)
        who_baseline = subprocess_who_count()
        engine = BenchEngine(row_bytes, rows * jobs, args.seed, args, peer_url, catalog)
        repeat_results = []
        latency_samples = []
        invalid: list[str] = []
        if build_id and args.expect_build_id and build_id != args.expect_build_id:
            add_invalid(invalid, "build_id_mismatch")
        for _ in range(max(1, args.repeat)):
            warm_until = time.perf_counter() + max(0.0, args.warmup_s)
            while time.perf_counter() < warm_until:
                engine.run_batch(op, jobs, rows, deadline_s=args.deadline_s, timeout_s=args.timeout_s)
            host_b = hoststat_snapshot(binary_paths["hoststat"], os.getpid())
            t0 = time.perf_counter()
            until = t0 + args.measure_s
            total_bytes = 0.0
            total_rows = 0
            total_failed = 0
            lats = []
            while time.perf_counter() < until:
                res = engine.run_batch(op, jobs, rows, deadline_s=args.deadline_s, timeout_s=args.timeout_s)
                total_bytes += res["bytes"]
                total_rows += res["ok_rows"]
                total_failed += res["failed_rows"]
                lats.extend(res["latencies_ms"])
            wall = max(time.perf_counter() - t0, 1e-9)
            if total_failed > 0:
                add_invalid(invalid, "engine_failures")
            if op == "get":
                _, mismatches = engine.spot_check(expected_xxh3)
                if mismatches > 0:
                    add_invalid(invalid, "xxh3_spot_check")
            host_a = hoststat_snapshot(binary_paths["hoststat"], os.getpid())
            proc_cpu = max(0.0, (host_a.get("proc_cpu_s") or 0.0) - (host_b.get("proc_cpu_s") or 0.0))
            minflt = max(0, (host_a.get("proc_minflt") or 0) - (host_b.get("proc_minflt") or 0))
            gb = total_bytes / 1e9
            repeat_results.append({
                "throughput": total_bytes / wall,
                "cpu_host": 0.0,
                "cpu_engine": proc_cpu / gb if gb > 0 else 0.0,
                "minflt_per_row": minflt / max(1, total_rows),
            })
            latency_samples.extend(lats)
        metrics = aggregate_metrics(repeat_results, latency_samples)
        rec = make_record(
            f"{scenario_name}-steady", args.gate, args.path, build_id, artifact_sha, env_id,
            args.warmup_s, args.measure_s, len(invalid) == 0, invalid, metrics,
            build_asserts(scenario_name, True, metrics),
        )
        return [rec]
    finally:
        if engine is not None:
            engine.close()
        catalog.stop()


def write_records(records: list[dict], out_dir: str | None, out_file: str | None) -> list[str]:
    paths = []
    if out_file and len(records) == 1:
        Path(out_file).parent.mkdir(parents=True, exist_ok=True)
        with open(out_file, "w", encoding="utf-8") as fh:
            json.dump(records[0], fh, ensure_ascii=False)
            fh.write("\n")
        paths.append(out_file)
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
        for rec in records:
            p = os.path.join(out_dir, f"{rec['scenario']}.json")
            with open(p, "w", encoding="utf-8") as fh:
                json.dump(rec, fh, ensure_ascii=False)
                fh.write("\n")
            paths.append(p)
    if not paths:
        for rec in records:
            print(json.dumps(rec, ensure_ascii=False))
    return paths


def parse_args(argv=None):
    ap = argparse.ArgumentParser(description="kvs3 engine benchmark driver (EN-06)")
    ap.add_argument("--scenario", default="get-512x20m-1job")
    ap.add_argument("--gate", default=GATE_DEFAULT)
    ap.add_argument("--path", default="loopback", choices=["loopback", "100gbe", "roce"])
    ap.add_argument("--row-bytes", type=int, default=0)
    ap.add_argument("--rows", type=int, default=0)
    ap.add_argument("--jobs", type=int, default=0)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--warmup-s", type=float, default=10.0)
    ap.add_argument("--measure-s", type=float, default=30.0)
    ap.add_argument("--idle-seconds", type=float, default=10.0)
    ap.add_argument("--repeat", type=int, default=1)
    ap.add_argument("--no-first", action="store_true")
    ap.add_argument("--skip-selfcheck", action="store_true")
    ap.add_argument("--selfcheck-seconds", type=float, default=5.0)
    ap.add_argument("--selfcheck-connections", type=int, default=64)
    ap.add_argument("--peer-selfcheck-throughput", type=float, default=0.0,
                    help="externally measured peer-host loopback nullrecv throughput (B/s)")
    ap.add_argument("--link-bytes-per-s", type=float, default=11.5e9)
    ap.add_argument("--io-threads", type=int, default=0)
    ap.add_argument("--connections", type=int, default=64)
    ap.add_argument("--max-inflight-reads", type=int, default=32)
    ap.add_argument("--deadline-s", type=float, default=60.0)
    ap.add_argument("--timeout-s", type=float, default=300.0)
    ap.add_argument("--ready-timeout-s", type=float, default=30.0)
    ap.add_argument("--blackhole-requests", type=int, default=8)
    ap.add_argument("--peer-workers", type=int, default=0)
    ap.add_argument("--expect-build-id", default="")
    ap.add_argument("--artifact-sha256", default="")
    ap.add_argument("--benchpeer-bin", default="")
    ap.add_argument("--nullrecv-bin", default="")
    ap.add_argument("--hoststat-bin", default="")
    ap.add_argument("--env-dir", default=str(repo_root() / "proof" / "env"))
    ap.add_argument("--out-dir", default="")
    ap.add_argument("--out", default="")
    ap.add_argument("--quiet", action="store_true")
    ap.add_argument("--worker-mode", action="store_true")
    ap.add_argument("--peer-addr", default="")
    return ap.parse_args(argv)


def main(argv=None) -> int:
    args = parse_args(argv)
    if args.scenario not in SCENARIOS:
        raise SystemExit(f"engine_bench: unknown scenario {args.scenario}; choices: {', '.join(SCENARIOS)}")
    spec = dict(SCENARIOS[args.scenario])
    binaries = {
        "benchpeer": find_bin(args.benchpeer_bin, "KVS3_BENCHPEER", "benchpeer"),
        "nullrecv": find_bin(args.nullrecv_bin, "KVS3_NULLRECV", "nullrecv"),
        "hoststat": find_bin(args.hoststat_bin, "KVS3_HOSTSTAT", "hoststat"),
    }
    env_out = None
    if not args.worker_mode and args.env_dir:
        try:
            os.makedirs(args.env_dir, exist_ok=True)
        except Exception:
            pass
        env_out = hoststat_fingerprint(binaries["hoststat"], args.env_dir)
    else:
        env_out = hoststat_fingerprint(binaries["hoststat"], None)
    env_id = env_out.get("env", "")

    if args.worker_mode:
        records = run_worker(args, args.scenario, spec, binaries, env_id)
    elif spec.get("procs", 1) > 1:
        records = run_multi_proc(args, args.scenario, spec, binaries, env_id)
    else:
        records = run_single_scenario(args, args.scenario, spec, binaries, env_id)

    paths = write_records(records, args.out_dir or None, args.out or None)
    if paths and not args.quiet:
        for p in paths:
            print(f"wrote {p}", file=sys.stderr)
    # Exit non-zero if any assertion failed or a record is invalid.
    failed = False
    for rec in records:
        if not rec.get("valid", False):
            failed = True
        for a in rec.get("asserts", []):
            if not a.get("pass", False):
                failed = True
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())