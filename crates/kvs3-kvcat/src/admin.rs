use kvs3_common::proto::{FlagsRequest, RetireResponse};

use crate::state::KvcatState;

pub fn set_instance_flags(
    state: &KvcatState,
    id: &str,
    flags: &FlagsRequest,
) -> Result<(bool, bool), String> {
    state
        .set_flags(id, flags)
        .ok_or_else(|| format!("unknown instance {id}"))
}

pub async fn bump_epoch(state: &KvcatState) -> Result<u64, String> {
    state.bump_epoch_persisted().await
}

pub fn retire_ns(state: &KvcatState, ns: &str, now_ms: u64) -> RetireResponse {
    RetireResponse {
        tombstoned: state.retire(ns, now_ms),
    }
}

#[cfg(test)]
#[path = "tests/admin.rs"]
mod tests;
