"""W8/R5.1 Python checks: prefetch removal, off-thread env flag, metric defs."""
import pytest

import kvs3.metrics as km
from kvs3.config import ConfigError, TierConfig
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
    tier_cfg_dict,
)


def test_prefetch_removed_config_and_attributes(monkeypatch, creds_file):
    from kvs3 import _native, features as F
    with pytest.raises(ConfigError) as ei:
        TierConfig.parse(tier_cfg_dict(creds_file, read_policy={"prefetch_window": 2}))
    assert "removed" in str(ei.value)
    assert "prefetch_unsafe" not in F.REGISTRY
    assert "prefetch_unsafe" not in F.markdown()
    notes: list[F.Note] = []
    F.parse_features({"prefetch_unsafe": True}, notes)
    assert any(n.kind == "unknown" and n.path == "features.prefetch_unsafe" for n in notes)
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    assert not hasattr(tier, "_maybe_prefetch")
    assert not hasattr(tier, "_prefetched")
    assert not hasattr(tier, "likely_cold_hit")
    assert not hasattr(eng, "submit_prefetch")
    engine_cls = getattr(_native, "Engine", None)
    assert engine_cls is not None
    assert not hasattr(engine_cls, "submit_prefetch")
    assert not hasattr(engine_cls, "clear_prefetch")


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
    with pytest.raises(AssertionError):
        km._fill_real_stats(Stats(), m, {"unknown_engine_metric": 1})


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
