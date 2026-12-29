use crate::config::AGING_TAU_S;

/// SRPT with aging: remaining_bytes / (1 + wait_s / AGING_TAU_S), smaller first.
pub fn priority(remaining_bytes: f64, wait_s: f64) -> f64 {
    remaining_bytes / (1.0 + wait_s.max(0.0) / AGING_TAU_S)
}

/// Pick the index of the next read job. Each entry is (remaining_bytes, wait_s).
pub fn pick_next_read(candidates: &[(f64, f64)]) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for (i, (rem, wait)) in candidates.iter().enumerate() {
        let p = priority(*rem, *wait);
        if best.map(|(_, bp)| p < bp).unwrap_or(true) {
            best = Some((i, p));
        }
    }
    best.map(|(i, _)| i)
}

pub const WRITE_AGING_S: f64 = 1.0;

/// Decide whether a queued PUT may start. Reads are preferred so writes never
/// starve reads, but a queued PUT that has aged past WRITE_AGING_S is allowed
/// to start even while reads are queued/active (R2-19: no write starvation).
pub fn should_start_write(
    reads_queued: usize,
    writes_queued: usize,
    oldest_write_wait_s: f64,
) -> bool {
    writes_queued > 0 && (reads_queued == 0 || oldest_write_wait_s >= WRITE_AGING_S)
}

#[cfg(test)]
#[path = "tests/sched.rs"]
mod tests;
