use super::*;
use crate::persist2::wal::{REC_PUT, REC_TOMB};

#[test]
fn wal_and_ckpt_bodies_roundtrip_and_reject_corruption() {
    let hdr = WalHeader {
        format: 1,
        min_reader: 1,
        features: 0,
        writer_epoch: 3,
        wal_id: 1,
        first_seq: 5,
        last_seq: 6,
        nonce: 9,
        prev_crc: 0,
        records: 2,
    };
    let recs = vec![
        WalRecord {
            kind: REC_PUT,
            flags: 0,
            seq: 5,
            at_ms: 100,
            payload: payload_tomb(&[1u8; 36], 2, 0),
        },
        WalRecord {
            kind: REC_TOMB,
            flags: 0,
            seq: 6,
            at_ms: 101,
            payload: vec![9, 8, 7],
        },
    ];
    let (body, crc) = encode_wal_body(&hdr, &recs).unwrap();
    let (h2, r2, crc2) = decode_wal_body(&body).unwrap();
    assert_eq!(h2, hdr);
    assert_eq!(r2, recs);
    assert_eq!(crc, crc2);
    let mut bad = body.clone();
    bad[30] ^= 1;
    assert!(decode_wal_body(&bad).is_err());

    let obj = ObjRec {
        key: [3u8; 36],
        mod_seq: 4,
        state: 1,
        ..Default::default()
    };
    let ch = CkptHeader {
        format: 1,
        min_reader: 1,
        features: 0,
        writer_epoch: 3,
        base_seq: 6,
        count: 0,
        shard: 7,
        rec_size: 0,
        ext_len: 0,
    };
    let (cb, _) = encode_checkpoint(&ch, std::slice::from_ref(&obj), b"ext").unwrap();
    let (h, rs, ext, _) = decode_checkpoint(&cb).unwrap();
    assert_eq!(h.shard, 7);
    assert_eq!(h.count, 1);
    assert_eq!(h.ext_len, 3);
    assert_eq!(rs, vec![obj]);
    assert_eq!(ext, b"ext");
}

#[test]
fn record_payload_limits() {
    let items: Vec<([u8; 36], u32)> = (0..1001).map(|i| ([i as u8; 36], 1)).collect();
    assert!(payload_del_intent(1, &items).is_err());
    assert!(payload_purge(
        1,
        &items.iter().map(|(k, g)| (*k, *g, 0u8)).collect::<Vec<_>>()
    )
    .is_err());
    assert!(payload_heat(&items).is_err());
    let p = payload_seg_new(7, "seg2/n/x", 16, 4096);
    assert_eq!(u32::from_le_bytes(p[0..4].try_into().unwrap()), 7);
    let tom = payload_tomb(&[5u8; 36], 11, 3);
    assert_eq!(tom.len(), 41);
    assert_eq!(tom[40], 3);
}

#[test]
fn c104_min_reader_and_unknown_record_kinds_are_rejected() {
    let mut hdr = WalHeader {
        format: 1,
        min_reader: 1,
        features: 0,
        writer_epoch: 1,
        wal_id: 1,
        first_seq: 1,
        last_seq: 1,
        nonce: 1,
        prev_crc: 0,
        records: 0,
    };
    let (body, _) = encode_wal_body(&hdr, &[]).unwrap();
    assert!(decode_wal_body(&body).is_ok());
    hdr.min_reader = 2;
    let (future, _) = encode_wal_body(&hdr, &[]).unwrap();
    assert!(decode_wal_body(&future).unwrap_err().contains("min_reader"));

    let ch = CkptHeader {
        format: 1,
        min_reader: 2,
        features: 0,
        writer_epoch: 1,
        base_seq: 0,
        count: 0,
        shard: 0,
        rec_size: 0,
        ext_len: 0,
    };
    let (cb, _) = encode_checkpoint(&ch, &[], &[]).unwrap();
    assert!(decode_checkpoint(&cb).unwrap_err().contains("min_reader"));

    // Reserved/unknown record kind 8 fails record and WAL body decode.
    let bad = WalRecord {
        kind: 8,
        flags: 0,
        seq: 1,
        at_ms: 1,
        payload: vec![],
    };
    assert!(WalRecord::decode(&bad.encode().unwrap()).is_err());
    let h1 = WalHeader {
        min_reader: 1,
        records: 1,
        ..hdr
    };
    let (bad_body, _) = encode_wal_body(&h1, std::slice::from_ref(&bad)).unwrap();
    assert!(decode_wal_body(&bad_body)
        .unwrap_err()
        .contains("unknown WAL record kind"));
}
