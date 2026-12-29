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
    assert_eq!(
        u16::from_le_bytes([b[2], b[3]]) as usize,
        32 + r.holder.len()
    );
    assert_eq!(&b[4..12], &42u64.to_le_bytes());
    assert_eq!(&b[36..], r.holder.as_bytes());
    assert_eq!(decode_fence_record(&b).unwrap(), r);
    assert_eq!(
        decode_fence_record(&b[..10]),
        Err(FenceDecodeError::Truncated)
    );
    let mut bad = b.clone();
    bad[0] = 1;
    assert_eq!(decode_fence_record(&bad), Err(FenceDecodeError::BadType));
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
