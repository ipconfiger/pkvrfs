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
mod tests {
    use super::*;

    #[test]
    fn priority_and_aging() {
        // Shorter remaining bytes first at same wait.
        assert!(priority(100.0, 0.0) < priority(200.0, 0.0));
        // Longer wait reduces priority value (aging).
        assert!(priority(200.0, 5.0) < priority(200.0, 0.0));
        assert_eq!(priority(100.0, -1.0), 100.0);
        assert_eq!(priority(0.0, 100.0), 0.0);
    }

    #[test]
    fn pick_next_and_read_priority() {
        let c = [(300.0, 0.0), (100.0, 0.0), (200.0, 0.0)];
        assert_eq!(pick_next_read(&c), Some(1));
        // Old job overtakes a slightly shorter fresh job after aging.
        let c = [(100.0, 0.0), (110.0, 30.0)];
        assert_eq!(pick_next_read(&c), Some(1));
        assert_eq!(pick_next_read(&[]), None);
        assert_eq!(pick_next_read(&[(5.0, 1.0)]), Some(0));
        assert!(should_start_write(0, 1, 0.0));
        assert!(!should_start_write(1, 1, 0.0));
        // Aging lets an old PUT start under continuous reads.
        assert!(should_start_write(1, 1, WRITE_AGING_S));
        assert!(should_start_write(5, 1, WRITE_AGING_S + 0.5));
        assert!(!should_start_write(0, 0, 100.0));
        // Reads still get picked first while the write is fresh.
        assert!(!should_start_write(2, 3, WRITE_AGING_S - 0.1));
    }
}
