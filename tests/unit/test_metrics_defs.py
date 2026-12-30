"""Metric definition checks for newly added engine stats keys."""
from kvs3.metrics import build_metric_definitions, delta_engine_stats, _fill_real_stats


def test_new_engine_stats_metrics_are_gauges():
    defs = build_metric_definitions()
    names = [d.name for d in defs]
    assert len(names) == len(set(names))
    by_name = {d.name: d for d in defs}
    new = [
        "write_budget_denied",
        "write_budget_refunded_bytes",
        "write_budget_enforced",
        "write_durability_temp",
        "presence_adds_len",
        "presence_removes_len",
        "dropped_publishes",
        "dropped_publishes_stale_ns",
        "dropped_publishes_queue_full",
    ]
    for name in new:
        assert name in by_name
        assert by_name[name].type == "gauge"
        assert by_name[name].labels == ()
    # Counters register under their base name in prometheus_client; ensure no
    # new gauge collides with a counter base name.
    counter_bases = {d.name[:-len("_total")] for d in defs if d.type == "counter" and d.name.endswith("_total")}
    assert not (set(new) & counter_bases)


def test_prefetch_removed_and_rdma_degrade_metrics():
    defs = build_metric_definitions()
    names = [d.name for d in defs]
    assert len(names) == len(set(names))
    by_name = {d.name: d for d in defs}
    for removed in ("prefetch_requests", "prefetch_hits", "prefetch_drops"):
        assert removed not in by_name
    new = [
        "rdma_degraded",
        "read_admission_total",
        "tentative_total",
        "tentative_wait_seconds",
        "method_seconds",
        "object_seconds",
        "write_rows_total",
        "cold_hit_requests_total",
    ]
    for name in new:
        assert name in by_name
        assert by_name[name].help
    assert by_name["rdma_degraded"].type == "gauge"
    assert by_name["read_admission_total"].type == "counter"
    assert by_name["tentative_total"].type == "counter"
    assert by_name["tentative_wait_seconds"].type == "histogram"
    assert by_name["method_seconds"].type == "histogram"
    assert by_name["object_seconds"].type == "histogram"
    assert by_name["write_rows_total"].type == "counter"
    assert by_name["cold_hit_requests_total"].type == "counter"
    # No gauge (new or existing) may collide with a counter base name, which
    # prometheus_client registers as the counter's own base name.
    counter_bases = {
        d.name[:-len("_total")]
        for d in defs
        if d.type == "counter" and d.name.endswith("_total")
    }
    gauge_names = {d.name for d in defs if d.type == "gauge"}
    assert not (set(new) & counter_bases)
    assert not (gauge_names & counter_bases)


def test_write_amplification_and_durability_metrics_are_gauges():
    defs = build_metric_definitions()
    names = [d.name for d in defs]
    assert len(names) == len(set(names))
    by_name = {d.name: d for d in defs}
    new = [
        "put_attempts",
        "put_attempt_bytes",
        "put_orphan_bytes",
        "put_physical_wa",
        "put_temp_objects",
        "put_durable_objects",
    ]
    for name in new:
        assert name in by_name
        assert by_name[name].type == "gauge"
        assert by_name[name].labels == ()
        assert by_name[name].help
    counter_bases = {
        d.name[:-len("_total")]
        for d in defs
        if d.type == "counter" and d.name.endswith("_total")
    }
    gauge_names = {d.name for d in defs if d.type == "gauge"}
    assert not (set(new) & counter_bases)
    assert not (gauge_names & counter_bases)


def test_segment_metrics_are_unique_gauges():
    defs = build_metric_definitions()
    names = [d.name for d in defs]
    assert len(names) == len(set(names))
    by_name = {d.name: d for d in defs}
    segment = [
        "put_seg_objects",
        "put_seg_chunks",
        "put_seg_fallbacks",
        "get_seg_requests",
        "get_seg_chunks",
        "get_seg_range_ignored",
        "get_seg_map_fail",
    ]
    for name in segment:
        assert name in by_name
        assert by_name[name].type == "gauge"
        assert by_name[name].labels == ()
        assert by_name[name].help
    counter_bases = {
        d.name[:-len("_total")]
        for d in defs
        if d.type == "counter" and d.name.endswith("_total")
    }
    gauge_names = {d.name for d in defs if d.type == "gauge"}
    assert not (set(segment) & counter_bases)
    assert not (gauge_names & counter_bases)


def test_all_engine_stats_keys_are_registered():
    """Every key emitted by EngineInner::stats_map must be handled by _fill_real_stats."""
    import re
    from pathlib import Path

    from kvs3.metrics import _fill_real_stats

    src = (Path(__file__).resolve().parents[2] / "crates/kvs3-engine/src/lib.rs").read_text()
    body = src[src.index("pub(crate) fn stats_map"):src.index("/// Per-boot random 16 hex chars")]
    keys = set(re.findall(r'map\.insert\(\s*"([a-zA-Z0-9_]+)"', body))
    for pref in re.findall(r'map\.insert\(\s*format!\("([a-zA-Z0-9_]+):', body):
        keys.add(pref + ":label")
    if "verify_fail:" in body:
        keys.add("verify_fail:label")
    assert {"catalog_timeline", "publish_replayed_total", "presence_hold_us_max"} <= keys

    class _Stats:
        def __init__(self):
            self.calls = []

        def increase_counter(self, name, value, labels):
            self.calls.append(("c", name, value, labels))

        def set_gauge(self, name, value, labels):
            self.calls.append(("g", name, value, labels))

        def observe_histogram(self, name, value, labels):
            self.calls.append(("h", name, value, labels))

    class _EmptyMetrics:
        counters = {}
        gauges = {}
        histograms = {}

    stats = _Stats()
    _fill_real_stats(stats, _EmptyMetrics(), {k: 1.0 for k in keys})
    assert stats.calls


def test_c051_cumulative_delta_allowlist_and_alias_dedupe():
    engine = {
        "config_error": 2,
        "numa_bind_failures": 1,
        "log_dropped_total": 3,
        "verify_fail:xxh3": 4,
        "load_outcome_total:ok": 5,
        "write_rows_total:written": 6,
        "register_rejected_total:busy": 7,
        "register_rejected:busy": 7,
        "get_retries_total:timeout": 8,
        "probe_total": 9,
        "congested_total": 10,
        "panics_total": 11,
        "poisoned_total": 12,
        "prefault_forced": 13,
        "publish_replayed_total": 14,
        "dropped_publishes": 15,
        "slot_conflict": 16,
        "retry_denied": 17,
        # Gauges must pass through unchanged on every scrape.
        "read_permits_in_use": 20,
        "catalog_timeline": 21,
        "mac_enabled": 1,
        "would_eject": 22,
        "presence_hold_us_max": 23,
        "prefault_forced": 24,
        "dropped_publishes": 25,
    }
    base: dict[str, float] = {}
    first = delta_engine_stats(engine, base)
    for key in engine:
        if key.startswith("register_rejected:") and not key.startswith("register_rejected_total:"):
            assert first[key] == 7.0
        elif key in ("read_permits_in_use", "catalog_timeline", "mac_enabled",
                     "would_eject", "presence_hold_us_max",
                     "prefault_forced", "dropped_publishes"):
            assert first[key] == engine[key]
        else:
            assert first[key] == engine[key], key
    second = delta_engine_stats(engine, base)
    for key, value in second.items():
        if key in ("read_permits_in_use", "catalog_timeline", "mac_enabled",
                   "would_eject", "presence_hold_us_max",
                   "prefault_forced", "dropped_publishes"):
            assert value == engine[key], key
        else:
            assert value == 0.0, (key, value)
    # Negative deltas clamp to 0 and rebase.
    engine["log_dropped_total"] = 1
    third = delta_engine_stats(engine, base)
    assert third["log_dropped_total"] == 0.0
    assert base["log_dropped_total"] == 1.0
    # Dedupe register_rejected alias in real stats filling.
    class _Stats:
        def __init__(self):
            self.counters = {}
            self.gauges = {}
        def increase_counter(self, name, value, labels=()):
            self.counters[(name, labels)] = self.counters.get((name, labels), 0.0) + value
        def set_gauge(self, name, value, labels=()):
            self.gauges[(name, labels)] = value
        def observe_histogram(self, name, value, labels=()):
            pass
    class _Empty:
        counters = {}
        gauges = {}
        histograms = {}
    st = _Stats()
    _fill_real_stats(st, _Empty(), {
        "register_rejected_total:busy": 7.0,
        "register_rejected:busy": 7.0,
    })
    assert st.counters[("vllm:kv_offload_rustfs_register_rejected_total", ("busy",))] == 7.0
