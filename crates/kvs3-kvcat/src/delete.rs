//! Delete state machine and retry backoff (CP-12).

pub const DENIED_BASE_MS: u64 = 5_000;
pub const DENIED_MAX_MS: u64 = 300_000;
pub const UNKNOWN_BASE_MS: u64 = 1_000;
pub const UNKNOWN_MAX_MS: u64 = 30_000;
pub const PARK_AFTER_MS: u64 = 30 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeleteMode {
    #[default]
    Legacy,
    Audit,
    On,
}

impl DeleteMode {
    pub fn parse(s: &str) -> Self {
        match s {
            "audit" => DeleteMode::Audit,
            "on" => DeleteMode::On,
            _ => DeleteMode::Legacy,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            DeleteMode::Legacy => "legacy",
            DeleteMode::Audit => "audit",
            DeleteMode::On => "on",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteOutcome {
    Deleted,
    Missing,
    Denied,
    Unknown,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeleteState {
    #[default]
    Present,
    Tomb,
    Deleting,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteEntry {
    pub state: DeleteState,
    pub gen: u32,
    pub failures: u32,
    pub denied_failures: u32,
    pub unknown_failures: u32,
    pub next_ms: u64,
    pub unknown: bool,
    pub parked_since_ms: u64,
}

impl Default for DeleteEntry {
    fn default() -> Self {
        Self {
            state: DeleteState::Present,
            gen: 0,
            failures: 0,
            denied_failures: 0,
            unknown_failures: 0,
            next_ms: 0,
            unknown: false,
            parked_since_ms: 0,
        }
    }
}

impl DeleteEntry {
    pub fn present(gen: u32) -> Self {
        Self {
            state: DeleteState::Present,
            gen,
            ..Self::default()
        }
    }
    pub fn tomb(gen: u32) -> Self {
        Self {
            state: DeleteState::Tomb,
            gen,
            ..Self::default()
        }
    }

    /// Begin a delete intent after validating generation/state in the write lock.
    pub fn begin_delete(&mut self, gen: u32, now_ms: u64) -> bool {
        if self.gen != gen {
            return false;
        }
        if !matches!(self.state, DeleteState::Tomb) {
            return false;
        }
        self.state = DeleteState::Deleting;
        self.unknown = false;
        self.next_ms = now_ms;
        true
    }

    /// Apply an S3 delete result. Returns true when the entry enters/needs
    /// parked accounting (30 min without success).
    pub fn on_result(&mut self, gen: u32, outcome: DeleteOutcome, now_ms: u64) -> bool {
        if self.gen != gen || self.state != DeleteState::Deleting {
            return false;
        }
        match outcome {
            DeleteOutcome::Deleted | DeleteOutcome::Missing => {
                self.state = DeleteState::Deleted;
                self.failures = 0;
                self.denied_failures = 0;
                self.unknown_failures = 0;
                self.unknown = false;
                self.parked_since_ms = 0;
                false
            }
            DeleteOutcome::Denied => {
                self.failures = self.failures.saturating_add(1);
                self.denied_failures = self.denied_failures.saturating_add(1);
                self.unknown_failures = 0;
                self.unknown = false;
                let delay = denied_backoff_ms(self.denied_failures);
                self.next_ms = now_ms.saturating_add(delay);
                self.state = DeleteState::Tomb;
                self.check_park(now_ms)
            }
            DeleteOutcome::Unknown => {
                self.failures = self.failures.saturating_add(1);
                self.unknown_failures = self.unknown_failures.saturating_add(1);
                self.denied_failures = 0;
                self.unknown = true;
                let delay = unknown_backoff_ms(self.unknown_failures);
                self.next_ms = now_ms.saturating_add(delay);
                // Keep Deleting until a known result (unknown may have landed).
                self.state = DeleteState::Deleting;
                self.check_park(now_ms)
            }
            DeleteOutcome::Rejected => {
                self.state = DeleteState::Tomb;
                self.failures = 0;
                false
            }
        }
    }

    fn check_park(&mut self, now_ms: u64) -> bool {
        if self.parked_since_ms == 0 {
            self.parked_since_ms = now_ms.max(1);
            false
        } else {
            now_ms.saturating_sub(self.parked_since_ms) >= PARK_AFTER_MS
        }
    }

    pub fn parked(&self, now_ms: u64) -> bool {
        self.parked_since_ms != 0
            && self.state != DeleteState::Deleted
            && now_ms.saturating_sub(self.parked_since_ms) >= PARK_AFTER_MS
    }
}

pub fn denied_backoff_ms(failures: u32) -> u64 {
    let exp = failures.saturating_sub(1).min(20);
    DENIED_BASE_MS
        .saturating_mul(1u64 << exp)
        .min(DENIED_MAX_MS)
}

pub fn unknown_backoff_ms(failures: u32) -> u64 {
    let exp = failures.saturating_sub(1).min(20);
    UNKNOWN_BASE_MS
        .saturating_mul(1u64 << exp)
        .min(UNKNOWN_MAX_MS)
}

#[cfg(test)]
#[path = "tests/delete.rs"]
mod tests;
