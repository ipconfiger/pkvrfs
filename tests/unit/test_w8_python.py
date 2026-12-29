"""W8 Python checks: prefetch window, off-thread env flag, metric definition cache."""
import kvs3.metrics as km
from kvs3.vllm_tier import (
    RustFSKVTier,
    _off_thread_polling_default,
    _parse_off_thread_env,
)
from vllm.v1.kv_offload.base import LookupResult
from conftest import (
    FakeEngine,
    build_tier,
    make_key,
    make_req_ctx,
    unpack_keys,
)


class PrefetchEngine(FakeEngine):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.prefetches = []
        self.cleared = []

    def submit_prefetch(self, req_id, keys_blob, key_offsets, parents_blob, parent_offsets):
        self.prefetches.append((
            req_id,
            unpack_keys(keys_blob, key_offsets),
            unpack_keys(parents_blob, parent_offsets),
        ))

    def clear_prefetch(self, req_id):
        self.cleared.append(req_id)


def _prefetch_tier(monkeypatch, creds_file, engine_cls, window):
    return build_tier(
        monkeypatch,
        creds_file,
        engine_cls=engine_cls,
        cfg_overrides={"read_policy": {
            "mode": "throughput",
            "ttft_budget_s": 100.0,
            "prefetch_window": window,
        }, "features": {"prefetch_unsafe": True}},
    )


def _prepare_hit(eng, keys):
    eng.present = set(keys)
    eng.contiguous_map = {k: True for k in keys}
    eng.b_share = 1e12
    eng.inflight_read = 0


def test_prefetch_window_bounded_dedup_and_edges(monkeypatch, creds_file):
    tier, eng, _ = _prefetch_tier(monkeypatch, creds_file, PrefetchEngine, 2)
    k1, k2, k3, k4 = (make_key(i) for i in (1, 2, 3, 4))
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8, k3: 12, k4: 16})
    tier.on_new_request(ctx)
    _prepare_hit(eng, [k1, k2, k3, k4])

    assert tier.lookup(k1, ctx) == LookupResult.HIT
    assert eng.prefetches == [("r", [k2, k3], [k1, k2])]
    # Repeated lookup of the same key does not resubmit already prefetched keys.
    assert tier.lookup(k1, ctx) == LookupResult.HIT
    assert eng.prefetches == [("r", [k2, k3], [k1, k2])]
    # A later key advances the window but skips already submitted keys.
    assert tier.lookup(k2, ctx) == LookupResult.HIT
    assert eng.prefetches[-1] == ("r", [k4], [k3])
    # Last key in the prefix has no next keys.
    assert tier.lookup(k4, ctx) == LookupResult.HIT
    assert len(eng.prefetches) == 2
    # Key outside the ordered prefix has no index -> no prefetch.
    k9 = make_key(9)
    ctx2 = make_req_ctx("r2", positions={k1: 4, k9: 6})
    tier.on_new_request(ctx2)
    st2 = tier._req["r2"]
    st2.admitted = True
    _prepare_hit(eng, [k1, k9])
    assert tier.lookup(k9, ctx2) == LookupResult.HIT
    assert len(eng.prefetches) == 2
    # Empty prefix order boundary.
    ctx3 = make_req_ctx("r3")
    tier.on_new_request(ctx3)
    tier._req["r3"].admitted = True
    eng.present = {k1}
    assert tier.lookup(k1, ctx3) == LookupResult.HIT
    assert len(eng.prefetches) == 2
    # Multi-group prefixes: first key of a group has no parent -> b"".
    g0a, g1a, g0b = make_key(1, group=0), make_key(1, group=1), make_key(2, group=0)
    ctx4 = make_req_ctx("r4", positions={g0a: 4, g1a: 4, g0b: 8})
    tier.on_new_request(ctx4)
    _prepare_hit(eng, [g0a, g1a, g0b])
    assert tier.lookup(g0a, ctx4) == LookupResult.HIT
    assert eng.prefetches[-1] == ("r4", [g1a, g0b], [b"", g0a])

    tier.on_request_finished(ctx)
    assert "r" not in tier._prefetched
    assert eng.cleared == ["r"]


def test_prefetch_window_zero_and_missing_engine_method(monkeypatch, creds_file):
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("rz", positions={k1: 4, k2: 8})
    # window = 0: never calls submit_prefetch.
    tier0, eng0, _ = _prefetch_tier(monkeypatch, creds_file, PrefetchEngine, 0)
    tier0.on_new_request(ctx)
    _prepare_hit(eng0, [k1, k2])
    assert tier0.lookup(k1, ctx) == LookupResult.HIT
    assert eng0.prefetches == []
    # Older engine / mock without submit_prefetch attribute: safe fallback.
    tier1, eng1, _ = _prefetch_tier(monkeypatch, creds_file, FakeEngine, 2)
    tier1.on_new_request(ctx)
    _prepare_hit(eng1, [k1, k2])
    assert tier1.lookup(k1, ctx) == LookupResult.HIT
    assert not hasattr(eng1, "submit_prefetch")


def test_off_thread_polling_env_helper(monkeypatch):
    for truthy in ("1", "true", "TRUE", "On", " on "):
        assert _parse_off_thread_env(truthy) is True
    for falsy in (None, "", "0", "false", "off", "maybe"):
        assert _parse_off_thread_env(falsy) is False
    monkeypatch.delenv("KVS3_OFF_THREAD_POLLING", raising=False)
    assert _off_thread_polling_default() is False
    monkeypatch.setenv("KVS3_OFF_THREAD_POLLING", "TRUE")
    assert _off_thread_polling_default() is True
    assert isinstance(RustFSKVTier.tolerates_off_thread_polling, bool)


def test_metric_definitions_are_cached_copies(monkeypatch):
    a = km.build_metric_definitions()
    b = km.build_metric_definitions()
    assert a == b
    assert a is not b
    assert all(a[i] is km._DEFS_BY_NAME[d.name] for i, d in enumerate(a))
    a.pop()
    assert len(km.build_metric_definitions()) == len(km._METRIC_DEFS)

    # _fill_real_stats reads the cached map and never calls build_metric_definitions.
    def fail_build():
        raise AssertionError("build_metric_definitions should not be called")

    monkeypatch.setattr(km, "build_metric_definitions", fail_build)

    class Stats:
        def __init__(self):
            self.counters = {}
            self.gauges = {}
            self.hists = []

        def increase_counter(self, name, value, labelvalues=()):
            self.counters[(name, labelvalues)] = value

        def set_gauge(self, name, value, labelvalues=()):
            self.gauges[(name, labelvalues)] = value

        def observe_histogram(self, name, value, labelvalues=()):
            self.hists.append((name, value, labelvalues))

    m = km.Metrics()
    m.inc("requests_total", {"op": "get", "result": "ok"})
    m.set_gauge("filter_keys", None, 3)
    m.observe("request_seconds", {"op": "get"}, 0.25)
    st = Stats()
    km._fill_real_stats(st, m, {"filter_keys": 9, "verify_fail:xxh3": 1, "bool": True})
    assert st.counters[("vllm:kv_offload_rustfs_requests_total", ("get", "ok"))] == 1
    assert st.gauges[("vllm:kv_offload_rustfs_filter_keys", ())] == 9
    assert st.hists == [("vllm:kv_offload_rustfs_request_seconds", 0.25, ("get",))]


def test_vllm_metric_definitions_and_imports_cached(monkeypatch):
    km._vllm_metric_definitions_cached.cache_clear()
    calls = []

    class FakeMeta:
        def __init__(self, documentation, labelnames=()):
            self.documentation = documentation
            self.labelnames = labelnames

    def loader():
        calls.append(1)
        return (FakeMeta, FakeMeta, FakeMeta)

    monkeypatch.setattr(km, "_load_metadata_classes", loader)
    a = km.vllm_metric_definitions({"x": 1})
    b = km.vllm_metric_definitions()
    assert len(calls) == 1
    assert a == b
    assert a["vllm:kv_offload_rustfs_requests_total"].labelnames == ("op", "result")
    a.clear()
    assert km.vllm_metric_definitions()
    assert len(calls) == 1

    km._import_cached.cache_clear()
    mod_a = km._import_cached("vllm.v1.kv_offload.base", km.importlib.import_module)
    mod_b = km._import_cached("vllm.v1.kv_offload.base", km.importlib.import_module)
    assert mod_a is mod_b
    assert km._import_cached.cache_info().hits >= 1
