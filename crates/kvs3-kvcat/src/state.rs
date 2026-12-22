use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use kvs3_common::fuse16::Fuse16;
use kvs3_common::ns::Descriptor;
use kvs3_common::proto::*;
use kvs3_common::s3::ObjectStore;
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::dwpd::{DwpdTracker, TokenBucket};
use crate::shares::{jain, weighted_max_min};

pub const SHARE_TTL_MS: u64 = 5000;
pub const HEARTBEAT_ACTIVE_MS: u64 = 5000;
pub const FRONTIER_TTL_MS: u64 = 6 * 3600 * 1000;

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
    pub seq: u64,
    pub last_snapshot_adds: u64,
    #[serde(default = "d_true")]
    pub read_enabled: bool,
    #[serde(default = "d_true")]
    pub write_enabled: bool,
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
            seq: 0,
            last_snapshot_adds: 0,
            read_enabled: true,
            write_enabled: true,
        }
    }
}

impl NsState {
    pub fn present_keys(&self) -> Vec<String> {
        self.objs
            .iter()
            .filter(|(_, o)| matches!(o.state, ObjState::Present))
            .map(|(k, _)| k.clone())
            .collect()
    }

    pub fn present_count(&self) -> u64 {
        self.objs
            .values()
            .filter(|o| matches!(o.state, ObjState::Present))
            .count() as u64
    }

    pub fn tombstone_count(&self) -> u64 {
        self.objs
            .values()
            .filter(|o| matches!(o.state, ObjState::Tomb { .. }))
            .count() as u64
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

    pub fn rebuild_snapshot(&mut self, ns: &str, now_ms: u64) -> Result<Snapshot, String> {
        let mut keys: Vec<Vec<u8>> = self
            .present_keys()
            .into_iter()
            .map(|k| k.into_bytes())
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
        if !adds.is_empty() || !removes.is_empty() {
            self.log.push_back(Delta { seq, adds, removes });
        } else {
            // Still advance seq but store a marker delta so delta since works.
            self.log.push_back(Delta {
                seq,
                adds: vec![],
                removes: vec![],
            });
        }
        while self.log.len() > 8000 {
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
        }
    }

    pub fn tombstone(&mut self, key: &str, now_ms: u64) -> bool {
        let Some(obj) = self.objs.get_mut(key) else {
            return false;
        };
        if !matches!(obj.state, ObjState::Present) {
            return false;
        }
        let parent = obj.parent.clone();
        obj.state = ObjState::Tomb { at_ms: now_ms };
        if !parent.is_empty() && parent != "-" {
            let mut remove = false;
            if let Some(c) = self.child_count.get_mut(&parent) {
                if *c > 0 {
                    *c -= 1;
                }
                remove = *c == 0;
            }
            if remove {
                self.child_count.remove(&parent);
            }
        }
        self.append_delta(vec![], vec![key.to_string()]);
        true
    }

    pub fn purge(&mut self, key: &str) -> bool {
        if self.objs.remove(key).is_some() {
            self.child_count.remove(key);
            self.claims.remove(key);
            self.append_delta(vec![], vec![key.to_string()]);
            true
        } else {
            false
        }
    }

    pub fn insert_present(&mut self, key: &str, meta: &ObjMeta, now_ms: u64, t_store: u64) -> bool {
        let existing = self.objs.get(key).cloned();
        let class = Class::parse(&meta.class);
        let parent = if meta.parent.is_empty() {
            "-".to_string()
        } else {
            meta.parent.clone()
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
        };
        if let Some(old) = existing {
            if matches!(old.state, ObjState::Present) {
                if old.xxh3 == new_obj.xxh3 && old.len == new_obj.len {
                    return false;
                }
                if old.parent != new_obj.parent {
                    if !old.parent.is_empty() && old.parent != "-" {
                        if let Some(c) = self.child_count.get_mut(&old.parent) {
                            if *c > 0 {
                                *c -= 1;
                            }
                        }
                    }
                    if !parent.is_empty() && parent != "-" {
                        *self.child_count.entry(parent.clone()).or_insert(0) += 1;
                    }
                }
            } else {
                // Re-publishing over a tombstone (re-write after GC).
                if !parent.is_empty() && parent != "-" {
                    *self.child_count.entry(parent.clone()).or_insert(0) += 1;
                }
            }
        } else if !parent.is_empty() && parent != "-" {
            *self.child_count.entry(parent.clone()).or_insert(0) += 1;
        }
        self.objs.insert(key.to_string(), new_obj.clone());
        let meta_out = Self::add_obj_meta(&new_obj, key);
        self.append_delta(vec![meta_out], vec![]);
        true
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instance {
    pub id: String,
    pub ns: String,
    pub epoch: Option<u64>,
    pub last_heartbeat_ms: u64,
    pub read_demand: f64,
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
}

impl Metrics {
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

pub struct KvcatState {
    pub cfg: Config,
    pub namespaces: RwLock<HashMap<String, NsState>>,
    pub instances: RwLock<HashMap<String, Instance>>,
    pub epoch: AtomicU64,
    pub epoch_bump_lock: tokio::sync::Mutex<()>,
    pub pending_verify: Mutex<HashMap<(String, String), PendingVerify>>,
    pub metrics: Metrics,
    pub store: Option<Arc<dyn ObjectStore>>,
    pub dwpd_tracker: Mutex<DwpdTracker>,
    pub write_bucket: Mutex<TokenBucket>,
    pub mock_usage_override: Mutex<Option<f64>>,
    pub mock_write_override: Mutex<Option<u64>>,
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
        Self {
            cfg,
            namespaces: RwLock::new(HashMap::new()),
            instances: RwLock::new(HashMap::new()),
            epoch: AtomicU64::new(0),
            epoch_bump_lock: tokio::sync::Mutex::new(()),
            pending_verify: Mutex::new(HashMap::new()),
            metrics: Metrics::default(),
            store,
            dwpd_tracker: Mutex::new(DwpdTracker::new()),
            write_bucket: Mutex::new(bucket),
            mock_usage_override: Mutex::new(None),
            mock_write_override: Mutex::new(None),
        }
    }

    pub fn ensure_ns(&self, ns: &str) {
        if self.namespaces.read().unwrap().contains_key(ns) {
            return;
        }
        let mut map = self.namespaces.write().unwrap();
        map.entry(ns.to_string()).or_default();
    }

    pub fn snapshot(&self, ns: &str, now_ms: u64) -> Snapshot {
        self.ensure_ns(ns);
        {
            let map = self.namespaces.read().unwrap();
            if let Some(st) = map.get(ns) {
                if let Some(s) = &st.snapshot {
                    if s.seq == st.seq {
                        return s.clone();
                    }
                }
            }
        }
        let (seq, keys) = {
            let map = self.namespaces.read().unwrap();
            let st = map.get(ns).unwrap();
            let mut keys: Vec<Vec<u8>> = st
                .present_keys()
                .into_iter()
                .map(|k| k.into_bytes())
                .collect();
            keys.sort();
            (st.seq, keys)
        };
        let t0 = std::time::Instant::now();
        let filter = Fuse16::build(&keys).ok();
        let snap = Snapshot {
            ns: ns.to_string(),
            seq,
            keys: keys.len() as u64,
            filter: filter.as_ref().map(|f| f.to_snapshot()),
            built_at_ms: now_ms,
        };
        {
            let mut map = self.namespaces.write().unwrap();
            if let Some(st) = map.get_mut(ns) {
                if st.seq == seq {
                    st.snapshot = Some(snap.clone());
                    st.filter = filter;
                    st.last_snapshot_adds = 0;
                }
            }
        }
        self.metrics
            .snapshot_build_seconds
            .lock()
            .unwrap()
            .push(t0.elapsed().as_secs_f64());
        snap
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
        let mut final_state: HashMap<String, Option<ObjMeta>> = HashMap::new();
        for d in st.log.iter() {
            if d.seq > since {
                for r in &d.removes {
                    final_state.insert(r.clone(), None);
                }
                for a in &d.adds {
                    final_state.insert(a.key.clone(), Some(a.clone()));
                }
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
        Ok(Delta {
            seq: st.seq,
            adds,
            removes,
        })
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
        (published, skipped)
    }

    pub fn report(&self, ns: &str, req: &ReportRequest, now_ms: u64) -> ReportResponse {
        self.ensure_ns(ns);
        let verify = self.cfg.verify_enabled && self.store.is_some();
        let mut to_verify: Vec<(String, bool, String)> = Vec::new();
        let mut counts = Vec::new();
        {
            let mut map = self.namespaces.write().unwrap();
            let st = map.get_mut(ns).unwrap();
            for key in &req.access {
                if let Some(o) = st.objs.get_mut(key) {
                    o.t_access = now_ms;
                    o.hits = o.hits.saturating_add(1);
                    if let ObjState::Tomb { at_ms } = o.state {
                        // An access during the grace period postpones deletion.
                        if now_ms >= at_ms && now_ms - at_ms < self.cfg.grace_s * 1000 {
                            o.state = ObjState::Tomb { at_ms: now_ms };
                        }
                    }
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
            // Prune expired frontier entries.
            st.frontier
                .retain(|_, f| now_ms.saturating_sub(f.last_ms) <= FRONTIER_TTL_MS);
            for f in &req.frontier {
                let entry = st.frontier.entry(f.key.clone()).or_default();
                entry.last_ms = now_ms;
                if entry.reqs.len() < 2 || entry.reqs.contains(&f.req) {
                    entry.reqs.insert(f.req.clone());
                }
                counts.push(FrontierCount {
                    key: f.key.clone(),
                    count: entry.reqs.len() as u32,
                });
            }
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
        match &mut st.descriptor {
            None => {
                st.descriptor = Some(descriptor.clone());
                RegisterResponse {
                    status: "ok".into(),
                    fields: vec![],
                }
            }
            Some(existing) => {
                let diff = existing.diff_fields(descriptor);
                if !diff.is_empty() {
                    return RegisterResponse {
                        status: "mismatch".into(),
                        fields: diff,
                    };
                }
                if let Some(new_map) = descriptor.fields.as_object() {
                    if let Some(v) = new_map.get("none_hash_fp") {
                        if let Some(s) = v.as_str() {
                            if !s.is_empty() {
                                existing.fill_none_hash(s);
                            }
                        }
                    }
                }
                RegisterResponse {
                    status: "ok".into(),
                    fields: vec![],
                }
            }
        }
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
            let map = self.namespaces.read().unwrap();
            map.get(&ns)
                .map(|s| (s.read_enabled, s.write_enabled))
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
        inst.read_demand = req.read_demand_bytes_per_s.max(0.0);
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
        let read_weights: Vec<f64> = active_ids.iter().map(|i| inst_map[i].read_weight).collect();
        let write_demands: Vec<f64> = active_ids
            .iter()
            .map(|i| inst_map[i].write_demand.min(static_cap))
            .collect();
        let write_weights: Vec<f64> = active_ids
            .iter()
            .map(|i| inst_map[i].write_weight)
            .collect();
        let read_grants = weighted_max_min(&read_demands, &read_weights, link);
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
        HeartbeatResponse {
            read_grant_bytes_per_s: inst.read_grant,
            write_grant_bytes_per_s: inst.write_grant,
            read_enabled: inst.read_enabled && ns_flags.0,
            write_enabled: inst.write_enabled && ns_flags.1,
            epoch: global_epoch,
            epoch_ok,
            share_ttl_s: 5,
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

    pub async fn load_epoch(&self) -> Result<u64, String> {
        let Some(store) = self.store.clone() else {
            return Ok(self.epoch.load(Ordering::SeqCst));
        };
        let resp = store
            .get(&self.cfg.kvcat_meta_bucket, "_epoch.json")
            .await
            .map_err(|e| e.to_string())?;
        if resp.status == 200 {
            let v: serde_json::Value =
                serde_json::from_slice(&resp.body).map_err(|e| e.to_string())?;
            let e = v.get("epoch").and_then(|x| x.as_u64()).unwrap_or(0);
            self.epoch.store(e, Ordering::SeqCst);
            return Ok(e);
        }
        if resp.status != 404 {
            return Err(format!("epoch load status {}", resp.status));
        }
        // Old deployment without persisted epoch: derive from loaded fenced namespaces.
        let mut max_epoch = 0u64;
        {
            let map = self.namespaces.read().unwrap();
            for st in map.values() {
                if let Some(d) = &st.descriptor {
                    if let Some(e) = d
                        .fields
                        .get("weights_epoch")
                        .and_then(|v| v.as_str())
                        .and_then(|s| s.strip_prefix("fenced:"))
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        max_epoch = max_epoch.max(e);
                    }
                }
            }
        }
        self.epoch.store(max_epoch, Ordering::SeqCst);
        let body = serde_json::to_vec(&serde_json::json!({"epoch": max_epoch}))
            .map_err(|e| e.to_string())?;
        let put = store
            .put(
                &self.cfg.kvcat_meta_bucket,
                "_epoch.json",
                &body,
                &Default::default(),
            )
            .await
            .map_err(|e| e.to_string())?;
        if put.status != 200 {
            return Err(format!("epoch init put status {}", put.status));
        }
        Ok(max_epoch)
    }

    pub async fn bump_epoch_persisted(&self) -> Result<u64, String> {
        let _g = self.epoch_bump_lock.lock().await;
        let new = self.epoch.load(Ordering::SeqCst) + 1;
        if let Some(store) = self.store.clone() {
            let body = serde_json::to_vec(&serde_json::json!({"epoch": new}))
                .map_err(|e| e.to_string())?;
            let put = store
                .put(
                    &self.cfg.kvcat_meta_bucket,
                    "_epoch.json",
                    &body,
                    &Default::default(),
                )
                .await
                .map_err(|e| e.to_string())?;
            if put.status != 200 {
                return Err(format!("epoch persist status {}", put.status));
            }
        }
        self.epoch.store(new, Ordering::SeqCst);
        Ok(new)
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
        let mut n = 0;
        for k in keys {
            if st.tombstone(&k, now_ms) {
                n += 1;
            }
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

    #[test]
    fn snapshot_and_filter() {
        let s = state();
        let empty = s.snapshot("n", 10);
        assert_eq!(empty.seq, 0);
        assert_eq!(empty.keys, 0);
        assert!(empty.filter.is_some());
        s.claim("n", "i", 60, &["k1".into(), "k2".into()], 0);
        s.publish("n", "i", &[meta("k1", "-"), meta("k2", "-")], 20);
        let snap = s.snapshot("n", 30);
        assert_eq!(snap.keys, 2);
        assert_eq!(snap.seq, 2);
        let f = Fuse16::from_snapshot(snap.filter.as_ref().unwrap()).unwrap();
        assert!(f.contains(b"k1"));
        assert!(f.contains(b"k2"));
        // Unchanged seq returns cached snapshot.
        let snap2 = s.snapshot("n", 40);
        assert_eq!(snap.built_at_ms, snap2.built_at_ms);
        // Tombstone reduces next snapshot count.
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
        let snap3 = s.snapshot("n", 60);
        assert_eq!(snap3.keys, 1);
        assert!(Fuse16::from_snapshot(snap3.filter.as_ref().unwrap())
            .unwrap()
            .contains(b"k2"));
        // Filter lazily restored from snapshot during delta-only state (ensure_filter).
        let mut map = s.namespaces.write().unwrap();
        let ns = map.get_mut("n").unwrap();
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
        // i1 last heartbeat 1000 within active window; demand 10, i2 demand 20e9
        let hb1b = s.heartbeat("i1", &heartbeat("n", 10.0, 10.0, 1.0, 1.0), 2000);
        assert!(hb1b.read_grant_bytes_per_s >= 10.0 - 1e-6);
        assert!(hb2.read_grant_bytes_per_s <= 11.5e9 + 1.0);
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
}
