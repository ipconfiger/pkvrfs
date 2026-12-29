use super::*;

#[test]
fn keyid_parse_write_and_shard() {
    let mut id = [0u8; 36];
    id[0] = 0xab;
    id[31] = 0xcd;
    id[32..].copy_from_slice(&7u32.to_be_bytes());
    let k = KeyId(id);
    let mut buf = [0u8; 76];
    let s = k.write_kid(&mut buf).to_string();
    assert_eq!(KeyId::parse_kid(&s).unwrap(), k);
    assert_eq!(k.shard(), 0xab);
    assert_eq!(KeyId::from_offload(&id).unwrap(), k);
    assert!(KeyId::from_offload(&id[..35]).is_err());
    assert!(KeyId::parse_kid("short-g1").is_err());
    assert!(KeyId::parse_kid(&format!("{}-g01", "a".repeat(64))).is_err());
    assert_eq!(KeyId::NONE.0, [0u8; 36]);
}

#[test]
fn slab_reuse_and_time_wheel() {
    let mut slab = Slab::new();
    let i0 = slab.alloc(Slot {
        key: KeyId([1; 36]),
        ..Default::default()
    });
    let i1 = slab.alloc(Slot {
        key: KeyId([2; 36]),
        ..Default::default()
    });
    assert_eq!(i0, 0);
    assert_eq!(i1, 1);
    slab.free(i0);
    let i2 = slab.alloc(Slot {
        key: KeyId([3; 36]),
        ..Default::default()
    });
    assert_eq!(i2, 0);
    assert_eq!(slab.get(0).unwrap().key, KeyId([3; 36]));
    assert_eq!(std::mem::size_of::<Slot>(), SLOT_SIZE);
    let mut w = TimeWheel::new(0);
    w.insert(120, KeyId([4; 36]));
    assert_eq!(w.bucket_len(), 60);
    assert_eq!(w.take_due(120), vec![KeyId([4; 36])]);
}
