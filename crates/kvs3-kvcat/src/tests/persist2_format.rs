use super::*;

#[test]
fn objrec_exact_roundtrip_layout() {
    let r = ObjRec {
        key: [7u8; 36],
        parent: [9u8; 36],
        pos: 128,
        len: 1024,
        xxh3: 0x0102030405060708,
        t_store_ms: 0x1112131415161718,
        t_access_s: 42,
        gen: 9,
        mod_seq: 77,
        state: STATE_PRESENT,
        class: 1,
        durability: 0,
        flags: FLAG_SEG_REF | (TOMB_TTL << 4),
        tomb_at_s: 12,
        seg_ref: 5,
        seg_row: 3,
        ..Default::default()
    };
    let b = r.encode();
    assert_eq!(b.len(), 128);
    assert_eq!(&b[0..36], &[7u8; 36]);
    assert_eq!(&b[36..72], &[9u8; 36]);
    assert_eq!(r, ObjRec::decode(&b).unwrap());
    assert!(ObjRec::decode(&b[..64]).is_err());
}

#[test]
fn manifest_writer_history_and_keys() {
    let m = Manifest {
        bucket: "b".into(),
        ns: "n".into(),
        fork_seq: 10,
        ..Manifest::default()
    };
    let m2 = m.with_writer(5);
    assert_eq!(m2.writer_epoch, 5);
    assert_eq!(m2.timeline, 5);
    assert_eq!(m2.generation, 1);
    assert_eq!(m2.history_pairs(), vec![(5, 10)]);
    let m3 = m2.with_writer(6);
    assert_eq!(m3.history_pairs(), vec![(5, 10), (6, 10)]);
    assert!(manifest_key("m", "b", "n").ends_with("/v2/MANIFEST"));
    assert!(wal2_key("m", "b", "n", 7).ends_with("/wal/0000000000000007.kw"));
    assert!(checkpoint_key("m", "b", "n", 2, 7, 9)
        .ends_with("/ckpt/02/0000000000000007-0000000000000009.kc"));
}

#[test]
fn manifest_validate_rejects_empty_partial_future_and_bad_shards() {
    let empty: Manifest = serde_json::from_str("{}").unwrap();
    assert!(empty.validate().is_err(), "{{}} must not validate");
    let only_fmt: Manifest = serde_json::from_str(r#"{"format":2}"#).unwrap();
    assert!(only_fmt.validate().is_err());

    let good = Manifest {
        bucket: "b".into(),
        ns: "n".into(),
        shards: vec![ShardRec::default(); 256],
        ..Manifest::default()
    };
    assert!(good.validate().is_ok());
    let mut min2 = good.clone();
    min2.min_reader = 2;
    assert!(min2.validate().is_err());
    let mut feat = good.clone();
    feat.features.push("future".into());
    assert!(feat.validate().is_err());
    let mut bad_role = good.clone();
    bad_role.role = "weird".into();
    assert!(bad_role.validate().is_err());
    let mut bad_life = good.clone();
    bad_life.life = "zombie".into();
    assert!(bad_life.validate().is_err());
    let mut bad_shards = good.clone();
    bad_shards.shards.push(ShardRec::default());
    assert!(
        bad_shards.validate().is_err(),
        "257 shards must be rejected"
    );
    let mut bad_hist = good.clone();
    for i in 0..20 {
        bad_hist.history.push(HistoryEntry { t: i, f: 0 });
    }
    assert!(bad_hist.validate().is_err());
    let mut bad_prev = good;
    bad_prev.prev = vec![1, 2, 3, 4, 5];
    assert!(bad_prev.validate().is_err());
}
