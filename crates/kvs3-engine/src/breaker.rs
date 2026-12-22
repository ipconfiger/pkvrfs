use std::collections::VecDeque;

use crate::config::BreakerCfg;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerState {
    Closed = 0,
    Open = 1,
    HalfOpen = 2,
}

#[derive(Debug)]
pub struct Breaker {
    cfg: BreakerCfg,
    state: BreakerState,
    open_until: f64,
    samples: VecDeque<(f64, bool, f64)>,
    half_open_probe: bool,
}

impl Breaker {
    pub fn new(cfg: BreakerCfg, _now: f64) -> Self {
        Self {
            cfg,
            state: BreakerState::Closed,
            open_until: 0.0,
            samples: VecDeque::new(),
            half_open_probe: false,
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
        self.samples.clear();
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
            self.samples.clear();
        } else {
            self.state = BreakerState::Open;
            self.open_until = now + self.cfg.open_s;
        }
    }

    /// Record a data-plane result. Probe results are handled separately when HalfOpen.
    pub fn record(&mut self, now: f64, success: bool, latency_s: f64) {
        match self.state(now) {
            BreakerState::Open => return,
            BreakerState::HalfOpen => {
                self.record_probe(now, success);
                return;
            }
            BreakerState::Closed => {}
        }
        self.samples.push_back((now, success, latency_s));
        let cutoff = now - 10.0;
        while self.samples.front().map(|s| s.0 < cutoff).unwrap_or(false) {
            self.samples.pop_front();
        }
        let n = self.samples.len();
        if n >= 20 {
            let errors = self.samples.iter().filter(|s| !s.1).count();
            let err_rate = errors as f64 / n as f64;
            let mut open = err_rate > self.cfg.error_rate;
            if !open && n >= 100 {
                let mut lats: Vec<f64> = self.samples.iter().map(|s| s.2).collect();
                lats.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let idx = ((n as f64 - 1.0) * 0.99).ceil() as usize;
                let p99 = lats[idx.min(n - 1)];
                open = p99 > self.cfg.p99_s;
            }
            if open {
                self.open(now);
            }
        }
    }

    pub fn record_success(&mut self, now: f64, latency_s: f64) {
        self.record(now, true, latency_s);
    }

    pub fn record_error(&mut self, now: f64, latency_s: f64) {
        self.record(now, false, latency_s);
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
        // Still open before 30s elapsed since last trigger (i.e. ~31.2).
        assert_eq!(b.state(10.0), BreakerState::Open);
        // After open_s enters HalfOpen and allows one probe.
        let t = 2.0 + 30.0;
        assert_eq!(b.state(t), BreakerState::HalfOpen);
        assert!(b.allow_probe(t));
        assert!(!b.allow_probe(t));
        // Probe failure reopens for another open_s.
        b.record_probe(t, false);
        assert_eq!(b.state(t + 1.0), BreakerState::Open);
        assert_eq!(b.state(t + 30.0), BreakerState::HalfOpen);
        assert!(b.allow_probe(t + 30.0));
        b.record_probe(t + 30.0, true);
        assert_eq!(b.state(t + 30.0), BreakerState::Closed);
        assert!(b.is_closed(t + 30.0));
        assert!(!b.allow_probe(t + 30.0)); // not HalfOpen
    }

    #[test]
    fn error_rate_requires_min_samples_and_window() {
        let mut b = Breaker::new(cfg(), 0.0);
        // Fewer than 20 samples never opens, even with all errors.
        for i in 0..19 {
            b.record_error(1.0 + i as f64 * 0.01, 0.01);
        }
        assert!(b.is_closed(1.2));
        // 20th sample makes error rate 5%, not > 5%.
        let mut b = Breaker::new(cfg(), 0.0);
        b.record_error(1.0, 0.01);
        for i in 0..19 {
            b.record_success(1.0 + i as f64 * 0.001, 0.01);
        }
        assert!(b.is_closed(1.2));
        // Samples older than 10s window are evicted; 20 successes stay closed.
        for i in 0..20 {
            b.record_success(11.0 + i as f64 * 0.01, 0.01);
        }
        assert!(b.is_closed(11.3));
        // Two errors in 20 -> 10% > 5% opens.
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
        // Small samples (<100) with high latency do not trigger p99.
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
        // Data result while HalfOpen manages probe result.
        let t = 2.5 + 30.0;
        assert_eq!(b2.state(t), BreakerState::HalfOpen);
        b2.record_success(t, 0.1);
        assert_eq!(b2.state(t), BreakerState::Closed);
        // record_probe outside HalfOpen is ignored.
        b2.record_probe(t, false);
        assert_eq!(b2.state(t), BreakerState::Closed);
    }
}
