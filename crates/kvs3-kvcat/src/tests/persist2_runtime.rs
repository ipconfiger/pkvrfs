use crate::persist2::format::{ObjRec, STATE_PRESENT, STATE_TOMB};
use crate::persist2::io::NsIo;
use crate::persist2::runtime::{
    diff_shards, export_v1_json, key_string_to_id, recover_v2, V2Runtime,
};
use crate::persist2::wal::{WalRecord, REC_PUT, REC_TOMB};
use kvs3_common::s3::memory::MemoryStore;
use kvs3_common::s3::ObjectStore;
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

fn obj(key: u8, seq: u64) -> ObjRec {
    ObjRec {
        key: [key; 36],
        len: 128,
        pos: 0,
        xxh3: 0xabc,
        t_store_ms: 1000,
        state: STATE_PRESENT,
        class: 0,
        durability: 0,
        mod_seq: seq,
        ..Default::default()
    }
}

#[tokio::test]
async fn v2_wal_checkpoint_manifest_recover_and_export() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut rt = V2Runtime::open(store.clone(), "meta", "bkt", "ns", 7, 1000, 128)
        .await
        .unwrap();
    assert_eq!(rt.manifest.format, 2);
    assert_eq!(rt.manifest.writer_epoch, 7);
    assert_eq!(rt.next_wal, 1);
    let r1 = obj(0x11, 1);
    let rec = WalRecord {
        kind: REC_PUT,
        flags: 0,
        seq: 1,
        at_ms: 1000,
        payload: r1.encode().to_vec(),
    };
    let (wal_id, _) = rt
        .append_wal(std::slice::from_ref(&rec), 1000)
        .await
        .unwrap();
    assert_eq!(wal_id, 1);
    assert_eq!(rt.next_wal, 2);
    // Checkpoint shard 0x11 contains the record.
    let entry = rt
        .checkpoint_shard(0x11, std::slice::from_ref(&r1), 1, 1000)
        .await
        .unwrap();
    assert_eq!(entry.n, 1);
    assert_eq!(rt.manifest.shards[0x11].n, 1);
    // Tomb via WAL.
    let tomb = WalRecord {
        kind: REC_TOMB,
        flags: 0,
        seq: 2,
        at_ms: 2000,
        payload: crate::persist2::codec::payload_tomb(&[0x11; 36], 3, 4),
    };
    rt.append_wal(&[tomb], 2000).await.unwrap();
    // Recover independently.
    let loaded = recover_v2(store.clone(), "meta", "bkt", "ns", 3000)
        .await
        .unwrap();
    assert_eq!(loaded.manifest.writer_epoch, 7);
    assert_eq!(loaded.last_seq, 2);
    let got = &loaded.records[&[0x11u8; 36]];
    assert_eq!(got.state, STATE_TOMB);
    assert_eq!(got.gen, 3);
    assert_eq!(loaded.next_wal, 3);
    // Export v1 JSON contains the object.
    let json = export_v1_json(&loaded, 3000).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(v["seq"], 2);
    assert_eq!(v["objs"].as_object().unwrap().len(), 1);
    let k = crate::persist2::runtime::key_id_string(&[0x11u8; 36]);
    assert_eq!(v["objs"][&k]["state"]["state"], "tomb");
    // Shadow diff detects a changed record and reports its shard.
    let mut b = loaded.records.clone();
    assert!(diff_shards(&loaded.records, &b).is_empty());
    b.get_mut(&[0x11u8; 36]).unwrap().len = 999;
    assert_eq!(diff_shards(&loaded.records, &b), vec![0x11u8]);
}

#[tokio::test]
async fn v2_journal_flush_groups_records() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut rt = V2Runtime::open(store, "meta", "bkt", "ns", 1, 10, 64)
        .await
        .unwrap();
    let mut j = crate::persist2::runtime::Journal::default();
    for seq in 1..=3u64 {
        j.push(WalRecord {
            kind: REC_PUT,
            flags: 0,
            seq,
            at_ms: seq,
            payload: obj(seq as u8, seq).encode().to_vec(),
        });
    }
    assert!(j.should_flush(1000));
    let ids = rt.flush_journal(&mut j, 1000).await.unwrap();
    assert_eq!(ids, vec![1]);
    assert!(j.is_empty());
    let io = NsIo::new(rt.io.store.clone(), "meta", "bkt", "ns", 1, 0);
    let (segs, _) = io.read_wal(1, 10).await;
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].1.len(), 3);
}

#[tokio::test]
async fn v2_live_persist_and_load_paths() {
    use crate::config::Config;
    use crate::snapshot::{load_all_persisted_checked, persist_all};
    use crate::state::{KvcatState, ObjState};
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    cfg.parsed_features.state_format = "v2".into();
    let state = Arc::new(KvcatState::new(cfg.clone(), Some(store.clone())));
    state.ensure_ns("ns1");
    let meta = kvs3_common::proto::ObjMeta {
        key: format!("{}-g1", "ab".repeat(32)),
        len: 64,
        pos: 0,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: "00000000000000aa".into(),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    };
    let (pubn, _) = state.publish("ns1", "i", std::slice::from_ref(&meta), 100);
    assert_eq!(pubn, 1);
    let errs = persist_all(&state, 200).await;
    assert!(errs.is_empty(), "{errs:?}");
    // v2 MANIFEST and shard exist; recovery path works.
    let loaded = recover_v2(store.clone(), "meta", "kv", "ns1", 300)
        .await
        .unwrap();
    assert_eq!(loaded.last_seq, state.namespaces.read().unwrap()["ns1"].seq);
    let recs = loaded.records.len();
    assert_eq!(recs, 1);
    // Boot/list finds v2 namespace and loads it.
    let loader = Arc::new(KvcatState::new(cfg, Some(store.clone())));
    let n = load_all_persisted_checked(&loader).await.unwrap();
    assert_eq!(n, 1);
    let map = loader.namespaces.read().unwrap();
    let st = &map["ns1"];
    assert!(st.objs.contains_key(&meta.key));
    match &st.objs[&meta.key].state {
        ObjState::Present => {}
        _ => panic!("expected present"),
    }
    assert_eq!(st.seq, loaded.last_seq);
}

fn test_cfg(state_format: &str) -> crate::config::Config {
    let mut cfg = crate::config::Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    cfg.parsed_features.state_format = state_format.into();
    cfg
}

fn test_meta(n: u8) -> kvs3_common::proto::ObjMeta {
    let hash = vec![n; 32];
    let key = kvs3_common::key::key_id(&hash, 0).unwrap();
    kvs3_common::proto::ObjMeta {
        key,
        len: 64,
        pos: 0,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: format!("{:016x}", n as u64 + 1),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    }
}

#[tokio::test]
async fn c096_empty_shard_clears_stale_checkpoint_ref() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let state = Arc::new(crate::state::KvcatState::new(
        test_cfg("v2"),
        Some(store.clone()),
    ));
    state.ensure_ns("ns");
    let meta = test_meta(0x11);
    let (pubn, _) = state.publish("ns", "i", std::slice::from_ref(&meta), 100);
    assert_eq!(pubn, 1);
    crate::snapshot::persist_v2_ns(&state, "ns", 200)
        .await
        .unwrap();
    let loaded = recover_v2(store.clone(), "meta", "kv", "ns", 300)
        .await
        .unwrap();
    assert!(loaded
        .records
        .contains_key(&key_string_to_id(&meta.key).unwrap()));
    assert_eq!(loaded.manifest.shards[0x11].n, 1);
    // Purge the last key in the shard and persist again.
    {
        let mut map = state.namespaces.write().unwrap();
        assert!(map.get_mut("ns").unwrap().purge(&meta.key));
    }
    crate::snapshot::persist_v2_ns(&state, "ns", 400)
        .await
        .unwrap();
    let loaded2 = recover_v2(store.clone(), "meta", "kv", "ns", 500)
        .await
        .unwrap();
    assert!(!loaded2
        .records
        .contains_key(&key_string_to_id(&meta.key).unwrap()));
    assert_eq!(loaded2.manifest.shards[0x11].n, 0);
}

#[tokio::test]
async fn c102_missing_shard_recovers_from_prev_or_fails_closed() {
    // Case 1: no previous generation has the shard -> fail closed.
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut rt = V2Runtime::open(store.clone(), "meta", "bkt", "ns", 1, 100, 128)
        .await
        .unwrap();
    let r1 = obj(0x11, 1);
    rt.checkpoint_shard(0x11, std::slice::from_ref(&r1), 1, 100)
        .await
        .unwrap();
    let key1 = rt
        .io
        .paths
        .ckpt(0x11, rt.manifest.shards[0x11].e, rt.manifest.shards[0x11].s);
    store.delete_objects("meta", &[key1]).await.unwrap();
    let err = recover_v2(store.clone(), "meta", "bkt", "ns", 200)
        .await
        .unwrap_err();
    assert!(err.contains("shard"), "unexpected: {err}");

    // Case 2: newer generation's shard is missing; previous retained
    // generation still has the shard and is used.
    let store2: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut rt2 = V2Runtime::open(store2.clone(), "meta", "bkt", "ns", 1, 100, 128)
        .await
        .unwrap();
    let old = obj(0x11, 1);
    rt2.checkpoint_shard(0x11, std::slice::from_ref(&old), 1, 100)
        .await
        .unwrap();
    let mut newer = old.clone();
    newer.len = 999;
    newer.mod_seq = 2;
    rt2.checkpoint_shard(0x11, std::slice::from_ref(&newer), 2, 200)
        .await
        .unwrap();
    let key_new = rt2.io.paths.ckpt(
        0x11,
        rt2.manifest.shards[0x11].e,
        rt2.manifest.shards[0x11].s,
    );
    store2.delete_objects("meta", &[key_new]).await.unwrap();
    let rec = recover_v2(store2.clone(), "meta", "bkt", "ns", 300)
        .await
        .unwrap();
    assert_eq!(rec.records[&[0x11u8; 36]].len, old.len);
}

struct TransientManifestStore {
    inner: Arc<MemoryStore>,
    fail_manifest: bool,
    fail_ckpt: bool,
}

#[async_trait::async_trait]
impl ObjectStore for TransientManifestStore {
    async fn get(
        &self,
        b: &str,
        k: &str,
    ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
        if self.fail_manifest && k.ends_with("/v2/MANIFEST") {
            return Ok(kvs3_common::s3::GetObject {
                status: 503,
                headers: BTreeMap::new(),
                body: b"unavailable".to_vec(),
                chunked: false,
            });
        }
        if self.fail_ckpt && k.contains("/ckpt/") {
            return Err(kvs3_common::s3::StoreError::Http("timeout".into()));
        }
        self.inner.get(b, k).await
    }
    async fn put(
        &self,
        b: &str,
        k: &str,
        body: &[u8],
        m: &BTreeMap<String, String>,
    ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
        self.inner.put(b, k, body, m).await
    }
    async fn head(
        &self,
        b: &str,
        k: &str,
    ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
        self.inner.head(b, k).await
    }
    async fn delete_objects(
        &self,
        b: &str,
        keys: &[String],
    ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
        self.inner.delete_objects(b, keys).await
    }
    async fn list(
        &self,
        b: &str,
        prefix: Option<&str>,
        max: Option<u32>,
        token: Option<&str>,
    ) -> Result<kvs3_common::s3::ListResult, kvs3_common::s3::StoreError> {
        self.inner.list(b, prefix, max, token).await
    }
}

#[tokio::test]
async fn c108_transient_manifest_and_shard_errors_keep_loading() {
    let store = Arc::new(TransientManifestStore {
        inner: Arc::new(MemoryStore::new()),
        fail_manifest: true,
        fail_ckpt: false,
    });
    let state = Arc::new(crate::state::KvcatState::new(
        test_cfg("v2"),
        Some(store.clone()),
    ));
    let err =
        crate::snapshot::load_ns_boot_once(&state, "ns", 100, std::time::Duration::from_secs(1))
            .await
            .unwrap_err();
    assert!(
        matches!(err, crate::snapshot::BootLoadErr::Transient(_)),
        "{err:?}"
    );

    // A shard GET failure is also transient, not a corrupt/truncated mark.
    let store2 = Arc::new(MemoryStore::new());
    let mut rt = V2Runtime::open(store2.clone(), "meta", "kv", "ns", 1, 100, 128)
        .await
        .unwrap();
    rt.checkpoint_shard(0x11, std::slice::from_ref(&obj(0x11, 1)), 1, 100)
        .await
        .unwrap();
    let store3: Arc<dyn ObjectStore> = Arc::new(TransientManifestStore {
        inner: store2,
        fail_manifest: false,
        fail_ckpt: true,
    });
    let err2 = recover_v2(store3, "meta", "kv", "ns", 200)
        .await
        .unwrap_err();
    assert!(err2.contains("transient"), "unexpected: {err2}");
}

#[tokio::test]
async fn c108_v2_boot_rotates_seq_and_seeds_manifest_history() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let state = Arc::new(crate::state::KvcatState::new(
        test_cfg("v2"),
        Some(store.clone()),
    ));
    state.ensure_ns("ns");
    let meta = test_meta(0x22);
    state.publish("ns", "i", std::slice::from_ref(&meta), 100);
    crate::snapshot::persist_v2_ns(&state, "ns", 200)
        .await
        .unwrap();
    // Seed history entries in the retained MANIFEST.
    let mut rt = V2Runtime::open(store.clone(), "meta", "kv", "ns", 1, 300, 128)
        .await
        .unwrap();
    rt.manifest.history = vec![
        crate::persist2::format::HistoryEntry { t: 5, f: 10 },
        crate::persist2::format::HistoryEntry { t: 7, f: 30 },
    ];
    rt.manifest.timeline = 7;
    rt.commit_manifest(300).await.unwrap();
    let loader = Arc::new(crate::state::KvcatState::new(
        test_cfg("v2"),
        Some(store.clone()),
    ));
    let outcome =
        crate::snapshot::load_ns_boot_once(&loader, "ns", 1000, std::time::Duration::from_secs(1))
            .await
            .unwrap();
    let st = outcome.ns_state;
    assert!(
        st.seq >= 1_000_000_000,
        "v2 boot must rotate seq: {}",
        st.seq
    );
    assert!(st.log.is_empty());
    assert_eq!(st.log_floor, st.seq);
    assert!(st.snapshot.is_none());
    assert!(loader
        .timeline_history
        .lock()
        .unwrap()
        .iter()
        .any(|(t, f)| *t == 7 && *f == 30));
    assert_eq!(loader.timeline.load(Ordering::Relaxed), 7);
}

#[tokio::test]
async fn c109_role_guards_and_shadow_promotion() {
    // v1/shadow config refuses a primary MANIFEST (instruct export-v1).
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let _rt = V2Runtime::open(store.clone(), "meta", "kv", "ns", 1, 100, 128)
        .await
        .unwrap();
    let v1state = Arc::new(crate::state::KvcatState::new(
        test_cfg("v1"),
        Some(store.clone()),
    ));
    let err =
        crate::snapshot::load_ns_boot_once(&v1state, "ns", 200, std::time::Duration::from_secs(1))
            .await
            .unwrap_err();
    match err {
        crate::snapshot::BootLoadErr::Failed(e) => assert!(e.contains("role=primary"), "{e}"),
        other => panic!("expected Failed, got {other:?}"),
    }

    // Matching shadow state promotes and freezes v1.
    let store2: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let shadow = Arc::new(crate::state::KvcatState::new(
        test_cfg("shadow"),
        Some(store2.clone()),
    ));
    shadow.ensure_ns("ns");
    let meta = test_meta(0x33);
    shadow.publish("ns", "i", std::slice::from_ref(&meta), 100);
    let errs = crate::snapshot::persist_all(&shadow, 200).await;
    assert!(errs.is_empty(), "{errs:?}");
    let loader = Arc::new(crate::state::KvcatState::new(
        test_cfg("v2"),
        Some(store2.clone()),
    ));
    let outcome =
        crate::snapshot::load_ns_boot_once(&loader, "ns", 500, std::time::Duration::from_secs(1))
            .await
            .unwrap();
    assert!(outcome.ns_state.objs.contains_key(&meta.key));
    let m = crate::persist2::runtime::boot_manifest(&store2, "meta", "kv", "ns")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m.role, "primary");
    let state_key = crate::snapshot::state_key("kv", "ns");
    let r = store2.get("meta", &state_key).await.unwrap();
    assert_eq!(r.status, 404, "v1 state should be frozen/deleted");
    let frozen = "kvcat-meta/kv/v1-frozen/ns/state-latest.zst";
    assert_eq!(store2.get("meta", frozen).await.unwrap().status, 200);

    // Stale/mismatched shadow is not promoted and stays on v1.
    let store3: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let shadow2 = Arc::new(crate::state::KvcatState::new(
        test_cfg("shadow"),
        Some(store3.clone()),
    ));
    shadow2.ensure_ns("ns");
    let meta2 = test_meta(0x44);
    shadow2.publish("ns", "i", std::slice::from_ref(&meta2), 100);
    crate::snapshot::persist_all(&shadow2, 200).await;
    let mut rt = V2Runtime::open(store3.clone(), "meta", "kv", "ns", 1, 300, 128)
        .await
        .unwrap();
    let mut tampered = obj(0x44, 2);
    tampered.len = 9999;
    tampered.mod_seq = 2;
    rt.checkpoint_shard(0x44, std::slice::from_ref(&tampered), 2, 300)
        .await
        .unwrap();
    let loader2 = Arc::new(crate::state::KvcatState::new(
        test_cfg("v2"),
        Some(store3.clone()),
    ));
    let outcome2 =
        crate::snapshot::load_ns_boot_once(&loader2, "ns", 600, std::time::Duration::from_secs(1))
            .await
            .unwrap();
    assert!(outcome2.ns_state.objs.contains_key(&meta2.key));
    let m2 = crate::persist2::runtime::boot_manifest(&store3, "meta", "kv", "ns")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m2.role, "shadow");
}

#[tokio::test]
async fn c264_rebuild_reconstructs_v2_from_object_metadata() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let ns = "ns";
    let meta = test_meta(0x55);
    let obj_key = kvs3_common::key::object_key(ns, &[0x55u8; 32], 0).unwrap();
    let mut headers = BTreeMap::new();
    headers.insert("kv-fmt".into(), "1".into());
    headers.insert("kv-ns".into(), ns.into());
    headers.insert("kv-key".into(), meta.key.clone());
    headers.insert("kv-len".into(), "64".into());
    headers.insert("kv-xxh3".into(), meta.xxh3.clone());
    headers.insert("kv-pos".into(), "0".into());
    headers.insert("kv-parent".into(), "-".into());
    headers.insert("kv-class".into(), "auto".into());
    store
        .put("kv", &obj_key, &[0u8; 64], &headers)
        .await
        .unwrap();
    let report = crate::persist2::rebuild::rebuild_ns(
        store.clone(),
        "meta",
        "kv",
        ns,
        false,
        false,
        8,
        1000,
    )
    .await
    .unwrap();
    assert_eq!(report.scanned, 1);
    assert_eq!(report.adopted, 1);
    assert!(report.wrote);
    let loaded = recover_v2(store.clone(), "meta", "kv", ns, 1100)
        .await
        .unwrap();
    assert_eq!(loaded.records.len(), 1);
    assert!(loaded
        .records
        .contains_key(&key_string_to_id(&meta.key).unwrap()));
    // Second rebuild without --force is refused.
    let err = crate::persist2::rebuild::rebuild_ns(
        store.clone(),
        "meta",
        "kv",
        ns,
        false,
        false,
        8,
        1200,
    )
    .await
    .unwrap_err();
    assert!(err.contains("already exists"));
    // dry-run does not write and does not require force.
    let dry =
        crate::persist2::rebuild::rebuild_ns(store.clone(), "meta", "kv", ns, true, false, 8, 1300)
            .await
            .unwrap();
    assert!(dry.dry_run && !dry.wrote);

    // AV-12 rollback to the retained generation restores the same records.
    let gens = crate::persist2::runtime::boot_manifest(&store, "meta", "kv", ns)
        .await
        .unwrap()
        .unwrap();
    let gen = gens.generation;
    let rolled =
        crate::persist2::runtime::rollback_ns(store.clone(), "meta", "kv", ns, gen, None, 1400)
            .await
            .unwrap();
    assert_eq!(rolled.records.len(), 1);
    let m = crate::persist2::runtime::boot_manifest(&store, "meta", "kv", ns)
        .await
        .unwrap()
        .unwrap();
    assert!(m.writer_epoch > gens.writer_epoch);
    let late =
        crate::persist2::runtime::rollback_ns(store.clone(), "meta", "kv", ns, gen, Some(1), 1500)
            .await
            .unwrap_err();
    assert!(late.contains("later than"), "{late}");
}
