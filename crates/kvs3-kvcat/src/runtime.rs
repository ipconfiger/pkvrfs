//! Extracted background runtime loop for deterministic simulation (EN-20).
//!
//! Production loops (claim reaper, verify, journal flush, GC/persist/reconcile)
//! are spawned by `main` with their configured intervals; `run` below is the
//! deterministic simulation driver and is a no-op for `Env::production()`.

use std::sync::Arc;
use std::time::Duration;

use crate::env::Env;
use crate::state::KvcatState;

/// Simple tick interval with +/-20% deterministic jitter from `Env`.
pub fn jitter_interval(env: &Env, base_ms: u64) -> Duration {
    let r = env.random_u64() % 41; // 0..=40
    let delta = base_ms / 5;
    let j = (r as i64 - 20) * delta as i64 / 20;
    Duration::from_millis(((base_ms as i64 + j).max(1)) as u64)
}

/// Extracted background loop: drives claim reaper, metering and verification
/// using `Env` time. Returns after `shutdown` flips to true.
pub async fn run(
    state: Arc<KvcatState>,
    env: Env,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    // Production main owns claim-reaper/verify/flush loops with configured
    // intervals; runtime::run is the deterministic simulation driver only.
    if !env.is_deterministic() {
        let _ = shutdown.changed().await;
        return;
    }
    let mut ticker = tokio::time::interval(Duration::from_millis(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let now = env.now_ms();
                let _ = state.claim_reaper_tick(now);
                let _ = crate::gc::verify_pending_tombstones(&state, now).await;
                let _ = crate::snapshot::flush_v2_journals(&state, now).await;
            }
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/runtime.rs"]
mod tests;
