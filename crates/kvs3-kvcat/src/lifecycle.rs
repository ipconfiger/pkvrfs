//! Namespace lifecycle helpers (CP-13).

pub const FREEZE_IDLE_MS: u64 = 3_600_000;
pub const FROZEN_RESTORE_MS: u64 = 7 * 24 * 3_600_000;
pub const FREEZE_QUIET_MS: u64 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Life {
    #[default]
    Active,
    Frozen,
    Purging,
    Orphan,
}

impl Life {
    pub fn as_str(self) -> &'static str {
        match self {
            Life::Active => "active",
            Life::Frozen => "frozen",
            Life::Purging => "purging",
            Life::Orphan => "orphan",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "frozen" => Life::Frozen,
            "purging" => Life::Purging,
            "orphan" => Life::Orphan,
            _ => Life::Active,
        }
    }
    /// Data routes treat Frozen/Purging/Orphan as unregistered.
    pub fn data_routes_registered(self) -> bool {
        self == Life::Active
    }
}

/// Whether an empty namespace may be frozen: no present objects, no active
/// instant heartbeat in the last 60 s, and idle for >= `ns_reclaim_idle_s`.
pub fn can_freeze(
    present_objects: u64,
    has_recent_heartbeat: bool,
    last_active_ms: u64,
    now_ms: u64,
    idle_ms: u64,
) -> bool {
    present_objects == 0
        && !has_recent_heartbeat
        && last_active_ms > 0
        && now_ms.saturating_sub(last_active_ms) >= idle_ms
}

pub fn frozen_expired(frozen_at_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(frozen_at_ms) >= FROZEN_RESTORE_MS
}

/// 256-shard reconcile prefix selection (CP-13 §1).
pub fn shard_prefix(bucket_ns_prefix: &str, shard: u8) -> String {
    format!("{bucket_ns_prefix}{:02x}/", shard)
}

#[cfg(test)]
#[path = "tests/lifecycle.rs"]
mod tests;
