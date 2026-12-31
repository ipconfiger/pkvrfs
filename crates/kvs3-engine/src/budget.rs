use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::config::EngineConfig;

/// Valid bandwidth sample produced when a read job ends (DP-08).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sample {
    pub rate: f64,
    pub rows: u32,
    pub secs: f64,
    pub blocked: f64,
    pub faulted: bool,
    pub offer: f64,
}

/// Engine read-bandwidth cap estimator (ADR-04).
#[derive(Debug, Clone)]
pub(crate) struct BwEstimator {
    link: f64,
    cap: f64,
    ring: [f64; 8],
    len: usize,
    pos: usize,
    valid_ms: u64,
    raised_ms: u64,
}

impl BwEstimator {
    pub fn new(link: f64) -> Self {
        Self {
            link,
            cap: link,
            ring: [0.0; 8],
            len: 0,
            pos: 0,
            valid_ms: 0,
            raised_ms: 0,
        }
    }

    pub fn observe(&mut self, s: &Sample, now: u64) {
        if s.rows < 8
            || s.secs < 0.02
            || s.blocked >= 0.05
            || s.faulted
            || s.offer < 0.9 * self.link
        {
            return;
        }
        self.ring[self.pos] = s.rate;
        self.pos = (self.pos + 1) % 8;
        self.len = (self.len + 1).min(8);
        let best = self.ring[..self.len].iter().fold(0.0_f64, |a, &b| a.max(b));
        self.cap = (1.15 * best).min(self.link);
        self.valid_ms = now;
    }

    /// 30 s without a valid sample: multiply by 1.5 every 10 s up to link.
    pub fn cap(&mut self, now: u64) -> f64 {
        while self.cap < self.link {
            let next = if self.raised_ms > self.valid_ms {
                self.raised_ms + 10_000
            } else {
                self.valid_ms + 40_000
            };
            if now < next {
                break;
            }
            self.cap = (self.cap * 1.5).min(self.link);
            self.raised_ms = next;
            self.len = 0;
            self.pos = 0;
        }
        self.cap
    }

    pub fn current_cap(&self) -> f64 {
        self.cap
    }
}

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
    pub offer: f64,
    pub offer_at_ms: u64,
    pub readers: u32,
    pub last_heartbeat_ms: u64,
    pub ever_connected: bool,
    pub bw: BwEstimator,
    /// Shared lock-free write-ready timestamp (DP-15), updated on every write
    /// budget mutation.
    pub write_ok_at_ms: Arc<AtomicU64>,
}

impl Budget {
    pub fn new(cfg: &EngineConfig, now_ms: u64) -> Self {
        Self::new_shared(cfg, now_ms, Arc::new(AtomicU64::new(0)))
    }

    pub fn new_shared(cfg: &EngineConfig, now_ms: u64, write_ok_at_ms: Arc<AtomicU64>) -> Self {
        let static_write = cfg.write_policy.static_rate_bytes_s as f64;
        let burst = if cfg.write_policy.write_burst_bytes > 0 {
            cfg.write_policy.write_burst_bytes as f64
        } else {
            (static_write * 4.0).max(4.0 * 1024.0 * 1024.0 * 1024.0)
        };
        let capacity = burst.max(static_write * 4.0);
        let mut b = Self {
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
            offer: 0.0,
            offer_at_ms: 0,
            readers: 0,
            last_heartbeat_ms: 0,
            ever_connected: false,
            bw: BwEstimator::new(cfg.io.link_bytes_per_s as f64),
            write_ok_at_ms,
        };
        b.sync_ok(now_ms);
        b
    }

    /// Recompute the shared lock-free write-ready timestamp.
    pub fn sync_ok(&mut self, now_ms: u64) {
        let v = self.write_ok_at(now_ms);
        self.write_ok_at_ms.store(v, Ordering::Release);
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
        self.ever_connected = true;
        self.last_heartbeat_ms = now_ms;
        self.grant = Some(read_grant.max(0.0));
        self.write_grant = Some(write_grant.max(0.0));
        self.write_enabled_grant = write_enabled;
        self.write_auto_stopped = false;
        self.set_write_rate(write_grant.max(0.0), now_ms);
    }

    /// Heartbeat with DP-07 offer/readers fields. `offer` <= 0 keeps the
    /// legacy grant-only behaviour.
    pub fn on_heartbeat_fields(
        &mut self,
        read_grant: f64,
        offer: Option<f64>,
        readers: Option<u32>,
        write_grant: f64,
        write_enabled: bool,
        now_ms: u64,
    ) {
        self.on_heartbeat_ok(read_grant, write_grant, write_enabled, now_ms);
        if let Some(o) = offer {
            self.offer = o.max(0.0);
            self.offer_at_ms = now_ms;
        }
        if let Some(r) = readers {
            if r > 0 {
                self.readers = r;
            }
        }
    }

    /// Bandwidth share used for admission and demand: kvcat offer when fresh,
    /// otherwise degraded fallback (ADR-04 / ADR-07).
    pub fn server_share(&self, now_ms: u64) -> (f64, bool) {
        if !self.reachable {
            let link = self.link_bytes_per_s;
            if self.ever_connected && self.readers > 0 {
                return (link / self.readers as f64, false);
            }
            return (link / self.fleet_size.max(1) as f64, false);
        }
        let stale =
            self.last_heartbeat_ms != 0 && now_ms.saturating_sub(self.last_heartbeat_ms) > 5_000;
        if stale {
            let link = self.link_bytes_per_s;
            let r = self.readers.max(1);
            return (link / r as f64, false);
        }
        if self.offer_at_ms != 0 && now_ms.saturating_sub(self.offer_at_ms) <= 5_000 {
            let g = self.grant.unwrap_or(0.0).max(0.0);
            return (g.max(self.offer), true);
        }
        (self.b_share(), true)
    }

    /// Admission bandwidth `b_admit = min(cap(now), max(grant, offer))`.
    pub fn admit_rate(&mut self, now_ms: u64, admission_v2: bool) -> f64 {
        if !admission_v2 {
            return self.b_share();
        }
        let cap = self.bw.cap(now_ms);
        let grant = self.grant.unwrap_or(0.0).max(0.0);
        let offer = if self.offer_at_ms != 0 && now_ms.saturating_sub(self.offer_at_ms) <= 5_000 {
            self.offer
        } else {
            0.0
        };
        let target = if grant > 0.0 || offer > 0.0 {
            grant.max(offer)
        } else {
            self.server_share(now_ms).0
        };
        cap.min(target)
    }

    /// Longest prefix of rows affordable from the write token bucket (DP-14).
    pub fn take_rows(&mut self, n: usize, row_bytes: usize, now_ms: u64) -> usize {
        if !self.write_enabled_grant || self.write_auto_stopped || n == 0 || row_bytes == 0 {
            self.sync_ok(now_ms);
            return 0;
        }
        self.refill_write(now_ms);
        let avail = self.write_tokens + self.write_overdraft;
        if avail <= 0.0 {
            return 0;
        }
        let k = (avail / row_bytes as f64).floor() as usize;
        let k = k.min(n);
        if k > 0 {
            self.write_tokens -= k as f64 * row_bytes as f64;
            // Leave a sub-row epsilon above the overdraft floor so the
            // already-granted job's in-flight uploads still observe
            // write_ready=true; no further full row can be granted.
            if self.write_tokens <= -self.write_overdraft {
                self.write_tokens = -self.write_overdraft + 1e-3;
            }
        }
        self.sync_ok(now_ms);
        k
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
        self.sync_ok(now_ms);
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
        self.sync_ok(now_ms);
        self.write_tokens
    }

    /// Consume write tokens. A job may overdraft up to the configured burst
    /// capacity so one large job is never truncated and later jobs are never
    /// locked out (EF-6 / R2-33).
    pub fn try_take_write(&mut self, bytes: u64, now_ms: u64) -> bool {
        if !self.write_enabled_grant || self.write_auto_stopped {
            self.sync_ok(now_ms);
            return false;
        }
        self.refill_write(now_ms);
        let b = bytes as f64;
        let ok = if self.write_tokens - b >= -self.write_overdraft {
            self.write_tokens -= b;
            // Match take_rows: leave a sub-row epsilon above the overdraft
            // floor so the admitted job's upload rechecks still observe
            // write_ready=true (C032).
            if self.write_tokens <= -self.write_overdraft {
                self.write_tokens = -self.write_overdraft + 1e-3;
            }
            true
        } else {
            false
        };
        self.sync_ok(now_ms);
        ok
    }

    pub fn write_ready(&mut self, now_ms: u64) -> bool {
        if !self.write_enabled_grant || self.write_auto_stopped {
            self.sync_ok(now_ms);
            return false;
        }
        self.refill_write(now_ms);
        let ok = self.write_tokens > -self.write_overdraft;
        self.sync_ok(now_ms);
        ok
    }

    /// Earliest monotonic ms at which write_ready becomes true (DP-15), or
    /// u64::MAX while writes are disabled/stopped.
    pub fn write_ok_at(&mut self, now_ms: u64) -> u64 {
        if !self.write_enabled_grant || self.write_auto_stopped {
            return u64::MAX;
        }
        self.refill_write(now_ms);
        if self.write_tokens > -self.write_overdraft {
            return now_ms;
        }
        let deficit = (-self.write_overdraft - self.write_tokens).max(0.0) + 1e-3;
        let rate = self.write_rate.max(1.0);
        now_ms.saturating_add((deficit / rate * 1000.0).ceil() as u64)
    }

    /// Return reserved write tokens that were not consumed by a job. Refills
    /// first so returned tokens never exceed the bucket capacity.
    pub fn refund_write(&mut self, bytes: u64, now_ms: u64) {
        if bytes == 0 {
            return;
        }
        self.refill_write(now_ms);
        self.write_tokens = (self.write_tokens + bytes as f64).min(self.write_capacity);
        self.sync_ok(now_ms);
    }
}

#[cfg(test)]
#[path = "tests/budget.rs"]
mod tests;
