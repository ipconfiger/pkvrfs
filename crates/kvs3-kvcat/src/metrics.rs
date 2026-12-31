//! Cumulative atomic metrics, HTTP route stats, timed locks and loop beats
//! (CP-03).

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

/// Histogram bucket upper bounds in microseconds (le semantics).
pub const BUCKETS_US: [u64; 14] = [
    500, 1_000, 2_000, 5_000, 10_000, 20_000, 50_000, 100_000, 250_000, 500_000, 1_000_000,
    2_500_000, 5_000_000, 10_000_000,
];

pub struct Histogram {
    b: [AtomicU64; 15],
    sum_us: AtomicU64,
}

impl Default for Histogram {
    fn default() -> Self {
        Self::new()
    }
}

impl Histogram {
    pub const fn new() -> Self {
        Self {
            b: [
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
            ],
            sum_us: AtomicU64::new(0),
        }
    }

    pub fn observe(&self, d: Duration) {
        let us = d.as_micros() as u64;
        let i = BUCKETS_US.partition_point(|&b| b < us);
        self.b[i].fetch_add(1, Ordering::Relaxed);
        self.sum_us.fetch_add(us, Ordering::Relaxed);
    }

    pub fn count(&self) -> u64 {
        self.b.iter().map(|c| c.load(Ordering::Relaxed)).sum()
    }

    pub fn sum_us(&self) -> u64 {
        self.sum_us.load(Ordering::Relaxed)
    }

    /// Render a Prometheus histogram. `name` is the base metric name without
    /// labels (prefixed with `kvs3_kvcat_` when not already prefixed).
    pub fn render(&self, out: &mut String, name: &str, labels: &str) {
        let base = if name.starts_with("kvs3_kvcat_") {
            name.to_string()
        } else {
            format!("kvs3_kvcat_{name}")
        };
        out.push_str(&format!("# TYPE {base} histogram\n"));
        let mut cumulative = 0u64;
        for (i, b) in self.b.iter().enumerate() {
            cumulative += b.load(Ordering::Relaxed);
            let le = if i < BUCKETS_US.len() {
                BUCKETS_US[i].to_string()
            } else {
                "+Inf".to_string()
            };
            let l = if labels.is_empty() {
                format!("le=\"{le}\"")
            } else {
                format!("{labels},le=\"{le}\"")
            };
            out.push_str(&format!("{base}_bucket{{{l}}} {cumulative}\n"));
        }
        let sum_s = self.sum_us() as f64 / 1_000_000.0;
        if labels.is_empty() {
            out.push_str(&format!("{base}_sum {sum_s}\n"));
            out.push_str(&format!("{base}_count {cumulative}\n"));
        } else {
            out.push_str(&format!("{base}_sum{{{labels}}} {sum_s}\n"));
            out.push_str(&format!("{base}_count{{{labels}}} {cumulative}\n"));
        }
    }
}

/// Canonical list of kvcat Prometheus metric families exported by the
/// /metrics renderer. Used by `kvcat --describe` and by tests so advertised
/// names cannot drift from real sources.
pub const METRIC_NAMES: &[&str] = &[
    "kvs3_kvcat_objects",
    "kvs3_kvcat_usage_ratio",
    "kvs3_kvcat_tombstones",
    "kvs3_kvcat_delete_objects_total",
    "kvs3_kvcat_orphans",
    "kvs3_kvcat_grace_violation_total",
    "kvs3_kvcat_write_bytes_total",
    "kvs3_kvcat_dwpd_24h",
    "kvs3_kvcat_jain_fairness",
    "kvs3_kvcat_claim_conflicts_total",
    "kvs3_kvcat_instances_active",
    "kvs3_kvcat_snapshot_build_seconds",
    "kvs3_kvcat_reconcile_seconds",
    "kvs3_kvcat_verify_confirmed_total",
    "kvs3_kvcat_verify_rejected_total",
    "kvs3_kvcat_verify_errors_total",
    "kvs3_kvcat_verify_queue_dropped_total",
    "kvs3_kvcat_persisted_load_errors_total",
    "kvs3_kvcat_wal_bytes_written_total",
    "kvs3_kvcat_state_bytes_written_total",
    "kvs3_kvcat_snapshot_bytes_written_total",
    "kvs3_kvcat_namespaces_reclaimed_total",
    "kvs3_kvcat_namespaces",
    "kvs3_kvcat_foreign_partitions_detected",
    "kvs3_kvcat_usage_drop_stall_total",
    "kvs3_kvcat_gc_due_backlog",
    "kvs3_kvcat_gc_delete_batches_total",
    "kvs3_kvcat_gc_delete_batch_errors_total",
    "kvs3_kvcat_gc_delete_key_errors_total",
    "kvs3_kvcat_gc_delete_errors_total",
    "kvs3_kvcat_gc_purged_total",
    "kvs3_kvcat_gc_poisoned_total",
    "kvs3_kvcat_gc_deletes_total",
    "kvs3_kvcat_gc_parked_keys",
    "kvs3_kvcat_delete_audit_mismatch_total",
    "kvs3_kvcat_snapshot_requests_total",
    "kvs3_kvcat_wal_flush_seconds",
    "kvs3_kvcat_config_clamped_total",
    "kvs3_kvcat_log_dropped_total",
    "kvs3_kvcat_config_unknown_total",
    "kvs3_kvcat_delete_key_rejected_total",
    "kvs3_kvcat_publish_rejected_total",
    "kvs3_kvcat_strict_would_reject_total",
    "kvs3_kvcat_meter_failures_total",
    "kvs3_kvcat_tls_handshake_failures_total",
    "kvs3_kvcat_tls_cert_not_after_seconds",
    "kvs3_kvcat_takeover_reload_failures_total",
    "kvs3_kvcat_restore_seconds",
    "kvs3_kvcat_secret_generation",
    "kvs3_kvcat_register_rejected_total",
    "kvs3_kvcat_persist_total",
    "kvs3_kvcat_http_requests_total",
    "kvs3_kvcat_http_request_seconds",
    "kvs3_kvcat_gc_delete_seconds",
    "kvs3_kvcat_build_info",
    "kvs3_kvcat_process_resident_bytes",
    "kvs3_kvcat_ns_objects",
    "kvs3_kvcat_state_bytes",
    "kvs3_kvcat_ns_load_state",
    "kvs3_kvcat_snapshot_lag_seq",
    "kvs3_kvcat_wal_unflushed_records",
    "kvs3_kvcat_persist_lag_ms",
    "kvs3_kvcat_overload_rejected_total",
    "kvs3_kvcat_loop_age_ms",
    "kvs3_kvcat_lock_hold_seconds",
    "kvs3_kvcat_writer_epoch",
    "kvs3_kvcat_lease_state",
    "kvs3_kvcat_fencing_mode",
    "kvs3_kvcat_write_gate",
    "kvs3_kvcat_rules_rev",
    "kvs3_kvcat_get_permits_total",
    "kvs3_kvcat_put_permits_total",
];

pub fn metric_names() -> &'static [&'static str] {
    METRIC_NAMES
}

pub const HTTP_ROUTES: &[&str] = &[
    "/v1/healthz",
    "/metrics",
    "/v1/readyz",
    "/v1/ns/{ns}/snapshot",
    "/v1/ns/{ns}/delta",
    "/v1/ns/{ns}/claim",
    "/v1/ns/{ns}/claim/release",
    "/v1/ns/{ns}/publish",
    "/v1/ns/{ns}/segmap",
    "/v1/ns/{ns}/report",
    "/v1/ns/{ns}/register",
    "/v1/instances/{id}/heartbeat",
    "/v1/epoch",
    "/v1/admin/instances/{id}/flags",
    "/v1/admin/epoch/bump",
    "/v1/admin/ns/{ns}/retire",
    "other",
];

pub const HTTP_STATUSES: &[&str] = &[
    "200", "201", "204", "400", "401", "403", "404", "405", "408", "409", "410", "412", "421",
    "429", "500", "502", "503", "other",
];

struct RouteStats {
    counters: Vec<AtomicU64>,
    hist: Histogram,
}

impl RouteStats {
    fn new() -> Self {
        Self {
            counters: HTTP_STATUSES.iter().map(|_| AtomicU64::new(0)).collect(),
            hist: Histogram::new(),
        }
    }
}

/// Pre-built bounded HTTP route/status counters and per-route latency
/// histograms. The hot path does two atomic updates.
pub struct HttpStats {
    routes: Vec<RouteStats>,
}

impl Default for HttpStats {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpStats {
    pub fn new() -> Self {
        Self {
            routes: HTTP_ROUTES.iter().map(|_| RouteStats::new()).collect(),
        }
    }

    fn route_idx(route: &str) -> usize {
        HTTP_ROUTES
            .iter()
            .position(|&r| r == route)
            .unwrap_or(HTTP_ROUTES.len() - 1)
    }

    fn status_idx(status: u16) -> usize {
        let s = status.to_string();
        HTTP_STATUSES
            .iter()
            .position(|&x| x == s)
            .unwrap_or(HTTP_STATUSES.len() - 1)
    }

    pub fn observe(&self, route: &str, status: u16, d: Duration) {
        let ri = Self::route_idx(route);
        let si = Self::status_idx(status);
        self.routes[ri].counters[si].fetch_add(1, Ordering::Relaxed);
        self.routes[ri].hist.observe(d);
    }

    pub fn render(&self, out: &mut String) {
        out.push_str("# TYPE kvs3_kvcat_http_requests_total counter\n");
        for (ri, route) in HTTP_ROUTES.iter().enumerate() {
            for (si, st) in HTTP_STATUSES.iter().enumerate() {
                let v = self.routes[ri].counters[si].load(Ordering::Relaxed);
                if v > 0 || (*route == "other" || *st == "other") {
                    out.push_str(&format!(
                        "kvs3_kvcat_http_requests_total{{route=\"{route}\",status=\"{st}\"}} {v}\n"
                    ));
                }
            }
        }
        for (ri, route) in HTTP_ROUTES.iter().enumerate() {
            self.routes[ri].hist.render(
                out,
                "kvs3_kvcat_http_request_seconds",
                &format!("route=\"{route}\""),
            );
        }
    }
}

struct LockHists {
    ns_read: Histogram,
    ns_write: Histogram,
    instances: Histogram,
}

static LOCK_HISTS: OnceLock<LockHists> = OnceLock::new();

fn lock_hists() -> &'static LockHists {
    LOCK_HISTS.get_or_init(|| LockHists {
        ns_read: Histogram::new(),
        ns_write: Histogram::new(),
        instances: Histogram::new(),
    })
}

fn lock_hist(name: &str) -> &'static Histogram {
    let h = lock_hists();
    match name {
        "ns_read" => &h.ns_read,
        "ns_write" => &h.ns_write,
        _ => &h.instances,
    }
}

pub fn render_lock_hists(out: &mut String) {
    let h = lock_hists();
    h.ns_read
        .render(out, "kvs3_kvcat_lock_hold_seconds", "lock=\"ns_read\"");
    h.ns_write
        .render(out, "kvs3_kvcat_lock_hold_seconds", "lock=\"ns_write\"");
    h.instances
        .render(out, "kvs3_kvcat_lock_hold_seconds", "lock=\"instances\"");
}

pub struct TimedReadGuard<'a, T> {
    guard: RwLockReadGuard<'a, T>,
    start: Instant,
    hist: &'static Histogram,
}

impl<T> Deref for TimedReadGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> Drop for TimedReadGuard<'_, T> {
    fn drop(&mut self) {
        self.hist.observe(self.start.elapsed());
    }
}

pub struct TimedWriteGuard<'a, T> {
    guard: RwLockWriteGuard<'a, T>,
    start: Instant,
    hist: &'static Histogram,
}

impl<T> Deref for TimedWriteGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for TimedWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<T> Drop for TimedWriteGuard<'_, T> {
    fn drop(&mut self) {
        self.hist.observe(self.start.elapsed());
    }
}

/// RwLock wrapper recording hold durations into `lock_hold_seconds{lock}`.
pub struct TimedRwLock<T> {
    inner: RwLock<T>,
    read_name: &'static str,
    write_name: &'static str,
}

impl<T: Default> TimedRwLock<T> {
    pub fn new(name: &'static str) -> Self {
        Self {
            inner: RwLock::new(T::default()),
            read_name: name,
            write_name: name,
        }
    }
}

impl<T> TimedRwLock<T> {
    pub fn try_read(&self) -> Option<std::sync::RwLockReadGuard<'_, T>> {
        self.inner.try_read().ok()
    }

    pub fn try_write(&self) -> Option<TimedWriteGuard<'_, T>> {
        let hist = lock_hist(self.write_name);
        let start = Instant::now();
        self.inner
            .try_write()
            .ok()
            .map(|guard| TimedWriteGuard { guard, start, hist })
    }

    pub fn new_with(value: T, name: &'static str) -> Self {
        Self {
            inner: RwLock::new(value),
            read_name: name,
            write_name: name,
        }
    }

    pub fn split(read_name: &'static str, write_name: &'static str, value: T) -> Self {
        Self {
            inner: RwLock::new(value),
            read_name,
            write_name,
        }
    }

    pub fn read(&self) -> std::sync::LockResult<TimedReadGuard<'_, T>> {
        let hist = lock_hist(self.read_name);
        let start = Instant::now();
        match self.inner.read() {
            Ok(guard) => Ok(TimedReadGuard { guard, start, hist }),
            Err(p) => Err(std::sync::PoisonError::new(TimedReadGuard {
                guard: p.into_inner(),
                start,
                hist,
            })),
        }
    }

    pub fn write(&self) -> std::sync::LockResult<TimedWriteGuard<'_, T>> {
        let hist = lock_hist(self.write_name);
        let start = Instant::now();
        match self.inner.write() {
            Ok(guard) => Ok(TimedWriteGuard { guard, start, hist }),
            Err(p) => Err(std::sync::PoisonError::new(TimedWriteGuard {
                guard: p.into_inner(),
                start,
                hist,
            })),
        }
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.inner.get_mut().unwrap()
    }
}

/// Heartbeat for a background loop (CP-03).
pub struct LoopBeat {
    pub last_done_ms: AtomicU64,
    pub expect_ms: u64,
}

impl LoopBeat {
    pub fn new(expect_ms: u64, now_ms: u64) -> Self {
        Self {
            last_done_ms: AtomicU64::new(now_ms),
            expect_ms,
        }
    }

    pub fn done(&self, now_ms: u64) {
        self.last_done_ms.store(now_ms, Ordering::Relaxed);
    }

    pub fn age_ms(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.last_done_ms.load(Ordering::Relaxed))
    }

    pub fn stalled(&self, now_ms: u64) -> bool {
        let limit = (self.expect_ms.saturating_mul(10)).max(60_000);
        self.age_ms(now_ms) > limit
    }
}

pub struct LoopBeats {
    pub gc: LoopBeat,
    pub verify: LoopBeat,
    pub snapshot: LoopBeat,
    pub persist: LoopBeat,
    pub dwpd: LoopBeat,
    pub reconcile: LoopBeat,
}

impl LoopBeats {
    pub fn new(
        now_ms: u64,
        verify_interval_ms: u64,
        snapshot_interval_ms: u64,
        persist_interval_s: u64,
        reconcile_interval_ms: u64,
    ) -> Self {
        Self {
            gc: LoopBeat::new(5_000, now_ms),
            verify: LoopBeat::new(verify_interval_ms.max(50), now_ms),
            snapshot: LoopBeat::new(snapshot_interval_ms.max(50), now_ms),
            persist: LoopBeat::new(persist_interval_s.saturating_mul(1000).max(1000), now_ms),
            dwpd: LoopBeat::new(60_000, now_ms),
            reconcile: LoopBeat::new(reconcile_interval_ms, now_ms),
        }
    }

    pub fn iter(&self) -> [(&'static str, &LoopBeat); 6] {
        [
            ("gc", &self.gc),
            ("verify", &self.verify),
            ("snapshot", &self.snapshot),
            ("persist", &self.persist),
            ("dwpd", &self.dwpd),
            ("reconcile", &self.reconcile),
        ]
    }

    pub fn done(&self, name: &str, now_ms: u64) {
        match name {
            "gc" => self.gc.done(now_ms),
            "verify" => self.verify.done(now_ms),
            "snapshot" => self.snapshot.done(now_ms),
            "persist" => self.persist.done(now_ms),
            "dwpd" => self.dwpd.done(now_ms),
            "reconcile" => self.reconcile.done(now_ms),
            _ => {}
        }
    }

    pub fn render(&self, out: &mut String, now_ms: u64) {
        out.push_str("# TYPE kvs3_kvcat_loop_age_ms gauge\n");
        for (name, beat) in self.iter() {
            out.push_str(&format!(
                "kvs3_kvcat_loop_age_ms{{loop=\"{name}\"}} {}\n",
                beat.age_ms(now_ms)
            ));
        }
    }
}

#[cfg(test)]
#[path = "tests/metrics.rs"]
mod tests;
