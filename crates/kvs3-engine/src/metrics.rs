use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

#[derive(Default)]
pub struct EngineMetrics {
    pub bytes_get: AtomicU64,
    pub bytes_put: AtomicU64,
    pub absent_ops: AtomicU64,
    pub verify_fail: Mutex<HashMap<String, u64>>,
}

impl EngineMetrics {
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
        assert_eq!(m.bytes_get.load(Ordering::Relaxed), 5);
        assert_eq!(m.bytes_put.load(Ordering::Relaxed), 7);
        assert_eq!(m.absent_ops.load(Ordering::Relaxed), 0);
    }
}
