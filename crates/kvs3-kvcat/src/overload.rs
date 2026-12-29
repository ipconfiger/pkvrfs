//! Overload lanes (CP-07).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub struct Lane {
    sem: Arc<Semaphore>,
    waiting: Arc<AtomicUsize>,
    max_waiting: usize,
    max_wait: Duration,
}

pub struct WaitGuard(Arc<AtomicUsize>);
impl Drop for WaitGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Lane {
    pub fn new(concurrency: usize, max_waiting: usize, max_wait_ms: u64) -> Self {
        Self {
            sem: Arc::new(Semaphore::new(concurrency)),
            waiting: Arc::new(AtomicUsize::new(0)),
            max_waiting,
            max_wait: Duration::from_millis(max_wait_ms),
        }
    }

    pub async fn enter(&self) -> Option<OwnedSemaphorePermit> {
        if let Ok(p) = self.sem.clone().try_acquire_owned() {
            return Some(p);
        }
        if self.waiting.fetch_add(1, Ordering::AcqRel) >= self.max_waiting {
            self.waiting.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        let guard = WaitGuard(self.waiting.clone());
        let r = tokio::time::timeout(self.max_wait, self.sem.clone().acquire_owned()).await;
        drop(guard);
        r.ok()?.ok()
    }
}

pub struct Lanes {
    pub write: Lane,
    pub read: Lane,
    pub bulk: Lane,
    pub admin: Lane,
}

impl Default for Lanes {
    fn default() -> Self {
        Self {
            write: Lane::new(64, 256, 200),
            read: Lane::new(1024, 1024, 200),
            bulk: Lane::new(8, 64, 1000),
            admin: Lane::new(4, 16, 1000),
        }
    }
}

#[cfg(test)]
#[path = "tests/overload.rs"]
mod tests;
