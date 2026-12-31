from types import SimpleNamespace

import pytest

from kvs3.policies import ReadPolicy, WritePolicy, _p99
from kvs3.request_state import ReqState
from conftest import FakeEngine, make_cfg, make_key, make_req_ctx


class Clock:
    def __init__(self):
        self.t = 0.0
    def __call__(self):
        return self.t


def test_read_policy_formulas_and_admission(creds_file):
    cfg = make_cfg(creds_file)
    cfg.read_policy.prefill_cost.a_s_per_tok = 2e-5
    cfg.read_policy.prefill_cost.b_s_per_tok2 = 5e-10
    cfg.row_bytes = 1000
    cfg.tokens_per_chunk = 4
    eng = FakeEngine()
    clock = Clock()
    rp = ReadPolicy(cfg, eng, clock)
    # T_rec hand example.
    assert rp.t_rec(8, 4) == pytest.approx(2e-5 * 8 + 5e-10 * ((12) ** 2 - 4 ** 2))
    assert rp.t_rec(8, -5) == pytest.approx(2e-5 * 8 + 5e-10 * (8 ** 2))
    # Deadline clamps.
    assert rp.deadline_s(1, 4) == pytest.approx(0.3)  # floor
    cfg.read_policy.deadline_cap_ms = 1000
    assert rp.deadline_s(1000, 4000) <= 1.0
    cfg.read_policy.deadline_cap_ms = 20000

    # Admission: 2 keys contiguous, L=8 >= min 8, S_hit=2000.
    k1, k2, k3 = make_key(1), make_key(2), make_key(3)
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8, k3: 12})
    eng.contiguous_map = {k1: True, k2: True, k3: False}
    eng.inflight_read = 1000
    eng.b_share = 1_000_000.0
    st = ReqState("r")
    # Compute expected ETA: (1000+2000)/1e6 + .05 + 2000/25e9 = .05300008
    # T_rec(L=8,c=0) = 1.6e-4 + 3.2e-8 ~ 1.6e-4; gamma*Trec ~1.92e-4 < ETA -> reject.
    assert rp.admit(st, ctx, k1) is False
    assert st.admit_reason == "admission"
    assert rp.last_reason == "admission"
    # Cached decision reused.
    assert rp.admit(st, ctx, k1) is False
    assert rp.last_reason == "admission"

    # Make it cheap enough in throughput mode.
    cfg.read_policy.mode = "throughput"
    cfg.read_policy.ttft_budget_s = 1.0
    st2 = ReqState("r2")
    assert rp.admit(st2, ctx, k1) is True
    assert st2.admit_reason == "hit"
    assert rp.admit(st2, ctx, k1) is True

    # Small prefix rejected.
    st3 = ReqState("r3")
    assert rp.admit(st3, ctx, k3) is False
    assert rp.last_reason == "absent"
    assert st3.admit_reason == "absent"

    # Unknown key defaults idx=0; contiguous counts from start.
    st4 = ReqState("r4")
    assert rp.admit(st4, ctx, make_key(99)) is True

    # Zero B_share denies.
    eng.b_share = 0.0
    cfg.read_policy.mode = "ttft"
    st5 = ReqState("r5")
    assert rp.admit(st5, ctx, k1) is False
    assert rp.last_reason == "admission"

    # MLA single copy uses TP=1 (full S_hit per GPU), non-MLA uses tp_size.
    eng.b_share = 1e9
    eng.inflight_read = 0
    cfg.read_policy.t_fixed_s = 0.0
    cfg.read_policy.mode = "throughput"
    cfg.read_policy.ttft_budget_s = 2.07e-6
    cfg.mla_single_copy = True
    st_mla = ReqState("rm")
    assert rp.admit(st_mla, ctx, k1) is False
    cfg.mla_single_copy = False
    cfg.tp_size = 2
    st_tp = ReqState("rt")
    assert rp.admit(st_tp, ctx, k1) is True


def test_gamma_auto_adjust(creds_file):
    cfg = make_cfg(creds_file)
    clock = Clock()
    rp = ReadPolicy(cfg, FakeEngine(), clock)
    # Configured gamma is clamped to 0.95 * deadline_beta.
    assert rp.gamma == pytest.approx(0.95)
    assert rp.maybe_adjust_gamma() == pytest.approx(0.95)  # too early
    # Not enough samples: clears samples.
    rp.observe_load(10.0, 1.0)
    clock.t = 400.0
    assert rp.maybe_adjust_gamma() == pytest.approx(0.95)
    assert len(rp._samples) == 0
    # 50 samples with high per-sample ratio -> gamma * 0.9.
    for i in range(50):
        rp.observe_load(2.0 + i * 0.001, 1.0)
    clock.t = 800.0
    g = rp.maybe_adjust_gamma()
    assert g == pytest.approx(0.855)
    # Floor at 0.8 after repeated adjustments.
    for _ in range(4):
        for i in range(50):
            rp.observe_load(5.0, 1.0)
        clock.t += 400.0
        rp.maybe_adjust_gamma()
    assert rp.gamma == 0.8
    # Healthy per-sample ratios allow gamma to rise towards configured.
    clock.t += 400.0
    for i in range(50):
        rp.observe_load(1.0, 1.0)
    assert rp.maybe_adjust_gamma() == pytest.approx(0.84)
    # Mid ratio neither pushes down nor recovers; zero t_rec ratio is 0.
    clock.t += 400.0
    for i in range(50):
        rp.observe_load(1.05, 1.0)
    assert rp.maybe_adjust_gamma() == pytest.approx(0.84)
    clock.t += 400.0
    for i in range(50):
        rp.observe_load(1.0, 0.0)
    assert rp.maybe_adjust_gamma() == pytest.approx(min(0.95, 0.84 * 1.05))
    # Truncated samples are censored as timeout events.
    clock.t += 400.0
    for i in range(50):
        rp.observe_load(0.01, 1.0, truncated=True)
    assert rp.maybe_adjust_gamma() < 1.0


def test_p99_helper():
    assert _p99([]) == 0.0
    assert _p99([3.0, 1.0, 2.0]) == 3.0
    assert _p99(list(range(1, 101))) == 99


def make_write_job(keys, ctx, chunk_ids=None):
    if chunk_ids is None:
        chunk_ids = list(range(100, 100 + len(keys)))
    return SimpleNamespace(job_id=1, keys=list(keys), chunk_ids=chunk_ids, req_context=ctx)


def test_write_policy_l0_l1_l3_l5_and_plan(creds_file):
    cfg = make_cfg(creds_file)
    cfg.row_bytes = 100
    cfg.tokens_per_chunk = 4
    cfg.write_policy.min_store_prompt_tokens = 8
    cfg.write_policy.frontier_window_tokens = 16
    cfg.write_policy.max_pending_bytes = 1000
    eng = FakeEngine()
    metrics = SimpleNamespace(calls=[], inc=lambda name, labels=None, value=1.0: metrics.calls.append((name, labels, value)))
    wp = WritePolicy(cfg, eng, metrics)
    k1, k2, k3 = make_key(1), make_key(2), make_key(3)
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8, k3: 12}, kv_transfer_params={"kvs3": {"class": "shared"}}, num_prompt_tokens=20)
    st = ReqState("r", cls="shared", store_enabled=True, num_prompt_tokens=20)
    job = make_write_job([k1, k2, k3], ctx)

    # L0: missing st or write_ready false.
    assert wp.plan(job, None).keys == []
    eng.write_ready_ok = False
    assert wp.plan(job, st).keys == []
    eng.write_ready_ok = True
    # L1: store disabled.
    st.store_enabled = False
    assert wp.plan(job, st).keys == []
    st.store_enabled = True
    # store_frontier_ok is diagnostic only; no permanent closure.
    st.store_frontier_ok = False
    assert wp.plan(job, st).keys == [k1, k2, k3]
    st.store_frontier_ok = True
    # L5 pending bytes (whole-job rejection; 0 means unlimited).
    eng.inflight_write = 950
    assert wp.plan(job, st).keys == []
    eng.inflight_write = 0

    # Happy path shared: all keys admitted.
    eng.present = set()
    plan = wp.plan(job, st)
    assert plan.keys == [k1, k2, k3]
    assert plan.chunk_ids == [100, 101, 102]
    import json
    metas = json.loads(plan.meta)
    assert [m["pos"] for m in metas] == [4, 8, 12]
    assert metas[0]["parent"] == "-"
    assert metas[1]["parent"].endswith("-g0")
    assert metas[2]["class"] == "shared"
    assert any(c[1].get("level") == "L5" and c[1].get("decision") == "admit" for c in metrics.calls)

    # L1 max_offload_tokens truncates keys beyond the limit and closes the chain.
    st.max_offload_tokens = 4
    plan_trunc = wp.plan(job, st)
    assert plan_trunc.keys == [k1]
    st.max_offload_tokens = None

    # L4 dedup skips existing keys.
    eng.present = {k2}
    plan2 = wp.plan(job, st)
    # k2 skipped; k3's parent k2 is present so chain okay.
    assert plan2.keys == [k1, k3]
    # If existing key not in job prefix chain, L3 breaks.
    eng.present = set()
    eng.contiguous_map = {}

    # Write tokens are paced by the engine; Python does not truncate per key.
    eng.write_tokens_ok = False
    plan3 = wp.plan(job, st)
    assert plan3.keys == [k1, k2, k3]
    assert st.store_frontier_ok is True
    eng.write_tokens_ok = True
    # max_pending_bytes=0 means unlimited.
    cfg.write_policy.max_pending_bytes = 0
    eng.inflight_write = 10**12
    assert wp.plan(job, st).keys == [k1, k2, k3]
    eng.inflight_write = 0
    cfg.write_policy.max_pending_bytes = 1000

    # L3 break: missing parent rejects only the current job and never closes the request.
    ctx_gap = make_req_ctx("rg", positions={k1: 4, k2: 8, k3: 12}, kv_transfer_params={"kvs3": {"class": "shared"}})
    st_gap = ReqState("rg", cls="shared", store_enabled=True)
    class FlakyEngine(FakeEngine):
        def __init__(self):
            super().__init__()
            self.n = 0
        def __getattr__(self, name):
            if name == "try_take_write_bytes":
                def f(_):
                    self.n += 1
                    return self.n == 1
                return f
            return super().__getattr__(name)
    feng = FlakyEngine()
    wp2 = WritePolicy(cfg, feng, metrics)
    # First key takes token, second fails token -> break. To test L3 parent missing, make maybe_present false and remove k2 from prefix map? Use ctx where k2 not in prefix order.
    ctx_no_parent = make_req_ctx("rnp", positions={k1: 4, k3: 12}, kv_transfer_params={"kvs3": {"class": "shared"}})
    job_np = make_write_job([k1, k3], ctx_no_parent)
    eng2 = FakeEngine()
    wp3 = WritePolicy(cfg, eng2, metrics)
    st_np = ReqState("rnp", cls="shared", store_enabled=True)
    plan_np = wp3.plan(job_np, st_np)
    # k3's prev in prefix is k1 (reserved) => chain succeeds. Verify parent is k1.
    assert plan_np.keys == [k1, k3]
    import json as _json
    assert _json.loads(plan_np.meta)[1]["parent"].endswith("-g0")

    # Multi-group: group keys at the same position do not parent each other,
    # and each group has its own parent chain.
    g0a, g0b = make_key(1, group=0), make_key(2, group=0)
    g1a, g1b = make_key(1, group=1), make_key(2, group=1)
    ctx_mg = make_req_ctx("rmg", positions={g0a: 4, g1a: 4, g0b: 8, g1b: 8}, kv_transfer_params={"kvs3": {"class": "shared"}})
    st_mg = ReqState("rmg", cls="shared", store_enabled=True)
    eng_mg = FakeEngine()
    wp_mg = WritePolicy(cfg, eng_mg, metrics)
    plan_mg = wp_mg.plan(make_write_job([g1a, g0a, g1b, g0b], ctx_mg), st_mg)
    assert plan_mg.keys == [g1a, g0a, g1b, g0b]
    metas_mg = _json.loads(plan_mg.meta)
    assert metas_mg[0]["parent"] == "-" and metas_mg[1]["parent"] == "-"
    assert metas_mg[2]["parent"] == g1a[:-4].hex() + "-g1"
    assert metas_mg[3]["parent"] == g0a[:-4].hex() + "-g0"
    # Missing parent in group 1 only blocks the later group-1 key.
    ctx_gap1 = make_req_ctx("rmg1", positions={g0a: 4, g0b: 8, g1a: 4, g1b: 8}, kv_transfer_params={"kvs3": {"class": "shared"}})
    # Make engine report g1a absent while g0a is admitted; chain in group 1 breaks.
    eng_mg2 = FakeEngine()
    wp_mg2 = WritePolicy(cfg, eng_mg2, metrics)
    # Drop g1a from the offered job but keep it in the prefix so g1b's parent is missing.
    st_gap1 = ReqState("rmg1", cls="shared", store_enabled=True)
    plan_gap1 = wp_mg2.plan(make_write_job([g0a, g1b], ctx_gap1), st_gap1)
    assert plan_gap1.keys == []
    assert st_gap1.store_frontier_ok is True
    # Sliding-window/recurrent groups skip prefix-closure parent checks.
    cfg.sliding_groups = (1,)
    eng_mg3 = FakeEngine()
    wp_mg3 = WritePolicy(cfg, eng_mg3, metrics)
    plan_slide = wp_mg3.plan(make_write_job([g0a, g1b], ctx_gap1), ReqState("rmg2", cls="shared", store_enabled=True))
    assert plan_slide.keys == [g0a, g1b]
    assert _json.loads(plan_slide.meta)[1]["parent"] == "-"
    cfg.sliding_groups = ()


def test_write_policy_frontier_second_hit_and_decode(creds_file):
    cfg = make_cfg(creds_file)
    cfg.row_bytes = 100
    cfg.tokens_per_chunk = 4
    cfg.write_policy.frontier_window_tokens = 16
    eng = FakeEngine()
    wp = WritePolicy(cfg, eng)
    k1, k2, k3 = make_key(1), make_key(2), make_key(3)
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8, k3: 12}, kv_transfer_params={"kvs3": {"class": "auto"}}, num_prompt_tokens=10)
    st = ReqState("r", cls="auto", store_enabled=True, num_prompt_tokens=10)
    job = make_write_job([k1, k2, k3], ctx)
    # No frontier key -> L2 rejects all.
    assert wp.plan(job, st).keys == []
    # Frontier at k1 count 1 -> only key in window [4, 20) but count<2 -> reject.
    st.frontier_key = k1
    eng.frontier_counts = {k1: 1}
    assert wp.plan(job, st).keys == []
    eng.frontier_counts = {k1: 2}
    plan = wp.plan(job, st)
    # k1 pos4, k2 pos8 in window; k3 pos12 > num_prompt=10 is decode -> auto decode rejected.
    assert plan.keys == [k1, k2]
    # Frontier key position missing -> uses pos of current key.
    st2 = ReqState("r2", cls="auto", store_enabled=True, frontier_key=make_key(9))
    ctx2 = make_req_ctx("r2", positions={k1: 4}, kv_transfer_params={"kvs3": {"class": "auto"}})
    eng.frontier_counts = {make_key(9): 2}
    assert wp.plan(make_write_job([k1], ctx2), st2).keys == [k1]
    # admission=always allows auto without frontier.
    cfg.write_policy.admission = "always"
    st3 = ReqState("r3", cls="auto", store_enabled=True)
    ctx3 = make_req_ctx("r3", positions={k1: 4}, kv_transfer_params={"kvs3": {"class": "auto"}})
    assert wp.plan(make_write_job([k1], ctx3), st3).keys == [k1]
    # Decode blocks only for session when enabled.
    cfg.write_policy.admission = "second_hit"
    ctx4 = make_req_ctx("r4", positions={k1: 20}, kv_transfer_params={"kvs3": {"class": "session"}}, num_prompt_tokens=10)
    st4 = ReqState("r4", cls="session", store_enabled=True, num_prompt_tokens=10)
    assert wp.plan(make_write_job([k1], ctx4), st4).keys == []
    cfg.write_policy.session_decode_blocks = True
    assert wp.plan(make_write_job([k1], ctx4), st4).keys == [k1]
    # shared decode rejected; never/prefetch rejected; session prompt allowed.
    for cls_name in ["shared", "never", "prefetch"]:
        stx = ReqState("x", cls=cls_name, store_enabled=True, num_prompt_tokens=10)
        assert wp.plan(make_write_job([k1], make_req_ctx("x", positions={k1: 20})), stx).keys == []
    # Unknown class falls to False at end of _l2_allowed.
    sty = ReqState("y", cls="weird", store_enabled=True, num_prompt_tokens=10)
    assert wp.plan(make_write_job([k1], make_req_ctx("y", positions={k1: 4})), sty).keys == []
    # note_frontier records once and caches frontier_admitted; later misses do
    # not re-query the engine.
    eng.frontier_counts = {}
    stn = ReqState("rn")
    wp.note_frontier(stn, k1, 4)
    wp.note_frontier(stn, k2, 8)
    assert stn.frontier_key == k1
    assert len(eng.frontiers) == 1
    eng.frontier_counts = {k1: 2}
    wp.note_frontier(stn, k2, 8)
    assert stn.frontier_admitted is False
    # plan refreshes frontier_admitted once at the start (auto class).
    ctx_pl = make_req_ctx("rn", positions={k1: 4}, kv_transfer_params={"kvs3": {"class": "auto"}})
    plan_pl = wp.plan(make_write_job([k1], ctx_pl), stn)
    assert stn.frontier_admitted is True
    assert plan_pl.keys == [k1]


def test_write_policy_sorts_unsorted_items_and_aggregates_metrics(creds_file):
    cfg = make_cfg(creds_file)
    cfg.row_bytes = 100
    cfg.tokens_per_chunk = 4
    eng = FakeEngine()
    metrics = SimpleNamespace(calls=[], inc=lambda name, labels=None, value=1.0: metrics.calls.append((name, labels, value)))
    wp = WritePolicy(cfg, eng, metrics)
    k1, k2, k3 = make_key(1), make_key(2), make_key(3)
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8, k3: 12}, kv_transfer_params={"kvs3": {"class": "shared"}})
    st = ReqState("r", cls="shared", store_enabled=True)
    # Job keys arrive unsorted by (pos, chunk_id); plan sorts them.
    plan = wp.plan(make_write_job([k3, k1, k2], ctx, chunk_ids=[102, 100, 101]), st)
    assert plan.keys == [k1, k2, k3]
    assert plan.chunk_ids == [100, 101, 102]
    # Metrics are aggregated per (level, decision) and emitted once.
    admits = [c for c in metrics.calls if c[1].get("level") == "L5" and c[1].get("decision") == "admit"]
    assert len(admits) == 1 and admits[0][2] == 3


def test_gamma_lower_bound_tracks_clamped_gamma(creds_file):
    cfg = make_cfg(creds_file, read_policy={"gamma": 0.85, "deadline_beta": 0.8})
    assert cfg.read_policy.gamma == pytest.approx(0.76)
    clock = Clock()
    rp = ReadPolicy(cfg, FakeEngine(), clock)
    assert rp.gamma == pytest.approx(0.76)
    for _ in range(3):
        for _ in range(50):
            rp.observe_load(5.0, 1.0)
        clock.t += 400.0
        rp.maybe_adjust_gamma()
    assert rp.gamma == pytest.approx(0.76)
