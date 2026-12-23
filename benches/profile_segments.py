#!/usr/bin/env python3
"""Reproducible profile segments for FFI presence, tier lookup and loopback I/O.

Measures:
  * direct packed FFI batch (2048 keys), legacy single-key loop and the
    packed single-key wrapper used by the pre-fix lookup path;
  * RustFSKVTier.lookup for N=2048 present/absent keys against a
    CountingEngine and a simulated pre-fix lookup for before/after FFI counts;
  * loopback GET/PUT for 1 MiB and 4 MiB rows using the real _native engine and
    a release mocks3 server.

Usage:
    PYTHONPATH=python:tests:tests/mock_vllm python3 benches/profile_segments.py \
        [--mocks3-bin target/release/mocks3] [--out benches/results/profile.json]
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
from types import SimpleNamespace
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
for p in [ROOT / "python", ROOT / "tests", ROOT / "tests" / "mock_vllm", ROOT / "benches"]:
    if str(p) not in sys.path:
        sys.path.insert(0, str(p))

from conftest import (FakeEngine, ROW_BYTES, make_cfg, make_job, make_key, make_req_ctx,
                      make_spec, make_view, tier_cfg_dict, unpack_keys)  # noqa: E402
from kvs3 import _native, packed  # noqa: E402
from kvs3.config import TierConfig  # noqa: E402
from kvs3.namespace import Namespace  # noqa: E402
from kvs3.policies import ReadPolicy  # noqa: E402
from kvs3.request_state import ReqState  # noqa: E402
import kvs3.vllm_tier as vllm_tier_mod  # noqa: E402
from support import harness  # noqa: E402
from support.harness import write_creds  # noqa: E402


def _time_us(fn, repeats=5):
    best = float("inf")
    for _ in range(repeats):
        t0 = time.perf_counter()
        fn()
        best = min(best, time.perf_counter() - t0)
    return best * 1e6


def native_presence_lookup_bench(n=2048):
    """Real _native presence lookup: old per-key packed wrapper vs batch+dict."""
    tmp = tempfile.mkdtemp(prefix="kvs3-prof-")
    creds = write_creds(os.path.join(tmp, "creds.json"))
    cfg = TierConfig.parse(tier_cfg_dict(creds))
    cfg.row_bytes = 64
    cfg.tokens_per_chunk = 4
    spec = make_spec(block_size_bytes=64, tokens_per_chunk=4, instance_id="inst-prof")
    ns = Namespace.build(spec, cfg)
    eng = _native.Engine(cfg.to_json(), ns.to_json(), 64)
    keys = [bytes([(i >> 8) & 0xFF, i & 0xFF]) * 16 + (i % 4).to_bytes(4, "big")
            for i in range(n)]

    def old_path():
        return [packed.present_flags(eng, [k])[0] for k in keys]

    def new_path():
        flags = packed.present_flags(eng, keys)
        present = dict(zip(keys, flags))
        return [present.get(k, False) for k in keys]

    old_us = _time_us(old_path, repeats=3)
    new_us = _time_us(new_path, repeats=3)
    eng.close()
    return {
        "n": n,
        "old_per_key_wrapper_us": old_us,
        "new_batch_dict_us": new_us,
        "speedup": old_us / new_us if new_us else None,
        "note": "real _native engine; batch present_flags called once, then dict lookups",
    }


def ffi_microbench(n=2048):
    tmp = tempfile.mkdtemp(prefix="kvs3-prof-")
    creds = write_creds(os.path.join(tmp, "creds.json"))
    cfg = TierConfig.parse(tier_cfg_dict(creds))
    cfg.row_bytes = 64
    cfg.tokens_per_chunk = 4
    spec = make_spec(block_size_bytes=64, tokens_per_chunk=4, instance_id="inst-prof")
    ns = Namespace.build(spec, cfg)
    eng = _native.Engine(cfg.to_json(), ns.to_json(), 64)
    keys = [make_key(1 + (i % 255)) for i in range(n)]
    blob, offsets = packed.encode_keys(keys)

    # Direct packed FFI call (one Python->Rust call for all n keys).
    direct = _time_us(lambda: eng.present_flags_packed(blob, offsets))
    # Packed single-key wrapper: what the old lookup did per key.
    packed_single = _time_us(
        lambda: [packed.present_flags(eng, [k]) for k in keys], repeats=2
    )

    class LegacyEngine:
        def maybe_present(self, key):
            return False

    legacy = LegacyEngine()
    legacy_loop = _time_us(
        lambda: [packed.present_flags(legacy, [k]) for k in keys], repeats=2
    )
    eng.close()
    return {
        "n": n,
        "ffi_packed_batch_us": direct,
        "ffi_packed_single_wrapper_2048_us": packed_single,
        "legacy_single_key_2048_us": legacy_loop,
        "note": "direct packed call avoids per-key encode_keys/FFI wrapper overhead",
    }


class CountingEngine(FakeEngine):
    """Fake engine that counts every presence/policy FFI entry point."""

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.calls = {}

    def _bump(self, name):
        self.calls[name] = self.calls.get(name, 0) + 1

    def present_flags_packed(self, blob, offsets):
        self._bump("present_flags_packed")
        keys = unpack_keys(blob, offsets)
        return bytes(1 if k in self.present else 0 for k in keys)

    def maybe_present_for_write_packed(self, blob, offsets):
        self._bump("maybe_present_for_write_packed")
        keys = unpack_keys(blob, offsets)
        return bytes(1 if (k in self.present or k in self.pending) else 0 for k in keys)

    def is_absent_packed(self, blob, offsets):
        self._bump("is_absent_packed")
        keys = unpack_keys(blob, offsets)
        return bytes(1 if k in self.absent else 0 for k in keys)

    def contiguous_present_packed(self, blob, offsets, start):
        self._bump("contiguous_present_packed")
        keys = unpack_keys(blob, offsets)
        n = 0
        for k in keys[int(start):]:
            if self.contiguous_map.get(k, k in self.present):
                n += 1
            else:
                break
        return n

    def maybe_present(self, key):
        self._bump("maybe_present")
        return key in self.present

    def is_absent(self, key):
        self._bump("is_absent")
        return key in self.absent

    def lookup_probe(self, key):
        self._bump("lookup_probe")
        flags = 0
        if key in self.present:
            flags |= 1
        if key in self.absent:
            flags |= 2
        return flags

    def note_frontier_packed(self, blob, offsets, req_tag):
        self._bump("note_frontier_packed")
        keys = unpack_keys(blob, offsets)
        self.frontiers.append((list(keys), req_tag))

    def frontier_count(self, key):
        self._bump("frontier_count")
        return self.frontier_counts.get(key, 0)


def _make_counting_tier(creds_file):
    instances = []

    def factory(cfg_json, ns_json, row_bytes):
        e = CountingEngine(cfg_json, ns_json, row_bytes)
        instances.append(e)
        return e

    over = {
        "trust_client_hints": "all",
        "read_policy": {"mode": "throughput", "min_load_tokens": 1,
                        "ttft_budget_s": 100.0, "t_fixed_s": 0.0},
        "write_policy": {"min_store_prompt_tokens": 1, "frontier_window_tokens": 64},
    }
    full = tier_cfg_dict(creds_file, **over)
    kw = {k: v for k, v in full.items()
          if k not in ("type", "module_path", "locality", "access_mode",
                       "enable_kv_events", "backpressure")}
    spec = make_spec(block_size_bytes=ROW_BYTES, tokens_per_chunk=4, instance_id="inst-prof")
    view = make_view(4, ROW_BYTES)
    bp = SimpleNamespace(high_water_s=0.05, low_water_s=0.025, failure_threshold=3)
    with mock.patch.object(vllm_tier_mod._native, "Engine", factory):
        tier = vllm_tier_mod.RustFSKVTier(
            spec, "RustFSKVTier", primary_kv_view=view, backpressure_detector=bp,
            access_mode="readwrite", locality="REMOTE", enable_kv_events=False, **kw)
    return tier, instances[0]


def _old_lookup(tier, engine, st, ctx, key):
    """Simulation of the pre-fix lookup body for before/after comparison."""
    pos = ctx.get_offload_key_position(key) or 0
    d = st.decided.get(key)
    if d and packed.is_absent(engine, [key])[0]:
        d = None
    if d is None:
        if st.cut_pos is not None and pos >= st.cut_pos:
            d = False
        else:
            if not packed.present_flags(engine, [key])[0]:
                d = False
            else:
                d = tier._read.admit(st, ctx, key)
        st.decided[key] = d
        if not d:
            st.cut_pos = pos if st.cut_pos is None else min(st.cut_pos, pos)
            if st.frontier_key is None:
                st.frontier_key = key
                packed.note_frontier(engine, [key], st.req_id)
            st.frontier_admitted = engine.frontier_count(st.frontier_key) >= 2
    return d


def lookup_bench(n=2048):
    tmp = tempfile.mkdtemp(prefix="kvs3-prof-")
    creds = write_creds(os.path.join(tmp, "creds.json"))
    keys = [make_key(1 + (i % 255), group=i % 3) for i in range(n)]
    # Distinct keys are required for decided/cut_pos/cache semantics.
    keys = [bytes([(i >> 8) & 0xFF, i & 0xFF]) * 16 + (i % 4).to_bytes(4, "big")
            for i in range(n)]
    pos = {k: (i + 1) * 4 for i, k in enumerate(keys)}

    def run_one(present: bool):
        tier, eng = _make_counting_tier(creds)
        ctx = make_req_ctx("r-new", positions=pos)
        tier.on_new_request(ctx)
        eng.present = set(keys) if present else set()
        eng.contiguous_map = {k: True for k in keys} if present else {}
        eng.b_share = 1e12
        eng.inflight_read = 0
        eng.calls = {}
        t0 = time.perf_counter()
        hits = sum(1 for k in keys if tier.lookup(k, ctx).value == "HIT")
        new_s = time.perf_counter() - t0
        new_calls = dict(eng.calls)

        # Simulated old lookup on the same counting engine shape.
        eng2 = CountingEngine()
        eng2.present = set(keys) if present else set()
        eng2.contiguous_map = {k: True for k in keys} if present else {}
        eng2.b_share = 1e12
        eng2.inflight_read = 0
        st_old = ReqState("r-old")
        ctx_old = make_req_ctx("r-old", positions=pos)
        # Bind a ReadPolicy to the counting engine for admit(), and point the
        # tier's read policy at it via a temporary attribute swap.
        old_rp = ReadPolicy(tier._cfg, eng2)
        tier._read = old_rp
        eng2.calls = {}
        t0 = time.perf_counter()
        old_hits = sum(1 for k in keys if _old_lookup(tier, eng2, st_old, ctx_old, k))
        old_s = time.perf_counter() - t0
        old_calls = dict(eng2.calls)
        return {
            "present": present,
            "n": n,
            "new_lookup_ms": new_s * 1000.0,
            "new_lookup_us_per_key": new_s * 1e6 / n,
            "new_hits": hits,
            "new_ffi_calls": new_calls,
            "new_ffi_total": sum(new_calls.values()),
            "simulated_old_lookup_ms": old_s * 1000.0,
            "simulated_old_us_per_key": old_s * 1e6 / n,
            "simulated_old_hits": old_hits,
            "simulated_old_ffi_calls": old_calls,
            "simulated_old_ffi_total": sum(old_calls.values()),
        }

    return {"present": run_one(True), "absent": run_one(False),
            "note": "tier uses CountingEngine(FakeEngine); real _native used in FFI microbench"}


def loopback_bench(rows, objects=16, rounds=2, batch=8):
    import loopback_bench as lb
    out = []
    for row in rows:
        b = lb.BenchEngine(row, objects, batch)
        keys = [lb.make_key(1 + i) for i in range(objects)]
        b.fill_slots()
        minflt0 = resource.getrusage(resource.RUSAGE_SELF).ru_minflt
        put_times, get_times = [], []
        put_fail = get_fail = 0
        for _ in range(rounds):
            t, f = b.put_all(keys)
            put_times.append(t)
            put_fail += f
            for s in range(objects):
                start = s * row
                b.buf[start:start + row] = bytes(row)
            t, f = b.get_all(keys)
            get_times.append(t)
            get_fail += f
        minflt = resource.getrusage(resource.RUSAGE_SELF).ru_minflt - minflt0
        total = row * objects
        put_best = min(put_times)
        get_best = min(get_times)
        stats = b.eng.stats()
        b.close()
        out.append({
            "row_bytes": row,
            "objects": objects,
            "rounds": rounds,
            "batch": batch,
            "put_ms_per_object": put_best / objects * 1000.0,
            "get_ms_per_object": get_best / objects * 1000.0,
            "put_gib_s": total / put_best / (1 << 30),
            "get_gib_s": total / get_best / (1 << 30),
            "put_failures": put_fail,
            "get_failures": get_fail,
            "minor_page_faults": minflt,
            "zero_copy_objects": stats.get("zero_copy_objects"),
            "zero_copy_bytes": stats.get("zero_copy_bytes"),
            "mocks3_bin": str(harness.MOCKS3),
        })
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--mocks3-bin", default=os.environ.get("KVS3_MOCKS3", ""))
    ap.add_argument("--out", default="")
    ap.add_argument("--rows", default="1048576,4194304")
    ap.add_argument("--objects", type=int, default=16)
    ap.add_argument("--rounds", type=int, default=2)
    ap.add_argument("--n", type=int, default=2048)
    ap.add_argument("--skip-loopback", action="store_true")
    args = ap.parse_args()
    if args.mocks3_bin:
        harness.MOCKS3 = Path(args.mocks3_bin)
    elif (ROOT / "target" / "release" / "mocks3").exists():
        harness.MOCKS3 = ROOT / "target" / "release" / "mocks3"

    report = {
        "build_id": _native.__build_id__(),
        "ffi_microbench": ffi_microbench(args.n),
        "native_presence_lookup": native_presence_lookup_bench(args.n),
        "tier_lookup": lookup_bench(args.n),
        "mocks3_bin": str(harness.MOCKS3),
    }
    if not args.skip_loopback:
        rows = [int(x) for x in args.rows.split(",") if x]
        report["loopback"] = loopback_bench(rows, objects=args.objects, rounds=args.rounds)
    out = args.out or str(ROOT / "benches" / "results" / f"profile-{int(time.time())}.json")
    os.makedirs(os.path.dirname(out), exist_ok=True)
    with open(out, "w") as fh:
        json.dump(report, fh, indent=2, sort_keys=True)
    print(json.dumps(report, indent=2, sort_keys=True))
    print(f"report: {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
