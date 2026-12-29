//! Corrupt/absent verification helpers and reporter isolation (CS-03).

pub const REPORTER_RING_LEN: u32 = 64;
pub const REPORTER_MIN_SAMPLES: u8 = 20;
pub const REPORTER_ISOLATE_MS: u64 = 600_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reporter {
    pub ring: u64,
    pub n: u8,
    pub until_ms: u64,
}

impl Reporter {
    /// Record one verdict (`rejected` = report did not confirm corruption).
    /// Returns true when this sample triggers isolation.
    pub fn on_verdict(&mut self, rejected: bool, now_ms: u64) -> bool {
        self.ring = (self.ring << 1) | u64::from(rejected);
        self.n = self.n.saturating_add(1).min(REPORTER_RING_LEN as u8);
        let mask = if self.n >= 64 {
            u64::MAX
        } else {
            (1u64 << self.n) - 1
        };
        let bad = (self.ring & mask).count_ones();
        if self.n >= REPORTER_MIN_SAMPLES && bad * 2 > u32::from(self.n) {
            self.until_ms = now_ms.saturating_add(REPORTER_ISOLATE_MS);
            self.n = 0;
            self.ring = 0;
            return true;
        }
        false
    }

    pub fn isolated(&self, now_ms: u64) -> bool {
        now_ms < self.until_ms
    }
}

/// Verification method selected by the report reason (CS-03 §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyKind {
    Head,
    Body,
    Never,
}

pub fn verify_kind(reason: &str) -> VerifyKind {
    match reason {
        "404" | "len" | "ns" | "key" => VerifyKind::Head,
        "xxh3" => VerifyKind::Body,
        "mac" => VerifyKind::Never,
        _ => VerifyKind::Never,
    }
}

#[cfg(test)]
#[path = "tests/verify.rs"]
mod tests;
