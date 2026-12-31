use super::*;
use kvs3_common::ns::Descriptor;
use kvs3_common::proto::ObjMeta;
use kvs3_common::s3::memory::MemoryStore;
use serde_json::json;

use crate::config::Config;
use crate::state::{Durability, ObjState};

fn cfg() -> Config {
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    cfg.parsed_features.segment_v1_unsafe = true;
    cfg
}

fn meta(key: &str) -> ObjMeta {
    ObjMeta {
        key: key.into(),
        len: 10,
        pos: 1,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: "ab".into(),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    }
}

fn wal_segment_keys(store: &MemoryStore, bucket: &str, ns: &str) -> Vec<String> {
    let prefix = wal_prefix(bucket, ns);
    let (entries, _) = store.list_sync("meta", &prefix, None, 10_000);
    let mut keys: Vec<String> = entries.into_iter().map(|(k, _)| k).collect();
    keys.sort();
    keys
}

fn put_segment(
    store: &MemoryStore,
    bucket: &str,
    ns: &str,
    state_id: u64,
    base_seq: u64,
    base_state_id: u64,
    deltas: Vec<Delta>,
) {
    let first_seq = deltas.first().map(|d| d.seq).unwrap_or(base_seq + 1);
    let last_seq = deltas.last().map(|d| d.seq).unwrap_or(first_seq);
    let key = wal_segment_key(bucket, ns, state_id, first_seq, last_seq);
    let wal = PersistedWal {
        base_seq,
        base_state_id,
        deltas,
    };
    store.put_sync(
        "meta",
        &key,
        encode_zstd_json(&wal).unwrap(),
        Default::default(),
    );
}

fn delta(seq: u64, key: &str) -> Delta {
    Delta {
        seq,
        adds: vec![meta(key)],
        removes: vec![],
        tentative: vec![],
        timeline: 0,
    }
}

#[tokio::test]
async fn persist_and_load_roundtrip() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    let errors = persist_all(&state, 200).await;
    assert!(errors.is_empty(), "{errors:?}");
    // Verify snapshot body exists at expected key.
    let snap_obj = store
        .get_sync("meta", "kvcat-meta/kv/ns1/snap-latest")
        .unwrap();
    let snap = kvs3_common::snapfmt::decode_snapshot_bytes(&snap_obj.body).unwrap();
    assert_eq!(snap.keys, 1);
    assert_eq!(snap.seq, 1);
    // Load into fresh state.
    let state2 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    let loaded = load_all_persisted(&state2).await;
    assert_eq!(loaded, 1);
    {
        let map = state2.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert!(ns.objs.contains_key("k1"));
        assert_eq!(ns.present_count(), 1);
        assert!(ns.present_keys.contains("k1"));
        // Snapshots are lazily built; the filter is restored on demand.
        assert!(ns.snapshot.is_none());
    }
    {
        let cache = state2.build_snapshot_cached("ns1", 250).await.unwrap();
        let f = kvs3_common::snapfmt::decode_snapshot_bytes(&cache.binary)
            .unwrap()
            .into_filter()
            .unwrap()
            .unwrap();
        assert!(f.contains_kid_bytes(b"k1"));
    }
    // List persisted namespaces filters unrelated keys.
    store.put_sync(
        "meta",
        "kvcat-meta/other/state-latest.zst",
        b"notzstd".to_vec(),
        Default::default(),
    );
    store.put_sync(
        "meta",
        "kvcat-meta/irrelevant/file",
        b"x".to_vec(),
        Default::default(),
    );
    let store_dyn: Arc<dyn ObjectStore> = store.clone();
    let list = list_persisted_namespaces(&store_dyn, "meta", "kv").await;
    assert_eq!(list, vec!["ns1".to_string()]);
    // Corrupt zstd yields None.
    assert!(load_state(&store_dyn, "meta", "kv", "other")
        .await
        .is_none());
    assert!(load_state(&store_dyn, "meta", "kv", "missing")
        .await
        .is_none());
    // Missing store -> persist errors.
    let state3 = KvcatState::new(cfg(), None);
    assert!(persist_snapshot(&state3, "x", 0).await.is_err());
    assert!(persist_state(&state3, "x").await.is_err());
}

#[tokio::test]
async fn persist_errors_on_bad_status() {
    struct StatusStore;
    #[async_trait::async_trait]
    impl ObjectStore for StatusStore {
        async fn get(
            &self,
            _: &str,
            _: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            Ok(kvs3_common::s3::GetObject::default())
        }
        async fn put(
            &self,
            _: &str,
            _: &str,
            _: &[u8],
            _: &std::collections::BTreeMap<String, String>,
        ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
            Ok(kvs3_common::s3::PutObjectResult {
                status: 500,
                etag: None,
            })
        }
        async fn head(
            &self,
            _: &str,
            _: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            Err(kvs3_common::s3::StoreError::Http("x".into()))
        }
        async fn delete_objects(
            &self,
            _: &str,
            _: &[String],
        ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
            Err(kvs3_common::s3::StoreError::Http("x".into()))
        }
        async fn list(
            &self,
            _: &str,
            _: Option<&str>,
            _: Option<u32>,
            _: Option<&str>,
        ) -> Result<kvs3_common::s3::ListResult, kvs3_common::s3::StoreError> {
            Err(kvs3_common::s3::StoreError::Http("x".into()))
        }
    }
    let state = Arc::new(KvcatState::new(cfg(), Some(Arc::new(StatusStore))));
    state.ensure_ns("n");
    let errs = persist_all(&state, 10).await;
    assert_eq!(errs.len(), 2);
    let state_empty = Arc::new(KvcatState::new(cfg(), Some(Arc::new(StatusStore))));
    assert_eq!(load_all_persisted(&state_empty).await, 0);
    let state_none = KvcatState::new(cfg(), None);
    assert_eq!(load_all_persisted(&Arc::new(state_none)).await, 0);
}
#[tokio::test]
async fn load_failure_marks_ns_and_blocks_persist_overwrite() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("good");
    state.claim("good", "i", 60, &["k1".into()], 0);
    state.publish("good", "i", &[meta("k1")], 100);
    persist_state(&state, "good").await.unwrap();
    // Add a corrupt state object for another namespace.
    store.put_sync(
        "meta",
        &state_key("kv", "bad"),
        b"not-zstd".to_vec(),
        Default::default(),
    );
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    let err = load_all_persisted_checked(&loader).await.unwrap_err();
    assert!(err.contains("bad"), "{err}");
    assert!(loader.ns_persist_failed("bad"));
    assert!(!loader.ns_persist_failed("good"));
    assert!(loader.namespaces.read().unwrap().contains_key("good"));
    assert!(!loader.namespaces.read().unwrap().contains_key("bad"));
    assert_eq!(
        loader
            .metrics
            .persisted_load_errors_total
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    // persist_all must skip the failed namespace and leave its bytes intact.
    let before = store.get_sync("meta", &state_key("kv", "bad")).unwrap();
    let errs = persist_all(&loader, 500).await;
    assert!(errs
        .iter()
        .any(|e| e.contains("skipping failed-load ns bad")));
    let after = store.get_sync("meta", &state_key("kv", "bad")).unwrap();
    assert_eq!(before.body, after.body);
}

#[tokio::test]
async fn foreign_partition_isolated() {
    let store = Arc::new(MemoryStore::new());
    // Persist a namespace for bucket "kv".
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    persist_state(&state, "ns1").await.unwrap();
    // Another bucket's partition in the same meta bucket.
    store.put_sync(
        "meta",
        &state_key("other", "ns2"),
        b"foreign-state".to_vec(),
        Default::default(),
    );
    let store_dyn: Arc<dyn ObjectStore> = store.clone();
    let foreign = foreign_partition_buckets(&store_dyn, "meta", "kv", 1000)
        .await
        .unwrap();
    assert_eq!(foreign, vec!["other".to_string()]);
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    assert!(loader.namespaces.read().unwrap().contains_key("ns1"));
    assert!(!loader.namespaces.read().unwrap().contains_key("ns2"));
    // Foreign bytes are untouched.
    assert_eq!(
        store
            .get_sync("meta", &state_key("other", "ns2"))
            .unwrap()
            .body,
        b"foreign-state"
    );
}

#[tokio::test]
async fn list_errors_propagate() {
    struct ListErrStore;
    #[async_trait::async_trait]
    impl ObjectStore for ListErrStore {
        async fn get(
            &self,
            _: &str,
            _: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            Err(kvs3_common::s3::StoreError::Http("x".into()))
        }
        async fn put(
            &self,
            _: &str,
            _: &str,
            _: &[u8],
            _: &std::collections::BTreeMap<String, String>,
        ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
            Err(kvs3_common::s3::StoreError::Http("x".into()))
        }
        async fn head(
            &self,
            _: &str,
            _: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            Err(kvs3_common::s3::StoreError::Http("x".into()))
        }
        async fn delete_objects(
            &self,
            _: &str,
            _: &[String],
        ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
            Err(kvs3_common::s3::StoreError::Http("x".into()))
        }
        async fn list(
            &self,
            _: &str,
            _: Option<&str>,
            _: Option<u32>,
            _: Option<&str>,
        ) -> Result<kvs3_common::s3::ListResult, kvs3_common::s3::StoreError> {
            Ok(kvs3_common::s3::ListResult {
                status: 503,
                keys: vec![],
                next_token: None,
            })
        }
    }
    let state = Arc::new(KvcatState::new(cfg(), Some(Arc::new(ListErrStore))));
    let err = load_all_persisted_checked(&state).await.unwrap_err();
    assert!(err.contains("status 503"), "{err}");
    assert!(state.namespaces.read().unwrap().is_empty());
}

#[tokio::test]
async fn legacy_state_key_fallback() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("old");
    let h = vec![7u8; 32];
    let kid = kvs3_common::key::key_id(&h, 0).unwrap();
    let obj_key = kvs3_common::key::object_key("old", &h, 0).unwrap();
    // V7/CP-11 §9: legacy import requires at least one owned object in the
    // data bucket (HEAD probe).
    store.put_sync(
        "kv",
        &obj_key,
        b"data".to_vec(),
        std::collections::BTreeMap::new(),
    );
    state.claim("old", "i", 60, std::slice::from_ref(&kid), 0);
    state.publish("old", "i", &[meta(&kid)], 100);
    // Write state under legacy key only.
    let ns_state = {
        let map = state.namespaces.read().unwrap();
        map.get("old").unwrap().clone()
    };
    let raw = serde_json::to_vec(&ns_state).unwrap();
    let compressed = zstd::stream::encode_all(raw.as_slice(), 3).unwrap();
    store.put_sync(
        "meta",
        &legacy_state_key("old"),
        compressed,
        Default::default(),
    );
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    let map = loader.namespaces.read().unwrap();
    assert!(map.contains_key("old"));
    assert_eq!(map.get("old").unwrap().present_count(), 1);
}
#[tokio::test]
async fn persist_skips_unchanged_and_writes_dirty() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    let errs = persist_all(&state, 10).await;
    assert!(errs.is_empty(), "{errs:?}");
    let w1 = store.write_count();
    assert_eq!(w1, 2, "new ns writes snapshot + state");
    // No seq change: both files are skipped.
    let errs = persist_all(&state, 20).await;
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(store.write_count(), w1);
    // Explicit persist calls also skip.
    persist_snapshot(&state, "ns1", 30).await.unwrap();
    persist_state(&state, "ns1").await.unwrap();
    assert_eq!(store.write_count(), w1);
    // A seq change is dirty and rewrites both files.
    state.claim("ns1", "i", 60, &["k2".into()], 0);
    state.publish("ns1", "i", &[meta("k2")], 40);
    let errs = persist_all(&state, 50).await;
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(store.write_count(), w1 + 2);
    // Loading marks the loaded seq as persisted: shutdown persist skips clean.
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted(&loader).await, 1);
    let w2 = store.write_count();
    let errs = persist_all(&loader, 60).await;
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(store.write_count(), w2);
    // Dirtying after load writes again.
    loader.claim("ns1", "i", 60, &["k3".into()], 0);
    loader.publish("ns1", "i", &[meta("k3")], 70);
    let errs = persist_all(&loader, 80).await;
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(store.write_count(), w2 + 2);
}

#[tokio::test]
async fn descriptor_only_dirty_writes_and_idle_or_loaded_skips() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    let errs = persist_all(&state, 10).await;
    assert!(errs.is_empty(), "{errs:?}");
    let w1 = store.write_count();
    assert_eq!(w1, 2, "baseline writes snapshot + state");
    // Idle: no seq or descriptor change -> skip.
    assert!(persist_all(&state, 20).await.is_empty());
    assert_eq!(store.write_count(), w1);
    // First descriptor registration changes no seq but is dirty for state.
    let d1 = Descriptor::new("ns1", "i", "t", json!({"model_fp": "aa"})).unwrap();
    assert_eq!(state.register("ns1", "i", &d1).status, "ok");
    assert!(persist_all(&state, 30).await.is_empty());
    assert_eq!(
        store.write_count(),
        w1 + 1,
        "state only, snapshot seq unchanged"
    );
    assert!(persist_all(&state, 40).await.is_empty());
    assert_eq!(store.write_count(), w1 + 1);
    // fill_none_hash also dirties descriptor-only metadata.
    let d2 = Descriptor::new(
        "ns1",
        "i",
        "t",
        json!({"model_fp": "aa", "none_hash_fp": "fp1"}),
    )
    .unwrap();
    assert_eq!(state.register("ns1", "i", &d2).status, "ok");
    assert!(persist_all(&state, 50).await.is_empty());
    assert_eq!(store.write_count(), w1 + 2);
    assert!(persist_all(&state, 60).await.is_empty());
    assert_eq!(store.write_count(), w1 + 2);
    // Loaded baseline is clean and the persisted descriptor is intact.
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted(&loader).await, 1);
    {
        let map = loader.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        let d = ns.descriptor.as_ref().unwrap();
        assert_eq!(d.fields["none_hash_fp"], json!("fp1"));
    }
    let w2 = store.write_count();
    assert!(persist_all(&loader, 70).await.is_empty());
    assert_eq!(store.write_count(), w2, "loaded ns skips persist");
    // Re-registering the same completed descriptor does not dirty.
    assert_eq!(loader.register("ns1", "i", &d2).status, "ok");
    assert!(persist_all(&loader, 80).await.is_empty());
    assert_eq!(store.write_count(), w2);
}

#[tokio::test]
async fn descriptor_dirty_failure_does_not_mark_clean() {
    let store = Arc::new(FailOnceStore {
        inner: MemoryStore::new(),
        fail_next: std::sync::atomic::AtomicBool::new(false),
    });
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    let errs = persist_all(&state, 10).await;
    assert!(errs.is_empty(), "{errs:?}");
    let w = store.inner.write_count();
    let d1 = Descriptor::new("ns1", "i", "t", json!({"model_fp": "aa"})).unwrap();
    assert_eq!(state.register("ns1", "i", &d1).status, "ok");
    store
        .fail_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let errs = persist_all(&state, 20).await;
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(store.inner.write_count(), w);
    assert_eq!(state.persisted_state_seq("ns1"), Some(0));
    assert_eq!(state.persisted_state_dirty_gen("ns1"), Some(0));
    // Failure did not mark the descriptor generation clean: retry writes.
    let errs = persist_all(&state, 30).await;
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(store.inner.write_count(), w + 1);
    assert_eq!(state.persisted_state_dirty_gen("ns1"), Some(1));
}

struct GatedPutStore {
    inner: MemoryStore,
    gate_next_put: std::sync::atomic::AtomicBool,
    started: Arc<tokio::sync::Semaphore>,
    release: Arc<tokio::sync::Semaphore>,
}

#[async_trait::async_trait]
impl ObjectStore for GatedPutStore {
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
        meta: &std::collections::BTreeMap<String, String>,
    ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
        if self
            .gate_next_put
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self.started.add_permits(1);
            let _ = self.release.acquire().await;
        }
        self.inner.put(bucket, key, body, meta).await
    }
    async fn head(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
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
async fn descriptor_dirty_during_put_is_not_cleared() {
    let store = Arc::new(GatedPutStore {
        inner: MemoryStore::new(),
        gate_next_put: std::sync::atomic::AtomicBool::new(false),
        started: Arc::new(tokio::sync::Semaphore::new(0)),
        release: Arc::new(tokio::sync::Semaphore::new(0)),
    });
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    persist_state(&state, "ns1").await.unwrap();
    assert_eq!(store.inner.write_count(), 1);
    let d1 = Descriptor::new("ns1", "i", "t", json!({"model_fp": "aa"})).unwrap();
    assert_eq!(state.register("ns1", "i", &d1).status, "ok");
    store
        .gate_next_put
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let st2 = state.clone();
    let task = tokio::spawn(async move { persist_state(&st2, "ns1").await });
    store.started.acquire().await.unwrap().forget();
    // A descriptor-only dirty mutation arrives while the first PUT is
    // still in flight; it must not be cleared when that PUT completes.
    let d2 = Descriptor::new(
        "ns1",
        "i",
        "t",
        json!({"model_fp": "aa", "none_hash_fp": "fp2"}),
    )
    .unwrap();
    assert_eq!(state.register("ns1", "i", &d2).status, "ok");
    store.release.add_permits(1);
    task.await.unwrap().unwrap();
    assert_eq!(store.inner.write_count(), 2);
    // Since gen advanced during the PUT, a follow-up persist writes again.
    persist_state(&state, "ns1").await.unwrap();
    assert_eq!(store.inner.write_count(), 3);
    persist_state(&state, "ns1").await.unwrap();
    assert_eq!(store.inner.write_count(), 3);
    let store_dyn: Arc<dyn ObjectStore> = store.clone();
    let loaded = load_state(&store_dyn, "meta", "kv", "ns1").await.unwrap();
    assert_eq!(
        loaded.descriptor.unwrap().fields["none_hash_fp"],
        json!("fp2")
    );
}

struct FailOnceStore {
    inner: MemoryStore,
    fail_next: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl ObjectStore for FailOnceStore {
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
        meta: &std::collections::BTreeMap<String, String>,
    ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
        if self
            .fail_next
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Ok(kvs3_common::s3::PutObjectResult {
                status: 500,
                etag: None,
            });
        }
        self.inner.put(bucket, key, body, meta).await
    }
    async fn head(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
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
async fn persist_failure_does_not_mark_clean() {
    let store = Arc::new(FailOnceStore {
        inner: MemoryStore::new(),
        fail_next: std::sync::atomic::AtomicBool::new(false),
    });
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    // State put fails: seq not marked, retry writes.
    store
        .fail_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(persist_state(&state, "ns1").await.is_err());
    assert_eq!(state.persisted_state_seq("ns1"), None);
    assert_eq!(store.inner.write_count(), 0);
    persist_state(&state, "ns1").await.unwrap();
    assert_eq!(state.persisted_state_seq("ns1"), Some(1));
    assert_eq!(store.inner.write_count(), 1);
    // Snapshot put fails: snapshot seq not marked, retry writes.
    store
        .fail_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(persist_snapshot(&state, "ns1", 110).await.is_err());
    assert_eq!(state.persisted_snapshot_seq("ns1"), None);
    persist_snapshot(&state, "ns1", 120).await.unwrap();
    assert_eq!(state.persisted_snapshot_seq("ns1"), Some(1));
    assert_eq!(store.inner.write_count(), 2);
    assert_eq!(store.inner.write_count(), 2);
}

#[tokio::test]
async fn load_accepts_persisted_snapshot_field() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("old");
    state.claim("old", "i", 60, &["k1".into()], 0);
    state.publish("old", "i", &[meta("k1")], 100);
    let f = kvs3_common::fuse16::Fuse16::build(&[b"k1".to_vec()]).unwrap();
    let mut ns_state = {
        let map = state.namespaces.read().unwrap();
        map.get("old").unwrap().clone()
    };
    ns_state.snapshot = Some(kvs3_common::proto::Snapshot {
        ns: "old".into(),
        seq: ns_state.seq,
        keys: 1,
        filter: Some(f.to_snapshot()),
        built_at_ms: 100,
    });
    let raw = serde_json::to_vec(&ns_state).unwrap();
    let compressed = zstd::stream::encode_all(raw.as_slice(), 3).unwrap();
    store.put_sync(
        "meta",
        &state_key("kv", "old"),
        compressed,
        Default::default(),
    );
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted(&loader).await, 1);
    let map = loader.namespaces.read().unwrap();
    let loaded = map.get("old").unwrap();
    assert!(loaded.filter.is_some());
    assert!(loaded.filter.as_ref().unwrap().contains(b"k1"));
}

#[tokio::test]
async fn incremental_wal_roundtrip_and_full_compaction() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    let errs = persist_all(&state, 200).await;
    assert!(errs.is_empty(), "{errs:?}");
    let base_writes = store.write_count();

    // seq 2: publish k2, seq 3: tombstone k1.
    state.publish("ns1", "i", &[meta("k2")], 300);
    {
        let mut map = state.namespaces.write().unwrap();
        assert!(map.get_mut("ns1").unwrap().tombstone("k1", 400));
    }
    let errs = persist_incremental_all(&state, 500).await;
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(
        store.write_count(),
        base_writes + 1,
        "incremental writes only the WAL object"
    );
    assert_eq!(state.persisted_state_seq("ns1"), Some(1));
    assert_eq!(state.persisted_wal_seq("ns1"), Some(3));
    assert!(state.wal_is_present("ns1"));
    let state_id = {
        let map = state.namespaces.read().unwrap();
        map.get("ns1").unwrap().state_id
    };
    let seg_key = wal_segment_key("kv", "ns1", state_id, 2, 3);
    let wal_obj = store.get_sync("meta", &seg_key).unwrap();
    let wal = decode_wal_bytes(&wal_obj.body, "ns1").unwrap();
    assert_eq!(wal.base_seq, 1);
    assert_eq!(wal.deltas.len(), 2);
    assert_eq!(wal.deltas[0].seq, 2);
    assert_eq!(wal.deltas[1].seq, 3);
    assert!(store.get_sync("meta", &wal_key("kv", "ns1")).is_none());
    assert_eq!(wal_segment_keys(&store, "kv", "ns1"), vec![seg_key.clone()]);
    // No new changes since the WAL write: skip.
    let errs = persist_incremental_all(&state, 550).await;
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(store.write_count(), base_writes + 1);

    // Restart: base state-latest (seq 1) + WAL (deltas 2, 3).
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    {
        let map = loader.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 3);
        assert!(matches!(
            ns.objs.get("k2").unwrap().state,
            ObjState::Present
        ));
        assert!(matches!(
            ns.objs.get("k1").unwrap().state,
            ObjState::Tomb { .. }
        ));
        assert_eq!(ns.present_count(), 1);
        assert!(ns.present_keys.contains("k2"));
        assert!(!ns.present_keys.contains("k1"));
        assert!(ns.leaf_index.iter().any(|(_, _, k)| k == "k2"));
        assert!(!ns.leaf_index.iter().any(|(_, _, k)| k == "k1"));
        assert_eq!(ns.log.len(), 3, "base log + replayed deltas");
        assert!(ns.snapshot.is_none());
    }
    assert_eq!(loader.persisted_state_seq("ns1"), Some(1));
    assert_eq!(loader.persisted_wal_seq("ns1"), Some(3));
    // load_state replays the same WAL.
    let store_dyn: Arc<dyn ObjectStore> = store.clone();
    let via_helper = load_state(&store_dyn, "meta", "kv", "ns1").await.unwrap();
    assert_eq!(via_helper.seq, 3);
    assert_eq!(via_helper.present_count(), 1);
    assert!(via_helper.objs.contains_key("k2"));

    // Full persist cleans up the WAL segments (no empty WAL write).
    let w2 = store.write_count();
    let errs = persist_all(&loader, 600).await;
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(store.write_count(), w2 + 2, "snapshot + state only");
    assert!(store.get_sync("meta", &seg_key).is_none());
    assert!(store.get_sync("meta", &wal_key("kv", "ns1")).is_none());
    assert!(wal_segment_keys(&store, "kv", "ns1").is_empty());
    assert_eq!(loader.persisted_state_seq("ns1"), Some(3));
    assert_eq!(loader.persisted_wal_seq("ns1"), None);
    assert!(!loader.wal_is_present("ns1"));
    let errs = persist_all(&loader, 650).await;
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(store.write_count(), w2 + 2, "clean after full persist");

    // Reload: state is already at seq 3 and no WAL exists.
    let loader2 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader2).await.unwrap(), 1);
    {
        let map = loader2.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 3);
        assert_eq!(ns.present_count(), 1);
        assert!(matches!(
            ns.objs.get("k2").unwrap().state,
            ObjState::Present
        ));
    }
    assert_eq!(loader2.persisted_state_seq("ns1"), Some(3));
    assert_eq!(loader2.persisted_wal_seq("ns1"), None);
    assert!(!loader2.wal_is_present("ns1"));
}

#[tokio::test]
async fn incremental_without_base_state_falls_back_to_full() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    assert_eq!(state.persisted_state_seq("ns1"), None);
    let w = store.write_count();
    let errs = persist_incremental_all(&state, 200).await;
    assert!(errs.is_empty(), "{errs:?}");
    // No WAL existed: full fallback writes snapshot + state only.
    assert_eq!(store.write_count(), w + 2);
    assert!(store.get_sync("meta", &state_key("kv", "ns1")).is_some());
    assert!(store.get_sync("meta", &wal_key("kv", "ns1")).is_none());
    assert!(wal_segment_keys(&store, "kv", "ns1").is_empty());
    assert_eq!(state.persisted_state_seq("ns1"), Some(1));
    assert!(!state.wal_is_present("ns1"));
}

#[tokio::test]
async fn invalid_wal_is_ignored() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    let errs = persist_all(&state, 200).await;
    assert!(errs.is_empty(), "{errs:?}");
    let base_state_id = {
        let map = state.namespaces.read().unwrap();
        map.get("ns1").unwrap().state_id
    };
    let wal_key_ns = wal_key("kv", "ns1");

    // 1) base_seq mismatch.
    let mismatch = PersistedWal {
        base_seq: 99,
        base_state_id,
        deltas: vec![Delta {
            seq: 100,
            adds: vec![meta("ghost")],
            removes: vec![],
            tentative: vec![],
            timeline: 0,
        }],
    };
    store.put_sync(
        "meta",
        &wal_key_ns,
        encode_zstd_json(&mismatch).unwrap(),
        Default::default(),
    );
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    {
        let map = loader.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 1);
        assert!(!ns.objs.contains_key("ghost"));
        assert_eq!(ns.present_count(), 1);
    }
    assert_eq!(loader.persisted_state_seq("ns1"), Some(1));

    // 2) Corrupt zstd body.
    store.put_sync(
        "meta",
        &wal_key_ns,
        b"not-zstd".to_vec(),
        Default::default(),
    );
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    {
        let map = loader.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 1);
        assert!(!ns.objs.contains_key("ghost"));
    }

    // 3) Non-contiguous delta seqs (skip seq 2).
    let gap = PersistedWal {
        base_seq: 1,
        base_state_id,
        deltas: vec![Delta {
            seq: 3,
            adds: vec![meta("ghost")],
            removes: vec![],
            tentative: vec![],
            timeline: 0,
        }],
    };
    store.put_sync(
        "meta",
        &wal_key_ns,
        encode_zstd_json(&gap).unwrap(),
        Default::default(),
    );
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    {
        let map = loader.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 1);
        assert!(!ns.objs.contains_key("ghost"));
    }

    // 4) Wrong namespace incarnation (stale WAL after reclaim/recreate).
    let stale = PersistedWal {
        base_seq: 1,
        base_state_id: base_state_id ^ 0xFF,
        deltas: vec![Delta {
            seq: 2,
            adds: vec![meta("ghost")],
            removes: vec![],
            tentative: vec![],
            timeline: 0,
        }],
    };
    store.put_sync(
        "meta",
        &wal_key_ns,
        encode_zstd_json(&stale).unwrap(),
        Default::default(),
    );
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    {
        let map = loader.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 1);
        assert!(!ns.objs.contains_key("ghost"));
        assert_eq!(ns.present_count(), 1);
    }
}

#[tokio::test]
async fn log_overflow_triggers_full_persist() {
    let mut c = cfg();
    c.delta_log_capacity = 2;
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(c.clone(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    assert!(persist_all(&state, 200).await.is_empty());
    // Publish 3 more keys: seq 4, log capacity 2 drops delta seq 2 (the
    // first delta after the persisted base seq 1).
    state.publish("ns1", "i", &[meta("k2")], 210);
    state.publish("ns1", "i", &[meta("k3")], 220);
    state.publish("ns1", "i", &[meta("k4")], 230);
    let w = store.write_count();
    let errs = persist_incremental_all(&state, 300).await;
    assert!(errs.is_empty(), "{errs:?}");
    // Full fallback writes snapshot + state (no WAL existed).
    assert_eq!(store.write_count(), w + 2);
    assert!(store.get_sync("meta", &wal_key("kv", "ns1")).is_none());
    assert_eq!(state.persisted_state_seq("ns1"), Some(4));
    let store_dyn: Arc<dyn ObjectStore> = store.clone();
    let loaded = load_state(&store_dyn, "meta", "kv", "ns1").await.unwrap();
    assert_eq!(loaded.seq, 4);
    assert_eq!(loaded.present_count(), 4);
}

#[tokio::test]
async fn wal_keys_excluded_from_namespace_and_foreign_lists() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    assert!(persist_all(&state, 200).await.is_empty());
    // WAL-looking keys without state-latest must not be namespaces or
    // foreign partitions.
    store.put_sync(
        "meta",
        &wal_key("kv", "ns2"),
        b"x".to_vec(),
        Default::default(),
    );
    store.put_sync(
        "meta",
        &wal_key("other", "ns9"),
        b"x".to_vec(),
        Default::default(),
    );
    store.put_sync(
        "meta",
        &wal_segment_key("kv", "ns3", 7, 2, 3),
        b"x".to_vec(),
        Default::default(),
    );
    store.put_sync(
        "meta",
        &wal_segment_key("other", "ns8", 7, 2, 3),
        b"x".to_vec(),
        Default::default(),
    );
    let store_dyn: Arc<dyn ObjectStore> = store.clone();
    let list = list_persisted_namespaces(&store_dyn, "meta", "kv").await;
    assert_eq!(list, vec!["ns1".to_string()]);
    let foreign = foreign_partition_buckets(&store_dyn, "meta", "kv", 1000)
        .await
        .unwrap();
    assert!(foreign.is_empty(), "{foreign:?}");
}

#[tokio::test]
async fn incremental_failure_does_not_mark_wal_clean() {
    let store = Arc::new(FailOnceStore {
        inner: MemoryStore::new(),
        fail_next: std::sync::atomic::AtomicBool::new(false),
    });
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    assert!(persist_all(&state, 200).await.is_empty());
    state.publish("ns1", "i", &[meta("k2")], 300);
    store
        .fail_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let errs = persist_incremental_all(&state, 400).await;
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains("wal put status 500"), "{errs:?}");
    assert_eq!(state.persisted_wal_seq("ns1"), None);
    assert!(!state.wal_is_present("ns1"));
    // Retry succeeds and the WAL replays k2 on load.
    let errs = persist_incremental_all(&state, 450).await;
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(state.persisted_wal_seq("ns1"), Some(2));
    assert!(state.wal_is_present("ns1"));
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    let map = loader.namespaces.read().unwrap();
    let ns = map.get("ns1").unwrap();
    assert_eq!(ns.seq, 2);
    assert_eq!(ns.present_count(), 2);
    assert!(ns.objs.contains_key("k2"));
}

#[tokio::test]
async fn segment_fields_persist_and_survive_wal_replay() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    let seg1 = "seg/ns1/aa/bb/100-i0000000000000000-job-0.seg".to_string();
    let mut m1 = meta("k1");
    m1.seg = seg1.clone();
    m1.seg_off = 0;
    m1.mac = "m1".into();
    let mut m2 = meta("k2");
    m2.xxh3 = "cd".into();
    m2.seg = seg1.clone();
    m2.seg_off = 64;
    m2.mac = "m2".into();
    state.publish("ns1", "i", &[m1, m2], 100);
    let errs = persist_all(&state, 200).await;
    assert!(errs.is_empty(), "{errs:?}");
    let seg2 = "seg/ns1/aa/bb/200-i0000000000000000-job-1.seg".to_string();
    let mut m3 = meta("k3");
    m3.xxh3 = "ef".into();
    m3.seg = seg2.clone();
    m3.seg_off = 128;
    m3.mac = "m3".into();
    state.publish("ns1", "i", &[m3], 300);
    let errs = persist_incremental_all(&state, 400).await;
    assert!(errs.is_empty(), "{errs:?}");
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    {
        let map = loader.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.objs["k1"].seg, seg1);
        assert_eq!(ns.objs["k1"].mac, "m1");
        assert_eq!(ns.objs["k2"].seg_off, 64);
        assert_eq!(ns.objs["k2"].mac, "m2");
        assert_eq!(ns.objs["k3"].seg, seg2);
        assert_eq!(ns.objs["k3"].seg_off, 128);
        assert_eq!(ns.seg_ref_count(&seg1), 2);
        assert_eq!(ns.seg_ref_count(&seg2), 1);
    }
}

#[tokio::test]
async fn temp_durability_persists_and_survives_wal_replay() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    let mut t1 = meta("k1");
    t1.durability = "temp".into();
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[t1], 100);
    let errs = persist_all(&state, 200).await;
    assert!(errs.is_empty(), "{errs:?}");
    // WAL add carries the durability string and replays Temp after restart.
    let mut t2 = meta("k2");
    t2.xxh3 = "cd".into();
    t2.durability = "temp".into();
    state.publish("ns1", "i", &[t2], 300);
    let errs = persist_incremental_all(&state, 400).await;
    assert!(errs.is_empty(), "{errs:?}");
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    {
        let map = loader.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.objs["k1"].durability, Durability::Temp);
        assert_eq!(ns.objs["k2"].durability, Durability::Temp);
        assert!(ns.temp_index.contains(&(100, "k1".to_string())));
        assert!(ns.temp_index.iter().any(|(_, k)| k == "k2"));
    }
}

#[tokio::test]
async fn append_only_segments_complete_replay_and_metrics() {
    use std::sync::atomic::Ordering;
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    assert!(persist_all(&state, 150).await.is_empty());
    let snap_bytes = state
        .metrics
        .snapshot_bytes_written_total
        .load(Ordering::Relaxed);
    let state_bytes = state
        .metrics
        .state_bytes_written_total
        .load(Ordering::Relaxed);
    assert!(snap_bytes > 0 && state_bytes > 0);
    assert_eq!(
        state
            .metrics
            .wal_bytes_written_total
            .load(Ordering::Relaxed),
        0
    );
    let state_id = state
        .namespaces
        .read()
        .unwrap()
        .get("ns1")
        .unwrap()
        .state_id;

    // Cycle A: seq 2 only.
    state.publish("ns1", "i", &[meta("k2")], 200);
    let w = store.write_count();
    assert!(persist_incremental_all(&state, 250).await.is_empty());
    assert_eq!(store.write_count(), w + 1);
    let key_a = wal_segment_key("kv", "ns1", state_id, 2, 2);
    let body_a = store.get_sync("meta", &key_a).unwrap().body;
    let wa = decode_wal_bytes(&body_a, "ns1").unwrap();
    assert_eq!((wa.base_seq, wa.base_state_id), (1, state_id));
    assert_eq!(wa.deltas.iter().map(|d| d.seq).collect::<Vec<_>>(), vec![2]);
    let mut total_wal_bytes = body_a.len() as u64;
    assert_eq!(
        state
            .metrics
            .wal_bytes_written_total
            .load(Ordering::Relaxed),
        total_wal_bytes
    );
    assert_eq!(
        state
            .metrics
            .snapshot_bytes_written_total
            .load(Ordering::Relaxed),
        snap_bytes,
        "incremental WAL does not rewrite snapshot"
    );
    assert_eq!(
        state
            .metrics
            .state_bytes_written_total
            .load(Ordering::Relaxed),
        state_bytes,
        "incremental WAL does not rewrite state"
    );

    // Cycle B: seq 3 (publish k3) and seq 4 (tombstone k1).
    state.publish("ns1", "i", &[meta("k3")], 300);
    assert!(state
        .namespaces
        .write()
        .unwrap()
        .get_mut("ns1")
        .unwrap()
        .tombstone("k1", 310));
    let w = store.write_count();
    assert!(persist_incremental_all(&state, 350).await.is_empty());
    assert_eq!(store.write_count(), w + 1);
    let key_b = wal_segment_key("kv", "ns1", state_id, 3, 4);
    let body_b = store.get_sync("meta", &key_b).unwrap().body;
    let wb = decode_wal_bytes(&body_b, "ns1").unwrap();
    assert_eq!(wb.base_seq, 2);
    assert_eq!(
        wb.deltas.iter().map(|d| d.seq).collect::<Vec<_>>(),
        vec![3, 4],
        "segment B carries only its own deltas, not cumulative history"
    );
    assert_eq!(
        store.get_sync("meta", &key_a).unwrap().body,
        body_a,
        "older segment is not rewritten"
    );
    total_wal_bytes += body_b.len() as u64;
    assert_eq!(
        state
            .metrics
            .wal_bytes_written_total
            .load(Ordering::Relaxed),
        total_wal_bytes
    );

    // Cycle C: no new delta -> no WAL PUT.
    let w_skip = store.write_count();
    assert!(persist_incremental_all(&state, 400).await.is_empty());
    assert_eq!(store.write_count(), w_skip);
    assert_eq!(wal_segment_keys(&store, "kv", "ns1").len(), 2);

    // Cycle D: seq 5 only.
    state.publish("ns1", "i", &[meta("k4")], 450);
    assert!(persist_incremental_all(&state, 500).await.is_empty());
    let key_d = wal_segment_key("kv", "ns1", state_id, 5, 5);
    let body_d = store.get_sync("meta", &key_d).unwrap().body;
    let wd = decode_wal_bytes(&body_d, "ns1").unwrap();
    assert_eq!(wd.deltas.iter().map(|d| d.seq).collect::<Vec<_>>(), vec![5]);
    total_wal_bytes += body_d.len() as u64;
    assert_eq!(
        wal_segment_keys(&store, "kv", "ns1"),
        vec![key_a.clone(), key_b.clone(), key_d.clone()]
    );
    assert_eq!(
        state
            .metrics
            .wal_bytes_written_total
            .load(Ordering::Relaxed),
        total_wal_bytes,
        "total WAL bytes equal the three small segments, not cumulative rewrites"
    );
    assert_eq!(state.persisted_wal_seq("ns1"), Some(5));

    // Restart replays base state + all three segments in order.
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    {
        let map = loader.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 5);
        assert_eq!(ns.present_count(), 3);
        assert!(ns.present_keys.contains("k2"));
        assert!(ns.present_keys.contains("k3"));
        assert!(ns.present_keys.contains("k4"));
        assert!(!ns.present_keys.contains("k1"));
        assert!(matches!(
            ns.objs.get("k1").unwrap().state,
            ObjState::Tomb { .. }
        ));
        assert!(ns.leaf_index.iter().any(|(_, _, k)| k == "k4"));
        assert_eq!(ns.log.len(), 5, "base log + 4 replayed deltas");
        assert!(ns.snapshot.is_none());
    }
    assert_eq!(loader.persisted_state_seq("ns1"), Some(1));
    assert_eq!(loader.persisted_wal_seq("ns1"), Some(5));
    assert!(loader.wal_is_present("ns1"));

    // load_state supports multiple segments too.
    let store_dyn: Arc<dyn ObjectStore> = store.clone();
    let via_helper = load_state(&store_dyn, "meta", "kv", "ns1").await.unwrap();
    assert_eq!(via_helper.seq, 5);
    assert_eq!(via_helper.present_count(), 3);
    assert!(via_helper.objs.contains_key("k4"));
    assert!(matches!(
        via_helper.objs.get("k1").unwrap().state,
        ObjState::Tomb { .. }
    ));

    // Full persist cleans all segments; reload replays nothing.
    let w_full = store.write_count();
    assert!(persist_all(&loader, 600).await.is_empty());
    assert_eq!(store.write_count(), w_full + 2, "snapshot + state only");
    assert!(wal_segment_keys(&store, "kv", "ns1").is_empty());
    let loader2 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader2).await.unwrap(), 1);
    {
        let map = loader2.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 5);
        assert_eq!(ns.present_count(), 3);
    }
    assert_eq!(loader2.persisted_state_seq("ns1"), Some(5));
    assert_eq!(loader2.persisted_wal_seq("ns1"), None);
}

#[tokio::test]
async fn legacy_wal_latest_replayed_only_without_segments() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    assert!(persist_all(&state, 150).await.is_empty());
    let state_id = state
        .namespaces
        .read()
        .unwrap()
        .get("ns1")
        .unwrap()
        .state_id;

    // Legacy single WAL object with no wal/ segments replays as before.
    let legacy = PersistedWal {
        base_seq: 1,
        base_state_id: state_id,
        deltas: vec![delta(2, "k2")],
    };
    store.put_sync(
        "meta",
        &wal_key("kv", "ns1"),
        encode_zstd_json(&legacy).unwrap(),
        Default::default(),
    );
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    {
        let map = loader.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 2);
        assert_eq!(ns.present_count(), 2);
        assert!(ns.objs.contains_key("k2"));
    }
    assert_eq!(loader.persisted_wal_seq("ns1"), Some(2));

    // With wal/ segments present the legacy key is ignored.
    let ghost_legacy = PersistedWal {
        base_seq: 1,
        base_state_id: state_id,
        deltas: vec![delta(2, "ghost")],
    };
    store.put_sync(
        "meta",
        &wal_key("kv", "ns1"),
        encode_zstd_json(&ghost_legacy).unwrap(),
        Default::default(),
    );
    put_segment(
        &store,
        "kv",
        "ns1",
        state_id,
        1,
        state_id,
        vec![delta(2, "k3")],
    );
    let loader2 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader2).await.unwrap(), 1);
    {
        let map = loader2.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 2);
        assert!(ns.objs.contains_key("k3"));
        assert!(!ns.objs.contains_key("ghost"));
    }
}

#[tokio::test]
async fn segment_corruption_gap_mismatch_stale_and_overlap() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    assert!(persist_all(&state, 150).await.is_empty());
    let state_id = state
        .namespaces
        .read()
        .unwrap()
        .get("ns1")
        .unwrap()
        .state_id;

    // 1) [2-2] valid, [3-3] corrupt, [4-4] valid: apply prefix and stop.
    put_segment(
        &store,
        "kv",
        "ns1",
        state_id,
        1,
        state_id,
        vec![delta(2, "k2")],
    );
    let seg3 = wal_segment_key("kv", "ns1", state_id, 3, 3);
    store.put_sync("meta", &seg3, b"not-zstd".to_vec(), Default::default());
    put_segment(
        &store,
        "kv",
        "ns1",
        state_id,
        3,
        state_id,
        vec![delta(4, "k4")],
    );
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    {
        let map = loader.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 2, "valid prefix kept, corrupt segment stops replay");
        assert_eq!(ns.present_count(), 2);
        assert!(ns.objs.contains_key("k2"));
        assert!(!ns.objs.contains_key("k4"));
    }
    assert_eq!(loader.persisted_state_seq("ns1"), Some(1));
    assert_eq!(loader.persisted_wal_seq("ns1"), Some(2));

    // 2) Gap: [4-4] alone after [2-2] stops at the gap.
    store.delete_sync("meta", &[seg3]);
    let loader2 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader2).await.unwrap(), 1);
    {
        let map = loader2.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 2);
        assert!(ns.objs.contains_key("k2"));
        assert!(!ns.objs.contains_key("k4"));
    }

    // 3) base_state_id mismatch is ignored (no replay).
    store.delete_sync(
        "meta",
        &[
            wal_segment_key("kv", "ns1", state_id, 2, 2),
            wal_segment_key("kv", "ns1", state_id, 4, 4),
        ],
    );
    put_segment(
        &store,
        "kv",
        "ns1",
        state_id,
        1,
        state_id ^ 0xFF,
        vec![delta(2, "ghost")],
    );
    let loader3 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader3).await.unwrap(), 1);
    {
        let map = loader3.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 1);
        assert!(!ns.objs.contains_key("ghost"));
        assert_eq!(ns.present_count(), 1);
    }

    // 4) Stale segment (last_seq <= state.seq) skipped without error.
    store.delete_sync("meta", &[wal_segment_key("kv", "ns1", state_id, 2, 2)]);
    store.put_sync(
        "meta",
        &wal_segment_key("kv", "ns1", state_id, 1, 1),
        b"junk-stale".to_vec(),
        Default::default(),
    );
    let loader4 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader4).await.unwrap(), 1);
    assert_eq!(
        loader4.namespaces.read().unwrap().get("ns1").unwrap().seq,
        1
    );

    // 5) Key range disagrees with payload: stop before applying.
    store.delete_sync("meta", &[wal_segment_key("kv", "ns1", state_id, 1, 1)]);
    let mismatch_key = wal_segment_key("kv", "ns1", state_id, 2, 3);
    let mismatch_wal = PersistedWal {
        base_seq: 1,
        base_state_id: state_id,
        deltas: vec![delta(2, "k2")],
    };
    store.put_sync(
        "meta",
        &mismatch_key,
        encode_zstd_json(&mismatch_wal).unwrap(),
        Default::default(),
    );
    let loader5 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader5).await.unwrap(), 1);
    {
        let map = loader5.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 1);
        assert!(!ns.objs.contains_key("k2"));
    }

    // 6) Overlapping retry segments [2-2] then [2-3] replay suffix.
    store.delete_sync("meta", &[mismatch_key]);
    put_segment(
        &store,
        "kv",
        "ns1",
        state_id,
        1,
        state_id,
        vec![delta(2, "k2")],
    );
    put_segment(
        &store,
        "kv",
        "ns1",
        state_id,
        1,
        state_id,
        vec![delta(2, "k2"), delta(3, "k3")],
    );
    let loader6 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader6).await.unwrap(), 1);
    {
        let map = loader6.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 3);
        assert_eq!(ns.present_count(), 3);
        assert!(ns.objs.contains_key("k2"));
        assert!(ns.objs.contains_key("k3"));
    }
    assert_eq!(loader6.persisted_wal_seq("ns1"), Some(3));
}

struct WalListFailStore {
    inner: Arc<MemoryStore>,
    fail_get: bool,
    fail_list: bool,
}

#[async_trait::async_trait]
impl ObjectStore for WalListFailStore {
    async fn get(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
        if self.fail_get && key.contains("/wal/") {
            return Err(kvs3_common::s3::StoreError::Http(
                "wal get unavailable".into(),
            ));
        }
        self.inner.get(bucket, key).await
    }
    async fn put(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &std::collections::BTreeMap<String, String>,
    ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
        self.inner.put(bucket, key, body, meta).await
    }
    async fn head(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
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
        if self.fail_list && prefix.map(|p| p.contains("/wal/")).unwrap_or(false) {
            return Err(kvs3_common::s3::StoreError::Http(
                "wal list unavailable".into(),
            ));
        }
        self.inner.list(bucket, prefix, max_keys, token).await
    }
}

#[tokio::test]
async fn wal_list_failure_uses_base_state() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    assert!(persist_all(&state, 150).await.is_empty());
    state.publish("ns1", "i", &[meta("k2")], 200);
    assert!(persist_incremental_all(&state, 250).await.is_empty());

    let wrapped: Arc<dyn ObjectStore> = Arc::new(WalListFailStore {
        inner: store.clone(),
        fail_get: false,
        fail_list: true,
    });
    let loader = Arc::new(KvcatState::new(cfg(), Some(wrapped.clone())));
    let err = load_all_persisted_checked(&loader).await.unwrap_err();
    assert!(
        err.contains("WAL list"),
        "transient WAL LIST error must surface: {err}"
    );
    let checked = load_state_checked(&wrapped, "meta", "kv", "ns1")
        .await
        .unwrap_err();
    assert!(checked.contains("WAL list"), "{checked}");
    // The legacy unchecked helper preserves its Option API but does not
    // silently fabricate a base-state-only success.
    assert!(load_state(&wrapped, "meta", "kv", "ns1").await.is_none());
    let _ = &loader;
}

#[tokio::test]
async fn failed_wal_retry_after_growth_writes_covering_segment() {
    let store = Arc::new(FailOnceStore {
        inner: MemoryStore::new(),
        fail_next: std::sync::atomic::AtomicBool::new(false),
    });
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    assert!(persist_all(&state, 150).await.is_empty());
    state.publish("ns1", "i", &[meta("k2")], 200);
    store
        .fail_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let errs = persist_incremental_all(&state, 250).await;
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(state.persisted_wal_seq("ns1"), None);
    // Another delta arrives before the retry: the retry starts from the
    // same un-persisted wal_seq and writes one covering segment [2-3].
    state.publish("ns1", "i", &[meta("k3")], 300);
    assert!(persist_incremental_all(&state, 350).await.is_empty());
    let state_id = state
        .namespaces
        .read()
        .unwrap()
        .get("ns1")
        .unwrap()
        .state_id;
    let key = wal_segment_key("kv", "ns1", state_id, 2, 3);
    let obj = store.inner.get_sync("meta", &key).unwrap();
    let wal = decode_wal_bytes(&obj.body, "ns1").unwrap();
    assert_eq!(wal.base_seq, 1);
    assert_eq!(
        wal.deltas.iter().map(|d| d.seq).collect::<Vec<_>>(),
        vec![2, 3]
    );
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    let map = loader.namespaces.read().unwrap();
    let ns = map.get("ns1").unwrap();
    assert_eq!(ns.seq, 3);
    assert_eq!(ns.present_count(), 3);
}

struct DeleteFailStore {
    inner: Arc<MemoryStore>,
}

#[async_trait::async_trait]
impl ObjectStore for DeleteFailStore {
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
        meta: &std::collections::BTreeMap<String, String>,
    ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
        self.inner.put(bucket, key, body, meta).await
    }
    async fn head(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
        self.inner.head(bucket, key).await
    }
    async fn delete_objects(
        &self,
        _bucket: &str,
        _keys: &[String],
    ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
        Err(kvs3_common::s3::StoreError::Http("delete down".into()))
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
async fn full_persist_cleans_legacy_and_segments_even_if_delete_fails() {
    // Success path deletes both wal/ segments and legacy wal-latest.zst.
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    assert!(persist_all(&state, 150).await.is_empty());
    state.publish("ns1", "i", &[meta("k2")], 200);
    assert!(persist_incremental_all(&state, 250).await.is_empty());
    let state_id = state
        .namespaces
        .read()
        .unwrap()
        .get("ns1")
        .unwrap()
        .state_id;
    let seg = wal_segment_key("kv", "ns1", state_id, 2, 2);
    store.put_sync(
        "meta",
        &wal_key("kv", "ns1"),
        b"legacy-leftover".to_vec(),
        Default::default(),
    );
    let w = store.write_count();
    assert!(persist_all(&state, 300).await.is_empty());
    assert_eq!(store.write_count(), w + 2, "snapshot + state only");
    assert!(store.get_sync("meta", &seg).is_none());
    assert!(store.get_sync("meta", &wal_key("kv", "ns1")).is_none());
    assert!(wal_segment_keys(&store, "kv", "ns1").is_empty());

    // Delete failure is best-effort: full persist still succeeds and marks
    // state clean; stale surviving segments are ignored on reload.
    let inner = Arc::new(MemoryStore::new());
    let fail_store = Arc::new(DeleteFailStore {
        inner: inner.clone(),
    });
    let state2 = Arc::new(KvcatState::new(cfg(), Some(fail_store.clone())));
    state2.ensure_ns("ns1");
    state2.claim("ns1", "i", 60, &["k1".into()], 0);
    state2.publish("ns1", "i", &[meta("k1")], 100);
    assert!(persist_all(&state2, 150).await.is_empty());
    state2.publish("ns1", "i", &[meta("k2")], 200);
    assert!(persist_incremental_all(&state2, 250).await.is_empty());
    let errs = persist_all(&state2, 300).await;
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(state2.persisted_state_seq("ns1"), Some(2));
    assert_eq!(state2.persisted_wal_seq("ns1"), None);
    let state_id2 = state2
        .namespaces
        .read()
        .unwrap()
        .get("ns1")
        .unwrap()
        .state_id;
    let seg2 = wal_segment_key("kv", "ns1", state_id2, 2, 2);
    assert!(
        inner.get_sync("meta", &seg2).is_some(),
        "delete failed so segment remains on disk"
    );
    let loader = Arc::new(KvcatState::new(cfg(), Some(inner.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    {
        let map = loader.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 2);
        assert_eq!(ns.present_count(), 2);
        assert!(ns.objs.contains_key("k2"));
    }
}

#[tokio::test]
async fn slim_state_writes_empty_fields_and_bounded_log() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store)));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    {
        let mut map = state.namespaces.write().unwrap();
        let st = map.get_mut("ns1").unwrap();
        for i in 0..8100 {
            st.append_delta(vec![], vec![format!("x{i}")]);
        }
    }
    let map = state.namespaces.read().unwrap();
    let st = map.get("ns1").unwrap();
    let view = PersistedNsState::from_ns(st);
    assert!(view.claims.is_empty());
    assert!(view.frontier.is_empty());
    assert!(view.child_count.is_empty());
    assert!(view.snapshot.is_none());
    let changes: usize = view
        .log
        .iter()
        .map(|d| d.adds.len() + d.removes.len())
        .sum();
    assert!(changes <= 8000, "changes={changes}");
    assert!(!view.objs.is_empty());
    // Fields are still present and serializable for HEAD readers.
    let j = serde_json::to_value(&view).unwrap();
    assert_eq!(j["claims"], serde_json::json!({}));
    assert_eq!(j["frontier"], serde_json::json!({}));
    assert_eq!(j["child_count"], serde_json::json!({}));
    assert!(j["snapshot"].is_null());
}

#[tokio::test]
async fn bytes_metrics_count_only_successful_puts() {
    use std::sync::atomic::Ordering;
    let store = Arc::new(FailOnceStore {
        inner: MemoryStore::new(),
        fail_next: std::sync::atomic::AtomicBool::new(false),
    });
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);

    // Failed state PUT does not count.
    store
        .fail_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(persist_state(&state, "ns1").await.is_err());
    assert_eq!(
        state
            .metrics
            .state_bytes_written_total
            .load(Ordering::Relaxed),
        0
    );
    persist_state(&state, "ns1").await.unwrap();
    let state_bytes = state
        .metrics
        .state_bytes_written_total
        .load(Ordering::Relaxed);
    let state_body_len = store
        .inner
        .get_sync("meta", &state_key("kv", "ns1"))
        .unwrap()
        .body
        .len();
    assert_eq!(state_bytes, state_body_len as u64);

    // Failed snapshot PUT does not count.
    store
        .fail_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(persist_snapshot(&state, "ns1", 110).await.is_err());
    assert_eq!(
        state
            .metrics
            .snapshot_bytes_written_total
            .load(Ordering::Relaxed),
        0
    );
    persist_snapshot(&state, "ns1", 120).await.unwrap();
    let snap_bytes = state
        .metrics
        .snapshot_bytes_written_total
        .load(Ordering::Relaxed);
    let snap_body_len = store
        .inner
        .get_sync("meta", &snap_key("kv", "ns1"))
        .unwrap()
        .body
        .len();
    assert_eq!(snap_bytes, snap_body_len as u64);

    // Failed WAL PUT does not count; successful PUT counts body bytes.
    state.publish("ns1", "i", &[meta("k2")], 200);
    store
        .fail_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(persist_incremental_all(&state, 250).await.len(), 1);
    assert_eq!(
        state
            .metrics
            .wal_bytes_written_total
            .load(Ordering::Relaxed),
        0
    );
    assert!(persist_incremental_all(&state, 260).await.is_empty());
    let state_id = state
        .namespaces
        .read()
        .unwrap()
        .get("ns1")
        .unwrap()
        .state_id;
    let seg_body_len = store
        .inner
        .get_sync("meta", &wal_segment_key("kv", "ns1", state_id, 2, 2))
        .unwrap()
        .body
        .len();
    assert_eq!(
        state
            .metrics
            .wal_bytes_written_total
            .load(Ordering::Relaxed),
        seg_body_len as u64
    );
    // State/snapshot counters did not move during incremental writes.
    assert_eq!(
        state
            .metrics
            .state_bytes_written_total
            .load(Ordering::Relaxed),
        state_bytes
    );
    assert_eq!(
        state
            .metrics
            .snapshot_bytes_written_total
            .load(Ordering::Relaxed),
        snap_bytes
    );
}

#[tokio::test]
async fn c110_mixed_buckets_discovery_and_unowned_legacy_skip() {
    let store = Arc::new(MemoryStore::new());
    let h = vec![7u8; 32];
    let kid = kvs3_common::key::key_id(&h, 0).unwrap();
    let write_legacy = |ns: &str, kid: &str| {
        let state = KvcatState::new(cfg(), Some(store.clone()));
        state.ensure_ns(ns);
        state.publish(ns, "i", &[meta(kid)], 100);
        let st = state.namespaces.read().unwrap().get(ns).unwrap().clone();
        let raw = serde_json::to_vec(&st).unwrap();
        let compressed = zstd::stream::encode_all(raw.as_slice(), 3).unwrap();
        store.put_sync(
            "meta",
            &legacy_state_key(ns),
            compressed,
            Default::default(),
        );
    };
    // New-layout namespace.
    store.put_sync(
        "meta",
        &state_key("kv", "new"),
        b"state-bytes".to_vec(),
        Default::default(),
    );
    // Legacy namespace with an owned object in this bucket: imported.
    let owned = "owned";
    write_legacy(owned, &kid);
    let obj = kvs3_common::key::object_key(owned, &h, 0).unwrap();
    store.put_sync("kv", &obj, b"data".to_vec(), Default::default());
    // Legacy namespace whose objects belong to another bucket: skipped.
    write_legacy("unowned", &kid);
    let store_dyn: Arc<dyn ObjectStore> = store.clone();
    let list = list_persisted_namespaces(&store_dyn, "meta", "kv").await;
    assert!(list.contains(&"new".to_string()), "{list:?}");
    assert!(list.contains(&owned.to_string()), "{list:?}");
    assert!(!list.contains(&"unowned".to_string()), "{list:?}");
}

#[tokio::test]
async fn c116_takeover_waits_for_persist_lock() {
    let store = Arc::new(MemoryStore::new());
    let state0 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state0.ensure_ns("ns");
    let kid = kvs3_common::key::key_id(&[8u8; 32], 0).unwrap();
    state0.publish("ns", "i", &[meta(&kid)], 100);
    assert!(persist_all(&state0, 200).await.is_empty());
    let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
    let before = store.write_count();
    let guard = loader.persist_lock.lock().await;
    let st2 = loader.clone();
    let handle =
        tokio::spawn(async move { crate::snapshot::takeover_reauthoritative(&st2, 1_000).await });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        store.write_count(),
        before,
        "takeover must not write state while another persistence holds the lock"
    );
    drop(guard);
    let errors = handle.await.unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(store.write_count() > before);
}

#[tokio::test]
async fn wal_get_failure_is_propagated() {
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
    state.ensure_ns("ns1");
    state.claim("ns1", "i", 60, &["k1".into()], 0);
    state.publish("ns1", "i", &[meta("k1")], 100);
    assert!(persist_all(&state, 150).await.is_empty());
    state.publish("ns1", "i", &[meta("k2")], 200);
    assert!(persist_incremental_all(&state, 250).await.is_empty());
    let wrapped: Arc<dyn ObjectStore> = Arc::new(WalListFailStore {
        inner: store.clone(),
        fail_get: true,
        fail_list: false,
    });
    let loader = Arc::new(KvcatState::new(cfg(), Some(wrapped.clone())));
    let err = load_all_persisted_checked(&loader).await.unwrap_err();
    assert!(
        err.contains("WAL get"),
        "WAL GET failure must surface: {err}"
    );
    let err = load_state_checked(&wrapped, "meta", "kv", "ns1")
        .await
        .unwrap_err();
    assert!(err.contains("WAL get"), "{err}");
}
