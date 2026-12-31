use super::*;

fn approx(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-3, "{a} != {b}");
}

#[test]
fn demand_below_share_gets_full_demand() {
    let g = weighted_max_min(&[1.0, 2.0, 0.0], &[1.0, 1.0, 1.0], 10.0);
    approx(g[0], 1.0);
    approx(g[1], 2.0);
    approx(g[2], 0.0);
}

#[test]
fn weighted_cap_is_shared_fairly() {
    // Equal weights, each demands 10, cap 10 -> 5 each.
    let g = weighted_max_min(&[10.0, 10.0], &[1.0, 1.0], 10.0);
    approx(g[0], 5.0);
    approx(g[1], 5.0);
    assert!((jain(&g) - 1.0).abs() < 1e-6);
    // Weights 3:1 cap 8 -> 6 and 2.
    let g = weighted_max_min(&[100.0, 100.0], &[3.0, 1.0], 8.0);
    approx(g[0], 6.0);
    approx(g[1], 2.0);
    // One instance demand below its share, rest gets remaining.
    let g = weighted_max_min(&[1.0, 100.0], &[1.0, 1.0], 10.0);
    approx(g[0], 1.0);
    approx(g[1], 9.0);
}

#[test]
fn zero_weights_and_degenerate_cases() {
    let g = weighted_max_min(&[5.0, 5.0], &[0.0, 0.0], 10.0);
    assert_eq!(g, vec![0.0, 0.0]);
    let g = weighted_max_min(&[5.0, 5.0], &[0.0, 1.0], 10.0);
    assert_eq!(g, vec![0.0, 5.0]);
    assert_eq!(weighted_max_min(&[], &[], 10.0), Vec::<f64>::new());
    assert_eq!(weighted_max_min(&[1.0], &[1.0], 0.0), vec![0.0]);
    // Missing weight treated as 0; negative demand clamped to 0.
    let g = weighted_max_min(&[-5.0, 4.0], &[1.0], 3.0);
    approx(g[0], 0.0);
    approx(g[1], 0.0);
    let g = weighted_max_min(&[-5.0, 4.0], &[1.0, 1.0], 3.0);
    approx(g[0], 0.0);
    approx(g[1], 3.0);
    let g = weighted_max_min(&[0.0, 1.0], &[1.0, 1.0], 1.0);
    approx(g[0], 0.0);
    approx(g[1], 1.0);
    let g = weighted_max_min(&[0.0, 10.0], &[1.0, 1.0], 1.0);
    approx(g[0], 0.0);
    approx(g[1], 1.0);
    let g = weighted_max_min(&[10.0, 10.0], &[1.0, 1.0], 100.0);
    approx(g[0], 10.0);
    let g = weighted_max_min(&[10.0, 10.0], &[1.0, 1.0], 2.0);
    approx(g[0] + g[1], 2.0);
}

#[test]
fn jain_cases() {
    assert_eq!(jain(&[]), 1.0);
    assert_eq!(jain(&[0.0, 0.0]), 1.0);
    let j = jain(&[1.0, 0.0]);
    approx(j, 0.5);
    let j = jain(&[1.0, 2.0, 3.0]);
    approx(j, (36.0) / (3.0 * 14.0));
}
#[test]
fn read_shares_proportional_and_anti_starve() {
    // Idle: everyone gets full demand when total demand fits.
    let g = read_demand_shares(
        &[1.0, 2.0, 0.0],
        &[1.0, 2.0, 0.0],
        &[1.0, 1.0, 1.0],
        10.0,
        0.1,
    );
    approx(g[0], 1.0);
    approx(g[1], 2.0);
    approx(g[2], 0.0);
    // Saturated demands share proportionally to demand rather than link/N.
    let g = read_demand_shares(&[9.0, 1.0], &[9.0, 1.0], &[1.0, 1.0], 10.0, 0.1);
    assert!(g[0] > g[1] * 5.0, "{g:?}");
    approx(g[0], 9.0);
    approx(g[1], 1.0);
    // Saturated equal demands still split proportionally to link.
    let g = read_demand_shares(&[20.0, 20.0], &[20.0, 20.0], &[1.0, 1.0], 10.0, 0.1);
    approx(g[0], 5.0);
    approx(g[1], 5.0);
    // A starving EMA does not get zero when demand is present, but is capped by demand.
    let g = read_demand_shares(&[5.0, 100.0], &[0.0, 100.0], &[1.0, 1.0], 50.0, 0.1);
    assert!(g[0] > 0.0);
    assert!(g[0] <= 5.0 + 1e-6);
    assert!((g[0] + g[1] - 50.0).abs() < 1e-3);
    // Zero weight -> no share.
    let g = read_demand_shares(&[5.0, 5.0], &[5.0, 5.0], &[0.0, 1.0], 10.0, 0.1);
    approx(g[0], 0.0);
    approx(g[1], 5.0);
    assert_eq!(
        read_demand_shares(&[], &[], &[], 10.0, 0.1),
        Vec::<f64>::new()
    );
}

#[test]
fn read_offers_matches_bisection_small() {
    let d = [10.0, 0.0, 30.0, 5.0];
    let w = [1.0, 1.0, 2.0, 0.5];
    let cap = 20.0;
    let offers = read_offers(&d, &w, cap);
    // Reference: each i has infinite demand, solve water level by bisection.
    for i in 0..d.len() {
        let f = |theta: f64| -> f64 {
            let mut sum = 0.0;
            for j in 0..d.len() {
                if j == i {
                    sum += w[j] * theta;
                } else {
                    sum += d[j].min(w[j] * theta);
                }
            }
            sum
        };
        let (mut lo, mut hi) = (0.0f64, cap / w[i]);
        for _ in 0..200 {
            let mid = (lo + hi) / 2.0;
            if f(mid) > cap {
                hi = mid
            } else {
                lo = mid
            }
        }
        let expect = w[i] * lo;
        assert!(
            (offers[i] - expect).abs() < 1e-7,
            "{i}: {} vs {expect}",
            offers[i]
        );
    }
}

#[test]
fn read_offers_full_and_idle_properties() {
    let mut d = vec![0.0; 8];
    d[3] = 50e9;
    let w = vec![1.0; 8];
    let o = read_offers(&d, &w, 11.5e9);
    approx(o[3], 11.5e9);
    let d2 = vec![50e9; 4];
    let o2 = read_offers(&d2, &[1.0; 4], 11.5e9);
    for v in &o2 {
        approx(*v, 11.5e9 / 4.0);
    }
    assert!(o2.iter().sum::<f64>() <= 11.5e9 + 1.0);
}

#[test]
fn alloc_floor_and_fair_remainder() {
    assert_eq!(alloc(&[], 10), Vec::<u32>::new());
    assert_eq!(alloc(&[5, 5], 0), vec![0, 0]);
    assert_eq!(alloc(&[5, 5, 0], 10), vec![5, 5, 0]);
    assert_eq!(alloc(&[10, 10], 3), vec![2, 1]);
    let r = alloc(&[100, 1, 100], 10);
    assert!(r[1] == 1);
    assert_eq!(r.iter().sum::<u32>(), 10);
    assert!((r[0] as i32 - r[2] as i32).abs() <= 1);
}

#[test]
fn arbiter_permits_cap_and_ledger_bounds() {
    let cfg = ArbCfg {
        link: 10.0,
        write_rate: 5.0,
        get_total: 56,
        put_total: 28,
    };
    let mut a = Arbiter::new(cfg);
    let hb = |id: &str, seq: u64, held: Option<u32>, cap: Option<u32>, backlog: u64| HbIn {
        id: id.into(),
        ns: "n".into(),
        boot: "b".into(),
        hb_seq: seq,
        row_bytes: 1024,
        demand: 100.0,
        write_demand: 0.0,
        read_weight: 1.0,
        write_weight: 1.0,
        read_used: 0.0,
        read_backlog: backlog,
        put_backlog: 0,
        tentative_waiters: 0,
        get_held: held,
        get_cap: cap,
        put_held: held.map(|h| h.min(28)),
        put_cap: cap.map(|c| c.min(28)),
        timeline: 0,
    };
    let o1 = a.on_heartbeat(&hb("i1", 1, Some(0), Some(56), 100_000), 1000);
    assert_eq!(o1.get_permits, Some(56));
    let o2 = a.on_heartbeat(&hb("i2", 1, Some(0), Some(56), 100_000), 1001);
    // sum of grants must stay <= 56
    let g1 = a.members["i1"].last_get_give.unwrap();
    let g2 = o2.get_permits.unwrap();
    assert!(g1 + g2 <= 56, "{g1}+{g2}");
    assert!(o1.read_offer > 0.0 && o2.read_offer > 0.0);
    // Stale heartbeat does not change the ledger.
    let before = a.members["i1"].get.committed;
    let _ = a.on_heartbeat(&hb("i1", 1, Some(50), Some(56), 100_000), 1100);
    assert_eq!(a.members["i1"].get.committed, before);
    // Shrink is immediate; held bound is respected.
    let o3 = a.on_heartbeat(&hb("i2", 2, Some(2), Some(2), 100_000), 1200);
    assert_eq!(o3.get_permits, Some(2));
}

#[test]
fn arbiter_rotation_over_28_readers() {
    let cfg = ArbCfg {
        link: 10.0,
        write_rate: 5.0,
        get_total: 56,
        put_total: 28,
    };
    let mut a = Arbiter::new(cfg);
    for i in 0..30u32 {
        let hb = HbIn {
            id: format!("i{i}"),
            ns: "n".into(),
            boot: "b".into(),
            hb_seq: 1,
            row_bytes: 1024,
            demand: 1.0,
            write_demand: 0.0,
            read_weight: 1.0,
            write_weight: 1.0,
            read_used: 0.0,
            read_backlog: 100_000,
            put_backlog: 0,
            tentative_waiters: 0,
            get_held: Some(0),
            get_cap: Some(56),
            put_held: Some(0),
            put_cap: Some(28),
            timeline: 0,
        };
        a.on_heartbeat(&hb, 1000);
    }
    let gives: Vec<u32> = (0..30)
        .map(|i| a.members[&format!("i{i}")].last_get_give.unwrap())
        .collect();
    let nz = gives.iter().filter(|&&g| g == 2).count();
    let zero = gives.iter().filter(|&&g| g == 0).count();
    assert_eq!(nz, 28);
    assert_eq!(zero, 2);
}

#[test]
fn hier_share_respects_floors_and_cap() {
    let out = hier_share(
        &[100.0, 100.0, 100.0],
        &[1.0, 1.0, 1.0],
        &[0.1, 0.05, 0.05],
        100.0,
    );
    assert!(out.iter().sum::<f64>() <= 100.0 + 1e-6);
    assert!(out[0] >= 10.0 && out[1] >= 5.0 && out[2] >= 5.0);
    // Idle buckets do not waste capacity.
    let out2 = hier_share(&[0.0, 100.0], &[1.0, 1.0], &[0.1, 0.1], 100.0);
    approx(out2[0], 0.0);
    approx(out2[1], 100.0);
    assert_eq!(hier_share(&[], &[], &[], 10.0), Vec::<f64>::new());
}

#[test]
fn arbiter_put_permits_recover_after_idle_zero_grant() {
    let cfg = ArbCfg {
        link: 10.0,
        write_rate: 5.0,
        get_total: 56,
        put_total: 28,
    };
    let mut a = Arbiter::new(cfg);
    let mut hb = HbIn {
        id: "i1".into(),
        ns: "n".into(),
        boot: "b".into(),
        hb_seq: 1,
        row_bytes: 1024,
        demand: 0.0,
        write_demand: 0.0,
        read_weight: 1.0,
        write_weight: 1.0,
        read_used: 0.0,
        read_backlog: 0,
        put_backlog: 0,
        tentative_waiters: 0,
        get_held: Some(0),
        get_cap: Some(8),
        put_held: Some(0),
        put_cap: Some(2),
        timeline: 0,
    };
    let o = a.on_heartbeat(&hb, 1000);
    assert_eq!(o.put_permits, Some(0));
    // A store arrives: the cap stays 2 (never the returned grant), so kvcat
    // must grant permits instead of deadlocking at zero.
    hb.hb_seq = 2;
    hb.put_backlog = 100_000;
    let o = a.on_heartbeat(&hb, 1100);
    assert_eq!(o.put_permits, Some(2));

    // get_total=0 disables get permits only; put permits still work.
    let cfg_get0 = ArbCfg {
        link: 10.0,
        write_rate: 5.0,
        get_total: 0,
        put_total: 28,
    };
    let mut a0 = Arbiter::new(cfg_get0);
    let mut h0 = hb.clone();
    h0.hb_seq = 1;
    h0.put_backlog = 100_000;
    h0.put_held = Some(0);
    h0.put_cap = Some(28);
    let o0 = a0.on_heartbeat(&h0, 1200);
    assert_eq!(o0.get_permits, None, "get_total=0 disables get permits");
    assert_eq!(o0.put_permits, Some(28));
}
