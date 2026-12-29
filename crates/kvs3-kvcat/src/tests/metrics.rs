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
fn loop_beat_stalled() {
    let b = LoopBeat::new(1000, 1000);
    assert!(!b.stalled(5000));
    b.done(10_000);
    assert!(!b.stalled(20_000));
    assert!(b.stalled(80_001));
}
