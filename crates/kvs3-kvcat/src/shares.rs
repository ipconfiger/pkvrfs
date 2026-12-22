/// Weighted max-min fair allocation of a shared capacity.
pub fn weighted_max_min(demands: &[f64], weights: &[f64], cap: f64) -> Vec<f64> {
    let n = demands.len();
    if n == 0 {
        return vec![];
    }
    let w: Vec<f64> = (0..n)
        .map(|i| weights.get(i).copied().unwrap_or(0.0).max(0.0))
        .collect();
    let d: Vec<f64> = (0..n).map(|i| demands[i].max(0.0)).collect();
    let mut out = vec![0.0; n];
    if cap <= 0.0 {
        return out;
    }
    let eligible_demand: f64 = (0..n).filter(|&i| w[i] > 0.0).map(|i| d[i]).sum();
    if eligible_demand <= cap {
        for i in 0..n {
            out[i] = if w[i] > 0.0 { d[i] } else { 0.0 };
        }
        return out;
    }
    let total_weight: f64 = w.iter().sum();
    if total_weight <= 0.0 {
        return out;
    }
    let mut lo = 0.0f64;
    let min_w = w
        .iter()
        .filter(|v| **v > 0.0)
        .cloned()
        .fold(f64::INFINITY, f64::min);
    let mut hi = cap / min_w;
    for _ in 0..100 {
        let mid = (lo + hi) / 2.0;
        let sum: f64 = (0..n)
            .map(|i| {
                if w[i] > 0.0 {
                    d[i].min(w[i] * mid)
                } else {
                    0.0
                }
            })
            .sum();
        if sum > cap {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let theta = lo;
    for i in 0..n {
        out[i] = if w[i] > 0.0 {
            d[i].min(w[i] * theta)
        } else {
            0.0
        };
    }
    // Clamp tiny floating excess.
    let total: f64 = out.iter().sum();
    if total > cap && total > 0.0 {
        let scale = cap / total;
        for v in out.iter_mut() {
            *v *= scale;
        }
    }
    out
}

/// Read shares weighted by each instance's reported read demand.
///
/// Only instances with positive demand participate. Grants are proportional to
/// demand (via demand-derived weights) with a floor on the weights derived from
/// the EMA so a low/zero EMA sample cannot starve an instance; each grant is
/// still capped by the instance's actual demand so idle capacity is not wasted.
/// Returns zero for instances with zero demand or zero weight.
pub fn read_demand_shares(
    demands: &[f64],
    emas: &[f64],
    weights: &[f64],
    cap: f64,
    floor_ratio: f64,
) -> Vec<f64> {
    let n = demands.len();
    if n == 0 {
        return vec![];
    }
    let d: Vec<f64> = demands.iter().map(|v| v.max(0.0)).collect();
    let w0: Vec<f64> = (0..n)
        .map(|i| weights.get(i).copied().unwrap_or(0.0).max(0.0))
        .collect();
    let active: Vec<usize> = (0..n).filter(|&i| d[i] > 0.0 && w0[i] > 0.0).collect();
    let mut out = vec![0.0; n];
    if cap <= 0.0 || active.is_empty() {
        return out;
    }
    let total_demand: f64 = active.iter().map(|&i| d[i]).sum();
    if total_demand <= cap {
        for i in active {
            out[i] = d[i];
        }
        return out;
    }
    // Demand-derived weights, smoothed by the per-instance EMA. A floor on the
    // weight (fraction of the active mean) prevents starvation when the EMA is
    // noisy or lags behind a sudden demand increase.
    let mut base: Vec<f64> = vec![0.0; n];
    for &i in &active {
        let ema = emas.get(i).copied().unwrap_or(0.0).max(0.0);
        base[i] = d[i].max(ema).max(d[i] * 0.01) * w0[i];
    }
    let mean = active.iter().map(|&i| base[i]).sum::<f64>() / active.len() as f64;
    let floor = mean * floor_ratio.max(0.0);
    let w: Vec<f64> = (0..n)
        .map(|i| {
            if active.contains(&i) {
                base[i].max(floor).max(f64::EPSILON)
            } else {
                0.0
            }
        })
        .collect();
    let grants = weighted_max_min(&d, &w, cap);
    for &i in &active {
        out[i] = grants[i].min(d[i]);
    }
    // If demand caps left capacity unused despite total_demand > cap (possible
    // with very skewed demands), redistribute the remainder proportionally once.
    let used: f64 = out.iter().sum();
    if used < cap - 1e-9 {
        let mut remaining = cap - used;
        for _ in 0..8 {
            if remaining <= 1e-9 {
                break;
            }
            let room: f64 = active.iter().map(|&i| (d[i] - out[i]).max(0.0)).sum();
            if room <= 0.0 {
                break;
            }
            let take = remaining.min(room);
            let mut added = 0.0;
            for &i in &active {
                let r = (d[i] - out[i]).max(0.0);
                if r > 0.0 {
                    let a = take * r / room;
                    out[i] += a;
                    added += a;
                }
            }
            remaining -= added;
            if added <= 1e-12 {
                break;
            }
        }
    }
    out
}

/// Jain fairness index; returns 1.0 for an all-zero vector.
pub fn jain(values: &[f64]) -> f64 {
    let n = values.len();
    if n == 0 {
        return 1.0;
    }
    let sum: f64 = values.iter().sum();
    let sq: f64 = values.iter().map(|v| v * v).sum();
    if sq <= 0.0 {
        return 1.0;
    }
    (sum * sum) / ((n as f64) * sq)
}

#[cfg(test)]
mod tests {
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
}
