use super::*;

#[test]
fn wal_header_and_record_roundtrip() {
    let h = WalHeader {
        format: 1,
        min_reader: 1,
        features: 0,
        writer_epoch: 9,
        wal_id: 4,
        first_seq: 100,
        last_seq: 101,
        nonce: 0xaaaa,
        prev_crc: 77,
        records: 2,
    };
    let b = h.encode();
    assert_eq!(WalHeader::decode(&b).unwrap(), h);
    let r = WalRecord {
        kind: REC_PUT,
        flags: 0,
        seq: 100,
        at_ms: 1234,
        payload: vec![1, 2, 3, 4],
    };
    let rb = r.encode().unwrap();
    let (d, used) = WalRecord::decode(&rb).unwrap();
    assert_eq!(d, r);
    assert_eq!(used, rb.len());
    assert!(!should_flush(10, 999));
    assert!(should_flush(10, 1000));
    assert!(should_flush(WAL_FLUSH_BYTES, 0));
    assert_eq!(shard_for_key(&[0xab; 36]), 0xab);
}
