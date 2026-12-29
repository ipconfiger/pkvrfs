use super::*;
use std::hash::BuildHasher;

fn k(i: u32) -> [u8; 36] {
    let mut out = [0u8; 36];
    out[..4].copy_from_slice(&i.to_le_bytes());
    for (j, v) in out.iter_mut().enumerate().take(32).skip(4) {
        *v = (i as u8).wrapping_add(j as u8);
    }
    out[32..].copy_from_slice(&i.to_be_bytes());
    out
}

#[test]
fn ent_is_12_bytes() {
    assert_eq!(std::mem::size_of::<Ent>(), 12);
}

#[test]
fn dp02_u1_beyond_4096_distinct_keys() {
    let mut t = FrontierTable::new();
    let now = 10u32;
    for i in 0..4096u32 {
        assert_eq!(t.note(&k(i), 1, now), 1);
    }
    let target = k(4097);
    assert_eq!(t.note(&target, 1, now), 1);
    assert_eq!(t.note(&target, 2, now), 2);
    assert_eq!(t.count(&target, now), 2);
}

#[test]
fn dp02_u2_repeat_generation_and_ttl() {
    let mut t = FrontierTable::new();
    let now = 5u32;
    let target = k(7);
    for _ in 0..100 {
        assert_eq!(t.note(&target, 42, now), 1);
    }
    for i in 1000..(1000 + GEN_CAP as u32) {
        t.note(&k(i), 1, now);
    }
    // Rotated into previous generation, still visible.
    assert_eq!(t.count(&target, now), 1);
    assert_eq!(t.count(&target, now + TTL_MIN + 1), 0);
}

#[test]
fn receipt_marks_remote_count() {
    let mut t = FrontierTable::new();
    let key = k(9);
    t.receipt(&key, 1, 1);
    assert_eq!(t.count(&key, 1), 1);
    t.receipt(&key, 9, 1);
    assert_eq!(t.count(&key, 1), 2);
}

#[test]
fn id_builder_takes_first_eight_bytes() {
    let key = k(3);
    let expect = u64::from_le_bytes(key[..8].try_into().unwrap());
    assert_eq!(IdBuild.hash_one(key), expect);
}
