use std::collections::{HashMap, HashSet};

use crate::config::ABSENT_TTL_S;
use kvs3_common::fuse16::Fuse16;

pub const KEY_COOLDOWN_CAP: usize = 4096;

#[derive(Debug, Clone)]
struct AbsentEntry {
    seq: u64,
    at_ms: u64,
}

#[derive(Debug, Clone)]
struct CooldownEntry {
    until_ms: u64,
    reason: String,
}

/// Local existence filter: snapshot + delta sets + own writes - removes - absent.
/// Also holds a bounded per-key deterministic-failure cooldown map (R2-23).
#[derive(Default)]
pub struct Presence {
    snapshot: Option<Fuse16>,
    snapshot_seq: u64,
    snapshot_keys: u64,
    adds: HashMap<String, u64>,
    removes: HashMap<String, u64>,
    own_writes: HashSet<String>,
    pending_writes: HashSet<String>,
    absent: HashMap<String, AbsentEntry>,
    cooldown: HashMap<String, CooldownEntry>,
}

impl Presence {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn apply_snapshot(&mut self, seq: u64, filter: Option<Fuse16>, keys: u64) {
        self.snapshot = filter;
        self.snapshot_seq = seq;
        self.snapshot_keys = keys;
        self.adds.retain(|_, s| *s > seq);
        self.removes.retain(|_, s| *s > seq);
        if let Some(f) = &self.snapshot {
            self.own_writes.retain(|k| !f.contains(k.as_bytes()));
        }
    }

    pub fn apply_add(&mut self, key: &str, seq: u64) {
        self.removes.remove(key);
        self.adds.insert(key.to_string(), seq);
        if let Some(a) = self.absent.get(key) {
            if seq > a.seq {
                self.absent.remove(key);
            }
        }
        self.cooldown.remove(key);
    }

    pub fn apply_remove(&mut self, key: &str, seq: u64) {
        self.adds.remove(key);
        self.own_writes.remove(key);
        self.removes.insert(key.to_string(), seq);
    }

    pub fn add_own_write(&mut self, key: &str) {
        self.own_writes.insert(key.to_string());
    }

    pub fn add_pending_write(&mut self, key: &str) {
        self.pending_writes.insert(key.to_string());
    }

    pub fn remove_pending_write(&mut self, key: &str) {
        self.pending_writes.remove(key);
    }

    pub fn mark_absent(&mut self, key: &str, seq: u64, now_ms: u64) {
        self.absent
            .insert(key.to_string(), AbsentEntry { seq, at_ms: now_ms });
    }

    pub fn prune_expired(&mut self, now_ms: u64) {
        let ttl_ms = ABSENT_TTL_S * 1000;
        self.absent
            .retain(|_, a| now_ms.saturating_sub(a.at_ms) < ttl_ms);
        self.cooldown.retain(|_, c| c.until_ms > now_ms);
    }

    /// Record a bounded local cooldown for a key that failed deterministically
    /// (FAIL_LOCAL / parent mismatch etc.). A key in cooldown fast-fails without
    /// issuing another S3 request until it expires or a success clears it.
    pub fn mark_cooldown(&mut self, key: &str, now_ms: u64, ttl_ms: u64, reason: &str) {
        self.cooldown.retain(|_, c| c.until_ms > now_ms);
        if !self.cooldown.contains_key(key) && self.cooldown.len() >= KEY_COOLDOWN_CAP {
            // Evict the entry expiring soonest to keep the map bounded.
            if let Some(old) = self
                .cooldown
                .iter()
                .min_by_key(|(_, c)| c.until_ms)
                .map(|(k, _)| k.clone())
            {
                self.cooldown.remove(&old);
            }
        }
        self.cooldown.insert(
            key.to_string(),
            CooldownEntry {
                until_ms: now_ms.saturating_add(ttl_ms),
                reason: reason.to_string(),
            },
        );
    }

    pub fn in_cooldown(&self, key: &str, now_ms: u64) -> bool {
        self.cooldown
            .get(key)
            .map(|c| c.until_ms > now_ms)
            .unwrap_or(false)
    }

    pub fn cooldown_reason(&self, key: &str, now_ms: u64) -> Option<&str> {
        self.cooldown
            .get(key)
            .filter(|c| c.until_ms > now_ms)
            .map(|c| c.reason.as_str())
    }

    /// Read-lock friendly existence check used before taking the presence
    /// write lock to clear a cooldown on the GET success path.
    pub fn has_cooldown(&self, key: &str) -> bool {
        self.cooldown.contains_key(key)
    }

    pub fn clear_cooldown(&mut self, key: &str) {
        self.cooldown.remove(key);
    }

    pub fn cooldown_count(&self) -> usize {
        self.cooldown.len()
    }

    pub fn reset(&mut self) {
        *self = Presence::default();
    }

    fn is_absent_now(&self, key: &str, now_ms: u64) -> bool {
        self.absent
            .get(key)
            .map(|a| now_ms.saturating_sub(a.at_ms) < ABSENT_TTL_S * 1000)
            .unwrap_or(false)
    }

    pub fn is_absent(&self, key: &str, now_ms: u64) -> bool {
        self.is_absent_now(key, now_ms)
    }

    pub fn maybe_present(&self, key: &str, now_ms: u64) -> bool {
        if self.is_absent_now(key, now_ms) {
            return false;
        }
        if self.removes.contains_key(key) {
            return false;
        }
        if self.adds.contains_key(key) || self.own_writes.contains(key) {
            return true;
        }
        self.snapshot
            .as_ref()
            .map(|f| f.contains(key.as_bytes()))
            .unwrap_or(false)
    }

    /// Presence for write-side prefix closure/dedup: a key whose PUT was
    /// already submitted counts as present even before the PUT completes.
    /// Read lookup must keep using maybe_present() so it never fetches an
    /// object that is still being uploaded.
    pub fn maybe_present_for_write(&self, key: &str, now_ms: u64) -> bool {
        if self.maybe_present(key, now_ms) {
            return true;
        }
        self.pending_writes.contains(key)
    }

    pub fn filter_keys(&self) -> u64 {
        self.snapshot_keys
    }

    pub fn absent_count(&self, now_ms: u64) -> usize {
        let ttl_ms = ABSENT_TTL_S * 1000;
        self.absent
            .values()
            .filter(|a| now_ms.saturating_sub(a.at_ms) < ttl_ms)
            .count()
    }

    pub fn add_count(&self) -> usize {
        self.adds.len()
    }
    pub fn remove_count(&self) -> usize {
        self.removes.len()
    }
    pub fn own_write_count(&self) -> usize {
        self.own_writes.len()
    }
    pub fn snapshot_seq(&self) -> u64 {
        self.snapshot_seq
    }

    /// Deterministic hash used for assigning an incremental sequence number in tests.
    pub fn next_seq(prev: u64, _key: &str) -> u64 {
        prev + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(keys: &[&str]) -> Fuse16 {
        let ks: Vec<Vec<u8>> = keys.iter().map(|k| k.as_bytes().to_vec()).collect();
        Fuse16::build(&ks).unwrap()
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
}
