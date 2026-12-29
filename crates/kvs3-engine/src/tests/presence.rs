use super::*;

fn filter(keys: &[&str]) -> Fuse16 {
    let ks: Vec<Vec<u8>> = keys.iter().map(|k| k.as_bytes().to_vec()).collect();
    Fuse16::build(&ks).unwrap()
}

fn raw_for(tag: u8, group: u32) -> [u8; RAW_KEY_LEN] {
    let mut raw = [0u8; RAW_KEY_LEN];
    for (i, b) in raw[..RAW_HASH_LEN].iter_mut().enumerate() {
        *b = tag.wrapping_mul(31).wrapping_add(i as u8);
    }
    raw[RAW_HASH_LEN..].copy_from_slice(&group.to_be_bytes());
    raw
}

fn kid_for(raw: &[u8]) -> String {
    key_id_from_offload(raw).unwrap()
}

#[test]
fn snapshot_adds_removes_ownwrites() {
    let mut p = Presence::new();
    assert!(!p.maybe_present("k1", 0));
    assert_eq!(p.filter_keys(), 0);
    p.apply_snapshot(10, Some(filter(&["k1", "k2"])), 2);
    assert!(p.maybe_present("k1", 0));
    assert!(p.maybe_present("k2", 0));
    assert!(!p.maybe_present("k3", 0));
    assert!(p.filter_keys() > 0);
    // Adds with seq > snapshot and removes override.
    p.apply_add("k3", 11);
    assert!(p.maybe_present("k3", 0));
    assert_eq!(p.add_count(), 1);
    p.apply_remove("k1", 12);
    assert!(!p.maybe_present("k1", 0));
    assert_eq!(p.remove_count(), 1);
    // Remove overrides own write; add overrides remove.
    p.add_own_write("k4");
    assert!(p.maybe_present("k4", 0));
    p.apply_remove("k4", 13);
    assert!(!p.maybe_present("k4", 0));
    p.apply_add("k4", 14);
    assert!(p.maybe_present("k4", 0));
    // Own write cached in snapshot gets cleared on new snapshot containing it.
    p.add_own_write("k1");
    assert_eq!(p.own_write_count(), 1);
    p.apply_snapshot(15, Some(filter(&["k1", "k2"])), 2);
    assert_eq!(p.own_write_count(), 0);
    // Adds/removes with seq <= snapshot cleared, newer retained.
    assert_eq!(p.add_count(), 0); // all adds <=15 cleared
    assert_eq!(p.remove_count(), 0); // seq12/13 <=15
    p.apply_add("k5", 16);
    p.apply_snapshot(15, None, 0);
    assert_eq!(p.add_count(), 1); // k5 seq16 retained
    p.apply_snapshot(20, None, 0);
    assert_eq!(p.add_count(), 0);
    assert_eq!(p.remove_count(), 0);
    assert!(!p.maybe_present("k2", 0));
    // Own write survives a None snapshot.
    p.add_own_write("k6");
    p.apply_snapshot(21, None, 0);
    assert!(p.maybe_present("k6", 0));
    assert_eq!(p.own_write_count(), 1);
}

#[test]
fn prune_delta_requires_snapshot_and_keeps_newer_and_visibility() {
    // Snapshot present: entries at/below snapshot_seq are dropped, newer
    // entries are kept, and maybe_present visibility is unchanged.
    let mut p = Presence::new();
    p.apply_snapshot(10, Some(filter(&["k1", "k2"])), 2);
    p.apply_add("k3", 11); // newer than snapshot -> keep
    p.apply_add("k2", 10); // covered by snapshot -> prune
    p.apply_remove("k1", 12); // newer tombstone -> keep
    p.apply_remove("k4", 9); // covered by snapshot (absent from filter) -> prune
    assert_eq!(p.add_count(), 2);
    assert_eq!(p.remove_count(), 2);
    let before = [
        p.maybe_present("k1", 0),
        p.maybe_present("k2", 0),
        p.maybe_present("k3", 0),
        p.maybe_present("k4", 0),
    ];
    p.prune_delta();
    assert_eq!(p.add_count(), 1);
    assert_eq!(p.remove_count(), 1);
    let after = [
        p.maybe_present("k1", 0),
        p.maybe_present("k2", 0),
        p.maybe_present("k3", 0),
        p.maybe_present("k4", 0),
    ];
    assert_eq!(before, after);
    assert!(!after[0]); // remove tombstone kept
    assert!(after[1]); // snapshot filter
    assert!(after[2]); // add kept
    assert!(!after[3]); // absent from snapshot

    // Snapshot None with snapshot_seq > 0 must be a no-op so entries needed
    // by maybe_present are not destroyed.
    let mut q = Presence::new();
    q.apply_snapshot(5, None, 0);
    q.apply_add("k1", 3); // seq <= snapshot_seq, but no filter exists
    q.apply_remove("k2", 4);
    assert!(q.maybe_present("k1", 0));
    q.prune_delta();
    assert_eq!(q.add_count(), 1);
    assert_eq!(q.remove_count(), 1);
    assert!(q.maybe_present("k1", 0));

    // Empty snapshot delta is a no-op too.
    let mut r = Presence::new();
    r.apply_snapshot(1, None, 0);
    r.prune_delta();
    assert_eq!(r.add_count(), 0);
    assert_eq!(r.remove_count(), 0);
}

#[test]
fn pending_writes_only_affect_write_side() {
    let mut p = Presence::new();
    p.add_pending_write("k1");
    assert!(!p.maybe_present("k1", 0));
    assert!(p.maybe_present_for_write("k1", 0));
    p.add_own_write("k2");
    assert!(p.maybe_present_for_write("k2", 0));
    p.remove_pending_write("k1");
    assert!(!p.maybe_present_for_write("k1", 0));
}

#[test]
fn absent_ttl_and_rewrite_clears() {
    let mut p = Presence::new();
    p.apply_snapshot(5, Some(filter(&["k1"])), 1);
    p.mark_absent("k1", 5, 1000);
    assert!(p.is_absent("k1", 1000));
    assert!(!p.maybe_present("k1", 1000));
    assert_eq!(p.absent_count(1000), 1);
    // Add with seq <= absent seq does not clear.
    p.apply_add("k1", 5);
    assert!(p.is_absent("k1", 2000));
    // Add with seq > absent seq clears absent and becomes present.
    p.apply_add("k1", 6);
    assert!(!p.is_absent("k1", 2000));
    assert!(p.maybe_present("k1", 2000));
    // TTL expiry returns control to snapshot filter.
    let mut p2 = Presence::new();
    p2.apply_snapshot(1, Some(filter(&["k2"])), 1);
    p2.mark_absent("k2", 2, 1000);
    let ttl_ms = ABSENT_TTL_S * 1000;
    assert!(!p2.maybe_present("k2", 1000 + ttl_ms - 1));
    assert!(p2.maybe_present("k2", 1000 + ttl_ms));
    assert_eq!(p2.absent_count(1000 + ttl_ms), 0);
    assert_eq!(Presence::next_seq(4, "x"), 5);
}

#[test]
fn cooldown_fast_fails_then_expires_or_clears() {
    let mut p = Presence::new();
    assert!(!p.in_cooldown("k1", 1000));
    p.mark_cooldown("k1", 1000, 60_000, "parent");
    assert!(p.in_cooldown("k1", 1000));
    assert!(p.in_cooldown("k1", 60_999));
    assert_eq!(p.cooldown_reason("k1", 1000), Some("parent"));
    assert!(!p.in_cooldown("k1", 61_000));
    assert_eq!(p.cooldown_reason("k1", 61_000), None);
    // Success clears cooldown.
    p.mark_cooldown("k2", 1000, 60_000, "parent");
    p.clear_cooldown("k2");
    assert!(!p.in_cooldown("k2", 1000));
    // Catalog add clears cooldown.
    p.mark_cooldown("k3", 1000, 60_000, "parent");
    p.apply_add("k3", 5);
    assert!(!p.in_cooldown("k3", 1000));
    // prune_expired removes only expired entries (k1 still active here).
    p.mark_cooldown("k4", 1000, 10, "parent");
    p.prune_expired(2000);
    assert!(!p.in_cooldown("k4", 2000));
    assert!(p.in_cooldown("k1", 2000));
    let mut p3 = Presence::new();
    p3.mark_cooldown("k5", 1000, 10, "parent");
    p3.prune_expired(2000);
    assert_eq!(p3.cooldown_count(), 0);
}

#[test]
fn cooldown_map_is_bounded() {
    let mut p = Presence::new();
    for i in 0..(KEY_COOLDOWN_CAP + 100) {
        p.mark_cooldown(&format!("k{i}"), 1000, 60_000, "local");
    }
    assert!(p.cooldown_count() <= KEY_COOLDOWN_CAP);
    assert!(p.in_cooldown(&format!("k{}", KEY_COOLDOWN_CAP + 99), 1000));
}

#[test]
fn canonical_kid_and_raw_keys_interoperate() {
    let raw = raw_for(7, 3);
    let kid = kid_for(&raw);
    let mut p = Presence::new();
    p.apply_add(&kid, 5);
    assert!(p.maybe_present(&kid, 0));
    assert!(p.maybe_present_raw(&raw, 0));
    p.apply_remove_raw(&raw, 6);
    assert!(!p.maybe_present(&kid, 0));
    assert!(!p.maybe_present_raw(&raw, 0));
    // Clear the remove tombstone before testing own-write visibility.
    p.apply_add_raw(&raw, 7);

    p.add_own_write_raw(&raw);
    assert_eq!(p.own_write_count(), 1);
    assert!(p.maybe_present(&kid, 0));
    assert!(p.maybe_present_raw(&raw, 0));
    p.apply_remove(&kid, 8);
    assert!(!p.maybe_present_raw(&raw, 0));

    p.add_pending_write(&kid);
    assert!(p.maybe_present_for_write_raw(&raw, 0));
    assert!(!p.maybe_present_raw(&raw, 0));
    p.remove_pending_write_raw(&raw);
    assert!(!p.maybe_present_for_write(&kid, 0));
    p.add_pending_write_raw(&raw);
    assert!(p.maybe_present_for_write(&kid, 0));

    p.mark_absent_raw(&raw, 10, 1000);
    assert!(p.is_absent(&kid, 1000));
    assert!(p.is_absent_raw(&raw, 1000));
    assert!(!p.maybe_present_raw(&raw, 1000));
    p.apply_add(&kid, 11);
    assert!(!p.is_absent_raw(&raw, 1000));
    assert!(p.maybe_present_raw(&raw, 1000));

    p.mark_cooldown_raw(&raw, 2000, 60_000, "rawre");
    assert!(p.in_cooldown(&kid, 2000));
    assert!(p.has_cooldown(&kid));
    assert_eq!(p.cooldown_reason(&kid, 2000), Some("rawre"));
    p.clear_cooldown(&kid);
    assert!(!p.in_cooldown_raw(&raw, 2000));
    p.mark_cooldown(&kid, 2000, 60_000, "kidre");
    assert!(p.in_cooldown_raw(&raw, 2000));
    assert!(p.has_cooldown_raw(&raw));
    p.clear_cooldown_raw(&raw);
    assert!(!p.has_cooldown(&kid));
    assert_eq!(p.cooldown_count(), 0);

    p.mark_cooldown_raw(&raw, 3000, 60_000, "x");
    p.apply_add_raw(&raw, 12);
    assert!(!p.in_cooldown_raw(&raw, 3000));
    assert!(p.maybe_present(&kid, 3000));
}

#[test]
fn noncanonical_kids_and_raw_variants_behave_and_stay_distinct() {
    let mut p = Presence::new();
    p.apply_add("k1", 1);
    assert!(p.maybe_present("k1", 0));
    // Short kid bytes live in the kid-string domain, not the raw domain.
    assert!(!p.maybe_present_raw(b"k1", 0));

    let long_kid = "x".repeat(40);
    p.apply_add(&long_kid, 1);
    assert!(p.maybe_present(&long_kid, 0));
    p.mark_cooldown(&long_kid, 1000, 5000, "r");
    assert!(p.in_cooldown(&long_kid, 1000));
    p.mark_absent(&long_kid, 2, 1000);
    assert!(p.is_absent(&long_kid, 1000));
    p.apply_remove(&long_kid, 3);
    assert!(!p.maybe_present(&long_kid, 0));

    let raw20: Vec<u8> = (0..20).collect();
    let raw64: Vec<u8> = (0..64).map(|i| i as u8).collect();
    let kid20 = kid_for(&raw20);
    let mut q = Presence::new();
    q.apply_add_raw(&raw20, 1);
    assert!(q.maybe_present_raw(&raw20, 0));
    // A non-canonical raw key and its formatted kid string are separate domains.
    assert!(!q.maybe_present(&kid20, 0));
    q.apply_add(&kid20, 2);
    assert!(q.maybe_present(&kid20, 0));
    assert_eq!(q.add_count(), 2);
    q.apply_remove_raw(&raw20, 3);
    assert!(!q.maybe_present_raw(&raw20, 0));
    assert!(q.maybe_present(&kid20, 0));
    // Same raw bytes map to the same map entry.
    q.add_own_write_raw(&raw20);
    q.add_own_write_raw(&raw20);
    assert_eq!(q.own_write_count(), 1);
    q.remove_pending_write_raw(&raw64);
    q.add_own_write_raw(&raw64);
    assert_eq!(q.own_write_count(), 2);
    assert!(q.maybe_present_for_write_raw(&raw64, 0));
    q.mark_cooldown_raw(&raw64, 1000, 60_000, "local");
    assert!(q.in_cooldown_raw(&raw64, 1000));
    q.clear_cooldown_raw(&raw64);
    assert!(!q.has_cooldown_raw(&raw64));
}

#[test]
fn snapshot_filter_matches_raw_and_kid_domains_by_kid_bytes() {
    let raw = raw_for(11, 7);
    let kid = kid_for(&raw);
    let raw20: Vec<u8> = (0..20).map(|i| i + 5).collect();
    let kid20 = kid_for(&raw20);
    let f = filter(&[&kid, &kid20, "k1"]);
    let mut p = Presence::new();
    p.apply_snapshot(10, Some(f), 3);
    assert!(p.maybe_present(&kid, 0));
    assert!(p.maybe_present_raw(&raw, 0));
    assert!(p.maybe_present("k1", 0));
    assert!(p.maybe_present_raw(&raw20, 0));

    // Own writes are cleared when the new snapshot already contains them,
    // formatted into the kid domain for raw keys and used directly for kids.
    p.add_own_write_raw(&raw);
    p.add_own_write_raw(&raw20);
    p.add_own_write("k1");
    p.add_own_write("k2");
    assert_eq!(p.own_write_count(), 4);
    p.apply_snapshot(11, Some(filter(&[&kid, &kid20, "k1"])), 3);
    assert_eq!(p.own_write_count(), 1);
    assert!(p.maybe_present("k2", 0));

    // Own writes survive a snapshot that does not contain them.
    p.apply_snapshot(12, None, 0);
    assert_eq!(p.own_write_count(), 1);

    // Adds/removes with seq <= snapshot are dropped; newer retained.
    p.apply_add_raw(&raw, 13);
    p.apply_remove_raw(&raw20, 14);
    p.apply_snapshot(13, None, 0);
    assert_eq!(p.add_count(), 0);
    assert_eq!(p.remove_count(), 1);
    p.apply_snapshot(14, None, 0);
    assert_eq!(p.remove_count(), 0);
}

#[test]
fn raw_short_and_empty_inputs_are_rejected_without_mutation() {
    let mut p = Presence::new();
    for bad in [&[][..], &[1][..], &[1, 2, 3][..]] {
        assert!(!p.maybe_present_raw(bad, 0));
        assert!(!p.maybe_present_for_write_raw(bad, 0));
        assert!(!p.is_absent_raw(bad, 0));
        assert!(!p.in_cooldown_raw(bad, 0));
        assert!(!p.has_cooldown_raw(bad));
    }
    p.apply_add_raw(&[], 1);
    p.apply_add_raw(&[1, 2, 3], 1);
    p.apply_remove_raw(&[], 1);
    p.add_own_write_raw(&[]);
    p.add_pending_write_raw(&[1, 2]);
    p.remove_pending_write_raw(&[]);
    p.mark_absent_raw(&[1, 2, 3], 1, 1000);
    p.mark_cooldown_raw(&[], 1000, 5000, "bad");
    p.clear_cooldown_raw(&[]);
    assert_eq!(p.add_count(), 0);
    assert_eq!(p.remove_count(), 0);
    assert_eq!(p.own_write_count(), 0);
    assert_eq!(p.absent_count(1000), 0);
    assert_eq!(p.cooldown_count(), 0);

    // A 4-byte raw key (empty hash) stays in the raw domain: usable through
    // raw APIs and never panics when snapshot filtering formats kid bytes.
    let four = [0u8, 0, 0, 1];
    p.apply_add_raw(&four, 1);
    assert!(p.maybe_present_raw(&four, 0));
    p.add_own_write_raw(&four);
    assert_eq!(p.own_write_count(), 1);
    p.apply_snapshot(1, Some(filter(&["other"])), 1);
    assert_eq!(p.own_write_count(), 1);
}

#[test]
fn raw_absent_prune_and_cooldown_cap_eviction() {
    let mut p = Presence::new();
    let raw = raw_for(3, 1);
    p.mark_absent_raw(&raw, 1, 1000);
    assert!(p.is_absent_raw(&raw, 1000));
    let ttl_ms = ABSENT_TTL_S * 1000;
    p.prune_expired(1000 + ttl_ms);
    assert!(!p.is_absent_raw(&raw, 1000 + ttl_ms));
    assert_eq!(p.absent_count(1000 + ttl_ms), 0);

    let mut q = Presence::new();
    for i in 0..(KEY_COOLDOWN_CAP as u32 + 100) {
        let raw = raw_for(17, i);
        q.mark_cooldown_raw(&raw, 1000, 1000 + u64::from(i), "local");
    }
    assert_eq!(q.cooldown_count(), KEY_COOLDOWN_CAP);
    let last = raw_for(17, KEY_COOLDOWN_CAP as u32 + 99);
    assert!(q.in_cooldown_raw(&last, 1000));
    assert!(q.has_cooldown_raw(&last));
    assert!(q.cooldown_reason_key(&PresKey::from_raw(&last).unwrap(), 1000) == Some("local"));
    assert!(!q.in_cooldown_raw(&raw_for(17, 0), 1000));
    q.mark_cooldown_raw(&last, 2000, 10, "short");
    q.prune_expired(2010);
    assert!(!q.has_cooldown_raw(&last));
}

#[test]
fn pres_key_layout_is_compact_and_zero_heap_for_canonical_keys() {
    assert!(std::mem::size_of::<PresKey>() <= 40);
    let raw = raw_for(1, 2);
    let kid = kid_for(&raw);
    assert!(matches!(PresKey::from_kid(&kid), PresKey::Raw(_)));
    assert!(matches!(PresKey::from_raw(&raw), Some(PresKey::Raw(_))));
    assert!(matches!(
        PresKey::from_raw(&raw[..20]),
        Some(PresKey::RawVar(_))
    ));
    assert!(matches!(PresKey::from_kid("k1"), PresKey::KidSmall(_, 2)));
    let long = "y".repeat(40);
    assert!(matches!(PresKey::from_kid(&long), PresKey::KidHeap(_)));
    assert!(PresKey::from_raw(&raw[..3]).is_none());

    // Non-canonical spellings are stored as kid strings, not canonical Raw.
    let upper = kid.to_uppercase();
    assert!(matches!(PresKey::from_kid(&upper), PresKey::KidHeap(_)));
    let extra = format!("{kid}x");
    assert!(matches!(PresKey::from_kid(&extra), PresKey::KidHeap(_)));
    let leading_zero = format!("{}-g00", &kid[..64]);
    assert!(matches!(
        PresKey::from_kid(&leading_zero),
        PresKey::KidHeap(_)
    ));

    // Canonical kid and raw key are the same HashMap key.
    let mut set = HashSet::new();
    set.insert(PresKey::from_kid(&kid));
    set.insert(PresKey::from_raw(&raw).unwrap());
    assert_eq!(set.len(), 1);

    // Raw and kid domains remain distinct even with identical bytes.
    let mut set2 = HashSet::new();
    set2.insert(PresKey::from_raw(b"k1-g").unwrap());
    set2.insert(PresKey::from_kid("k1-g"));
    assert_eq!(set2.len(), 2);
}

#[test]
fn tentative_set_replace_ttl_priority_and_cap() {
    let raw = raw_for(21, 4);
    let kid = kid_for(&raw);
    let mut p = Presence::new();
    p.set_tentative_kids([(kid.as_str(), 5000), ("k2", 0)], 1000);
    assert_eq!(p.tentative_count(), 1);
    assert!(p.is_tentative(&kid, 1000));
    assert!(p.is_tentative_raw(&raw, 1000));
    assert!(p.is_tentative(&kid, 5999));
    assert!(!p.is_tentative(&kid, 6000));
    assert!(!p.is_tentative("k2", 1000));
    assert!(!p.is_tentative_raw(&[1, 2, 3], 1000));
    // Snapshot apply keeps tentative hints until expiry/supersession.
    p.apply_snapshot(3, Some(filter(&["other"])), 1);
    assert!(p.is_tentative(&kid, 1000));
    // Replace with a different key clears the previous set.
    p.set_tentative_kids([("k3", 7000)], 1000);
    assert_eq!(p.tentative_count(), 1);
    assert!(!p.is_tentative(&kid, 1000));
    assert!(p.is_tentative("k3", 1000));
    // Expiry pruning drops only expired entries.
    p.set_tentative_kids([("short", 10), ("long", 100)], 1000);
    p.prune_expired(1009);
    assert_eq!(p.tentative_count(), 2);
    p.prune_expired(1010);
    assert_eq!(p.tentative_count(), 1);
    assert!(p.is_tentative("long", 1010));
    assert!(!p.is_tentative("short", 1010));
    // Empty list clears everything.
    p.set_tentative_kids([], 1000);
    assert_eq!(p.tentative_count(), 0);
    assert!(!p.is_tentative("long", 1000));

    // Present, removed, absent and cooldown states take priority.
    p.set_tentative_kids([("k1", 5000)], 1000);
    p.apply_add("k1", 1);
    assert_eq!(p.tentative_count(), 0);
    p.set_tentative_kids([("k1", 5000)], 1000);
    assert!(!p.is_tentative("k1", 1000));
    p.apply_remove("k1", 2);
    assert_eq!(p.tentative_count(), 0);
    p.set_tentative_kids([("k1", 5000)], 1000);
    assert!(!p.is_tentative("k1", 1000));
    p.apply_add("k4", 3);
    p.set_tentative_kids([("k4", 5000)], 1000);
    assert!(!p.is_tentative("k4", 1000));
    p.mark_absent("k5", 4, 1000);
    p.set_tentative_kids([("k5", 5000)], 1000);
    assert!(!p.is_tentative("k5", 1000));
    p.mark_cooldown("k6", 1000, 60_000, "local");
    p.set_tentative_kids([("k6", 5000)], 1000);
    assert!(!p.is_tentative("k6", 1000));
    p.clear_cooldown("k6");
    assert!(p.is_tentative("k6", 1000));
    p.reset();
    assert_eq!(p.tentative_count(), 0);

    // Stable cap: entries past the cap are ignored in input order.
    let mut q = Presence::new();
    let kids: Vec<String> = (0..TENTATIVE_CAP + 2).map(|i| format!("t{i}")).collect();
    q.set_tentative_kids(kids.iter().map(|s| (s.as_str(), 1000)), 100);
    assert_eq!(q.tentative_count(), TENTATIVE_CAP);
    assert!(q.is_tentative("t0", 100));
    assert!(q.is_tentative(&format!("t{}", TENTATIVE_CAP - 1), 100));
    assert!(!q.is_tentative(&format!("t{}", TENTATIVE_CAP), 100));
}

#[test]
fn report_access_key_roundtrips_to_kid_string() {
    let mut raw = vec![0xabu8; 32];
    raw.extend_from_slice(&7u32.to_be_bytes());
    let pk = PresKey::from_raw_bytes(&raw).unwrap();
    assert!(matches!(pk, PresKey::Raw(_)));
    let kid = key_id_from_offload(&raw).unwrap();
    assert_eq!(pk.to_kid_string(), kid);
    assert_eq!(pk.with_kid_str(|s| s.to_string()), kid);
    // Short keys (<4 bytes) are rejected; GET success keys are canonical
    // 36-byte offload keys so this path only guards the API contract.
    assert!(PresKey::from_raw_bytes(&raw[..3]).is_none());
    // Non-canonical raw lengths still format like key_id_from_offload.
    let short = vec![1u8, 2, 3, 4, 5];
    let ps = PresKey::from_raw_bytes(&short).unwrap();
    assert!(matches!(ps, PresKey::RawVar(_)));
    assert_eq!(ps.to_kid_string(), key_id_from_offload(&short).unwrap());
}
