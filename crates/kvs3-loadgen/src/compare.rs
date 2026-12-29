//! compare: compare two recorded kvcat load profiles per route. A load is
//! trusted only when request proportion, request rate and median payload size
//! are each within 10% of the recorded baseline.

use std::collections::{BTreeMap, BTreeSet};

use crate::record::Profile;

#[derive(Debug, Clone)]
struct RouteStats {
    count: u64,
    proportion: f64,
    rate: f64,
    body_median: f64,
}

fn median(mut xs: Vec<f64>) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = xs.len();
    if n % 2 == 1 {
        xs[n / 2]
    } else {
        (xs[n / 2 - 1] + xs[n / 2]) / 2.0
    }
}

fn stats(profile: &Profile) -> BTreeMap<String, RouteStats> {
    let mut by_route: BTreeMap<String, Vec<(u64, u64)>> = BTreeMap::new();
    for e in &profile.entries {
        by_route
            .entry(e.route.clone())
            .or_default()
            .push((e.req_bytes, e.resp_bytes));
    }
    let total: u64 = profile.entries.len() as u64;
    let duration = if profile.duration_s > 0.0 {
        profile.duration_s
    } else {
        let min_t = profile
            .entries
            .iter()
            .map(|e| e.started_ms)
            .min()
            .unwrap_or(0);
        let max_t = profile
            .entries
            .iter()
            .map(|e| e.started_ms)
            .max()
            .unwrap_or(0);
        ((max_t.saturating_sub(min_t)) as f64 / 1000.0).max(0.001)
    };
    let mut out = BTreeMap::new();
    for (route, sizes) in by_route {
        let count = sizes.len() as u64;
        let body_median = median(
            sizes
                .into_iter()
                .map(|(a, b)| a as f64 + b as f64)
                .collect(),
        );
        out.insert(
            route,
            RouteStats {
                count,
                proportion: if total > 0 {
                    count as f64 / total as f64
                } else {
                    0.0
                },
                rate: count as f64 / duration,
                body_median,
            },
        );
    }
    out
}

fn rel_diff(base: f64, cand: f64) -> f64 {
    if base.abs() < 1e-12 {
        if cand.abs() < 1e-12 {
            0.0
        } else {
            1.0
        }
    } else {
        (cand - base).abs() / base.abs()
    }
}

pub fn compare_profiles(base: &Profile, cand: &Profile) -> serde_json::Value {
    let b = stats(base);
    let c = stats(cand);
    let mut routes: BTreeSet<String> = BTreeSet::new();
    routes.extend(b.keys().cloned());
    routes.extend(c.keys().cloned());
    let mut rows = Vec::new();
    let mut all_pass = true;
    for route in routes {
        let zero = RouteStats {
            count: 0,
            proportion: 0.0,
            rate: 0.0,
            body_median: 0.0,
        };
        let bs = b.get(&route).unwrap_or(&zero);
        let cs = c.get(&route).unwrap_or(&zero);
        let d_prop = rel_diff(bs.proportion, cs.proportion);
        let d_rate = rel_diff(bs.rate, cs.rate);
        let d_body = rel_diff(bs.body_median, cs.body_median);
        let pass = d_prop <= 0.10 && d_rate <= 0.10 && d_body <= 0.10;
        if !pass {
            all_pass = false;
        }
        rows.push(serde_json::json!({
            "route": route,
            "base": {
                "count": bs.count,
                "proportion": bs.proportion,
                "rate_per_s": bs.rate,
                "body_median_bytes": bs.body_median,
            },
            "candidate": {
                "count": cs.count,
                "proportion": cs.proportion,
                "rate_per_s": cs.rate,
                "body_median_bytes": cs.body_median,
            },
            "diff": {
                "proportion": d_prop,
                "rate": d_rate,
                "body_median": d_body,
            },
            "pass": pass,
        }));
    }
    serde_json::json!({
        "schema": "kvs3-compare/1",
        "pass": all_pass,
        "baseline_entries": base.entries.len(),
        "candidate_entries": cand.entries.len(),
        "limit": 0.10,
        "routes": rows,
    })
}

pub fn run_cli(args: &[String]) -> i32 {
    let mut base_path: Option<String> = None;
    let mut cand_path: Option<String> = None;
    let mut out: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--baseline" => {
                i += 1;
                base_path = args.get(i).cloned();
            }
            "--candidate" => {
                i += 1;
                cand_path = args.get(i).cloned();
            }
            "--out" => {
                i += 1;
                out = args.get(i).cloned();
            }
            other if base_path.is_none() && !other.starts_with("--") => {
                base_path = Some(other.to_string());
            }
            other if cand_path.is_none() && !other.starts_with("--") => {
                cand_path = Some(other.to_string());
            }
            other => {
                eprintln!("compare: unknown argument {other}");
                return 2;
            }
        }
        i += 1;
    }
    let (Some(bp), Some(cp)) = (base_path, cand_path) else {
        eprintln!("compare: usage --baseline A.json --candidate B.json [--out result.json]");
        return 2;
    };
    let read = |p: &str| -> Result<Profile, String> {
        let data = std::fs::read(p).map_err(|e| format!("read {p}: {e}"))?;
        serde_json::from_slice(&data).map_err(|e| format!("parse {p}: {e}"))
    };
    let base = match read(&bp) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("compare: {e}");
            return 2;
        }
    };
    let cand = match read(&cp) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("compare: {e}");
            return 2;
        }
    };
    let result = compare_profiles(&base, &cand);
    let text = serde_json::to_string_pretty(&result).unwrap_or_else(|_| "{}".into());
    if let Some(path) = out {
        if let Err(e) = std::fs::write(&path, &text) {
            eprintln!("compare: write {path}: {e}");
            return 2;
        }
    } else {
        println!("{text}");
    }
    if result
        .get("pass")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::RecordEntry;

    fn profile(entries: Vec<RecordEntry>, duration_s: f64) -> Profile {
        Profile {
            schema: "kvs3-profile/1".into(),
            started_at_ms: 1,
            duration_s,
            entries,
        }
    }

    fn e(route: &str, req: u64, resp: u64) -> RecordEntry {
        RecordEntry {
            started_ms: 1,
            route: route.into(),
            method: "GET".into(),
            req_bytes: req,
            resp_bytes: resp,
            status: 200,
            duration_us: 10,
        }
    }

    #[test]
    fn identical_profiles_pass_and_drift_fails() {
        let p = profile(vec![e("/a", 0, 10), e("/b", 4, 20)], 2.0);
        let r = compare_profiles(&p, &p);
        assert_eq!(r["pass"], true);
        let mut changed = p.clone();
        changed.entries = vec![e("/a", 0, 100), e("/b", 4, 20)];
        let r = compare_profiles(&p, &changed);
        assert_eq!(r["pass"], false);
    }
}
