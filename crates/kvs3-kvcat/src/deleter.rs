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
pub(crate) async fn delete_on(
    store: &dyn ObjectStore,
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
    let Some(store) = st.store.as_ref() else {
        return vec![KeyOutcome::Unknown; keys.len()];
    };
    let timeout = Duration::from_millis(st.cfg.s3_timeout_ms.max(1));
    delete_on(store.as_ref(), timeout, bucket, keys).await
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
mod tests {
    use super::*;
    use kvs3_common::s3::memory::MemoryStore;

    #[test]
    fn classify_answers() {
        let res = |status, deleted: &[&str], errors: &[(&str, &str)]| DeleteResult {
            status,
            deleted: deleted.iter().map(|s| s.to_string()).collect(),
            errors: errors
                .iter()
                .map(|(k, c)| kvs3_common::s3::DeleteError {
                    key: k.to_string(),
                    code: c.to_string(),
                })
                .collect(),
        };
        assert_eq!(classify(&res(200, &["k"], &[]), "k"), KeyOutcome::Deleted);
        assert_eq!(
            classify(&res(200, &[], &[("k", "NoSuchKey")]), "k"),
            KeyOutcome::Missing
        );
        assert_eq!(
            classify(&res(200, &[], &[("k", "NoSuchVersion")]), "k"),
            KeyOutcome::Missing
        );
        assert_eq!(
            classify(&res(200, &[], &[("k", "AccessDenied")]), "k"),
            KeyOutcome::Denied("AccessDenied".into())
        );
        assert_eq!(
            classify(&res(200, &[], &[("k", "ServiceUnavailable")]), "k"),
            KeyOutcome::Unknown
        );
        assert_eq!(classify(&res(200, &[], &[]), "k"), KeyOutcome::Unknown);
        assert_eq!(
            classify(&res(403, &[], &[]), "k"),
            KeyOutcome::Denied("status 403".into())
        );
        assert_eq!(classify(&res(500, &[], &[]), "k"), KeyOutcome::Unknown);
    }

    #[tokio::test]
    async fn memory_delete_missing_is_deleted() {
        let store = MemoryStore::new();
        let key = kvs3_common::key::deletable_row_key("ns", "kv/ns/aa/bb/cc-g0.kv").unwrap_or_else(
            |_| {
                let h: Vec<u8> = (0..32).collect();
                let obj = kvs3_common::key::object_key("ns", &h, 0).unwrap();
                kvs3_common::key::deletable_row_key("ns", &obj).unwrap()
            },
        );
        let out = delete_on(&store, Duration::from_secs(1), "b", &[key]).await;
        assert_eq!(out, vec![KeyOutcome::Deleted]);
    }
}
