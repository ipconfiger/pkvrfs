//! Deterministic directory environment (EN-20).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

pub type Map<K, V> = std::collections::HashMap<K, V>;
pub type Set<K> = HashSet<K>;
pub type OrderedMap<K, V> = BTreeMap<K, V>;
pub type OrderedSet<K> = BTreeSet<K>;

/// Concrete environment for clock, CLOCK_BOOTTIME and randomness.
/// Production uses real clocks/tasks; simulation constructs `deterministic`
/// and advances time explicitly.
#[derive(Clone)]
pub struct Env {
    wall_ms: Arc<AtomicU64>,
    boot_ms: Arc<AtomicU64>,
    rng: Arc<AtomicU64>,
    inline: Arc<AtomicBool>,
    deterministic: bool,
}

impl Default for Env {
    fn default() -> Self {
        Self::production()
    }
}

impl Env {
    pub fn production() -> Self {
        Self {
            wall_ms: Arc::new(AtomicU64::new(crate::state::real_now_ms())),
            boot_ms: Arc::new(AtomicU64::new(crate::lease::boot_ms())),
            rng: Arc::new(AtomicU64::new(
                crate::lease::wall_now_ms().wrapping_mul(0x9E37_79B9_7F4A_7C15)
                    ^ (std::process::id() as u64),
            )),
            inline: Arc::new(AtomicBool::new(false)),
            deterministic: false,
        }
    }

    pub fn deterministic(seed: u64) -> Self {
        let base_boot = 1_000_000u64;
        Self {
            wall_ms: Arc::new(AtomicU64::new(1_798_000_000_000u64)),
            boot_ms: Arc::new(AtomicU64::new(base_boot)),
            rng: Arc::new(AtomicU64::new(seed.max(1))),
            inline: Arc::new(AtomicBool::new(true)),
            deterministic: true,
        }
    }

    pub fn is_deterministic(&self) -> bool {
        self.deterministic
    }

    pub fn now_ms(&self) -> u64 {
        if self.deterministic {
            self.boot_ms.load(Ordering::Acquire)
        } else {
            crate::lease::boot_ms()
        }
    }

    pub fn boot_ms(&self) -> u64 {
        self.now_ms()
    }

    pub fn wall_ms(&self) -> u64 {
        if self.deterministic {
            self.wall_ms.load(Ordering::Acquire)
        } else {
            crate::state::real_now_ms()
        }
    }

    pub fn advance_ms(&self, ms: u64) {
        self.boot_ms.fetch_add(ms, Ordering::AcqRel);
        self.wall_ms.fetch_add(ms, Ordering::AcqRel);
    }

    pub fn random_u64(&self) -> u64 {
        loop {
            let cur = self.rng.load(Ordering::Relaxed);
            let mut x = cur;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            if self
                .rng
                .compare_exchange_weak(cur, x, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return x;
            }
        }
    }

    pub fn nonce16(&self) -> String {
        format!("{:016x}", self.random_u64())
    }

    pub fn inline(&self) -> bool {
        self.inline.load(Ordering::Acquire)
    }

    pub async fn spawn_blocking<F, T>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        if self.inline() {
            Ok(f())
        } else {
            tokio::task::spawn_blocking(f)
                .await
                .map_err(|e| e.to_string())
        }
    }
}

#[cfg(test)]
#[path = "tests/env.rs"]
mod tests;
