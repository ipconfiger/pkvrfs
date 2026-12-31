use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

#[derive(Default)]
pub struct EngineMetrics {
    pub bytes_get: AtomicU64,
    pub bytes_put: AtomicU64,
    pub zero_copy_objects: AtomicU64,
    pub zero_copy_bytes: AtomicU64,
    pub absent_ops: AtomicU64,
    pub config_errors: AtomicU64,
    pub dropped_publishes: AtomicU64,
    pub dropped_publishes_stale_ns: AtomicU64,
    pub dropped_publishes_queue_full: AtomicU64,
    pub write_budget_denied: AtomicU64,
    pub write_budget_refunded_bytes: AtomicU64,
    pub write_budget_enforced: AtomicU64,
    pub write_durability_temp: AtomicU64,
    pub report_access_dropped: AtomicU64,
    pub rdma_get_objects: AtomicU64,
    pub rdma_get_bytes: AtomicU64,
    pub rdma_fallbacks: AtomicU64,
    pub rdma_declines: AtomicU64,
    pub rdma_uncertain: AtomicU64,
    pub rdma_pending_releases: AtomicU64,
    pub rdma_enabled: AtomicU64,
    pub rdma_put_objects: AtomicU64,
    pub rdma_put_bytes: AtomicU64,
    pub rdma_put_fallbacks: AtomicU64,
    pub rdma_put_declines: AtomicU64,
    pub rdma_put_uncertain: AtomicU64,
    pub rdma_degraded: AtomicU64,
    pub prefetch_requests: AtomicU64,
    pub prefetch_hits: AtomicU64,
    pub prefetch_drops: AtomicU64,
    pub put_seg_objects: AtomicU64,
    pub put_seg_chunks: AtomicU64,
    pub put_seg_fallbacks: AtomicU64,
    pub put_attempts: AtomicU64,
    pub put_attempt_bytes: AtomicU64,
    pub put_orphan_bytes: AtomicU64,
    pub put_temp_objects: AtomicU64,
    pub put_durable_objects: AtomicU64,
    pub get_seg_requests: AtomicU64,
    pub get_seg_chunks: AtomicU64,
    pub get_seg_range_ignored: AtomicU64,
    pub get_seg_map_fail: AtomicU64,
    pub verify_fail: Mutex<HashMap<String, u64>>,
    pub frontier_len: AtomicU64,
    pub frontier_dropped: AtomicU64,
    pub frontier_rtt_us: AtomicU64,
    pub write_rows_written: AtomicU64,
    pub write_rows_exists: AtomicU64,
    pub write_rows_budget: AtomicU64,
    pub write_rows_busy: AtomicU64,
    pub write_rows_unclaimed: AtomicU64,
    pub write_rows_cancelled: AtomicU64,
    pub write_rows_error: AtomicU64,
    pub load_outcomes: Mutex<HashMap<String, u64>>,
    pub register_rejected: Mutex<HashMap<String, u64>>,
    pub publish_replayed: AtomicU64,
    pub presence_hold_us_max: AtomicU64,
    pub claim_retries: AtomicU64,
    pub put_rate_bytes_per_s: AtomicU64,
    pub control_lock_hot: AtomicU64,
}

impl EngineMetrics {
    pub fn config_error(&self) {
        self.config_errors.fetch_add(1, Ordering::Relaxed);
    }

    pub fn config_error_count(&self) -> u64 {
        self.config_errors.load(Ordering::Relaxed)
    }

    pub fn dropped_publish(&self, n: u64) {
        self.dropped_publishes.fetch_add(n, Ordering::Relaxed);
    }

    /// Dropped because the entry belonged to a stale namespace/generation.
    pub fn dropped_publish_stale_ns(&self, n: u64) {
        self.dropped_publishes.fetch_add(n, Ordering::Relaxed);
        self.dropped_publishes_stale_ns
            .fetch_add(n, Ordering::Relaxed);
    }

    /// Dropped because the bounded publish queue was full.
    pub fn dropped_publish_queue_full(&self, n: u64) {
        self.dropped_publishes.fetch_add(n, Ordering::Relaxed);
        self.dropped_publishes_queue_full
            .fetch_add(n, Ordering::Relaxed);
    }

    pub fn inc_write_budget_denied(&self) {
        self.write_budget_denied.fetch_add(1, Ordering::Relaxed);
    }

    pub fn add_write_budget_refunded(&self, n: u64) {
        self.write_budget_refunded_bytes
            .fetch_add(n, Ordering::Relaxed);
    }

    pub fn set_write_budget_enforced(&self, enforced: bool) {
        self.write_budget_enforced
            .store(if enforced { 1 } else { 0 }, Ordering::Relaxed);
    }

    /// Operator gauge: 1 when PUT durability class is "temp", 0 for durable.
    pub fn set_write_durability_temp(&self, is_temp: bool) {
        self.write_durability_temp
            .store(if is_temp { 1 } else { 0 }, Ordering::Relaxed);
    }

    pub fn add_report_access_dropped(&self, n: u64) {
        self.report_access_dropped.fetch_add(n, Ordering::Relaxed);
    }

    pub fn verify_fail(&self, reason: &str) {
        let mut m = self.verify_fail.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        *m.entry(reason.to_string()).or_insert(0) += 1;
    }

    pub fn verify_fail_count(&self, reason: &str) -> u64 {
        self.verify_fail
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .get(reason)
            .copied()
            .unwrap_or(0)
    }

    pub fn total_verify_fail(&self) -> u64 {
        self.verify_fail
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .values()
            .sum()
    }

    pub fn verify_fail_snapshot(&self) -> HashMap<String, u64> {
        self.verify_fail
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .clone()
    }

    pub fn add_get_bytes(&self, n: u64) {
        self.bytes_get.fetch_add(n, Ordering::Relaxed);
    }

    pub fn add_put_bytes(&self, n: u64) {
        self.bytes_put.fetch_add(n, Ordering::Relaxed);
    }

    /// Record one actual PUT data attempt (HTTP PUT attempt, RDMA UploadPart
    /// attempt, or segment PUT attempt) and its logical data bytes.
    pub fn add_put_attempt(&self, bytes: u64) {
        self.put_attempts.fetch_add(1, Ordering::Relaxed);
        self.put_attempt_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Record uploaded/attempted logical bytes that were never published (or
    /// whose segment/upload was abandoned).
    pub fn add_put_orphan_bytes(&self, n: u64) {
        self.put_orphan_bytes.fetch_add(n, Ordering::Relaxed);
    }

    /// Record successful PUT keys/objects under the resolved durability class.
    pub fn add_put_objects_for_durability(&self, durability: &str, n: u64) {
        if durability == "temp" {
            self.put_temp_objects.fetch_add(n, Ordering::Relaxed);
        } else {
            self.put_durable_objects.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// Record one successful direct-to-slot (zero-copy) GET object.
    pub fn add_zero_copy_get(&self, n: u64) {
        self.zero_copy_objects.fetch_add(1, Ordering::Relaxed);
        self.zero_copy_bytes.fetch_add(n, Ordering::Relaxed);
    }

    /// Record one successful RDMA GET object (data written into the slot by
    /// the server's native transfer).
    pub fn add_rdma_get(&self, n: u64) {
        self.rdma_get_objects.fetch_add(1, Ordering::Relaxed);
        self.rdma_get_bytes.fetch_add(n, Ordering::Relaxed);
    }

    pub fn inc_rdma_fallback(&self) {
        self.rdma_fallbacks.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_rdma_decline(&self) {
        self.rdma_declines.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_rdma_uncertain(&self) {
        self.rdma_uncertain.fetch_add(1, Ordering::Relaxed);
    }

    pub fn set_rdma_pending_releases(&self, n: usize) {
        self.rdma_pending_releases
            .store(n as u64, Ordering::Relaxed);
    }

    pub fn set_rdma_enabled(&self, enabled: bool) {
        self.rdma_enabled
            .store(if enabled { 1 } else { 0 }, Ordering::Relaxed);
    }

    /// Record one successful safe multipart RDMA PUT object (staged via
    /// multipart UploadPart + Complete).
    pub fn add_rdma_put(&self, n: u64) {
        self.rdma_put_objects.fetch_add(1, Ordering::Relaxed);
        self.rdma_put_bytes.fetch_add(n, Ordering::Relaxed);
    }

    pub fn inc_rdma_put_fallback(&self) {
        self.rdma_put_fallbacks.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_rdma_put_decline(&self) {
        self.rdma_put_declines.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_rdma_put_uncertain(&self) {
        self.rdma_put_uncertain.fetch_add(1, Ordering::Relaxed);
    }

    /// Operator gauge: 1 while RDMA adaptive fallback is degraded, 0 otherwise.
    pub fn set_rdma_degraded(&self, degraded: bool) {
        self.rdma_degraded
            .store(if degraded { 1 } else { 0 }, Ordering::Relaxed);
    }

    /// Record one scratch-prefetch key request accepted for consideration.
    pub fn inc_prefetch_request(&self) {
        self.prefetch_requests.fetch_add(1, Ordering::Relaxed);
    }

    /// Record one normal GET served from a ready prefetch cache entry.
    pub fn inc_prefetch_hit(&self) {
        self.prefetch_hits.fetch_add(1, Ordering::Relaxed);
    }

    /// Record one prefetch key dropped (capacity/invalid/failed/stale).
    pub fn inc_prefetch_drop(&self) {
        self.prefetch_drops.fetch_add(1, Ordering::Relaxed);
    }

    /// Record one successful packed segment PUT object and its row count.
    pub fn add_put_segment(&self, chunks: u64) {
        self.put_seg_objects.fetch_add(1, Ordering::Relaxed);
        self.put_seg_chunks.fetch_add(chunks, Ordering::Relaxed);
    }

    /// Record one segment PUT group that fell back to per-key HTTP PUTs.
    pub fn inc_put_seg_fallback(&self) {
        self.put_seg_fallbacks.fetch_add(1, Ordering::Relaxed);
    }

    /// Record one ranged segment GET request and row count.
    pub fn add_get_segment(&self, chunks: u64) {
        self.get_seg_requests.fetch_add(1, Ordering::Relaxed);
        self.get_seg_chunks.fetch_add(chunks, Ordering::Relaxed);
    }

    /// Record a ranged segment GET served by a server that ignored Range
    /// (HTTP 200 full-object response).
    pub fn inc_get_seg_range_ignored(&self) {
        self.get_seg_range_ignored.fetch_add(1, Ordering::Relaxed);
    }

    /// Record one failed kvcat segmap lookup (whole GET job fails transient).
    pub fn inc_get_seg_map_fail(&self) {
        self.get_seg_map_fail.fetch_add(1, Ordering::Relaxed);
    }

    /// Record write rows by result label (DP-02 write_rows_total{result}).
    pub fn write_rows(&self, result: &str, rows: u64) {
        let ctr = match result {
            "written" => &self.write_rows_written,
            "exists" => &self.write_rows_exists,
            "budget" => &self.write_rows_budget,
            "busy" => &self.write_rows_busy,
            "unclaimed" => &self.write_rows_unclaimed,
            "cancelled" => &self.write_rows_cancelled,
            "error" => &self.write_rows_error,
            _ => return,
        };
        ctr.fetch_add(rows, Ordering::Relaxed);
    }

    pub fn write_rows_snapshot(&self) -> Vec<(&'static str, u64)> {
        vec![
            ("written", self.write_rows_written.load(Ordering::Relaxed)),
            ("exists", self.write_rows_exists.load(Ordering::Relaxed)),
            ("budget", self.write_rows_budget.load(Ordering::Relaxed)),
            ("busy", self.write_rows_busy.load(Ordering::Relaxed)),
            (
                "unclaimed",
                self.write_rows_unclaimed.load(Ordering::Relaxed),
            ),
            (
                "cancelled",
                self.write_rows_cancelled.load(Ordering::Relaxed),
            ),
            ("error", self.write_rows_error.load(Ordering::Relaxed)),
        ]
    }

    /// Count load job outcomes (DP-01 load_outcome_total{outcome}).
    pub fn note_load_outcome(&self, outcome: &str) {
        let mut m = self.load_outcomes.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        *m.entry(outcome.to_string()).or_insert(0) += 1;
    }

    pub fn load_outcome_snapshot(&self) -> HashMap<String, u64> {
        self.load_outcomes
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .clone()
    }

    /// Count rejected registrations by reason (AV-01 register_rejected_total{reason}).
    pub fn inc_register_rejected(&self, reason: &str) {
        let mut m = self.register_rejected.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        *m.entry(reason.to_string()).or_insert(0) += 1;
    }

    pub fn inc_claim_retries(&self) {
        self.claim_retries.fetch_add(1, Ordering::Relaxed);
    }

    pub fn set_put_rate(&self, bytes_per_s: f64) {
        let v = if bytes_per_s.is_finite() && bytes_per_s > 0.0 {
            bytes_per_s.min(u64::MAX as f64) as u64
        } else {
            0
        };
        self.put_rate_bytes_per_s.store(v, Ordering::Relaxed);
    }

    pub fn register_rejected_snapshot(&self) -> HashMap<String, u64> {
        self.register_rejected
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .clone()
    }
}

/// Fixed per-sample-id rings for EN-14 `drain_samples()` (sids match
/// `_SAMPLE_SERIES` in python/kvs3/metrics.py). Each `drain` returns at most
/// 64 samples per id so a slow scrape cannot stall the engine.
pub struct SampleRings {
    rings: Mutex<[std::collections::VecDeque<f32>; 15]>,
}

impl Default for SampleRings {
    fn default() -> Self {
        Self {
            rings: Mutex::new(std::array::from_fn(|_| std::collections::VecDeque::new())),
        }
    }
}

impl SampleRings {
    const CAP_PER_SID: usize = 2048;

    pub fn push(&self, sid: usize, value: f32) {
        if sid >= 15 || !value.is_finite() {
            return;
        }
        let mut rings = self.rings.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        let q = &mut rings[sid];
        if q.len() >= Self::CAP_PER_SID {
            q.pop_front();
        }
        q.push_back(value);
    }

    pub fn drain(&self) -> Vec<(usize, Vec<f32>)> {
        let mut rings = self.rings.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        let mut out = Vec::new();
        for (sid, q) in rings.iter_mut().enumerate() {
            if q.is_empty() {
                continue;
            }
            let n = q.len().min(64);
            let vals: Vec<f32> = q.drain(..n).collect();
            out.push((sid, vals));
        }
        out
    }
}

#[cfg(test)]
#[path = "tests/metrics.rs"]
mod tests;
