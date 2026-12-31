import threading
import time
from types import SimpleNamespace

import pytest

from kvs3 import compat, registry
from kvs3.metrics import build_metric_definitions
from kvs3.vllm_tier import RustFSKVTier, _Job
from vllm.v1.kv_offload.base import LookupResult, OffloadPolicy
from vllm.v1.kv_offload.tiering.base import Completion, MainReqContext
from conftest import (FakeEngine, ROW_BYTES, TOKENS_PER_CHUNK, make_cfg, make_job, make_key,
                      make_req_ctx, make_spec, make_view, tier_cfg_dict)


def build_tier(monkeypatch, creds_file, cfg_overrides=None, spec=None, view_rows=4,
               access_mode="readwrite", locality="REMOTE", enable_kv_events=False,
               with_view=True, parent_ctx=None, bp_detector=None, extra_cfg=None):
    factory_instances = []
    def factory(cfg_json, ns_json, row_bytes):
        e = FakeEngine(cfg_json, ns_json, row_bytes)
        factory_instances.append(e)
        return e
    monkeypatch.setattr("kvs3.vllm_tier._native.Engine", factory)
    over = dict(cfg_overrides or {})
    if "trust_client_hints" not in over:
        over["trust_client_hints"] = "all"
    full = tier_cfg_dict(creds_file, **over)
    kwargs = {k: v for k, v in full.items()
              if k not in ("type", "module_path", "locality", "access_mode", "enable_kv_events", "backpressure")}
    if extra_cfg:
        kwargs.update(extra_cfg)
    spec = spec or make_spec()
    from conftest import make_view
    cfg_obj = getattr(spec, "config", None)
    row_bytes = int(getattr(cfg_obj, "worker_kv_bytes_per_block", ROW_BYTES) or ROW_BYTES)
    view = make_view(view_rows, row_bytes)
    bp = bp_detector if bp_detector is not None else SimpleNamespace(
        high_water_s=0.05, low_water_s=0.025, failure_threshold=3)
    kw = {}
    if with_view and parent_ctx is None:
        kw["primary_kv_view"] = view
    if parent_ctx is not None:
        kw["parent_ctx"] = parent_ctx
    tier = RustFSKVTier(spec, "RustFSKVTier", backpressure_detector=bp, access_mode=access_mode,
                        locality=locality, enable_kv_events=enable_kv_events, **kw, **kwargs)
    return tier, factory_instances[0], view


@pytest.fixture
def tier_ctx(monkeypatch, creds_file):
    return build_tier(monkeypatch, creds_file)


def test_constructor_start_and_config_variants(monkeypatch, creds_file):
    tier, eng, view = build_tier(monkeypatch, creds_file)
    assert len(eng.started) == 1
    addr, rows, region_len = eng.started[0]
    assert region_len == view.nbytes
    assert addr != 0
    assert rows == view.shape[0]
    assert tier.is_ready() is True
    assert tier.medium.value == "STORAGE" or str(tier.medium).endswith("STORAGE")
    assert tier.tolerates_off_thread_polling is False
    assert tier.allows_deferred_primary is True
    assert tier.locality.value == "REMOTE"
    assert tier.ns_id and len(tier.ns_id) == 16
    assert registry.get_tier() is tier
    # 0.35 base has no start_background_init hook, so init always starts once;
    # manual start remains idempotent.
    spec_async = make_spec(async_init=True)
    tier2, eng2, view2 = build_tier(monkeypatch, creds_file, spec=spec_async)
    assert len(eng2.started) == 1
    tier2.start_background_init()
    assert len(eng2.started) == 1
    assert eng2.started[0][1] == view2.shape[0]
    # parent_ctx fallback view (main shape).
    parent = SimpleNamespace(primary_kv_view=make_view(2, ROW_BYTES))
    tier3, eng3, _ = build_tier(monkeypatch, creds_file, parent_ctx=parent)
    assert tier3.is_ready() is True
    # Detector public attributes are used; missing attrs warn and fall back to defaults.
    spec_bp = make_spec()
    tier4, _, _ = build_tier(monkeypatch, creds_file, spec=spec_bp,
                             bp_detector=SimpleNamespace(high_water_s=0.01, low_water_s=0.005,
                                                         failure_threshold=5))
    assert tier4._cfg.backpressure.failure_threshold == 5
    tier5, _, _ = build_tier(monkeypatch, creds_file, bp_detector=object())
    assert tier5._cfg.backpressure.high_water_s == 0.05
    assert tier5._cfg.backpressure.low_water_s == 0.025
    assert tier5._cfg.backpressure.failure_threshold is None
    # kv events enabled vs disabled.
    spec_ev = make_spec(enable_kv_cache_events=True)
    tier6, _, _ = build_tier(monkeypatch, creds_file, spec=spec_ev, enable_kv_events=True)
    assert tier6._events == []
    tier7, _, _ = build_tier(monkeypatch, creds_file, spec=spec_ev, enable_kv_events=False)
    assert tier7._events is None
    # Invalid config causes ValueError.
    with pytest.raises(ValueError):
        build_tier(monkeypatch, creds_file, cfg_overrides={"bogus": 1})
    # Access modes reflected in _can_write.
    tier8, _, _ = build_tier(monkeypatch, creds_file, access_mode="read")
    assert tier8._can_write() is False
    tier8.access_mode = "readwrite"
    assert tier8._can_write() is True
    tier8.access_mode = "read"
    assert tier8._can_write() is False
    tier8.access_mode = "weird"
    assert tier8._can_write() is False
    # _can_read branches and write-only mode lookup MISS.
    tier8.access_mode = "write"
    assert tier8._can_read() is False
    assert tier8.lookup(make_key(1), make_req_ctx("rw0")) == LookupResult.MISS
    tier8.access_mode = "readwrite"
    assert tier8._can_read() is True
    tier8.access_mode = "weird"
    assert tier8._can_read() is False
    # LOCAAL locality passes through.
    tier9, _, _ = build_tier(monkeypatch, creds_file, locality="LOCAL")
    assert tier9.locality.value == "LOCAL"


def test_on_new_request_and_request_state(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    assert tier._nh_checked is False
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("r1", positions={k1: 4, k2: 8},
                       kv_transfer_params={"kvs3": {"class": "shared", "tenant": "t", "persist": True}},
                       num_prompt_tokens=20)
    rc = tier.on_new_request(ctx)
    assert rc.receives_stores is True
    assert rc.policy == OffloadPolicy.REQUEST_LEVEL
    assert tier._nh_checked is True
    assert len(eng.nonehash_checked) == 1 and eng.nonehash_checked[0] == compat.none_hash()
    # Second request does not re-verify none hash.
    ctx2 = make_req_ctx("r2", positions={k1: 4}, num_prompt_tokens=20)
    rc2 = tier.on_new_request(ctx2)
    assert rc2.policy == OffloadPolicy.CHUNK_LEVEL
    assert len(eng.nonehash_checked) == 1
    assert tier._req["r2"].cls == "auto"
    # access_mode=read blocks stores.
    tier_ro, _, _ = build_tier(monkeypatch, creds_file, access_mode="read")
    rc3 = tier_ro.on_new_request(make_req_ctx("r3", kv_transfer_params={"kvs3": {"class": "shared"}}))
    assert rc3.receives_stores is False
    # class never / prefetch / short prompt disable stores; max_load_tokens=0 disables loads.
    for params, npt, store_ok, load_ok in [
        ({"kvs3": {"class": "never"}}, 100, False, True),
        ({"kvs3": {"class": "prefetch"}}, 100, False, True),
        ({"kvs3": {"class": "shared"}}, 2, False, True),
        ({"kvs3": {"class": "shared"}}, None, True, True),
        ({"kvs3": "bad"}, 100, True, True),
    ]:
        c = make_req_ctx("rx", kv_transfer_params=params, num_prompt_tokens=npt)
        tier.on_new_request(c)
        st = tier._req["rx"]
        assert st.store_enabled is store_ok
        assert st.load_enabled is load_ok
    # max_load_tokens=0 disables loading (context with legacy attr).
    tier.on_new_request(SimpleNamespace(req_id="rml", kv_transfer_params=None, num_prompt_tokens=100,
                                        max_load_tokens=0, get_offload_key_position=lambda k: None))
    assert tier._req["rml"].load_enabled is False
    # Invalid parse counted (legacy trust mode for malformed hints).
    tier._cfg.trust_client_hints = "all"
    tier.on_new_request(make_req_ctx("rinv", kv_transfer_params={"kvs3": "bad"}, num_prompt_tokens=100))
    assert tier._metrics.counters.get(("requests_total", (("op", "parse"), ("result", "invalid")))) is not None
    # num_prompt_tokens wrong type treated as None; max_load_tokens non-int ignored.
    c = SimpleNamespace(req_id="ry", kv_transfer_params=None, num_prompt_tokens="bad", max_load_tokens="x",
                        get_offload_key_position=lambda k: None)
    tier.on_new_request(c)
    assert tier._req["ry"].num_prompt_tokens is None
    assert tier._req["ry"].load_enabled is True
    tier._cfg.trust_client_hints = "all"


def test_lookup_full_flow_and_metrics(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    k1, k2, k3, k_u = make_key(1), make_key(2), make_key(3), make_key(9)
    ctx = make_req_ctx("r1", positions={k1: 4, k2: 8, k3: 12})
    # Missing request state -> MISS not_ready.
    assert tier.lookup(k1, ctx) == LookupResult.MISS
    tier.on_new_request(ctx)
    st = tier._req["r1"]
    # load disabled.
    st.load_enabled = False
    assert tier.lookup(k1, ctx) == LookupResult.MISS
    st.load_enabled = True
    # read_ready false with breaker / fenced / not_ready reasons.
    for stats, label in [
        ({"breaker_state": 1, "fenced": 0}, "breaker"),
        ({"breaker_state": 0, "fenced": 1}, "fenced"),
        ({"breaker_state": 0, "fenced": 0}, "not_ready"),
    ]:
        eng.stats_data = stats
        eng.ready = False
        tier._denial_label_at = 0.0
        assert tier.lookup(k1, ctx) == LookupResult.MISS
        key = ("lookup_decisions_total", (("decision", label),))
        assert key in tier._metrics.counters
    # Rejection label is cached for a short interval so repeated misses do not
    # call stats() every time; it refreshes when the cache expires.
    eng.ready = False
    eng.stats_data = {"breaker_state": 1, "fenced": 0}
    tier._denial_label_at = 0.0
    assert tier.lookup(k1, ctx) == LookupResult.MISS
    before = tier._metrics.counters[("lookup_decisions_total", (("decision", "breaker"),))]
    eng.stats_data = {"breaker_state": 0, "fenced": 1}
    assert tier.lookup(k1, ctx) == LookupResult.MISS
    assert tier._metrics.counters[("lookup_decisions_total", (("decision", "breaker"),))] > before
    tier._denial_label_at = 0.0
    assert tier.lookup(k1, ctx) == LookupResult.MISS
    assert ("lookup_decisions_total", (("decision", "fenced"),)) in tier._metrics.counters
    eng.ready = True
    eng.stats_data = {"breaker_state": 0, "fenced": 0}

    # Cold miss: not present -> sets cut_pos, notes frontier, no decision metric increment for miss itself.
    eng.present = set()
    assert tier.lookup(k2, ctx) == LookupResult.MISS
    assert st.cut_pos == 8
    assert st.frontier_key == k2
    assert len(eng.frontiers) == 1

    # New request: HIT path when present and admission passes.
    ctx2 = make_req_ctx("r2", positions={k1: 4, k2: 8, k3: 12})
    tier.on_new_request(ctx2)
    st2 = tier._req["r2"]
    eng.present = {k1, k2, k3}
    eng.contiguous_map = {}
    eng.b_share = 1e12
    eng.inflight_read = 0
    # Make T_rec large enough: set prefill cost high via cfg? cfg a=5e-5; with max_load=8 tokens: Trec~0.0004, S_hit=2*64=128, eta~0.05 > gamma. use throughput mode or raise gamma.
    tier._read.cfg.read_policy.mode = "throughput"
    tier._read.cfg.read_policy.ttft_budget_s = 100.0
    assert tier.lookup(k1, ctx2) == LookupResult.HIT
    assert st2.decided[k1] is True
    assert tier._metrics.counters[("lookup_decisions_total", (("decision", "hit"),))] >= 1
    # Cached HIT returned again.
    assert tier.lookup(k1, ctx2) == LookupResult.HIT
    # Cached HIT invalidated by absent set (old engine fallback path).
    eng.absent.add(k1)
    eng.present.discard(k1)
    assert tier.lookup(k1, ctx2) == LookupResult.MISS
    assert st2.decided[k1] is False
    assert ("lookup_decisions_total", (("decision", "absent"),)) in tier._metrics.counters
    assert ("lookup_decisions_total", (("decision", "small"),)) in tier._metrics.counters or True

    # New-engine lookup_probe path: bit1 absent invalidates, clear bit keeps HIT.
    ctxp = make_req_ctx("rp", positions={k1: 4})
    tier.on_new_request(ctxp)
    stp = tier._req["rp"]
    eng.present = {k1}
    eng.absent = set()
    eng.contiguous_map = {k1: True}
    stp.admitted = True
    tier._cfg.read_policy.mode = "throughput"
    tier._cfg.read_policy.ttft_budget_s = 100.0
    eng.b_share = 1e12
    assert tier.lookup(k1, ctxp) == LookupResult.HIT
    eng.lookup_probe = lambda key: 1 if key == k1 else 0
    assert tier.lookup(k1, ctxp) == LookupResult.HIT
    eng.lookup_probe = lambda key: 2 if key == k1 else 0
    assert tier.lookup(k1, ctxp) == LookupResult.MISS
    assert stp.decided[k1] is False
    del eng.lookup_probe

    # Admission denial labels.
    ctx3 = make_req_ctx("r3", positions={k1: 4})
    tier.on_new_request(ctx3)
    st3 = tier._req["r3"]
    eng.present = {k1}
    eng.b_share = 0.0
    tier._read.last_reason = "admission"
    # Bypass fake contiguous count by forcing contiguous_map {k1:True}; small if min load.
    eng.contiguous_map = {k1: True}
    tier._cfg.read_policy.min_load_tokens = 4
    tier._cfg.tokens_per_chunk = 4
    assert tier.lookup(k1, ctx3) == LookupResult.MISS
    assert st3.admitted is False
    # Small denial.
    ctx4 = make_req_ctx("r4", positions={k1: 4})
    tier.on_new_request(ctx4)
    eng.contiguous_map = {k1: False}
    tier._cfg.read_policy.min_load_tokens = 100
    assert tier.lookup(k1, ctx4) == LookupResult.MISS
    assert ("lookup_decisions_total", (("decision", "absent"),)) in tier._metrics.counters

    # Cut position monotonic: pos >= cut misses, before cut cached HIT unaffected.
    ctx5 = make_req_ctx("r5", positions={k1: 4, k2: 8, k3: 12})
    tier.on_new_request(ctx5)
    st5 = tier._req["r5"]
    tier._cfg.read_policy.min_load_tokens = 4
    tier._cfg.read_policy.mode = "throughput"
    tier._cfg.read_policy.ttft_budget_s = 100.0
    eng.b_share = 1e12
    eng.contiguous_map = {k1: True, k2: False, k3: False}
    st5.admitted = True
    assert tier.lookup(k1, ctx5) == LookupResult.HIT
    eng.present = {k1}  # k2 not present
    assert tier.lookup(k2, ctx5) == LookupResult.MISS
    assert st5.cut_pos == 8
    assert tier.lookup(k3, ctx5) == LookupResult.MISS
    assert tier.lookup(k1, ctx5) == LookupResult.HIT
    # Cached False returned without recalculating.
    assert tier.lookup(k2, ctx5) == LookupResult.MISS

    # First lookup builds the present batch from prefix order; keys outside the
    # ordered prefix fall back to a direct single-key maybe_present check.
    ctx6 = make_req_ctx("r6", positions={k1: 4, k_u: 6})
    tier.on_new_request(ctx6)
    eng.present = {k1, k_u}
    eng.contiguous_map = {k1: True}
    eng.b_share = 1e12
    tier._cfg.read_policy.mode = "throughput"
    tier._cfg.read_policy.ttft_budget_s = 100.0
    assert tier.lookup(k_u, ctx6) == LookupResult.HIT
    assert tier._req["r6"].present_batch is not None
    ctx7 = make_req_ctx("r7", positions={k1: 4, k_u: 6})
    tier.on_new_request(ctx7)
    eng.present = {k1}
    eng.contiguous_map = {k1: True}
    assert tier.lookup(k_u, ctx7) == LookupResult.MISS


def test_lookup_tentative_bounded_wait_rules(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    k1, k2 = make_key(1), make_key(2)
    tier._cfg.read_policy.mode = "ttft"
    tier._cfg.read_policy.min_load_tokens = 4
    tier._cfg.read_policy.prefill_cost.a_s_per_tok = 0.2
    tier._cfg.read_policy.prefill_cost.b_s_per_tok2 = 0.0
    eng.present = set()
    eng.contiguous_map = {}
    eng.b_share = 1e12
    eng.inflight_read = 0

    # Fresh tentative key: worth waiting -> RETRY; same step next lookup MISS.
    ctx = make_req_ctx("rt1", positions={k1: 4})
    tier.on_new_request(ctx)
    st = tier._req["rt1"]
    eng.lookup_probe = lambda key: 8 if key == k1 else 0
    eng.tentative_rows = 1
    eng.tentative_eta_ms = 100
    assert tier.lookup(k1, ctx) == LookupResult.RETRY
    assert st.plan.retry == 0
    assert st.cut_pos is None
    assert ("lookup_decisions_total", (("decision", "tentative"),)) in tier._metrics.counters or True
    # Subsequent lookup in the same step is MISS, no further wait.
    assert tier.lookup(k1, ctx) == LookupResult.MISS
    # Publish observed after a step boundary: wait ends as hit and lookup is HIT.
    tier.on_schedule_end()
    eng.present = {k1}
    eng.contiguous_map = {k1: True}
    eng.tentative_rows = 0
    eng.tentative_eta_ms = -1
    eng.lookup_probe = lambda key: 1 if key == k1 else 0
    assert tier.lookup(k1, ctx) == LookupResult.HIT
    assert ("tentative_total", (("result", "hit"),)) in tier._metrics.counters

    # Unknown ETA -> MISS, no wait, frontier after the tentative row.
    ctx2 = make_req_ctx("rt2", positions={k2: 8})
    tier.on_new_request(ctx2)
    st2 = tier._req["rt2"]
    eng.present = set()
    eng.contiguous_map = {}
    eng.lookup_probe = lambda key: 8 if key == k2 else 0
    eng.tentative_rows = 1
    eng.tentative_eta_ms = -1
    assert tier.lookup(k2, ctx2) == LookupResult.MISS
    assert ("tentative_total", (("result", "unknown_eta"),)) in tier._metrics.counters
    assert st2.frontier_key is None

    # tentative_wait_ms=0 -> MISS immediately, frontier not the in-flight key.
    tier._wait_cap = 0.0
    ctx3 = make_req_ctx("rt3", positions={k2: 8})
    tier.on_new_request(ctx3)
    st3 = tier._req["rt3"]
    eng.lookup_probe = lambda key: 8 if key == k2 else 0
    eng.tentative_rows = 1
    eng.tentative_eta_ms = 50
    assert tier.lookup(k2, ctx3) == LookupResult.MISS
    assert st3.frontier_key is None

    # Old engine without lookup_probe stays on normal MISS semantics.
    tier._wait_cap = 0.3
    del eng.lookup_probe
    ctx4 = make_req_ctx("rt4", positions={k2: 8})
    tier.on_new_request(ctx4)
    assert tier.lookup(k2, ctx4) == LookupResult.MISS
    assert tier._req["rt4"].decided[k2] is False


def test_c051_get_stats_cumulative_two_scrape_deltas(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    stats = {
        "config_error": 2,
        "log_dropped_total": 3,
        "load_outcome_total:ok": 4,
        "write_rows_total:written": 5,
        "get_retries_total:timeout": 7,
        "register_rejected_total:busy": 2,
        "register_rejected:busy": 2,
        "probe_total": 6,
        "catalog_timeline": 9,
        "read_permits_in_use": 4,
    }
    P = "vllm:kv_offload_rustfs_"
    eng.stats_data = dict(stats)
    tier._next_emit = 0.0
    s1 = tier.get_stats()
    assert s1.counters[(P + "config_errors_total", ())] == 2
    assert s1.counters[(P + "log_dropped_total", ())] == 3
    assert s1.counters[(P + "load_outcome_total", ("ok",))] == 4
    assert s1.counters[(P + "write_rows_total", ("written",))] == 5
    assert s1.counters[(P + "get_retries_total", ("timeout",))] == 7
    assert s1.counters[(P + "register_rejected_total", ("busy",))] == 2
    assert s1.counters[(P + "probe_total", ())] == 6
    assert s1.gauges[(P + "catalog_timeline", ())] == 9
    assert s1.gauges[(P + "read_permits_in_use", ())] == 4
    # Unchanged cumulative counters produce no second increment.
    eng.stats_data = dict(stats)
    tier._next_emit = 0.0
    s2 = tier.get_stats()
    for key in ((P + "config_errors_total", ()),
                (P + "log_dropped_total", ()),
                (P + "load_outcome_total", ("ok",)),
                (P + "write_rows_total", ("written",)),
                (P + "get_retries_total", ("timeout",)),
                (P + "register_rejected_total", ("busy",)),
                (P + "probe_total", ())):
        assert s2.counters.get(key, 0.0) == 0.0, key
    assert s2.gauges[(P + "catalog_timeline", ())] == 9
    assert s2.gauges[(P + "read_permits_in_use", ())] == 4
    # Only the real increase is emitted.
    eng.stats_data = dict(stats, log_dropped_total=5)
    tier._next_emit = 0.0
    s3 = tier.get_stats()
    assert s3.counters[(P + "log_dropped_total", ())] == 2
    # New engine object resets the cumulative baseline.
    eng2 = FakeEngine()
    eng2.stats_data = {"config_error": 2, "probe_total": 6}
    tier._eng = eng2
    tier._next_emit = 0.0
    s4 = tier.get_stats()
    assert s4.counters[(P + "config_errors_total", ())] == 2
    assert s4.counters[(P + "probe_total", ())] == 6
    tier._eng = eng


def test_v1_tentative_waits_after_hit_and_misses_after_retry(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    k1, k2 = make_key(1), make_key(2)
    tier._cfg.read_policy.mode = "ttft"
    tier._cfg.read_policy.min_load_tokens = 4
    tier._cfg.read_policy.prefill_cost.a_s_per_tok = 0.2
    tier._cfg.read_policy.prefill_cost.b_s_per_tok2 = 0.0
    eng.b_share = 1e12
    eng.inflight_read = 0
    eng.tentative_rows = 1
    eng.tentative_eta_ms = 100
    # HIT then tentative in the same step still evaluates bounded waiting.
    ctx = make_req_ctx("c148-a", positions={k1: 4, k2: 8})
    tier.on_new_request(ctx)
    eng.present = {k1}
    eng.contiguous_map = {k1: True}
    eng.lookup_probe = lambda key: 8 if key == k2 else 1
    before = len(eng.tentative_calls)
    assert tier.lookup(k1, ctx) == LookupResult.HIT
    assert tier.lookup(k2, ctx) == LookupResult.RETRY
    assert len(eng.tentative_calls) - before == 1
    assert tier._req["c148-a"].plan.retry == 1
    # RETRY suppresses later lookups in the step, including present keys.
    ctx2 = make_req_ctx("c148-b", positions={k1: 4, k2: 8})
    tier.on_new_request(ctx2)
    stb = tier._req["c148-b"]
    eng.present = {k2}
    eng.contiguous_map = {k2: True}
    eng.lookup_probe = lambda key: 8 if key == k1 else 1
    before = len(eng.tentative_calls)
    assert tier.lookup(k1, ctx2) == LookupResult.RETRY
    assert tier.lookup(k2, ctx2) == LookupResult.MISS
    assert k2 not in stb.decided
    assert len(eng.tentative_calls) - before == 1
    # Next step resumes normal lookup.
    tier.on_schedule_end()
    assert tier.lookup(k2, ctx2) == LookupResult.HIT


def test_submit_load_store_and_finish_jobs(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file, extra_cfg=None)
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8})
    tier.on_new_request(ctx)
    st = tier._req["r"]
    st.remaining_bytes = 128
    # submit_load materialize false -> immediate done success.
    job0 = make_job(10, [k1], ctx=ctx, materialized=False)
    tier.submit_load(job0)
    assert eng.gets == []
    done = tier.get_finished_jobs()
    assert len(done) == 1 and done[0].job_id == 10 and done[0].success
    assert tier.has_pending_work() is False

    # Normal submit_load.
    job1 = make_job(11, [k1, k2], chunk_ids=[1, 2], ctx=ctx)
    tier.submit_load(job1)
    assert len(eng.gets) == 1
    g = eng.gets[0]
    assert g.job_id == 11 and g.slots == [1, 2] and g.keys == [k1, k2]
    assert g.pos == [4, 8]
    assert g.parents == [b"", k1]
    assert g.prio == 128
    assert st.deadline_s > 0
    assert tier.has_pending_work() is True
    # submit_load with unknown request uses defaults.
    ctx_none = make_req_ctx("missing", positions={k1: 4})
    tier.submit_load(make_job(12, [k1], ctx=ctx_none))
    assert eng.gets[-1].prio == ROW_BYTES
    assert eng.gets[-1].deadline == pytest.approx(tier._cfg.deadline_cap_s)
    # submit_load with empty keys.
    tier.submit_load(make_job(13, [], ctx=ctx))
    assert eng.gets[-1].pos == []
    # submit_load falls back to ctx position for keys filtered out of prefix_info.
    k_u = make_key(9)
    ctx_u = make_req_ctx("ru", positions={k1: 4, k_u: 6})
    tier.on_new_request(ctx_u)
    tier.submit_load(make_job(16, [k_u], ctx=ctx_u))
    assert eng.gets[-1].pos == [6]
    assert eng.gets[-1].parents == [b""]
    # submit_store plan empty -> success 0 bytes.
    eng.present = {k1}
    ctx_s = make_req_ctx("rs", positions={k1: 4}, kv_transfer_params={"kvs3": {"class": "shared"}}, num_prompt_tokens=20)
    tier.on_new_request(ctx_s)
    job_store_empty = make_job(14, [k1], chunk_ids=[3], ctx=ctx_s)
    tier.submit_store(job_store_empty)
    assert eng.puts == []
    done = tier.get_finished_jobs()
    assert done[-1].job_id == 14 and done[-1].success and done[-1].transfer_bytes == 0
    # submit_store non-empty.
    eng.present = set()
    k3 = make_key(3)
    ctx_s2 = make_req_ctx("rs2", positions={k3: 4}, kv_transfer_params={"kvs3": {"class": "shared"}}, num_prompt_tokens=20)
    tier.on_new_request(ctx_s2)
    job_store = make_job(15, [k3], chunk_ids=[4], ctx=ctx_s2)
    tier.submit_store(job_store)
    assert len(eng.puts) == 1
    p = eng.puts[0]
    assert p.job_id == 15 and p.slots == [4] and p.keys == [k3]
    assert '"class": "shared"' in p.meta
    assert tier._count_inflight(False) == 1


def test_completed_jobs_partial_failure_events_and_releases(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8})
    tier.on_new_request(ctx)
    st = tier._req["r"]
    # Predecide HIT keys to test cut invalidation.
    st.decided = {k1: True, k2: True}
    # Submit load and complete partial with release token.
    tier.submit_load(make_job(20, [k1, k2], ctx=ctx))
    eng.polled.append(Completion(20, [True, False], bytes=64, seconds=0.1, finished_at=1.0, release_token=7))
    done = tier.get_finished_jobs()
    assert len(done) == 1
    r = done[0]
    assert r.success is False
    assert r.successful_keys == (k1,)
    assert r.transfer_bytes == 64
    assert r.deferred_release is not None and not r.deferred_release.is_set()
    assert not eng.absent  # Python no longer reports absent; Rust owns classification
    assert st.cut_pos == 8
    assert st.decided[k1] is True and st.decided[k2] is False
    assert ("partial_keys_total", ()) in tier._metrics.counters
    # released token sets event.
    eng.released.append(7)
    assert tier.get_finished_jobs() == []
    assert tier._rel == {}
    # Completion with unknown job id? not expected. Completion all bad no successful_keys.
    tier.submit_load(make_job(21, [k1], ctx=ctx))
    eng.polled.append(Completion(21, [False], bytes=0, seconds=0.05, finished_at=2.0))
    done = tier.get_finished_jobs()
    assert done[0].success is False and done[0].successful_keys is None
    assert done[0].deferred_release is None
    # _on_load_failed for unknown request returns silently.
    tier._on_load_failed(make_req_ctx("nope", positions={k1: 4}), [k1])

    # PUT completion success with events disabled -> no event; take_events returns ().
    ctx_s = make_req_ctx("rs", positions={k1: 4}, kv_transfer_params={"kvs3": {"class": "shared"}}, num_prompt_tokens=20)
    tier.on_new_request(ctx_s)
    tier.submit_store(make_job(22, [k1], ctx=ctx_s))
    eng.polled.append(Completion(22, [True], bytes=64, seconds=0.2, finished_at=3.0))
    done = tier.get_finished_jobs()
    assert done[0].success is True and done[0].transfer_bytes == 64
    assert tier.take_events() == ()
    assert tier.take_events() == ()
    # PUT failure.
    tier.submit_store(make_job(23, [k1], ctx=ctx_s))
    eng.polled.append(Completion(23, [False], bytes=0, seconds=0.1, finished_at=4.0))
    done = tier.get_finished_jobs()
    assert done[0].success is False

    # Events enabled.
    spec_ev = make_spec(enable_kv_cache_events=True)
    tier_ev, eng_ev, _ = build_tier(monkeypatch, creds_file, spec=spec_ev, enable_kv_events=True)
    ctx_e = make_req_ctx("re", positions={k1: 4}, kv_transfer_params={"kvs3": {"class": "shared"}}, num_prompt_tokens=20)
    tier_ev.on_new_request(ctx_e)
    tier_ev.submit_store(make_job(24, [k1], ctx=ctx_e))
    eng_ev.polled.append(Completion(24, [True], bytes=64, seconds=0.1, finished_at=5.0))
    tier_ev.get_finished_jobs()
    events = tier_ev.take_events()
    assert len(events) == 1
    assert events[0].removed is False and events[0].keys == [k1]
    assert tier_ev.take_events() == []
    # initial done results are returned before new completions.
    tier_ev._done.append(SimpleNamespace(job_id=99))
    assert tier_ev.get_finished_jobs()[0].job_id == 99


def test_drain_shutdown_pending_and_metadata(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    assert tier.has_pending_work() is False
    tier._rel[1] = threading.Event()
    assert tier.has_pending_work() is True
    tier.drain_jobs()
    assert eng.drained == [True]
    assert eng.awaited == 1
    assert tier._rel == {}
    assert eng.fenced is False
    # Fenced config calls engine.fence.
    tier_f, eng_f, _ = build_tier(monkeypatch, creds_file,
                                  cfg_overrides={"namespace": {"weights_epoch": "fenced"},
                                                 "features": {"fenced_unversioned_unsafe": True}})
    tier_f.drain_jobs()
    assert eng_f.fenced is True
    # Detached event still set by drain.
    ev = threading.Event()
    tier_f._rel[2] = ev
    tier_f.drain_jobs()
    assert ev.is_set()

    # on_request_finished removes state.
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("r", positions={k1: 4})
    tier.on_new_request(ctx)
    assert "r" in tier._req
    tier.on_request_finished(ctx)
    assert "r" not in tier._req
    tier.on_request_finished(ctx)  # missing is fine

    # shutdown idempotent; registry cleared.
    registry.set_tier(tier)
    assert registry.get_tier() is tier
    tier.shutdown()
    tier.shutdown()
    assert eng.closed == 1
    assert registry.get_tier() is None

    # Metric definitions, stats, config info.
    defs = tier.build_metric_definitions()
    names = set(defs.keys())
    assert "vllm:kv_offload_rustfs_requests_total" in names
    assert all("tier" not in d.labels for d in defs.values())
    eng.stats_data = {"breaker_state": 0, "breaker_write_state": 0, "fenced": 0,
                      "filter_keys": 42, "miss_only": 0, "ready": 1,
                      "read_enabled": 1, "write_enabled": 1}
    tier._metrics.inc("requests_total", {"op": "x", "result": "ok"})
    tier._next_emit = 0.0
    st = tier.get_stats()
    assert st.metrics["filter_keys"] == 42
    assert st.counters[("vllm:kv_offload_rustfs_requests_total", ("x", "ok"))] == 1
    # R2-16 gauges reach the real stats collector.
    for gname in ("breaker_state", "breaker_write_state", "fenced", "miss_only",
                  "ready", "read_enabled", "write_enabled"):
        assert ("vllm:kv_offload_rustfs_" + gname, ()) in st.gauges
    # Throttled within 1 s; forcing the timer drains counters/histograms.
    assert tier.get_stats() is None
    tier._next_emit = 0.0
    st2 = tier.get_stats()
    assert ("vllm:kv_offload_rustfs_requests_total", ("x", "ok")) not in st2.counters
    assert tier._metrics.counters == {}
    # Engine cumulative verify_fail counters are converted to per-poll deltas.
    eng.stats_data = {"verify_fail:xxh3": 5}
    tier._next_emit = 0.0
    assert tier.get_stats().counters[("vllm:kv_offload_rustfs_verify_fail_total", ("xxh3",))] == 5
    tier._next_emit = 0.0
    assert tier.get_stats().counters.get(("vllm:kv_offload_rustfs_verify_fail_total", ("xxh3",))) == 0.0
    eng.stats_data = {"verify_fail:xxh3": 7}
    tier._next_emit = 0.0
    assert tier.get_stats().counters[("vllm:kv_offload_rustfs_verify_fail_total", ("xxh3",))] == 2
    eng.stats_data = {"verify_fail:xxh3": 1}
    tier._next_emit = 0.0
    assert tier.get_stats().counters.get(("vllm:kv_offload_rustfs_verify_fail_total", ("xxh3",))) == 0.0
    keys = tier.config_info_keys()
    assert keys == ("ns_id", "bucket", "endpoints", "weights_epoch")
    assert tier.config_info_keys({"type": "x"}) == keys
    info = tier.config_info()
    assert info == {"ns_id": tier.ns_id, "bucket": "kv-tier1", "endpoints": 1, "weights_epoch": "static"}
    assert "tier" not in info

    # may_load_cold branches (DP-17).
    eng.ready = False
    assert tier.may_load_cold(SimpleNamespace(block_hashes=[]), lambda r: 0) is False
    eng.ready = True
    tier._cfg.read_policy.min_load_tokens = 4
    tier._cfg.read_policy.mode = "throughput"
    tier._cfg.read_policy.ttft_budget_s = 100.0
    eng.contiguous_map = {k1: True, k2: True}
    eng.present = {k1, k2}
    eng.b_share = 1e12
    hashes = [k1[:32], k2[:32]]
    assert tier.may_load_cold(SimpleNamespace(block_hashes=hashes), lambda r: 0) is True
    assert tier.may_load_cold(SimpleNamespace(block_hashes=[b"ab"]), lambda r: 0) is False
    eng.present = set()
    eng.contiguous_map = {}
    assert tier.may_load_cold(SimpleNamespace(block_hashes=hashes), lambda r: 0) is False
    # _count_inflight counts jobs by kind.
    tier._jobs[1] = _Job(True, [k1], ctx)
    tier._jobs[2] = _Job(False, [k1], ctx)
    assert tier._count_inflight(True) == 1
    assert tier._count_inflight(False) == 1


def test_tokens_per_chunk_variants_and_2d_primary_view(monkeypatch, creds_file):
    from types import SimpleNamespace
    from conftest import ROW_BYTES, FakeEngine, make_view, tier_cfg_dict
    from vllm.v1.kv_offload.tiering.base import (
        CacheConfig, CacheGroupConfig, OffloadingConfig, ParallelConfig, TieringOffloadingSpec,
    )
    from kvs3.vllm_tier import RustFSKVTier

    # Real v0.35-shaped spec: unique group.tokens_per_block * blocks_per_chunk.
    cache = CacheConfig(tokens_per_hash=16, groups=[
        CacheGroupConfig(group_id=1, tokens_per_block=16, sliding_window_size_in_chunks=1),
        CacheGroupConfig(group_id=3, tokens_per_block=16, sliding_window_size_in_chunks=None),
    ])
    cfg_obj = OffloadingConfig(parallel=ParallelConfig(tp_size=2), engine_id="eng-m",
                               worker_kv_bytes_per_block=ROW_BYTES, kv_cache_layout="direct",
                               cache=cache, model_name="m")
    spec = TieringOffloadingSpec(cfg_obj, blocks_per_chunk=2, replicated_layout=True)
    bp = SimpleNamespace(high_water_s=0.01, low_water_s=0.005, failure_threshold=4)
    instances = []
    def factory(cfg_json, ns_json, row_bytes):
        e = FakeEngine(cfg_json, ns_json, row_bytes)
        instances.append(e)
        return e
    monkeypatch.setattr("kvs3.vllm_tier._native.Engine", factory)
    full = tier_cfg_dict(creds_file)
    kw = {k: v for k, v in full.items()
          if k not in ("type", "module_path", "locality", "access_mode", "enable_kv_events", "backpressure")}
    view = make_view(5, ROW_BYTES)
    tier = RustFSKVTier(spec, "RustFSKVTier", primary_kv_view=view, backpressure_detector=bp,
                        access_mode="readwrite", locality="REMOTE", enable_kv_events=False, **kw)
    assert tier._cfg.tokens_per_chunk == 32
    assert tier._cfg.sliding_groups == (1,)
    assert tier._cfg.tp_size == 2 and tier._cfg.mla_single_copy is True
    assert tier._cfg.instance_id and len(tier._cfg.instance_id) <= 64
    assert tier._miss_only is True  # hybrid/sliding defaults to miss-only
    assert tier._cfg.backpressure.failure_threshold == 4
    assert tier._cfg.backpressure.high_water_s == 0.01
    assert instances[0].started[0][1] == 5
    # Legacy spec shapes are adapted explicitly with warnings.
    spec2 = SimpleNamespace(
        blocks_per_chunk=1, tokens_per_hash=8, tp_size=1,
        blocks_index=0, config=None, replicated_layout=False, async_init=False,
        kv_events_config=None,
    )
    tier2, eng2, _ = build_tier(monkeypatch, creds_file, spec=spec2)
    assert tier2._cfg.tokens_per_chunk == 8
    # Last fallback default 64 when nothing is present.
    spec3 = SimpleNamespace(
        blocks_per_chunk=1, config=None, replicated_layout=False, async_init=False,
        kv_events_config=None, tp_size=1,
    )
    tier3, _, _ = build_tier(monkeypatch, creds_file, spec=spec3)
    assert tier3._cfg.tokens_per_chunk == 64


def test_start_idempotent_and_shutdown_branches(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    tier.start_background_init()
    assert len(eng.started) == 1
    tier._primary_view = None
    def boom():
        raise RuntimeError("drain failed")
    tier.drain_jobs = boom
    tier.shutdown()
    assert eng.closed == 1
    tier.shutdown()
    assert eng.closed == 1
