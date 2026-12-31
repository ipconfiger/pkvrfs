use super::*;

fn meta() -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert("kv-ns".into(), "ns1".into());
    m
}

#[tokio::test]
async fn put_get_head_delete() {
    let s = MemoryStore::new();
    let put = s.put("b", "kv/x", b"hello", &meta()).await.unwrap();
    assert_eq!(put.status, 200);
    assert!(put.etag.unwrap().starts_with('"'));
    let g = s.get("b", "kv/x").await.unwrap();
    assert_eq!(g.status, 200);
    assert_eq!(g.body, b"hello");
    assert_eq!(g.headers.get("x-amz-meta-kv-ns").unwrap(), "ns1");
    assert_eq!(g.headers.get("content-length").unwrap(), "5");
    let h = s.head("b", "kv/x").await.unwrap();
    assert_eq!(h.status, 200);
    assert!(h.body.is_empty());
    assert_eq!(h.headers.get("content-length").unwrap(), "5");
    let miss = s.get("b", "kv/none").await.unwrap();
    assert_eq!(miss.status, 404);
    assert_eq!(s.head("b", "kv/none").await.unwrap().status, 404);
    let d = s
        .delete_objects("b", &["kv/x".into(), "kv/none".into()])
        .await
        .unwrap();
    // S3-compatible: every requested key is reported as Deleted.
    assert_eq!(d.deleted, vec!["kv/x".to_string(), "kv/none".to_string()]);
    assert_eq!(s.get_sync("b", "kv/x"), None);
}

#[tokio::test]
async fn list_prefix_and_pagination() {
    let s = MemoryStore::new();
    for k in ["kv/a", "kv/b", "kv/c", "other/x"] {
        s.put("b", k, k.as_bytes(), &BTreeMap::new()).await.unwrap();
    }
    let r = s.list("b", Some("kv/"), Some(2), None).await.unwrap();
    assert_eq!(r.keys.len(), 2);
    assert_eq!(r.keys[0].key, "kv/a");
    assert_eq!(r.keys[0].size, 4);
    assert_eq!(r.next_token.as_deref(), Some("kv/b"));
    let r2 = s
        .list("b", Some("kv/"), Some(2), r.next_token.as_deref())
        .await
        .unwrap();
    assert_eq!(r2.keys.len(), 1);
    assert_eq!(r2.keys[0].key, "kv/c");
    assert!(r2.next_token.is_none());
    let r3 = s.list("b", None, None, None).await.unwrap();
    assert_eq!(r3.keys.len(), 4);
    assert_eq!(s.all_keys("b").len(), 4);
    assert!(s.all_keys("missing").is_empty());
}

#[tokio::test]
async fn snapshot_crash_and_import() {
    let s = MemoryStore::new();
    s.put("b", "k1", b"1", &BTreeMap::new()).await.unwrap();
    s.put("b", "k2", b"2", &BTreeMap::new()).await.unwrap();
    s.put("b", "k1", b"11", &BTreeMap::new()).await.unwrap();
    assert_eq!(s.write_count(), 3);
    let lost = s.crash_lose_last(1);
    assert_eq!(lost, 1);
    assert_eq!(s.get_sync("b", "k1").unwrap().body, b"1");
    let lost = s.crash_lose_last(5);
    assert_eq!(lost, 2);
    assert!(s.get_sync("b", "k2").is_none());
    assert_eq!(s.crash_lose_last(1), 0);

    s.put("b", "k3", b"3", &meta()).await.unwrap();
    let snap = s.snapshot();
    assert_eq!(snap.objects.len(), 1);
    let t = MemoryStore::new();
    t.import_snapshot(&snap);
    assert_eq!(t.get_sync("b", "k3").unwrap().body, b"3");
    assert_eq!(t.get_sync("b", "k3").unwrap().meta, meta());
    assert_eq!(t.total_load(), 1);
    t.clear();
    assert_eq!(t.total_load(), 0);
}

#[test]
fn md5_known() {
    assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
}

#[test]
fn simple_map_default() {
    let m = SimpleMap::default();
    assert!(m.0.is_empty());
}
#[tokio::test]
async fn conditional_put_honors_if_match() {
    let s = MemoryStore::new();
    let first = s.put("b", "k", b"1", &BTreeMap::new()).await.unwrap();
    assert_eq!(first.status, 200);
    let etag = first.etag.unwrap();
    let stale = s
        .put_conditional("b", "k", b"2", &BTreeMap::new(), Some("\"bogus\""))
        .await
        .unwrap();
    assert_eq!(stale.status, 412);
    assert_eq!(s.get_sync("b", "k").unwrap().body, b"1");
    let ok = s
        .put_conditional("b", "k", b"2", &BTreeMap::new(), Some(&etag))
        .await
        .unwrap();
    assert_eq!(ok.status, 200);
    assert_eq!(s.get_sync("b", "k").unwrap().body, b"2");
}

#[tokio::test]
async fn c068_memory_delete_objects_opts_enforces_expiry() {
    let s = MemoryStore::new();
    s.put("b", "k", b"v", &BTreeMap::new()).await.unwrap();
    let now = crate::s3::sigv4::epoch_now();
    let expired = CallOpts {
        sign_window: Some((now.saturating_sub(100), 10)),
        ..Default::default()
    };
    let r = s
        .delete_objects_opts("b", &["k".into()], &expired)
        .await
        .unwrap();
    assert_eq!(r.status, 403);
    assert!(s.get_sync("b", "k").is_some());
    let valid = CallOpts {
        sign_window: Some((now, 10)),
        ..Default::default()
    };
    let r = s
        .delete_objects_opts("b", &["k".into()], &valid)
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.deleted, vec!["k".to_string()]);
    assert!(s.get_sync("b", "k").is_none());
}
