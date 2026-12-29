use super::*;
use kvs3_common::key::{key_id, object_key};
use kvs3_common::s3::memory::MemoryStore;
use std::sync::Arc;

use crate::config::Config;
use crate::state::Durability;

fn cfg() -> Config {
    let mut c = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        temp_bucket: Some("kv-temp".into()),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    c.parsed_features.segment_v1_unsafe = true;
    c
}

fn valid_meta(ns: &str, k: &str, durab: Option<&str>) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert("kv-fmt".into(), "1".into());
    m.insert("kv-ns".into(), ns.into());
    m.insert("kv-key".into(), k.into());
    m.insert("kv-len".into(), "4".into());
    m.insert("kv-xxh3".into(), "abcd".into());
    m.insert("kv-pos".into(), "128".into());
    m.insert("kv-parent".into(), "-".into());
    m.insert("kv-class".into(), "auto".into());
    if let Some(d) = durab {
        m.insert("kv-durability".into(), d.into());
    }
    m
}

#[tokio::test]
async fn reconcile_lists_main_and_temp_buckets_and_adopts_temp_objects() {
    let store = Arc::new(MemoryStore::new());
    let state = KvcatState::new(cfg(), Some(store.clone()));
    let h1 = vec![31u8; 32];
    let h2 = vec![32u8; 32];
    let h3 = vec![33u8; 32];
    let k1 = key_id(&h1, 0).unwrap();
    let k2 = key_id(&h2, 0).unwrap();
    let k3 = key_id(&h3, 0).unwrap();
    let o1 = object_key("ns", &h1, 0).unwrap();
    let o2 = object_key("ns", &h2, 0).unwrap();
    let o3 = object_key("ns", &h3, 0).unwrap();
    store.put_sync(
        "kv",
        &o1,
        b"data".to_vec(),
        valid_meta("ns", &k1, Some("durable")),
    );
    store.put_sync(
        "kv-temp",
        &o2,
        b"data".to_vec(),
        valid_meta("ns", &k2, Some("temp")),
    );
    // Invalid metadata in temp bucket: must not be deleted (main only).
    store.put_sync(
        "kv-temp",
        &o3,
        b"data".to_vec(),
        valid_meta("other", &k3, Some("temp")),
    );
    let r = reconcile_ns(&state, "ns", 1000).await.unwrap();
    assert_eq!(r.scanned, 3);
    assert_eq!(r.adopted, 2);
    assert_eq!(r.isolated, 1);
    assert_eq!(r.deleted, 0);
    assert!(store.get_sync("kv-temp", &o3).is_some());
    {
        let map = state.namespaces.read().unwrap();
        let ns = map.get("ns").unwrap();
        assert_eq!(ns.objs[&k1].durability, Durability::Durable);
        assert_eq!(ns.objs[&k2].durability, Durability::Temp);
        assert!(!ns.objs.contains_key(&k3));
        assert!(ns.temp_index.contains(&(1000, k2.clone())));
    }
    let r2 = reconcile_ns(&state, "ns", 2000).await.unwrap();
    assert_eq!(r2.scanned, 3);
    assert_eq!(r2.adopted, 0);
    assert_eq!(r2.deleted, 0);
}

#[tokio::test]
async fn discover_namespaces_includes_temp_bucket() {
    let store = Arc::new(MemoryStore::new());
    let state = KvcatState::new(cfg(), Some(store.clone()));
    let h = vec![41u8; 32];
    let k = key_id(&h, 0).unwrap();
    let obj = object_key("temp-only-ns", &h, 0).unwrap();
    store.put_sync(
        "kv-temp",
        &obj,
        b"data".to_vec(),
        valid_meta("temp-only-ns", &k, Some("temp")),
    );
    assert_eq!(discover_namespaces(&state).await, vec!["temp-only-ns"]);
}

#[tokio::test]
async fn segment_sweep_deletes_only_old_unreferenced_and_discovery_finds_seg_namespaces() {
    let store = Arc::new(MemoryStore::new());
    let state = KvcatState::new(cfg(), Some(store.clone()));
    let now = 100_000_000u64;
    let h = vec![7u8; 32];
    let old = kvs3_common::key::segment_object_key(
        "ns",
        &h,
        now - 3_600_001,
        "0000000000000001",
        "job",
        0,
    )
    .unwrap();
    let recent =
        kvs3_common::key::segment_object_key("ns", &h, now - 1000, "0000000000000001", "job", 1)
            .unwrap();
    let referenced = kvs3_common::key::segment_object_key(
        "ns",
        &h,
        now - 7_200_000,
        "0000000000000001",
        "job",
        2,
    )
    .unwrap();
    let temp_old = kvs3_common::key::segment_object_key(
        "ns",
        &h,
        now - 3_600_001,
        "0000000000000001",
        "job",
        3,
    )
    .unwrap();
    let unknown = "seg/ns/aa/bb/not-a-timestamp-job-4.seg";
    for k in [&old, &recent, &referenced] {
        store.put_sync("kv", k, b"x".to_vec(), BTreeMap::new());
    }
    store.put_sync("kv-temp", &temp_old, b"x".to_vec(), BTreeMap::new());
    store.put_sync("kv", unknown, b"x".to_vec(), BTreeMap::new());
    let meta = ObjMeta {
        key: key_id(&h, 0).unwrap(),
        len: 4,
        pos: 1,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: "aa".into(),
        durability: String::new(),
        seg: referenced.clone(),
        seg_off: 0,
        mac: "mm".into(),
    };
    state.publish("ns", "i", &[meta], now);
    let r = reconcile_ns(&state, "ns", now).await.unwrap();
    assert_eq!(r.scanned, 0);
    assert_eq!(r.seg_scanned, 5);
    assert_eq!(r.seg_deleted, 2);
    assert!(store.get_sync("kv", &old).is_none());
    assert!(store.get_sync("kv-temp", &temp_old).is_none());
    assert!(store.get_sync("kv", &recent).is_some());
    assert!(store.get_sync("kv", &referenced).is_some());
    assert!(store.get_sync("kv", unknown).is_some());
    // Segment-only namespace is discoverable via the seg/ prefix.
    let store2 = Arc::new(MemoryStore::new());
    let state2 = KvcatState::new(cfg(), Some(store2.clone()));
    let seg_only =
        kvs3_common::key::segment_object_key("seg-only", &h, 1234, "0123456789abcdef", "job", 0)
            .unwrap();
    store2.put_sync("kv", &seg_only, b"x".to_vec(), BTreeMap::new());
    assert_eq!(discover_namespaces(&state2).await, vec!["seg-only"]);
}
