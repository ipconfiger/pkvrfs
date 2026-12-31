use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use crate::config::ABSENT_TTL_S;
use kvs3_common::fuse16::Fuse16;
use kvs3_common::key::{key_id_from_offload, key_id_from_offload_into, key_id_into};
use kvs3_common::snapfmt::Filter;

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

/// DP-10/DP-11 segmented tentative entry keyed by its first row.
#[derive(Debug, Clone, Copy, Default)]
struct TentSeg {
    /// First row's due time (monotonic ms); 0 = unknown.
    first_due_ms: u64,
    /// Last covered row's due time; equals first_due for single-row segments.
    last_due_ms: u64,
    /// Ignore after this instant (claim TTL).
    exp_ms: u64,
    rows: u32,
    last8: [u8; 8],
    has_last: bool,
}

/// Local existence filter: snapshot + delta sets + own writes - removes - absent.
/// Also holds a bounded per-key deterministic-failure cooldown map (R2-23).
#[derive(Default)]
pub struct Presence {
    snapshot: Option<Filter>,
    snapshot_seq: u64,
    snapshot_keys: u64,
    adds: HashMap<PresKey, u64>,
    removes: HashMap<PresKey, u64>,
    own_writes: HashSet<PresKey>,
    pending_writes: HashSet<PresKey>,
    absent: HashMap<PresKey, AbsentEntry>,
    cooldown: HashMap<PresKey, CooldownEntry>,
    /// Active claim hints/segments from kvcat deltas keyed by first row.
    tentative: HashMap<PresKey, TentSeg>,
}

impl Presence {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn apply_snapshot(&mut self, seq: u64, filter: Option<Fuse16>, keys: u64) {
        self.apply_snapshot_filter(seq, filter.map(Filter::Fuse16), keys);
    }

    pub fn apply_snapshot_filter(&mut self, seq: u64, filter: Option<Filter>, keys: u64) {
        self.snapshot = filter;
        self.snapshot_seq = seq;
        self.snapshot_keys = keys;
        self.adds.retain(|_, s| *s > seq);
        self.removes.retain(|_, s| *s > seq);
        if let Some(f) = &self.snapshot {
            self.own_writes
                .retain(|k| !k.with_kid_slice(|kid| f.contains_kid_bytes(kid)));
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
        self.tentative.retain(|_, seg| seg.exp_ms > now_ms);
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
            Some(f) => match key {
                PresKey::Raw(raw) => f.contains_raw(&raw[..]),
                _ => key.with_kid_slice(|kid| f.contains_kid_bytes(kid)),
            },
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
        let mut next: HashMap<PresKey, TentSeg> = HashMap::new();
        for (kid, ttl_ms) in entries {
            if next.len() >= TENTATIVE_CAP {
                break;
            }
            let expiry = now_ms.saturating_add(ttl_ms);
            if expiry > now_ms {
                next.insert(
                    PresKey::from_kid(kid),
                    TentSeg {
                        first_due_ms: expiry,
                        last_due_ms: expiry,
                        exp_ms: expiry,
                        rows: 1,
                        last8: [0u8; 8],
                        has_last: false,
                    },
                );
            }
        }
        self.tentative = next;
    }

    /// Replace tentative hints from delta segments (DP-11 §3.4). Entries owned
    /// by this instance (owner16 match) are ignored; zero-TTL/expired entries
    /// are skipped and the map is capped by TENTATIVE_CAP segments.
    pub fn set_tentative_segments(
        &mut self,
        entries: &[kvs3_common::proto::TentativeKey],
        now_ms: u64,
        own16: Option<&str>,
    ) {
        let mut next: HashMap<PresKey, TentSeg> = HashMap::new();
        for t in entries {
            if next.len() >= TENTATIVE_CAP {
                break;
            }
            if let Some(own) = own16 {
                if !t.owner16.is_empty() && t.owner16 == own {
                    continue;
                }
            }
            let expiry = now_ms.saturating_add(t.ttl_ms);
            if expiry <= now_ms {
                continue;
            }
            let rows = t.rows.max(1);
            let first_due = if t.eta_ms > 0 {
                now_ms.saturating_add(t.eta_ms)
            } else {
                0
            };
            let last_due = if rows <= 1 {
                first_due
            } else if t.last_eta_ms > 0 {
                now_ms.saturating_add(t.last_eta_ms)
            } else {
                0
            };
            let mut last8 = [0u8; 8];
            let mut has_last = false;
            if rows > 1 && t.last16.len() == 16 {
                if let Ok(v) = hex::decode(&t.last16) {
                    if v.len() == 8 {
                        last8.copy_from_slice(&v);
                        has_last = true;
                    }
                }
            }
            next.insert(
                PresKey::from_kid(&t.key),
                TentSeg {
                    first_due_ms: first_due,
                    last_due_ms: last_due,
                    exp_ms: expiry,
                    rows,
                    last8,
                    has_last,
                },
            );
        }
        self.tentative = next;
    }

    fn live_seg(&self, key: &PresKey, now_ms: u64) -> Option<&TentSeg> {
        let seg = self.tentative.get(key)?;
        if seg.exp_ms <= now_ms
            || self.removes.contains_key(key)
            || self.maybe_present_key(key, now_ms)
            || self.is_absent_now_key(key, now_ms)
            || self.in_cooldown_key(key, now_ms)
        {
            return None;
        }
        Some(seg)
    }

    fn is_tentative_key(&self, key: &PresKey, now_ms: u64) -> bool {
        self.live_seg(key, now_ms).is_some()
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

    fn readable_key(&self, key: &PresKey, now_ms: u64) -> bool {
        self.maybe_present_key(key, now_ms) && !self.in_cooldown_key(key, now_ms)
    }

    /// Contiguous readable run from the first key: (rows, is_next_tentative).
    /// DP-08: avoids formatting kid strings and takes the read lock once.
    pub fn run_from_raw(&self, keys: &[&[u8]], now_ms: u64) -> (usize, bool) {
        for (i, k) in keys.iter().enumerate() {
            let Some(pk) = PresKey::from_raw(k) else {
                return (i, false);
            };
            if !self.readable_key(&pk, now_ms) {
                return (i, self.is_tentative_key(&pk, now_ms));
            }
        }
        (keys.len(), false)
    }

    /// Contiguous run of present-or-tentative keys starting at `start`, and
    /// the maximum remaining ETA in ms (None when unknown). DP-10.
    pub fn tentative_run_from_raw(
        &self,
        keys: &[&[u8]],
        start: usize,
        now_ms: u64,
    ) -> (usize, Option<i64>) {
        let mut i = start;
        let mut eta = 0i64;
        let mut unknown = false;
        let mut saw = false;
        while i < keys.len() {
            let Some(pk) = PresKey::from_raw(keys[i]) else {
                break;
            };
            if self.readable_key(&pk, now_ms) {
                i += 1;
                continue;
            }
            let Some(seg) = self.live_seg(&pk, now_ms) else {
                break;
            };
            saw = true;
            let rows = seg.rows.max(1) as usize;
            let last = i.saturating_add(rows - 1);
            let whole = last == i
                || (last < keys.len()
                    && seg.has_last
                    && keys[last].len() >= 8
                    && keys[last][..8] == seg.last8);
            let (m, due) = if whole {
                (last - i + 1, seg.last_due_ms)
            } else {
                (1, seg.first_due_ms)
            };
            if due == 0 {
                unknown = true;
            } else {
                let rem = if due > now_ms {
                    (due - now_ms) as i64
                } else {
                    (now_ms - due).max(1) as i64
                };
                eta = eta.max(rem);
            }
            i += m;
            if !whole {
                break;
            }
        }
        if !saw {
            return (0, None);
        }
        (i - start, if unknown { None } else { Some(eta) })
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
#[path = "tests/presence.rs"]
mod tests;
