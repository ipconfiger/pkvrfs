use super::*;
use crate::fuse16::FilterSnapshot;

fn sample() -> Snapshot {
    Snapshot {
        ns: "ns1".into(),
        seq: 7,
        keys: 3,
        built_at_ms: 99,
        filter: Some(FilterSnapshot {
            kind: "fuse16".into(),
            seed: 5,
            segment_length: 4,
            fingerprints: base64::engine::general_purpose::STANDARD.encode(
                (0..20u16)
                    .flat_map(|v| v.to_le_bytes())
                    .collect::<Vec<u8>>(),
            ),
        }),
    }
}

fn key(i: u32) -> [u8; 36] {
    let mut k = [0u8; 36];
    k[..4].copy_from_slice(&i.to_le_bytes());
    for (j, b) in k[4..32].iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(17).wrapping_add(j as u8);
    }
    k[32..].copy_from_slice(&i.to_be_bytes());
    k
}

#[test]
fn binary_roundtrip_and_json_compat() {
    let s = sample();
    let bin = encode_snapshot_binary(&s).unwrap();
    let d = decode_snapshot_bytes(&bin).unwrap();
    assert_eq!(d.ns, "ns1");
    assert_eq!(d.seq, 7);
    assert_eq!(d.timeline, 0);
    let fps: Vec<u16> = (0..20).collect();
    let Some(Filter::Fuse16(f)) = d.filter.clone() else {
        panic!("expected fuse16 filter");
    };
    assert_eq!(f.fingerprints, fps);
    let d2 = decode_snapshot_bytes(&serde_json::to_vec(&s).unwrap()).unwrap();
    let Some(Filter::Fuse16(f2)) = d2.filter else {
        panic!("expected fuse16 json filter");
    };
    assert_eq!(f2.fingerprints, fps);
    let f = Fuse16::from_raw(5, 4, fps.clone()).unwrap();
    let bin_parts = encode_snapshot_binary_parts("ns1", 7, 3, 99, Some(&f)).unwrap();
    assert_eq!(bin_parts, bin);
    let Some(Filter::Fuse16(got)) = d.into_filter().unwrap() else {
        panic!("expected fuse16");
    };
    assert_eq!(got.fingerprints, fps);
    assert!(decode_snapshot_bytes(b"KVS3SNP2").is_err());
    assert!(decode_snapshot_bytes(b"{}").is_err());
}

#[test]
fn c073_bf16_snapshot_roundtrip_golden_crc_truncation_and_flags() {
    let empty = Bf16::build(&[]).unwrap();
    let golden = encode_snapshot_bf16("ns", 1, 0, 2, 3, &empty);
    assert_eq!(golden.len(), 123);
    assert_eq!(golden[8], 0b11);
    let d = decode_snapshot_bytes(&golden).unwrap();
    assert_eq!(d.ns, "ns");
    assert_eq!((d.seq, d.keys, d.built_at_ms, d.timeline), (1, 0, 2, 3));
    assert_eq!(d.filter, Some(Filter::Bf16(empty.clone())));

    let keys: Vec<[u8; 36]> = (0..64u32).map(key).collect();
    let f = Bf16::build(&keys).unwrap();
    let bytes = encode_snapshot_bf16("ns-bf16", 42, 64, 1234, 9, &f);
    let d = decode_snapshot_bytes(&bytes).unwrap();
    assert_eq!(d.timeline, 9);
    assert_eq!(d.seq, 42);
    let Some(Filter::Bf16(df)) = d.filter else {
        panic!("expected bf16 filter");
    };
    assert_eq!(df, f);
    for k in &keys {
        assert!(df.contains(k));
    }

    // Golden bytes from kvcat's encoder must decode identically (same wire
    // layout verified above via exact hex in tests/bf16.rs).

    // Truncation at every prefix length must fail cleanly.
    for cut in [0usize, 1, 7, 8, 9, 27, 40, 100, golden.len() - 1] {
        assert!(
            decode_snapshot_bytes(&golden[..cut]).is_err(),
            "truncation at {cut} accepted"
        );
    }
    // Corrupt payload or trailing crc -> crc32 mismatch.
    let mut bad = golden.clone();
    bad[30] ^= 0x01;
    assert!(decode_snapshot_bytes(&bad).unwrap_err().contains("crc32"));
    let mut bad_crc = golden.clone();
    let last = bad_crc.len() - 1;
    bad_crc[last] ^= 0xff;
    assert!(decode_snapshot_bytes(&bad_crc)
        .unwrap_err()
        .contains("crc32"));
    // Trailing bytes after the crc are rejected.
    let mut trailing = golden.clone();
    trailing.push(0);
    assert!(decode_snapshot_bytes(&trailing)
        .unwrap_err()
        .contains("trailing"));
    // Unknown flag bits and bit1 without bit0 are rejected.
    let mut unknown = golden.clone();
    unknown[8] |= 0b100;
    assert!(decode_snapshot_bytes(&unknown)
        .unwrap_err()
        .contains("flags"));
    let mut bit1_only = golden.clone();
    bit1_only[8] = 0b10;
    assert!(decode_snapshot_bytes(&bit1_only)
        .unwrap_err()
        .contains("flags"));
    // bf16 format requires kind "bf16".
    let mut wrong_kind = bytes.clone();
    let kind_pos = wrong_kind.windows(4).rposition(|w| w == b"bf16").unwrap();
    wrong_kind[kind_pos] = b'x';
    // recompute crc so kind mismatch is the reported error
    let crc_start = wrong_kind.len() - 4;
    let crc = crc32fast::hash(&wrong_kind[..crc_start]);
    wrong_kind[crc_start..].copy_from_slice(&crc.to_le_bytes());
    assert!(decode_snapshot_bytes(&wrong_kind)
        .unwrap_err()
        .contains("kind"));
}
