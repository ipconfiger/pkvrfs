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
