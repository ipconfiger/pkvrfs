use super::*;

fn cfg() -> BreakerCfg {
    BreakerCfg {
        error_rate: 0.05,
        p99_s: 2.0,
        open_s: 30.0,
    }
}

#[test]
fn transitions_closed_open_halfopen_closed() {
    let mut b = Breaker::new(cfg(), 0.0);
    assert_eq!(b.state_code(), 0);
    assert!(b.is_closed(0.0));
    // 20 errors out of 20 opens.
    for i in 0..20 {
        b.record_error(1.0 + i as f64 * 0.01, 0.01);
    }
    assert_eq!(b.state(2.0), BreakerState::Open);
    assert_eq!(b.state_code(), 1);
    assert!(!b.is_closed(2.0));
    assert!(!b.allow_probe(2.0));
    assert_eq!(b.state(10.0), BreakerState::Open);
    let t = 2.0 + 30.0;
    assert_eq!(b.state(t), BreakerState::HalfOpen);
    assert!(b.allow_probe(t));
    assert!(!b.allow_probe(t));
    b.record_probe(t, false);
    assert_eq!(b.state(t + 1.0), BreakerState::Open);
    assert_eq!(b.state(t + 30.0), BreakerState::HalfOpen);
    assert!(b.allow_probe(t + 30.0));
    b.record_probe(t + 30.0, true);
    assert_eq!(b.state(t + 30.0), BreakerState::Closed);
    assert!(b.is_closed(t + 30.0));
    assert!(!b.allow_probe(t + 30.0));
}

#[test]
fn error_rate_requires_min_samples_and_window() {
    let mut b = Breaker::new(cfg(), 0.0);
    for i in 0..19 {
        b.record_error(1.0 + i as f64 * 0.01, 0.01);
    }
    assert!(b.is_closed(1.2));
    let mut b = Breaker::new(cfg(), 0.0);
    b.record_error(1.0, 0.01);
    for i in 0..19 {
        b.record_success(1.0 + i as f64 * 0.001, 0.01);
    }
    assert!(b.is_closed(1.2));
    for i in 0..20 {
        b.record_success(11.0 + i as f64 * 0.01, 0.01);
    }
    assert!(b.is_closed(11.3));
    b.record_error(11.4, 0.01);
    b.record_error(11.41, 0.01);
    assert_eq!(b.state(11.5), BreakerState::Open);
}

#[test]
fn latency_p99_opens_and_open_ignores_records() {
    let mut b = Breaker::new(cfg(), 0.0);
    for i in 0..100 {
        b.record_success(1.0 + i as f64 * 0.01, 0.1);
    }
    assert!(b.is_closed(2.5));
    b.open(5.0);
    assert_eq!(b.state(5.0), BreakerState::Open);
    b.record_success(6.0, 0.01);
    assert_eq!(b.state(6.0), BreakerState::Open);
    let mut b_small = Breaker::new(cfg(), 0.0);
    for i in 0..20 {
        b_small.record_success(1.0 + i as f64 * 0.01, 3.0);
    }
    assert!(b_small.is_closed(1.5));
    let mut b2 = Breaker::new(cfg(), 0.0);
    for i in 0..100 {
        b2.record_success(1.0 + i as f64 * 0.01, 3.0);
    }
    assert_eq!(b2.state(2.5), BreakerState::Open);
    let t = 2.5 + 30.0;
    assert_eq!(b2.state(t), BreakerState::HalfOpen);
    b2.record_success(t, 0.1);
    assert_eq!(b2.state(t), BreakerState::Closed);
    b2.record_probe(t, false);
    assert_eq!(b2.state(t), BreakerState::Closed);
}

#[test]
fn ring_window_is_bounded_and_evicts_old_seconds() {
    let mut b = Breaker::new(cfg(), 0.0);
    // 19 errors spread across the current second stay under min samples.
    for i in 0..19 {
        b.record_error(10.0 + i as f64 * 0.01, 0.001);
    }
    assert_eq!(b.window_counts(10.5), (19, 19));
    assert!(b.is_closed(10.5));
    // After the 10s window rolls past, those errors are no longer counted.
    assert_eq!(b.window_counts(21.0), (0, 0));
    // Recording one more within the old bucket's recycle second resets it.
    b.record_error(20.0, 0.001);
    assert_eq!(b.window_counts(20.5), (1, 1));
    assert!(b.is_closed(20.5));
}

#[test]
fn record_is_constant_time_and_handles_many_samples() {
    let mut b = Breaker::new(
        BreakerCfg {
            error_rate: 1.0,
            p99_s: 100.0,
            open_s: 30.0,
        },
        0.0,
    );
    // 50k records spread over 10s with a 1% error rate and bounded latency
    // stay closed and finish quickly (O(1) per record, no per-record sort).
    for i in 0..50_000 {
        let t = 1.0 + (i as f64) * 0.0002;
        let ok = i % 100 != 0;
        if ok {
            b.record_success(t, 0.001);
        } else {
            b.record_error(t, 0.001);
        }
    }
    assert!(b.is_closed(11.0));
    let (n, errors) = b.window_counts(11.0);
    assert!(n > 0 && errors > 0);
}

#[test]
fn latency_bins_cover_extremes() {
    assert_eq!(latency_bin(0.0), 0);
    assert_eq!(latency_bin(-1.0), 0);
    assert_eq!(latency_bin(f64::NAN), 0);
    assert_eq!(latency_bin(0.001), 0);
    assert_eq!(latency_bin(0.002), 1);
    assert_eq!(latency_bin(0.1), 6);
    assert_eq!(latency_bin(1_000_000.0), BIN_COUNT - 1);
}
