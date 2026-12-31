//! Claim ownership table (DP-11).
//!
//! Claims are held in batches keyed by request, so a key belongs to exactly
//! one batch and an owner's claims can be revoked in O(claims) time. The
//! persisted v1 state still writes an empty `claims` map (§3.2 (5)); claims
//! live only in memory.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::Arc;

use kvs3_common::proto::ClaimRequest;
use serde::{Deserialize, Serialize};

pub const CLAIM_TTL_MIN_S: u64 = 1;
pub const CLAIM_TTL_MAX_S: u64 = 600;

fn bit_get(bits: &[u64], i: usize) -> bool {
    bits.get(i / 64)
        .map(|w| (*w >> (i % 64)) & 1 != 0)
        .unwrap_or(false)
}

fn bit_set(bits: &mut [u64], i: usize) {
    if let Some(w) = bits.get_mut(i / 64) {
        *w |= 1u64 << (i % 64);
    }
}

fn bit_clear(bits: &mut [u64], i: usize) -> bool {
    if let Some(w) = bits.get_mut(i / 64) {
        let mask = 1u64 << (i % 64);
        let was = *w & mask != 0;
        *w &= !mask;
        was
    } else {
        false
    }
}

fn words(n: usize) -> Vec<u64> {
    vec![0u64; n.div_ceil(64)]
}

#[derive(Debug, Clone)]
pub struct ClaimBatch {
    pub owner: Arc<str>,
    pub boot: String,
    pub granted_ms: u64,
    pub exp_ms: u64,
    pub est_ms: u64,
    pub keys: Vec<String>,
    pub open: Vec<u64>,
    pub granted: Vec<u64>,
    pub n_open: u32,
    pub n_granted: u32,
    pub seq_base: u64,
}

impl ClaimBatch {
    fn new(
        owner: Arc<str>,
        boot: String,
        keys: Vec<String>,
        now: u64,
        ttl_ms: u64,
        est_ms: u64,
    ) -> Self {
        let n = keys.len();
        Self {
            owner,
            boot,
            granted_ms: now,
            exp_ms: now.saturating_add(ttl_ms),
            est_ms,
            keys,
            open: words(n),
            granted: words(n),
            n_open: 0,
            n_granted: 0,
            seq_base: 0,
        }
    }

    fn is_open(&self, idx: usize) -> bool {
        bit_get(&self.open, idx)
    }

    fn mark_granted(&mut self, idx: usize) {
        if !bit_get(&self.granted, idx) {
            bit_set(&mut self.granted, idx);
            self.n_granted += 1;
        }
        if !bit_get(&self.open, idx) {
            bit_set(&mut self.open, idx);
            self.n_open += 1;
        }
    }

    fn clear_open(&mut self, idx: usize) -> bool {
        if bit_clear(&mut self.open, idx) {
            self.n_open = self.n_open.saturating_sub(1);
            true
        } else {
            false
        }
    }

    /// Number of granted keys up to and including `idx` (1-based ordinal).
    fn granted_ordinal(&self, idx: usize) -> u32 {
        let mut c = 0u32;
        for i in 0..=idx {
            if bit_get(&self.granted, i) {
                c += 1;
            }
        }
        c
    }

    pub fn eta_ms(&self, idx: usize, now: u64) -> u64 {
        if self.est_ms == 0 || self.n_granted == 0 {
            return 0;
        }
        let ord = self.granted_ordinal(idx) as u64;
        let due = self
            .granted_ms
            .saturating_add(self.est_ms.saturating_mul(ord) / self.n_granted as u64);
        if due > now {
            due - now
        } else {
            (now - due).max(1)
        }
    }

    pub fn ttl_ms(&self, now: u64) -> u64 {
        self.exp_ms.saturating_sub(now)
    }
}

/// A tentative in-flight run delivered in a delta (§3.4).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct TentativeSeg {
    pub key: String,
    pub ttl_ms: u64,
    pub owner16: String,
    pub eta_ms: u64,
    pub rows: u32,
    pub last16: String,
    pub last_eta_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SegDue {
    pub key: String,
    pub owner: Arc<str>,
    pub grant_offset_ms: u64,
    pub est_ms: u64,
    pub exp_ms: u64,
    pub rows: u32,
    pub last_key: String,
    pub last_ord: u32,
    pub n_granted: u32,
}

/// Owner instance id hash prefix (16 hex) as defined in §3.5.
pub fn owner16(owner: &str) -> String {
    kvs3_common::key::inst16(owner)
}

fn key_group(key: &str) -> Option<&str> {
    let (_, g) = key.rsplit_once("-g")?;
    if g.is_empty()
        || !g
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c.is_ascii_digit())
    {
        return None;
    }
    Some(g)
}

#[derive(Debug, Clone, Default)]
pub struct ClaimTable {
    pub batches: HashMap<u32, ClaimBatch>,
    pub next_id: u32,
    pub by_key: HashMap<String, (u32, u32)>,
    pub by_owner: HashMap<Arc<str>, Vec<u32>>,
    pub ver: u64,
    pub gone_ver: u64,
    pub exp_heap: BinaryHeap<Reverse<(u64, u32)>>,
}

impl ClaimTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }

    fn remove_key_mapping(&mut self, key: &str) -> Option<(u32, u32)> {
        self.by_key.remove(key)
    }

    /// Grant claims from a legacy `ClaimRequest` (no boot_id / est_ms).
    pub fn grant(
        &mut self,
        req: &ClaimRequest,
        present: impl Fn(&str) -> Option<&'static str>,
        now: u64,
    ) -> Vec<&'static str> {
        self.grant_full(&req.owner, "", &req.keys, req.ttl_s, 0, present, now)
    }

    /// Grant claims with boot identity and ETA estimate (DP-11).
    #[allow(clippy::too_many_arguments)]
    pub fn grant_full(
        &mut self,
        owner: &str,
        boot: &str,
        keys: &[String],
        ttl_s: u64,
        est_ms: u64,
        present: impl Fn(&str) -> Option<&'static str>,
        now: u64,
    ) -> Vec<&'static str> {
        let ttl_s = ttl_s.clamp(CLAIM_TTL_MIN_S, CLAIM_TTL_MAX_S);
        let ttl_ms = ttl_s.saturating_mul(1000);
        // Duplicate keys in one request must map to a single batch index/bit;
        // otherwise by_key keeps only the last index and earlier bits leak
        // open until TTL expiry.
        let mut seen = std::collections::HashSet::new();
        let uniq: Vec<String> = keys
            .iter()
            .filter(|k| seen.insert((*k).clone()))
            .cloned()
            .collect();
        let mut results: Vec<&'static str> = Vec::with_capacity(uniq.len());
        let bid = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let mut batch = ClaimBatch::new(
            Arc::from(owner),
            boot.to_string(),
            uniq.clone(),
            now,
            ttl_ms,
            est_ms,
        );
        for (idx, key) in uniq.iter().enumerate() {
            // First expire stale ownership for this key so expired claims do
            // not keep reporting busy.
            if let Some(&(eb, eidx)) = self.by_key.get(key) {
                let expired = self
                    .batches
                    .get(&eb)
                    .map(|b| b.exp_ms <= now)
                    .unwrap_or(true);
                if expired {
                    if let Some(b) = self.batches.get_mut(&eb) {
                        if b.clear_open(eidx as usize) {
                            self.gone_ver = self.gone_ver.wrapping_add(1);
                        }
                    }
                    self.by_key.remove(key);
                }
            }
            if let Some(v) = present(key) {
                results.push(v);
                continue;
            }
            if let Some(&(eb, _)) = self.by_key.get(key) {
                if let Some(b) = self.batches.get(&eb) {
                    if b.exp_ms > now && b.owner.as_ref() != owner {
                        results.push("busy");
                        continue;
                    }
                }
            }
            // Re-claim by same owner (or expired): clear old batch bit first
            // so a key belongs to at most one batch.
            if let Some((eb, eidx)) = self.by_key.remove(key) {
                if let Some(b) = self.batches.get_mut(&eb) {
                    if b.clear_open(eidx as usize) {
                        self.gone_ver = self.gone_ver.wrapping_add(1);
                    }
                }
            }
            batch.mark_granted(idx);
            results.push("granted");
        }
        if batch.n_granted > 0 {
            for (idx, key) in batch.keys.iter().enumerate() {
                if bit_get(&batch.open, idx) {
                    self.by_key.insert(key.clone(), (bid, idx as u32));
                }
            }
            let owner_arc = batch.owner.clone();
            let exp_ms = batch.exp_ms;
            self.batches.insert(bid, batch);
            self.exp_heap.push(Reverse((exp_ms, bid)));
            let entry = self.by_owner.entry(owner_arc).or_default();
            if !entry.contains(&bid) {
                entry.push(bid);
            }
            self.ver = self.ver.wrapping_add(1);
        }
        results
    }

    /// Mark a claimed key as published (clears its open bit).
    pub fn on_published(&mut self, key: &str) -> bool {
        let Some((bid, idx)) = self.by_key.remove(key) else {
            return false;
        };
        if let Some(b) = self.batches.get_mut(&bid) {
            let was = b.clear_open(idx as usize);
            if was {
                self.ver = self.ver.wrapping_add(1);
            }
            return was;
        }
        false
    }

    /// Release unpublished claims for `owner`.
    pub fn release(&mut self, owner: &str, keys: &[String]) -> u64 {
        let mut released = 0u64;
        for key in keys {
            let matches = self
                .by_key
                .get(key)
                .and_then(|&(bid, _)| self.batches.get(&bid))
                .map(|b| b.owner.as_ref() == owner)
                .unwrap_or(false);
            if !matches {
                continue;
            }
            if let Some((bid, idx)) = self.by_key.remove(key) {
                if let Some(b) = self.batches.get_mut(&bid) {
                    if b.clear_open(idx as usize) {
                        self.gone_ver = self.gone_ver.wrapping_add(1);
                    }
                }
                released += 1;
            }
        }
        if released > 0 {
            self.ver = self.ver.wrapping_add(1);
        }
        released
    }

    /// Revoke all open claims of `owner` (optionally limited to a boot id).
    pub fn revoke(&mut self, owner: &str, boot: Option<&str>) -> u64 {
        let owner_arc: Arc<str> = Arc::from(owner);
        let Some(ids) = self.by_owner.remove(&owner_arc) else {
            return 0;
        };
        let mut revoked = 0u64;
        let mut keep: Vec<u32> = Vec::new();
        for bid in ids {
            let Some(b) = self.batches.get(&bid) else {
                continue;
            };
            let skip = boot
                .map(|want| !want.is_empty() && !b.boot.is_empty() && b.boot != want)
                .unwrap_or(false);
            if skip {
                keep.push(bid);
                continue;
            }
            let b = self.batches.remove(&bid).unwrap();
            for idx in 0..b.keys.len() {
                if let Some(&(mb, _)) = self.by_key.get(&b.keys[idx]) {
                    if mb == bid {
                        self.by_key.remove(&b.keys[idx]);
                        if b.is_open(idx) {
                            revoked += 1;
                            self.gone_ver = self.gone_ver.wrapping_add(1);
                        }
                    }
                }
            }
        }
        if !keep.is_empty() {
            self.by_owner.insert(owner_arc, keep);
        }
        if revoked > 0 {
            self.ver = self.ver.wrapping_add(1);
        }
        revoked
    }

    /// Expire batches whose TTL elapsed at `now`, bounded to <=1024 heap
    /// entries per call (CP-07). Lazy-deleted heap entries whose batch was
    /// released/overwritten are discarded.
    pub fn expire(&mut self, now: u64) -> u64 {
        let mut candidates: Vec<u32> = Vec::new();
        let mut checked = 0usize;
        while checked < 1024 {
            let Some(&Reverse((exp, bid))) = self.exp_heap.peek() else {
                break;
            };
            if exp > now {
                break;
            }
            self.exp_heap.pop();
            checked += 1;
            match self.batches.get(&bid) {
                Some(b) if b.exp_ms == exp => candidates.push(bid),
                _ => {}
            }
        }
        if candidates.is_empty() {
            return 0;
        }
        candidates.sort();
        let mut expired = 0u64;
        for bid in candidates {
            let Some(b) = self.batches.remove(&bid) else {
                continue;
            };
            for idx in 0..b.keys.len() {
                if let Some(&(mb, _)) = self.by_key.get(&b.keys[idx]) {
                    if mb == bid {
                        self.by_key.remove(&b.keys[idx]);
                        if b.is_open(idx) {
                            expired += 1;
                            self.gone_ver = self.gone_ver.wrapping_add(1);
                        }
                    }
                }
            }
            if let Some(ids) = self.by_owner.get_mut(&b.owner) {
                ids.retain(|&x| x != bid);
            }
        }
        if expired > 0 {
            self.ver = self.ver.wrapping_add(1);
        }
        expired
    }

    /// Active claimed key (used by reconcile to skip adopted keys).
    pub fn active_claim(&self, key: &str, now: u64) -> bool {
        self.by_key
            .get(key)
            .and_then(|&(bid, _)| self.batches.get(&bid))
            .map(|b| b.exp_ms > now)
            .unwrap_or(false)
    }

    /// Per-key tentative list for HEAD-compatible delta responses.
    pub fn tentative_per_key(&self, now: u64, max_keys: usize) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        for (bid, b) in &self.batches {
            if b.exp_ms <= now || b.n_open == 0 {
                continue;
            }
            let _ = bid;
            for idx in 0..b.keys.len() {
                if b.is_open(idx) {
                    out.push((b.keys[idx].clone(), b.exp_ms.saturating_sub(now)));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out.truncate(max_keys);
        out
    }

    /// Build in-flight tentative segments (DP-11 §3.4).
    pub fn tentative_segments(&self, now: u64, max_keys: usize) -> Vec<TentativeSeg> {
        let mut out: Vec<TentativeSeg> = Vec::new();
        let mut batch_ids: Vec<u32> = self.batches.keys().copied().collect();
        batch_ids.sort();
        let mut total_rows = 0usize;
        for bid in batch_ids {
            let b = &self.batches[&bid];
            if b.exp_ms <= now || b.n_open == 0 {
                continue;
            }
            let o16 = owner16(&b.owner);
            let ttl = b.ttl_ms(now);
            let mut idx = 0usize;
            while idx < b.keys.len() {
                if !b.is_open(idx) {
                    idx += 1;
                    continue;
                }
                let start = idx;
                let group = key_group(&b.keys[start]);
                let mut end = start;
                while end + 1 < b.keys.len() && b.is_open(end + 1) {
                    let ng = key_group(&b.keys[end + 1]);
                    if ng != group {
                        break;
                    }
                    end += 1;
                }
                let rows = (end - start + 1) as u32;
                if max_keys > 0 && total_rows >= max_keys {
                    break;
                }
                let first_eta = b.eta_ms(start, now);
                let last_eta = b.eta_ms(end, now);
                out.push(TentativeSeg {
                    key: b.keys[start].clone(),
                    ttl_ms: ttl,
                    owner16: o16.clone(),
                    eta_ms: first_eta,
                    rows,
                    last16: b.keys[end].chars().take(16).collect(),
                    last_eta_ms: if rows <= 1 { first_eta } else { last_eta },
                });
                total_rows += rows as usize;
                idx = end + 1;
            }
        }
        out.sort_by(|a, b| a.key.cmp(&b.key));
        out
    }

    /// Per-key tentative segments (HEAD-compatible: rows=1 each).
    pub fn tentative_per_key_segments(&self, now: u64, max_keys: usize) -> Vec<TentativeSeg> {
        let mut out = Vec::new();
        let mut ids: Vec<u32> = self.batches.keys().copied().collect();
        ids.sort();
        for bid in ids {
            let b = &self.batches[&bid];
            if b.exp_ms <= now || b.n_open == 0 {
                continue;
            }
            let o16 = owner16(&b.owner);
            let ttl = b.ttl_ms(now);
            for idx in 0..b.keys.len() {
                if b.is_open(idx) {
                    let eta = b.eta_ms(idx, now);
                    out.push(TentativeSeg {
                        key: b.keys[idx].clone(),
                        ttl_ms: ttl,
                        owner16: o16.clone(),
                        eta_ms: eta,
                        rows: 1,
                        last16: String::new(),
                        last_eta_ms: 0,
                    });
                }
            }
        }
        out.sort_by(|a, b| a.key.cmp(&b.key));
        out.truncate(max_keys);
        out
    }

    /// Whether `key` is currently held (unpublished and unexpired) by another
    /// owner than `owner`.
    pub fn conflict_owner(&self, key: &str, owner: &str, now: u64) -> bool {
        self.by_key
            .get(key)
            .and_then(|&(bid, _)| self.batches.get(&bid))
            .map(|b| b.exp_ms > now && b.owner.as_ref() != owner)
            .unwrap_or(false)
    }

    /// Revoke batches granted at least `min_age_ms` ago for which `is_dead`
    /// reports the owner is no longer alive (DP-11 lost-writer reaper).
    pub fn revoke_dead(
        &mut self,
        now: u64,
        min_age_ms: u64,
        is_dead: impl Fn(&str) -> bool,
    ) -> u64 {
        let mut targets: Vec<u32> = self
            .batches
            .iter()
            .filter(|(_, b)| {
                b.n_open > 0 && now >= b.granted_ms.saturating_add(min_age_ms) && is_dead(&b.owner)
            })
            .map(|(id, _)| *id)
            .collect();
        targets.sort();
        let mut revoked = 0u64;
        for bid in targets {
            let Some(b) = self.batches.remove(&bid) else {
                continue;
            };
            for idx in 0..b.keys.len() {
                if let Some(&(mb, _)) = self.by_key.get(&b.keys[idx]) {
                    if mb == bid {
                        self.by_key.remove(&b.keys[idx]);
                        if b.is_open(idx) {
                            revoked += 1;
                            self.gone_ver = self.gone_ver.wrapping_add(1);
                        }
                    }
                }
            }
            if let Some(ids) = self.by_owner.get_mut(&b.owner) {
                ids.retain(|&x| x != bid);
            }
        }
        if revoked > 0 {
            self.ver = self.ver.wrapping_add(1);
        }
        revoked
    }

    /// Active claim entries for legacy-visible mirroring.
    pub fn active_entries(&self, now: u64) -> Vec<(String, String, u64)> {
        let mut out = Vec::new();
        for (bid, b) in &self.batches {
            if b.exp_ms <= now {
                continue;
            }
            let _ = bid;
            for idx in 0..b.keys.len() {
                if b.is_open(idx) {
                    out.push((b.keys[idx].clone(), b.owner.to_string(), b.exp_ms));
                }
            }
        }
        out
    }

    /// Number of open (unfinished) claims across all batches.
    pub fn open_count(&self) -> u32 {
        self.batches.values().map(|b| b.n_open).sum()
    }
}

#[cfg(test)]
#[path = "tests/claims.rs"]
mod tests;
