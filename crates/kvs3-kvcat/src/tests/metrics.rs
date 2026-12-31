use super::*;

#[test]
fn histogram_cumulative_and_count_exact() {
    let h = Histogram::new();
    for i in 1..=2000u64 {
        h.observe(Duration::from_micros(i));
    }
    assert_eq!(h.count(), 2000);
    let mut out = String::new();
    h.render(&mut out, "kvs3_kvcat_test_seconds", "kind=\"x\"");
    assert!(out.contains("kvs3_kvcat_test_seconds_count{kind=\"x\"} 2000"));
    assert!(out.contains("kvs3_kvcat_test_seconds_bucket{kind=\"x\",le=\"+Inf\"} 2000"));
    // Sum exact to microseconds: 1+2+...+2000 = 2,001,000 us = 2.001 s.
    assert!(out.contains("kvs3_kvcat_test_seconds_sum{kind=\"x\"} 2.001"));
    // Cumulative bucket counts are monotone.
    let mut prev = 0u64;
    for line in out.lines().filter(|l| l.contains("_bucket{")) {
        let v: u64 = line.rsplit(' ').next().unwrap().parse().unwrap();
        assert!(v >= prev);
        prev = v;
    }
}

#[test]
fn http_stats_bounded_routes_and_statuses() {
    let h = HttpStats::new();
    h.observe("/v1/ns/{ns}/claim", 200, Duration::from_millis(1));
    h.observe("/not/a/route", 418, Duration::from_millis(2));
    let mut out = String::new();
    h.render(&mut out);
    assert!(out.contains("route=\"/v1/ns/{ns}/claim\",status=\"200\"} 1"));
    assert!(out.contains("route=\"other\",status=\"other\"} 1"));
}

#[test]
fn c261_metric_registry_matches_renderer_and_pending_sources() {
    use crate::config::Config;
    use crate::state::KvcatState;
    let state = KvcatState::new(Config::default(), None);
    let out = state.prometheus_metrics();
    for name in metric_names() {
        assert!(
            out.contains(name),
            "described metric missing from renderer: {name}"
        );
    }
    // Required EN-23/pending names must be real rendered series with sources.
    for name in [
        "kvs3_kvcat_lease_state",
        "kvs3_kvcat_fencing_mode",
        "kvs3_kvcat_write_gate",
        "kvs3_kvcat_meter_failures_total",
        "kvs3_kvcat_rules_rev",
        "kvs3_kvcat_gc_deletes_total",
        "kvs3_kvcat_writer_epoch",
        "kvs3_kvcat_delete_audit_mismatch_total",
        "kvs3_kvcat_gc_parked_keys",
        "kvs3_kvcat_snapshot_requests_total",
        "kvs3_kvcat_wal_flush_seconds_count",
        "kvs3_kvcat_config_clamped_total",
        "kvs3_kvcat_log_dropped_total",
        "kvs3_kvcat_get_permits_total",
        "kvs3_kvcat_put_permits_total",
        "kvs3_kvcat_instances_active",
    ] {
        assert!(out.contains(name), "required metric missing: {name}");
    }
    assert!(out.lines().any(|l| l == "kvs3_kvcat_lease_state 2"));
    assert!(out.lines().any(|l| l == "kvs3_kvcat_get_permits_total 56"));
    assert!(out.lines().any(|l| l == "kvs3_kvcat_put_permits_total 28"));
    // Doctor parser patterns accept these exact lines.
    assert!(out.lines().any(|l| {
        let mut it = l.split_whitespace();
        matches!(it.next(), Some("kvs3_kvcat_get_permits_total"))
            && it.next().and_then(|v| v.parse::<u64>().ok()).is_some()
    }));
    assert!(out.lines().any(|l| {
        let mut it = l.split_whitespace();
        matches!(it.next(), Some("kvs3_kvcat_put_permits_total"))
            && it.next().and_then(|v| v.parse::<u64>().ok()).is_some()
    }));
}

#[test]
fn c191_permit_gauges_track_configured_totals() {
    use crate::config::Config;
    use crate::state::KvcatState;
    let mut cfg = Config::default();
    cfg.parsed_features.get_permits_total = 12;
    cfg.parsed_features.put_permits_total = 7;
    let state = KvcatState::new(cfg, None);
    let out = state.prometheus_metrics();
    assert!(out.lines().any(|l| l == "kvs3_kvcat_get_permits_total 12"));
    assert!(out.lines().any(|l| l == "kvs3_kvcat_put_permits_total 7"));
}

#[test]
fn loop_beat_stalled() {
    let b = LoopBeat::new(1000, 1000);
    assert!(!b.stalled(5000));
    b.done(10_000);
    assert!(!b.stalled(20_000));
    assert!(b.stalled(80_001));
}
