use super::*;
use crate::xxh3::xxh3_u64;

fn key(i: u32) -> [u8; 36] {
    let mut k = [0u8; 36];
    k[..4].copy_from_slice(&i.to_le_bytes());
    for (j, b) in k[4..32].iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(31).wrapping_add(j as u8);
    }
    k[32..].copy_from_slice(&i.to_be_bytes());
    k
}

#[test]
fn c073_bf16_roundtrip_golden_sizing_and_false_positive_bound() {
    // Golden empty-filter bytes (flags 0b11, timeline, bf16 section, crc32).
    let empty = Bf16::build(&[]).unwrap();
    assert_eq!(empty.segment_length, 8);
    assert_eq!(empty.segment_count_length, 8);
    assert_eq!(empty.fps.len(), 24);
    let bytes = crate::snapfmt::encode_snapshot_bf16("ns", 1, 0, 2, 3, &empty);
    let expected = "4b565333534e503203010000000000000000000000000000000200000000000000020000006e730300000000000000ea2eaba4f166a09c08000000040000006266313618000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000a0b1b437";
    assert_eq!(hex::encode(&bytes), expected);
    assert_eq!(bytes.len(), 123);

    for n in [0usize, 1, 17, 1000, 50_000] {
        let keys: Vec<[u8; 36]> = (0..n as u32).map(key).collect();
        let f = Bf16::build(&keys).unwrap();
        assert!(f.segment_length >= 2 && f.segment_length.is_power_of_two());
        assert!(f.fps.len().is_multiple_of(f.segment_length as usize));
        for k in &keys {
            assert!(f.contains(k));
        }
        // Non-member false positive check over a small sample.
        let mut fp = 0usize;
        for i in 0..1000u32 {
            let mut probe = key(n as u32 + i + 1);
            probe[0] ^= 0x5a;
            if f.contains(&probe) {
                fp += 1;
            }
        }
        assert!(fp <= 5, "n={n} false positives={fp}");
        if n >= 1000 {
            assert!(
                f.bytes_per_key(n) <= 4.0,
                "n={n} bpk={}",
                f.bytes_per_key(n)
            );
        }
    }
    // Large sizing bucket: <=2.4 B/key at >=500k keys (design threshold).
    let n = 500_000usize;
    let keys: Vec<[u8; 36]> = (0..n as u32).map(key).collect();
    let f = Bf16::build(&keys).unwrap();
    assert!(f.bytes_per_key(n) <= 2.4, "bpk={}", f.bytes_per_key(n));
    assert!(f.contains(&keys[0]));
    assert!(f.contains(&keys[n - 1]));
}

#[test]
fn c073_bf16_from_raw_validates_and_contains_hash_matches() {
    assert!(Bf16::from_raw(1, 3, vec![0; 24]).is_err());
    assert!(Bf16::from_raw(1, 8, vec![0; 8]).is_err());
    assert!(Bf16::from_raw(1, 8, vec![0; 17]).is_err());
    let f = Bf16::build(&[key(1), key(2)]).unwrap();
    let restored = Bf16::from_raw(f.seed, f.segment_length, f.fps.clone()).unwrap();
    assert_eq!(restored, f);
    assert_eq!(restored.segment_count_length, f.segment_count_length);
    assert!(restored.contains_hash(xxh3_u64(&key(1))));
    assert!(restored.contains(&key(2)));
    let mut probe = key(3);
    probe[0] ^= 0xff;
    assert!(!restored.contains(&probe) || restored.contains_hash(xxh3_u64(&probe)));
    let _ = mix(1, 2);
}
