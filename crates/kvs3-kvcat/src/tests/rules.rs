use super::*;

#[test]
fn wildcard_match_and_eval() {
    assert!(glob_match("*-gpu07-*", "pre-gpu07-dp0"));
    assert!(!glob_match("*-gpu07-*", "pre-gpu08-dp0"));
    assert!(glob_match("*", "anything"));
    let set = RuleSet {
        format: 1,
        rev: 3,
        rules: vec![
            Rule {
                id: "iso".into(),
                matcher: RuleMatch {
                    instance: "*-gpu07-*".into(),
                    bucket: String::new(),
                    ns: String::new(),
                },
                read: true,
                write: false,
                reason: "bad".into(),
                by: "ops".into(),
                created_at_ms: 1,
                expires_at_ms: 0,
            },
            Rule {
                id: "expired".into(),
                matcher: RuleMatch {
                    instance: "*".into(),
                    bucket: String::new(),
                    ns: String::new(),
                },
                read: false,
                write: false,
                reason: String::new(),
                by: String::new(),
                created_at_ms: 1,
                expires_at_ms: 100,
            },
        ],
    };
    let (r, w, ids) = set.eval("pre-gpu07-dp0", "b", "n", 50);
    assert!(!r && !w);
    assert!(ids.contains(&"iso".to_string()));
    assert!(ids.contains(&"expired".to_string()));
    let (r, w, ids) = set.eval("pre-gpu07-dp0", "b", "n", 100);
    assert!(r && !w);
    assert_eq!(ids, vec!["iso".to_string()]);
    let (r, w, ids) = set.eval("other", "b", "n", 50);
    assert!(!r && !w);
    assert_eq!(ids, vec!["expired".to_string()]);
}

#[tokio::test]
async fn rule_set_store_roundtrip_memory() {
    use kvs3_common::s3::ObjectStore;
    let store_concrete = std::sync::Arc::new(kvs3_common::s3::memory::MemoryStore::new());
    let store: std::sync::Arc<dyn ObjectStore> = store_concrete;
    let set = RuleSet {
        format: 1,
        rev: 1,
        rules: vec![Rule {
            id: "r1".into(),
            matcher: RuleMatch {
                instance: "i*".into(),
                bucket: String::new(),
                ns: String::new(),
            },
            read: true,
            write: false,
            reason: "x".into(),
            by: "ops".into(),
            created_at_ms: 0,
            expires_at_ms: 0,
        }],
    };
    let written = set.store(&store, "meta", "bkt", None).await.unwrap();
    assert!(matches!(written, kvs3_common::s3::CondPut::Written { .. }));
    let (loaded, etag) = RuleSet::load(&store, "meta", "bkt").await.unwrap().unwrap();
    assert_eq!(loaded, set);
    assert!(!etag.is_empty());
    // Conditional update succeeds with etag, conflicts with stale etag.
    let mut next = set.clone();
    next.rev = 2;
    assert!(matches!(
        next.store(&store, "meta", "bkt", Some(&etag))
            .await
            .unwrap(),
        kvs3_common::s3::CondPut::Written { .. }
    ));
    assert!(matches!(
        set.store(&store, "meta", "bkt", Some(&etag)).await.unwrap(),
        kvs3_common::s3::CondPut::Conflict
    ));
}
