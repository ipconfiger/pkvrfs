//! Shared endpoint health set for engine and kvcat (DP-06, ADR-06).
//!
//! Failures without an answer belong to endpoint health; answers that are
//! errors belong to the breaker. States: Healthy, Suspect, Ejected. Ejection
//! requires simultaneous end-to-end silence so a saturated-but-live endpoint is
//! never mistaken for dead.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EpState {
    Healthy = 0,
    Suspect = 1,
    Ejected = 2,
}

impl EpState {
    fn from_u8(v: u8) -> Self {
        match v {
            0 => EpState::Healthy,
            1 => EpState::Suspect,
            _ => EpState::Ejected,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Off,
    Observe,
    On,
}

impl Mode {
    pub fn parse(s: &str) -> Self {
        match s {
            "on" => Mode::On,
            "observe" => Mode::Observe,
            _ => Mode::Off,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EpEvent {
    Ejected(usize),
    Recovered(usize),
    Congested(usize),
    AllDown,
    Usable,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProbeErr {
    Refused,
    NoReply,
}

#[async_trait]
pub trait Prober: Send + Sync {
    async fn probe(&self, authority: &str, get: bool) -> Result<u16, ProbeErr>;
}

/// Timing constants. Production uses `design()`; unit tests can shrink them.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub connect_timeout_ms: u64,
    pub probe_after_ms: u64,
    pub dead_after_ms: u64,
    pub probe_timeout_ms: u64,
    pub min_probe_gap_ms: u64,
    pub recovery_min_ms: u64,
    pub recovery_max_ms: u64,
    pub confirm_gap_ms: u64,
    pub connect_fail_limit: u32,
    pub server_err_limit: u32,
    pub nofb_limit: u32,
}

impl Timing {
    pub const fn design() -> Self {
        Self {
            connect_timeout_ms: 300,
            probe_after_ms: 100,
            dead_after_ms: 400,
            probe_timeout_ms: 350,
            min_probe_gap_ms: 400,
            recovery_min_ms: 1000,
            recovery_max_ms: 2000,
            confirm_gap_ms: 200,
            connect_fail_limit: 3,
            server_err_limit: 10,
            nofb_limit: 2,
        }
    }
}

/// One endpoint's health state. All transitions go through `cas`.
pub struct Endpoint {
    pub authority: Box<str>,
    state: AtomicU8,
    eject_gen: AtomicU32,
    inflight: AtomicU32,
    connect_fails: AtomicU32,
    server_errs: AtomicU32,
    last_rx_ms: AtomicU64,
    /// (consecutive no-first-byte count, timestamp of the first GET in streak)
    nofb: std::sync::Mutex<(u32, u64)>,
    probing: AtomicBool,
    recovering: AtomicBool,
    last_probe_ms: AtomicU64,
    recovery_ok: AtomicU32,
    next_recovery_ms: AtomicU64,
}

impl Endpoint {
    fn new(authority: &str) -> Self {
        Self {
            authority: authority.into(),
            state: AtomicU8::new(EpState::Healthy as u8),
            eject_gen: AtomicU32::new(0),
            inflight: AtomicU32::new(0),
            connect_fails: AtomicU32::new(0),
            server_errs: AtomicU32::new(0),
            last_rx_ms: AtomicU64::new(0),
            nofb: std::sync::Mutex::new((0, 0)),
            probing: AtomicBool::new(false),
            recovering: AtomicBool::new(false),
            last_probe_ms: AtomicU64::new(0),
            recovery_ok: AtomicU32::new(0),
            next_recovery_ms: AtomicU64::new(0),
        }
    }

    pub fn state(&self) -> EpState {
        EpState::from_u8(self.state.load(Ordering::Acquire))
    }

    pub fn is(&self, s: EpState) -> bool {
        self.state() == s
    }

    fn cas(&self, old: EpState, new: EpState) -> bool {
        self.state
            .compare_exchange(old as u8, new as u8, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn eject_gen(&self) -> u32 {
        self.eject_gen.load(Ordering::Acquire)
    }

    pub fn inflight(&self) -> u32 {
        self.inflight.load(Ordering::Acquire)
    }

    pub fn connect_fails(&self) -> u32 {
        self.connect_fails.load(Ordering::Relaxed)
    }

    pub fn server_errs(&self) -> u32 {
        self.server_errs.load(Ordering::Relaxed)
    }

    pub fn last_rx_ms(&self) -> u64 {
        self.last_rx_ms.load(Ordering::Relaxed)
    }

    fn reset_counts(&self) {
        self.connect_fails.store(0, Ordering::Relaxed);
        self.server_errs.store(0, Ordering::Relaxed);
        if let Ok(mut s) = self.nofb.lock() {
            *s = (0, 0);
        }
    }
}

pub type Hook = Box<dyn Fn(EpEvent) + Send + Sync>;

pub struct EndpointSet {
    eps: Box<[Endpoint]>,
    mode: Mode,
    rng: AtomicU64,
    prober: Arc<dyn Prober>,
    hook: Hook,
    pub timing: Timing,
    recovery_get: bool,
    all_down: AtomicBool,
    would_eject: AtomicU64,
    probe_total: AtomicU64,
    congested_total: AtomicU64,
    stop_recovery: AtomicBool,
    next_round_robin: AtomicUsize,
}

impl EndpointSet {
    pub fn new(endpoints: &[String], mode: Mode, prober: Arc<dyn Prober>, hook: Hook) -> Arc<Self> {
        Self::with_timing(endpoints, mode, prober, hook, Timing::design(), true)
    }

    pub fn with_timing(
        endpoints: &[String],
        mode: Mode,
        prober: Arc<dyn Prober>,
        hook: Hook,
        timing: Timing,
        recovery_get: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            eps: endpoints
                .iter()
                .map(|e| Endpoint::new(normalize_authority(e)))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            mode,
            rng: AtomicU64::new(0x9e37_79b9_7f4a_7c15),
            prober,
            hook,
            timing,
            recovery_get,
            all_down: AtomicBool::new(false),
            would_eject: AtomicU64::new(0),
            probe_total: AtomicU64::new(0),
            congested_total: AtomicU64::new(0),
            stop_recovery: AtomicBool::new(false),
            next_round_robin: AtomicUsize::new(0),
        })
    }

    pub fn len(&self) -> usize {
        self.eps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.eps.is_empty()
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn authority(&self, i: usize) -> &str {
        &self.eps[i].authority
    }

    pub fn state(&self, i: usize) -> EpState {
        self.eps[i].state()
    }

    pub fn states(&self) -> Vec<EpState> {
        self.eps.iter().map(|e| e.state()).collect()
    }

    pub fn would_eject(&self) -> u64 {
        self.would_eject.load(Ordering::Relaxed)
    }

    pub fn probe_total(&self) -> u64 {
        self.probe_total.load(Ordering::Relaxed)
    }

    pub fn congested_total(&self) -> u64 {
        self.congested_total.load(Ordering::Relaxed)
    }

    pub fn all_down(&self) -> bool {
        self.all_down.load(Ordering::Acquire)
    }

    /// Stop recovery tasks (engine/kvcat shutdown).
    pub fn shutdown(&self) {
        self.stop_recovery.store(true, Ordering::Release);
    }

    pub fn authority_list(&self) -> Vec<&str> {
        self.eps.iter().map(|e| e.authority.as_ref()).collect()
    }

    fn next_rand(&self) -> u64 {
        let mut x = self.rng.load(Ordering::Relaxed);
        loop {
            let next = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
            match self
                .rng
                .compare_exchange_weak(x, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => {
                    let mut z = next;
                    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                    return z ^ (z >> 31);
                }
                Err(c) => x = c,
            }
        }
    }

    fn round_robin(&self) -> usize {
        let i = self.next_round_robin.fetch_add(1, Ordering::Relaxed);
        i % self.eps.len().max(1)
    }

    fn in_state(&self, s: EpState) -> Vec<usize> {
        self.eps
            .iter()
            .enumerate()
            .filter(|(_, e)| e.state() == s)
            .map(|(i, _)| i)
            .collect()
    }

    fn lease(self: &Arc<Self>, idx: usize) -> EndpointLease {
        self.eps[idx].inflight.fetch_add(1, Ordering::AcqRel);
        EndpointLease {
            set: self.clone(),
            idx,
            gen: self.eps[idx].eject_gen(),
        }
    }

    /// Pick an endpoint. On returns None when every endpoint is ejected.
    pub fn pick(self: &Arc<Self>, avoid: Option<usize>) -> Option<EndpointLease> {
        if self.eps.is_empty() {
            return None;
        }
        if self.mode != Mode::On {
            return Some(self.lease(self.round_robin()));
        }
        let mut c = self.in_state(EpState::Healthy);
        if c.is_empty() {
            c = self.in_state(EpState::Suspect);
        }
        if c.is_empty() {
            return None;
        }
        if c.len() > 1 {
            if let Some(a) = avoid {
                let filtered: Vec<usize> = c.iter().copied().filter(|&i| i != a).collect();
                if !filtered.is_empty() {
                    c = filtered;
                }
            }
        }
        let i = match c.len() {
            0 => return None,
            1 => c[0],
            n => {
                let x = (self.next_rand() % n as u64) as usize;
                let mut y = (self.next_rand() % (n as u64 - 1)) as usize;
                if y >= x {
                    y += 1;
                }
                let (a, b) = (c[x], c[y]);
                if self.eps[a].inflight() <= self.eps[b].inflight() {
                    a
                } else {
                    b
                }
            }
        };
        Some(self.lease(i))
    }

    /// Pick a specific endpoint (probe/testing). None when out of range.
    pub fn lease_index(self: &Arc<Self>, i: usize) -> Option<EndpointLease> {
        (i < self.eps.len()).then(|| self.lease(i))
    }

    fn emit(&self, ev: EpEvent) {
        (self.hook)(ev);
    }

    fn update_all_down(&self, i: usize, s: EpState, ev: EpEvent) {
        let was = self.all_down.load(Ordering::Acquire);
        let now_all = self.eps.iter().all(|e| e.state() == EpState::Ejected);
        if now_all != was {
            self.all_down.store(now_all, Ordering::Release);
            if now_all {
                self.emit(EpEvent::AllDown);
            } else {
                self.emit(EpEvent::Usable);
            }
        }
        let _ = (i, s, ev);
    }

    fn eject(self: &Arc<Self>, i: usize, _reason: &'static str) {
        if self.mode == Mode::Off {
            return;
        }
        let e = &self.eps[i];
        if e.is(EpState::Ejected) {
            return;
        }
        if self.mode == Mode::Observe {
            self.would_eject.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if e.state
            .compare_exchange(
                e.state.load(Ordering::Acquire),
                EpState::Ejected as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return;
        }
        e.eject_gen.fetch_add(1, Ordering::AcqRel);
        e.recovery_ok.store(0, Ordering::Relaxed);
        e.probing.store(false, Ordering::Release);
        let now = now_ms();
        let jitter = (self.next_rand() % 41) as i64 - 20; // ±20%
        let base = self.timing.recovery_min_ms as i64;
        let delay = (base + base * jitter / 100).max(1) as u64;
        e.next_recovery_ms
            .store(now.saturating_add(delay), Ordering::Relaxed);
        self.emit(EpEvent::Ejected(i));
        self.update_all_down(i, EpState::Ejected, EpEvent::Ejected(i));
        self.ensure_recovery_task(i);
    }

    fn recover(&self, i: usize) -> bool {
        let e = &self.eps[i];
        if e.state() != EpState::Ejected {
            return false;
        }
        // Only the recovery path (or an explicit test hook) returns to Healthy.
        e.state.store(EpState::Healthy as u8, Ordering::Release);
        e.reset_counts();
        e.recovery_ok.store(0, Ordering::Relaxed);
        e.recovering.store(false, Ordering::Release);
        self.emit(EpEvent::Recovered(i));
        self.update_all_down(i, EpState::Healthy, EpEvent::Recovered(i));
        true
    }

    fn ensure_recovery_task(self: &Arc<Self>, i: usize) {
        let e = &self.eps[i];
        if e.recovering.swap(true, Ordering::AcqRel) {
            return;
        }
        let set = self.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move { set.recovery_loop(i).await });
            }
            Err(_) => {
                // No runtime (unit tests): tests drive on_recovery_probe directly.
                e.recovering.store(false, Ordering::Release);
            }
        }
    }

    async fn recovery_loop(self: Arc<Self>, i: usize) {
        let authority = self.eps[i].authority.to_string();
        let mut backoff = self.timing.recovery_min_ms;
        while !self.stop_recovery.load(Ordering::Acquire) {
            if self.eps[i].state() != EpState::Ejected {
                break;
            }
            let now = now_ms();
            let next = self.eps[i].next_recovery_ms.load(Ordering::Relaxed);
            if next > now {
                tokio::time::sleep(Duration::from_millis((next - now).min(100))).await;
                continue;
            }
            self.eps[i]
                .next_recovery_ms
                .store(now.saturating_add(50_000), Ordering::Relaxed);
            // First probe.
            let p = tokio::time::timeout(
                Duration::from_millis(self.timing.probe_timeout_ms),
                self.prober.probe(&authority, self.recovery_get),
            )
            .await;
            let ok = matches!(&p, Ok(Ok(code)) if recovery_code_ok(self.recovery_get, *code));
            if ok {
                tokio::time::sleep(Duration::from_millis(self.timing.confirm_gap_ms)).await;
                if self.stop_recovery.load(Ordering::Acquire) {
                    break;
                }
                let p2 = tokio::time::timeout(
                    Duration::from_millis(self.timing.probe_timeout_ms),
                    self.prober.probe(&authority, self.recovery_get),
                )
                .await;
                let ok2 = matches!(&p2, Ok(Ok(code)) if recovery_code_ok(self.recovery_get, *code));
                if ok2 {
                    self.recover(i);
                    break;
                }
            }
            // Failure: exponential backoff 1s -> 2s with ±20% jitter.
            let jitter = (self.next_rand() % 41) as i64 - 20;
            let base = backoff as i64;
            let delay = (base + base * jitter / 100).max(1) as u64;
            let now = now_ms();
            self.eps[i]
                .next_recovery_ms
                .store(now.saturating_add(delay), Ordering::Relaxed);
            backoff = (backoff * 2).min(self.timing.recovery_max_ms);
        }
        self.eps[i].recovering.store(false, Ordering::Release);
    }

    /// Test/driver hook for one recovery probe outcome. Returns true when the
    /// endpoint recovered (healthy).
    pub fn on_recovery_probe(self: &Arc<Self>, i: usize, ok: bool) -> bool {
        let e = &self.eps[i];
        if self.mode != Mode::On || e.state() != EpState::Ejected {
            return false;
        }
        if ok {
            let n = e.recovery_ok.fetch_add(1, Ordering::AcqRel) + 1;
            if n >= 2 {
                return self.recover(i);
            }
        } else {
            e.recovery_ok.store(0, Ordering::Relaxed);
        }
        false
    }

    /// A response arrived (any status) from endpoint `i`: liveness signal.
    pub fn on_rx(&self, i: usize, now: u64) {
        let e = &self.eps[i];
        e.last_rx_ms.store(now, Ordering::Relaxed);
        e.connect_fails.store(0, Ordering::Relaxed);
        if let Ok(mut s) = e.nofb.lock() {
            *s = (0, 0);
        }
        if self.mode == Mode::On {
            e.cas(EpState::Suspect, EpState::Healthy);
        }
    }

    /// Idle watchdog: called when one attempt has been silent for
    /// `probe_after_ms` (or immediately on RST/early FIN with urgent=true).
    pub fn on_idle(self: &Arc<Self>, i: usize, start: u64, now: u64, urgent: bool) {
        if self.mode == Mode::Off || i >= self.eps.len() {
            return;
        }
        let e = &self.eps[i];
        let since = e.last_rx_ms.load(Ordering::Relaxed).max(start);
        if !urgent && now.saturating_sub(since) < self.timing.probe_after_ms {
            return;
        }
        if e.is(EpState::Ejected) {
            return;
        }
        if now.saturating_sub(e.last_probe_ms.load(Ordering::Relaxed))
            < self.timing.min_probe_gap_ms
        {
            return;
        }
        if e.probing.swap(true, Ordering::AcqRel) {
            return;
        }
        e.last_probe_ms.store(now, Ordering::Relaxed);
        self.probe_total.fetch_add(1, Ordering::Relaxed);
        if self.mode == Mode::On {
            e.cas(EpState::Healthy, EpState::Suspect);
        }
        let set = self.clone();
        let handle = tokio::runtime::Handle::try_current();
        match handle {
            Ok(handle) => {
                handle.spawn(async move {
                    set.run_idle_probe(i, start, now).await;
                });
            }
            Err(_) => {
                // Unit tests without runtime: leave Suspect/Healthy untouched.
                e.probing.store(false, Ordering::Release);
            }
        }
    }

    async fn run_idle_probe(self: Arc<Self>, i: usize, start: u64, _now: u64) {
        let authority = self.eps[i].authority.to_string();
        let r = tokio::time::timeout(
            Duration::from_millis(self.timing.probe_timeout_ms),
            self.prober.probe(&authority, false),
        )
        .await
        .unwrap_or(Err(ProbeErr::NoReply));
        let e = &self.eps[i];
        let silent = || {
            let now = now_ms();
            now.saturating_sub(e.last_rx_ms.load(Ordering::Relaxed).max(start))
        };
        // Evaluate probes in both On and Observe: Observe still updates
        // would_eject/congested metrics (eject() only counts there), while
        // actual exclusion stays On-only (DP-06 observe parity).
        if self.mode != Mode::Off {
            match r {
                Ok(code) if code < 500 || code == 503 => {
                    e.cas(EpState::Suspect, EpState::Healthy);
                    if silent() >= self.timing.dead_after_ms {
                        self.congested_total.fetch_add(1, Ordering::Relaxed);
                        self.emit(EpEvent::Congested(i));
                    }
                }
                Err(ProbeErr::Refused) => self.eject(i, "connect"),
                _ => {
                    let left = self.timing.dead_after_ms.saturating_sub(silent());
                    if left > 0 {
                        tokio::time::sleep(Duration::from_millis(left)).await;
                    }
                    if silent() >= self.timing.dead_after_ms {
                        self.eject(i, "silent");
                    } else {
                        e.cas(EpState::Suspect, EpState::Healthy);
                    }
                }
            }
            // A probe must never overwrite a newer Ejected decision.
        }
        e.probing.store(false, Ordering::Release);
    }

    /// Connect attempt failure. A timeout only counts when the endpoint has
    /// also been silent for `dead_after_ms`; a refusal counts immediately.
    pub fn on_connect_fail(self: &Arc<Self>, i: usize, now: u64, refused: bool) {
        if self.mode == Mode::Off || i >= self.eps.len() {
            return;
        }
        let e = &self.eps[i];
        if !refused
            && now.saturating_sub(e.last_rx_ms.load(Ordering::Relaxed)) < self.timing.dead_after_ms
        {
            return;
        }
        let n = e.connect_fails.fetch_add(1, Ordering::AcqRel) + 1;
        if n >= self.timing.connect_fail_limit {
            self.eject(i, "connect");
        }
    }

    /// No first byte on a GET path. Called once by the ticker per endpoint the
    /// job used when it ended by no_first_byte/stopped/deadline, and once per
    /// attempt when a single GET waits out its first-byte cap.
    pub fn on_no_first_byte(self: &Arc<Self>, i: usize, first_sent: u64, now: u64) {
        if self.mode == Mode::Off || i >= self.eps.len() {
            return;
        }
        let e = &self.eps[i];
        let rx = e.last_rx_ms.load(Ordering::Relaxed);
        if rx >= first_sent {
            if let Ok(mut s) = e.nofb.lock() {
                *s = (0, 0);
            }
            return;
        }
        let dead = {
            let mut s = e.nofb.lock().unwrap_or_else(|p| p.into_inner());
            if s.0 == 0 || rx >= s.1 {
                *s = (0, first_sent);
            }
            s.0 += 1;
            s.0 >= self.timing.nofb_limit && now.saturating_sub(s.1) >= self.timing.dead_after_ms
        };
        if dead {
            self.eject(i, "silent");
        }
    }

    /// Record a response status on endpoint `i`. Consecutive 500/502/504
    /// (limit 10) eject; 503/429 are congestion signals only.
    pub fn on_status(self: &Arc<Self>, i: usize, status: u16, now: u64) {
        if self.mode == Mode::Off || i >= self.eps.len() {
            return;
        }
        let e = &self.eps[i];
        e.last_rx_ms.store(now, Ordering::Relaxed);
        // Any received HTTP response breaks a consecutive connect-failure
        // streak (DP-06: connect_fail_limit counts consecutive failures).
        e.connect_fails.store(0, Ordering::Relaxed);
        if let Ok(mut s) = e.nofb.lock() {
            *s = (0, 0);
        }
        if matches!(status, 500 | 502 | 504) {
            let n = e.server_errs.fetch_add(1, Ordering::AcqRel) + 1;
            if n >= self.timing.server_err_limit {
                self.eject(i, "server_error");
            }
        } else {
            e.server_errs.store(0, Ordering::Relaxed);
            e.cas(EpState::Suspect, EpState::Healthy);
            if status == 503 || status == 429 {
                self.congested_total.fetch_add(1, Ordering::Relaxed);
                self.emit(EpEvent::Congested(i));
            }
        }
    }

    /// Successful request on endpoint `i`.
    pub fn on_success(&self, i: usize, now: u64) {
        if i >= self.eps.len() {
            return;
        }
        let e = &self.eps[i];
        e.last_rx_ms.store(now, Ordering::Relaxed);
        e.reset_counts();
        if self.mode == Mode::On {
            e.cas(EpState::Suspect, EpState::Healthy);
        }
    }

    /// Per-endpoint connection pool clear callback is invoked through the hook
    /// on Ejected; the owner may also call `eject_gen` to detect a stale lease.
    #[cfg(test)]
    pub(crate) fn eps_inflight_for_test(&self, i: usize) -> u32 {
        self.eps[i].inflight()
    }

    #[cfg(test)]
    pub(crate) fn eject_gen_for_test(&self, i: usize) -> u32 {
        self.eps[i].eject_gen()
    }

    #[cfg(test)]
    pub(crate) fn eps_connect_fails_for_test(&self, i: usize) -> u32 {
        self.eps[i].connect_fails.load(Ordering::Relaxed)
    }

    pub fn index_of(&self, authority: &str) -> Option<usize> {
        let norm = normalize_authority(authority);
        self.eps.iter().position(|e| e.authority.as_ref() == norm)
    }
}

fn recovery_code_ok(get: bool, code: u16) -> bool {
    if get {
        code == 200
    } else {
        code == 200 || code == 404
    }
}

pub fn normalize_authority(endpoint: &str) -> &str {
    endpoint
        .trim_end_matches('/')
        .strip_prefix("http://")
        .unwrap_or_else(|| endpoint.trim_end_matches('/'))
}

fn now_ms() -> u64 {
    crate::clock::now_ms()
}

pub struct EndpointLease {
    set: Arc<EndpointSet>,
    idx: usize,
    gen: u32,
}

impl EndpointLease {
    pub fn index(&self) -> usize {
        self.idx
    }

    pub fn authority(&self) -> &str {
        &self.set.eps[self.idx].authority
    }

    pub fn set(&self) -> &Arc<EndpointSet> {
        &self.set
    }

    /// True when the endpoint was ejected after this lease was issued.
    pub fn gone(&self) -> bool {
        self.set.eps[self.idx].eject_gen() != self.gen
    }
}

impl Drop for EndpointLease {
    fn drop(&mut self) {
        self.set.eps[self.idx]
            .inflight
            .fetch_sub(1, Ordering::AcqRel);
    }
}

/// Simple prober opening a fresh TCP connection per probe.
pub struct TcpProber {
    pub connect_timeout: Duration,
}

#[async_trait]
impl Prober for TcpProber {
    async fn probe(&self, authority: &str, get: bool) -> Result<u16, ProbeErr> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let connect = tokio::net::TcpStream::connect(authority);
        let mut s = tokio::time::timeout(self.connect_timeout, connect)
            .await
            .map_err(|_| ProbeErr::NoReply)?
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::ConnectionRefused => ProbeErr::Refused,
                _ => ProbeErr::Refused,
            })?;
        let method = if get { "GET" } else { "HEAD" };
        let req = format!("{method} / HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
        if s.write_all(req.as_bytes()).await.is_err() {
            return Err(ProbeErr::NoReply);
        }
        let mut buf = [0u8; 512];
        let n = tokio::time::timeout(self.connect_timeout, s.read(&mut buf))
            .await
            .map_err(|_| ProbeErr::NoReply)?
            .map_err(|_| ProbeErr::NoReply)?;
        if n == 0 {
            return Err(ProbeErr::NoReply);
        }
        let text = String::from_utf8_lossy(&buf[..n]);
        let code = text
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse::<u16>().ok())
            .ok_or(ProbeErr::NoReply)?;
        Ok(code)
    }
}
