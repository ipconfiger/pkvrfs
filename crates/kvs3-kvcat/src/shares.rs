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

/// Two-level bucket allocation (AV-08): guarantee each bucket its protected
/// min_share of `cap`, then split the remainder by weight max-min. Work
/// conserving; requires `sum(min_share) <= 1`.
pub fn hier_share(d: &[f64], w: &[f64], min: &[f64], cap: f64) -> Vec<f64> {
    let n = d.len();
    if n == 0 || cap <= 0.0 {
        return vec![0.0; n];
    }
    let dd: Vec<f64> = (0..n).map(|i| d[i].max(0.0)).collect();
    let ff: Vec<f64> = (0..n)
        .map(|i| dd[i].min(min.get(i).copied().unwrap_or(0.0).max(0.0) * cap))
        .collect();
    let used: f64 = ff.iter().sum();
    let rest = (cap - used).max(0.0);
    let residual: Vec<f64> = (0..n).map(|i| (dd[i] - ff[i]).max(0.0)).collect();
    let extra = weighted_max_min(&residual, w, rest);
    let mut out = vec![0.0; n];
    for i in 0..n {
        out[i] = ff[i] + extra.get(i).copied().unwrap_or(0.0);
    }
    let total: f64 = out.iter().sum();
    if total > cap && total > 0.0 {
        let scale = cap / total;
        for v in &mut out {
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
#[path = "tests/shares.rs"]
mod tests;

/// Weighted max-min read offer per instance (DP-07, ADR-04).
///
/// Assumes instance `i`'s demand is infinite while every other instance keeps
/// its reported demand `d`, under weights `w` and fleet capacity `cap`.
/// The breakpoints `t_j = d_j / w_j` are sorted once; the water-level
/// function `f_i(theta)` is monotone, so each instance is solved by binary
/// search in O(N log N) total.
pub fn read_offers(d: &[f64], w: &[f64], cap: f64) -> Vec<f64> {
    let n = d.len();
    let mut out = vec![0.0; n];
    if n == 0 || cap <= 0.0 {
        return out;
    }
    let ww: Vec<f64> = (0..n)
        .map(|i| w.get(i).copied().unwrap_or(0.0).max(0.0))
        .collect();
    let dd: Vec<f64> = (0..n).map(|i| d[i].max(0.0)).collect();
    let mut idx: Vec<usize> = (0..n).filter(|&i| ww[i] > 0.0).collect();
    if idx.is_empty() {
        return out;
    }
    idx.sort_by(|&a, &b| (dd[a] / ww[a]).total_cmp(&(dd[b] / ww[b])));
    let m = idx.len();
    let t: Vec<f64> = idx.iter().map(|&i| dd[i] / ww[i]).collect();
    let mut pd = vec![0.0f64; m + 1];
    let mut sw = vec![0.0f64; m + 1];
    for k in 0..m {
        pd[k + 1] = pd[k] + dd[idx[k]];
    }
    for k in (0..m).rev() {
        sw[k] = sw[k + 1] + ww[idx[k]];
    }
    for (p, &i) in idx.iter().enumerate() {
        let f = |k: usize| pd[k] + t[k] * sw[k] + (ww[i] * t[k] - dd[i]).max(0.0);
        let (mut k, mut hi) = (0usize, m);
        while k < hi {
            let mid = (k + hi) / 2;
            if f(mid) > cap {
                hi = mid;
            } else {
                k = mid + 1;
            }
        }
        let denom_left = sw[k] + ww[i];
        let denom_right = sw[k];
        let theta = if p < k {
            if denom_left > 0.0 {
                (cap - pd[k] + dd[i]) / denom_left
            } else {
                0.0
            }
        } else if denom_right > 0.0 {
            (cap - pd[k]) / denom_right
        } else {
            0.0
        };
        out[i] = ww[i] * theta.max(0.0);
    }
    out
}

/// Integer max-min allocation of `budget` permits (DP-07).
///
/// Every backlogged instance (`need > 0`) first receives `min(need, 2)`
/// permits; remaining permits are shared max-min until each reaches `need`.
/// The returned vector sums to at most `budget`.
pub fn alloc(needs: &[u32], budget: u32) -> Vec<u32> {
    let n = needs.len();
    let mut out = vec![0u32; n];
    if n == 0 || budget == 0 {
        return out;
    }
    let mut remaining = budget;
    // Floor of up to 2 for each backlogged reader, round-robin so low-index
    // readers do not absorb a starved budget.
    for _pass in 0..2 {
        for i in 0..n {
            if remaining == 0 {
                return out;
            }
            if out[i] < needs[i] && out[i] < 2 {
                out[i] += 1;
                remaining -= 1;
            }
        }
    }
    // Share the rest max-min (water filling).
    while remaining > 0 {
        let active: Vec<usize> = (0..n).filter(|&i| out[i] < needs[i]).collect();
        if active.is_empty() {
            break;
        }
        let min_room = active.iter().map(|&i| needs[i] - out[i]).min().unwrap_or(0);
        let share = (remaining / active.len() as u32).min(min_room);
        if share > 0 {
            for &i in &active {
                out[i] += share;
            }
            remaining -= share * active.len() as u32;
        } else {
            // Spread a sub-1-per-reader remainder one permit at a time.
            for &i in &active {
                if remaining == 0 {
                    break;
                }
                out[i] += 1;
                remaining -= 1;
            }
        }
    }
    out
}

/// One member's GET/PUT permit ledger row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LedgerRow {
    pub need: u32,
    pub cap: u32,
    /// `None` for HEAD engines that do not report held/cap (uncontrolled).
    pub held: Option<u32>,
    pub committed: u32,
}

/// Heartbeat input to the arbiter (DP-07 / §3.4).
#[derive(Debug, Clone, Default)]
pub struct HbIn {
    pub id: String,
    pub ns: String,
    pub boot: String,
    pub hb_seq: u64,
    pub row_bytes: u64,
    pub demand: f64,
    pub write_demand: f64,
    pub read_weight: f64,
    pub write_weight: f64,
    pub read_used: f64,
    pub read_backlog: u64,
    pub put_backlog: u64,
    pub tentative_waiters: u32,
    pub get_held: Option<u32>,
    pub get_cap: Option<u32>,
    pub put_held: Option<u32>,
    pub put_cap: Option<u32>,
    pub timeline: u64,
}

/// Heartbeat output from the arbiter.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HbOut {
    pub read_grant: f64,
    pub write_grant: f64,
    pub read_offer: f64,
    pub read_readers: u32,
    pub get_permits: Option<u32>,
    pub put_permits: Option<u32>,
    pub read_enabled: bool,
    pub write_enabled: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ArbCfg {
    pub link: f64,
    pub write_rate: f64,
    pub get_total: u32,
    pub put_total: u32,
}

#[derive(Debug, Clone)]
pub struct Member {
    pub ns: String,
    pub last_ms: u64,
    pub row_bytes: u64,
    pub boot: String,
    pub hb_seq: u64,
    pub demand: f64,
    pub weight: f64,
    pub write_demand: f64,
    pub write_weight: f64,
    pub ema: f64,
    pub grant: f64,
    pub offer: f64,
    pub write_grant: f64,
    pub get: LedgerRow,
    pub put: LedgerRow,
    /// Whether the engine has ever reported `get_permits_held`.
    pub get_controlled: bool,
    pub put_controlled: bool,
    /// Last response's granted get/put permits, preserved for stale outputs.
    pub last_get_give: Option<u32>,
    pub last_put_give: Option<u32>,
}

impl Member {
    fn new(h: &HbIn, now: u64) -> Self {
        let rb = if h.row_bytes > 0 {
            h.row_bytes
        } else {
            16 * 1024 * 1024
        };
        Self {
            ns: h.ns.clone(),
            last_ms: now,
            row_bytes: rb,
            boot: h.boot.clone(),
            hb_seq: h.hb_seq,
            demand: 0.0,
            weight: 1.0,
            write_demand: 0.0,
            write_weight: 1.0,
            ema: 0.0,
            grant: 0.0,
            offer: 0.0,
            write_grant: 0.0,
            get: LedgerRow::default(),
            put: LedgerRow::default(),
            get_controlled: false,
            put_controlled: false,
            last_get_give: None,
            last_put_give: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Round {
    pub sec: u64,
    pub offset: usize,
}

/// Shared read-share / permit arbiter (DP-07). One mutex-protected table for
/// all namespaces; heartbeats never take the namespace directory lock.
pub struct Arbiter {
    pub cfg: ArbCfg,
    pub members: std::collections::HashMap<String, Member>,
    pub calc_ms: u64,
    pub dirty: bool,
    pub born_ms: u64,
    pub round: Round,
    pub last_tick_ms: u64,
}

impl Arbiter {
    /// Mark the kvcat process start (enables the 5 s startup safety guard).
    pub fn mark_born(&mut self, now: u64) {
        self.born_ms = now;
        self.last_tick_ms = now;
    }

    pub fn new(cfg: ArbCfg) -> Self {
        Self {
            cfg,
            members: std::collections::HashMap::new(),
            calc_ms: 0,
            dirty: true,
            born_ms: 0,
            round: Round::default(),
            last_tick_ms: 0,
        }
    }

    fn is_stale(&self, h: &HbIn) -> bool {
        if h.hb_seq == 0 {
            return false;
        }
        match self.members.get(&h.id) {
            Some(m) => h.hb_seq <= m.hb_seq && (h.boot.is_empty() || h.boot == m.boot),
            None => false,
        }
    }

    fn upsert(&mut self, h: &HbIn, now: u64) {
        let rb = if h.row_bytes > 0 {
            h.row_bytes
        } else {
            16 * 1024 * 1024
        };
        let demand = h
            .demand
            .max(0.0)
            .max(h.read_backlog as f64)
            .max(h.read_used.max(0.0));
        let w = h.read_weight.max(0.0);
        if let Some(m) = self.members.get_mut(&h.id) {
            let old = m.demand;
            let old_ns = m.ns != h.ns;
            if old_ns || (old <= 0.0) != (demand <= 0.0) {
                self.dirty = true;
            } else if old > 0.0 && demand > 0.0 {
                let ratio = demand / old;
                if ratio >= 2.0 || ratio <= 0.5 {
                    self.dirty = true;
                }
            }
            m.ns = h.ns.clone();
            m.last_ms = now;
            if h.row_bytes > 0 {
                m.row_bytes = rb;
            }
            if !h.boot.is_empty() {
                m.boot = h.boot.clone();
            }
            m.hb_seq = h.hb_seq;
            m.demand = demand;
            m.weight = w;
            m.write_demand = h.write_demand.max(0.0);
            m.write_weight = h.write_weight.max(0.0);
            m.ema = if m.ema <= 0.0 {
                demand
            } else {
                0.3 * demand + 0.7 * m.ema
            };
            if let Some(held) = h.get_held {
                m.get_controlled = true;
                m.get.held = Some(held);
            }
            if let Some(cap) = h.get_cap {
                m.get.cap = cap;
            }
            if let Some(held) = h.put_held {
                m.put_controlled = true;
                m.put.held = Some(held);
            }
            if let Some(cap) = h.put_cap {
                m.put.cap = cap;
            }
        } else {
            let mut m = Member::new(h, now);
            m.demand = demand;
            m.weight = w;
            m.write_demand = h.write_demand.max(0.0);
            m.write_weight = h.write_weight.max(0.0);
            m.ema = demand;
            if let Some(held) = h.get_held {
                m.get_controlled = true;
                m.get.held = Some(held);
            }
            if let Some(cap) = h.get_cap {
                m.get.cap = cap;
            }
            if let Some(held) = h.put_held {
                m.put_controlled = true;
                m.put.held = Some(held);
            }
            if let Some(cap) = h.put_cap {
                m.put.cap = cap;
            }
            self.members.insert(h.id.clone(), m);
            self.dirty = true;
        }
    }

    /// Remove members whose heartbeat is older than 6 s and recompute grants
    /// and offers across all namespaces.
    pub fn recalc(&mut self, now: u64) {
        let before = self.members.len();
        self.members
            .retain(|_, m| now.saturating_sub(m.last_ms) <= 6000);
        if self.members.len() != before {
            self.dirty = true;
        }
        let mut ids: Vec<String> = self.members.keys().cloned().collect();
        ids.sort();
        let n = ids.len();
        let demands: Vec<f64> = ids.iter().map(|id| self.members[id].demand).collect();
        let emas: Vec<f64> = ids.iter().map(|id| self.members[id].ema).collect();
        let weights: Vec<f64> = ids.iter().map(|id| self.members[id].weight).collect();
        let grants = read_demand_shares(&demands, &emas, &weights, self.cfg.link, 0.1);
        let offers = read_offers(&demands, &weights, self.cfg.link);
        let wd: Vec<f64> = ids.iter().map(|id| self.members[id].write_demand).collect();
        let ww: Vec<f64> = ids.iter().map(|id| self.members[id].write_weight).collect();
        let wgrants = weighted_max_min(&wd, &ww, self.cfg.write_rate);
        // Rotation state for > 28 readers.
        let sec = now / 1000;
        if sec != self.round.sec {
            self.round.sec = sec;
            let total = self.cfg.get_total as usize;
            let k = total / 2;
            if n > 0 && k > 0 {
                self.round.offset = (self.round.offset + k) % n;
            }
        }
        for (idx, id) in ids.iter().enumerate() {
            if let Some(m) = self.members.get_mut(id) {
                m.grant = grants.get(idx).copied().unwrap_or(0.0);
                m.offer = offers.get(idx).copied().unwrap_or(0.0);
                m.write_grant = wgrants.get(idx).copied().unwrap_or(0.0);
            }
        }
        self.calc_ms = now;
        self.dirty = false;
    }

    fn settle_permits(&mut self, id: &str, now: u64) {
        let total = self.cfg.get_total;
        let mut ids: Vec<String> = self.members.keys().cloned().collect();
        ids.sort();
        let readers = ids.len();
        if total == 0 {
            for m in self.members.values_mut() {
                m.last_get_give = None;
                m.get.committed = 0;
            }
            if self.cfg.put_total == 0 {
                if let Some(m) = self.members.get_mut(id) {
                    m.last_put_give = None;
                }
                return;
            }
        }
        if total != 0 {
            // Apply held values first (`committed := held`).
            let mut sum_committed: u32 = 0;
            for mid in &ids {
                let m = self.members.get_mut(mid).unwrap();
                if m.get_controlled {
                    m.get.committed = m.get.held.unwrap_or(0).min(total);
                    sum_committed = sum_committed.saturating_add(m.get.committed);
                }
            }
            let budget = if readers >= 2 {
                total.min(48u32.max((2 * readers) as u32))
            } else {
                total
            };
            // Rotation when readers*2 exceeds total (readers > 28 for 56).
            let rotate = total > 0 && (readers as u32).saturating_mul(2) > total;
            let k_sel = (total / 2) as usize;
            let selected: Vec<bool> = if rotate {
                let mut sel = vec![false; readers];
                if readers > 0 && k_sel > 0 {
                    let off = self.round.offset % readers;
                    for j in 0..k_sel {
                        sel[(off + j) % readers] = true;
                    }
                }
                sel
            } else {
                vec![true; readers]
            };
            let needs: Vec<u32> = ids
                .iter()
                .enumerate()
                .map(|(idx, mid)| {
                    let m = &self.members[mid];
                    let cap = if m.get_controlled {
                        m.get.cap.min(total)
                    } else {
                        total
                    };
                    if rotate {
                        if selected[idx] {
                            2.min(cap)
                        } else {
                            0
                        }
                    } else if !selected[idx] {
                        0
                    } else {
                        m.get.need.min(cap)
                    }
                })
                .collect();
            let targets = alloc(&needs, budget);
            for (idx, mid) in ids.iter().enumerate() {
                let m = self.members.get_mut(mid).unwrap();
                if !m.get_controlled {
                    m.last_get_give = None;
                    continue;
                }
                let target = targets[idx];
                let held = m.get.held.unwrap_or(0).min(total);
                let committed = m.get.committed;
                let give;
                if target <= committed {
                    give = target;
                    m.get.committed = held.max(give);
                } else {
                    let room = total.saturating_sub(sum_committed);
                    let add = (target - committed).min(room);
                    give = committed + add;
                    let new_committed = held.max(give);
                    sum_committed = sum_committed - committed + new_committed;
                    m.get.committed = new_committed;
                }
                // Startup 5 s: existing holders may only keep/decrease; new
                // readers get at most 2 each.
                let mut give = give;
                if self.born_ms > 0 && now.saturating_sub(self.born_ms) < 5000 {
                    if held > 0 {
                        give = give.min(held);
                    } else {
                        give = give.min(2);
                    }
                }
                m.last_get_give = Some(give);
            }
            // PUT ledger mirrors GET with its own total (AV-11).
        }
        let ptotal = self.cfg.put_total;
        if ptotal == 0 {
            if let Some(m) = self.members.get_mut(id) {
                m.last_put_give = None;
            }
            return;
        }
        let mut sum_c: u32 = 0;
        for mid in &ids {
            let m = self.members.get_mut(mid).unwrap();
            if m.put_controlled {
                m.put.committed = m.put.held.unwrap_or(0).min(ptotal);
                sum_c = sum_c.saturating_add(m.put.committed);
            }
        }
        let pbudget = if readers >= 2 {
            ptotal.min(24u32.max((2 * readers) as u32))
        } else {
            ptotal
        };
        let pneeds: Vec<u32> = ids
            .iter()
            .map(|mid| {
                let m = &self.members[mid];
                let cap = if m.put_controlled {
                    m.put.cap.min(ptotal)
                } else {
                    ptotal
                };
                m.put.need.min(cap)
            })
            .collect();
        let ptargets = alloc(&pneeds, pbudget);
        for (idx, mid) in ids.iter().enumerate() {
            let m = self.members.get_mut(mid).unwrap();
            if !m.put_controlled {
                m.last_put_give = None;
                continue;
            }
            let target = ptargets[idx];
            let held = m.put.held.unwrap_or(0).min(ptotal);
            let committed = m.put.committed;
            let give;
            if target <= committed {
                give = target;
                m.put.committed = held.max(give);
            } else {
                let room = ptotal.saturating_sub(sum_c);
                let add = (target - committed).min(room);
                give = committed + add;
                let nc = held.max(give);
                sum_c = sum_c - committed + nc;
                m.put.committed = nc;
            }
            m.last_put_give = Some(give);
        }
    }

    fn output(&self, id: &str, _now: u64) -> HbOut {
        let Some(m) = self.members.get(id) else {
            return HbOut::default();
        };
        let readers = self.members.len() as u32;
        let get_permits = if self.cfg.get_total == 0 || !m.get_controlled {
            None
        } else {
            m.last_get_give
        };
        let put_permits = if self.cfg.put_total == 0 || !m.put_controlled {
            None
        } else {
            m.last_put_give
        };
        HbOut {
            read_grant: m.grant,
            write_grant: m.write_grant,
            read_offer: m.offer,
            read_readers: readers,
            get_permits,
            put_permits,
            read_enabled: true,
            write_enabled: true,
        }
    }

    pub fn on_heartbeat(&mut self, h: &HbIn, raw_now: u64) -> HbOut {
        if self.is_stale(h) {
            return self.output(&h.id, raw_now);
        }
        // `now` is monotonic in production; guard unit tests that simulate
        // wall-clock rollback / forward jumps by keeping time monotonic and
        // treating a >10 min leap as a clock jump (no elapsed time).
        let mut now = raw_now;
        if self.last_tick_ms > 0
            && (now < self.last_tick_ms || now.saturating_sub(self.last_tick_ms) > 600_000)
        {
            now = self.last_tick_ms;
        }
        // Detect that our own process was paused: extend every member's
        // liveness window and restart the 5 s startup safety period.
        if self.last_tick_ms > 0 && now.saturating_sub(self.last_tick_ms) > 1500 {
            self.born_ms = now;
            for m in self.members.values_mut() {
                m.last_ms = now;
            }
        }
        self.last_tick_ms = now;
        let existed = self.members.contains_key(&h.id);
        self.upsert(h, now);
        // Compute raw permit needs before settle (clock-independent of recalc).
        if let Some(m) = self.members.get_mut(&h.id) {
            let cap = if h.get_held.is_some() {
                h.get_cap.unwrap_or(self.cfg.get_total)
            } else {
                self.cfg.get_total
            };
            let rb = if h.row_bytes > 0 {
                h.row_bytes
            } else {
                m.row_bytes
            }
            .max(1);
            let n = if h.read_backlog == 0 {
                0
            } else {
                h.read_backlog.div_ceil(rb).min(cap as u64) as u32
            };
            m.get.need = n;
            let pcap = if h.put_held.is_some() {
                h.put_cap.unwrap_or(self.cfg.put_total)
            } else {
                self.cfg.put_total
            };
            let pn = if h.put_backlog == 0 {
                0
            } else {
                h.put_backlog.div_ceil(rb).min(pcap as u64) as u32
            };
            m.put.need = pn;
        }
        if now.saturating_sub(self.calc_ms) >= 1000
            || (self.dirty && (!existed || now.saturating_sub(self.calc_ms) >= 20))
        {
            self.recalc(now);
        }
        // Rotation needs a deterministic offset even if recalc was skipped.
        let readers = self.members.len();
        let sec = now / 1000;
        if sec != self.round.sec {
            self.round.sec = sec;
            let k = (self.cfg.get_total / 2) as usize;
            if readers > 0 && k > 0 {
                self.round.offset = (self.round.offset + k) % readers;
            }
        }
        self.settle_permits(&h.id, now);
        let mut out = self.output(&h.id, now);
        if h.get_held.is_none() {
            out.get_permits = None;
        }
        if h.put_held.is_none() {
            out.put_permits = None;
        }
        out
    }

    /// Live member count (recent 4 s heartbeat).
    pub fn alive_ids(&self, now: u64) -> Vec<String> {
        let mut ids: Vec<String> = self
            .members
            .iter()
            .filter(|(_, m)| now.saturating_sub(m.last_ms) <= 4000)
            .map(|(k, _)| k.clone())
            .collect();
        ids.sort();
        ids
    }

    pub fn is_alive(&self, id: &str, now: u64) -> bool {
        self.members
            .get(id)
            .map(|m| now.saturating_sub(m.last_ms) <= 4000)
            .unwrap_or(false)
    }
}
