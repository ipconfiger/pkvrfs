#!/usr/bin/env python3
"""Local loopback zero-copy benchmark for the kvs3 engine.

Measures PUT/GET throughput over a local mocks3 loopback endpoint (never an
SSH relay), using the real _native engine, real SlotRegion memory and the
zero-copy GET path (direct-to-slot + streaming xxh3). Writes a JSON report to
benches/results/ and prints a summary.

Usage:
    PYTHONPATH=python:tests python3 benches/loopback_bench.py \
        [--row-bytes 1048576] [--objects 64] [--rounds 3] [--batch 8]
"""
from __future__ import annotations

import argparse
import ctypes
import json
import os
import resource
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
for p in [ROOT / "python", ROOT / "tests", ROOT / "tests" / "mock_vllm"]:
    if str(p) not in sys.path:
        sys.path.insert(0, str(p))

from conftest import make_key, make_spec, tier_cfg_dict  # noqa: E402
from engine.fake_kvcat import FakeKvcat  # noqa: E402
from kvs3 import _native  # noqa: E402
from kvs3.config import TierConfig  # noqa: E402
from kvs3.namespace import Namespace, key_to_kid  # noqa: E402
from support.harness import MockS3, write_creds  # noqa: E402


class BenchEngine:
    def __init__(self, row_bytes: int, objects: int, batch: int):
        self.row_bytes = row_bytes
        self.objects = objects
        self.batch = batch
        self.s3 = MockS3()
        self.fake = FakeKvcat()
        self.tmp = tempfile.mkdtemp(prefix="kvs3-bench-")
        self.creds = write_creds(os.path.join(self.tmp, "creds.json"))
        cfg_dict = tier_cfg_dict(
            self.creds,
            endpoints=[self.s3.url],
            bucket="kv-bench",
            catalog_url=self.fake.url,
            startup_probe="warn",
            write_policy={"max_pending_bytes": 0, "min_store_prompt_tokens": 1,
                          "frontier_window_tokens": 1},
            read_policy={"min_load_tokens": 1},
            io={"threads": 6, "connections": 64, "max_inflight_reads": 32,
                "max_inflight_puts": 8, "get_timeout_ms": 10000,
                "put_timeout_ms": 30000, "link_bytes_per_s": 50_000_000_000},
        )
        cfg = TierConfig.parse(cfg_dict)
        cfg.row_bytes = row_bytes
        cfg.tokens_per_chunk = 4
        cfg.tp_size = 1
        cfg.instance_id = "inst-bench"
        spec = make_spec(block_size_bytes=row_bytes, tokens_per_chunk=4, instance_id="inst-bench")
        self.ns = Namespace.build(spec, cfg)
        self.buf = bytearray(objects * row_bytes)
        self.eng = _native.Engine(cfg.to_json(), self.ns.to_json(), row_bytes)
        self.eng.start(ctypes.addressof(ctypes.c_char.from_buffer(self.buf)), objects)
        deadline = time.time() + 10
        while time.time() < deadline and not self.eng.read_ready():
            time.sleep(0.02)
        assert self.eng.read_ready(), f"engine not ready: {self.eng.stats()}"
        self._jid = 1

    def next_id(self) -> int:
        j = self._jid
        self._jid += 1
        return j

    def fill_slots(self) -> None:
        # Distinct pattern per slot so GET verification catches slot mixups.
        for s in range(self.objects):
            pat = bytes([(s * 37 + 11) & 0xFF])
            start = s * self.row_bytes
            self.buf[start:start + self.row_bytes] = pat * self.row_bytes

    def expected_slot(self, s: int) -> bytes:
        pat = ((s * 37 + 11) & 0xFF)
        return bytes([pat]) * self.row_bytes

    def wait(self, ids: set[int], timeout: float = 60.0):
        done = {}
        deadline = time.time() + timeout
        while time.time() < deadline and len(done) < len(ids):
            for c in self.eng.poll():
                if c.job_id in ids and c.job_id not in done:
                    done[c.job_id] = c
            if len(done) < len(ids):
                time.sleep(0.0002)
        missing = ids - set(done)
        if missing:
            raise TimeoutError(f"jobs not completed: {sorted(missing)}")
        return done

    def put_all(self, keys):
        t0 = time.perf_counter()
        inflight = {}
        idx = 0
        failures = 0
        while idx < len(keys) or inflight:
            while idx < len(keys) and len(inflight) < self.batch:
                key = keys[idx]
                slot = idx % self.objects
                jid = self.next_id()
                meta = json.dumps([{"key": key_to_kid(key), "pos": 4, "parent": "-", "class": "auto"}])
                self.eng.submit_put(jid, [slot], [key], meta)
                inflight[jid] = idx
                idx += 1
            if inflight:
                done = self.wait(set(inflight), timeout=120.0)
                for jid, c in done.items():
                    inflight.pop(jid, None)
                    if not c.ok[0]:
                        failures += 1
        return time.perf_counter() - t0, failures

    def get_all(self, keys):
        t0 = time.perf_counter()
        inflight = {}
        idx = 0
        failures = 0
        ok_slots = []
        while idx < len(keys) or inflight:
            while idx < len(keys) and len(inflight) < self.batch:
                key = keys[idx]
                slot = idx % self.objects
                jid = self.next_id()
                self.eng.submit_get(jid, [slot], [key], [4], [b""], self.row_bytes, 30.0)
                inflight[jid] = (idx, slot)
                idx += 1
            if inflight:
                done = self.wait(set(inflight), timeout=120.0)
                for jid, c in done.items():
                    _, slot = inflight.pop(jid)
                    if not c.ok[0]:
                        failures += 1
                    else:
                        ok_slots.append(slot)
        elapsed = time.perf_counter() - t0
        # Verify slot contents outside the timed region: Python-level row
        # allocation/compare inside the timer used to add 0.15ms/1MiB and
        # 0.64ms/4MiB (and dominated 20MiB timings).
        for slot in ok_slots:
            start = slot * self.row_bytes
            if self.buf[start:start + self.row_bytes] != self.expected_slot(slot):
                raise AssertionError(f"slot {slot} content mismatch after GET")
        return elapsed, failures

    def close(self):
        self.eng.close()
        self.fake.stop()
        self.s3.stop()


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--row-bytes", type=int, default=1 << 20)
    ap.add_argument("--objects", type=int, default=64)
    ap.add_argument("--rounds", type=int, default=3)
    ap.add_argument("--batch", type=int, default=8)
    ap.add_argument("--out", default="")
    ap.add_argument("--mocks3-bin", default="",
                    help="path to a mocks3 binary (e.g. target/release/mocks3); "
                         "also settable via KVS3_MOCKS3")
    args = ap.parse_args()
    if args.mocks3_bin:
        import support.harness as harness
        harness.MOCKS3 = Path(args.mocks3_bin)

    row = args.row_bytes
    objects = args.objects
    b = BenchEngine(row, objects, args.batch)
    keys = [make_key(1 + i) for i in range(objects)]
    b.fill_slots()

    minflt0 = resource.getrusage(resource.RUSAGE_SELF).ru_minflt
    put_times = []
    get_times = []
    put_fail = 0
    get_fail = 0
    for _ in range(args.rounds):
        t, f = b.put_all(keys)
        put_times.append(t)
        put_fail += f
        # Change destination slots to zero before each GET round so direct
        # writes are observable.
        for s in range(objects):
            start = s * row
            b.buf[start:start + row] = bytes(row)
        t, f = b.get_all(keys)
        get_times.append(t)
        get_fail += f
    minflt = resource.getrusage(resource.RUSAGE_SELF).ru_minflt - minflt0
    stats = b.eng.stats()
    total_bytes = row * objects
    put_best = min(put_times)
    get_best = min(get_times)
    report = {
        "row_bytes": row,
        "objects": objects,
        "rounds": args.rounds,
        "batch": args.batch,
        "put_best_s": put_best,
        "get_best_s": get_best,
        "put_gib_s": total_bytes / put_best / (1 << 30),
        "get_gib_s": total_bytes / get_best / (1 << 30),
        "get_ms_per_object": get_best / objects * 1000.0,
        "put_ms_per_object": put_best / objects * 1000.0,
        "put_failures": put_fail,
        "get_failures": get_fail,
        "minor_page_faults": minflt,
        "stats": stats,
        "build_id": _native.__build_id__(),
        "note": "local loopback (mocks3 127.0.0.1); SSH relay is not a throughput benchmark",
    }
    out = args.out or str(ROOT / "benches" / "results" / f"loopback-{int(time.time())}.json")
    os.makedirs(os.path.dirname(out), exist_ok=True)
    with open(out, "w") as fh:
        json.dump(report, fh, indent=2, sort_keys=True)
    b.close()
    print(json.dumps(report, indent=2, sort_keys=True))
    print(f"report: {out}")
    return 0 if put_fail == 0 and get_fail == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
