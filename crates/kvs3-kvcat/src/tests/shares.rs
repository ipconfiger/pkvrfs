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
