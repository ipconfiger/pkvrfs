//! Object-level read executor, stop rule and rate metering (DP-03, DP-04,
//! DP-05, DP-06, DP-08).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use futures::FutureExt;
use kvs3_common::key::{
    key_id_from_offload_into, object_key_from_offload, object_key_from_offload_into,
};
use kvs3_common::s3::endpoints::{EndpointSet, EpEvent, Hook, Mode, TcpProber};
use kvs3_common::s3::row_get::{GetFail, GetRowRequest, RowGetOpts, RowSink};
use kvs3_common::s3::GetSpec;
use kvs3_sync::job_state::{Edge, JobState};
use kvs3_sync::lock::Lock;
use kvs3_sync::PermitGate;
use tokio::sync::Notify;

use crate::config::EngineConfig;
use crate::slots::SlotGuard;
use crate::{
    complete, mono_now_ms, refresh_s3_credentials, sched, CompletionData, EngineInner, GetJob,
    JobKind, Outcome, FAIL_CANCELLED, FAIL_CONFIG, FAIL_CORRUPT, FAIL_LOCAL, FAIL_NOT_FOUND,
    FAIL_OK, FAIL_TRANSIENT,
};

pub(crate) const EXEC_BREAKER: u32 = 1;
pub(crate) const EXEC_EP_DOWN: u32 = 2;
pub(crate) const EXEC_DRAIN: u32 = 4;
pub(crate) const EXEC_CLOSED: u32 = 8;
pub(crate) const EXEC_FAILED: u32 = 16;
const NO_ISSUE: u32 = EXEC_BREAKER | EXEC_EP_DOWN | EXEC_CLOSED | EXEC_FAILED;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    None = 0,
    Stopped = 1,
    Infeasible = 2,
    NoFirstByte = 3,
    Deadline = 4,
    Drain = 5,
    Unhealthy = 6,
    RowFailed = 7,
    Closed = 8,
}

impl End {
    fn from_u8(v: u8) -> End {
        match v {
            1 => End::Stopped,
            2 => End::Infeasible,
            3 => End::NoFirstByte,
            4 => End::Deadline,
            5 => End::Drain,
            6 => End::Unhealthy,
            7 => End::RowFailed,
            8 => End::Closed,
            _ => End::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Act {
    Keep,
    Halt,
    Abort,
}

/// Read job plan computed once at submission (DP-04).
#[derive(Clone, Debug)]
pub(crate) struct JobPlan {
    a: f64,
    b: f64,
    row: f64,
    tpc: f64,
    h2d: f64,
    s0: f64,
    e: f64,
    pub t_rec: f64,
    pub hard: Duration,
    pub deadline_at: Instant,
    pub first_byte: Duration,
    pub window: Duration,
    pub min_rows: u32,
    pub linear: bool,
}

impl JobPlan {
    pub(crate) fn new(cfg: &EngineConfig, row_bytes: usize, job: &GetJob, read_stop: bool) -> Self {
        let rp = &cfg.read_policy;
        let n = job.len();
        let tpc = cfg.tokens_per_chunk.max(1) as f64;
        let a = rp.prefill_cost.a_s_per_tok.max(0.0);
        let b = rp.prefill_cost.b_s_per_tok2.max(0.0);
        let tp = if cfg.mla_single_copy {
            1.0
        } else {
            cfg.tp_size.max(1) as f64
        };
        let h2d = (rp.h2d_bytes_per_s_per_gpu * tp).max(1.0);
        let s0 = if n > 0 { job.pos[0] as f64 - tpc } else { 0.0 };
        let e = s0 + n as f64 * tpc;
        let linear = n <= 1
            || job
                .pos
                .windows(2)
                .all(|w| (w[1] as f64 - w[0] as f64 - tpc).abs() < 0.5);
        let mut plan = Self {
            a,
            b,
            row: row_bytes.max(1) as f64,
            tpc,
            h2d,
            s0,
            e,
            t_rec: 0.0,
            hard: Duration::from_millis(1),
            deadline_at: job.submitted,
            first_byte: Duration::from_millis(100),
            window: Duration::from_millis(200),
            min_rows: 0,
            linear,
        };
        plan.t_rec = plan.tail(0).max(0.0);
        let floor_s = rp.deadline_floor_ms as f64 / 1000.0;
        let cap_s = (rp.deadline_cap_ms as f64 / 1000.0).min(50.0);
        let hard_s = if read_stop {
            (2.0 * rp.deadline_beta * plan.t_rec)
                .max(floor_s)
                .min(cap_s)
        } else {
            job.deadline
                .saturating_duration_since(job.submitted)
                .as_secs_f64()
        };
        plan.hard = duration_safe(hard_s, cap_s);
        plan.deadline_at = job.submitted + plan.hard;
        let fb = (0.25 * plan.t_rec).clamp(0.1, 0.5);
        plan.first_byte = duration_safe(fb, 0.5);
        let wi = (0.05 * plan.t_rec).clamp(0.2, 1.0);
        plan.window = duration_safe(wi, 1.0);
        let mr = ((rp.min_load_tokens as f64) / tpc).ceil().max(0.0) as u32;
        plan.min_rows = (n as u32).min(mr);
        plan
    }

    /// Seconds to recompute rows [k, n) from scratch.
    pub(crate) fn tail(&self, k: u32) -> f64 {
        let s = self.s0 + k as f64 * self.tpc;
        if self.e <= s {
            return 0.0;
        }
        self.a * (self.e - s) + self.b * (self.e * self.e - s * s)
    }
}

pub(crate) fn duration_safe(secs: f64, fallback_s: f64) -> Duration {
    if !secs.is_finite() || secs <= 0.0 {
        return Duration::from_secs_f64(fallback_s.clamp(0.001, 50.0));
    }
    Duration::try_from_secs_f64(secs)
        .unwrap_or_else(|_| Duration::from_secs_f64(fallback_s.clamp(0.001, 50.0)))
}

/// Rate meter: 20 ms cells; only cells that received bytes count (DP-04).
pub(crate) struct RateMeter {
    cell_ms: u64,
    cells: [f64; 50],
    pos: usize,
    filled: bool,
    last_rx_ms: u64,
    started_ms: u64,
}

impl RateMeter {
    pub(crate) fn new(cell_ms: u64) -> Self {
        Self {
            cell_ms: cell_ms.max(1),
            cells: [0.0; 50],
            pos: 0,
            filled: false,
            last_rx_ms: 0,
            started_ms: 0,
        }
    }

    pub(crate) fn push(&mut self, now_ms: u64, bytes: u64, had_inflight: bool, permits_zero: bool) {
        if self.started_ms == 0 {
            self.started_ms = now_ms;
        }
        let v = if permits_zero || !had_inflight {
            0.0
        } else {
            bytes as f64
        };
        self.cells[self.pos] = v;
        self.pos = (self.pos + 1) % self.cells.len();
        self.filled = true;
        if bytes > 0 {
            self.last_rx_ms = now_ms;
        }
    }

    /// (B bytes/s, valid if >= 3 non-empty cells, gap since last rx seconds).
    pub(crate) fn rate(&self, now_ms: u64) -> (f64, bool, f64) {
        let mut sum = 0.0;
        let mut count = 0usize;
        for &c in &self.cells {
            if c > 0.0 {
                sum += c;
                count += 1;
            }
        }
        let cell_s = self.cell_ms as f64 / 1000.0;
        let b = if count > 0 {
            sum / (count as f64 * cell_s)
        } else {
            0.0
        };
        let gap = if self.last_rx_ms == 0 {
            0.0
        } else {
            now_ms.saturating_sub(self.last_rx_ms) as f64 / 1000.0
        };
        (b, count >= 3, gap)
    }

    pub(crate) fn last_rx_ms(&self) -> u64 {
        self.last_rx_ms
    }
}

pub(crate) struct View {
    pub k: u32,
    pub next: u32,
    pub n: u32,
    pub bad: u32,
    pub halted: bool,
    pub own_left: f64,
    pub max_left: f64,
    pub ahead: f64,
    pub others_inflight: f64,
    pub streams: f64,
    pub b: f64,
    pub gap: f64,
}

const SLACK_S: f64 = 0.020;

/// Stop/abort decision (ADR-03, pure function).
pub(crate) fn decide(p: &JobPlan, v: &View) -> Act {
    if !p.linear {
        return Act::Keep;
    }
    let cost = |ahead: f64, own: f64| (ahead + own) / v.b.max(1e-9) + own / p.h2d.max(1e-9);
    let unissued = if v.halted {
        0.0
    } else {
        (v.n.saturating_sub(v.next)) as f64 * p.row
    };
    let worth = p.tail(v.k)
        - if v.halted {
            p.tail(v.next.min(v.bad))
        } else {
            0.0
        };
    let finish = if unissued > 0.0 {
        cost(v.ahead, v.own_left + unissued)
    } else {
        (v.max_left * v.streams).min(v.others_inflight + v.own_left) / v.b.max(1e-9)
            + v.own_left / p.h2d.max(1e-9)
    };
    if v.gap + finish > 1.1 * worth + SLACK_S {
        return Act::Abort;
    }
    if unissued > 0.0 && cost(v.ahead, unissued) > 1.1 * p.tail(v.next) {
        return Act::Halt;
    }
    Act::Keep
}

pub(crate) struct AbortFlag {
    flag: AtomicBool,
    notify: Notify,
}

impl AbortFlag {
    fn new() -> Self {
        Self {
            flag: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }
    pub(crate) fn set(&self) {
        if !self.flag.swap(true, Ordering::AcqRel) {
            self.notify.notify_waiters();
        }
    }
    pub(crate) fn is_set(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }
    pub(crate) async fn wait(&self) {
        loop {
            let n = self.notify.notified();
            tokio::pin!(n);
            n.as_mut().enable();
            if self.flag.load(Ordering::Acquire) {
                return;
            }
            n.await;
        }
    }
}

pub(crate) struct ReadJob {
    pub spec: GetJob,
    pub ns: Arc<str>,
    pub plan: JobPlan,
    pub st: JobState,
    pub codes: Box<[AtomicU8]>,
    pub rx: AtomicU64,
    pub ok_rows: AtomicU32,
    pub retries: AtomicU32,
    pub retry_bytes: AtomicU64,
    pub retry_count: AtomicU32,
    pub bad: AtomicU32,
    pub k: AtomicU32,
    pub first_get_ms: AtomicU32,
    pub first_byte_ms: AtomicU32,
    /// Time this job spent limited below max_inflight_reads (permits/cwnd).
    pub blocked_ms: AtomicU64,
    pub end: AtomicU8,
    pub abort: AbortFlag,
    pub started: Mutex<Option<Instant>>,
    /// Packed (act as u8 << 16) | consecutive count.
    act: AtomicU32,
    pub submitted_ms: u64,
    /// Per-endpoint timestamp of the first GET sent by this job.
    ep_first: Mutex<Vec<u64>>,
    /// Per-endpoint flag when the single-attempt header watchdog already
    /// signaled on_no_first_byte for this job (avoid double counting).
    ep_nofb_reported: Mutex<Vec<bool>>,
}

impl ReadJob {
    pub(crate) fn new(spec: GetJob, ns: Arc<str>, plan: JobPlan, ep_len: usize) -> Self {
        let n = spec.len();
        let submitted_ms = mono_now_ms();
        let codes = (0..n)
            .map(|_| AtomicU8::new(FAIL_CANCELLED))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            spec,
            ns,
            plan,
            st: JobState::new(n),
            codes,
            rx: AtomicU64::new(0),
            ok_rows: AtomicU32::new(0),
            retries: AtomicU32::new(0),
            retry_bytes: AtomicU64::new(0),
            retry_count: AtomicU32::new(0),
            bad: AtomicU32::new(n as u32),
            k: AtomicU32::new(0),
            first_get_ms: AtomicU32::new(0),
            first_byte_ms: AtomicU32::new(0),
            blocked_ms: AtomicU64::new(0),
            end: AtomicU8::new(End::None as u8),
            abort: AbortFlag::new(),
            started: Mutex::new(None),
            act: AtomicU32::new(0),
            submitted_ms,
            ep_first: Mutex::new(vec![0u64; ep_len]),
            ep_nofb_reported: Mutex::new(vec![false; ep_len]),
        }
    }

    fn record_ep_first(&self, idx: usize, now: u64) {
        let mut v = self.ep_first.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        if idx >= v.len() {
            v.resize(idx + 1, 0);
        }
        if v[idx] == 0 {
            v[idx] = now.max(1);
        }
    }

    fn mark_nofb_reported(&self, idx: usize) {
        let mut v = self.ep_nofb_reported.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        if idx >= v.len() {
            v.resize(idx + 1, false);
        }
        v[idx] = true;
    }

    fn nofb_signals(&self) -> Vec<(usize, u64)> {
        let firsts = self.ep_first.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        let rep = self.ep_nofb_reported.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        firsts
            .iter()
            .enumerate()
            .filter_map(|(i, &t)| {
                if t != 0 && !rep.get(i).copied().unwrap_or(false) {
                    Some((i, t))
                } else {
                    None
                }
            })
            .collect()
    }

    pub(crate) fn len(&self) -> usize {
        self.spec.len()
    }

    pub(crate) fn end(&self) -> End {
        End::from_u8(self.end.load(Ordering::Acquire))
    }

    pub(crate) fn set_end(&self, why: End) -> bool {
        self.end
            .compare_exchange(
                End::None as u8,
                why as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// Remaining scheduling bytes (DP-04/DP-08): stopped jobs contribute only
    /// in-flight rows, ended/hard-aborted jobs contribute zero.
    pub(crate) fn remaining_bytes(&self) -> u64 {
        // Hard-aborted/ended jobs contribute zero; a halted job keeps only
        // its in-flight rows because halt() moved stop down to next.
        if self.abort.is_set() {
            return 0;
        }
        let w = self.st.word();
        let rows = w.stop.saturating_sub(w.done) as u64;
        rows.saturating_mul(self.plan.row as u64)
    }

    pub(crate) fn prio(&self, now: Instant) -> f64 {
        let rem = self.remaining_bytes() as f64;
        let wait = now
            .saturating_duration_since(self.spec.submitted)
            .as_secs_f64();
        sched::priority(rem, wait)
    }

    pub(crate) fn has_unissued(&self) -> bool {
        let w = self.st.word();
        w.next < w.stop
    }

    fn advance_k(&self) {
        let n = self.len() as u32;
        let mut k = self.k.load(Ordering::Relaxed);
        while k < n {
            let c = self.codes[k as usize].load(Ordering::Acquire);
            if c == FAIL_OK {
                k += 1;
            } else {
                break;
            }
        }
        self.k.store(k, Ordering::Relaxed);
    }

    fn to_completion(&self, started: Option<Instant>) -> CompletionData {
        let n = self.len();
        let mut ok = Vec::with_capacity(n);
        let mut codes = Vec::with_capacity(n);
        let mut ok_count = 0u64;
        for i in 0..n {
            let c = self.codes[i].load(Ordering::Acquire);
            ok.push(c == FAIL_OK);
            if c == FAIL_OK {
                ok_count += 1;
            }
            codes.push(c);
        }
        let all_ok = ok_count as usize == n;
        let end = self.end();
        let first_get = self.first_get_ms.load(Ordering::Relaxed) != 0;
        let hint = if all_ok {
            None
        } else {
            match end {
                End::Stopped => Some(Outcome::Stopped),
                End::Infeasible => Some(Outcome::Infeasible),
                End::NoFirstByte => Some(Outcome::NoFirstByte),
                End::Deadline => Some(if first_get {
                    Outcome::TransferTimeout
                } else {
                    Outcome::QueueExpired
                }),
                End::Drain | End::Unhealthy | End::Closed => Some(if ok_count > 0 {
                    Outcome::Partial
                } else {
                    Outcome::Cancelled
                }),
                End::RowFailed | End::None => None,
            }
        };
        let bytes = ok_count * self.spec_len_row();
        let mut c = complete(
            JobKind::Load,
            self.spec.job_id,
            self.spec.submitted,
            started,
            ok,
            codes,
            bytes,
            matches!(end, End::Deadline) && first_get,
            hint,
            0,
        );
        c.retries = self.retries.load(Ordering::Relaxed);
        c
    }

    fn spec_len_row(&self) -> u64 {
        // bytes = ok rows * row_bytes; row bytes is baked into plan.row
        self.plan.row as u64
    }
}

struct Core {
    ready: Vec<Arc<ReadJob>>,
    live: Vec<Arc<ReadJob>>,
}

#[derive(Default)]
struct HookState {
    ep_down: AtomicBool,
    congested_ms: AtomicU64,
    congested_count: AtomicU64,
}

fn record_event(h: &HookState, ev: EpEvent) {
    match ev {
        EpEvent::AllDown => h.ep_down.store(true, Ordering::Release),
        EpEvent::Usable => h.ep_down.store(false, Ordering::Release),
        EpEvent::Congested(_) => {
            h.congested_ms.store(mono_now_ms(), Ordering::Relaxed);
            h.congested_count.fetch_add(1, Ordering::Relaxed);
        }
        _ => {}
    }
}

#[derive(Default)]
struct OverloadState {
    window_start_ms: u64,
    total: u32,
    s503: u32,
}

pub(crate) struct ReadExec {
    core: Lock<Core>,
    owner: std::sync::OnceLock<std::sync::Weak<EngineInner>>,
    pub bits: AtomicU32,
    ready_len: AtomicUsize,
    active: AtomicUsize,
    pub rx_total: AtomicU64,
    /// Per-chunk received bytes fed to the DP-04 rate meter (not row
    /// completion totals).
    pub rx_chunk_total: AtomicU64,
    pub lanes: usize,
    wake: Notify,
    idle: Notify,
    live: Notify,
    pub gate: PermitGate,
    pub slots: SlotGuard,
    endpoints: RwLock<Arc<EndpointSet>>,
    hooks: Arc<HookState>,
    overload: Mutex<OverloadState>,
    window: Mutex<ReadWindow>,
    pub slot_conflict: AtomicU64,
    pub get_retries_total: Mutex<std::collections::HashMap<&'static str, u64>>,
    pub retry_denied: AtomicU64,
    pub would_eject: AtomicU64,
    pub probe_total: AtomicU64,
    pub congested_total: AtomicU64,
    pub slot_gate: AtomicBool,
    fleet_limit: AtomicU32,
}

/// Congestion window (DP-06): shrinks on 503/429/Congested, grows with backlog.
#[derive(Debug)]
pub(crate) struct ReadWindow {
    pub w: f32,
    pub max: f32,
    cut_ms: u64,
    grow_ms: u64,
}

impl ReadWindow {
    pub fn new(max: u32) -> Self {
        let m = max.max(1) as f32;
        Self {
            w: m,
            max: m,
            cut_ms: 0,
            grow_ms: 0,
        }
    }
    pub fn congested(&mut self, now: u64) {
        if now.saturating_sub(self.cut_ms) >= 200 {
            self.w = (self.w * 0.7).max(2.0).min(self.max);
            self.cut_ms = now;
        }
    }
    pub fn tick(&mut self, now: u64, busy: bool) {
        if busy && now.saturating_sub(self.cut_ms.max(self.grow_ms)) >= 200 {
            self.w = (self.w + 1.0).min(self.max);
            self.grow_ms = now;
        }
    }
}

impl ReadExec {
    pub(crate) fn new(cfg: &EngineConfig, feat: crate::config::Feat) -> Self {
        let hooks = Arc::new(HookState::default());
        let h2 = hooks.clone();
        let mode = if feat.endpoint_on {
            Mode::On
        } else if feat.endpoint_observe {
            Mode::Observe
        } else {
            Mode::Off
        };
        let prober = Arc::new(TcpProber {
            connect_timeout: Duration::from_millis(300),
        });
        // Fallback set until an S3Store installs and is adopted via
        // adopt_endpoints(); production v2 reads use the shared S3Store set.
        let endpoints = EndpointSet::new(
            &cfg.endpoints,
            mode,
            prober,
            Box::new(move |ev| record_event(&h2, ev)),
        );
        let lanes = cfg.io.max_inflight_reads.max(1);
        Self {
            core: Lock::new(Core {
                ready: Vec::new(),
                live: Vec::new(),
            }),
            owner: std::sync::OnceLock::new(),
            bits: AtomicU32::new(0),
            ready_len: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            rx_total: AtomicU64::new(0),
            rx_chunk_total: AtomicU64::new(0),
            lanes,
            wake: Notify::new(),
            idle: Notify::new(),
            live: Notify::new(),
            gate: PermitGate::new(lanes as u32),
            slots: SlotGuard::new(0),
            endpoints: RwLock::new(endpoints),
            hooks,
            overload: Mutex::new(OverloadState::default()),
            window: Mutex::new(ReadWindow::new(lanes as u32)),
            slot_conflict: AtomicU64::new(0),
            get_retries_total: Mutex::new(std::collections::HashMap::new()),
            retry_denied: AtomicU64::new(0),
            would_eject: AtomicU64::new(0),
            probe_total: AtomicU64::new(0),
            congested_total: AtomicU64::new(0),
            slot_gate: AtomicBool::new(true),
            fleet_limit: AtomicU32::new(lanes as u32),
        }
    }

    pub(crate) fn endpoints(&self) -> Arc<EndpointSet> {
        self.endpoints
            .read()
            .unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            })
            .clone()
    }

    /// Reset live/ready/active state after a failed start so a retry starts
    /// from a clean executor (AV06-E5).
    pub(crate) fn reset_state(&self) {
        let mut c = self.core.lock();
        c.ready.clear();
        c.live.clear();
        self.ready_len.store(0, Ordering::Release);
        self.active.store(0, Ordering::Release);
    }

    pub(crate) fn set_owner(&self, inner: &Arc<EngineInner>) {
        let _ = self.owner.set(Arc::downgrade(inner));
    }

    /// Event hook forwarding EndpointSet events to the read executor state.
    /// AllDown/Usable update EXEC_EP_DOWN under the core lock and snapshot/end
    /// live jobs so submit cannot race past an all-endpoints-down transition.
    pub(crate) fn event_hook(self: &Arc<Self>) -> Hook {
        let h = self.hooks.clone();
        let ex = self.clone();
        Box::new(move |ev| {
            record_event(&h, ev);
            match ev {
                EpEvent::AllDown => ex.handle_ep_down(true),
                EpEvent::Usable => ex.handle_ep_down(false),
                _ => {}
            }
        })
    }

    fn handle_ep_down(self: &Arc<Self>, down: bool) {
        let live = {
            let c = self.core.lock();
            if down {
                self.bits.fetch_or(EXEC_EP_DOWN, Ordering::AcqRel);
                c.live.clone()
            } else {
                self.bits.fetch_and(!EXEC_EP_DOWN, Ordering::AcqRel);
                Vec::new()
            }
        };
        if down {
            self.wake.notify_waiters();
            self.live.notify_waiters();
            if let Some(inner) = self.owner.get().and_then(|w| w.upgrade()) {
                for j in live {
                    self.end_job(&inner, &j, End::Unhealthy, true);
                }
            }
        } else {
            self.wake.notify_waiters();
            self.live.notify_waiters();
        }
    }

    /// Use the S3Store's shared DP-06 EndpointSet for v2 read leases.
    pub(crate) fn adopt_endpoints(&self, set: Arc<EndpointSet>) {
        *self.endpoints.write().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        }) = set;
        self.wake.notify_waiters();
    }

    /// Apply the fleet GET permit limit from heartbeat (DP-07). The effective
    /// lane cap becomes min(congestion window, fleet limit).
    pub(crate) fn set_fleet_limit(&self, limit: u32) {
        self.fleet_limit.store(limit, Ordering::Release);
    }

    pub(crate) fn fleet_limit(&self) -> u32 {
        self.fleet_limit.load(Ordering::Acquire)
    }

    pub(crate) fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn set_active_for_test(&self, n: usize) {
        self.active.store(n, Ordering::Release);
    }

    pub(crate) fn live_snapshot(&self) -> Vec<Arc<ReadJob>> {
        self.core.lock().live.clone()
    }

    pub(crate) fn set_bit(&self, bit: u32) {
        let mut c = self.core.lock();
        self.bits.fetch_or(bit, Ordering::AcqRel);
        let _ = &mut *c;
        drop(c);
        if bit & (EXEC_EP_DOWN | EXEC_BREAKER | EXEC_FAILED) != 0 {
            self.wake.notify_waiters();
        }
        self.live.notify_waiters();
    }

    pub(crate) fn clear_bit(&self, bit: u32) {
        let mut c = self.core.lock();
        self.bits.fetch_and(!bit, Ordering::AcqRel);
        let _ = &mut *c;
        drop(c);
        self.wake.notify_waiters();
        self.live.notify_waiters();
    }

    pub(crate) fn bit_set(&self, bit: u32) -> bool {
        self.bits.load(Ordering::Acquire) & bit != 0
    }

    /// Lock-free FAILED marking for the poison hook: the hook may run while
    /// the poisoned lock (including core) is still held, so never lock here.
    pub(crate) fn mark_failed_poison(&self) {
        self.bits.fetch_or(EXEC_FAILED, Ordering::AcqRel);
        self.wake.notify_waiters();
        self.live.notify_waiters();
    }

    pub(crate) fn submit(self: &Arc<Self>, inner: &Arc<EngineInner>, job: GetJob) {
        let n = job.len();
        if n > u16::MAX as usize {
            inner.record_config_error("load job > 65535 rows");
            self.refuse(inner, job, FAIL_CONFIG);
            return;
        }
        let plan = JobPlan::new(&inner.cfg, inner.row_bytes, &job, inner.feat.read_stop);
        let ns: Arc<str> = inner.current_ns_id().into();
        if n == 0 {
            let comp = complete(
                JobKind::Load,
                job.job_id,
                job.submitted,
                None,
                Vec::new(),
                Vec::new(),
                0,
                false,
                None,
                0,
            );
            inner.push_completion(comp);
            return;
        }
        if let Err(e) = self.slots.acquire_all(&job.slots) {
            if e == crate::slots::SlotGuardError::Conflict {
                self.slot_conflict.fetch_add(1, Ordering::Relaxed);
            }
            self.refuse(inner, job, FAIL_LOCAL);
            return;
        }
        let ep_len = self.endpoints().len();
        let rj = Arc::new(ReadJob::new(job, ns, plan, ep_len));
        // DP-04 §4: check feasibility once at submit (before any GET).
        if !self.feasible_at_submit(inner, &rj) {
            rj.set_end(End::Infeasible);
            self.finish(inner, &rj);
            return;
        }
        {
            let mut c = self.core.lock();
            let no = if self.bits.load(Ordering::Relaxed) & (NO_ISSUE | EXEC_DRAIN) != 0
                || c.live.len() >= 1024
            {
                Some(FAIL_LOCAL)
            } else {
                None
            };
            if let Some(code) = no {
                drop(c);
                self.slots.release_all(&rj.spec.slots);
                self.refuse_spec(inner, rj, code);
                return;
            }
            self.active.fetch_add(1, Ordering::Relaxed);
            c.live.push(rj.clone());
            c.ready.push(rj);
            self.ready_len.store(c.ready.len(), Ordering::Release);
        }
        self.live.notify_waiters();
        for _ in 0..n.min(self.lanes) {
            self.wake.notify_one();
        }
    }

    fn feasible_at_submit(&self, inner: &Arc<EngineInner>, j: &Arc<ReadJob>) -> bool {
        let now_i = Instant::now();
        let n = j.len() as u32;
        let row = j.plan.row;
        let b = {
            let b = inner
                .budget
                .lock()
                .unwrap_or_else(|p| {
                    kvs3_sync::lock::note_poison();
                    p.into_inner()
                })
                .admit_rate(mono_now_ms(), inner.feat.admission_v2);
            if b > 0.0 {
                b
            } else {
                inner.cfg.io.link_bytes_per_s as f64
            }
        };
        let remaining = j
            .plan
            .deadline_at
            .saturating_duration_since(now_i)
            .as_secs_f64();
        let job_bytes = (n as f64) * row;
        let ahead = self.bytes_ahead(job_bytes) as f64;
        let live = self.live_snapshot();
        let others_inflight: f64 = live
            .iter()
            .map(|x| {
                let w = x.st.word();
                (w.inflight as f64 * x.plan.row)
                    .min((x.len().saturating_sub(w.done as usize) as f64) * x.plan.row)
            })
            .sum();
        let streams: usize = live.iter().map(|x| x.st.word().inflight as usize).sum();
        let per_row = row / b.max(1e-9) + row / j.plan.h2d.max(1e-9);
        let rows_fit = ((remaining - ahead / b.max(1e-9)) / per_row.max(1e-12)).floor();
        if rows_fit < j.plan.min_rows as f64 {
            return false;
        }
        if inner.feat.read_stop && j.plan.linear {
            let view = View {
                k: 0,
                next: 0,
                n,
                bad: n,
                halted: false,
                own_left: 0.0,
                max_left: row,
                ahead,
                others_inflight,
                streams: streams.max(1) as f64,
                b,
                gap: 0.0,
            };
            if decide(&j.plan, &view) == Act::Abort {
                return false;
            }
        }
        true
    }

    fn refuse(self: &Arc<Self>, inner: &Arc<EngineInner>, job: GetJob, code: u8) {
        let plan = JobPlan::new(&inner.cfg, inner.row_bytes, &job, inner.feat.read_stop);
        let ns: Arc<str> = inner.current_ns_id().into();
        let ep_len = self.endpoints().len();
        let rj = Arc::new(ReadJob::new(job, ns, plan, ep_len));
        self.refuse_spec(inner, rj, code);
    }

    fn refuse_spec(self: &Arc<Self>, inner: &Arc<EngineInner>, j: Arc<ReadJob>, code: u8) {
        for c in j.codes.iter() {
            c.store(code, Ordering::Relaxed);
        }
        let started = *j.started.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        let comp = j.to_completion(started);
        inner.push_completion(comp);
    }

    pub(crate) fn next_row(&self, now: Instant) -> Option<(Arc<ReadJob>, u16)> {
        let mut c = self.core.lock();
        while self.bits.load(Ordering::Acquire) & NO_ISSUE == 0 {
            if c.ready.is_empty() {
                return None;
            }
            let mut best = 0usize;
            let mut bp = f64::INFINITY;
            for (i, j) in c.ready.iter().enumerate() {
                let p = j.prio(now);
                if p < bp {
                    bp = p;
                    best = i;
                }
            }
            let j = c.ready[best].clone();
            let row = j.st.issue();
            if !j.has_unissued() {
                c.ready.swap_remove(best);
                self.ready_len.store(c.ready.len(), Ordering::Release);
            }
            if let Some(r) = row {
                {
                    let mut st = j.started.lock().unwrap_or_else(|p| {
                        kvs3_sync::lock::note_poison();
                        p.into_inner()
                    });
                    if st.is_none() {
                        *st = Some(now);
                    }
                }
                return Some((j, r));
            }
        }
        None
    }

    pub(crate) fn finish(self: &Arc<Self>, inner: &Arc<EngineInner>, j: &Arc<ReadJob>) {
        {
            let mut c = self.core.lock();
            c.live.retain(|x| !Arc::ptr_eq(x, j));
            c.ready.retain(|x| !Arc::ptr_eq(x, j));
            self.ready_len.store(c.ready.len(), Ordering::Release);
        }
        self.slots.release_all(&j.spec.slots);
        let ns_now = inner.current_ns_id();
        if ns_now == j.ns.as_ref() {
            let mut keys: Vec<&[u8]> = Vec::new();
            for i in 0..j.len() {
                if j.codes[i].load(Ordering::Acquire) == FAIL_OK {
                    keys.push(j.spec.key(i));
                }
            }
            if !keys.is_empty() {
                inner.queue_access_raw_batch(keys);
            }
        }
        let started = *j.started.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        let comp = j.to_completion(started);
        inner.push_completion(comp);
        // EN-14 object_seconds samples for v2 reads (sid 0 queue, 1
        // first_byte, 2 body).
        if let Some(st) = started {
            inner.push_sample(
                0,
                st.saturating_duration_since(j.spec.submitted).as_secs_f64(),
            );
            inner.push_sample(2, st.elapsed().as_secs_f64());
            let first_body = j.first_byte_ms.load(Ordering::Relaxed);
            if first_body != 0 {
                let fb_abs = j
                    .submitted_ms
                    .saturating_add(first_body.saturating_sub(1) as u64);
                let fg = j.first_get_ms.load(Ordering::Relaxed);
                let start_abs = if fg != 0 {
                    j.submitted_ms.saturating_add(fg.saturating_sub(1) as u64)
                } else {
                    j.submitted_ms
                };
                inner.push_sample(1, fb_abs.saturating_sub(start_abs) as f64 / 1000.0);
            }
        }
        // BwEstimator sample (DP-08): rate measured from first body byte to
        // finish (excludes permit/queue waits), blocked fraction measured from
        // time limited below max_inflight_reads, and only completed all-ok jobs
        // qualify. Legacy kvcat without an offer falls back to the grant.
        if inner.feat.admission_v2 {
            let rows = j.ok_rows.load(Ordering::Relaxed);
            let all_ok = rows as usize == j.len();
            if all_ok {
                let now_ms = mono_now_ms();
                let first_body = j.first_byte_ms.load(Ordering::Relaxed);
                let first_body_abs = j
                    .submitted_ms
                    .saturating_add(first_body.saturating_sub(1) as u64);
                let body_secs = if first_body != 0 {
                    now_ms.saturating_sub(first_body_abs) as f64 / 1000.0
                } else {
                    0.0
                };
                let rate = if body_secs > 0.0 {
                    j.rx.load(Ordering::Relaxed) as f64 / body_secs
                } else {
                    0.0
                };
                let elapsed_ms = started
                    .map(|s| s.elapsed().as_secs_f64() * 1000.0)
                    .unwrap_or(0.0);
                let blocked = if elapsed_ms > 0.0 {
                    (j.blocked_ms.load(Ordering::Relaxed) as f64 / elapsed_ms).min(1.0)
                } else {
                    0.0
                };
                let mut b = inner.budget.lock().unwrap_or_else(|p| {
                    kvs3_sync::lock::note_poison();
                    p.into_inner()
                });
                let offer_fresh =
                    b.offer_at_ms != 0 && now_ms.saturating_sub(b.offer_at_ms) <= 5_000;
                let offer = if offer_fresh {
                    b.offer
                } else if b.offer_at_ms == 0 {
                    b.grant.unwrap_or(0.0).max(0.0)
                } else {
                    // Stale offer: reject the sample instead of falling back.
                    0.0
                };
                b.bw.observe(
                    &crate::budget::Sample {
                        rate,
                        rows,
                        secs: body_secs,
                        blocked,
                        faulted: j.retries.load(Ordering::Relaxed) > 0,
                        offer,
                    },
                    now_ms,
                );
            }
        }
        if self.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.idle.notify_waiters();
        }
    }

    pub(crate) fn end_job(
        self: &Arc<Self>,
        inner: &Arc<EngineInner>,
        j: &Arc<ReadJob>,
        why: End,
        hard: bool,
    ) {
        let first_end = j.set_end(why);
        if hard {
            j.abort.set();
        }
        if first_end && matches!(why, End::NoFirstByte | End::Stopped | End::Deadline) {
            self.signal_job_nofb(j);
        }
        if j.st.halt() == Edge::Final {
            self.finish(inner, j);
        }
    }

    /// Signal on_no_first_byte once per endpoint used by this job (DP-04 §5).
    fn signal_job_nofb(self: &Arc<Self>, j: &Arc<ReadJob>) {
        let signals = j.nofb_signals();
        if signals.is_empty() {
            return;
        }
        let eps = self.endpoints();
        let now = mono_now_ms();
        for (idx, first_sent) in signals {
            if idx < eps.len() {
                eps.on_no_first_byte(idx, first_sent, now);
            }
        }
    }

    pub(crate) fn end_all(self: &Arc<Self>, inner: &Arc<EngineInner>, why: End, hard: bool) {
        let live = self.live_snapshot();
        for j in live {
            self.end_job(inner, &j, why, hard);
        }
    }

    pub(crate) async fn wait_ready(&self) {
        loop {
            let n = self.wake.notified();
            tokio::pin!(n);
            n.as_mut().enable();
            if self.bits.load(Ordering::Acquire) & NO_ISSUE == 0
                && self.ready_len.load(Ordering::Acquire) > 0
            {
                return;
            }
            n.await;
        }
    }

    pub(crate) async fn idle(&self) {
        loop {
            let n = self.idle.notified();
            tokio::pin!(n);
            n.as_mut().enable();
            if self.active.load(Ordering::Acquire) == 0 {
                return;
            }
            n.await;
        }
    }

    /// Bytes of live jobs with priority at least as high as (x bytes, wait 0).
    pub(crate) fn bytes_ahead(&self, x: f64) -> u64 {
        let now = Instant::now();
        let threshold = sched::priority(x, 0.0);
        let mut sum = 0u64;
        let c = self.core.lock();
        for j in &c.live {
            if j.prio(now) <= threshold + 1e-9 {
                sum = sum.saturating_add(j.remaining_bytes());
            }
        }
        sum
    }

    /// Heartbeat demand: backlog including in-flight rows and closest deadline.
    pub(crate) fn demand(&self) -> (u64, Option<f64>) {
        let now = Instant::now();
        let mut bytes = 0u64;
        let mut min_d: Option<Duration> = None;
        let c = self.core.lock();
        for j in &c.live {
            bytes = bytes.saturating_add(j.remaining_bytes());
            let d = j.plan.deadline_at.saturating_duration_since(now);
            min_d = Some(min_d.map(|m| m.min(d)).unwrap_or(d));
        }
        (bytes, min_d.map(|d| d.as_secs_f64()))
    }

    pub(crate) fn note_status(&self, code: u16, now: u64) {
        let mut o = self.overload.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        if now.saturating_sub(o.window_start_ms) > 1000 {
            o.window_start_ms = now;
            o.total = 0;
            o.s503 = 0;
        }
        o.total = o.total.saturating_add(1);
        if code == 503 || code == 429 {
            o.s503 = o.s503.saturating_add(1);
        }
    }

    /// Overload gate for retries (DP-05 §5): at least 4 congestion statuses
    /// in the last second AND >5% of responses. A single 503 does not deny
    /// its own retry; the first retry is still allowed under observe/on.
    fn overloaded(&self, now: u64) -> bool {
        let o = self.overload.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        if o.window_start_ms == 0 || now.saturating_sub(o.window_start_ms) > 1000 {
            return false;
        }
        o.s503 >= 4 && o.s503 * 20 > o.total
    }

    fn note_retry(&self, reason: &'static str) {
        let mut m = self.get_retries_total.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        *m.entry(reason).or_insert(0) += 1;
    }

    pub(crate) fn may_retry(
        &self,
        j: &ReadJob,
        row: usize,
        duplicate_bytes: u64,
        rate_b: f64,
    ) -> bool {
        let n = j.len() as u64;
        let job_bytes = n.saturating_mul(j.plan.row as u64);
        let max_bytes = (2 * j.plan.row as u64).max(job_bytes / 50);
        let max_count = (4 * self.lanes as u64).max(n / 50);
        if j.retry_bytes
            .load(Ordering::Relaxed)
            .saturating_add(duplicate_bytes)
            > max_bytes
        {
            self.retry_denied.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if j.retry_count.load(Ordering::Relaxed) as u64 >= max_count {
            self.retry_denied.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        // DP-05 §5: only rows before the first bad row are worth retrying.
        if row as u32 >= j.bad.load(Ordering::Relaxed) {
            self.retry_denied.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let now = mono_now_ms();
        if self.overloaded(now) {
            self.retry_denied.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if j.end() != End::None || j.abort.is_set() {
            return false;
        }
        // Remaining time must cover the pending bytes at bandwidth B.
        let remaining_s = j
            .plan
            .deadline_at
            .saturating_duration_since(Instant::now())
            .as_secs_f64();
        let pending_bytes = ((j.len().saturating_sub(row)) as f64 * j.plan.row).max(1.0);
        if remaining_s * rate_b.max(1.0) < pending_bytes {
            self.retry_denied.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        true
    }

    /// Current DP-06 congestion window floor (minimum 1).
    pub(crate) fn cwnd_floor(&self) -> u32 {
        let w = self.window.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        w.w.floor().max(1.0) as u32
    }

    pub(crate) fn tick_window(&self, now: u64, busy: bool, congested: bool) {
        let mut w = self.window.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        // Only a fresh per-tick Congested event cuts the window; the 1 s
        // overloaded() window must not re-apply the same event every 200 ms.
        if congested {
            w.congested(now);
        }
        w.tick(now, busy);
        let n = w.w.floor().max(1.0) as u32;
        let lim = n
            .min(self.lanes as u32)
            .min(self.fleet_limit.load(Ordering::Acquire));
        self.gate.set_limit(lim);
    }
}

struct RowOut {
    code: u8,
    uncertain: bool,
}

impl RowOut {
    fn local() -> Self {
        Self {
            code: FAIL_LOCAL,
            uncertain: false,
        }
    }
    fn cancelled() -> Self {
        Self {
            code: FAIL_CANCELLED,
            uncertain: false,
        }
    }
    fn transient() -> Self {
        Self {
            code: FAIL_TRANSIENT,
            uncertain: false,
        }
    }
    fn code(c: u8) -> Self {
        Self {
            code: c,
            uncertain: false,
        }
    }
}

#[cfg(test)]
pub(crate) type RowLeaseDropHook = Arc<dyn Fn(&Arc<EngineInner>) + Send + Sync>;
#[cfg(test)]
pub(crate) static ROW_LEASE_DROP_HOOK: Mutex<Option<RowLeaseDropHook>> = Mutex::new(None);

struct RowLease<'a> {
    inner: &'a Arc<EngineInner>,
    job: Arc<ReadJob>,
    row: u16,
    out: Option<RowOut>,
}

impl Drop for RowLease<'_> {
    fn drop(&mut self) {
        #[cfg(test)]
        {
            let hook = ROW_LEASE_DROP_HOOK
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            if let Some(h) = hook {
                h(self.inner);
            }
        }
        let out = self.out.take().unwrap_or_else(|| {
            self.inner.note_panic("read_row");
            RowOut::local()
        });
        let row = self.row as usize;
        self.job.codes[row].store(out.code, Ordering::Release);
        if out.code == FAIL_OK {
            self.job.ok_rows.fetch_add(1, Ordering::Relaxed);
        } else {
            self.job.bad.fetch_min(self.row as u32, Ordering::Relaxed);
            let _ = self.job.set_end(End::RowFailed);
            self.job.st.halt();
        }
        if self.job.st.settle() == Edge::Final {
            self.inner.exec.finish(self.inner, &self.job);
        }
    }
}

fn backoff_ms(tries: u32) -> u64 {
    match tries {
        0 | 1 => 30,
        2 => 250,
        _ => 500,
    }
}

async fn get_object(
    inner: &Arc<EngineInner>,
    j: &Arc<ReadJob>,
    row: usize,
    dst: &mut [u8],
) -> RowOut {
    let key = j.spec.key(row);
    let ns_id = j.ns.as_ref();
    let slot = j.spec.slots.get(row).copied().unwrap_or(-1);
    let mut kid_buf = [0u8; 176];
    let kid = match key_id_from_offload_into(key, &mut kid_buf)
        .ok()
        .and_then(|n| std::str::from_utf8(&kid_buf[..n]).ok())
    {
        Some(k) => k,
        None => return RowOut::local(),
    };
    let ns_current = inner.current_ns_id() == ns_id;
    let now_ms = mono_now_ms();
    if ns_current
        && inner
            .presence
            .read()
            .unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            })
            .in_cooldown_raw(key, now_ms)
    {
        return RowOut::local();
    }
    let (mut s3, mac_key) = match inner.get_s3_and_mac_key() {
        Ok(v) => v,
        Err(e) => {
            inner.record_config_error(&format!("GET s3 unavailable: {e}"));
            return RowOut::code(FAIL_CONFIG);
        }
    };
    let mut obj_buf = [0u8; 512];
    let obj_owned: String;
    let obj_key: &str = match object_key_from_offload_into(ns_id, key, &mut obj_buf) {
        Ok(n) => match std::str::from_utf8(&obj_buf[..n]) {
            Ok(s) => s,
            Err(_) => return RowOut::local(),
        },
        Err(kvs3_common::key::KeyError::BufferTooSmall(_)) => {
            obj_owned = match object_key_from_offload(ns_id, key) {
                Ok(k) => k,
                Err(_) => return RowOut::local(),
            };
            &obj_owned
        }
        Err(_) => return RowOut::local(),
    };
    let parent = j.spec.parent(row);
    let mut parent_buf = [0u8; 176];
    let expected_parent: &str = if parent.is_empty() {
        "-"
    } else {
        match key_id_from_offload_into(parent, &mut parent_buf)
            .ok()
            .and_then(|n| std::str::from_utf8(&parent_buf[..n]).ok())
        {
            Some(k) => k,
            None => {
                crate::get::cooldown_key(inner, key, "parent");
                return RowOut::local();
            }
        }
    };
    let spec = GetSpec {
        expected_len: inner.row_bytes,
        ns_id,
        key_id: kid,
        parent: expected_parent,
        mac_key,
    };
    let _ = slot;

    let mut sink = RowSink::new(dst, inner.row_bytes);
    {
        let j2 = j.clone();
        let base = j.submitted_ms;
        let ex = inner.exec.clone();
        sink.set_on_bytes(Box::new(move |n| {
            j2.rx.fetch_add(n as u64, Ordering::Relaxed);
            ex.rx_chunk_total.fetch_add(n as u64, Ordering::Relaxed);
            if n > 0 {
                let rel = (mono_now_ms().saturating_sub(base) + 1) as u32;
                let _ =
                    j2.first_byte_ms
                        .compare_exchange(0, rel, Ordering::AcqRel, Ordering::Relaxed);
            }
        }));
        let j3 = j.clone();
        let base3 = j.submitted_ms;
        sink.set_on_issue(Box::new(move || {
            let first_get = (mono_now_ms().saturating_sub(base3) + 1) as u32;
            let _ =
                j3.first_get_ms
                    .compare_exchange(0, first_get, Ordering::AcqRel, Ordering::Relaxed);
        }));
    }

    let mut bucket: String = inner.cfg.bucket.clone();
    let mut switched_bucket = false;
    let mut cred_refreshed = false;
    let mut changed_retried = false;
    let mut tries = 0u32;
    let mut hops = 1usize;
    let mut avoid: Option<usize> = None;
    let opts = RowGetOpts {
        first_byte_cap_ms: inner.cfg.io.get_timeout_ms.max(1),
        body_stall_ms: 800,
        lowat: inner.feat.rcv_lowat,
    };
    let eps = inner.exec.endpoints();
    let ep_len = eps.len();
    let obj_start = Instant::now();

    loop {
        if j.abort.is_set() || inner.closed.load(Ordering::Relaxed) {
            return RowOut::cancelled();
        }
        let Some(lease) = eps.pick(avoid) else {
            return RowOut::transient();
        };
        let idx = lease.index();
        j.record_ep_first(idx, mono_now_ms());
        let req = GetRowRequest {
            bucket: bucket.as_str(),
            object_key: obj_key,
            spec: &spec,
        };
        let res = s3.get_row(&req, &mut sink, &lease, &opts).await;
        let wakeups = sink.take_rx_wakeups();
        if wakeups > 0 {
            inner.metrics.add_rx_wakeups(wakeups);
        }
        let lowat_leaks = sink.take_lowat_leaks();
        if lowat_leaks > 0 {
            inner.metrics.add_lowat_leak(lowat_leaks);
        }
        let dup_now = sink.take_duplicate_bytes() as u64;
        if dup_now > 0 {
            j.retry_bytes.fetch_add(dup_now, Ordering::Relaxed);
        }
        if let Err(e) = &res {
            if matches!(e.kind, GetFail::Stalled { got: 0 }) {
                // The single-attempt header watchdog already signaled this
                // endpoint; skip the job-end signal to avoid double counting.
                j.mark_nofb_reported(idx);
            }
        }
        drop(lease);
        let e = match res {
            Ok(()) => {
                if ns_current
                    && inner
                        .presence
                        .read()
                        .unwrap_or_else(|p| {
                            kvs3_sync::lock::note_poison();
                            p.into_inner()
                        })
                        .has_cooldown_raw(key)
                {
                    inner
                        .presence
                        .write()
                        .unwrap_or_else(|p| {
                            kvs3_sync::lock::note_poison();
                            p.into_inner()
                        })
                        .clear_cooldown_raw(key);
                }
                let bytes = inner.row_bytes as u64;
                let now_s = mono_now_ms() as f64 / 1000.0;
                inner
                    .breaker
                    .lock()
                    .unwrap_or_else(|p| {
                        kvs3_sync::lock::note_poison();
                        p.into_inner()
                    })
                    .record_success(now_s, obj_start.elapsed().as_secs_f64());
                inner.metrics.add_get_bytes(bytes);
                inner.metrics.add_zero_copy_get(bytes);
                inner.exec.rx_total.fetch_add(bytes, Ordering::Relaxed);
                inner
                    .budget
                    .lock()
                    .unwrap_or_else(|p| {
                        kvs3_sync::lock::note_poison();
                        p.into_inner()
                    })
                    .on_get_bytes(bytes);
                return RowOut::code(FAIL_OK);
            }
            Err(e) => e,
        };
        avoid = Some(idx);
        let now = mono_now_ms();
        if let GetFail::Status { code, .. } = &e.kind {
            inner.exec.note_status(*code, now);
        }
        if e.endpoint_fault() && hops < ep_len {
            hops += 1;
            j.retries.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        // Bucket fallback on main-bucket NoSuchKey (does not spend retries).
        if let GetFail::Status { code: 404, s3 } = &e.kind {
            if s3.eq_ignore_ascii_case("NoSuchKey") {
                if !switched_bucket {
                    if let Some(temp) = inner.get_temp_bucket().map(str::to_string) {
                        bucket = temp;
                        // Reset and retry from another bucket; do not count as retry.
                        sink.reset(inner.row_bytes);
                        switched_bucket = true;
                        avoid = None;
                        continue;
                    }
                }
                if ns_current {
                    inner.mark_absent_raw_key(key, "404", false);
                }
                return RowOut::code(FAIL_NOT_FOUND);
            }
        }
        if let GetFail::Status { code, s3: s3_code } = &e.kind {
            if matches!(code, 401 | 403) {
                if !cred_refreshed {
                    cred_refreshed = true;
                    if refresh_s3_credentials(inner).is_ok() {
                        if let Ok((s3b, _)) = inner.get_s3_and_mac_key() {
                            s3 = s3b;
                            avoid = None;
                            continue;
                        }
                    }
                }
                let code_txt = s3_code.to_string();
                inner.record_config_error(&format!("GET status {code} code {code_txt}"));
                if ns_current {
                    crate::get::cooldown_key(inner, key, "403");
                }
                return RowOut::code(FAIL_CONFIG);
            }
            if *code == 404 {
                inner.record_config_error(&format!("GET 404 {s3_code}"));
                if s3_code.eq_ignore_ascii_case("AccessDenied") && ns_current {
                    crate::get::cooldown_key(inner, key, "403");
                }
                return RowOut::code(FAIL_CONFIG);
            }
        }
        if e.kind == GetFail::Changed && !changed_retried {
            changed_retried = true;
            sink.reset(inner.row_bytes);
            avoid = None;
            j.retries.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if e.retryable() && tries < inner.feat.get_retries {
            // Duplicate bytes were already accounted by take_duplicate_bytes()
            // when a 200 response ignored Range; a 206 resume charges zero.
            let dup = 0u64;
            let rate_b = {
                let mut b = inner.budget.lock().unwrap_or_else(|p| {
                    kvs3_sync::lock::note_poison();
                    p.into_inner()
                });
                b.admit_rate(mono_now_ms(), inner.feat.admission_v2)
            };
            if inner.exec.may_retry(j, row, dup, rate_b) {
                tries += 1;
                j.retries.fetch_add(1, Ordering::Relaxed);
                j.retry_count.fetch_add(1, Ordering::Relaxed);
                j.retry_bytes.fetch_add(dup, Ordering::Relaxed);
                inner.exec.note_retry(e.reason());
                let ms = backoff_ms(tries);
                let jitter = (mono_now_ms() % 41) as i64 - 20;
                let ms = ((ms as i64) * (100 + jitter) / 100).max(1) as u64;
                tokio::time::sleep(Duration::from_millis(ms)).await;
                continue;
            }
        }
        // Final classification.
        return match e.kind {
            GetFail::Status { code: 404, s3 } => {
                if s3.eq_ignore_ascii_case("NoSuchKey") {
                    if ns_current {
                        inner.mark_absent_raw_key(key, "404", false);
                    }
                    RowOut::code(FAIL_NOT_FOUND)
                } else {
                    inner.metrics.verify_fail("status");
                    RowOut::code(FAIL_CONFIG)
                }
            }
            GetFail::Status { code, .. } => {
                inner.metrics.verify_fail("status");
                if matches!(code, 408 | 429 | 500 | 502 | 503 | 504) {
                    let now_s = mono_now_ms() as f64 / 1000.0;
                    inner
                        .breaker
                        .lock()
                        .unwrap_or_else(|p| {
                            kvs3_sync::lock::note_poison();
                            p.into_inner()
                        })
                        .record_error(now_s, obj_start.elapsed().as_secs_f64());
                }
                RowOut::code(FAIL_TRANSIENT)
            }
            GetFail::Verify(reason) => match reason {
                "parent" => {
                    inner.metrics.verify_fail("parent");
                    if ns_current {
                        crate::get::cooldown_key(inner, key, "parent");
                    }
                    RowOut::local()
                }
                "mac" => {
                    inner.metrics.verify_fail("mac");
                    RowOut::local()
                }
                r => {
                    inner.metrics.verify_fail(r);
                    if ns_current {
                        inner.mark_absent_raw_key(key, r, true);
                    }
                    RowOut::code(FAIL_CORRUPT)
                }
            },
            GetFail::Protocol(_) => {
                inner.metrics.verify_fail("len");
                RowOut::transient()
            }
            _ => RowOut::transient(),
        };
    }
}

async fn fetch_row(inner: &Arc<EngineInner>, j: &Arc<ReadJob>, row: usize) -> RowOut {
    let region = match inner
        .slot_region
        .read()
        .unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        })
        .clone()
    {
        Some(r) => r,
        None => return RowOut::local(),
    };
    let slot = j.spec.slots.get(row).copied().unwrap_or(-1);
    if region.slot_slice(slot).is_err() {
        return RowOut::local();
    }
    // SAFETY: SlotGuard guarantees this slot belongs only to this job/row;
    // the slice ends before RowLease settles (I2).
    let dst = match unsafe { region.slot_mut(slot) } {
        Ok(d) => d,
        Err(_) => return RowOut::local(),
    };
    let mut slot_guard = crate::get::SlotClearOnFailure {
        buf: dst,
        keep: false,
    };
    let out = tokio::select! {
        biased;
        r = get_object(inner, j, row, &mut *slot_guard.buf) => r,
        _ = j.abort.wait() => RowOut::cancelled(),
    };
    if out.code == FAIL_OK {
        slot_guard.keep = true;
    }
    out
}

pub(crate) async fn lane(inner: Arc<EngineInner>) {
    let ex = &inner.exec;
    loop {
        ex.wait_ready().await;
        let permit = ex.gate.acquire().await;
        let Some((job, row)) = ex.next_row(Instant::now()) else {
            drop(permit);
            continue;
        };
        let mut lease = RowLease {
            inner: &inner,
            job: job.clone(),
            row,
            out: None,
        };
        let r = std::panic::AssertUnwindSafe(fetch_row(&inner, &job, row as usize))
            .catch_unwind()
            .await;
        lease.out = r.ok();
        // `lease` is declared after `permit`, so Rust drops it first here:
        // RowLease settles the row (halt/settle/finish) before the permit is
        // released (DP-03 settle-first ordering, C014).
    }
}

/// Per-20ms ticker: hard deadline, feasibility trim, first-byte budget, stop
/// rule and endpoint/breaker/congestion signals (DP-03/04/06).
pub(crate) async fn ticker(inner: Arc<EngineInner>) {
    let ex = &inner.exec;
    let mut meter = RateMeter::new(20);
    let mut last_rx = 0u64;
    let mut last_bits = 0u32;
    let mut end_signal = 0u64;
    let mut last_tick_ms = mono_now_ms();
    let mut ep_down_handled = false;
    loop {
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        if ex.live_snapshot().is_empty() {
            // Wait for a job or wakeup; keep latency small for tests.
            tokio::select! {
                _ = ex.live.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
            continue;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        let now_ms = mono_now_ms();
        let tick_delta = now_ms.saturating_sub(last_tick_ms);
        last_tick_ms = now_ms;
        inner.refresh_hot();
        let rx_total = ex.rx_chunk_total.load(Ordering::Relaxed);
        let delta = rx_total.saturating_sub(last_rx);
        last_rx = rx_total;
        let live = ex.live_snapshot();
        let had_inflight = live.iter().any(|j| j.st.word().inflight > 0);
        meter.push(now_ms, delta, had_inflight, false);
        let (rate_b, valid, gap) = meter.rate(now_ms);
        let b_admit = inner
            .budget
            .lock()
            .unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            })
            .admit_rate(now_ms, inner.feat.admission_v2);
        let b = if valid && rate_b > 0.0 {
            rate_b
        } else if b_admit > 0.0 {
            b_admit
        } else {
            inner.cfg.io.link_bytes_per_s as f64
        };

        // Breaker / endpoint down bits.
        let breaker_down = !inner.read_breaker_closed();
        if breaker_down {
            if !ex.bit_set(EXEC_BREAKER) {
                ex.set_bit(EXEC_BREAKER);
                for j in &live {
                    ex.end_job(&inner, j, End::Unhealthy, false);
                }
            }
        } else if ex.bit_set(EXEC_BREAKER) {
            ex.clear_bit(EXEC_BREAKER);
        }
        let ep_down = ex.hooks.ep_down.load(Ordering::Acquire) || ex.bit_set(EXEC_EP_DOWN);
        if ep_down {
            if !ep_down_handled || !ex.bit_set(EXEC_EP_DOWN) {
                if !ex.bit_set(EXEC_EP_DOWN) {
                    ex.set_bit(EXEC_EP_DOWN);
                }
                for j in &live {
                    ex.end_job(&inner, j, End::Unhealthy, true);
                }
            }
            ep_down_handled = true;
        } else if ep_down_handled || ex.bit_set(EXEC_EP_DOWN) {
            ex.clear_bit(EXEC_EP_DOWN);
            ep_down_handled = false;
        }
        // Attribute time limited below max_inflight_reads (permits/cwnd) to
        // live jobs for DP-08 blocked-fraction sample rejection.
        if ex.gate.limit() < ex.lanes as u32 {
            for j in &live {
                j.blocked_ms.fetch_add(tick_delta, Ordering::Relaxed);
            }
        }
        // DP-07 50 ms start-read fallback: no permit response since the
        // request began and last known readers <= 28 -> temporary limit 2.
        if inner.start_read_fallback_due(now_ms) {
            let readers = inner
                .budget
                .lock()
                .unwrap_or_else(|p| {
                    kvs3_sync::lock::note_poison();
                    p.into_inner()
                })
                .readers;
            if readers <= 28 {
                ex.set_fleet_limit(2.min(ex.lanes as u32).max(1));
            }
        }
        let congested = ex.hooks.congested_ms.load(Ordering::Relaxed) > end_signal;
        end_signal = ex.hooks.congested_ms.load(Ordering::Relaxed);
        let streams: usize = live.iter().map(|j| j.st.word().inflight as usize).sum();
        ex.tick_window(
            now_ms,
            streams > 0 || live.iter().any(|j| j.has_unissued()),
            congested,
        );
        if last_bits != ex.bits.load(Ordering::Acquire) {
            last_bits = ex.bits.load(Ordering::Acquire);
        }

        // Sort live jobs by priority (SRPT + aging).
        let mut order: Vec<Arc<ReadJob>> = live;
        let now_i = Instant::now();
        order.sort_by(|a, b| a.prio(now_i).total_cmp(&b.prio(now_i)));
        let mut ahead = 0.0_f64;
        let total_inflight_bytes: f64 = order
            .iter()
            .map(|j| {
                let w = j.st.word();
                (w.inflight as f64 * j.plan.row)
                    .min((j.len().saturating_sub(w.done as usize) as f64) * j.plan.row)
            })
            .sum();
        for j in &order {
            let w = j.st.word();
            let n = j.len() as u32;
            let inflight = w.inflight as u32;
            let total_bytes = j.len() as f64 * j.plan.row;
            let rx = j.rx.load(Ordering::Relaxed) as f64;
            let own_left =
                (inflight as f64 * j.plan.row).min((total_bytes - rx.min(total_bytes)).max(0.0));
            let others_inflight = (total_inflight_bytes
                - (inflight as f64 * j.plan.row).min(total_inflight_bytes))
            .max(0.0);
            let halted = w.next >= w.stop;
            let bad = j.bad.load(Ordering::Relaxed);
            let next = w.next as u32;
            let k = j.k.load(Ordering::Relaxed);
            let view = View {
                k,
                next,
                n,
                bad,
                halted,
                own_left,
                max_left: j.plan.row,
                ahead,
                others_inflight,
                streams: streams.max(1) as f64,
                b,
                gap: if rx == 0.0 { 0.0 } else { gap },
            };

            // Hard deadline.
            if now_i >= j.plan.deadline_at {
                ex.end_job(&inner, j, End::Deadline, true);
                ahead += j.remaining_bytes() as f64;
                continue;
            }
            // First-byte budget: from first GET actually sent, minus one tick.
            let first_get = j.first_get_ms.load(Ordering::Relaxed);
            if first_get != 0 && j.rx.load(Ordering::Relaxed) == 0 && !j.abort.is_set() {
                let first_at = j
                    .submitted_ms
                    .saturating_add(first_get.saturating_sub(1) as u64);
                let elapsed = Duration::from_millis(mono_now_ms().saturating_sub(first_at));
                if elapsed >= j.plan.first_byte.saturating_sub(Duration::from_millis(20)) {
                    ex.end_job(&inner, j, End::NoFirstByte, true);
                    ahead += j.remaining_bytes() as f64;
                    continue;
                }
            }
            // Feasibility trim before any row was dispatched (C008: use
            // JobState issue state, not first_get_ms, so a row already in
            // slow endpoint preparation is not trimmed).
            if w.next == 0 && w.inflight == 0 && !halted {
                let remaining = j
                    .plan
                    .deadline_at
                    .saturating_duration_since(now_i)
                    .as_secs_f64();
                let per_row = j.plan.row / b.max(1e-9) + j.plan.row / j.plan.h2d.max(1e-9);
                let rows_fit = ((remaining - ahead / b.max(1e-9)) / per_row.max(1e-12)).floor();
                if rows_fit < j.plan.min_rows as f64 {
                    ex.end_job(&inner, j, End::Infeasible, false);
                    ahead += j.remaining_bytes() as f64;
                    continue;
                }
            }
            // Marginal-gain stop rule.
            if inner.feat.read_stop && j.plan.linear {
                let act = decide(&j.plan, &view);
                let code = match act {
                    Act::Keep => 0u32,
                    Act::Halt => 1,
                    Act::Abort => 2,
                };
                let prev = j.act.load(Ordering::Acquire);
                let (pact, cnt) = ((prev >> 16) & 0xff, prev & 0xffff);
                let new = if pact == code && code != 0 {
                    (code << 16) | (cnt + 1).min(1000)
                } else {
                    code << 16 | 1
                };
                j.act.store(new, Ordering::Release);
                if code != 0 && pact == code && cnt >= 1 {
                    if act == Act::Abort {
                        let why = if first_get == 0 {
                            End::Infeasible
                        } else {
                            End::Stopped
                        };
                        ex.end_job(&inner, j, why, true);
                    } else {
                        ex.end_job(&inner, j, End::Stopped, false);
                    }
                    ahead += j.remaining_bytes() as f64;
                    continue;
                }
            }
            j.advance_k();
            ahead += j.remaining_bytes() as f64;
        }
    }
}

pub(crate) fn spawn_executor(inner: &Arc<EngineInner>) {
    let Some(handle) = inner
        .rt_handle
        .lock()
        .unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        })
        .clone()
    else {
        return;
    };
    for lane_idx in 0..inner.exec.lanes {
        let i = inner.clone();
        let g = inner.clone();
        kvs3_common::supervise::supervise(
            &handle,
            "read_lane",
            20 + lane_idx as u64,
            inner.loop_stop.clone(),
            move |name| g.fail("loop_give_up", name),
            move || {
                let i = i.clone();
                async move { lane(i).await }
            },
        );
    }
    let i = inner.clone();
    let g = inner.clone();
    kvs3_common::supervise::supervise(
        &handle,
        "read_ticker",
        100,
        inner.loop_stop.clone(),
        move |name| g.fail("loop_give_up", name),
        move || {
            let i = i.clone();
            async move { ticker(i).await }
        },
    );
}
