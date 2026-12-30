use super::*;
use std::sync::Arc;

use kvs3_common::key::object_key;
use kvs3_common::s3::memory::MemoryStore;
use kvs3_common::s3::ObjectStore;

use crate::config::Config;

fn cfg() -> Config {
    let mut c = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    c.parsed_features.segment_v1_unsafe = true;
    c
}

fn object_key_for(ns: &str, n: u8) -> (String, String) {
    let hash: Vec<u8> = (0..32).map(|i| n.wrapping_add(i)).collect();
    let obj = object_key(ns, &hash, 0).unwrap();
    let k = format!("{}-g0", hex::encode(&hash));
    (obj, k)
}

fn valid_meta(ns: &str, k: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert("kv-fmt".into(), "1".into());
    m.insert("kv-ns".into(), ns.into());
    m.insert("kv-key".into(), k.into());
    m.insert("kv-len".into(), "4".into());
    m.insert("kv-xxh3".into(), "abcd".into());
    m.insert("kv-pos".into(), "128".into());
    m.insert("kv-parent".into(), "-".into());
    m.insert("kv-class".into(), "auto".into());
    m
}

#[tokio::test]
async fn adopt_valid_and_isolate_invalid() {
    let store = Arc::new(MemoryStore::new());
    let state = KvcatState::new(cfg(), Some(store.clone()));
    let (ok_obj, ok_k) = object_key_for("ns", 1);
    store.put_sync("kv", &ok_obj, b"data".to_vec(), valid_meta("ns", &ok_k));
    // Invalid: wrong ns metadata.
    let (bad_obj, bad_k) = object_key_for("ns", 2);
    store.put_sync(
        "kv",
        &bad_obj,
        b"data".to_vec(),
        valid_meta("other", &bad_k),
    );
    // Invalid: missing metadata.
    let (bad2_obj, bad2_k) = object_key_for("ns", 3);
    store.put_sync("kv", &bad2_obj, b"data".to_vec(), BTreeMap::new());
    let r = reconcile_ns(&state, "ns", 1000).await.unwrap();
    assert_eq!(r.scanned, 3);
    assert_eq!(r.adopted, 1);
    assert_eq!(r.isolated, 2);
    assert_eq!(r.deleted, 0);
    {
        let map = state.namespaces.read().unwrap();
        let ns = map.get("ns").unwrap();
        assert!(ns.objs.contains_key(&ok_k));
        // CP-12/CP-13: invalid objects become Tomb(Orphan), not blind deletes.
        assert!(matches!(ns.objs[&bad_k].state, ObjState::Tomb { .. }));
        assert!(matches!(ns.objs[&bad2_k].state, ObjState::Tomb { .. }));
        assert_eq!(ns.objs[&ok_k].len, 4);
    }
    assert_eq!(state.metrics.objects.load(Ordering::Relaxed), 1);
    assert_eq!(
        state.metrics.delete_objects_total.load(Ordering::Relaxed),
        0
    );
    // Orphan objects remain in the store until CP-12 delete state machine.
    assert!(store.get_sync("kv", &bad_obj).is_some());
    assert!(store.get_sync("kv", &bad2_obj).is_some());
    assert!(store.get_sync("kv", &ok_obj).is_some());
    // Second reconcile skips already present object.
    let r2 = reconcile_ns(&state, "ns", 2000).await.unwrap();
    assert_eq!(r2.scanned, 3);
    assert_eq!(r2.adopted, 0);
    assert_eq!(state.metrics.reconcile_seconds.count(), 2);
}

#[tokio::test]
async fn claim_blocks_adoption_and_errors() {
    let store = Arc::new(MemoryStore::new());
    let state = KvcatState::new(cfg(), Some(store.clone()));
    let (obj, k) = object_key_for("ns", 9);
    store.put_sync("kv", &obj, b"data".to_vec(), valid_meta("ns", &k));
    state.claim("ns", "owner", 60, &[k], 1000);
    let r = reconcile_ns(&state, "ns", 2000).await.unwrap();
    assert_eq!(r.adopted, 0);
    // After claim expiry it is adopted.
    state
        .namespaces
        .write()
        .unwrap()
        .get_mut("ns")
        .unwrap()
        .claims
        .clear();
    let r = reconcile_ns(&state, "ns", 2000).await.unwrap();
    assert_eq!(r.adopted, 1);
    // No store -> error.
    let state2 = KvcatState::new(cfg(), None);
    assert!(reconcile_ns(&state2, "ns", 0).await.is_err());
    // Error from list -> error.
    struct ListFail;
    #[async_trait::async_trait]
    impl ObjectStore for ListFail {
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
            _: &BTreeMap<String, String>,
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
            Err(kvs3_common::s3::StoreError::Http("x".into()))
        }
    }
    let state3 = KvcatState::new(cfg(), Some(Arc::new(ListFail)));
    assert!(reconcile_ns(&state3, "ns", 0).await.is_err());
    // reconcile_all runs for known ns.
    let store2 = Arc::new(MemoryStore::new());
    let state4 = KvcatState::new(cfg(), Some(store2));
    state4.ensure_ns("a");
    let all = reconcile_all(&state4, 10, true).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].0, "a");
    // valid_meta_map helper
    let m = valid_meta_map("ns", "k");
    assert_eq!(m.get("kv-ns").unwrap(), "ns");
}
