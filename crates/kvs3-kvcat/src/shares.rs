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
}
