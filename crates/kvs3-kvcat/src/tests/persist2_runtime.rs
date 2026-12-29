use crate::persist2::format::{ObjRec, STATE_PRESENT, STATE_TOMB};
use crate::persist2::io::NsIo;
use crate::persist2::runtime::{diff_shards, export_v1_json, recover_v2, V2Runtime};
use crate::persist2::wal::{WalRecord, REC_PUT, REC_TOMB};
use kvs3_common::s3::memory::MemoryStore;
use kvs3_common::s3::ObjectStore;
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
