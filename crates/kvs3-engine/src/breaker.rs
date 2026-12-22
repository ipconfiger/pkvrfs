use crate::config::BreakerCfg;

const WINDOW_BUCKETS: usize = 10;
const BIN_COUNT: usize = 15;
/// Upper bounds (seconds) for the fixed log2-ish latency histogram.
const BIN_UPPER_S: [f64; BIN_COUNT] = [
    0.001,
    0.002,
    0.005,
    0.01,
    0.02,
    0.05,
    0.1,
    0.2,
    0.5,
    1.0,
    2.0,
    5.0,
    10.0,
    20.0,
    f64::INFINITY,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerState {
    Closed = 0,
    Open = 1,
    HalfOpen = 2,
}

#[derive(Debug, Clone)]
struct Bucket {
    sec: u64,
    count: u32,
    errors: u32,
    hist: [u32; BIN_COUNT],
}

impl Bucket {
    fn empty() -> Self {
        Self {
            sec: u64::MAX,
            count: 0,
            errors: 0,
            hist: [0; BIN_COUNT],
        }
    }
    fn reset(&mut self, sec: u64) {
        self.sec = sec;
        self.count = 0;
        self.errors = 0;
        self.hist = [0; BIN_COUNT];
    }
}

fn latency_bin(latency_s: f64) -> usize {
    let v = if latency_s.is_finite() && latency_s > 0.0 {
        latency_s
    } else {
        0.0
    };
    for (i, upper) in BIN_UPPER_S.iter().enumerate() {
        if v <= *upper {
            return i;
        }
    }
    BIN_COUNT - 1
}

/// O(1) record breaker over a bounded 10 x 1s ring window with a fixed
/// latency histogram. `record` never sorts or allocates.
#[derive(Debug)]
pub struct Breaker {
    cfg: BreakerCfg,
    state: BreakerState,
    open_until: f64,
    buckets: [Bucket; WINDOW_BUCKETS],
    half_open_probe: bool,
}

impl Breaker {
    pub fn new(cfg: BreakerCfg, _now: f64) -> Self {
        Self {
            cfg,
            state: BreakerState::Closed,
            open_until: 0.0,
            buckets: std::array::from_fn(|_| Bucket::empty()),
            half_open_probe: false,
        }
    }

    fn clear_buckets(&mut self) {
        for b in &mut self.buckets {
            b.sec = u64::MAX;
            b.count = 0;
            b.errors = 0;
            b.hist = [0; BIN_COUNT];
        }
    }

    pub fn state(&mut self, now: f64) -> BreakerState {
        if self.state == BreakerState::Open && now >= self.open_until {
            self.state = BreakerState::HalfOpen;
            self.half_open_probe = false;
        }
        self.state
    }

    pub fn state_code(&self) -> u8 {
        self.state as u8
    }

    pub fn is_closed(&mut self, now: f64) -> bool {
        self.state(now) == BreakerState::Closed
    }

    pub fn open(&mut self, now: f64) {
        self.state = BreakerState::Open;
        self.open_until = now + self.cfg.open_s;
        self.half_open_probe = false;
        self.clear_buckets();
    }

    /// Allow a single probe request in HalfOpen state.
    pub fn allow_probe(&mut self, now: f64) -> bool {
        if self.state(now) == BreakerState::HalfOpen && !self.half_open_probe {
            self.half_open_probe = true;
            true
        } else {
            false
        }
    }

    pub fn record_probe(&mut self, now: f64, success: bool) {
        if self.state != BreakerState::HalfOpen {
            return;
        }
        self.half_open_probe = false;
        if success {
            self.state = BreakerState::Closed;
            self.clear_buckets();
        } else {
            self.state = BreakerState::Open;
            self.open_until = now + self.cfg.open_s;
        }
    }

    fn evaluate(&mut self, now: f64) {
        let now_sec = now.max(0.0).floor() as u64;
        let mut n = 0u64;
        let mut errors = 0u64;
        let mut hist = [0u64; BIN_COUNT];
        for b in &self.buckets {
            if b.sec == u64::MAX || b.sec + WINDOW_BUCKETS as u64 <= now_sec {
                continue;
            }
            n += b.count as u64;
            errors += b.errors as u64;
            for (i, c) in b.hist.iter().enumerate() {
                hist[i] += *c as u64;
            }
        }
        if n < 20 {
            return;
        }
        let err_rate = errors as f64 / n as f64;
        let mut should_open = err_rate > self.cfg.error_rate;
        if !should_open && n >= 100 {
            // p99: first histogram bin whose cumulative count reaches rank.
            let rank = ((n as f64) * 0.99).ceil() as u64;
            let mut cum = 0u64;
            for i in 0..BIN_COUNT {
                cum += hist[i];
                if cum >= rank {
                    if BIN_UPPER_S[i] > self.cfg.p99_s {
                        should_open = true;
                    }
                    break;
                }
            }
        }
        if should_open {
            self.open(now);
        }
    }

    /// Record a data-plane result in O(1): one bucket + one histogram bin.
    pub fn record(&mut self, now: f64, success: bool, latency_s: f64) {
        match self.state(now) {
            BreakerState::Open => return,
            BreakerState::HalfOpen => {
                self.record_probe(now, success);
                return;
            }
            BreakerState::Closed => {}
        }
        let sec = now.max(0.0).floor() as u64;
        let idx = (sec as usize) % WINDOW_BUCKETS;
        let bucket = &mut self.buckets[idx];
        if bucket.sec != sec {
            bucket.reset(sec);
        }
        bucket.count = bucket.count.saturating_add(1);
        if !success {
            bucket.errors = bucket.errors.saturating_add(1);
        }
        let bin = latency_bin(latency_s);
        bucket.hist[bin] = bucket.hist[bin].saturating_add(1);
        self.evaluate(now);
    }

    pub fn record_success(&mut self, now: f64, latency_s: f64) {
        self.record(now, true, latency_s);
    }

    pub fn record_error(&mut self, now: f64, latency_s: f64) {
        self.record(now, false, latency_s);
    }

    /// Expose current window totals for tests/metrics.
    pub fn window_counts(&self, now: f64) -> (u64, u64) {
        let now_sec = now.max(0.0).floor() as u64;
        let mut n = 0u64;
        let mut errors = 0u64;
        for b in &self.buckets {
            if b.sec == u64::MAX || b.sec + WINDOW_BUCKETS as u64 <= now_sec {
                continue;
            }
            n += b.count as u64;
            errors += b.errors as u64;
        }
        (n, errors)
    }
}

#[cfg(test)]
mod tests {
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
}
