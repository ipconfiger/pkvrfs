use super::*;

#[test]
fn build_and_contains_roundtrip() {
    let keys: Vec<[u8; 36]> = (0..2000u32)
        .map(|i| {
            let mut k = [0u8; 36];
            k[0..4].copy_from_slice(&i.to_le_bytes());
            k[35] = (i % 251) as u8;
            k
        })
        .collect();
    let f = Bf16::build(&keys).unwrap();
    for k in &keys {
        assert!(f.contains(k), "false negative");
    }
    let mut misses = 0;
    for i in 2000..12_000u32 {
        let mut k = [0u8; 36];
        k[0..4].copy_from_slice(&i.to_le_bytes());
        k[35] = (i % 251) as u8;
        if f.contains(&k) {
            misses += 1;
        }
    }
    assert!(misses < 5, "false positive rate too high: {misses}/10000");
    let raw = Bf16::from_raw(f.seed, f.segment_length, f.fps.clone()).unwrap();
    assert_eq!(raw, f);
}

#[test]
fn key_to_id_layout_is_big_endian_group() {
    let key = format!("{}01-g7", "00".repeat(31));
    let id = key_to_id(&key).unwrap();
    assert_eq!(&id[32..], &7u32.to_be_bytes());
    assert!(key_to_id("bad").is_none());
}
