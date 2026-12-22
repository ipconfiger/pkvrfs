#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kvs3_common::fuse16::Fuse16;
use kvs3_common::key::key_id_from_offload;
use kvs3_common::ns::{sha256_hex, Descriptor};
use kvs3_common::proto::*;
use kvs3_common::s3::http1::S3Store;
use kvs3_common::s3::sigv4::{amz_date_from_epoch, epoch_now, Credentials};
use kvs3_common::s3::ObjectStore;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use serde::Deserialize;
use serde_json::{json, Value};

mod breaker;
mod budget;
mod config;
mod flags;
mod get;
mod kvcat_client;
mod metrics;
mod numa;
mod presence;
mod put;
mod rdma;
mod sched;
mod slots;
mod verify;

use breaker::{Breaker, BreakerState};
use budget::Budget;
use config::*;
use kvcat_client::{DeltaResult, KvcatClient};
use metrics::EngineMetrics;
use presence::Presence;
use slots::SlotRegion;
use verify::{verify_get, VerifyReason};

pub(crate) fn mono_now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn unix_secs_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Debug, Clone)]
pub(crate) struct CompletionData {
    pub job_id: u64,
    pub ok: Vec<bool>,
    pub bytes: u64,
    pub seconds: f64,
    pub finished_at: f64,
    pub release_token: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct GetJob {
    pub job_id: u64,
    pub slots: Vec<i32>,
    pub keys: Vec<Vec<u8>>,
    pub pos: Vec<u32>,
    pub parents: Vec<Vec<u8>>,
    pub deadline: Instant,
    pub submitted: Instant,
    pub remaining_bytes: f64,
}

#[derive(Debug, Clone)]
pub(crate) struct PutMetaItem {
    pub key: String,
    pub pos: u32,
    pub parent: String,
    pub class: String,
}

#[derive(Debug, Clone)]
pub(crate) struct PutJob {
    pub job_id: u64,
    pub slots: Vec<i32>,
    pub keys: Vec<Vec<u8>>,
    pub meta: Vec<PutMetaItem>,
}

pub(crate) struct QueueState {
    pub reads: Vec<GetJob>,
    pub puts: VecDeque<PutJob>,
    pub active_jobs: usize,
}

#[derive(Default)]
pub(crate) struct ReportBuffer {
    pub access: Vec<String>,
    pub absent: Vec<AbsentReport>,
    pub corrupt: Vec<AbsentReport>,
    pub frontier: Vec<(Instant, FrontierReport)>,
}

pub(crate) struct ControlState {
    pub seq: u64,
    pub report_buf: ReportBuffer,
    pub pending_publishes: Vec<ObjMeta>,
    pub frontier_counts: HashMap<String, u32>,
    pub local_epoch: u64,
    pub read_enabled: bool,
    pub write_enabled: bool,
    pub fenced: bool,
    pub switch_read_ok: bool,
    pub switch_write_ok: bool,
    pub s3: Option<Arc<S3Store>>,
    pub kvcat: Option<Arc<KvcatClient>>,
    pub mac_key: Option<Vec<u8>>,
    pub catalog_down_start: Option<Instant>,
}

impl Default for ControlState {
    fn default() -> Self {
        Self {
            seq: 0,
            report_buf: ReportBuffer::default(),
            pending_publishes: Vec::new(),
            frontier_counts: HashMap::new(),
            local_epoch: 0,
            read_enabled: true,
            write_enabled: true,
            fenced: false,
            switch_read_ok: true,
            switch_write_ok: true,
            s3: None,
            kvcat: None,
            mac_key: None,
            catalog_down_start: None,
        }
    }
}

pub(crate) struct EngineInner {
    pub cfg: EngineConfig,
    pub ns: RwLock<NsInfo>,
    pub row_bytes: usize,
    pub presence: RwLock<Presence>,
    pub breaker: Mutex<Breaker>,
    pub ready: AtomicBool,
    pub miss_only: AtomicBool,
    pub slot_region: RwLock<Option<SlotRegion>>,
    pub queue: Mutex<QueueState>,
    pub completions: Mutex<VecDeque<CompletionData>>,
    pub released: Mutex<VecDeque<u64>>,
    pub budget: Mutex<Budget>,
    pub control: Mutex<ControlState>,
    pub metrics: EngineMetrics,
    pub closed: AtomicBool,
    pub started: AtomicBool,
    pub loops_started: AtomicBool,
    pub rt_handle: Mutex<Option<tokio::runtime::Handle>>,
    pub notify_dispatcher: tokio::sync::Notify,
    pub notify_job_done: tokio::sync::Notify,
    pub notify_budget: tokio::sync::Notify,
    pub get_sem: tokio::sync::Semaphore,
    pub put_sem: tokio::sync::Semaphore,
}

impl EngineInner {
    pub(crate) fn now_ms(&self) -> u64 {
        mono_now_ms()
    }

    pub(crate) fn current_ns_id(&self) -> String {
        self.ns.read().unwrap().ns_id.clone()
    }

    pub(crate) fn apply_snapshot(&self, snap: &Snapshot) {
        let filter = snap
            .filter
            .as_ref()
            .and_then(|s| Fuse16::from_snapshot(s).ok());
        self.presence
            .write()
            .unwrap()
            .apply_snapshot(snap.seq, filter, snap.keys);
        self.control.lock().unwrap().seq = snap.seq;
    }

    pub(crate) fn push_completion(&self, c: CompletionData) {
        self.completions.lock().unwrap().push_back(c);
        self.notify_dispatcher.notify_one();
    }

    pub(crate) fn queue_access(&self, key: &str) {
        self.control
            .lock()
            .unwrap()
            .report_buf
            .access
            .push(key.to_string());
    }

    pub(crate) fn queue_absent(&self, key: &str, reason: &str) {
        self.control
            .lock()
            .unwrap()
            .report_buf
            .absent
            .push(AbsentReport {
                key: key.to_string(),
                reason: reason.to_string(),
            });
    }

    pub(crate) fn queue_corrupt(&self, key: &str, reason: &str) {
        self.control
            .lock()
            .unwrap()
            .report_buf
            .corrupt
            .push(AbsentReport {
                key: key.to_string(),
                reason: reason.to_string(),
            });
    }

    pub(crate) fn mark_absent_key(&self, key: &str, reason: &str, corrupt: bool) {
        let seq = self.control.lock().unwrap().seq;
        self.presence
            .write()
            .unwrap()
            .mark_absent(key, seq, mono_now_ms());
        self.metrics.absent_ops.fetch_add(1, Ordering::Relaxed);
        if corrupt {
            self.queue_corrupt(key, reason);
        } else {
            self.queue_absent(key, reason);
        }
    }

    pub(crate) fn is_read_ready(&self) -> bool {
        if self.closed.load(Ordering::Relaxed)
            || !self.ready.load(Ordering::Relaxed)
            || self.miss_only.load(Ordering::Relaxed)
        {
            return false;
        }
        let ctrl = self.control.lock().unwrap();
        if ctrl.fenced || !ctrl.switch_read_ok || !ctrl.read_enabled {
            return false;
        }
        drop(ctrl);
        let now_s = mono_now_ms() as f64 / 1000.0;
        self.breaker.lock().unwrap().is_closed(now_s)
    }

    pub(crate) fn is_write_ready(&self) -> bool {
        if !self.is_read_ready() {
            return false;
        }
        let ctrl = self.control.lock().unwrap();
        if !ctrl.switch_write_ok || !ctrl.write_enabled {
            return false;
        }
        drop(ctrl);
        let now_ms = mono_now_ms();
        let mut b = self.budget.lock().unwrap();
        b.write_ready(now_ms)
    }

    pub(crate) fn stats_map(&self) -> BTreeMap<String, f64> {
        let now_ms = mono_now_ms();
        let now_s = now_ms as f64 / 1000.0;
        let ctrl = self.control.lock().unwrap();
        let lag = ctrl
            .catalog_down_start
            .map(|t| t.elapsed().as_secs_f64())
            .unwrap_or(0.0);
        let mut map = BTreeMap::new();
        let absent = self.presence.write().unwrap().absent_count(now_ms) as f64;
        let filter_keys = self.presence.read().unwrap().filter_keys() as f64;
        let breaker_state = self.breaker.lock().unwrap().state_code() as f64;
        let b = self.budget.lock().unwrap();
        map.insert("filter_keys".into(), filter_keys);
        map.insert("catalog_lag_seconds".into(), lag);
        map.insert("breaker_state".into(), breaker_state);
        map.insert("read_share_bytes_per_s".into(), b.b_share());
        map.insert(
            "write_share_bytes_per_s".into(),
            b.write_grant.unwrap_or(b.write_rate),
        );
        map.insert("absent_keys".into(), absent);
        map.insert(
            "fenced".into(),
            if ctrl.fenced || self.miss_only.load(Ordering::Relaxed) {
                1.0
            } else {
                0.0
            },
        );
        for (reason, count) in self.metrics.verify_fail_snapshot() {
            map.insert(format!("verify_fail:{reason}"), count as f64);
        }
        map.insert(
            "ready".into(),
            if self.ready.load(Ordering::Relaxed) {
                1.0
            } else {
                0.0
            },
        );
        let _ = now_s;
        map
    }
}

fn get_s3(inner: &Arc<EngineInner>) -> Result<Arc<S3Store>, String> {
    if let Some(s3) = inner.control.lock().unwrap().s3.clone() {
        return Ok(s3);
    }
    Err("s3 not initialized".into())
}

fn get_kvcat(inner: &Arc<EngineInner>) -> Result<Arc<KvcatClient>, String> {
    if let Some(k) = inner.control.lock().unwrap().kvcat.clone() {
        return Ok(k);
    }
    Err("kvcat not initialized".into())
}

#[derive(Debug, Deserialize)]
struct CredFile {
    access_key_id: String,
    secret_access_key: String,
    #[serde(default)]
    session_token: Option<String>,
}

fn load_credentials(cfg: &EngineConfig) -> Result<Credentials, String> {
    if let Some(path) = &cfg.credentials_file {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read credentials file: {e}"))?;
        let c: CredFile = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        return Ok(Credentials {
            access_key_id: c.access_key_id,
            secret_access_key: c.secret_access_key,
            session_token: c.session_token,
        });
    }
    let ak =
        std::env::var("AWS_ACCESS_KEY_ID").map_err(|_| "missing AWS_ACCESS_KEY_ID".to_string())?;
    let sk = std::env::var("AWS_SECRET_ACCESS_KEY")
        .map_err(|_| "missing AWS_SECRET_ACCESS_KEY".to_string())?;
    Ok(Credentials {
        access_key_id: ak,
        secret_access_key: sk,
        session_token: std::env::var("AWS_SESSION_TOKEN").ok(),
    })
}

async fn fetch_snapshot(
    inner: &Arc<EngineInner>,
    kvcat: &Arc<KvcatClient>,
    s3: &Arc<S3Store>,
) -> Result<Snapshot, String> {
    let ns_id = inner.current_ns_id();
    if let Ok(Ok(s)) =
        tokio::time::timeout(Duration::from_millis(200), kvcat.snapshot(&ns_id)).await
    {
        return Ok(s);
    }
    let key = format!("kvcat-meta/{ns_id}/snap-latest");
    let r = tokio::time::timeout(
        Duration::from_millis(inner.cfg.io.get_timeout_ms.min(2000)),
        s3.get("kvcat-meta", &key),
    )
    .await
    .map_err(|_| "s3 snapshot timeout".to_string())?
    .map_err(|e| e.to_string())?;
    if r.status != 200 {
        return Err(format!("snapshot unavailable (s3 status {})", r.status));
    }
    serde_json::from_slice::<Snapshot>(&r.body).map_err(|e| e.to_string())
}

async fn register_descriptor(
    inner: &Arc<EngineInner>,
    kvcat: &Arc<KvcatClient>,
    s3: &Arc<S3Store>,
) -> Result<(), String> {
    let ns = inner.ns.read().unwrap().clone();
    let descriptor = json!({
        "ns_id": ns.ns_id,
        "fmt": 1,
        "created_by": inner.cfg.instance_id,
        "created_at": amz_date_from_epoch(epoch_now()),
        "fields": ns.fields,
    });
    match tokio::time::timeout(
        Duration::from_millis(200),
        kvcat.register(&ns.ns_id, &inner.cfg.instance_id, &descriptor),
    )
    .await
    {
        Ok(Ok((200, _))) => {
            inner.miss_only.store(false, Ordering::Relaxed);
            return Ok(());
        }
        Ok(Ok((409, resp))) => {
            inner.miss_only.store(true, Ordering::Relaxed);
            eprintln!("kvs3-engine: descriptor mismatch fields {:?}", resp.fields);
            return Ok(());
        }
        Ok(Ok((status, _))) => return Err(format!("register status {status}")),
        _ => {}
    }
    // S3 fallback: _ns/<ns_id>.json in the model bucket.
    let key = format!("_ns/{}.json", ns.ns_id);
    let existing =
        tokio::time::timeout(Duration::from_millis(2000), s3.get(&inner.cfg.bucket, &key))
            .await
            .map_err(|_| "s3 register timeout".to_string())?
            .map_err(|e| e.to_string())?;
    if existing.status == 404 {
        let body = serde_json::to_vec(&descriptor).map_err(|e| e.to_string())?;
        let put = tokio::time::timeout(
            Duration::from_millis(inner.cfg.io.put_timeout_ms),
            s3.put(&inner.cfg.bucket, &key, &body, &BTreeMap::new()),
        )
        .await
        .map_err(|_| "s3 register put timeout".to_string())?
        .map_err(|e| e.to_string())?;
        if put.status != 200 {
            return Err(format!("s3 register status {}", put.status));
        }
        inner.miss_only.store(false, Ordering::Relaxed);
        Ok(())
    } else if existing.status == 200 {
        let existing_desc: Descriptor =
            serde_json::from_slice(&existing.body).map_err(|e| e.to_string())?;
        let our_desc = Descriptor {
            ns_id: ns.ns_id.clone(),
            fmt: 1,
            created_by: inner.cfg.instance_id.clone(),
            created_at: String::new(),
            fields: ns.fields.clone(),
        };
        let diff = our_desc.diff_fields(&existing_desc);
        if diff.is_empty() {
            inner.miss_only.store(false, Ordering::Relaxed);
        } else {
            inner.miss_only.store(true, Ordering::Relaxed);
            eprintln!("kvs3-engine: descriptor mismatch fields {:?}", diff);
        }
        Ok(())
    } else {
        Err(format!("s3 register get status {}", existing.status))
    }
}

async fn initial_init(inner: &Arc<EngineInner>) -> Result<(), String> {
    if inner.closed.load(Ordering::Relaxed) {
        return Err("closed".into());
    }
    let s3 = {
        let existing = inner.control.lock().unwrap().s3.clone();
        if let Some(s) = existing {
            s
        } else {
            let creds = load_credentials(&inner.cfg)?;
            let s = Arc::new(S3Store::new(
                inner.cfg.endpoints.clone(),
                &inner.cfg.bucket,
                &inner.cfg.region,
                creds,
            ));
            inner.control.lock().unwrap().s3 = Some(s.clone());
            s
        }
    };
    let kvcat = {
        let existing = inner.control.lock().unwrap().kvcat.clone();
        if let Some(k) = existing {
            k
        } else {
            let k = Arc::new(KvcatClient::new(&inner.cfg.catalog_url));
            inner.control.lock().unwrap().kvcat = Some(k.clone());
            k
        }
    };
    let snap = fetch_snapshot(inner, &kvcat, &s3).await?;
    inner.apply_snapshot(&snap);
    register_descriptor(inner, &kvcat, &s3).await?;
    inner.ready.store(true, Ordering::Relaxed);
    Ok(())
}

fn spawn_loops(inner: &Arc<EngineInner>) {
    if inner.loops_started.swap(true, Ordering::SeqCst) {
        return;
    }
    let h = inner.rt_handle.lock().unwrap().clone();
    let Some(handle) = h else {
        return;
    };
    let i1 = inner.clone();
    handle.spawn(async move {
        delta_loop(i1).await;
    });
    let i2 = inner.clone();
    handle.spawn(async move {
        heartbeat_loop(i2).await;
    });
    let i3 = inner.clone();
    handle.spawn(async move {
        report_loop(i3).await;
    });
    let i4 = inner.clone();
    handle.spawn(async move {
        switch_loop(i4).await;
    });
    let i5 = inner.clone();
    handle.spawn(async move {
        timer_loop(i5).await;
    });
}

async fn background_init(inner: Arc<EngineInner>) {
    let mut backoff = 1u64;
    loop {
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        match initial_init(&inner).await {
            Ok(()) => {
                spawn_loops(&inner);
                return;
            }
            Err(e) => {
                eprintln!("kvs3-engine: background init failed: {e}");
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(30);
            }
        }
    }
}

async fn delta_loop(inner: Arc<EngineInner>) {
    let mut interval = tokio::time::interval(Duration::from_millis(DELTA_POLL_MS));
    interval.tick().await;
    loop {
        interval.tick().await;
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        let Ok(kvcat) = get_kvcat(&inner) else {
            continue;
        };
        let Ok(s3) = get_s3(&inner) else {
            continue;
        };
        let ns_id = inner.current_ns_id();
        let seq = inner.control.lock().unwrap().seq;
        match kvcat.delta(&ns_id, seq).await {
            Ok(DeltaResult::Delta(d)) => {
                {
                    let mut p = inner.presence.write().unwrap();
                    for a in &d.adds {
                        p.apply_add(&a.key, d.seq);
                    }
                    for r in &d.removes {
                        p.apply_remove(r, d.seq);
                    }
                }
                inner.control.lock().unwrap().seq = d.seq;
                inner.control.lock().unwrap().catalog_down_start = None;
            }
            Ok(DeltaResult::TooFarBehind(_)) => {
                // 410: reload snapshot atomically; read_ready stays true during reload.
                if let Ok(snap) = fetch_snapshot(&inner, &kvcat, &s3).await {
                    inner.apply_snapshot(&snap);
                    inner.control.lock().unwrap().catalog_down_start = None;
                    eprintln!("kvs3-engine: catalog delta behind, snapshot reloaded");
                }
            }
            Err(_) => {
                let mut ctrl = inner.control.lock().unwrap();
                if ctrl.catalog_down_start.is_none() {
                    ctrl.catalog_down_start = Some(Instant::now());
                }
                if ctrl.catalog_down_start.unwrap().elapsed().as_secs() > CATALOG_DOWN_STOP_WRITE_S
                {
                    inner.budget.lock().unwrap().write_auto_stopped = true;
                }
            }
        }
    }
}

async fn heartbeat_loop(inner: Arc<EngineInner>) {
    let mut interval = tokio::time::interval(Duration::from_millis(HEARTBEAT_MS));
    interval.tick().await;
    loop {
        interval.tick().await;
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        let Ok(kvcat) = get_kvcat(&inner) else {
            continue;
        };
        let ns_id = inner.current_ns_id();
        let (seq, local_epoch, fenced_cfg) = {
            let ctrl = inner.control.lock().unwrap();
            (
                ctrl.seq,
                ctrl.local_epoch,
                inner.cfg.namespace.weights_epoch.starts_with("fenced"),
            )
        };
        let (read_demand, write_demand) = {
            let b = inner.budget.lock().unwrap();
            (b.read_demand_bytes_per_s(), b.static_write_rate)
        };
        let req = HeartbeatRequest {
            ns: ns_id.clone(),
            epoch: if fenced_cfg { Some(local_epoch) } else { None },
            read_demand_bytes_per_s: read_demand,
            write_demand_bytes_per_s: write_demand,
            read_weight: 1.0,
            write_weight: 1.0,
            applied_seq: seq,
        };
        match kvcat.heartbeat(&inner.cfg.instance_id, &req).await {
            Ok(r) => {
                let now_ms = mono_now_ms();
                inner.budget.lock().unwrap().on_heartbeat_ok(
                    r.read_grant_bytes_per_s,
                    r.write_grant_bytes_per_s,
                    r.write_enabled,
                    now_ms,
                );
                {
                    let mut ctrl = inner.control.lock().unwrap();
                    ctrl.read_enabled = r.read_enabled;
                    ctrl.write_enabled = r.write_enabled;
                    ctrl.catalog_down_start = None;
                }
                inner.budget.lock().unwrap().write_auto_stopped = false;
                if fenced_cfg && r.epoch != local_epoch {
                    let new_id = {
                        let mut ns = inner.ns.write().unwrap();
                        ns.recompute_for_epoch(r.epoch)
                    };
                    inner.control.lock().unwrap().local_epoch = r.epoch;
                    if let (Ok(s3), Ok(kvcat2)) = (get_s3(&inner), get_kvcat(&inner)) {
                        if register_descriptor(&inner, &kvcat2, &s3).await.is_ok() {
                            if let Ok(snap) = fetch_snapshot(&inner, &kvcat2, &s3).await {
                                inner.apply_snapshot(&snap);
                            }
                            inner.control.lock().unwrap().fenced = false;
                            eprintln!("kvs3-engine: epoch {} applied, new ns {}", r.epoch, new_id);
                        }
                    }
                }
            }
            Err(_) => {
                let now_ms = mono_now_ms();
                inner.budget.lock().unwrap().on_catalog_unreachable(now_ms);
                let mut ctrl = inner.control.lock().unwrap();
                if ctrl.catalog_down_start.is_none() {
                    ctrl.catalog_down_start = Some(Instant::now());
                }
                if ctrl.catalog_down_start.unwrap().elapsed().as_secs() > CATALOG_DOWN_STOP_WRITE_S
                {
                    drop(ctrl);
                    inner.budget.lock().unwrap().write_auto_stopped = true;
                }
            }
        }
    }
}

async fn report_loop(inner: Arc<EngineInner>) {
    let mut interval = tokio::time::interval(Duration::from_millis(1000));
    interval.tick().await;
    loop {
        interval.tick().await;
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        let Ok(kvcat) = get_kvcat(&inner) else {
            continue;
        };
        let ns_id = inner.current_ns_id();
        let (publishes, req) = {
            let mut ctrl = inner.control.lock().unwrap();
            let publishes = std::mem::take(&mut ctrl.pending_publishes);
            let buf = std::mem::take(&mut ctrl.report_buf);
            let frontier: Vec<FrontierReport> = buf
                .frontier
                .into_iter()
                .filter(|(at, _)| at.elapsed() <= Duration::from_secs(10))
                .map(|(_, f)| f)
                .collect();
            let req = ReportRequest {
                instance: inner.cfg.instance_id.clone(),
                applied_seq: ctrl.seq,
                access: buf.access,
                absent: buf.absent,
                corrupt: buf.corrupt,
                frontier,
            };
            (publishes, req)
        };
        if !publishes.is_empty()
            && kvcat
                .publish(&ns_id, &inner.cfg.instance_id, &publishes)
                .await
                .is_err()
        {
            inner
                .control
                .lock()
                .unwrap()
                .pending_publishes
                .extend(publishes);
        }
        if req.access.is_empty()
            && req.absent.is_empty()
            && req.corrupt.is_empty()
            && req.frontier.is_empty()
        {
            continue;
        }
        if let Ok(resp) = kvcat.report(&ns_id, &req).await {
            let mut ctrl = inner.control.lock().unwrap();
            for c in resp.frontier_counts {
                ctrl.frontier_counts.insert(c.key, c.count);
            }
        }
    }
}

async fn switch_loop(inner: Arc<EngineInner>) {
    let mut interval = tokio::time::interval(Duration::from_millis(SWITCH_POLL_MS));
    interval.tick().await;
    loop {
        interval.tick().await;
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        let (r, w) = flags::read_switch_file(Path::new(SWITCH_FILE));
        let mut ctrl = inner.control.lock().unwrap();
        ctrl.switch_read_ok = r;
        ctrl.switch_write_ok = w;
    }
}

async fn timer_loop(inner: Arc<EngineInner>) {
    let mut interval = tokio::time::interval(Duration::from_millis(1000));
    interval.tick().await;
    loop {
        interval.tick().await;
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        let now_ms = mono_now_ms();
        inner.budget.lock().unwrap().sample_tick(now_ms);
        let now_s = now_ms as f64 / 1000.0;
        let need_probe = {
            let mut b = inner.breaker.lock().unwrap();
            if b.state(now_s) == BreakerState::HalfOpen {
                b.allow_probe(now_s)
            } else {
                false
            }
        };
        if need_probe {
            let ok = if let Ok(s3) = get_s3(&inner) {
                let key = format!("_ns/{}.json", inner.current_ns_id());
                match tokio::time::timeout(
                    Duration::from_millis(2000),
                    s3.head(&inner.cfg.bucket, &key),
                )
                .await
                {
                    Ok(Ok(resp)) => resp.status == 200,
                    _ => false,
                }
            } else {
                false
            };
            let now_s2 = mono_now_ms() as f64 / 1000.0;
            inner.breaker.lock().unwrap().record_probe(now_s2, ok);
        }
    }
}

async fn dispatcher_loop(inner: Arc<EngineInner>) {
    loop {
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        let next: Option<Result<GetJob, PutJob>> = {
            let mut q = inner.queue.lock().unwrap();
            let now = Instant::now();
            let mut best: Option<(usize, f64)> = None;
            for (i, j) in q.reads.iter().enumerate() {
                let p = sched::priority(
                    j.remaining_bytes,
                    now.duration_since(j.submitted).as_secs_f64(),
                );
                if best.map(|(_, bp)| p < bp).unwrap_or(true) {
                    best = Some((i, p));
                }
            }
            if let Some((i, _)) = best {
                let job = q.reads.remove(i);
                q.active_jobs += 1;
                Some(Ok(job))
            } else if sched::should_start_write(0, q.puts.len()) {
                let job = q.puts.pop_front().unwrap();
                q.active_jobs += 1;
                Some(Err(job))
            } else {
                None
            }
        };
        match next {
            Some(Ok(job)) => {
                let inner2 = inner.clone();
                tokio::spawn(async move {
                    let comp = get::run_get_job(inner2.clone(), job).await;
                    inner2.push_completion(comp);
                    {
                        let mut q = inner2.queue.lock().unwrap();
                        q.active_jobs = q.active_jobs.saturating_sub(1);
                    }
                    inner2.notify_job_done.notify_waiters();
                    inner2.notify_dispatcher.notify_one();
                });
            }
            Some(Err(job)) => {
                let inner2 = inner.clone();
                tokio::spawn(async move {
                    let comp = put::run_put_job(inner2.clone(), job).await;
                    inner2.push_completion(comp);
                    {
                        let mut q = inner2.queue.lock().unwrap();
                        q.active_jobs = q.active_jobs.saturating_sub(1);
                    }
                    inner2.notify_job_done.notify_waiters();
                    inner2.notify_dispatcher.notify_one();
                });
            }
            None => {
                inner.notify_dispatcher.notified().await;
            }
        }
    }
}

#[pyclass]
#[derive(Clone)]
pub struct Completion {
    #[pyo3(get)]
    pub job_id: u64,
    #[pyo3(get)]
    pub ok: Vec<bool>,
    #[pyo3(get)]
    pub bytes: u64,
    #[pyo3(get)]
    pub seconds: f64,
    #[pyo3(get)]
    pub finished_at: f64,
    #[pyo3(get)]
    pub release_token: u64,
}

impl From<CompletionData> for Completion {
    fn from(c: CompletionData) -> Self {
        Self {
            job_id: c.job_id,
            ok: c.ok,
            bytes: c.bytes,
            seconds: c.seconds,
            finished_at: c.finished_at,
            release_token: c.release_token,
        }
    }
}

#[pyclass]
pub struct Engine {
    inner: Arc<EngineInner>,
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
}

impl Engine {
    fn parse_put_meta(meta: &str, n: usize) -> Result<Vec<PutMetaItem>, String> {
        let v: Value = serde_json::from_str(meta).map_err(|e| e.to_string())?;
        let arr = v.as_array().ok_or("meta must be a JSON array")?;
        if arr.len() != n {
            return Err(format!("meta length {} != keys length {n}", arr.len()));
        }
        let mut out = Vec::with_capacity(n);
        for item in arr {
            let key = item
                .get("key")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let pos = item.get("pos").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
            let parent = item
                .get("parent")
                .and_then(|x| x.as_str())
                .unwrap_or("-")
                .to_string();
            let class = item
                .get("class")
                .and_then(|x| x.as_str())
                .unwrap_or("auto")
                .to_string();
            out.push(PutMetaItem {
                key,
                pos,
                parent,
                class,
            });
        }
        Ok(out)
    }
}

#[pymethods]
impl Engine {
    #[new]
    fn new(cfg_json: &str, ns_json: &str, row_bytes: usize) -> PyResult<Self> {
        let cfg = EngineConfig::parse(cfg_json, row_bytes)
            .map_err(pyo3::exceptions::PyValueError::new_err)?;
        let ns = NsInfo::parse(ns_json).map_err(pyo3::exceptions::PyValueError::new_err)?;
        let mac_key = std::env::var("KVS3_MAC_KEY").ok().map(|s| s.into_bytes());
        let initial_epoch = 0u64;
        let inner = Arc::new(EngineInner {
            cfg: cfg.clone(),
            ns: RwLock::new(ns),
            row_bytes,
            presence: RwLock::new(Presence::new()),
            breaker: Mutex::new(Breaker::new(cfg.breaker.clone(), 0.0)),
            ready: AtomicBool::new(false),
            miss_only: AtomicBool::new(false),
            slot_region: RwLock::new(None),
            queue: Mutex::new(QueueState {
                reads: Vec::new(),
                puts: VecDeque::new(),
                active_jobs: 0,
            }),
            completions: Mutex::new(VecDeque::new()),
            released: Mutex::new(VecDeque::new()),
            budget: Mutex::new(Budget::new(&cfg, mono_now_ms())),
            control: Mutex::new(ControlState {
                local_epoch: initial_epoch,
                mac_key,
                ..Default::default()
            }),
            metrics: EngineMetrics::default(),
            closed: AtomicBool::new(false),
            started: AtomicBool::new(false),
            loops_started: AtomicBool::new(false),
            rt_handle: Mutex::new(None),
            notify_dispatcher: tokio::sync::Notify::new(),
            notify_job_done: tokio::sync::Notify::new(),
            notify_budget: tokio::sync::Notify::new(),
            get_sem: tokio::sync::Semaphore::new(cfg.io.max_inflight_reads.max(1)),
            put_sem: tokio::sync::Semaphore::new(cfg.io.max_inflight_puts.max(1)),
        });
        Ok(Self {
            inner,
            runtime: Mutex::new(None),
        })
    }

    fn start(&self, py: Python<'_>, region_addr: usize, rows: usize) -> PyResult<()> {
        let inner = self.inner.clone();
        let runtime_res: Result<(), String> = py.allow_threads(|| {
            if inner.started.load(Ordering::SeqCst) {
                return Ok(());
            }
            let mut rt_builder = tokio::runtime::Builder::new_multi_thread();
            rt_builder
                .worker_threads(inner.cfg.io.threads.max(1))
                .enable_all()
                .thread_name("kvs3-io");
            let rt = rt_builder.build().map_err(|e| e.to_string())?;
            let handle = rt.handle().clone();
            *inner.rt_handle.lock().unwrap() = Some(handle.clone());
            if let Ok(cpus) = match &inner.cfg.io.cpu_list {
                Some(spec) => numa::parse_cpu_list(spec),
                None => Err("none".into()),
            } {
                let _ = numa::bind_current_thread(&cpus);
            }
            let region = unsafe { SlotRegion::new(region_addr as *mut u8, rows, inner.row_bytes) };
            *inner.slot_region.write().unwrap() = Some(region);
            handle.spawn(dispatcher_loop(inner.clone()));
            if inner.cfg.startup_probe == "fail" {
                let res = handle.block_on(initial_init(&inner));
                if let Err(e) = res {
                    *inner.rt_handle.lock().unwrap() = None;
                    rt.shutdown_background();
                    return Err(e);
                }
                spawn_loops(&inner);
            } else {
                handle.spawn(background_init(inner.clone()));
            }
            *self.runtime.lock().unwrap() = Some(rt);
            inner.started.store(true, Ordering::SeqCst);
            Ok(())
        });
        runtime_res.map_err(pyo3::exceptions::PyRuntimeError::new_err)
    }

    fn read_ready(&self) -> bool {
        self.inner.is_read_ready()
    }

    fn write_ready(&self) -> bool {
        self.inner.is_write_ready()
    }

    fn maybe_present(&self, key: &[u8]) -> bool {
        let kid =
            key_id_from_offload(key).unwrap_or_else(|_| String::from_utf8_lossy(key).to_string());
        let now = mono_now_ms();
        self.inner
            .presence
            .write()
            .unwrap()
            .maybe_present(&kid, now)
    }

    fn maybe_present_for_write(&self, key: &[u8]) -> bool {
        let kid =
            key_id_from_offload(key).unwrap_or_else(|_| String::from_utf8_lossy(key).to_string());
        let now = mono_now_ms();
        self.inner
            .presence
            .write()
            .unwrap()
            .maybe_present_for_write(&kid, now)
    }

    fn is_absent(&self, key: &[u8]) -> bool {
        let kid =
            key_id_from_offload(key).unwrap_or_else(|_| String::from_utf8_lossy(key).to_string());
        let now = mono_now_ms();
        self.inner.presence.write().unwrap().is_absent(&kid, now)
    }

    fn contiguous_present(&self, keys: Vec<Vec<u8>>, start: usize) -> usize {
        let now = mono_now_ms();
        let mut p = self.inner.presence.write().unwrap();
        let mut count = 0;
        for k in keys.iter().skip(start) {
            let kid = match key_id_from_offload(k) {
                Ok(kid) => kid,
                Err(_) => break,
            };
            if !p.maybe_present(&kid, now) {
                break;
            }
            count += 1;
        }
        count
    }

    fn inflight_read_bytes(&self) -> u64 {
        self.inner.budget.lock().unwrap().inflight_read_bytes
    }

    fn inflight_write_bytes(&self) -> u64 {
        self.inner.budget.lock().unwrap().inflight_write_bytes
    }

    fn b_share_bytes_per_s(&self) -> f64 {
        self.inner.budget.lock().unwrap().b_share()
    }

    fn try_take_write_bytes(&self, bytes: u64) -> bool {
        self.inner
            .budget
            .lock()
            .unwrap()
            .try_take_write(bytes, mono_now_ms())
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_get(
        &self,
        job: u64,
        slots: Vec<i32>,
        keys: Vec<Vec<u8>>,
        pos: Vec<u32>,
        parents: Vec<Vec<u8>>,
        prio_bytes: u64,
        deadline_s: f64,
    ) -> PyResult<()> {
        if slots.len() != keys.len() {
            return Err(pyo3::exceptions::PyValueError::new_err(
                "slots and keys length mismatch",
            ));
        }
        let n = keys.len();
        let mut q = self.inner.queue.lock().unwrap();
        if q.reads.len() + q.puts.len() >= 1024 {
            let comp = CompletionData {
                job_id: job,
                ok: vec![false; n],
                bytes: 0,
                seconds: 0.0,
                finished_at: unix_secs_f64(),
                release_token: 0,
            };
            self.inner.push_completion(comp);
            return Ok(());
        }
        let deadline_secs = if deadline_s.is_finite() && deadline_s > 0.0 {
            deadline_s
        } else {
            self.inner.cfg.io.get_timeout_ms as f64 / 1000.0
        };
        let now = Instant::now();
        let total_bytes = if prio_bytes > 0 {
            prio_bytes as f64
        } else {
            (n * self.inner.row_bytes) as f64
        };
        let mut parents_full = Vec::with_capacity(n);
        for i in 0..n {
            parents_full.push(parents.get(i).cloned().unwrap_or_default());
        }
        let mut pos_full = Vec::with_capacity(n);
        for i in 0..n {
            pos_full.push(pos.get(i).copied().unwrap_or(0));
        }
        q.reads.push(GetJob {
            job_id: job,
            slots,
            keys,
            pos: pos_full,
            parents: parents_full,
            deadline: now + Duration::from_secs_f64(deadline_secs),
            submitted: now,
            remaining_bytes: total_bytes,
        });
        drop(q);
        self.inner.notify_dispatcher.notify_one();
        Ok(())
    }

    fn submit_put(
        &self,
        job: u64,
        slots: Vec<i32>,
        keys: Vec<Vec<u8>>,
        meta: &str,
    ) -> PyResult<()> {
        if slots.len() != keys.len() {
            return Err(pyo3::exceptions::PyValueError::new_err(
                "slots and keys length mismatch",
            ));
        }
        let meta_items = Self::parse_put_meta(meta, keys.len())
            .map_err(pyo3::exceptions::PyValueError::new_err)?;
        let n = keys.len();
        let pending_kids: Vec<String> = keys
            .iter()
            .map(|k| {
                key_id_from_offload(k).unwrap_or_else(|_| String::from_utf8_lossy(k).to_string())
            })
            .collect();
        let mut q = self.inner.queue.lock().unwrap();
        if q.reads.len() + q.puts.len() >= 1024 {
            let comp = CompletionData {
                job_id: job,
                ok: vec![false; n],
                bytes: 0,
                seconds: 0.0,
                finished_at: unix_secs_f64(),
                release_token: 0,
            };
            self.inner.push_completion(comp);
            return Ok(());
        }
        {
            let mut p = self.inner.presence.write().unwrap();
            for kid in &pending_kids {
                p.add_pending_write(kid);
            }
        }
        q.puts.push_back(PutJob {
            job_id: job,
            slots,
            keys,
            meta: meta_items,
        });
        drop(q);
        self.inner.notify_dispatcher.notify_one();
        Ok(())
    }

    fn poll(&self) -> Vec<Completion> {
        let mut q = self.inner.completions.lock().unwrap();
        q.drain(..).map(Completion::from).collect()
    }

    fn released_tokens(&self) -> Vec<u64> {
        let mut q = self.inner.released.lock().unwrap();
        q.drain(..).collect()
    }

    fn mark_absent(&self, keys: Vec<Vec<u8>>) {
        for key in &keys {
            let kid = key_id_from_offload(key)
                .unwrap_or_else(|_| String::from_utf8_lossy(key).to_string());
            self.inner.mark_absent_key(&kid, "404", false);
        }
    }

    fn verify_nonehash(&self, nh: &[u8]) {
        if nh.is_empty() {
            self.inner.miss_only.store(true, Ordering::Relaxed);
            return;
        }
        let fp = sha256_hex(nh);
        let mut ns = self.inner.ns.write().unwrap();
        match ns.none_hash_fp() {
            Some(existing) => {
                if existing != fp {
                    self.inner.miss_only.store(true, Ordering::Relaxed);
                }
            }
            None => ns.set_none_hash_fp(&fp),
        }
    }

    fn note_frontier(&self, keys: Vec<Vec<u8>>, req_tag: &str) {
        let mut ctrl = self.inner.control.lock().unwrap();
        for key in &keys {
            let kid = key_id_from_offload(key)
                .unwrap_or_else(|_| String::from_utf8_lossy(key).to_string());
            ctrl.report_buf.frontier.push((
                Instant::now(),
                FrontierReport {
                    key: kid,
                    req: req_tag.to_string(),
                },
            ));
        }
    }

    fn frontier_count(&self, key: &[u8]) -> u32 {
        let kid =
            key_id_from_offload(key).unwrap_or_else(|_| String::from_utf8_lossy(key).to_string());
        self.inner
            .control
            .lock()
            .unwrap()
            .frontier_counts
            .get(&kid)
            .copied()
            .unwrap_or(0)
    }

    fn drain(&self, py: Python<'_>, cancel_queued: bool) {
        let inner = self.inner.clone();
        py.allow_threads(move || {
            // Cancel queued (not yet started) jobs and report them as failed.
            if cancel_queued {
                let (reads, puts) = {
                    let mut q = inner.queue.lock().unwrap();
                    let reads = std::mem::take(&mut q.reads);
                    let puts = std::mem::take(&mut q.puts);
                    (reads, puts)
                };
                if !puts.is_empty() {
                    let mut p = inner.presence.write().unwrap();
                    for j in &puts {
                        for k in &j.keys {
                            if let Ok(kid) = key_id_from_offload(k) {
                                p.remove_pending_write(&kid);
                            }
                        }
                    }
                }
                for j in reads {
                    inner.push_completion(CompletionData {
                        job_id: j.job_id,
                        ok: vec![false; j.keys.len()],
                        bytes: 0,
                        seconds: 0.0,
                        finished_at: unix_secs_f64(),
                        release_token: 0,
                    });
                }
                for j in puts {
                    inner.push_completion(CompletionData {
                        job_id: j.job_id,
                        ok: vec![false; j.keys.len()],
                        bytes: 0,
                        seconds: 0.0,
                        finished_at: unix_secs_f64(),
                        release_token: 0,
                    });
                }
            }
            // Wait for active jobs, bounded by GET/PUT timeouts.
            let handle = inner.rt_handle.lock().unwrap().clone();
            if let Some(handle) = handle {
                let max_wait_ms =
                    inner.cfg.io.put_timeout_ms.max(inner.cfg.io.get_timeout_ms) + 1000;
                handle.block_on(async {
                    let deadline = Instant::now() + Duration::from_millis(max_wait_ms);
                    loop {
                        if inner.queue.lock().unwrap().active_jobs == 0 {
                            break;
                        }
                        if Instant::now() >= deadline {
                            break;
                        }
                        let _ = tokio::time::timeout(
                            Duration::from_millis(10),
                            inner.notify_job_done.notified(),
                        )
                        .await;
                    }
                });
            }
        });
    }

    fn await_releases(&self, py: Python<'_>) {
        let inner = self.inner.clone();
        py.allow_threads(move || {
            let _ = inner;
        });
    }

    fn fence(&self) {
        self.inner.control.lock().unwrap().fenced = true;
    }

    fn stats(&self, py: Python<'_>) -> PyResult<PyObject> {
        let dict = PyDict::new(py);
        for (k, v) in self.inner.stats_map() {
            dict.set_item(k, v)?;
        }
        Ok(dict.into())
    }

    fn current_ns_id(&self) -> String {
        self.inner.current_ns_id()
    }

    fn close(&self, py: Python<'_>) {
        let inner = self.inner.clone();
        py.allow_threads(move || {
            if inner.closed.swap(true, Ordering::SeqCst) {
                return;
            }
            let rt = self.runtime.lock().unwrap().take();
            if let Some(rt) = rt {
                rt.shutdown_background();
            }
        });
    }
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Engine>()?;
    m.add_class::<Completion>()?;
    Ok(())
}
