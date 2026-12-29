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
    let key =
        kvs3_common::key::deletable_row_key("ns", "kv/ns/aa/bb/cc-g0.kv").unwrap_or_else(|_| {
            let h: Vec<u8> = (0..32).collect();
            let obj = kvs3_common::key::object_key("ns", &h, 0).unwrap();
            kvs3_common::key::deletable_row_key("ns", &obj).unwrap()
        });
    let out = delete_on(&store, Duration::from_secs(1), "b", &[key]).await;
    assert_eq!(out, vec![KeyOutcome::Deleted]);
}
