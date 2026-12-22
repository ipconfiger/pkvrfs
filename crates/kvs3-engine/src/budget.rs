use crate::config::EngineConfig;

#[derive(Debug, Clone)]
pub struct Budget {
    pub ema: f64,
    window_bytes: f64,
    last_tick_ms: u64,
    pub grant: Option<f64>,
    pub reachable: bool,
    pub link_bytes_per_s: f64,
    pub fleet_size: usize,
    pub inflight_read_bytes: u64,
    pub inflight_write_bytes: u64,
    pub write_rate: f64,
    pub write_tokens: f64,
    pub write_capacity: f64,
    last_write_ms: u64,
    pub write_grant: Option<f64>,
    pub write_enabled_grant: bool,
    pub write_auto_stopped: bool,
    pub static_write_rate: f64,
}

impl Budget {
    pub fn new(cfg: &EngineConfig, now_ms: u64) -> Self {
        let static_write = cfg.write_policy.static_rate_bytes_s as f64;
        let capacity = static_write * 1.0;
        Self {
            ema: 0.0,
            window_bytes: 0.0,
            last_tick_ms: now_ms,
            grant: None,
            reachable: true,
            link_bytes_per_s: cfg.io.link_bytes_per_s as f64,
            fleet_size: cfg.io.fleet_size.max(1),
            inflight_read_bytes: 0,
            inflight_write_bytes: 0,
            write_rate: static_write,
            write_tokens: capacity,
            write_capacity: capacity,
            last_write_ms: now_ms,
            write_grant: None,
            write_enabled_grant: true,
            write_auto_stopped: false,
            static_write_rate: static_write,
        }
    }

    /// Record completed GET bytes into the current sampling window.
    pub fn on_get_bytes(&mut self, bytes: u64) {
        self.window_bytes += bytes as f64;
    }

    /// Called periodically (1 s) to fold the window into EMA_1s.
    /// An empty window means no completed GET in the last interval, so the
    /// tier is idle and B_share falls back to the kvcat grant.
    pub fn sample_tick(&mut self, now_ms: u64) {
        let elapsed_ms = now_ms.saturating_sub(self.last_tick_ms);
        if elapsed_ms == 0 {
            return;
        }
        let dt = elapsed_ms as f64 / 1000.0;
        if self.window_bytes <= 0.0 {
            self.ema = 0.0;
        } else {
            let rate = self.window_bytes / dt;
            let alpha = 1.0 - (-dt).exp();
            self.ema = self.ema + alpha * (rate - self.ema);
        }
        self.window_bytes = 0.0;
        self.last_tick_ms = now_ms;
    }

    /// Demand advertised to kvcat. This is the maximum the instance can use
    /// (the configured link capacity), not the current EMA-limited share;
    /// kvcat performs weighted max-min across active instances. Reporting
    /// b_share here would feed a slow/idle throughput observation back into
    /// the grant and permanently shrink it.
    pub fn read_demand_bytes_per_s(&self) -> f64 {
        self.link_bytes_per_s
    }

    pub fn b_share(&self) -> f64 {
        if !self.reachable {
            return self.link_bytes_per_s / self.fleet_size as f64;
        }
        match self.grant {
            None => self.link_bytes_per_s / self.fleet_size as f64,
            Some(g) => {
                if self.ema > 0.0 {
                    self.ema.min(g)
                } else {
                    g
                }
            }
        }
    }

    pub fn q_max(&self) -> f64 {
        self.b_share()
    }

    pub fn on_heartbeat_ok(
        &mut self,
        read_grant: f64,
        write_grant: f64,
        write_enabled: bool,
        now_ms: u64,
    ) {
        self.reachable = true;
        self.grant = Some(read_grant.max(0.0));
        self.write_grant = Some(write_grant.max(0.0));
        self.write_enabled_grant = write_enabled;
        self.write_auto_stopped = false;
        self.set_write_rate(write_grant.max(0.0), now_ms);
    }

    pub fn on_catalog_unreachable(&mut self, now_ms: u64) {
        self.reachable = false;
        self.set_write_rate(self.static_write_rate, now_ms);
    }

    fn set_write_rate(&mut self, rate: f64, now_ms: u64) {
        self.refill_write(now_ms);
        self.write_rate = rate;
        self.write_capacity = rate * 1.0;
        if self.write_tokens > self.write_capacity {
            self.write_tokens = self.write_capacity;
        }
    }

    fn refill_write(&mut self, now_ms: u64) {
        if now_ms > self.last_write_ms {
            let elapsed_s = (now_ms - self.last_write_ms) as f64 / 1000.0;
            self.write_tokens =
                (self.write_tokens + self.write_rate * elapsed_s).min(self.write_capacity);
            self.last_write_ms = now_ms;
        }
    }

    pub fn available_write(&mut self, now_ms: u64) -> f64 {
        self.refill_write(now_ms);
        self.write_tokens
    }

    pub fn try_take_write(&mut self, bytes: u64, now_ms: u64) -> bool {
        if !self.write_enabled_grant || self.write_auto_stopped {
            return false;
        }
        self.refill_write(now_ms);
        let b = bytes as f64;
        if b <= self.write_tokens {
            self.write_tokens -= b;
            true
        } else {
            false
        }
    }

    pub fn write_ready(&mut self, now_ms: u64) -> bool {
        self.write_enabled_grant && !self.write_auto_stopped && self.available_write(now_ms) > 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> EngineConfig {
        EngineConfig {
            io: crate::config::IoCfg {
                link_bytes_per_s: 11_500_000_000,
                fleet_size: 4,
                ..Default::default()
            },
            write_policy: crate::config::WritePolicyCfg {
                static_rate_bytes_s: 1000,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn read_demand_is_link_capacity_not_grant_or_ema() {
        let mut b = Budget::new(&cfg(), 0);
        assert_eq!(b.read_demand_bytes_per_s(), 11_500_000_000.0);
        b.on_heartbeat_ok(500.0, 100.0, true, 1000);
        b.on_get_bytes(300);
        b.sample_tick(2000);
        assert!(b.b_share() < 500.0);
        assert_eq!(b.read_demand_bytes_per_s(), 11_500_000_000.0);
    }

    #[test]
    fn idle_share_uses_grant_and_fallback() {
        let mut b = Budget::new(&cfg(), 0);
        // Before heartbeat falls back to C/N.
        assert_eq!(b.b_share(), 11_500_000_000.0 / 4.0);
        assert_eq!(b.q_max(), b.b_share());
        b.on_heartbeat_ok(500.0, 100.0, true, 1000);
        // Idle (ema 0) returns grant.
        assert_eq!(b.b_share(), 500.0);
        // EMA below grant is the min.
        b.on_get_bytes(300);
        b.sample_tick(2000);
        assert!(b.ema > 0.0 && b.ema < 500.0);
        assert!((b.b_share() - b.ema).abs() < 1e-9);
        // EMA above grant clamps to grant.
        let mut b2 = Budget::new(&cfg(), 0);
        b2.on_heartbeat_ok(100.0, 100.0, true, 1000);
        b2.on_get_bytes(10000);
        b2.sample_tick(2000);
        assert_eq!(b2.b_share(), 100.0);
        // Unreachable catalog falls back to C/N.
        b2.on_catalog_unreachable(3000);
        assert!(!b2.reachable);
        assert_eq!(b2.b_share(), 11_500_000_000.0 / 4.0);
        // sample_tick with no elapsed does nothing; empty window decays ema.
        b2.last_tick_ms = 3000;
        b2.sample_tick(3000);
        b2.sample_tick(4000);
        assert!(b2.ema < 10000.0);
    }

    #[test]
    fn write_bucket_limits_and_updates() {
        let mut b = Budget::new(&cfg(), 0);
        assert_eq!(b.available_write(0), 1000.0);
        assert!(b.try_take_write(600, 0));
        assert!(!b.try_take_write(500, 0));
        assert!(b.try_take_write(400, 0));
        assert!(b.write_ready(1000));
        // Heartbeat updates rate and capacity; refill after 1s.
        b.on_heartbeat_ok(500.0, 2000.0, true, 1000);
        assert_eq!(b.write_rate, 2000.0);
        assert!(b.try_take_write(1999, 2000));
        assert!(!b.try_take_write(2, 2000));
        // Write disabled by heartbeat.
        b.on_heartbeat_ok(500.0, 2000.0, false, 2000);
        assert!(!b.write_ready(2000));
        assert!(!b.try_take_write(1, 2000));
        // Re-enabled, auto stop blocks writes.
        b.on_heartbeat_ok(500.0, 2000.0, true, 3000);
        b.write_auto_stopped = true;
        assert!(!b.write_ready(3000));
        assert!(!b.try_take_write(1, 3000));
        // Catalog unreachable uses static rate fallback.
        b.write_auto_stopped = false;
        b.on_catalog_unreachable(4000);
        assert_eq!(b.write_rate, 1000.0);
        assert!(b.write_ready(5000));
    }
}
