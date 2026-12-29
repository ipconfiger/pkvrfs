"""Metric definition checks for newly added engine stats keys."""
from kvs3.metrics import build_metric_definitions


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
