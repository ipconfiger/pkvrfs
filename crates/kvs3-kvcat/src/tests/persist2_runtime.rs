use super::apply_record;
use crate::persist2::format::{Manifest, ObjRec, STATE_PRESENT, STATE_TOMB};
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
    // Remove the v1 state-latest so the namespace is v2-only; the non-boot
    // loader must recover it via v2 MANIFEST/checkpoint.
    let state_latest = crate::snapshot::state_key("kv", "ns1");
    store
        .delete_objects("meta", std::slice::from_ref(&state_latest))
        .await
        .unwrap();
    assert_eq!(store.get("meta", &state_latest).await.unwrap().status, 404);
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

#[test]
fn apply_record_is_idempotent_monotonic_and_fence_updates_epoch() {
    let mut recs: BTreeMap<[u8; 36], ObjRec> = BTreeMap::new();
    let mut m = Manifest {
        bucket: "b".into(),
        ns: "n".into(),
        writer_epoch: 1,
        timeline: 1,
        descriptor_seq: 10,
        shards: vec![Default::default(); 256],
        ..Default::default()
    };
    let mut base = obj(0x21, 10);
    base.len = 111;
    recs.insert(base.key, base.clone());
    // Stale WAL PUT (seq 5) must not overwrite checkpoint record mod_seq=10.
    let stale = WalRecord {
        kind: REC_PUT,
        flags: 0,
        seq: 5,
        at_ms: 10,
        payload: {
            let mut r = obj(0x21, 5);
            r.len = 999;
            r.encode().to_vec()
        },
    };
    apply_record(&mut recs, &mut m, &stale, 100).unwrap();
    assert_eq!(recs[&[0x21u8; 36]].len, 111);
    // WAL-only PUT appears and sets mod_seq to the record seq.
    let fresh = WalRecord {
        kind: REC_PUT,
        flags: 0,
        seq: 11,
        at_ms: 10,
        payload: obj(0x22, 11).encode().to_vec(),
    };
    apply_record(&mut recs, &mut m, &fresh, 100).unwrap();
    let got = &recs[&[0x22u8; 36]];
    assert_eq!(got.mod_seq, 11);
    // Stale PURGE must not remove newer record.
    let purge = WalRecord {
        kind: crate::persist2::wal::REC_PURGE,
        flags: 0,
        seq: 5,
        at_ms: 10,
        payload: crate::persist2::codec::payload_purge(0, &[([0x22u8; 36], 1, 0)]).unwrap(),
    };
    apply_record(&mut recs, &mut m, &purge, 100).unwrap();
    assert!(recs.contains_key(&[0x22u8; 36]));
    // TOMB with non-orphan reason does not create a missing entry; orphan does.
    let tomb_lru = WalRecord {
        kind: REC_TOMB,
        flags: 0,
        seq: 12,
        at_ms: 10,
        payload: crate::persist2::codec::payload_tomb(&[0x23u8; 36], 1, 1),
    };
    apply_record(&mut recs, &mut m, &tomb_lru, 100).unwrap();
    assert!(!recs.contains_key(&[0x23u8; 36]));
    let tomb_orphan = WalRecord {
        kind: REC_TOMB,
        flags: 0,
        seq: 12,
        at_ms: 10,
        payload: crate::persist2::codec::payload_tomb(&[0x24u8; 36], 1, 5),
    };
    apply_record(&mut recs, &mut m, &tomb_orphan, 100).unwrap();
    assert!(recs.contains_key(&[0x24u8; 36]));
    // FENCE updates writer_epoch/timeline and history.
    let fence = WalRecord {
        kind: crate::persist2::wal::REC_FENCE,
        flags: 0,
        seq: 20,
        at_ms: 10,
        payload: {
            let mut p = Vec::new();
            p.extend_from_slice(&7u64.to_le_bytes());
            p.extend_from_slice(&9u64.to_le_bytes());
            p.extend_from_slice(b"holder");
            p
        },
    };
    apply_record(&mut recs, &mut m, &fence, 100).unwrap();
    assert_eq!(m.writer_epoch, 7);
    assert_eq!(m.timeline, 7);
    assert!(m.history.iter().any(|h| h.t == 7 && h.f == 20));
    // RESET is a barrier: records newer than the barrier survive.
    let reset = WalRecord {
        kind: crate::persist2::wal::REC_RESET,
        flags: 0,
        seq: 10,
        at_ms: 10,
        payload: Vec::new(),
    };
    apply_record(&mut recs, &mut m, &reset, 100).unwrap();
    assert!(recs.contains_key(&[0x22u8; 36]), "seq 11 record survives");
    assert!(!recs.contains_key(&[0x21u8; 36]), "older record cleared");
    // Replaying a stale descriptor is ignored.
    let desc_old = WalRecord {
        kind: crate::persist2::wal::REC_DESCRIPTOR,
        flags: 0,
        seq: 3,
        at_ms: 10,
        payload: br#"{"model":"old"}"#.to_vec(),
    };
    apply_record(&mut recs, &mut m, &desc_old, 100).unwrap();
    assert!(m.descriptor.is_null());
}

#[test]
fn objrec_ext_preserves_segment_mac_offset_and_export_state_id() {
    use crate::state::{Class, Durability, Obj, ObjState};
    let key = crate::persist2::runtime::key_id_string(&[0x33u8; 36]);
    let obj = Obj {
        len: 4096,
        pos: 128,
        parent: "-".into(),
        class: Class::Shared,
        xxh3: "0123456789abcdef".into(),
        t_store: 1000,
        t_access: 2000,
        hits: 0,
        state: ObjState::Present,
        durability: Durability::Temp,
        seg: "seg2/n/aa/bb/1-job-0.seg".into(),
        seg_off: 100_000,
        mac: "deadbeef".into(),
        gen: 7,
        deleting: false,
        tomb_reason: String::new(),
    };
    let rec = crate::persist2::runtime::obj_to_rec(&key, &obj, 55).unwrap();
    assert_eq!(rec.gen, 7);
    assert_eq!(rec.ext_seg, obj.seg);
    assert_eq!(rec.ext_seg_off, 100_000);
    assert_eq!(rec.ext_mac, "deadbeef");
    let (k2, obj2) = crate::persist2::runtime::rec_to_obj(&rec);
    assert_eq!(k2, key);
    assert_eq!(obj2.seg, obj.seg);
    assert_eq!(obj2.seg_off, 100_000);
    assert_eq!(obj2.mac, "deadbeef");
    assert_eq!(obj2.gen, 7);
    // Checkpoint ext encoding round-trips through encode/decode_checkpoint.
    let mut recs = vec![rec.clone()];
    let ext = super::encode_rec_ext(&recs);
    let hdr = crate::persist2::codec::CkptHeader {
        format: 1,
        min_reader: 1,
        features: 0,
        writer_epoch: 1,
        base_seq: 55,
        count: 0,
        shard: 0x33,
        rec_size: 0,
        ext_len: 0,
    };
    let (body, _) = crate::persist2::codec::encode_checkpoint(&hdr, &recs, &ext).unwrap();
    let (_h, mut decoded, dext, _) = crate::persist2::codec::decode_checkpoint(&body).unwrap();
    super::apply_rec_ext(&mut decoded, &dext).unwrap();
    assert_eq!(decoded[0].ext_seg, obj.seg);
    assert_eq!(decoded[0].ext_seg_off, 100_000);
    assert_eq!(decoded[0].ext_mac, "deadbeef");
    recs.clear();
    // Export preserves seg/mac/seg_off and uses a fresh state_id (not 1).
    let loaded = crate::persist2::runtime::LoadedV2 {
        manifest: Manifest {
            bucket: "b".into(),
            ns: "n".into(),
            descriptor: serde_json::json!({}),
            shards: vec![Default::default(); 256],
            ..Default::default()
        },
        etag: String::new(),
        records: BTreeMap::from([(rec.key, rec)]),
        last_seq: 55,
        next_wal: 1,
        prev_crc: 0,
        damaged_wal: false,
    };
    let json = export_v1_json(&loaded, 9999).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_ne!(v["state_id"], 1);
    assert_eq!(v["objs"][&key]["seg"], obj.seg);
    assert_eq!(v["objs"][&key]["seg_off"], 100_000);
    assert_eq!(v["objs"][&key]["mac"], "deadbeef");
}

#[tokio::test]
async fn manifest_cas_conflict_preserves_pending_shard_update() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut rt = V2Runtime::open(store.clone(), "meta", "bkt", "ns", 1, 100, 128)
        .await
        .unwrap();
    // Force one CAS conflict with a stale ETag.
    rt.etag = Some("stale-etag".into());
    let rec = obj(0x11, 1);
    let entry = rt
        .checkpoint_shard_deferred(0x11, std::slice::from_ref(&rec), 1, 100)
        .await
        .unwrap();
    assert_eq!(entry.n, 1);
    rt.commit_manifest(200).await.unwrap();
    let (m, _) = crate::persist2::format::load_manifest(&store, "meta", "bkt", "ns")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        m.shards[0x11].n, 1,
        "pending shard entry must survive CAS retry"
    );
    assert_eq!(m.shards[0x11].s, 1);
    assert!(m.generation >= 1);
    // Recovery sees the checkpoint referenced by the committed MANIFEST.
    let loaded = recover_v2(store, "meta", "bkt", "ns", 300).await.unwrap();
    assert!(loaded.records.contains_key(&[0x11u8; 36]));
}

#[tokio::test]
async fn c100_idle_v2_persist_skips_checkpoint_and_manifest_rewrite() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let state = Arc::new(crate::state::KvcatState::new(
        test_cfg("v2"),
        Some(store.clone()),
    ));
    state.ensure_ns("ns");
    let meta = test_meta(0x44);
    state.publish("ns", "i", std::slice::from_ref(&meta), 100);
    crate::snapshot::persist_v2_ns(&state, "ns", 200)
        .await
        .unwrap();
    let (m1, _) = crate::persist2::format::load_manifest(&store, "meta", "kv", "ns")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m1.row_bytes, 64, "actual row_bytes must be persisted");
    // Idle second cycle: no shard changed, so no MANIFEST generation bump.
    crate::snapshot::persist_v2_ns(&state, "ns", 300)
        .await
        .unwrap();
    let (m2, _) = crate::persist2::format::load_manifest(&store, "meta", "kv", "ns")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m1.generation, m2.generation);
    // Incremental Skip must not invoke v2 persistence either.
    state.mark_loaded_persisted("ns", state.namespaces.read().unwrap()["ns"].seq);
    let errs = crate::snapshot::persist_incremental_all(&state, 400).await;
    assert!(errs.is_empty(), "{errs:?}");
    let (m3, _) = crate::persist2::format::load_manifest(&store, "meta", "kv", "ns")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m2.generation, m3.generation);
}

#[tokio::test]
async fn c101_fence_ns_commits_new_epoch_before_fence_segment() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut rt = V2Runtime::open(store.clone(), "meta", "bkt", "ns", 1, 100, 128)
        .await
        .unwrap();
    rt.checkpoint_shard(0x11, &[obj(0x11, 1)], 1, 100)
        .await
        .unwrap();
    let epoch = crate::persist2::fence::fence_ns(&mut rt, "holder/kvcat", 500)
        .await
        .unwrap();
    assert_eq!(epoch, 2);
    let (m, _) = crate::persist2::format::load_manifest(&store, "meta", "bkt", "ns")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m.writer_epoch, 2);
    assert_eq!(m.timeline, 2);
    assert!(m.history.iter().any(|h| h.t == 2 && h.f == 0));
    // The FENCE WAL segment header carries the new writer_epoch, and the
    // segment contains a type-11 FENCE record.
    let io = NsIo::new(store.clone(), "meta", "bkt", "ns", 2, 0);
    let (segs, _) = io.read_wal(1, 10).await;
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].0.writer_epoch, 2);
    assert!(segs[0]
        .1
        .iter()
        .any(|r| r.kind == crate::persist2::wal::REC_FENCE));
}

#[tokio::test]
async fn c111_manifest_copies_paginate_choose_latest_and_prune() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let _rt = V2Runtime::open(store.clone(), "meta", "bkt", "ns", 1, 100, 128)
        .await
        .unwrap();
    // Seed more than one LIST page (1101 copies). Newest generation is 1100.
    let mut base = Manifest {
        bucket: "bkt".into(),
        ns: "ns".into(),
        writer_epoch: 1,
        timeline: 1,
        row_bytes: 128,
        shards: vec![Default::default(); 256],
        ..Manifest::default()
    };
    base.format = 2;
    for g in 0..=1100u64 {
        let mut m = base.clone();
        m.generation = g;
        m.descriptor = serde_json::json!({ "g": g });
        let key = crate::persist2::format::manifest_copy_key("meta", "bkt", "ns", g);
        let body = serde_json::to_vec(&m).unwrap();
        store
            .put("meta", &key, &body, &BTreeMap::new())
            .await
            .unwrap();
    }
    // Remove the live MANIFEST: recovery must select generation 1100, not a
    // truncated first page (which previously chose generation 1000).
    let live_key = crate::persist2::format::manifest_key("meta", "bkt", "ns");
    store
        .delete_objects("meta", std::slice::from_ref(&live_key))
        .await
        .unwrap();
    let last_key = crate::persist2::format::manifest_copy_key("meta", "bkt", "ns", 1100);
    let last_body = store.get("meta", &last_key).await.unwrap();
    assert_eq!(last_body.status, 200, "copy 1100 must exist");
    let last_m: Manifest = serde_json::from_slice(&last_body.body).unwrap();
    assert!(last_m.validate().is_ok(), "{:?}", last_m.validate());
    let loaded = recover_v2(store.clone(), "meta", "bkt", "ns", 200)
        .await
        .unwrap();
    assert_eq!(loaded.manifest.generation, 1100);
    assert_eq!(loaded.manifest.descriptor["g"], 1100);

    // Prune keeps current + newest 4 previous copies and removes stale
    // higher-generation copies.
    let store2: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut rt = V2Runtime::open(store2.clone(), "meta", "bkt", "ns", 1, 100, 128)
        .await
        .unwrap();
    for g in 100..120u64 {
        let mut m = rt.manifest.clone();
        m.generation = g;
        let key = crate::persist2::format::manifest_copy_key("meta", "bkt", "ns", g);
        store2
            .put(
                "meta",
                &key,
                &serde_json::to_vec(&m).unwrap(),
                &BTreeMap::new(),
            )
            .await
            .unwrap();
    }
    rt.commit_manifest(200).await.unwrap();
    let cur_gen = rt.manifest.generation;
    let prefix = "kvcat-meta/bkt/ns/v2/manifest/";
    let mut token: Option<String> = None;
    let mut gens = Vec::new();
    loop {
        let res = store2
            .list("meta", Some(prefix), Some(1000), token.as_deref())
            .await
            .unwrap();
        for e in res.keys {
            if let Some(g) = e
                .key
                .strip_prefix(prefix)
                .and_then(|s| s.strip_suffix(".json"))
                .and_then(|s| u64::from_str_radix(s, 16).ok())
            {
                gens.push(g);
            }
        }
        match res.next_token {
            Some(t) => token = Some(t),
            None => break,
        }
    }
    assert!(gens.len() <= 5, "copies not pruned: {gens:?}");
    assert!(gens.contains(&cur_gen), "current generation must be kept");
}

#[tokio::test]
async fn c103_manifest_identity_mismatch_is_rejected() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut m = Manifest {
        bucket: "bkt".into(),
        ns: "wrong".into(),
        writer_epoch: 1,
        timeline: 1,
        shards: vec![Default::default(); 256],
        ..Manifest::default()
    };
    m.format = 2;
    let body = serde_json::to_vec(&m).unwrap();
    store
        .put(
            "meta",
            &crate::persist2::format::manifest_key("meta", "bkt", "ns"),
            &body,
            &BTreeMap::new(),
        )
        .await
        .unwrap();
    let err = crate::persist2::runtime::boot_manifest(&store, "meta", "bkt", "ns").await;
    assert!(err.is_err(), "bucket/ns mismatch must be corrupt");
}

#[tokio::test]
async fn c094_v2_damaged_wal_boot_truncates_and_rewrites_new_timeline() {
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
    let old = crate::persist2::runtime::boot_manifest(&store, "meta", "kv", "ns")
        .await
        .unwrap()
        .unwrap();
    let old_timeline = old.timeline;
    // Corrupt WAL segment at wal id 2 (manifest.wal_floor after checkpoint).
    let wal_key = format!("kvcat-meta/kv/ns/v2/wal/{:016x}.kw", 2u64);
    store
        .put("meta", &wal_key, b"corrupt-wal", &BTreeMap::new())
        .await
        .unwrap();
    let loader = Arc::new(crate::state::KvcatState::new(
        test_cfg("v2"),
        Some(store.clone()),
    ));
    let outcome =
        crate::snapshot::load_ns_boot_once(&loader, "ns", 1000, std::time::Duration::from_secs(1))
            .await
            .unwrap();
    assert_eq!(outcome.truncated.as_deref(), Some("wal_damaged"));
    assert_eq!(outcome.ns_state.truncated.as_deref(), Some("wal_damaged"));
    // ReadOnly rewrite: new timeline, fork_seq=0, all shards rewritten once.
    {
        let mut map = loader.namespaces.write().unwrap();
        map.insert("ns".to_string(), outcome.ns_state);
    }
    crate::snapshot::rewrite_v2_truncated(&loader, "ns", 1100)
        .await
        .unwrap();
    let rewritten = crate::persist2::runtime::boot_manifest(&store, "meta", "kv", "ns")
        .await
        .unwrap()
        .unwrap();
    assert!(rewritten.timeline > old_timeline);
    assert_eq!(rewritten.writer_epoch, rewritten.timeline);
    assert_eq!(rewritten.fork_seq, 0);
    assert!(!rewritten.truncated);
    assert!(rewritten
        .history
        .iter()
        .any(|h| h.t == rewritten.timeline && h.f == 0));
    // A subsequent idle v2 persist must not bump the MANIFEST generation.
    let gen = rewritten.generation;
    crate::snapshot::persist_v2_ns(&loader, "ns", 1200)
        .await
        .unwrap();
    let after = crate::persist2::runtime::boot_manifest(&store, "meta", "kv", "ns")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.generation, gen);
}

#[tokio::test]
async fn c099_publish_journal_writes_wal_before_checkpoint() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let state = Arc::new(crate::state::KvcatState::new(
        test_cfg("v2"),
        Some(store.clone()),
    ));
    let meta = test_meta(0x55);
    let (published, skipped, seq) =
        state.publish_with_seq("ns", "i", std::slice::from_ref(&meta), 100);
    assert_eq!((published, skipped), (1, 0));
    assert_eq!(seq, 1);
    // No full checkpoint yet: flush the group-commit journal only.
    crate::snapshot::flush_v2_journal_ns(&state, "ns", 200)
        .await
        .unwrap();
    let loaded = recover_v2(store.clone(), "meta", "kv", "ns", 300)
        .await
        .unwrap();
    assert!(
        loaded
            .records
            .contains_key(&key_string_to_id(&meta.key).unwrap()),
        "journaled publish must be recoverable from WAL before persist_v2_ns"
    );
    let wal_prefix = "kvcat-meta/kv/ns/v2/wal/";
    let listed = store
        .list("meta", Some(wal_prefix), Some(10), None)
        .await
        .unwrap();
    assert_eq!(listed.keys.len(), 1, "one WAL segment must exist");
}

#[test]
fn c105_tomb_reason_and_deleting_flags_roundtrip() {
    use crate::state::{Class, Durability, Obj, ObjState};
    let key = crate::persist2::runtime::key_id_string(&[0x66u8; 36]);
    let obj = Obj {
        len: 128,
        pos: 0,
        parent: "-".into(),
        class: Class::Auto,
        xxh3: "0123456789abcdef".into(),
        t_store: 1000,
        t_access: 1000,
        hits: 0,
        state: ObjState::Tomb { at_ms: 2000 },
        durability: Durability::Durable,
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
        gen: 3,
        deleting: true,
        tomb_reason: "corrupt".into(),
    };
    let rec = crate::persist2::runtime::obj_to_rec(&key, &obj, 7).unwrap();
    assert_eq!(
        (rec.flags >> 4) & 0x7,
        crate::persist2::format::TOMB_CORRUPT
    );
    assert_ne!(rec.flags & crate::persist2::format::FLAG_RECHECK, 0);
    let (_, back) = crate::persist2::runtime::rec_to_obj(&rec);
    assert!(matches!(back.state, ObjState::Tomb { at_ms } if at_ms == 2000));
    assert_eq!(back.tomb_reason, "corrupt");
    assert!(back.deleting);
    assert_eq!(back.gen, 3);
}

#[test]
fn c104_apply_record_rejects_unknown_kind() {
    let mut recs: BTreeMap<[u8; 36], ObjRec> = BTreeMap::new();
    let mut m = Manifest {
        bucket: "b".into(),
        ns: "n".into(),
        shards: vec![Default::default(); 256],
        ..Default::default()
    };
    let rec = WalRecord {
        kind: 8,
        flags: 0,
        seq: 1,
        at_ms: 1,
        payload: vec![],
    };
    let err = apply_record(&mut recs, &mut m, &rec, 1).unwrap_err();
    assert!(err.contains("unknown WAL record kind 8"), "{err}");
}

#[tokio::test]
async fn c113_reopen_append_chain_and_list_error() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut rt = V2Runtime::open(store.clone(), "meta", "bkt", "ns", 1, 100, 128)
        .await
        .unwrap();
    let rec1 = WalRecord {
        kind: REC_PUT,
        flags: 0,
        seq: 1,
        at_ms: 100,
        payload: obj(0x11, 1).encode().to_vec(),
    };
    let (id1, crc1) = rt.append_wal(&[rec1], 100).await.unwrap();
    assert_eq!(id1, 1);
    assert_eq!(rt.next_wal, 2);
    assert_eq!(rt.prev_crc, crc1);
    drop(rt);
    // Reopen must recover next_wal and prev_crc from the existing tail.
    let mut rt2 = V2Runtime::open(store.clone(), "meta", "bkt", "ns", 1, 200, 128)
        .await
        .unwrap();
    assert_eq!(rt2.next_wal, 2);
    assert_eq!(rt2.prev_crc, crc1);
    let rec2 = WalRecord {
        kind: REC_PUT,
        flags: 0,
        seq: 2,
        at_ms: 200,
        payload: obj(0x22, 2).encode().to_vec(),
    };
    let (id2, _) = rt2.append_wal(&[rec2], 200).await.unwrap();
    assert_eq!(id2, 2);
    let loaded = recover_v2(store.clone(), "meta", "bkt", "ns", 300)
        .await
        .unwrap();
    assert!(
        !loaded.damaged_wal,
        "reopen append must keep a valid prev_crc chain"
    );
    assert!(loaded.records.contains_key(&[0x11u8; 36]));
    assert!(loaded.records.contains_key(&[0x22u8; 36]));

    // LIST failure on v2/wal must surface as an error, not collide at id 1.
    struct ListFailStore {
        inner: MemoryStore,
    }
    #[async_trait::async_trait]
    impl ObjectStore for ListFailStore {
        async fn get(
            &self,
            b: &str,
            k: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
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
            if prefix.map(|p| p.contains("/wal/")).unwrap_or(false) {
                return Err(kvs3_common::s3::StoreError::Http("wal list down".into()));
            }
            self.inner.list(b, prefix, max, token).await
        }
    }
    let failing: Arc<dyn ObjectStore> = Arc::new(ListFailStore {
        inner: MemoryStore::new(),
    });
    let err = match V2Runtime::open(failing, "meta", "bkt", "ns", 1, 300, 128).await {
        Err(e) => e,
        Ok(_) => panic!("WAL LIST failure must fail open"),
    };
    assert!(err.contains("WAL LIST"), "{err}");
}

#[tokio::test]
async fn c113_damaged_recovery_uses_max_seen_and_good_crc() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut rt = V2Runtime::open(store.clone(), "meta", "bkt", "ns", 1, 100, 128)
        .await
        .unwrap();
    let rec1 = WalRecord {
        kind: REC_PUT,
        flags: 0,
        seq: 1,
        at_ms: 100,
        payload: obj(0x11, 1).encode().to_vec(),
    };
    let (_id1, crc1) = rt.append_wal(&[rec1], 100).await.unwrap();
    // Leave a gap (id 2 missing) and write id 3.
    rt.next_wal = 3;
    let rec3 = WalRecord {
        kind: REC_PUT,
        flags: 0,
        seq: 3,
        at_ms: 300,
        payload: obj(0x33, 3).encode().to_vec(),
    };
    rt.append_wal(&[rec3], 300).await.unwrap();
    let loaded = recover_v2(store.clone(), "meta", "bkt", "ns", 400)
        .await
        .unwrap();
    assert!(loaded.damaged_wal);
    assert_eq!(loaded.next_wal, 4, "next_wal must be max_seen+1");
    assert_eq!(
        loaded.prev_crc, crc1,
        "prev_crc should chain from last good"
    );
}
