use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::Bound;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use bytes::Bytes;
use kvs3_common::fuse16::{FilterSnapshot, Fuse16};
use kvs3_common::ns::Descriptor;
use kvs3_common::proto::*;
use kvs3_common::s3::{ObjectStore, PutObjectResult, StoreError};
use kvs3_common::snapfmt::{decode_snapshot_bytes, encode_snapshot_binary_parts};
use serde::{Deserialize, Serialize};

use crate::boot::Boot;
use crate::claims::{ClaimTable, TentativeSeg};
use crate::config::Config;
use crate::dwpd::{DwpdTracker, TokenBucket};
use crate::frontier::FrontierCounts;
use crate::lease::{LeaseMode, LeaseState, LeasedStore, Role};
use crate::metrics::{Histogram, HttpStats, LoopBeats, TimedRwLock};
use crate::secret::SecretFile;
use crate::shares::{jain, read_demand_shares, weighted_max_min, ArbCfg, Arbiter, HbIn};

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
/// Hard cap on namespaces per bucket (SE-02 §4).
pub const MAX_NAMESPACES: usize = 256;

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
    pub first_at_ms: u64,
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
    /// Object incarnation generation; bumped on publish/replace. CP-12 delete
    /// intents capture this so a stale delete never removes a new object.
    #[serde(default)]
    pub gen: u32,
    /// Durable delete-intent flag (CP-12): Tomb with deleting=true has an
    /// intent persisted and must not be overwritten by a publish until settled.
    #[serde(default)]
    pub deleting: bool,
    /// Tombstone reason (SE-02/CP-12): lru, ttl, absent, corrupt, orphan, admin.
    #[serde(default)]
    pub tomb_reason: String,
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
    /// Build wall-clock time (ms) for the post-restart relaxed hit window.
    pub built_ms: u64,
    /// Lazy decoded JSON view: built only when the legacy ?format=json
    /// endpoint needs it; binary is the canonical cached form.
    pub snapshot: Option<Arc<Snapshot>>,
    pub binary: Bytes,
}

#[derive(Debug, Clone)]
pub struct Bf16SnapshotCache {
    pub seq: u64,
    pub built_ms: u64,
    pub binary: Bytes,
}

pub type LeafKey = (u8, u64, String);

/// Random identity for a fresh NsState incarnation. Included in the persisted
/// state and in WAL objects so a stale WAL left behind by a reclaimed
/// namespace can never be replayed into a re-created namespace that happens
/// to reuse the same sequence number.
pub fn fresh_state_id() -> u64 {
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
    #[serde(skip)]
    pub claim_table: ClaimTable,
    pub log: VecDeque<Delta>,
    /// All existence changes with seq <= log_floor are no longer in `log`.
    #[serde(skip)]
    pub log_floor: u64,
    /// Set when the namespace loaded with truncated WAL history; persisted
    /// until a reconcile round adopts the namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<String>,
    /// Manifest role/life captured at load (v2/shadow gating). Optional and
    /// backward compatible with older v1 JSON state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_life: Option<String>,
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
    /// CP-04 key-change window: when `log_use_changes` is set (snapshot_mode
    /// auto), trim by key changes instead of entry count.
    #[serde(skip)]
    pub log_max_changes: u64,
    #[serde(skip)]
    pub log_use_changes: bool,
    #[serde(skip)]
    pub log_key_changes: u64,
    /// CP-12: recently purged keys (key -> purge wall time) for the 20 s
    /// needs-claim window on late publishes (derived, not persisted).
    #[serde(skip)]
    pub cleared: HashMap<String, u64>,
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
            claim_table: ClaimTable::new(),
            log: VecDeque::new(),
            log_floor: 0,
            truncated: None,
            manifest_role: None,
            manifest_life: None,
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
            log_max_changes: 0,
            log_use_changes: false,
            log_key_changes: 0,
            cleared: HashMap::new(),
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
        self.trim_log();
    }

    pub fn set_log_limits(&mut self, cap: usize, max_changes: u64, use_changes: bool) {
        self.log_capacity = cap.max(1);
        self.log_max_changes = max_changes;
        self.log_use_changes = use_changes;
        self.log_key_changes = self
            .log
            .iter()
            .map(|d| (d.adds.len() + d.removes.len()) as u64)
            .sum();
        self.trim_log();
    }

    fn trim_log(&mut self) {
        while self.log.len() > 1 {
            let over_entries = self.log.len() > self.log_capacity;
            let over_changes = self.log_use_changes
                && self.log_max_changes > 0
                && self.log_key_changes > self.log_max_changes;
            if !over_entries && !over_changes {
                break;
            }
            if let Some(old) = self.log.pop_front() {
                self.log_floor = self.log_floor.max(old.seq);
                let n = (old.adds.len() + old.removes.len()) as u64;
                self.log_key_changes = self.log_key_changes.saturating_sub(n);
            }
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
        self.log_key_changes = self
            .log_key_changes
            .saturating_add(added.saturating_add(removes.len() as u64));
        self.log.push_back(Delta {
            seq,
            adds,
            removes,
            tentative: Vec::new(),
            timeline: 0,
        });
        self.trim_log();
        self.last_snapshot_adds = self.last_snapshot_adds.saturating_add(added);
    }

    /// Clear the change log and mark `seq` as the new floor (seq rotation /
    /// retire / truncated recovery).
    pub fn reset_log(&mut self, seq: u64) {
        self.log.clear();
        self.log_floor = seq;
        self.log_key_changes = 0;
        self.last_snapshot_adds = 0;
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
        self.gc_record_delete_failure_kind(key, now_ms, true)
    }

    pub fn gc_record_delete_failure_kind(&mut self, key: &str, now_ms: u64, denied: bool) -> bool {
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
        // CP-12: never permanently isolate; Denied backs off 5->300 s,
        // Unknown 1->30 s, and retries continue indefinitely.
        let delay = if denied {
            crate::delete::denied_backoff_ms(failures)
        } else {
            crate::delete::unknown_backoff_ms(failures)
        };
        let new_at = now_ms.saturating_add(delay);
        let first_at_ms = prev
            .map(|r| r.first_at_ms)
            .filter(|t| *t > 0)
            .unwrap_or(now_ms.max(1));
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
                first_at_ms,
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
        if prev.next_at_ms != old_at {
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
        self.apply_tombstone_reason(key, now_ms, "admin")
    }

    pub fn apply_tombstone_reason(&mut self, key: &str, now_ms: u64, reason: &str) -> Option<u32> {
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
            obj.deleting = false;
            obj.tomb_reason = reason.to_string();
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
        self.tombstone_reason(key, now_ms, "admin")
    }

    pub fn tombstone_reason(&mut self, key: &str, now_ms: u64, reason: &str) -> bool {
        if self.apply_tombstone_reason(key, now_ms, reason).is_some() {
            self.append_delta(vec![], vec![key.to_string()]);
            true
        } else {
            false
        }
    }

    /// CP-12/SE-02: revive a Tomb(LRU/TTL) reclaimable by a claim without
    /// changing object identity semantics (gen stays, t_store/t_access reset).
    pub fn revive_tomb(&mut self, key: &str, now_ms: u64) -> bool {
        let Some(obj) = self.objs.get(key) else {
            return false;
        };
        if !matches!(obj.state, ObjState::Tomb { .. }) || obj.deleting {
            return false;
        }
        let (len, dur, old_at, parent, class) = match &obj.state {
            ObjState::Tomb { at_ms } => (
                obj.len,
                obj.durability,
                *at_ms,
                obj.parent.clone(),
                obj.class,
            ),
            _ => return false,
        };
        self.gc_clear_retry(key);
        self.due_remove_for(key, old_at, dur);
        self.tomb_count = self.tomb_count.saturating_sub(1);
        self.tomb_bytes = self.tomb_bytes.saturating_sub(len as u64);
        let seg = self
            .objs
            .get(key)
            .map(|o| o.seg.clone())
            .unwrap_or_default();
        if let Some(o) = self.objs.get_mut(key) {
            o.state = ObjState::Present;
            o.t_store = now_ms;
            o.t_access = now_ms;
            o.tomb_reason.clear();
        }
        self.present_count += 1;
        self.present_bytes = self.present_bytes.saturating_add(len as u64);
        self.present_keys.insert(key.to_string());
        if dur == Durability::Temp {
            self.temp_index_add(key, now_ms);
        }
        self.seg_ref_inc(&seg);
        let _ = parent;
        if self.child_count.get(key).copied().unwrap_or(0) == 0 {
            self.leaf_index
                .insert((class.order(), now_ms, key.to_string()));
        }
        let meta = self.objs.get(key).map(|o| Self::add_obj_meta(o, key));
        self.touch(now_ms);
        if let Some(m) = meta {
            self.append_delta(vec![m], vec![]);
        }
        true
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
        self.purge_at(key, real_now_ms())
    }

    pub fn purge_at(&mut self, key: &str, now_ms: u64) -> bool {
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
        self.cleared.insert(key.to_string(), now_ms);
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
                gen: 1,
                deleting: false,
                tomb_reason: "orphan".into(),
            },
        );
        self.tomb_count += 1;
        self.due_insert_for(key, now_ms, Durability::Durable);
        self.touch(now_ms);
        self.append_delta(vec![], vec![key.to_string()]);
        true
    }

    pub fn insert_present(&mut self, key: &str, meta: &ObjMeta, now_ms: u64, t_store: u64) -> bool {
        self.insert_present_impl(key, meta, now_ms, t_store, true, false)
    }

    /// Publish entry point: the caller may overwrite a Deleting tombstone only
    /// during the post-takeover quarantine window (AV-04 exception).
    pub fn insert_present_publish(
        &mut self,
        key: &str,
        meta: &ObjMeta,
        now_ms: u64,
        t_store: u64,
        quarantine: bool,
    ) -> bool {
        self.insert_present_impl(key, meta, now_ms, t_store, true, quarantine)
    }

    /// Publish insert that defers delta emission so one publish batch emits a
    /// single seq/delta (CP-04/SE-02).
    pub fn publish_insert_no_delta(
        &mut self,
        key: &str,
        meta: &ObjMeta,
        now_ms: u64,
        t_store: u64,
        quarantine: bool,
    ) -> bool {
        self.insert_present_impl(key, meta, now_ms, t_store, false, quarantine)
    }

    /// Replay a WAL add without emitting a delta or advancing `seq`.
    pub fn replay_add_present(&mut self, meta: &ObjMeta, now_ms: u64) -> bool {
        self.insert_present_impl(&meta.key, meta, now_ms, now_ms, false, true)
    }

    /// Replay a WAL remove without emitting a delta or advancing `seq`.
    pub fn replay_remove(&mut self, key: &str, now_ms: u64) -> bool {
        self.apply_tombstone(key, now_ms).is_some()
    }

    /// Retain a replayed WAL delta in the in-memory log (used for client delta
    /// resync) without changing `seq`; the caller sets `seq` from the delta.
    pub fn replay_log_delta(&mut self, delta: Delta) {
        let added = delta.adds.len() as u64;
        self.log_key_changes = self
            .log_key_changes
            .saturating_add(added.saturating_add(delta.removes.len() as u64));
        self.log.push_back(delta);
        self.trim_log();
        self.last_snapshot_adds = self.last_snapshot_adds.saturating_add(added);
    }

    fn insert_present_impl(
        &mut self,
        key: &str,
        meta: &ObjMeta,
        now_ms: u64,
        t_store: u64,
        emit_delta: bool,
        quarantine: bool,
    ) -> bool {
        self.gc_clear_retry(key);
        let existing = self.objs.get(key).cloned();
        // CP-12: a DELETE for this key is in flight. Publishing now could make
        // a Present directory entry whose object is about to be deleted; reject
        // unless the takeover quarantine explicitly allows an overwrite (which
        // marks the entry for later HEAD verification in full CP-12).
        if let Some(old) = &existing {
            if old.deleting && !quarantine {
                return false;
            }
        }
        let class = Class::parse(&meta.class);
        let parent = if meta.parent.is_empty() {
            "-".to_string()
        } else {
            meta.parent.clone()
        };
        let durability = Durability::parse(&meta.durability);
        let gen = match &existing {
            Some(old) if matches!(old.state, ObjState::Present) => old.gen,
            Some(old) => old.gen.wrapping_add(1).max(1),
            None => 1,
        };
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
            gen,
            deleting: false,
            tomb_reason: String::new(),
        };
        match existing {
            Some(old) => {
                if matches!(old.state, ObjState::Present) {
                    if old.xxh3 == new_obj.xxh3
                        && old.len == new_obj.len
                        && old.class == new_obj.class
                        && old.parent == new_obj.parent
                    {
                        // Same object re-published: update durability and
                        // segment placement metadata without emitting a delta,
                        // keeping segment reference counts consistent.
                        // SE-02: durable->temp is ignored (would make another
                        // producer's durable row TTL-expire and delete from
                        // the wrong bucket). temp->durable updates in place.
                        if old.durability == Durability::Durable
                            && new_obj.durability == Durability::Temp
                        {
                            return false;
                        }
                        if old.durability != new_obj.durability {
                            if old.durability == Durability::Temp {
                                self.temp_index_remove(key, old.t_store);
                            }
                            if new_obj.durability == Durability::Temp {
                                self.temp_index_add(key, new_obj.t_store);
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
                    let mut new_obj = new_obj;
                    new_obj.gen = old.gen.wrapping_add(1).max(1);
                    if old.parent != new_obj.parent {
                        // Remove the old object before adjusting child counts so
                        // a self-parent transition cannot insert a stale leaf
                        // entry for the metadata being replaced.
                        self.objs.remove(key);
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
                    let mut new_obj = new_obj;
                    new_obj.gen = old.gen.wrapping_add(1).max(1);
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
    #[serde(default)]
    pub boot_id: String,
    #[serde(default)]
    pub caps: Vec<String>,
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
    #[serde(default)]
    pub none_hash_fp: String,
    #[serde(default)]
    pub nh_mismatch: bool,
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
            boot_id: String::new(),
            caps: Vec::new(),
            ns: ns.to_string(),
            epoch: None,
            last_heartbeat_ms: 0,
            read_demand: 0.0,
            read_demand_ema: 0.0,
            write_demand: 0.0,
            read_weight: 1.0,
            write_weight: 1.0,
            applied_seq: 0,
            none_hash_fp: String::new(),
            nh_mismatch: false,
            read_enabled: true,
            write_enabled: true,
            read_grant: 0.0,
            write_grant: 0.0,
            grant_exp_ms: 0,
        }
    }
}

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
    pub snapshot_build_seconds: Histogram,
    pub reconcile_seconds: Histogram,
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
    pub gc_deletes_counts: Mutex<BTreeMap<String, u64>>,
    pub gc_parked_keys: AtomicU64,
    pub delete_audit_mismatch_total: AtomicU64,
    pub snapshot_requests_counts: Mutex<BTreeMap<(String, String), u64>>,
    pub wal_flush_seconds: Histogram,
    pub config_clamped_total: AtomicU64,
    pub meter_failures_total: AtomicU64,
    pub secret_generation: Mutex<BTreeMap<String, u32>>,
    pub tls_handshake_failures_total: AtomicU64,
    pub tls_cert_not_after_seconds: AtomicU64,
    pub takeover_reload_failures_total: AtomicU64,
    pub restore_seconds: Mutex<f64>,
    pub gc_delete_seconds: Histogram,
    pub config_unknown_total: AtomicU64,
    pub delete_key_rejected_total: AtomicU64,
    pub publish_rejected_segment_v1_total: AtomicU64,
    pub publish_rejected_counts: Mutex<BTreeMap<String, u64>>,
    pub strict_would_reject_counts: Mutex<BTreeMap<String, u64>>,
    pub http: HttpStats,
    pub persist_counts: Mutex<BTreeMap<(String, String), u64>>,
    pub register_rejected_counts: Mutex<BTreeMap<String, u64>>,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            objects: AtomicU64::new(0),
            usage_ratio: Mutex::new(0.0),
            tombstones: AtomicU64::new(0),
            delete_objects_total: AtomicU64::new(0),
            orphans: AtomicU64::new(0),
            grace_violation_total: AtomicU64::new(0),
            write_bytes_total: AtomicU64::new(0),
            dwpd_24h: Mutex::new(0.0),
            jain_fairness: Mutex::new(0.0),
            claim_conflicts_total: AtomicU64::new(0),
            instances_active: AtomicU64::new(0),
            snapshot_build_seconds: Histogram::new(),
            reconcile_seconds: Histogram::new(),
            verify_confirmed_total: AtomicU64::new(0),
            verify_rejected_total: AtomicU64::new(0),
            verify_errors_total: AtomicU64::new(0),
            verify_queue_dropped_total: AtomicU64::new(0),
            persisted_load_errors_total: AtomicU64::new(0),
            wal_bytes_written_total: AtomicU64::new(0),
            state_bytes_written_total: AtomicU64::new(0),
            snapshot_bytes_written_total: AtomicU64::new(0),
            namespaces_reclaimed_total: AtomicU64::new(0),
            namespaces: AtomicU64::new(0),
            foreign_partitions_detected: AtomicU64::new(0),
            usage_drop_stall_total: AtomicU64::new(0),
            gc_due_backlog: AtomicU64::new(0),
            gc_delete_batches_total: AtomicU64::new(0),
            gc_delete_batch_errors_total: AtomicU64::new(0),
            gc_delete_key_errors_total: AtomicU64::new(0),
            gc_delete_errors_total: AtomicU64::new(0),
            gc_purged_total: AtomicU64::new(0),
            gc_poisoned_total: AtomicU64::new(0),
            gc_deletes_counts: Mutex::new(BTreeMap::new()),
            gc_parked_keys: AtomicU64::new(0),
            delete_audit_mismatch_total: AtomicU64::new(0),
            snapshot_requests_counts: Mutex::new(BTreeMap::new()),
            wal_flush_seconds: Histogram::new(),
            config_clamped_total: AtomicU64::new(0),
            meter_failures_total: AtomicU64::new(0),
            secret_generation: Mutex::new(BTreeMap::new()),
            tls_handshake_failures_total: AtomicU64::new(0),
            tls_cert_not_after_seconds: AtomicU64::new(0),
            takeover_reload_failures_total: AtomicU64::new(0),
            restore_seconds: Mutex::new(0.0),
            gc_delete_seconds: Histogram::new(),
            config_unknown_total: AtomicU64::new(0),
            delete_key_rejected_total: AtomicU64::new(0),
            publish_rejected_segment_v1_total: AtomicU64::new(0),
            publish_rejected_counts: Mutex::new(BTreeMap::new()),
            strict_would_reject_counts: Mutex::new(BTreeMap::new()),
            http: HttpStats::new(),
            persist_counts: Mutex::new(BTreeMap::new()),
            register_rejected_counts: Mutex::new(BTreeMap::new()),
        }
    }
}

impl Metrics {
    pub fn publish_rejected(&self, reason: &str) {
        if reason == "segment_v1" {
            self.publish_rejected_segment_v1_total
                .fetch_add(1, Ordering::Relaxed);
            return;
        }
        *self
            .publish_rejected_counts
            .lock()
            .unwrap()
            .entry(reason.to_string())
            .or_insert(0) += 1;
    }

    pub fn strict_would_reject(&self, route: &str) {
        *self
            .strict_would_reject_counts
            .lock()
            .unwrap()
            .entry(route.to_string())
            .or_insert(0) += 1;
    }

    pub fn gc_delete_result(&self, result: &str) {
        *self
            .gc_deletes_counts
            .lock()
            .unwrap()
            .entry(result.to_string())
            .or_insert(0) += 1;
    }

    pub fn snapshot_request(&self, ns: &str, outcome: &str) {
        *self
            .snapshot_requests_counts
            .lock()
            .unwrap()
            .entry((ns.to_string(), outcome.to_string()))
            .or_insert(0) += 1;
    }

    pub fn register_rejected(&self, reason: &str) {
        *self
            .register_rejected_counts
            .lock()
            .unwrap()
            .entry(reason.to_string())
            .or_insert(0) += 1;
    }

    pub fn persist_inc(&self, kind: &str, result: &str) {
        *self
            .persist_counts
            .lock()
            .unwrap()
            .entry((kind.to_string(), result.to_string()))
            .or_insert(0) += 1;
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
        out.push_str(
            "# TYPE kvs3_kvcat_gc_deletes_total counter
",
        );
        for (result, count) in self.gc_deletes_counts.lock().unwrap().iter() {
            out.push_str(&format!(
                "kvs3_kvcat_gc_deletes_total{{result=\"{result}\"}} {count}\n"
            ));
        }
        add(
            &mut out,
            "gc_parked_keys",
            "gauge",
            self.gc_parked_keys.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "delete_audit_mismatch_total",
            "counter",
            self.delete_audit_mismatch_total.load(Ordering::Relaxed) as f64,
        );
        out.push_str("# TYPE kvs3_kvcat_snapshot_requests_total counter\n");
        for ((ns, outcome), count) in self.snapshot_requests_counts.lock().unwrap().iter() {
            out.push_str(&format!(
                "kvs3_kvcat_snapshot_requests_total{{ns=\"{ns}\",outcome=\"{outcome}\"}} {count}\n"
            ));
        }
        self.wal_flush_seconds
            .render(&mut out, "kvs3_kvcat_wal_flush_seconds", "");
        add(
            &mut out,
            "config_clamped_total",
            "counter",
            self.config_clamped_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "log_dropped_total",
            "counter",
            kvs3_common::obs::log_dropped_total() as f64,
        );
        add(
            &mut out,
            "config_unknown_total",
            "counter",
            self.config_unknown_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "delete_key_rejected_total",
            "counter",
            self.delete_key_rejected_total.load(Ordering::Relaxed) as f64,
        );
        out.push_str("# TYPE kvs3_kvcat_publish_rejected_total counter\n");
        out.push_str(&format!(
            "kvs3_kvcat_publish_rejected_total{{reason=\"segment_v1\"}} {}\n",
            self.publish_rejected_segment_v1_total
                .load(Ordering::Relaxed)
        ));
        for (reason, count) in self.publish_rejected_counts.lock().unwrap().iter() {
            out.push_str(&format!(
                "kvs3_kvcat_publish_rejected_total{{reason=\"{reason}\"}} {count}\n"
            ));
        }
        out.push_str("# TYPE kvs3_kvcat_strict_would_reject_total counter\n");
        for (route, count) in self.strict_would_reject_counts.lock().unwrap().iter() {
            out.push_str(&format!(
                "kvs3_kvcat_strict_would_reject_total{{route=\"{route}\"}} {count}\n"
            ));
        }
        add(
            &mut out,
            "meter_failures_total",
            "counter",
            self.meter_failures_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "tls_handshake_failures_total",
            "counter",
            self.tls_handshake_failures_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "tls_cert_not_after_seconds",
            "gauge",
            self.tls_cert_not_after_seconds.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "takeover_reload_failures_total",
            "counter",
            self.takeover_reload_failures_total.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "restore_seconds",
            "gauge",
            *self.restore_seconds.lock().unwrap(),
        );
        out.push_str("# TYPE kvs3_kvcat_secret_generation gauge\n");
        {
            let g = self.secret_generation.lock().unwrap();
            for (file, gen) in g.iter() {
                out.push_str(&format!(
                    "kvs3_kvcat_secret_generation{{file=\"{file}\"}} {gen}\n"
                ));
            }
        }
        out.push_str("# TYPE kvs3_kvcat_register_rejected_total counter\n");
        {
            let p = self.register_rejected_counts.lock().unwrap();
            for (reason, count) in p.iter() {
                out.push_str(&format!(
                    "kvs3_kvcat_register_rejected_total{{reason=\"{reason}\"}} {count}\n"
                ));
            }
        }
        out.push_str("# TYPE kvs3_kvcat_persist_total counter\n");
        {
            let p = self.persist_counts.lock().unwrap();
            for ((kind, result), count) in p.iter() {
                out.push_str(&format!(
                    "kvs3_kvcat_persist_total{{kind=\"{kind}\",result=\"{result}\"}} {count}\n"
                ));
            }
        }
        self.snapshot_build_seconds
            .render(&mut out, "kvs3_kvcat_snapshot_build_seconds", "");
        self.reconcile_seconds
            .render(&mut out, "kvs3_kvcat_reconcile_seconds", "");
        self.gc_delete_seconds
            .render(&mut out, "kvs3_kvcat_gc_delete_seconds", "");
        self.http.render(&mut out);
        out.push_str("# TYPE kvs3_kvcat_build_info gauge\n");
        out.push_str(&format!(
            "kvs3_kvcat_build_info{{build_id=\"{}\",version=\"{}\"}} 1\n",
            option_env!("KVS3_BUILD_ID").unwrap_or(""),
            env!("CARGO_PKG_VERSION")
        ));
        let rss_bytes = std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find(|l| l.starts_with("VmRSS:"))
                    .and_then(|line| line.split_whitespace().nth(1))
                    .and_then(|v| v.parse::<u64>().ok())
                    .map(|kb| kb * 1024)
            })
            .unwrap_or(0);
        out.push_str("# TYPE kvs3_kvcat_process_resident_bytes gauge\n");
        out.push_str(&format!("kvs3_kvcat_process_resident_bytes {rss_bytes}\n"));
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
    /// Object incarnation generation captured at enqueue (CS-03 §3).
    pub gen: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct TrashEntry {
    pub purge_at_ms: u64,
    pub phys_bytes: f64,
}

/// Per-namespace metrics updated atomically on change so /metrics never takes
/// the directory lock (CP-03).
pub struct NsStats {
    pub ns_objects: AtomicU64,
    pub state_bytes: AtomicU64,
    pub ns_load_state: AtomicU64,
    pub snapshot_lag_seq: AtomicU64,
    pub wal_unflushed_records: AtomicU64,
    pub persist_lag_ms: AtomicU64,
}

impl Default for NsStats {
    fn default() -> Self {
        Self {
            ns_objects: AtomicU64::new(0),
            state_bytes: AtomicU64::new(0),
            ns_load_state: AtomicU64::new(1),
            snapshot_lag_seq: AtomicU64::new(0),
            wal_unflushed_records: AtomicU64::new(0),
            persist_lag_ms: AtomicU64::new(0),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PersistTrack {
    /// Oldest unpersisted mutation time (0 = clean).
    pub oldest_dirty_ms: u64,
    /// Duration of the last full state persist for this namespace.
    pub full_elapsed_ms: u64,
}

/// Per-namespace lightweight metadata (DP-07 / CP-07). Heartbeats update these
/// atomics without taking the namespace directory lock.
pub struct NsMeta {
    pub row_bytes: AtomicU64,
    pub last_active_ms: AtomicU64,
    pub read_enabled: std::sync::atomic::AtomicBool,
    pub write_enabled: std::sync::atomic::AtomicBool,
    pub wake: tokio::sync::watch::Sender<WakeVer>,
}

impl NsMeta {
    pub fn new(now_ms: u64) -> Self {
        let (wake, _) = tokio::sync::watch::channel(WakeVer::default());
        Self {
            row_bytes: AtomicU64::new(0),
            last_active_ms: AtomicU64::new(now_ms),
            read_enabled: std::sync::atomic::AtomicBool::new(true),
            write_enabled: std::sync::atomic::AtomicBool::new(true),
            wake,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WakeVer {
    pub seq: u64,
    pub gone: u64,
    pub timeline: u64,
}

impl WakeVer {
    pub fn merge(&mut self, seq: u64, gone: u64, timeline: u64) {
        self.seq = self.seq.max(seq);
        self.gone = self.gone.max(gone);
        self.timeline = self.timeline.max(timeline);
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub struct HeartbeatExt {
    pub boot_id: String,
    pub caps: Vec<String>,
    pub hb_seq: u64,
    pub timeline: u64,
    #[serde(rename = "read_used_bytes_per_s")]
    pub read_used: f64,
    #[serde(rename = "read_backlog_bytes")]
    pub read_backlog: u64,
    #[serde(rename = "put_backlog_bytes")]
    pub put_backlog: u64,
    pub tentative_waiters: u32,
    #[serde(rename = "get_permits_held")]
    pub get_held: Option<u32>,
    #[serde(rename = "get_permits_cap")]
    pub get_cap: Option<u32>,
    #[serde(rename = "put_permits_held")]
    pub put_held: Option<u32>,
    #[serde(rename = "put_permits_cap")]
    pub put_cap: Option<u32>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct HeartbeatReply {
    #[serde(flatten)]
    pub base: HeartbeatResponse,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_offer_bytes_per_s: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_readers: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub get_permits: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub put_permits: Option<u32>,
    pub timeline: u64,
    pub fork_seq: u64,
    pub durable_seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leader: Option<String>,
    pub seg2_rows: u64,
    pub seg2_ok: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(default)]
pub struct DeltaWire {
    pub timeline: u64,
    pub seq: u64,
    pub adds: Vec<ObjMeta>,
    pub removes: Vec<String>,
    pub tentative: Vec<TentativeSeg>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PublishReply {
    pub published: u64,
    pub skipped: u64,
    pub seq: u64,
    pub timeline: u64,
}

pub const WRITE_GATE_WATERMARK: u32 = 1;
pub const WRITE_GATE_METER_USAGE: u32 = 2;
pub const WRITE_GATE_METER_WRITE: u32 = 4;
pub const WRITE_GATE_LEASE: u32 = 8;
pub const WRITE_GATE_OBJECTS: u32 = 16;

#[derive(Debug, Default)]
pub struct RuntimeSecrets {
    pub auth: Option<SecretFile>,
    pub admin: Option<SecretFile>,
    pub fleet: Option<SecretFile>,
}

pub struct KvcatState {
    pub cfg: Config,
    pub secrets: Mutex<RuntimeSecrets>,
    pub namespaces: TimedRwLock<HashMap<String, NsState>>,
    pub instances: TimedRwLock<HashMap<String, Instance>>,
    pub frontier: Mutex<FrontierCounts>,
    pub boot: Boot,
    pub ns_stats: Mutex<HashMap<String, Arc<NsStats>>>,
    pub persist_track: Mutex<HashMap<String, PersistTrack>>,
    pub ttl_warn_last: Mutex<HashMap<String, u64>>,
    pub loops: LoopBeats,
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
    /// CP-05 bf16 snapshots built off the request path and cached like fuse16.
    pub bf16_caches: Mutex<HashMap<String, Bf16SnapshotCache>>,
    /// v2 shard content hashes from the last successful checkpoint rewrite
    /// (per ns, 256 entries) to skip unchanged shards on idle cycles.
    pub v2_shard_hashes: Mutex<HashMap<String, Vec<u64>>>,
    /// CP-10 group-commit journal: unflushed WAL records per namespace,
    /// populated by state mutations under v2/shadow and flushed within 1 s.
    pub v2_journal: Mutex<HashMap<String, crate::persist2::runtime::Journal>>,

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
    /// Namespaces whose full v1 state write was refused as oversize; the WAL
    /// must keep growing for them until a full write succeeds.
    pub state_oversize: Mutex<HashSet<String>>,
    /// Per-namespace deadline until which /snapshot may serve a cached
    /// snapshot at seq >= log_floor after a restart (CP-02 design 6).
    pub relaxed_snapshot_until: Mutex<HashMap<String, u64>>,
    /// Highest seq durably covered by the WAL on disk for the current state
    /// base (base_seq of state-latest).
    pub persisted_wal_seq: Mutex<HashMap<String, u64>>,
    pub arbiter: Mutex<Arbiter>,
    pub ns_meta: std::sync::RwLock<HashMap<String, Arc<NsMeta>>>,
    pub poll_slots: Mutex<HashSet<String>>,
    pub poll_total: std::sync::atomic::AtomicU32,
    pub writer_epoch: AtomicU64,
    pub timeline: AtomicU64,
    pub write_gate: std::sync::atomic::AtomicU32,
    pub meter_usage_since: Mutex<Option<u64>>,
    pub meter_write_since: Mutex<Option<u64>>,
    pub meter_last: Mutex<(u32, u32)>,
    pub fencing_mode: AtomicU64,
    pub lease_state: Arc<LeaseState>,
    pub state_etags: Mutex<HashMap<String, String>>,
    pub quarantine_until_ms: AtomicU64,
    pub timeline_history: Mutex<Vec<(u64, u64)>>,
    pub rules: Mutex<crate::rules::RuleSet>,
    pub rules_lock: tokio::sync::Mutex<()>,
    pub usage_tracker: Mutex<crate::dwpd::UsageTracker>,
    pub lanes: crate::overload::Lanes,
    pub overload_rejected: Mutex<HashMap<String, u64>>,
    pub reporters: Mutex<HashMap<String, crate::verify::Reporter>>,
}

pub fn real_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl KvcatState {
    pub fn new(cfg: Config, store: Option<Arc<dyn ObjectStore>>) -> Self {
        kvs3_common::obs::set_log_level(&cfg.parsed_features.log_level);
        let now = real_now_ms();
        let bucket = TokenBucket::new(cfg.w_avg(), cfg.write_burst_bytes as f64, now);
        let gen = format!(
            "{:016x}{:08x}",
            now ^ ((std::process::id() as u64) << 32) ^ (&cfg as *const _ as u64),
            (now as u32).rotate_left(7)
        );
        let unknown = cfg.unknown_feature_warnings() as u64;
        let loops = LoopBeats::new(
            now,
            cfg.verify_interval_ms,
            cfg.snapshot_build_interval_ms,
            cfg.persist_interval_secs(),
            3_600_000,
        );
        let metrics = Metrics::default();
        metrics
            .config_unknown_total
            .store(unknown, Ordering::Relaxed);
        let lease_state = Arc::new(LeaseState::new(
            LeaseMode::parse(&cfg.parsed_features.lease),
            0,
        ));
        if lease_state.mode() != LeaseMode::Enforce {
            lease_state.set_role(Role::Active);
        }
        let store = store.map(|raw| {
            if lease_state.mode() != LeaseMode::Off {
                Arc::new(LeasedStore::new(raw, lease_state.clone())) as Arc<dyn ObjectStore>
            } else {
                raw
            }
        });
        let mut runtime_secrets = RuntimeSecrets::default();
        if let Some(path) = cfg.auth_token_file.clone() {
            let mut sf = SecretFile::new(&path);
            let _ = sf.reload_if_changed();
            runtime_secrets.auth = Some(sf);
        }
        if let Some(path) = cfg.admin_token_file.clone() {
            let mut sf = SecretFile::new(&path);
            let _ = sf.reload_if_changed();
            runtime_secrets.admin = Some(sf);
        }
        if !cfg.parsed_features.fleet_key_file.is_empty() {
            let mut sf = SecretFile::new_fleet(&cfg.parsed_features.fleet_key_file);
            let _ = sf.reload_if_changed();
            runtime_secrets.fleet = Some(sf);
        }
        for sf in [
            runtime_secrets.auth.as_ref(),
            runtime_secrets.admin.as_ref(),
            runtime_secrets.fleet.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if sf.generation != 0 {
                metrics
                    .secret_generation
                    .lock()
                    .unwrap()
                    .insert(sf.path.clone(), sf.generation);
            }
        }
        let clamped = cfg
            .feature_warnings
            .iter()
            .filter(|w| !w.starts_with("config_unknown_feature"))
            .count() as u64;
        metrics
            .config_clamped_total
            .fetch_add(clamped, Ordering::Relaxed);
        let usage_tracker = crate::dwpd::UsageTracker::new(&cfg.usage_volumes());
        let arb = Arbiter::new(ArbCfg {
            link: cfg.link_bytes_per_s as f64,
            write_rate: cfg.w_avg(),
            get_total: cfg.parsed_features.get_permits_total,
            put_total: cfg.parsed_features.put_permits_total,
        });
        Self {
            cfg,
            secrets: Mutex::new(runtime_secrets),
            namespaces: TimedRwLock::split("ns_read", "ns_write", HashMap::new()),
            instances: TimedRwLock::new_with(HashMap::new(), "instances"),
            frontier: Mutex::new(FrontierCounts::new()),
            boot: Boot::default_ready(),
            ns_stats: Mutex::new(HashMap::new()),
            persist_track: Mutex::new(HashMap::new()),
            ttl_warn_last: Mutex::new(HashMap::new()),
            loops,
            epoch: AtomicU64::new(0),
            epoch_generation: Mutex::new(gen),
            epoch_bump_lock: tokio::sync::Mutex::new(()),
            pending_verify: Mutex::new(HashMap::new()),
            metrics,
            store,
            dwpd_tracker: Mutex::new(DwpdTracker::new()),
            write_bucket: Mutex::new(bucket),
            mock_usage_override: Mutex::new(None),
            mock_write_override: Mutex::new(None),
            failed_namespaces: Mutex::new(HashMap::new()),
            snapshot_caches: Mutex::new(HashMap::new()),
            bf16_caches: Mutex::new(HashMap::new()),
            v2_shard_hashes: Mutex::new(HashMap::new()),
            v2_journal: Mutex::new(HashMap::new()),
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
            state_oversize: Mutex::new(HashSet::new()),
            relaxed_snapshot_until: Mutex::new(HashMap::new()),
            persisted_wal_seq: Mutex::new(HashMap::new()),
            arbiter: Mutex::new(arb),
            ns_meta: std::sync::RwLock::new(HashMap::new()),
            poll_slots: Mutex::new(HashSet::new()),
            poll_total: std::sync::atomic::AtomicU32::new(0),
            writer_epoch: AtomicU64::new(0),
            timeline: AtomicU64::new(0),
            write_gate: std::sync::atomic::AtomicU32::new(0),
            meter_usage_since: Mutex::new(None),
            meter_write_since: Mutex::new(None),
            meter_last: Mutex::new((0, 0)),
            fencing_mode: AtomicU64::new(0),
            lease_state,
            state_etags: Mutex::new(HashMap::new()),
            quarantine_until_ms: AtomicU64::new(0),
            timeline_history: Mutex::new(Vec::new()),
            rules: Mutex::new(crate::rules::RuleSet::default()),
            rules_lock: tokio::sync::Mutex::new(()),
            usage_tracker: Mutex::new(usage_tracker),
            lanes: crate::overload::Lanes::default(),
            overload_rejected: Mutex::new(HashMap::new()),
            reporters: Mutex::new(HashMap::new()),
        }
    }

    /// AV-12 hot reload: re-read every configured secret file, keeping the
    /// last-good value on invalid content/mode/owner and updating
    /// secret_generation{file} + secret_reloaded event on change.
    pub fn reload_secrets(&self) -> Result<bool, String> {
        let mut first_err: Option<String> = None;
        let mut any_changed = false;
        let mut sec = self.secrets.lock().unwrap();
        for idx in 0..3 {
            let slot = match idx {
                0 => &mut sec.auth,
                1 => &mut sec.admin,
                _ => &mut sec.fleet,
            };
            let Some(sf) = slot.as_mut() else {
                continue;
            };
            match sf.reload_if_changed() {
                Ok(true) => {
                    any_changed = true;
                    let path = sf.path.clone();
                    let gen = sf.generation;
                    self.metrics
                        .secret_generation
                        .lock()
                        .unwrap()
                        .insert(path.clone(), gen);
                    kvs3_common::obs::log_event(
                        "secret_reloaded",
                        "info",
                        &kvs3_common::obs::LogCtx::default(),
                        "secret file reloaded",
                        &[("file", &path), ("generation", &gen.to_string())],
                    );
                }
                Ok(false) => {}
                Err(e) => {
                    crate::logging::emit_auto(
                        "error",
                        format!("secret_reload_rejected file={} detail={e}", sf.path),
                    );
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        drop(sec);
        match first_err {
            Some(e) if !any_changed => Err(e),
            Some(_) => Ok(any_changed),
            None => Ok(any_changed),
        }
    }

    fn secret_values(slot: Option<&SecretFile>) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(sf) = slot {
            for v in [sf.current.as_ref(), sf.previous.as_ref()]
                .into_iter()
                .flatten()
            {
                if !out.contains(v) {
                    out.push(v.clone());
                }
            }
        }
        out
    }

    pub fn auth_tokens(&self) -> Vec<String> {
        let mut out = Vec::new();
        for v in [
            self.cfg.auth_token.as_ref(),
            self.cfg.auth_token_prev.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if !out.contains(v) {
                out.push(v.clone());
            }
        }
        let sec = self.secrets.lock().unwrap();
        for v in Self::secret_values(sec.auth.as_ref()) {
            if !out.contains(&v) {
                out.push(v);
            }
        }
        out
    }

    pub fn admin_tokens(&self) -> Vec<String> {
        let mut out = Vec::new();
        for v in [
            self.cfg.admin_token.as_ref(),
            self.cfg.admin_token_prev.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if !out.contains(v) {
                out.push(v.clone());
            }
        }
        let sec = self.secrets.lock().unwrap();
        for v in Self::secret_values(sec.admin.as_ref()) {
            if !out.contains(&v) {
                out.push(v);
            }
        }
        out
    }

    pub fn fleet_keys(&self) -> Vec<String> {
        let mut out = Vec::new();
        for v in [
            self.cfg.fleet_key.as_ref(),
            self.cfg.fleet_key_prev.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if !out.contains(v) {
                out.push(v.clone());
            }
        }
        let sec = self.secrets.lock().unwrap();
        for v in Self::secret_values(sec.fleet.as_ref()) {
            if !out.contains(&v) {
                out.push(v);
            }
        }
        out
    }

    /// Record a new writer timeline (AV-04/CP-06), keeping the last 16
    /// switches `(timeline, fork_seq)` sorted ascending.
    pub fn record_timeline(&self, timeline: u64, fork_seq: u64) {
        if timeline == 0 {
            return;
        }
        let mut h = self.timeline_history.lock().unwrap();
        if let Some(last) = h.last_mut() {
            if last.0 == timeline {
                last.1 = fork_seq;
                return;
            }
            if last.0 > timeline {
                h.retain(|x| x.0 != timeline);
            }
        }
        h.push((timeline, fork_seq));
        h.sort_by_key(|x| x.0);
        if h.len() > 16 {
            let drop_n = h.len() - 16;
            h.drain(0..drop_n);
        }
    }

    pub fn safe_seq_for(&self, client_tl: u64) -> u64 {
        let history = self.timeline_history.lock().unwrap().clone();
        if client_tl == 0 {
            return 0;
        }
        let s = crate::fence::safe_seq(&history, client_tl);
        if s == u64::MAX {
            let cur = self.timeline.load(Ordering::Relaxed);
            if client_tl == cur {
                u64::MAX
            } else {
                0
            }
        } else {
            s
        }
    }

    pub fn timeline_acceptable(&self, client_tl: u64) -> bool {
        if client_tl == 0 {
            return true;
        }
        let cur = self.timeline.load(Ordering::Relaxed);
        if client_tl == cur {
            return true;
        }
        if cur == 0 {
            return client_tl == 0;
        }
        let history = self.timeline_history.lock().unwrap();
        let Some(&(oldest, _)) = history.first() else {
            return false;
        };
        // Stale/unknown timelines are rejected once the history window does not
        // cover them.
        client_tl >= oldest
    }

    /// Seed timeline history from a persisted MANIFEST (boot/recovery).
    pub fn seed_timeline_history(&self, timeline: u64, history: &[(u64, u64)]) {
        if timeline > 0 {
            self.timeline.store(timeline, Ordering::Relaxed);
        }
        for (t, f) in history {
            self.record_timeline(*t, *f);
        }
        if timeline > 0 && !history.iter().any(|(t, _)| *t == timeline) {
            self.record_timeline(timeline, 0);
        }
    }

    pub fn mark_state_etag(&self, ns: &str, etag: &str) {
        if !etag.is_empty() {
            self.state_etags
                .lock()
                .unwrap()
                .insert(ns.to_string(), etag.to_string());
        }
    }

    pub fn state_etag(&self, ns: &str) -> Option<String> {
        self.state_etags.lock().unwrap().get(ns).cloned()
    }

    pub fn clear_state_etag(&self, ns: &str) {
        self.state_etags.lock().unwrap().remove(ns);
    }

    /// Start the post-takeover quarantine window (AV-04, 20 s).
    pub fn start_takeover_quarantine(&self, now_ms: u64) {
        self.quarantine_until_ms.store(
            now_ms.saturating_add(crate::fence::TAKEOVER_QUARANTINE_MS),
            Ordering::Release,
        );
    }

    pub fn in_takeover_quarantine(&self, now_ms: u64) -> bool {
        now_ms < self.quarantine_until_ms.load(Ordering::Acquire)
    }

    /// Whether data-bucket deletions are allowed at `now_ms` (AV-04).
    pub fn deletes_allowed(&self, now_ms: u64) -> bool {
        !self.in_takeover_quarantine(now_ms)
    }

    pub fn rules_snapshot(&self) -> crate::rules::RuleSet {
        self.rules.lock().unwrap().clone()
    }

    pub fn replace_rules(&self, set: crate::rules::RuleSet) {
        *self.rules.lock().unwrap() = set;
    }

    pub fn eval_rules(
        &self,
        instance: &str,
        bucket: &str,
        ns: &str,
        now_ms: u64,
    ) -> (bool, bool, Vec<String>) {
        self.rules
            .lock()
            .unwrap()
            .eval(instance, bucket, ns, now_ms)
    }

    /// Load the newest RULES object from the metadata bucket (AV-10).
    pub async fn load_rules(&self) -> Result<u64, String> {
        let Some(store) = &self.store else {
            return Ok(self.rules_snapshot().rev);
        };
        let _ = store;
        let store = self.store.clone().unwrap();
        match crate::rules::RuleSet::load(&store, &self.cfg.kvcat_meta_bucket, &self.cfg.s3_bucket)
            .await?
        {
            Some((set, _)) => {
                let rev = set.rev;
                if rev >= self.rules_snapshot().rev {
                    self.replace_rules(set);
                }
                Ok(rev)
            }
            None => Ok(self.rules_snapshot().rev),
        }
    }

    pub fn note_overload(&self, lane: &str) {
        *self
            .overload_rejected
            .lock()
            .unwrap()
            .entry(lane.to_string())
            .or_insert(0) += 1;
    }

    pub fn reporter_isolated(&self, instance: &str, now_ms: u64) -> bool {
        self.reporters
            .lock()
            .unwrap()
            .get(instance)
            .map(|r| r.isolated(now_ms))
            .unwrap_or(false)
    }

    /// Record a verification verdict for an instance; returns true if it was
    /// newly isolated (CS-03).
    pub fn note_reporter_verdict(&self, instance: &str, rejected: bool, now_ms: u64) -> bool {
        let mut map = self.reporters.lock().unwrap();
        map.entry(instance.to_string())
            .or_default()
            .on_verdict(rejected, now_ms)
    }

    pub fn bucket_for_ns(&self, ns: &str) -> String {
        let map = self.namespaces.read().unwrap();
        map.get(ns)
            .and_then(|s| s.descriptor.as_ref())
            .map(|d| d.bucket.clone())
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| self.cfg.s3_bucket.clone())
    }

    pub fn allowed_bucket(&self, bucket: &str) -> bool {
        self.cfg.buckets().iter().any(|b| b.name == bucket)
    }

    pub fn knows_ns(&self, ns: &str) -> bool {
        self.namespaces.read().unwrap().contains_key(ns)
    }

    pub fn configure_log(&self, st: &mut NsState) {
        let use_changes = self.cfg.parsed_features.snapshot_mode == "auto";
        let max_changes = self.cfg.parsed_features.delta_log_max_changes;
        let cap = if use_changes {
            max_changes.max(self.cfg.delta_log_capacity as u64) as usize
        } else {
            self.cfg.delta_log_capacity
        };
        st.set_log_limits(cap, max_changes, use_changes);
    }

    pub fn ensure_ns(&self, ns: &str) {
        let _ = self.try_ensure_ns(ns);
    }

    /// Create a namespace if absent, enforcing the 256-namespace cap.
    /// Returns false when the cap would be exceeded.
    pub fn try_ensure_ns(&self, ns: &str) -> bool {
        if self.namespaces.read().unwrap().contains_key(ns) {
            let _ = self.ns_stat(ns);
            return true;
        }
        let mut map = self.namespaces.write().unwrap();
        if map.contains_key(ns) {
            return true;
        }
        if map.len() >= MAX_NAMESPACES {
            return false;
        }
        let mut st = NsState::default();
        self.configure_log(&mut st);
        map.insert(ns.to_string(), st);
        self.metrics
            .namespaces
            .store(map.len() as u64, Ordering::Relaxed);
        drop(map);
        self.ensure_ns_meta(ns, real_now_ms());
        let _ = self.ns_stat(ns);
        true
    }

    pub fn ensure_ns_meta(&self, ns: &str, now_ms: u64) -> Arc<NsMeta> {
        if let Some(m) = self.ns_meta.read().unwrap().get(ns) {
            return m.clone();
        }
        let mut map = self.ns_meta.write().unwrap();
        map.entry(ns.to_string())
            .or_insert_with(|| Arc::new(NsMeta::new(now_ms)))
            .clone()
    }

    /// Create a namespace if absent, starting its seq at `now_ms * 1000`
    /// (API-created namespaces must not reuse ids used by a removed one).
    pub fn ensure_ns_rotated(&self, ns: &str, now_ms: u64) {
        let _ = self.try_ensure_ns_rotated(ns, now_ms);
    }

    /// Create an API namespace if absent, enforcing the 256 cap. Returns
    /// false when the cap would be exceeded.
    pub fn try_ensure_ns_rotated(&self, ns: &str, now_ms: u64) -> bool {
        if self.namespaces.read().unwrap().contains_key(ns) {
            let _ = self.ns_stat(ns);
            return true;
        }
        let mut map = self.namespaces.write().unwrap();
        if !map.contains_key(ns) {
            if map.len() >= MAX_NAMESPACES {
                return false;
            }
            let mut st = NsState::default();
            self.configure_log(&mut st);
            let seq = now_ms.saturating_mul(1000);
            st.seq = seq;
            st.log_floor = seq;
            st.last_active_ms = now_ms;
            map.insert(ns.to_string(), st);
        }
        self.metrics
            .namespaces
            .store(map.len() as u64, Ordering::Relaxed);
        drop(map);
        self.ensure_ns_meta(ns, now_ms);
        let _ = self.ns_stat(ns);
        true
    }

    pub fn ns_stat(&self, ns: &str) -> Arc<NsStats> {
        let mut map = self.ns_stats.lock().unwrap();
        map.entry(ns.to_string())
            .or_insert_with(|| Arc::new(NsStats::default()))
            .clone()
    }

    /// Record that `ns` has an unpersisted change at `now_ms`.
    pub fn mark_dirty(&self, ns: &str, now_ms: u64) {
        let mut map = self.persist_track.lock().unwrap();
        let e = map.entry(ns.to_string()).or_default();
        if e.oldest_dirty_ms == 0 {
            e.oldest_dirty_ms = now_ms.max(1);
        }
        drop(map);
        let stat = self.ns_stat(ns);
        let age = self
            .persist_track
            .lock()
            .unwrap()
            .get(ns)
            .map(|e| {
                if e.oldest_dirty_ms == 0 {
                    0
                } else {
                    now_ms.saturating_sub(e.oldest_dirty_ms)
                }
            })
            .unwrap_or(0);
        stat.persist_lag_ms.store(age, Ordering::Relaxed);
    }

    pub fn mark_persisted_clean(&self, ns: &str, persisted_seq: u64, current_seq: u64) {
        let mut map = self.persist_track.lock().unwrap();
        let e = map.entry(ns.to_string()).or_default();
        if current_seq <= persisted_seq {
            e.oldest_dirty_ms = 0;
            let stat = self.ns_stat(ns);
            stat.persist_lag_ms.store(0, Ordering::Relaxed);
        }
    }

    pub fn set_full_persist_elapsed(&self, ns: &str, elapsed_ms: u64) {
        let mut map = self.persist_track.lock().unwrap();
        map.entry(ns.to_string()).or_default().full_elapsed_ms = elapsed_ms;
    }

    pub fn persist_track_snapshot(&self, ns: &str) -> PersistTrack {
        self.persist_track
            .lock()
            .unwrap()
            .get(ns)
            .copied()
            .unwrap_or_default()
    }

    /// Update per-namespace atomic gauges after a change (called outside the
    /// directory lock or with it held; never takes namespaces).
    pub fn update_ns_stats(
        &self,
        ns: &str,
        objects: u64,
        seq: u64,
        snapshot_seq: u64,
        persisted_seq: u64,
    ) {
        let stat = self.ns_stat(ns);
        stat.ns_objects.store(objects, Ordering::Relaxed);
        stat.snapshot_lag_seq
            .store(seq.saturating_sub(snapshot_seq), Ordering::Relaxed);
        stat.wal_unflushed_records
            .store(seq.saturating_sub(persisted_seq), Ordering::Relaxed);
    }

    /// Full /metrics text including ns gauges, loop ages and lock histograms.
    /// Does not take the namespace directory lock (CP-03-T4).
    pub fn prometheus_metrics(&self) -> String {
        let mut out = self.metrics.prometheus();
        let now = real_now_ms();
        let entries: Vec<(String, Arc<NsStats>)> = {
            let map = self.ns_stats.lock().unwrap();
            let mut v: Vec<_> = map.iter().map(|(k, s)| (k.clone(), s.clone())).collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        let mut rest: Vec<(String, Arc<NsStats>)> = Vec::new();
        let mut shown: Vec<(String, Arc<NsStats>)> = Vec::new();
        for e in entries {
            if shown.len() < 64 {
                shown.push(e);
            } else {
                rest.push(e);
            }
        }
        if !rest.is_empty() {
            let other = Arc::new(NsStats::default());
            for (_, s) in &rest {
                other
                    .ns_objects
                    .fetch_add(s.ns_objects.load(Ordering::Relaxed), Ordering::Relaxed);
                other
                    .state_bytes
                    .fetch_add(s.state_bytes.load(Ordering::Relaxed), Ordering::Relaxed);
                other.snapshot_lag_seq.fetch_add(
                    s.snapshot_lag_seq.load(Ordering::Relaxed),
                    Ordering::Relaxed,
                );
                other.wal_unflushed_records.fetch_add(
                    s.wal_unflushed_records.load(Ordering::Relaxed),
                    Ordering::Relaxed,
                );
                other
                    .persist_lag_ms
                    .fetch_max(s.persist_lag_ms.load(Ordering::Relaxed), Ordering::Relaxed);
            }
            shown.push(("other".to_string(), other));
        }
        {
            out.push_str("# TYPE kvs3_kvcat_ns_objects gauge\n");
            for (ns, s) in &shown {
                out.push_str(&format!(
                    "kvs3_kvcat_ns_objects{{ns=\"{ns}\"}} {}\n",
                    s.ns_objects.load(Ordering::Relaxed)
                ));
            }
            out.push_str("# TYPE kvs3_kvcat_state_bytes gauge\n");
            for (ns, s) in &shown {
                out.push_str(&format!(
                    "kvs3_kvcat_state_bytes{{ns=\"{ns}\",kind=\"v1_state\"}} {}\n",
                    s.state_bytes.load(Ordering::Relaxed)
                ));
            }
            out.push_str("# TYPE kvs3_kvcat_ns_load_state gauge\n");
            for (ns, s) in &shown {
                out.push_str(&format!(
                    "kvs3_kvcat_ns_load_state{{ns=\"{ns}\"}} {}\n",
                    s.ns_load_state.load(Ordering::Relaxed)
                ));
            }
            out.push_str("# TYPE kvs3_kvcat_snapshot_lag_seq gauge\n");
            for (ns, s) in &shown {
                out.push_str(&format!(
                    "kvs3_kvcat_snapshot_lag_seq{{ns=\"{ns}\"}} {}\n",
                    s.snapshot_lag_seq.load(Ordering::Relaxed)
                ));
            }
            out.push_str("# TYPE kvs3_kvcat_wal_unflushed_records gauge\n");
            for (ns, s) in &shown {
                out.push_str(&format!(
                    "kvs3_kvcat_wal_unflushed_records{{ns=\"{ns}\"}} {}\n",
                    s.wal_unflushed_records.load(Ordering::Relaxed)
                ));
            }
            out.push_str("# TYPE kvs3_kvcat_persist_lag_ms gauge\n");
            for (ns, s) in &shown {
                let lag = s.persist_lag_ms.load(Ordering::Relaxed);
                out.push_str(&format!("kvs3_kvcat_persist_lag_ms{{ns=\"{ns}\"}} {lag}\n"));
            }
        }
        {
            let ov = self.overload_rejected.lock().unwrap();
            out.push_str("# TYPE kvs3_kvcat_overload_rejected_total counter\n");
            for (lane, v) in ov.iter() {
                out.push_str(&format!(
                    "kvs3_kvcat_overload_rejected_total{{lane=\"{lane}\"}} {v}\n"
                ));
            }
        }
        // Scalar state-level gauges with live sources (AV-03/AV-05/CP-12/DP-07).
        let add = |out: &mut String, name: &str, kind: &str, val: f64| {
            out.push_str(&format!("# TYPE kvs3_kvcat_{name} {kind}\n"));
            out.push_str(&format!("kvs3_kvcat_{name} {val}\n"));
        };
        add(
            &mut out,
            "writer_epoch",
            "gauge",
            self.writer_epoch.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "lease_state",
            "gauge",
            self.lease_state.role_code() as f64,
        );
        add(
            &mut out,
            "fencing_mode",
            "gauge",
            self.fencing_mode.load(Ordering::Relaxed) as f64,
        );
        add(
            &mut out,
            "write_gate",
            "gauge",
            self.write_gate_bits() as f64,
        );
        add(
            &mut out,
            "rules_rev",
            "gauge",
            self.rules_snapshot().rev as f64,
        );
        add(
            &mut out,
            "get_permits_total",
            "gauge",
            self.cfg.parsed_features.get_permits_total as f64,
        );
        add(
            &mut out,
            "put_permits_total",
            "gauge",
            self.cfg.parsed_features.put_permits_total as f64,
        );
        self.loops.render(&mut out, now);
        crate::metrics::render_lock_hists(&mut out);
        out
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
    /// In fuzzy/auto modes a cache is usable whenever the delta log still
    /// covers its seq0 (c.seq >= log_floor).
    pub fn snapshot_cache_hit(&self, ns: &str) -> Option<SnapshotCache> {
        let (seq, floor) = {
            let map = self.namespaces.read().unwrap();
            let st = map.get(ns)?;
            (st.seq, st.log_floor)
        };
        let caches = self.snapshot_caches.lock().unwrap();
        let c = caches.get(ns)?;
        if c.seq == seq {
            return Some(c.clone());
        }
        if self.fuzzy_snapshot_mode(ns) && c.seq >= floor && c.seq <= seq {
            Some(c.clone())
        } else {
            None
        }
    }

    /// Whether fuzzy snapshot semantics apply to `ns` (CP-04 mode).
    pub fn fuzzy_snapshot_mode(&self, ns: &str) -> bool {
        match self.cfg.parsed_features.snapshot_mode.as_str() {
            "fuzzy" => true,
            "auto" => {
                let now = real_now_ms();
                let map = self.instances.read().unwrap();
                let mut any = false;
                for i in map.values() {
                    if i.ns == ns && now.saturating_sub(i.last_heartbeat_ms) <= 5000 {
                        any = true;
                        if !i.caps.iter().any(|c| c == "snap_fuzzy") {
                            return false;
                        }
                    }
                }
                let _ = any;
                true
            }
            _ => false,
        }
    }

    pub fn allow_relaxed_snapshot(&self, ns: &str, until_ms: u64) {
        self.relaxed_snapshot_until
            .lock()
            .unwrap()
            .insert(ns.to_string(), until_ms);
    }

    /// Relaxed cache hit used by read requests for 10 s after a restart:
    /// a cached snapshot at seq >= log_floor can be followed by deltas.
    fn snapshot_cache_hit_relaxed(&self, ns: &str, now_ms: u64) -> Option<SnapshotCache> {
        let until = self
            .relaxed_snapshot_until
            .lock()
            .unwrap()
            .get(ns)
            .copied()
            .unwrap_or(0);
        if now_ms > until {
            return None;
        }
        let (seq, floor) = {
            let map = self.namespaces.read().unwrap();
            let st = map.get(ns)?;
            (st.seq, st.log_floor)
        };
        let caches = self.snapshot_caches.lock().unwrap();
        let c = caches.get(ns)?;
        if floor > 0
            && c.seq >= floor
            && c.seq <= seq
            && now_ms.saturating_sub(c.built_ms) <= 10_000
        {
            Some(c.clone())
        } else {
            None
        }
    }

    async fn gather_present_keys_fuzzy(&self, ns: &str) -> Result<(u64, Vec<Vec<u8>>), String> {
        const BATCH: usize = 4096;
        let mut keys: Vec<Vec<u8>> = Vec::new();
        let mut cursor: Option<String> = None;
        let seq0 = {
            let map = self.namespaces.read().unwrap();
            map.get(ns).ok_or_else(|| format!("unknown ns {ns}"))?.seq
        };
        loop {
            let (batch, next_cursor, more) = {
                let map = self.namespaces.read().unwrap();
                let Some(st) = map.get(ns) else {
                    return Err("changed".into());
                };
                let start = match &cursor {
                    Some(cur) => Bound::Excluded(cur.clone()),
                    None => Bound::Unbounded,
                };
                let mut batch: Vec<Vec<u8>> = Vec::with_capacity(BATCH);
                let mut last_ref: Option<&str> = None;
                let mut count = 0usize;
                for k in st.present_keys.range((start, Bound::Unbounded)) {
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
        Ok((seq0, keys))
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
        let fuzzy = self.fuzzy_snapshot_mode(ns);
        for _ in 0..4 {
            let (seq, keys) = if fuzzy {
                match self.gather_present_keys_fuzzy(ns).await {
                    Ok((s, k)) => (s, k),
                    Err(e) if e == "changed" => continue,
                    Err(e) => return Err(e),
                }
            } else {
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
                (seq, keys)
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
            if !fuzzy && current_seq != Some(seq) {
                continue;
            }
            let cache = SnapshotCache {
                seq,
                built_ms: now_ms,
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
        metrics
            .snapshot_build_seconds
            .observe(std::time::Duration::from_secs_f64(secs.max(0.0)));
    }

    pub async fn refresh_snapshot_cache(&self, ns: &str, now_ms: u64) -> Result<u64, String> {
        if let Some(c) = self.snapshot_cache_hit(ns) {
            return Ok(c.seq);
        }
        Ok(self.build_snapshot_cached(ns, now_ms).await?.seq)
    }

    fn bf16_cache_hit(&self, ns: &str) -> Option<Bf16SnapshotCache> {
        let (seq, floor) = {
            let map = self.namespaces.read().unwrap();
            let st = map.get(ns)?;
            (st.seq, st.log_floor)
        };
        let caches = self.bf16_caches.lock().unwrap();
        let c = caches.get(ns)?;
        if c.seq == seq {
            return Some(c.clone());
        }
        if self.fuzzy_snapshot_mode(ns) && c.seq >= floor && c.seq <= seq {
            Some(c.clone())
        } else {
            None
        }
    }

    /// CP-05: serve bf16 snapshots from the cached pipeline (single-flight,
    /// off the request path) instead of rebuilding on every HTTP request.
    pub async fn snapshot_binary_bf16(&self, ns: &str, now_ms: u64) -> Result<Bytes, String> {
        if !self.try_ensure_ns(ns) {
            return Err("namespace limit reached".into());
        }
        let build_lock = {
            let mut locks = self.snapshot_build_locks.lock().unwrap();
            locks
                .entry(ns.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _build_guard = build_lock.lock().await;
        if let Some(c) = self.bf16_cache_hit(ns) {
            return Ok(c.binary);
        }
        let fuzzy = self.fuzzy_snapshot_mode(ns);
        for _ in 0..4 {
            let (seq, keys) = if fuzzy {
                match self.gather_present_keys_fuzzy(ns).await {
                    Ok((s, k)) => (s, k),
                    Err(e) if e == "changed" => continue,
                    Err(e) => return Err(e),
                }
            } else {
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
                (seq, keys)
            };
            let ids: Vec<[u8; 36]> = keys
                .iter()
                .filter_map(|k| crate::bf16::key_to_id(std::str::from_utf8(k).ok()?))
                .collect();
            let filter = crate::bf16::Bf16::build(&ids)?;
            let bytes = Bytes::from(crate::bf16::encode_snapshot_bf16(
                ns,
                seq,
                ids.len() as u64,
                now_ms,
                self.timeline.load(Ordering::Relaxed),
                &filter,
            ));
            let current_seq = {
                let map = self.namespaces.read().unwrap();
                map.get(ns).map(|st| st.seq)
            };
            if !fuzzy && current_seq != Some(seq) {
                continue;
            }
            {
                let mut caches = self.bf16_caches.lock().unwrap();
                caches.insert(
                    ns.to_string(),
                    Bf16SnapshotCache {
                        seq,
                        built_ms: now_ms,
                        binary: bytes.clone(),
                    },
                );
            }
            return Ok(bytes);
        }
        Err(format!(
            "bf16 snapshot build for {ns} kept racing with writes"
        ))
    }

    pub async fn snapshot_binary(&self, ns: &str, now_ms: u64) -> Result<Bytes, String> {
        self.ensure_ns(ns);
        if let Some(c) = self
            .snapshot_cache_hit(ns)
            .or_else(|| self.snapshot_cache_hit_relaxed(ns, now_ms))
        {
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
            Some(kvs3_common::snapfmt::Filter::Fuse16(f)) => {
                let mut raw = Vec::with_capacity(f.fingerprints.len() * 2);
                for v in &f.fingerprints {
                    raw.extend_from_slice(&v.to_le_bytes());
                }
                Some(FilterSnapshot {
                    kind: "fuse16".to_string(),
                    seed: f.seed,
                    segment_length: f.segment_length,
                    fingerprints: base64::engine::general_purpose::STANDARD.encode(raw),
                })
            }
            Some(kvs3_common::snapfmt::Filter::Bf16(f)) => {
                let mut raw = Vec::with_capacity(f.fps.len() * 2);
                for v in &f.fps {
                    raw.extend_from_slice(&v.to_le_bytes());
                }
                Some(FilterSnapshot {
                    kind: "bf16".to_string(),
                    seed: f.seed,
                    segment_length: f.segment_length,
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
        let cache = if let Some(c) = self
            .snapshot_cache_hit(ns)
            .or_else(|| self.snapshot_cache_hit_relaxed(ns, now_ms))
        {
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
        self.bf16_caches.lock().unwrap().remove(ns);
        self.v2_shard_hashes.lock().unwrap().remove(ns);
        self.snapshot_build_locks.lock().unwrap().remove(ns);
        self.persisted_state_seq.lock().unwrap().remove(ns);
        self.persisted_state_dirty_gen.lock().unwrap().remove(ns);
        self.persisted_snapshot_seq.lock().unwrap().remove(ns);
        self.wal_present.lock().unwrap().remove(ns);
        self.persisted_wal_seq.lock().unwrap().remove(ns);
    }

    pub fn notify_wake(&self, ns: &str, seq: u64, gone: u64, timeline: u64) {
        let existing = { self.ns_meta.read().unwrap().get(ns).cloned() };
        let meta = match existing {
            Some(m) => m,
            None => self.ensure_ns_meta(ns, real_now_ms()),
        };
        meta.wake.send_modify(|v| v.merge(seq, gone, timeline));
    }

    pub fn delta(&self, ns: &str, since: u64) -> Result<Delta, TooFarBehind> {
        let d = self.delta_wire(ns, since, None, real_now_ms())?;
        Ok(Delta {
            seq: d.seq,
            adds: d.adds,
            removes: d.removes,
            tentative: d
                .tentative
                .into_iter()
                .map(|t| TentativeKey {
                    key: t.key,
                    ttl_ms: t.ttl_ms,
                    ..Default::default()
                })
                .collect(),
            timeline: d.timeline,
        })
    }

    /// Extended delta with timeline + segmented tentative entries (DP-11 §3.4).
    pub fn delta_wire(
        &self,
        ns: &str,
        since: u64,
        instance: Option<&str>,
        now_ms: u64,
    ) -> Result<DeltaWire, TooFarBehind> {
        // SE-02 §4: read routes never create namespaces. Unknown ns returns
        // an empty delta (seq=0) for since=0 and 410 for since>0.
        if !self.knows_ns(ns) {
            if since == 0 {
                return Ok(DeltaWire {
                    timeline: self.timeline.load(Ordering::Relaxed),
                    seq: 0,
                    adds: Vec::new(),
                    removes: Vec::new(),
                    tentative: Vec::new(),
                });
            }
            return Err(TooFarBehind {
                error: "too_far_behind".to_string(),
                oldest_seq: 0,
            });
        }
        let map = self.namespaces.read().unwrap();
        let Some(st) = map.get(ns) else {
            return Err(TooFarBehind {
                error: "too_far_behind".to_string(),
                oldest_seq: 0,
            });
        };
        let oldest = st
            .log
            .front()
            .map(|d| d.seq)
            .unwrap_or(st.seq.max(st.log_floor));
        if since < st.log_floor || since > st.seq {
            return Err(TooFarBehind {
                error: "too_far_behind".to_string(),
                oldest_seq: oldest.max(st.log_floor),
            });
        }
        let max_keys = self.cfg.delta_resync_max_keys;
        let mut final_state: HashMap<String, Option<ObjMeta>> = HashMap::new();
        let start = st.log.partition_point(|d| d.seq <= since);
        for d in st.log.iter().skip(start) {
            for r in &d.removes {
                if max_keys > 0 && final_state.len() >= max_keys && !final_state.contains_key(r) {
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
        let tent_limit = if max_keys > 0 {
            max_keys.min(TENTATIVE_MAX_KEYS)
        } else {
            TENTATIVE_MAX_KEYS
        };
        let tentative = if instance.is_some() {
            st.claim_table.tentative_segments(now_ms, tent_limit)
        } else {
            st.claim_table
                .tentative_per_key_segments(now_ms, tent_limit)
        };
        Ok(DeltaWire {
            timeline: self.timeline.load(Ordering::Relaxed),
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

    fn sync_legacy_claims(st: &mut NsState, now_ms: u64) {
        st.claims.clear();
        for (key, owner, exp_ms) in st.claim_table.active_entries(now_ms) {
            st.claims.insert(key, Claim { owner, exp_ms });
        }
    }

    pub fn claim(
        &self,
        ns: &str,
        owner: &str,
        ttl_s: u64,
        keys: &[String],
        now_ms: u64,
    ) -> Vec<String> {
        self.claim_full(ns, owner, "", ttl_s, 0, keys, now_ms)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn claim_full(
        &self,
        ns: &str,
        owner: &str,
        boot_id: &str,
        ttl_s: u64,
        est_ms: u64,
        keys: &[String],
        now_ms: u64,
    ) -> Vec<String> {
        if !self.try_ensure_ns(ns) {
            return vec!["busy".to_string(); keys.len()];
        }
        let mut map = self.namespaces.write().unwrap();
        let Some(st) = map.get_mut(ns) else {
            return vec!["busy".to_string(); keys.len()];
        };
        st.touch(now_ms);
        let quarantined = self.in_takeover_quarantine(now_ms);
        let (_, rule_w, _) = self.eval_rules(owner, &self.cfg.s3_bucket, ns, now_ms);
        if !rule_w {
            return vec!["busy".to_string(); keys.len()];
        }
        let cp12_on = self.cfg.parsed_features.delete_mode == "on";
        let revivable: HashSet<String> = st
            .objs
            .iter()
            .filter(|(_, o)| {
                cp12_on
                    && !o.deleting
                    && matches!(o.state, ObjState::Tomb { .. })
                    && matches!(o.tomb_reason.as_str(), "lru" | "ttl")
            })
            .map(|(k, _)| k.clone())
            .collect();
        let results: Vec<&'static str> = {
            let objs = &st.objs;
            st.claim_table.grant_full(
                owner,
                boot_id,
                keys,
                ttl_s,
                est_ms,
                |key| {
                    let o = objs.get(key)?;
                    match o.state {
                        ObjState::Present => Some("exists"),
                        ObjState::Tomb { .. } if quarantined || o.deleting => Some("busy"),
                        ObjState::Tomb { .. } if !cp12_on => Some("tombstoned"),
                        ObjState::Tomb { .. } if revivable.contains(key) => Some("exists"),
                        // X-7: absent/corrupt/orphan tombstones answer
                        // "granted" and must create a real claim entry so the
                        // following publish sees an active claim.
                        ObjState::Tomb { .. }
                            if matches!(
                                o.tomb_reason.as_str(),
                                "absent" | "corrupt" | "orphan"
                            ) =>
                        {
                            None
                        }
                        ObjState::Tomb { .. } => Some("tombstoned"),
                    }
                },
                now_ms,
            )
        };
        for (key, res) in keys.iter().zip(results.iter()) {
            if *res == "exists" && revivable.contains(key) {
                st.revive_tomb(key, now_ms);
            }
        }
        let out: Vec<String> = results.iter().map(|s| s.to_string()).collect();
        let conflicts = results.iter().filter(|s| **s == "busy").count() as u64;
        if conflicts > 0 {
            self.metrics
                .claim_conflicts_total
                .fetch_add(conflicts, Ordering::Relaxed);
        }
        Self::sync_legacy_claims(st, now_ms);
        let gone = st.claim_table.gone_ver;
        let seq = st.seq;
        let tl = self.timeline.load(Ordering::Relaxed);
        drop(map);
        if gone > 0 {
            self.notify_wake(ns, seq, gone, tl);
        }
        out
    }

    pub fn publish(&self, ns: &str, owner: &str, objs: &[ObjMeta], now_ms: u64) -> (u64, u64) {
        let (p, s, _) = self.publish_with_seq(ns, owner, objs, now_ms);
        (p, s)
    }

    pub fn publish_with_seq(
        &self,
        ns: &str,
        owner: &str,
        objs: &[ObjMeta],
        now_ms: u64,
    ) -> (u64, u64, u64) {
        if !self.try_ensure_ns(ns) {
            return (0, objs.len() as u64, 0);
        }
        let seg_v1_unsafe = self.cfg.parsed_features.segment_v1_unsafe;
        let emit_wal = self.cfg.parsed_features.state_format != "v1";
        let quarantine = self.in_takeover_quarantine(now_ms);
        let mut rejects: Vec<&'static str> = Vec::new();
        let mut wal_recs: Vec<crate::persist2::wal::WalRecord> = Vec::new();
        let (published, skipped, present, seq, gone) = {
            let mut map = self.namespaces.write().unwrap();
            let Some(st) = map.get_mut(ns) else {
                return (0, objs.len() as u64, 0);
            };
            let mut published = 0u64;
            let mut skipped = 0u64;
            let mut added: Vec<ObjMeta> = Vec::new();
            for meta in objs {
                if !meta.seg.is_empty() && !seg_v1_unsafe {
                    rejects.push("segment_v1");
                    skipped += 1;
                    continue;
                }
                if st.claim_table.conflict_owner(&meta.key, owner, now_ms) {
                    rejects.push("conflict");
                    skipped += 1;
                    continue;
                }
                let has_claim = st.claim_table.active_claim(&meta.key, now_ms);
                let class = Class::parse(&meta.class);
                let parent = if meta.parent.is_empty() {
                    "-"
                } else {
                    meta.parent.as_str()
                };
                match st.objs.get(&meta.key) {
                    Some(old) if matches!(old.state, ObjState::Present) => {
                        let same = old.xxh3 == meta.xxh3
                            && old.len == meta.len
                            && old.class == class
                            && old.parent == parent;
                        if !same {
                            rejects.push("conflict");
                            skipped += 1;
                            continue;
                        }
                    }
                    Some(old) if matches!(old.state, ObjState::Tomb { .. }) => {
                        if old.deleting && !quarantine {
                            rejects.push("deleting");
                            skipped += 1;
                            continue;
                        }
                        if !has_claim
                            && !quarantine
                            && matches!(old.tomb_reason.as_str(), "absent" | "corrupt" | "orphan")
                        {
                            rejects.push("needs_claim");
                            skipped += 1;
                            continue;
                        }
                    }
                    None if !has_claim
                        && !quarantine
                        && st
                            .cleared
                            .get(&meta.key)
                            .map(|at| now_ms.saturating_sub(*at) < 20_000)
                            .unwrap_or(false) =>
                    {
                        rejects.push("needs_claim");
                        skipped += 1;
                        continue;
                    }
                    None => {}
                    _ => {}
                }
                st.claim_table.on_published(&meta.key);
                st.claims.remove(&meta.key);
                let inserted =
                    st.publish_insert_no_delta(&meta.key, meta, now_ms, now_ms, quarantine);
                if inserted {
                    if let Some(o) = st.objs.get(&meta.key) {
                        added.push(NsState::add_obj_meta(o, &meta.key));
                    }
                    published += 1;
                } else {
                    skipped += 1;
                }
            }
            if !added.is_empty() {
                let published_keys: Vec<String> = added.iter().map(|m| m.key.clone()).collect();
                st.append_delta(added, vec![]);
                if emit_wal {
                    let mod_seq = st.seq;
                    for key in published_keys {
                        if let Some(o) = st.objs.get(&key) {
                            if let Some(rec) =
                                crate::persist2::runtime::obj_to_rec(&key, o, mod_seq)
                            {
                                wal_recs.push(crate::persist2::wal::WalRecord {
                                    kind: crate::persist2::wal::REC_PUT,
                                    flags: 0,
                                    seq: mod_seq,
                                    at_ms: now_ms,
                                    payload: rec.encode().to_vec(),
                                });
                            }
                        }
                    }
                }
            }
            st.touch(now_ms);
            (
                published,
                skipped,
                st.present_count,
                st.seq,
                st.claim_table.gone_ver,
            )
        };
        if !wal_recs.is_empty() {
            let mut journals = self.v2_journal.lock().unwrap();
            let j = journals.entry(ns.to_string()).or_default();
            for r in wal_recs {
                j.push(r);
            }
        }
        for reason in rejects {
            self.metrics.publish_rejected(reason);
        }
        let tl = self.timeline.load(Ordering::Relaxed);
        if published > 0 {
            self.mark_dirty(ns, now_ms);
            self.snapshot_notify.notify_waiters();
            self.notify_wake(ns, seq, gone, tl);
            let meta = self.ensure_ns_meta(ns, now_ms);
            if meta.row_bytes.load(Ordering::Relaxed) == 0 && !objs.is_empty() {
                let avg = objs.iter().map(|o| o.len as u64).sum::<u64>() / objs.len() as u64;
                meta.row_bytes.store(avg.max(1), Ordering::Relaxed);
            }
            self.update_ns_stats(
                ns,
                present,
                seq,
                self.persisted_snapshot_seq(ns).unwrap_or(0),
                self.persisted_state_seq(ns).unwrap_or(0),
            );
        }
        (published, skipped, seq)
    }

    /// Revoke claims across all namespaces for an owner/boot pair.
    pub fn revoke_owner_claims(&self, owner: &str, boot: Option<&str>) -> u64 {
        let mut wakes: Vec<(String, u64, u64)> = Vec::new();
        let revoked = {
            let mut map = self.namespaces.write().unwrap();
            let mut revoked = 0u64;
            for (ns, st) in map.iter_mut() {
                let before = st.claim_table.gone_ver;
                revoked += st.claim_table.revoke(owner, boot);
                Self::sync_legacy_claims(st, self.timeline.load(Ordering::Relaxed));
                if st.claim_table.gone_ver != before {
                    wakes.push((ns.clone(), st.seq, st.claim_table.gone_ver));
                }
            }
            revoked
        };
        let tl = self.timeline.load(Ordering::Relaxed);
        for (ns, seq, gone) in wakes {
            self.notify_wake(&ns, seq, gone, tl);
        }
        revoked
    }

    /// Lost-writer reaper (DP-11): revoke claims of owners with no heartbeat
    /// in the last 4 s (and batches granted at least 4 s ago).
    pub fn claim_reaper_tick(&self, now_ms: u64) -> u64 {
        let alive: HashSet<String> = {
            let inst_map = self.instances.read().unwrap();
            inst_map
                .iter()
                .filter(|(_, i)| now_ms.saturating_sub(i.last_heartbeat_ms) <= 4000)
                .map(|(k, _)| k.clone())
                .collect()
        };
        let mut map = self.namespaces.write().unwrap();
        let mut revoked = 0u64;
        let mut wakes: Vec<(String, u64, u64)> = Vec::new();
        for (ns, st) in map.iter_mut() {
            let r = st
                .claim_table
                .revoke_dead(now_ms, 4000, |owner| !alive.contains(owner));
            Self::sync_legacy_claims(st, now_ms);
            if r > 0 {
                revoked += r;
                wakes.push((ns.clone(), st.seq, st.claim_table.gone_ver));
            }
        }
        drop(map);
        let tl = self.timeline.load(Ordering::Relaxed);
        for (ns, seq, gone) in wakes {
            self.notify_wake(&ns, seq, gone, tl);
        }
        revoked
    }

    /// Expire claims across all namespaces (used by GC tick).
    pub fn expire_claims_tick(&self, now_ms: u64) -> u64 {
        let mut map = self.namespaces.write().unwrap();
        let mut expired = 0u64;
        let mut wakes: Vec<(String, u64, u64)> = Vec::new();
        for (ns, st) in map.iter_mut() {
            let r = st.claim_table.expire(now_ms);
            Self::sync_legacy_claims(st, now_ms);
            if r > 0 {
                expired += r;
                wakes.push((ns.clone(), st.seq, st.claim_table.gone_ver));
            }
        }
        drop(map);
        let tl = self.timeline.load(Ordering::Relaxed);
        for (ns, seq, gone) in wakes {
            self.notify_wake(&ns, seq, gone, tl);
        }
        expired
    }

    pub fn report(&self, ns: &str, req: &ReportRequest, now_ms: u64) -> ReportResponse {
        let now_min = (now_ms / 60_000) as u32;
        let mut counts = Vec::with_capacity(req.frontier.len());
        if !req.frontier.is_empty() {
            let mut fc = self.frontier.lock().unwrap();
            for f in &req.frontier {
                let c = fc.note(ns, &f.key, &f.req, now_min);
                counts.push(FrontierCount {
                    key: f.key.clone(),
                    count: c,
                });
            }
        }
        if !req.instance.is_empty() {
            if let Some(inst) = self.instances.write().unwrap().get_mut(&req.instance) {
                inst.applied_seq = req.applied_seq;
            }
        }
        // Fast path: a frontier-only report never touches the directory lock.
        if req.access.is_empty() && req.absent.is_empty() && req.corrupt.is_empty() {
            return ReportResponse {
                frontier_counts: counts,
            };
        }
        if !self.try_ensure_ns(ns) {
            return ReportResponse {
                frontier_counts: counts,
            };
        }
        let verify = self.cfg.verify_enabled && self.store.is_some();
        let mut to_verify: Vec<(String, bool, String, u32)> = Vec::new();
        let (seq_changed, present, seq) = {
            let mut map = self.namespaces.write().unwrap();
            let Some(st) = map.get_mut(ns) else {
                return ReportResponse {
                    frontier_counts: counts,
                };
            };
            let seq_before = st.seq;
            let grace_ms = self.cfg.grace_s.saturating_mul(1000);
            let temp_grace_ms = self.cfg.temp_grace_s.saturating_mul(1000);
            for key in &req.access {
                let mut old_leaf: Option<LeafKey> = None;
                let mut tomb_update: Option<(u64, u64, Durability)> = None;
                let poisoned = false;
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
            let mut to_remove: Vec<(String, String)> = Vec::new();
            let reporter_isolated =
                !req.instance.is_empty() && self.reporter_isolated(&req.instance, now_ms);
            for (list, corrupt) in [(&req.absent, false), (&req.corrupt, true)] {
                if reporter_isolated {
                    continue;
                }
                for a in list.iter() {
                    if let Some(o) = st.objs.get(&a.key) {
                        if matches!(o.state, ObjState::Present) {
                            if verify {
                                to_verify.push((a.key.clone(), corrupt, a.reason.clone(), o.gen));
                            } else {
                                to_remove.push((a.key.clone(), a.reason.clone()));
                            }
                        }
                    }
                }
            }
            for (k, reason) in to_remove {
                let why = match reason.as_str() {
                    "404" => "absent",
                    "len" | "ns" | "key" | "xxh3" => "corrupt",
                    _ => "corrupt",
                };
                st.tombstone_reason(&k, now_ms, why);
            }
            st.touch(now_ms);
            (st.seq != seq_before, st.present_count, st.seq)
        };
        // Only wake snapshot builders when a delta was actually appended.
        if seq_changed {
            self.mark_dirty(ns, now_ms);
            self.snapshot_notify.notify_waiters();
            let gone = self
                .namespaces
                .read()
                .unwrap()
                .get(ns)
                .map(|st| st.claim_table.gone_ver)
                .unwrap_or(0);
            let tl = self.timeline.load(Ordering::Relaxed);
            self.notify_wake(ns, seq, gone, tl);
        }
        self.update_ns_stats(
            ns,
            present,
            seq,
            self.persisted_snapshot_seq(ns).unwrap_or(0),
            self.persisted_state_seq(ns).unwrap_or(0),
        );
        if verify && !to_verify.is_empty() {
            let mut q = self.pending_verify.lock().unwrap();
            for (key, corrupt, reason, gen) in to_verify {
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
                    gen,
                });
            }
        }
        ReportResponse {
            frontier_counts: counts,
        }
    }

    pub fn frontier_count(&self, ns: &str, key: &str) -> u32 {
        self.frontier.lock().unwrap().count_ignoring_ttl(ns, key)
    }

    pub fn authority(&self) -> Authority {
        let row_bytes = self
            .ns_meta
            .read()
            .unwrap()
            .values()
            .map(|m| m.row_bytes.load(Ordering::Relaxed))
            .max()
            .unwrap_or(0);
        Authority {
            bucket: self.cfg.s3_bucket.clone(),
            temp_bucket: self.cfg.temp_bucket.clone().unwrap_or_default(),
            meta_bucket: self.cfg.kvcat_meta_bucket.clone(),
            temp_ttl_s: self.cfg.temp_ttl_s,
            grace_s: self.cfg.grace_s,
            temp_grace_s: self.cfg.temp_grace_s,
            row_bytes,
            state_format: self.cfg.parsed_features.state_format.clone(),
        }
    }

    pub fn authority_for_ns(&self, ns: &str) -> Authority {
        let mut a = self.authority();
        if let Some(meta) = self.ns_meta.read().unwrap().get(ns) {
            let rb = meta.row_bytes.load(Ordering::Relaxed);
            if rb > 0 {
                a.row_bytes = rb;
            }
        }
        a
    }

    pub fn register(&self, ns: &str, instance: &str, descriptor: &Descriptor) -> RegisterResponse {
        self.register_timeline(ns, instance, descriptor, 0)
    }

    pub fn register_timeline(
        &self,
        ns: &str,
        _instance: &str,
        descriptor: &Descriptor,
        client_tl: u64,
    ) -> RegisterResponse {
        let auth = self.authority_for_ns(ns);
        let caps = vec![
            "read_offer".to_string(),
            "permits".to_string(),
            "timeline".to_string(),
            "long_poll".to_string(),
        ];
        let reject = |f: &str| {
            let reason = match f {
                "bucket" => "bucket",
                "ns_id" => "ns_id",
                _ => "descriptor",
            };
            self.metrics.register_rejected(reason);
            crate::logging::emit_auto(
                "error",
                format!(
                    "register_rejected ns={ns} fields=[{f}] want_bucket={} got_bucket={:?}",
                    self.cfg.s3_bucket, descriptor.bucket
                ),
            );
            RegisterResponse {
                status: "mismatch".into(),
                fields: vec![f.into()],
                caps: caps.clone(),
                authority: Some(auth.clone()),
                timeline: 0,
                fork_seq: 0,
                none_hash_fp: None,
            }
        };
        if descriptor.ns_id != ns {
            return reject("ns_id");
        }
        // Validate bucket before creating the namespace so a rejected
        // registration leaves no directory entry (AV-01).
        let declared = if !descriptor.bucket.is_empty() {
            descriptor.bucket.as_str()
        } else {
            descriptor
                .fields
                .get("bucket")
                .and_then(|v| v.as_str())
                .unwrap_or("")
        };
        if !declared.is_empty() && !self.allowed_bucket(declared) {
            crate::logging::emit_auto("error", format!(
                "kvs3-kvcat warning: register_rejected ns={ns} fields=[bucket] want_bucket={} got_bucket={declared}",
                self.cfg.s3_bucket
            ));
            return reject("bucket");
        }
        if !self.knows_ns(ns) && self.namespaces.read().unwrap().len() >= 256 {
            self.metrics.register_rejected("ns_limit");
            return RegisterResponse {
                status: "mismatch".into(),
                fields: vec!["ns_limit".into()],
                caps: caps.clone(),
                authority: Some(auth.clone()),
                timeline: self.timeline.load(Ordering::Relaxed),
                fork_seq: 0,
                none_hash_fp: None,
            };
        }
        self.ensure_ns_rotated(ns, real_now_ms());
        let mut map = self.namespaces.write().unwrap();
        let st = map.get_mut(ns).unwrap();
        let mut descriptor_dirty = false;
        let (status, fields): (&str, Vec<String>) = match &mut st.descriptor {
            None => {
                st.descriptor = Some(descriptor.clone());
                descriptor_dirty = true;
                ("ok", Vec::new())
            }
            Some(existing) => {
                let mut diff = existing.diff_fields(descriptor);
                if !existing.bucket.is_empty()
                    && !descriptor.bucket.is_empty()
                    && existing.bucket != descriptor.bucket
                {
                    diff.push("bucket".to_string());
                    diff.sort();
                    diff.dedup();
                }
                if !diff.is_empty() {
                    if diff.iter().any(|f| f == "none_hash_fp") {
                        crate::logging::emit_auto("error", format!(
                            "kvs3-kvcat warning: none_hash_fp mismatch for ns {ns} (instance {_instance}); rejecting registration and marking unexpected miss_only"
                        ));
                    }
                    self.metrics.register_rejected("descriptor");
                    ("mismatch", diff)
                } else {
                    if let Some(new_map) = descriptor.fields.as_object() {
                        if let Some(v) = new_map.get("none_hash_fp") {
                            if let Some(s) = v.as_str() {
                                if !s.is_empty() && existing.fill_none_hash(s) {
                                    descriptor_dirty = true;
                                }
                            }
                        }
                    }
                    ("ok", Vec::new())
                }
            }
        };
        if descriptor_dirty {
            st.meta_dirty_gen = st.meta_dirty_gen.saturating_add(1);
        }
        let none_hash_fp = st
            .descriptor
            .as_ref()
            .and_then(|d| d.fields.get("none_hash_fp"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        RegisterResponse {
            status: status.into(),
            fields,
            caps,
            authority: Some(auth),
            timeline: self.timeline.load(Ordering::Relaxed),
            fork_seq: self.safe_seq_for(client_tl).min(u64::MAX - 1),
            none_hash_fp,
        }
    }

    /// Register with row_bytes/caps metadata from the §3.4 request.
    pub fn register_with(
        &self,
        ns: &str,
        req: &RegisterRequest,
        descriptor: &Descriptor,
    ) -> RegisterResponse {
        match self.try_register_with(ns, req, descriptor) {
            Ok(r) => r,
            Err(_) => RegisterResponse {
                status: "duplicate_instance".into(),
                fields: vec!["instance".into()],
                caps: Vec::new(),
                authority: Some(self.authority_for_ns(ns)),
                timeline: self.timeline.load(Ordering::Relaxed),
                fork_seq: 0,
                none_hash_fp: None,
            },
        }
    }

    /// AV-09 duplicate-instance admission for register (same 5 s window as
    /// heartbeat). Err(()) means 409 duplicate_instance; old state untouched.
    #[allow(clippy::result_unit_err)]
    pub fn try_register_with(
        &self,
        ns: &str,
        req: &RegisterRequest,
        descriptor: &Descriptor,
    ) -> Result<RegisterResponse, ()> {
        let now = real_now_ms();
        let reported_fp = descriptor
            .fields
            .get("none_hash_fp")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let mut replaced_old: Option<String> = None;
        if !req.instance.is_empty() && !req.boot_id.is_empty() {
            let map = self.instances.read().unwrap();
            if let Some(existing) = map.get(&req.instance) {
                if !existing.boot_id.is_empty() && existing.boot_id != req.boot_id {
                    if now.saturating_sub(existing.last_heartbeat_ms) < 5_000 {
                        crate::logging::emit_auto(
                            "warn",
                            format!(
                                "instance_duplicate{{instance={},old_boot={},new_boot={}}}",
                                req.instance, existing.boot_id, req.boot_id
                            ),
                        );
                        self.metrics.register_rejected("duplicate_instance");
                        return Err(());
                    }
                    replaced_old = Some(existing.boot_id.clone());
                }
            }
        }
        let mut resp = self.register_timeline(ns, &req.instance, descriptor, req.timeline);
        if req.row_bytes > 0 && resp.status == "ok" {
            let meta = self.ensure_ns_meta(ns, now);
            meta.row_bytes.store(req.row_bytes, Ordering::Relaxed);
            // Authority in the response must reflect the row_bytes just stored.
            resp.authority = Some(self.authority_for_ns(ns));
        }
        let ns_fp = self
            .namespaces
            .read()
            .unwrap()
            .get(ns)
            .and_then(|s| s.descriptor.as_ref())
            .and_then(|d| d.fields.get("none_hash_fp"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if !req.instance.is_empty() {
            let mut map = self.instances.write().unwrap();
            let inst = map
                .entry(req.instance.clone())
                .or_insert_with(|| Instance::new(&req.instance, ns));
            if !req.boot_id.is_empty() {
                inst.boot_id = req.boot_id.clone();
            }
            if !req.caps.is_empty() {
                inst.caps = req.caps.clone();
            }
            if inst.last_heartbeat_ms == 0 {
                inst.last_heartbeat_ms = now;
            }
            if let Some(fp) = &reported_fp {
                inst.none_hash_fp = fp.clone();
                if !fp.is_empty() && inst.nh_mismatch && ns_fp.as_deref() == Some(fp.as_str()) {
                    inst.nh_mismatch = false;
                }
            }
            if let Some(old_boot) = &replaced_old {
                crate::logging::emit_auto(
                    "warn",
                    format!(
                        "instance_replaced{{instance={},old_boot={},new_boot={}}}",
                        req.instance, old_boot, req.boot_id
                    ),
                );
            }
        }
        if let Some(old_boot) = &replaced_old {
            self.revoke_owner_claims(&req.instance, Some(old_boot));
        }
        // Echo the subset of engine caps the server understands.
        for c in &req.caps {
            if matches!(
                c.as_str(),
                "snap_fuzzy"
                    | "bf16"
                    | "timeline"
                    | "permits"
                    | "publish_replay"
                    | "seg2_read"
                    | "mac_v2"
            ) && !resp.caps.iter().any(|x| x == c)
            {
                resp.caps.push(c.clone());
            }
        }
        Ok(resp)
    }

    /// Acquire a long-poll slot (per instance + global 256 cap).
    pub fn acquire_poll_slot(&self, key: &str) -> bool {
        let mut set = self.poll_slots.lock().unwrap();
        if set.contains(key) || set.len() >= 256 {
            return false;
        }
        set.insert(key.to_string());
        true
    }

    pub fn release_poll_slot(&self, key: &str) {
        self.poll_slots.lock().unwrap().remove(key);
    }

    pub fn write_gate_bits(&self) -> u32 {
        let mut bits = self.write_gate.load(Ordering::Relaxed);
        let requires_fencing = self.cfg.parsed_features.ha
            || self.cfg.parsed_features.state_format != "v1"
            || LeaseMode::parse(&self.cfg.parsed_features.lease) != LeaseMode::Off;
        if requires_fencing && self.fencing_mode.load(Ordering::Relaxed) != 1 {
            bits |= WRITE_GATE_LEASE;
        }
        bits
    }

    pub fn set_write_gate_bit(&self, bit: u32, on: bool) {
        let old = self.write_gate.fetch_or(0, Ordering::Relaxed);
        let new = if on { old | bit } else { old & !bit };
        self.write_gate.store(new, Ordering::Relaxed);
    }

    /// One metering tick (AV-05): refresh usage and write meters and update
    /// the write gate bits without affecting reads.
    pub async fn meter_tick(
        &self,
        now_ms: u64,
    ) -> (crate::dwpd::MeterState, crate::dwpd::MeterState) {
        use crate::dwpd::{judge, MeterState};
        let vols = self.cfg.usage_volumes();
        let (u_state, u_failed) = if self.cfg.effective_usage_source() == "accounted" {
            // Off-host standby uses accounted bytes calibrated by the primary.
            let mut bytes = 0u64;
            {
                let map = self.namespaces.read().unwrap();
                for st in map.values() {
                    bytes = bytes.saturating_add(st.present_bytes);
                }
            }
            let total = self.cfg.total_capacity_bytes() as f64;
            let ratio = crate::dwpd::accounted_ratio(0.0, 0, bytes, self.cfg.ec_factor(), total);
            *self.metrics.usage_ratio.lock().unwrap() = ratio;
            (MeterState::Ok, 0usize)
        } else if vols.is_empty() {
            let mut since = self.meter_usage_since.lock().unwrap();
            let stale = match *since {
                Some(t) => now_ms.saturating_sub(t),
                None => {
                    *since = Some(now_ms);
                    0
                }
            };
            (judge(0, 0, stale), 0usize)
        } else {
            let tracked_ok = {
                let tr = self.usage_tracker.lock().unwrap();
                vols.iter().all(|v| tr.devs.is_empty() || tr.check(v))
            };
            let read_res = if tracked_ok {
                crate::dwpd::read_usage(&self.cfg).await
            } else {
                Err("volume st_dev changed or unmounted".to_string())
            };
            match read_res {
                Ok(ratio) => {
                    *self.metrics.usage_ratio.lock().unwrap() = ratio;
                    (MeterState::Ok, 0usize)
                }
                Err(_) => {
                    let total = vols.len().max(1);
                    let mut since = self.meter_usage_since.lock().unwrap();
                    let stale = match *since {
                        Some(t) => now_ms.saturating_sub(t),
                        None => {
                            *since = Some(now_ms);
                            0
                        }
                    };
                    (judge(total, total.max(1), stale), total)
                }
            }
        };
        let u_state = if u_state == MeterState::Ok {
            *self.meter_usage_since.lock().unwrap() = None;
            MeterState::Ok
        } else if u_failed == 0 {
            MeterState::Ok
        } else {
            u_state
        };
        let w_state = match crate::dwpd::read_write_meter(&self.cfg).await {
            Ok(total) => {
                self.metrics
                    .write_bytes_total
                    .store(total, Ordering::Relaxed);
                *self.meter_write_since.lock().unwrap() = None;
                MeterState::Ok
            }
            Err(e) => {
                self.metrics
                    .meter_failures_total
                    .fetch_add(1, Ordering::Relaxed);
                crate::logging::emit_auto(
                    "error",
                    format!("meter_failed{{source=\"smart_log\"}} detail={e}"),
                );
                let mut since = self.meter_write_since.lock().unwrap();
                let stale = match *since {
                    Some(t) => now_ms.saturating_sub(t),
                    None => {
                        *since = Some(now_ms);
                        0
                    }
                };
                judge(1, 1, stale)
            }
        };
        *self.meter_last.lock().unwrap() = (
            if u_state == MeterState::Ok { 0 } else { 1 },
            if w_state == MeterState::Ok { 0 } else { 1 },
        );
        self.set_write_gate_bit(WRITE_GATE_METER_USAGE, u_state == MeterState::Failed);
        self.set_write_gate_bit(WRITE_GATE_METER_WRITE, w_state == MeterState::Failed);
        (u_state, w_state)
    }

    pub fn heartbeat(&self, id: &str, req: &HeartbeatRequest, now_ms: u64) -> HeartbeatResponse {
        self.heartbeat_ext(id, req, &HeartbeatExt::default(), now_ms)
            .base
    }

    fn duplicate_instance_heartbeat(&self, req: &HeartbeatRequest, _now_ms: u64) -> HeartbeatReply {
        let ns_seq = self
            .persisted_wal_seq(&req.ns)
            .unwrap_or(0)
            .max(self.persisted_state_seq(&req.ns).unwrap_or(0));
        HeartbeatReply {
            base: HeartbeatResponse {
                read_grant_bytes_per_s: 0.0,
                write_grant_bytes_per_s: 0.0,
                read_enabled: false,
                write_enabled: false,
                epoch: self.epoch.load(Ordering::SeqCst),
                epoch_ok: false,
                share_ttl_s: 5,
                generation: String::new(),
                read_link_bytes_per_s: 0.0,
                read_active_instances: 0,
                weights_version: None,
                read_offer_bytes_per_s: None,
                read_readers: None,
                get_permits: None,
                put_permits: None,
                timeline: self.timeline.load(Ordering::Relaxed),
                durable_seq: ns_seq,
                leader: None,
            },
            read_offer_bytes_per_s: Some(0.0),
            read_readers: Some(0),
            get_permits: Some(0),
            put_permits: Some(0),
            timeline: self.timeline.load(Ordering::Relaxed),
            fork_seq: 0,
            durable_seq: ns_seq,
            leader: None,
            seg2_rows: 0,
            seg2_ok: false,
        }
    }

    /// AV-09: returns None when the heartbeat was rejected as a duplicate
    /// instance (409 duplicate_instance); old boot's claims remain untouched.
    pub fn heartbeat_checked(
        &self,
        id: &str,
        req: &HeartbeatRequest,
        ext: &HeartbeatExt,
        now_ms: u64,
    ) -> Option<HeartbeatReply> {
        if !ext.boot_id.is_empty() {
            let inst_map = self.instances.read().unwrap();
            if let Some(existing) = inst_map.get(id) {
                if !existing.boot_id.is_empty()
                    && existing.boot_id != ext.boot_id
                    && now_ms.saturating_sub(existing.last_heartbeat_ms) < 5_000
                {
                    crate::logging::emit_auto(
                        "warn",
                        format!(
                            "instance_duplicate{{instance={id},old_boot={},new_boot={}}}",
                            existing.boot_id, ext.boot_id
                        ),
                    );
                    return None;
                }
            }
        }
        let ns = if req.ns.is_empty() {
            "default".to_string()
        } else {
            req.ns.clone()
        };
        // Create an unknown namespace only when the directory lock is free;
        // a heartbeat must never block on a long-held directory write lock.
        if let Some(mut map) = self.namespaces.try_write() {
            if !map.contains_key(&ns) && map.len() < MAX_NAMESPACES {
                let mut st = NsState::default();
                self.configure_log(&mut st);
                st.seq = now_ms.saturating_mul(1000);
                st.log_floor = st.seq;
                st.last_active_ms = now_ms;
                map.insert(ns.clone(), st);
                self.metrics
                    .namespaces
                    .store(map.len() as u64, Ordering::Relaxed);
                self.ensure_ns_meta(&ns, now_ms);
            }
        }
        let global_epoch = self.epoch.load(Ordering::SeqCst);
        let epoch_ok = match req.epoch {
            Some(e) => e == global_epoch,
            None => true,
        };
        let write_rate = self.write_bucket.lock().unwrap().rate;
        let link = self.cfg.link_bytes_per_s as f64;
        let static_cap = self.cfg.write_static_rate_bytes_s as f64;
        // Namespace flags: avoid blocking on the namespace directory lock when
        // a large operation holds it. Fall back to NsMeta atomics.
        let meta = self
            .ns_meta
            .read()
            .unwrap()
            .get(&ns)
            .cloned()
            .unwrap_or_else(|| Arc::new(NsMeta::new(now_ms)));
        let mut ns_read = true;
        let mut ns_write = true;
        if let Some(map) = self.namespaces.try_read() {
            if let Some(st) = map.get(&ns) {
                ns_read = st.read_enabled;
                ns_write = st.write_enabled;
                meta.last_active_ms.fetch_max(now_ms, Ordering::Relaxed);
                meta.read_enabled.store(ns_read, Ordering::Relaxed);
                meta.write_enabled.store(ns_write, Ordering::Relaxed);
            }
        } else {
            ns_read = meta.read_enabled.load(Ordering::Relaxed);
            ns_write = meta.write_enabled.load(Ordering::Relaxed);
        }
        let mut revoke: Option<(String, String)> = None;
        let (inst, active_ids, read_grants, write_grants, active_readers, duplicate_boot) = {
            let mut inst_map = self.instances.write().unwrap();
            inst_map.retain(|_, i| now_ms.saturating_sub(i.last_heartbeat_ms) <= 300_000);
            let inst = inst_map
                .entry(id.to_string())
                .or_insert_with(|| Instance::new(id, &ns));
            if !ext.caps.is_empty() {
                inst.caps = ext.caps.clone();
            }
            if !ext.boot_id.is_empty() {
                if !inst.boot_id.is_empty() && inst.boot_id != ext.boot_id {
                    revoke = Some((id.to_string(), inst.boot_id.clone()));
                }
                inst.boot_id = ext.boot_id.clone();
            }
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
            let mut duplicate_boot = false;
            if !ext.boot_id.is_empty() {
                for (other_id, other) in inst_map.iter() {
                    if other_id != id
                        && other.boot_id == ext.boot_id
                        && now_ms.saturating_sub(other.last_heartbeat_ms) <= 300_000
                    {
                        duplicate_boot = true;
                        break;
                    }
                }
            }

            // Active instances across all namespaces (DP-07: shares are
            // fleet-wide, not per namespace).
            let mut active_ids: Vec<String> = inst_map
                .iter()
                .filter(|(_, i)| now_ms.saturating_sub(i.last_heartbeat_ms) <= HEARTBEAT_ACTIVE_MS)
                .map(|(k, _)| k.clone())
                .collect();
            active_ids.sort();
            let n_active = active_ids.len().max(1) as f64;
            self.metrics
                .instances_active
                .store(active_ids.len() as u64, Ordering::Relaxed);
            let read_demands: Vec<f64> =
                active_ids.iter().map(|i| inst_map[i].read_demand).collect();
            let read_emas: Vec<f64> = active_ids
                .iter()
                .map(|i| inst_map[i].read_demand_ema)
                .collect();
            let read_weights: Vec<f64> =
                active_ids.iter().map(|i| inst_map[i].read_weight).collect();
            let write_demands: Vec<f64> = active_ids
                .iter()
                .map(|i| inst_map[i].write_demand.min(static_cap))
                .collect();
            let write_weights: Vec<f64> = active_ids
                .iter()
                .map(|i| inst_map[i].write_weight)
                .collect();
            let read_grants =
                read_demand_shares(&read_demands, &read_emas, &read_weights, link, 0.1);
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
            (
                inst,
                active_ids.clone(),
                read_grants,
                write_grants,
                active_ids.len().max(1) as u64,
                duplicate_boot,
            )
        };
        let _ = (active_ids, read_grants, write_grants);
        if let Some((owner, old_boot)) = revoke {
            self.revoke_owner_claims(&owner, Some(&old_boot));
        }
        // Arbiter: offers + permit ledger (DP-07).
        let rb = meta.row_bytes.load(Ordering::Relaxed);
        let hb_in = HbIn {
            id: id.to_string(),
            ns: ns.clone(),
            boot: ext.boot_id.clone(),
            hb_seq: ext.hb_seq,
            row_bytes: rb,
            demand: req.read_demand_bytes_per_s,
            write_demand: req.write_demand_bytes_per_s,
            read_weight: req.read_weight,
            write_weight: req.write_weight,
            read_used: ext.read_used,
            read_backlog: ext.read_backlog,
            put_backlog: ext.put_backlog,
            tentative_waiters: ext.tentative_waiters,
            get_held: ext.get_held,
            get_cap: ext.get_cap,
            put_held: ext.put_held,
            put_cap: ext.put_cap,
            timeline: ext.timeline,
        };
        let arb = self.arbiter.lock().unwrap().on_heartbeat(&hb_in, now_ms);
        let generation = self.epoch_generation.lock().unwrap().clone();
        let ns_seq = self
            .persisted_wal_seq(&ns)
            .unwrap_or(0)
            .max(self.persisted_state_seq(&ns).unwrap_or(0));
        let (rule_r, rule_w, _) = self.eval_rules(id, &self.cfg.s3_bucket, &ns, now_ms);
        let base = HeartbeatResponse {
            read_grant_bytes_per_s: inst.read_grant,
            write_grant_bytes_per_s: inst.write_grant,
            read_enabled: inst.read_enabled
                && ns_read
                && rule_r
                && !duplicate_boot
                && !inst.nh_mismatch,
            write_enabled: inst.write_enabled
                && ns_write
                && rule_w
                && !duplicate_boot
                && !inst.nh_mismatch
                && self.write_gate_bits() == 0,
            epoch: global_epoch,
            epoch_ok,
            share_ttl_s: 5,
            generation,
            read_link_bytes_per_s: link,
            read_active_instances: active_readers,
            weights_version: None,
            read_offer_bytes_per_s: Some(arb.read_offer),
            read_readers: Some(arb.read_readers),
            get_permits: arb.get_permits,
            put_permits: arb.put_permits,
            timeline: self.timeline.load(Ordering::Relaxed),
            durable_seq: ns_seq,
            leader: None,
        };
        Some(HeartbeatReply {
            base,
            read_offer_bytes_per_s: Some(arb.read_offer),
            read_readers: Some(arb.read_readers),
            get_permits: arb.get_permits,
            put_permits: arb.put_permits,
            timeline: self.timeline.load(Ordering::Relaxed),
            fork_seq: self.safe_seq_for(ext.timeline).min(u64::MAX - 1),
            durable_seq: ns_seq,
            leader: None,
            seg2_rows: 0,
            seg2_ok: false,
        })
    }

    pub fn heartbeat_ext(
        &self,
        id: &str,
        req: &HeartbeatRequest,
        ext: &HeartbeatExt,
        now_ms: u64,
    ) -> HeartbeatReply {
        match self.heartbeat_checked(id, req, ext, now_ms) {
            Some(r) => r,
            None => self.duplicate_instance_heartbeat(req, now_ms),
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
        if !self.try_ensure_ns(ns) {
            return 0;
        }
        let mut map = self.namespaces.write().unwrap();
        let Some(st) = map.get_mut(ns) else {
            return 0;
        };
        let released = st.claim_table.release(owner, keys);
        Self::sync_legacy_claims(st, real_now_ms());
        let seq = st.seq;
        let gone = st.claim_table.gone_ver;
        drop(map);
        if released > 0 {
            let tl = self.timeline.load(Ordering::Relaxed);
            self.notify_wake(ns, seq, gone, tl);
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
            if !self.cfg.parsed_features.legacy_epoch_import {
                return Ok((None, None, false));
            }
            let legacy = self
                .s3_timeout(store.get(&self.cfg.kvcat_meta_bucket, "_epoch.json"))
                .await
                .map_err(|e| e.to_string())?;
            if legacy.status == 200 {
                (legacy, true)
            } else if legacy.status == 404 {
                (legacy, false)
            } else if legacy.status == 403 {
                crate::logging::emit_auto("error", "epoch_legacy_denied: legacy _epoch.json returned 403; treating epoch as absent".to_string());
                return Ok((None, None, false));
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
        let opts = kvs3_common::s3::CallOpts {
            timeout: Some(std::time::Duration::from_secs(10)),
            ..Default::default()
        };
        let res = match if_match {
            Some(etag) => {
                store
                    .put_if_match(
                        &self.cfg.kvcat_meta_bucket,
                        &self.epoch_key(),
                        &body,
                        &Default::default(),
                        etag,
                        &opts,
                    )
                    .await
            }
            None => {
                store
                    .put_if_absent(
                        &self.cfg.kvcat_meta_bucket,
                        &self.epoch_key(),
                        &body,
                        &Default::default(),
                        &opts,
                    )
                    .await
            }
        };
        match res {
            Ok(kvs3_common::s3::CondPut::Written { etag }) => Ok(PutObjectResult {
                status: 200,
                etag: Some(etag),
            }),
            Ok(kvs3_common::s3::CondPut::Conflict) | Ok(kvs3_common::s3::CondPut::Missing) => {
                Ok(PutObjectResult {
                    status: 412,
                    etag: None,
                })
            }
            Err(StoreError::Unsupported(_)) => self
                .s3_timeout(store.put_conditional(
                    &self.cfg.kvcat_meta_bucket,
                    &self.epoch_key(),
                    &body,
                    &Default::default(),
                    if_match,
                ))
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        }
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

    /// Adopt an existing partition epoch file without creating one. Returns
    /// None when the file does not exist (caller decides first-create rules).
    pub async fn try_load_epoch_if_present(&self) -> Result<Option<u64>, String> {
        let Some(store) = self.store.clone() else {
            return Ok(Some(self.epoch.load(Ordering::SeqCst)));
        };
        for _ in 0..3 {
            let (file, _, used_legacy) = self.read_epoch_doc().await?;
            let Some((file_epoch, etag)) = file else {
                return Ok(None);
            };
            let descriptor_max = self.descriptor_max_epoch();
            let current = self.epoch.load(Ordering::SeqCst);
            let epoch = file_epoch.max(descriptor_max).max(current);
            self.epoch.store(epoch, Ordering::SeqCst);
            if used_legacy || file_epoch < epoch {
                let if_match = if used_legacy { None } else { etag.clone() };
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
            return Ok(Some(epoch));
        }
        Err("epoch load conditional conflict".into())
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

    pub fn retire_with_seq(&self, ns: &str, now_ms: u64) -> (u64, u64) {
        let n = self.retire(ns, now_ms);
        let seq = self
            .namespaces
            .read()
            .unwrap()
            .get(ns)
            .map(|s| s.seq)
            .unwrap_or(0);
        (n, seq)
    }

    pub fn retire(&self, ns: &str, now_ms: u64) -> u64 {
        let (n, present, seq) = {
            let mut map = self.namespaces.write().unwrap();
            let Some(st) = map.get_mut(ns) else {
                return 0;
            };
            let keys = st.present_keys();
            let n = st.tombstone_batch(&keys, now_ms).len() as u64;
            (n, st.present_count, st.seq)
        };
        if n > 0 {
            self.mark_dirty(ns, now_ms);
            self.snapshot_notify.notify_waiters();
            self.update_ns_stats(
                ns,
                present,
                seq,
                self.persisted_snapshot_seq(ns).unwrap_or(0),
                self.persisted_state_seq(ns).unwrap_or(0),
            );
        }
        n
    }
}

/// Fuzz-only entry points: decode raw NsState JSON (no zstd), rebuild derived
/// indexes, and verify the incremental counters match a fresh rescan.
#[cfg(fuzzing)]
pub mod fuzz_api {
    use super::*;

    pub fn decode_state_json(raw: &[u8]) -> Result<NsState, String> {
        let mut ns_state: NsState =
            serde_json::from_slice(raw).map_err(|e| format!("json: {e}"))?;
        ns_state.ensure_filter();
        ns_state.rebuild_indexes();
        if !ns_state.log.is_empty() {
            let oldest = ns_state.log.front().map(|d| d.seq).unwrap_or(0);
            ns_state.log_floor = ns_state.log_floor.max(oldest.saturating_sub(1));
        }
        Ok(ns_state)
    }

    /// Compare the incrementally maintained derived fields against a full
    /// rebuild from `objs`.
    pub fn check_rebuild_consistency(st: &NsState) -> bool {
        let mut scan = NsState {
            objs: st.objs.clone(),
            ..NsState::default()
        };
        scan.seq = st.seq;
        scan.state_id = st.state_id;
        scan.rebuild_indexes();
        scan.present_count == st.present_count
            && scan.tomb_count == st.tomb_count
            && scan.present_bytes == st.present_bytes
            && scan.tomb_bytes == st.tomb_bytes
            && scan.present_keys == st.present_keys
            && scan.child_count == st.child_count
            && scan.seg_refs == st.seg_refs
            && scan.leaf_index == st.leaf_index
            && scan.due_index == st.due_index
            && scan.temp_index == st.temp_index
            && scan.durable_due_index == st.durable_due_index
            && scan.temp_due_index == st.temp_due_index
    }
}

#[cfg(test)]
#[path = "tests/state.rs"]
mod tests;
