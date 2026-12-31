//! Boot orchestration and per-namespace load gates (CP-02).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;

use serde::Serialize;

use crate::state::{real_now_ms, KvcatState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Loading,
    Ready,
    ReadOnly(&'static str),
    Failed,
}

impl Gate {
    /// Numeric value exported as `ns_load_state{ns}`.
    pub fn metric_value(self) -> u64 {
        match self {
            Gate::Loading => 0,
            Gate::Ready => 1,
            Gate::ReadOnly(_) => 2,
            Gate::Failed => 3,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NsLoad {
    pub gate: Gate,
    pub truncated: Option<String>,
    pub attempts: u32,
    pub next_at_ms: u64,
    pub first_at_ms: u64,
}

impl NsLoad {
    pub fn loading(now_ms: u64) -> Self {
        Self {
            gate: Gate::Loading,
            truncated: None,
            attempts: 0,
            next_at_ms: 0,
            first_at_ms: now_ms,
        }
    }
}

pub struct Boot {
    pub listed: AtomicBool,
    pub epoch_ready: AtomicBool,
    pub ns: RwLock<HashMap<String, NsLoad>>,
}

impl Default for Boot {
    fn default() -> Self {
        Self::default_ready()
    }
}

impl Boot {
    /// Ready defaults for unit tests that construct KvcatState directly.
    pub fn default_ready() -> Self {
        Self {
            listed: AtomicBool::new(true),
            epoch_ready: AtomicBool::new(true),
            ns: RwLock::new(HashMap::new()),
        }
    }

    /// Reset the boot state at process start (listen-first orchestration).
    pub fn begin(&self) {
        self.listed.store(false, Ordering::SeqCst);
        self.epoch_ready.store(false, Ordering::SeqCst);
        self.ns.write().unwrap().clear();
    }

    pub fn set_listed(&self, v: bool) {
        self.listed.store(v, Ordering::SeqCst);
    }

    pub fn set_epoch_ready(&self, v: bool) {
        self.epoch_ready.store(v, Ordering::SeqCst);
    }

    pub fn epoch_ready(&self) -> bool {
        self.epoch_ready.load(Ordering::SeqCst)
    }

    pub fn put_ns(&self, ns: &str, load: NsLoad, stats: Option<&crate::state::NsStats>) {
        if let Some(s) = stats {
            s.ns_load_state
                .store(load.gate.metric_value(), Ordering::Relaxed);
        }
        self.ns.write().unwrap().insert(ns.to_string(), load);
    }

    pub fn gate_for(&self, ns: &str) -> Gate {
        if let Some(l) = self.ns.read().unwrap().get(ns) {
            return l.gate;
        }
        if self.listed.load(Ordering::SeqCst) {
            Gate::Ready
        } else {
            Gate::Loading
        }
    }

    /// Gate check for read routes (snapshot/delta/segmap): allowed in Ready
    /// and ReadOnly; 503 in Loading/Failed.
    pub fn check_read(&self, ns: &str) -> Result<(), (u16, &'static str)> {
        match self.gate_for(ns) {
            Gate::Ready | Gate::ReadOnly(_) => Ok(()),
            Gate::Loading => Err((503, "loading")),
            Gate::Failed => Err((503, "failed")),
        }
    }

    /// Gate check for write routes (claim/publish/register): 503 in Loading,
    /// Failed and ReadOnly.
    pub fn check_write(&self, ns: &str) -> Result<(), (u16, &'static str)> {
        match self.gate_for(ns) {
            Gate::Ready => Ok(()),
            Gate::Loading => Err((503, "loading")),
            Gate::ReadOnly(_) => Err((503, "read_only")),
            Gate::Failed => Err((503, "failed")),
        }
    }

    pub fn check_epoch(&self) -> Result<(), (u16, &'static str)> {
        if self.epoch_ready.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err((503, "epoch_unloaded"))
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ReadyBody {
    pub ready: bool,
    pub reasons: Vec<String>,
    pub degraded: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub holder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub writer_epoch: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub writes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buckets: Option<Vec<String>>,
}

use std::sync::Arc;
use std::time::Duration;

use crate::snapshot::{self, BootLoadErr, BootLoadOutcome};

async fn finish_loaded(state: &Arc<KvcatState>, ns: &str, outcome: BootLoadOutcome, now_ms: u64) {
    let seq = outcome.ns_state.seq;
    let objects = outcome.ns_state.present_count;
    let truncated = outcome.truncated.clone();
    let readonly_reason = outcome.readonly_reason.clone();
    let first_at = now_ms;
    {
        let mut map = state.namespaces.write().unwrap();
        map.insert(ns.to_string(), outcome.ns_state);
        state
            .metrics
            .namespaces
            .store(map.len() as u64, Ordering::Relaxed);
    }
    state.clear_ns_failed(ns);
    // Seq was rotated: force the next persist cycle to do a full write.
    state.forget_namespace_runtime(ns);
    state.allow_relaxed_snapshot(ns, now_ms.saturating_add(10_000));
    state.update_ns_stats(ns, objects, seq, 0, 0);
    state
        .ns_stat(ns)
        .ns_load_state
        .store(if truncated.is_some() { 2 } else { 1 }, Ordering::Relaxed);
    if truncated.is_some() {
        let mut load = NsLoad {
            gate: Gate::ReadOnly("truncated"),
            truncated,
            attempts: 1,
            next_at_ms: 0,
            first_at_ms: first_at,
        };
        state
            .boot
            .put_ns(ns, load.clone(), Some(&state.ns_stat(ns)));
        let mut backoff = 1u64;
        loop {
            let now = real_now_ms();
            let res = match snapshot::rewrite_v2_truncated(state, ns, now).await {
                Ok(()) => snapshot::persist_ns_full(state, ns, now).await,
                Err(e) => Err(e),
            };
            match res {
                Ok(()) => break,
                Err(e) => {
                    crate::logging::emit_auto(
                        "warn",
                        format!("ns_truncated_persist_retry ns={ns} err={e}"),
                    );
                    tokio::time::sleep(Duration::from_secs(backoff)).await;
                    backoff = (backoff * 2).min(30);
                }
            }
        }
        load.gate = Gate::Ready;
        state.boot.put_ns(ns, load, Some(&state.ns_stat(ns)));
    } else if let Some(reason) = readonly_reason {
        let load = NsLoad {
            gate: Gate::ReadOnly("frozen"),
            truncated: None,
            attempts: 1,
            next_at_ms: 0,
            first_at_ms: first_at,
        };
        crate::logging::emit_auto("warn", format!("ns_readonly ns={ns} reason={reason}"));
        state.boot.put_ns(ns, load, Some(&state.ns_stat(ns)));
    } else {
        // Build the first snapshot before transitioning to Ready (CP-02).
        let _ = state.refresh_snapshot_cache(ns, real_now_ms()).await;
        let load = NsLoad {
            gate: Gate::Ready,
            truncated: None,
            attempts: 1,
            next_at_ms: 0,
            first_at_ms: first_at,
        };
        state.boot.put_ns(ns, load, Some(&state.ns_stat(ns)));
    }
}

async fn load_ns_task(state: Arc<KvcatState>, ns: String, sem: Arc<tokio::sync::Semaphore>) {
    let mut backoff = 1u64;
    let mut attempts = 0u32;
    loop {
        attempts = attempts.saturating_add(1);
        let now = real_now_ms();
        let res = {
            let _permit = sem.acquire().await.unwrap();
            snapshot::load_ns_boot_once(&state, &ns, now, snapshot::WAL_RETRY_BUDGET).await
        };
        match res {
            Ok(outcome) => {
                finish_loaded(&state, &ns, outcome, now).await;
                return;
            }
            Err(BootLoadErr::Transient(e)) => {
                crate::logging::emit_auto(
                    "warn",
                    format!("ns_load_retry ns={ns} attempts={attempts} err={e}"),
                );
                let first_at = state
                    .boot
                    .ns
                    .read()
                    .unwrap()
                    .get(&ns)
                    .map(|l| l.first_at_ms)
                    .unwrap_or(now);
                let load = NsLoad {
                    gate: Gate::Loading,
                    truncated: None,
                    attempts,
                    next_at_ms: real_now_ms().saturating_add(backoff * 1000),
                    first_at_ms: first_at,
                };
                state.boot.put_ns(&ns, load, Some(&state.ns_stat(&ns)));
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(30);
            }
            Err(BootLoadErr::Failed(e)) => {
                crate::logging::emit_auto("error", format!("ns_load_failed ns={ns} err={e}"));
                state.mark_ns_failed(&ns, &e);
                let load = NsLoad {
                    gate: Gate::Failed,
                    truncated: None,
                    attempts,
                    next_at_ms: real_now_ms().saturating_add(60_000),
                    first_at_ms: real_now_ms(),
                };
                state.boot.put_ns(&ns, load, Some(&state.ns_stat(&ns)));
                let st2 = state.clone();
                let ns2 = ns.clone();
                let sem2 = sem.clone();
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        let now2 = real_now_ms();
                        let res = {
                            let _permit = sem2.acquire().await.unwrap();
                            snapshot::load_ns_boot_once(
                                &st2,
                                &ns2,
                                now2,
                                snapshot::WAL_RETRY_BUDGET,
                            )
                            .await
                        };
                        match res {
                            Ok(outcome) => {
                                finish_loaded(&st2, &ns2, outcome, now2).await;
                                break;
                            }
                            Err(BootLoadErr::Failed(e2)) => {
                                crate::logging::emit_auto(
                                    "error",
                                    format!("ns_load_failed ns={ns2} err={e2}"),
                                );
                                st2.mark_ns_failed(&ns2, &e2);
                            }
                            Err(BootLoadErr::Transient(e2)) => {
                                crate::logging::emit_auto(
                                    "warn",
                                    format!("ns_load_retry ns={ns2} err={e2}"),
                                );
                            }
                        }
                    }
                });
                return;
            }
        }
    }
}

/// Listen-first boot orchestration (CP-02 design 4): list metadata with
/// backoff, load namespaces in parallel (4 at a time), then load/init epoch.
pub async fn run_boot(state: Arc<KvcatState>) {
    state.boot.begin();
    let Some(store) = state.store.clone() else {
        state.boot.set_listed(true);
        state.boot.set_epoch_ready(true);
        return;
    };
    let mut backoff = 1u64;
    let namespaces = loop {
        match snapshot::list_persisted_namespaces_checked(
            &store,
            &state.cfg.kvcat_meta_bucket,
            &state.cfg.s3_bucket,
            state.cfg.s3_timeout_ms,
        )
        .await
        {
            Ok(ns) => break ns,
            Err(e) => {
                crate::logging::emit_auto("warn", format!("ns_load_retry list err={e}"));
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(30);
            }
        }
    };
    let now = real_now_ms();
    state.boot.set_listed(true);
    for ns in &namespaces {
        state
            .boot
            .put_ns(ns, NsLoad::loading(now), Some(&state.ns_stat(ns)));
    }
    crate::logging::emit_auto(
        "info",
        format!("kvcat listed {} persisted namespace(s)", namespaces.len()),
    );
    if let Err(e) = state.load_rules().await {
        crate::logging::emit_auto(
            "error",
            format!("kvs3-kvcat warning: RULES load failed: {e}"),
        );
    }
    let sem = Arc::new(tokio::sync::Semaphore::new(4));
    for ns in namespaces {
        let st = state.clone();
        let sem2 = sem.clone();
        tokio::spawn(async move {
            load_ns_task(st, ns, sem2).await;
        });
    }
    // Epoch: adopt an existing partition file immediately (even while other
    // namespaces still load); on 404 wait for all namespaces to finish and
    // refuse first-create while any is Failed.
    let mut epoch_backoff = 1u64;
    let mut warned_failed = false;
    loop {
        match state.try_load_epoch_if_present().await {
            Ok(Some(e)) => {
                let (_, gen) = state.epoch_info();
                crate::logging::emit_auto("info", format!("kvcat epoch {e} generation {gen}"));
                state.boot.set_epoch_ready(true);
                return;
            }
            Err(e) => {
                if e.contains("belongs to bucket") {
                    crate::logging::emit_auto("error", format!("epoch config error: {e}"));
                    std::process::exit(78);
                }
                crate::logging::emit_auto("error", format!("epoch load attempt failed: {e}"));
                tokio::time::sleep(Duration::from_secs(epoch_backoff)).await;
                epoch_backoff = (epoch_backoff * 2).min(30);
                continue;
            }
            Ok(None) => {}
        }
        let (any_loading, any_failed) = {
            let map = state.boot.ns.read().unwrap();
            (
                map.values().any(|l| matches!(l.gate, Gate::Loading)),
                map.values().any(|l| matches!(l.gate, Gate::Failed)),
            )
        };
        if any_loading {
            tokio::time::sleep(Duration::from_millis(250)).await;
            continue;
        }
        if any_failed {
            if !warned_failed {
                crate::logging::emit_auto(
                    "error",
                    "epoch first-create deferred: some namespace failed to load".to_string(),
                );
                warned_failed = true;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            continue;
        }
        match state.load_epoch().await {
            Ok(e) => {
                let (_, gen) = state.epoch_info();
                crate::logging::emit_auto("info", format!("kvcat epoch {e} generation {gen}"));
                state.boot.set_epoch_ready(true);
                return;
            }
            Err(e) => {
                if e.contains("belongs to bucket") {
                    crate::logging::emit_auto("error", format!("epoch config error: {e}"));
                    std::process::exit(78);
                }
                crate::logging::emit_auto("error", format!("epoch load attempt failed: {e}"));
                tokio::time::sleep(Duration::from_secs(epoch_backoff)).await;
                epoch_backoff = (epoch_backoff * 2).min(30);
            }
        }
    }
}

impl Boot {
    /// Compute /v1/readyz without taking the namespace directory lock.
    pub fn ready_status(&self, st: &KvcatState) -> ReadyBody {
        let now = real_now_ms();
        let mut reasons: Vec<String> = Vec::new();
        let mut degraded: Vec<String> = Vec::new();
        if !self.listed.load(Ordering::SeqCst) {
            reasons.push("loading".to_string());
        }
        if !self.epoch_ready.load(Ordering::SeqCst) {
            reasons.push("epoch_unloaded".to_string());
        }
        {
            let map = self.ns.read().unwrap();
            let mut all_bad = !map.is_empty();
            let mut entries: Vec<(&String, &NsLoad)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            for (name, load) in entries {
                match load.gate {
                    Gate::Loading => {
                        let age = now.saturating_sub(load.first_at_ms);
                        if age < 60_000 {
                            if !reasons.iter().any(|r| r == "loading") {
                                reasons.push("loading".to_string());
                            }
                            all_bad = false;
                        } else {
                            degraded.push(format!("ns_loading:{name}"));
                        }
                    }
                    Gate::Failed => {
                        degraded.push(format!("ns_failed:{name}"));
                    }
                    Gate::ReadOnly(_) => {
                        all_bad = false;
                    }
                    Gate::Ready => {
                        all_bad = false;
                    }
                }
                if let Some(_t) = &load.truncated {
                    degraded.push(format!("ns_truncated:{name}"));
                }
            }
            if all_bad && !map.is_empty() && !reasons.iter().any(|r| r == "loading") {
                reasons.push("loading".to_string());
            }
        }
        if st.cfg.unknown_feature_warnings() > 0 {
            degraded.push("config_unknown".to_string());
        }
        let lease_role = st.lease_state.role();
        match lease_role {
            crate::lease::Role::Loading => reasons.push("loading".to_string()),
            crate::lease::Role::Standby => reasons.push("standby".to_string()),
            crate::lease::Role::Suspended => reasons.push("lease_expired".to_string()),
            crate::lease::Role::Draining => reasons.push("draining".to_string()),
            crate::lease::Role::Active => {}
        }
        let fencing = st.fencing_mode.load(Ordering::Relaxed);
        let requires_fencing = st.cfg.parsed_features.ha
            || st.cfg.parsed_features.state_format != "v1"
            || crate::lease::LeaseMode::parse(&st.cfg.parsed_features.lease)
                != crate::lease::LeaseMode::Off;
        if requires_fencing {
            match fencing {
                1 => {}
                2 => degraded.push("fencing_degraded".to_string()),
                _ => degraded.push("fencing_unknown".to_string()),
            }
        }
        let gate = st.write_gate_bits();
        if gate & crate::state::WRITE_GATE_METER_USAGE != 0 {
            degraded.push("meter_usage".to_string());
        }
        if gate & crate::state::WRITE_GATE_METER_WRITE != 0 {
            degraded.push("meter_write".to_string());
        }
        // Persist stall: oldest unpersisted change age exceeds threshold.
        let persist_s = st.cfg.persist_interval_secs();
        let base_threshold = (persist_s.saturating_mul(1500)).max(45_000);
        {
            let tracks = st.persist_track.lock().unwrap();
            let mut names: Vec<&String> = tracks.keys().collect();
            names.sort();
            for ns in names {
                let t = tracks[ns];
                if t.oldest_dirty_ms == 0 {
                    continue;
                }
                let age = now.saturating_sub(t.oldest_dirty_ms);
                if age > base_threshold.saturating_add(t.full_elapsed_ms) {
                    reasons.push(format!("persist_stalled:{ns}"));
                }
            }
        }
        for (name, beat) in st.loops.iter() {
            if beat.stalled(now) {
                reasons.push(format!("loop_stalled:{name}"));
            }
        }
        reasons.sort();
        reasons.dedup();
        degraded.sort();
        degraded.dedup();
        let holder = st.lease_state.holder();
        let addr = st.lease_state.addr();
        ReadyBody {
            ready: reasons.is_empty(),
            reasons,
            degraded,
            role: Some(st.lease_state.role_name().to_string()),
            holder: if holder.is_empty() {
                None
            } else {
                Some(holder)
            },
            addr: if addr.is_empty() { None } else { Some(addr) },
            writer_epoch: Some(st.lease_state.epoch()),
            writes: Some(st.write_gate_bits() == 0),
            buckets: None,
        }
    }
}
