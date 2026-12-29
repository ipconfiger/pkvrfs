use super::*;
use kvs3_common::key::object_key;
use kvs3_common::s3::memory::MemoryStore;
use kvs3_common::s3::ObjectStore;
use std::sync::Arc;

use crate::config::Config;

#[tokio::test]
async fn reconcile_all_discovers_namespace_from_bucket_objects() {
    let store = Arc::new(MemoryStore::new());
    let cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    let state = KvcatState::new(cfg, Some(store.clone()));
    let hash = vec![9u8; 32];
    let obj = object_key("discns", &hash, 0).unwrap();
    let kid = kvs3_common::key::key_id(&hash, 0).unwrap();
    let mut meta = BTreeMap::new();
    meta.insert("kv-fmt".into(), "1".into());
    meta.insert("kv-ns".into(), "discns".into());
    meta.insert("kv-key".into(), kid);
    meta.insert("kv-len".into(), "4".into());
    meta.insert("kv-xxh3".into(), "abcd".into());
    meta.insert("kv-pos".into(), "64".into());
    meta.insert("kv-parent".into(), "-".into());
    meta.insert("kv-class".into(), "auto".into());
    store.put_sync("kv", &obj, b"data".to_vec(), meta);
    store.put_sync("kv", "kv/not-an-object", b"x".to_vec(), BTreeMap::new());
    let discovered = discover_namespaces(&state).await;
    assert_eq!(discovered, vec!["discns".to_string()]);
    // discover=false skips the full-bucket LIST and finds nothing new.
    let no_disc = reconcile_all(&state, 1000, false).await;
    assert!(no_disc.is_empty());
    let all = reconcile_all(&state, 1000, true).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].0, "discns");
    assert_eq!(all[0].1.adopted, 1);
    assert_eq!(
        state.namespaces.read().unwrap()["discns"].present_count(),
        1
    );
    let state2 = KvcatState::new(
        Config {
            s3_endpoint: "http://x".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            ..Default::default()
        },
        None,
    );
    assert!(discover_namespaces(&state2).await.is_empty());
}
struct CountingHeadStore {
    inner: MemoryStore,
    heads: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl ObjectStore for CountingHeadStore {
    async fn get(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
        self.inner.get(bucket, key).await
    }
    async fn put(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
    ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
        self.inner.put(bucket, key, body, meta).await
    }
    async fn head(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
        self.heads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.head(bucket, key).await
    }
    async fn delete_objects(
        &self,
        bucket: &str,
        keys: &[String],
    ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
        self.inner.delete_objects(bucket, keys).await
    }
    async fn list(
        &self,
        bucket: &str,
        prefix: Option<&str>,
        max_keys: Option<u32>,
        token: Option<&str>,
    ) -> Result<kvs3_common::s3::ListResult, kvs3_common::s3::StoreError> {
        self.inner.list(bucket, prefix, max_keys, token).await
    }
}

#[tokio::test]
async fn reconcile_skips_head_for_known_and_batches_adoption() {
    let store = Arc::new(CountingHeadStore {
        inner: MemoryStore::new(),
        heads: std::sync::atomic::AtomicUsize::new(0),
    });
    let cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    let state = KvcatState::new(cfg, Some(store.clone()));
    let mut kids = Vec::new();
    for i in 1..=8u8 {
        let hash: Vec<u8> = (0..32).map(|j| i.wrapping_add(j)).collect();
        let obj = object_key("ns", &hash, 0).unwrap();
        let kid = kvs3_common::key::key_id(&hash, 0).unwrap();
        let mut m = BTreeMap::new();
        m.insert("kv-fmt".into(), "1".into());
        m.insert("kv-ns".into(), "ns".into());
        m.insert("kv-key".into(), kid.clone());
        m.insert("kv-len".into(), "4".into());
        m.insert("kv-xxh3".into(), "abcd".into());
        m.insert("kv-pos".into(), "128".into());
        m.insert("kv-parent".into(), "-".into());
        m.insert("kv-class".into(), "auto".into());
        store.inner.put_sync("kv", &obj, b"data".to_vec(), m);
        kids.push(kid);
    }
    let r = reconcile_ns(&state, "ns", 1000).await.unwrap();
    assert_eq!(r.adopted, 8);
    assert_eq!(store.heads.load(std::sync::atomic::Ordering::SeqCst), 8);
    // Second pass: all keys known -> no HEADs at all.
    let r2 = reconcile_ns(&state, "ns", 2000).await.unwrap();
    assert_eq!(r2.scanned, 8);
    assert_eq!(r2.adopted, 0);
    assert_eq!(store.heads.load(std::sync::atomic::Ordering::SeqCst), 8);
    assert_eq!(state.namespaces.read().unwrap()["ns"].present_count(), 8);
    let _ = kids;
}
