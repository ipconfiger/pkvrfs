use super::*;

#[test]
fn fence_record_golden_roundtrip() {
    let r = FenceRecord {
        seq: 42,
        at_ms: 0x0102030405060708,
        writer_epoch: 0x1122334455667788,
        nonce: 0x99aabbccddeeff00,
        holder: "stor01/kvcat-a".into(),
    };
    let b = encode_fence_record(&r).unwrap();
    assert_eq!(b[0], 11);
    assert_eq!(b[1], 0);
    // WalRecord header is 20 B + payload (16 B epoch/nonce + holder).
    assert_eq!(
        u16::from_le_bytes([b[2], b[3]]) as usize,
        16 + r.holder.len()
    );
    assert_eq!(&b[4..12], &42u64.to_le_bytes());
    assert_eq!(&b[12..20], &r.at_ms.to_le_bytes());
    assert_eq!(&b[20..28], &r.writer_epoch.to_le_bytes());
    assert_eq!(&b[28..36], &r.nonce.to_le_bytes());
    assert_eq!(&b[36..], r.holder.as_bytes());
    assert_eq!(decode_fence_record(&b).unwrap(), r);
    // The same encoded bytes decode as a normal WalRecord inside a WAL body.
    let (rec, used) = crate::persist2::wal::WalRecord::decode(&b).unwrap();
    assert_eq!(used, b.len());
    assert_eq!(rec.kind, crate::persist2::wal::REC_FENCE);
    assert_eq!(rec.seq, 42);
    let hdr = crate::persist2::wal::WalHeader {
        format: 1,
        min_reader: 1,
        features: 0,
        writer_epoch: r.writer_epoch,
        wal_id: 1,
        first_seq: 42,
        last_seq: 42,
        nonce: r.nonce,
        prev_crc: 0,
        records: 1,
    };
    let (body, _) = crate::persist2::codec::encode_wal_body(&hdr, &[rec]).unwrap();
    let (_h, recs, _) = crate::persist2::codec::decode_wal_body(&body).unwrap();
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].kind, crate::persist2::wal::REC_FENCE);
    assert_eq!(
        decode_fence_record(&b[..10]),
        Err(FenceDecodeError::Truncated)
    );
    let mut bad = b.clone();
    bad[0] = 1;
    assert_eq!(decode_fence_record(&bad), Err(FenceDecodeError::BadType));
    // Real fence_ns-style payload with holder < 16 bytes must decode too.
    let short = FenceRecord {
        seq: 7,
        at_ms: 8,
        writer_epoch: 9,
        nonce: 10,
        holder: "h".into(),
    };
    let sb = encode_fence_record(&short).unwrap();
    assert_eq!(decode_fence_record(&sb).unwrap(), short);
}

#[test]
fn wal_header_layout() {
    let h = encode_wal_header(7, 9, 10, 12, 0xdead, 55, 3);
    assert_eq!(&h[..8], b"KVS3WAL2");
    assert_eq!(u16::from_le_bytes([h[8], h[9]]), 1);
    assert_eq!(u64::from_le_bytes(h[16..24].try_into().unwrap()), 7);
    assert_eq!(u64::from_le_bytes(h[24..32].try_into().unwrap()), 9);
    assert_eq!(u64::from_le_bytes(h[32..40].try_into().unwrap()), 10);
    assert_eq!(u32::from_le_bytes(h[56..60].try_into().unwrap()), 55);
    assert_eq!(u32::from_le_bytes(h[60..64].try_into().unwrap()), 3);
}
