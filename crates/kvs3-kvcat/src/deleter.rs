//! Single sanctioned kvcat deletion entry point (CP-01, G-7).

use std::collections::HashMap;
use std::time::Duration;

use kvs3_common::key::DeletableKey;
use kvs3_common::s3::{DeleteResult, ObjectStore};

use crate::state::KvcatState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyOutcome {
    Deleted,
    Missing,
    Denied(String),
    Unknown,
}

fn classify(res: &DeleteResult, key: &str) -> KeyOutcome {
    if res.status == 401 || res.status == 403 {
        return KeyOutcome::Denied(format!("status {}", res.status));
    }
    if res.status != 200 {
        return KeyOutcome::Unknown;
    }
    if res.deleted.iter().any(|k| k == key) {
        return KeyOutcome::Deleted;
    }
    if let Some(err) = res.errors.iter().find(|e| e.key == key) {
        let code = err.code.as_str();
        if code.eq_ignore_ascii_case("NoSuchKey") || code.eq_ignore_ascii_case("NoSuchVersion") {
            return KeyOutcome::Missing;
        }
        if code.eq_ignore_ascii_case("AccessDenied")
            || code.eq_ignore_ascii_case("InvalidArgument")
            || code.eq_ignore_ascii_case("InvalidRequest")
            || code.eq_ignore_ascii_case("MethodNotAllowed")
        {
            return KeyOutcome::Denied(code.to_string());
        }
        return KeyOutcome::Unknown;
    }
    KeyOutcome::Unknown
}

/// The only function in kvcat that calls `ObjectStore::delete_objects`.
pub(crate) async fn delete_on<S: ObjectStore + ?Sized>(
    store: &S,
    timeout: Duration,
    bucket: &str,
    keys: &[DeletableKey],
) -> Vec<KeyOutcome> {
    if keys.is_empty() {
        return Vec::new();
    }
    let raw: Vec<String> = keys.iter().map(|k| k.as_str().to_string()).collect();
    let res = tokio::time::timeout(timeout, store.delete_objects(bucket, &raw)).await;
    match res {
        Ok(Ok(r)) => keys.iter().map(|k| classify(&r, k.as_str())).collect(),
        Ok(Err(_)) | Err(_) => vec![KeyOutcome::Unknown; keys.len()],
    }
}

/// Business-code entry point: uses `st.store` and the configured timeout.
pub async fn delete_checked(
    st: &KvcatState,
    bucket: &str,
    keys: &[DeletableKey],
) -> Vec<KeyOutcome> {
    if keys.is_empty() {
        return Vec::new();
    }
    // CP-12 audit mode computes and records but never deletes data objects.
    if st.cfg.parsed_features.delete_mode == "audit" {
        return vec![KeyOutcome::Denied("delete_mode=audit".into()); keys.len()];
    }
    // AV-04: no data-bucket deletions during the 20 s takeover quarantine.
    if !st.deletes_allowed(crate::state::real_now_ms()) {
        return vec![KeyOutcome::Unknown; keys.len()];
    }
    let Some(store) = st.store.as_ref() else {
        return vec![KeyOutcome::Unknown; keys.len()];
    };
    let timeout = Duration::from_millis(st.cfg.s3_timeout_ms.max(1));
    delete_on(store.as_ref(), timeout, bucket, keys).await
}

/// CLI-only meta-bucket cleanup (v1 WAL after export-v1). Caller must have
/// verified the lease is released; keys must still be sanitized DeletableKeys.
pub async fn delete_cli_meta(
    store: &dyn ObjectStore,
    timeout: Duration,
    bucket: &str,
    keys: &[DeletableKey],
) -> Vec<KeyOutcome> {
    delete_on(store, timeout, bucket, keys).await
}

/// Convenience for callers that need per-key outcome lookup.
pub fn outcomes_to_map(
    keys: &[DeletableKey],
    outcomes: &[KeyOutcome],
) -> HashMap<String, KeyOutcome> {
    keys.iter()
        .map(|k| k.as_str().to_string())
        .zip(outcomes.iter().cloned())
        .collect()
}

#[cfg(test)]
#[path = "tests/deleter.rs"]
mod tests;
