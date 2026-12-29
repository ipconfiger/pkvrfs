//! Log-position fence helpers (AV-04).

/// Minimum WAL/FENCE retention (seconds) after being superseded: SigV4
/// requests are valid within a 900 s clock skew, so 1,800 s keeps an old
/// writer's late write from landing on a cleared position.
pub const WAL_RETENTION_MS: u64 = 1_800_000;
/// Post-takeover isolation window (20 s = 2 x default s3 timeout).
pub const TAKEOVER_QUARANTINE_MS: u64 = 20_000;

/// Compute the safe `since` floor for a client at `client_tl` (§3.2 (4)).
///
/// `history` is sorted ascending by timeline and lists `(timeline, fork_seq)`
/// for the most recent switches. Returns the minimum `fork_seq` of switches
/// after the client's timeline, or `0` when the client is too old/unknown
/// (forcing a full reload).
pub fn safe_seq(history: &[(u64, u64)], client_tl: u64) -> u64 {
    match history.first() {
        Some(&(oldest, _)) if client_tl >= oldest => history
            .iter()
            .filter(|h| h.0 > client_tl)
            .map(|h| h.1)
            .min()
            .unwrap_or(u64::MAX),
        _ => 0,
    }
}

#[cfg(test)]
#[path = "tests/fence.rs"]
mod tests;
