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
        let mut m = self.verify_fail.lock().unwrap();
        *m.entry(reason.to_string()).or_insert(0) += 1;
    }

    pub fn verify_fail_count(&self, reason: &str) -> u64 {
        self.verify_fail
            .lock()
            .unwrap()
            .get(reason)
            .copied()
            .unwrap_or(0)
    }

    pub fn total_verify_fail(&self) -> u64 {
        self.verify_fail.lock().unwrap().values().sum()
    }

    pub fn verify_fail_snapshot(&self) -> HashMap<String, u64> {
        self.verify_fail.lock().unwrap().clone()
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
        let mut m = self.load_outcomes.lock().unwrap();
        *m.entry(outcome.to_string()).or_insert(0) += 1;
    }

    pub fn load_outcome_snapshot(&self) -> HashMap<String, u64> {
        self.load_outcomes.lock().unwrap().clone()
    }

    /// Count rejected registrations by reason (AV-01 register_rejected_total{reason}).
    pub fn inc_register_rejected(&self, reason: &str) {
        let mut m = self.register_rejected.lock().unwrap();
        *m.entry(reason.to_string()).or_insert(0) += 1;
    }

    pub fn register_rejected_snapshot(&self) -> HashMap<String, u64> {
        self.register_rejected.lock().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters() {
        let m = EngineMetrics::default();
        m.verify_fail("len");
        m.verify_fail("len");
        m.verify_fail("xxh3");
        assert_eq!(m.verify_fail_count("len"), 2);
        assert_eq!(m.verify_fail_count("xxh3"), 1);
        assert_eq!(m.verify_fail_count("none"), 0);
        assert_eq!(m.total_verify_fail(), 3);
        m.add_get_bytes(5);
        m.add_put_bytes(7);
        m.add_zero_copy_get(11);
        assert_eq!(m.zero_copy_objects.load(Ordering::Relaxed), 1);
        assert_eq!(m.zero_copy_bytes.load(Ordering::Relaxed), 11);
        assert_eq!(m.bytes_get.load(Ordering::Relaxed), 5);
        assert_eq!(m.bytes_put.load(Ordering::Relaxed), 7);
        assert_eq!(m.absent_ops.load(Ordering::Relaxed), 0);
        assert_eq!(m.config_error_count(), 0);
        m.config_error();
        m.config_error();
        assert_eq!(m.config_error_count(), 2);
        m.dropped_publish(3);
        assert_eq!(m.dropped_publishes.load(Ordering::Relaxed), 3);
        m.dropped_publish_stale_ns(2);
        m.dropped_publish_queue_full(4);
        assert_eq!(m.dropped_publishes.load(Ordering::Relaxed), 3 + 2 + 4);
        assert_eq!(m.dropped_publishes_stale_ns.load(Ordering::Relaxed), 2);
        assert_eq!(m.dropped_publishes_queue_full.load(Ordering::Relaxed), 4);
        m.inc_write_budget_denied();
        m.inc_write_budget_denied();
        m.add_write_budget_refunded(24);
        m.set_write_budget_enforced(true);
        assert_eq!(m.write_budget_denied.load(Ordering::Relaxed), 2);
        assert_eq!(m.write_budget_refunded_bytes.load(Ordering::Relaxed), 24);
        assert_eq!(m.write_budget_enforced.load(Ordering::Relaxed), 1);
        m.set_write_budget_enforced(false);
        assert_eq!(m.write_budget_enforced.load(Ordering::Relaxed), 0);
        m.set_write_durability_temp(true);
        assert_eq!(m.write_durability_temp.load(Ordering::Relaxed), 1);
        m.set_write_durability_temp(false);
        assert_eq!(m.write_durability_temp.load(Ordering::Relaxed), 0);
        m.add_report_access_dropped(2);
        m.add_report_access_dropped(5);
        assert_eq!(m.report_access_dropped.load(Ordering::Relaxed), 7);
        m.add_rdma_get(13);
        m.add_rdma_get(0);
        assert_eq!(m.rdma_get_objects.load(Ordering::Relaxed), 2);
        assert_eq!(m.rdma_get_bytes.load(Ordering::Relaxed), 13);
        m.inc_rdma_fallback();
        m.inc_rdma_decline();
        m.inc_rdma_uncertain();
        m.set_rdma_pending_releases(3);
        m.set_rdma_enabled(true);
        assert_eq!(m.rdma_fallbacks.load(Ordering::Relaxed), 1);
        assert_eq!(m.rdma_declines.load(Ordering::Relaxed), 1);
        assert_eq!(m.rdma_uncertain.load(Ordering::Relaxed), 1);
        assert_eq!(m.rdma_pending_releases.load(Ordering::Relaxed), 3);
        assert_eq!(m.rdma_enabled.load(Ordering::Relaxed), 1);
        m.set_rdma_enabled(false);
        assert_eq!(m.rdma_enabled.load(Ordering::Relaxed), 0);
        m.add_rdma_put(17);
        m.inc_rdma_put_fallback();
        m.inc_rdma_put_decline();
        m.inc_rdma_put_uncertain();
        assert_eq!(m.rdma_put_objects.load(Ordering::Relaxed), 1);
        assert_eq!(m.rdma_put_bytes.load(Ordering::Relaxed), 17);
        assert_eq!(m.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
        assert_eq!(m.rdma_put_declines.load(Ordering::Relaxed), 1);
        assert_eq!(m.rdma_put_uncertain.load(Ordering::Relaxed), 1);
        m.set_rdma_degraded(true);
        assert_eq!(m.rdma_degraded.load(Ordering::Relaxed), 1);
        m.set_rdma_degraded(false);
        assert_eq!(m.rdma_degraded.load(Ordering::Relaxed), 0);
        m.inc_prefetch_request();
        m.inc_prefetch_request();
        m.inc_prefetch_hit();
        m.inc_prefetch_drop();
        m.inc_prefetch_drop();
        m.inc_prefetch_drop();
        assert_eq!(m.prefetch_requests.load(Ordering::Relaxed), 2);
        assert_eq!(m.prefetch_hits.load(Ordering::Relaxed), 1);
        assert_eq!(m.prefetch_drops.load(Ordering::Relaxed), 3);
        m.add_put_segment(3);
        m.add_put_segment(2);
        m.inc_put_seg_fallback();
        m.add_get_segment(4);
        m.add_get_segment(1);
        m.inc_get_seg_range_ignored();
        m.inc_get_seg_map_fail();
        assert_eq!(m.put_seg_objects.load(Ordering::Relaxed), 2);
        assert_eq!(m.put_seg_chunks.load(Ordering::Relaxed), 5);
        assert_eq!(m.put_seg_fallbacks.load(Ordering::Relaxed), 1);
        assert_eq!(m.get_seg_requests.load(Ordering::Relaxed), 2);
        assert_eq!(m.get_seg_chunks.load(Ordering::Relaxed), 5);
        assert_eq!(m.get_seg_range_ignored.load(Ordering::Relaxed), 1);
        assert_eq!(m.get_seg_map_fail.load(Ordering::Relaxed), 1);
        m.add_put_attempt(8);
        m.add_put_attempt(16);
        m.add_put_orphan_bytes(5);
        m.add_put_orphan_bytes(7);
        m.add_put_objects_for_durability("temp", 2);
        m.add_put_objects_for_durability("durable", 3);
        m.add_put_objects_for_durability("other", 1);
        assert_eq!(m.put_attempts.load(Ordering::Relaxed), 2);
        assert_eq!(m.put_attempt_bytes.load(Ordering::Relaxed), 24);
        assert_eq!(m.put_orphan_bytes.load(Ordering::Relaxed), 12);
        assert_eq!(m.put_temp_objects.load(Ordering::Relaxed), 2);
        assert_eq!(m.put_durable_objects.load(Ordering::Relaxed), 4);
    }
}
