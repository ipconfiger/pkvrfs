use super::*;

fn keys(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn grant_ttl_clamp_reclaim_and_release() {
    let mut ct = ClaimTable::new();
    let r = ct.grant_full(
        "a",
        "b1",
        &keys(&["k1", "k2"]),
        9999,
        10_000,
        |_| None,
        1000,
    );
    assert_eq!(r, vec!["granted", "granted"]);
    let b = ct.batches.values().next().unwrap();
    assert_eq!(b.exp_ms, 1000 + 600_000, "ttl clamped to 600 s");
    let _ = b;
    // Same owner re-claim clears the old batch bit.
    let r = ct.grant_full("a", "b1", &keys(&["k1"]), 0, 0, |_| None, 2000);
    assert_eq!(r, vec!["granted"]);
    assert!(ct.batches.values().any(|b| b.exp_ms == 2000 + 1000));
    assert_eq!(ct.open_count(), 2, "k1 moved, k2 remains open");
    // Another owner sees busy.
    let r = ct.grant_full("b", "b2", &keys(&["k1"]), 60, 0, |_| None, 2100);
    assert_eq!(r, vec!["busy"]);
    // Release only affects own keys.
    assert_eq!(ct.release("b", &keys(&["k1"])), 0);
    assert_eq!(ct.release("a", &keys(&["k1"])), 1);
    assert_eq!(ct.open_count(), 1);
    // Publish clears open bit.
    assert!(ct.on_published("k2"));
    assert!(!ct.on_published("k2"));
    assert_eq!(ct.open_count(), 0);
}

#[test]
fn duplicate_claim_keys_do_not_leak_open_bits() {
    let mut ct = ClaimTable::new();
    let r = ct.grant_full("a", "b1", &keys(&["k1", "k1", "k1"]), 60, 0, |_| None, 1000);
    assert_eq!(r, vec!["granted"]);
    assert_eq!(ct.open_count(), 1);
    assert!(!ct.tentative_segments(1000, 100).is_empty());
    assert!(ct.on_published("k1"));
    assert_eq!(ct.open_count(), 0);
    assert!(ct.tentative_segments(1000, 100).is_empty());

    // Same for release and expire.
    ct.grant_full("a", "b1", &keys(&["k2", "k2"]), 60, 0, |_| None, 1000);
    assert_eq!(ct.open_count(), 1);
    assert_eq!(ct.release("a", &keys(&["k2"])), 1);
    assert_eq!(ct.open_count(), 0);
    ct.grant_full("a", "b1", &keys(&["k3", "k3"]), 1, 0, |_| None, 1000);
    assert_eq!(ct.expire(2000), 1);
    assert_eq!(ct.open_count(), 0);
    assert!(ct.tentative_segments(1000, 100).is_empty());
}

#[test]
fn revoke_expire_and_present_verdict() {
    let mut ct = ClaimTable::new();
    let r = ct.grant_full("a", "boot1", &keys(&["k1"]), 60, 0, |_| None, 1000);
    assert_eq!(r, vec!["granted"]);
    let r = ct.grant_full(
        "a",
        "boot1",
        &keys(&["k2"]),
        60,
        0,
        |k| {
            if k == "k2" {
                Some("exists")
            } else {
                None
            }
        },
        1000,
    );
    assert_eq!(r, vec!["exists"]);
    // Wrong boot does not revoke.
    assert_eq!(ct.revoke("a", Some("other")), 0);
    assert_eq!(ct.revoke("a", Some("boot1")), 1);
    assert_eq!(ct.open_count(), 0);
    ct.grant_full("c", "b", &keys(&["k3"]), 1, 0, |_| None, 1000);
    assert_eq!(ct.expire(1500), 0);
    assert_eq!(ct.expire(2000), 1);
    // Lost-writer reaper revokes after 4 s.
    ct.grant_full("d", "b", &keys(&["k4"]), 60, 0, |_| None, 1000);
    assert_eq!(ct.revoke_dead(4000, 4000, |owner| owner == "d"), 0);
    assert_eq!(ct.revoke_dead(5000, 4000, |owner| owner == "d"), 1);
}

#[test]
fn segments_split_groups_and_eta_decreases() {
    let mut ct = ClaimTable::new();
    let ks = keys(&["aa-g0", "bb-g0", "cc-g1", "dd-g1", "ee-g0"]);
    let r = ct.grant_full(
        "owner-x",
        "b",
        &ks,
        60,
        10_000,
        |k| {
            if k == "dd-g1" {
                Some("exists")
            } else {
                None
            }
        },
        1000,
    );
    assert_eq!(
        r,
        vec!["granted", "granted", "granted", "exists", "granted"]
    );
    let segs = ct.tentative_segments(1000, 100);
    // aa/bb contiguous group g0 -> one segment; cc g1 alone; ee g0 alone
    // (dd was not granted so it breaks the run).
    assert_eq!(segs.len(), 3);
    let by_key: std::collections::HashMap<_, _> =
        segs.iter().map(|s| (s.key.as_str(), s)).collect();
    assert_eq!(by_key["aa-g0"].rows, 2);
    assert_eq!(by_key["aa-g0"].owner16.len(), 16);
    assert_eq!(by_key["cc-g1"].rows, 1);
    assert_eq!(by_key["ee-g0"].rows, 1);
    let e1 = by_key["aa-g0"].eta_ms;
    let s2 = ct.tentative_segments(1500, 100);
    let e2 = s2.iter().find(|s| s.key == "aa-g0").unwrap().eta_ms;
    assert!(e1 > e2, "eta must shrink as time advances: {e1} -> {e2}");
    // After the scheduled time expires the estimate grows again.
    let s3 = ct.tentative_segments(6500, 100);
    assert!(s3.iter().find(|s| s.key == "aa-g0").unwrap().eta_ms > e2);
}
