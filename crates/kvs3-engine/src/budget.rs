use crate::config::EngineConfig;

/// Read/write budget and demand estimation for one engine instance.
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
    pub queued_read_bytes: u64,
    /// Set when a read waited on the byte budget during the current window.
    window_waiting: bool,
    /// True when the previous sampling window was saturated/blocked.
    pub saturated: bool,
    read_demand_bytes_per_s: f64,
    pub write_rate: f64,
    pub write_tokens: f64,
    /// Bucket capacity (also the maximum overdraft allowed for a job).
    pub write_capacity: f64,
    pub write_overdraft: f64,
    pub write_burst_bytes: f64,
    last_write_ms: u64,
    pub write_grant: Option<f64>,
    pub write_enabled_grant: bool,
    pub write_auto_stopped: bool,
    pub static_write_rate: f64,
}

impl Budget {
    pub fn new(cfg: &EngineConfig, now_ms: u64) -> Self {
        let static_write = cfg.write_policy.static_rate_bytes_s as f64;
        let burst = if cfg.write_policy.write_burst_bytes > 0 {
            cfg.write_policy.write_burst_bytes as f64
        } else {
            (static_write * 4.0).max(4.0 * 1024.0 * 1024.0 * 1024.0)
        };
        let capacity = burst.max(static_write * 4.0);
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
            queued_read_bytes: 0,
            window_waiting: false,
            saturated: false,
            read_demand_bytes_per_s: 0.0,
            write_rate: static_write,
            write_tokens: capacity,
            write_capacity: capacity,
            write_overdraft: capacity,
            write_burst_bytes: burst,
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

    /// Bytes accumulated in the current sampling window (test/diagnostic hook).
    pub(crate) fn window_bytes(&self) -> f64 {
        self.window_bytes
    }

    /// Called when a read item had to wait for the byte budget.
    pub fn note_read_blocked(&mut self) {
        self.window_waiting = true;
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
        self.saturated = self.window_waiting;
        self.window_waiting = false;
    }

    /// Update the read backlog used to compute advertised demand.
    /// `queued_bytes` is unissued queued work; in-flight bytes are tracked by
    /// ReadGuard and included automatically. `deadline_remaining_s` is the time
    /// until the oldest queued/active job deadline.
    pub fn update_read_demand(&mut self, queued_bytes: u64, deadline_remaining_s: Option<f64>) {
        self.queued_read_bytes = queued_bytes;
        let total = self
            .queued_read_bytes
            .saturating_add(self.inflight_read_bytes);
        if total == 0 {
            self.read_demand_bytes_per_s = 0.0;
            return;
        }
        let d = deadline_remaining_s
            .filter(|d| d.is_finite() && *d > 0.0)
            .unwrap_or(1.0)
            .clamp(0.2, 1.0);
        let batch_rate = total as f64 / d;
        // EMA acts as a floor so a newly observed backlog is not under-reported
        // relative to recent actual throughput; idle still reports 0.
        self.read_demand_bytes_per_s = batch_rate.max(self.ema);
    }

    /// Demand advertised to kvcat: real pending bytes / min remaining deadline,
    /// with the EMA as a lower bound; 0 when idle.
    pub fn read_demand_bytes_per_s(&self) -> f64 {
        self.read_demand_bytes_per_s
    }

    pub fn b_share(&self) -> f64 {
        if !self.reachable {
            return self.link_bytes_per_s / self.fleet_size as f64;
        }
        match self.grant {
            None => self.link_bytes_per_s / self.fleet_size as f64,
            Some(g) => {
                if self.saturated {
                    // Saturated previous window: shrink, but never below 25% of
                    // the grant so feedback cannot collapse to zero.
                    self.ema.max(g * 0.25).min(g)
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

    /// Heartbeat with demand-proportional shares. When the server grant is 0
    /// (all instances idle so no demand was reported), fall back to
    /// link / active_instances so an idle instance can still admit a first
    /// cold read and begin reporting demand (EF-5 follow-up).
    pub fn on_heartbeat_ok_with_link(
        &mut self,
        read_grant: f64,
        read_link: f64,
        read_active: u64,
        write_grant: f64,
        write_enabled: bool,
        now_ms: u64,
    ) {
        let effective = if read_grant > 0.0 {
            read_grant
        } else if read_link > 0.0 {
            read_link / read_active.max(1) as f64
        } else {
            0.0
        };
        self.on_heartbeat_ok(effective, write_grant, write_enabled, now_ms);
    }

    pub fn on_catalog_unreachable(&mut self, now_ms: u64) {
        self.reachable = false;
        self.set_write_rate(self.static_write_rate, now_ms);
    }

    fn set_write_rate(&mut self, rate: f64, now_ms: u64) {
        self.refill_write(now_ms);
        self.write_rate = rate;
        self.write_capacity = self.write_burst_bytes.max(rate * 4.0);
        self.write_overdraft = self.write_capacity;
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

    /// Consume write tokens. A job may overdraft up to the configured burst
    /// capacity so one large job is never truncated and later jobs are never
    /// locked out (EF-6 / R2-33).
    pub fn try_take_write(&mut self, bytes: u64, now_ms: u64) -> bool {
        if !self.write_enabled_grant || self.write_auto_stopped {
            return false;
        }
        self.refill_write(now_ms);
        let b = bytes as f64;
        if self.write_tokens - b >= -self.write_overdraft {
            self.write_tokens -= b;
            true
        } else {
            false
        }
    }

    pub fn write_ready(&mut self, now_ms: u64) -> bool {
        if !self.write_enabled_grant || self.write_auto_stopped {
            return false;
        }
        self.refill_write(now_ms);
        self.write_tokens > -self.write_overdraft
    }

    /// Return reserved write tokens that were not consumed by a job. Refills
    /// first so returned tokens never exceed the bucket capacity.
    pub fn refund_write(&mut self, bytes: u64, now_ms: u64) {
        if bytes == 0 {
            return;
        }
        self.refill_write(now_ms);
        self.write_tokens = (self.write_tokens + bytes as f64).min(self.write_capacity);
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
                write_burst_bytes: 4000,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn read_demand_uses_real_backlog_and_ema_floor() {
        let mut b = Budget::new(&cfg(), 0);
        // Idle reports zero demand.
        assert_eq!(b.read_demand_bytes_per_s(), 0.0);
        b.update_read_demand(0, None);
        assert_eq!(b.read_demand_bytes_per_s(), 0.0);
        // 2 MiB queued with 1 s remaining deadline reports 2 MiB/s.
        b.inflight_read_bytes = 1024;
        b.update_read_demand(2_000_000, Some(1.0));
        assert!((b.read_demand_bytes_per_s() - 2_001_024.0).abs() < 1.0);
        // Shorter deadline (clamped to 0.2 s) raises the rate.
        b.update_read_demand(1_000_000, Some(0.01));
        assert!((b.read_demand_bytes_per_s() - (1_001_024.0 / 0.2)).abs() < 1.0);
        // EMA acts as a lower bound when backlog is present.
        let mut b2 = Budget::new(&cfg(), 0);
        b2.on_get_bytes(10_000_000);
        b2.sample_tick(1000);
        let ema = b2.ema;
        assert!(ema > 0.0);
        b2.update_read_demand(10, Some(1.0));
        assert!((b2.read_demand_bytes_per_s() - ema).abs() < 1e-6);
        // But idle never reports the EMA floor.
        b2.inflight_read_bytes = 0;
        b2.update_read_demand(0, None);
        assert_eq!(b2.read_demand_bytes_per_s(), 0.0);
    }

    #[test]
    fn idle_share_uses_grant_and_fallback() {
        let mut b = Budget::new(&cfg(), 0);
        // Before heartbeat falls back to C/N.
        assert_eq!(b.b_share(), 11_500_000_000.0 / 4.0);
        assert_eq!(b.q_max(), b.b_share());
        b.on_heartbeat_ok(500.0, 100.0, true, 1000);
        // Not saturated returns the grant.
        assert_eq!(b.b_share(), 500.0);
        // Saturated window shrinks toward EMA but floors at grant*0.25.
        b.on_get_bytes(300);
        b.sample_tick(2000);
        assert!(b.ema > 0.0 && b.ema < 500.0);
        // Saturated window with a non-empty EMA uses max(ema, grant*0.25).
        let ema = b.ema;
        b.on_get_bytes(300);
        b.note_read_blocked();
        b.sample_tick(3000);
        assert!(b.saturated);
        assert!(b.ema > 0.0);
        assert!((b.b_share() - b.ema.max(125.0)).abs() < 1e-9);
        assert!(b.b_share() >= 125.0 && b.b_share() <= 500.0);
        let _ = ema;
        // Saturated with an empty window floors at grant*0.25.
        b.note_read_blocked();
        b.sample_tick(4000);
        assert_eq!(b.b_share(), 125.0);
        // EMA above grant clamps to grant.
        let mut b2 = Budget::new(&cfg(), 0);
        b2.on_heartbeat_ok(100.0, 100.0, true, 1000);
        b2.on_get_bytes(10000);
        b2.sample_tick(2000);
        b2.on_get_bytes(10000);
        b2.note_read_blocked();
        b2.sample_tick(3000);
        assert_eq!(b2.b_share(), 100.0);
        // Unreachable catalog falls back to C/N.
        b2.on_catalog_unreachable(4000);
        assert!(!b2.reachable);
        assert_eq!(b2.b_share(), 11_500_000_000.0 / 4.0);
        // sample_tick with no elapsed does nothing; empty window decays ema.
        b2.last_tick_ms = 4000;
        b2.sample_tick(4000);
        b2.sample_tick(5000);
        assert!(b2.ema < 10000.0);
    }

    #[test]
    fn write_bucket_limits_and_allows_job_overdraft() {
        let mut b = Budget::new(&cfg(), 0);
        // Capacity/overdraft is 4000.
        assert_eq!(b.available_write(0), 4000.0);
        assert!(b.try_take_write(3000, 0));
        assert!(b.try_take_write(4000, 0));
        // Debt is now -3000, still within overdraft (>= -4000) for 1000 more.
        assert!(b.try_take_write(1000, 0));
        assert!(!b.try_take_write(1, 0));
        // Debt hit the overdraft limit, so no further write may start.
        assert!(!b.write_ready(0));
        // Heartbeat updates rate; refill after 1s.
        b.on_heartbeat_ok(500.0, 2000.0, true, 1000);
        assert_eq!(b.write_rate, 2000.0);
        // One second of refill at the old rate moved debt from -4000 to -3000.
        assert!((b.write_tokens + 3000.0).abs() < 1e-6);
        assert!(b.try_take_write(1000, 2000));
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

    #[test]
    fn zero_grant_bootstraps_from_link_and_active_instances() {
        let c = cfg();
        let mut b = Budget::new(&c, 0);
        b.on_heartbeat_ok_with_link(0.0, 10_000.0, 2, 100.0, true, 1000);
        assert_eq!(b.b_share(), 5000.0);
        // A positive server grant is used verbatim.
        b.on_heartbeat_ok_with_link(900.0, 10_000.0, 2, 100.0, true, 2000);
        assert_eq!(b.b_share(), 900.0);
    }

    #[test]
    fn refund_write_refills_caps_and_never_leaks() {
        let mut b = Budget::new(&cfg(), 0);
        // Capacity/overdraft is 4000, tokens start at capacity.
        assert!(b.try_take_write(3000, 0));
        assert!((b.available_write(0) - 1000.0).abs() < 1e-6);
        // Refund without elapsed time restores the exact amount.
        b.refund_write(2000, 0);
        assert!((b.available_write(0) - 3000.0).abs() < 1e-6);
        // Refund never exceeds capacity.
        b.refund_write(10_000, 0);
        assert!((b.available_write(0) - 4000.0).abs() < 1e-6);
        // Refill happens before the refund is clamped to capacity.
        assert!(b.try_take_write(2000, 0));
        b.refund_write(3000, 1000);
        // After 1s at 1000 B/s: 0 - ... tokens = (2000 + 1000 + 3000).min(4000)=4000.
        assert!((b.available_write(1000) - 4000.0).abs() < 1e-6);
        // Zero refund is a no-op.
        b.refund_write(0, 5000);
        assert!((b.write_tokens - 4000.0).abs() < 1e-6);
    }

    #[test]
    fn default_burst_is_large_enough_for_large_jobs() {
        let mut c = cfg();
        c.write_policy.write_burst_bytes = 0;
        let mut b = Budget::new(&c, 0);
        assert!(b.write_capacity >= 4.0 * 1024.0 * 1024.0 * 1024.0);
        // A 2.7 GiB job (128 x 20 MiB) fits the default burst.
        let job = 128u64 * 20 * 1024 * 1024;
        assert!(b.try_take_write(job, 0));
        // A second job can still proceed via overdraft (up to capacity).
        assert!(b.write_ready(0));
    }
}
