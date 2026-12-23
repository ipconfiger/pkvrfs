use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use crate::config::ABSENT_TTL_S;
use kvs3_common::fuse16::Fuse16;
use kvs3_common::key::{key_id_from_offload, key_id_from_offload_into, key_id_into};

pub const KEY_COOLDOWN_CAP: usize = 4096;
/// Bound on locally cached tentative (claimed, not yet published) hints.
pub const TENTATIVE_CAP: usize = 16384;

/// Length of the canonical production offload key: 32-byte block hash plus
/// 4-byte big-endian group index.
const RAW_KEY_LEN: usize = 36;
const RAW_HASH_LEN: usize = 32;
/// Maximum inline length for non-canonical kid strings.
const KID_SMALL_MAX: usize = 16;
/// Stack buffer used to format a kid from an offload key (same as lib::with_key_id).
const KID_BUF_LEN: usize = 176;

#[derive(Debug, Clone)]
pub(crate) enum PresKey {
    /// Canonical 36-byte offload key (inline, zero heap allocation).
    Raw([u8; RAW_KEY_LEN]),
    /// Non-canonical-length raw offload key (>= 4 bytes, length != 36).
    RawVar(Box<[u8]>),
    /// Non-canonical kid string of at most 16 bytes (inline).
    KidSmall([u8; KID_SMALL_MAX], u8),
    /// Non-canonical kid string longer than 16 bytes.
    KidHeap(Box<[u8]>),
}

impl PresKey {
    /// Convert a raw offload key to the compact key representation.
    /// Production 36-byte keys are copied inline with no heap allocation.
    pub(crate) fn from_raw(offload_key: &[u8]) -> Option<Self> {
        if offload_key.len() < 4 {
            return None;
        }
        if offload_key.len() == RAW_KEY_LEN {
            let mut raw = [0u8; RAW_KEY_LEN];
            raw.copy_from_slice(offload_key);
            Some(Self::Raw(raw))
        } else {
            Some(Self::RawVar(offload_key.into()))
        }
    }

    /// Convert a kid string to the compact key representation. Canonical kids
    /// (64 lowercase hex chars + "-g" + canonical u32 decimal) parse into the
    /// same inline Raw key as their 36-byte offload key, with no allocation.
    fn from_kid(kid: &str) -> Self {
        let bytes = kid.as_bytes();
        if let Some(raw) = parse_canonical_kid(bytes) {
            return Self::Raw(raw);
        }
        if bytes.len() <= KID_SMALL_MAX {
            let mut buf = [0u8; KID_SMALL_MAX];
            buf[..bytes.len()].copy_from_slice(bytes);
            Self::KidSmall(buf, bytes.len() as u8)
        } else {
            Self::KidHeap(bytes.into())
        }
    }

    /// Public alias used by the GET success path's report buffer.
    pub(crate) fn from_raw_bytes(offload_key: &[u8]) -> Option<Self> {
        Self::from_raw(offload_key)
    }

    /// Pass the kid bytes of this key to \`f\`. Raw keys are formatted on the
    /// stack (heap fallback only for extraordinarily long non-canonical hashes).
    fn with_kid_slice<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        match self {
            Self::Raw(raw) => {
                let group = u32::from_be_bytes([raw[32], raw[33], raw[34], raw[35]]);
                let mut buf = [0u8; KID_BUF_LEN];
                match key_id_into(&raw[..RAW_HASH_LEN], group, &mut buf) {
                    Ok(n) => f(&buf[..n]),
                    Err(_) => f(&[]),
                }
            }
            Self::RawVar(bytes) => {
                let mut buf = [0u8; KID_BUF_LEN];
                match key_id_from_offload_into(bytes, &mut buf) {
                    Ok(n) => f(&buf[..n]),
                    Err(_) => match key_id_from_offload(bytes) {
                        Ok(s) => f(s.as_bytes()),
                        Err(_) => f(&[]),
                    },
                }
            }
            Self::KidSmall(buf, len) => f(&buf[..*len as usize]),
            Self::KidHeap(bytes) => f(&bytes[..]),
        }
    }

    /// Borrow this key's kid string while its stack buffer is live.
    pub(crate) fn with_kid_str<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        self.with_kid_slice(|b| f(std::str::from_utf8(b).unwrap_or("")))
    }

    /// Format this key as a kid string (used only by the 1 Hz report path).
    pub(crate) fn to_kid_string(&self) -> String {
        self.with_kid_str(|s| s.to_string())
    }
}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    }
}

/// Strictly parse a canonical kid string emitted by \`key_id\`: 64 lowercase hex
/// chars, "-g", and a canonical decimal u32 (no leading zeros). Returns the
/// inline 32-byte hash + 4-byte big-endian group representation.
fn parse_canonical_kid(b: &[u8]) -> Option<[u8; RAW_KEY_LEN]> {
    if b.len() < 64 + 2 + 1 || b.len() > 64 + 2 + 10 {
        return None;
    }
    if b[64] != b'-' || b[65] != b'g' {
        return None;
    }
    let group_s = &b[66..];
    if group_s.len() > 1 && group_s[0] == b'0' {
        return None;
    }
    let mut group = 0u32;
    for &c in group_s {
        if !c.is_ascii_digit() {
            return None;
        }
        group = group.checked_mul(10)?.checked_add(u32::from(c - b'0'))?;
    }
    let mut out = [0u8; RAW_KEY_LEN];
    for i in 0..RAW_HASH_LEN {
        let hi = hex_val(b[i * 2])?;
        let lo = hex_val(b[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    out[RAW_HASH_LEN..].copy_from_slice(&group.to_be_bytes());
    Some(out)
}

impl PartialEq for PresKey {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Raw(a), Self::Raw(b)) => a == b,
            (Self::RawVar(a), Self::RawVar(b)) => a == b,
            (Self::KidSmall(a, la), Self::KidSmall(b, lb)) => {
                la == lb && a[..*la as usize] == b[..*lb as usize]
            }
            (Self::KidHeap(a), Self::KidHeap(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for PresKey {}

impl Hash for PresKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Raw-key and kid-string domains are tagged separately so equal bytes
        // in the two domains never alias. Length is hashed explicitly.
        let (domain, bytes): (u8, &[u8]) = match self {
            Self::Raw(b) => (0, &b[..]),
            Self::RawVar(b) => (0, &b[..]),
            Self::KidSmall(b, len) => (1, &b[..*len as usize]),
            Self::KidHeap(b) => (1, &b[..]),
        };
        state.write_u8(domain);
        state.write_usize(bytes.len());
        state.write(bytes);
    }
}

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
    adds: HashMap<PresKey, u64>,
    removes: HashMap<PresKey, u64>,
    own_writes: HashSet<PresKey>,
    pending_writes: HashSet<PresKey>,
    absent: HashMap<PresKey, AbsentEntry>,
    cooldown: HashMap<PresKey, CooldownEntry>,
    /// Active claim hints from kvcat deltas: key -> local expiry mono_ms.
    tentative: HashMap<PresKey, u64>,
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
            self.own_writes
                .retain(|k| !k.with_kid_slice(|kid| f.contains(kid)));
        }
    }

    fn apply_add_key(&mut self, key: PresKey, seq: u64) {
        self.removes.remove(&key);
        self.tentative.remove(&key);
        let clear_absent = self.absent.get(&key).is_some_and(|a| seq > a.seq);
        if clear_absent {
            self.absent.remove(&key);
        }
        self.cooldown.remove(&key);
        self.adds.insert(key, seq);
    }

    pub fn apply_add(&mut self, key: &str, seq: u64) {
        self.apply_add_key(PresKey::from_kid(key), seq);
    }

    pub fn apply_add_raw(&mut self, offload_key: &[u8], seq: u64) {
        if let Some(key) = PresKey::from_raw(offload_key) {
            self.apply_add_key(key, seq);
        }
    }

    fn apply_remove_key(&mut self, key: PresKey, seq: u64) {
        self.adds.remove(&key);
        self.own_writes.remove(&key);
        self.tentative.remove(&key);
        self.removes.insert(key, seq);
    }

    pub fn apply_remove(&mut self, key: &str, seq: u64) {
        self.apply_remove_key(PresKey::from_kid(key), seq);
    }

    pub fn apply_remove_raw(&mut self, offload_key: &[u8], seq: u64) {
        if let Some(key) = PresKey::from_raw(offload_key) {
            self.apply_remove_key(key, seq);
        }
    }

    fn add_own_write_key(&mut self, key: PresKey) {
        self.own_writes.insert(key);
    }

    pub fn add_own_write(&mut self, key: &str) {
        self.add_own_write_key(PresKey::from_kid(key));
    }

    pub fn add_own_write_raw(&mut self, offload_key: &[u8]) {
        if let Some(key) = PresKey::from_raw(offload_key) {
            self.add_own_write_key(key);
        }
    }

    fn add_pending_write_key(&mut self, key: PresKey) {
        self.pending_writes.insert(key);
    }

    pub fn add_pending_write(&mut self, key: &str) {
        self.add_pending_write_key(PresKey::from_kid(key));
    }

    pub fn add_pending_write_raw(&mut self, offload_key: &[u8]) {
        if let Some(key) = PresKey::from_raw(offload_key) {
            self.add_pending_write_key(key);
        }
    }

    fn remove_pending_write_key(&mut self, key: &PresKey) {
        self.pending_writes.remove(key);
    }

    pub fn remove_pending_write(&mut self, key: &str) {
        self.remove_pending_write_key(&PresKey::from_kid(key));
    }

    pub fn remove_pending_write_raw(&mut self, offload_key: &[u8]) {
        if let Some(key) = PresKey::from_raw(offload_key) {
            self.remove_pending_write_key(&key);
        }
    }

    fn mark_absent_key(&mut self, key: PresKey, seq: u64, now_ms: u64) {
        self.absent.insert(key, AbsentEntry { seq, at_ms: now_ms });
    }

    pub fn mark_absent(&mut self, key: &str, seq: u64, now_ms: u64) {
        self.mark_absent_key(PresKey::from_kid(key), seq, now_ms);
    }

    pub fn mark_absent_raw(&mut self, offload_key: &[u8], seq: u64, now_ms: u64) {
        if let Some(key) = PresKey::from_raw(offload_key) {
            self.mark_absent_key(key, seq, now_ms);
        }
    }

    pub fn prune_expired(&mut self, now_ms: u64) {
        let ttl_ms = ABSENT_TTL_S * 1000;
        self.absent
            .retain(|_, a| now_ms.saturating_sub(a.at_ms) < ttl_ms);
        self.cooldown.retain(|_, c| c.until_ms > now_ms);
        self.tentative.retain(|_, exp| *exp > now_ms);
    }

    /// Drop delta adds/removes already covered by the current snapshot.
    /// Skipped when no snapshot filter is present (snapshot_seq may still be
    /// non-zero after a failed/filterless decode); pruning against a missing
    /// filter would drop entries that maybe_present still relies on.
    pub fn prune_delta(&mut self) {
        if self.snapshot.is_none() {
            return;
        }
        let seq = self.snapshot_seq;
        self.adds.retain(|_, s| *s > seq);
        self.removes.retain(|_, s| *s > seq);
    }

    /// Record a bounded local cooldown for a key that failed deterministically
    /// (FAIL_LOCAL / parent mismatch etc.). A key in cooldown fast-fails without
    /// issuing another S3 request until it expires or a success clears it.
    fn mark_cooldown_key(&mut self, key: PresKey, now_ms: u64, ttl_ms: u64, reason: &str) {
        self.cooldown.retain(|_, c| c.until_ms > now_ms);
        if !self.cooldown.contains_key(&key) && self.cooldown.len() >= KEY_COOLDOWN_CAP {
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
            key,
            CooldownEntry {
                until_ms: now_ms.saturating_add(ttl_ms),
                reason: reason.to_string(),
            },
        );
    }

    pub fn mark_cooldown(&mut self, key: &str, now_ms: u64, ttl_ms: u64, reason: &str) {
        self.mark_cooldown_key(PresKey::from_kid(key), now_ms, ttl_ms, reason);
    }

    pub fn mark_cooldown_raw(
        &mut self,
        offload_key: &[u8],
        now_ms: u64,
        ttl_ms: u64,
        reason: &str,
    ) {
        if let Some(key) = PresKey::from_raw(offload_key) {
            self.mark_cooldown_key(key, now_ms, ttl_ms, reason);
        }
    }

    fn in_cooldown_key(&self, key: &PresKey, now_ms: u64) -> bool {
        self.cooldown.get(key).is_some_and(|c| c.until_ms > now_ms)
    }

    pub fn in_cooldown(&self, key: &str, now_ms: u64) -> bool {
        self.in_cooldown_key(&PresKey::from_kid(key), now_ms)
    }

    pub fn in_cooldown_raw(&self, offload_key: &[u8], now_ms: u64) -> bool {
        PresKey::from_raw(offload_key).is_some_and(|key| self.in_cooldown_key(&key, now_ms))
    }

    fn cooldown_reason_key(&self, key: &PresKey, now_ms: u64) -> Option<&str> {
        self.cooldown
            .get(key)
            .filter(|c| c.until_ms > now_ms)
            .map(|c| c.reason.as_str())
    }

    pub fn cooldown_reason(&self, key: &str, now_ms: u64) -> Option<&str> {
        self.cooldown_reason_key(&PresKey::from_kid(key), now_ms)
    }

    /// Read-lock friendly existence check used before taking the presence
    /// write lock to clear a cooldown on the GET success path.
    fn has_cooldown_key(&self, key: &PresKey) -> bool {
        self.cooldown.contains_key(key)
    }

    pub fn has_cooldown(&self, key: &str) -> bool {
        self.has_cooldown_key(&PresKey::from_kid(key))
    }

    pub fn has_cooldown_raw(&self, offload_key: &[u8]) -> bool {
        PresKey::from_raw(offload_key).is_some_and(|key| self.has_cooldown_key(&key))
    }

    fn clear_cooldown_key(&mut self, key: &PresKey) {
        self.cooldown.remove(key);
    }

    pub fn clear_cooldown(&mut self, key: &str) {
        self.clear_cooldown_key(&PresKey::from_kid(key));
    }

    pub fn clear_cooldown_raw(&mut self, offload_key: &[u8]) {
        if let Some(key) = PresKey::from_raw(offload_key) {
            self.clear_cooldown_key(&key);
        }
    }

    pub fn cooldown_count(&self) -> usize {
        self.cooldown.len()
    }

    pub fn reset(&mut self) {
        *self = Presence::default();
    }

    fn is_absent_now_key(&self, key: &PresKey, now_ms: u64) -> bool {
        self.absent
            .get(key)
            .is_some_and(|a| now_ms.saturating_sub(a.at_ms) < ABSENT_TTL_S * 1000)
    }

    pub fn is_absent(&self, key: &str, now_ms: u64) -> bool {
        self.is_absent_now_key(&PresKey::from_kid(key), now_ms)
    }

    pub fn is_absent_raw(&self, offload_key: &[u8], now_ms: u64) -> bool {
        PresKey::from_raw(offload_key).is_some_and(|key| self.is_absent_now_key(&key, now_ms))
    }

    fn maybe_present_key(&self, key: &PresKey, now_ms: u64) -> bool {
        if self.is_absent_now_key(key, now_ms) {
            return false;
        }
        if self.removes.contains_key(key) {
            return false;
        }
        if self.adds.contains_key(key) || self.own_writes.contains(key) {
            return true;
        }
        match &self.snapshot {
            Some(f) => key.with_kid_slice(|kid| f.contains(kid)),
            None => false,
        }
    }

    pub fn maybe_present(&self, key: &str, now_ms: u64) -> bool {
        self.maybe_present_key(&PresKey::from_kid(key), now_ms)
    }

    pub fn maybe_present_raw(&self, offload_key: &[u8], now_ms: u64) -> bool {
        PresKey::from_raw(offload_key).is_some_and(|key| self.maybe_present_key(&key, now_ms))
    }

    fn maybe_present_for_write_key(&self, key: &PresKey, now_ms: u64) -> bool {
        if self.maybe_present_key(key, now_ms) {
            return true;
        }
        self.pending_writes.contains(key)
    }

    /// Presence for write-side prefix closure/dedup: a key whose PUT was
    /// already submitted counts as present even before the PUT completes.
    /// Read lookup must keep using maybe_present() so it never fetches an
    /// object that is still being uploaded.
    pub fn maybe_present_for_write(&self, key: &str, now_ms: u64) -> bool {
        self.maybe_present_for_write_key(&PresKey::from_kid(key), now_ms)
    }

    pub fn maybe_present_for_write_raw(&self, offload_key: &[u8], now_ms: u64) -> bool {
        PresKey::from_raw(offload_key)
            .is_some_and(|key| self.maybe_present_for_write_key(&key, now_ms))
    }

    /// Replace the tentative hint set with one delta response. Expired or
    /// zero-TTL entries are skipped, expiry is local `now_ms + ttl_ms`
    /// (saturating), and entries beyond `TENTATIVE_CAP` are ignored in the
    /// stable input order so the map stays bounded.
    pub fn set_tentative_kids<'a, I>(&mut self, entries: I, now_ms: u64)
    where
        I: IntoIterator<Item = (&'a str, u64)>,
    {
        let mut next: HashMap<PresKey, u64> = HashMap::new();
        for (kid, ttl_ms) in entries {
            if next.len() >= TENTATIVE_CAP {
                break;
            }
            let expiry = now_ms.saturating_add(ttl_ms);
            if expiry > now_ms {
                next.insert(PresKey::from_kid(kid), expiry);
            }
        }
        self.tentative = next;
    }

    fn is_tentative_key(&self, key: &PresKey, now_ms: u64) -> bool {
        self.tentative.get(key).is_some_and(|exp| *exp > now_ms)
            && !self.removes.contains_key(key)
            && !self.maybe_present_key(key, now_ms)
            && !self.is_absent_now_key(key, now_ms)
            && !self.in_cooldown_key(key, now_ms)
    }

    pub fn is_tentative(&self, key: &str, now_ms: u64) -> bool {
        self.is_tentative_key(&PresKey::from_kid(key), now_ms)
    }

    pub fn is_tentative_raw(&self, offload_key: &[u8], now_ms: u64) -> bool {
        PresKey::from_raw(offload_key).is_some_and(|key| self.is_tentative_key(&key, now_ms))
    }

    pub fn tentative_count(&self) -> usize {
        self.tentative.len()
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
}
