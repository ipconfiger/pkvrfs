use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::Bound;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use base64::Engine as _;
use bytes::Bytes;
use kvs3_common::fuse16::{FilterSnapshot, Fuse16};
use kvs3_common::ns::Descriptor;
use kvs3_common::proto::*;
use kvs3_common::s3::{ObjectStore, PutObjectResult, StoreError};
use kvs3_common::snapfmt::{decode_snapshot_bytes, encode_snapshot_binary_parts};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::dwpd::{DwpdTracker, TokenBucket};
use crate::shares::{jain, read_demand_shares, weighted_max_min};

pub const SHARE_TTL_MS: u64 = 5000;
pub const HEARTBEAT_ACTIVE_MS: u64 = 5000;
pub const FRONTIER_TTL_MS: u64 = 6 * 3600 * 1000;
/// Exponential backoff for retrying failed S3 deletes of tombstones.
pub const GC_RETRY_BASE_MS: u64 = 5_000;
pub const GC_RETRY_MAX_MS: u64 = 300_000;
pub const GC_RETRY_MAX_FAILURES: u32 = 10;
/// Soft upper bound on tentative hints carried by one delta response when the
/// configured delta resync limit is unlimited; larger claim sets truncate
/// deterministically after sorting by key.
pub const TENTATIVE_MAX_KEYS: usize = 100_000;

/// Deterministic exponential backoff delay for the nth failed delete.
pub fn gc_retry_delay_ms(failures: u32) -> u64 {
    let exp = failures.saturating_sub(1).min(20);
    GC_RETRY_BASE_MS
        .saturating_mul(1u64 << exp)
        .min(GC_RETRY_MAX_MS)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct GcRetryState {
    pub failures: u32,
    pub next_at_ms: u64,
}

fn d_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Class {
    Auto,
    Session,
    Shared,
}

impl Class {
    pub fn parse(s: &str) -> Self {
        match s {
            "session" => Class::Session,
            "shared" => Class::Shared,
            _ => Class::Auto,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Class::Auto => "auto",
            Class::Session => "session",
            Class::Shared => "shared",
        }
    }
    pub fn order(&self) -> u8 {
        match self {
            Class::Auto => 0,
            Class::Session => 1,
            Class::Shared => 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum ObjState {
    Present,
    Tomb { at_ms: u64 },
}

/// Durability class for objects: `Durable` (default, legacy behavior) or
/// `Temp` (disposable objects with short TTL/grace and optional temp bucket).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Durability {
    Temp,
    #[default]
    Durable,
}

impl Durability {
    /// Parse an ObjMeta durability string; empty or unknown defaults to durable.
    pub fn parse(s: &str) -> Self {
        if s.trim().eq_ignore_ascii_case("temp") {
            Self::Temp
        } else {
            Self::Durable
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Temp => "temp",
            Self::Durable => "durable",
        }
    }

    /// Wire value for delta/publish ObjMeta: durable stays empty for legacy
    /// wire compatibility; temp is explicit.
    pub fn meta_string(self) -> String {
        match self {
            Self::Temp => "temp".to_string(),
            Self::Durable => String::new(),
        }
    }

    /// Physical S3 bucket for objects of this durability class.
    pub fn bucket(self, cfg: &Config) -> &str {
        match self {
            Self::Temp => cfg
                .temp_bucket
                .as_deref()
                .filter(|b| !b.is_empty())
                .unwrap_or(&cfg.s3_bucket),
            Self::Durable => &cfg.s3_bucket,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Obj {
    pub len: u32,
    pub pos: u32,
    pub parent: String,
    pub class: Class,
    pub xxh3: String,
    pub t_store: u64,
    pub t_access: u64,
    pub hits: u32,
    pub state: ObjState,
    /// Durability class; missing in legacy persisted state defaults durable.
    #[serde(default)]
    pub durability: Durability,
    /// Segment object key for packed chunks (empty = legacy one-row object).
    #[serde(default)]
    pub seg: String,
    /// Byte offset of the row inside the segment object.
    #[serde(default)]
    pub seg_off: u32,
    /// Per-chunk MAC (segment path, filled by engine; empty for legacy).
    #[serde(default)]
    pub mac: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claim {
    pub owner: String,
    pub exp_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Frontier {
    pub reqs: HashSet<String>,
    pub last_ms: u64,
}

#[derive(Debug, Clone)]
pub struct SnapshotCache {
    pub seq: u64,
    /// Lazy decoded JSON view: built only when the legacy ?format=json
    /// endpoint needs it; binary is the canonical cached form.
    pub snapshot: Option<Arc<Snapshot>>,
    pub binary: Bytes,
}

pub type LeafKey = (u8, u64, String);

/// Random identity for a fresh NsState incarnation. Included in the persisted
/// state and in WAL objects so a stale WAL left behind by a reclaimed
/// namespace can never be replayed into a re-created namespace that happens
/// to reuse the same sequence number.
fn fresh_state_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let now = real_now_ms();
    (now.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ ((std::process::id() as u64) << 32)
        ^ n.wrapping_mul(0xBF58_476D_1CE4_E5B9))
        | 1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NsState {
    pub objs: HashMap<String, Obj>,
    pub child_count: HashMap<String, u32>,
    pub claims: HashMap<String, Claim>,
    pub frontier: HashMap<String, Frontier>,
    pub log: VecDeque<Delta>,
    pub descriptor: Option<Descriptor>,
    pub snapshot: Option<Snapshot>,
    #[serde(skip)]
    pub filter: Option<Fuse16>,
    /// Identity of this namespace incarnation, persisted with state-latest and
    /// checked against the WAL base. Defaults to a fresh random id for legacy
    /// state objects that predate this field.
    #[serde(default = "fresh_state_id")]
    pub state_id: u64,
    pub seq: u64,
    pub last_snapshot_adds: u64,
    #[serde(default = "d_true")]
    pub read_enabled: bool,
    #[serde(default = "d_true")]
    pub write_enabled: bool,
    // Incrementally maintained derived state (rebuilt on load, never persisted).
    #[serde(skip)]
    pub present_keys: BTreeSet<String>,
    #[serde(skip)]
    pub leaf_index: BTreeSet<LeafKey>,
    #[serde(skip)]
    pub due_index: BTreeSet<(u64, String)>,
    /// Present Temp objects indexed by t_store for TTL expiry without scanning
    /// all objects.
    #[serde(skip)]
    pub temp_index: BTreeSet<(u64, String)>,
    /// Durable timestamps split out of due_index so purge can apply the
    /// durability-specific grace independently (perf: avoid scanning the
    /// other class's future window).
    #[serde(skip)]
    pub durable_due_index: BTreeSet<(u64, String)>,
    #[serde(skip)]
    pub temp_due_index: BTreeSet<(u64, String)>,
    /// Reference counts of Present chunks per segment object key. Rebuilt on
    /// load/replay, never persisted.
    #[serde(skip)]
    pub seg_refs: HashMap<String, u32>,
    #[serde(skip)]
    pub present_count: u64,
    #[serde(skip)]
    pub tomb_count: u64,
    /// Logical sum of len over Present objects.
    #[serde(skip)]
    pub present_bytes: u64,
    /// Logical sum of len over Tomb objects.
    #[serde(skip)]
    pub tomb_bytes: u64,
    #[serde(skip)]
    pub log_capacity: usize,
    #[serde(default)]
    pub last_active_ms: u64,
    /// Per-key GC delete failure counters / next retry time (derived, not persisted).
    #[serde(skip)]
    pub gc_retry: HashMap<String, GcRetryState>,
    /// Due retry schedule for keys in backoff (sorted by next_at_ms, key).
    #[serde(skip)]
    pub gc_retry_due: BTreeSet<(u64, String)>,
    /// Monotonic generation bumped whenever descriptor-only metadata changes
    /// (first descriptor write / none_hash_fp fill). Not persisted itself;
    /// state persistence compares it with the last persisted baseline.
    #[serde(skip)]
    pub meta_dirty_gen: u64,
}

impl Default for NsState {
    fn default() -> Self {
        Self {
            objs: HashMap::new(),
            child_count: HashMap::new(),
            claims: HashMap::new(),
            frontier: HashMap::new(),
            log: VecDeque::new(),
            descriptor: None,
            snapshot: None,
            filter: None,
            state_id: fresh_state_id(),
            seq: 0,
            last_snapshot_adds: 0,
            read_enabled: true,
            write_enabled: true,
            present_keys: BTreeSet::new(),
            leaf_index: BTreeSet::new(),
            due_index: BTreeSet::new(),
            temp_index: BTreeSet::new(),
            durable_due_index: BTreeSet::new(),
            temp_due_index: BTreeSet::new(),
            seg_refs: HashMap::new(),
            present_count: 0,
            tomb_count: 0,
            present_bytes: 0,
            tomb_bytes: 0,
            log_capacity: 8000,
            last_active_ms: 0,
            gc_retry: HashMap::new(),
            gc_retry_due: BTreeSet::new(),
            meta_dirty_gen: 0,
        }
    }
}

impl NsState {
    pub fn touch(&mut self, now_ms: u64) {
        if now_ms > self.last_active_ms {
            self.last_active_ms = now_ms;
        }
    }

    pub fn set_log_capacity(&mut self, cap: usize) {
        self.log_capacity = cap.max(1);
        while self.log.len() > self.log_capacity {
            self.log.pop_front();
        }
    }

    pub fn present_keys(&self) -> Vec<String> {
        self.present_keys.iter().cloned().collect()
    }

    pub fn present_count(&self) -> u64 {
        self.present_count
    }

    pub fn tombstone_count(&self) -> u64 {
        self.tomb_count
    }

    pub fn ensure_filter(&mut self) {
        if self.filter.is_none() {
            if let Some(snap) = &self.snapshot {
                if let Some(f) = &snap.filter {
                    self.filter = Fuse16::from_snapshot(f).ok();
                }
            }
        }
    }

    pub(crate) fn due_insert_for(&mut self, key: &str, at_ms: u64, durability: Durability) {
        let entry = (at_ms, key.to_string());
        self.due_index.insert(entry.clone());
        match durability {
            Durability::Temp => {
                self.temp_due_index.insert(entry);
            }
            Durability::Durable => {
                self.durable_due_index.insert(entry);
            }
        }
    }

    pub(crate) fn due_remove_for(&mut self, key: &str, at_ms: u64, durability: Durability) -> bool {
        let entry = (at_ms, key.to_string());
        match durability {
            Durability::Temp => {
                self.temp_due_index.remove(&entry);
            }
            Durability::Durable => {
                self.durable_due_index.remove(&entry);
            }
        }
        self.due_index.remove(&entry)
    }

    fn temp_index_add(&mut self, key: &str, t_store: u64) {
        self.temp_index.insert((t_store, key.to_string()));
    }

    fn temp_index_remove(&mut self, key: &str, t_store: u64) {
        self.temp_index.remove(&(t_store, key.to_string()));
    }

    fn seg_ref_inc(&mut self, seg: &str) {
        if seg.is_empty() {
            return;
        }
        let c = self.seg_refs.entry(seg.to_string()).or_insert(0);
        *c = c.saturating_add(1);
    }

    fn seg_ref_dec(&mut self, seg: &str) {
        if seg.is_empty() {
            return;
        }
        if let Some(c) = self.seg_refs.get_mut(seg) {
            if *c <= 1 {
                self.seg_refs.remove(seg);
            } else {
                *c -= 1;
            }
        }
    }

    /// Number of Present chunks referencing a segment object key.
    pub fn seg_ref_count(&self, seg: &str) -> u32 {
        self.seg_refs.get(seg).copied().unwrap_or(0)
    }

    /// Recompute every derived counter/index from `objs` (startup/load path).
    pub fn rebuild_indexes(&mut self) {
        self.present_keys.clear();
        self.leaf_index.clear();
        self.due_index.clear();
        self.temp_index.clear();
        self.durable_due_index.clear();
        self.temp_due_index.clear();
        self.seg_refs.clear();
        self.gc_retry.clear();
        self.gc_retry_due.clear();
        self.present_count = 0;
        self.tomb_count = 0;
        self.present_bytes = 0;
        self.tomb_bytes = 0;
        let mut cc: HashMap<String, u32> = HashMap::new();
        let mut temp_adds: Vec<(String, u64)> = Vec::new();
        let mut due_adds: Vec<(String, u64, Durability)> = Vec::new();
        let mut seg_refs: HashMap<String, u32> = HashMap::new();
        for (k, o) in &self.objs {
            match o.state {
                ObjState::Present => {
                    self.present_count += 1;
                    self.present_bytes = self.present_bytes.saturating_add(o.len as u64);
                    self.present_keys.insert(k.clone());
                    if !o.seg.is_empty() {
                        let c = seg_refs.entry(o.seg.clone()).or_insert(0);
                        *c = c.saturating_add(1);
                    }
                    if o.durability == Durability::Temp {
                        temp_adds.push((k.clone(), o.t_store));
                    }
                    if !o.parent.is_empty() && o.parent != "-" {
                        *cc.entry(o.parent.clone()).or_insert(0) += 1;
                    }
                }
                ObjState::Tomb { at_ms } => {
                    self.tomb_count += 1;
                    self.tomb_bytes = self.tomb_bytes.saturating_add(o.len as u64);
                    due_adds.push((k.clone(), at_ms, o.durability));
                }
            }
        }
        self.seg_refs = seg_refs;
        for (k, t_store) in temp_adds {
            self.temp_index_add(&k, t_store);
        }
        for (k, at_ms, dur) in due_adds {
            self.due_insert_for(&k, at_ms, dur);
        }
        self.child_count = cc;
        for (k, o) in &self.objs {
            if matches!(o.state, ObjState::Present)
                && self.child_count.get(k).copied().unwrap_or(0) == 0
            {
                self.leaf_index
                    .insert((o.class.order(), o.t_access, k.clone()));
            }
        }
    }

    pub fn rebuild_snapshot(&mut self, ns: &str, now_ms: u64) -> Result<Snapshot, String> {
        let mut keys: Vec<Vec<u8>> = self
            .present_keys
            .iter()
            .map(|k| k.as_bytes().to_vec())
            .collect();
        keys.sort();
        let filter = Fuse16::build(&keys).map_err(|e| e.to_string())?;
        let snap = Snapshot {
            ns: ns.to_string(),
            seq: self.seq,
            keys: keys.len() as u64,
            filter: Some(filter.to_snapshot()),
            built_at_ms: now_ms,
        };
        self.snapshot = Some(snap.clone());
        self.filter = Some(filter);
        self.last_snapshot_adds = 0;
        Ok(snap)
    }

    pub fn append_delta(&mut self, adds: Vec<ObjMeta>, removes: Vec<String>) {
        self.seq += 1;
        let seq = self.seq;
        let added = adds.len() as u64;
        self.log.push_back(Delta {
            seq,
            adds,
            removes,
            tentative: Vec::new(),
        });
        let cap = self.log_capacity.max(1);
        while self.log.len() > cap {
            self.log.pop_front();
        }
        self.last_snapshot_adds = self.last_snapshot_adds.saturating_add(added);
    }

    fn add_obj_meta(o: &Obj, key: &str) -> ObjMeta {
        ObjMeta {
            key: key.to_string(),
            len: o.len,
            pos: o.pos,
            parent: o.parent.clone(),
            class: o.class.as_str().to_string(),
            xxh3: o.xxh3.clone(),
            durability: o.durability.meta_string(),
            seg: o.seg.clone(),
            seg_off: o.seg_off,
            mac: o.mac.clone(),
        }
    }

    fn remove_leaf_for(&mut self, key: &str) {
        if let Some(o) = self.objs.get(key) {
            if matches!(o.state, ObjState::Present) {
                self.leaf_index
                    .remove(&(o.class.order(), o.t_access, key.to_string()));
            }
        }
    }

    fn maybe_add_leaf_for(&mut self, key: &str) {
        let is_leaf = self.child_count.get(key).copied().unwrap_or(0) == 0;
        if !is_leaf {
            return;
        }
        if let Some(o) = self.objs.get(key) {
            if matches!(o.state, ObjState::Present) {
                self.leaf_index
                    .insert((o.class.order(), o.t_access, key.to_string()));
            }
        }
    }

    fn parent_inc(&mut self, parent: &str) {
        if parent.is_empty() || parent == "-" {
            return;
        }
        let prev = self.child_count.get(parent).copied().unwrap_or(0);
        if prev == 0 {
            if let Some(p) = self.objs.get(parent) {
                if matches!(p.state, ObjState::Present) {
                    self.leaf_index
                        .remove(&(p.class.order(), p.t_access, parent.to_string()));
                }
            }
        }
        let entry = self.child_count.entry(parent.to_string()).or_insert(0);
        *entry = entry.saturating_add(1);
    }

    fn parent_dec(&mut self, parent: &str) {
        if parent.is_empty() || parent == "-" {
            return;
        }
        let mut now_zero = false;
        if let Some(c) = self.child_count.get_mut(parent) {
            if *c > 0 {
                *c -= 1;
            }
            now_zero = *c == 0;
        }
        if now_zero {
            self.child_count.remove(parent);
            if let Some(p) = self.objs.get(parent) {
                if matches!(p.state, ObjState::Present) {
                    self.leaf_index
                        .insert((p.class.order(), p.t_access, parent.to_string()));
                }
            }
        }
    }

    /// Drop GC retry / poison bookkeeping for a key that was purged or
    /// re-published (recovery path for isolated keys).
    pub fn gc_clear_retry(&mut self, key: &str) {
        if let Some(prev) = self.gc_retry.remove(key) {
            if prev.next_at_ms > 0 {
                self.gc_retry_due
                    .remove(&(prev.next_at_ms, key.to_string()));
            }
        }
    }

    /// Record a failed physical delete for a tombstone. The key is rescheduled
    /// into the future with exponential backoff (updating both due_index and
    /// ObjState::Tomb.at_ms), or isolated after GC_RETRY_MAX_FAILURES.
    /// Returns true when the key has just been poisoned/isolated.
    pub fn gc_record_delete_failure(&mut self, key: &str, now_ms: u64) -> bool {
        let Some((ObjState::Tomb { at_ms: old_at }, dur)) =
            self.objs.get(key).map(|o| (o.state.clone(), o.durability))
        else {
            self.gc_clear_retry(key);
            return false;
        };
        let prev = self.gc_retry.get(key).copied();
        let failures = prev.map(|r| r.failures).unwrap_or(0).saturating_add(1);
        if let Some(p) = prev {
            if p.next_at_ms > 0 {
                self.gc_retry_due.remove(&(p.next_at_ms, key.to_string()));
            }
        }
        if failures >= GC_RETRY_MAX_FAILURES {
            // Isolate: remove from all indexes but keep the tombstone and
            // its failure count so republish/purge can recover it.
            self.due_remove_for(key, old_at, dur);
            self.gc_retry.insert(
                key.to_string(),
                GcRetryState {
                    failures,
                    next_at_ms: 0,
                },
            );
            return true;
        }
        let new_at = now_ms.saturating_add(gc_retry_delay_ms(failures));
        self.due_remove_for(key, old_at, dur);
        if let Some(o) = self.objs.get_mut(key) {
            if let ObjState::Tomb { at_ms } = &mut o.state {
                *at_ms = new_at;
            }
        }
        self.due_insert_for(key, new_at, dur);
        self.gc_retry_due.insert((new_at, key.to_string()));
        self.gc_retry.insert(
            key.to_string(),
            GcRetryState {
                failures,
                next_at_ms: new_at,
            },
        );
        false
    }

    /// Keep retry bookkeeping in sync when a tombstone's at_ms moves (report
    /// access during grace updated it already in due_index).
    pub fn gc_sync_retry_at(&mut self, key: &str, old_at: u64, new_at: u64) {
        let Some(prev) = self.gc_retry.get(key).copied() else {
            return;
        };
        if prev.failures >= GC_RETRY_MAX_FAILURES || prev.next_at_ms != old_at {
            return;
        }
        self.gc_retry_due.remove(&(old_at, key.to_string()));
        self.gc_retry_due.insert((new_at, key.to_string()));
        if let Some(r) = self.gc_retry.get_mut(key) {
            r.next_at_ms = new_at;
        }
    }

    /// Apply a tombstone without emitting a delta; returns the object length.
    pub fn apply_tombstone(&mut self, key: &str, now_ms: u64) -> Option<u32> {
        self.gc_clear_retry(key);
        let (parent, len, durability, t_store, seg) = {
            let obj = self.objs.get(key)?;
            if !matches!(obj.state, ObjState::Present) {
                return None;
            }
            (
                obj.parent.clone(),
                obj.len,
                obj.durability,
                obj.t_store,
                obj.seg.clone(),
            )
        };
        self.remove_leaf_for(key);
        if durability == Durability::Temp {
            self.temp_index_remove(key, t_store);
        }
        self.seg_ref_dec(&seg);
        if let Some(obj) = self.objs.get_mut(key) {
            obj.state = ObjState::Tomb { at_ms: now_ms };
        }
        self.present_count = self.present_count.saturating_sub(1);
        self.present_bytes = self.present_bytes.saturating_sub(len as u64);
        self.tomb_count += 1;
        self.tomb_bytes = self.tomb_bytes.saturating_add(len as u64);
        self.present_keys.remove(key);
        self.due_insert_for(key, now_ms, durability);
        self.parent_dec(&parent);
        self.touch(now_ms);
        Some(len)
    }

    pub fn tombstone(&mut self, key: &str, now_ms: u64) -> bool {
        if self.apply_tombstone(key, now_ms).is_some() {
            self.append_delta(vec![], vec![key.to_string()]);
            true
        } else {
            false
        }
    }

    /// Tombstone a batch and emit a single delta with all removals.
    pub fn tombstone_batch(&mut self, keys: &[String], now_ms: u64) -> Vec<String> {
        let mut removed = Vec::new();
        for key in keys {
            if self.apply_tombstone(key, now_ms).is_some() {
                removed.push(key.clone());
            }
        }
        if !removed.is_empty() {
            self.append_delta(vec![], removed.clone());
        }
        removed
    }

    pub fn purge(&mut self, key: &str) -> bool {
        self.gc_clear_retry(key);
        let Some(obj) = self.objs.remove(key) else {
            return false;
        };
        match obj.state {
            ObjState::Present => {
                self.remove_leaf_for_existing(key, &obj);
                self.present_keys.remove(key);
                self.seg_ref_dec(&obj.seg);
                if obj.durability == Durability::Temp {
                    self.temp_index_remove(key, obj.t_store);
                }
                self.present_count = self.present_count.saturating_sub(1);
                self.present_bytes = self.present_bytes.saturating_sub(obj.len as u64);
                self.parent_dec(&obj.parent);
            }
            ObjState::Tomb { at_ms } => {
                self.due_remove_for(key, at_ms, obj.durability);
                self.tomb_count = self.tomb_count.saturating_sub(1);
                self.tomb_bytes = self.tomb_bytes.saturating_sub(obj.len as u64);
            }
        }
        // Keep child_count[key] if present children still point at this key;
        // leaf semantics depend on present children regardless of parent state.
        if self.child_count.get(key).copied().unwrap_or(0) == 0 {
            self.child_count.remove(key);
        }
        self.claims.remove(key);
        // Deliberately no delta append: tombstone already broadcast the remove.
        true
    }

    fn remove_leaf_for_existing(&mut self, key: &str, obj: &Obj) {
        self.leaf_index
            .remove(&(obj.class.order(), obj.t_access, key.to_string()));
    }

    /// Insert a synthetic tombstone (reconcile invalid orphan) without a parent.
    pub fn insert_orphan_tomb(&mut self, key: &str, now_ms: u64) -> bool {
        if self.objs.contains_key(key) {
            return false;
        }
        self.gc_clear_retry(key);
        self.objs.insert(
            key.to_string(),
            Obj {
                len: 0,
                pos: 0,
                parent: "-".into(),
                class: Class::Auto,
                xxh3: String::new(),
                t_store: now_ms,
                t_access: now_ms,
                hits: 0,
                state: ObjState::Tomb { at_ms: now_ms },
                durability: Durability::Durable,
                seg: String::new(),
                seg_off: 0,
                mac: String::new(),
            },
        );
        self.tomb_count += 1;
        self.due_insert_for(key, now_ms, Durability::Durable);
        self.touch(now_ms);
        self.append_delta(vec![], vec![key.to_string()]);
        true
    }

    pub fn insert_present(&mut self, key: &str, meta: &ObjMeta, now_ms: u64, t_store: u64) -> bool {
        self.insert_present_impl(key, meta, now_ms, t_store, true)
    }

    /// Replay a WAL add without emitting a delta or advancing `seq`.
    pub fn replay_add_present(&mut self, meta: &ObjMeta, now_ms: u64) -> bool {
        self.insert_present_impl(&meta.key, meta, now_ms, now_ms, false)
    }

    /// Replay a WAL remove without emitting a delta or advancing `seq`.
    pub fn replay_remove(&mut self, key: &str, now_ms: u64) -> bool {
        self.apply_tombstone(key, now_ms).is_some()
    }

    /// Retain a replayed WAL delta in the in-memory log (used for client delta
    /// resync) without changing `seq`; the caller sets `seq` from the delta.
    pub fn replay_log_delta(&mut self, delta: Delta) {
        let added = delta.adds.len() as u64;
        self.log.push_back(delta);
        let cap = self.log_capacity.max(1);
        while self.log.len() > cap {
            self.log.pop_front();
        }
        self.last_snapshot_adds = self.last_snapshot_adds.saturating_add(added);
    }

    fn insert_present_impl(
        &mut self,
        key: &str,
        meta: &ObjMeta,
        now_ms: u64,
        t_store: u64,
        emit_delta: bool,
    ) -> bool {
        self.gc_clear_retry(key);
        let existing = self.objs.get(key).cloned();
        let class = Class::parse(&meta.class);
        let parent = if meta.parent.is_empty() {
            "-".to_string()
        } else {
            meta.parent.clone()
        };
        let durability = Durability::parse(&meta.durability);
        let new_obj = Obj {
            len: meta.len,
            pos: meta.pos,
            parent: parent.clone(),
            class,
            xxh3: meta.xxh3.clone(),
            t_store,
            t_access: now_ms,
            hits: 0,
            state: ObjState::Present,
            durability,
            seg: meta.seg.clone(),
            seg_off: meta.seg_off,
            mac: meta.mac.clone(),
        };
        match existing {
            Some(old) => {
                if matches!(old.state, ObjState::Present) {
                    if old.xxh3 == new_obj.xxh3 && old.len == new_obj.len {
                        // Same object re-published: update durability and
                        // segment placement metadata without emitting a delta,
                        // keeping segment reference counts consistent.
                        if old.durability != new_obj.durability {
                            if old.durability == Durability::Temp {
                                self.temp_index_remove(key, old.t_store);
                            }
                            if new_obj.durability == Durability::Temp {
                                self.temp_index_add(key, old.t_store);
                            }
                        }
                        if old.seg != new_obj.seg {
                            self.seg_ref_dec(&old.seg);
                            self.seg_ref_inc(&new_obj.seg);
                        }
                        if let Some(o) = self.objs.get_mut(key) {
                            o.durability = new_obj.durability;
                            o.seg = new_obj.seg.clone();
                            o.seg_off = new_obj.seg_off;
                            o.mac = new_obj.mac.clone();
                        }
                        return false;
                    }
                    self.leaf_index
                        .remove(&(old.class.order(), old.t_access, key.to_string()));
                    if old.durability == Durability::Temp {
                        self.temp_index_remove(key, old.t_store);
                    }
                    if new_obj.durability == Durability::Temp {
                        self.temp_index_add(key, new_obj.t_store);
                    }
                    if old.seg != new_obj.seg {
                        self.seg_ref_dec(&old.seg);
                        self.seg_ref_inc(&new_obj.seg);
                    }
                    self.present_bytes = self
                        .present_bytes
                        .saturating_sub(old.len as u64)
                        .saturating_add(new_obj.len as u64);
                    if old.parent != new_obj.parent {
                        self.parent_dec(&old.parent);
                        self.parent_inc(&new_obj.parent);
                    }
                    self.objs.insert(key.to_string(), new_obj.clone());
                    self.sync_leaf_for(key, now_ms);
                    if emit_delta {
                        let meta_out = Self::add_obj_meta(&new_obj, key);
                        self.append_delta(vec![meta_out], vec![]);
                    }
                    true
                } else {
                    // Re-publishing over a tombstone (re-write after GC).
                    if let ObjState::Tomb { at_ms } = old.state {
                        self.due_remove_for(key, at_ms, old.durability);
                        self.tomb_count = self.tomb_count.saturating_sub(1);
                        self.tomb_bytes = self.tomb_bytes.saturating_sub(old.len as u64);
                    }
                    if new_obj.durability == Durability::Temp {
                        self.temp_index_add(key, new_obj.t_store);
                    }
                    self.seg_ref_inc(&new_obj.seg);
                    self.present_count += 1;
                    self.present_bytes = self.present_bytes.saturating_add(new_obj.len as u64);
                    self.present_keys.insert(key.to_string());
                    self.parent_inc(&new_obj.parent);
                    self.objs.insert(key.to_string(), new_obj.clone());
                    self.sync_leaf_for(key, now_ms);
                    if emit_delta {
                        let meta_out = Self::add_obj_meta(&new_obj, key);
                        self.append_delta(vec![meta_out], vec![]);
                    }
                    true
                }
            }
            None => {
                if new_obj.durability == Durability::Temp {
                    self.temp_index_add(key, new_obj.t_store);
                }
                self.seg_ref_inc(&new_obj.seg);
                self.present_count += 1;
                self.present_bytes = self.present_bytes.saturating_add(new_obj.len as u64);
                self.present_keys.insert(key.to_string());
                self.parent_inc(&new_obj.parent);
                self.objs.insert(key.to_string(), new_obj.clone());
                self.sync_leaf_for(key, now_ms);
                if emit_delta {
                    let meta_out = Self::add_obj_meta(&new_obj, key);
                    self.append_delta(vec![meta_out], vec![]);
                }
                true
            }
        }
    }

    fn sync_leaf_for(&mut self, key: &str, now_ms: u64) {
        self.touch(now_ms);
        if let Some(o) = self.objs.get(key) {
            if !matches!(o.state, ObjState::Present) {
                return;
            }
            if self.child_count.get(key).copied().unwrap_or(0) == 0 {
                self.leaf_index
                    .insert((o.class.order(), o.t_access, key.to_string()));
            } else {
                self.leaf_index
                    .remove(&(o.class.order(), o.t_access, key.to_string()));
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instance {
    pub id: String,
    pub ns: String,
    pub epoch: Option<u64>,
    pub last_heartbeat_ms: u64,
    pub read_demand: f64,
    #[serde(default)]
    pub read_demand_ema: f64,
    pub write_demand: f64,
    pub read_weight: f64,
    pub write_weight: f64,
    pub applied_seq: u64,
    pub read_enabled: bool,
    pub write_enabled: bool,
    pub read_grant: f64,
    pub write_grant: f64,
    pub grant_exp_ms: u64,
}

impl Instance {
    fn new(id: &str, ns: &str) -> Self {
        Self {
            id: id.to_string(),
            ns: ns.to_string(),
            epoch: None,
            last_heartbeat_ms: 0,
            read_demand: 0.0,
            read_demand_ema: 0.0,
            write_demand: 0.0,
            read_weight: 1.0,
            write_weight: 1.0,
            applied_seq: 0,
            read_enabled: true,
            write_enabled: true,
            read_grant: 0.0,
            write_grant: 0.0,
            grant_exp_ms: 0,
        }
    }
}

#[derive(Default)]
pub struct Metrics {
    pub objects: AtomicU64,
    pub usage_ratio: Mutex<f64>,
    pub tombstones: AtomicU64,
    pub delete_objects_total: AtomicU64,
    pub orphans: AtomicU64,
    pub grace_violation_total: AtomicU64,
    pub write_bytes_total: AtomicU64,
    pub dwpd_24h: Mutex<f64>,
    pub jain_fairness: Mutex<f64>,
    pub claim_conflicts_total: AtomicU64,
    pub instances_active: AtomicU64,
    pub snapshot_build_seconds: Mutex<Vec<f64>>,
    pub reconcile_seconds: Mutex<Vec<f64>>,
    pub verify_confirmed_total: AtomicU64,
    pub verify_rejected_total: AtomicU64,
    pub verify_errors_total: AtomicU64,
    pub verify_queue_dropped_total: AtomicU64,
    pub persisted_load_errors_total: AtomicU64,
    pub wal_bytes_written_total: AtomicU64,
    pub state_bytes_written_total: AtomicU64,
    pub snapshot_bytes_written_total: AtomicU64,
    pub namespaces_reclaimed_total: AtomicU64,
    pub namespaces: AtomicU64,
    pub foreign_partitions_detected: AtomicU64,
    pub usage_drop_stall_total: AtomicU64,
    pub gc_due_backlog: AtomicU64,
    pub gc_delete_batches_total: AtomicU64,
    pub gc_delete_batch_errors_total: AtomicU64,
    pub gc_delete_key_errors_total: AtomicU64,
    pub gc_delete_errors_total: AtomicU64,
    pub gc_purged_total: AtomicU64,
    pub gc_poisoned_total: AtomicU64,
    pub gc_delete_seconds: Mutex<Vec<f64>>,
}

impl Metrics {
    pub fn record_window(v: &mut Vec<f64>, val: f64) {
        v.push(val);
        if v.len() > 1024 {
            let excess = v.len() - 1024;
            v.drain(0..excess);
        }
    }

    pub fn prometheus(&self) -> String {
        let mut out = String::new();
        let add = |out: &mut String, name: &str, kind: &str, val: f64| {
            out.push_str(&format!("# TYPE kvs3_kvcat_{name} {kind}\n"));
            out.push_str(&format!("kvs3_kvcat_{name} {val}\n"));
        };
        add(
            &mut out,
            "objects",
            "gauge",
            self.objects.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "usage_ratio",
            "gauge",
            *self.usage_ratio.lock().unwrap(),
        );
        add(
            &mut out,
            "tombstones",
            "gauge",
            self.tombstones.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "delete_objects_total",
            "counter",
            self.delete_objects_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "orphans",
            "gauge",
            self.orphans.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "grace_violation_total",
            "counter",
            self.grace_violation_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "write_bytes_total",
            "counter",
            self.write_bytes_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "dwpd_24h",
            "gauge",
            *self.dwpd_24h.lock().unwrap(),
        );
        add(
            &mut out,
            "jain_fairness",
            "gauge",
            *self.jain_fairness.lock().unwrap(),
        );
        add(
            &mut out,
            "claim_conflicts_total",
            "counter",
            self.claim_conflicts_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "instances_active",
            "gauge",
            self.instances_active.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "verify_confirmed_total",
            "counter",
            self.verify_confirmed_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "verify_rejected_total",
            "counter",
            self.verify_rejected_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "verify_errors_total",
            "counter",
            self.verify_errors_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "verify_queue_dropped_total",
            "counter",
            self.verify_queue_dropped_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "persisted_load_errors_total",
            "counter",
            self.persisted_load_errors_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "wal_bytes_written_total",
            "counter",
            self.wal_bytes_written_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "state_bytes_written_total",
            "counter",
            self.state_bytes_written_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "snapshot_bytes_written_total",
            "counter",
            self.snapshot_bytes_written_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "namespaces_reclaimed_total",
            "counter",
            self.namespaces_reclaimed_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "namespaces",
            "gauge",
            self.namespaces.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "foreign_partitions_detected",
            "gauge",
            self.foreign_partitions_detected.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "usage_drop_stall_total",
            "counter",
            self.usage_drop_stall_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "gc_due_backlog",
            "gauge",
            self.gc_due_backlog.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "gc_delete_batches_total",
            "counter",
            self.gc_delete_batches_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "gc_delete_batch_errors_total",
            "counter",
            self.gc_delete_batch_errors_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "gc_delete_key_errors_total",
            "counter",
            self.gc_delete_key_errors_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "gc_delete_errors_total",
            "counter",
            self.gc_delete_errors_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "gc_purged_total",
            "counter",
            self.gc_purged_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "gc_poisoned_total",
            "counter",
            self.gc_poisoned_total.load(Ordering::Relaxed) as f64,
        );
        {
            let v = self.snapshot_build_seconds.lock().unwrap();
            out.push_str("# TYPE kvs3_kvcat_snapshot_build_seconds histogram\n");
            out.push_str(&format!(
                "kvs3_kvcat_snapshot_build_seconds_count {}\n",
                v.len()
            ));
            out.push_str(&format!(
                "kvs3_kvcat_snapshot_build_seconds_sum {}\n",
                v.iter().sum::<f64>()
            ));
        }
        {
            let v = self.reconcile_seconds.lock().unwrap();
            out.push_str("# TYPE kvs3_kvcat_reconcile_seconds histogram\n");
            out.push_str(&format!("kvs3_kvcat_reconcile_seconds_count {}\n", v.len()));
            out.push_str(&format!(
                "kvs3_kvcat_reconcile_seconds_sum {}\n",
                v.iter().sum::<f64>()
            ));
        }
        {
            let v = self.gc_delete_seconds.lock().unwrap();
            out.push_str("# TYPE kvs3_kvcat_gc_delete_seconds histogram\n");
            out.push_str(&format!("kvs3_kvcat_gc_delete_seconds_count {}\n", v.len()));
            out.push_str(&format!(
                "kvs3_kvcat_gc_delete_seconds_sum {}\n",
                v.iter().sum::<f64>()
            ));
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct PendingVerify {
    pub ns: String,
    pub key: String,
    pub corrupt: bool,
    pub reason: String,
    pub instance: String,
    pub at_ms: u64,
    pub attempts: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct TrashEntry {
    pub purge_at_ms: u64,
    pub phys_bytes: f64,
}

pub struct KvcatState {
    pub cfg: Config,
    pub namespaces: RwLock<HashMap<String, NsState>>,
    pub instances: RwLock<HashMap<String, Instance>>,
    pub epoch: AtomicU64,
    pub epoch_generation: Mutex<String>,
    pub epoch_bump_lock: tokio::sync::Mutex<()>,
    pub pending_verify: Mutex<HashMap<(String, String), PendingVerify>>,
    pub metrics: Metrics,
    pub store: Option<Arc<dyn ObjectStore>>,
    pub dwpd_tracker: Mutex<DwpdTracker>,
    pub write_bucket: Mutex<TokenBucket>,
    pub mock_usage_override: Mutex<Option<f64>>,
    pub mock_write_override: Mutex<Option<u64>>,
    pub failed_namespaces: Mutex<HashMap<String, String>>,
    pub snapshot_caches: Mutex<HashMap<String, SnapshotCache>>,
    /// Per-namespace async build lock (single-flight snapshot builds).
    pub snapshot_build_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub snapshot_notify: tokio::sync::Notify,
    pub gc_evicting: std::sync::atomic::AtomicBool,
    pub trash_pending: Mutex<VecDeque<TrashEntry>>,
    pub last_usage: Mutex<Option<f64>>,
    /// Last seq successfully written to state-latest / snap-latest per ns.
    pub persisted_state_seq: Mutex<HashMap<String, u64>>,
    /// Descriptor dirty generation captured by the last successful state put.
    pub persisted_state_dirty_gen: Mutex<HashMap<String, u64>>,
    pub persisted_snapshot_seq: Mutex<HashMap<String, u64>>,
    /// Serializes full and incremental persistence (state/snapshot/WAL writes
    /// and the persisted-seq markers) so a slow full persist cannot race an
    /// incremental WAL overwrite.
    pub persist_lock: tokio::sync::Mutex<()>,
    /// Namespaces whose WAL object currently exists on disk (possibly empty).
    pub wal_present: Mutex<HashSet<String>>,
    /// Highest seq durably covered by the WAL on disk for the current state
    /// base (base_seq of state-latest).
    pub persisted_wal_seq: Mutex<HashMap<String, u64>>,
}

pub fn real_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl KvcatState {
    pub fn new(cfg: Config, store: Option<Arc<dyn ObjectStore>>) -> Self {
        let now = real_now_ms();
        let bucket = TokenBucket::new(cfg.w_avg(), cfg.write_burst_bytes as f64, now);
        let gen = format!(
            "{:016x}{:08x}",
            now ^ ((std::process::id() as u64) << 32) ^ (&cfg as *const _ as u64),
            (now as u32).rotate_left(7)
        );
        Self {
            cfg,
            namespaces: RwLock::new(HashMap::new()),
            instances: RwLock::new(HashMap::new()),
            epoch: AtomicU64::new(0),
            epoch_generation: Mutex::new(gen),
            epoch_bump_lock: tokio::sync::Mutex::new(()),
            pending_verify: Mutex::new(HashMap::new()),
            metrics: Metrics::default(),
            store,
            dwpd_tracker: Mutex::new(DwpdTracker::new()),
            write_bucket: Mutex::new(bucket),
            mock_usage_override: Mutex::new(None),
            mock_write_override: Mutex::new(None),
            failed_namespaces: Mutex::new(HashMap::new()),
            snapshot_caches: Mutex::new(HashMap::new()),
            snapshot_build_locks: Mutex::new(HashMap::new()),
            snapshot_notify: tokio::sync::Notify::new(),
            gc_evicting: std::sync::atomic::AtomicBool::new(false),
            trash_pending: Mutex::new(VecDeque::new()),
            last_usage: Mutex::new(None),
            persisted_state_seq: Mutex::new(HashMap::new()),
            persisted_state_dirty_gen: Mutex::new(HashMap::new()),
            persisted_snapshot_seq: Mutex::new(HashMap::new()),
            persist_lock: tokio::sync::Mutex::new(()),
            wal_present: Mutex::new(HashSet::new()),
            persisted_wal_seq: Mutex::new(HashMap::new()),
        }
    }

    pub fn ensure_ns(&self, ns: &str) {
        if self.namespaces.read().unwrap().contains_key(ns) {
            return;
        }
        let mut map = self.namespaces.write().unwrap();
        let cap = self.cfg.delta_log_capacity.max(1);
        map.entry(ns.to_string()).or_insert_with(|| {
            let mut st = NsState::default();
            st.set_log_capacity(cap);
            st
        });
        self.metrics
            .namespaces
            .store(map.len() as u64, Ordering::Relaxed);
    }

    pub async fn s3_timeout<F, T>(&self, fut: F) -> Result<T, StoreError>
    where
        F: std::future::Future<Output = Result<T, StoreError>>,
    {
        let ms = self.cfg.s3_timeout_ms.max(1);
        match tokio::time::timeout(std::time::Duration::from_millis(ms), fut).await {
            Ok(r) => r,
            Err(_) => Err(StoreError::Timeout(format!(
                "kvcat s3 timeout after {ms}ms"
            ))),
        }
    }

    pub fn mark_ns_failed(&self, ns: &str, reason: &str) {
        self.failed_namespaces
            .lock()
            .unwrap()
            .insert(ns.to_string(), reason.to_string());
        self.metrics
            .persisted_load_errors_total
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn clear_ns_failed(&self, ns: &str) {
        self.failed_namespaces.lock().unwrap().remove(ns);
    }

    pub fn ns_persist_failed(&self, ns: &str) -> bool {
        self.failed_namespaces.lock().unwrap().contains_key(ns)
    }

    /// Snapshot cache for a namespace (fast path clones an Arc under a short lock).
    pub fn snapshot_cache_hit(&self, ns: &str) -> Option<SnapshotCache> {
        let seq = {
            let map = self.namespaces.read().unwrap();
            map.get(ns).map(|st| st.seq)?
        };
        let caches = self.snapshot_caches.lock().unwrap();
        let c = caches.get(ns)?;
        if c.seq == seq {
            Some(c.clone())
        } else {
            None
        }
    }

    async fn gather_present_keys(&self, ns: &str, seq: u64) -> Result<Vec<Vec<u8>>, String> {
        const BATCH: usize = 4096;
        let mut keys: Vec<Vec<u8>> = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let (batch, next_cursor, more) = {
                let map = self.namespaces.read().unwrap();
                let Some(st) = map.get(ns) else {
                    return Err("changed".into());
                };
                if st.seq != seq {
                    return Err("changed".into());
                }
                let start = match &cursor {
                    Some(cur) => Bound::Excluded(cur.clone()),
                    None => Bound::Unbounded,
                };
                let mut batch: Vec<Vec<u8>> = Vec::with_capacity(BATCH);
                let mut last_ref: Option<&str> = None;
                let mut count = 0usize;
                for k in st.present_keys.range((start, Bound::Unbounded)) {
                    // Only the bytes are copied; no per-key String allocation.
                    batch.push(k.as_bytes().to_vec());
                    last_ref = Some(k.as_str());
                    count += 1;
                    if count >= BATCH {
                        break;
                    }
                }
                let more = count == BATCH;
                let next_cursor = if more {
                    last_ref.map(|s| s.to_string())
                } else {
                    None
                };
                (batch, next_cursor, more)
            };
            keys.extend(batch);
            if !more {
                break;
            }
            cursor = next_cursor;
            tokio::task::yield_now().await;
        }
        {
            let map = self.namespaces.read().unwrap();
            if map.get(ns).map(|st| st.seq) != Some(seq) {
                return Err("changed".into());
            }
        }
        Ok(keys)
    }

    /// Build and cache the binary snapshot for `ns`. Building happens outside
    /// the namespaces lock (keys are copied in short batches), so writers are
    /// never blocked for an O(N) scan. Concurrent builders for the same
    /// namespace are serialized and re-check the cache after acquiring the
    /// per-ns build lock (single-flight).
    pub async fn build_snapshot_cached(
        &self,
        ns: &str,
        now_ms: u64,
    ) -> Result<SnapshotCache, String> {
        self.ensure_ns(ns);
        let build_lock = {
            let mut locks = self.snapshot_build_locks.lock().unwrap();
            locks
                .entry(ns.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _build_guard = build_lock.lock().await;
        if let Some(c) = self.snapshot_cache_hit(ns) {
            return Ok(c);
        }
        for _ in 0..4 {
            let seq = {
                let map = self.namespaces.read().unwrap();
                let st = map.get(ns).ok_or_else(|| format!("unknown ns {ns}"))?;
                st.seq
            };
            let keys = match self.gather_present_keys(ns, seq).await {
                Ok(k) => k,
                Err(e) if e == "changed" => continue,
                Err(e) => return Err(e),
            };
            let t0 = std::time::Instant::now();
            let filter = Fuse16::build(&keys).ok();
            let binary = Bytes::from(encode_snapshot_binary_parts(
                ns,
                seq,
                keys.len() as u64,
                now_ms,
                filter.as_ref(),
            )?);
            let current_seq = {
                let map = self.namespaces.read().unwrap();
                map.get(ns).map(|st| st.seq)
            };
            if current_seq != Some(seq) {
                continue;
            }
            let cache = SnapshotCache {
                seq,
                snapshot: None,
                binary,
            };
            {
                let mut caches = self.snapshot_caches.lock().unwrap();
                caches.insert(ns.to_string(), cache.clone());
            }
            {
                let mut map = self.namespaces.write().unwrap();
                if let Some(st) = map.get_mut(ns) {
                    if st.seq == seq {
                        // Only move the filter handle; cloning the full Snapshot
                        // (base64 fingerprints) here would hold the write lock O(N).
                        st.filter = filter;
                        st.last_snapshot_adds = 0;
                    }
                }
            }
            Self::record_snapshot_metric(&self.metrics, t0.elapsed().as_secs_f64());
            return Ok(cache);
        }
        Err(format!("snapshot build for {ns} kept racing with writes"))
    }

    fn record_snapshot_metric(metrics: &Metrics, secs: f64) {
        let mut v = metrics.snapshot_build_seconds.lock().unwrap();
        Metrics::record_window(&mut v, secs);
    }

    pub async fn refresh_snapshot_cache(&self, ns: &str, now_ms: u64) -> Result<u64, String> {
        if let Some(c) = self.snapshot_cache_hit(ns) {
            return Ok(c.seq);
        }
        Ok(self.build_snapshot_cached(ns, now_ms).await?.seq)
    }

    pub async fn snapshot_binary(&self, ns: &str, now_ms: u64) -> Result<Bytes, String> {
        self.ensure_ns(ns);
        if let Some(c) = self.snapshot_cache_hit(ns) {
            return Ok(c.binary);
        }
        Ok(self.build_snapshot_cached(ns, now_ms).await?.binary)
    }

    pub async fn snapshot_binary_with_seq(
        &self,
        ns: &str,
        now_ms: u64,
    ) -> Result<(Bytes, u64), String> {
        self.ensure_ns(ns);
        if let Some(c) = self.snapshot_cache_hit(ns) {
            return Ok((c.binary, c.seq));
        }
        let c = self.build_snapshot_cached(ns, now_ms).await?;
        Ok((c.binary, c.seq))
    }

    pub fn snapshot_json_from_cache(cache: &SnapshotCache) -> Result<Vec<u8>, String> {
        if let Some(snap) = &cache.snapshot {
            return serde_json::to_vec(&**snap).map_err(|e| e.to_string());
        }
        let d = decode_snapshot_bytes(&cache.binary)?;
        let filter = match d.filter {
            Some((kind, seed, segment_length, fps)) => {
                let mut raw = Vec::with_capacity(fps.len() * 2);
                for v in &fps {
                    raw.extend_from_slice(&v.to_le_bytes());
                }
                Some(FilterSnapshot {
                    kind,
                    seed,
                    segment_length,
                    fingerprints: base64::engine::general_purpose::STANDARD.encode(raw),
                })
            }
            None => None,
        };
        let snap = Snapshot {
            ns: d.ns,
            seq: d.seq,
            keys: d.keys,
            filter,
            built_at_ms: d.built_at_ms,
        };
        serde_json::to_vec(&snap).map_err(|e| e.to_string())
    }

    pub async fn snapshot_json(&self, ns: &str, now_ms: u64) -> Result<Vec<u8>, String> {
        self.ensure_ns(ns);
        let cache = if let Some(c) = self.snapshot_cache_hit(ns) {
            c
        } else {
            self.build_snapshot_cached(ns, now_ms).await?
        };
        Self::snapshot_json_from_cache(&cache)
    }

    /// Last seq successfully written to the persisted state / snapshot file.
    pub fn persisted_state_seq(&self, ns: &str) -> Option<u64> {
        self.persisted_state_seq.lock().unwrap().get(ns).copied()
    }

    pub fn persisted_state_dirty_gen(&self, ns: &str) -> Option<u64> {
        self.persisted_state_dirty_gen
            .lock()
            .unwrap()
            .get(ns)
            .copied()
    }

    pub fn persisted_snapshot_seq(&self, ns: &str) -> Option<u64> {
        self.persisted_snapshot_seq.lock().unwrap().get(ns).copied()
    }

    /// True when state-latest on disk matches both the current seq and the
    /// current descriptor dirty generation for `ns`.
    pub fn state_persisted_matches(&self, ns: &str, seq: u64, dirty_gen: u64) -> bool {
        self.persisted_state_seq(ns) == Some(seq)
            && self.persisted_state_dirty_gen(ns) == Some(dirty_gen)
    }

    pub fn mark_state_persisted(&self, ns: &str, seq: u64) {
        self.persisted_state_seq
            .lock()
            .unwrap()
            .insert(ns.to_string(), seq);
    }

    /// Record the (seq, descriptor dirty generation) snapshot that was
    /// successfully written. New dirty markers that arrived while the PUT was
    /// in flight have a larger generation, so they remain dirty.
    pub fn mark_state_persisted_with_generation(&self, ns: &str, seq: u64, dirty_gen: u64) {
        self.mark_state_persisted(ns, seq);
        self.persisted_state_dirty_gen
            .lock()
            .unwrap()
            .insert(ns.to_string(), dirty_gen);
    }

    pub fn mark_snapshot_persisted(&self, ns: &str, seq: u64) {
        self.persisted_snapshot_seq
            .lock()
            .unwrap()
            .insert(ns.to_string(), seq);
    }

    /// After loading a persisted namespace, record both files as up to date.
    /// The loaded state has descriptor dirty generation 0 (nothing written
    /// since load), so mark that baseline clean as well.
    pub fn mark_loaded_persisted(&self, ns: &str, seq: u64) {
        self.mark_state_persisted_with_generation(ns, seq, 0);
        self.mark_snapshot_persisted(ns, seq);
    }

    /// Record that a WAL object exists on disk for `ns`.
    pub fn mark_wal_present(&self, ns: &str) {
        self.wal_present.lock().unwrap().insert(ns.to_string());
    }

    /// Record that the WAL on disk currently covers up to `seq`.
    pub fn mark_wal_persisted(&self, ns: &str, seq: u64) {
        self.wal_present.lock().unwrap().insert(ns.to_string());
        self.persisted_wal_seq
            .lock()
            .unwrap()
            .insert(ns.to_string(), seq);
    }

    /// Drop runtime WAL bookkeeping after a full state persist cleaned up the
    /// WAL segments (or when a fresh load found no usable WAL).
    pub fn mark_wal_cleared(&self, ns: &str) {
        self.wal_present.lock().unwrap().remove(ns);
        self.persisted_wal_seq.lock().unwrap().remove(ns);
    }

    pub fn wal_is_present(&self, ns: &str) -> bool {
        self.wal_present.lock().unwrap().contains(ns)
    }

    pub fn persisted_wal_seq(&self, ns: &str) -> Option<u64> {
        self.persisted_wal_seq.lock().unwrap().get(ns).copied()
    }

    /// Drop persisted seq bookkeeping when a namespace is reclaimed.
    pub fn forget_namespace_runtime(&self, ns: &str) {
        self.snapshot_caches.lock().unwrap().remove(ns);
        self.snapshot_build_locks.lock().unwrap().remove(ns);
        self.persisted_state_seq.lock().unwrap().remove(ns);
        self.persisted_state_dirty_gen.lock().unwrap().remove(ns);
        self.persisted_snapshot_seq.lock().unwrap().remove(ns);
        self.wal_present.lock().unwrap().remove(ns);
        self.persisted_wal_seq.lock().unwrap().remove(ns);
    }

    pub fn delta(&self, ns: &str, since: u64) -> Result<Delta, TooFarBehind> {
        self.ensure_ns(ns);
        let map = self.namespaces.read().unwrap();
        let st = map.get(ns).unwrap();
        let oldest = st.log.front().map(|d| d.seq).unwrap_or(st.seq);
        if !st.log.is_empty() && since < oldest.saturating_sub(1) {
            return Err(TooFarBehind {
                error: "too_far_behind".to_string(),
                oldest_seq: oldest,
            });
        }
        let max_keys = self.cfg.delta_resync_max_keys;
        let mut final_state: HashMap<String, Option<ObjMeta>> = HashMap::new();
        // Entries are appended in increasing seq order; binary-search the first
        // delta with seq > since instead of scanning the whole retained log.
        let start = st.log.partition_point(|d| d.seq <= since);
        for d in st.log.iter().skip(start) {
            for r in &d.removes {
                if max_keys > 0 && final_state.len() >= max_keys && !final_state.contains_key(r) {
                    // Bail out before merging/serializing an oversized delta:
                    // the engine treats 410 as a signal to reload the snapshot.
                    return Err(TooFarBehind {
                        error: "too_far_behind".to_string(),
                        oldest_seq: oldest,
                    });
                }
                final_state.insert(r.clone(), None);
            }
            for a in &d.adds {
                if max_keys > 0
                    && final_state.len() >= max_keys
                    && !final_state.contains_key(&a.key)
                {
                    return Err(TooFarBehind {
                        error: "too_far_behind".to_string(),
                        oldest_seq: oldest,
                    });
                }
                final_state.insert(a.key.clone(), Some(a.clone()));
            }
        }
        let mut adds = Vec::new();
        let mut removes = Vec::new();
        let mut keys: Vec<&String> = final_state.keys().collect();
        keys.sort();
        for k in keys {
            match &final_state[k] {
                Some(a) => adds.push(a.clone()),
                None => removes.push(k.clone()),
            }
        }
        // W11: advertise active claims (not published/removed) as tentative
        // hints on every delta poll, including since == seq. Old kvcat/engine
        // peers ignore the unknown field or see an empty list.
        let now_ms = real_now_ms();
        let tent_limit = if max_keys > 0 {
            max_keys.min(TENTATIVE_MAX_KEYS)
        } else {
            TENTATIVE_MAX_KEYS
        };
        let mut tentative: Vec<TentativeKey> = st
            .claims
            .iter()
            .filter(|(k, c)| c.exp_ms > now_ms && !final_state.contains_key(*k))
            .map(|(k, c)| TentativeKey {
                key: k.clone(),
                ttl_ms: c.exp_ms - now_ms,
            })
            .collect();
        tentative.sort_by(|a, b| a.key.cmp(&b.key));
        if tentative.len() > tent_limit {
            tentative.truncate(tent_limit);
        }
        Ok(Delta {
            seq: st.seq,
            adds,
            removes,
            tentative,
        })
    }

    /// Look up segment placement for requested chunk keys. Only Present
    /// chunks with a non-empty segment key are returned, in request order;
    /// missing and legacy chunks are omitted.
    pub fn segmap(&self, ns: &str, keys: &[String]) -> Vec<SegMapEntry> {
        let map = self.namespaces.read().unwrap();
        let Some(st) = map.get(ns) else {
            return Vec::new();
        };
        let mut entries = Vec::new();
        for key in keys {
            if let Some(o) = st.objs.get(key) {
                if matches!(o.state, ObjState::Present) && !o.seg.is_empty() {
                    entries.push(SegMapEntry {
                        key: key.clone(),
                        seg: o.seg.clone(),
                        seg_off: o.seg_off,
                        xxh3: o.xxh3.clone(),
                        mac: o.mac.clone(),
                        durability: o.durability.meta_string(),
                    });
                }
            }
        }
        entries
    }

    pub fn claim(
        &self,
        ns: &str,
        owner: &str,
        ttl_s: u64,
        keys: &[String],
        now_ms: u64,
    ) -> Vec<String> {
        self.ensure_ns(ns);
        let mut map = self.namespaces.write().unwrap();
        let st = map.get_mut(ns).unwrap();
        let ttl_ms = ttl_s.max(1) * 1000;
        st.touch(now_ms);
        let mut results = Vec::with_capacity(keys.len());
        for key in keys {
            let state_verdict = st.objs.get(key).map(|o| match o.state {
                ObjState::Present => "exists",
                ObjState::Tomb { .. } => "tombstoned",
            });
            if let Some(v) = state_verdict {
                results.push(v.to_string());
                continue;
            }
            match st.claims.get(key) {
                Some(c) if c.exp_ms > now_ms && c.owner != owner => {
                    self.metrics
                        .claim_conflicts_total
                        .fetch_add(1, Ordering::Relaxed);
                    results.push("busy".to_string());
                }
                _ => {
                    st.claims.insert(
                        key.clone(),
                        Claim {
                            owner: owner.to_string(),
                            exp_ms: now_ms + ttl_ms,
                        },
                    );
                    results.push("granted".to_string());
                }
            }
        }
        results
    }

    pub fn publish(&self, ns: &str, owner: &str, objs: &[ObjMeta], now_ms: u64) -> (u64, u64) {
        self.ensure_ns(ns);
        let mut map = self.namespaces.write().unwrap();
        let st = map.get_mut(ns).unwrap();
        let mut published = 0u64;
        let mut skipped = 0u64;
        for meta in objs {
            match st.claims.get(&meta.key) {
                Some(c) if c.exp_ms > now_ms && c.owner != owner => {
                    skipped += 1;
                    continue;
                }
                _ => {}
            }
            let inserted = st.insert_present(&meta.key, meta, now_ms, now_ms);
            st.claims.remove(&meta.key);
            if inserted {
                published += 1;
            } else {
                skipped += 1;
            }
        }
        st.touch(now_ms);
        if published > 0 {
            self.snapshot_notify.notify_waiters();
        }
        (published, skipped)
    }

    pub fn report(&self, ns: &str, req: &ReportRequest, now_ms: u64) -> ReportResponse {
        self.ensure_ns(ns);
        let verify = self.cfg.verify_enabled && self.store.is_some();
        let mut to_verify: Vec<(String, bool, String)> = Vec::new();
        let mut counts = Vec::new();
        let seq_changed = {
            let mut map = self.namespaces.write().unwrap();
            let st = map.get_mut(ns).unwrap();
            let seq_before = st.seq;
            let grace_ms = self.cfg.grace_s.saturating_mul(1000);
            let temp_grace_ms = self.cfg.temp_grace_s.saturating_mul(1000);
            for key in &req.access {
                let mut old_leaf: Option<LeafKey> = None;
                let mut tomb_update: Option<(u64, u64, Durability)> = None;
                let poisoned = st
                    .gc_retry
                    .get(key)
                    .map(|r| r.failures >= GC_RETRY_MAX_FAILURES)
                    .unwrap_or(false);
                if let Some(o) = st.objs.get_mut(key) {
                    if matches!(o.state, ObjState::Present) {
                        old_leaf = Some((o.class.order(), o.t_access, key.clone()));
                    }
                    o.t_access = now_ms;
                    o.hits = o.hits.saturating_add(1);
                    if let ObjState::Tomb { at_ms } = o.state {
                        // An access during the grace period postpones deletion;
                        // poisoned keys stay isolated until they are re-published.
                        let dur = o.durability;
                        let eff_grace_ms = match dur {
                            Durability::Temp => temp_grace_ms,
                            Durability::Durable => grace_ms,
                        };
                        if !poisoned && now_ms >= at_ms && now_ms - at_ms < eff_grace_ms {
                            o.state = ObjState::Tomb { at_ms: now_ms };
                            tomb_update = Some((at_ms, now_ms, dur));
                        }
                    }
                }
                if let Some(old) = old_leaf {
                    if st.child_count.get(key).copied().unwrap_or(0) == 0 {
                        st.leaf_index.remove(&old);
                        if let Some(o) = st.objs.get(key) {
                            st.leaf_index.insert((o.class.order(), now_ms, key.clone()));
                        }
                    }
                }
                if let Some((old_at, new_at, dur)) = tomb_update {
                    st.due_remove_for(key, old_at, dur);
                    st.due_insert_for(key, new_at, dur);
                    st.gc_sync_retry_at(key, old_at, new_at);
                }
            }
            let mut to_remove: Vec<String> = Vec::new();
            for (list, corrupt) in [(&req.absent, false), (&req.corrupt, true)] {
                for a in list.iter() {
                    if let Some(o) = st.objs.get(&a.key) {
                        if matches!(o.state, ObjState::Present) {
                            if verify {
                                to_verify.push((a.key.clone(), corrupt, a.reason.clone()));
                            } else {
                                to_remove.push(a.key.clone());
                            }
                        }
                    }
                }
            }
            for k in to_remove {
                st.tombstone(&k, now_ms);
            }
            st.touch(now_ms);
            // Expiry is handled lazily for reported keys here; the full
            // frontier prune runs in the GC loop instead of on every report.
            for f in &req.frontier {
                let entry = st.frontier.entry(f.key.clone()).or_default();
                if now_ms.saturating_sub(entry.last_ms) > FRONTIER_TTL_MS {
                    entry.reqs.clear();
                }
                entry.last_ms = now_ms;
                if entry.reqs.len() < 2 || entry.reqs.contains(&f.req) {
                    entry.reqs.insert(f.req.clone());
                }
                counts.push(FrontierCount {
                    key: f.key.clone(),
                    count: entry.reqs.len() as u32,
                });
            }
            st.seq != seq_before
        };
        // Only wake snapshot builders when a delta was actually appended.
        if seq_changed {
            self.snapshot_notify.notify_waiters();
        }
        if verify && !to_verify.is_empty() {
            let mut q = self.pending_verify.lock().unwrap();
            for (key, corrupt, reason) in to_verify {
                let id = (ns.to_string(), key.clone());
                if !q.contains_key(&id) && q.len() >= self.cfg.verify_max_queue {
                    self.metrics
                        .verify_queue_dropped_total
                        .fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                q.entry(id).or_insert(PendingVerify {
                    ns: ns.to_string(),
                    key,
                    corrupt,
                    reason,
                    instance: req.instance.clone(),
                    at_ms: now_ms,
                    attempts: 0,
                });
            }
        }
        if !req.instance.is_empty() {
            if let Some(inst) = self.instances.write().unwrap().get_mut(&req.instance) {
                inst.applied_seq = req.applied_seq;
            }
        }
        ReportResponse {
            frontier_counts: counts,
        }
    }

    pub fn frontier_count(&self, ns: &str, key: &str) -> u32 {
        let map = self.namespaces.read().unwrap();
        map.get(ns)
            .and_then(|st| st.frontier.get(key))
            .map(|f| f.reqs.len() as u32)
            .unwrap_or(0)
    }

    pub fn register(&self, ns: &str, _instance: &str, descriptor: &Descriptor) -> RegisterResponse {
        self.ensure_ns(ns);
        let mut map = self.namespaces.write().unwrap();
        let st = map.get_mut(ns).unwrap();
        if descriptor.ns_id != ns {
            return RegisterResponse {
                status: "mismatch".into(),
                fields: vec!["ns_id".into()],
            };
        }
        if let Some(bucket) = descriptor
            .fields
            .get("bucket")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            if bucket != self.cfg.s3_bucket {
                return RegisterResponse {
                    status: "mismatch".into(),
                    fields: vec!["bucket".into()],
                };
            }
        }
        let mut descriptor_dirty = false;
        let resp = match &mut st.descriptor {
            None => {
                st.descriptor = Some(descriptor.clone());
                descriptor_dirty = true;
                RegisterResponse {
                    status: "ok".into(),
                    fields: vec![],
                }
            }
            Some(existing) => {
                let diff = existing.diff_fields(descriptor);
                if !diff.is_empty() {
                    if diff.iter().any(|f| f == "none_hash_fp") {
                        eprintln!(
                            "kvs3-kvcat warning: none_hash_fp mismatch for ns {ns} (instance {_instance}); rejecting registration and marking unexpected miss_only"
                        );
                    }
                    return RegisterResponse {
                        status: "mismatch".into(),
                        fields: diff,
                    };
                }
                if let Some(new_map) = descriptor.fields.as_object() {
                    if let Some(v) = new_map.get("none_hash_fp") {
                        if let Some(s) = v.as_str() {
                            if !s.is_empty() && existing.fill_none_hash(s) {
                                descriptor_dirty = true;
                            }
                        }
                    }
                }
                RegisterResponse {
                    status: "ok".into(),
                    fields: vec![],
                }
            }
        };
        if descriptor_dirty {
            st.meta_dirty_gen = st.meta_dirty_gen.saturating_add(1);
        }
        resp
    }

    pub fn heartbeat(&self, id: &str, req: &HeartbeatRequest, now_ms: u64) -> HeartbeatResponse {
        let ns = if req.ns.is_empty() {
            "default".to_string()
        } else {
            req.ns.clone()
        };
        self.ensure_ns(&ns);
        let global_epoch = self.epoch.load(Ordering::SeqCst);
        let epoch_ok = match req.epoch {
            Some(e) => e == global_epoch,
            None => true,
        };
        let write_rate = self.write_bucket.lock().unwrap().rate;
        let link = self.cfg.link_bytes_per_s as f64;
        let static_cap = self.cfg.write_static_rate_bytes_s as f64;
        let ns_flags = {
            let mut map = self.namespaces.write().unwrap();
            map.get_mut(&ns)
                .map(|s| {
                    s.touch(now_ms);
                    (s.read_enabled, s.write_enabled)
                })
                .unwrap_or((true, true))
        };
        let mut inst_map = self.instances.write().unwrap();
        inst_map.retain(|_, i| now_ms.saturating_sub(i.last_heartbeat_ms) <= 300_000);
        let inst = inst_map
            .entry(id.to_string())
            .or_insert_with(|| Instance::new(id, &ns));
        // If ns changed (after epoch re-register), move instance.
        inst.ns = ns.clone();
        inst.epoch = req.epoch;
        inst.last_heartbeat_ms = now_ms;
        let demand = req.read_demand_bytes_per_s.max(0.0);
        inst.read_demand = demand;
        inst.read_demand_ema = if inst.read_demand_ema <= 0.0 {
            demand
        } else {
            0.3 * demand + 0.7 * inst.read_demand_ema
        };
        inst.write_demand = req.write_demand_bytes_per_s.max(0.0);
        inst.read_weight = req.read_weight.max(0.0);
        inst.write_weight = req.write_weight.max(0.0);
        inst.applied_seq = req.applied_seq;

        // Active instances in this ns.
        let active_ids: Vec<String> = inst_map
            .iter()
            .filter(|(_, i)| {
                i.ns == ns && now_ms.saturating_sub(i.last_heartbeat_ms) <= HEARTBEAT_ACTIVE_MS
            })
            .map(|(k, _)| k.clone())
            .collect();
        let n_active = active_ids.len().max(1) as f64;
        self.metrics
            .instances_active
            .store(active_ids.len() as u64, Ordering::Relaxed);

        let read_demands: Vec<f64> = active_ids.iter().map(|i| inst_map[i].read_demand).collect();
        let read_emas: Vec<f64> = active_ids
            .iter()
            .map(|i| inst_map[i].read_demand_ema)
            .collect();
        let read_weights: Vec<f64> = active_ids.iter().map(|i| inst_map[i].read_weight).collect();
        let write_demands: Vec<f64> = active_ids
            .iter()
            .map(|i| inst_map[i].write_demand.min(static_cap))
            .collect();
        let write_weights: Vec<f64> = active_ids
            .iter()
            .map(|i| inst_map[i].write_weight)
            .collect();
        let read_grants = read_demand_shares(&read_demands, &read_emas, &read_weights, link, 0.1);
        let write_grants = weighted_max_min(&write_demands, &write_weights, write_rate);
        *self.metrics.jain_fairness.lock().unwrap() = jain(&read_grants);
        let expiry = now_ms + SHARE_TTL_MS;
        for (idx, aid) in active_ids.iter().enumerate() {
            if let Some(ai) = inst_map.get_mut(aid) {
                ai.read_grant = read_grants.get(idx).copied().unwrap_or(link / n_active);
                ai.write_grant = write_grants
                    .get(idx)
                    .copied()
                    .unwrap_or(0.0)
                    .min(static_cap);
                ai.grant_exp_ms = expiry;
            }
        }
        let inst = inst_map.get(id).unwrap().clone();
        // Number of active instances in this ns (used by an idle engine to
        // bootstrap its read admission before it has reported demand).
        let active_readers = active_ids.len().max(1) as u64;
        let generation = self.epoch_generation.lock().unwrap().clone();
        HeartbeatResponse {
            read_grant_bytes_per_s: inst.read_grant,
            write_grant_bytes_per_s: inst.write_grant,
            read_enabled: inst.read_enabled && ns_flags.0,
            write_enabled: inst.write_enabled && ns_flags.1,
            epoch: global_epoch,
            epoch_ok,
            share_ttl_s: 5,
            generation,
            read_link_bytes_per_s: link,
            read_active_instances: active_readers,
        }
    }

    pub fn set_flags(&self, id: &str, flags: &FlagsRequest) -> Option<(bool, bool)> {
        let mut map = self.instances.write().unwrap();
        let inst = map.get_mut(id)?;
        if let Some(v) = flags.read_enabled {
            inst.read_enabled = v;
        }
        if let Some(v) = flags.write_enabled {
            inst.write_enabled = v;
        }
        Some((inst.read_enabled, inst.write_enabled))
    }

    pub fn release_claims(&self, ns: &str, owner: &str, keys: &[String]) -> u64 {
        self.ensure_ns(ns);
        let mut map = self.namespaces.write().unwrap();
        let Some(st) = map.get_mut(ns) else {
            return 0;
        };
        let mut released = 0u64;
        for k in keys {
            let mine = st.claims.get(k).map(|c| c.owner == owner).unwrap_or(false);
            if mine && st.claims.remove(k).is_some() {
                released += 1;
            }
        }
        released
    }

    pub fn epoch_key(&self) -> String {
        format!("_epoch/{}.json", self.cfg.s3_bucket)
    }

    pub fn epoch_info(&self) -> (u64, String) {
        (
            self.epoch.load(Ordering::SeqCst),
            self.epoch_generation.lock().unwrap().clone(),
        )
    }

    pub fn descriptor_max_epoch(&self) -> u64 {
        let map = self.namespaces.read().unwrap();
        let mut max_epoch = 0u64;
        for st in map.values() {
            if let Some(d) = &st.descriptor {
                if let Some(e) = d
                    .fields
                    .get("weights_epoch")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.strip_prefix("fenced:"))
                    .and_then(|s| s.split(':').next())
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    max_epoch = max_epoch.max(e);
                }
            }
        }
        max_epoch
    }

    fn parse_epoch_doc(
        &self,
        body: &[u8],
    ) -> Result<(u64, Option<String>, Option<String>), String> {
        let v: serde_json::Value =
            serde_json::from_slice(body).map_err(|e| format!("epoch json: {e}"))?;
        if let Some(b) = v.get("bucket").and_then(|x| x.as_str()) {
            if !b.is_empty() && b != self.cfg.s3_bucket {
                return Err(format!(
                    "epoch file belongs to bucket {b}, expected {}",
                    self.cfg.s3_bucket
                ));
            }
        }
        let epoch = v.get("epoch").and_then(|x| x.as_u64()).unwrap_or(0);
        let generation = v
            .get("generation")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let model_fp = v
            .get("model_fp")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        Ok((epoch, generation, model_fp))
    }

    async fn read_epoch_doc(
        &self,
    ) -> Result<(Option<(u64, Option<String>)>, Option<String>, bool), String> {
        // Returns (parsed epoch+etag, generation, used_legacy_root)
        let Some(store) = self.store.clone() else {
            return Ok((None, None, false));
        };
        let key = self.epoch_key();
        let resp = self
            .s3_timeout(store.get(&self.cfg.kvcat_meta_bucket, &key))
            .await
            .map_err(|e| e.to_string())?;
        let (resp, used_legacy) = if resp.status == 404 {
            let legacy = self
                .s3_timeout(store.get(&self.cfg.kvcat_meta_bucket, "_epoch.json"))
                .await
                .map_err(|e| e.to_string())?;
            if legacy.status == 200 {
                (legacy, true)
            } else if legacy.status == 404 {
                (legacy, false)
            } else {
                return Err(format!("epoch load status {}", legacy.status));
            }
        } else {
            (resp, false)
        };
        if resp.status == 404 {
            return Ok((None, None, used_legacy));
        }
        if resp.status != 200 {
            return Err(format!("epoch load status {}", resp.status));
        }
        let etag = resp.headers.get("etag").cloned();
        let (epoch, generation, _) = self.parse_epoch_doc(&resp.body)?;
        if let Some(g) = generation {
            *self.epoch_generation.lock().unwrap() = g.clone();
        }
        Ok((Some((epoch, etag)), None, used_legacy))
    }

    async fn conditional_put_epoch(
        &self,
        store: &Arc<dyn ObjectStore>,
        epoch: u64,
        if_match: Option<&str>,
    ) -> Result<PutObjectResult, String> {
        let generation = self.epoch_generation.lock().unwrap().clone();
        let body = serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "epoch": epoch,
            "generation": generation,
            "bucket": self.cfg.s3_bucket,
        }))
        .map_err(|e| e.to_string())?;
        self.s3_timeout(store.put_conditional(
            &self.cfg.kvcat_meta_bucket,
            &self.epoch_key(),
            &body,
            &Default::default(),
            if_match,
        ))
        .await
        .map_err(|e| e.to_string())
    }

    pub async fn persist_epoch(&self) -> Result<u64, String> {
        let Some(store) = self.store.clone() else {
            return Ok(self.epoch.load(Ordering::SeqCst));
        };
        for _ in 0..3 {
            let (file, _, used_legacy) = self.read_epoch_doc().await?;
            let current = self.epoch.load(Ordering::SeqCst);
            let file_epoch = file.as_ref().map(|(e, _)| *e).unwrap_or(0);
            let epoch = current.max(file_epoch);
            self.epoch.store(epoch, Ordering::SeqCst);
            let if_match = if used_legacy {
                None
            } else {
                file.as_ref().and_then(|(_, et)| et.clone())
            };
            let put = self
                .conditional_put_epoch(&store, epoch, if_match.as_deref())
                .await?;
            if put.status == 200 {
                return Ok(epoch);
            }
            if put.status == 412 {
                continue;
            }
            return Err(format!("epoch persist status {}", put.status));
        }
        Err("epoch persist conditional conflict".into())
    }

    pub async fn load_epoch(&self) -> Result<u64, String> {
        let Some(store) = self.store.clone() else {
            return Ok(self.epoch.load(Ordering::SeqCst));
        };
        for _ in 0..3 {
            let (file, _, used_legacy) = self.read_epoch_doc().await?;
            let descriptor_max = self.descriptor_max_epoch();
            let current = self.epoch.load(Ordering::SeqCst);
            let file_epoch = file.as_ref().map(|(e, _)| *e).unwrap_or(0);
            // Strictly monotonic: never lower the in-memory epoch due to a
            // rolled-back/old file.
            let epoch = file_epoch.max(descriptor_max).max(current);
            self.epoch.store(epoch, Ordering::SeqCst);
            let need_write = used_legacy || file.is_none() || file_epoch < epoch;
            if need_write {
                let if_match = if used_legacy {
                    None
                } else {
                    file.as_ref().and_then(|(_, et)| et.clone())
                };
                let put = self
                    .conditional_put_epoch(&store, epoch, if_match.as_deref())
                    .await?;
                if put.status == 412 {
                    continue;
                }
                if put.status != 200 {
                    return Err(format!("epoch init put status {}", put.status));
                }
            }
            return Ok(epoch);
        }
        Err("epoch load conditional conflict".into())
    }

    pub async fn bump_epoch_persisted(&self) -> Result<u64, String> {
        let _g = self.epoch_bump_lock.lock().await;
        let Some(store) = self.store.clone() else {
            let new = self.epoch.fetch_add(1, Ordering::SeqCst) + 1;
            return Ok(new);
        };
        for _ in 0..3 {
            let (file, _, used_legacy) = self.read_epoch_doc().await?;
            let current = self.epoch.load(Ordering::SeqCst);
            let file_epoch = file.as_ref().map(|(e, _)| *e).unwrap_or(0);
            let base = current.max(file_epoch);
            let new = base + 1;
            // Never write an epoch smaller than the file or in-memory value.
            let if_match = if used_legacy {
                None
            } else {
                file.as_ref().and_then(|(_, et)| et.clone())
            };
            let put = self
                .conditional_put_epoch(&store, new, if_match.as_deref())
                .await?;
            if put.status == 200 {
                self.epoch.store(new, Ordering::SeqCst);
                return Ok(new);
            }
            if put.status == 412 {
                self.epoch.store(base, Ordering::SeqCst);
                continue;
            }
            return Err(format!("epoch persist status {}", put.status));
        }
        Err("epoch bump conditional conflict".into())
    }

    pub fn bump_epoch_in_memory(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn retire(&self, ns: &str, now_ms: u64) -> u64 {
        let mut map = self.namespaces.write().unwrap();
        let Some(st) = map.get_mut(ns) else {
            return 0;
        };
        let keys = st.present_keys();
        let n = st.tombstone_batch(&keys, now_ms).len() as u64;
        drop(map);
        if n > 0 {
            self.snapshot_notify.notify_waiters();
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvs3_common::ns::Descriptor;
    use serde_json::json;

    fn state() -> KvcatState {
        let cfg = Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            ..Default::default()
        };
        KvcatState::new(cfg, None)
    }

    fn meta(key: &str, parent: &str) -> ObjMeta {
        ObjMeta {
            key: key.into(),
            len: 100,
            pos: 128,
            parent: parent.into(),
            class: "auto".into(),
            xxh3: "aa".into(),
            durability: String::new(),
            seg: String::new(),
            seg_off: 0,
            mac: String::new(),
        }
    }

    fn heartbeat(ns: &str, read: f64, write: f64, rw: f64, ww: f64) -> HeartbeatRequest {
        HeartbeatRequest {
            ns: ns.into(),
            epoch: None,
            read_demand_bytes_per_s: read,
            write_demand_bytes_per_s: write,
            read_weight: rw,
            write_weight: ww,
            applied_seq: 0,
        }
    }

    #[test]
    fn claim_publish_and_delta() {
        let s = state();
        let r = s.claim("n", "i1", 60, &["k1".into(), "k2".into()], 1000);
        assert_eq!(r, vec!["granted".to_string(), "granted".to_string()]);
        // Other owner sees busy while claim active.
        let r = s.claim("n", "i2", 60, &["k1".into()], 2000);
        assert_eq!(r, vec!["busy".to_string()]);
        assert_eq!(s.metrics.claim_conflicts_total.load(Ordering::Relaxed), 1);
        // Publish by non-owner skipped.
        let (p, sk) = s.publish("n", "i2", &[meta("k1", "-")], 3000);
        assert_eq!((p, sk), (0, 1));
        let (p, sk) = s.publish("n", "i1", &[meta("k1", "-"), meta("k2", "k1")], 3000);
        assert_eq!((p, sk), (2, 0));
        // Idempotent republish.
        let (p, sk) = s.publish("n", "i1", &[meta("k1", "-")], 3100);
        assert_eq!((p, sk), (0, 1));
        // Published key claim returns exists; missing returns granted; tombstoned after removal.
        let r = s.claim("n", "i3", 60, &["k1".into()], 3200);
        assert_eq!(r, vec!["exists".to_string()]);
        // Expired claim allows new owner.
        let r = s.claim("n", "i3", 60, &["k2".into()], 999_999);
        assert_eq!(r, vec!["exists".to_string()]);
        s.claim("n", "i3", 1, &["k3".into()], 1000);
        assert_eq!(
            s.claim("n", "i4", 60, &["k3".into()], 3000),
            vec!["granted".to_string()]
        );
        // No claim allows publish.
        let (p, _) = s.publish("n", "anyone", &[meta("k4", "-")], 4000);
        assert_eq!(p, 1);
        // Delta from 0 contains adds.
        let d = s.delta("n", 0).unwrap();
        assert_eq!(d.seq, 3);
        assert_eq!(d.adds.len(), 3);
        assert!(d.removes.is_empty());
        let d2 = s.delta("n", 2).unwrap();
        assert_eq!(d2.adds.len(), 1);
        assert_eq!(d2.adds[0].key, "k4");
        // Parent child count.
        let map = s.namespaces.read().unwrap();
        let ns = map.get("n").unwrap();
        assert_eq!(ns.child_count.get("k1").copied(), Some(1));
        assert_eq!(ns.objs["k4"].parent, "-");
    }

    #[test]
    fn delta_tentative_claim_lifecycle_and_bounds() {
        let s = state();
        let now = real_now_ms();
        let keys = vec!["k2".to_string(), "k1".to_string()];
        assert_eq!(
            s.claim("n", "i", 60, &keys, now),
            vec!["granted".to_string(), "granted".to_string()]
        );
        let seq0 = s.namespaces.read().unwrap().get("n").unwrap().seq;
        // since == seq still returns active tentative hints, sorted by key.
        let d = s.delta("n", seq0).unwrap();
        assert_eq!(d.seq, seq0);
        assert!(d.adds.is_empty() && d.removes.is_empty());
        assert_eq!(
            d.tentative
                .iter()
                .map(|t| t.key.as_str())
                .collect::<Vec<_>>(),
            vec!["k1", "k2"]
        );
        assert!(d
            .tentative
            .iter()
            .all(|t| t.ttl_ms > 0 && t.ttl_ms <= 60_000));
        // Polling does not advance seq.
        assert_eq!(s.namespaces.read().unwrap().get("n").unwrap().seq, seq0);
        // Legacy JSON without tentative still deserializes.
        let old: Delta = serde_json::from_str(r#"{"seq":1,"adds":[],"removes":[]}"#).unwrap();
        assert!(old.tentative.is_empty());

        // Publishing k1 removes its tentative hint and emits the add.
        assert_eq!(s.publish("n", "i", &[meta("k1", "-")], now), (1, 0));
        let d2 = s.delta("n", seq0).unwrap();
        assert_eq!(d2.adds.len(), 1);
        assert_eq!(d2.adds[0].key, "k1");
        assert_eq!(
            d2.tentative
                .iter()
                .map(|t| t.key.as_str())
                .collect::<Vec<_>>(),
            vec!["k2"]
        );

        // Releasing the claim removes the tentative hint.
        assert_eq!(s.release_claims("n", "i", &["k2".into()]), 1);
        let d3 = s.delta("n", d2.seq).unwrap();
        assert!(d3.tentative.is_empty());
        assert!(d3.adds.is_empty() && d3.removes.is_empty());

        // Expired claims are not advertised.
        let past = real_now_ms().saturating_sub(120_000);
        assert_eq!(
            s.claim("n", "i", 60, &["k3".into()], past),
            vec!["granted".to_string()]
        );
        assert!(s.delta("n", d3.seq).unwrap().tentative.is_empty());

        // Tentative hints share delta_resync_max_keys as a deterministic bound.
        let s2 = state_with_delta_limit(2);
        let ks = vec!["c".to_string(), "a".to_string(), "b".to_string()];
        assert_eq!(s2.claim("n", "i", 60, &ks, real_now_ms()).len(), 3);
        let d5 = s2.delta("n", 0).unwrap();
        assert_eq!(
            d5.tentative
                .iter()
                .map(|t| t.key.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        // No log entries -> tentative-only delta is not a 410.
        let s3 = state_with_delta_limit(1);
        assert_eq!(
            s3.claim("n", "i", 60, &["z".into(), "y".into()], real_now_ms())
                .len(),
            2
        );
        let d6 = s3.delta("n", 0).unwrap();
        assert_eq!(d6.tentative.len(), 1);
        assert_eq!(d6.tentative[0].key, "y");
    }

    #[test]
    fn delta_merges_and_410() {
        let s = state();
        // Insert and remove k1; final should be remove.
        s.claim("n", "i", 60, &["k1".into()], 0);
        s.publish("n", "i", &[meta("k1", "-")], 100);
        s.report(
            "n",
            &ReportRequest {
                absent: vec![AbsentReport {
                    key: "k1".into(),
                    reason: "404".into(),
                }],
                ..Default::default()
            },
            200,
        );
        let d = s.delta("n", 0).unwrap();
        assert!(d.adds.is_empty());
        assert_eq!(d.removes, vec!["k1".to_string()]);
        // Fill log past retention to trigger 410 for too-old since.
        let mut map = s.namespaces.write().unwrap();
        let ns = map.get_mut("n").unwrap();
        for i in 0..8100 {
            ns.append_delta(vec![], vec![format!("x{i}")]);
        }
        let seq_now = ns.seq;
        drop(map);
        let err = s.delta("n", 0).unwrap_err();
        assert_eq!(err.error, "too_far_behind");
        assert!(err.oldest_seq > 0);
        assert!(s.delta("n", seq_now).unwrap().adds.is_empty());
    }

    fn state_with_delta_limit(limit: usize) -> KvcatState {
        let cfg = Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            delta_resync_max_keys: limit,
            ..Default::default()
        };
        KvcatState::new(cfg, None)
    }

    #[test]
    fn delta_resync_max_keys_guard() {
        assert_eq!(Config::default().delta_resync_max_keys, 100_000);
        assert_eq!(state().cfg.delta_resync_max_keys, 100_000);

        // Merged adds above the limit return 410 too_far_behind.
        let s = state_with_delta_limit(5);
        let keys: Vec<String> = (0..6).map(|i| format!("k{i}")).collect();
        s.claim("n", "i", 60, &keys, 0);
        let metas: Vec<ObjMeta> = keys.iter().map(|k| meta(k, "-")).collect();
        assert_eq!(s.publish("n", "i", &metas, 100).0, 6);
        let err = s.delta("n", 0).unwrap_err();
        assert_eq!(err.error, "too_far_behind");
        assert!(err.oldest_seq > 0);

        // Exactly at the limit still returns the merged delta.
        let s2 = state_with_delta_limit(5);
        let keys2: Vec<String> = (0..5).map(|i| format!("k{i}")).collect();
        s2.claim("n", "i", 60, &keys2, 0);
        let metas2: Vec<ObjMeta> = keys2.iter().map(|k| meta(k, "-")).collect();
        assert_eq!(s2.publish("n", "i", &metas2, 100).0, 5);
        let d = s2.delta("n", 0).unwrap();
        assert_eq!(d.adds.len(), 5);
        assert!(d.removes.is_empty());

        // A single giant retire delta bails out while merging removes rather
        // than building the full final_state first.
        let s3 = state_with_delta_limit(100);
        s3.ensure_ns("n");
        {
            let mut map = s3.namespaces.write().unwrap();
            let st = map.get_mut("n").unwrap();
            let removes: Vec<String> = (0..1000).map(|i| format!("k{i}")).collect();
            st.append_delta(vec![], removes);
        }
        let err = s3.delta("n", 0).unwrap_err();
        assert_eq!(err.error, "too_far_behind");

        // Retire producing one oversized removes delta is rejected...
        let s4 = state_with_delta_limit(5);
        let keys4: Vec<String> = (0..6).map(|i| format!("k{i}")).collect();
        s4.claim("n", "i", 60, &keys4, 0);
        let metas4: Vec<ObjMeta> = keys4.iter().map(|k| meta(k, "-")).collect();
        s4.publish("n", "i", &metas4, 100);
        assert_eq!(s4.retire("n", 200), 6);
        let err = s4.delta("n", 6).unwrap_err();
        assert_eq!(err.error, "too_far_behind");
        // ...while a per-key delta without removals still works at seq 0..6? The
        // partial path (since=7) is empty and succeeds.
        assert!(s4.delta("n", 7).unwrap().removes.is_empty());

        // Small retire delta below the limit is returned normally.
        let s5 = state_with_delta_limit(5);
        let keys5: Vec<String> = (0..4).map(|i| format!("k{i}")).collect();
        s5.claim("n", "i", 60, &keys5, 0);
        let metas5: Vec<ObjMeta> = keys5.iter().map(|k| meta(k, "-")).collect();
        s5.publish("n", "i", &metas5, 100);
        assert_eq!(s5.retire("n", 200), 4);
        let d5 = s5.delta("n", 4).unwrap();
        assert_eq!(d5.removes.len(), 4);

        // delta_resync_max_keys = 0 disables the guard.
        let s6 = state_with_delta_limit(0);
        let keys6: Vec<String> = (0..20).map(|i| format!("k{i}")).collect();
        s6.claim("n", "i", 60, &keys6, 0);
        let metas6: Vec<ObjMeta> = keys6.iter().map(|k| meta(k, "-")).collect();
        s6.publish("n", "i", &metas6, 100);
        assert_eq!(s6.retire("n", 200), 20);
        let d6 = s6.delta("n", 0).unwrap();
        assert_eq!(d6.removes.len(), 20);
    }

    #[test]
    fn publish_over_tombstone_and_parent_changes() {
        let s = state();
        s.claim("n", "i", 60, &["p".into(), "c".into(), "c2".into()], 0);
        s.publish(
            "n",
            "i",
            &[meta("p", "-"), meta("c", "p"), meta("c2", "p")],
            100,
        );
        // Change parent of c to c2.
        let mut m = meta("c", "c2");
        m.xxh3 = "bb".into();
        let (p, sk) = s.publish("n", "i", &[m], 200);
        assert_eq!((p, sk), (1, 0));
        {
            let map = s.namespaces.read().unwrap();
            let ns = map.get("n").unwrap();
            assert_eq!(ns.child_count["p"], 1);
            assert_eq!(ns.child_count["c2"], 1);
        }
        // Tombstone c2 and republish.
        s.report(
            "n",
            &ReportRequest {
                absent: vec![AbsentReport {
                    key: "c2".into(),
                    reason: "404".into(),
                }],
                ..Default::default()
            },
            300,
        );
        let map = s.namespaces.read().unwrap();
        let ns = map.get("n").unwrap();
        assert!(matches!(ns.objs["c2"].state, ObjState::Tomb { .. }));
        assert_eq!(ns.child_count["c2"], 1);
        drop(map);
        let (p, _) = s.publish("n", "i", &[meta("c2", "p")], 400);
        assert_eq!(p, 1);
        // Publish over tombstone appends child count for new parent p.
        let map = s.namespaces.read().unwrap();
        assert_eq!(map.get("n").unwrap().child_count["p"], 1);
    }

    #[test]
    fn report_access_absent_corrupt_frontier() {
        let s = state();
        s.claim("n", "i", 60, &["a".into(), "b".into(), "c".into()], 0);
        s.publish(
            "n",
            "i",
            &[meta("a", "-"), meta("b", "a"), meta("c", "b")],
            100,
        );
        let req = ReportRequest {
            instance: "i1".into(),
            applied_seq: 3,
            access: vec!["a".into()],
            absent: vec![AbsentReport {
                key: "b".into(),
                reason: "404".into(),
            }],
            corrupt: vec![AbsentReport {
                key: "c".into(),
                reason: "xxh3".into(),
            }],
            frontier: vec![
                FrontierReport {
                    key: "f1".into(),
                    req: "r1".into(),
                },
                FrontierReport {
                    key: "f1".into(),
                    req: "r1".into(),
                },
            ],
        };
        let resp = s.report("n", &req, 1000);
        assert_eq!(
            resp.frontier_counts,
            vec![
                FrontierCount {
                    key: "f1".into(),
                    count: 1
                },
                FrontierCount {
                    key: "f1".into(),
                    count: 1
                }
            ]
        );
        assert_eq!(s.frontier_count("n", "f1"), 1);
        assert_eq!(s.frontier_count("n", "missing"), 0);
        let resp2 = s.report(
            "n",
            &ReportRequest {
                frontier: vec![FrontierReport {
                    key: "f1".into(),
                    req: "r2".into(),
                }],
                ..Default::default()
            },
            2000,
        );
        assert_eq!(resp2.frontier_counts[0].count, 2);
        // Frontier expiry after 6h.
        let resp3 = s.report(
            "n",
            &ReportRequest {
                frontier: vec![FrontierReport {
                    key: "f1".into(),
                    req: "r3".into(),
                }],
                ..Default::default()
            },
            2000 + FRONTIER_TTL_MS + 1,
        );
        assert_eq!(resp3.frontier_counts[0].count, 1);
        // a still present, b and c tombstoned.
        {
            let map = s.namespaces.read().unwrap();
            let ns = map.get("n").unwrap();
            assert!(matches!(ns.objs["a"].state, ObjState::Present));
            assert_eq!(ns.objs["a"].hits, 1);
            assert_eq!(ns.objs["a"].t_access, 1000);
            assert!(matches!(ns.objs["b"].state, ObjState::Tomb { .. }));
            assert!(matches!(ns.objs["c"].state, ObjState::Tomb { .. }));
        }
        // Access during grace resets tombstone timer.
        s.report(
            "n",
            &ReportRequest {
                access: vec!["b".into()],
                ..Default::default()
            },
            5000,
        );
        let map = s.namespaces.read().unwrap();
        match map.get("n").unwrap().objs["b"].state {
            ObjState::Tomb { at_ms } => assert_eq!(at_ms, 5000),
            _ => panic!("expected tomb"),
        }
        drop(map);
        // Report for unknown key does nothing and instance applied_seq updates if exists.
        s.report(
            "n",
            &ReportRequest {
                access: vec!["zzz".into()],
                ..Default::default()
            },
            6000,
        );
        let hb = s.heartbeat("i1", &heartbeat("n", 0.0, 0.0, 1.0, 1.0), 6000);
        assert!(hb.epoch_ok);
        s.report(
            "n",
            &ReportRequest {
                instance: "i1".into(),
                applied_seq: 9,
                ..Default::default()
            },
            6000,
        );
        assert_eq!(s.instances.read().unwrap()["i1"].applied_seq, 9);
    }

    #[test]
    fn register_rules() {
        let s = state();
        let f = json!({"model_fp": "a", "tokens_per_hash": 128});
        let d1 = Descriptor::new("n", "i1", "t1", f.clone()).unwrap();
        assert_eq!(s.register("n", "i1", &d1).status, "ok");
        // Same descriptor ok.
        assert_eq!(s.register("n", "i2", &d1).status, "ok");
        // Wrong ns mismatch.
        let wrong = Descriptor::new("other", "i", "t", f.clone()).unwrap();
        let r = s.register("n", "i2", &wrong);
        assert_eq!(r.status, "mismatch");
        assert_eq!(r.fields, vec!["ns_id".to_string()]);
        // Field mismatch returns sorted fields.
        let d2 = Descriptor::new("n", "i2", "t2", json!({"model_fp": "b"})).unwrap();
        let r = s.register("n", "i2", &d2);
        assert_eq!(r.status, "mismatch");
        assert_eq!(
            r.fields,
            vec!["model_fp".to_string(), "tokens_per_hash".to_string()]
        );
        // none_hash_fp can be filled later.
        let d3 = Descriptor::new(
            "n",
            "i2",
            "t2",
            json!({"model_fp": "a", "tokens_per_hash": 128, "none_hash_fp": "abcd"}),
        )
        .unwrap();
        assert_eq!(s.register("n", "i2", &d3).status, "ok");
        assert_eq!(
            s.namespaces.read().unwrap()["n"]
                .descriptor
                .as_ref()
                .unwrap()
                .fields["none_hash_fp"],
            json!("abcd")
        );
        // Different none hash now mismatches.
        let d4 = Descriptor::new(
            "n",
            "i3",
            "t3",
            json!({"model_fp": "a", "tokens_per_hash": 128, "none_hash_fp": "ffff"}),
        )
        .unwrap();
        assert_eq!(
            s.register("n", "i3", &d4).fields,
            vec!["none_hash_fp".to_string()]
        );
        // Non-string none_hash_fp differs from the existing string value.
        let d5 = Descriptor::new(
            "n",
            "i3",
            "t3",
            json!({"model_fp": "a", "tokens_per_hash": 128, "none_hash_fp": 5}),
        )
        .unwrap();
        assert_eq!(
            s.register("n", "i3", &d5).fields,
            vec!["none_hash_fp".to_string()]
        );
    }

    #[tokio::test]
    async fn snapshot_and_filter() {
        let s = state();
        let empty = s.build_snapshot_cached("n", 10).await.unwrap();
        let de = decode_snapshot_bytes(&empty.binary).unwrap();
        assert_eq!(de.seq, 0);
        assert_eq!(de.keys, 0);
        assert!(de.filter.is_some());
        assert!(empty.snapshot.is_none());
        s.claim("n", "i", 60, &["k1".into(), "k2".into()], 0);
        s.publish("n", "i", &[meta("k1", "-"), meta("k2", "-")], 20);
        let cached = s.build_snapshot_cached("n", 30).await.unwrap();
        assert!(cached.snapshot.is_none());
        let decoded = decode_snapshot_bytes(&cached.binary).unwrap();
        assert_eq!(decoded.keys, 2);
        assert_eq!(decoded.seq, 2);
        let built_at = decoded.built_at_ms;
        let f = decoded.into_filter().unwrap().unwrap();
        assert!(f.contains(b"k1"));
        assert!(f.contains(b"k2"));
        // Binary bytes are shared (Bytes O(1) clone) on cache hits.
        let hit = s.snapshot_binary("n", 35).await.unwrap();
        assert_eq!(cached.binary.as_ptr(), hit.as_ptr());
        // Unchanged seq returns cached snapshot.
        let snap2 = s.build_snapshot_cached("n", 40).await.unwrap();
        let d2 = decode_snapshot_bytes(&snap2.binary).unwrap();
        assert_eq!(built_at, d2.built_at_ms);
        // JSON compatibility decodes from cached binary.
        let json = s.snapshot_json("n", 45).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(v["keys"], 2);
        assert_eq!(v["filter"]["kind"], "fuse16");
        // Tombstone invalidates (new seq) and reduces next snapshot count.
        s.report(
            "n",
            &ReportRequest {
                absent: vec![AbsentReport {
                    key: "k1".into(),
                    reason: "404".into(),
                }],
                ..Default::default()
            },
            50,
        );
        let snap3 = s.build_snapshot_cached("n", 60).await.unwrap();
        let d3 = decode_snapshot_bytes(&snap3.binary).unwrap();
        assert_eq!(d3.keys, 1);
        assert_eq!(d3.seq, 3);
        let f3 = d3.into_filter().unwrap().unwrap();
        assert!(f3.contains(b"k2"));
        // Filter lazily restored from a persisted snapshot (ensure_filter).
        let mut map = s.namespaces.write().unwrap();
        let ns = map.get_mut("n").unwrap();
        assert!(ns.filter.is_some());
        ns.snapshot = Some(Snapshot {
            ns: "n".into(),
            seq: 3,
            keys: 1,
            filter: Some(f3.to_snapshot()),
            built_at_ms: 60,
        });
        ns.filter = None;
        ns.ensure_filter();
        assert!(ns.filter.is_some());
    }

    #[test]
    fn heartbeat_shares_flags_epoch() {
        let s = state();
        let mut req = heartbeat("n", 10.0, 10.0, 1.0, 1.0);
        req.epoch = Some(0);
        let hb = s.heartbeat("i1", &req, 1000);
        assert_eq!(hb.read_grant_bytes_per_s, 10.0);
        assert_eq!(hb.write_grant_bytes_per_s, 10.0);
        assert!(hb.epoch_ok);
        assert_eq!(hb.share_ttl_s, 5);
        assert!(hb.read_enabled && hb.write_enabled);
        // Second instance competing for 11.5 GB/s read.
        let r2 = heartbeat("n", 20e9, 6e7, 1.0, 1.0);
        let hb2 = s.heartbeat("i2", &r2, 2000);
        // i1 demand 10, i2 demand 20e9: granting follows demand proportionally
        // rather than a constant link/N split.
        let hb1b = s.heartbeat("i1", &heartbeat("n", 10.0, 10.0, 1.0, 1.0), 2000);
        assert!(hb1b.read_grant_bytes_per_s > 0.0);
        assert!(hb2.read_grant_bytes_per_s <= 11.5e9 + 1.0);
        assert!(hb2.read_grant_bytes_per_s > hb1b.read_grant_bytes_per_s);
        // Two saturated, equal-demand instances split link fairly.
        let s_eq = state();
        let _a0 = s_eq.heartbeat("s1", &heartbeat("n", 50e9, 0.0, 1.0, 1.0), 2100);
        let b = s_eq.heartbeat("s2", &heartbeat("n", 50e9, 0.0, 1.0, 1.0), 2100);
        let a = s_eq.heartbeat("s1", &heartbeat("n", 50e9, 0.0, 1.0, 1.0), 2100);
        assert!((a.read_grant_bytes_per_s - 5.75e9).abs() < 1.0);
        assert!((b.read_grant_bytes_per_s - 5.75e9).abs() < 1.0);
        // Skewed saturated demands share proportionally to demand.
        let s_skew = state();
        let _c0 = s_skew.heartbeat("s1", &heartbeat("n", 30e9, 0.0, 1.0, 1.0), 2100);
        let d = s_skew.heartbeat("s2", &heartbeat("n", 10e9, 0.0, 1.0, 1.0), 2100);
        let c = s_skew.heartbeat("s1", &heartbeat("n", 30e9, 0.0, 1.0, 1.0), 2100);
        assert!((c.read_grant_bytes_per_s / d.read_grant_bytes_per_s - 3.0).abs() < 0.2);
        let j = *s.metrics.jain_fairness.lock().unwrap();
        assert!(j > 0.0 && j <= 1.0);
        assert_eq!(s.metrics.instances_active.load(Ordering::Relaxed), 2);
        // Flags admin.
        let nf = s.set_flags(
            "i1",
            &FlagsRequest {
                read_enabled: Some(false),
                write_enabled: None,
            },
        );
        assert_eq!(nf, Some((false, true)));
        assert!(s.set_flags("missing", &FlagsRequest::default()).is_none());
        let hb = s.heartbeat("i1", &heartbeat("n", 10.0, 10.0, 1.0, 1.0), 2500);
        assert!(!hb.read_enabled);
        assert!(hb.write_enabled);
        // Epoch bump fences old epoch.
        assert_eq!(s.bump_epoch_in_memory(), 1);
        let mut old = heartbeat("n", 10.0, 10.0, 1.0, 1.0);
        old.epoch = Some(0);
        let hb = s.heartbeat("i1", &old, 2600);
        assert_eq!(hb.epoch, 1);
        assert!(!hb.epoch_ok);
        old.epoch = Some(1);
        assert!(s.heartbeat("i1", &old, 2700).epoch_ok);
        // Inactive instance drops out after 5s and fallback share applies.
        let hb = s.heartbeat("i2", &heartbeat("n", 100e9, 1e9, 1.0, 1.0), 9000);
        assert!(hb.read_grant_bytes_per_s > 0.0);
        assert_eq!(s.metrics.instances_active.load(Ordering::Relaxed), 1);
        // Heartbeat with empty ns uses default.
        let hb = s.heartbeat("i3", &HeartbeatRequest::default(), 9100);
        assert_eq!(hb.epoch, 1);
        // ns disabled by GC blocks write_enabled.
        {
            let mut map = s.namespaces.write().unwrap();
            map.get_mut("n").unwrap().write_enabled = false;
        }
        let hb = s.heartbeat("i1", &heartbeat("n", 10.0, 10.0, 1.0, 1.0), 9200);
        assert!(!hb.write_enabled);
    }

    #[test]
    fn retire_tombstones_present_only() {
        let s = state();
        assert_eq!(s.retire("missing", 0), 0);
        s.claim("n", "i", 60, &["a".into(), "b".into()], 0);
        s.publish("n", "i", &[meta("a", "-"), meta("b", "-")], 10);
        s.report(
            "n",
            &ReportRequest {
                absent: vec![AbsentReport {
                    key: "a".into(),
                    reason: "404".into(),
                }],
                ..Default::default()
            },
            20,
        );
        assert_eq!(s.retire("n", 30), 1);
        let map = s.namespaces.read().unwrap();
        let ns = map.get("n").unwrap();
        assert_eq!(ns.present_count(), 0);
        assert_eq!(ns.tombstone_count(), 2);
        // purge removes a tombstone and appends delta; purging missing returns false.
        drop(map);
        let mut map = s.namespaces.write().unwrap();
        let ns = map.get_mut("n").unwrap();
        assert!(ns.purge("a"));
        assert!(!ns.purge("a"));
        assert!(!ns.tombstone("missing", 100));
        assert!(!ns.tombstone("a", 100)); // already purged
    }

    #[test]
    fn metrics_text_contains_all_names() {
        let s = state();
        let m = s.metrics;
        m.snapshot_build_seconds.lock().unwrap().push(0.1);
        m.reconcile_seconds.lock().unwrap().push(0.2);
        let text = m.prometheus();
        for name in [
            "objects",
            "usage_ratio",
            "tombstones",
            "delete_objects_total",
            "orphans",
            "grace_violation_total",
            "write_bytes_total",
            "dwpd_24h",
            "jain_fairness",
            "claim_conflicts_total",
            "instances_active",
            "snapshot_build_seconds",
            "reconcile_seconds",
            "persisted_load_errors_total",
            "wal_bytes_written_total",
            "state_bytes_written_total",
            "snapshot_bytes_written_total",
            "namespaces_reclaimed_total",
            "namespaces",
            "foreign_partitions_detected",
            "gc_due_backlog",
            "gc_delete_batches_total",
            "gc_delete_batch_errors_total",
            "gc_delete_key_errors_total",
            "gc_delete_errors_total",
            "gc_purged_total",
            "gc_poisoned_total",
            "gc_delete_seconds",
        ] {
            assert!(
                text.contains(&format!("kvs3_kvcat_{name}")),
                "missing {name}"
            );
        }
    }

    #[test]
    fn classes() {
        assert_eq!(Class::parse("session"), Class::Session);
        assert_eq!(Class::parse("shared"), Class::Shared);
        assert_eq!(Class::parse("weird"), Class::Auto);
        assert_eq!(Class::parse("auto").as_str(), "auto");
        assert!(Class::Auto.order() < Class::Session.order());
        assert!(Class::Session.order() < Class::Shared.order());
        let e = state();
        assert!(!e.cfg.s3_bucket.is_empty());
    }

    #[tokio::test]
    async fn epoch_persists_across_restart() {
        use kvs3_common::s3::memory::MemoryStore;
        let store = Arc::new(MemoryStore::new());
        let cfg = Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            auth_token: Some("t".into()),
            ..Default::default()
        };
        let s1 = KvcatState::new(cfg.clone(), Some(store.clone()));
        assert_eq!(s1.load_epoch().await.unwrap(), 0);
        assert_eq!(s1.bump_epoch_persisted().await.unwrap(), 1);
        let s2 = KvcatState::new(cfg, Some(store));
        assert_eq!(s2.load_epoch().await.unwrap(), 1);
        assert_eq!(s2.bump_epoch_persisted().await.unwrap(), 2);
    }
    #[tokio::test]
    async fn epoch_monotonic_and_legacy_migration() {
        use kvs3_common::s3::memory::MemoryStore;
        let store = Arc::new(MemoryStore::new());
        let cfg = Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            ..Default::default()
        };
        // New partitioned key already contains epoch 5.
        let doc =
            serde_json::to_vec(&json!({"epoch":5,"generation":"gen1","bucket":"kv"})).unwrap();
        store.put_sync("meta", "_epoch/kv.json", doc, Default::default());
        let s = KvcatState::new(cfg.clone(), Some(store.clone()));
        assert_eq!(s.load_epoch().await.unwrap(), 5);
        assert_eq!(s.epoch_info().1, "gen1");
        // Roll the file back to epoch 2: load must not lower in-memory epoch and
        // must repair the file monotonically.
        let old =
            serde_json::to_vec(&json!({"epoch":2,"generation":"gen1","bucket":"kv"})).unwrap();
        store.put_sync("meta", "_epoch/kv.json", old, Default::default());
        assert_eq!(s.load_epoch().await.unwrap(), 5);
        assert_eq!(s.epoch_info().0, 5);
        let repaired = store.get_sync("meta", "_epoch/kv.json").unwrap().body;
        let v: serde_json::Value = serde_json::from_slice(&repaired).unwrap();
        assert_eq!(v["epoch"], json!(5));
        // Bump reads the file first and never writes an epoch smaller than either
        // the file or the in-memory value.
        let s2 = KvcatState::new(cfg.clone(), Some(store.clone()));
        store.put_sync(
            "meta",
            "_epoch/kv.json",
            serde_json::to_vec(&json!({"epoch":9,"generation":"gen1","bucket":"kv"})).unwrap(),
            Default::default(),
        );
        assert_eq!(s2.bump_epoch_persisted().await.unwrap(), 10);
        let last = store.get_sync("meta", "_epoch/kv.json").unwrap().body;
        let lv: serde_json::Value = serde_json::from_slice(&last).unwrap();
        assert_eq!(lv["epoch"], json!(10));
        // Old root _epoch.json is read once and migrated to the partition key.
        let store2 = Arc::new(MemoryStore::new());
        store2.put_sync(
            "meta",
            "_epoch.json",
            serde_json::to_vec(&json!({"epoch":7})).unwrap(),
            Default::default(),
        );
        let s3 = KvcatState::new(cfg.clone(), Some(store2.clone()));
        assert_eq!(s3.load_epoch().await.unwrap(), 7);
        let migrated = store2.get_sync("meta", "_epoch/kv.json").unwrap().body;
        let mv: serde_json::Value = serde_json::from_slice(&migrated).unwrap();
        assert_eq!(mv["epoch"], json!(7));
        assert_eq!(mv["bucket"], json!("kv"));
        // Bucket mismatch in epoch doc is rejected.
        store2.put_sync(
            "meta",
            "_epoch/kv.json",
            serde_json::to_vec(&json!({"epoch":8,"bucket":"other"})).unwrap(),
            Default::default(),
        );
        let s4 = KvcatState::new(cfg, Some(store2));
        assert!(s4
            .load_epoch()
            .await
            .unwrap_err()
            .contains("belongs to bucket"));
    }

    #[test]
    fn register_bucket_mismatch_rejected() {
        let s = state();
        let d = Descriptor::new(
            "n",
            "i1",
            "t1",
            json!({"model_fp":"a","tokens_per_hash":128,"bucket":"other"}),
        )
        .unwrap();
        let r = s.register("n", "i1", &d);
        assert_eq!(r.status, "mismatch");
        assert_eq!(r.fields, vec!["bucket".to_string()]);
        let ok = Descriptor::new(
            "n",
            "i1",
            "t1",
            json!({"model_fp":"a","tokens_per_hash":128,"bucket":"kv"}),
        )
        .unwrap();
        assert_eq!(s.register("n", "i1", &ok).status, "ok");
    }

    #[tokio::test]
    async fn purge_does_not_append_delta_and_republish_over_tombstone() {
        let s = state();
        s.claim("n", "i", 60, &["k".into()], 0);
        s.publish("n", "i", &[meta("k", "-")], 10);
        let seq0 = s.namespaces.read().unwrap()["n"].seq;
        s.report(
            "n",
            &ReportRequest {
                absent: vec![AbsentReport {
                    key: "k".into(),
                    reason: "404".into(),
                }],
                ..Default::default()
            },
            20,
        );
        let seq1 = s.namespaces.read().unwrap()["n"].seq;
        assert_eq!(seq1, seq0 + 1);
        {
            let mut map = s.namespaces.write().unwrap();
            let st = map.get_mut("n").unwrap();
            assert!(st.purge("k"));
            assert_eq!(st.seq, seq1);
            assert_eq!(st.present_count(), 0);
            assert_eq!(st.tombstone_count(), 0);
        }
        // Republishing over a tombstone restores counters and removes due entry.
        s.claim("n", "i", 60, &["j".into()], 0);
        s.publish("n", "i", &[meta("j", "-")], 30);
        s.report(
            "n",
            &ReportRequest {
                absent: vec![AbsentReport {
                    key: "j".into(),
                    reason: "404".into(),
                }],
                ..Default::default()
            },
            40,
        );
        let mut m = meta("j", "-");
        m.xxh3 = "bb".into();
        let (p, _) = s.publish("n", "i", &[m], 50);
        assert_eq!(p, 1);
        let map = s.namespaces.read().unwrap();
        let st = map.get("n").unwrap();
        assert_eq!(st.present_count(), 1);
        assert_eq!(st.tombstone_count(), 0);
        assert!(st.due_index.is_empty());
        assert!(st.leaf_index.contains(&(0, 50, "j".to_string())));
    }
    #[tokio::test]
    async fn report_notifies_only_on_seq_change() {
        use tokio::time::{timeout, Duration};
        let s = state();
        s.claim("n", "i", 60, &["k".into()], 0);
        s.publish("n", "i", &[meta("k", "-")], 10);
        let notified = s.snapshot_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        // Access-only report updates t_access but does not change seq.
        s.report(
            "n",
            &ReportRequest {
                access: vec!["k".into()],
                ..Default::default()
            },
            20,
        );
        assert!(
            timeout(Duration::from_millis(30), &mut notified)
                .await
                .is_err(),
            "no notify without seq change"
        );
        // Tombstone appends a delta and wakes snapshot builders.
        s.report(
            "n",
            &ReportRequest {
                absent: vec![AbsentReport {
                    key: "k".into(),
                    reason: "404".into(),
                }],
                ..Default::default()
            },
            30,
        );
        assert!(
            timeout(Duration::from_millis(30), &mut notified)
                .await
                .is_ok(),
            "notify on seq change"
        );
    }

    #[tokio::test]
    async fn snapshot_build_single_flight() {
        let s = state();
        s.ensure_ns("n");
        {
            let mut map = s.namespaces.write().unwrap();
            let st = map.get_mut("n").unwrap();
            for i in 0..200 {
                st.insert_present(&format!("k{i:04}"), &meta(&format!("k{i:04}"), "-"), 1, 1);
            }
        }
        let (a, b) = tokio::join!(
            s.build_snapshot_cached("n", 10),
            s.build_snapshot_cached("n", 11)
        );
        let a = a.unwrap();
        let b = b.unwrap();
        assert_eq!(a.binary.as_ptr(), b.binary.as_ptr());
        assert_eq!(a.seq, b.seq);
    }

    #[test]
    fn delta_partition_point_boundaries() {
        let s = state();
        s.ensure_ns("n");
        {
            let mut map = s.namespaces.write().unwrap();
            let st = map.get_mut("n").unwrap();
            for i in 0..8000usize {
                st.append_delta(
                    vec![ObjMeta {
                        key: format!("k{i:05}"),
                        len: 1,
                        pos: 0,
                        parent: "-".into(),
                        class: "auto".into(),
                        xxh3: "aa".into(),
                        durability: String::new(),
                        seg: String::new(),
                        seg_off: 0,
                        mac: String::new(),
                    }],
                    vec![],
                );
            }
        }
        let mid = s.delta("n", 4000).unwrap();
        assert_eq!(mid.seq, 8000);
        assert_eq!(mid.adds.len(), 4000);
        assert_eq!(mid.adds[0].key, "k04000");
        assert_eq!(mid.adds[3999].key, "k07999");
        assert!(s.delta("n", 8000).unwrap().adds.is_empty());
        let last = s.delta("n", 7999).unwrap();
        assert_eq!(last.adds.len(), 1);
        assert_eq!(last.adds[0].key, "k07999");
    }

    #[test]
    fn durability_temp_index_publish_update_tombstone_and_legacy_serde() {
        let s = state();
        s.ensure_ns("n");
        let mut tm = meta("t", "-");
        tm.durability = "temp".into();
        s.claim("n", "i", 60, &["t".into()], 0);
        let (p, sk) = s.publish("n", "i", &[tm.clone()], 100);
        assert_eq!((p, sk), (1, 0));
        {
            let map = s.namespaces.read().unwrap();
            let ns = map.get("n").unwrap();
            assert_eq!(ns.objs["t"].durability, Durability::Temp);
            assert!(ns.temp_index.contains(&(100, "t".to_string())));
            let last = ns.log.back().unwrap();
            assert_eq!(last.adds[0].durability, "temp");
            assert!(matches!(ns.objs["t"].state, ObjState::Present));
        }
        // Re-publish same content with changed durability: no delta, no seq
        // bump, index updated.
        let seq_before = s.namespaces.read().unwrap()["n"].seq;
        let (p2, sk2) = s.publish("n", "i", &[meta("t", "-")], 200);
        assert_eq!((p2, sk2), (0, 1));
        {
            let map = s.namespaces.read().unwrap();
            let ns = map.get("n").unwrap();
            assert_eq!(ns.seq, seq_before);
            assert_eq!(ns.objs["t"].durability, Durability::Durable);
            assert!(ns.temp_index.is_empty());
        }
        // Switch back to temp and rebuild across tombstone/purge.
        let (p3, _) = s.publish("n", "i", &[tm.clone()], 300);
        assert_eq!(p3, 0);
        {
            let map = s.namespaces.read().unwrap();
            let ns = map.get("n").unwrap();
            assert_eq!(ns.objs["t"].durability, Durability::Temp);
            assert!(ns.temp_index.contains(&(100, "t".to_string())));
        }
        {
            let mut map = s.namespaces.write().unwrap();
            let ns = map.get_mut("n").unwrap();
            assert!(ns.tombstone("t", 400));
            assert!(ns.temp_index.is_empty());
            assert!(ns.due_index.contains(&(400, "t".to_string())));
            assert!(ns.temp_due_index.contains(&(400, "t".to_string())));
            assert!(!ns.durable_due_index.contains(&(400, "t".to_string())));
            // Rebuild from objs restores all derived indexes for a tombstone.
            ns.rebuild_indexes();
            assert!(ns.due_index.contains(&(400, "t".to_string())));
            assert!(ns.temp_due_index.contains(&(400, "t".to_string())));
            assert!(ns.purge("t"));
            assert!(ns.due_index.is_empty());
            assert!(ns.temp_due_index.is_empty());
            assert!(ns.temp_index.is_empty());
        }
        // Republish temp then rebuild_indexes restores present temp_index.
        let mut tm2 = meta("u", "-");
        tm2.durability = "temp".into();
        {
            let mut map = s.namespaces.write().unwrap();
            let ns = map.get_mut("n").unwrap();
            ns.insert_present("u", &tm2, 500, 555);
            ns.rebuild_indexes();
            assert!(ns.temp_index.contains(&(555, "u".to_string())));
        }
        // Legacy Obj JSON without durability defaults to Durable.
        let legacy: Obj = serde_json::from_str(
            r#"{"len":1,"pos":0,"parent":"-","class":"auto","xxh3":"aa","t_store":1,"t_access":1,"hits":0,"state":{"state":"present"}}"#,
        )
        .unwrap();
        assert_eq!(legacy.durability, Durability::Durable);
        assert_eq!(Durability::parse(""), Durability::Durable);
        assert_eq!(Durability::parse("durable"), Durability::Durable);
        assert_eq!(Durability::parse("temp"), Durability::Temp);
        assert_eq!(Durability::Temp.as_str(), "temp");
        assert_eq!(Durability::Durable.meta_string(), "");
        assert_eq!(Durability::Temp.meta_string(), "temp");
        assert_eq!(Durability::Temp.bucket(&s.cfg), "kv");
    }

    #[test]
    fn durability_bucket_selection_temp_bucket() {
        let cfg = Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            temp_bucket: Some("kv-temp".into()),
            kvcat_meta_bucket: "meta".into(),
            ..Default::default()
        };
        assert_eq!(Durability::Temp.bucket(&cfg), "kv-temp");
        assert_eq!(Durability::Durable.bucket(&cfg), "kv");
        let cfg_blank = Config {
            temp_bucket: Some(String::new()),
            ..cfg
        };
        assert_eq!(Durability::Temp.bucket(&cfg_blank), "kv");
    }

    #[test]
    fn segment_refcounts_segmap_and_legacy_obj_serde() {
        let s = state();
        s.ensure_ns("n");
        let mut a = meta("a", "-");
        a.seg = "seg/n/aa/bb/1-i0000000000000000-job-0.seg".into();
        a.seg_off = 0;
        a.mac = "ma".into();
        let mut b = meta("b", "-");
        b.seg = a.seg.clone();
        b.seg_off = 128;
        b.mac = "mb".into();
        b.durability = "temp".into();
        let (p, sk) = s.publish("n", "i", &[a.clone(), b.clone()], 100);
        assert_eq!((p, sk), (2, 0));
        {
            let map = s.namespaces.read().unwrap();
            let ns = map.get("n").unwrap();
            assert_eq!(ns.seg_ref_count(&a.seg), 2);
            let o = &ns.objs["a"];
            assert_eq!(o.seg, a.seg);
            assert_eq!(o.seg_off, 0);
            assert_eq!(o.mac, "ma");
        }
        let entries = s.segmap("n", &["b".into(), "zz".into(), "a".into()]);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].key, "b");
        assert_eq!(entries[0].durability, "temp");
        assert_eq!(entries[0].seg_off, 128);
        assert_eq!(entries[1].key, "a");
        assert!(entries[1].durability.is_empty());
        // Same content republish updates mac/seg without delta, refs updated.
        let mut a2 = a.clone();
        a2.seg = "seg/n/aa/bb/2-i0000000000000000-job-1.seg".into();
        a2.mac = "ma2".into();
        let (p, sk) = s.publish("n", "i", &[a2.clone()], 200);
        assert_eq!((p, sk), (0, 1));
        {
            let map = s.namespaces.read().unwrap();
            let ns = map.get("n").unwrap();
            assert_eq!(ns.seg_ref_count(&a.seg), 1);
            assert_eq!(ns.seg_ref_count(&a2.seg), 1);
            assert_eq!(ns.objs["a"].mac, "ma2");
            assert_eq!(ns.objs["a"].seg, a2.seg);
        }
        // Tombstone decrements; purging a tombstone must not double-decrement.
        {
            let mut map = s.namespaces.write().unwrap();
            let ns = map.get_mut("n").unwrap();
            assert!(ns.apply_tombstone("a", 300).is_some());
            assert_eq!(ns.seg_ref_count(&a2.seg), 0);
            assert!(ns.purge("a"));
            assert_eq!(ns.seg_ref_count(&a.seg), 1);
            assert!(ns.apply_tombstone("b", 310).is_some());
            assert_eq!(ns.seg_ref_count(&a.seg), 0);
            assert!(ns.purge("b"));
        }
        // rebuild_indexes restores refcounts from Present objs and clears stale.
        let mut c = meta("c", "-");
        c.seg = a.seg.clone();
        c.mac = "mc".into();
        let mut d = meta("d", "-");
        d.seg = a.seg.clone();
        d.seg_off = 256;
        d.mac = "md".into();
        s.publish("n", "i", &[c.clone(), d.clone()], 400);
        {
            let mut map = s.namespaces.write().unwrap();
            let ns = map.get_mut("n").unwrap();
            ns.rebuild_indexes();
            assert_eq!(ns.seg_ref_count(&a.seg), 2);
            assert_eq!(ns.seg_ref_count(&a2.seg), 0);
        }
        // Delta emits new segment fields.
        let mut e = meta("e", "-");
        e.seg = "seg/n/aa/bb/3-i0000000000000000-job-2.seg".into();
        e.seg_off = 512;
        e.mac = "me".into();
        s.publish("n", "i", &[e.clone()], 500);
        let delta = s.delta("n", 0).unwrap();
        let add = delta.adds.iter().find(|m| m.key == "e").unwrap();
        assert_eq!(add.seg, e.seg);
        assert_eq!(add.seg_off, 512);
        assert_eq!(add.mac, "me");
        // Persisted Obj JSON with segment fields round-trips; legacy defaults.
        let legacy: Obj = serde_json::from_str(
            r#"{"len":1,"pos":0,"parent":"-","class":"auto","xxh3":"aa","t_store":1,"t_access":1,"hits":0,"state":{"state":"present"},"durability":"durable","seg":"seg/n/aa/bb/1-i-job-0.seg","seg_off":64,"mac":"mm"}"#,
        )
        .unwrap();
        assert_eq!(legacy.seg, "seg/n/aa/bb/1-i-job-0.seg");
        assert_eq!(legacy.seg_off, 64);
        assert_eq!(legacy.mac, "mm");
        let old: Obj = serde_json::from_str(
            r#"{"len":1,"pos":0,"parent":"-","class":"auto","xxh3":"aa","t_store":1,"t_access":1,"hits":0,"state":{"state":"present"}}"#,
        )
        .unwrap();
        assert!(old.seg.is_empty());
        assert_eq!(old.seg_off, 0);
        assert!(old.mac.is_empty());
    }
}
