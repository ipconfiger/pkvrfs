"""R5.1 Python tier work-item tests: DP-09/DP-10/EN-14/DP-16/DP-17/CS/SE/EN-27."""
from __future__ import annotations

import builtins
import json
import os
import struct
import threading
import time

import pytest

from conftest import (
    FakeEngine,
    FakeRunEngine,
    build_tier,
    make_cfg,
    make_job,
    make_key,
    make_req_ctx,
    make_spec,
    tier_cfg_dict,
)
from kvs3 import compat, hints, metrics as km
from kvs3.config import ConfigError, TierConfig
from kvs3.policies import EtaBias, ReadPolicy, WritePolicy
from kvs3.request_state import PrefixChain, ReadPlan, ReqState
from kvs3.vllm_tier import RustFSKVTier, _Job
from vllm.v1.kv_offload.base import LookupResult


class Clock:
    def __init__(self, t: float = 0.0):
        self.t = t
    def __call__(self):
        return self.t
    def advance(self, dt: float):
        self.t += dt


def v2_overrides(**extra):
    over = {
        "features": {"read_exec": "v2", "read_stop": True, "admission_bw": "v2"},
        "read_policy": {
            "mode": "ttft", "gamma": 0.9, "min_load_tokens": 4,
            "prefill_cost": {"a_s_per_tok": 0.2, "b_s_per_tok2": 0.0},
            "t_fixed_s": 0.05,
        },
    }
    over.update(extra)
    return over


def _make_v2_tier(monkeypatch, creds_file, clock=None, **cfg_over):
    cfg_over = dict(cfg_over)
    feats = {"read_exec": "v2", "read_stop": True, "admission_bw": "v2"}
    feats.update(cfg_over.pop("features", {}))
    rp = {
        "mode": "ttft", "gamma": 0.9, "min_load_tokens": 4,
        "prefill_cost": {"a_s_per_tok": 0.2, "b_s_per_tok2": 0.0},
        "t_fixed_s": 0.05,
    }
    rp.update(cfg_over.pop("read_policy", {}))
    cfg_over["features"] = feats
    cfg_over["read_policy"] = rp
    cfg_over.setdefault("trust_client_hints", "all")
    tier, eng, _ = build_tier(monkeypatch, creds_file, cfg_overrides=cfg_over)
    assert tier._admission_v2 is True
    if clock is not None:
        tier._clock = clock
        tier._read._clock = clock
    return tier, eng


def test_dp09_flags_and_metrics(monkeypatch, creds_file):
    tier, eng = _make_v2_tier(monkeypatch, creds_file)
    k1 = make_key(1)
    # readable=0 -> MISS counted with ready denial label, no frontier
    ctx = make_req_ctx("f1", positions={k1: 4})
    tier.on_new_request(ctx)
    eng.probe_runs = 1
    eng.present = {k1}
    eng.contiguous_map = {k1: True}
    eng.b_share = 1e12
    eng.probe_flags = 0
    assert tier.lookup(k1, ctx) == LookupResult.MISS
    assert ("lookup_decisions_total", (("decision", "not_ready"),)) in tier._metrics.counters
    assert eng.admission_calls
    # draining bit4
    ctx2 = make_req_ctx("f2", positions={k1: 4})
    tier.on_new_request(ctx2)
    eng.probe_flags = 1 | 16
    assert tier.lookup(k1, ctx2) == LookupResult.MISS
    assert ("lookup_decisions_total", (("decision", "draining"),)) in tier._metrics.counters
    # explore bit3 on admit
    ctx3 = make_req_ctx("f3", positions={k1: 4})
    tier.on_new_request(ctx3)
    eng.probe_flags = 1 | 8
    assert tier.lookup(k1, ctx3) == LookupResult.HIT
    assert ("read_admission_total", (
        ("decision", "admit"), ("reason", "explore"))) in tier._metrics.counters
    # offer expired bit2 on deny -> eta_degraded
    ctx4 = make_req_ctx("f4", positions={k1: 4})
    tier.on_new_request(ctx4)
    eng.probe_flags = 1 | 4
    eng.b_share = 1.0
    assert tier.lookup(k1, ctx4) == LookupResult.MISS
    assert ("read_admission_total", (
        ("decision", "deny"), ("reason", "eta_degraded"))) in tier._metrics.counters


def test_dp09_deny_cache_250ms_invalidation(monkeypatch, creds_file):
    clock = Clock(10.0)
    tier, eng = _make_v2_tier(monkeypatch, creds_file, clock=clock)
    k1 = make_key(1)
    ctx = make_req_ctx("d1", positions={k1: 4})
    tier.on_new_request(ctx)
    eng.present = {k1}
    eng.contiguous_map = {k1: True}
    eng.probe_runs = 1
    eng.b_share = 1.0
    assert tier.lookup(k1, ctx) == LookupResult.MISS
    calls = len(eng.admission_calls)
    # Raise bandwidth; at 249 ms still cached MISS with no FFI call.
    eng.b_share = 1e12
    clock.advance(0.249)
    tier.on_schedule_end()
    assert tier.lookup(k1, ctx) == LookupResult.MISS
    assert len(eng.admission_calls) == calls
    # At 251 ms re-evaluated -> HIT.
    clock.advance(0.002)
    tier.on_schedule_end()
    assert tier.lookup(k1, ctx) == LookupResult.HIT
    assert len(eng.admission_calls) == calls + 1


def test_dp09_max_load_tokens_and_ffi_count(monkeypatch, creds_file):
    tier, eng = _make_v2_tier(monkeypatch, creds_file)
    k1, k2, k3 = make_key(1), make_key(2), make_key(3)
    ctx = make_req_ctx(
        "m1", positions={k1: 4, k2: 8, k3: 12},
        kv_transfer_params={"max_load_tokens": 8},
    )
    tier.on_new_request(ctx)
    st = tier._req["m1"]
    assert st.max_load_rows == 2
    eng.present = {k1, k2, k3}
    eng.contiguous_map = {k1: True, k2: True, k3: True}
    eng.b_share = 1e12
    eng.probe_runs = 3
    # First lookup plans at most max_load_rows=2 rows; one admission probe per step.
    assert tier.lookup(k1, ctx) == LookupResult.HIT
    assert tier.lookup(k2, ctx) == LookupResult.HIT
    assert len(eng.admission_calls) == 1
    assert st.plan.admit_hi <= 2

    # max_load_tokens=0 disables loading.
    c0 = make_req_ctx("m0", positions={k1: 4}, kv_transfer_params={"max_load_tokens": 0})
    tier.on_new_request(c0)
    assert tier._req["m0"].load_enabled is False


def test_dp09_bias_and_sample_rules():
    b = EtaBias()
    t = 0.0
    for _ in range(100):
        b.observe(t, 1.05)
    assert b.value(t) == pytest.approx(1.05, abs=1e-3)
    v = b.value(t)
    assert b.value(t + 20.0) == pytest.approx(1.0 + (v - 1.0) * 0.5)
    # Out-of-range sample ratios are clipped to [0.8, 2.0].
    b2 = EtaBias()
    for _ in range(100):
        b2.observe(0.0, 10.0)
    assert b2.value(0.0) == pytest.approx(2.0, abs=1e-3)
    for _ in range(100):
        b2.observe(0.0, 0.01)
    assert b2.value(0.0) == pytest.approx(0.8, abs=1e-3)


def test_dp10_bounded_wait_timeout_and_unknown_eta(monkeypatch, creds_file):
    clock = Clock(0.0)
    tier, eng = _make_v2_tier(monkeypatch, creds_file, clock=clock)
    k1 = make_key(1)
    ctx = make_req_ctx("w1", positions={k1: 4})
    tier.on_new_request(ctx)
    st = tier._req["w1"]
    eng.present = set()
    eng.contiguous_map = {}
    eng.probe_runs = 0
    eng.probe_flags = 1 | 2
    eng.b_share = 1e12
    eng.tentative_rows = 1
    eng.tentative_eta_ms = 100
    # First lookup RETRY, only retry index is tentative key.
    assert tier.lookup(k1, ctx) == LookupResult.RETRY
    assert st.plan.retry == 0
    assert tier.lookup(k1, ctx) == LookupResult.RETRY
    # Advance steps until wait budget expires (~0.1-0.2 s).
    results = []
    for _ in range(10):
        clock.advance(0.05)
        tier.on_schedule_end()
        results.append(tier.lookup(k1, ctx))
    assert results[-1] == LookupResult.MISS
    assert st.plan.wait_over is True
    assert st.plan.wait_used <= 0.2 + 0.06
    assert ("tentative_total", (("result", "timeout"),)) in tier._metrics.counters
    assert st.frontier_key == k1
    assert st.plan.cut == 1 << 30

    # Unknown ETA -> MISS with no waiting.
    ctx2 = make_req_ctx("w2", positions={k1: 4})
    tier.on_new_request(ctx2)
    st2 = tier._req["w2"]
    eng.probe_flags = 1 | 2
    eng.tentative_rows = 1
    eng.tentative_eta_ms = -1
    assert tier.lookup(k1, ctx2) == LookupResult.MISS
    assert st2.plan.wait_t0 == 0.0
    assert ("tentative_total", (("result", "unknown_eta"),)) in tier._metrics.counters

    # wait_cap = 0 -> never wait.
    tier._wait_cap = 0.0
    ctx3 = make_req_ctx("w3", positions={k1: 4})
    tier.on_new_request(ctx3)
    eng.tentative_eta_ms = 10
    assert tier.lookup(k1, ctx3) == LookupResult.MISS
    assert tier._req["w3"].plan.wait_t0 == 0.0


def test_en14_emitter_delta_and_samples():
    class Stats:
        def __init__(self):
            self.counters = {}
            self.gauges = {}
            self.hists = []
        def increase_counter(self, name, value, labelvalues=()):
            self.counters[(name, labelvalues)] = self.counters.get((name, labelvalues), 0) + value
        def set_gauge(self, name, value, labelvalues=()):
            self.gauges[(name, labelvalues)] = value
        def observe_histogram(self, name, value, labelvalues=()):
            self.hists.append((name, value, labelvalues))
        def is_empty(self):
            return not (self.counters or self.gauges or self.hists)

    class Eng:
        def __init__(self):
            self.vals = [1.0, 2.0, 0.0]
            self.samples = []
        def stats_frame(self):
            return struct.pack("<Q", 1) + struct.pack("<3d", *self.vals)
        def drain_samples(self):
            out, self.samples = self.samples, []
            return out

    eng = Eng()
    descs = [
        ("req_total", "counter", "", "requests"),
        ("gauge_a", "gauge", "", "gauge"),
        ("labeled", "counter", "reason=ok", "labeled"),
    ]
    m = km.Metrics()
    em = km.Emitter(eng, m, Stats, descs=descs)
    out = em.collect(100.0)
    assert out.counters[("vllm:kv_offload_rustfs_req_total", ())] == 1.0
    assert out.gauges[("vllm:kv_offload_rustfs_gauge_a", ())] == 2.0
    assert ("vllm:kv_offload_rustfs_labeled", ("ok",)) in out.counters
    # Same frame again: no new series reported (None when empty).
    out2 = em.collect(101.0)
    assert out2 is None
    # Counter increment and gauge change; rollback ignored.
    eng.vals = [3.0, 5.0, 2.0]
    out3 = em.collect(102.0)
    assert out3.counters[("vllm:kv_offload_rustfs_req_total", ())] == 2.0
    assert out3.gauges[("vllm:kv_offload_rustfs_gauge_a", ())] == 5.0
    eng.vals = [1.0, 5.0, 2.0]
    out4 = em.collect(103.0)
    assert out4 is None
    # Samples map to fixed series ids.
    eng.samples = [(0, struct.pack("<2f", 0.1, 0.2))]
    out5 = em.collect(104.0)
    assert out5.hists[0][0] == "vllm:kv_offload_rustfs_object_seconds"
    assert out5.hists[0][2] == ("get", "queue")
    # Metric buckets exist.
    defs = {d.name: d for d in km.build_metric_definitions()}
    assert defs["method_seconds"].buckets
    assert defs["load_pred_over_actual"].buckets


def test_en14_method_seconds_and_get_stats_throttle(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    k1 = make_key(1)
    ctx = make_req_ctx("t1", positions={k1: 4})
    # First on_schedule_end arms timing for the next step.
    tier.on_schedule_end()
    tier.on_new_request(ctx)
    tier.lookup(k1, ctx)
    tier.submit_load(make_job(1, [k1], ctx=ctx))
    tier.submit_store(make_job(2, [k1], ctx=ctx))
    tier.get_finished_jobs()
    tier.get_stats()
    tier.on_schedule_end()
    hist = tier._metrics.histograms
    for name in ("lookup", "submit_load", "submit_store",
                 "get_finished_jobs", "on_new_request", "get_stats"):
        assert ("method_seconds", (("method", name),)) in hist
    # get_stats is throttled to once per second.
    tier._next_emit = 0.0
    assert tier.get_stats() is not None
    assert tier.get_stats() is None
    tier._next_emit = 0.0
    assert tier.get_stats() is not None


def test_dp16_prefix_chain_and_run_ffi(monkeypatch, creds_file):
    keys = [make_key(i) for i in range(4)]
    chain = PrefixChain(4)
    assert chain.sync({}) is True
    positions = {k: (i + 1) * 4 for i, k in enumerate(keys)}
    assert chain.sync(positions) is True
    assert chain.keys == keys
    assert chain.index[keys[2]] == 2
    assert bytes(chain.blob) == b"".join(keys)
    # Boundary key ignored; multi-group returns False.
    c2 = PrefixChain(4)
    assert c2.sync({make_key(1): 4, make_key(2): 6}) is True
    assert c2.keys == [make_key(1)]
    g0, g1 = make_key(1, group=0), make_key(1, group=1)
    c3 = PrefixChain(4)
    assert c3.sync({g0: 4, g1: 4}) is False
    # Hash recompute at same pos truncates and rebuilds.
    c4 = PrefixChain(4)
    assert c4.sync({keys[0]: 4, keys[1]: 8}) is True
    newk = make_key(9)
    assert c4.sync({keys[0]: 4, newk: 8}) is True
    assert c4.keys == [keys[0], newk]

    # Contiguous run FFI paths.
    tier, eng, _ = build_tier(monkeypatch, creds_file, engine_cls=FakeRunEngine,
                              cfg_overrides={"trust_client_hints": "all"})
    ctx = make_req_ctx(
        "run", positions={k: (i + 1) * 4 for i, k in enumerate(keys)},
        kv_transfer_params={"kvs3": {"class": "shared"}}, num_prompt_tokens=100,
    )
    tier.on_new_request(ctx)
    tier.submit_load(make_job(10, keys[:3], chunk_ids=[1, 2, 3], ctx=ctx))
    assert eng.runs[-1].op == "get" and eng.runs[-1].keys == keys[:3]
    assert eng.runs[-1].slots == [1, 2, 3]
    tier.submit_store(make_job(11, keys[:2], chunk_ids=[4, 5], ctx=ctx))
    assert eng.runs[-1].op == "put" and eng.runs[-1].keys == keys[:2]
    assert eng.runs[-1].cls == "shared"


def test_dp16_plan_fast_matches_plan(creds_file):
    import random
    cfg = make_cfg(creds_file)
    cfg.row_bytes = 100
    cfg.tokens_per_chunk = 4
    cfg.write_policy.min_store_prompt_tokens = 0
    class M:
        def __init__(self):
            self.calls = {}
        def inc(self, name, labels=None, value=1.0):
            key = (name, tuple(sorted((labels or {}).items())))
            self.calls[key] = self.calls.get(key, 0.0) + value
    rnd = random.Random(7)
    for _ in range(100000):
        n = rnd.randint(1, 7)
        keys = [make_key(i) for i in range(n)]
        positions = {k: (i + 1) * 4 for i, k in enumerate(keys)}
        cls = rnd.choice(["auto", "shared", "session", "never", "prefetch"])
        npt = rnd.choice([None, rnd.randint(0, n + 2) * 4])
        ctx = make_req_ctx("p", positions=positions,
                           kv_transfer_params={"kvs3": {"class": cls}},
                           num_prompt_tokens=npt)
        cfg.write_policy.admission = rnd.choice(["second_hit", "always"])
        cfg.write_policy.session_decode_blocks = rnd.choice([True, False])
        cfg.write_policy.frontier_window_tokens = rnd.choice([0, 8, 16])
        st = ReqState.parse(ctx, cfg)
        st.cls = cls
        st.store_enabled = True
        st.num_prompt_tokens = npt
        st.max_offload_tokens = rnd.choice([None, rnd.randint(0, n + 1) * 4])
        if cls == "auto" and cfg.write_policy.admission == "second_hit":
            if rnd.random() < 0.8:
                st.frontier_key = keys[rnd.randint(0, n - 1)]
                st.frontier_admitted = rnd.choice([True, False])
            else:
                st.frontier_key = None
                st.frontier_admitted = False
        eng = FakeEngine()
        eng.present = {k for k in keys if rnd.random() < 0.3}
        lo = rnd.randint(0, n - 1)
        hi = rnd.randint(lo + 1, n)
        m1, m2 = M(), M()
        plan = WritePolicy(cfg, eng, m1).plan(
            make_job(1, keys[lo:hi], chunk_ids=list(range(lo, hi)), ctx=ctx), st)
        st2 = ReqState.parse(ctx, cfg)
        st2.cls = cls
        st2.store_enabled = True
        st2.num_prompt_tokens = npt
        st2.max_offload_tokens = st.max_offload_tokens
        st2.frontier_key = st.frontier_key
        st2.frontier_admitted = st.frontier_admitted
        st2.sync_chain(ctx, cfg)
        runs = WritePolicy(cfg, eng, m2).plan_fast(st2, lo, hi, ctx)
        got = [k for a, b in runs for k in keys[a:b]]
        assert got == plan.keys
        assert m1.calls == m2.calls


def test_se05_golden_bind_replay_and_hintkeys(tmp_path):
    key = b"0f1e2d3c4b5a69788796a5b4c3d2e1f0"
    data = {
        "v": 2, "tenant": "acme", "class": "shared", "persist": False,
        "max_offload_tokens": 4096, "ts": 1767000000,
        "nonce": "9f86d081884c7d65", "digest": "e3b0c44298fc1c14",
        "rid": "0123456789abcdeffedcba9876543210",
    }
    signed = hints.sign_hint(data, key)
    assert signed["sig"] == "2c632681e612679e7888eccf191b4e2af336b159faca85c4861702d942b2b393"
    assert hints.verify_hint(signed, key, now=1767000000) == (True, "ok")
    for field, val in [("class", "other"), ("tenant", "x"),
                       ("rid", "0" * 32), ("persist", True)]:
        tampered = dict(signed, **{field: val})
        assert hints.verify_hint(tampered, key, now=1767000000)[0] is False
    assert hints.verify_hint(signed, key, now=1767000000 + 61)[1] == "expired"
    ok_rid, reason_rid = hints.verify_hint(signed, key, now=1767000000, req_id="chatcmpl-deadbeef")
    assert (ok_rid, reason_rid) == (False, "rid_mismatch")
    rid = data["rid"]
    forms = [
        f"chatcmpl-{rid}-deadbeef",
        "0_" + f"chatcmpl-{rid}-deadbeef",
        f"cmpl-{rid}-0-deadbeef",
        f"resp_{rid}_0-deadbeef",
    ]
    for req_id in forms:
        assert hints.bind(req_id, rid) is not None
    assert hints.bind(f"xchatcmplx{rid}-deadbeef", rid) is None

    # HintKeys caches keys without per-request file I/O and supports rotation.
    kf = tmp_path / "gw.key"
    kf.write_text("key-one\nkey-prev\n")
    os.chmod(kf, 0o600)
    hk = hints.HintKeys(str(kf))
    assert hk.current() == (b"key-one", b"key-prev")
    calls = {"open": 0, "stat": 0}
    real_open, real_stat = builtins.open, os.stat
    def count_open(*a, **k):
        calls["open"] += 1
        return real_open(*a, **k)
    def count_stat(*a, **k):
        calls["stat"] += 1
        return real_stat(*a, **k)
    import kvs3.request_state as rs
    cfg = make_cfg("/tmp/opencode/creds.json") if False else None
    monkeypatch = pytest.MonkeyPatch()
    monkeypatch.setattr(builtins, "open", count_open)
    monkeypatch.setattr(os, "stat", count_stat)
    try:
        for _ in range(10):
            assert hk.current() == (b"key-one", b"key-prev")
        assert calls == {"open": 0, "stat": 0}
    finally:
        monkeypatch.undo()
    kf.write_text("key-two\nkey-one\n")
    hk._poll_once()
    assert hk.current() == (b"key-two", b"key-one")
    hk.stop()


def test_cs_durability_defaults_and_fenced_guard(creds_file):
    cfg = TierConfig.parse(tier_cfg_dict(creds_file))
    assert cfg.write_policy.durability_by_class == {
        "auto": "durable", "session": "durable", "shared": "durable"}
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(
            creds_file, namespace={"weights_epoch": "fenced"},
            features={"fp_verify": "off", "fenced_unversioned_unsafe": True}))


def test_cs05_weights_version_tool(tmp_path):
    from kvs3.tools import weights_version as wv
    vf = tmp_path / "version.json"
    # begin waits for acknowledgements.
    def ack_writer():
        for _ in range(100):
            data = wv.parse_version_file(str(vf))
            if data.get("state") == "loading":
                adir = tmp_path / "version.json.ack"
                adir.mkdir(exist_ok=True)
                (adir / "inst0000000000001").write_text(json.dumps({
                    "nonce": data["nonce"], "boot": "boot1", "state": 5}))
                return
            time.sleep(0.01)
    t = threading.Thread(target=ack_writer)
    t.start()
    rc = wv.main(["begin", "--file", str(vf), "--version", "v2", "--expect", "1", "--timeout", "2"])
    t.join()
    assert rc == 0
    rc = wv.main(["commit", "--file", str(vf), "--version", "v2", "--in-memory"])
    assert rc == 0
    cur = wv.parse_version_file(str(vf))
    assert cur["state"] == "ready" and cur["version"] == "v2" and cur["in_memory"] is True


def test_en27_compat_adapter_and_discover(monkeypatch, creds_file):
    assert compat.API is compat.V035
    tier, eng, _ = build_tier(monkeypatch, creds_file,
                              cfg_overrides={"trust_client_hints": "all"})
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("d1", positions={k1: 4}, num_prompt_tokens=64)
    tier.on_new_request(ctx)
    tier._api = compat.VMain
    tier._pushes_keys = True
    st = tier._req["d1"]
    st.chain_synced = False
    eng.b_share = 1e12
    eng.probe_runs = 1
    eng.present = {k1}
    eng.contiguous_map = {k1: True}
    eng.lookup_probe = lambda key: 1 if key == k1 else 0
    tier._cfg.read_policy.mode = "throughput"
    tier._cfg.read_policy.ttft_budget_s = 100.0
    tier._cfg.read_policy.min_load_tokens = 4
    assert tier.lookup(k1, ctx) == LookupResult.HIT
    assert len(eng.admission_calls) == 1
    # Push duplicate-position new key truncates and resets discovery.
    newk = make_key(9)
    tier.on_request_keys([newk], {newk: 4}, ctx)
    assert st.chain.keys == [newk]
    # VMain sync on_request_keys disables discover.
    assert st.chain_synced is True
