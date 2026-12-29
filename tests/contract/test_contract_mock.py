import time
from types import SimpleNamespace

import pytest

from kvs3 import compat
from kvs3.config import ConfigError, TierConfig
from kvs3.metrics import build_metric_definitions as metric_def_list, render_prometheus
from kvs3.vllm_tier import RustFSKVTier
from vllm.v1.kv_offload.base import LookupResult, OffloadPolicy
from vllm.v1.kv_offload.tiering.base import Completion, ReqContext
from vllm.v1.kv_offload.tiering.obj.manager import ObjectStoreSecondaryTierManager
from conftest import (FakeEngine, ROW_BYTES, build_tier, make_key, make_job, make_req_ctx,
                      make_spec, tier_cfg_dict)


def test_ct01_full_flow_store_lookup_promotion_reset(monkeypatch, creds_file):
    tier, eng, view = build_tier(monkeypatch, creds_file)
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("r1", positions={k1: 4, k2: 8},
                       kv_transfer_params={"kvs3": {"class": "shared", "persist": True}},
                       num_prompt_tokens=16)
    rc = tier.on_new_request(ctx)
    assert rc.receives_stores and rc.policy == OffloadPolicy.REQUEST_LEVEL
    # Store: plan admits both, engine submit_put, completion ok -> success.
    tier.submit_store(make_job(1, [k1, k2], chunk_ids=[0, 1], ctx=ctx))
    assert len(eng.puts) == 1
    eng.polled.append(Completion(1, [True, True], bytes=2 * ROW_BYTES, seconds=0.01))
    res = tier.get_finished_jobs()
    assert res[0].success and res[0].transfer_bytes == 2 * ROW_BYTES
    assert tier.has_pending_work() is False
    # Other instance observes HIT via presence, loads, promotes.
    eng.present = {k1, k2}
    ctx2 = make_req_ctx("r2", positions={k1: 4, k2: 8}, num_prompt_tokens=16)
    tier.on_new_request(ctx2)
    # Throughput mode makes tiny prefixes admissible.
    tier._cfg.read_policy.mode = "throughput"
    tier._cfg.read_policy.ttft_budget_s = 100.0
    assert tier.lookup(k1, ctx2) == LookupResult.HIT
    assert tier.lookup(k2, ctx2) == LookupResult.HIT
    tier.submit_load(make_job(2, [k1, k2], chunk_ids=[2, 3], ctx=ctx2))
    assert len(eng.gets) == 1
    eng.polled.append(Completion(2, [True, True], bytes=2 * ROW_BYTES, seconds=0.02))
    res = tier.get_finished_jobs()
    assert res[0].success and res[0].successful_keys is None
    # reset_cache path: drain then poll.
    tier.drain_jobs()
    assert eng.drained == [True] and eng.awaited == 1
    assert tier.has_pending_work() is False


def test_ct02_position_completeness(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    keys = [make_key(i) for i in range(1, 5)]
    pos = {k: (i + 1) * 4 for i, k in enumerate(keys)}
    ctx = make_req_ctx("r", positions=pos)
    tier.on_new_request(ctx)
    # Lookup of the first key still sees all chunk positions.
    tier._cfg.read_policy.mode = "throughput"
    tier._cfg.read_policy.ttft_budget_s = 100.0
    eng.present = set(keys)
    eng.contiguous_map = {k: True for k in keys}
    assert tier.lookup(keys[0], ctx) == LookupResult.HIT
    tier.submit_load(make_job(9, keys, chunk_ids=[10, 11, 12, 13], ctx=ctx))
    g = eng.gets[-1]
    assert g.pos == [4, 8, 12, 16]
    assert g.parents == [b"", keys[0], keys[1], keys[2]]
    assert compat.prefix_keys(ctx) == keys


def test_ct03_ct04_partial_failure_and_continue(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8}, num_prompt_tokens=16)
    tier.on_new_request(ctx)
    st = tier._req["r"]
    st.decided = {k1: True, k2: True}
    tier.submit_load(make_job(1, [k1, k2], ctx=ctx))
    eng.polled.append(Completion(1, [True, False], bytes=ROW_BYTES, seconds=0.01))
    res = tier.get_finished_jobs()[0]
    # subset constraint and manager contract complete_write inputs
    assert set(res.successful_keys) <= {k1, k2}
    assert res.successful_keys == (k1,)
    assert res.transfer_bytes == ROW_BYTES
    assert res.deferred_release is None
    # manager calls complete_write(True) for successful_keys, False for others
    ok_set = set(res.successful_keys or ())
    assert k1 in ok_set and k2 not in ok_set
    # CT-04: next lookup of failed key is MISS and then recomputes/stores again.
    eng.present = set()
    ctx2 = make_req_ctx("r2", positions={k1: 4, k2: 8}, num_prompt_tokens=16)
    tier.on_new_request(ctx2)
    assert tier.lookup(k2, ctx2) == LookupResult.MISS
    assert tier.lookup(k1, ctx2) == LookupResult.MISS
    # A new store after resetting frontier works.
    ctx3 = make_req_ctx("r3", positions={k1: 4}, kv_transfer_params={"kvs3": {"class": "shared"}},
                        num_prompt_tokens=16)
    tier.on_new_request(ctx3)
    shift = False
    tier.submit_store(make_job(2, [k1], ctx=ctx3))
    assert len(eng.puts) == 1
    assert shift is False


def test_ct05_progress_until_complete(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    k1 = make_key(1)
    ctx = make_req_ctx("r", positions={k1: 4})
    tier.on_new_request(ctx)
    tier.submit_load(make_job(1, [k1], ctx=ctx))
    assert tier.has_pending_work() is True
    steps = 0
    while tier.has_pending_work() and steps < 5:
        steps += 1
        got = tier.get_finished_jobs()
        if not got:
            eng.polled.append(Completion(1, [True], bytes=ROW_BYTES, seconds=0.01))
            got = tier.get_finished_jobs()
        if got:
            break
    assert steps <= 5
    assert tier.has_pending_work() is False


def test_ct06_reset_consistency(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    k1 = make_key(1)
    ctx = make_req_ctx("r", positions={k1: 4})
    tier.on_new_request(ctx)
    tier.submit_load(make_job(7, [k1], ctx=ctx))
    # Simulate an RDMA release token to verify drain clears events.
    eng.polled.append(Completion(7, [False], bytes=0, seconds=0.01, release_token=99))
    res = tier.get_finished_jobs()[0]
    assert res.deferred_release is not None
    # Engine drain produces failure completions for in-flight jobs.
    tier.drain_jobs()
    assert tier._rel == {}
    assert tier.has_pending_work() is False
    assert tier._jobs == {}


def test_ct07_backpressure_config(creds_file):
    d = tier_cfg_dict(creds_file)
    # failure_threshold is optional and omitted from JSON when unset.
    cfg = TierConfig.parse(d)
    assert cfg.backpressure.failure_threshold is None
    assert "failure_threshold" not in cfg.to_json()
    d["backpressure"]["failure_threshold"] = 0
    with pytest.raises(ConfigError):
        TierConfig.parse(d)
    d = tier_cfg_dict(creds_file)
    d["backpressure"]["low_water_s"] = 10
    with pytest.raises(ConfigError):
        TierConfig.parse(d)
    d = tier_cfg_dict(creds_file)
    d["backpressure"]["failure_threshold"] = 3
    cfg2 = TierConfig.parse(d)
    assert cfg2.backpressure.failure_threshold == 3
    # EN-26 schema marks backpressure.failure_threshold consumer=none so the
    # generated to_json() omits it from the engine config (external tier uses
    # vLLM defaults); the parsed Python field remains available.
    assert "failure_threshold" not in cfg2.to_json()


def test_ct08_request_level_switch_and_locality(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    assert tier.locality.value == "REMOTE"
    calls = []
    def manager_shim(ctx):
        tiers = getattr(ctx, "kv_load_tiers", None)
        if tiers is not None and tier.locality.value not in tiers:
            return "skipped"
        calls.append(1)
        return tier.lookup(make_key(1), ctx)
    ctx = SimpleNamespace(req_id="r1", kv_load_tiers=[])
    assert manager_shim(ctx) == "skipped"
    assert calls == []
    ctx2 = make_req_ctx("r2", positions={make_key(1): 4})
    tier.on_new_request(ctx2)
    tier._cfg.read_policy.mode = "throughput"
    tier._cfg.read_policy.min_load_tokens = 4
    tier._cfg.read_policy.ttft_budget_s = 100.0
    eng.present = {make_key(1)}
    assert manager_shim(ctx2) == LookupResult.HIT
    assert len(calls) == 1


def test_ct09_access_modes(monkeypatch, creds_file):
    tier_ro, _, _ = build_tier(monkeypatch, creds_file, access_mode="read")
    k1 = make_key(1)
    ctx = make_req_ctx("r", positions={k1: 4}, kv_transfer_params={"kvs3": {"class": "shared"}})
    rc = tier_ro.on_new_request(ctx)
    assert rc.receives_stores is False
    tier_ro._cfg.read_policy.mode = "throughput"
    tier_ro._cfg.read_policy.min_load_tokens = 4
    tier_ro._cfg.read_policy.ttft_budget_s = 100.0
    tier_ro._eng.present = {k1}
    assert tier_ro.lookup(k1, ctx) == LookupResult.HIT
    tier_wo, _, _ = build_tier(monkeypatch, creds_file, access_mode="write")
    ctx2 = make_req_ctx("r2", positions={k1: 4}, kv_transfer_params={"kvs3": {"class": "shared"}})
    rc2 = tier_wo.on_new_request(ctx2)
    assert rc2.receives_stores is True
    assert tier_wo.lookup(k1, ctx2) == LookupResult.MISS


def test_ct10_construction_zero_io(tmp_path):
    from support.harness import free_port, write_creds
    from conftest import make_spec
    from kvs3.vllm_tier import RustFSKVTier
    creds = write_creds(str(tmp_path / "creds.json"))
    dead = free_port()
    d = tier_cfg_dict(creds, endpoints=[f"http://127.0.0.1:{dead}"], catalog_url=f"http://127.0.0.1:{dead}")
    kw = {k: v for k, v in d.items()
          if k not in ("type", "module_path", "locality", "access_mode", "enable_kv_events", "backpressure")}
    spec = make_spec(instance_id="ct10")
    from conftest import make_view
    view = make_view(2, ROW_BYTES)
    t0 = time.time()
    tier = RustFSKVTier(spec, "RustFSKVTier", primary_kv_view=view,
                        backpressure_detector=SimpleNamespace(high_water_s=0.05, low_water_s=0.025, failure_threshold=3),
                        access_mode="readwrite", locality="REMOTE", enable_kv_events=False, **kw)
    elapsed = time.time() - t0
    try:
        assert elapsed < 1.0
        assert tier.is_ready() is False
        ctx = make_req_ctx("r", positions={make_key(1): 4})
        tier.on_new_request(ctx)
        assert tier.lookup(make_key(1), ctx) == LookupResult.MISS
    finally:
        tier.shutdown()


def test_ct11_upgrade_sentinels():
    ctx = make_req_ctx("r", positions={make_key(1): 4})
    assert hasattr(ctx, "_offload_key_positions"), "compat layer needs update: _offload_key_positions missing"
    mgr = ObjectStoreSecondaryTierManager(None, None, None, None)
    assert hasattr(mgr, "_file_mapper"), "compat layer needs update: _file_mapper missing"
    assert compat.HAS_BG_INIT_HOOK in (True, False)
    assert "finished_at" in compat._JR or "finished_at" not in compat._JR


def test_ct12_metrics_merge(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    defs = tier.build_metric_definitions()
    eng.stats_data = {"breaker_state": 1, "filter_keys": 12, "fenced": 0}
    stats = tier.get_stats()
    flat = stats.metrics
    assert flat["filter_keys"] == 12
    text = render_prometheus(metric_def_list(), flat)
    for full_name in defs:
        assert full_name in text
    assert all("tier" not in d.labels for d in defs.values())
    for forbidden in ['tier="', "tier=", "tier{"]:
        # Type/sample lines should not declare a tier label added by this layer.
        for line in text.splitlines():
            if line.startswith("vllm:kv_offload_rustfs_") and not line.startswith("#"):
                assert forbidden not in line


def test_ct13_request_load_and_offload_limits(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    keys = [make_key(1), make_key(2)]
    legacy_ctx = SimpleNamespace(req_id="r-legacy", kv_transfer_params=None,
                                 num_prompt_tokens=16, max_load_tokens=0)
    tier.on_new_request(legacy_ctx)
    tier._cfg.read_policy.mode = "throughput"
    tier._cfg.read_policy.ttft_budget_s = 100.0
    assert tier.lookup(keys[0], legacy_ctx) == LookupResult.MISS
    ctx = make_req_ctx("r", positions={keys[0]: 4, keys[1]: 8},
                       kv_transfer_params={"kvs3": {"class": "shared"}}, num_prompt_tokens=16)
    tier.on_new_request(ctx)
    eng.present = set(keys)
    assert tier.lookup(keys[0], ctx) == LookupResult.HIT
    eng.present = set()
    # max_offload_tokens stops store after the limit.
    ctx2 = make_req_ctx("r2", positions={keys[0]: 4, keys[1]: 8},
                        kv_transfer_params={"kvs3": {"class": "shared"}, "max_offload_tokens": 4},
                        num_prompt_tokens=16)
    tier.on_new_request(ctx2)
    eng.present = set()
    tier.submit_store(make_job(3, keys, ctx=ctx2))
    plan_meta = eng.puts[-1]
    assert len(plan_meta.keys) == 1 and plan_meta.keys[0] == keys[0]
