//! Writer lease, conditional-write probe and leased store (AV-02, AV-03).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use kvs3_common::s3::{
    CallOpts, CondPut, DeleteResult, GetObject, ListResult, ObjectStore, PutObjectResult,
    StoreError,
};
use serde::{Deserialize, Serialize};

/// Monotonic process clock in milliseconds (CLOCK_BOOTTIME on Linux so host
/// suspend time counts; falls back to CLOCK_MONOTONIC / wall clock).
pub fn boot_ms() -> u64 {
    #[cfg(target_os = "linux")]
    {
        let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
        if rc == 0 {
            return (ts.tv_sec as u64)
                .saturating_mul(1000)
                .saturating_add((ts.tv_nsec as u64) / 1_000_000);
        }
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn wall_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LeaseMode {
    #[default]
    Off,
    Warn,
    Enforce,
}

impl LeaseMode {
    pub fn parse(s: &str) -> Self {
        match s {
            "warn" => LeaseMode::Warn,
            "enforce" => LeaseMode::Enforce,
            _ => LeaseMode::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Loading = 0,
    Standby = 1,
    Active = 2,
    Suspended = 3,
    Draining = 4,
}

impl Role {
    fn from_u8(v: u8) -> Self {
        match v {
            0 => Role::Loading,
            1 => Role::Standby,
            3 => Role::Suspended,
            4 => Role::Draining,
            _ => Role::Active,
        }
    }
    fn to_u8(self) -> u8 {
        match self {
            Role::Loading => 0,
            Role::Standby => 1,
            Role::Active => 2,
            Role::Suspended => 3,
            Role::Draining => 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LeaseDoc {
    pub format: u16,
    pub writer_epoch: u64,
    pub holder: String,
    pub addr: String,
    pub renewed_at_ms: u64,
    pub nonce: String,
    pub state: String,
}

impl LeaseDoc {
    pub fn new(writer_epoch: u64, holder: String, addr: String, nonce: String) -> Self {
        Self {
            format: 1,
            writer_epoch,
            holder,
            addr,
            renewed_at_ms: wall_now_ms(),
            nonce,
            state: "active".into(),
        }
    }
}

pub fn lease_key(_meta_bucket: &str, bucket: &str) -> String {
    format!("kvcat-meta/{bucket}/LEASE")
}

pub fn probe_key(meta_bucket: &str, bucket: &str, nonce: &str) -> String {
    let _ = meta_bucket;
    format!("kvcat-meta/{bucket}/_probe/{nonce}")
}

/// Writer lease gate (AV-03). `Suspended` is derived from Active + expiry.
pub struct LeaseState {
    valid_until: AtomicU64,
    epoch: AtomicU64,
    base: AtomicU8,
    mode: LeaseMode,
    holder: std::sync::Mutex<String>,
    addr: std::sync::Mutex<String>,
    clock_override: AtomicU64,
    lost: std::sync::atomic::AtomicBool,
}

impl LeaseState {
    pub fn new(mode: LeaseMode, epoch: u64) -> Self {
        Self {
            valid_until: AtomicU64::new(0),
            epoch: AtomicU64::new(epoch),
            base: AtomicU8::new(Role::Loading.to_u8()),
            mode,
            holder: std::sync::Mutex::new(String::new()),
            addr: std::sync::Mutex::new(String::new()),
            clock_override: AtomicU64::new(u64::MAX),
            lost: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn mode(&self) -> LeaseMode {
        self.mode
    }

    pub fn set_holder(&self, holder: &str, addr: &str) {
        *self.holder.lock().unwrap() = holder.to_string();
        *self.addr.lock().unwrap() = addr.to_string();
    }

    pub fn holder(&self) -> String {
        self.holder.lock().unwrap().clone()
    }

    pub fn addr(&self) -> String {
        self.addr.lock().unwrap().clone()
    }

    pub fn role_name(&self) -> &'static str {
        match self.role() {
            Role::Loading => "loading",
            Role::Standby => "standby",
            Role::Active => "active",
            Role::Suspended => "suspended",
            Role::Draining => "draining",
        }
    }

    pub fn set_valid_until(&self, ms: u64) {
        self.valid_until.store(ms, Ordering::Release);
    }

    pub fn valid_until(&self) -> u64 {
        self.valid_until.load(Ordering::Acquire)
    }

    pub fn set_epoch(&self, epoch: u64) {
        self.epoch.store(epoch, Ordering::Release);
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    pub fn set_role(&self, role: Role) {
        self.base.store(role.to_u8(), Ordering::Release);
    }

    /// Override the clock for deterministic tests (`None` restores boot_ms).
    pub fn set_clock_ms(&self, ms: Option<u64>) {
        self.clock_override
            .store(ms.unwrap_or(u64::MAX), Ordering::Release);
    }

    pub fn now_ms(&self) -> u64 {
        let v = self.clock_override.load(Ordering::Acquire);
        if v == u64::MAX {
            boot_ms()
        } else {
            v
        }
    }

    pub fn mark_lost(&self) {
        self.lost.store(true, Ordering::Release);
    }

    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    pub fn valid(&self, margin_ms: u64) -> bool {
        self.now_ms().saturating_add(margin_ms) < self.valid_until.load(Ordering::Acquire)
    }

    /// Per-write gate. Only enforce blocks; off and warn always allow.
    pub fn check(&self, margin_ms: u64) -> Result<u64, StoreError> {
        if self.mode != LeaseMode::Enforce || self.valid(margin_ms) {
            Ok(self.epoch.load(Ordering::Relaxed))
        } else {
            Err(StoreError::NotWriter)
        }
    }

    /// Numeric role code exported as kvs3_kvcat_lease_state (Active=2).
    pub fn role_code(&self) -> u8 {
        self.role().to_u8()
    }

    /// Derived role for route gating and readyz.
    pub fn role(&self) -> Role {
        let base = Role::from_u8(self.base.load(Ordering::Acquire));
        if base == Role::Active && self.mode == LeaseMode::Enforce && !self.valid(0) {
            Role::Suspended
        } else {
            base
        }
    }
}

/// Store wrapper that rejects writes without a valid lease (AV-03).
#[derive(Clone)]
pub struct LeasedStore {
    pub raw: Arc<dyn ObjectStore>,
    pub lease: Arc<LeaseState>,
}

impl LeasedStore {
    pub fn new(raw: Arc<dyn ObjectStore>, lease: Arc<LeaseState>) -> Self {
        Self { raw, lease }
    }
}

#[async_trait]
impl ObjectStore for LeasedStore {
    async fn get(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError> {
        self.raw.get(bucket, key).await
    }
    async fn get_opts(
        &self,
        bucket: &str,
        key: &str,
        opts: &CallOpts,
    ) -> Result<GetObject, StoreError> {
        self.raw.get_opts(bucket, key, opts).await
    }
    async fn put(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
    ) -> Result<PutObjectResult, StoreError> {
        self.lease.check(0)?;
        self.raw.put(bucket, key, body, meta).await
    }
    async fn put_opts(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        opts: &CallOpts,
    ) -> Result<PutObjectResult, StoreError> {
        self.lease.check(0)?;
        self.raw.put_opts(bucket, key, body, meta, opts).await
    }
    async fn put_conditional(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        if_match: Option<&str>,
    ) -> Result<PutObjectResult, StoreError> {
        self.lease.check(0)?;
        self.raw
            .put_conditional(bucket, key, body, meta, if_match)
            .await
    }
    async fn put_if_match(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        etag: &str,
        opts: &CallOpts,
    ) -> Result<CondPut, StoreError> {
        self.lease.check(0)?;
        self.raw
            .put_if_match(bucket, key, body, meta, etag, opts)
            .await
    }
    async fn put_if_absent(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        opts: &CallOpts,
    ) -> Result<CondPut, StoreError> {
        self.lease.check(0)?;
        self.raw.put_if_absent(bucket, key, body, meta, opts).await
    }
    async fn head(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError> {
        self.raw.head(bucket, key).await
    }
    async fn delete_objects(
        &self,
        bucket: &str,
        keys: &[String],
    ) -> Result<DeleteResult, StoreError> {
        self.lease.check(2000)?;
        self.raw.delete_objects(bucket, keys).await
    }
    async fn list(
        &self,
        bucket: &str,
        prefix: Option<&str>,
        max_keys: Option<u32>,
        continuation_token: Option<&str>,
    ) -> Result<ListResult, StoreError> {
        self.raw
            .list(bucket, prefix, max_keys, continuation_token)
            .await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FencingStatus {
    Unknown = 0,
    Ok = 1,
    Degraded = 2,
}

impl FencingStatus {
    pub fn metric_value(self) -> u64 {
        self as u64
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FencingProbe {
    pub status: FencingStatus,
    pub step: &'static str,
    pub detail: String,
}

/// Startup policy for AV-02 fencing probe verdicts (C267).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FencingGate {
    /// Conditional writes verified.
    Allow,
    /// Degraded/Unknown but explicit single-node observe mode (lease=off/warn,
    /// v1 state) may continue with a warning.
    AllowObserve(String),
    /// Degraded/Unknown and the process must hold the local flock to serve.
    AllowFlocked(String),
    /// HA/v2 enabled or enforce mode cannot guarantee fencing: refuse startup.
    Refuse(String),
}

pub fn fencing_startup_gate(
    status: FencingStatus,
    lease_mode: LeaseMode,
    ha: bool,
    state_format: &str,
) -> FencingGate {
    match status {
        FencingStatus::Ok => FencingGate::Allow,
        FencingStatus::Degraded | FencingStatus::Unknown => {
            if ha || state_format != "v1" {
                return FencingGate::Refuse(format!(
                    "fencing probe {:?} with ha={} state_format={}; conditional writes are required for HA/v2",
                    status, ha, state_format
                ));
            }
            match lease_mode {
                LeaseMode::Off => FencingGate::AllowObserve(format!(
                    "fencing probe {:?}; continuing in single-node observe mode (lease=off)",
                    status
                )),
                LeaseMode::Warn => FencingGate::AllowObserve(format!(
                    "fencing probe {:?}; lease=warn continues with warnings",
                    status
                )),
                LeaseMode::Enforce => FencingGate::AllowFlocked(format!(
                    "fencing probe {:?}; lease=enforce requires local flock",
                    status
                )),
            }
        }
    }
}

fn transient(e: &StoreError) -> bool {
    matches!(
        e,
        StoreError::Timeout(_) | StoreError::Http(_) | StoreError::Uncertain(_)
    ) || matches!(e, StoreError::Status { status, .. } if *status >= 500)
}

/// Startup conditional-write self-check (AV-02), total budget 2 s.
///
/// Returns `Ok` only when create-once, wrong-ETag conflict and a 4-way race
/// all behave atomically. Unsupported or an unexpected success where a
/// conflict was required is `Degraded`; transient failures are `Unknown`
/// (caller keeps retrying and must not write).
pub async fn probe_fencing<S: ObjectStore + ?Sized>(
    store: &S,
    meta_bucket: &str,
    bucket: &str,
) -> FencingProbe {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let nonce = format!(
        "{:016x}",
        wall_now_ms().wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (std::process::id() as u64)
    );
    let key = probe_key(meta_bucket, bucket, &nonce);
    let opts = CallOpts {
        timeout: Some(Duration::from_millis(1500)),
        ..CallOpts::default()
    };
    let meta = BTreeMap::new();
    let fail = |step: &'static str, status: FencingStatus, detail: String| FencingProbe {
        status,
        step,
        detail,
    };
    let timed = tokio::time::timeout_at(deadline, async {
        let body1 = b"probe-one".to_vec();
        let e1 = match store
            .put_if_absent(meta_bucket, &key, &body1, &meta, &opts)
            .await
        {
            Ok(CondPut::Written { etag }) => etag,
            Ok(CondPut::Conflict) => {
                return fail("create", FencingStatus::Degraded, "expected create".into());
            }
            Ok(CondPut::Missing) => {
                return fail("create", FencingStatus::Unknown, "missing".into());
            }
            Err(StoreError::Unsupported(e)) => {
                return fail("create", FencingStatus::Degraded, e);
            }
            Err(e) if transient(&e) => {
                return fail("create", FencingStatus::Unknown, e.to_string());
            }
            Err(e) => return fail("create", FencingStatus::Degraded, e.to_string()),
        };
        // Second create must conflict.
        match store
            .put_if_absent(meta_bucket, &key, b"probe-two", &meta, &opts)
            .await
        {
            Ok(CondPut::Conflict) | Ok(CondPut::Missing) => {}
            Ok(CondPut::Written { .. }) => {
                return fail(
                    "create_again",
                    FencingStatus::Degraded,
                    "duplicate create succeeded".into(),
                );
            }
            Err(StoreError::Unsupported(e)) => {
                return fail("create_again", FencingStatus::Degraded, e);
            }
            Err(e) if transient(&e) => {
                return fail("create_again", FencingStatus::Unknown, e.to_string());
            }
            Err(e) => return fail("create_again", FencingStatus::Degraded, e.to_string()),
        }
        // Wrong ETag must conflict.
        match store
            .put_if_match(
                meta_bucket,
                &key,
                b"probe-wrong",
                &meta,
                "\"wrong-etag\"",
                &opts,
            )
            .await
        {
            Ok(CondPut::Conflict) | Ok(CondPut::Missing) => {}
            Ok(CondPut::Written { .. }) => {
                return fail(
                    "wrong_etag",
                    FencingStatus::Degraded,
                    "wrong etag succeeded".into(),
                );
            }
            Err(StoreError::Unsupported(e)) => {
                return fail("wrong_etag", FencingStatus::Degraded, e);
            }
            Err(e) if transient(&e) => {
                return fail("wrong_etag", FencingStatus::Unknown, e.to_string());
            }
            Err(e) => return fail("wrong_etag", FencingStatus::Degraded, e.to_string()),
        }
        // 4-way race on the same ETag with distinct contents.
        let bodies: [&[u8]; 4] = [b"race-a", b"race-b", b"race-c", b"race-d"];
        let futs = bodies
            .iter()
            .map(|b| store.put_if_match(meta_bucket, &key, b, &meta, &e1, &opts));
        let results = futures::future::join_all(futs).await;
        let mut winners: Vec<usize> = Vec::new();
        for (i, r) in results.into_iter().enumerate() {
            match r {
                Ok(CondPut::Written { .. }) => winners.push(i),
                Ok(CondPut::Conflict) | Ok(CondPut::Missing) => {}
                Err(StoreError::Unsupported(e)) => {
                    return fail("race", FencingStatus::Degraded, e);
                }
                Err(e) if transient(&e) => {
                    return fail("race", FencingStatus::Unknown, e.to_string());
                }
                Err(e) => return fail("race", FencingStatus::Degraded, e.to_string()),
            }
        }
        if winners.len() != 1 {
            return fail(
                "race",
                FencingStatus::Degraded,
                format!("winners={}", winners.len()),
            );
        }
        let winner = winners[0];
        let got = match store.get(meta_bucket, &key).await {
            Ok(g) if g.status == 200 => g.body,
            Ok(g) => {
                return fail(
                    "readback",
                    FencingStatus::Unknown,
                    format!("status {}", g.status),
                )
            }
            Err(e) if transient(&e) => {
                return fail("readback", FencingStatus::Unknown, e.to_string());
            }
            Err(e) => return fail("readback", FencingStatus::Degraded, e.to_string()),
        };
        if got != bodies[winner] {
            return fail(
                "readback",
                FencingStatus::Degraded,
                "readback differs from winner".into(),
            );
        }
        FencingProbe {
            status: FencingStatus::Ok,
            step: "done",
            detail: String::new(),
        }
    })
    .await;
    // Best-effort probe cleanup inside the same 2 s budget and via the
    // sanitized DeletableKey helper (CP-01, C267).
    let cleanup = async {
        if let Ok(nonce_num) = u64::from_str_radix(&nonce, 16) {
            let dk = kvs3_common::key::deletable_probe_key(bucket, nonce_num);
            let _ =
                crate::deleter::delete_on(store, Duration::from_millis(1500), meta_bucket, &[dk])
                    .await;
        }
    };
    let _ = tokio::time::timeout_at(deadline, cleanup).await;
    match timed {
        Ok(p) => p,
        Err(_) => FencingProbe {
            status: FencingStatus::Unknown,
            step: "timeout",
            detail: "probe budget exceeded".into(),
        },
    }
}

#[cfg(test)]
#[path = "tests/lease.rs"]
mod tests;

// ---------------------------------------------------------------------------
// Lease acquisition, renewal and flock fast path (AV-03 full)
// ---------------------------------------------------------------------------

use std::fs::OpenOptions;
use std::os::fd::AsRawFd;

pub const LEASE_RENEW_MS: u64 = 2_000;
pub const LEASE_TTL_MS: u64 = 5_000;
pub const LEASE_OBSERVE_MS: u64 = 1_000;
pub const LEASE_TAKEOVER_AFTER_MS: u64 = 6_000;

/// Generate a 16-hex-char random-ish process nonce.
pub fn gen_nonce() -> String {
    let mut seed =
        wall_now_ms().wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ ((std::process::id() as u64) << 32);
    let mut out = String::with_capacity(16);
    for _ in 0..4 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        out.push_str(&format!("{:04x}", (seed & 0xffff) as u16));
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcquireError {
    Standby,
    Retry(String),
    Unsupported,
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenewOutcome {
    Active,
    Retry,
    Lost(u64),
}

/// Cross-process flock fast path (`/run/kvcat/kvcat-{bucket}.lock`).
pub struct FlockFile {
    pub path: String,
    file: Option<std::fs::File>,
    held: bool,
}

impl FlockFile {
    pub fn open_path(path: &str) -> Result<Self, String> {
        if let Some(dir) = std::path::Path::new(path).parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let f = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
            .map_err(|e| format!("flock open {path}: {e}"))?;
        Ok(Self {
            path: path.to_string(),
            file: Some(f),
            held: false,
        })
    }

    pub fn default_for(bucket: &str) -> Option<Self> {
        let path = format!("/run/kvcat/kvcat-{bucket}.lock");
        Self::open_path(&path).ok()
    }

    /// Try to take the exclusive lock without blocking.
    pub fn try_lock(&mut self) -> bool {
        let Some(f) = &self.file else {
            return false;
        };
        let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            self.held = true;
            true
        } else {
            false
        }
    }

    pub fn release(&mut self) {
        if let Some(f) = &self.file {
            if self.held {
                unsafe {
                    libc::flock(f.as_raw_fd(), libc::LOCK_UN);
                }
            }
        }
        self.held = false;
    }

    pub fn read_nonce(&self) -> Option<String> {
        let text = std::fs::read_to_string(&self.path).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        v.get("nonce")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
    }

    pub fn write_contents(&self, nonce: &str, writer_epoch: u64) -> Result<(), String> {
        let body = serde_json::json!({"nonce": nonce, "writer_epoch": writer_epoch});
        std::fs::write(&self.path, serde_json::to_vec(&body).unwrap_or_default())
            .map_err(|e| format!("flock write {}: {e}", self.path))
    }

    pub fn is_held(&self) -> bool {
        self.held
    }
}

impl Drop for FlockFile {
    fn drop(&mut self) {
        self.release();
    }
}

/// A known lease observation (doc + quoted ETag).
async fn get_lease_doc(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    timeout: Duration,
) -> Result<Option<(LeaseDoc, String)>, StoreError> {
    let opts = CallOpts {
        timeout: Some(timeout),
        ..CallOpts::default()
    };
    let key = lease_key(meta_bucket, bucket);
    let resp = store.get_opts(meta_bucket, &key, &opts).await?;
    if resp.status == 404 {
        return Ok(None);
    }
    if resp.status != 200 {
        return Err(StoreError::Status {
            status: resp.status,
            code: String::from_utf8_lossy(&resp.body).to_string(),
        });
    }
    let doc: LeaseDoc = serde_json::from_slice(&resp.body)
        .map_err(|e| StoreError::Parse(format!("LEASE json: {e}")))?;
    let etag = resp
        .header("etag")
        .map(|s| s.to_string())
        .unwrap_or_default();
    Ok(Some((doc, etag)))
}

/// Lease acquisition/renewal client. One per process (or bucket in AV-08).
pub struct LeaseClient {
    pub store: Arc<dyn ObjectStore>,
    pub meta_bucket: String,
    pub bucket: String,
    pub holder: String,
    pub addr: String,
    pub nonce: String,
    pub lease: Arc<LeaseState>,
    pub etag: Option<String>,
    pub doc: Option<LeaseDoc>,
    pub seen_etag: Option<(String, u64)>,
    pub flock: Option<FlockFile>,
    pub call_timeout: Duration,
    pub took_over: bool,
    /// When true, acquiring the lease keeps Role::Loading until the caller
    /// finishes the authoritative reload+fence+persist (C132).
    pub deferred_activation: bool,
}

impl LeaseClient {
    pub fn new(
        store: Arc<dyn ObjectStore>,
        meta_bucket: &str,
        bucket: &str,
        holder: &str,
        addr: &str,
        lease: Arc<LeaseState>,
    ) -> Self {
        Self {
            store,
            meta_bucket: meta_bucket.to_string(),
            bucket: bucket.to_string(),
            holder: holder.to_string(),
            addr: addr.to_string(),
            nonce: gen_nonce(),
            lease,
            etag: None,
            doc: None,
            seen_etag: None,
            flock: FlockFile::default_for(bucket),
            call_timeout: Duration::from_millis(800),
            took_over: false,
            deferred_activation: false,
        }
    }

    pub fn with_deferred_activation(mut self) -> Self {
        self.deferred_activation = true;
        self
    }

    pub fn mark_active(&self) {
        self.lease.set_role(Role::Active);
    }

    pub fn with_flock_path(mut self, path: &str) -> Self {
        self.flock = FlockFile::open_path(path).ok();
        self
    }

    fn become_active(&mut self, doc: LeaseDoc, etag: String, sent_ms: u64) {
        self.etag = Some(etag);
        self.doc = Some(doc.clone());
        self.seen_etag = None;
        self.lease.set_epoch(doc.writer_epoch);
        self.lease
            .set_valid_until(sent_ms.saturating_add(LEASE_TTL_MS));
        self.lease.set_holder(&self.holder, &self.addr);
        self.lease.set_role(if self.deferred_activation {
            Role::Loading
        } else {
            Role::Active
        });
        if let Some(fl) = &mut self.flock {
            if !fl.is_held() {
                let _ = fl.try_lock();
            }
            let _ = fl.write_contents(&self.nonce, doc.writer_epoch);
        }
    }

    fn make_doc(&self, epoch: u64, renewed_at_ms: u64, state: &str) -> LeaseDoc {
        LeaseDoc {
            format: 1,
            writer_epoch: epoch,
            holder: self.holder.clone(),
            addr: self.addr.clone(),
            renewed_at_ms,
            nonce: self.nonce.clone(),
            state: state.to_string(),
        }
    }

    async fn conditional_put(
        &self,
        doc: &LeaseDoc,
        if_match: Option<&str>,
        timeout: Duration,
    ) -> Result<CondPut, StoreError> {
        let body = serde_json::to_vec(doc).unwrap_or_default();
        let meta = BTreeMap::new();
        let opts = CallOpts {
            timeout: Some(timeout),
            ..CallOpts::default()
        };
        let key = lease_key(&self.meta_bucket, &self.bucket);
        match if_match {
            Some(etag) => {
                self.store
                    .put_if_match(&self.meta_bucket, &key, &body, &meta, etag, &opts)
                    .await
            }
            None => {
                self.store
                    .put_if_absent(&self.meta_bucket, &key, &body, &meta, &opts)
                    .await
            }
        }
    }

    async fn try_takeover(&mut self, old_epoch: u64, etag: &str) -> Result<AcquireError, String> {
        let next_epoch = old_epoch.saturating_add(1).max(1);
        let sent = self.lease.now_ms();
        let wall = wall_now_ms().max(
            self.doc
                .as_ref()
                .map(|d| d.renewed_at_ms.saturating_add(1))
                .unwrap_or(1),
        );
        let doc = self.make_doc(next_epoch, wall, "active");
        match self
            .conditional_put(&doc, Some(etag), self.call_timeout)
            .await
        {
            Ok(CondPut::Written { etag }) => {
                self.become_active(doc, etag, sent);
                Ok(AcquireError::Standby) // caller checks role; replaced below
            }
            Ok(CondPut::Conflict) | Ok(CondPut::Missing) => {
                self.seen_etag = None;
                Ok(AcquireError::Retry("lease conflict".into()))
            }
            Err(StoreError::Unsupported(_)) => Ok(AcquireError::Unsupported),
            Err(e) => Ok(AcquireError::Retry(e.to_string())),
        }
    }

    /// Observe/acquire once. Returns `Ok(None)` when the lease was acquired,
    /// `Err(AcquireError::Standby)` while observing another holder.
    pub async fn acquire_once(&mut self) -> Result<Option<LeaseDoc>, AcquireError> {
        let obs = get_lease_doc(
            &self.store,
            &self.meta_bucket,
            &self.bucket,
            self.call_timeout,
        )
        .await;
        let now = self.lease.now_ms();
        let Some((doc, etag)) = (match obs {
            Ok(v) => v,
            Err(StoreError::Unsupported(_)) => return Err(AcquireError::Unsupported),
            Err(e) => return Err(AcquireError::Retry(e.to_string())),
        }) else {
            // 404: first create with epoch = current Unix seconds.
            self.took_over = false;
            let epoch = (wall_now_ms() / 1000).max(1);
            let d = self.make_doc(epoch, wall_now_ms().max(1), "active");
            let sent = self.lease.now_ms();
            match self.conditional_put(&d, None, self.call_timeout).await {
                Ok(CondPut::Written { etag }) => {
                    self.become_active(d.clone(), etag, sent);
                    return Ok(Some(d));
                }
                Ok(CondPut::Conflict) | Ok(CondPut::Missing) => {
                    return Err(AcquireError::Retry("create conflict".into()));
                }
                Err(StoreError::Unsupported(_)) => {
                    return Err(AcquireError::Unsupported);
                }
                Err(e) => return Err(AcquireError::Retry(e.to_string())),
            }
        };
        self.doc = Some(doc.clone());
        self.etag = Some(etag.clone());
        // released -> immediate takeover
        let released = doc.state == "released";
        let flock_same = if let Some(fl) = &mut self.flock {
            if !fl.is_held() {
                let _ = fl.try_lock();
            }
            fl.is_held() && fl.read_nonce().as_deref() == Some(doc.nonce.as_str())
        } else {
            false
        };
        if released || flock_same {
            self.took_over = true;
            // takeover returns Ok(doc) when acquired
            let next_epoch = doc.writer_epoch.saturating_add(1).max(1);
            let sent = self.lease.now_ms();
            let wall = wall_now_ms().max(doc.renewed_at_ms.saturating_add(1));
            let nd = self.make_doc(next_epoch, wall, "active");
            match self
                .conditional_put(&nd, Some(&etag), self.call_timeout)
                .await
            {
                Ok(CondPut::Written { etag }) => {
                    self.become_active(nd.clone(), etag, sent);
                    return Ok(Some(nd));
                }
                Ok(CondPut::Conflict) | Ok(CondPut::Missing) => {
                    self.seen_etag = None;
                    return Err(AcquireError::Retry("takeover conflict".into()));
                }
                Err(StoreError::Unsupported(_)) => {
                    return Err(AcquireError::Unsupported);
                }
                Err(e) => return Err(AcquireError::Retry(e.to_string())),
            }
        }
        // ETag stability 6 s rule.
        match &self.seen_etag {
            Some((seen, since)) if *seen == etag => {
                if now.saturating_sub(*since) >= LEASE_TAKEOVER_AFTER_MS {
                    self.took_over = true;
                    let next_epoch = doc.writer_epoch.saturating_add(1).max(1);
                    let sent = self.lease.now_ms();
                    let wall = wall_now_ms().max(doc.renewed_at_ms.saturating_add(1));
                    let nd = self.make_doc(next_epoch, wall, "active");
                    match self
                        .conditional_put(&nd, Some(&etag), self.call_timeout)
                        .await
                    {
                        Ok(CondPut::Written { etag }) => {
                            self.become_active(nd.clone(), etag, sent);
                            return Ok(Some(nd));
                        }
                        Ok(CondPut::Conflict) | Ok(CondPut::Missing) => {
                            self.seen_etag = None;
                            return Err(AcquireError::Retry("takeover conflict".into()));
                        }
                        Err(StoreError::Unsupported(_)) => {
                            return Err(AcquireError::Unsupported);
                        }
                        Err(e) => return Err(AcquireError::Retry(e.to_string())),
                    }
                }
            }
            _ => self.seen_etag = Some((etag, now)),
        }
        self.lease.set_role(Role::Standby);
        self.lease.set_holder(&doc.holder, &doc.addr);
        Err(AcquireError::Standby)
    }

    /// Renew the lease once (2 s cadence, 5 s TTL from send time).
    pub async fn renew_once(&mut self) -> RenewOutcome {
        let (Some(etag), Some(doc)) = (self.etag.clone(), self.doc.clone()) else {
            return RenewOutcome::Retry;
        };
        let epoch = doc.writer_epoch;
        let sent = self.lease.now_ms();
        let wall = wall_now_ms().max(doc.renewed_at_ms.saturating_add(1));
        let nd = self.make_doc(epoch, wall, "active");
        match self
            .conditional_put(&nd, Some(&etag), Duration::from_millis(1500))
            .await
        {
            Ok(CondPut::Written { etag }) => {
                self.doc = Some(nd);
                self.etag = Some(etag);
                self.lease
                    .set_valid_until(sent.saturating_add(LEASE_TTL_MS));
                RenewOutcome::Active
            }
            Ok(CondPut::Conflict) | Ok(CondPut::Missing) => {
                // Read back: if this is still our nonce/epoch the earlier
                // timed-out request took effect.
                match get_lease_doc(
                    &self.store,
                    &self.meta_bucket,
                    &self.bucket,
                    Duration::from_millis(800),
                )
                .await
                {
                    Ok(Some((cur, cur_etag)))
                        if cur.nonce == self.nonce
                            && cur.writer_epoch == epoch
                            && cur.state != "released" =>
                    {
                        self.doc = Some(cur);
                        self.etag = Some(cur_etag);
                        self.lease
                            .set_valid_until(sent.saturating_add(LEASE_TTL_MS));
                        RenewOutcome::Active
                    }
                    Ok(Some((cur, _))) => {
                        self.lease.mark_lost();
                        RenewOutcome::Lost(cur.writer_epoch)
                    }
                    Ok(None) => {
                        self.lease.mark_lost();
                        RenewOutcome::Lost(epoch)
                    }
                    Err(_) => RenewOutcome::Retry,
                }
            }
            Err(StoreError::Unsupported(_)) => RenewOutcome::Retry,
            Err(_) => RenewOutcome::Retry,
        }
    }

    /// Release the lease cleanly on shutdown (`state = "released"`).
    pub async fn release_once(&mut self) {
        let (Some(etag), Some(doc)) = (self.etag.clone(), self.doc.clone()) else {
            return;
        };
        let wall = wall_now_ms().max(doc.renewed_at_ms.saturating_add(1));
        let nd = self.make_doc(doc.writer_epoch, wall, "released");
        let _ = self
            .conditional_put(&nd, Some(&etag), Duration::from_millis(1500))
            .await;
        if let Some(fl) = &mut self.flock {
            fl.release();
        }
    }
}
